//! Streaming HTTP response bodies. `rk_reply_http_stream` sends the status
//! and headers and hands the host a stream handle; the body follows as
//! `rk_http_stream_write` operations. Each write completes once core has
//! accepted the chunk, so a slow reader applies backpressure to the host
//! through the completion queue instead of growing a buffer in the library.

use std::sync::Arc;

use rivetkit_core::{HTTP_BODY_MAX_CHUNK_SIZE, ResponseChunk};
use tokio::sync::mpsc;

use crate::cq::CompletionQueue;
use crate::handles::HandleKind;
use crate::payloads::OpResult;
use crate::registry::submit;
use crate::runtime::{enter, rk_runtime};
use crate::types::{FfiError, rk_bytes, rk_error, rk_status, rk_str};

pub(crate) struct FfiHttpStream {
	// Forced-sync: taken by `end` or `error` from a plain C entry point.
	tx: parking_lot::Mutex<Option<mpsc::Sender<ResponseChunk>>>,
	/// Kept beside `tx` so `rk_http_stream_closed_watch` can observe the
	/// reader going away even after the body was ended.
	closed_probe: mpsc::Sender<ResponseChunk>,
	cq: Arc<CompletionQueue>,
}

impl FfiHttpStream {
	pub(crate) fn new(tx: mpsc::Sender<ResponseChunk>, cq: Arc<CompletionQueue>) -> Self {
		Self {
			tx: parking_lot::Mutex::new(Some(tx.clone())),
			closed_probe: tx,
			cq,
		}
	}

	fn sender(&self) -> Result<mpsc::Sender<ResponseChunk>, FfiError> {
		self.tx
			.lock()
			.clone()
			.ok_or_else(|| FfiError::invalid_state("http response stream was already ended"))
	}

	fn take_sender(&self) -> Result<mpsc::Sender<ResponseChunk>, FfiError> {
		self.tx
			.lock()
			.take()
			.ok_or_else(|| FfiError::invalid_state("http response stream was already ended"))
	}
}

fn get_stream(runtime: &rk_runtime, stream: u64) -> Result<Arc<FfiHttpStream>, FfiError> {
	runtime
		.slab
		.get::<FfiHttpStream>(stream, HandleKind::HttpStream)
}

fn reader_gone() -> anyhow::Error {
	anyhow::anyhow!("http response body reader went away")
}

/// Appends `data` to the body; completes with `RK_OP_UNIT` once core
/// accepted every chunk. Fails with `RK_STATUS_INVALID_STATE` after the
/// stream was ended, and the completion carries an error if the reader went
/// away first.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_http_stream_write(
	runtime: *mut rk_runtime,
	stream: u64,
	data: rk_bytes,
	user_data: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let stream = get_stream(runtime, stream)?;
		let tx = stream.sender()?;
		// SAFETY: the caller promises the view is readable for the call.
		let data = unsafe { data.to_vec() };
		submit(runtime, Arc::clone(&stream.cq), user_data, async move {
			for chunk in data.chunks(HTTP_BODY_MAX_CHUNK_SIZE) {
				tx.send(ResponseChunk::Data {
					data: chunk.to_vec(),
					finish: false,
				})
				.await
				.map_err(|_| reader_gone())?;
			}
			Ok(OpResult::Unit)
		});
		Ok(())
	})
}

/// Finishes the body; completes with `RK_OP_UNIT`. No writes may follow.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_http_stream_end(
	runtime: *mut rk_runtime,
	stream: u64,
	user_data: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let stream = get_stream(runtime, stream)?;
		let tx = stream.take_sender()?;
		submit(runtime, Arc::clone(&stream.cq), user_data, async move {
			tx.send(ResponseChunk::Data {
				data: Vec::new(),
				finish: true,
			})
			.await
			.map_err(|_| reader_gone())?;
			Ok(OpResult::Unit)
		});
		Ok(())
	})
}

/// Aborts the body with an error the reader sees as a failed transfer;
/// completes with `RK_OP_UNIT`. No writes may follow.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_http_stream_error(
	runtime: *mut rk_runtime,
	stream: u64,
	message: rk_str,
	user_data: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let stream = get_stream(runtime, stream)?;
		// SAFETY: the caller promises the view is readable for the call.
		let message = unsafe { message.to_string()? };
		let tx = stream.take_sender()?;
		submit(runtime, Arc::clone(&stream.cq), user_data, async move {
			tx.send(ResponseChunk::Error(message))
				.await
				.map_err(|_| reader_gone())?;
			Ok(OpResult::Unit)
		});
		Ok(())
	})
}

/// Completes with `RK_OP_UNIT` once the reader of the body went away, which
/// is how a host learns that the client disconnected mid-stream. The
/// completion never arrives if the stream is released first.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_http_stream_closed_watch(
	runtime: *mut rk_runtime,
	stream: u64,
	user_data: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let stream = get_stream(runtime, stream)?;
		let probe = stream.closed_probe.clone();
		submit(runtime, Arc::clone(&stream.cq), user_data, async move {
			probe.closed().await;
			Ok(OpResult::Unit)
		});
		Ok(())
	})
}

/// Releases the stream handle. A body that was neither ended nor failed is
/// cut off, which the reader sees as a failed transfer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_http_stream_release(
	runtime: *mut rk_runtime,
	stream: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		runtime
			.slab
			.remove::<FfiHttpStream>(stream, HandleKind::HttpStream)?;
		Ok(())
	})
}
