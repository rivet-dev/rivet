use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use rand::Rng;
#[cfg(target_arch = "wasm32")]
use wasm_bindgen::{JsCast, JsValue};
#[cfg(target_arch = "wasm32")]
use wasm_bindgen_futures::JsFuture;

/// Convert an ID (byte slice) to a hex string.
pub fn id_to_str(id: &[u8]) -> String {
	hex::encode(id)
}

/// Stringify an error for logging.
pub fn stringify_error(error: &anyhow::Error) -> String {
	format!("{error:#}")
}

/// Error returned when the envoy is shutting down.
#[derive(Debug)]
pub struct EnvoyShutdownError;

impl std::fmt::Display for EnvoyShutdownError {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(f, "envoy shut down")
	}
}

impl std::error::Error for EnvoyShutdownError {}

/// Error returned when a sent remote SQLite request may have completed but its outcome is
/// unknown: the WebSocket closed before the response arrived, or the engine replied that it
/// could not tell.
#[derive(Debug)]
pub struct RemoteSqliteIndeterminateResultError {
	pub operation: &'static str,
}

impl std::fmt::Display for RemoteSqliteIndeterminateResultError {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(
			f,
			"remote sqlite {} result is indeterminate",
			self.operation
		)
	}
}

impl std::error::Error for RemoteSqliteIndeterminateResultError {}

/// Error returned when a SQLite page request's deadline passed before its response arrived.
/// `sent` says whether the request reached the WebSocket: a sent write may still have
/// committed, so its outcome is unknown, while a read or an unsent write changed nothing.
#[derive(Debug)]
pub struct SqliteRequestTimeoutError {
	pub operation: &'static str,
	pub sent: bool,
}

impl std::fmt::Display for SqliteRequestTimeoutError {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(f, "sqlite {} request timed out", self.operation)
	}
}

impl std::error::Error for SqliteRequestTimeoutError {}

/// Error returned before a transaction-bound remote SQLite request is sent
/// when its owning WebSocket session is no longer current.
#[derive(Debug)]
pub struct RemoteSqliteConnectionSessionLostError {
	pub expected: u64,
	pub current: Option<u64>,
}

impl std::fmt::Display for RemoteSqliteConnectionSessionLostError {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(
			f,
			"remote sqlite transaction connection session {} is no longer active",
			self.expected
		)
	}
}

impl std::error::Error for RemoteSqliteConnectionSessionLostError {}

/// Inject artificial latency for testing.
pub async fn inject_latency(ms: Option<u64>) {
	if let Some(ms) = ms {
		if ms > 0 {
			sleep(Duration::from_millis(ms)).await;
		}
	}
}

#[cfg(not(target_arch = "wasm32"))]
pub type SleepFuture = Pin<Box<dyn Future<Output = ()> + Send>>;
#[cfg(target_arch = "wasm32")]
pub type SleepFuture = Pin<Box<dyn Future<Output = ()>>>;

pub fn boxed_sleep(duration: Duration) -> SleepFuture {
	Box::pin(sleep(duration))
}

#[cfg(not(target_arch = "wasm32"))]
pub async fn sleep(duration: Duration) {
	tokio::time::sleep(duration).await;
}

#[cfg(target_arch = "wasm32")]
struct WasmSleepTimer {
	global: js_sys::Object,
	clear_timeout: js_sys::Function,
	handle: JsValue,
	settle: js_sys::Function,
}

#[cfg(target_arch = "wasm32")]
impl Drop for WasmSleepTimer {
	fn drop(&mut self) {
		if !self.handle.is_undefined() {
			if let Err(error) = self.clear_timeout.call1(&self.global, &self.handle) {
				tracing::error!(?error, "failed to cancel owned WASM sleep timer");
			}
		}
		// Clearing a timer alone strands JsFuture's self-owned callback pair.
		// This Promise is private to the dropped sleep, so settling it only
		// releases that pair; no surviving sleeper or application callback runs.
		if let Err(error) = self.settle.call0(&JsValue::UNDEFINED) {
			tracing::error!(?error, "failed to release cancelled WASM sleep callbacks");
		}
	}
}

#[cfg(target_arch = "wasm32")]
pub async fn sleep(duration: Duration) {
	let global = js_sys::global();
	let timer_function = |name: &str| {
		js_sys::Reflect::get(&global, &JsValue::from_str(name))
			.ok()
			.and_then(|value| value.dyn_into::<js_sys::Function>().ok())
	};
	let (Some(set_timeout), Some(clear_timeout)) =
		(timer_function("setTimeout"), timer_function("clearTimeout"))
	else {
		tracing::error!(
			"wasm sleep needs setTimeout and clearTimeout, and the host lacks one of them"
		);
		return;
	};
	let delay_ms = duration.as_millis().min(u32::MAX as u128) as f64;
	let mut handle = JsValue::UNDEFINED;
	let mut settle = None;
	let promise = js_sys::Promise::new(&mut |resolve, reject| {
		settle = Some(resolve.clone());
		match set_timeout.call2(&global, &resolve, &JsValue::from_f64(delay_ms)) {
			Ok(value) => handle = value,
			Err(error) => {
				let _ = reject.call1(&JsValue::UNDEFINED, &error);
			}
		}
	});
	// A select/timeout drops its losing future. Keep the actual opaque JS handle
	// until that drop, then release it through the same platform timer owner.
	let _timer = WasmSleepTimer {
		global,
		clear_timeout,
		handle,
		settle: settle.expect("Promise executor did not run"),
	};
	if let Err(error) = JsFuture::from(promise).await {
		tracing::error!(?error, "wasm sleep timer could not be scheduled");
	}
}

#[cfg(not(target_arch = "wasm32"))]
pub fn spawn_detached<F>(future: F)
where
	F: Future<Output = ()> + Send + 'static,
{
	tokio::spawn(future);
}

#[cfg(target_arch = "wasm32")]
pub fn spawn_detached<F>(future: F)
where
	F: Future<Output = ()> + 'static,
{
	tokio::task::spawn_local(future);
}

pub struct BackoffOptions {
	pub initial_delay: u64,
	pub max_delay: u64,
	pub multiplier: f64,
	pub jitter: bool,
}

/// Longest unhinted reconnect step, in milliseconds. Each delay is drawn uniformly from zero to
/// its step (1, 2, then 4 s), spreading a disconnected fleet's attempts instead of sending waves.
/// `reconnect_delay` also caps each wait against the engine's advertised lost threshold.
pub const MAX_RECONNECT_DELAY_MS: u64 = 4_000;

/// Longest retry hint a close reason may impose, in milliseconds. A runner waits between one and
/// two hints unless the engine's advertised lost threshold requires an earlier retry.
pub const MAX_RETRY_HINT_MS: u64 = 5_000;

/// Shortest retry hint honored, in milliseconds, so a zero hint cannot make a shed runner
/// reconnect at once.
pub const MIN_RETRY_HINT_MS: u64 = 100;

impl Default for BackoffOptions {
	fn default() -> Self {
		Self {
			initial_delay: 1000,
			max_delay: MAX_RECONNECT_DELAY_MS,
			multiplier: 2.0,
			jitter: true,
		}
	}
}

pub fn calculate_backoff(attempt: u32, options: &BackoffOptions) -> Duration {
	let delay = (options.initial_delay as f64 * options.multiplier.powi(attempt as i32))
		.min(options.max_delay as f64);

	// Full jitter: a uniform draw from zero to the step.
	let delay = if options.jitter {
		rand::thread_rng().gen_range(0.0..=delay)
	} else {
		delay
	};

	Duration::from_millis(delay as u64)
}

/// The wait before reconnect attempt `attempt`. A close that carried a retry hint (`retry_after_ms`), as guard
/// sends when it sheds a connect at admission, spreads retries between one and two hints.
/// Otherwise the jittered backoff applies. Half the advertised lost threshold caps either wait
/// to leave time for the handshake, even when that requires retrying before a server hint.
pub fn reconnect_delay(
	attempt: u32,
	retry_after_ms: Option<u64>,
	lost_threshold_ms: u64,
) -> Duration {
	let delay = match retry_after_ms.map(|hint| hint.clamp(MIN_RETRY_HINT_MS, MAX_RETRY_HINT_MS)) {
		Some(hint) => {
			let spread = rand::thread_rng().gen_range(0..=hint);
			Duration::from_millis(hint + spread)
		}
		None => calculate_backoff(attempt, &BackoffOptions::default()),
	};
	delay.min(Duration::from_millis(
		lost_threshold_ms.saturating_sub(1) / 2,
	))
}

pub struct ParsedCloseReason {
	pub group: String,
	pub error: String,
	pub ray_id: Option<String>,
	/// The retry hint a shedding server attached, in milliseconds.
	pub retry_after_ms: Option<u64>,
}

/// Parses a close reason of the form `<group>.<code>`, optionally followed by
/// `;retry_after_ms=<ms>` and then `#<ray id>`.
pub fn parse_ws_close_reason(reason: &str) -> Option<ParsedCloseReason> {
	let (main_part, ray_id) = match reason.split_once('#') {
		Some((main, ray)) => (main, Some(ray.to_string())),
		None => (reason, None),
	};
	let (main_part, retry_after_ms) = match main_part.split_once(';') {
		Some((main, params)) => (main, retry_after_param(params)),
		None => (main_part, None),
	};

	let (group, error) = main_part.split_once('.')?;

	if group.is_empty() || error.is_empty() {
		tracing::warn!(%reason, "failed to parse close reason");
		return None;
	}

	Some(ParsedCloseReason {
		group: group.to_string(),
		error: error.to_string(),
		ray_id,
		retry_after_ms,
	})
}

/// Reads `retry_after_ms` from a close reason's `;`-separated `key=value` parameters, ignoring
/// any it does not know.
fn retry_after_param(params: &str) -> Option<u64> {
	params.split(';').find_map(|param| {
		let (key, value) = param.split_once('=')?;
		if key.trim() == "retry_after_ms" {
			value.trim().parse().ok()
		} else {
			None
		}
	})
}

const U16_MAX: u32 = 65535;

pub fn wrapping_add_u16(a: u16, b: u16) -> u16 {
	a.wrapping_add(b)
}

pub fn wrapping_sub_u16(a: u16, b: u16) -> u16 {
	a.wrapping_sub(b)
}

pub fn wrapping_gt_u16(a: u16, b: u16) -> bool {
	a != b && (a.wrapping_sub(b) as u32) < U16_MAX / 2
}

pub fn wrapping_lt_u16(a: u16, b: u16) -> bool {
	a != b && (b.wrapping_sub(a) as u32) < U16_MAX / 2
}

pub fn wrapping_gte_u16(a: u16, b: u16) -> bool {
	a == b || wrapping_gt_u16(a, b)
}

pub fn wrapping_lte_u16(a: u16, b: u16) -> bool {
	a == b || wrapping_lt_u16(a, b)
}

/// Hash-map keyed by multiple byte buffers (equivalent of TS BufferMap).
pub struct BufferMap<T> {
	inner: HashMap<String, T>,
}

impl<T> BufferMap<T> {
	pub fn new() -> Self {
		Self {
			inner: HashMap::new(),
		}
	}

	pub fn get(&self, buffers: &[&[u8]]) -> Option<&T> {
		self.inner.get(&cyrb53(buffers))
	}

	pub fn get_mut(&mut self, buffers: &[&[u8]]) -> Option<&mut T> {
		self.inner.get_mut(&cyrb53(buffers))
	}

	pub fn insert(&mut self, buffers: &[&[u8]], value: T) {
		self.inner.insert(cyrb53(buffers), value);
	}

	pub fn remove(&mut self, buffers: &[&[u8]]) -> Option<T> {
		self.inner.remove(&cyrb53(buffers))
	}

	pub fn contains_key(&self, buffers: &[&[u8]]) -> bool {
		self.inner.contains_key(&cyrb53(buffers))
	}

	pub fn remove_where(&mut self, mut predicate: impl FnMut(&T) -> bool) -> Vec<T> {
		let keys = self
			.inner
			.iter()
			.filter_map(|(key, value)| predicate(value).then_some(key.clone()))
			.collect::<Vec<_>>();
		keys.into_iter()
			.filter_map(|key| self.inner.remove(&key))
			.collect()
	}
}

impl<T> Default for BufferMap<T> {
	fn default() -> Self {
		Self::new()
	}
}

fn cyrb53(buffers: &[&[u8]]) -> String {
	let (mut h1, mut h2): (u32, u32) = (0xdeadbeef, 0x41c6ce57);
	for buffer in buffers {
		for &b in *buffer {
			h1 = (h1 ^ b as u32).wrapping_mul(2654435761);
			h2 = (h2 ^ b as u32).wrapping_mul(1597334677);
		}
	}
	h1 = (h1 ^ (h1 >> 16)).wrapping_mul(2246822507) ^ (h2 ^ (h2 >> 13)).wrapping_mul(3266489909);
	h2 = (h2 ^ (h2 >> 16)).wrapping_mul(2246822507) ^ (h1 ^ (h1 >> 13)).wrapping_mul(3266489909);
	let result = (2097151 & h2 as u64) * 4294967296 + h1 as u64;
	format!("{result:x}")
}
