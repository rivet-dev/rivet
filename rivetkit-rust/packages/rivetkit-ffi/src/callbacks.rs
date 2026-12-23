//! The `RuntimeCallbacks` implementation: every callback becomes one
//! completion on the queue plus a reply slot the host answers. Core owns the
//! lifecycle order, budgets and defaults; this file only ferries data.

use std::sync::Arc;

use anyhow::Result;
use parking_lot::Mutex;
use rivetkit_core::error::ActorLifecycle;
use rivetkit_core::runtime::RuntimeSpawner;
use rivetkit_core::{
	ActionCall, ActorContext, ActorHttpResponse, CallbackKind, ConnHandle, MigrateCall,
	QueueSendCall, QueueSendResult, Request, RunWake, RuntimeBoxFuture, RuntimeCallbacks,
	SerializeStateReason, StartInfo, StateDelta, WebSocket, boxed_runtime_future,
};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use crate::actor_ctx::FfiActorContext;
use crate::cancel::FfiCancelToken;
use crate::conn::FfiConn;
use crate::cq::{CompletionQueue, Lane};
use crate::handles::{HandleKind, Slab};
use crate::payloads::{
	Completion, Payload, http_req_from_core, rk_actor_end_reason, rk_event_kind,
	rk_serialize_reason,
};
use crate::reply::{ReplySlot, discard_reply, register_reply};
use crate::websocket::FfiWebSocket;

/// Bits of the callback mask a host passes to `rk_actor_factory_new`. The
/// `RK_EV_ACTOR_STARTING` event is always delivered and is not maskable.
pub const RK_CALLBACK_ON_MIGRATE: u64 = 1 << 0;
pub const RK_CALLBACK_CREATE_STATE: u64 = 1 << 1;
pub const RK_CALLBACK_ON_CREATE: u64 = 1 << 2;
pub const RK_CALLBACK_CREATE_VARS: u64 = 1 << 3;
pub const RK_CALLBACK_ON_WAKE: u64 = 1 << 4;
pub const RK_CALLBACK_ON_BEFORE_ACTOR_START: u64 = 1 << 5;
pub const RK_CALLBACK_RUN: u64 = 1 << 6;
pub const RK_CALLBACK_ACTION: u64 = 1 << 7;
pub const RK_CALLBACK_ON_BEFORE_ACTION_RESPONSE: u64 = 1 << 8;
pub const RK_CALLBACK_ON_REQUEST: u64 = 1 << 9;
pub const RK_CALLBACK_ON_QUEUE_SEND: u64 = 1 << 10;
pub const RK_CALLBACK_ON_WEBSOCKET: u64 = 1 << 11;
pub const RK_CALLBACK_ON_BEFORE_CONNECT: u64 = 1 << 12;
pub const RK_CALLBACK_CREATE_CONN_STATE: u64 = 1 << 13;
pub const RK_CALLBACK_ON_CONNECT: u64 = 1 << 14;
pub const RK_CALLBACK_ON_DISCONNECT: u64 = 1 << 15;
pub const RK_CALLBACK_ON_BEFORE_SUBSCRIBE: u64 = 1 << 16;
pub const RK_CALLBACK_SERIALIZE_STATE: u64 = 1 << 17;
pub const RK_CALLBACK_WORKFLOW_HISTORY: u64 = 1 << 18;
pub const RK_CALLBACK_WORKFLOW_REPLAY: u64 = 1 << 19;
pub const RK_CALLBACK_ON_SLEEP: u64 = 1 << 20;
pub const RK_CALLBACK_ON_DESTROY: u64 = 1 << 21;

fn mask_bit(kind: CallbackKind) -> Option<u64> {
	Some(match kind {
		CallbackKind::StartBegin => return None,
		// Fork hooks are not on the C ABI yet, so forked actors start without one.
		CallbackKind::Fork => return None,
		CallbackKind::Migrate => RK_CALLBACK_ON_MIGRATE,
		CallbackKind::CreateState => RK_CALLBACK_CREATE_STATE,
		CallbackKind::Create => RK_CALLBACK_ON_CREATE,
		CallbackKind::CreateVars => RK_CALLBACK_CREATE_VARS,
		CallbackKind::Wake => RK_CALLBACK_ON_WAKE,
		CallbackKind::BeforeActorStart => RK_CALLBACK_ON_BEFORE_ACTOR_START,
		CallbackKind::Run => RK_CALLBACK_RUN,
		CallbackKind::Action => RK_CALLBACK_ACTION,
		CallbackKind::BeforeActionResponse => RK_CALLBACK_ON_BEFORE_ACTION_RESPONSE,
		CallbackKind::Request => RK_CALLBACK_ON_REQUEST,
		CallbackKind::QueueSend => RK_CALLBACK_ON_QUEUE_SEND,
		CallbackKind::WebSocket => RK_CALLBACK_ON_WEBSOCKET,
		CallbackKind::BeforeConnect => RK_CALLBACK_ON_BEFORE_CONNECT,
		CallbackKind::CreateConnState => RK_CALLBACK_CREATE_CONN_STATE,
		CallbackKind::Connect => RK_CALLBACK_ON_CONNECT,
		CallbackKind::DisconnectFinal => RK_CALLBACK_ON_DISCONNECT,
		CallbackKind::BeforeSubscribe => RK_CALLBACK_ON_BEFORE_SUBSCRIBE,
		CallbackKind::SerializeState => RK_CALLBACK_SERIALIZE_STATE,
		CallbackKind::WorkflowHistory => RK_CALLBACK_WORKFLOW_HISTORY,
		CallbackKind::WorkflowReplay => RK_CALLBACK_WORKFLOW_REPLAY,
		CallbackKind::Sleep => RK_CALLBACK_ON_SLEEP,
		CallbackKind::Destroy => RK_CALLBACK_ON_DESTROY,
	})
}

/// Per-generation host state, stored in core's `CallbackActorState`.
pub(crate) struct FfiActorState {
	/// The actor context handle issued at `RK_EV_ACTOR_STARTING` and repeated
	/// on every later event. The host releases it after `RK_EV_ACTOR_ENDED`.
	pub(crate) actor: u64,
	// Forced-sync: appended from callback entry points, swept once at the end.
	pub(crate) replies: Mutex<Vec<u64>>,
}

pub(crate) struct FfiCallbacks {
	pub(crate) cq: Arc<CompletionQueue>,
	pub(crate) slab: Arc<Slab>,
	pub(crate) mask: u64,
	pub(crate) streams_request_body: bool,
	pub(crate) ws_inbox_capacity: usize,
}

impl FfiCallbacks {
	fn actor_handle(&self, ctx: &ActorContext) -> Result<u64> {
		let state = ctx
			.callback_state()
			.ok_or_else(|| anyhow::anyhow!("actor has no callback runtime state"))?;
		state
			.host_state::<FfiActorState>()
			.map(|state| state.actor)
			.ok_or_else(|| anyhow::anyhow!("actor has no ffi host state"))
	}

	fn remember_reply(&self, ctx: &ActorContext, reply: u64) {
		let Some(state) = ctx.callback_state() else {
			return;
		};
		if let Some(host) = state.host_state::<FfiActorState>() {
			host.replies.lock().push(reply);
		}
	}

	/// Registers a reply slot, pushes the event and returns a future for the
	/// host's answer. A full queue fails before anything is awaited.
	#[allow(
		clippy::too_many_arguments,
		reason = "one call site per callback spells out every field of the completion"
	)]
	fn issue<T>(
		&self,
		ctx: &ActorContext,
		lane: Lane,
		kind: rk_event_kind,
		make_slot: fn(oneshot::Sender<Result<T>>) -> ReplySlot,
		invocation: u64,
		cancel: u64,
		payload: Payload,
	) -> RuntimeBoxFuture<Result<T>>
	where
		T: Send + 'static,
	{
		let actor = match self.actor_handle(ctx) {
			Ok(actor) => actor,
			Err(error) => return boxed_runtime_future(async move { Err(error) }),
		};
		let (reply, rx) = register_reply(&self.slab, Arc::clone(&self.cq), make_slot);
		self.remember_reply(ctx, reply);
		let mut completion = Completion::new(kind, payload);
		completion.actor = actor;
		completion.invocation = invocation;
		completion.reply = reply;
		completion.cancel = cancel;
		if let Err(error) = self.cq.push(lane, completion) {
			discard_reply(&self.slab, reply);
			if invocation != 0 {
				let _ = self
					.slab
					.remove::<FfiActorContext>(invocation, HandleKind::ActorContext);
			}
			if cancel != 0 {
				let _ = self
					.slab
					.remove::<FfiCancelToken>(cancel, HandleKind::CancelToken);
			}
			let error = error
				.error
				.unwrap_or_else(|| anyhow::anyhow!("completion queue refused the event"));
			return boxed_runtime_future(async move { Err(error) });
		}
		boxed_runtime_future(async move {
			match rx.await {
				Ok(result) => result,
				Err(_) => Err(ActorLifecycle::DroppedReply.build()),
			}
		})
	}

	fn invocation_handle(&self, ctx: &ActorContext) -> u64 {
		self.slab.insert(
			HandleKind::ActorContext,
			Arc::new(FfiActorContext {
				ctx: ctx.clone(),
				cq: Arc::clone(&self.cq),
			}),
		)
	}

	fn cancel_handle(&self, token: CancellationToken) -> u64 {
		self.slab.insert(
			HandleKind::CancelToken,
			Arc::new(FfiCancelToken {
				token,
				cq: Arc::clone(&self.cq),
			}),
		)
	}

	pub(crate) fn conn_handle(&self, conn: ConnHandle) -> u64 {
		self.slab.insert(
			HandleKind::Conn,
			Arc::new(FfiConn {
				conn,
				cq: Arc::clone(&self.cq),
			}),
		)
	}

	fn request_payload(&self, request: &Request) -> Payload {
		Payload::Request(http_req_from_core(request))
	}

	/// Emits the end-of-generation event and drops every unanswered reply
	/// slot issued for it.
	pub(crate) fn actor_ended(&self, ctx: &ActorContext, reason: rk_actor_end_reason) {
		let Some(state) = ctx.callback_state() else {
			return;
		};
		let Some(host) = state.host_state::<FfiActorState>() else {
			return;
		};
		let replies: Vec<u64> = std::mem::take(&mut *host.replies.lock());
		for reply in replies {
			discard_reply(&self.slab, reply);
		}
		let mut completion = Completion::new(
			rk_event_kind::RK_EV_ACTOR_ENDED,
			Payload::ActorEnded { reason },
		);
		completion.actor = host.actor;
		if let Err(error) = self.cq.push(Lane::Lifecycle, completion) {
			tracing::warn!(
				actor_id = %ctx.actor_id(),
				status = ?error.status,
				"failed to deliver actor ended event; the host will not release the actor"
			);
		}
	}
}

impl RuntimeCallbacks for FfiCallbacks {
	fn implements(&self, callback: CallbackKind) -> bool {
		match mask_bit(callback) {
			None => true,
			Some(bit) => self.mask & bit != 0,
		}
	}

	fn streams_request_body(&self) -> bool {
		self.streams_request_body
	}

	fn on_start_begin(&self, ctx: ActorContext, start: StartInfo) -> RuntimeBoxFuture<Result<()>> {
		let Some(state) = ctx.callback_state() else {
			return boxed_runtime_future(async {
				Err(anyhow::anyhow!("actor has no callback runtime state"))
			});
		};
		let actor = self.slab.insert(
			HandleKind::ActorContext,
			Arc::new(FfiActorContext {
				ctx: ctx.clone(),
				cq: Arc::clone(&self.cq),
			}),
		);
		if let Err(error) = state.set_host_state(Box::new(FfiActorState {
			actor,
			replies: Mutex::new(Vec::new()),
		})) {
			let _ = self
				.slab
				.remove::<FfiActorContext>(actor, HandleKind::ActorContext);
			return boxed_runtime_future(async move { Err(error) });
		}

		// Tell the host when the actor abort signal fires, so its handlers can
		// stop work that will never be delivered.
		let abort = ctx.actor_abort_signal();
		let cq = Arc::clone(&self.cq);
		RuntimeSpawner::spawn(async move {
			abort.cancelled().await;
			let mut completion = Completion::new(rk_event_kind::RK_EV_ACTOR_ABORTED, Payload::None);
			completion.actor = actor;
			let _ = cq.push(Lane::Lifecycle, completion);
		});

		let key_json = crate::payloads::key_json(ctx.key());
		self.issue(
			&ctx,
			Lane::Lifecycle,
			rk_event_kind::RK_EV_ACTOR_STARTING,
			ReplySlot::Unit,
			0,
			0,
			Payload::ActorStarting {
				is_new: start.is_new,
				input: start.input,
				actor_id: ctx.actor_id().to_owned(),
				name: ctx.name().to_owned(),
				key_json,
				region: ctx.region().to_owned(),
			},
		)
	}

	// Core drops this future when it abandons the migration, which cancels the
	// completion the host is answering; the host sees no separate token.
	fn on_migrate(&self, ctx: ActorContext, call: MigrateCall) -> RuntimeBoxFuture<Result<()>> {
		self.issue(
			&ctx,
			Lane::Lifecycle,
			rk_event_kind::RK_EV_ON_MIGRATE,
			ReplySlot::Unit,
			0,
			0,
			Payload::Migrate {
				is_new: call.is_new,
			},
		)
	}

	fn create_state(
		&self,
		ctx: ActorContext,
		input: Option<Vec<u8>>,
	) -> RuntimeBoxFuture<Result<Vec<u8>>> {
		self.issue(
			&ctx,
			Lane::Lifecycle,
			rk_event_kind::RK_EV_CREATE_STATE,
			ReplySlot::Bytes,
			0,
			0,
			Payload::Create { input },
		)
	}

	fn on_create(&self, ctx: ActorContext, input: Option<Vec<u8>>) -> RuntimeBoxFuture<Result<()>> {
		self.issue(
			&ctx,
			Lane::Lifecycle,
			rk_event_kind::RK_EV_ON_CREATE,
			ReplySlot::Unit,
			0,
			0,
			Payload::Create { input },
		)
	}

	fn create_vars(&self, ctx: ActorContext) -> RuntimeBoxFuture<Result<()>> {
		self.issue(
			&ctx,
			Lane::Lifecycle,
			rk_event_kind::RK_EV_CREATE_VARS,
			ReplySlot::Unit,
			0,
			0,
			Payload::None,
		)
	}

	fn on_wake(&self, ctx: ActorContext) -> RuntimeBoxFuture<Result<()>> {
		self.issue(
			&ctx,
			Lane::Lifecycle,
			rk_event_kind::RK_EV_ON_WAKE,
			ReplySlot::Unit,
			0,
			0,
			Payload::None,
		)
	}

	fn on_before_actor_start(&self, ctx: ActorContext) -> RuntimeBoxFuture<Result<()>> {
		self.issue(
			&ctx,
			Lane::Lifecycle,
			rk_event_kind::RK_EV_ON_BEFORE_ACTOR_START,
			ReplySlot::Unit,
			0,
			0,
			Payload::None,
		)
	}

	fn run(&self, ctx: ActorContext, wake: Option<RunWake>) -> RuntimeBoxFuture<Result<bool>> {
		// Core stops a run by aborting its task, which only drops this future;
		// the guard turns that drop into a cancellation the host can observe.
		let token = CancellationToken::new();
		let cancel = self.cancel_handle(token.clone());
		let future = self.issue(
			&ctx,
			Lane::Lifecycle,
			rk_event_kind::RK_EV_RUN,
			ReplySlot::Bool,
			0,
			cancel,
			Payload::Run {
				wake: wake.map(|wake| (wake.wake_at, wake.wake_revision)),
			},
		);
		boxed_runtime_future(async move {
			let _guard = token.drop_guard();
			future.await
		})
	}

	fn action(
		&self,
		ctx: ActorContext,
		call: ActionCall,
		cancel: CancellationToken,
	) -> RuntimeBoxFuture<Result<Vec<u8>>> {
		let invocation_ctx = match call.invocation_telemetry {
			Some(telemetry) => ctx.clone().with_invocation_telemetry(Some(telemetry)),
			None => ctx.clone(),
		};
		let invocation = self.invocation_handle(&invocation_ctx);
		let cancel = self.cancel_handle(cancel);
		let conn = call.conn.map(|conn| self.conn_handle(conn)).unwrap_or(0);
		let scheduled_fire_json = call
			.scheduled_fire
			.as_ref()
			.and_then(|fire| serde_json::to_string(fire).ok());
		self.issue(
			&ctx,
			Lane::Data,
			rk_event_kind::RK_EV_ACTION,
			ReplySlot::Bytes,
			invocation,
			cancel,
			Payload::Action {
				name: call.name,
				args: call.args,
				conn,
				scheduled_fire_json,
			},
		)
	}

	fn on_before_action_response(
		&self,
		ctx: ActorContext,
		name: String,
		args: Vec<u8>,
		output: Vec<u8>,
	) -> RuntimeBoxFuture<Result<Vec<u8>>> {
		self.issue(
			&ctx,
			Lane::Data,
			rk_event_kind::RK_EV_ON_BEFORE_ACTION_RESPONSE,
			ReplySlot::Bytes,
			0,
			0,
			Payload::ActionResponse { name, args, output },
		)
	}

	fn on_request(
		&self,
		ctx: ActorContext,
		request: Request,
		invocation_telemetry: Option<rivetkit_core::ActorInvocationTelemetry>,
	) -> RuntimeBoxFuture<Result<ActorHttpResponse>> {
		let invocation_ctx = match invocation_telemetry {
			Some(telemetry) => ctx.clone().with_invocation_telemetry(Some(telemetry)),
			None => ctx.clone(),
		};
		let this = Self {
			cq: Arc::clone(&self.cq),
			slab: Arc::clone(&self.slab),
			mask: self.mask,
			streams_request_body: self.streams_request_body,
			ws_inbox_capacity: self.ws_inbox_capacity,
		};
		boxed_runtime_future(async move {
			// Streaming request bodies are buffered until the pull-based body
			// reader lands; a host sees one request with its full body.
			let request = request.into_buffered().await?;
			let invocation = this.invocation_handle(&invocation_ctx);
			let cancel = this.cancel_handle(request.cancellation_token());
			let payload = this.request_payload(&request);
			this.issue(
				&ctx,
				Lane::Data,
				rk_event_kind::RK_EV_ON_REQUEST,
				ReplySlot::Http,
				invocation,
				cancel,
				payload,
			)
			.await
		})
	}

	fn on_queue_send(
		&self,
		ctx: ActorContext,
		send: QueueSendCall,
		cancel: CancellationToken,
	) -> RuntimeBoxFuture<Result<QueueSendResult>> {
		let invocation_ctx = match send.invocation_telemetry {
			Some(telemetry) => ctx.clone().with_invocation_telemetry(Some(telemetry)),
			None => ctx.clone(),
		};
		let invocation = self.invocation_handle(&invocation_ctx);
		let cancel = self.cancel_handle(cancel);
		let conn = self.conn_handle(send.conn);
		self.issue(
			&ctx,
			Lane::Data,
			rk_event_kind::RK_EV_ON_QUEUE_SEND,
			ReplySlot::QueueSend,
			invocation,
			cancel,
			Payload::QueueSend {
				name: send.name,
				body: send.body,
				conn,
				wait: send.wait,
				timeout_ms: send.timeout_ms,
				request: http_req_from_core(&send.request),
			},
		)
	}

	fn on_websocket(
		&self,
		ctx: ActorContext,
		conn: ConnHandle,
		ws: WebSocket,
		request: Option<Request>,
	) -> RuntimeBoxFuture<Result<()>> {
		let conn = self.conn_handle(conn);
		let ws =
			FfiWebSocket::register(&self.slab, Arc::clone(&self.cq), ws, self.ws_inbox_capacity);
		self.issue(
			&ctx,
			Lane::Data,
			rk_event_kind::RK_EV_ON_WEBSOCKET,
			ReplySlot::Unit,
			0,
			0,
			Payload::WebSocket {
				conn,
				ws,
				request: request.as_ref().map(http_req_from_core),
			},
		)
	}

	fn on_before_connect(
		&self,
		ctx: ActorContext,
		params: Vec<u8>,
		request: Option<Request>,
	) -> RuntimeBoxFuture<Result<()>> {
		self.issue(
			&ctx,
			Lane::Lifecycle,
			rk_event_kind::RK_EV_ON_BEFORE_CONNECT,
			ReplySlot::Unit,
			0,
			0,
			Payload::Conn {
				conn: 0,
				params,
				request: request.as_ref().map(http_req_from_core),
			},
		)
	}

	fn create_conn_state(
		&self,
		ctx: ActorContext,
		conn: ConnHandle,
		params: Vec<u8>,
		request: Option<Request>,
	) -> RuntimeBoxFuture<Result<Vec<u8>>> {
		let conn = self.conn_handle(conn);
		self.issue(
			&ctx,
			Lane::Lifecycle,
			rk_event_kind::RK_EV_CREATE_CONN_STATE,
			ReplySlot::Bytes,
			0,
			0,
			Payload::Conn {
				conn,
				params,
				request: request.as_ref().map(http_req_from_core),
			},
		)
	}

	fn on_connect(
		&self,
		ctx: ActorContext,
		conn: ConnHandle,
		request: Option<Request>,
	) -> RuntimeBoxFuture<Result<()>> {
		let params = conn.params();
		let conn = self.conn_handle(conn);
		self.issue(
			&ctx,
			Lane::Lifecycle,
			rk_event_kind::RK_EV_ON_CONNECT,
			ReplySlot::Unit,
			0,
			0,
			Payload::Conn {
				conn,
				params,
				request: request.as_ref().map(http_req_from_core),
			},
		)
	}

	fn on_disconnect_final(
		&self,
		ctx: ActorContext,
		conn: ConnHandle,
	) -> RuntimeBoxFuture<Result<()>> {
		let params = conn.params();
		let conn = self.conn_handle(conn);
		self.issue(
			&ctx,
			Lane::Lifecycle,
			rk_event_kind::RK_EV_ON_DISCONNECT_FINAL,
			ReplySlot::Unit,
			0,
			0,
			Payload::Conn {
				conn,
				params,
				request: None,
			},
		)
	}

	fn on_before_subscribe(
		&self,
		ctx: ActorContext,
		conn: ConnHandle,
		event_name: String,
	) -> RuntimeBoxFuture<Result<()>> {
		let conn = self.conn_handle(conn);
		self.issue(
			&ctx,
			Lane::Lifecycle,
			rk_event_kind::RK_EV_ON_BEFORE_SUBSCRIBE,
			ReplySlot::Unit,
			0,
			0,
			Payload::Subscribe { conn, event_name },
		)
	}

	fn serialize_state(
		&self,
		ctx: ActorContext,
		reason: SerializeStateReason,
	) -> RuntimeBoxFuture<Result<Vec<StateDelta>>> {
		let reason = match reason {
			SerializeStateReason::Save => rk_serialize_reason::RK_SERIALIZE_SAVE,
			SerializeStateReason::Inspector => rk_serialize_reason::RK_SERIALIZE_INSPECTOR,
		};
		self.issue(
			&ctx,
			Lane::Lifecycle,
			rk_event_kind::RK_EV_SERIALIZE_STATE,
			ReplySlot::State,
			0,
			0,
			Payload::SerializeState { reason },
		)
	}

	fn workflow_history(&self, ctx: ActorContext) -> RuntimeBoxFuture<Result<Option<Vec<u8>>>> {
		self.issue(
			&ctx,
			Lane::Lifecycle,
			rk_event_kind::RK_EV_WORKFLOW_HISTORY,
			ReplySlot::OptionalBytes,
			0,
			0,
			Payload::None,
		)
	}

	fn workflow_replay(
		&self,
		ctx: ActorContext,
		entry_id: Option<String>,
	) -> RuntimeBoxFuture<Result<Option<Vec<u8>>>> {
		self.issue(
			&ctx,
			Lane::Lifecycle,
			rk_event_kind::RK_EV_WORKFLOW_REPLAY,
			ReplySlot::OptionalBytes,
			0,
			0,
			Payload::WorkflowReplay { entry_id },
		)
	}

	fn on_sleep(&self, ctx: ActorContext) -> RuntimeBoxFuture<Result<()>> {
		self.issue(
			&ctx,
			Lane::Lifecycle,
			rk_event_kind::RK_EV_ON_SLEEP,
			ReplySlot::Unit,
			0,
			0,
			Payload::None,
		)
	}

	fn on_destroy(&self, ctx: ActorContext) -> RuntimeBoxFuture<Result<()>> {
		self.issue(
			&ctx,
			Lane::Lifecycle,
			rk_event_kind::RK_EV_ON_DESTROY,
			ReplySlot::Unit,
			0,
			0,
			Payload::None,
		)
	}
}
