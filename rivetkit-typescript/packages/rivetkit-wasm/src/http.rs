//! Streaming bindings use the same bounded queues and chunk sizes as N-API.
use std::sync::Arc;

use js_sys::Uint8Array;
use rivetkit_core::{HttpRequestBodyStream, ResponseChunk};
use tokio::sync::{Mutex, mpsc};
use tokio_util::sync::CancellationToken;
use wasm_bindgen::prelude::*;

#[wasm_bindgen(js_name = HttpResponseBodyStream)]
pub struct WasmHttpResponseBodyStream {
	tx: Arc<Mutex<Option<mpsc::Sender<ResponseChunk>>>>,
	closed_tx: mpsc::Sender<ResponseChunk>,
}

impl WasmHttpResponseBodyStream {
	pub(crate) fn new(tx: mpsc::Sender<ResponseChunk>) -> Self {
		Self {
			tx: Arc::new(Mutex::new(Some(tx.clone()))),
			closed_tx: tx,
		}
	}
}

#[wasm_bindgen(js_class = HttpResponseBodyStream)]
impl WasmHttpResponseBodyStream {
	pub async fn cancelled(&self) {
		self.closed_tx.closed().await;
	}

	pub async fn write(&self, chunk: Uint8Array) -> Result<(), JsValue> {
		let tx = self.tx.lock().await;
		let tx = tx
			.as_ref()
			.ok_or_else(|| JsValue::from_str("http response body stream is already closed"))?;
		let length = chunk.length() as usize;
		let mut offset = 0usize;
		while offset < length {
			let end = offset
				.saturating_add(rivetkit_core::HTTP_BODY_MAX_CHUNK_SIZE)
				.min(length);
			let data = chunk.subarray(offset as u32, end as u32).to_vec();
			tx.send(ResponseChunk::Data {
				data,
				finish: false,
			})
			.await
			.map_err(|_| JsValue::from_str("http response body stream receiver dropped"))?;
			offset = end;
		}
		Ok(())
	}

	pub async fn end(&self) -> Result<(), JsValue> {
		let tx = self
			.tx
			.lock()
			.await
			.take()
			.ok_or_else(|| JsValue::from_str("http response body stream is already closed"))?;
		tx.send(ResponseChunk::Data {
			data: Vec::new(),
			finish: true,
		})
		.await
		.map_err(|_| JsValue::from_str("http response body stream receiver dropped"))
	}

	pub async fn error(&self, message: String) -> Result<(), JsValue> {
		let tx = self
			.tx
			.lock()
			.await
			.take()
			.ok_or_else(|| JsValue::from_str("http response body stream is already closed"))?;
		tx.send(ResponseChunk::Error(message))
			.await
			.map_err(|_| JsValue::from_str("http response body stream receiver dropped"))
	}
}

#[wasm_bindgen(js_name = HttpRequestBodyStream)]
pub struct WasmHttpRequestBodyStream {
	initial_body: Mutex<Option<Vec<u8>>>,
	rx: Mutex<Option<HttpRequestBodyStream>>,
	cancel: CancellationToken,
}

impl WasmHttpRequestBodyStream {
	pub(crate) fn new(initial_body: Vec<u8>, rx: HttpRequestBodyStream) -> Self {
		Self {
			initial_body: Mutex::new(Some(initial_body)),
			rx: Mutex::new(Some(rx)),
			cancel: CancellationToken::new(),
		}
	}
}

#[wasm_bindgen(js_class = HttpRequestBodyStream)]
impl WasmHttpRequestBodyStream {
	pub async fn read(&self) -> Result<JsValue, JsValue> {
		if self.cancel.is_cancelled() {
			return Ok(JsValue::NULL);
		}
		if let Some(initial) = self.initial_body.lock().await.take() {
			if self.cancel.is_cancelled() {
				return Ok(JsValue::NULL);
			}
			if !initial.is_empty() {
				return Ok(super::bytes_to_js(&initial));
			}
		}
		let mut rx = self.rx.lock().await;
		let Some(rx) = rx.as_mut() else {
			return Ok(JsValue::NULL);
		};
		tokio::select! {
			biased;
			_ = self.cancel.cancelled() => Ok(JsValue::NULL),
			chunk = rx.recv() => match chunk {
				Ok(Some(chunk)) => Ok(super::bytes_to_js(&chunk)),
				Ok(None) => Ok(JsValue::NULL),
				Err(error) => Err(JsValue::from_str(&format!("streaming request body aborted: {error}"))),
			}
		}
	}

	pub async fn cancel(&self) {
		self.cancel.cancel();
		self.initial_body.lock().await.take();
		self.rx.lock().await.take();
	}
}
