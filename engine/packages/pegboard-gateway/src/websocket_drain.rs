//! Coordinated staggered shutdown draining for client WebSockets served by the gateway.
//!
//! When Guard stops accepting connections, closing thousands of proxied WebSockets at once
//! creates a reconnect storm against the remaining workers and external V2 endpoints. Each socket
//! reserves a [`WebSocketDrainHandle`] at upgrade time. When shutdown starts, Guard snapshots the
//! active connection count, derives an effective stagger window from `guard.websocket_drain_rate`
//! capped by `guard.websocket_drain_max_duration_ms`, and gives each socket a deterministic
//! uniform offset across that window. Sockets keep forwarding frames until their close slot, then
//! send RFC 6455 close code `1012` (Service Restart) with reason `"ws.going_away"` so both raw
//! WebSocket clients and RivetKit JS/TS clients reconnect cleanly.

use rivet_engine_context::{
	EngineContext,
	ingress::{IngressDrain, IngressGuard},
};
use rivet_env::{Clock, ClockError, Env, RngStream, rand::RngCore};
use std::{sync::Arc, time::Duration};
use tokio::sync::watch;

/// RFC 6455 Service Restart close code sent to clients during graceful Guard shutdown.
pub const SERVICE_RESTART_CLOSE_CODE: u16 = 1012;

/// Structured close reason sent to clients during graceful Guard shutdown.
/// Recognized by RivetKit clients as retryable (`reconnect_only`) during both established
/// sessions and connection-open / reconnect handshakes.
pub const SERVICE_RESTART_CLOSE_REASON: &str = "ws.going_away";

/// RFC 6455 Going Away close code sent to upstream peers (V2 or actor Envoy) when Guard closes a
/// proxied WebSocket during shutdown.
pub const UPSTREAM_SHUTDOWN_CLOSE_CODE: u16 = 1001;

/// Close reason sent to upstream peers when Guard closes a proxied WebSocket during shutdown.
pub const UPSTREAM_SHUTDOWN_CLOSE_REASON: &str = "guard.shutdown";

/// Default maximum time spent flushing a shutdown close frame to a client or upstream peer.
pub const DEFAULT_SHUTDOWN_CLOSE_TIMEOUT: Duration = Duration::from_secs(2);

/// Default extra grace beyond the computed drain window for close-frame flushes and task exit.
pub const DEFAULT_DRAIN_FLUSH_GRACE_MS: u64 = 5_000;

/// Default interval between progress logs while gateway WebSockets are draining.
pub const DEFAULT_DRAIN_PROGRESS_LOG_INTERVAL_MS: u64 = 5_000;

/// Tuning parameters for staggered gateway WebSocket shutdown draining.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WebSocketDrainConfig {
	pub rate_per_sec: u64,
	pub max_duration_ms: u64,
	pub close_timeout: Duration,
	pub flush_grace_ms: u64,
	pub progress_log_interval_ms: u64,
}

/// Computes the effective stagger duration in milliseconds for `active_connections` closing at
/// `rate_per_sec` connections/second, capped at `max_duration_ms`.
pub(crate) fn compute_duration_ms(
	active_connections: usize,
	rate_per_sec: u64,
	max_duration_ms: u64,
) -> u64 {
	if active_connections == 0 || max_duration_ms == 0 {
		return 0;
	}
	let rate = u128::from(rate_per_sec.max(1));
	let numerator = (active_connections as u128)
		.saturating_mul(1_000)
		.saturating_add(rate - 1);
	let rate_duration_ms = numerator / rate;
	rate_duration_ms.min(u128::from(max_duration_ms)) as u64
}

/// Broadcast parameters for an active gateway WebSocket drain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WebSocketDrainSignal {
	pub started_at_boot_ms: u64,
	pub duration_ms: u64,
}

/// Process-wide coordinator for client WebSockets upgraded by the gateway router.
#[derive(Clone)]
pub struct WebSocketDrains {
	env: Arc<dyn Env>,
	rng: RngStream,
	rate_per_sec: u64,
	max_duration_ms: u64,
	close_timeout: Duration,
	flush_grace_ms: u64,
	progress_log_interval_ms: u64,
	connections: IngressDrain,
	signal: watch::Sender<Option<WebSocketDrainSignal>>,
}

/// Guard owns this signal so early cancellation or error exits still ask detached upgraded
/// WebSockets to close instead of stranding them until process exit.
pub struct WebSocketDrainShutdown {
	signal: watch::Sender<Option<WebSocketDrainSignal>>,
	clock: Arc<dyn Clock>,
}

impl Drop for WebSocketDrainShutdown {
	fn drop(&mut self) {
		let now = self.clock.boot_ms().unwrap_or(0);
		self.signal.send_if_modified(|current| {
			if current.is_some() {
				return false;
			}
			*current = Some(WebSocketDrainSignal {
				started_at_boot_ms: now,
				duration_ms: 0,
			});
			true
		});
	}
}

impl WebSocketDrains {
	pub fn new(env: Arc<dyn Env>, rate_per_sec: u64, max_duration_ms: u64) -> Self {
		Self::with_config(
			env,
			WebSocketDrainConfig {
				rate_per_sec,
				max_duration_ms,
				close_timeout: DEFAULT_SHUTDOWN_CLOSE_TIMEOUT,
				flush_grace_ms: DEFAULT_DRAIN_FLUSH_GRACE_MS,
				progress_log_interval_ms: DEFAULT_DRAIN_PROGRESS_LOG_INTERVAL_MS,
			},
		)
	}

	pub fn from_config(ctx: &EngineContext) -> Self {
		let guard = ctx.config().guard();
		let guard_budget_ms =
			u64::try_from(ctx.config().runtime.guard_shutdown_duration().as_millis())
				.unwrap_or(u64::MAX);
		Self::with_config(
			ctx.env().clone(),
			WebSocketDrainConfig {
				rate_per_sec: guard.websocket_drain_rate(),
				max_duration_ms: guard.websocket_drain_max_duration_ms().min(guard_budget_ms),
				close_timeout: Duration::from_millis(guard.websocket_drain_close_timeout_ms()),
				flush_grace_ms: guard.websocket_drain_flush_grace_ms(),
				progress_log_interval_ms: guard.websocket_drain_progress_log_interval_ms(),
			},
		)
	}

	pub fn with_config(env: Arc<dyn Env>, config: WebSocketDrainConfig) -> Self {
		let (signal, _) = watch::channel(None);
		let rng = env.rng("guard.websocket_drain");
		Self {
			env,
			rng,
			rate_per_sec: config.rate_per_sec.max(1),
			max_duration_ms: config.max_duration_ms,
			close_timeout: config.close_timeout.max(Duration::from_millis(1)),
			flush_grace_ms: config.flush_grace_ms,
			progress_log_interval_ms: config.progress_log_interval_ms.max(1),
			connections: IngressDrain::default(),
			signal,
		}
	}

	pub fn shutdown_owner(&self) -> WebSocketDrainShutdown {
		WebSocketDrainShutdown {
			signal: self.signal.clone(),
			clock: self.env.clock(),
		}
	}

	/// Returns `true` once shutdown draining has started.
	pub fn is_draining(&self) -> bool {
		self.signal.borrow().is_some()
	}

	/// Reserves admission for one client WebSocket before upgrading. Returns `None` once shutdown
	/// draining has started so new upgrades close cleanly instead of racing past the drain.
	pub fn enter(&self) -> Option<WebSocketDrainHandle> {
		if self.signal.borrow().is_some() {
			return None;
		}
		let guard = self.connections.enter()?;
		let mut rng = self.rng.clone();
		let jitter_unit = rng.next_u64();
		Some(WebSocketDrainHandle {
			_guard: Some(guard),
			_keep_alive: None,
			signal: self.signal.subscribe(),
			jitter_unit,
			close_timeout: self.close_timeout,
		})
	}

	/// Triggers staggered draining across `min(ceil(active * 1000 / rate), max_duration_ms)` and
	/// waits for admitted WebSockets to close, bounded by `duration_ms + flush_grace_ms`.
	pub async fn drain(&self) {
		let clock = self.env.clock();
		let started_at = clock.boot_ms().unwrap_or(0);
		let active = self.connections.close();
		let duration_ms = compute_duration_ms(active, self.rate_per_sec, self.max_duration_ms);
		self.signal.send_if_modified(|current| {
			if current.is_some() {
				return false;
			}
			*current = Some(WebSocketDrainSignal {
				started_at_boot_ms: started_at,
				duration_ms,
			});
			true
		});
		if active == 0 {
			tracing::info!("guard had no active gateway WebSockets to drain");
			return;
		}
		tracing::info!(
			active_websockets = active,
			duration_ms,
			rate_per_sec = self.rate_per_sec,
			max_duration_ms = self.max_duration_ms,
			"draining gateway WebSockets"
		);

		let timeout_ms = duration_ms.saturating_add(self.flush_grace_ms);
		let deadline = started_at.saturating_add(timeout_ms);
		let drain_fut = self.connections.drain();
		tokio::pin!(drain_fut);

		loop {
			let now = clock.boot_ms().unwrap_or(deadline);
			if now >= deadline {
				tracing::warn!(
					remaining_websockets = self.connections.active(),
					duration_ms,
					timeout_ms,
					"gateway WebSocket staggered drain timed out; continuing shutdown"
				);
				return;
			}
			let step_until = now
				.saturating_add(self.progress_log_interval_ms)
				.min(deadline);
			let step = clock.sleep_until(step_until);
			let finished = rivet_env::select_biased!(
				"gateway WebSocket drain completion wins over periodic progress logging",
				() = &mut drain_fut => true,
				tick = step => {
					if let Err(error) = tick {
						tracing::warn!(
							?error,
							remaining_websockets = self.connections.active(),
							"gateway WebSocket drain clock failed; continuing shutdown"
						);
						return;
					}
					false
				}
			);
			if finished {
				let elapsed_ms = clock
					.boot_ms()
					.unwrap_or(started_at)
					.saturating_sub(started_at);
				tracing::info!(
					drained_websockets = active,
					elapsed_ms,
					duration_ms,
					"guard drained its gateway WebSockets"
				);
				return;
			}
			let elapsed_ms = clock
				.boot_ms()
				.unwrap_or(started_at)
				.saturating_sub(started_at);
			if elapsed_ms < timeout_ms {
				tracing::info!(
					remaining_websockets = self.connections.active(),
					elapsed_ms,
					duration_ms,
					"guard still draining gateway WebSockets"
				);
			}
		}
	}

	/// Broadcasts an immediate close signal (`duration_ms = 0`) and closes admission without
	/// waiting. Call before aborting HTTP tasks on early shutdown so pre-upgrade handlers release
	/// their admission guards before [`Self::wait_immediate_drain`].
	pub fn signal_immediate_drain(&self) {
		self.connections.close();
		let now = self.env.clock().boot_ms().unwrap_or(0);
		self.signal.send_replace(Some(WebSocketDrainSignal {
			started_at_boot_ms: now,
			duration_ms: 0,
		}));
	}

	/// Waits briefly for already-signaled WebSockets to flush their close frames and exit.
	pub async fn wait_immediate_drain(&self) {
		let timeout = Duration::from_millis(self.flush_grace_ms);
		let clock = self.env.clock();
		let _ = rivet_env::timeout(clock.as_ref(), timeout, self.connections.drain()).await;
	}

	/// Forces any remaining WebSockets to close immediately and waits briefly for them to flush.
	pub async fn drain_immediately(&self) {
		self.signal_immediate_drain();
		self.wait_immediate_drain().await;
	}
}

/// Per-connection shutdown handle held for the entire lifetime of one upgraded client WebSocket.
pub struct WebSocketDrainHandle {
	_guard: Option<IngressGuard>,
	/// Retained only by [`Self::never`] so `signal.changed()` never observes a dropped sender.
	_keep_alive: Option<watch::Sender<Option<WebSocketDrainSignal>>>,
	signal: watch::Receiver<Option<WebSocketDrainSignal>>,
	jitter_unit: u64,
	close_timeout: Duration,
}

impl WebSocketDrainHandle {
	/// A handle that never drains, for unit tests that only exercise steady-state proxying.
	pub fn never() -> Self {
		let (tx, rx) = watch::channel(None);
		Self {
			_guard: None,
			_keep_alive: Some(tx),
			signal: rx,
			jitter_unit: 0,
			close_timeout: DEFAULT_SHUTDOWN_CLOSE_TIMEOUT,
		}
	}

	/// Maximum time spent flushing a shutdown close frame on this socket.
	pub fn close_timeout(&self) -> Duration {
		self.close_timeout
	}

	/// Uniform offset in `0..=duration_ms` derived from this connection's random `jitter_unit`.
	pub(crate) fn offset_ms(&self, duration_ms: u64) -> u64 {
		if duration_ms == 0 {
			return 0;
		}
		let span = u128::from(duration_ms).saturating_add(1);
		((span * u128::from(self.jitter_unit)) >> 64) as u64
	}

	/// Waits until shutdown begins and this connection's staggered close deadline elapses. If a
	/// subsequent signal shortens the deadline (for example immediate drain on cancellation), the
	/// wait updates without waiting for the longer deadline.
	pub async fn wait_until_close(&mut self, clock: &dyn Clock) -> Result<(), ClockError> {
		loop {
			let current = *self.signal.borrow_and_update();
			let Some(drain) = current else {
				if self.signal.changed().await.is_err() {
					return Ok(());
				}
				continue;
			};
			let deadline = drain
				.started_at_boot_ms
				.saturating_add(self.offset_ms(drain.duration_ms));
			let sleep = clock.sleep_until(deadline);
			let updated = rivet_env::select_biased!(
				"a shortened shutdown drain deadline preempts the previous staggered sleep",
				changed = self.signal.changed() => changed.is_ok(),
				result = sleep => {
					result?;
					return Ok(());
				}
			);
			if !updated {
				return Ok(());
			}
		}
	}
}
