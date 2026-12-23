//! Tracks a client connection for its whole lifetime. Hyper keeps a connection's IO inside the
//! socket it hands out on an upgrade, so the wrapper here lives until the router that took over
//! a WebSocket drops it, without the router carrying anything.
//!
//! Also drains client connections on shutdown. Hyper's graceful shutdown of an HTTP/1
//! connection disables keep-alive, which makes hyper add `close` to the `Connection` header of
//! the response still in flight. On a `101` that turns `Connection: upgrade` into
//! `Connection: upgrade, close`, which strict WebSocket clients (tungstenite, and undici behind
//! Node's `WebSocket`) reject. A connection with an upgrade handshake in flight therefore starts
//! its graceful shutdown only once that handshake has settled.

use hyper_util::server::graceful::GracefulConnection;
use rivet_guard_core::Service;
use rivet_metrics::{GaugeGuardExt, IntGaugeGuard};
use std::{
	io::IoSlice,
	pin::{Pin, pin},
	sync::{
		Arc,
		atomic::{AtomicUsize, Ordering},
	},
	task::{Context, Poll},
	time::Instant,
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{Notify, watch};

use crate::metrics;

/// State a connection shares with the requests it serves.
#[derive(Default)]
pub(crate) struct ConnectionLifecycle {
	/// Held from the upgrade response until the connection closes. The lock is synchronous
	/// because the connection's `Drop` takes it, and it is only taken on an upgrade and on drop.
	upgraded: parking_lot::Mutex<Option<IntGaugeGuard>>,
	/// Upgrade requests on this connection whose handshake has not settled.
	upgrade_handshakes: AtomicUsize,
	/// Notified when `upgrade_handshakes` falls to zero.
	upgrade_handshakes_settled: Notify,
}

impl ConnectionLifecycle {
	/// Counts an upgrade request's handshake as in flight until the returned guard settles it.
	pub(crate) fn begin_upgrade_handshake(self: &Arc<Self>) -> UpgradeHandshake {
		self.upgrade_handshakes.fetch_add(1, Ordering::AcqRel);
		UpgradeHandshake {
			lifecycle: Some(self.clone()),
		}
	}

	/// Waits until no upgrade handshake is in flight on this connection.
	async fn upgrade_handshakes_settled(&self) {
		loop {
			// Arm the notification before checking, so a handshake settling in between still
			// wakes this waiter.
			let mut settled = pin!(self.upgrade_handshakes_settled.notified());
			settled.as_mut().enable();
			if self.upgrade_handshakes.load(Ordering::Acquire) == 0 {
				return;
			}
			settled.await;
		}
	}

	/// Counts the connection as upgraded by `service` until it closes. A connection upgrades
	/// at most once, so a second call keeps the first.
	pub(crate) fn mark_upgraded(&self, service: Option<Service>) {
		let mut upgraded = self.upgraded.lock();
		if upgraded.is_none() {
			let label = service.map_or("none", Service::label);
			*upgraded = Some(
				metrics::OPEN_WEBSOCKETS
					.with_label_values(&[label])
					.inc_guard(),
			);
		}
	}
}

/// An upgrade request's handshake in flight. Dropping it settles the handshake.
pub(crate) struct UpgradeHandshake {
	lifecycle: Option<Arc<ConnectionLifecycle>>,
}

impl UpgradeHandshake {
	/// Keeps the handshake in flight for the rest of the connection when the router answered
	/// with `101`. Hyper has not written the response yet, and once it has, it hands the
	/// connection's IO to the upgraded socket, which ends the served connection, so the
	/// handshake never needs settling.
	pub(crate) fn switched(mut self) {
		self.lifecycle = None;
	}
}

impl Drop for UpgradeHandshake {
	fn drop(&mut self) {
		let Some(lifecycle) = self.lifecycle.take() else {
			return;
		};
		if lifecycle.upgrade_handshakes.fetch_sub(1, Ordering::AcqRel) == 1 {
			lifecycle.upgrade_handshakes_settled.notify_waiters();
		}
	}
}

/// Starts the graceful shutdown of every client connection and waits for them to end. It
/// replaces hyper-util's `GracefulShutdown`, which signals every connection at once and cannot
/// hold one back until its upgrade handshake settles.
pub(crate) struct ConnectionDrain {
	/// `true` once the drain has started. Each connection holds a receiver until it ends, so
	/// the drain is done when no receiver is left.
	draining: watch::Sender<bool>,
}

impl ConnectionDrain {
	pub(crate) fn new() -> Self {
		let (draining, _) = watch::channel(false);
		Self { draining }
	}

	/// A receiver for one connection to pass to [`serve_until_drained`].
	pub(crate) fn watcher(&self) -> watch::Receiver<bool> {
		self.draining.subscribe()
	}

	/// Starts the drain and waits until every watched connection has ended. Callers bound the
	/// wait, because a connection ends only when its client finishes its request.
	pub(crate) async fn drain(&self) {
		self.draining.send_replace(true);
		self.draining.closed().await;
	}
}

/// Serves `conn` until it ends. Once the drain starts, or the drain is dropped without
/// starting, it waits for the connection's upgrade handshakes to settle and then starts the
/// connection's graceful shutdown, so hyper closes it after the request in flight. `drain` is
/// held until the connection ends, which is what [`ConnectionDrain::drain`] waits for.
pub(crate) async fn serve_until_drained<C: GracefulConnection>(
	conn: C,
	mut drain: watch::Receiver<bool>,
	lifecycle: &ConnectionLifecycle,
) -> Result<(), C::Error> {
	let mut conn = pin!(conn);
	let draining = async {
		// An error means the drain was dropped, which also ends the connection.
		let _ = drain.wait_for(|draining| *draining).await;
		lifecycle.upgrade_handshakes_settled().await;
	};
	let ended = rivet_env::select_biased!("a connection that already ended needs no shutdown",
		result = conn.as_mut() => Some(result),
		() = draining => None,
	);
	if let Some(result) = ended {
		return result;
	}

	conn.as_mut().graceful_shutdown();
	conn.await
}

/// A client connection that counts itself open until dropped.
pub(crate) struct TrackedConnection<T> {
	io: T,
	lifecycle: Arc<ConnectionLifecycle>,
	opened_at: Instant,
	_open: IntGaugeGuard,
}

impl<T> TrackedConnection<T> {
	pub(crate) fn new(io: T, lifecycle: Arc<ConnectionLifecycle>) -> Self {
		metrics::CONNECTIONS_TOTAL.inc();
		Self {
			io,
			lifecycle,
			#[allow(clippy::disallowed_methods, reason = "metrics use real time")]
			opened_at: Instant::now(),
			_open: metrics::OPEN_CONNECTIONS.inc_guard(),
		}
	}
}

impl<T> Drop for TrackedConnection<T> {
	fn drop(&mut self) {
		let upgraded = self.lifecycle.upgraded.lock().take();
		let kind = match upgraded {
			Some(_) => "websocket",
			None => "http",
		};
		metrics::CONNECTION_DURATION_SECONDS
			.with_label_values(&[kind])
			.observe(self.opened_at.elapsed().as_secs_f64());
	}
}

impl<T: AsyncRead + Unpin> AsyncRead for TrackedConnection<T> {
	fn poll_read(
		self: Pin<&mut Self>,
		cx: &mut Context<'_>,
		buf: &mut ReadBuf<'_>,
	) -> Poll<std::io::Result<()>> {
		Pin::new(&mut self.get_mut().io).poll_read(cx, buf)
	}
}

impl<T: AsyncWrite + Unpin> AsyncWrite for TrackedConnection<T> {
	fn poll_write(
		self: Pin<&mut Self>,
		cx: &mut Context<'_>,
		buf: &[u8],
	) -> Poll<std::io::Result<usize>> {
		Pin::new(&mut self.get_mut().io).poll_write(cx, buf)
	}

	fn poll_write_vectored(
		self: Pin<&mut Self>,
		cx: &mut Context<'_>,
		bufs: &[IoSlice<'_>],
	) -> Poll<std::io::Result<usize>> {
		Pin::new(&mut self.get_mut().io).poll_write_vectored(cx, bufs)
	}

	fn is_write_vectored(&self) -> bool {
		self.io.is_write_vectored()
	}

	fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
		Pin::new(&mut self.get_mut().io).poll_flush(cx)
	}

	fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
		Pin::new(&mut self.get_mut().io).poll_shutdown(cx)
	}
}

/// A bounded label for an error that ended a client connection.
pub(crate) fn error_label(error: &(dyn std::error::Error + 'static)) -> &'static str {
	let Some(error) = error.downcast_ref::<hyper::Error>() else {
		return "other";
	};
	if error.is_timeout() {
		"timeout"
	} else if error.is_incomplete_message() {
		"incomplete_message"
	} else if error.is_parse() || error.is_parse_status() {
		"parse"
	} else if error.is_canceled() {
		"canceled"
	} else if error.is_closed() {
		"closed"
	} else if error.is_user() {
		"user"
	} else {
		"io"
	}
}
