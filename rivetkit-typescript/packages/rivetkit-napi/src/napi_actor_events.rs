//! The NAPI host side of the core callback runtime. Core owns the lifecycle
//! order, budgets, defaults and the shutdown drain; this file only turns each
//! callback into a ThreadsafeFunction call against the JavaScript runtime.

use std::sync::Arc;

use anyhow::Result;
use rivetkit_core::{
	ActionCall, ActorContext as CoreActorContext, ActorForkStart, ActorHttpResponse, CallbackKind,
	ConnHandle, MigrateCall, QueueSendCall, QueueSendResult, QueueSendStatus, Request, RunWake,
	RuntimeBoxFuture, RuntimeCallbacks, SerializeStateReason, StateDelta, WebSocket,
	boxed_runtime_future,
};
use tokio_util::sync::CancellationToken;

use crate::NapiInvalidState;
use crate::actor_context::state_deltas_from_payload;
use crate::actor_factory::{
	ActionPayload, BeforeActionResponsePayload, BeforeConnectPayload, BeforeSubscribePayload,
	CallbackBindings, ConnectionPayload, CreateConnStatePayload, CreateStatePayload, ForkPayload,
	LifecyclePayload, MigratePayload, QueueSendPayload, SerializeStatePayload, WebSocketPayload,
	WorkflowHistoryPayload, WorkflowReplayPayload, call_bool, call_buffer, call_optional_buffer,
	call_queue_send, call_state_delta_payload, call_void,
};
use crate::http::{HttpRequestPayload, call_request};

/// Runs JavaScript actor callbacks through the ThreadsafeFunction slots
/// collected at factory construction. Every method clones its slot into the
/// returned future, so the future owns everything it needs.
pub(crate) struct NapiCallbacks {
	bindings: Arc<CallbackBindings>,
}

impl NapiCallbacks {
	pub(crate) fn new(bindings: Arc<CallbackBindings>) -> Self {
		Self { bindings }
	}
}

impl RuntimeCallbacks for NapiCallbacks {
	fn implements(&self, callback: CallbackKind) -> bool {
		let bindings = &self.bindings;
		match callback {
			// The TypeScript runtime builds its actor value inside the
			// lifecycle callbacks, so it never needs a start hook.
			CallbackKind::StartBegin => false,
			CallbackKind::Migrate => bindings.on_migrate.is_some(),
			CallbackKind::CreateState => bindings.create_state.is_some(),
			CallbackKind::Create => bindings.on_create.is_some(),
			CallbackKind::CreateVars => bindings.create_vars.is_some(),
			CallbackKind::Fork => bindings.on_fork.is_some(),
			CallbackKind::Wake => bindings.on_wake.is_some(),
			CallbackKind::BeforeActorStart => bindings.on_before_actor_start.is_some(),
			CallbackKind::Run => bindings.run.is_some(),
			CallbackKind::Action => !bindings.actions.is_empty(),
			CallbackKind::BeforeActionResponse => bindings.on_before_action_response.is_some(),
			CallbackKind::Request => bindings.on_request.is_some(),
			CallbackKind::QueueSend => bindings.on_queue_send.is_some(),
			CallbackKind::WebSocket => bindings.on_websocket.is_some(),
			CallbackKind::BeforeConnect => bindings.on_before_connect.is_some(),
			CallbackKind::CreateConnState => bindings.create_conn_state.is_some(),
			CallbackKind::Connect => bindings.on_connect.is_some(),
			CallbackKind::DisconnectFinal => bindings.on_disconnect_final.is_some(),
			CallbackKind::BeforeSubscribe => bindings.on_before_subscribe.is_some(),
			CallbackKind::SerializeState => bindings.serialize_state.is_some(),
			CallbackKind::WorkflowHistory => bindings.get_workflow_history.is_some(),
			CallbackKind::WorkflowReplay => bindings.replay_workflow.is_some(),
			CallbackKind::Sleep => bindings.on_sleep.is_some(),
			CallbackKind::Destroy => bindings.on_destroy.is_some(),
		}
	}

	fn streams_request_body(&self) -> bool {
		true
	}

	fn on_migrate(&self, ctx: CoreActorContext, call: MigrateCall) -> RuntimeBoxFuture<Result<()>> {
		let callback = self.bindings.on_migrate.clone();
		boxed_runtime_future(async move {
			let callback = callback.ok_or_else(|| missing_slot("onMigrate"))?;
			call_void(
				"onMigrate",
				&callback,
				MigratePayload {
					ctx,
					is_new: call.is_new,
					cancel_token: call.cancel,
					destroy_token: call.destroy,
				},
			)
			.await
		})
	}

	fn on_fork(&self, ctx: CoreActorContext, fork: ActorForkStart) -> RuntimeBoxFuture<Result<()>> {
		let callback = self.bindings.on_fork.clone();
		boxed_runtime_future(async move {
			let callback = callback.ok_or_else(|| missing_slot("onFork"))?;
			call_void("onFork", &callback, ForkPayload { ctx, fork }).await
		})
	}

	fn create_state(
		&self,
		ctx: CoreActorContext,
		input: Option<Vec<u8>>,
	) -> RuntimeBoxFuture<Result<Vec<u8>>> {
		let callback = self.bindings.create_state.clone();
		boxed_runtime_future(async move {
			let callback = callback.ok_or_else(|| missing_slot("createState"))?;
			call_buffer("createState", &callback, CreateStatePayload { ctx, input }).await
		})
	}

	fn on_create(
		&self,
		ctx: CoreActorContext,
		input: Option<Vec<u8>>,
	) -> RuntimeBoxFuture<Result<()>> {
		let callback = self.bindings.on_create.clone();
		boxed_runtime_future(async move {
			let callback = callback.ok_or_else(|| missing_slot("onCreate"))?;
			call_void("onCreate", &callback, CreateStatePayload { ctx, input }).await
		})
	}

	fn create_vars(&self, ctx: CoreActorContext) -> RuntimeBoxFuture<Result<()>> {
		let callback = self.bindings.create_vars.clone();
		boxed_runtime_future(async move {
			let callback = callback.ok_or_else(|| missing_slot("createVars"))?;
			call_void("createVars", &callback, LifecyclePayload { ctx }).await
		})
	}

	fn on_wake(&self, ctx: CoreActorContext) -> RuntimeBoxFuture<Result<()>> {
		let callback = self.bindings.on_wake.clone();
		boxed_runtime_future(async move {
			let callback = callback.ok_or_else(|| missing_slot("onWake"))?;
			call_void("onWake", &callback, LifecyclePayload { ctx }).await
		})
	}

	fn on_before_actor_start(&self, ctx: CoreActorContext) -> RuntimeBoxFuture<Result<()>> {
		let callback = self.bindings.on_before_actor_start.clone();
		boxed_runtime_future(async move {
			let callback = callback.ok_or_else(|| missing_slot("onBeforeActorStart"))?;
			call_void("onBeforeActorStart", &callback, LifecyclePayload { ctx }).await
		})
	}

	/// The JavaScript `run` callback takes no wake argument; it reads the
	/// persisted deadline itself and reports whether it accepted the run.
	fn run(&self, ctx: CoreActorContext, _wake: Option<RunWake>) -> RuntimeBoxFuture<Result<bool>> {
		let callback = self.bindings.run.clone();
		boxed_runtime_future(async move {
			let callback = callback.ok_or_else(|| missing_slot("run"))?;
			call_bool("run", &callback, LifecyclePayload { ctx }).await
		})
	}

	fn action(
		&self,
		ctx: CoreActorContext,
		call: ActionCall,
		cancel: CancellationToken,
	) -> RuntimeBoxFuture<Result<Vec<u8>>> {
		let callback = self.bindings.actions.get(&call.name).cloned();
		boxed_runtime_future(async move {
			let Some(callback) = callback else {
				tracing::warn!(
					actor_id = %ctx.actor_id(),
					action_name = %call.name,
					"napi: no action callback registered",
				);
				return Err(rivetkit_core::error::action_not_found(call.name));
			};
			let callback_name = format!("actions.{}", call.name);
			call_buffer(
				callback_name.as_str(),
				&callback,
				ActionPayload {
					ctx,
					telemetry: call.invocation_telemetry,
					conn: call.conn,
					name: call.name,
					args: call.args,
					scheduled_fire: call.scheduled_fire,
					cancel_token: Some(cancel),
				},
			)
			.await
		})
	}

	fn on_before_action_response(
		&self,
		ctx: CoreActorContext,
		name: String,
		args: Vec<u8>,
		output: Vec<u8>,
	) -> RuntimeBoxFuture<Result<Vec<u8>>> {
		let callback = self.bindings.on_before_action_response.clone();
		boxed_runtime_future(async move {
			let callback = callback.ok_or_else(|| missing_slot("onBeforeActionResponse"))?;
			call_buffer(
				"onBeforeActionResponse",
				&callback,
				BeforeActionResponsePayload {
					ctx,
					name,
					args,
					output,
				},
			)
			.await
		})
	}

	fn on_request(
		&self,
		ctx: CoreActorContext,
		request: Request,
		invocation_telemetry: Option<rivetkit_core::ActorInvocationTelemetry>,
	) -> RuntimeBoxFuture<Result<ActorHttpResponse>> {
		let callback = self.bindings.on_request.clone();
		boxed_runtime_future(async move {
			let callback = callback.ok_or_else(|| missing_slot("onRequest"))?;
			let request_cancel_token = request.cancellation_token();
			call_request(
				"onRequest",
				&callback,
				HttpRequestPayload {
					ctx,
					telemetry: invocation_telemetry,
					request,
					cancel_token: Some(request_cancel_token),
					response_stream: None,
				},
			)
			.await
		})
	}

	fn on_queue_send(
		&self,
		ctx: CoreActorContext,
		send: QueueSendCall,
		cancel: CancellationToken,
	) -> RuntimeBoxFuture<Result<QueueSendResult>> {
		let callback = self.bindings.on_queue_send.clone();
		boxed_runtime_future(async move {
			let callback = callback.ok_or_else(|| missing_slot("onQueueSend"))?;
			let result = call_queue_send(
				"onQueueSend",
				&callback,
				QueueSendPayload {
					ctx,
					telemetry: send.invocation_telemetry,
					conn: send.conn,
					request: send.request,
					name: send.name,
					body: send.body,
					wait: send.wait,
					timeout_ms: send.timeout_ms,
					cancel_token: Some(cancel),
				},
			)
			.await?;
			let status = match result.status.as_str() {
				"completed" => QueueSendStatus::Completed,
				"timedOut" => QueueSendStatus::TimedOut,
				other => {
					return Err(NapiInvalidState {
						state: "queue send status".to_owned(),
						reason: format!("invalid status `{other}`"),
					}
					.build());
				}
			};
			Ok(QueueSendResult {
				status,
				response: result.response.map(|buffer| buffer.to_vec()),
			})
		})
	}

	fn on_websocket(
		&self,
		ctx: CoreActorContext,
		conn: ConnHandle,
		ws: WebSocket,
		request: Option<Request>,
	) -> RuntimeBoxFuture<Result<()>> {
		let callback = self.bindings.on_websocket.clone();
		boxed_runtime_future(async move {
			let callback = callback.ok_or_else(|| missing_slot("onWebSocket"))?;
			call_void(
				"onWebSocket",
				&callback,
				WebSocketPayload {
					ctx,
					conn,
					ws,
					request,
				},
			)
			.await
		})
	}

	fn on_before_connect(
		&self,
		ctx: CoreActorContext,
		params: Vec<u8>,
		request: Option<Request>,
	) -> RuntimeBoxFuture<Result<()>> {
		let callback = self.bindings.on_before_connect.clone();
		boxed_runtime_future(async move {
			let callback = callback.ok_or_else(|| missing_slot("onBeforeConnect"))?;
			call_void(
				"onBeforeConnect",
				&callback,
				BeforeConnectPayload {
					ctx,
					params,
					request,
				},
			)
			.await
		})
	}

	fn create_conn_state(
		&self,
		ctx: CoreActorContext,
		conn: ConnHandle,
		params: Vec<u8>,
		request: Option<Request>,
	) -> RuntimeBoxFuture<Result<Vec<u8>>> {
		let callback = self.bindings.create_conn_state.clone();
		boxed_runtime_future(async move {
			let callback = callback.ok_or_else(|| missing_slot("createConnState"))?;
			call_buffer(
				"createConnState",
				&callback,
				CreateConnStatePayload {
					ctx,
					conn,
					params,
					request,
				},
			)
			.await
		})
	}

	fn on_connect(
		&self,
		ctx: CoreActorContext,
		conn: ConnHandle,
		request: Option<Request>,
	) -> RuntimeBoxFuture<Result<()>> {
		let callback = self.bindings.on_connect.clone();
		boxed_runtime_future(async move {
			let callback = callback.ok_or_else(|| missing_slot("onConnect"))?;
			call_void(
				"onConnect",
				&callback,
				ConnectionPayload { ctx, conn, request },
			)
			.await
		})
	}

	/// Core already runs this inside `with_disconnect_callback`, so the call
	/// is made directly.
	fn on_disconnect_final(
		&self,
		ctx: CoreActorContext,
		conn: ConnHandle,
	) -> RuntimeBoxFuture<Result<()>> {
		let callback = self.bindings.on_disconnect_final.clone();
		boxed_runtime_future(async move {
			let callback = callback.ok_or_else(|| missing_slot("onDisconnect"))?;
			call_void(
				"onDisconnect",
				&callback,
				ConnectionPayload {
					ctx,
					conn,
					request: None,
				},
			)
			.await
		})
	}

	fn on_before_subscribe(
		&self,
		ctx: CoreActorContext,
		conn: ConnHandle,
		event_name: String,
	) -> RuntimeBoxFuture<Result<()>> {
		let callback = self.bindings.on_before_subscribe.clone();
		boxed_runtime_future(async move {
			let callback = callback.ok_or_else(|| missing_slot("onBeforeSubscribe"))?;
			call_void(
				"onBeforeSubscribe",
				&callback,
				BeforeSubscribePayload {
					ctx,
					conn,
					event_name,
				},
			)
			.await
		})
	}

	fn serialize_state(
		&self,
		ctx: CoreActorContext,
		reason: SerializeStateReason,
	) -> RuntimeBoxFuture<Result<Vec<StateDelta>>> {
		let callback = self.bindings.serialize_state.clone();
		boxed_runtime_future(async move {
			let callback = callback.ok_or_else(|| missing_slot("serializeState"))?;
			let payload = call_state_delta_payload(
				"serializeState",
				&callback,
				SerializeStatePayload {
					ctx,
					reason: serialize_state_reason_name(reason).to_owned(),
				},
			)
			.await?;
			Ok(state_deltas_from_payload(payload))
		})
	}

	fn workflow_history(&self, ctx: CoreActorContext) -> RuntimeBoxFuture<Result<Option<Vec<u8>>>> {
		let callback = self.bindings.get_workflow_history.clone();
		boxed_runtime_future(async move {
			let callback = callback.ok_or_else(|| missing_slot("getWorkflowHistory"))?;
			call_optional_buffer(
				"getWorkflowHistory",
				&callback,
				WorkflowHistoryPayload { ctx },
			)
			.await
		})
	}

	fn workflow_replay(
		&self,
		ctx: CoreActorContext,
		entry_id: Option<String>,
	) -> RuntimeBoxFuture<Result<Option<Vec<u8>>>> {
		let callback = self.bindings.replay_workflow.clone();
		boxed_runtime_future(async move {
			let callback = callback.ok_or_else(|| missing_slot("replayWorkflow"))?;
			call_optional_buffer(
				"replayWorkflow",
				&callback,
				WorkflowReplayPayload { ctx, entry_id },
			)
			.await
		})
	}

	fn on_sleep(&self, ctx: CoreActorContext) -> RuntimeBoxFuture<Result<()>> {
		let callback = self.bindings.on_sleep.clone();
		boxed_runtime_future(async move {
			let callback = callback.ok_or_else(|| missing_slot("onSleep"))?;
			call_void("onSleep", &callback, LifecyclePayload { ctx }).await
		})
	}

	fn on_destroy(&self, ctx: CoreActorContext) -> RuntimeBoxFuture<Result<()>> {
		let callback = self.bindings.on_destroy.clone();
		boxed_runtime_future(async move {
			let callback = callback.ok_or_else(|| missing_slot("onDestroy"))?;
			call_void("onDestroy", &callback, LifecyclePayload { ctx }).await
		})
	}
}

fn serialize_state_reason_name(reason: SerializeStateReason) -> &'static str {
	match reason {
		SerializeStateReason::Save => "save",
		SerializeStateReason::Inspector => "inspector",
	}
}

/// Core only calls a method whose kind `implements` reported, so an empty slot
/// here is a programming error rather than a missing user callback.
fn missing_slot(name: &str) -> anyhow::Error {
	NapiInvalidState {
		state: format!("callback {name}"),
		reason: "not configured".to_owned(),
	}
	.build()
}
