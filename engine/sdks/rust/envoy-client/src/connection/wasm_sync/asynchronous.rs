//! Asynchronous replies on the same guest-owned remote SQLite connection.
//! No application callback is invoked by reply demultiplexing or synchronous progress.
use super::*;
use rivet_metrics::GaugeGuardExt;
use std::time::Duration;
use tokio::sync::oneshot;

const MAX_PENDING_REQUESTS: usize = 1024;
pub(super) struct Pending {
	session: u64,
	actor: protocol::Id,
	operation: &'static str,
	response: oneshot::Sender<Result<RemoteSqliteResponseEnvelope>>,
	_inflight: rivet_metrics::IntGaugeGuard,
}

pub(super) fn retire(shared: &SharedContext, session: u64) {
	let retired = {
		let mut pending = shared.wasm_sync.pending.lock().unwrap();
		let ids: Vec<_> = pending
			.iter()
			.filter(|(_, p)| p.session == session)
			.map(|(id, _)| *id)
			.collect();
		ids.into_iter()
			.filter_map(|id| pending.remove(&id))
			.collect::<Vec<_>>()
	};
	for pending in retired {
		let _ = pending
			.response
			.send(Err(anyhow!(RemoteSqliteIndeterminateResultError {
				operation: pending.operation
			})));
	}
}
fn invalidate(shared: &SharedContext, session: u64) {
	shared.wasm_sync.failed.store(true, Ordering::Release);
	shared
		.expired_connection_session
		.fetch_max(session, Ordering::AcqRel);
	super::remove(shared, session);
}
struct RequestGuard<'a> {
	shared: &'a SharedContext,
	id: u32,
}
impl Drop for RequestGuard<'_> {
	fn drop(&mut self) {
		let pending = self
			.shared
			.wasm_sync
			.pending
			.lock()
			.unwrap()
			.remove(&self.id);
		if let Some(pending) = pending {
			// Only a closed coordinator drops a request before its reply, so the actor is already
			// stopping. The late reply finds no waiter, and the connection stays up for other actors.
			let _ = pending
				.response
				.send(Err(anyhow!(RemoteSqliteIndeterminateResultError {
					operation: pending.operation
				})));
		}
	}
}

pub(super) async fn request(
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
	let actor = match &request {
		RemoteSqliteRequest::Exec(value) => value.actor_id.clone(),
		RemoteSqliteRequest::Execute(value) => value.actor_id.clone(),
		RemoteSqliteRequest::ExecuteBatch(value) => value.actor_id.clone(),
	};
	let id = shared
		.wasm_sync
		.next_request
		.try_update(Ordering::AcqRel, Ordering::Acquire, |id| id.checked_add(1))
		.map_err(|_| anyhow!("remote SQLite request identifiers exhausted"))?;
	let message = crate::sqlite::remote_sqlite_request_to_message(id, request);
	let encoded =
		crate::protocol::versioned::ToRivet::serialize(&message, protocol::PROTOCOL_VERSION)?;
	if encoded.len() > MAX_MESSAGE_BYTES {
		bail!("WASM protocol message byte limit exceeded");
	}
	let deadline = js_sys::Date::now() + crate::kv::KV_EXPIRE_MS as f64;
	let (response, receive) = oneshot::channel();
	{
		let mut pending = shared.wasm_sync.pending.lock().unwrap();
		if pending.len() >= MAX_PENDING_REQUESTS {
			bail!(
				"WASM remote SQLite pending request limit exceeded (1024); reduce concurrent SQL requests"
			);
		}
		if pending.len() == MAX_PENDING_REQUESTS * 3 / 4 {
			tracing::warn!(
				limit = MAX_PENDING_REQUESTS,
				"WASM remote SQLite pending requests near capacity"
			);
		}
		pending.insert(
			id,
			Pending {
				session: socket.session,
				actor,
				operation,
				response,
				_inflight: crate::metrics::REMOTE_SQLITE_REQUESTS_INFLIGHT.inc_guard(),
			},
		);
	}
	let _request = RequestGuard { shared, id };
	if let Err(error) = check(shared, &socket, expected).and_then(|_| send(&socket.value, &encoded))
	{
		invalidate(shared, socket.session);
		return Err(
			anyhow!(RemoteSqliteIndeterminateResultError { operation }).context(error.to_string())
		);
	}
	let remaining = (deadline - js_sys::Date::now()).max(0.0) as u64;
	tokio::select! {
		// A reply delivered while a synchronous call blocked the thread wins over the deadline.
		biased;
		response = receive => response.map_err(|_| anyhow!("WASM remote SQLite reply channel closed"))?,
		_ = crate::utils::sleep(Duration::from_millis(remaining)) => {
			// As on native, a timeout fails only this request; core retires its actor's generation.
			shared.wasm_sync.pending.lock().unwrap().remove(&id);
			Err(anyhow!(SqliteRequestTimeoutError { operation, sent: true }))
		}
	}
}

/// Complete only an exact pending request on its owning physical session.
/// All other messages stay on the normal ordered protocol ingress.
pub(super) fn complete(
	shared: &SharedContext,
	session: u64,
	message: protocol::ToEnvoy,
) -> std::result::Result<protocol::Id, protocol::ToEnvoy> {
	let id = match &message {
		protocol::ToEnvoy::ToEnvoySqliteExecResponse(value) => value.request_id,
		protocol::ToEnvoy::ToEnvoySqliteExecuteResponse(value) => value.request_id,
		protocol::ToEnvoy::ToEnvoySqliteExecuteBatchResponse(value) => value.request_id,
		protocol::ToEnvoy::ToEnvoyInit(_)
		| protocol::ToEnvoy::ToEnvoyCommands(_)
		| protocol::ToEnvoy::ToEnvoyAckEvents(_)
		| protocol::ToEnvoy::ToEnvoyKvResponse(_)
		| protocol::ToEnvoy::ToEnvoyTunnelMessage(_)
		| protocol::ToEnvoy::ToEnvoyPing(_)
		| protocol::ToEnvoy::ToEnvoySqliteGetPagesResponse(_)
		| protocol::ToEnvoy::ToEnvoySqliteCommitResponse(_)
		| protocol::ToEnvoy::ToEnvoySqliteCommitStageBeginResponse(_)
		| protocol::ToEnvoy::ToEnvoySqliteCommitStageSegmentResponse(_)
		| protocol::ToEnvoy::ToEnvoySqliteCommitFinalizeResponse(_)
		| protocol::ToEnvoy::ToEnvoySqliteProveTail(_)
		| protocol::ToEnvoy::ToEnvoyPreConnect(_) => return Err(message),
	};
	let pending = {
		let mut pending = shared.wasm_sync.pending.lock().unwrap();
		if !pending
			.get(&id)
			.is_some_and(|entry| entry.session == session)
			|| shared.connection_session.load(Ordering::Acquire) != session
			|| session <= shared.expired_connection_session.load(Ordering::Acquire)
		{
			return Err(message);
		}
		pending.remove(&id).expect("matching pending SQL request")
	};
	let response = match message {
		protocol::ToEnvoy::ToEnvoySqliteExecResponse(value) => {
			RemoteSqliteResponse::Exec(value.data)
		}
		protocol::ToEnvoy::ToEnvoySqliteExecuteResponse(value) => {
			RemoteSqliteResponse::Execute(value.data)
		}
		protocol::ToEnvoy::ToEnvoySqliteExecuteBatchResponse(value) => {
			RemoteSqliteResponse::ExecuteBatch(value.data)
		}
		_ => unreachable!("response kind checked before removing request"),
	};
	let reply = match crate::sqlite::indeterminate_reply(&response) {
		Some(_) => Err(anyhow!(RemoteSqliteIndeterminateResultError {
			operation: pending.operation
		})),
		None => Ok(RemoteSqliteResponseEnvelope { response, session }),
	};
	let _ = pending.response.send(reply);
	Ok(pending.actor)
}

pub(super) fn try_complete_bytes(shared: &SharedContext, session: u64, data: &[u8]) -> bool {
	if session == 0 || shared.wasm_sync.pending.lock().unwrap().is_empty() {
		return false;
	}
	// Decode failures and non-SQL frames still go through the original decoder,
	// preserving its hard errors, ping lane, latency profile and message ordering. Only a SQL
	// reply is decoded here; every other frame is viewed in place and left untouched.
	let Ok(view) = crate::protocol::versioned::ToEnvoy::open_body(
		vbare::Bytes::copy_from_slice(data),
		protocol::PROTOCOL_VERSION,
	) else {
		return false;
	};
	match view.get() {
		protocol::ToEnvoyRef::ToEnvoySqliteExecResponse(_)
		| protocol::ToEnvoyRef::ToEnvoySqliteExecuteResponse(_)
		| protocol::ToEnvoyRef::ToEnvoySqliteExecuteBatchResponse(_) => {
			complete(shared, session, view.to_owned()).is_ok()
		}
		protocol::ToEnvoyRef::ToEnvoyInit(_)
		| protocol::ToEnvoyRef::ToEnvoyCommands(_)
		| protocol::ToEnvoyRef::ToEnvoyAckEvents(_)
		| protocol::ToEnvoyRef::ToEnvoyKvResponse(_)
		| protocol::ToEnvoyRef::ToEnvoyTunnelMessage(_)
		| protocol::ToEnvoyRef::ToEnvoyPing(_)
		| protocol::ToEnvoyRef::ToEnvoySqliteGetPagesResponse(_)
		| protocol::ToEnvoyRef::ToEnvoySqliteCommitResponse(_)
		| protocol::ToEnvoyRef::ToEnvoySqliteCommitStageBeginResponse(_)
		| protocol::ToEnvoyRef::ToEnvoySqliteCommitStageSegmentResponse(_)
		| protocol::ToEnvoyRef::ToEnvoySqliteCommitFinalizeResponse(_)
		| protocol::ToEnvoyRef::ToEnvoySqliteProveTail(_)
		| protocol::ToEnvoyRef::ToEnvoyPreConnect(_) => false,
	}
}

/// Whether `actor` (or any actor) has an asynchronous request awaiting its reply.
pub(super) fn has_pending(shared: &SharedContext, actor: Option<&str>) -> bool {
	shared
		.wasm_sync
		.pending
		.lock()
		.unwrap()
		.values()
		.any(|entry| actor.is_none_or(|actor| actor == &*entry.actor))
}
