use crate::async_promise::spawn_promise;
use crate::buffer::Buffer;
use crate::js_callback::{JsCallback, skip_call};
use napi::{Env, JsFunction, JsObject};
use napi_derive::napi;
use rivetkit_core::{WebSocket as CoreWebSocket, WsMessage};
use tokio_util::sync::CancellationToken;

use crate::{NapiInvalidArgument, napi_anyhow_error};

#[derive(Clone)]
enum WebSocketEvent {
	Message {
		data: WsMessage,
		message_index: Option<u16>,
	},
	Close {
		code: u16,
		reason: String,
		was_clean: bool,
	},
}

#[napi]
pub struct WebSocket {
	inner: CoreWebSocket,
	calls_closed: CancellationToken,
}

impl WebSocket {
	/// Events that are still queued when `calls_closed` is cancelled are skipped.
	pub(crate) fn new(inner: CoreWebSocket, calls_closed: CancellationToken) -> Self {
		tracing::debug!(class = "WebSocket", "constructed napi class");
		Self {
			inner,
			calls_closed,
		}
	}
}

impl Drop for WebSocket {
	fn drop(&mut self) {
		tracing::debug!(class = "WebSocket", "dropped napi class");
	}
}

#[napi]
impl WebSocket {
	#[napi]
	pub fn send(&self, data: Buffer, binary: bool) -> napi::Result<()> {
		let message = if binary {
			WsMessage::Binary(data.into_vec())
		} else {
			WsMessage::Text(String::from_utf8(data.into_vec()).map_err(|error| {
				napi_anyhow_error(
					NapiInvalidArgument {
						argument: "data".to_owned(),
						reason: format!("websocket text message must be valid utf-8: {error}"),
					}
					.build(),
				)
			})?)
		};
		self.inner.send(message);
		Ok(())
	}

	#[napi(ts_return_type = "Promise<void>")]
	pub fn close(
		&self,
		env: Env,
		code: Option<u16>,
		reason: Option<String>,
	) -> napi::Result<JsObject> {
		let inner = self.inner.clone();
		spawn_promise(env, async move {
			inner.close(code, reason).await;
			Ok(())
		})
	}

	#[napi]
	pub fn set_event_callback(&self, env: Env, callback: JsFunction) -> napi::Result<()> {
		let calls_closed = self.calls_closed.clone();
		let tsfn = JsCallback::new(env, &callback, move |env, event: WebSocketEvent| {
			if calls_closed.is_cancelled() {
				return Err(skip_call());
			}
			let mut object = env.create_object()?;
			match event {
				WebSocketEvent::Message {
					data,
					message_index,
				} => {
					object.set("kind", "message")?;
					if let Some(message_index) = message_index {
						object.set("messageIndex", message_index)?;
					}
					match data {
						WsMessage::Text(text) => {
							object.set("binary", false)?;
							object.set("data", text)?;
						}
						WsMessage::Binary(bytes) => {
							object.set("binary", true)?;
							object.set("data", Buffer::from(bytes))?;
						}
					}
				}
				WebSocketEvent::Close {
					code,
					reason,
					was_clean,
				} => {
					object.set("kind", "close")?;
					object.set("code", code)?;
					object.set("reason", reason)?;
					object.set("wasClean", was_clean)?;
				}
			}
			Ok(vec![object.into_unknown()])
		})?;
		let message_tsfn = tsfn.clone();
		self.inner
			.configure_message_event_callback(Some(std::sync::Arc::new(
				move |data, message_index| {
					let event = WebSocketEvent::Message {
						data,
						message_index,
					};
					log_websocket_event_invocation(&event);
					let status = message_tsfn.call(event);
					tracing::debug!(
						kind = "websocket.message",
						?status,
						"napi TSF callback returned"
					);
					Ok(())
				},
			)));
		self.inner
			.configure_close_event_callback(Some(std::sync::Arc::new(
				move |code, reason, was_clean| {
					let tsfn = tsfn.clone();
					Box::pin(async move {
						let event = WebSocketEvent::Close {
							code,
							reason,
							was_clean,
						};
						log_websocket_event_invocation(&event);
						let status = tsfn.call(event);
						tracing::debug!(
							kind = "websocket.close",
							?status,
							"napi TSF callback returned"
						);
						Ok(())
					})
				},
			)));

		Ok(())
	}
}

fn log_websocket_event_invocation(event: &WebSocketEvent) {
	let (kind, payload_summary) = match event {
		WebSocketEvent::Message {
			data,
			message_index,
		} => {
			let (encoding, bytes) = match data {
				WsMessage::Text(text) => ("text", text.len()),
				WsMessage::Binary(bytes) => ("binary", bytes.len()),
			};
			(
				"websocket.message",
				format!("encoding={encoding} bytes={bytes} message_index={message_index:?}"),
			)
		}
		WebSocketEvent::Close {
			code,
			reason,
			was_clean,
		} => (
			"websocket.close",
			format!(
				"code={code} reason_bytes={} was_clean={was_clean}",
				reason.len()
			),
		),
	};
	tracing::debug!(
		kind,
		payload_summary = %payload_summary,
		"invoking napi TSF callback"
	);
}
