pub(crate) mod ws {
	use std::pin::Pin;
	use std::task::{Context, Poll};

	use anyhow::{anyhow, Result};
	use futures_util::{Sink, Stream};
	use tokio::sync::mpsc;
	use wasm_bindgen::closure::Closure;
	use wasm_bindgen::{JsCast, JsValue};
	use web_sys::{BinaryType, CloseEvent, ErrorEvent, Event, MessageEvent, WebSocket};

	#[derive(Debug, Clone, PartialEq, Eq)]
	pub enum Message {
		Text(String),
		Binary(Vec<u8>),
		Close { code: u16, reason: String },
	}

	#[derive(Debug, Clone)]
	pub struct WsError(String);

	impl std::fmt::Display for WsError {
		fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
			f.write_str(&self.0)
		}
	}

	impl std::error::Error for WsError {}

	enum SocketEvent {
		Open,
		Message(Message),
		Close { code: u16, reason: String },
		Error(String),
	}

	pub struct RawWebSocket {
		ws: WebSocket,
		event_rx: mpsc::UnboundedReceiver<SocketEvent>,
		_onopen: Closure<dyn FnMut(Event)>,
		_onmessage: Closure<dyn FnMut(MessageEvent)>,
		_onclose: Closure<dyn FnMut(CloseEvent)>,
		_onerror: Closure<dyn FnMut(ErrorEvent)>,
		closed: bool,
	}

	impl RawWebSocket {
		fn clear_handlers(&self) {
			self.ws.set_onopen(None);
			self.ws.set_onmessage(None);
			self.ws.set_onclose(None);
			self.ws.set_onerror(None);
		}

		fn close_if_open(&self) {
			let state = self.ws.ready_state();
			if state == WebSocket::CONNECTING || state == WebSocket::OPEN {
				let _ = self.ws.close();
			}
		}
	}

	impl Drop for RawWebSocket {
		fn drop(&mut self) {
			self.clear_handlers();
			self.close_if_open();
		}
	}

	impl Stream for RawWebSocket {
		type Item = Result<Message, WsError>;

		fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
			if self.closed {
				return Poll::Ready(None);
			}

			loop {
				match self.event_rx.poll_recv(cx) {
					Poll::Ready(Some(SocketEvent::Message(message))) => {
						return Poll::Ready(Some(Ok(message)));
					}
					Poll::Ready(Some(SocketEvent::Close { code, reason })) => {
						self.closed = true;
						return Poll::Ready(Some(Ok(Message::Close { code, reason })));
					}
					Poll::Ready(Some(SocketEvent::Error(message))) => {
						return Poll::Ready(Some(Err(WsError(message))));
					}
					Poll::Ready(Some(SocketEvent::Open)) => continue,
					Poll::Ready(None) => {
						self.closed = true;
						return Poll::Ready(None);
					}
					Poll::Pending => return Poll::Pending,
				}
			}
		}
	}

	impl Sink<Message> for RawWebSocket {
		type Error = WsError;

		fn poll_ready(
			self: Pin<&mut Self>,
			_cx: &mut Context<'_>,
		) -> Poll<Result<(), Self::Error>> {
			Poll::Ready(Ok(()))
		}

		fn start_send(self: Pin<&mut Self>, item: Message) -> Result<(), Self::Error> {
			let this = self.get_mut();
			match item {
				Message::Text(text) => this
					.ws
					.send_with_str(&text)
					.map_err(|error| WsError(js_error(error))),
				Message::Binary(bytes) => {
					let array = js_sys::Uint8Array::from(bytes.as_slice());
					this.ws
						.send_with_array_buffer(&array.buffer())
						.map_err(|error| WsError(js_error(error)))
				}
				Message::Close { code, reason } => {
					if this.ws.ready_state() == WebSocket::OPEN {
						this.ws
							.close_with_code_and_reason(code, &reason)
							.map_err(|error| WsError(js_error(error)))?;
					}
					Ok(())
				}
			}
		}

		fn poll_flush(
			self: Pin<&mut Self>,
			_cx: &mut Context<'_>,
		) -> Poll<Result<(), Self::Error>> {
			Poll::Ready(Ok(()))
		}

		fn poll_close(
			self: Pin<&mut Self>,
			_cx: &mut Context<'_>,
		) -> Poll<Result<(), Self::Error>> {
			let this = self.get_mut();
			this.closed = true;
			this.clear_handlers();
			this.close_if_open();
			Poll::Ready(Ok(()))
		}
	}

	pub(crate) async fn connect(url: &str, protocols: &[String]) -> Result<RawWebSocket> {
		let ws = if protocols.is_empty() {
			WebSocket::new(url)
		} else {
			let protocols_array = js_sys::Array::new();
			for protocol in protocols {
				protocols_array.push(&JsValue::from_str(protocol));
			}
			WebSocket::new_with_str_sequence(url, &protocols_array)
		}
		.map_err(|error| anyhow!("failed to create websocket: {}", js_error(error)))?;
		ws.set_binary_type(BinaryType::Arraybuffer);

		let (event_tx, event_rx) = mpsc::unbounded_channel::<SocketEvent>();

		let onopen = {
			let event_tx = event_tx.clone();
			Closure::<dyn FnMut(Event)>::wrap(Box::new(move |_| {
				let _ = event_tx.send(SocketEvent::Open);
			}))
		};
		ws.set_onopen(Some(onopen.as_ref().unchecked_ref()));

		let onmessage = {
			let event_tx = event_tx.clone();
			Closure::<dyn FnMut(MessageEvent)>::wrap(Box::new(move |event: MessageEvent| {
				let data = event.data();
				let message = if let Some(text) = data.as_string() {
					Message::Text(text)
				} else if let Some(buffer) = data.dyn_ref::<js_sys::ArrayBuffer>() {
					Message::Binary(uint8_array_to_vec(&js_sys::Uint8Array::new(buffer)))
				} else if let Some(array) = data.dyn_ref::<js_sys::Uint8Array>() {
					Message::Binary(uint8_array_to_vec(array))
				} else {
					return;
				};
				let _ = event_tx.send(SocketEvent::Message(message));
			}))
		};
		ws.set_onmessage(Some(onmessage.as_ref().unchecked_ref()));

		let onclose = {
			let event_tx = event_tx.clone();
			Closure::<dyn FnMut(CloseEvent)>::wrap(Box::new(move |event: CloseEvent| {
				let _ = event_tx.send(SocketEvent::Close {
					code: event.code(),
					reason: event.reason(),
				});
			}))
		};
		ws.set_onclose(Some(onclose.as_ref().unchecked_ref()));

		let onerror = {
			let event_tx = event_tx.clone();
			Closure::<dyn FnMut(ErrorEvent)>::wrap(Box::new(move |event: ErrorEvent| {
				let message = event.message();
				let message = if message.is_empty() {
					"websocket error".to_string()
				} else {
					message
				};
				let _ = event_tx.send(SocketEvent::Error(message));
			}))
		};
		ws.set_onerror(Some(onerror.as_ref().unchecked_ref()));

		let mut socket = RawWebSocket {
			ws,
			event_rx,
			_onopen: onopen,
			_onmessage: onmessage,
			_onclose: onclose,
			_onerror: onerror,
			closed: false,
		};

		loop {
			match socket.event_rx.recv().await {
				Some(SocketEvent::Open) => return Ok(socket),
				Some(SocketEvent::Message(_)) => continue,
				Some(SocketEvent::Close { code, reason }) => {
					return Err(anyhow!("websocket closed before opening: {code} {reason}"));
				}
				Some(SocketEvent::Error(message)) => {
					return Err(anyhow!("websocket failed to open: {message}"));
				}
				None => return Err(anyhow!("websocket closed before opening")),
			}
		}
	}

	fn js_error(error: JsValue) -> String {
		error
			.as_string()
			.or_else(|| {
				js_sys::JSON::stringify(&error)
					.ok()
					.and_then(|s| s.as_string())
			})
			.unwrap_or_else(|| "unknown JavaScript error".to_string())
	}

	fn uint8_array_to_vec(array: &js_sys::Uint8Array) -> Vec<u8> {
		let mut bytes = vec![0; array.length() as usize];
		array.copy_to(&mut bytes);
		bytes
	}
}
