//! Reply handles: one per callback event, consumed by the host's reply call.
//! The slot holds the oneshot sender the core callback future awaits; a slot
//! that is never answered drops the sender, which core reports as
//! `actor.dropped_reply`, and a reply after core gave up is `STALE_REPLY`.

#[allow(
	clippy::disallowed_types,
	reason = "core's Response::from_parts takes its headers as a HashMap"
)]
use std::collections::HashMap;
use std::sync::Arc;

use anyhow::Result;
use parking_lot::Mutex;
use rivet_error::{RivetError, RivetErrorKind};
use rivetkit_core::{
	ActorHttpResponse, HTTP_BODY_STREAM_CHANNEL_CAPACITY, QueueSendResult, QueueSendStatus,
	Response, StateDelta, StreamingResponse,
};
use tokio::sync::{mpsc, oneshot};

use crate::cq::CompletionQueue;
use crate::handles::{HandleKind, Slab};
use crate::http_stream::FfiHttpStream;
use crate::runtime::{enter, rk_runtime};
use crate::types::{FfiError, rk_bytes, rk_error, rk_header, rk_status, rk_str};

pub(crate) enum ReplySlot {
	Unit(oneshot::Sender<Result<()>>),
	Bool(oneshot::Sender<Result<bool>>),
	Bytes(oneshot::Sender<Result<Vec<u8>>>),
	OptionalBytes(oneshot::Sender<Result<Option<Vec<u8>>>>),
	Http(oneshot::Sender<Result<ActorHttpResponse>>),
	QueueSend(oneshot::Sender<Result<QueueSendResult>>),
	State(oneshot::Sender<Result<Vec<StateDelta>>>),
}

impl ReplySlot {
	fn name(&self) -> &'static str {
		match self {
			Self::Unit(_) => "unit",
			Self::Bool(_) => "bool",
			Self::Bytes(_) => "bytes",
			Self::OptionalBytes(_) => "optional bytes",
			Self::Http(_) => "http",
			Self::QueueSend(_) => "queue send",
			Self::State(_) => "state",
		}
	}

	fn fail(self, error: anyhow::Error) -> Result<(), FfiError> {
		let sent = match self {
			Self::Unit(tx) => tx.send(Err(error)).is_ok(),
			Self::Bool(tx) => tx.send(Err(error)).is_ok(),
			Self::Bytes(tx) => tx.send(Err(error)).is_ok(),
			Self::OptionalBytes(tx) => tx.send(Err(error)).is_ok(),
			Self::Http(tx) => tx.send(Err(error)).is_ok(),
			Self::QueueSend(tx) => tx.send(Err(error)).is_ok(),
			Self::State(tx) => tx.send(Err(error)).is_ok(),
		};
		stale_unless(sent)
	}
}

pub(crate) struct ReplyHandle {
	// Forced-sync: taken from a plain C entry point exactly once.
	slot: Mutex<Option<ReplySlot>>,
	/// The queue of the actor this reply belongs to, so a reply that opens a
	/// follow-up handle (a streaming body) completes that handle's
	/// operations on the same queue.
	cq: Arc<CompletionQueue>,
}

/// Registers a reply slot and returns its handle plus the receiver the
/// callback future awaits.
pub(crate) fn register_reply<T>(
	slab: &Slab,
	cq: Arc<CompletionQueue>,
	make: impl FnOnce(oneshot::Sender<Result<T>>) -> ReplySlot,
) -> (u64, oneshot::Receiver<Result<T>>) {
	let (tx, rx) = oneshot::channel();
	let handle = slab.insert(
		HandleKind::Reply,
		Arc::new(ReplyHandle {
			slot: Mutex::new(Some(make(tx))),
			cq,
		}),
	);
	(handle, rx)
}

/// Drops an unanswered reply handle so core sees `actor.dropped_reply`.
pub(crate) fn discard_reply(slab: &Slab, handle: u64) {
	let _ = slab.remove::<ReplyHandle>(handle, HandleKind::Reply);
}

fn stale_unless(sent: bool) -> Result<(), FfiError> {
	if sent {
		Ok(())
	} else {
		Err(FfiError::status(rk_status::RK_STATUS_STALE_REPLY))
	}
}

/// Takes the slot if it has the expected shape, consuming the handle.
fn take_slot(
	runtime: &rk_runtime,
	reply: u64,
	expected: &'static str,
	matches: impl Fn(&ReplySlot) -> bool,
) -> Result<ReplySlot, FfiError> {
	take_slot_with_queue(runtime, reply, expected, matches).map(|(slot, _)| slot)
}

/// `take_slot` that also returns the actor queue the reply belongs to.
fn take_slot_with_queue(
	runtime: &rk_runtime,
	reply: u64,
	expected: &'static str,
	matches: impl Fn(&ReplySlot) -> bool,
) -> Result<(ReplySlot, Arc<CompletionQueue>), FfiError> {
	let handle = runtime.slab.get::<ReplyHandle>(reply, HandleKind::Reply)?;
	{
		let slot = handle.slot.lock();
		match slot.as_ref() {
			None => return Err(FfiError::invalid_state("reply was already sent")),
			Some(slot) if !matches(slot) => {
				return Err(FfiError::invalid_arg(format!(
					"reply expects a {} answer, got {expected}",
					slot.name()
				)));
			}
			Some(_) => {}
		}
	}
	let slot = handle.slot.lock().take();
	let cq = Arc::clone(&handle.cq);
	drop(handle);
	runtime
		.slab
		.remove::<ReplyHandle>(reply, HandleKind::Reply)?;
	let slot = slot.ok_or_else(|| FfiError::invalid_state("reply was already sent"))?;
	Ok((slot, cq))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_reply_unit(
	runtime: *mut rk_runtime,
	reply: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let slot = take_slot(runtime, reply, "unit", |slot| {
			matches!(slot, ReplySlot::Unit(_))
		})?;
		match slot {
			ReplySlot::Unit(tx) => stale_unless(tx.send(Ok(())).is_ok()),
			_ => Err(FfiError::invalid_arg("reply shape mismatch")),
		}
	})
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_reply_bool(
	runtime: *mut rk_runtime,
	reply: u64,
	value: bool,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let slot = take_slot(runtime, reply, "bool", |slot| {
			matches!(slot, ReplySlot::Bool(_))
		})?;
		match slot {
			ReplySlot::Bool(tx) => stale_unless(tx.send(Ok(value)).is_ok()),
			_ => Err(FfiError::invalid_arg("reply shape mismatch")),
		}
	})
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_reply_bytes(
	runtime: *mut rk_runtime,
	reply: u64,
	bytes: rk_bytes,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		// SAFETY: the caller promises the view is readable for the call.
		let bytes = unsafe { bytes.to_vec() };
		let slot = take_slot(runtime, reply, "bytes", |slot| {
			matches!(slot, ReplySlot::Bytes(_))
		})?;
		match slot {
			ReplySlot::Bytes(tx) => stale_unless(tx.send(Ok(bytes)).is_ok()),
			_ => Err(FfiError::invalid_arg("reply shape mismatch")),
		}
	})
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_reply_optional_bytes(
	runtime: *mut rk_runtime,
	reply: u64,
	has_value: bool,
	bytes: rk_bytes,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		// SAFETY: the caller promises the view is readable for the call.
		let value = if has_value {
			Some(unsafe { bytes.to_vec() })
		} else {
			None
		};
		let slot = take_slot(runtime, reply, "optional bytes", |slot| {
			matches!(slot, ReplySlot::OptionalBytes(_))
		})?;
		match slot {
			ReplySlot::OptionalBytes(tx) => stale_unless(tx.send(Ok(value)).is_ok()),
			_ => Err(FfiError::invalid_arg("reply shape mismatch")),
		}
	})
}

/// Answers `RK_EV_ON_REQUEST` with a buffered response.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_reply_http(
	runtime: *mut rk_runtime,
	reply: u64,
	status: u16,
	headers: *const rk_header,
	header_count: usize,
	body: rk_bytes,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		// SAFETY: the caller promises the views are readable for the call.
		let headers = unsafe { headers_to_map(headers, header_count)? };
		let body = unsafe { body.to_vec() };
		let response = Response::from_parts(status, headers, body)?;
		let slot = take_slot(runtime, reply, "http", |slot| {
			matches!(slot, ReplySlot::Http(_))
		})?;
		match slot {
			ReplySlot::Http(tx) => {
				stale_unless(tx.send(Ok(ActorHttpResponse::Buffered(response))).is_ok())
			}
			_ => Err(FfiError::invalid_arg("reply shape mismatch")),
		}
	})
}

/// Answers `RK_EV_ON_REQUEST` with a streaming response. The status and
/// headers go out now; the body follows through `rk_http_stream_write` on
/// the stream handle written to `out_stream` until `rk_http_stream_end` or
/// `rk_http_stream_error`. The host owns the stream handle and releases it
/// with `rk_http_stream_release`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_reply_http_stream(
	runtime: *mut rk_runtime,
	reply: u64,
	status: u16,
	headers: *const rk_header,
	header_count: usize,
	out_stream: *mut u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		if out_stream.is_null() {
			return Err(FfiError::invalid_arg("out_stream is null"));
		}
		// SAFETY: the caller promises the views are readable for the call.
		let headers = unsafe { headers_to_map(headers, header_count)? };
		let (body_tx, body_rx) = mpsc::channel(HTTP_BODY_STREAM_CHANNEL_CAPACITY);
		let response = StreamingResponse::from_parts(status, headers, body_rx)?;
		let (slot, cq) = take_slot_with_queue(runtime, reply, "http", |slot| {
			matches!(slot, ReplySlot::Http(_))
		})?;
		match slot {
			ReplySlot::Http(tx) => {
				stale_unless(tx.send(Ok(ActorHttpResponse::Stream(response))).is_ok())?;
			}
			_ => return Err(FfiError::invalid_arg("reply shape mismatch")),
		}
		let stream = runtime.slab.insert(
			HandleKind::HttpStream,
			Arc::new(FfiHttpStream::new(body_tx, cq)),
		);
		// SAFETY: `out_stream` is a writable slot supplied by the caller.
		unsafe { *out_stream = stream };
		Ok(())
	})
}

/// Answers `RK_EV_ON_QUEUE_SEND`. `completed` false reports a timeout.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_reply_queue_send(
	runtime: *mut rk_runtime,
	reply: u64,
	completed: bool,
	has_response: bool,
	response: rk_bytes,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		// SAFETY: the caller promises the view is readable for the call.
		let response = if has_response {
			Some(unsafe { response.to_vec() })
		} else {
			None
		};
		let result = QueueSendResult {
			status: if completed {
				QueueSendStatus::Completed
			} else {
				QueueSendStatus::TimedOut
			},
			response,
		};
		let slot = take_slot(runtime, reply, "queue send", |slot| {
			matches!(slot, ReplySlot::QueueSend(_))
		})?;
		match slot {
			ReplySlot::QueueSend(tx) => stale_unless(tx.send(Ok(result)).is_ok()),
			_ => Err(FfiError::invalid_arg("reply shape mismatch")),
		}
	})
}

#[repr(C)]
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum rk_state_delta_kind {
	RK_STATE_DELTA_ACTOR_STATE = 0,
	RK_STATE_DELTA_CONN_HIBERNATION = 1,
	RK_STATE_DELTA_CONN_HIBERNATION_REMOVED = 2,
}

#[repr(C)]
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug)]
pub struct rk_state_delta {
	pub kind: rk_state_delta_kind,
	pub conn_id: rk_str,
	pub bytes: rk_bytes,
}

/// Answers `RK_EV_SERIALIZE_STATE` with the deltas to persist.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_reply_state(
	runtime: *mut rk_runtime,
	reply: u64,
	deltas: *const rk_state_delta,
	count: usize,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let mut owned = Vec::with_capacity(count);
		if count > 0 {
			if deltas.is_null() {
				return Err(FfiError::invalid_arg("deltas is null"));
			}
			// SAFETY: the caller promises `count` readable entries.
			for delta in unsafe { std::slice::from_raw_parts(deltas, count) } {
				// SAFETY: views are readable for the call.
				let bytes = unsafe { delta.bytes.to_vec() };
				let conn_id = unsafe { delta.conn_id.to_string()? };
				owned.push(match delta.kind {
					rk_state_delta_kind::RK_STATE_DELTA_ACTOR_STATE => {
						StateDelta::ActorState(bytes)
					}
					rk_state_delta_kind::RK_STATE_DELTA_CONN_HIBERNATION => {
						StateDelta::ConnHibernation {
							conn: conn_id,
							bytes,
						}
					}
					rk_state_delta_kind::RK_STATE_DELTA_CONN_HIBERNATION_REMOVED => {
						StateDelta::ConnHibernationRemoved(conn_id)
					}
				});
			}
		}
		let slot = take_slot(runtime, reply, "state", |slot| {
			matches!(slot, ReplySlot::State(_))
		})?;
		match slot {
			ReplySlot::State(tx) => stale_unless(tx.send(Ok(owned)).is_ok()),
			_ => Err(FfiError::invalid_arg("reply shape mismatch")),
		}
	})
}

/// Fails any callback. A non-empty `group` keeps the error structured
/// (group, code, message, JSON metadata); an empty group sends an unstructured
/// message that core sanitizes before it reaches a client.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_reply_error(
	runtime: *mut rk_runtime,
	reply: u64,
	group: rk_str,
	code: rk_str,
	message: rk_str,
	metadata_json: rk_str,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		// SAFETY: the caller promises the views are readable for the call.
		let error = unsafe { host_error(group, code, message, metadata_json)? };
		let slot = take_slot(runtime, reply, "error", |_| true)?;
		slot.fail(error)
	})
}

/// Builds the error a host hands back: structured when `group` is set.
pub(crate) unsafe fn host_error(
	group: rk_str,
	code: rk_str,
	message: rk_str,
	metadata_json: rk_str,
) -> Result<anyhow::Error, FfiError> {
	// SAFETY: forwarded from an entry point whose caller promises readable views.
	let group = unsafe { group.to_string()? };
	let code = unsafe { code.to_string()? };
	let message = unsafe { message.to_string()? };
	let metadata_json = unsafe { metadata_json.to_string()? };
	if group.is_empty() {
		return Ok(anyhow::anyhow!("{message}"));
	}
	let meta = if metadata_json.is_empty() {
		None
	} else {
		serde_json::value::RawValue::from_string(metadata_json).ok()
	};
	Ok(anyhow::Error::new(RivetError {
		kind: RivetErrorKind::Dynamic {
			group,
			code,
			default_message: message.clone(),
		},
		meta,
		message: Some(message),
		actor: None,
	}))
}

#[allow(
	clippy::disallowed_types,
	reason = "core's Response::from_parts takes its headers as a HashMap"
)]
pub(crate) unsafe fn headers_to_map(
	headers: *const rk_header,
	count: usize,
) -> Result<HashMap<String, String>, FfiError> {
	let mut map = HashMap::with_capacity(count);
	if count == 0 {
		return Ok(map);
	}
	if headers.is_null() {
		return Err(FfiError::invalid_arg("headers is null"));
	}
	// SAFETY: the caller promises `count` readable entries.
	for header in unsafe { std::slice::from_raw_parts(headers, count) } {
		// SAFETY: views are readable for the call.
		let name = unsafe { header.name.to_string()? };
		let value = unsafe { header.value.to_string()? };
		map.insert(name, value);
	}
	Ok(map)
}
