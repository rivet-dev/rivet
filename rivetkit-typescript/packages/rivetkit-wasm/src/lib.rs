#![cfg(target_arch = "wasm32")]

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::future::pending;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, anyhow};
use js_sys::{Array, Function, Object, Promise, Reflect, Uint8Array};
use rivet_error::{ActorSpecifier, RivetError as RivetTransportError, RivetErrorKind};
use rivetkit_core::error::{CallbackNotConfigured, action_not_found, public_error_status_code};
use rivetkit_core::inspector::InspectorAuth;
use rivetkit_core::{
	ActionCall, ActorConfig, ActorConfigInput, ActorContext as CoreActorContext,
	ActorFactory as CoreActorFactory, ActorHttpResponse, ActorInvocationTelemetry, ActorWorkKind,
	BindParam, CallbackActorState, CallbackKind, ColumnValue, ConnHandle,
	CoreRegistry as NativeCoreRegistry, CoreServerlessRuntime, EngineSpawnMode, EnqueueAndWaitOpts,
	HostRegistry, KeepAwakeRegion, ListOpts, MigrateCall, QueueMessage, QueueNextBatchOpts,
	QueueSendCall, QueueSendResult, QueueSendStatus, QueueTryNextBatchOpts, QueueWaitOpts, Request,
	RequestSaveOpts, Response, RunWake, RuntimeBoxFuture, RuntimeCallbacks, SerializeStateReason,
	ServeConfig, ServerlessRequest, SqliteBatchStatement, SqliteProfilingConfigInput, StateDelta,
	WebSocket, WebSocketCallbackRegion, WorkflowKvWrite, WsMessage, boxed_runtime_future,
	callback_actor_factory,
};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken as CoreCancellationToken;
use wasm_bindgen::prelude::*;
use wasm_bindgen::{JsCast, UnwrapThrowExt};
use wasm_bindgen_futures::{JsFuture, spawn_local};

const BRIDGE_RIVET_ERROR_PREFIX: &str = "__RIVET_ERROR_JSON__:";

#[derive(rivet_error::RivetError, serde::Serialize)]
#[error(
	"wasm",
	"invalid_state",
	"Invalid wasm state",
	"Invalid wasm state '{state}': {reason}"
)]
struct WasmInvalidState {
	state: String,
	reason: String,
}

#[derive(rivet_error::RivetError, serde::Serialize)]
#[error(
	"wasm",
	"invalid_config",
	"Invalid wasm configuration.",
	"Invalid wasm configuration field '{field}': {reason}"
)]
struct WasmInvalidConfig {
	field: String,
	reason: String,
}

#[derive(serde::Deserialize)]
struct BridgeRivetErrorPayload {
	group: String,
	code: String,
	message: String,
	metadata: Option<serde_json::Value>,
	#[serde(rename = "public")]
	public_: Option<bool>,
	#[serde(rename = "statusCode")]
	status_code: Option<u16>,
	actor: Option<ActorSpecifier>,
}

#[derive(Debug)]
struct BridgeRivetErrorContext {
	message: Option<String>,
	public_: Option<bool>,
	status_code: Option<u16>,
}

impl std::fmt::Display for BridgeRivetErrorContext {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match &self.message {
			Some(message) => f.write_str(message),
			None => f.write_str("bridged RivetError"),
		}
	}
}

impl std::error::Error for BridgeRivetErrorContext {}

#[derive(Clone)]
struct WasmFunction(Function);

// wasm-bindgen JS handles are bound to the single JavaScript thread in our wasm
// runtime. Core callback slots are Send + Sync so native builds can move them
// across threads, but the wasm runtime always drives them on the local task set.
unsafe impl Send for WasmFunction {}
unsafe impl Sync for WasmFunction {}

impl WasmFunction {
	fn call1(&self, payload: &JsValue) -> Result<JsValue> {
		self.0
			.call1(&JsValue::UNDEFINED, payload)
			.map_err(js_value_to_anyhow)
	}
}

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen(start)]
pub fn start() {
	console_error_panic_hook::set_once();
}

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WasmServeConfig {
	pub version: u32,
	pub endpoint: String,
	pub token: Option<String>,
	pub namespace: String,
	pub pool_name: String,
	pub engine_binary_path: Option<String>,
	pub handle_inspector_http_in_runtime: Option<bool>,
	pub inspector_test_token: Option<String>,
	pub serverless_base_path: Option<String>,
	pub serverless_package_version: String,
	pub serverless_client_endpoint: Option<String>,
	pub serverless_client_namespace: Option<String>,
	pub serverless_client_token: Option<String>,
	pub serverless_validate_endpoint: bool,
	pub serverless_max_start_payload_bytes: u32,
}

fn validate_wasm_serve_config(config: &WasmServeConfig) -> Result<()> {
	if config.engine_binary_path.is_some() {
		return Err(WasmInvalidConfig {
			field: "engine_binary_path".to_owned(),
			reason: "wasm runtimes cannot spawn an engine binary; omit this field and connect to an existing engine endpoint".to_owned(),
		}
		.build());
	}
	Ok(())
}

impl From<WasmServeConfig> for ServeConfig {
	fn from(config: WasmServeConfig) -> Self {
		Self {
			version: config.version,
			endpoint: config.endpoint,
			token: config.token,
			namespace: config.namespace,
			pool_name: config.pool_name,
			engine_binary_path: config.engine_binary_path.map(PathBuf::from),
			start_services: false,
			services_binary_path: None,
			engine_host: None,
			engine_port: None,
			engine_spawn: EngineSpawnMode::Never,
			engine_auto_download: false,
			handle_inspector_http_in_runtime: config
				.handle_inspector_http_in_runtime
				.unwrap_or(false),
			serverless_base_path: config.serverless_base_path,
			serverless_package_version: config.serverless_package_version,
			serverless_client_endpoint: config.serverless_client_endpoint,
			serverless_client_namespace: config.serverless_client_namespace,
			serverless_client_token: config.serverless_client_token,
			serverless_validate_endpoint: config.serverless_validate_endpoint,
			serverless_max_start_payload_bytes: config.serverless_max_start_payload_bytes as usize,
			serverless_cache_envoy: false,
		}
	}
}

#[derive(Clone, Default, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct WasmActionDefinition {
	pub name: String,
}

/// Experimental SQLite profiling configuration. This entire configuration
/// surface is subject to change without notice.
#[derive(Clone, Default, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct WasmSqliteProfilingConfig {
	pub metrics: Option<rivetkit_core::SqliteProfilingMetricsInput>,
	pub duration_histogram_buckets_seconds: Option<Vec<f64>>,
	pub filter_queries: Option<Vec<String>>,
	pub filter_query_fingerprints: Option<Vec<String>>,
	pub max_tracked_statement_fingerprints: Option<u32>,
	pub max_tracked_transaction_fingerprints: Option<u32>,
	pub max_prometheus_series: Option<u32>,
	pub max_statements_per_transaction_trace: Option<u32>,
	pub max_get_pages_requests_per_trace: Option<u32>,
	pub max_transaction_name_bytes: Option<u32>,
	pub slow_operation_threshold_ms: Option<u32>,
	pub baseline_sample_rate: Option<f64>,
	pub max_diagnostic_events_per_minute: Option<u32>,
	pub diagnostic_event_queue_capacity: Option<u32>,
}

#[derive(Clone, Default, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct WasmActorConfig {
	pub name: Option<String>,
	pub icon: Option<String>,
	pub has_database: Option<bool>,
	pub remote_sqlite: Option<bool>,
	pub sqlite_profiling: Option<WasmSqliteProfilingConfig>,
	pub has_state: Option<bool>,
	pub can_hibernate_websocket: Option<bool>,
	pub state_save_interval_ms: Option<u32>,
	pub create_state_timeout_ms: Option<u32>,
	pub on_create_timeout_ms: Option<u32>,
	pub create_vars_timeout_ms: Option<u32>,
	pub create_conn_state_timeout_ms: Option<u32>,
	pub on_before_connect_timeout_ms: Option<u32>,
	pub on_connect_timeout_ms: Option<u32>,
	pub on_migrate_timeout_ms: Option<u32>,
	pub on_wake_timeout_ms: Option<u32>,
	pub on_before_actor_start_timeout_ms: Option<u32>,
	pub action_timeout_ms: Option<u32>,
	pub on_request_timeout_ms: Option<u32>,
	pub sleep_timeout_ms: Option<u32>,
	pub no_sleep: Option<bool>,
	pub sleep_grace_period_ms: Option<u32>,
	pub connection_liveness_timeout_ms: Option<u32>,
	pub connection_liveness_interval_ms: Option<u32>,
	pub max_queue_size: Option<u32>,
	pub max_schedules: Option<u32>,
	pub max_queue_message_size: Option<u32>,
	pub max_incoming_message_size: Option<u32>,
	pub max_outgoing_message_size: Option<u32>,
	pub actions: Option<Vec<WasmActionDefinition>>,
}

impl From<WasmActorConfig> for ActorConfigInput {
	fn from(config: WasmActorConfig) -> Self {
		Self {
			name: config.name,
			icon: config.icon,
			has_database: config.has_database,
			remote_sqlite: config.remote_sqlite,
			sqlite_profiling: config.sqlite_profiling.map(Into::into),
			tracing: None,
			has_state: config.has_state,
			can_hibernate_websocket: config.can_hibernate_websocket,
			state_save_interval_ms: config.state_save_interval_ms,
			create_state_timeout_ms: config.create_state_timeout_ms,
			on_create_timeout_ms: config.on_create_timeout_ms,
			create_vars_timeout_ms: config.create_vars_timeout_ms,
			create_conn_state_timeout_ms: config.create_conn_state_timeout_ms,
			on_before_connect_timeout_ms: config.on_before_connect_timeout_ms,
			on_connect_timeout_ms: config.on_connect_timeout_ms,
			on_migrate_timeout_ms: config.on_migrate_timeout_ms,
			on_wake_timeout_ms: config.on_wake_timeout_ms,
			on_before_actor_start_timeout_ms: config.on_before_actor_start_timeout_ms,
			action_timeout_ms: config.action_timeout_ms,
			on_request_timeout_ms: config.on_request_timeout_ms,
			sleep_timeout_ms: config.sleep_timeout_ms,
			no_sleep: config.no_sleep,
			sleep_grace_period_ms: config.sleep_grace_period_ms,
			connection_liveness_timeout_ms: config.connection_liveness_timeout_ms,
			connection_liveness_interval_ms: config.connection_liveness_interval_ms,
			max_queue_size: config.max_queue_size,
			max_schedules: config.max_schedules,
			max_queue_message_size: config.max_queue_message_size,
			max_incoming_message_size: config.max_incoming_message_size,
			max_outgoing_message_size: config.max_outgoing_message_size,
			actions: config.actions.map(|actions| {
				actions
					.into_iter()
					.map(|action| rivetkit_core::ActionDefinition { name: action.name })
					.collect()
			}),
			// Custom inspector tabs serve assets from a filesystem `root`, which is a
			// native/server feature that has no meaning in a browser wasm host.
			inspector_tabs: None,
		}
	}
}

impl From<WasmSqliteProfilingConfig> for SqliteProfilingConfigInput {
	fn from(value: WasmSqliteProfilingConfig) -> Self {
		Self {
			metrics: value.metrics,
			duration_histogram_buckets_seconds: value.duration_histogram_buckets_seconds,
			filter_queries: value.filter_queries,
			filter_query_fingerprints: value.filter_query_fingerprints,
			max_tracked_statement_fingerprints: value.max_tracked_statement_fingerprints,
			max_tracked_transaction_fingerprints: value.max_tracked_transaction_fingerprints,
			max_prometheus_series: value.max_prometheus_series,
			max_statements_per_transaction_trace: value.max_statements_per_transaction_trace,
			max_get_pages_requests_per_trace: value.max_get_pages_requests_per_trace,
			max_transaction_name_bytes: value.max_transaction_name_bytes,
			slow_operation_threshold_ms: value.slow_operation_threshold_ms,
			baseline_sample_rate: value.baseline_sample_rate,
			max_diagnostic_events_per_minute: value.max_diagnostic_events_per_minute,
			diagnostic_event_queue_capacity: value.diagnostic_event_queue_capacity,
		}
	}
}

/// Registry handle exposed to JavaScript. Lifecycle phases, mode
/// exclusivity, the serverless build waiter and shutdown during a build live in
/// core's `HostRegistry`; this wrapper converts JS config and runs core inside
/// the `LocalSet` wasm needs.
#[wasm_bindgen(js_name = CoreRegistry)]
#[derive(Clone)]
pub struct WasmCoreRegistry {
	host: HostRegistry,
}

#[wasm_bindgen(js_class = CoreRegistry)]
impl WasmCoreRegistry {
	#[wasm_bindgen(constructor)]
	pub fn new() -> Self {
		Self {
			host: HostRegistry::new(NativeCoreRegistry::new()),
		}
	}

	#[wasm_bindgen]
	pub fn register(&self, name: String, factory: &WasmActorFactory) -> Result<(), JsValue> {
		self.host
			.register(&name, factory.inner.clone())
			.map_err(anyhow_to_js_error)
	}

	#[wasm_bindgen]
	pub async fn serve(&self, config: JsValue) -> Result<(), JsValue> {
		let config = wasm_serve_config_from_js(config)?;
		let local = tokio::task::LocalSet::new();
		local
			.run_until(self.host.serve(config.into()))
			.await
			.map_err(anyhow_to_js_error)
	}

	#[wasm_bindgen]
	pub async fn shutdown(&self) -> Result<(), JsValue> {
		self.host.shutdown().await;
		Ok(())
	}

	#[wasm_bindgen(js_name = handleServerlessRequest)]
	pub async fn handle_serverless_request(
		&self,
		req: JsValue,
		on_stream_event: Function,
		cancel_token: &WasmCancellationToken,
		config: JsValue,
	) -> Result<JsValue, JsValue> {
		let config = wasm_serve_config_from_js(config)?;
		let runtime = self
			.host
			.serverless_runtime(config.into())
			.await
			.map_err(anyhow_to_js_error)?;
		let req = serverless_request_from_js(req, cancel_token.inner.clone())
			.map_err(anyhow_to_js_error)?;
		start_wasm_serverless_request(runtime, req, on_stream_event).await
	}
}

/// Decodes and validates the JS serve config and applies the test inspector
/// token override it carries. Wasm-only constraints are checked here, before
/// core sees the config or starts any side effect.
fn wasm_serve_config_from_js(config: JsValue) -> Result<WasmServeConfig, JsValue> {
	let config: WasmServeConfig = serde_wasm_bindgen::from_value(config)?;
	validate_wasm_serve_config(&config).map_err(anyhow_to_js_error)?;
	rivetkit_core::inspector::set_test_inspector_token_override(
		config.inspector_test_token.clone(),
	);
	Ok(config)
}

impl Default for WasmCoreRegistry {
	fn default() -> Self {
		Self::new()
	}
}

#[wasm_bindgen(js_name = ActorFactory)]
#[derive(Clone)]
pub struct WasmActorFactory {
	inner: Arc<CoreActorFactory>,
}

#[wasm_bindgen(js_class = ActorFactory)]
impl WasmActorFactory {
	#[wasm_bindgen(constructor)]
	pub fn new(callbacks: JsValue, config: JsValue) -> Result<WasmActorFactory, JsValue> {
		let input = if config.is_null() || config.is_undefined() {
			WasmActorConfig::default()
		} else {
			serde_wasm_bindgen::from_value(config)?
		};
		let config = ActorConfig::from_input(input.into());
		config
			.validate()
			.map_err(|e| JsValue::from_str(&format!("{e:?}")))?;
		let callbacks: Arc<dyn RuntimeCallbacks> = Arc::new(WasmCallbacks::new(callbacks));
		let factory = callback_actor_factory(config, callbacks);
		Ok(WasmActorFactory {
			inner: Arc::new(factory),
		})
	}
}

/// The JavaScript callback object handed to `ActorFactory`. Each slot holds the
/// host function for one `CallbackKind`; core calls only the slots that are
/// present, so the lifecycle order, per-callback budgets, missing-callback
/// defaults and the `run` handler all live in `callback_actor_factory`.
struct WasmCallbacks {
	create_state: Option<Function>,
	on_create: Option<Function>,
	create_vars: Option<Function>,
	on_migrate: Option<Function>,
	on_wake: Option<Function>,
	on_fork: Option<Function>,
	on_before_actor_start: Option<Function>,
	on_sleep: Option<Function>,
	on_destroy: Option<Function>,
	on_before_connect: Option<Function>,
	create_conn_state: Option<Function>,
	on_connect: Option<Function>,
	on_disconnect_final: Option<Function>,
	on_before_subscribe: Option<Function>,
	on_before_action_response: Option<Function>,
	on_request: Option<Function>,
	on_queue_send: Option<Function>,
	on_websocket: Option<Function>,
	serialize_state: Option<Function>,
	run: Option<Function>,
	get_workflow_history: Option<Function>,
	replay_workflow: Option<Function>,
	actions: JsValue,
	has_actions: bool,
}

impl WasmCallbacks {
	fn new(callbacks: JsValue) -> Self {
		let actions =
			Reflect::get(&callbacks, &JsValue::from_str("actions")).unwrap_or(JsValue::UNDEFINED);
		let has_actions = actions
			.dyn_ref::<Object>()
			.is_some_and(|actions| Object::keys(actions).length() > 0);
		Self {
			create_state: function_property(&callbacks, "createState"),
			on_create: function_property(&callbacks, "onCreate"),
			create_vars: function_property(&callbacks, "createVars"),
			on_migrate: function_property(&callbacks, "onMigrate"),
			on_wake: function_property(&callbacks, "onWake"),
			on_fork: function_property(&callbacks, "onFork"),
			on_before_actor_start: function_property(&callbacks, "onBeforeActorStart"),
			on_sleep: function_property(&callbacks, "onSleep"),
			on_destroy: function_property(&callbacks, "onDestroy"),
			on_before_connect: function_property(&callbacks, "onBeforeConnect"),
			create_conn_state: function_property(&callbacks, "createConnState"),
			on_connect: function_property(&callbacks, "onConnect"),
			on_disconnect_final: function_property(&callbacks, "onDisconnectFinal")
				.or_else(|| function_property(&callbacks, "onDisconnect")),
			on_before_subscribe: function_property(&callbacks, "onBeforeSubscribe"),
			on_before_action_response: function_property(&callbacks, "onBeforeActionResponse"),
			on_request: function_property(&callbacks, "onRequest"),
			on_queue_send: function_property(&callbacks, "onQueueSend"),
			on_websocket: function_property(&callbacks, "onWebSocket"),
			serialize_state: function_property(&callbacks, "serializeState"),
			run: function_property(&callbacks, "run"),
			get_workflow_history: function_property(&callbacks, "getWorkflowHistory"),
			replay_workflow: function_property(&callbacks, "replayWorkflow"),
			actions,
			has_actions,
		}
	}
}

impl RuntimeCallbacks for WasmCallbacks {
	fn implements(&self, callback: CallbackKind) -> bool {
		match callback {
			CallbackKind::StartBegin => false,
			CallbackKind::Migrate => self.on_migrate.is_some(),
			CallbackKind::CreateState => self.create_state.is_some(),
			CallbackKind::Create => self.on_create.is_some(),
			CallbackKind::CreateVars => self.create_vars.is_some(),
			CallbackKind::Fork => self.on_fork.is_some(),
			CallbackKind::Wake => self.on_wake.is_some(),
			CallbackKind::BeforeActorStart => self.on_before_actor_start.is_some(),
			CallbackKind::Run => self.run.is_some(),
			CallbackKind::Action => self.has_actions,
			CallbackKind::BeforeActionResponse => self.on_before_action_response.is_some(),
			CallbackKind::Request => self.on_request.is_some(),
			CallbackKind::QueueSend => self.on_queue_send.is_some(),
			CallbackKind::WebSocket => self.on_websocket.is_some(),
			CallbackKind::BeforeConnect => self.on_before_connect.is_some(),
			CallbackKind::CreateConnState => self.create_conn_state.is_some(),
			CallbackKind::Connect => self.on_connect.is_some(),
			CallbackKind::DisconnectFinal => self.on_disconnect_final.is_some(),
			CallbackKind::BeforeSubscribe => self.on_before_subscribe.is_some(),
			CallbackKind::SerializeState => self.serialize_state.is_some(),
			CallbackKind::WorkflowHistory => self.get_workflow_history.is_some(),
			CallbackKind::WorkflowReplay => self.replay_workflow.is_some(),
			CallbackKind::Sleep => self.on_sleep.is_some(),
			CallbackKind::Destroy => self.on_destroy.is_some(),
		}
	}

	fn on_migrate(&self, ctx: CoreActorContext, call: MigrateCall) -> RuntimeBoxFuture<Result<()>> {
		let callback = self.on_migrate.clone();
		boxed_runtime_future(async move {
			let callback = required_callback(callback, CallbackKind::Migrate)?;
			let payload = lifecycle_payload(&ctx)?;
			set_anyhow(&payload, "isNew", JsValue::from_bool(call.is_new))?;
			set_anyhow(
				&payload,
				"cancelToken",
				JsValue::from(WasmCancellationToken { inner: call.cancel }),
			)?;
			set_anyhow(
				&payload,
				"destroyToken",
				JsValue::from(WasmCancellationToken {
					inner: call.destroy,
				}),
			)?;
			call_callback(&callback, &payload.into()).await?;
			Ok(())
		})
	}

	fn on_fork(
		&self,
		ctx: CoreActorContext,
		fork: rivetkit_core::ActorForkStart,
	) -> RuntimeBoxFuture<Result<()>> {
		let callback = self.on_fork.clone();
		boxed_runtime_future(async move {
			let callback = required_callback(callback, CallbackKind::Fork)?;
			let payload = lifecycle_payload(&ctx)?;
			let fork_object = object();
			set_anyhow(
				&fork_object,
				"actorId",
				JsValue::from_str(&fork.link.actor_id),
			)?;
			set_anyhow(
				&fork_object,
				"key",
				serde_wasm_bindgen::to_value(&wasm_actor_key(&fork.link.key))
					.map_err(|error| anyhow!("serialize fork key: {error}"))?,
			)?;
			set_anyhow(
				&fork_object,
				"forkedAt",
				JsValue::from_f64(fork.link.forked_at as f64),
			)?;
			if let Some(input) = fork.input.as_ref() {
				set_anyhow(&fork_object, "input", bytes_to_js(input))?;
			}
			set_anyhow(&payload, "fork", fork_object.into())?;
			call_callback(&callback, &payload.into()).await?;
			Ok(())
		})
	}

	fn create_state(
		&self,
		ctx: CoreActorContext,
		input: Option<Vec<u8>>,
	) -> RuntimeBoxFuture<Result<Vec<u8>>> {
		let callback = self.create_state.clone();
		boxed_runtime_future(async move {
			let callback = required_callback(callback, CallbackKind::CreateState)?;
			let payload = lifecycle_payload(&ctx)?;
			set_optional_input(&payload, input.as_deref())?;
			call_callback_bytes(&callback, &payload.into()).await
		})
	}

	fn on_create(
		&self,
		ctx: CoreActorContext,
		input: Option<Vec<u8>>,
	) -> RuntimeBoxFuture<Result<()>> {
		let callback = self.on_create.clone();
		boxed_runtime_future(async move {
			let callback = required_callback(callback, CallbackKind::Create)?;
			let payload = lifecycle_payload(&ctx)?;
			set_optional_input(&payload, input.as_deref())?;
			call_callback(&callback, &payload.into()).await?;
			Ok(())
		})
	}

	fn create_vars(&self, ctx: CoreActorContext) -> RuntimeBoxFuture<Result<()>> {
		boxed_runtime_future(call_lifecycle(
			self.create_vars.clone(),
			CallbackKind::CreateVars,
			ctx,
		))
	}

	fn on_wake(&self, ctx: CoreActorContext) -> RuntimeBoxFuture<Result<()>> {
		boxed_runtime_future(call_lifecycle(
			self.on_wake.clone(),
			CallbackKind::Wake,
			ctx,
		))
	}

	fn on_before_actor_start(&self, ctx: CoreActorContext) -> RuntimeBoxFuture<Result<()>> {
		boxed_runtime_future(call_lifecycle(
			self.on_before_actor_start.clone(),
			CallbackKind::BeforeActorStart,
			ctx,
		))
	}

	/// The JavaScript `run` wrapper resolves to whether it accepted the run, so
	/// core can restore a wake the host suppressed. The wake itself is not
	/// handed to JavaScript, matching the NAPI payload.
	fn run(&self, ctx: CoreActorContext, _wake: Option<RunWake>) -> RuntimeBoxFuture<Result<bool>> {
		let callback = self.run.clone();
		boxed_runtime_future(async move {
			let callback = required_callback(callback, CallbackKind::Run)?;
			let payload = lifecycle_payload(&ctx)?;
			let value = call_callback(&callback, &payload.into()).await?;
			run_accepted_from_js(value)
		})
	}

	fn action(
		&self,
		ctx: CoreActorContext,
		call: ActionCall,
		cancel: CoreCancellationToken,
	) -> RuntimeBoxFuture<Result<Vec<u8>>> {
		let callback = action_callback(&self.actions, &call.name);
		boxed_runtime_future(async move {
			let Some(callback) = callback else {
				return Err(action_not_found(call.name));
			};
			let payload = lifecycle_payload(&ctx)?;
			set_anyhow(
				&payload,
				"conn",
				call.conn.map(conn_to_js).unwrap_or(JsValue::NULL),
			)?;
			set_anyhow(&payload, "name", JsValue::from_str(&call.name))?;
			set_anyhow(&payload, "args", bytes_to_js(&call.args))?;
			if let Some(scheduled_fire) = &call.scheduled_fire {
				let scheduled_fire = serde_wasm_bindgen::to_value(scheduled_fire)
					.map_err(|error| anyhow!("serialize scheduled fire metadata: {error:?}"))?;
				set_anyhow(&payload, "scheduledFire", scheduled_fire)?;
			}
			set_anyhow(&payload, "cancelToken", cancellation_token_to_js(cancel))?;
			call_callback_bytes(&callback, &payload.into()).await
		})
	}

	fn on_before_action_response(
		&self,
		ctx: CoreActorContext,
		name: String,
		args: Vec<u8>,
		output: Vec<u8>,
	) -> RuntimeBoxFuture<Result<Vec<u8>>> {
		let callback = self.on_before_action_response.clone();
		boxed_runtime_future(async move {
			let callback = required_callback(callback, CallbackKind::BeforeActionResponse)?;
			let payload = lifecycle_payload(&ctx)?;
			set_anyhow(&payload, "name", JsValue::from_str(&name))?;
			set_anyhow(&payload, "args", bytes_to_js(&args))?;
			set_anyhow(&payload, "output", bytes_to_js(&output))?;
			call_callback_bytes(&callback, &payload.into()).await
		})
	}

	fn on_request(
		&self,
		ctx: CoreActorContext,
		request: Request,
		_invocation_telemetry: Option<ActorInvocationTelemetry>,
	) -> RuntimeBoxFuture<Result<ActorHttpResponse>> {
		let callback = self.on_request.clone();
		boxed_runtime_future(async move {
			let callback = required_callback(callback, CallbackKind::Request)?;
			let payload = lifecycle_payload(&ctx)?;
			set_anyhow(
				&payload,
				"cancelToken",
				cancellation_token_to_js(request.cancellation_token()),
			)?;
			set_anyhow(&payload, "request", request_to_js(request)?)?;
			let value = call_callback(&callback, &payload.into()).await?;
			response_from_js(value).map(ActorHttpResponse::from)
		})
	}

	fn on_queue_send(
		&self,
		ctx: CoreActorContext,
		send: QueueSendCall,
		cancel: CoreCancellationToken,
	) -> RuntimeBoxFuture<Result<QueueSendResult>> {
		let callback = self.on_queue_send.clone();
		boxed_runtime_future(async move {
			let callback = required_callback(callback, CallbackKind::QueueSend)?;
			let payload = lifecycle_payload(&ctx)?;
			set_anyhow(&payload, "conn", conn_to_js(send.conn))?;
			set_anyhow(&payload, "request", request_to_js(send.request)?)?;
			set_anyhow(&payload, "name", JsValue::from_str(&send.name))?;
			set_anyhow(&payload, "body", bytes_to_js(&send.body))?;
			set_anyhow(&payload, "wait", JsValue::from_bool(send.wait))?;
			set_anyhow(
				&payload,
				"timeoutMs",
				send.timeout_ms
					.map(|value| JsValue::from_f64(value as f64))
					.unwrap_or(JsValue::UNDEFINED),
			)?;
			set_anyhow(&payload, "cancelToken", cancellation_token_to_js(cancel))?;
			let value = call_callback(&callback, &payload.into()).await?;
			queue_send_result_from_js(value)
		})
	}

	fn on_websocket(
		&self,
		ctx: CoreActorContext,
		conn: ConnHandle,
		ws: WebSocket,
		request: Option<Request>,
	) -> RuntimeBoxFuture<Result<()>> {
		let callback = self.on_websocket.clone();
		boxed_runtime_future(async move {
			let callback = required_callback(callback, CallbackKind::WebSocket)?;
			let payload = lifecycle_payload(&ctx)?;
			set_anyhow(&payload, "conn", conn_to_js(conn))?;
			set_anyhow(&payload, "ws", JsValue::from(WasmWebSocket::from_core(ws)))?;
			set_optional_request(&payload, request)?;
			call_callback(&callback, &payload.into()).await?;
			Ok(())
		})
	}

	fn on_before_connect(
		&self,
		ctx: CoreActorContext,
		params: Vec<u8>,
		request: Option<Request>,
	) -> RuntimeBoxFuture<Result<()>> {
		let callback = self.on_before_connect.clone();
		boxed_runtime_future(async move {
			let callback = required_callback(callback, CallbackKind::BeforeConnect)?;
			let payload = lifecycle_payload(&ctx)?;
			set_anyhow(&payload, "params", bytes_to_js(&params))?;
			set_optional_request(&payload, request)?;
			call_callback(&callback, &payload.into()).await?;
			Ok(())
		})
	}

	fn create_conn_state(
		&self,
		ctx: CoreActorContext,
		conn: ConnHandle,
		params: Vec<u8>,
		request: Option<Request>,
	) -> RuntimeBoxFuture<Result<Vec<u8>>> {
		let callback = self.create_conn_state.clone();
		boxed_runtime_future(async move {
			let callback = required_callback(callback, CallbackKind::CreateConnState)?;
			let payload = lifecycle_payload(&ctx)?;
			set_anyhow(&payload, "conn", conn_to_js(conn))?;
			set_anyhow(&payload, "params", bytes_to_js(&params))?;
			set_optional_request(&payload, request)?;
			call_callback_bytes(&callback, &payload.into()).await
		})
	}

	fn on_connect(
		&self,
		ctx: CoreActorContext,
		conn: ConnHandle,
		request: Option<Request>,
	) -> RuntimeBoxFuture<Result<()>> {
		let callback = self.on_connect.clone();
		boxed_runtime_future(async move {
			let callback = required_callback(callback, CallbackKind::Connect)?;
			let payload = lifecycle_payload(&ctx)?;
			set_anyhow(&payload, "conn", conn_to_js(conn))?;
			set_optional_request(&payload, request)?;
			call_callback(&callback, &payload.into()).await?;
			Ok(())
		})
	}

	fn on_disconnect_final(
		&self,
		ctx: CoreActorContext,
		conn: ConnHandle,
	) -> RuntimeBoxFuture<Result<()>> {
		let callback = self.on_disconnect_final.clone();
		boxed_runtime_future(async move {
			let callback = required_callback(callback, CallbackKind::DisconnectFinal)?;
			let payload = lifecycle_payload(&ctx)?;
			set_anyhow(&payload, "conn", conn_to_js(conn))?;
			call_callback(&callback, &payload.into()).await?;
			Ok(())
		})
	}

	fn on_before_subscribe(
		&self,
		ctx: CoreActorContext,
		conn: ConnHandle,
		event_name: String,
	) -> RuntimeBoxFuture<Result<()>> {
		let callback = self.on_before_subscribe.clone();
		boxed_runtime_future(async move {
			let callback = required_callback(callback, CallbackKind::BeforeSubscribe)?;
			let payload = lifecycle_payload(&ctx)?;
			set_anyhow(&payload, "conn", conn_to_js(conn))?;
			set_anyhow(&payload, "eventName", JsValue::from_str(&event_name))?;
			call_callback(&callback, &payload.into()).await?;
			Ok(())
		})
	}

	fn serialize_state(
		&self,
		ctx: CoreActorContext,
		reason: SerializeStateReason,
	) -> RuntimeBoxFuture<Result<Vec<StateDelta>>> {
		let callback = self.serialize_state.clone();
		boxed_runtime_future(async move {
			let callback = required_callback(callback, CallbackKind::SerializeState)?;
			serialize_state(&callback, &ctx, reason).await
		})
	}

	fn workflow_history(&self, ctx: CoreActorContext) -> RuntimeBoxFuture<Result<Option<Vec<u8>>>> {
		let callback = self.get_workflow_history.clone();
		boxed_runtime_future(async move {
			let callback = required_callback(callback, CallbackKind::WorkflowHistory)?;
			let payload = lifecycle_payload(&ctx)?;
			let value = call_callback(&callback, &payload.into()).await?;
			Ok(optional_bytes_from_js(value))
		})
	}

	fn workflow_replay(
		&self,
		ctx: CoreActorContext,
		entry_id: Option<String>,
	) -> RuntimeBoxFuture<Result<Option<Vec<u8>>>> {
		let callback = self.replay_workflow.clone();
		boxed_runtime_future(async move {
			let callback = required_callback(callback, CallbackKind::WorkflowReplay)?;
			let payload = lifecycle_payload(&ctx)?;
			if let Some(entry_id) = entry_id {
				set_anyhow(&payload, "entryId", JsValue::from_str(&entry_id))?;
			}
			let value = call_callback(&callback, &payload.into()).await?;
			Ok(optional_bytes_from_js(value))
		})
	}

	fn on_sleep(&self, ctx: CoreActorContext) -> RuntimeBoxFuture<Result<()>> {
		boxed_runtime_future(call_cleanup_callback(
			self.on_sleep.clone(),
			CallbackKind::Sleep,
			ctx,
		))
	}

	fn on_destroy(&self, ctx: CoreActorContext) -> RuntimeBoxFuture<Result<()>> {
		boxed_runtime_future(call_cleanup_callback(
			self.on_destroy.clone(),
			CallbackKind::Destroy,
			ctx,
		))
	}
}

/// Resolves a slot core asked for. Core only calls a method whose kind
/// `implements` reported, so an absent slot here is a programming error that
/// surfaces as `actor.callback_not_configured` instead of a panic.
fn required_callback(callback: Option<Function>, kind: CallbackKind) -> Result<Function> {
	callback.ok_or_else(|| {
		CallbackNotConfigured {
			callback: kind.name().to_owned(),
		}
		.build()
	})
}

/// Calls a lifecycle slot whose payload is only the actor context.
async fn call_lifecycle(
	callback: Option<Function>,
	kind: CallbackKind,
	ctx: CoreActorContext,
) -> Result<()> {
	let callback = required_callback(callback, kind)?;
	let payload = lifecycle_payload(&ctx)?;
	call_callback(&callback, &payload.into()).await?;
	Ok(())
}

fn lifecycle_payload(ctx: &CoreActorContext) -> Result<Object> {
	let payload = object();
	set_anyhow(
		&payload,
		"ctx",
		JsValue::from(WasmActorContext::from_core(ctx.clone())),
	)?;
	Ok(payload)
}

fn set_optional_input(payload: &Object, input: Option<&[u8]>) -> Result<()> {
	if let Some(input) = input {
		set_anyhow(payload, "input", bytes_to_js(input))?;
	}
	Ok(())
}

fn set_optional_request(payload: &Object, request: Option<Request>) -> Result<()> {
	if let Some(request) = request {
		set_anyhow(payload, "request", request_to_js(request)?)?;
	}
	Ok(())
}

fn conn_to_js(conn: ConnHandle) -> JsValue {
	JsValue::from(WasmConnHandle::from_core(conn))
}

fn cancellation_token_to_js(token: CoreCancellationToken) -> JsValue {
	JsValue::from(WasmCancellationToken { inner: token })
}

fn optional_bytes_from_js(value: JsValue) -> Option<Vec<u8>> {
	if value.is_null() || value.is_undefined() {
		None
	} else {
		Some(js_to_bytes(value))
	}
}

/// The `run` wrapper resolves to a boolean; anything else is a host bug and
/// must not be read as either outcome.
fn run_accepted_from_js(value: JsValue) -> Result<bool> {
	value
		.as_bool()
		.ok_or_else(|| anyhow!("run callback must resolve to a boolean"))
}

async fn serialize_state(
	callback: &Function,
	ctx: &CoreActorContext,
	reason: SerializeStateReason,
) -> Result<Vec<StateDelta>> {
	let payload = lifecycle_payload(ctx)?;
	set_anyhow(
		&payload,
		"reason",
		JsValue::from_str(match reason {
			SerializeStateReason::Save => "save",
			SerializeStateReason::Inspector => "inspector",
		}),
	)?;
	let value = call_callback(callback, &payload.into()).await?;
	state_delta_payload_from_js(value)
}

#[wasm_bindgen(js_name = CancellationToken)]
#[derive(Clone)]
pub struct WasmCancellationToken {
	inner: CoreCancellationToken,
}

#[wasm_bindgen(js_class = CancellationToken)]
impl WasmCancellationToken {
	#[wasm_bindgen(constructor)]
	pub fn new() -> Self {
		Self {
			inner: CoreCancellationToken::new(),
		}
	}

	#[wasm_bindgen]
	pub fn aborted(&self) -> bool {
		self.inner.is_cancelled()
	}

	#[wasm_bindgen]
	pub fn cancel(&self) {
		self.inner.cancel();
	}

	/// Calls `callback` once when the token is cancelled. Release the returned
	/// listener when cancellation no longer matters; otherwise the waiting task
	/// and the callback stay alive until the token is cancelled.
	#[wasm_bindgen(js_name = onCancelled)]
	pub fn on_cancelled(&self, callback: Function) -> WasmCancellationListener {
		// The waiter wakes when either the token or the listener's release cancels
		// its child token, and the release flag tells the two apart.
		let wake = self.inner.child_token();
		let released = Rc::new(Cell::new(false));
		let listener = WasmCancellationListener {
			wake: wake.clone(),
			released: released.clone(),
		};
		spawn_local(async move {
			wake.cancelled().await;
			if !released.get() {
				let _ = callback.call0(&JsValue::UNDEFINED);
			}
		});
		listener
	}
}

/// Registration returned by `CancellationToken.onCancelled`.
#[wasm_bindgen(js_name = CancellationListener)]
pub struct WasmCancellationListener {
	wake: CoreCancellationToken,
	released: Rc<Cell<bool>>,
}

#[wasm_bindgen(js_class = CancellationListener)]
impl WasmCancellationListener {
	/// Stops waiting for cancellation without calling the callback.
	#[wasm_bindgen]
	pub fn release(&self) {
		self.released.set(true);
		self.wake.cancel();
	}
}

impl Default for WasmCancellationToken {
	fn default() -> Self {
		Self::new()
	}
}

/// Per-start wasm data hung on the host slot of core's `CallbackActorState`:
/// the JavaScript runtime state bag and the region tables behind the
/// `beginKeepAwake` / `beginWebsocketCallback` exports. It is installed by the
/// first export that needs it, so it lives exactly as long as the generation.
struct WasmHostState {
	runtime_state: JsValue,
	keep_awake_regions: RefCell<HashMap<u32, KeepAwakeRegion>>,
	websocket_callback_regions: RefCell<HashMap<u32, WebSocketCallbackRegion>>,
	next_keep_awake_region_id: Cell<u32>,
	next_websocket_callback_region_id: Cell<u32>,
}

impl WasmHostState {
	fn new() -> Self {
		Self {
			runtime_state: Object::new().into(),
			keep_awake_regions: RefCell::new(HashMap::new()),
			websocket_callback_regions: RefCell::new(HashMap::new()),
			next_keep_awake_region_id: Cell::new(0),
			next_websocket_callback_region_id: Cell::new(0),
		}
	}

	fn begin_keep_awake(&self, region: KeepAwakeRegion) -> u32 {
		let mut regions = self.keep_awake_regions.borrow_mut();
		let Some(region_id) = allocate_region_id(&self.next_keep_awake_region_id, &regions) else {
			console_error("failed to begin keep-awake region: no region ids available");
			return 0;
		};
		regions.insert(region_id, region);
		region_id
	}

	fn end_keep_awake(&self, region_id: u32) {
		if region_id == 0 {
			return;
		}
		self.keep_awake_regions.borrow_mut().remove(&region_id);
	}

	fn begin_websocket_callback(&self, region: WebSocketCallbackRegion) -> u32 {
		let mut regions = self.websocket_callback_regions.borrow_mut();
		let Some(region_id) = allocate_region_id(&self.next_websocket_callback_region_id, &regions)
		else {
			console_error("failed to begin websocket callback region: no region ids available");
			return 0;
		};
		regions.insert(region_id, region);
		region_id
	}

	fn end_websocket_callback(&self, region_id: u32) {
		if region_id == 0 {
			return;
		}
		self.websocket_callback_regions
			.borrow_mut()
			.remove(&region_id);
	}
}

/// Allocates the next region id after `next` that is not live in `regions`.
/// Id `0` is the untracked sentinel a failed begin returns, so it is never
/// handed out; ids wrap around live entries instead of panicking.
fn allocate_region_id<T>(next: &Cell<u32>, regions: &HashMap<u32, T>) -> Option<u32> {
	let mut region_id = next.get();
	for _ in 0..u32::MAX {
		region_id = region_id.wrapping_add(1);
		if region_id == 0 {
			region_id = 1;
		}
		if !regions.contains_key(&region_id) {
			next.set(region_id);
			return Some(region_id);
		}
	}
	None
}

#[wasm_bindgen(js_name = ActorContext)]
#[derive(Clone)]
pub struct WasmActorContext {
	inner: CoreActorContext,
}

impl WasmActorContext {
	fn from_core(inner: CoreActorContext) -> Self {
		Self { inner }
	}

	/// The callback runtime state core installed for this generation. It is
	/// absent only for a context built outside `callback_actor_factory`.
	fn callback_state(&self) -> Result<Arc<CallbackActorState>> {
		self.inner.callback_state().ok_or_else(|| {
			WasmInvalidState {
				state: "actor context".to_owned(),
				reason: "callback runtime state is not installed for this actor generation"
					.to_owned(),
			}
			.build()
		})
	}

	/// Runs `with` against this generation's host state, installing it on first
	/// use. A failed install means an earlier caller installed one, so the slot
	/// is read back rather than reported.
	fn with_host_state<T>(&self, with: impl FnOnce(&WasmHostState) -> T) -> Result<T> {
		let state = self.callback_state()?;
		if state.host_state::<WasmHostState>().is_none() {
			let install = state.set_host_state(Box::new(WasmHostState::new()));
			if let Err(error) = install
				&& state.host_state::<WasmHostState>().is_none()
			{
				return Err(error);
			}
		}
		let host = state.host_state::<WasmHostState>().ok_or_else(|| {
			WasmInvalidState {
				state: "actor context".to_owned(),
				reason: "host state slot holds a value of another type".to_owned(),
			}
			.build()
		})?;
		Ok(with(host))
	}

	/// Host-state access for exports whose signature cannot carry an error. The
	/// only failure is a context built outside the callback runtime, which no
	/// caller can recover from, so it surfaces as a thrown JavaScript error.
	fn host_state_or_throw<T>(&self, with: impl FnOnce(&WasmHostState) -> T) -> T {
		self.with_host_state(with)
			.unwrap_or_else(|error| wasm_bindgen::throw_val(anyhow_to_js_error(error)))
	}
}

#[wasm_bindgen(js_class = ActorContext)]
impl WasmActorContext {
	#[wasm_bindgen(constructor)]
	pub fn new() -> Result<WasmActorContext, JsValue> {
		Err(js_error(
			"ActorContext instances are created by rivetkit-core callbacks",
		))
	}

	#[wasm_bindgen]
	pub fn state(&self) -> Vec<u8> {
		self.inner.state()
	}

	#[wasm_bindgen(js_name = runtimeState)]
	pub fn runtime_state(&self) -> JsValue {
		self.host_state_or_throw(|host| host.runtime_state.clone())
	}

	#[wasm_bindgen]
	pub fn sql(&self) -> WasmSqliteDb {
		WasmSqliteDb {
			inner: self.inner.sql().clone(),
		}
	}

	#[wasm_bindgen]
	pub fn kv(&self) -> WasmKv {
		WasmKv {
			inner: self.inner.clone(),
		}
	}

	#[wasm_bindgen(js_name = actorId)]
	pub fn actor_id(&self) -> String {
		self.inner.actor_id().to_owned()
	}

	#[wasm_bindgen]
	pub fn name(&self) -> String {
		self.inner.name().to_owned()
	}

	#[wasm_bindgen]
	pub fn key(&self) -> Result<JsValue, JsValue> {
		serde_wasm_bindgen::to_value(&wasm_actor_key(self.inner.key())).map_err(Into::into)
	}

	/// The individual actor forks behind this actor, oldest first.
	#[wasm_bindgen(js_name = forkChain)]
	pub fn fork_chain(&self) -> Result<JsValue, JsValue> {
		let links: Vec<WasmForkLink> = self
			.inner
			.fork_chain()
			.iter()
			.map(|link| WasmForkLink {
				actor_id: link.actor_id.clone(),
				key: wasm_actor_key(&link.key),
				forked_at: link.forked_at as f64,
			})
			.collect();
		serde_wasm_bindgen::to_value(&links).map_err(Into::into)
	}

	#[wasm_bindgen]
	pub fn region(&self) -> String {
		self.inner.region().to_owned()
	}

	/// The name of the namespace the actor runs in.
	#[wasm_bindgen]
	pub fn namespace(&self) -> String {
		self.inner.namespace().to_owned()
	}

	#[wasm_bindgen(js_name = beginOnStateChange)]
	pub fn begin_on_state_change(&self) {
		self.inner.on_state_change_started();
	}

	#[wasm_bindgen(js_name = endOnStateChange)]
	pub fn end_on_state_change(&self) {
		self.inner.on_state_change_finished();
	}

	#[wasm_bindgen(js_name = requestSave)]
	pub fn request_save(&self, opts: JsValue) {
		let opts: WasmRequestSaveOpts = if opts.is_null() || opts.is_undefined() {
			WasmRequestSaveOpts::default()
		} else {
			serde_wasm_bindgen::from_value(opts).unwrap_or_default()
		};
		self.inner.request_save(RequestSaveOpts {
			immediate: opts.immediate.unwrap_or(false),
			max_wait_ms: opts.max_wait_ms,
		});
	}

	#[wasm_bindgen(js_name = requestSaveAndWait)]
	pub async fn request_save_and_wait(&self, opts: JsValue) -> Result<(), JsValue> {
		let opts: WasmRequestSaveOpts = if opts.is_null() || opts.is_undefined() {
			WasmRequestSaveOpts::default()
		} else {
			serde_wasm_bindgen::from_value(opts)?
		};
		self.inner
			.request_save_and_wait(RequestSaveOpts {
				immediate: opts.immediate.unwrap_or(false),
				max_wait_ms: opts.max_wait_ms,
			})
			.await
			.map_err(anyhow_to_js_error)
	}

	#[wasm_bindgen(js_name = saveState)]
	pub async fn save_state(&self, payload: JsValue) -> Result<(), JsValue> {
		let deltas = state_delta_payload_from_js(payload).map_err(anyhow_to_js_error)?;
		self.inner
			.save_state(deltas)
			.await
			.map_err(anyhow_to_js_error)
	}

	#[wasm_bindgen(js_name = beginStateTransaction)]
	pub async fn begin_state_transaction(
		&self,
		timeout_ms: Option<f64>,
		name: Option<String>,
	) -> Result<WasmActorStateTransaction, JsValue> {
		let timeout = timeout_ms.map(transaction_timeout).transpose()?;
		self.inner
			.begin_named_state_transaction(name.as_deref(), timeout)
			.await
			.map(|inner| WasmActorStateTransaction { inner })
			.map_err(anyhow_to_js_error)
	}

	#[wasm_bindgen(js_name = saveStateAndWorkflowBatch)]
	pub async fn save_state_and_workflow_batch(&self, writes: JsValue) -> Result<(), JsValue> {
		let writes: Vec<WasmWorkflowKvWrite> = serde_wasm_bindgen::from_value(writes)?;
		self.inner
			.save_state_and_workflow_batch(
				writes
					.into_iter()
					.map(|write| WorkflowKvWrite {
						key: write.key,
						value: write.value,
					})
					.collect(),
			)
			.await
			.map_err(anyhow_to_js_error)
	}

	#[wasm_bindgen(js_name = verifyInspectorAuth)]
	pub async fn verify_inspector_auth(&self, bearer_token: Option<String>) -> Result<(), JsValue> {
		InspectorAuth::new()
			.verify(&self.inner, bearer_token.as_deref())
			.await
			.map_err(anyhow_to_js_error)
	}

	#[wasm_bindgen(js_name = inspectorSnapshot)]
	pub fn inspector_snapshot(&self) -> Result<Object, JsValue> {
		let snapshot = self.inner.inspector_snapshot();
		let object = object();
		set(
			&object,
			"stateRevision",
			JsValue::from_f64(snapshot.state_revision as f64),
		)?;
		set(
			&object,
			"connectionsRevision",
			JsValue::from_f64(snapshot.connections_revision as f64),
		)?;
		set(
			&object,
			"queueRevision",
			JsValue::from_f64(snapshot.queue_revision as f64),
		)?;
		set(
			&object,
			"activeConnections",
			JsValue::from_f64(snapshot.active_connections as f64),
		)?;
		set(
			&object,
			"queueSize",
			JsValue::from_f64(snapshot.queue_size as f64),
		)?;
		set(
			&object,
			"connectedClients",
			JsValue::from_f64(snapshot.connected_clients as f64),
		)?;
		Ok(object)
	}

	#[wasm_bindgen(js_name = takePendingHibernationChanges)]
	pub fn take_pending_hibernation_changes(&self) -> Array {
		let array = Array::new();
		for conn_id in self.inner.take_pending_hibernation_changes() {
			array.push(&JsValue::from_str(&conn_id));
		}
		array
	}

	#[wasm_bindgen(js_name = dirtyHibernatableConns)]
	pub fn dirty_hibernatable_conns(&self) -> Array {
		let array = Array::new();
		for conn in self.inner.dirty_hibernatable_conns() {
			array.push(&JsValue::from(WasmConnHandle::from_core(conn)));
		}
		array
	}

	#[wasm_bindgen]
	pub fn conns(&self) -> Array {
		let array = Array::new();
		for conn in self.inner.conns() {
			array.push(&JsValue::from(WasmConnHandle::from_core(conn)));
		}
		array
	}

	#[wasm_bindgen(js_name = connectConn)]
	pub async fn connect_conn(
		&self,
		params: Vec<u8>,
		request: JsValue,
	) -> Result<WasmConnHandle, JsValue> {
		let request = request_from_js(request).map_err(anyhow_to_js_error)?;
		self.inner
			.connect_conn_with_request(params, request, async { Ok(Vec::new()) })
			.await
			.map(WasmConnHandle::from_core)
			.map_err(anyhow_to_js_error)
	}

	#[wasm_bindgen(js_name = setAlarm)]
	pub fn set_alarm(&self, timestamp_ms: Option<f64>) -> Result<(), JsValue> {
		let timestamp_ms = timestamp_ms
			.filter(|value| value.is_finite())
			.map(|value| value.trunc() as i64);
		self.inner
			.set_alarm(timestamp_ms)
			.map_err(anyhow_to_js_error)
	}

	#[wasm_bindgen(js_name = setRunWakeAt)]
	pub async fn set_run_wake_at(&self, timestamp_ms: Option<f64>) -> Result<(), JsValue> {
		let timestamp_ms = timestamp_ms
			.filter(|value| value.is_finite())
			.map(|value| value.trunc() as i64);
		self.inner
			.set_run_wake_at(timestamp_ms)
			.await
			.map_err(anyhow_to_js_error)
	}

	#[wasm_bindgen]
	pub fn sleep(&self) -> Result<(), JsValue> {
		self.inner.sleep().map_err(anyhow_to_js_error)
	}

	#[wasm_bindgen]
	pub fn destroy(&self) -> Result<(), JsValue> {
		self.inner.destroy().map_err(anyhow_to_js_error)
	}

	/// Aborts when the actor enters its sleep grace or when the callback loop
	/// exits and cancels in-flight dispatches, the same two sources the NAPI
	/// binding combines.
	#[wasm_bindgen(js_name = abortSignal)]
	pub fn abort_signal(&self) -> Result<JsValue, JsValue> {
		let controller = new_js_class("AbortController")?;
		let actor_token = self.inner.actor_abort_signal();
		let dispatch_token = self
			.inner
			.callback_state()
			.map(|state| state.dispatch_abort());
		let already_aborted = actor_token.is_cancelled()
			|| dispatch_token
				.as_ref()
				.is_some_and(|token| token.is_cancelled());
		if already_aborted {
			call_js_method0(&controller, "abort")?;
		} else {
			let controller_for_task = controller.clone();
			spawn_local(async move {
				let dispatch_cancelled = async move {
					match dispatch_token {
						Some(token) => token.cancelled().await,
						None => pending::<()>().await,
					}
				};
				tokio::select! {
					_ = actor_token.cancelled() => {}
					_ = dispatch_cancelled => {}
				}
				if let Err(error) = call_js_method0(&controller_for_task, "abort") {
					console_error(&format!(
						"failed to abort wasm actor abort signal: {}",
						js_value_to_anyhow(error)
					));
				}
			});
		}
		Reflect::get(&controller, &JsValue::from_str("signal"))
	}

	#[wasm_bindgen]
	pub fn broadcast(&self, name: String, args: Vec<u8>) {
		self.inner.broadcast(&name, &args);
	}

	#[wasm_bindgen(js_name = waitUntil)]
	pub fn wait_until(&self, promise: Promise) {
		let actor_id = self.inner.actor_id().to_owned();
		self.inner.wait_until(async move {
			if let Err(error) = JsFuture::from(promise).await {
				console_error(&format!(
					"actor wait_until promise rejected for actor {actor_id}: {}",
					js_value_to_anyhow(error)
				));
			}
		});
	}

	#[wasm_bindgen(js_name = waitForTrackedShutdownWork)]
	pub async fn wait_for_tracked_shutdown_work(&self) -> bool {
		self.inner.wait_for_tracked_shutdown_work().await
	}

	#[wasm_bindgen(js_name = waitForTrackedShutdownWorkUnbounded)]
	pub async fn wait_for_tracked_shutdown_work_unbounded(&self) {
		self.inner.wait_for_tracked_shutdown_work_unbounded().await;
	}

	#[wasm_bindgen(js_name = keepAwake)]
	pub fn keep_awake(&self, promise: Promise) {
		console_error("keepAwake binding is deprecated; use beginKeepAwake/endKeepAwake");
		let actor_id = self.inner.actor_id().to_owned();
		self.inner.spawn_work(ActorWorkKind::KeepAwake, async move {
			if let Err(error) = JsFuture::from(promise).await {
				console_error(&format!(
					"actor keepAwake promise rejected for actor {actor_id}: {}",
					js_value_to_anyhow(error)
				));
			}
		});
	}

	#[wasm_bindgen(js_name = registerTask)]
	pub fn register_task(&self, promise: Promise) {
		let actor_id = self.inner.actor_id().to_owned();
		self.inner.register_task(async move {
			if let Err(error) = JsFuture::from(promise).await {
				console_error(&format!(
					"actor registered task promise rejected for actor {actor_id}: {}",
					js_value_to_anyhow(error)
				));
			}
		});
	}

	#[wasm_bindgen(js_name = restartRunHandler)]
	pub fn restart_run_handler(&self) -> Result<(), JsValue> {
		self.callback_state()
			.and_then(|state| state.restart_run_handler(None))
			.map_err(anyhow_to_js_error)
	}

	#[wasm_bindgen(js_name = beginKeepAwake)]
	pub fn begin_keep_awake(&self) -> u32 {
		self.host_state_or_throw(|host| host.begin_keep_awake(self.inner.keep_awake_region()))
	}

	#[wasm_bindgen(js_name = endKeepAwake)]
	pub fn end_keep_awake(&self, region_id: u32) {
		self.host_state_or_throw(|host| host.end_keep_awake(region_id));
	}

	#[wasm_bindgen(js_name = beginWebsocketCallback)]
	pub fn begin_websocket_callback(&self) -> u32 {
		self.host_state_or_throw(|host| {
			host.begin_websocket_callback(self.inner.websocket_callback_region())
		})
	}

	#[wasm_bindgen(js_name = endWebsocketCallback)]
	pub fn end_websocket_callback(&self, region_id: u32) {
		self.host_state_or_throw(|host| host.end_websocket_callback(region_id));
	}

	#[wasm_bindgen]
	pub fn schedule(&self) -> WasmSchedule {
		WasmSchedule {
			inner: self.inner.clone(),
		}
	}

	#[wasm_bindgen]
	pub fn queue(&self) -> WasmQueue {
		WasmQueue {
			inner: self.inner.clone(),
		}
	}
}

#[wasm_bindgen(js_name = ConnHandle)]
#[derive(Clone)]
pub struct WasmConnHandle {
	inner: rivetkit_core::ConnHandle,
}

#[wasm_bindgen(js_name = WebSocketHandle)]
#[derive(Clone)]
pub struct WasmWebSocket {
	inner: WebSocket,
}

impl WasmConnHandle {
	fn from_core(inner: rivetkit_core::ConnHandle) -> Self {
		Self { inner }
	}
}

#[wasm_bindgen(js_class = ConnHandle)]
impl WasmConnHandle {
	#[wasm_bindgen]
	pub fn id(&self) -> String {
		self.inner.id().to_owned()
	}

	#[wasm_bindgen]
	pub fn params(&self) -> Vec<u8> {
		self.inner.params()
	}

	#[wasm_bindgen]
	pub fn state(&self) -> Vec<u8> {
		self.inner.state()
	}

	#[wasm_bindgen(js_name = setState)]
	pub fn set_state(&self, state: Vec<u8>) {
		self.inner.set_state(state);
	}

	#[wasm_bindgen(js_name = isHibernatable)]
	pub fn is_hibernatable(&self) -> bool {
		self.inner.is_hibernatable()
	}

	#[wasm_bindgen]
	pub fn send(&self, name: String, args: Vec<u8>) {
		self.inner.send(&name, &args);
	}

	#[wasm_bindgen]
	pub async fn disconnect(&self, reason: Option<String>) -> Result<(), JsValue> {
		self.inner
			.disconnect(reason.as_deref())
			.await
			.map_err(anyhow_to_js_error)
	}
}

impl WasmWebSocket {
	fn from_core(inner: WebSocket) -> Self {
		Self { inner }
	}
}

#[wasm_bindgen(js_class = WebSocketHandle)]
impl WasmWebSocket {
	#[wasm_bindgen]
	pub fn send(&self, data: Vec<u8>, binary: bool) -> Result<(), JsValue> {
		let message = if binary {
			WsMessage::Binary(data)
		} else {
			WsMessage::Text(String::from_utf8(data).map_err(|error| {
				js_error(&format!("websocket text frame is not valid utf-8: {error}"))
			})?)
		};
		self.inner.send(message);
		Ok(())
	}

	#[wasm_bindgen]
	pub async fn close(&self, code: Option<u16>, reason: Option<String>) -> Result<(), JsValue> {
		self.inner.close(code, reason).await;
		Ok(())
	}

	#[wasm_bindgen(js_name = setEventCallback)]
	pub fn set_event_callback(&self, callback: Function) {
		let callback = Arc::new(WasmFunction(callback));
		let message_callback = callback.clone();
		self.inner.configure_message_event_callback(Some(Arc::new(
			move |message, message_index| {
				let event = websocket_message_event_to_js(message, message_index)
					.map_err(js_value_to_anyhow)?;
				message_callback.call1(&event)?;
				Ok(())
			},
		)));

		let callback = callback.clone();
		self.inner.configure_close_event_callback(Some(Arc::new(
			move |code, reason, was_clean| {
				let callback = callback.clone();
				let result = (|| {
					let event = websocket_close_event_to_js(code, reason, was_clean)
						.map_err(js_value_to_anyhow)?;
					callback.call1(&event).map(|_| ())
				})();
				Box::pin(async move { result })
			},
		)));
	}
}

#[wasm_bindgen(js_name = Schedule)]
pub struct WasmSchedule {
	inner: rivetkit_core::ActorContext,
}

#[wasm_bindgen(js_class = Schedule)]
impl WasmSchedule {
	#[wasm_bindgen]
	pub async fn after(
		&self,
		duration_ms: f64,
		action_name: String,
		args: Vec<u8>,
	) -> Result<String, JsValue> {
		let duration = if duration_ms.is_finite() && duration_ms > 0.0 {
			Duration::from_millis(duration_ms as u64)
		} else {
			Duration::from_millis(0)
		};
		self.inner
			.after(duration, &action_name, &args)
			.await
			.map_err(anyhow_to_js_error)
	}

	#[wasm_bindgen]
	pub async fn at(
		&self,
		timestamp_ms: f64,
		action_name: String,
		args: Vec<u8>,
	) -> Result<String, JsValue> {
		self.inner
			.at(timestamp_ms as i64, &action_name, &args)
			.await
			.map_err(anyhow_to_js_error)
	}

	#[wasm_bindgen]
	pub async fn cancel(&self, id: String) -> Result<bool, JsValue> {
		self.inner
			.cancel_schedule(&id)
			.await
			.map_err(anyhow_to_js_error)
	}

	#[wasm_bindgen]
	pub async fn get(&self, id: String) -> Result<JsValue, JsValue> {
		let event = self
			.inner
			.get_scheduled_event(&id)
			.await
			.map_err(anyhow_to_js_error)?;
		serde_wasm_bindgen::to_value(&event).map_err(Into::into)
	}

	#[wasm_bindgen]
	pub async fn list(&self) -> Result<JsValue, JsValue> {
		let events = self
			.inner
			.list_scheduled_events()
			.await
			.map_err(anyhow_to_js_error)?;
		serde_wasm_bindgen::to_value(&events).map_err(Into::into)
	}

	#[wasm_bindgen(js_name = cronSet)]
	pub async fn cron_set(
		&self,
		name: String,
		expression: String,
		timezone: Option<String>,
		action_name: String,
		args: Vec<u8>,
		max_history: Option<f64>,
	) -> Result<(), JsValue> {
		self.inner
			.cron_set(
				&name,
				&expression,
				timezone.as_deref(),
				&action_name,
				&args,
				max_history.map(|value| value as i64),
			)
			.await
			.map_err(anyhow_to_js_error)
	}

	#[wasm_bindgen(js_name = cronEvery)]
	pub async fn cron_every(
		&self,
		name: String,
		interval_ms: f64,
		action_name: String,
		args: Vec<u8>,
		max_history: Option<f64>,
	) -> Result<(), JsValue> {
		self.inner
			.cron_every(
				&name,
				interval_ms as i64,
				&action_name,
				&args,
				max_history.map(|value| value as i64),
			)
			.await
			.map_err(anyhow_to_js_error)
	}

	#[wasm_bindgen(js_name = cronGet)]
	pub async fn cron_get(&self, name: String) -> Result<JsValue, JsValue> {
		let job = self
			.inner
			.cron_get(&name)
			.await
			.map_err(anyhow_to_js_error)?;
		serde_wasm_bindgen::to_value(&job).map_err(Into::into)
	}

	#[wasm_bindgen(js_name = cronList)]
	pub async fn cron_list(&self) -> Result<JsValue, JsValue> {
		let jobs = self.inner.cron_list().await.map_err(anyhow_to_js_error)?;
		serde_wasm_bindgen::to_value(&jobs).map_err(Into::into)
	}

	#[wasm_bindgen(js_name = cronDelete)]
	pub async fn cron_delete(&self, name: String) -> Result<bool, JsValue> {
		self.inner
			.cron_delete(&name)
			.await
			.map_err(anyhow_to_js_error)
	}

	#[wasm_bindgen(js_name = cronHistory)]
	pub async fn cron_history(&self, name: String, limit: Option<f64>) -> Result<JsValue, JsValue> {
		let history = self
			.inner
			.cron_history(&name, limit.map(|value| value as i64))
			.await
			.map_err(anyhow_to_js_error)?;
		serde_wasm_bindgen::to_value(&history).map_err(Into::into)
	}
}

#[wasm_bindgen(js_name = Kv)]
pub struct WasmKv {
	inner: rivetkit_core::ActorContext,
}

#[wasm_bindgen(js_class = Kv)]
#[allow(deprecated)]
impl WasmKv {
	#[wasm_bindgen]
	pub async fn get(&self, key: Vec<u8>) -> Result<JsValue, JsValue> {
		self.inner
			.kv_batch_get(&[key.as_slice()])
			.await
			.map(|mut values| match values.pop().flatten() {
				Some(value) => bytes_to_js(&value),
				None => JsValue::NULL,
			})
			.map_err(anyhow_to_js_error)
	}

	#[wasm_bindgen]
	pub async fn put(&self, key: Vec<u8>, value: Vec<u8>) -> Result<(), JsValue> {
		self.inner
			.kv_batch_put(&[(key.as_slice(), value.as_slice())])
			.await
			.map_err(anyhow_to_js_error)
	}

	#[wasm_bindgen(js_name = delete)]
	pub async fn delete_key(&self, key: Vec<u8>) -> Result<(), JsValue> {
		self.inner
			.kv_batch_delete(&[key.as_slice()])
			.await
			.map_err(anyhow_to_js_error)
	}

	#[wasm_bindgen(js_name = deleteRange)]
	pub async fn delete_range(&self, start: Vec<u8>, end: Vec<u8>) -> Result<(), JsValue> {
		self.inner
			.kv_delete_range(&start, &end)
			.await
			.map_err(anyhow_to_js_error)
	}

	#[wasm_bindgen(js_name = listPrefix)]
	pub async fn list_prefix(&self, prefix: Vec<u8>, options: JsValue) -> Result<JsValue, JsValue> {
		self.inner
			.kv_list_prefix(&prefix, list_opts_from_js(options)?)
			.await
			.map(kv_entries_to_js)
			.map_err(anyhow_to_js_error)
	}

	#[wasm_bindgen(js_name = listRange)]
	pub async fn list_range(
		&self,
		start: Vec<u8>,
		end: Vec<u8>,
		options: JsValue,
	) -> Result<JsValue, JsValue> {
		self.inner
			.kv_list_range(&start, &end, list_opts_from_js(options)?)
			.await
			.map(kv_entries_to_js)
			.map_err(anyhow_to_js_error)
	}

	#[wasm_bindgen(js_name = batchGet)]
	pub async fn batch_get(&self, keys: Array) -> Result<JsValue, JsValue> {
		let keys = bytes_array_from_js(keys);
		let key_refs: Vec<&[u8]> = keys.iter().map(Vec::as_slice).collect();
		self.inner
			.kv_batch_get(&key_refs)
			.await
			.map(|values| {
				let array = Array::new();
				for value in values {
					array.push(
						&value
							.map(|value| bytes_to_js(&value))
							.unwrap_or(JsValue::NULL),
					);
				}
				array.into()
			})
			.map_err(anyhow_to_js_error)
	}

	#[wasm_bindgen(js_name = batchPut)]
	pub async fn batch_put(&self, entries: Array) -> Result<(), JsValue> {
		let entries = kv_entries_from_js(entries)?;
		let entry_refs: Vec<(&[u8], &[u8])> = entries
			.iter()
			.map(|(key, value)| (key.as_slice(), value.as_slice()))
			.collect();
		self.inner
			.kv_batch_put(&entry_refs)
			.await
			.map_err(anyhow_to_js_error)
	}

	#[wasm_bindgen(js_name = batchDelete)]
	pub async fn batch_delete(&self, keys: Array) -> Result<(), JsValue> {
		let keys = bytes_array_from_js(keys);
		let key_refs: Vec<&[u8]> = keys.iter().map(Vec::as_slice).collect();
		self.inner
			.kv_batch_delete(&key_refs)
			.await
			.map_err(anyhow_to_js_error)
	}
}

#[wasm_bindgen(js_name = Queue)]
pub struct WasmQueue {
	inner: rivetkit_core::ActorContext,
}

#[wasm_bindgen(js_class = Queue)]
impl WasmQueue {
	#[wasm_bindgen]
	pub async fn send(&self, name: String, body: Vec<u8>) -> Result<WasmQueueMessage, JsValue> {
		self.inner
			.send(&name, &body)
			.await
			.map(WasmQueueMessage::from_core)
			.map_err(anyhow_to_js_error)
	}

	#[wasm_bindgen(js_name = nextBatch)]
	pub async fn next_batch(
		&self,
		options: JsValue,
		signal: Option<WasmCancellationToken>,
	) -> Result<Array, JsValue> {
		let mut options = queue_next_batch_options(options)?;
		options.signal = signal.map(|signal| signal.inner);
		let messages = self
			.inner
			.next_batch(options)
			.await
			.map_err(anyhow_to_js_error)?;
		queue_messages_to_js(messages)
	}

	#[wasm_bindgen(js_name = waitForNames)]
	pub async fn wait_for_names(
		&self,
		names: JsValue,
		options: JsValue,
		signal: Option<WasmCancellationToken>,
	) -> Result<WasmQueueMessage, JsValue> {
		let names: Vec<String> = serde_wasm_bindgen::from_value(names)?;
		let mut options = queue_wait_options(options)?;
		options.signal = signal.map(|signal| signal.inner);
		self.inner
			.wait_for_names(names, options)
			.await
			.map(WasmQueueMessage::from_core)
			.map_err(anyhow_to_js_error)
	}

	#[wasm_bindgen(js_name = waitForNamesAvailable)]
	pub async fn wait_for_names_available(
		&self,
		names: JsValue,
		options: JsValue,
	) -> Result<(), JsValue> {
		let names: Vec<String> = serde_wasm_bindgen::from_value(names)?;
		self.inner
			.wait_for_names_available(names, queue_wait_options(options)?)
			.await
			.map_err(anyhow_to_js_error)?;
		Ok(())
	}

	#[wasm_bindgen(js_name = completePersisted)]
	pub async fn complete_persisted(
		&self,
		message_id: u64,
		expected_name: String,
		response: Option<Vec<u8>>,
	) -> Result<bool, JsValue> {
		self.inner
			.complete_persisted_message(message_id, &expected_name, response)
			.await
			.map_err(anyhow_to_js_error)
	}

	#[wasm_bindgen(js_name = enqueueAndWait)]
	pub async fn enqueue_and_wait(
		&self,
		name: String,
		body: Vec<u8>,
		options: JsValue,
		signal: Option<WasmCancellationToken>,
	) -> Result<Option<Vec<u8>>, JsValue> {
		let mut options = enqueue_and_wait_options(options)?;
		options.signal = signal.map(|signal| signal.inner);
		self.inner
			.enqueue_and_wait(&name, &body, options)
			.await
			.map_err(anyhow_to_js_error)
	}

	#[wasm_bindgen(js_name = tryNextBatch)]
	pub fn try_next_batch(&self, options: JsValue) -> Result<Array, JsValue> {
		let options = queue_try_next_batch_options(options)?;
		let messages = self
			.inner
			.try_next_batch(options)
			.map_err(anyhow_to_js_error)?;
		queue_messages_to_js(messages)
	}

	#[wasm_bindgen(js_name = maxSize)]
	pub fn max_size(&self) -> u32 {
		self.inner.queue().max_size()
	}

	#[wasm_bindgen]
	pub async fn reset(&self) -> Result<(), JsValue> {
		self.inner.queue().reset().await.map_err(anyhow_to_js_error)
	}

	#[wasm_bindgen(js_name = inspectMessages)]
	pub async fn inspect_messages(&self) -> Result<Array, JsValue> {
		let messages = self
			.inner
			.inspect_messages()
			.await
			.map_err(anyhow_to_js_error)?;
		let array = Array::new();
		for message in messages {
			let object = object();
			set(&object, "id", JsValue::from_f64(message.id as f64))?;
			set(&object, "name", JsValue::from_str(&message.name))?;
			set(
				&object,
				"createdAtMs",
				JsValue::from_f64(message.created_at as f64),
			)?;
			array.push(&object.into());
		}
		Ok(array)
	}
}

#[wasm_bindgen(js_name = QueueMessage)]
pub struct WasmQueueMessage {
	inner: Option<QueueMessage>,
}

impl WasmQueueMessage {
	fn from_core(inner: QueueMessage) -> Self {
		Self { inner: Some(inner) }
	}

	fn inner(&self) -> &QueueMessage {
		self.inner
			.as_ref()
			.expect_throw("queue message already completed")
	}
}

#[wasm_bindgen(js_class = QueueMessage)]
impl WasmQueueMessage {
	#[wasm_bindgen]
	pub fn id(&self) -> u64 {
		self.inner().id
	}

	#[wasm_bindgen]
	pub fn name(&self) -> String {
		self.inner().name.clone()
	}

	#[wasm_bindgen]
	pub fn body(&self) -> Vec<u8> {
		self.inner().body.clone()
	}

	#[wasm_bindgen(js_name = createdAt)]
	pub fn created_at(&self) -> f64 {
		self.inner().created_at as f64
	}

	#[wasm_bindgen(js_name = isCompletable)]
	pub fn is_completable(&self) -> bool {
		self.inner().clone().into_completable().is_ok()
	}

	#[wasm_bindgen]
	pub async fn complete(&mut self, response: JsValue) -> Result<(), JsValue> {
		let message = self
			.inner
			.take()
			.ok_or_else(|| js_error("queue message already completed"))?;
		let response = if response.is_null() || response.is_undefined() {
			None
		} else {
			Some(js_to_bytes(response))
		};
		message.complete(response).await.map_err(anyhow_to_js_error)
	}
}

#[wasm_bindgen(js_name = SqliteDb)]
pub struct WasmSqliteDb {
	inner: rivetkit_core::SqliteDb,
}

#[wasm_bindgen(js_class = SqliteDb)]
impl WasmSqliteDb {
	#[wasm_bindgen]
	pub async fn exec(&self, sql: String) -> Result<JsValue, JsValue> {
		self.inner
			.exec(sql)
			.await
			.map(query_result_to_js)
			.map_err(anyhow_to_js_error)
	}

	#[wasm_bindgen]
	pub async fn execute(&self, sql: String, params: JsValue) -> Result<JsValue, JsValue> {
		self.inner
			.execute(sql, bind_params_from_js(params)?)
			.await
			.map(execute_result_to_js)
			.map_err(anyhow_to_js_error)
	}

	#[wasm_bindgen(js_name = executeBatch)]
	pub async fn execute_batch(&self, statements: JsValue) -> Result<JsValue, JsValue> {
		let statements: Vec<WasmSqliteBatchStatement> = serde_wasm_bindgen::from_value(statements)?;
		let statements = statements
			.into_iter()
			.map(|statement| {
				Ok(SqliteBatchStatement {
					sql: statement.sql,
					params: statement
						.params
						.map(|params| {
							params
								.into_iter()
								.map(bind_param_from_wasm)
								.collect::<Result<Vec<_>, _>>()
						})
						.transpose()?,
				})
			})
			.collect::<Result<Vec<_>, JsValue>>()?;
		let results = self
			.inner
			.execute_batch(statements)
			.await
			.map_err(anyhow_to_js_error)?;
		let values = Array::new();
		for result in results {
			values.push(&execute_result_to_js(result));
		}
		Ok(values.into())
	}

	#[wasm_bindgen]
	pub async fn query(&self, sql: String, params: JsValue) -> Result<JsValue, JsValue> {
		self.inner
			.query(sql, bind_params_from_js(params)?)
			.await
			.map(query_result_to_js)
			.map_err(anyhow_to_js_error)
	}

	#[wasm_bindgen]
	pub async fn run(&self, sql: String, params: JsValue) -> Result<JsValue, JsValue> {
		let result = self
			.inner
			.run(sql, bind_params_from_js(params)?)
			.await
			.map_err(anyhow_to_js_error)?;
		let object = object();
		set(&object, "changes", JsValue::from_f64(result.changes as f64))?;
		Ok(object.into())
	}

	#[wasm_bindgen]
	pub async fn close(&self) -> Result<(), JsValue> {
		self.inner.close().await.map_err(anyhow_to_js_error)
	}

	#[wasm_bindgen(js_name = beginTransaction)]
	pub async fn begin_transaction(
		&self,
		timeout_ms: Option<f64>,
		name: Option<String>,
	) -> Result<WasmSqliteTransaction, JsValue> {
		let timeout = timeout_ms.map(transaction_timeout).transpose()?;
		self.inner
			.begin_named_transaction(name.as_deref(), timeout)
			.await
			.map(|inner| WasmSqliteTransaction { inner })
			.map_err(anyhow_to_js_error)
	}
}

#[wasm_bindgen(js_name = SqliteTransaction)]
pub struct WasmSqliteTransaction {
	inner: rivetkit_core::SqliteTransaction,
}

#[wasm_bindgen(js_class = SqliteTransaction)]
impl WasmSqliteTransaction {
	#[wasm_bindgen]
	pub async fn exec(&self, sql: String) -> Result<JsValue, JsValue> {
		self.inner
			.exec(sql)
			.await
			.map(query_result_to_js)
			.map_err(anyhow_to_js_error)
	}

	#[wasm_bindgen]
	pub async fn execute(&self, sql: String, params: JsValue) -> Result<JsValue, JsValue> {
		self.inner
			.execute(sql, bind_params_from_js(params)?)
			.await
			.map(execute_result_to_js)
			.map_err(anyhow_to_js_error)
	}

	#[wasm_bindgen]
	pub async fn commit(&self) -> Result<(), JsValue> {
		self.inner.commit().await.map_err(anyhow_to_js_error)
	}

	#[wasm_bindgen]
	pub async fn rollback(&self) -> Result<(), JsValue> {
		self.inner.rollback().await.map_err(anyhow_to_js_error)
	}
}

#[wasm_bindgen(js_name = ActorStateTransaction)]
pub struct WasmActorStateTransaction {
	inner: rivetkit_core::ActorStateTransaction,
}

#[wasm_bindgen(js_class = ActorStateTransaction)]
impl WasmActorStateTransaction {
	#[wasm_bindgen]
	pub async fn execute(&self, sql: String, params: JsValue) -> Result<JsValue, JsValue> {
		self.inner
			.execute(sql, bind_params_from_js(params)?)
			.await
			.map(execute_result_to_js)
			.map_err(anyhow_to_js_error)
	}

	#[wasm_bindgen]
	pub async fn commit(&self, payload: JsValue) -> Result<(), JsValue> {
		let deltas = state_delta_payload_from_js(payload).map_err(anyhow_to_js_error)?;
		self.inner.commit(deltas).await.map_err(anyhow_to_js_error)
	}

	#[wasm_bindgen]
	pub async fn rollback(&self) -> Result<(), JsValue> {
		self.inner.rollback().await.map_err(anyhow_to_js_error)
	}
}

fn transaction_timeout(timeout_ms: f64) -> Result<std::time::Duration, JsValue> {
	if !timeout_ms.is_finite() || timeout_ms <= 0.0 {
		return Err(js_error(
			"transaction timeout must be a positive finite number of milliseconds",
		));
	}
	std::time::Duration::try_from_secs_f64(timeout_ms / 1_000.0)
		.map_err(|_| js_error("transaction timeout is too large to represent"))
}

#[wasm_bindgen(js_name = bridgeRivetErrorPrefix)]
pub fn bridge_rivet_error_prefix() -> String {
	BRIDGE_RIVET_ERROR_PREFIX.to_string()
}

#[wasm_bindgen(js_name = roundTripBytes)]
pub fn round_trip_bytes(bytes: Vec<u8>) -> Vec<u8> {
	bytes
}

#[wasm_bindgen(js_name = uint8ArrayFromBytes)]
pub fn uint8_array_from_bytes(bytes: Vec<u8>) -> Uint8Array {
	Uint8Array::from(bytes.as_slice())
}

#[wasm_bindgen(js_name = awaitPromise)]
pub async fn await_promise(promise: Promise) -> Result<JsValue, JsValue> {
	JsFuture::from(promise).await
}

#[derive(Default, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct WasmRequestSaveOpts {
	immediate: Option<bool>,
	max_wait_ms: Option<u32>,
}

#[derive(Default, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct WasmQueueNextBatchOptions {
	names: Option<Vec<String>>,
	count: Option<u32>,
	timeout_ms: Option<f64>,
	completable: Option<bool>,
}

#[derive(Default, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct WasmQueueWaitOptions {
	timeout_ms: Option<f64>,
	completable: Option<bool>,
}

#[derive(Default, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct WasmQueueEnqueueAndWaitOptions {
	timeout_ms: Option<f64>,
}

#[derive(Default, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct WasmQueueTryNextBatchOptions {
	names: Option<Vec<String>>,
	count: Option<u32>,
	completable: Option<bool>,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct WasmActorKeySegment {
	kind: String,
	string_value: Option<String>,
	number_value: Option<f64>,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct WasmForkLink {
	actor_id: String,
	key: Vec<WasmActorKeySegment>,
	forked_at: f64,
}

fn wasm_actor_key(key: &rivetkit_core::types::ActorKey) -> Vec<WasmActorKeySegment> {
	key.iter()
		.map(|segment| match segment {
			rivetkit_core::ActorKeySegment::String(value) => WasmActorKeySegment {
				kind: "string".to_owned(),
				string_value: Some(value.clone()),
				number_value: None,
			},
			rivetkit_core::ActorKeySegment::Number(value) => WasmActorKeySegment {
				kind: "number".to_owned(),
				string_value: None,
				number_value: Some(*value),
			},
		})
		.collect()
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct WasmStateDeltaPayload {
	state: Option<Vec<u8>>,
	conn_hibernation: Vec<WasmConnHibernationEntry>,
	conn_hibernation_removed: Vec<String>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct WasmWorkflowKvWrite {
	key: Vec<u8>,
	value: Vec<u8>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct WasmConnHibernationEntry {
	conn_id: String,
	bytes: Vec<u8>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct WasmBindParam {
	kind: String,
	int_value: Option<f64>,
	float_value: Option<f64>,
	text_value: Option<String>,
	blob_value: Option<Vec<u8>>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct WasmSqliteBatchStatement {
	sql: String,
	params: Option<Vec<WasmBindParam>>,
}

fn optional_timeout_ms(timeout_ms: Option<f64>) -> Option<Duration> {
	let timeout_ms = timeout_ms?;
	if !timeout_ms.is_finite() || timeout_ms < 0.0 {
		return None;
	}
	Some(Duration::from_millis(timeout_ms as u64))
}

fn queue_next_batch_options(value: JsValue) -> Result<QueueNextBatchOpts, JsValue> {
	let options: WasmQueueNextBatchOptions = if value.is_null() || value.is_undefined() {
		WasmQueueNextBatchOptions::default()
	} else {
		serde_wasm_bindgen::from_value(value)?
	};
	Ok(QueueNextBatchOpts {
		names: options.names,
		count: options.count.unwrap_or(1),
		timeout: optional_timeout_ms(options.timeout_ms),
		signal: None,
		completable: options.completable.unwrap_or(false),
	})
}

fn queue_wait_options(value: JsValue) -> Result<QueueWaitOpts, JsValue> {
	let options: WasmQueueWaitOptions = if value.is_null() || value.is_undefined() {
		WasmQueueWaitOptions::default()
	} else {
		serde_wasm_bindgen::from_value(value)?
	};
	Ok(QueueWaitOpts {
		timeout: optional_timeout_ms(options.timeout_ms),
		signal: None,
		completable: options.completable.unwrap_or(false),
	})
}

fn enqueue_and_wait_options(value: JsValue) -> Result<EnqueueAndWaitOpts, JsValue> {
	let options: WasmQueueEnqueueAndWaitOptions = if value.is_null() || value.is_undefined() {
		WasmQueueEnqueueAndWaitOptions::default()
	} else {
		serde_wasm_bindgen::from_value(value)?
	};
	Ok(EnqueueAndWaitOpts {
		timeout: optional_timeout_ms(options.timeout_ms),
		signal: None,
	})
}

fn queue_try_next_batch_options(value: JsValue) -> Result<QueueTryNextBatchOpts, JsValue> {
	let options: WasmQueueTryNextBatchOptions = if value.is_null() || value.is_undefined() {
		WasmQueueTryNextBatchOptions::default()
	} else {
		serde_wasm_bindgen::from_value(value)?
	};
	Ok(QueueTryNextBatchOpts {
		names: options.names,
		count: options.count.unwrap_or(1),
		completable: options.completable.unwrap_or(false),
	})
}

fn queue_messages_to_js(messages: Vec<QueueMessage>) -> Result<Array, JsValue> {
	let array = Array::new();
	for message in messages {
		array.push(&JsValue::from(WasmQueueMessage::from_core(message)));
	}
	Ok(array)
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct WasmQueueSendResult {
	status: String,
	response: Option<Vec<u8>>,
}

fn request_to_js(request: Request) -> Result<JsValue> {
	let (method, uri, headers, body) = request.to_parts();
	let request_object = object();
	set_anyhow(&request_object, "method", JsValue::from_str(&method))?;
	set_anyhow(&request_object, "uri", JsValue::from_str(&uri))?;
	let headers_object = object();
	for (name, value) in headers {
		set_anyhow(&headers_object, &name, JsValue::from_str(&value))?;
	}
	set_anyhow(&request_object, "headers", headers_object.into())?;
	set_anyhow(&request_object, "body", bytes_to_js(&body))?;
	Ok(request_object.into())
}

fn request_from_js(value: JsValue) -> Result<Option<Request>> {
	if value.is_null() || value.is_undefined() {
		return Ok(None);
	}
	let method = js_string_property(&value, "method")?.unwrap_or_else(|| "GET".to_owned());
	let uri = js_string_property(&value, "uri")?.unwrap_or_else(|| "/".to_owned());
	Ok(Some(Request::from_parts(
		&method,
		&uri,
		js_string_map_property(&value, "headers")?,
		js_bytes_property(&value, "body")?.unwrap_or_default(),
	)?))
}

fn response_from_js(value: JsValue) -> Result<Response> {
	Response::from_parts(
		js_number_property(&value, "status")?.unwrap_or(200.0) as u16,
		js_string_map_property(&value, "headers")?,
		js_bytes_property(&value, "body")?.unwrap_or_default(),
	)
}

fn queue_send_result_from_js(value: JsValue) -> Result<QueueSendResult> {
	let result: WasmQueueSendResult = serde_wasm_bindgen::from_value(value)
		.map_err(|error| anyhow!("decode queue send result: {error}"))?;
	let status = match result.status.as_str() {
		"completed" => QueueSendStatus::Completed,
		"timedOut" => QueueSendStatus::TimedOut,
		other => return Err(anyhow!("invalid queue send status `{other}`")),
	};
	Ok(QueueSendResult {
		status,
		response: result.response,
	})
}

fn websocket_message_event_to_js(
	message: WsMessage,
	message_index: Option<u16>,
) -> Result<JsValue, JsValue> {
	let object = object();
	set(&object, "kind", JsValue::from_str("message"))?;
	match message {
		WsMessage::Text(text) => {
			set(&object, "binary", JsValue::FALSE)?;
			set(&object, "data", JsValue::from_str(&text))?;
		}
		WsMessage::Binary(bytes) => {
			set(&object, "binary", JsValue::TRUE)?;
			set(&object, "data", bytes_to_js(&bytes))?;
		}
	}
	if let Some(message_index) = message_index {
		set(
			&object,
			"messageIndex",
			JsValue::from_f64(message_index as f64),
		)?;
	}
	Ok(object.into())
}

fn websocket_close_event_to_js(
	code: u16,
	reason: String,
	was_clean: bool,
) -> Result<JsValue, JsValue> {
	let object = object();
	set(&object, "kind", JsValue::from_str("close"))?;
	set(&object, "code", JsValue::from_f64(code as f64))?;
	set(&object, "reason", JsValue::from_str(&reason))?;
	set(&object, "wasClean", JsValue::from_bool(was_clean))?;
	Ok(object.into())
}

fn object() -> Object {
	Object::new()
}

fn set(object: &Object, key: &str, value: JsValue) -> Result<(), JsValue> {
	Reflect::set(object, &JsValue::from_str(key), &value).map(|_| ())
}

fn set_anyhow(object: &Object, key: &str, value: JsValue) -> Result<()> {
	set(object, key, value).map_err(js_value_to_anyhow)
}

fn bytes_to_js(bytes: &[u8]) -> JsValue {
	Uint8Array::from(bytes).into()
}

fn js_to_bytes(value: JsValue) -> Vec<u8> {
	if value.is_null() || value.is_undefined() {
		return Vec::new();
	}
	Uint8Array::new(&value).to_vec()
}

fn function_property(target: &JsValue, name: &str) -> Option<Function> {
	Reflect::get(target, &JsValue::from_str(name))
		.ok()
		.and_then(|value| {
			if value.is_null() || value.is_undefined() {
				None
			} else {
				value.dyn_into::<Function>().ok()
			}
		})
}

fn js_property(target: &JsValue, name: &str) -> Result<JsValue> {
	Reflect::get(target, &JsValue::from_str(name)).map_err(js_value_to_anyhow)
}

fn js_string_property(target: &JsValue, name: &str) -> Result<Option<String>> {
	let value = js_property(target, name)?;
	if value.is_null() || value.is_undefined() {
		return Ok(None);
	}
	value
		.as_string()
		.map(Some)
		.ok_or_else(|| anyhow!("property `{name}` must be a string"))
}

fn js_number_property(target: &JsValue, name: &str) -> Result<Option<f64>> {
	let value = js_property(target, name)?;
	if value.is_null() || value.is_undefined() {
		return Ok(None);
	}
	value
		.as_f64()
		.map(Some)
		.ok_or_else(|| anyhow!("property `{name}` must be a number"))
}

fn js_bool_property(target: &JsValue, name: &str) -> Result<Option<bool>> {
	let value = js_property(target, name)?;
	if value.is_null() || value.is_undefined() {
		return Ok(None);
	}
	value
		.as_bool()
		.map(Some)
		.ok_or_else(|| anyhow!("property `{name}` must be a boolean"))
}

fn js_bytes_property(target: &JsValue, name: &str) -> Result<Option<Vec<u8>>> {
	let value = js_property(target, name)?;
	if value.is_null() || value.is_undefined() {
		return Ok(None);
	}
	Ok(Some(js_to_bytes(value)))
}

fn js_string_map_property(target: &JsValue, name: &str) -> Result<HashMap<String, String>> {
	let value = js_property(target, name)?;
	if value.is_null() || value.is_undefined() {
		return Ok(HashMap::new());
	}
	let object = value
		.dyn_into::<Object>()
		.map_err(|_| anyhow!("property `{name}` must be an object"))?;
	let keys = Object::keys(&object);
	let mut map = HashMap::new();
	for index in 0..keys.length() {
		let key = keys
			.get(index)
			.as_string()
			.ok_or_else(|| anyhow!("property `{name}` contains a non-string key"))?;
		let value = Reflect::get(&object, &JsValue::from_str(&key))
			.map_err(js_value_to_anyhow)?
			.as_string()
			.ok_or_else(|| anyhow!("property `{name}.{key}` must be a string"))?;
		map.insert(key, value);
	}
	Ok(map)
}

fn required_js_string_property(target: &JsValue, name: &str) -> Result<String> {
	js_string_property(target, name)?.ok_or_else(|| anyhow!("property `{name}` must be a string"))
}

fn serverless_request_from_js(
	value: JsValue,
	cancel_token: CoreCancellationToken,
) -> Result<ServerlessRequest> {
	let method = required_js_string_property(&value, "method")?;
	let url = required_js_string_property(&value, "url")?;
	let headers = js_string_map_property(&value, "headers")?;
	let body = js_bytes_property(&value, "body")?.unwrap_or_default();
	Ok(ServerlessRequest {
		method,
		url,
		headers,
		body,
		cancel_token,
	})
}

fn serverless_response_head_to_js(
	status: u16,
	headers: HashMap<String, String>,
) -> Result<JsValue> {
	let head = object();
	set_anyhow(&head, "status", JsValue::from_f64(status as f64))?;
	let header_object = object();
	for (key, value) in headers {
		set_anyhow(&header_object, &key, JsValue::from_str(&value))?;
	}
	set_anyhow(&head, "headers", header_object.into())?;
	Ok(head.into())
}

fn serverless_stream_chunk_event(chunk: Vec<u8>) -> Result<JsValue> {
	let event = object();
	set_anyhow(&event, "kind", JsValue::from_str("chunk"))?;
	set_anyhow(&event, "chunk", bytes_to_js(&chunk))?;
	Ok(event.into())
}

fn serverless_stream_end_event(
	error: Option<rivetkit_core::serverless::ServerlessStreamError>,
) -> Result<JsValue> {
	let event = object();
	set_anyhow(&event, "kind", JsValue::from_str("end"))?;
	if let Some(error) = error {
		let error_object = object();
		set_anyhow(&error_object, "group", JsValue::from_str(&error.group))?;
		set_anyhow(&error_object, "code", JsValue::from_str(&error.code))?;
		set_anyhow(&error_object, "message", JsValue::from_str(&error.message))?;
		set_anyhow(&event, "error", error_object.into())?;
	}
	Ok(event.into())
}

async fn call_serverless_stream_callback(callback: &Function, event: JsValue) -> Result<()> {
	let value = callback
		.call2(&JsValue::UNDEFINED, &JsValue::NULL, &event)
		.map_err(js_value_to_anyhow)?;
	if value.is_instance_of::<Promise>() {
		JsFuture::from(Promise::<JsValue>::unchecked_from_js(value))
			.await
			.map_err(js_value_to_anyhow)?;
	}
	Ok(())
}

async fn start_wasm_serverless_request(
	runtime: CoreServerlessRuntime,
	req: ServerlessRequest,
	on_stream_event: Function,
) -> Result<JsValue, JsValue> {
	let (head_tx, head_rx) = oneshot::channel::<Result<JsValue, String>>();
	let (done_tx, done_rx) = oneshot::channel::<()>();
	let local = tokio::task::LocalSet::new();
	local.spawn_local(async move {
		let response = runtime.handle_request(req).await;
		match serverless_response_head_to_js(response.status, response.headers) {
			Ok(head) => {
				if head_tx.send(Ok(head)).is_err() {
					let _ = done_tx.send(());
					return;
				}
			}
			Err(error) => {
				let _ = head_tx.send(Err(format!("{error:#}")));
				let _ = done_tx.send(());
				return;
			}
		}

		let mut body = response.body;
		let mut sent_end = false;
		while let Some(chunk) = body.recv().await {
			let event = match chunk {
				Ok(chunk) => serverless_stream_chunk_event(chunk),
				Err(error) => {
					sent_end = true;
					serverless_stream_end_event(Some(error))
				}
			};
			match event {
				Ok(event) => {
					if let Err(error) =
						call_serverless_stream_callback(&on_stream_event, event).await
					{
						console_error(&format!(
							"wasm serverless stream callback failed: {error:#}"
						));
						break;
					}
				}
				Err(error) => {
					console_error(&format!(
						"wasm serverless stream event encode failed: {error:#}"
					));
					break;
				}
			}
			if sent_end {
				break;
			}
		}

		if !sent_end {
			match serverless_stream_end_event(None) {
				Ok(event) => {
					if let Err(error) =
						call_serverless_stream_callback(&on_stream_event, event).await
					{
						console_error(&format!(
							"wasm serverless stream end callback failed: {error:#}"
						));
					}
				}
				Err(error) => {
					console_error(&format!(
						"wasm serverless stream end event encode failed: {error:#}"
					));
				}
			}
		}

		let _ = done_tx.send(());
	});
	spawn_local(async move {
		local
			.run_until(async {
				let _ = done_rx.await;
			})
			.await;
	});

	match head_rx.await {
		Ok(Ok(head)) => Ok(head),
		Ok(Err(error)) => Err(js_error(&error)),
		Err(_) => Err(js_error("serverless request driver dropped response head")),
	}
}

fn list_opts_from_js(value: JsValue) -> Result<ListOpts, JsValue> {
	if value.is_null() || value.is_undefined() {
		return Ok(ListOpts::default());
	}
	let reverse = js_bool_property(&value, "reverse").map_err(anyhow_to_js_error)?;
	let limit = js_number_property(&value, "limit").map_err(anyhow_to_js_error)?;
	Ok(ListOpts {
		reverse: reverse.unwrap_or(false),
		limit: limit.map(|value| value.max(0.0).trunc() as u32),
	})
}

fn bytes_array_from_js(values: Array) -> Vec<Vec<u8>> {
	(0..values.length())
		.map(|index| js_to_bytes(values.get(index)))
		.collect()
}

fn kv_entries_from_js(entries: Array) -> Result<Vec<(Vec<u8>, Vec<u8>)>, JsValue> {
	let mut decoded = Vec::with_capacity(entries.length() as usize);
	for index in 0..entries.length() {
		let entry = entries.get(index);
		let key = js_bytes_property(&entry, "key")
			.map_err(anyhow_to_js_error)?
			.ok_or_else(|| js_error("kv entry missing key"))?;
		let value = js_bytes_property(&entry, "value")
			.map_err(anyhow_to_js_error)?
			.ok_or_else(|| js_error("kv entry missing value"))?;
		decoded.push((key, value));
	}
	Ok(decoded)
}

fn kv_entries_to_js(entries: Vec<(Vec<u8>, Vec<u8>)>) -> JsValue {
	let array = Array::new();
	for (key, value) in entries {
		let entry = object();
		set(&entry, "key", bytes_to_js(&key)).unwrap_throw();
		set(&entry, "value", bytes_to_js(&value)).unwrap_throw();
		array.push(&entry.into());
	}
	array.into()
}

fn action_callback(actions: &JsValue, name: &str) -> Option<Function> {
	function_property(actions, name)
}

/// Calls `onSleep` or `onDestroy`. When a destroy cancelled the migration, the
/// payload carries `startupDeadline` so the hook can stop with the grace period.
async fn call_cleanup_callback(
	callback: Option<Function>,
	kind: CallbackKind,
	ctx: CoreActorContext,
) -> Result<()> {
	let callback = required_callback(callback, kind)?;
	let payload = lifecycle_payload(&ctx)?;
	if ctx.migration_aborted_for_destroy() {
		set_anyhow(
			&payload,
			"startupDeadline",
			JsValue::from(WasmCancellationToken {
				inner: ctx.shutdown_deadline_token(),
			}),
		)?;
	}
	call_callback(&callback, &payload.into()).await?;
	Ok(())
}

async fn call_callback(callback: &Function, payload: &JsValue) -> Result<JsValue> {
	let value = callback
		.call2(&JsValue::UNDEFINED, &JsValue::NULL, payload)
		.map_err(js_value_to_anyhow)?;
	if value.is_instance_of::<Promise>() {
		JsFuture::from(Promise::<JsValue>::unchecked_from_js(value))
			.await
			.map_err(js_value_to_anyhow)
	} else {
		Ok(value)
	}
}

async fn call_callback_bytes(callback: &Function, payload: &JsValue) -> Result<Vec<u8>> {
	call_callback(callback, payload).await.map(js_to_bytes)
}

fn state_delta_payload_from_js(value: JsValue) -> Result<Vec<StateDelta>> {
	if value.is_null() || value.is_undefined() {
		return Ok(Vec::new());
	}

	let payload: WasmStateDeltaPayload = serde_wasm_bindgen::from_value(value)
		.map_err(|error| anyhow!("decode state delta payload: {error}"))?;
	let mut deltas = Vec::new();
	if let Some(state) = payload.state {
		deltas.push(StateDelta::ActorState(state));
	}
	for entry in payload.conn_hibernation {
		deltas.push(StateDelta::ConnHibernation {
			conn: entry.conn_id,
			bytes: entry.bytes,
		});
	}
	for conn_id in payload.conn_hibernation_removed {
		deltas.push(StateDelta::ConnHibernationRemoved(conn_id));
	}
	Ok(deltas)
}

fn bind_params_from_js(value: JsValue) -> Result<Option<Vec<BindParam>>, JsValue> {
	if value.is_null() || value.is_undefined() {
		return Ok(None);
	}

	let params: Vec<WasmBindParam> = serde_wasm_bindgen::from_value(value)?;
	params
		.into_iter()
		.map(bind_param_from_wasm)
		.collect::<Result<Vec<_>, _>>()
		.map(Some)
}

fn bind_param_from_wasm(param: WasmBindParam) -> Result<BindParam, JsValue> {
	match param.kind.as_str() {
		"null" => Ok(BindParam::Null),
		"int" => Ok(BindParam::Integer(param.int_value.unwrap_or(0.0) as i64)),
		"float" => Ok(BindParam::Float(param.float_value.unwrap_or(0.0))),
		"text" => Ok(BindParam::Text(param.text_value.unwrap_or_default())),
		"blob" => Ok(BindParam::Blob(param.blob_value.unwrap_or_default())),
		kind => Err(js_error(&format!(
			"unsupported bind parameter kind: {kind}"
		))),
	}
}

fn query_result_to_js(result: rivetkit_core::QueryResult) -> JsValue {
	let object = object();
	set(
		&object,
		"columns",
		strings_to_js_array(result.columns).into(),
	)
	.unwrap_throw();
	set(&object, "rows", rows_to_js_array(result.rows).into()).unwrap_throw();
	object.into()
}

fn execute_result_to_js(result: rivetkit_core::ExecuteResult) -> JsValue {
	let object = object();
	set(
		&object,
		"columns",
		strings_to_js_array(result.columns).into(),
	)
	.unwrap_throw();
	set(&object, "rows", rows_to_js_array(result.rows).into()).unwrap_throw();
	set(&object, "changes", JsValue::from_f64(result.changes as f64)).unwrap_throw();
	if let Some(last_insert_row_id) = result.last_insert_row_id {
		set(
			&object,
			"lastInsertRowId",
			JsValue::from_f64(last_insert_row_id as f64),
		)
		.unwrap_throw();
	}
	object.into()
}

fn strings_to_js_array(values: Vec<String>) -> Array {
	let array = Array::new();
	for value in values {
		array.push(&JsValue::from_str(&value));
	}
	array
}

fn rows_to_js_array(rows: Vec<Vec<ColumnValue>>) -> Array {
	let array = Array::new();
	for row in rows {
		let row_array = Array::new();
		for value in row {
			row_array.push(&column_value_to_js(value));
		}
		array.push(&row_array);
	}
	array
}

fn column_value_to_js(value: ColumnValue) -> JsValue {
	match value {
		ColumnValue::Null => JsValue::NULL,
		ColumnValue::Integer(value) => JsValue::from_f64(value as f64),
		ColumnValue::Float(value) => JsValue::from_f64(value),
		ColumnValue::Text(value) => JsValue::from_str(&value),
		ColumnValue::Blob(value) => bytes_to_js(&value),
	}
}

fn new_js_class(name: &str) -> Result<JsValue, JsValue> {
	let constructor = Reflect::get(&js_sys::global(), &JsValue::from_str(name))?
		.dyn_into::<Function>()
		.map_err(|_| js_error(&format!("{name} is not a constructor")))?;
	Reflect::construct(&constructor, &Array::new())
}

fn call_js_method0(target: &JsValue, name: &str) -> Result<JsValue, JsValue> {
	let method = Reflect::get(target, &JsValue::from_str(name))?
		.dyn_into::<Function>()
		.map_err(|_| js_error(&format!("{name} is not a function")))?;
	method.call0(target)
}

fn js_value_to_anyhow(value: JsValue) -> anyhow::Error {
	if let Some(error) = value.dyn_ref::<js_sys::Error>() {
		let message = error
			.message()
			.as_string()
			.unwrap_or_else(|| "JavaScript error".to_owned());
		return parse_bridge_rivet_error(&message).unwrap_or_else(|| anyhow!(message));
	}
	if let Some(message) = value.as_string() {
		return parse_bridge_rivet_error(&message).unwrap_or_else(|| anyhow!(message));
	}
	anyhow!("JavaScript callback failed")
}

fn parse_bridge_rivet_error(reason: &str) -> Option<anyhow::Error> {
	let prefix_index = reason.find(BRIDGE_RIVET_ERROR_PREFIX)?;
	let payload = &reason[prefix_index + BRIDGE_RIVET_ERROR_PREFIX.len()..];
	let payload: BridgeRivetErrorPayload = match serde_json::from_str(payload) {
		Ok(payload) => payload,
		Err(parse_err) => {
			console_error(&format!("malformed BridgeRivetErrorPayload: {parse_err}"));
			return None;
		}
	};
	let meta = payload
		.metadata
		.as_ref()
		.and_then(|metadata| serde_json::value::to_raw_value(metadata).ok());
	let message = payload.message;
	let error = anyhow::Error::new(RivetTransportError {
		kind: RivetErrorKind::Dynamic {
			group: payload.group,
			code: payload.code,
			default_message: message.clone(),
		},
		meta,
		message: Some(message.clone()),
		actor: payload.actor,
	});
	Some(error.context(BridgeRivetErrorContext {
		message: Some(message),
		public_: payload.public_,
		status_code: payload.status_code,
	}))
}

fn console_error(message: &str) {
	let global = js_sys::global();
	let Ok(console) = Reflect::get(&global, &JsValue::from_str("console")) else {
		return;
	};
	let Ok(error_fn) = Reflect::get(&console, &JsValue::from_str("error")) else {
		return;
	};
	let Ok(error_fn) = error_fn.dyn_into::<Function>() else {
		return;
	};
	let _ = error_fn.call1(&console, &JsValue::from_str(message));
}

fn js_error(message: &str) -> JsValue {
	js_sys::Error::new(message).into()
}

fn anyhow_to_js_error(error: anyhow::Error) -> JsValue {
	let payload = anyhow_to_bridge_rivet_error_payload(error);
	js_sys::Error::new(&format!("{BRIDGE_RIVET_ERROR_PREFIX}{payload}")).into()
}

fn anyhow_to_bridge_rivet_error_payload(error: anyhow::Error) -> serde_json::Value {
	// The bridge attaches this context with `.context(...)`, which anyhow stores as a private
	// wrapper type, so it is found through `Error::downcast_ref` and never through `chain()`.
	let bridge_context = error.downcast_ref::<BridgeRivetErrorContext>();
	let error = RivetTransportError::extract(&error);
	let promoted_status_code = public_error_status_code(error.group(), error.code());
	let should_promote = promoted_status_code.is_some_and(|_| match bridge_context {
		Some(context) => {
			context.public_ != Some(true)
				|| context.status_code.is_none()
				|| context.status_code == Some(500)
		}
		None => true,
	});
	let status_code = if should_promote {
		promoted_status_code
	} else {
		bridge_context.and_then(|context| context.status_code)
	};
	let public_ = if should_promote {
		Some(true)
	} else {
		bridge_context.and_then(|context| context.public_)
	};
	serde_json::json!({
		"group": error.group(),
		"code": error.code(),
		"message": error.message(),
		"metadata": error.metadata(),
		"public": public_,
		"statusCode": status_code,
		"actor": error.actor(),
	})
}
