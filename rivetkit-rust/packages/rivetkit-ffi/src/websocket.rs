//! WebSocket handles. Core pushes incoming frames and the close event into a
//! bounded per-socket inbox; the host pulls them one at a time with
//! `rk_ws_recv`, so nothing ever re-enters the host on core's thread.
//! Outgoing sends are synchronous.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rivetkit_core::error::ActorLifecycle;
use rivetkit_core::{WebSocket, WsMessage};
use tokio::sync::mpsc;

use crate::cq::CompletionQueue;
use crate::handles::{HandleKind, Slab};
use crate::payloads::{OpResult, WsMessageOwned};
use crate::registry::submit;
use crate::runtime::{enter, rk_runtime};
use crate::types::{FfiError, rk_bytes, rk_error, rk_status, rk_str};

/// Inbox capacity used when `rk_actor_config.websocket_inbox_capacity` is
/// zero.
pub(crate) const DEFAULT_WS_INBOX_CAPACITY: usize = 1024;

/// Close code reported when the socket's sender went away without a close
/// event, mirroring the browser's abnormal closure code.
const ABNORMAL_CLOSE_CODE: u16 = 1006;

// The prometheus registration macros build their label maps as HashMap.
#[allow(clippy::disallowed_types, reason = "macro-internal label maps")]
mod metrics {
	lazy_static::lazy_static! {
		pub(super) static ref WS_INBOX_CAPACITY: prometheus::IntGauge = prometheus::register_int_gauge_with_registry!(
			"rivetkit_ffi_ws_inbox_capacity",
			"Configured per-socket inbox capacity of the most recently registered websocket.",
			*rivet_metrics::REGISTRY,
		)
		.unwrap();
		pub(super) static ref WS_INBOX_SHED_TOTAL: prometheus::IntCounter = prometheus::register_int_counter_with_registry!(
			"rivetkit_ffi_ws_inbox_shed_total",
			"Incoming websocket messages dropped because the host had not drained the socket inbox.",
			*rivet_metrics::REGISTRY,
		)
		.unwrap();
	}
}

use self::metrics::{WS_INBOX_CAPACITY, WS_INBOX_SHED_TOTAL};

pub(crate) struct FfiWebSocket {
	ws: WebSocket,
	cq: Arc<CompletionQueue>,
	inbox: tokio::sync::Mutex<mpsc::Receiver<WsMessageOwned>>,
	close: Arc<parking_lot::Mutex<Option<(u16, String)>>>,
}

impl FfiWebSocket {
	/// Installs the inbox callbacks on `ws` and returns the host's handle.
	pub(crate) fn register(
		slab: &Slab,
		cq: Arc<CompletionQueue>,
		ws: WebSocket,
		capacity: usize,
	) -> u64 {
		let (tx, rx) = mpsc::channel(capacity);
		let close = Arc::new(parking_lot::Mutex::new(None));
		WS_INBOX_CAPACITY.set(capacity as i64);

		let message_tx = tx.clone();
		let shed_warned = Arc::new(AtomicBool::new(false));
		ws.configure_message_event_callback(Some(Arc::new(move |message, message_index| {
			let (data, binary) = match message {
				WsMessage::Text(text) => (text.into_bytes(), false),
				WsMessage::Binary(bytes) => (bytes, true),
			};
			let owned = WsMessageOwned {
				data,
				binary,
				closed: false,
				close_code: 0,
				close_reason: String::new(),
				message_index,
			};
			match message_tx.try_send(owned) {
				Ok(()) => Ok(()),
				// The host released the socket; nothing is waiting for frames.
				Err(mpsc::error::TrySendError::Closed(_)) => Ok(()),
				Err(mpsc::error::TrySendError::Full(_)) => {
					WS_INBOX_SHED_TOTAL.inc();
					if !shed_warned.swap(true, Ordering::Relaxed) {
						tracing::warn!(
							capacity,
							"websocket inbox is full, the host is not calling rk_ws_recv fast enough; dropping frames"
						);
					}
					Err(ActorLifecycle::Overloaded {
						channel: "websocket_inbox".to_owned(),
						capacity,
						operation: "deliver websocket message".to_owned(),
					}
					.build())
				}
			}
		})));

		let close_tx = tx;
		let close_slot = Arc::clone(&close);
		ws.configure_close_event_callback(Some(Arc::new(move |code, reason, _was_clean| {
			let close_tx = close_tx.clone();
			let close_slot = Arc::clone(&close_slot);
			Box::pin(async move {
				*close_slot.lock() = Some((code, reason.clone()));
				let owned = WsMessageOwned {
					data: Vec::new(),
					binary: false,
					closed: true,
					close_code: code,
					close_reason: reason,
					message_index: None,
				};
				// A released socket has no reader; the close is recorded in
				// `close_slot` either way.
				let _ = close_tx.send(owned).await;
				Ok(())
			})
		})));

		slab.insert(
			HandleKind::WebSocket,
			Arc::new(FfiWebSocket {
				ws,
				cq,
				inbox: tokio::sync::Mutex::new(rx),
				close,
			}),
		)
	}

	fn closed_message(&self) -> WsMessageOwned {
		let (close_code, close_reason) = self
			.close
			.lock()
			.clone()
			.unwrap_or((ABNORMAL_CLOSE_CODE, String::new()));
		WsMessageOwned {
			data: Vec::new(),
			binary: false,
			closed: true,
			close_code,
			close_reason,
			message_index: None,
		}
	}
}

fn get_ws(runtime: &rk_runtime, ws: u64) -> Result<Arc<FfiWebSocket>, FfiError> {
	runtime.slab.get::<FfiWebSocket>(ws, HandleKind::WebSocket)
}

/// Completes with `RK_OP_WS_MESSAGE`: the next frame, or a message with
/// `closed` set once the socket is closed. After the close every call
/// completes with the same closed message. Only one receive may be in
/// flight per socket; a second one queues behind the first.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_ws_recv(
	runtime: *mut rk_runtime,
	ws: u64,
	user_data: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let ws = get_ws(runtime, ws)?;
		let cq = Arc::clone(&ws.cq);
		submit(runtime, cq, user_data, async move {
			let mut inbox = ws.inbox.lock().await;
			let message = match inbox.recv().await {
				Some(message) => message,
				None => ws.closed_message(),
			};
			Ok(OpResult::WsMessage(message))
		});
		Ok(())
	})
}

/// Sends one frame; `binary` false sends `data` as text and requires UTF-8.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_ws_send(
	runtime: *mut rk_runtime,
	ws: u64,
	data: rk_bytes,
	binary: bool,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let ws = get_ws(runtime, ws)?;
		// SAFETY: the caller promises the view is readable for the call.
		let data = unsafe { data.to_vec() };
		let message = if binary {
			WsMessage::Binary(data)
		} else {
			WsMessage::Text(
				String::from_utf8(data)
					.map_err(|_| FfiError::invalid_arg("text frame is not valid UTF-8"))?,
			)
		};
		ws.ws.send(message);
		Ok(())
	})
}

/// Closes the socket; completes with `RK_OP_UNIT` once the close is sent.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_ws_close(
	runtime: *mut rk_runtime,
	ws: u64,
	has_code: bool,
	code: u16,
	has_reason: bool,
	reason: rk_str,
	user_data: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let ws = get_ws(runtime, ws)?;
		let code = if has_code { Some(code) } else { None };
		let reason = if has_reason {
			// SAFETY: the caller promises the view is readable for the call.
			Some(unsafe { reason.to_string()? })
		} else {
			None
		};
		let cq = Arc::clone(&ws.cq);
		submit(runtime, cq, user_data, async move {
			ws.ws.close(code, reason).await;
			Ok(OpResult::Unit)
		});
		Ok(())
	})
}

/// Releases the handle. Frames that arrive afterwards are dropped without
/// error; close the socket first if the peer should be told.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_ws_release(
	runtime: *mut rk_runtime,
	ws: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		runtime
			.slab
			.remove::<FfiWebSocket>(ws, HandleKind::WebSocket)?;
		Ok(())
	})
}
