//! Bounded HTTP duplex forwarding; response ownership cancels unfinished actor work.
use anyhow::{Context, Result, anyhow, bail, ensure};
use axum::{body::Body, response::Response};
use bytes::Bytes;
use futures_util::StreamExt;
use rivet_envoy_protocol as protocol;
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot, watch};
use universalpubsub::{DuplexStream, PacketSender};
use vbare::Versioned;

/// The request and response bodies advance independently under protocol byte credit.
/// Keeping the task scope in the response body ties cancellation to the HTTP client. Every
/// message of the tunnel is encoded at `version`, the one the envoy's host worker reads.
///
/// `parked` marks a stream a route handle parked on the envoy connection with `ToEnvoyRouteBind`.
/// The connection answers such a stream `ToRivetRouteClosed` when it closed it before taking the
/// request, which answers the same retryable refusal as an actor that refused admission.
pub async fn proxy(
	env: &Arc<dyn rivet_env::Env>,
	version: u16,
	stream: DuplexStream,
	parked: bool,
	body: Body,
	message_id: protocol::MessageId,
	start: protocol::ToEnvoyRequestStart,
) -> Result<Response> {
	let scope = Arc::new(env.task_scope());

	let (headers_tx, headers_rx) = oneshot::channel();
	let (body_tx, body_rx) = mpsc::channel(8);
	let (consumed_tx, consumed_rx) = watch::channel(0u64);

	let clock = env.clock();
	scope.spawn(async move {
		let mut headers = Some(headers_tx);
		let result = forward(
			clock.as_ref(),
			version,
			stream,
			parked,
			body,
			message_id,
			start,
			&mut headers,
			&body_tx,
			consumed_rx,
		)
		.await;

		if let Err(error) = result {
			if let Some(headers) = headers.take() {
				let _ = headers.send(Err(error));
			} else {
				// The client only sees a truncated body, so the cause is logged here.
				tracing::warn!(
					?error,
					"actor HTTP response failed after its headers; the client sees a truncated body"
				);
				let _ = body_tx.send(Err(error)).await;
			}
		}
	});

	let head = headers_rx
		.await
		.context("HTTP tunnel stopped before response headers")??;
	let start = match head {
		ResponseHead::Start(start) => start,
		ResponseHead::Unclaimed => {
			drop(scope);
			return actor_stopped_while_waiting();
		}
		ResponseHead::OutcomeUnknown => {
			// The actor received the request and then stopped, or its envoy connection ended,
			// before it answered. It may have run the request, so the caller must not send it
			// again: unlike an admission refusal, this is not retried.
			drop(scope);
			return Err(RequestOutcomeUnknown.build());
		}
	};
	if let Some(response) = admission_rejection(&start)? {
		// The actor did not admit the request. Drop the upload/response owner and
		// let the caller re-resolve its actor and replay its own retained body.
		drop(scope);
		return Ok(response);
	}
	// The actor chose this status, so guard does not count an actor's 5xx as the engine's.
	let mut response = http::Response::builder()
		.status(start.status)
		.extension(rivet_guard_core::ResponseSource::Actor);
	let connection_headers: Vec<_> = start
		.headers
		.iter()
		.filter(|(name, _)| name.eq_ignore_ascii_case("connection"))
		.flat_map(|(_, value)| {
			value
				.split(',')
				.map(|name| name.trim().to_ascii_lowercase())
		})
		.collect();

	for (name, value) in start.headers {
		// Hyper owns HTTP framing on this hop. Runtime responses may echo the
		// incoming request headers, including its transfer encoding.
		if matches!(
			name.to_ascii_lowercase().as_str(),
			"connection"
				| "keep-alive"
				| "proxy-connection"
				| "transfer-encoding"
				| "te" | "trailer"
				| "upgrade"
		) || connection_headers
			.iter()
			.any(|header| name.eq_ignore_ascii_case(header))
		{
			continue;
		}
		response = response.header(name.as_str(), value.as_str());
	}

	let body = futures_util::stream::try_unfold(
		(body_rx, consumed_tx, 0u64, scope),
		|(mut receiver, credit, mut consumed, scope)| async move {
			let Some(bytes) = receiver.recv().await else {
				return Ok(None);
			};
			let bytes = bytes?;
			consumed = consumed
				.checked_add(bytes.len() as u64)
				.context("response byte count overflow")?;
			credit.send_replace(consumed);
			anyhow::Ok(Some((bytes, (receiver, credit, consumed, scope))))
		},
	);

	Ok(response.body(Body::from_stream(body))?)
}

/// What the actor answered before any response body.
enum ResponseHead {
	Start(protocol::ToRivetResponseStart),
	/// The actor received the request, then its epoch stopped or its envoy connection ended
	/// before it sent response headers.
	OutcomeUnknown,
	/// The envoy connection closed a parked stream before it took the request.
	Unclaimed,
}

/// A request the actor received but never answered, because its epoch stopped or its envoy
/// connection ended first. The actor may have run it, so neither the gateway nor the client sends
/// it again; a request the actor never received is refused retryably instead.
#[derive(Debug, serde::Serialize, rivet_error::RivetError)]
#[error(
	"guard",
	"request_outcome_unknown",
	"The actor received the request but stopped or disconnected before answering, so it may have run; it is not retried."
)]
struct RequestOutcomeUnknown;

/// An actor aborted its HTTP response. Its kind and detail say why.
#[derive(Debug)]
struct ResponseAborted {
	kind: protocol::HttpStreamAbortReasonKind,
	detail: Option<vbare::Str>,
}

impl std::fmt::Display for ResponseAborted {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(
			f,
			"actor response aborted: kind {:?}, detail {:?}",
			self.kind, self.detail
		)
	}
}

impl std::error::Error for ResponseAborted {}

/// Answers the caller that the envoy connection closed its parked stream before it took the
/// request; see [`proxy`].
fn unclaimed(headers: &mut Option<oneshot::Sender<Result<ResponseHead>>>) -> Result<()> {
	tracing::debug!(
		"node connection closed a parked route stream before taking the request; refusing it retryably"
	);
	headers
		.take()
		.context("parked stream ended after response headers")?
		.send(Ok(ResponseHead::Unclaimed))
		.map_err(|_| anyhow!("HTTP caller disconnected"))?;
	Ok(())
}

/// Whether an abort is pegboard-envoy reporting that a request it had sent to the actor lost its
/// actor: the actor's epoch stopped, or the envoy connection carrying the request ended. Either
/// way the actor may have run the request.
fn lost_after_send(reason: &protocol::HttpStreamAbortReason) -> bool {
	let detail_matches = matches!(
		reason.detail.as_deref(),
		Some(
			pegboard::envoy_check::ACTOR_STOPPED_DETAIL
				| pegboard::envoy_check::CONNECTION_ENDED_DETAIL
		)
	);
	matches!(reason.kind, protocol::HttpStreamAbortReasonKind::Cancelled) && detail_matches
}

async fn forward(
	clock: &dyn rivet_env::Clock,
	version: u16,
	stream: DuplexStream,
	parked: bool,
	body: Body,
	mut identity: protocol::MessageId,
	start: protocol::ToEnvoyRequestStart,
	headers: &mut Option<oneshot::Sender<Result<ResponseHead>>>,
	output: &mpsc::Sender<Result<Bytes>>,
	mut response_consumed: watch::Receiver<u64>,
) -> Result<()> {
	let (mut sender, mut receiver) = stream.split();

	let sent_start = send(
		&mut sender,
		&mut identity,
		version,
		protocol::ToEnvoyTunnelMessageKind::ToEnvoyRequestStart(start),
	)
	.await;
	// A parked stream whose connection stopped taking packets never delivered the request.
	if parked && peer_closed_input(sent_start)? {
		return unclaimed(headers);
	}
	let mut replied = false;

	let mut upload = body.into_data_stream();
	let mut pending = Bytes::new();
	let mut uploading = true;
	let mut sent = 0u64;
	let mut consumed = 0u64;
	// The envoy closes its input as soon as it has sent the final response chunk, which can
	// reach us after a credit update or upload chunk we try to send it. Once the envoy stops
	// taking packets, stop sending and keep draining the response until it completes.
	let mut peer_input_closed = false;
	loop {
		let available = protocol::HTTP_STREAM_INITIAL_WINDOW_BYTES - (sent - consumed);

		let credit_changed = async {
			if peer_input_closed {
				return std::future::pending().await;
			}
			response_consumed.changed().await
		};

		// Split frames into bounded protocol packets; do not poll upstream without credit.
		let next_upload = async {
			if peer_input_closed || !uploading || available == 0 {
				return std::future::pending().await;
			}

			if pending.is_empty() {
				match upload.next().await {
					Some(bytes) => pending = bytes?,
					None => return Ok::<_, axum::Error>(None),
				}
			}

			let length = pending.len().min(64 * 1024).min(available as usize);

			Ok(Some(pending.split_to(length)))
		};

		rivet_env::select_biased!("actor cancellation and response credit precede additional upload bytes",
			message = receiver.recv() => {
				let bytes = message?.context("actor HTTP tunnel ended before the response completed")?;

				// Decoding shares the packet, so response bodies reach the client without a copy.
				let message = match protocol::versioned::ToRivet::decode(bytes)? {
					protocol::ToRivet::ToRivetTunnelMessage(message) => message,
					protocol::ToRivet::ToRivetRouteClosed if parked && !replied => {
						return unclaimed(headers);
					}
					_ => bail!("unexpected tunnel response"),
				};
				replied = true;

				ensure!(
					message.message_id.gateway_id == identity.gateway_id &&
						message.message_id.request_id == identity.request_id,
					"HTTP response identity changed"
				);

				match message.message_kind {
					protocol::ToRivetTunnelMessageKind::ToRivetRequestBodyWindowUpdate(update) => {
						ensure!(
							update.consumed_bytes >= consumed &&
							update.consumed_bytes <= sent,
							"invalid request body credit"
						);
						consumed = update.consumed_bytes;
					}
					protocol::ToRivetTunnelMessageKind::ToRivetRequestBodyCancel => {
						uploading = false;
						pending = Bytes::new();
						// Dropping upstream is independent of the actor response lifetime. Guard
						// keeps reading and discarding what the client still sends.
						upload = Body::empty().into_data_stream();
					}
					protocol::ToRivetTunnelMessageKind::ToRivetResponseStart(mut start) => {
						let bytes = start.body.take();
						let finished = !start.stream;
						headers.take().context("duplicate HTTP response headers")?.send(Ok(ResponseHead::Start(start))).map_err(|_| anyhow!("HTTP caller disconnected"))?;

						if let Some(bytes) = bytes {
							output.send(Ok(Bytes::from(bytes))).await?;
						}
						if finished {
							finish_after_response(clock, sender).await;
							return Ok(());
						}
					}
					protocol::ToRivetTunnelMessageKind::ToRivetResponseChunk(chunk) => {
						ensure!(headers.is_none(), "HTTP body preceded response headers");

						if !chunk.body.is_empty() {
							output.send(Ok(Bytes::from(chunk.body))).await?;
						}

						if chunk.finish {
							finish_after_response(clock, sender).await;
							return Ok(());
						}
					}
					protocol::ToRivetTunnelMessageKind::ToRivetResponseAbort(abort) => {
						if lost_after_send(&abort.reason) && let Some(headers) = headers.take() {
							tracing::debug!(detail = ?abort.reason.detail, "actor lost a request before its HTTP response headers; its outcome is unknown");
							headers.send(Ok(ResponseHead::OutcomeUnknown)).map_err(|_| anyhow!("HTTP caller disconnected"))?;
							return Ok(());
						}
						return Err(ResponseAborted {
							kind: abort.reason.kind,
							detail: abort.reason.detail,
						}
						.into());
					}
					_ => bail!("unexpected HTTP tunnel message"),
				}
			},
			changed = credit_changed => {
				changed.context("HTTP response client disconnected")?;

				let consumed_bytes = *response_consumed.borrow_and_update();

				let result = send(
					&mut sender,
					&mut identity,
					version,
					protocol::ToEnvoyTunnelMessageKind::ToEnvoyResponseBodyWindowUpdate(
						protocol::ToEnvoyResponseBodyWindowUpdate {
							consumed_bytes,
						}
					)
				).await;
				peer_input_closed = peer_closed_input(result)?;
			},
			bytes = next_upload => {
				let bytes = bytes?;
				let finish = bytes.is_none();
				let bytes = bytes.unwrap_or_default();
				sent = sent.checked_add(bytes.len() as u64).context("request byte count overflow")?;

				let result = send(
					&mut sender,
					&mut identity,
					version,
					protocol::ToEnvoyTunnelMessageKind::ToEnvoyRequestChunk(
						protocol::ToEnvoyRequestChunk {
							body: bytes, finish
						}
					)
				).await;
				peer_input_closed = peer_closed_input(result)?;

				if finish {
					uploading = false;
				}
			},
		);
	}
}

/// Reports whether a send found the envoy's input closed. The envoy closes it right after
/// its final response chunk, so that is not a failure while the response is still arriving;
/// the receive side decides whether the response completed. Other send errors are fatal.
fn peer_closed_input(result: Result<()>) -> Result<bool> {
	let Err(error) = result else {
		return Ok(false);
	};
	let extracted = rivet_error::RivetError::extract(&error);
	if extracted.group() != "ups" || extracted.code() != "consumer_closed" {
		return Err(error);
	}

	tracing::debug!(%error, "HTTP tunnel peer stopped taking packets; draining the response");
	Ok(true)
}

/// Sends one tunnel message to pegboard-envoy over UPS, encoded at `version`; see
/// `pegboard::envoy_protocol`.
async fn send(
	sender: &mut PacketSender,
	identity: &mut protocol::MessageId,
	version: u16,
	kind: protocol::ToEnvoyTunnelMessageKind,
) -> Result<()> {
	let msg = protocol::versioned::ToEnvoy::serialize_with_embedded_version(
		&protocol::ToEnvoy::ToEnvoyTunnelMessage(protocol::ToEnvoyTunnelMessage {
			message_id: identity.clone(),
			message_kind: kind,
		}),
		version,
	)?;

	sender.send(msg).await?;

	identity.message_index = identity.message_index.wrapping_add(1);
	Ok(())
}

/// Only the response's `refusal` field proves rejection before application admission. The envoy
/// client and pegboard-envoy set it, and the actor's own response cannot, whatever its status and
/// headers. Transport failure or an ordinary application error gives no such proof.
fn admission_rejection(start: &protocol::ToRivetResponseStart) -> Result<Option<Response>> {
	if start.refusal.is_none() {
		return Ok(None);
	}
	Ok(Some(actor_stopped_while_waiting()?))
}

/// The retryable refusal for a request the actor never admitted: the client re-resolves the
/// actor and replays the request.
fn actor_stopped_while_waiting() -> Result<Response> {
	Ok(http::Response::builder()
		.status(http::StatusCode::SERVICE_UNAVAILABLE)
		.header(http::header::CONTENT_TYPE, "application/json")
		.header("x-rivet-error", "guard.actor_stopped_while_waiting")
		.body(Body::from(serde_json::to_vec(&serde_json::json!({
			"group": "guard",
			"code": "actor_stopped_while_waiting",
			"message": "Actor stopped before accepting the request."
		}))?))?)
}

/// How long a complete response waits to finish its upload half before the final bytes go to
/// the HTTP caller anyway. A healthy envoy takes the terminal packet at once; a stalled envoy
/// must not hold a finished response for the whole stream deadline.
const RESPONSE_FINISH_GRACE: std::time::Duration = std::time::Duration::from_millis(250);

/// Ends the upload half once the actor's response is complete, within
/// [`RESPONSE_FINISH_GRACE`]. The envoy closes its side of the stream as soon as it forwards the
/// final response, so finishing may find the peer already gone; the client has its whole
/// response either way, so that is not an error.
async fn finish_after_response(clock: &dyn rivet_env::Clock, sender: PacketSender) {
	match rivet_env::timeout(clock, RESPONSE_FINISH_GRACE, sender.finish()).await {
		Ok(Ok(())) => {}
		Ok(Err(error)) => {
			tracing::debug!(%error, "HTTP tunnel peer closed before the upload finished");
		}
		Err(_) => {
			tracing::debug!("HTTP tunnel peer did not take the upload finish in time");
		}
	}
}
