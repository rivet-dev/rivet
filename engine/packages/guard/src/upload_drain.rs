//! Lingering reads for request bodies a handler stopped reading.
//!
//! A handler may answer before reading its whole request body, as when an actor responds to an
//! upload early or a request is rejected before its body matters. Dropping such a body while the
//! client is still sending hurts the client:
//!
//! - On HTTP/1.1, hyper stops reading the socket, so the client stalls on a full TCP window, and
//!   closing the connection with unread bytes makes the kernel send a reset that can discard a
//!   response the client has not read yet.
//! - On HTTP/2, hyper resets the stream. DATA frames the client already sent then arrive for a
//!   stream h2 may have forgotten, and each one makes h2 send another reset that counts toward
//!   its per-connection limit. Reaching that limit closes the whole connection with GOAWAY,
//!   failing every request a proxy multiplexes onto it.
//!
//! Guard instead keeps reading and discarding such a body after its response, so the request
//! ends cleanly, within a deadline, a byte limit and a process-wide count.

use std::{
	pin::Pin,
	sync::{Arc, Weak},
	task::{Context, Poll, ready},
	time::Duration,
};

use axum::body::Body;
use hyper::{
	Request,
	body::{Body as _, Bytes, Frame, Incoming, SizeHint},
};
use rivet_env::{Clock, TaskScope, TimeoutError};
use rivet_metrics::{GaugeGuardExt, NearCapacityWarning};
use tokio::sync::Semaphore;

use crate::metrics;

/// Bounds on draining, from `guard.upload_drain_*` and `guard.upload_drains_capacity`.
pub(crate) struct DrainLimits {
	pub(crate) capacity: usize,
	pub(crate) timeout: Duration,
	pub(crate) max_bytes: u64,
}

/// Owns the drains of one guard listener. Drains run in the listener's connection task scope,
/// because each one belongs to the connection it reads, and guard's shutdown cancels them with
/// the connections.
pub(crate) struct UploadDrains {
	tasks: Weak<TaskScope>,
	clock: Arc<dyn Clock>,
	permits: Arc<Semaphore>,
	limits: DrainLimits,
	capacity_warning: NearCapacityWarning,
}

impl UploadDrains {
	pub(crate) fn new(
		clock: Arc<dyn Clock>,
		tasks: Weak<TaskScope>,
		limits: DrainLimits,
	) -> Arc<Self> {
		metrics::UPLOAD_DRAINS_CAPACITY.set(limits.capacity as i64);

		Arc::new(Self {
			tasks,
			clock,
			permits: Arc::new(Semaphore::new(limits.capacity)),
			limits,
			capacity_warning: NearCapacityWarning::new(),
		})
	}

	/// Converts a request for the router. A body that is not already complete is wrapped so
	/// that dropping it unread hands its remainder to a drain; a complete one is passed through
	/// as is.
	pub(crate) fn wrap(self: &Arc<Self>, request: Request<Incoming>) -> Request<Body> {
		let watch = !request.body().is_end_stream();
		request.map(|body| {
			if watch {
				Body::new(DrainOnDrop {
					body: Some(body),
					ended: false,
					drains: self.clone(),
				})
			} else {
				Body::new(body)
			}
		})
	}

	/// Starts draining `body` unless guard is shutting down or already at capacity. A refused
	/// body is dropped unread, which closes its HTTP/1.1 connection or resets its HTTP/2 stream
	/// once the response ends.
	fn start(&self, body: Incoming) {
		let Some(tasks) = self.tasks.upgrade() else {
			return;
		};

		let permit = self.permits.clone().try_acquire_owned();
		self.observe_usage();
		let Ok(permit) = permit else {
			metrics::UPLOAD_DRAINS_TOTAL
				.with_label_values(&[DrainResult::Refused.label()])
				.inc();
			return;
		};

		let clock = self.clock.clone();
		let timeout = self.limits.timeout;
		let max_bytes = self.limits.max_bytes;
		tasks.spawn(async move {
			let _permit = permit;
			let _gauge = metrics::UPLOAD_DRAINS.inc_guard();
			let result = drain(clock.as_ref(), timeout, max_bytes, body).await;
			metrics::UPLOAD_DRAINS_TOTAL
				.with_label_values(&[result.label()])
				.inc();
		});
	}

	/// Warns when the drains in progress near `guard.upload_drains_capacity`. Past the cap,
	/// unread uploads are dropped, which can reset clients still sending.
	fn observe_usage(&self) {
		let capacity = self.limits.capacity as u64;
		let used = capacity.saturating_sub(self.permits.available_permits() as u64);
		let now_ms = || self.clock.observe().ok().map(|now| now.boot_ms);
		if let Some(episode) = self.capacity_warning.observe(used, capacity, now_ms) {
			tracing::warn!(
				used,
				capacity,
				suppressed_episodes = episode.suppressed_episodes,
				"guard upload drains near capacity; unread uploads past it are dropped, which can reset clients still sending; raise guard.upload_drains_capacity"
			);
		}
	}
}

/// How guard handled an unread upload, as `guard_upload_drains_total` labels it.
#[derive(Clone, Copy, Debug)]
enum DrainResult {
	/// The client finished sending.
	Complete,
	/// The client sent more than `guard.upload_drain_max_bytes`.
	ByteLimit,
	/// The client was still sending at `guard.upload_drain_timeout_ms`.
	Deadline,
	/// The client's connection or stream failed, or the drain could not arm its deadline.
	Error,
	/// Guard was at `guard.upload_drains_capacity` and dropped the body unread.
	Refused,
}

impl DrainResult {
	fn label(self) -> &'static str {
		match self {
			Self::Complete => "complete",
			Self::ByteLimit => "byte_limit",
			Self::Deadline => "deadline",
			Self::Error => "error",
			Self::Refused => "refused",
		}
	}
}

/// Reads and discards `body` until it ends, `max_bytes` have been read or `timeout` passes, and
/// returns how it ended. Giving up drops the body, so hyper closes the HTTP/1.1 connection or
/// resets the HTTP/2 stream.
async fn drain(
	clock: &dyn Clock,
	timeout: Duration,
	max_bytes: u64,
	mut body: Incoming,
) -> DrainResult {
	let reading = async {
		let mut drained = 0u64;
		loop {
			let frame = std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await;
			match frame {
				None => return DrainResult::Complete,
				Some(Err(error)) => {
					tracing::debug!(%error, "client connection or stream failed while guard drained its unread upload");
					return DrainResult::Error;
				}
				Some(Ok(frame)) => {
					let length = frame.data_ref().map_or(0, |data| data.len() as u64);
					metrics::UPLOAD_DRAIN_BYTES_TOTAL.inc_by(length);
					drained = drained.saturating_add(length);
					if drained > max_bytes {
						tracing::debug!(
							max_bytes,
							"client kept uploading past guard.upload_drain_max_bytes; dropping its request body"
						);
						return DrainResult::ByteLimit;
					}
				}
			}
		}
	};

	match rivet_env::timeout(clock, timeout, reading).await {
		Ok(result) => result,
		Err(TimeoutError::Elapsed) => {
			tracing::debug!(
				timeout_ms = timeout.as_millis() as u64,
				"client kept uploading past guard.upload_drain_timeout_ms; dropping its request body"
			);
			DrainResult::Deadline
		}
		Err(TimeoutError::Clock(error)) => {
			tracing::warn!(%error, "guard could not arm an upload drain deadline; dropping the request body");
			DrainResult::Error
		}
	}
}

/// A request body that hands its unread remainder to [`UploadDrains`] when dropped.
struct DrainOnDrop {
	/// Taken only in `Drop`.
	body: Option<Incoming>,
	/// Whether the body reached its end or failed, so nothing is left to drain.
	ended: bool,
	drains: Arc<UploadDrains>,
}

impl hyper::body::Body for DrainOnDrop {
	type Data = Bytes;
	type Error = hyper::Error;

	fn poll_frame(
		mut self: Pin<&mut Self>,
		cx: &mut Context<'_>,
	) -> Poll<Option<Result<Frame<Bytes>, hyper::Error>>> {
		let this = &mut *self;
		let Some(body) = this.body.as_mut() else {
			return Poll::Ready(None);
		};

		let frame = ready!(Pin::new(body).poll_frame(cx));
		if !matches!(frame, Some(Ok(_))) {
			this.ended = true;
		}
		Poll::Ready(frame)
	}

	fn is_end_stream(&self) -> bool {
		self.ended || self.body.as_ref().is_none_or(Incoming::is_end_stream)
	}

	fn size_hint(&self) -> SizeHint {
		match &self.body {
			Some(body) => body.size_hint(),
			None => SizeHint::with_exact(0),
		}
	}
}

impl Drop for DrainOnDrop {
	fn drop(&mut self) {
		let Some(body) = self.body.take() else {
			return;
		};
		if self.ended || body.is_end_stream() {
			return;
		}
		self.drains.start(body);
	}
}
