//! Bounded WebSocket forwarding tied to one admitted actor generation and UPS stream.
use crate::websocket_drain::{
	SERVICE_RESTART_CLOSE_CODE, SERVICE_RESTART_CLOSE_REASON, UPSTREAM_SHUTDOWN_CLOSE_CODE,
	UPSTREAM_SHUTDOWN_CLOSE_REASON, WebSocketDrainHandle,
};
use anyhow::{Context, Result, bail, ensure};
use futures_util::{Sink, SinkExt, StreamExt};
use rivet_env::capabilities::websocket::{CloseFrame, Message, WebSocket};
use rivet_env::{Clock, ClockError};
use rivet_envoy_protocol as p;
use std::sync::Arc;
use universalpubsub::{DuplexStream, PacketReceiver, PacketSender};
use vbare::Versioned;

/// Whichever peer has made progress, the keepalive interval, or this connection's staggered
/// shutdown drain deadline; the loop owns both directions' ordering.
enum Input {
	Drain(Result<(), ClockError>),
	Actor(Result<Option<bytes::Bytes>>),
	Client(Option<Result<Message, axum::Error>>),
	Keepalive(Result<u64, ClockError>),
}

/// How the actor answered a WebSocket open.
pub(crate) enum OpenReply {
	Accepted {
		can_hibernate: bool,
	},
	Closed(p::ToRivetWebSocketClose),
	/// The actor's host refused the open before admission again after it was opened once more.
	/// The client may retry, so it gets a retryable close instead of the host's internal reason.
	Refused,
}

/// Whether the actor's host refused the open before the actor admitted it, so the same open
/// may succeed against the actor once it runs. Only the close's `refusal` field says so; a close
/// reason the actor chose never does.
pub(crate) fn refused_before_admission(close: &p::ToRivetWebSocketClose) -> bool {
	close.refusal.is_some()
}

/// Sends the open and waits for the actor's answer. The actor sends nothing else before it.
async fn open_actor(
	sender: &mut PacketSender,
	receiver: &mut PacketReceiver,
	identity: &mut p::MessageId,
	version: u16,
	open: p::ToEnvoyWebSocketOpen,
) -> Result<OpenReply> {
	send(
		sender,
		identity,
		version,
		p::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketOpen(open),
	)
	.await?;
	let bytes = receiver
		.recv()
		.await?
		.context("actor WebSocket tunnel ended before the open was answered")?;
	let message = decode_reply(bytes, identity)?;
	match message {
		p::ToRivetTunnelMessageKind::ToRivetWebSocketOpen(open) => Ok(OpenReply::Accepted {
			can_hibernate: open.can_hibernate,
		}),
		p::ToRivetTunnelMessageKind::ToRivetWebSocketClose(close) => Ok(OpenReply::Closed(close)),
		_ => bail!("WebSocket open answered with another message"),
	}
}

/// Decodes one actor reply on the tunnel of `identity`.
fn decode_reply(
	bytes: bytes::Bytes,
	identity: &p::MessageId,
) -> Result<p::ToRivetTunnelMessageKind> {
	// Decoding shares the packet, so message data reaches the client without a copy.
	let p::ToRivet::ToRivetTunnelMessage(message) = p::versioned::ToRivet::decode(bytes)? else {
		bail!("unexpected WebSocket tunnel response");
	};
	ensure!(
		message.message_id.gateway_id == identity.gateway_id
			&& message.message_id.request_id == identity.request_id,
		"WebSocket response identity changed"
	);
	Ok(message.message_kind)
}

/// The actor side of a WebSocket once the actor answered its open.
pub(crate) struct Tunnel {
	/// The envoy protocol version of every message to the actor's host on this tunnel.
	pub(crate) version: u16,
	pub(crate) sender: PacketSender,
	pub(crate) receiver: PacketReceiver,
	pub(crate) identity: p::MessageId,
	pub(crate) reply: OpenReply,
}

/// Opens the actor side of a WebSocket. An open the actor's host refuses before admission, as
/// when a pipelined open arrives ahead of the actor's start, is sent once more on the stream
/// `reopen` acquires after the actor runs; a second refusal is the answer. Ordered UPS lanes do
/// not prevent the first refusal, because the start reaches the Envoy from the pegboard executor
/// while the open travels on this gateway's stream. Messages to the actor's host are encoded at
/// the version `version_of` gives for the stream they travel on, fixed when it opens; see
/// `pegboard::envoy_protocol`.
pub(crate) async fn open_tunnel<VersionOf, Reopen, ReopenFut>(
	stream: DuplexStream,
	version_of: VersionOf,
	mut identity: p::MessageId,
	open: p::ToEnvoyWebSocketOpen,
	reopen: Reopen,
) -> Result<Tunnel>
where
	VersionOf: Fn(&DuplexStream) -> u16,
	Reopen: FnOnce() -> ReopenFut,
	ReopenFut:
		std::future::Future<Output = Result<(DuplexStream, p::MessageId, p::ToEnvoyWebSocketOpen)>>,
{
	let mut version = version_of(&stream);
	let (mut sender, mut receiver) = stream.split();
	let mut reply = open_actor(&mut sender, &mut receiver, &mut identity, version, open).await?;
	if let OpenReply::Closed(close) = &reply
		&& refused_before_admission(close)
	{
		tracing::debug!(
			reason = ?close.reason,
			"actor refused a WebSocket open before admission; opening it again once the actor runs"
		);
		if let Err(error) = sender.finish().await {
			tracing::debug!(%error, "refused WebSocket tunnel peer already closed");
		}
		let (stream, next_identity, open) = reopen().await?;
		version = version_of(&stream);
		(sender, receiver) = stream.split();
		identity = next_identity;
		reply = open_actor(&mut sender, &mut receiver, &mut identity, version, open).await?;
		if let OpenReply::Closed(close) = &reply
			&& refused_before_admission(close)
		{
			tracing::debug!(
				reason = ?close.reason,
				"actor refused a WebSocket open before admission twice; the client retries it"
			);
			reply = OpenReply::Refused;
		}
	}
	Ok(Tunnel {
		version,
		sender,
		receiver,
		identity,
		reply,
	})
}

/// Forward an upgraded socket until either peer closes. Hibernatable connections
/// acknowledge durable admission; ordinary connections use transport backpressure.
///
/// The client socket is not read until the actor accepts the open, so a refused open that
/// `open_tunnel` sends again is invisible to the client.
///
/// A ping frame goes to the client every `keepalive_interval_ms`. Proxies in front of guard
/// close WebSockets that carry no frame for a while (Cloudflare after roughly 100 seconds), and
/// neither a RivetKit client nor an idle actor sends anything on its own. The ping is sent
/// whether or not the connection was busy: a proxy's idle timer resets on any frame, and
/// watching for the last frame would cost a clock read per forwarded message.
pub async fn proxy<VersionOf, Reopen, ReopenFut>(
	socket: &mut WebSocket,
	stream: DuplexStream,
	version_of: VersionOf,
	identity: p::MessageId,
	open: p::ToEnvoyWebSocketOpen,
	reopen: Reopen,
	clock: Arc<dyn Clock>,
	keepalive_interval_ms: u64,
	mut drain: WebSocketDrainHandle,
) -> Result<()>
where
	VersionOf: Fn(&DuplexStream) -> u16,
	Reopen: FnOnce() -> ReopenFut,
	ReopenFut:
		std::future::Future<Output = Result<(DuplexStream, p::MessageId, p::ToEnvoyWebSocketOpen)>>,
{
	let close_timeout = drain.close_timeout();
	let drain_wait = drain.wait_until_close(clock.as_ref());
	tokio::pin!(drain_wait);

	let opened = rivet_env::select_biased!(
		"shutdown drain preempts a stalled actor open so the socket still closes on schedule",
		drained = &mut drain_wait => {
			if let Err(error) = drained {
				tracing::debug!(?error, "shutdown drain clock failed during actor WebSocket open");
			}
			let _ = rivet_env::timeout(
				clock.as_ref(),
				close_timeout,
				async {
					let _ = socket
						.send(Message::Close(Some(CloseFrame {
							code: SERVICE_RESTART_CLOSE_CODE,
							reason: SERVICE_RESTART_CLOSE_REASON.into(),
						})))
						.await;
					let _ = socket.close().await;
				},
			)
			.await;
			return Ok(());
		},
		opened = open_tunnel(stream, version_of, identity, open, reopen) => opened?,
	);
	let Tunnel {
		version,
		mut sender,
		mut receiver,
		mut identity,
		reply,
	} = opened;
	let can_hibernate = match reply {
		OpenReply::Accepted { can_hibernate } => can_hibernate,
		OpenReply::Closed(close) => {
			socket
				.send(Message::Close(close.code.map(|code| CloseFrame {
					code,
					reason: close.reason.unwrap_or_default().to_string().into(),
				})))
				.await?;
			sender.finish().await?;
			return Ok(());
		}
		OpenReply::Refused => {
			let (code, reason) = crate::routes::websocket_retry_close();
			socket
				.send(Message::Close(Some(CloseFrame {
					code,
					reason: reason.into(),
				})))
				.await?;
			sender.finish().await?;
			return Ok(());
		}
	};
	let mut pending = None;

	// The first tick completes at once and is skipped; the socket was just opened. Missed ticks
	// are skipped too, so a connection that was busy for a while sends one ping, not a burst.
	let mut keepalive = rivet_env::interval(clock.clone(), keepalive_interval_ms);
	keepalive.tick().await.context("keepalive clock failed")?;

	loop {
		let input = rivet_env::select_biased!("shutdown drain closes the socket on its staggered deadline even under active traffic, actor replies release WebSocket send credit before more client input, and a keepalive ping never preempts either",
			drained = &mut drain_wait => Input::Drain(drained),
			packet = receiver.recv() => Input::Actor(packet),
			message = async {
				if pending.is_none() {
					socket.next().await
				} else {
					futures_util::future::pending().await
				}
			} => Input::Client(message),
			tick = keepalive.tick() => Input::Keepalive(tick),
		);

		match input {
			Input::Drain(result) => {
				if let Err(error) = result {
					tracing::debug!(
						?error,
						"shutdown drain clock failed; closing actor WebSocket"
					);
				}
				let client_close = async {
					let _ = socket
						.send(Message::Close(Some(CloseFrame {
							code: SERVICE_RESTART_CLOSE_CODE,
							reason: SERVICE_RESTART_CLOSE_REASON.into(),
						})))
						.await;
					let _ = socket.close().await;
				};
				let actor_close = async {
					let _ = send(
						&mut sender,
						&mut identity,
						version,
						p::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketClose(
							p::ToEnvoyWebSocketClose {
								code: Some(UPSTREAM_SHUTDOWN_CLOSE_CODE),
								reason: Some(UPSTREAM_SHUTDOWN_CLOSE_REASON.into()),
							},
						),
					)
					.await;
					let _ = sender.finish().await;
				};
				// Bound and overlap both close flushes so a half-open client socket cannot block
				// notifying the actor Envoy.
				let _ = futures_util::future::join(
					rivet_env::timeout(clock.as_ref(), close_timeout, client_close),
					rivet_env::timeout(clock.as_ref(), close_timeout, actor_close),
				)
				.await;
				return Ok(());
			}
			// Runtime acknowledgements release one message of client-side credit.
			Input::Actor(packet) => {
				let bytes = packet?.context("actor WebSocket tunnel ended")?;
				match decode_reply(bytes, &identity)? {
					p::ToRivetTunnelMessageKind::ToRivetWebSocketOpen(_) => {
						bail!("duplicate WebSocket open");
					}
					p::ToRivetTunnelMessageKind::ToRivetWebSocketMessage(message) => {
						let message = if message.binary {
							Message::Binary(message.data.into())
						} else {
							Message::Text(message.data.try_into()?)
						};
						socket.send(message).await?;
					}
					p::ToRivetTunnelMessageKind::ToRivetWebSocketMessageAck(ack) => {
						ensure!(
							pending == Some(ack.index),
							"unexpected WebSocket acknowledgement"
						);
						pending = None;
					}
					p::ToRivetTunnelMessageKind::ToRivetWebSocketClose(close) => {
						socket
							.send(Message::Close(close.code.map(|code| CloseFrame {
								code,
								reason: close.reason.unwrap_or_default().to_string().into(),
							})))
							.await?;
						sender.finish().await?;
						return Ok(());
					}
					_ => bail!("unexpected WebSocket response kind"),
				}
			}
			// Client close follows all messages already accepted by the runtime.
			Input::Client(message) => {
				match message.transpose()? {
					Some(Message::Text(text)) => {
						if can_hibernate {
							pending = Some(identity.message_index);
						}
						send(
							&mut sender,
							&mut identity,
							version,
							p::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketMessage(
								p::ToEnvoyWebSocketMessage {
									data: text.into(),
									binary: false,
								},
							),
						)
						.await?;
					}
					Some(Message::Binary(data)) => {
						if can_hibernate {
							pending = Some(identity.message_index);
						}
						send(
							&mut sender,
							&mut identity,
							version,
							p::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketMessage(
								p::ToEnvoyWebSocketMessage { data, binary: true },
							),
						)
						.await?;
					}
					Some(Message::Close(close)) => {
						send(
							&mut sender,
							&mut identity,
							version,
							p::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketClose(
								p::ToEnvoyWebSocketClose {
									code: close.as_ref().map(|c| c.code),
									reason: (close.map(|c| c.reason.to_string())).map(Into::into),
								},
							),
						)
						.await?;
						sender.finish().await?;
						return Ok(());
					}
					None => return Ok(()),
					// Axum queues protocol pong/close responses automatically.
					Some(Message::Ping(_) | Message::Pong(_)) => {}
				}
			}
			// A keepalive interval passed. A ping that cannot be sent means the socket is
			// gone, which ends the tunnel like any other failed send. The client's WebSocket
			// library answers the pong on its own.
			Input::Keepalive(tick) => {
				tick.context("keepalive clock failed")?;
				send_keepalive_ping(socket).await?;
			}
		}
	}
}

/// Sends one keepalive ping to the client and counts it. A failed send means the client socket
/// is gone, so the caller ends its forwarding loop on the returned error.
pub(crate) async fn send_keepalive_ping<S>(client: &mut S) -> Result<()>
where
	S: Sink<Message, Error = axum::Error> + Unpin,
{
	let sent = client.send(Message::Ping(bytes::Bytes::new())).await;
	let result = if sent.is_ok() { "ok" } else { "error" };
	crate::metrics::WEBSOCKET_KEEPALIVE_PING_TOTAL
		.with_label_values(&[result])
		.inc();
	sent.context("keepalive ping to the client failed")
}

async fn send(
	sender: &mut PacketSender,
	identity: &mut p::MessageId,
	version: u16,
	kind: p::ToEnvoyTunnelMessageKind,
) -> Result<()> {
	let bytes = p::versioned::ToEnvoy::serialize_with_embedded_version(
		&p::ToEnvoy::ToEnvoyTunnelMessage(p::ToEnvoyTunnelMessage {
			message_id: identity.clone(),
			message_kind: kind,
		}),
		version,
	)?;
	sender.send(bytes).await?;
	identity.message_index = identity.message_index.wrapping_add(1);
	Ok(())
}
