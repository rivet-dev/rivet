//! Synchronous remote-protocol progress on the existing guest-owned WebSocket.
//! No native transport or host SQL capability exists in this module.
use crate::{
	context::SharedContext,
	sqlite::{RemoteSqliteRequest, RemoteSqliteResponse, RemoteSqliteResponseEnvelope},
	utils::{
		RemoteSqliteConnectionSessionLostError, RemoteSqliteIndeterminateResultError,
		SqliteRequestTimeoutError,
	},
};
use anyhow::{Result, anyhow, bail};
use js_sys::{Function, Reflect, Uint8Array};
use rivet_envoy_protocol as protocol;
use std::sync::{
	Mutex,
	atomic::{AtomicBool, AtomicU32, Ordering},
};
use vbare::Versioned;
use wasm_bindgen::{JsCast, JsValue};

mod asynchronous;

const MAX_MESSAGE_BYTES: usize = 32 * 1024 * 1024;
#[derive(Clone)]
struct Socket {
	value: web_sys::WebSocket,
	session: u64,
	ingress: tokio::sync::mpsc::UnboundedSender<super::wasm::ConnectionEvent>,
}
// These handles are used only on the single local WASM JavaScript task set.
unsafe impl Send for Socket {}
unsafe impl Sync for Socket {}
#[derive(Default)]
pub(crate) struct State {
	pending: Mutex<std::collections::HashMap<u32, asynchronous::Pending>>,
	socket: Mutex<Option<Socket>>,
	pub(crate) active: AtomicBool,
	pub(crate) next_request: AtomicU32,
	pub(crate) failed: AtomicBool,
	pub(crate) sent: AtomicU32,
}
pub struct Scope<'a> {
	state: &'a State,
	shared: &'a SharedContext,
}
impl Scope<'_> {
	/// Whether `actor` has an asynchronous request on the wire. A synchronous request sent now
	/// would wait for the engine to finish that one first.
	pub fn has_pending(&self, actor: Option<&str>) -> bool {
		asynchronous::has_pending(self.shared, actor)
	}
	pub fn failed(&self) -> bool {
		self.state.failed.load(Ordering::Acquire)
	}
	pub fn sent(&self) -> u32 {
		self.state.sent.load(Ordering::Acquire)
	}
}
impl Drop for Scope<'_> {
	fn drop(&mut self) {
		self.state.active.store(false, Ordering::Release);
	}
}
fn function(socket: &web_sys::WebSocket, name: &str) -> Result<Function> {
	Reflect::get(socket.as_ref(), &JsValue::from_str(name))
		.map_err(js_error)?
		.dyn_into()
		.map_err(|_| anyhow!("WASM WebSocket transport does not support {name}"))
}
fn js_error(error: JsValue) -> anyhow::Error {
	anyhow!(error.as_string().unwrap_or_else(|| format!("{error:?}")))
}
pub(crate) fn install(
	shared: &SharedContext,
	socket: &web_sys::WebSocket,
	session: u64,
	ingress: tokio::sync::mpsc::UnboundedSender<super::wasm::ConnectionEvent>,
) {
	*shared.wasm_sync.socket.lock().unwrap() = Some(Socket {
		value: socket.clone(),
		session,
		ingress,
	});
}
/// Retires the physical socket with its logical session. Dropping JavaScript's
/// WebSocket handle does not close the connection as dropping a native stream does.
pub(crate) fn remove(shared: &SharedContext, session: u64) {
	asynchronous::retire(shared, session);
	let socket = {
		let mut guard = shared.wasm_sync.socket.lock().unwrap();
		if guard
			.as_ref()
			.is_some_and(|socket| socket.session == session)
		{
			guard.take()
		} else {
			None
		}
	};
	if let Some(socket) = socket {
		let state = socket.value.ready_state();
		if state == web_sys::WebSocket::OPEN || state == web_sys::WebSocket::CONNECTING {
			let _ = socket.value.close();
		}
	}
}
/// The supplied guest transport opts into atomic remote round trips through both hooks.
/// `receiveSync(timeoutMs)` must return the next frame from the same FIFO that feeds
/// `onmessage`, so a frame is never seen by both or overtaken, and throw once its deadline passes.
pub(crate) fn supported(shared: &SharedContext) -> bool {
	let socket = shared.wasm_sync.socket.lock().unwrap();
	let Some(socket) = socket.as_ref() else {
		return false;
	};
	function(&socket.value, "sendSync").is_ok() && function(&socket.value, "receiveSync").is_ok()
}
pub fn enter(shared: &SharedContext) -> Result<Scope<'_>> {
	let socket = shared
		.wasm_sync
		.socket
		.lock()
		.unwrap()
		.clone()
		.ok_or_else(|| anyhow!("WASM remote SQLite transport is not connected"))?;
	function(&socket.value, "sendSync")?;
	function(&socket.value, "receiveSync")?;
	if shared.wasm_sync.active.swap(true, Ordering::AcqRel) {
		bail!("synchronous WASM SQL is already active");
	}
	shared.wasm_sync.failed.store(false, Ordering::Release);
	shared.wasm_sync.sent.store(0, Ordering::Release);
	Ok(Scope {
		state: &shared.wasm_sync,
		shared,
	})
}
fn send(socket: &web_sys::WebSocket, data: &[u8]) -> Result<()> {
	if data.len() > MAX_MESSAGE_BYTES {
		bail!("WASM protocol message byte limit exceeded");
	}
	let value = function(socket, "sendSync")?
		.call1(socket.as_ref(), &Uint8Array::from(data))
		.map_err(js_error)?;
	if value.is_instance_of::<js_sys::Promise>() {
		bail!("sendSync returned a Promise");
	}
	Ok(())
}
fn check(shared: &SharedContext, socket: &Socket, expected: Option<u64>) -> Result<()> {
	let current = shared.connection_session.load(Ordering::Acquire);
	if current == 0
		|| current != socket.session
		|| current <= shared.expired_connection_session.load(Ordering::Acquire)
		|| expected.is_some_and(|session| session != current)
	{
		return Err(anyhow!(RemoteSqliteConnectionSessionLostError {
			expected: expected.unwrap_or(socket.session),
			current: (current != 0).then_some(current)
		}));
	}
	if shared.shutting_down.load(Ordering::Acquire)
		|| socket.value.ready_state() != web_sys::WebSocket::OPEN
	{
		bail!("WASM protocol connection is stopping");
	}
	Ok(())
}
pub(crate) fn request(
	shared: &SharedContext,
	request: RemoteSqliteRequest,
	expected: Option<u64>,
) -> Result<RemoteSqliteResponseEnvelope> {
	let socket = shared
		.wasm_sync
		.socket
		.lock()
		.unwrap()
		.clone()
		.ok_or_else(|| anyhow!("WASM remote SQLite transport is not connected"))?;
	check(shared, &socket, expected)?;
	let operation = request.kind();
	let id = shared
		.wasm_sync
		.next_request
		.try_update(Ordering::AcqRel, Ordering::Acquire, |id| id.checked_add(1))
		.map_err(|_| anyhow!("remote SQLite request identifiers exhausted"))?;
	let message = crate::sqlite::remote_sqlite_request_to_message(id, request);
	let encoded =
		crate::protocol::versioned::ToRivet::serialize(&message, protocol::PROTOCOL_VERSION)?;
	let deadline = js_sys::Date::now() + crate::kv::KV_EXPIRE_MS as f64;
	let mut sent = false;
	let result = (|| -> Result<RemoteSqliteResponse> {
		check(shared, &socket, expected)?;
		sent = true;
		shared.wasm_sync.sent.fetch_add(1, Ordering::Relaxed);
		send(&socket.value, &encoded)?;
		loop {
			check(shared, &socket, expected)?;
			let message = receive(shared, &socket, deadline, operation)?;
			let message = match message {
				protocol::ToEnvoy::ToEnvoySqliteExecResponse(value) if value.request_id == id => {
					return Ok(RemoteSqliteResponse::Exec(value.data));
				}
				protocol::ToEnvoy::ToEnvoySqliteExecuteResponse(value)
					if value.request_id == id =>
				{
					return Ok(RemoteSqliteResponse::Execute(value.data));
				}
				protocol::ToEnvoy::ToEnvoySqliteExecuteBatchResponse(value)
					if value.request_id == id =>
				{
					return Ok(RemoteSqliteResponse::ExecuteBatch(value.data));
				}
				protocol::ToEnvoy::ToEnvoyPing(ping) => {
					if let Some(pong) = super::encode_pong(shared, ping) {
						send(&socket.value, &pong)?;
					}
					continue;
				}
				message => message,
			};
			if let Err(message) = asynchronous::complete(shared, socket.session, message) {
				defer(&socket, message)?;
			}
		}
	})();
	match result {
		Ok(response) => reply(response, socket.session, operation),
		Err(error) if !sent => Err(error),
		// Only this request's outcome is unknown. Its late reply finds no waiter, so the normal
		// ingress logs and drops it, and the connection stays up for every other actor.
		Err(error) if error.downcast_ref::<SqliteRequestTimeoutError>().is_some() => Err(error),
		Err(error) => {
			// The transport failed mid-request, so frames may be lost: the session ends.
			shared.wasm_sync.failed.store(true, Ordering::Release);
			shared
				.expired_connection_session
				.fetch_max(socket.session, Ordering::AcqRel);
			remove(shared, socket.session);
			Err(anyhow!(RemoteSqliteIndeterminateResultError { operation })
				.context(error.to_string()))
		}
	}
}

/// Queues a frame read during a synchronous call on the ordered ingress, behind the frames
/// `onmessage` already queued. Nothing drains ingress while the call blocks, so order holds.
fn defer(socket: &Socket, message: protocol::ToEnvoy) -> Result<()> {
	socket
		.ingress
		.send(super::wasm::ConnectionEvent::Deferred(message))
		.map_err(|_| anyhow!("WASM protocol ingress closed during synchronous SQL"))
}

pub(crate) async fn request_async(
	shared: &SharedContext,
	request: RemoteSqliteRequest,
	expected: Option<u64>,
) -> Result<RemoteSqliteResponseEnvelope> {
	asynchronous::request(shared, request, expected).await
}
pub(crate) fn try_complete_async_bytes(shared: &SharedContext, session: u64, data: &[u8]) -> bool {
	asynchronous::try_complete_bytes(shared, session, data)
}
fn receive(
	shared: &SharedContext,
	socket: &Socket,
	deadline: f64,
	operation: &'static str,
) -> Result<protocol::ToEnvoy> {
	check(shared, socket, None)?;
	let remaining = deadline - js_sys::Date::now();
	if remaining <= 0.0 {
		return Err(anyhow!(SqliteRequestTimeoutError {
			operation,
			sent: true
		}));
	}
	let data = match function(&socket.value, "receiveSync")?
		.call1(socket.value.as_ref(), &JsValue::from_f64(remaining))
	{
		Ok(data) => data,
		// The hook throws once its deadline passes. That is this request's timeout, not a
		// broken transport, so the session survives it.
		Err(_) if js_sys::Date::now() >= deadline => {
			return Err(anyhow!(SqliteRequestTimeoutError {
				operation,
				sent: true
			}));
		}
		Err(error) => return Err(js_error(error)),
	};
	if !data.is_instance_of::<Uint8Array>() {
		if js_sys::Date::now() >= deadline {
			return Err(anyhow!(SqliteRequestTimeoutError {
				operation,
				sent: true
			}));
		}
		bail!("receiveSync must return protocol bytes synchronously");
	}
	let data = Uint8Array::new(&data).to_vec();
	if data.len() > MAX_MESSAGE_BYTES {
		bail!("WASM protocol message byte limit exceeded");
	}
	let message =
		crate::protocol::versioned::ToEnvoy::decode_body(data.into(), protocol::PROTOCOL_VERSION)?;
	Ok(message)
}
/// The engine's answer that it cannot tell whether a sent request took effect is handled like a
/// reply lost to a disconnect, as on native.
fn reply(
	response: RemoteSqliteResponse,
	session: u64,
	operation: &'static str,
) -> Result<RemoteSqliteResponseEnvelope> {
	if crate::sqlite::indeterminate_reply(&response).is_some() {
		return Err(anyhow!(RemoteSqliteIndeterminateResultError { operation }));
	}
	Ok(RemoteSqliteResponseEnvelope { response, session })
}
