use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use napi::bindgen_prelude::{Env, Promise};
use napi::threadsafe_function::{
	ErrorStrategy, ThreadSafeCallContext, ThreadsafeFunction, ThreadsafeFunctionCallMode,
};
use napi::{JsFunction, JsObject};
use napi_derive::napi;
use parking_lot::Mutex as ParkingMutex;
use rivetkit_core::{
	CoreRegistry as NativeCoreRegistry, CoreServerlessRuntime, EngineSpawnMode,
	HTTP_BODY_STREAM_CHANNEL_CAPACITY, ServeConfig, ServerlessRequest,
	registry::{
		CoreEnvoyHandle, ServingEnvoy,
		worker_pool::{ActorWorkerPoolConfig, WORKER_HEARTBEAT_INTERVAL},
	},
	serverless::ServerlessStreamError,
	serverless_http::{
		self, ApplicationFetch, ApplicationRequest, ApplicationResponse, ApplicationResponseBody,
		ListenerConfig,
	},
};
use tokio::sync::{Mutex as TokioMutex, Notify, mpsc, oneshot};
use tokio_util::sync::CancellationToken as CoreCancellationToken;

use crate::actor_factory::{JsActorConfig, NapiActorFactory, actor_config_from_js};
use crate::async_promise::spawn_promise;
use crate::buffer::Buffer;
use crate::cancellation_token::CancellationToken;
use crate::http::HttpResponseBodyStream;
use crate::js_callback::OwnedTsfn;
use crate::worker_pool::{ListedWorkerPool, create_callbacks, lookup_pool, parse_worker_id};
use crate::{NapiInvalidState, napi_anyhow_error};

#[napi(object)]
pub struct JsServeConfig {
	pub version: u32,
	pub endpoint: String,
	pub token: Option<String>,
	pub namespace: String,
	pub pool_name: String,
	pub engine_binary_path: Option<String>,
	pub start_services: Option<bool>,
	pub services_binary_path: Option<String>,
	pub engine_spawn: Option<bool>,
	pub engine_host: Option<String>,
	pub engine_port: Option<u16>,
	pub handle_inspector_http_in_runtime: Option<bool>,
	pub serverless_base_path: Option<String>,
	pub serverless_package_version: String,
	pub serverless_client_endpoint: Option<String>,
	pub serverless_client_namespace: Option<String>,
	pub serverless_client_token: Option<String>,
	pub serverless_validate_endpoint: bool,
	pub serverless_max_start_payload_bytes: u32,
}

#[napi(object)]
pub struct JsListenerConfig {
	/// Host to bind. Defaults to `0.0.0.0` when not provided.
	pub host: Option<String>,
	pub port: u32,
	/// Optional static file root mounted as a fallback below the framework
	/// routes.
	pub public_dir: Option<String>,
}

#[napi(object)]
pub struct JsServerlessRequest {
	pub method: String,
	pub url: String,
	pub headers: HashMap<String, String>,
	pub body: Buffer,
}

#[napi(object)]
pub struct JsServerlessResponseHead {
	pub status: u16,
	pub headers: HashMap<String, String>,
}

#[napi(object)]
pub struct JsApplicationResponse {
	pub status: u16,
	pub headers: HashMap<String, String>,
	pub body: Option<Buffer>,
	pub stream: Option<bool>,
}

#[napi(object)]
#[derive(Clone)]
pub struct JsRegistryRouteResponse {
	pub status: u16,
	pub headers: HashMap<String, String>,
	pub body: Buffer,
}

#[napi(object)]
#[derive(Clone)]
pub struct JsServerlessStreamError {
	pub group: String,
	pub code: String,
	pub message: String,
}

#[derive(Clone)]
enum ServerlessStreamEvent {
	Chunk {
		chunk: Vec<u8>,
	},
	End {
		error: Option<JsServerlessStreamError>,
	},
}

/// Registry lifecycle state machine.
///
/// Mode A (`serve`) and Mode B (`handle_serverless_request` -> `Serverless(...)`)
/// are mutually exclusive per instance: both transition out of `Registering`.
/// A worker thread's registry instead hands its factories to the main thread's
/// worker pool with `attach_worker` and goes straight to `ShutDown`.
/// `BuildingServerless` is a sentinel held across the `into_serverless_runtime`
/// `.await` so a concurrent `shutdown()` can observe an in-flight build and
/// either wait for it to settle into `Serverless(_)` (then tear it down) or
/// transition directly to `ShutDown` while the build-side checks terminal
/// state before installing.
enum RegistryState {
	Registering(NativeCoreRegistry),
	BuildingServerless,
	Serving,
	Serverless(CoreServerlessRuntime),
	ShuttingDown,
	ShutDown,
}

#[napi]
#[derive(Clone)]
pub struct CoreRegistry {
	state: Arc<TokioMutex<RegistryState>>,
	serving_envoy: Arc<ParkingMutex<Option<CoreEnvoyHandle>>>,
	serving_envoy_ready: Arc<Notify>,
	active_actor_envoy: ServingEnvoy,
	route_metadata: Arc<ParkingMutex<Option<JsRegistryRouteResponse>>>,
	route_package_version: Arc<ParkingMutex<Option<String>>>,
	shutdown_token: CoreCancellationToken,
	/// Notified whenever the state transitions out of `BuildingServerless`
	/// (to `Serverless(_)` on success, or `ShutDown` on failure/shutdown).
	/// Lets concurrent `ensure_serverless_runtime` callers that arrive during
	/// a build wait for the build to settle and then re-check the fast path
	/// instead of erroring with a misleading mode-conflict.
	build_complete: Arc<Notify>,
	/// The worker thread pool of a main-thread registry, listed so worker threads can attach.
	worker_pool: Arc<ParkingMutex<Option<ListedWorkerPool>>>,
}

#[napi]
impl CoreRegistry {
	#[napi(constructor)]
	pub fn new() -> Self {
		crate::init_tracing(None);
		tracing::debug!(class = "CoreRegistry", "constructed napi class");
		Self {
			state: Arc::new(TokioMutex::new(RegistryState::Registering(
				NativeCoreRegistry::new(),
			))),
			serving_envoy: Arc::new(ParkingMutex::new(None)),
			serving_envoy_ready: Arc::new(Notify::new()),
			active_actor_envoy: ServingEnvoy::default(),
			route_metadata: Arc::new(ParkingMutex::new(None)),
			route_package_version: Arc::new(ParkingMutex::new(None)),
			shutdown_token: CoreCancellationToken::new(),
			build_complete: Arc::new(Notify::new()),
			worker_pool: Arc::new(ParkingMutex::new(None)),
		}
	}

	/// Runs `change` on the registry before it serves. Registration runs on the sync N-API thread
	/// before any async work, so `try_lock` succeeds unless that order was broken.
	fn with_registering<R>(
		&self,
		change: impl FnOnce(&mut NativeCoreRegistry) -> anyhow::Result<R>,
	) -> napi::Result<R> {
		let mut guard = self
			.state
			.try_lock()
			.map_err(|_| registry_register_busy_error())?;
		match &mut *guard {
			RegistryState::Registering(registry) => change(registry).map_err(napi_anyhow_error),
			RegistryState::BuildingServerless
			| RegistryState::Serving
			| RegistryState::Serverless(_)
			| RegistryState::ShuttingDown
			| RegistryState::ShutDown => Err(registry_not_registering_error()),
		}
	}

	#[napi]
	pub fn register(&self, name: String, factory: &NapiActorFactory) -> napi::Result<()> {
		self.with_registering(|registry| {
			registry.register_shared(&name, factory.actor_factory());
			Ok(())
		})
	}

	/// Registers an actor that runs on worker threads. The main thread keeps only its
	/// configuration; every worker thread registers the factory.
	#[napi(js_name = "registerActorConfig")]
	pub fn register_actor_config(&self, name: String, config: JsActorConfig) -> napi::Result<()> {
		let config = actor_config_from_js(config)?;
		self.with_registering(|registry| {
			registry.register_config(&name, config);
			Ok(())
		})
	}

	/// Starts the worker thread pool that runs the actors registered with
	/// `registerActorConfig`, and returns the id worker threads attach with.
	/// `spawnWorker(workerId)` must start a thread that calls `attachWorker`, and report
	/// its exit with `workerStopped`. `terminateWorker(workerId)` must stop a thread.
	/// The pool keeps `initialThreads` threads, grows to `maxThreads`, and places at most
	/// `actorsPerThread` actors on one thread. `detectStuckThreads` replaces a thread that stops
	/// calling `workerHeartbeat`; pass false while a debugger is attached.
	#[napi(
		js_name = "startWorkerPool",
		ts_args_type = "initialThreads: number, maxThreads: number, actorsPerThread: number, detectStuckThreads: boolean, spawnWorker: (workerId: number) => void, terminateWorker: (workerId: number) => void"
	)]
	#[allow(clippy::too_many_arguments)]
	pub fn start_worker_pool(
		&self,
		env: Env,
		initial_threads: u32,
		max_threads: u32,
		actors_per_thread: u32,
		detect_stuck_threads: bool,
		spawn_worker: JsFunction,
		terminate_worker: JsFunction,
	) -> napi::Result<String> {
		let config = ActorWorkerPoolConfig::new(
			initial_threads as usize,
			max_threads as usize,
			actors_per_thread as usize,
			detect_stuck_threads,
		)
		.map_err(napi_anyhow_error)?;
		let callbacks = create_callbacks(&env, spawn_worker, terminate_worker)?;
		let pool =
			self.with_registering(|registry| registry.enable_worker_pool(config, callbacks))?;
		let listed = ListedWorkerPool::list(pool.clone());
		let pool_id = listed.pool_id().to_owned();
		*self.worker_pool.lock() = Some(listed);
		pool.start();
		Ok(pool_id)
	}

	/// Hands this worker thread's actor factories to the main thread's pool. Consumes the
	/// registry: from now on the pool runs actors through these factories. Returns the
	/// interval in milliseconds at which the thread must call `workerHeartbeat`.
	#[napi(js_name = "attachWorker")]
	pub fn attach_worker(
		&self,
		mut env: Env,
		pool_id: String,
		worker_id: f64,
	) -> napi::Result<u32> {
		let worker_id = parse_worker_id(worker_id)?;
		let pool = lookup_pool(&pool_id)?;
		let registry = {
			let mut guard = self
				.state
				.try_lock()
				.map_err(|_| registry_register_busy_error())?;
			match std::mem::replace(&mut *guard, RegistryState::ShutDown) {
				RegistryState::Registering(registry) => registry,
				other => {
					*guard = other;
					return Err(registry_not_registering_error());
				}
			}
		};
		let factories = match registry.into_worker_factories() {
			Ok(factories) => factories,
			Err(error) => {
				pool.worker_boot_failed(worker_id, format!("{error:#}"));
				return Err(napi_anyhow_error(error));
			}
		};
		let turns = OwnedTsfn::new(env, None, |_, _, answer: oneshot::Sender<()>| {
			let _ = answer.send(());
		})?;
		turns.unref(&env)?;
		// Node runs environment cleanup hooks in reverse order of registration. The actor
		// factories created their callbacks before this hook, so the pool fails this thread's
		// actors before Node finalizes those callbacks.
		let hook = env.add_env_cleanup_hook(Arc::downgrade(&pool), move |pool| {
			if let Some(pool) = pool.upgrade() {
				pool.worker_javascript_ended(worker_id);
			}
		});
		if let Err(error) = hook {
			pool.worker_boot_failed(worker_id, error.to_string());
			return Err(error);
		}
		pool.register_worker(
			worker_id,
			factories,
			Arc::new(move |answer| {
				turns.call(answer);
			}),
		)
		.map_err(napi_anyhow_error)?;
		Ok(WORKER_HEARTBEAT_INTERVAL.as_millis() as u32)
	}

	/// Reports from a worker thread's own event loop that the loop is running. Ignored once the
	/// pool is gone.
	#[napi(js_name = "workerHeartbeat")]
	pub fn worker_heartbeat(&self, pool_id: String, worker_id: f64) -> napi::Result<()> {
		let worker_id = parse_worker_id(worker_id)?;
		if let Ok(pool) = lookup_pool(&pool_id) {
			pool.worker_heartbeat(worker_id);
		}
		Ok(())
	}

	/// Reports that a worker thread has exited or could not be created, which frees its place.
	#[napi(js_name = "workerStopped")]
	pub fn worker_stopped(&self, worker_id: f64, reason: String) -> napi::Result<()> {
		let worker_id = parse_worker_id(worker_id)?;
		let pool = self
			.worker_pool
			.lock()
			.as_ref()
			.map(|listed| listed.pool().clone());
		// A thread can exit after serving ended and the pool was unlisted.
		if let Some(pool) = pool {
			pool.worker_stopped(worker_id, reason);
		}
		Ok(())
	}

	#[napi(ts_return_type = "Promise<void>")]
	pub fn serve(&self, env: Env, config: JsServeConfig) -> napi::Result<JsObject> {
		let registry = self.clone();
		spawn_promise(env, async move {
			tracing::debug!(
				class = "CoreRegistry",
				version = config.version,
				endpoint = %config.endpoint,
				namespace = %config.namespace,
				pool_name = %config.pool_name,
				starting_engine = config.engine_binary_path.is_some(),
				"serving native registry"
			);
			let core_registry = {
				let mut guard = registry.state.lock().await;
				match std::mem::replace(&mut *guard, RegistryState::Serving) {
					RegistryState::Registering(core_registry) => core_registry,
					other => {
						// Restore prior state so later shutdown sees the right variant.
						*guard = other;
						return Err(registry_not_registering_error());
					}
				}
			};

			let serve_config = serve_config_from_js(config, false, true);
			*registry.route_package_version.lock() =
				Some(serve_config.serverless_package_version.clone());
			let metadata = metadata_response(core_registry.normal_metadata_payload(&serve_config))
				.inspect_err(|_| {
					registry.active_actor_envoy.close();
					if let Some(listed) = registry.worker_pool.lock().take() {
						listed.pool().shutdown();
					}
				})?;
			*registry.route_metadata.lock() = Some(metadata);

			*registry.serving_envoy.lock() = None;
			let serving_envoy = registry.serving_envoy.clone();
			let serving_envoy_ready = registry.serving_envoy_ready.clone();
			let result = core_registry
				.serve_with_config_and_handle_observer(
					serve_config,
					registry.shutdown_token.clone(),
					registry.active_actor_envoy.clone(),
					move |handle| {
						*serving_envoy.lock() = Some(handle);
						serving_envoy_ready.notify_waiters();
					},
				)
				.await;
			*registry.serving_envoy.lock() = None;
			registry.active_actor_envoy.close();
			// Core shut the pool down when serving ended. Unlist it so no thread can attach.
			registry.worker_pool.lock().take();
			{
				let mut guard = registry.state.lock().await;
				if matches!(*guard, RegistryState::Serving) {
					*guard = RegistryState::ShutDown;
				}
			}
			registry.serving_envoy_ready.notify_waiters();
			result.map_err(napi_anyhow_error)
		})
	}

	/// Wait until the serverful envoy has completed its Engine registration.
	///
	/// Readiness is the envoy client's `ToEnvoyInit` signal, not HTTP health or
	/// merely constructing the envoy handle.
	#[napi(js_name = "waitReady", ts_return_type = "Promise<void>")]
	pub fn wait_ready(&self, env: Env) -> napi::Result<JsObject> {
		let registry = self.clone();
		spawn_promise(env, async move {
			loop {
				let notified = registry.serving_envoy_ready.notified();
				tokio::pin!(notified);
				notified.as_mut().enable();

				let active_envoy = registry.serving_envoy.lock().clone();
				if let Some(envoy) = active_envoy {
					return envoy.started().await.map_err(napi_anyhow_error);
				}

				{
					let guard = registry.state.lock().await;
					match &*guard {
						// `waitReady()` can be polled before the adjacent async `serve()`
						// N-API call reaches its state transition. The already-armed Notify
						// closes that race without polling.
						RegistryState::Registering(_) => {}
						RegistryState::BuildingServerless => {
							return Err(registry_wrong_mode_error());
						}
						RegistryState::Serverless(_) => return Err(registry_wrong_mode_error()),
						RegistryState::ShuttingDown | RegistryState::ShutDown => {
							return Err(registry_shut_down_error());
						}
						RegistryState::Serving => {}
					}
				}

				notified.await;
			}
		})
	}

	/// Trip the shutdown token and tear down any live serverless runtime.
	///
	/// Idempotent. Safe to call when neither mode has been activated.
	/// Does not block on the `serve()` future; TS awaits that promise
	/// separately to avoid re-entrancy.
	#[napi(ts_return_type = "Promise<void>")]
	pub fn shutdown(&self, env: Env) -> napi::Result<JsObject> {
		let registry = self.clone();
		spawn_promise(env, async move {
			tracing::debug!(class = "CoreRegistry", "shutdown requested");
			// Trip the cancel first, outside the lock, so a `serve_with_config`
			// already past the state transition observes cancel promptly.
			registry.shutdown_token.cancel();

			let (runtime, was_building) = {
				let mut guard = registry.state.lock().await;
				let previous = std::mem::replace(&mut *guard, RegistryState::ShuttingDown);
				// A serving registry keeps reporting while it drains; `serve()` closes it on return.
				if !matches!(previous, RegistryState::Serving) {
					registry.active_actor_envoy.close();
				}
				if matches!(previous, RegistryState::Registering(_)) {
					// The registry never served, so nothing else shuts its pool down.
					if let Some(listed) = registry.worker_pool.lock().take() {
						listed.pool().shutdown();
					}
				}
				match previous {
					RegistryState::Registering(_) | RegistryState::Serving => (None, false),
					RegistryState::Serverless(runtime) => (Some(runtime), false),
					RegistryState::BuildingServerless => {
						// An `ensure_serverless_runtime` call is mid-build. Its
						// post-build re-check will observe `shutdown_token` and
						// tear down the runtime itself before settling state.
						(None, true)
					}
					RegistryState::ShuttingDown | RegistryState::ShutDown => {
						// Already in progress / done.
						*guard = RegistryState::ShutDown;
						registry.serving_envoy_ready.notify_waiters();
						return Ok(());
					}
				}
			};

			if let Some(runtime) = runtime {
				runtime.shutdown().await;
			}

			if !was_building {
				let mut guard = registry.state.lock().await;
				*guard = RegistryState::ShutDown;
			}
			// Wake any `ensure_serverless_runtime` waiters parked on
			// `BuildingServerless`. They re-check state and observe the shutdown.
			// Also covers the case where `was_building` is true: the builder
			// itself is not a waiter, but future callers that arrive while the
			// builder is draining need to see `ShuttingDown` and error promptly.
			registry.build_complete.notify_waiters();
			// `wait_ready()` may have armed its waiter while `serve()` was still
			// registering. Wake it after the state transition so it observes shutdown.
			registry.serving_envoy_ready.notify_waiters();
			Ok(())
		})
	}

	/// The engine's drain period plus its actor stop threshold, the longest a graceful
	/// shutdown takes, or `None` before the envoy received the engine's metadata.
	#[napi(
		js_name = "shutdownBudgetMs",
		ts_return_type = "Promise<number | null>"
	)]
	pub fn shutdown_budget_ms(&self, env: Env) -> napi::Result<JsObject> {
		let registry = self.clone();
		spawn_promise(env, async move {
			let (active_envoy, serverless_runtime) = {
				let guard = registry.state.lock().await;
				match &*guard {
					RegistryState::Serving => (registry.serving_envoy.lock().clone(), None),
					RegistryState::Serverless(runtime) => (None, Some(runtime.clone())),
					RegistryState::Registering(_)
					| RegistryState::BuildingServerless
					| RegistryState::ShuttingDown
					| RegistryState::ShutDown => (None, None),
				}
			};

			if let Some(runtime) = serverless_runtime {
				return Ok(runtime.active_envoy_shutdown_budget_ms().await);
			}

			match active_envoy {
				Some(envoy) => Ok(envoy.shutdown_budget_ms().await),
				None => Ok(None),
			}
		})
	}

	/// Current key of this process's node, or `null` while it is not serving. It changes when
	/// the node registers again after losing the engine.
	#[napi(js_name = "nodeKey")]
	pub fn node_key(&self) -> Option<String> {
		self.active_actor_envoy.node_key()
	}

	/// Calls `callback` with the current node key and every new one until `cancelToken` is
	/// cancelled or the registry stops serving.
	#[napi(
		js_name = "onNodeKeyChange",
		ts_args_type = "callback: (key: string) => void, cancelToken: CancellationToken"
	)]
	pub fn on_node_key_change(
		&self,
		env: Env,
		callback: JsFunction,
		cancel_token: &CancellationToken,
	) -> napi::Result<()> {
		let mut tsfn: NodeKeyTsfn =
			callback.create_threadsafe_function(0, |ctx: ThreadSafeCallContext<String>| {
				Ok(vec![ctx.env.create_string_from_std(ctx.value)?])
			})?;
		tsfn.unref(&env)?;

		let mut changes = self.active_actor_envoy.node_key_changes();
		let cancel_token = cancel_token.inner().clone();
		napi::bindgen_prelude::spawn(async move {
			tokio::select! {
				_ = cancel_token.cancelled() => {}
				_ = async {
					while let Some(key) = changes.next().await {
						deliver_node_key(&tsfn, key);
					}
				} => {}
			}
		});
		Ok(())
	}

	/// Number of actors hosted by the serverful envoy, or zero while it is not serving.
	#[napi(js_name = "activeActorCount")]
	pub fn active_actor_count(&self) -> u32 {
		saturating_u32(self.active_actor_envoy.active_actor_count())
	}

	/// Calls `callback` with the active actor count and every change until `cancelToken`
	/// is cancelled or the registry stops serving.
	#[napi(
		js_name = "onActiveActorCountChange",
		ts_args_type = "callback: (count: number) => void, cancelToken: CancellationToken"
	)]
	pub fn on_active_actor_count_change(
		&self,
		env: Env,
		callback: JsFunction,
		cancel_token: &CancellationToken,
	) -> napi::Result<()> {
		let mut tsfn: ActiveActorCountTsfn = callback
			.create_threadsafe_function(0, |ctx: ThreadSafeCallContext<u32>| {
				Ok(vec![ctx.env.create_uint32(ctx.value)?])
			})?;
		tsfn.unref(&env)?;

		let mut changes = self.active_actor_envoy.active_actor_count_changes();
		let cancel_token = cancel_token.inner().clone();
		napi::bindgen_prelude::spawn(async move {
			tokio::select! {
				_ = cancel_token.cancelled() => {}
				_ = async {
					while let Some(count) = changes.next().await {
						deliver_active_actor_count(&tsfn, count);
					}
				} => {}
			}
		});
		Ok(())
	}

	#[napi(ts_return_type = "Promise<JsRegistryRouteResponse>")]
	pub fn health(&self, env: Env) -> napi::Result<JsObject> {
		let registry = self.clone();
		spawn_promise(env, async move {
			let version = registry.route_package_version();
			let serverless_runtime = {
				let guard = registry.state.lock().await;
				match &*guard {
					RegistryState::Registering(_) => {
						return Ok(health_response(503, "not_started", &version));
					}
					RegistryState::BuildingServerless => {
						return Ok(health_response(503, "starting", &version));
					}
					RegistryState::Serving => match registry
						.serving_envoy
						.lock()
						.as_ref()
						.map(CoreEnvoyHandle::status)
					{
						Some(envoy) => {
							return Ok(health_response(
								if envoy.ping_healthy { 200 } else { 503 },
								if envoy.ping_healthy {
									"ok"
								} else {
									"engine_ping_stale"
								},
								&version,
							));
						}
						None => return Ok(health_response(503, "starting", &version)),
					},
					RegistryState::Serverless(runtime) => runtime.clone(),
					RegistryState::ShuttingDown => {
						return Ok(health_response(503, "shutting_down", &version));
					}
					RegistryState::ShutDown => {
						return Ok(health_response(503, "shut_down", &version));
					}
				}
			};

			let response = match serverless_runtime.active_envoy_status().await {
				Some(envoy) => health_response(
					if envoy.ping_healthy { 200 } else { 503 },
					if envoy.ping_healthy {
						"ok"
					} else {
						"engine_ping_stale"
					},
					&version,
				),
				None => health_response(503, "engine_ping_stale", &version),
			};
			Ok(response)
		})
	}

	#[napi]
	pub fn metadata(&self) -> napi::Result<JsRegistryRouteResponse> {
		self.route_metadata.lock().clone().ok_or_else(|| {
			napi_anyhow_error(
				NapiInvalidState {
					state: "metadata_unavailable".to_owned(),
					reason: "registry metadata is not available until the registry has started"
						.to_owned(),
				}
				.build(),
			)
		})
	}

	#[napi]
	pub fn metrics(&self) -> napi::Result<JsRegistryRouteResponse> {
		let metrics =
			rivetkit_core::metrics::render_prometheus_metrics().map_err(napi_anyhow_error)?;
		Ok(JsRegistryRouteResponse {
			status: 200,
			headers: HashMap::from([("content-type".to_owned(), metrics.content_type)]),
			body: Buffer::from(metrics.body),
		})
	}

	#[napi(ts_return_type = "Promise<void>")]
	pub fn serve_application_listener(
		&self,
		env: Env,
		listener: JsListenerConfig,
		application: JsFunction,
		config: JsServeConfig,
	) -> napi::Result<JsObject> {
		let application = application_fetch_from_tsfn(create_application_fetch_tsfn(application)?);
		let shutdown_token = self.shutdown_token.clone();

		spawn_promise(env, async move {
			let port: u16 = listener
				.port
				.try_into()
				.map_err(|_| napi_anyhow_error(anyhow::anyhow!("port out of range")))?;
			serverless_http::serve_application(
				ListenerConfig {
					host: listener.host,
					port,
					public_dir: listener.public_dir.map(PathBuf::from),
					application: None,
				},
				application,
				config.serverless_max_start_payload_bytes as usize,
				shutdown_token,
			)
			.await
			.map_err(napi_anyhow_error)
		})
	}

	#[napi(ts_return_type = "Promise<void>")]
	pub fn serve_listener(
		&self,
		env: Env,
		listener: JsListenerConfig,
		config: JsServeConfig,
		application: Option<JsFunction>,
	) -> napi::Result<JsObject> {
		let application = application
			.map(create_application_fetch_tsfn)
			.transpose()?
			.map(application_fetch_from_tsfn);
		let registry = self.clone();

		spawn_promise(env, async move {
			let port: u16 = listener
				.port
				.try_into()
				.map_err(|_| napi_anyhow_error(anyhow::anyhow!("port out of range")))?;
			let listener_config = ListenerConfig {
				host: listener.host,
				port,
				public_dir: listener.public_dir.map(PathBuf::from),
				application,
			};
			let runtime = registry.ensure_serverless_runtime(config).await?;
			serverless_http::serve(runtime, listener_config, registry.shutdown_token.clone())
				.await
				.map_err(napi_anyhow_error)
		})
	}

	#[napi(ts_return_type = "Promise<JsServerlessResponseHead>")]
	pub fn handle_serverless_request(
		&self,
		env: Env,
		req: JsServerlessRequest,
		on_stream_event: napi::JsFunction,
		cancel_token: &CancellationToken,
		config: JsServeConfig,
	) -> napi::Result<JsObject> {
		let stream_event = create_stream_event_tsfn(on_stream_event)?;
		let registry = self.clone();
		let cancel_token = cancel_token.inner().clone();

		spawn_promise(env, async move {
			let runtime = registry.ensure_serverless_runtime(config).await?;
			let response = runtime
				.handle_request(ServerlessRequest {
					method: req.method,
					url: req.url,
					headers: req
						.headers
						.into_iter()
						.map(|(key, value)| (key.to_ascii_lowercase(), value))
						.collect(),
					body: req.body.into_vec(),
					cancel_token,
				})
				.await;
			let head = JsServerlessResponseHead {
				status: response.status,
				headers: response.headers,
			};

			// The JavaScript caller buffers body events in its response stream, so the body
			// may start streaming before the head settles the Promise.
			let mut body = response.body;
			napi::bindgen_prelude::spawn(async move {
				while let Some(chunk) = body.recv().await {
					let event = match chunk {
						Ok(chunk) => ServerlessStreamEvent::Chunk { chunk },
						Err(error) => ServerlessStreamEvent::End {
							error: Some(JsServerlessStreamError::from(error)),
						},
					};
					if let Err(error) = deliver_stream_event(&stream_event, event).await {
						tracing::warn!(?error, "failed to deliver serverless stream event");
						return;
					}
				}
				if let Err(error) =
					deliver_stream_event(&stream_event, ServerlessStreamEvent::End { error: None })
						.await
				{
					tracing::warn!(?error, "failed to close serverless response stream");
				}
			});

			Ok(head)
		})
	}

	async fn ensure_serverless_runtime(
		&self,
		config: JsServeConfig,
	) -> napi::Result<CoreServerlessRuntime> {
		// Loop handles the "another caller is mid-build" case: arm the notify
		// before re-checking so we can't miss a wakeup, then wait for the
		// builder to transition out of `BuildingServerless`.
		loop {
			{
				let guard = self.state.lock().await;
				if let RegistryState::Serverless(runtime) = &*guard {
					return Ok(runtime.clone());
				}
				if matches!(
					*guard,
					RegistryState::ShuttingDown | RegistryState::ShutDown
				) {
					return Err(registry_shut_down_error());
				}
				if matches!(*guard, RegistryState::Serving) {
					return Err(registry_wrong_mode_error());
				}
				if matches!(*guard, RegistryState::BuildingServerless) {
					// Another caller is building. Arm the notification before
					// dropping the lock so a completion we race against still
					// wakes us.
					let notify = self.build_complete.clone();
					let notified = notify.notified();
					tokio::pin!(notified);
					notified.as_mut().enable();
					drop(guard);
					notified.await;
					continue;
				}
				// RegistryState::Registering(_): fall through to build.
			}

			// Transition Registering -> BuildingServerless, drop lock, build,
			// re-acquire, install or tear down based on terminal state.
			let registry = {
				let mut guard = self.state.lock().await;
				match std::mem::replace(&mut *guard, RegistryState::BuildingServerless) {
					RegistryState::Registering(registry) => registry,
					other => {
						// State changed under us between fast-path and here;
						// restore and re-evaluate.
						*guard = other;
						continue;
					}
				}
			};
			self.active_actor_envoy.close();
			return self.build_serverless_runtime(registry, config).await;
		}
	}

	async fn build_serverless_runtime(
		&self,
		registry: NativeCoreRegistry,
		config: JsServeConfig,
	) -> napi::Result<CoreServerlessRuntime> {
		let serve_config = serve_config_from_js(config, true, true);
		*self.route_package_version.lock() = Some(serve_config.serverless_package_version.clone());
		*self.route_metadata.lock() = Some(metadata_response(
			registry.serverless_metadata_payload(&serve_config),
		)?);

		let build_result = registry.into_serverless_runtime(serve_config).await;

		// Re-acquire the lock and re-check state. Shutdown may have run during
		// the build. If so, tear down the freshly-built runtime rather than
		// installing it, preventing an orphaned runtime post-shutdown.
		let mut guard = self.state.lock().await;
		let result = match build_result {
			Ok(runtime) => {
				if self.shutdown_token.is_cancelled()
					|| matches!(
						*guard,
						RegistryState::ShuttingDown | RegistryState::ShutDown
					) {
					// Drop the lock while we drain the envoy.
					drop(guard);
					runtime.shutdown().await;
					let mut guard = self.state.lock().await;
					*guard = RegistryState::ShutDown;
					drop(guard);
					Err(registry_shut_down_error())
				} else {
					*guard = RegistryState::Serverless(runtime.clone());
					drop(guard);
					Ok(runtime)
				}
			}
			Err(error) => {
				// Build failed. The inner `NativeCoreRegistry` was consumed by
				// `into_serverless_runtime` and cannot be restored. Any future
				// call on this `CoreRegistry` must observe a terminal state
				// with a clear error, not the misleading `wrong_mode` that
				// leaving `BuildingServerless` would produce.
				*guard = RegistryState::ShutDown;
				drop(guard);
				Err(napi_anyhow_error(error))
			}
		};
		// Wake any `ensure_serverless_runtime` callers parked on
		// `BuildingServerless`. They re-check state and either get the cached
		// runtime or the shutdown error.
		self.build_complete.notify_waiters();
		result
	}

	fn route_package_version(&self) -> String {
		self.route_package_version
			.lock()
			.clone()
			.unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned())
	}
}

struct ApplicationFetchPayload {
	request: ApplicationRequest,
	response_stream: HttpResponseBodyStream,
}

type NodeKeyTsfn = ThreadsafeFunction<String, ErrorStrategy::Fatal>;

fn deliver_node_key(tsfn: &NodeKeyTsfn, key: String) {
	let status = tsfn.call(key, ThreadsafeFunctionCallMode::NonBlocking);
	if status != napi::Status::Ok {
		tracing::warn!(?status, "failed to deliver node key callback");
	}
}

type ActiveActorCountTsfn = ThreadsafeFunction<u32, ErrorStrategy::Fatal>;

fn deliver_active_actor_count(tsfn: &ActiveActorCountTsfn, count: usize) {
	let status = tsfn.call(
		saturating_u32(count),
		ThreadsafeFunctionCallMode::NonBlocking,
	);
	if status != napi::Status::Ok {
		tracing::warn!(
			?status,
			count,
			"failed to deliver active actor count callback"
		);
	}
}

fn saturating_u32(value: usize) -> u32 {
	u32::try_from(value).unwrap_or(u32::MAX)
}

type ApplicationFetchTsfn =
	ThreadsafeFunction<ApplicationFetchPayload, ErrorStrategy::CalleeHandled>;

fn create_application_fetch_tsfn(callback: JsFunction) -> napi::Result<ApplicationFetchTsfn> {
	callback.create_threadsafe_function(0, |ctx: ThreadSafeCallContext<ApplicationFetchPayload>| {
		let mut request = ctx.env.create_object()?;
		request.set("method", ctx.value.request.method)?;
		request.set("url", ctx.value.request.url)?;
		request.set("headers", ctx.value.request.headers)?;
		request.set(
			"body",
			ctx.env
				.create_buffer_with_data(ctx.value.request.body)?
				.into_unknown(),
		)?;
		request.set(
			"cancelToken",
			CancellationToken::new(ctx.value.request.cancel_token),
		)?;
		request.set("responseBodyStream", ctx.value.response_stream)?;
		Ok(vec![request.into_unknown()])
	})
}

fn application_fetch_from_tsfn(callback: ApplicationFetchTsfn) -> ApplicationFetch {
	Arc::new(move |request| {
		let callback = callback.clone();
		Box::pin(async move {
			let (body_tx, body_rx) = mpsc::channel(HTTP_BODY_STREAM_CHANNEL_CAPACITY);
			let promise = callback
				.call_async::<Promise<JsApplicationResponse>>(Ok(ApplicationFetchPayload {
					request,
					response_stream: HttpResponseBodyStream::new(body_tx),
				}))
				.await
				.map_err(|error| anyhow::anyhow!("application fetch callback failed: {error}"))?;
			let response = promise
				.await
				.map_err(|error| anyhow::anyhow!("application fetch promise failed: {error}"))?;
			Ok(ApplicationResponse {
				status: response.status,
				headers: response.headers,
				body: if response.stream.unwrap_or(false) {
					ApplicationResponseBody::Stream(body_rx)
				} else {
					ApplicationResponseBody::Buffered(
						response.body.map(Buffer::into_vec).unwrap_or_default(),
					)
				},
			})
		})
	})
}

fn create_stream_event_tsfn(
	callback: napi::JsFunction,
) -> napi::Result<ThreadsafeFunction<ServerlessStreamEvent, ErrorStrategy::CalleeHandled>> {
	callback.create_threadsafe_function(0, |ctx: ThreadSafeCallContext<ServerlessStreamEvent>| {
		let mut object = ctx.env.create_object()?;
		match ctx.value {
			ServerlessStreamEvent::Chunk { chunk } => {
				object.set("kind", "chunk")?;
				object.set(
					"chunk",
					ctx.env.create_buffer_with_data(chunk)?.into_unknown(),
				)?;
			}
			ServerlessStreamEvent::End { error } => {
				object.set("kind", "end")?;
				if let Some(error) = error {
					let mut error_object = ctx.env.create_object()?;
					error_object.set("group", error.group)?;
					error_object.set("code", error.code)?;
					error_object.set("message", error.message)?;
					object.set("error", error_object)?;
				}
			}
		}
		Ok(vec![object.into_unknown()])
	})
}

async fn deliver_stream_event(
	callback: &ThreadsafeFunction<ServerlessStreamEvent, ErrorStrategy::CalleeHandled>,
	event: ServerlessStreamEvent,
) -> napi::Result<()> {
	let promise = callback.call_async::<Promise<()>>(Ok(event)).await?;
	promise.await
}

impl From<ServerlessStreamError> for JsServerlessStreamError {
	fn from(value: ServerlessStreamError) -> Self {
		Self {
			group: value.group,
			code: value.code,
			message: value.message,
		}
	}
}

fn health_response(status_code: u16, status: &str, version: &str) -> JsRegistryRouteResponse {
	let body = serde_json::json!({
		"status": status,
		"runtime": "rivetkit",
		"version": version,
	});

	JsRegistryRouteResponse {
		status: status_code,
		headers: HashMap::from([("content-type".to_owned(), "application/json".to_owned())]),
		body: Buffer::from(serde_json::to_vec(&body).unwrap_or_else(|_| b"{}".to_vec())),
	}
}

fn metadata_response(payload: impl serde::Serialize) -> napi::Result<JsRegistryRouteResponse> {
	let body = serde_json::to_vec(&payload).map_err(|error| napi_anyhow_error(error.into()))?;
	Ok(JsRegistryRouteResponse {
		status: 200,
		headers: HashMap::from([("content-type".to_owned(), "application/json".to_owned())]),
		body: Buffer::from(body),
	})
}

fn serve_config_from_js(
	config: JsServeConfig,
	default_handle_inspector_http_in_runtime: bool,
	serverless_cache_envoy: bool,
) -> ServeConfig {
	ServeConfig {
		version: config.version,
		endpoint: config.endpoint,
		token: config.token,
		namespace: config.namespace,
		pool_name: config.pool_name,
		engine_binary_path: config.engine_binary_path.map(PathBuf::from),
		start_services: config.start_services.unwrap_or(false),
		services_binary_path: config.services_binary_path.map(PathBuf::from),
		engine_host: config.engine_host,
		engine_port: config.engine_port,
		engine_spawn: if config.engine_spawn.unwrap_or(false) {
			EngineSpawnMode::Always
		} else {
			EngineSpawnMode::Never
		},
		engine_auto_download: false,
		handle_inspector_http_in_runtime: config
			.handle_inspector_http_in_runtime
			.unwrap_or(default_handle_inspector_http_in_runtime),
		serverless_base_path: config.serverless_base_path,
		serverless_package_version: config.serverless_package_version,
		serverless_client_endpoint: config.serverless_client_endpoint,
		serverless_client_namespace: config.serverless_client_namespace,
		serverless_client_token: config.serverless_client_token,
		serverless_validate_endpoint: config.serverless_validate_endpoint,
		serverless_max_start_payload_bytes: config.serverless_max_start_payload_bytes as usize,
		serverless_cache_envoy,
	}
}

fn registry_not_registering_error() -> napi::Error {
	napi_anyhow_error(
		NapiInvalidState {
			state: "core registry".to_owned(),
			reason: "already serving or shut down".to_owned(),
		}
		.build(),
	)
}

fn registry_wrong_mode_error() -> napi::Error {
	napi_anyhow_error(
		NapiInvalidState {
			state: "core registry".to_owned(),
			reason: "mode conflict: another run mode is already active".to_owned(),
		}
		.build(),
	)
}

fn registry_shut_down_error() -> napi::Error {
	napi_anyhow_error(
		NapiInvalidState {
			state: "core registry".to_owned(),
			reason: "shut down".to_owned(),
		}
		.build(),
	)
}

fn registry_register_busy_error() -> napi::Error {
	napi_anyhow_error(
		NapiInvalidState {
			state: "core registry".to_owned(),
			reason: "register called concurrently with serve or shutdown".to_owned(),
		}
		.build(),
	)
}
