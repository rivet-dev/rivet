//! The contract a host binding implements to run callback-shaped actors. Core
//! owns the lifecycle order, timeouts and defaults; the host only runs user
//! code for the callbacks it declares through `implements`.

use anyhow::Result;
use tokio_util::sync::CancellationToken;

use crate::actor::connection::ConnHandle;
use crate::actor::context::ActorContext;
use crate::actor::fork::ActorForkStart;
use crate::actor::messages::{
	ActorHttpResponse, QueueSendResult, Request, SerializeStateReason, StateDelta,
};
use crate::actor::schedule::ScheduledFireInfo;
use crate::error::CallbackNotConfigured;
use crate::runtime::{RuntimeBoxFuture, RuntimeFutureOutput, boxed_runtime_future};
use crate::telemetry::ActorInvocationTelemetry;
use crate::websocket::WebSocket;

/// One optional host callback. The loop asks `RuntimeCallbacks::implements`
/// before calling it and applies the documented default when it is absent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CallbackKind {
	StartBegin,
	Migrate,
	CreateState,
	Create,
	CreateVars,
	Fork,
	Wake,
	BeforeActorStart,
	Run,
	Action,
	BeforeActionResponse,
	Request,
	QueueSend,
	WebSocket,
	BeforeConnect,
	CreateConnState,
	Connect,
	DisconnectFinal,
	BeforeSubscribe,
	SerializeState,
	WorkflowHistory,
	WorkflowReplay,
	Sleep,
	Destroy,
}

impl CallbackKind {
	/// Host-facing callback name, used in timeout errors and startup timings.
	pub fn name(self) -> &'static str {
		match self {
			Self::StartBegin => "onStartBegin",
			Self::Migrate => "onMigrate",
			Self::CreateState => "createState",
			Self::Create => "onCreate",
			Self::CreateVars => "createVars",
			Self::Fork => "onFork",
			Self::Wake => "onWake",
			Self::BeforeActorStart => "onBeforeActorStart",
			Self::Run => "run",
			Self::Action => "action",
			Self::BeforeActionResponse => "onBeforeActionResponse",
			Self::Request => "onRequest",
			Self::QueueSend => "onQueueSend",
			Self::WebSocket => "onWebSocket",
			Self::BeforeConnect => "onBeforeConnect",
			Self::CreateConnState => "createConnState",
			Self::Connect => "onConnect",
			Self::DisconnectFinal => "onDisconnect",
			Self::BeforeSubscribe => "onBeforeSubscribe",
			Self::SerializeState => "serializeState",
			Self::WorkflowHistory => "getWorkflowHistory",
			Self::WorkflowReplay => "replayWorkflow",
			Self::Sleep => "onSleep",
			Self::Destroy => "onDestroy",
		}
	}
}

/// What the host learns at the very start of a generation, before any other
/// callback. Hosts that construct an actor value per start (the Rust-shaped
/// bindings) do so here; the actor's name, key and region are on the context.
#[derive(Clone, Debug)]
pub struct StartInfo {
	pub is_new: bool,
	pub input: Option<Vec<u8>>,
}

/// One `onMigrate` call. Core cancels `cancel` when the migration is abandoned
/// (the actor stops or the budget runs out) and additionally `destroy` when it
/// was abandoned because the actor is being destroyed, so host code can stop
/// work and tell the two apart.
#[derive(Clone, Debug)]
pub struct MigrateCall {
	pub is_new: bool,
	pub cancel: CancellationToken,
	pub destroy: CancellationToken,
}

/// One action invocation. `invocation_telemetry` lets a host bind the action
/// onto the invocation span it hands user code.
#[derive(Debug)]
pub struct ActionCall {
	pub name: String,
	pub args: Vec<u8>,
	pub conn: Option<ConnHandle>,
	pub scheduled_fire: Option<ScheduledFireInfo>,
	pub invocation_telemetry: Option<ActorInvocationTelemetry>,
}

/// One queue send routed to the host's queue handler.
#[derive(Debug)]
pub struct QueueSendCall {
	pub name: String,
	pub body: Vec<u8>,
	pub conn: ConnHandle,
	pub request: Request,
	pub wait: bool,
	pub timeout_ms: Option<u64>,
	pub invocation_telemetry: Option<ActorInvocationTelemetry>,
}

/// The persisted run deadline a restarted `run` callback is answering.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RunWake {
	pub wake_at: i64,
	pub wake_revision: u64,
}

#[cfg(not(feature = "wasm-runtime"))]
pub trait RuntimeCallbacksBounds: Send + Sync + 'static {}

#[cfg(not(feature = "wasm-runtime"))]
impl<T: Send + Sync + 'static> RuntimeCallbacksBounds for T {}

#[cfg(feature = "wasm-runtime")]
pub trait RuntimeCallbacksBounds: 'static {}

#[cfg(feature = "wasm-runtime")]
impl<T: 'static> RuntimeCallbacksBounds for T {}

/// Host side of the callback runtime. Every method is optional: the loop calls
/// a method only when `implements` returns true for its kind, so the default
/// bodies are never reached in production and exist to keep implementors
/// short. Inputs are owned so the returned `'static` future has nothing to
/// borrow; implementors clone their callback slot into the future.
pub trait RuntimeCallbacks: RuntimeCallbacksBounds {
	fn implements(&self, callback: CallbackKind) -> bool;

	/// Whether the host consumes request bodies incrementally. Declared once per
	/// actor type through `ActorFactory::with_streaming_request_body`.
	fn streams_request_body(&self) -> bool {
		false
	}

	fn on_start_begin(&self, ctx: ActorContext, start: StartInfo) -> RuntimeBoxFuture<Result<()>> {
		let _ = (ctx, start);
		not_implemented(CallbackKind::StartBegin)
	}

	fn on_migrate(&self, ctx: ActorContext, call: MigrateCall) -> RuntimeBoxFuture<Result<()>> {
		let _ = (ctx, call);
		not_implemented(CallbackKind::Migrate)
	}

	fn create_state(
		&self,
		ctx: ActorContext,
		input: Option<Vec<u8>>,
	) -> RuntimeBoxFuture<Result<Vec<u8>>> {
		let _ = (ctx, input);
		not_implemented(CallbackKind::CreateState)
	}

	fn on_create(&self, ctx: ActorContext, input: Option<Vec<u8>>) -> RuntimeBoxFuture<Result<()>> {
		let _ = (ctx, input);
		not_implemented(CallbackKind::Create)
	}

	fn create_vars(&self, ctx: ActorContext) -> RuntimeBoxFuture<Result<()>> {
		let _ = ctx;
		not_implemented(CallbackKind::CreateVars)
	}

	/// Runs once at the first start of a forked actor, after its state is
	/// loaded and before `on_wake`. Core decides when a fork's hook is due.
	fn on_fork(&self, ctx: ActorContext, fork: ActorForkStart) -> RuntimeBoxFuture<Result<()>> {
		let _ = (ctx, fork);
		not_implemented(CallbackKind::Fork)
	}

	fn on_wake(&self, ctx: ActorContext) -> RuntimeBoxFuture<Result<()>> {
		let _ = ctx;
		not_implemented(CallbackKind::Wake)
	}

	fn on_before_actor_start(&self, ctx: ActorContext) -> RuntimeBoxFuture<Result<()>> {
		let _ = ctx;
		not_implemented(CallbackKind::BeforeActorStart)
	}

	/// Runs the long-lived `run` callback. Returns whether the host accepted the
	/// run, so a wake the host suppressed can be restored.
	fn run(&self, ctx: ActorContext, wake: Option<RunWake>) -> RuntimeBoxFuture<Result<bool>> {
		let _ = (ctx, wake);
		not_implemented(CallbackKind::Run)
	}

	fn action(
		&self,
		ctx: ActorContext,
		call: ActionCall,
		cancel: CancellationToken,
	) -> RuntimeBoxFuture<Result<Vec<u8>>> {
		let _ = (ctx, call, cancel);
		not_implemented(CallbackKind::Action)
	}

	fn on_before_action_response(
		&self,
		ctx: ActorContext,
		name: String,
		args: Vec<u8>,
		output: Vec<u8>,
	) -> RuntimeBoxFuture<Result<Vec<u8>>> {
		let _ = (ctx, name, args, output);
		not_implemented(CallbackKind::BeforeActionResponse)
	}

	fn on_request(
		&self,
		ctx: ActorContext,
		request: Request,
		invocation_telemetry: Option<ActorInvocationTelemetry>,
	) -> RuntimeBoxFuture<Result<ActorHttpResponse>> {
		let _ = (ctx, request, invocation_telemetry);
		not_implemented(CallbackKind::Request)
	}

	fn on_queue_send(
		&self,
		ctx: ActorContext,
		send: QueueSendCall,
		cancel: CancellationToken,
	) -> RuntimeBoxFuture<Result<QueueSendResult>> {
		let _ = (ctx, send, cancel);
		not_implemented(CallbackKind::QueueSend)
	}

	fn on_websocket(
		&self,
		ctx: ActorContext,
		conn: ConnHandle,
		ws: WebSocket,
		request: Option<Request>,
	) -> RuntimeBoxFuture<Result<()>> {
		let _ = (ctx, conn, ws, request);
		not_implemented(CallbackKind::WebSocket)
	}

	fn on_before_connect(
		&self,
		ctx: ActorContext,
		params: Vec<u8>,
		request: Option<Request>,
	) -> RuntimeBoxFuture<Result<()>> {
		let _ = (ctx, params, request);
		not_implemented(CallbackKind::BeforeConnect)
	}

	fn create_conn_state(
		&self,
		ctx: ActorContext,
		conn: ConnHandle,
		params: Vec<u8>,
		request: Option<Request>,
	) -> RuntimeBoxFuture<Result<Vec<u8>>> {
		let _ = (ctx, conn, params, request);
		not_implemented(CallbackKind::CreateConnState)
	}

	fn on_connect(
		&self,
		ctx: ActorContext,
		conn: ConnHandle,
		request: Option<Request>,
	) -> RuntimeBoxFuture<Result<()>> {
		let _ = (ctx, conn, request);
		not_implemented(CallbackKind::Connect)
	}

	fn on_disconnect_final(
		&self,
		ctx: ActorContext,
		conn: ConnHandle,
	) -> RuntimeBoxFuture<Result<()>> {
		let _ = (ctx, conn);
		not_implemented(CallbackKind::DisconnectFinal)
	}

	fn on_before_subscribe(
		&self,
		ctx: ActorContext,
		conn: ConnHandle,
		event_name: String,
	) -> RuntimeBoxFuture<Result<()>> {
		let _ = (ctx, conn, event_name);
		not_implemented(CallbackKind::BeforeSubscribe)
	}

	fn serialize_state(
		&self,
		ctx: ActorContext,
		reason: SerializeStateReason,
	) -> RuntimeBoxFuture<Result<Vec<StateDelta>>> {
		let _ = (ctx, reason);
		not_implemented(CallbackKind::SerializeState)
	}

	fn workflow_history(&self, ctx: ActorContext) -> RuntimeBoxFuture<Result<Option<Vec<u8>>>> {
		let _ = ctx;
		not_implemented(CallbackKind::WorkflowHistory)
	}

	fn workflow_replay(
		&self,
		ctx: ActorContext,
		entry_id: Option<String>,
	) -> RuntimeBoxFuture<Result<Option<Vec<u8>>>> {
		let _ = (ctx, entry_id);
		not_implemented(CallbackKind::WorkflowReplay)
	}

	fn on_sleep(&self, ctx: ActorContext) -> RuntimeBoxFuture<Result<()>> {
		let _ = ctx;
		not_implemented(CallbackKind::Sleep)
	}

	fn on_destroy(&self, ctx: ActorContext) -> RuntimeBoxFuture<Result<()>> {
		let _ = ctx;
		not_implemented(CallbackKind::Destroy)
	}
}

/// The error a required callback reports when the host never declared it.
pub(crate) fn missing_callback(kind: CallbackKind) -> anyhow::Error {
	CallbackNotConfigured {
		callback: kind.name().to_owned(),
	}
	.build()
}

fn not_implemented<T>(kind: CallbackKind) -> RuntimeBoxFuture<Result<T>>
where
	T: RuntimeFutureOutput,
{
	boxed_runtime_future(async move { Err(missing_callback(kind)) })
}
