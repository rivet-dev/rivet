use anyhow::{Context, Result};
use futures_util::{SinkExt, StreamExt};
use std::sync::Arc;
use tokio::sync::mpsc;
use tracing::debug;

use crate::{
	protocol::{codec, to_server},
	runtime,
	wasm::ws::{Message, RawWebSocket},
	EncodingKind,
};

use super::{
	close_stop_reason, DriverConnectArgs, DriverConnection, DriverHandle, DriverStopReason,
	MessageToClient, MessageToServer,
};

pub(crate) async fn connect(args: DriverConnectArgs) -> Result<DriverConnection> {
	// Resolve gateway target (query targets are resolved by the gateway).
	let target = args.remote_manager.gateway_target(&args.query).await?;

	debug!(?target, "opening WebSocket connection to actor via gateway");

	// Open WebSocket via remote manager (gateway)
	let ws = args
		.remote_manager
		.open_websocket(
			&target,
			args.encoding_kind,
			args.parameters,
			args.conn_id,
			args.conn_token,
		)
		.await
		.context("Failed to connect to WebSocket via gateway")?;

	let (in_tx, in_rx) = mpsc::unbounded_channel::<MessageToClient>();
	let (out_tx, out_rx) = mpsc::unbounded_channel::<MessageToServer>();

	let task = runtime::spawn(start(ws, args.encoding_kind, in_tx, out_rx));
	let handle = DriverHandle::new(out_tx, task.abort_handle());

	Ok((handle, in_rx, task))
}

async fn start(
	ws: RawWebSocket,
	encoding_kind: EncodingKind,
	in_tx: mpsc::UnboundedSender<MessageToClient>,
	mut out_rx: mpsc::UnboundedReceiver<MessageToServer>,
) -> DriverStopReason {
	let (mut ws_sink, mut ws_stream) = ws.split();

	loop {
		tokio::select! {
			// Dispatch ws outgoing queue
			msg = out_rx.recv() => {
				// If the sender is dropped, break the loop
				let Some(msg) = msg else {
					debug!("Sender dropped");
					return DriverStopReason::UserAborted;
				};

				let msg = match serialize_msg(encoding_kind, &msg) {
					Ok(msg) => msg,
					Err(e) => {
						debug!("Failed to serialize message: {:?}", e);
						continue;
					}
				};

				if let Err(e) = ws_sink.send(msg).await {
					debug!("Failed to send message: {:?}", e);
					continue;
				}
			},
			// Handle ws incoming
			msg = ws_stream.next() => {
				let Some(msg) = msg else {
					debug!("Receiver dropped");
					return DriverStopReason::ServerDisconnect;
				};

				match msg {
					Ok(Message::Text(text)) => {
						let Ok(msg) = codec::decode_to_client(encoding_kind, text.as_bytes()) else {
							debug!("Failed to parse message");
							continue;
						};

						if let Err(e) = in_tx.send(Arc::new(msg)) {
							debug!("Failed to send text message: {}", e);
							// failure to send means user dropped incoming receiver
							return DriverStopReason::UserAborted;
						}
					},
					Ok(Message::Binary(bytes)) => {
						let Ok(msg) = codec::decode_to_client(encoding_kind, &bytes) else {
							debug!("Failed to parse message");
							continue;
						};

						if let Err(e) = in_tx.send(Arc::new(msg)) {
							debug!("Failed to send binary message: {}", e);
							// failure to send means user dropped incoming receiver
							return DriverStopReason::UserAborted;
						}
					},
					Ok(Message::Close { code, reason }) => {
						debug!(code, reason = %reason, "Close message");
						return close_stop_reason(&reason);
					},
					Err(e) => {
						debug!("WebSocket error: {}", e);
						return DriverStopReason::ServerError;
					}
				}
			}
		}
	}
}

fn serialize_msg(encoding_kind: EncodingKind, msg: &to_server::ToServer) -> Result<Message> {
	let payload = codec::encode_to_server(encoding_kind, msg)?;
	match encoding_kind {
		EncodingKind::Json => Ok(Message::Text(String::from_utf8(payload)?)),
		EncodingKind::Cbor | EncodingKind::Bare => Ok(Message::Binary(payload)),
	}
}
