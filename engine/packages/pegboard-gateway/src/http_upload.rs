//! The caller's upload on an HTTP tunnel: forwarded to the actor under protocol credit, and,
//! once the actor no longer reads it, read and dropped within one bounded budget.
//!
//! Over HTTP/1.1, dropping an unread body closes the connection while the caller is still
//! sending, and a caller that writes its whole body first (as undici does) then fails even
//! though the answer was sent; servers read the rest first (RFC 9112 §9.6). Over HTTP/2,
//! dropping it resets only its stream after the answer, which conforming clients accept, so the
//! reading is not needed there but costs no more than the bytes the caller sends.
use std::sync::{Arc, Weak};
use std::time::Duration;

use anyhow::Result;
use axum::body::BodyDataStream;
use bytes::Bytes;
use futures_util::StreamExt;
use rivet_env::TaskScope;

use crate::metrics::GATEWAY_UNREAD_UPLOAD_DRAINS_TOTAL;

/// How long an upload may still be read after it becomes unwanted: after the actor cancels its
/// body, or after the response completes before the upload does.
pub(crate) const UNREAD_UPLOAD_DRAIN: Duration = Duration::from_secs(30);

/// How many bytes of an unwanted upload are read before the gateway stops.
pub(crate) const UNREAD_UPLOAD_DRAIN_BYTES: u64 = 256 * 1024 * 1024;

/// What reading an unwanted upload may still cost. One budget starts when the upload first
/// becomes unwanted and covers the reading inside the tunnel and after the response alike.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DrainBudget {
	pub(crate) deadline_boot_ms: u64,
	pub(crate) bytes: u64,
}

impl DrainBudget {
	pub(crate) fn start(clock: &dyn rivet_env::Clock, time: Duration, bytes: u64) -> Result<Self> {
		Ok(Self {
			deadline_boot_ms: rivet_env::deadline_after(clock, time)?,
			bytes,
		})
	}
}

/// How the reading of an unwanted upload ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DrainEnd {
	/// The caller finished sending.
	Finished,
	/// The upload failed, for example because the caller went away.
	Failed,
	/// The budget's time ran out; the body is dropped unread.
	ExhaustedTime,
	/// The budget's bytes ran out; the body is dropped unread.
	ExhaustedBytes,
	/// Nothing could own the drain, as during shutdown; the body is dropped unread.
	NotDrained,
}

impl DrainEnd {
	fn label(self) -> &'static str {
		match self {
			Self::Finished => "finished",
			Self::Failed => "failed",
			Self::ExhaustedTime => "exhausted_time",
			Self::ExhaustedBytes => "exhausted_bytes",
			Self::NotDrained => "not_drained",
		}
	}
}

pub(crate) fn record_drain(end: DrainEnd) {
	GATEWAY_UNREAD_UPLOAD_DRAINS_TOTAL
		.with_label_values(&[end.label()])
		.inc();
	if matches!(end, DrainEnd::ExhaustedTime | DrainEnd::ExhaustedBytes) {
		tracing::debug!(
			end = end.label(),
			"dropped an unread HTTP upload at its drain budget"
		);
	}
}

/// Reads one chunk of an unwanted upload and drops it. `None` while the caller is still
/// sending within the budget.
async fn discard_next(
	clock: &dyn rivet_env::Clock,
	upload: &mut BodyDataStream,
	budget: &mut DrainBudget,
) -> Option<DrainEnd> {
	match rivet_env::timeout_at(clock, budget.deadline_boot_ms, upload.next()).await {
		Err(_) => Some(DrainEnd::ExhaustedTime),
		Ok(None) => Some(DrainEnd::Finished),
		Ok(Some(Err(_))) => Some(DrainEnd::Failed),
		Ok(Some(Ok(bytes))) => {
			let length = bytes.len() as u64;
			if length >= budget.bytes {
				budget.bytes = 0;
				return Some(DrainEnd::ExhaustedBytes);
			}
			budget.bytes -= length;
			None
		}
	}
}

/// Reads and drops the rest of an upload the finished response no longer needs, within what is
/// left of its budget. Returns how the reading ended.
pub(crate) async fn drain_upload(
	clock: Arc<dyn rivet_env::Clock>,
	mut upload: BodyDataStream,
	mut budget: DrainBudget,
) -> DrainEnd {
	let end = loop {
		if let Some(end) = discard_next(clock.as_ref(), &mut upload, &mut budget).await {
			break end;
		}
	};
	record_drain(end);
	end
}

/// The owner of the drains that outlive their response: guard's HTTP task scope, which guard
/// cancels and joins at shutdown.
#[derive(Clone)]
pub struct UploadDrains(Weak<TaskScope>);

impl UploadDrains {
	pub fn new(tasks: Weak<TaskScope>) -> Self {
		Self(tasks)
	}

	/// Whether the drain was started; it is not once guard's scope is gone.
	pub(crate) fn spawn(
		&self,
		drain: impl std::future::Future<Output = DrainEnd> + Send + 'static,
	) -> bool {
		let Some(tasks) = self.0.upgrade() else {
			return false;
		};
		tasks.spawn(async move {
			drain.await;
		});
		true
	}
}

/// What the next upload poll produced.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Upload {
	/// A chunk to forward, or `None` once the caller finished sending.
	Chunk(Option<Bytes>),
	/// A chunk of an unwanted upload was read and dropped, or its reading ended.
	Discarded,
}

#[derive(Debug)]
enum State {
	Forwarding,
	/// The actor cancelled its body; the rest is read and dropped within the budget.
	Discarding(DrainBudget),
	/// The upload ended, or its unwanted remainder stopped being read.
	Done,
}

/// The caller's upload as the tunnel sees it.
pub(crate) struct UploadHalf {
	body: BodyDataStream,
	pending: Bytes,
	state: State,
}

impl UploadHalf {
	pub(crate) fn new(body: BodyDataStream) -> Self {
		Self {
			body,
			pending: Bytes::new(),
			state: State::Forwarding,
		}
	}

	/// The next step of the upload. Forwarding waits for `available` credit and for the envoy to
	/// take packets; an unwanted upload is read regardless, since nothing is forwarded.
	pub(crate) async fn next(
		&mut self,
		clock: &dyn rivet_env::Clock,
		available: u64,
		peer_input_closed: bool,
	) -> Result<Upload, axum::Error> {
		match &mut self.state {
			State::Done => std::future::pending().await,
			State::Discarding(budget) => {
				if let Some(end) = discard_next(clock, &mut self.body, budget).await {
					record_drain(end);
					self.stop_reading(end);
				}
				Ok(Upload::Discarded)
			}
			State::Forwarding => {
				if peer_input_closed || available == 0 {
					return std::future::pending().await;
				}
				if self.pending.is_empty() {
					match self.body.next().await {
						Some(bytes) => self.pending = bytes?,
						None => {
							self.state = State::Done;
							return Ok(Upload::Chunk(None));
						}
					}
				}
				let length = self.pending.len().min(64 * 1024).min(available as usize);
				Ok(Upload::Chunk(Some(self.pending.split_to(length))))
			}
		}
	}

	/// The actor cancelled its body: stop forwarding, and start the budget for reading the rest.
	pub(crate) fn cancel(&mut self, clock: &dyn rivet_env::Clock) -> Result<()> {
		let budget = DrainBudget::start(clock, UNREAD_UPLOAD_DRAIN, UNREAD_UPLOAD_DRAIN_BYTES)?;
		self.discard_within(budget);
		Ok(())
	}

	fn discard_within(&mut self, budget: DrainBudget) {
		if matches!(self.state, State::Forwarding) {
			self.pending = Bytes::new();
			self.state = State::Discarding(budget);
		}
	}

	/// The response completed. Returns the upload and what is left of its budget when the caller
	/// is still sending, so the rest is read after the response instead of being dropped.
	pub(crate) fn unwanted(
		self,
		clock: &dyn rivet_env::Clock,
	) -> Result<Option<(BodyDataStream, DrainBudget)>> {
		Ok(match self.state {
			State::Done => None,
			State::Discarding(budget) => Some((self.body, budget)),
			State::Forwarding => Some((
				self.body,
				DrainBudget::start(clock, UNREAD_UPLOAD_DRAIN, UNREAD_UPLOAD_DRAIN_BYTES)?,
			)),
		})
	}

	fn stop_reading(&mut self, end: DrainEnd) {
		if matches!(end, DrainEnd::ExhaustedTime | DrainEnd::ExhaustedBytes) {
			// Dropping the body ends the caller's upload.
			self.body = axum::body::Body::empty().into_data_stream();
		}
		self.state = State::Done;
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use axum::body::Body;
	use tokio::sync::mpsc;

	fn clock() -> rivet_env::TokioClock {
		rivet_env::TokioClock::new().unwrap()
	}

	/// An upload the test feeds chunk by chunk, and the sender that feeds it.
	fn upload() -> (mpsc::Sender<Result<Bytes, std::io::Error>>, UploadHalf) {
		let (tx, mut rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(16);
		let stream = futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx));
		(
			tx,
			UploadHalf::new(Body::from_stream(stream).into_data_stream()),
		)
	}

	fn budget(clock: &dyn rivet_env::Clock, time: Duration, bytes: u64) -> DrainBudget {
		DrainBudget::start(clock, time, bytes).unwrap()
	}

	#[tokio::test]
	async fn after_a_cancel_later_chunks_are_read_and_none_forwarded() {
		let clock = clock();
		let (tx, mut half) = upload();
		tx.send(Ok(Bytes::from_static(b"forwarded"))).await.unwrap();
		assert_eq!(
			half.next(&clock, 1024, false).await.unwrap(),
			Upload::Chunk(Some(Bytes::from_static(b"forwarded")))
		);

		half.discard_within(budget(&clock, Duration::from_secs(5), 1024));
		for chunk in [&b"dropped one"[..], b"dropped two", b"dropped three"] {
			tx.send(Ok(Bytes::copy_from_slice(chunk))).await.unwrap();
			// Read even with no credit and the envoy gone: nothing is forwarded.
			assert_eq!(half.next(&clock, 0, true).await.unwrap(), Upload::Discarded);
		}
		assert_eq!(tx.capacity(), 16, "every dropped chunk was read");
		let State::Discarding(left) = half.state else {
			panic!("still discarding");
		};
		assert_eq!(left.bytes, 1024 - 11 - 11 - 13);
	}

	#[tokio::test]
	async fn a_response_that_finishes_first_hands_over_the_upload_with_a_fresh_budget() {
		let clock = clock();
		let (_tx, half) = upload();
		let (_, handed) = half
			.unwanted(&clock)
			.unwrap()
			.expect("the caller is still sending");
		assert_eq!(handed.bytes, UNREAD_UPLOAD_DRAIN_BYTES);
	}

	#[tokio::test]
	async fn a_finished_upload_is_not_handed_over() {
		let clock = clock();
		let (tx, mut half) = upload();
		drop(tx);
		assert_eq!(
			half.next(&clock, 1024, false).await.unwrap(),
			Upload::Chunk(None)
		);
		assert!(half.unwanted(&clock).unwrap().is_none());
	}

	#[tokio::test]
	async fn the_budget_covers_reading_before_and_after_the_response() {
		let clock = clock();
		let (tx, mut half) = upload();
		let started = budget(&clock, Duration::from_secs(5), 25);
		half.discard_within(started);
		tx.send(Ok(Bytes::from(vec![0u8; 10]))).await.unwrap();
		assert_eq!(
			half.next(&clock, 0, false).await.unwrap(),
			Upload::Discarded
		);

		// The response completes: the rest of the same budget goes with the upload.
		let (body, left) = half.unwanted(&clock).unwrap().expect("still sending");
		assert_eq!(left.deadline_boot_ms, started.deadline_boot_ms);
		assert_eq!(left.bytes, 15);
		for _ in 0..2 {
			tx.send(Ok(Bytes::from(vec![0u8; 10]))).await.unwrap();
		}
		let end = drain_upload(Arc::new(clock), body, left).await;
		assert_eq!(
			end,
			DrainEnd::ExhaustedBytes,
			"10 before and 15 after the response, of 25"
		);
	}

	#[tokio::test]
	async fn the_budget_time_ends_the_reading_and_drops_the_body() {
		let clock = clock();
		let (tx, mut half) = upload();
		half.discard_within(budget(&clock, Duration::from_millis(30), u64::MAX));
		assert_eq!(
			half.next(&clock, 0, false).await.unwrap(),
			Upload::Discarded
		);
		assert!(matches!(half.state, State::Done));
		assert!(tx.is_closed(), "the body was dropped");
	}

	#[tokio::test]
	async fn an_upload_error_while_discarding_is_not_an_error() {
		let clock = clock();
		let (tx, mut half) = upload();
		half.discard_within(budget(&clock, Duration::from_secs(5), u64::MAX));
		tx.send(Err(std::io::Error::other("caller went away")))
			.await
			.unwrap();
		assert_eq!(
			half.next(&clock, 0, false).await.unwrap(),
			Upload::Discarded
		);
		assert!(half.unwanted(&clock).unwrap().is_none());

		let (tx, body) = {
			let (tx, half) = upload();
			(tx, half.body)
		};
		tx.send(Err(std::io::Error::other("caller went away")))
			.await
			.unwrap();
		let end = drain_upload(
			Arc::new(clock.clone()),
			body,
			budget(&clock, Duration::from_secs(5), u64::MAX),
		)
		.await;
		assert_eq!(end, DrainEnd::Failed);
	}

	#[tokio::test]
	async fn a_drain_needs_guards_scope() {
		let env: Arc<dyn rivet_env::Env> = Arc::new(rivet_env::ProductionEnv::new().unwrap());
		let scope = Arc::new(env.task_scope());
		let drains = UploadDrains::new(Arc::downgrade(&scope));
		assert!(drains.spawn(async { DrainEnd::Finished }));
		scope.shutdown().await;
		drop(scope);
		assert!(!drains.spawn(async { DrainEnd::Finished }));
	}
}

/// A hyper server that answers before reading the request body, as a cancelling actor does, and
/// either drops the rest (the old behavior) or drains it, against a client still uploading.
#[cfg(test)]
mod transport_tests {
	use super::*;
	use axum::body::Body;
	use http_body_util::{BodyExt, StreamBody};
	use hyper::body::Frame;
	use hyper_util::rt::{TokioExecutor, TokioIo};

	#[derive(Clone, Copy)]
	enum Unread {
		Drop,
		Drain,
	}

	async fn serve(unread: Unread) -> std::net::SocketAddr {
		let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
		let address = listener.local_addr().unwrap();
		tokio::spawn(async move {
			loop {
				let Ok((stream, _)) = listener.accept().await else {
					return;
				};
				tokio::spawn(async move {
					let service = hyper::service::service_fn(
						move |request: http::Request<hyper::body::Incoming>| async move {
							let mut body = Body::new(request.into_body()).into_data_stream();
							// The upload has started when the answer goes.
							let _ = body.next().await;
							match unread {
								Unread::Drop => drop(body),
								Unread::Drain => {
									let clock: Arc<dyn rivet_env::Clock> =
										Arc::new(rivet_env::TokioClock::new().unwrap());
									let budget = DrainBudget::start(
										clock.as_ref(),
										UNREAD_UPLOAD_DRAIN,
										UNREAD_UPLOAD_DRAIN_BYTES,
									)
									.unwrap();
									tokio::spawn(drain_upload(clock, body, budget));
								}
							}
							Ok::<_, std::convert::Infallible>(http::Response::new(Body::from(
								"cancelled\n",
							)))
						},
					);
					let _ = hyper_util::server::conn::auto::Builder::new(TokioExecutor::new())
						.serve_connection(TokioIo::new(stream), service)
						.await;
				});
			}
		});
		address
	}

	/// Sends `calls` uploads of 8 MiB, paced so each is still being sent when the answer comes.
	/// Returns how many got the whole answer.
	async fn answered(address: std::net::SocketAddr, http2: bool, calls: usize) -> usize {
		let client = hyper_util::client::legacy::Client::builder(TokioExecutor::new())
			.http2_only(http2)
			.build_http::<StreamBody<
				futures_util::stream::BoxStream<'static, Result<Frame<Bytes>, std::io::Error>>,
			>>();
		let mut ok = 0;
		for _ in 0..calls {
			let chunks = futures_util::stream::iter(0..128)
				.then(|_| async {
					tokio::time::sleep(Duration::from_millis(1)).await;
					Ok::<_, std::io::Error>(Frame::data(Bytes::from(vec![0u8; 64 * 1024])))
				})
				.boxed();
			let request = http::Request::post(format!("http://{address}/cancel"))
				.body(StreamBody::new(chunks))
				.unwrap();
			let answer = async {
				let response = client.request(request).await.ok()?;
				let body = response.into_body().collect().await.ok()?.to_bytes();
				(body == Bytes::from_static(b"cancelled\n")).then_some(())
			};
			if tokio::time::timeout(Duration::from_secs(20), answer)
				.await
				.ok()
				.flatten()
				.is_some()
			{
				ok += 1;
			}
		}
		ok
	}

	/// An HTTP/1.1 client that, like undici, writes its whole body before it reads the answer,
	/// and fails when the write fails. Returns whether it sent everything and got the answer.
	async fn write_then_read(address: std::net::SocketAddr) -> bool {
		use tokio::io::{AsyncReadExt, AsyncWriteExt};
		let size = 8 * 1024 * 1024;
		let Ok(mut stream) = tokio::net::TcpStream::connect(address).await else {
			return false;
		};
		let head = format!(
			"POST /cancel HTTP/1.1\r\nhost: test\r\ncontent-length: {size}\r\nconnection: close\r\n\r\n"
		);
		if stream.write_all(head.as_bytes()).await.is_err() {
			return false;
		}
		let chunk = vec![0u8; 64 * 1024];
		for _ in 0..size / chunk.len() {
			if stream.write_all(&chunk).await.is_err() {
				return false;
			}
		}
		let mut answer = Vec::new();
		if stream.read_to_end(&mut answer).await.is_err() {
			return false;
		}
		answer.ends_with(b"cancelled\n")
	}

	#[tokio::test(flavor = "multi_thread")]
	async fn over_http1_a_dropped_upload_fails_the_caller_and_a_drained_one_does_not() {
		let calls = 10;
		let (dropping, draining) = (serve(Unread::Drop).await, serve(Unread::Drain).await);
		let mut dropped = 0;
		let mut drained = 0;
		for _ in 0..calls {
			dropped += usize::from(write_then_read(dropping).await);
			drained += usize::from(write_then_read(draining).await);
		}
		eprintln!(
			"HTTP/1.1: {dropped}/{calls} answered when dropped, {drained}/{calls} when drained"
		);
		assert!(
			dropped < calls,
			"dropping the unread upload must fail some callers"
		);
		assert_eq!(drained, calls);
	}

	/// Over HTTP/2, dropping a request body resets only its stream after the answer, which a
	/// conforming client accepts; draining is harmless there.
	#[tokio::test(flavor = "multi_thread")]
	async fn over_http2_a_drained_upload_lets_every_answer_through() {
		let calls = 20;
		let dropped = answered(serve(Unread::Drop).await, true, calls).await;
		let drained = answered(serve(Unread::Drain).await, true, calls).await;
		eprintln!(
			"HTTP/2: {dropped}/{calls} answered when dropped, {drained}/{calls} when drained"
		);
		assert_eq!(dropped, calls);
		assert_eq!(drained, calls);
	}
}
