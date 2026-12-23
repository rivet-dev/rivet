//! Registry entry points over core's `HostRegistry`, plus the actor factory
//! that binds a callback mask to the completion queue.

#[allow(
	clippy::disallowed_types,
	reason = "core's ServerlessRequest takes its headers as a HashMap"
)]
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use rivet_error::{RivetError, RivetErrorKind};
use rivetkit_core::serverless::{ServerlessRequest, ServerlessStreamError};
use rivetkit_core::serverless_http::ListenerConfig;
use rivetkit_core::{
	ActionDefinition, ActorConfig, ActorConfigInput, ActorFactory, ActorTracingConfig,
	CoreRegistry, EngineSpawnMode, HostRegistry, RuntimeMode, ServeConfig, boxed_runtime_future,
	run_callback_actor,
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::callbacks::FfiCallbacks;
use crate::cq::{CompletionQueue, Lane};
use crate::handles::HandleKind;
use crate::payloads::{
	Completion, HttpResp, OpResult, http_resp_from_route, rk_actor_end_reason, rk_registry_event,
};
use crate::runtime::{enter, rk_runtime};
use crate::types::{FfiError, rk_buffer, rk_bytes, rk_error, rk_header, rk_status, rk_str};
use crate::websocket::DEFAULT_WS_INBOX_CAPACITY;

pub(crate) struct FfiRegistry {
	pub(crate) host: HostRegistry,
	pub(crate) cq: Arc<CompletionQueue>,
}

pub(crate) struct FfiActorFactory {
	factory: Arc<ActorFactory>,
}

#[repr(C)]
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum rk_engine_spawn {
	RK_ENGINE_SPAWN_AUTO = 0,
	RK_ENGINE_SPAWN_NEVER = 1,
	RK_ENGINE_SPAWN_ALWAYS = 2,
}

#[repr(C)]
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum rk_runtime_mode {
	RK_RUNTIME_MODE_ENVOY = 0,
	RK_RUNTIME_MODE_SERVERLESS = 1,
}

/// A tri-state for settings whose default depends on the run mode.
#[repr(C)]
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum rk_tristate {
	RK_TRISTATE_DEFAULT = 0,
	RK_TRISTATE_OFF = 1,
	RK_TRISTATE_ON = 2,
}

/// Connection settings for a registry. Pass a null pointer to the serve
/// functions to resolve everything from the environment (`RIVET_ENDPOINT`
/// and friends), exactly as the Rust crate's `Registry::start` does.
#[repr(C)]
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug)]
pub struct rk_serve_config {
	pub version: u32,
	pub endpoint: rk_str,
	pub has_token: bool,
	pub token: rk_str,
	pub namespace: rk_str,
	pub pool_name: rk_str,
	pub has_engine_binary_path: bool,
	pub engine_binary_path: rk_str,
	pub start_services: bool,
	pub has_services_binary_path: bool,
	pub services_binary_path: rk_str,
	pub has_engine_host: bool,
	pub engine_host: rk_str,
	pub has_engine_port: bool,
	pub engine_port: u16,
	pub engine_spawn: rk_engine_spawn,
	pub engine_auto_download: bool,
	pub handle_inspector_http_in_runtime: rk_tristate,
	pub has_serverless_base_path: bool,
	pub serverless_base_path: rk_str,
	pub serverless_package_version: rk_str,
	pub has_serverless_client_endpoint: bool,
	pub serverless_client_endpoint: rk_str,
	pub has_serverless_client_namespace: bool,
	pub serverless_client_namespace: rk_str,
	pub has_serverless_client_token: bool,
	pub serverless_client_token: rk_str,
	pub serverless_validate_endpoint: bool,
	pub serverless_max_start_payload_bytes: usize,
	pub serverless_cache_envoy: bool,
}

unsafe fn opt_str(present: bool, value: rk_str) -> Result<Option<String>, FfiError> {
	if present {
		// SAFETY: forwarded from an entry point whose caller promises readable views.
		Ok(Some(unsafe { value.to_string()? }))
	} else {
		Ok(None)
	}
}

/// Converts the host's config, or reads the environment when it is null.
/// `serverless` selects the inspector default for the mode.
unsafe fn serve_config(
	config: *const rk_serve_config,
	serverless: bool,
) -> Result<ServeConfig, FfiError> {
	// SAFETY: a null pointer means "from env"; otherwise the caller promises a
	// readable struct for the duration of the call.
	let Some(config) = (unsafe { config.as_ref() }) else {
		let mut from_env = ServeConfig::from_env()?;
		if serverless {
			from_env.handle_inspector_http_in_runtime = true;
		}
		return Ok(from_env);
	};
	// SAFETY: views are readable for the call.
	unsafe {
		Ok(ServeConfig {
			version: config.version,
			endpoint: config.endpoint.to_string()?,
			token: opt_str(config.has_token, config.token)?,
			namespace: config.namespace.to_string()?,
			pool_name: config.pool_name.to_string()?,
			engine_binary_path: opt_str(config.has_engine_binary_path, config.engine_binary_path)?
				.map(PathBuf::from),
			start_services: config.start_services,
			services_binary_path: opt_str(
				config.has_services_binary_path,
				config.services_binary_path,
			)?
			.map(PathBuf::from),
			engine_host: opt_str(config.has_engine_host, config.engine_host)?,
			engine_port: config.has_engine_port.then_some(config.engine_port),
			engine_spawn: match config.engine_spawn {
				rk_engine_spawn::RK_ENGINE_SPAWN_AUTO => EngineSpawnMode::Auto,
				rk_engine_spawn::RK_ENGINE_SPAWN_NEVER => EngineSpawnMode::Never,
				rk_engine_spawn::RK_ENGINE_SPAWN_ALWAYS => EngineSpawnMode::Always,
			},
			engine_auto_download: config.engine_auto_download,
			handle_inspector_http_in_runtime: match config.handle_inspector_http_in_runtime {
				rk_tristate::RK_TRISTATE_DEFAULT => serverless,
				rk_tristate::RK_TRISTATE_OFF => false,
				rk_tristate::RK_TRISTATE_ON => true,
			},
			serverless_base_path: opt_str(
				config.has_serverless_base_path,
				config.serverless_base_path,
			)?,
			serverless_package_version: config.serverless_package_version.to_string()?,
			serverless_client_endpoint: opt_str(
				config.has_serverless_client_endpoint,
				config.serverless_client_endpoint,
			)?,
			serverless_client_namespace: opt_str(
				config.has_serverless_client_namespace,
				config.serverless_client_namespace,
			)?,
			serverless_client_token: opt_str(
				config.has_serverless_client_token,
				config.serverless_client_token,
			)?,
			serverless_validate_endpoint: config.serverless_validate_endpoint,
			serverless_max_start_payload_bytes: config.serverless_max_start_payload_bytes,
			serverless_cache_envoy: config.serverless_cache_envoy,
		})
	}
}

/// Per-actor-type configuration. Timeouts and limits of `-1` take core's
/// defaults; `tracing_sampler` below zero defers to the process sampler.
#[repr(C)]
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug)]
pub struct rk_actor_config {
	pub has_name: bool,
	pub name: rk_str,
	pub has_icon: bool,
	pub icon: rk_str,
	pub has_database: bool,
	pub remote_sqlite: bool,
	pub has_state: bool,
	pub can_hibernate_websocket: bool,
	pub state_save_interval_ms: i64,
	pub create_state_timeout_ms: i64,
	pub on_create_timeout_ms: i64,
	pub create_vars_timeout_ms: i64,
	pub create_conn_state_timeout_ms: i64,
	pub on_before_connect_timeout_ms: i64,
	pub on_connect_timeout_ms: i64,
	pub on_migrate_timeout_ms: i64,
	pub on_wake_timeout_ms: i64,
	pub on_before_actor_start_timeout_ms: i64,
	pub action_timeout_ms: i64,
	pub on_request_timeout_ms: i64,
	pub sleep_timeout_ms: i64,
	pub no_sleep: bool,
	pub sleep_grace_period_ms: i64,
	pub connection_liveness_timeout_ms: i64,
	pub connection_liveness_interval_ms: i64,
	pub max_queue_size: i64,
	pub max_schedules: i64,
	pub max_queue_message_size: i64,
	pub max_incoming_message_size: i64,
	pub max_outgoing_message_size: i64,
	/// Frames a websocket buffers before `rk_ws_recv` drains them; zero takes
	/// the default of 1024.
	pub websocket_inbox_capacity: i64,
	/// Declared action names, so the registry can validate and route them.
	pub actions: *const rk_str,
	pub action_count: usize,
	pub tracing_sampler: f64,
}

fn ms_opt(value: i64) -> Option<u32> {
	u32::try_from(value).ok()
}

unsafe fn actor_config(config: *const rk_actor_config) -> Result<ActorConfig, FfiError> {
	// SAFETY: the caller promises a readable struct for the duration of the call.
	let Some(config) = (unsafe { config.as_ref() }) else {
		return Ok(ActorConfig::default());
	};
	let mut actions = Vec::with_capacity(config.action_count);
	if config.action_count > 0 {
		if config.actions.is_null() {
			return Err(FfiError::invalid_arg("actions is null"));
		}
		// SAFETY: the caller promises `action_count` readable entries.
		for name in unsafe { std::slice::from_raw_parts(config.actions, config.action_count) } {
			// SAFETY: views are readable for the call.
			actions.push(ActionDefinition {
				name: unsafe { name.to_string()? },
			});
		}
	}
	// SAFETY: views are readable for the call.
	let input = unsafe {
		ActorConfigInput {
			name: opt_str(config.has_name, config.name)?,
			icon: opt_str(config.has_icon, config.icon)?,
			has_database: Some(config.has_database),
			remote_sqlite: Some(config.remote_sqlite),
			sqlite_profiling: None,
			tracing: (config.tracing_sampler >= 0.0).then(|| ActorTracingConfig {
				sampler: Some(config.tracing_sampler),
				actions: Default::default(),
			}),
			has_state: Some(config.has_state),
			can_hibernate_websocket: Some(config.can_hibernate_websocket),
			state_save_interval_ms: ms_opt(config.state_save_interval_ms),
			create_state_timeout_ms: ms_opt(config.create_state_timeout_ms),
			on_create_timeout_ms: ms_opt(config.on_create_timeout_ms),
			create_vars_timeout_ms: ms_opt(config.create_vars_timeout_ms),
			create_conn_state_timeout_ms: ms_opt(config.create_conn_state_timeout_ms),
			on_before_connect_timeout_ms: ms_opt(config.on_before_connect_timeout_ms),
			on_connect_timeout_ms: ms_opt(config.on_connect_timeout_ms),
			on_migrate_timeout_ms: ms_opt(config.on_migrate_timeout_ms),
			on_wake_timeout_ms: ms_opt(config.on_wake_timeout_ms),
			on_before_actor_start_timeout_ms: ms_opt(config.on_before_actor_start_timeout_ms),
			action_timeout_ms: ms_opt(config.action_timeout_ms),
			on_request_timeout_ms: ms_opt(config.on_request_timeout_ms),
			sleep_timeout_ms: ms_opt(config.sleep_timeout_ms),
			no_sleep: Some(config.no_sleep),
			sleep_grace_period_ms: ms_opt(config.sleep_grace_period_ms),
			connection_liveness_timeout_ms: ms_opt(config.connection_liveness_timeout_ms),
			connection_liveness_interval_ms: ms_opt(config.connection_liveness_interval_ms),
			max_queue_size: ms_opt(config.max_queue_size),
			max_schedules: ms_opt(config.max_schedules),
			max_queue_message_size: ms_opt(config.max_queue_message_size),
			max_incoming_message_size: ms_opt(config.max_incoming_message_size),
			max_outgoing_message_size: ms_opt(config.max_outgoing_message_size),
			actions: Some(actions),
			inspector_tabs: None,
		}
	};
	let config = ActorConfig::from_input(input);
	config.validate()?;
	Ok(config)
}

/// Creates an actor factory whose actors deliver the callbacks selected by
/// `callback_mask` to `cq`. `streams_request_body` declares that the host
/// reads request bodies incrementally; leave it false until the body reader
/// is used.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_actor_factory_new(
	runtime: *mut rk_runtime,
	cq: u64,
	config: *const rk_actor_config,
	callback_mask: u64,
	out: *mut u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		if out.is_null() {
			return Err(FfiError::invalid_arg("out is null"));
		}
		let cq = runtime
			.slab
			.get::<CompletionQueue>(cq, HandleKind::CompletionQueue)?;
		// SAFETY: forwarded from the caller.
		let ws_inbox_capacity = unsafe { config.as_ref() }
			.and_then(|config| usize::try_from(config.websocket_inbox_capacity).ok())
			.filter(|capacity| *capacity > 0)
			.unwrap_or(DEFAULT_WS_INBOX_CAPACITY);
		// SAFETY: forwarded from the caller.
		let config = unsafe { actor_config(config)? };
		let callbacks: Arc<FfiCallbacks> = Arc::new(FfiCallbacks {
			cq,
			slab: Arc::clone(&runtime.slab),
			mask: callback_mask,
			streams_request_body: false,
			ws_inbox_capacity,
		});
		let entry_callbacks = Arc::clone(&callbacks);
		let entry_config = config.clone();
		let factory = ActorFactory::new_with_manual_startup_ready(config, move |start| {
			let callbacks = Arc::clone(&entry_callbacks);
			let config = entry_config.clone();
			let ctx = start.ctx.clone();
			boxed_runtime_future(async move {
				let dyn_callbacks: Arc<dyn rivetkit_core::RuntimeCallbacks> =
					Arc::clone(&callbacks) as _;
				let outcome =
					std::panic::AssertUnwindSafe(run_callback_actor(dyn_callbacks, config, start));
				let outcome = futures_catch_unwind(outcome).await;
				let reason = match &outcome {
					Ok(Ok(())) if ctx.is_destroy_requested() => {
						rk_actor_end_reason::RK_ACTOR_END_DESTROY
					}
					Ok(Ok(())) => rk_actor_end_reason::RK_ACTOR_END_SLEEP,
					Ok(Err(_)) => rk_actor_end_reason::RK_ACTOR_END_ERROR,
					Err(_) => rk_actor_end_reason::RK_ACTOR_END_PANIC,
				};
				callbacks.actor_ended(&ctx, reason);
				match outcome {
					Ok(result) => result,
					Err(_) => Err(anyhow::anyhow!("actor callback loop panicked")),
				}
			})
		});
		let handle = runtime.slab.insert(
			HandleKind::ActorFactory,
			Arc::new(FfiActorFactory {
				factory: Arc::new(factory),
			}),
		);
		// SAFETY: `out` is a writable slot supplied by the caller.
		unsafe { *out = handle };
		Ok(())
	})
}

async fn futures_catch_unwind<F>(
	future: std::panic::AssertUnwindSafe<F>,
) -> Result<F::Output, Box<dyn std::any::Any + Send>>
where
	F: std::future::Future,
{
	use futures::FutureExt;
	future.catch_unwind().await
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_actor_factory_release(
	runtime: *mut rk_runtime,
	factory: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		runtime
			.slab
			.remove::<FfiActorFactory>(factory, HandleKind::ActorFactory)?;
		Ok(())
	})
}

/// Creates a registry whose lifecycle completions go to `cq`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_registry_new(
	runtime: *mut rk_runtime,
	cq: u64,
	out: *mut u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		if out.is_null() {
			return Err(FfiError::invalid_arg("out is null"));
		}
		let cq = runtime
			.slab
			.get::<CompletionQueue>(cq, HandleKind::CompletionQueue)?;
		let handle = runtime.slab.insert(
			HandleKind::Registry,
			Arc::new(FfiRegistry {
				host: HostRegistry::new(CoreRegistry::new()),
				cq,
			}),
		);
		// SAFETY: `out` is a writable slot supplied by the caller.
		unsafe { *out = handle };
		Ok(())
	})
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_registry_register(
	runtime: *mut rk_runtime,
	registry: u64,
	name: rk_str,
	factory: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let registry = runtime
			.slab
			.get::<FfiRegistry>(registry, HandleKind::Registry)?;
		let factory = runtime
			.slab
			.get::<FfiActorFactory>(factory, HandleKind::ActorFactory)?;
		// SAFETY: the caller promises the view is readable for the call.
		let name = unsafe { name.to_string()? };
		registry
			.host
			.register(&name, Arc::clone(&factory.factory))?;
		Ok(())
	})
}

fn spawn_registry_op<F>(
	runtime: &rk_runtime,
	registry: &FfiRegistry,
	user_data: u64,
	event: rk_registry_event,
	future: F,
) where
	F: std::future::Future<
			Output = Result<(Option<i64>, Option<crate::payloads::HttpResp>), anyhow::Error>,
		> + Send
		+ 'static,
{
	let cq = Arc::clone(&registry.cq);
	runtime.handle().spawn(async move {
		let result = future.await;
		let _ = cq.push(
			Lane::Lifecycle,
			Completion::registry(user_data, event, result),
		);
	});
}

/// Where the serverless HTTP listener binds.
#[repr(C)]
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug)]
pub struct rk_listener_config {
	/// Host to bind; `0.0.0.0` when `has_host` is false.
	pub has_host: bool,
	pub host: rk_str,
	pub port: u16,
	/// Optional static file root served below the framework routes.
	pub has_public_dir: bool,
	pub public_dir: rk_str,
}

/// The body of a serverless response, read chunk by chunk with
/// `rk_body_read`.
pub(crate) struct FfiResponseBody {
	rx: tokio::sync::Mutex<mpsc::UnboundedReceiver<Result<Vec<u8>, ServerlessStreamError>>>,
	cq: Arc<CompletionQueue>,
}

/// Turns a stream error into an error the completion carries with its
/// group and code intact.
fn stream_error(error: ServerlessStreamError) -> anyhow::Error {
	anyhow::Error::new(RivetError {
		kind: RivetErrorKind::Dynamic {
			group: error.group,
			code: error.code,
			default_message: error.message.clone(),
		},
		meta: None,
		message: Some(error.message),
		actor: None,
	})
}

/// Serverless mode: runs core's HTTP listener, which starts and caches an
/// envoy on the first `/start` request, until the registry shuts down.
/// Completes with `RK_REGISTRY_LISTENER_ENDED`. `config` may be null to
/// resolve from the environment.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_registry_serve_listener(
	runtime: *mut rk_runtime,
	registry: u64,
	listener: *const rk_listener_config,
	config: *const rk_serve_config,
	user_data: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let registry = runtime
			.slab
			.get::<FfiRegistry>(registry, HandleKind::Registry)?;
		// SAFETY: the caller promises a readable struct with readable views.
		let listener = unsafe { listener.as_ref() }
			.ok_or_else(|| FfiError::invalid_arg("listener is null"))?;
		// SAFETY: views are readable for the call.
		let listener = unsafe {
			ListenerConfig {
				host: opt_str(listener.has_host, listener.host)?,
				port: listener.port,
				public_dir: opt_str(listener.has_public_dir, listener.public_dir)?
					.map(PathBuf::from),
				application: None,
			}
		};
		// SAFETY: forwarded from the caller.
		let config = unsafe { serve_config(config, true)? };
		let host = registry.host.clone();
		spawn_registry_op(
			runtime,
			&registry,
			user_data,
			rk_registry_event::RK_REGISTRY_LISTENER_ENDED,
			async move {
				host.serve_listener(listener, config)
					.await
					.map(|()| (None, None))
			},
		);
		Ok(())
	})
}

/// Serverless mode for hosts that run their own HTTP server: handles one
/// request, building the serverless runtime on first use. Completes with
/// `RK_OP_SERVERLESS_RESPONSE`: the head plus an owned `rk_body` handle whose
/// chunks arrive through `rk_body_read`. `url` is absolute. `cancel` is an
/// optional cancel token handle (zero for none) that aborts the request.
/// `config` may be null to resolve from the environment.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_registry_serverless_request(
	runtime: *mut rk_runtime,
	registry: u64,
	config: *const rk_serve_config,
	method: rk_str,
	url: rk_str,
	headers: *const rk_header,
	header_count: usize,
	body: rk_bytes,
	cancel: u64,
	user_data: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let registry = runtime
			.slab
			.get::<FfiRegistry>(registry, HandleKind::Registry)?;
		// SAFETY: forwarded from the caller.
		let config = unsafe { serve_config(config, true)? };
		// SAFETY: the caller promises the views are readable for the call.
		let request = unsafe {
			ServerlessRequest {
				method: method.to_string()?,
				url: url.to_string()?,
				headers: request_headers(headers, header_count)?,
				body: body.to_vec(),
				cancel_token: if cancel == 0 {
					CancellationToken::new()
				} else {
					crate::cancel::get_token(runtime, cancel)?.token.clone()
				},
			}
		};
		let host = registry.host.clone();
		let slab = Arc::clone(&runtime.slab);
		let cq = Arc::clone(&registry.cq);
		submit(runtime, Arc::clone(&registry.cq), user_data, async move {
			let response = host.handle_serverless_request(config, request).await?;
			let head = HttpResp {
				status: response.status,
				headers: response.headers.into_iter().collect(),
				body: Vec::new(),
			};
			let body = slab.insert(
				HandleKind::ResponseBody,
				Arc::new(FfiResponseBody {
					rx: tokio::sync::Mutex::new(response.body),
					cq,
				}),
			);
			Ok(OpResult::ServerlessResponse(head, body))
		});
		Ok(())
	})
}

/// Copies request headers with lowercased names, the form core routes on.
#[allow(
	clippy::disallowed_types,
	reason = "core's ServerlessRequest takes its headers as a HashMap"
)]
unsafe fn request_headers(
	headers: *const rk_header,
	count: usize,
) -> Result<HashMap<String, String>, FfiError> {
	if count == 0 {
		return Ok(HashMap::new());
	}
	if headers.is_null() {
		return Err(FfiError::invalid_arg("headers is null"));
	}
	// SAFETY: the caller promises `count` readable headers.
	let views = unsafe { std::slice::from_raw_parts(headers, count) };
	let mut out = HashMap::with_capacity(count);
	for header in views {
		// SAFETY: each view is readable for the call.
		let name = unsafe { header.name.to_string()? }.to_ascii_lowercase();
		let value = unsafe { header.value.to_string()? };
		out.insert(name, value);
	}
	Ok(out)
}

/// Reads the next body chunk; completes with `RK_OP_OPTIONAL_BYTES`, with
/// no bytes once the body ended. A stream error arrives as the completion's
/// error. Only one read may be in flight per body.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_body_read(
	runtime: *mut rk_runtime,
	body: u64,
	user_data: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let body = runtime
			.slab
			.get::<FfiResponseBody>(body, HandleKind::ResponseBody)?;
		let cq = Arc::clone(&body.cq);
		submit(runtime, cq, user_data, async move {
			let mut rx = body.rx.lock().await;
			match rx.recv().await {
				Some(Ok(chunk)) => Ok(OpResult::OptionalBytes(Some(chunk))),
				Some(Err(error)) => Err(stream_error(error)),
				None => Ok(OpResult::OptionalBytes(None)),
			}
		});
		Ok(())
	})
}

/// Releases a response body. Unread chunks are dropped.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_body_release(
	runtime: *mut rk_runtime,
	body: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		runtime
			.slab
			.remove::<FfiResponseBody>(body, HandleKind::ResponseBody)?;
		Ok(())
	})
}

/// Starts serving with one outbound envoy. Completes with
/// `RK_REGISTRY_SERVE_ENDED` when serving stops. `config` may be null to
/// resolve from the environment.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_registry_serve(
	runtime: *mut rk_runtime,
	registry: u64,
	config: *const rk_serve_config,
	user_data: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let registry = runtime
			.slab
			.get::<FfiRegistry>(registry, HandleKind::Registry)?;
		// SAFETY: forwarded from the caller.
		let config = unsafe { serve_config(config, false)? };
		let host = registry.host.clone();
		spawn_registry_op(
			runtime,
			&registry,
			user_data,
			rk_registry_event::RK_REGISTRY_SERVE_ENDED,
			async move { host.serve(config).await.map(|()| (None, None)) },
		);
		Ok(())
	})
}

/// Completes with `RK_REGISTRY_READY` once the envoy finished registering
/// with the engine, or with an error if the registry shut down first.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_registry_wait_ready(
	runtime: *mut rk_runtime,
	registry: u64,
	user_data: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let registry = runtime
			.slab
			.get::<FfiRegistry>(registry, HandleKind::Registry)?;
		let host = registry.host.clone();
		spawn_registry_op(
			runtime,
			&registry,
			user_data,
			rk_registry_event::RK_REGISTRY_READY,
			async move { host.wait_ready().await.map(|()| (None, None)) },
		);
		Ok(())
	})
}

/// Trips the shutdown token, drains a serverless runtime if one is live, and
/// completes with `RK_REGISTRY_SHUTDOWN_DONE`. Idempotent.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_registry_shutdown(
	runtime: *mut rk_runtime,
	registry: u64,
	user_data: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let registry = runtime
			.slab
			.get::<FfiRegistry>(registry, HandleKind::Registry)?;
		let host = registry.host.clone();
		spawn_registry_op(
			runtime,
			&registry,
			user_data,
			rk_registry_event::RK_REGISTRY_SHUTDOWN_DONE,
			async move {
				host.shutdown().await;
				Ok((None, None))
			},
		);
		Ok(())
	})
}

/// Completes with `RK_REGISTRY_HEALTH` carrying the `/health` response.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_registry_health(
	runtime: *mut rk_runtime,
	registry: u64,
	user_data: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let registry = runtime
			.slab
			.get::<FfiRegistry>(registry, HandleKind::Registry)?;
		let host = registry.host.clone();
		spawn_registry_op(
			runtime,
			&registry,
			user_data,
			rk_registry_event::RK_REGISTRY_HEALTH,
			async move {
				let response = host.health().await;
				Ok((None, Some(http_resp_from_route(response))))
			},
		);
		Ok(())
	})
}

/// Completes with `RK_REGISTRY_SHUTDOWN_BUDGET`: the engine's drain period plus
/// its actor stop threshold in milliseconds. `has_int` is false until an envoy
/// has exchanged protocol metadata.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_registry_shutdown_budget_ms(
	runtime: *mut rk_runtime,
	registry: u64,
	user_data: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let registry = runtime
			.slab
			.get::<FfiRegistry>(registry, HandleKind::Registry)?;
		let host = registry.host.clone();
		spawn_registry_op(
			runtime,
			&registry,
			user_data,
			rk_registry_event::RK_REGISTRY_SHUTDOWN_BUDGET,
			async move { Ok((host.shutdown_budget_ms().await, None)) },
		);
		Ok(())
	})
}

/// The cached `/metadata` JSON. Fails with `registry.metadata_unavailable`
/// before serving or the first serverless build.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_registry_metadata(
	runtime: *mut rk_runtime,
	registry: u64,
	out_status: *mut u16,
	out_body: *mut *mut rk_buffer,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		if out_status.is_null() || out_body.is_null() {
			return Err(FfiError::invalid_arg(
				"out_status and out_body are required",
			));
		}
		let registry = runtime
			.slab
			.get::<FfiRegistry>(registry, HandleKind::Registry)?;
		let response = registry.host.metadata()?;
		// SAFETY: writable slots supplied by the caller.
		unsafe {
			*out_status = response.status;
			*out_body = rk_buffer::new(response.body);
		}
		Ok(())
	})
}

/// Renders the process-wide Prometheus metrics (text exposition format).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_registry_metrics(
	runtime: *mut rk_runtime,
	registry: u64,
	out_body: *mut *mut rk_buffer,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		if out_body.is_null() {
			return Err(FfiError::invalid_arg("out_body is required"));
		}
		let registry = runtime
			.slab
			.get::<FfiRegistry>(registry, HandleKind::Registry)?;
		let response = registry.host.metrics()?;
		// SAFETY: writable slot supplied by the caller.
		unsafe { *out_body = rk_buffer::new(response.body) };
		Ok(())
	})
}

/// Number of actors hosted by the serving envoy, or zero while not serving.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_registry_active_actor_count(
	runtime: *mut rk_runtime,
	registry: u64,
	out: *mut usize,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		if out.is_null() {
			return Err(FfiError::invalid_arg("out is null"));
		}
		let registry = runtime
			.slab
			.get::<FfiRegistry>(registry, HandleKind::Registry)?;
		// SAFETY: writable slot supplied by the caller.
		unsafe { *out = registry.host.active_actor_count() };
		Ok(())
	})
}

/// Releases the registry handle. Shut it down first; a live registry is a
/// producer that keeps its queue alive.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_registry_release(
	runtime: *mut rk_runtime,
	registry: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		runtime
			.slab
			.remove::<FfiRegistry>(registry, HandleKind::Registry)?;
		Ok(())
	})
}

/// The run mode `RIVETKIT_RUNTIME_MODE` selects, so a host can pick between
/// `rk_registry_serve` and its serverless listener the way the Rust crate's
/// `Registry::start` does.
#[unsafe(no_mangle)]
pub extern "C" fn rk_runtime_mode_from_env() -> rk_runtime_mode {
	match RuntimeMode::from_env() {
		RuntimeMode::Envoy => rk_runtime_mode::RK_RUNTIME_MODE_ENVOY,
		RuntimeMode::Serverless => rk_runtime_mode::RK_RUNTIME_MODE_SERVERLESS,
	}
}

/// Submits a job whose result completes on the queue as `RK_EV_OP_COMPLETE`.
/// Operation completions use the lifecycle lane because a host that
/// submitted work must always hear back.
pub(crate) fn submit<F>(runtime: &rk_runtime, cq: Arc<CompletionQueue>, user_data: u64, future: F)
where
	F: std::future::Future<Output = Result<OpResult, anyhow::Error>> + Send + 'static,
{
	runtime.handle().spawn(async move {
		let result = future.await;
		let _ = cq.push(Lane::Lifecycle, Completion::op(user_data, result));
	});
}
