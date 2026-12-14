//! Tracks a client connection for its whole lifetime. Hyper keeps a connection's IO inside the
//! socket it hands out on an upgrade, so the wrapper here lives until the router that took over
//! a WebSocket drops it, without the router carrying anything.

use rivet_guard_core::Service;
use rivet_metrics::{GaugeGuardExt, IntGaugeGuard};
use std::{
	io::IoSlice,
	pin::Pin,
	sync::Arc,
	task::{Context, Poll},
	time::Instant,
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

use crate::metrics;

/// State a connection shares with the requests it serves.
#[derive(Default)]
pub(crate) struct ConnectionLifecycle {
	/// Held from the upgrade response until the connection closes. The lock is synchronous
	/// because the connection's `Drop` takes it, and it is only taken on an upgrade and on drop.
	upgraded: parking_lot::Mutex<Option<IntGaugeGuard>>,
}

impl ConnectionLifecycle {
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
