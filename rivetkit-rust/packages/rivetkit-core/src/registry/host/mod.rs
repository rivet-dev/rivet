//! Registry lifecycle shared by every host binding (TypeScript on NAPI or
//! wasm, the C ABI). It wraps `CoreRegistry` and `CoreServerlessRuntime` with
//! the phases a host moves between, the races between them (a shutdown that
//! lands during a serverless build, a readiness wait armed before `serve`
//! transitions) and the cached framework routes. It is a lifecycle wrapper
//! around handles, not an event-driven state machine core.

mod error;

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::Result;
use tokio::sync::{Mutex as AsyncMutex, Notify};
use tokio_util::sync::CancellationToken;

pub use error::HostRegistryError;

use super::serving_envoy::{ActiveActorCountChanges, ServingEnvoy};
use super::{CoreEnvoyHandle, CoreRegistry, ServeConfig};
use crate::metrics::render_prometheus_metrics;
use crate::serverless::{
	CoreServerlessRuntime, RuntimeShutDown, ServerlessRequest, ServerlessResponse,
};
#[cfg(feature = "native-runtime")]
use crate::serverless_http::{self, ApplicationFetch, ListenerConfig};

/// A framework route rendered by the registry (`/health`, `/metadata`,
/// `/metrics`), for hosts that mount these on their own router.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteResponse {
	pub status: u16,
	pub headers: HashMap<String, String>,
	pub body: Vec<u8>,
}

impl RouteResponse {
	fn json(status: u16, body: &impl serde::Serialize) -> Result<Self> {
		Ok(Self {
			status,
			headers: HashMap::from([("content-type".to_owned(), "application/json".to_owned())]),
			body: serde_json::to_vec(body)?,
		})
	}

	fn health(status: u16, state: &str, version: &str) -> Self {
		let body = serde_json::json!({
			"status": state,
			"runtime": "rivetkit",
			"version": version,
		});
		Self {
			status,
			headers: HashMap::from([("content-type".to_owned(), "application/json".to_owned())]),
			body: serde_json::to_vec(&body).unwrap_or_else(|_| b"{}".to_vec()),
		}
	}
}

/// Registry lifecycle phase. Each variant holds exactly the handle valid in
/// that phase. Serving (mode A) and serverless (mode B) are mutually exclusive
/// per registry; both leave `Registering`.
pub(crate) enum HostRegistryPhase {
	/// Factories may still be registered. Nothing is running.
	Registering(CoreRegistry),
	/// `serverless_runtime` took the `CoreRegistry` and is awaiting the build.
	/// Other callers park on `build_complete`; `shutdown` trips the token and
	/// lets the builder settle.
	BuildingServerless,
	/// `serve` is running. The live envoy is published through `serving_envoy`
	/// once the observer fires.
	Serving,
	/// Mode B. Requests go to the cached runtime.
	Serverless(CoreServerlessRuntime),
	/// `shutdown` is draining a serverless runtime; new calls fail with
	/// `registry.shut_down`.
	ShuttingDown,
	/// Terminal. Also the phase after a failed build or a failed metadata
	/// render, because the consumed `CoreRegistry` cannot be restored.
	ShutDown,
}

/// A registry as a host binding drives it. Cloning shares the lifecycle;
/// construction starts nothing.
#[derive(Clone)]
pub struct HostRegistry {
	phase: Arc<AsyncMutex<HostRegistryPhase>>,
	// Forced-sync: published from the serve observer, which is a sync callback,
	// and cloned out before any await.
	serving_envoy: Arc<parking_lot::Mutex<Option<CoreEnvoyHandle>>>,
	serving_envoy_ready: Arc<Notify>,
	active_actor_envoy: ServingEnvoy,
	// Forced-sync: cached once at serve or build time and read by sync route
	// accessors.
	route_metadata: Arc<parking_lot::Mutex<Option<RouteResponse>>>,
	route_package_version: Arc<parking_lot::Mutex<Option<String>>>,
	shutdown_token: CancellationToken,
	/// Notified whenever the phase leaves `BuildingServerless`, so callers that
	/// arrived during a build re-check instead of erroring with a misleading
	/// mode conflict.
	build_complete: Arc<Notify>,
}

impl HostRegistry {
	pub fn new(registry: CoreRegistry) -> Self {
		Self {
			phase: Arc::new(AsyncMutex::new(HostRegistryPhase::Registering(registry))),
			serving_envoy: Arc::new(parking_lot::Mutex::new(None)),
			serving_envoy_ready: Arc::new(Notify::new()),
			active_actor_envoy: ServingEnvoy::default(),
			route_metadata: Arc::new(parking_lot::Mutex::new(None)),
			route_package_version: Arc::new(parking_lot::Mutex::new(None)),
			shutdown_token: CancellationToken::new(),
			build_complete: Arc::new(Notify::new()),
		}
	}

	/// Registers a factory. Registration runs before any async work, so the
	/// phase lock must be free; contention is reported rather than awaited.
	pub fn register(&self, name: &str, factory: Arc<crate::ActorFactory>) -> Result<()> {
		let mut phase = self
			.phase
			.try_lock()
			.map_err(|_| HostRegistryError::RegisterBusy.build())?;
		match &mut *phase {
			HostRegistryPhase::Registering(registry) => {
				registry.register_shared(name, factory);
				Ok(())
			}
			HostRegistryPhase::BuildingServerless
			| HostRegistryPhase::Serving
			| HostRegistryPhase::Serverless(_)
			| HostRegistryPhase::ShuttingDown
			| HostRegistryPhase::ShutDown => Err(HostRegistryError::NotRegistering.build()),
		}
	}

	/// Mode A: holds one outbound envoy and returns when serving ends.
	pub async fn serve(&self, config: ServeConfig) -> Result<()> {
		tracing::debug!(
			version = config.version,
			endpoint = %config.endpoint,
			namespace = %config.namespace,
			pool_name = %config.pool_name,
			starting_engine = config.engine_binary_path.is_some(),
			"serving host registry"
		);
		let registry = {
			let mut phase = self.phase.lock().await;
			match std::mem::replace(&mut *phase, HostRegistryPhase::Serving) {
				HostRegistryPhase::Registering(registry) => registry,
				other => {
					// Restore the prior phase so a later shutdown sees the right variant.
					*phase = other;
					return Err(HostRegistryError::NotRegistering.build());
				}
			}
		};

		*self.route_package_version.lock() = Some(config.serverless_package_version.clone());
		match RouteResponse::json(200, &registry.normal_metadata_payload(&config)) {
			Ok(metadata) => *self.route_metadata.lock() = Some(metadata),
			Err(error) => {
				// The registry is consumed below and nothing started, so this is
				// terminal rather than a stranded `Serving` with no envoy.
				self.active_actor_envoy.close();
				*self.phase.lock().await = HostRegistryPhase::ShutDown;
				self.serving_envoy_ready.notify_waiters();
				return Err(error);
			}
		}

		*self.serving_envoy.lock() = None;
		let serving_envoy = Arc::clone(&self.serving_envoy);
		let serving_envoy_ready = Arc::clone(&self.serving_envoy_ready);
		let active_actor_envoy = self.active_actor_envoy.clone();
		let result = registry
			.serve_with_config_and_handle_observer(
				config,
				self.shutdown_token.clone(),
				move |handle| {
					active_actor_envoy.attach(handle.clone());
					*serving_envoy.lock() = Some(handle);
					serving_envoy_ready.notify_waiters();
				},
			)
			.await;

		*self.serving_envoy.lock() = None;
		self.active_actor_envoy.close();
		{
			let mut phase = self.phase.lock().await;
			if matches!(*phase, HostRegistryPhase::Serving) {
				*phase = HostRegistryPhase::ShutDown;
			}
		}
		self.serving_envoy_ready.notify_waiters();
		result
	}

	/// Resolves once the serving envoy has completed its engine registration
	/// (the envoy's `ToEnvoyInit`), not on HTTP health or handle construction.
	pub async fn wait_ready(&self) -> Result<()> {
		loop {
			let notified = self.serving_envoy_ready.notified();
			tokio::pin!(notified);
			notified.as_mut().enable();

			let active_envoy = self.serving_envoy.lock().clone();
			if let Some(envoy) = active_envoy {
				return envoy.started().await;
			}

			{
				let phase = self.phase.lock().await;
				match &*phase {
					// A readiness wait can be polled before the adjacent `serve`
					// reaches its transition. The already-armed notify closes that
					// race without polling.
					HostRegistryPhase::Registering(_) | HostRegistryPhase::Serving => {}
					HostRegistryPhase::BuildingServerless | HostRegistryPhase::Serverless(_) => {
						return Err(HostRegistryError::WrongMode.build());
					}
					HostRegistryPhase::ShuttingDown | HostRegistryPhase::ShutDown => {
						return Err(RuntimeShutDown.build());
					}
				}
			}

			notified.await;
		}
	}

	/// Trips the shutdown token and tears down a live serverless runtime.
	/// Idempotent and safe before either mode started. Does not wait for a
	/// running `serve` future; the host awaits that separately.
	pub async fn shutdown(&self) {
		tracing::debug!("host registry shutdown requested");
		// Trip the token first, outside the lock, so a `serve` already past its
		// transition observes the cancel promptly.
		self.shutdown_token.cancel();

		let (runtime, was_building) = {
			let mut phase = self.phase.lock().await;
			let previous = std::mem::replace(&mut *phase, HostRegistryPhase::ShuttingDown);
			// A serving registry keeps reporting while it drains; `serve` closes
			// the mirror on return.
			if !matches!(previous, HostRegistryPhase::Serving) {
				self.active_actor_envoy.close();
			}
			match previous {
				HostRegistryPhase::Registering(_) | HostRegistryPhase::Serving => (None, false),
				HostRegistryPhase::Serverless(runtime) => (Some(runtime), false),
				HostRegistryPhase::BuildingServerless => {
					// The builder's post-build re-check observes the token and
					// tears the fresh runtime down before settling the phase.
					(None, true)
				}
				HostRegistryPhase::ShuttingDown | HostRegistryPhase::ShutDown => {
					*phase = HostRegistryPhase::ShutDown;
					self.serving_envoy_ready.notify_waiters();
					return;
				}
			}
		};

		if let Some(runtime) = runtime {
			runtime.shutdown().await;
		}

		if !was_building {
			*self.phase.lock().await = HostRegistryPhase::ShutDown;
		}
		// Wake callers parked on a build so they re-check and see the shutdown,
		// and readiness waiters armed while `serve` was still registering.
		self.build_complete.notify_waiters();
		self.serving_envoy_ready.notify_waiters();
	}

	/// Mode B: builds the serverless runtime on first use and returns the
	/// cached one afterwards. Exactly one caller builds; the others wait.
	pub async fn serverless_runtime(&self, config: ServeConfig) -> Result<CoreServerlessRuntime> {
		loop {
			{
				let phase = self.phase.lock().await;
				match &*phase {
					HostRegistryPhase::Serverless(runtime) => return Ok(runtime.clone()),
					HostRegistryPhase::ShuttingDown | HostRegistryPhase::ShutDown => {
						return Err(RuntimeShutDown.build());
					}
					HostRegistryPhase::Serving => {
						return Err(HostRegistryError::WrongMode.build());
					}
					HostRegistryPhase::BuildingServerless => {
						// Arm the notification before dropping the lock so a
						// completion raced against here still wakes this caller.
						let notify = Arc::clone(&self.build_complete);
						let notified = notify.notified();
						tokio::pin!(notified);
						notified.as_mut().enable();
						drop(phase);
						notified.await;
						continue;
					}
					HostRegistryPhase::Registering(_) => {}
				}
			}

			let registry = {
				let mut phase = self.phase.lock().await;
				match std::mem::replace(&mut *phase, HostRegistryPhase::BuildingServerless) {
					HostRegistryPhase::Registering(registry) => registry,
					other => {
						// The phase changed between the fast path and here.
						*phase = other;
						continue;
					}
				}
			};
			// Mode B never populates the serving mirror.
			self.active_actor_envoy.close();
			return self.build_serverless_runtime(registry, config).await;
		}
	}

	async fn build_serverless_runtime(
		&self,
		registry: CoreRegistry,
		config: ServeConfig,
	) -> Result<CoreServerlessRuntime> {
		*self.route_package_version.lock() = Some(config.serverless_package_version.clone());
		let metadata = RouteResponse::json(200, &registry.serverless_metadata_payload(&config));
		let build_result = match metadata {
			Ok(metadata) => {
				*self.route_metadata.lock() = Some(metadata);
				registry.into_serverless_runtime(config).await
			}
			Err(error) => Err(error),
		};

		// Shutdown may have run during the build. If so, tear the fresh runtime
		// down rather than installing an orphan.
		let mut phase = self.phase.lock().await;
		let result = match build_result {
			Ok(runtime) => {
				if self.shutdown_token.is_cancelled()
					|| matches!(
						*phase,
						HostRegistryPhase::ShuttingDown | HostRegistryPhase::ShutDown
					) {
					drop(phase);
					runtime.shutdown().await;
					*self.phase.lock().await = HostRegistryPhase::ShutDown;
					Err(RuntimeShutDown.build())
				} else {
					*phase = HostRegistryPhase::Serverless(runtime.clone());
					drop(phase);
					Ok(runtime)
				}
			}
			Err(error) => {
				// The registry was consumed and cannot be restored; a terminal
				// phase with a clear error beats a misleading mode conflict.
				*phase = HostRegistryPhase::ShutDown;
				drop(phase);
				Err(error)
			}
		};
		// Wake callers parked on the build; they re-check and get the cached
		// runtime or the shutdown error.
		self.build_complete.notify_waiters();
		result
	}

	/// Handles one serverless request, building the runtime on first use.
	pub async fn handle_serverless_request(
		&self,
		config: ServeConfig,
		request: ServerlessRequest,
	) -> Result<ServerlessResponse> {
		let runtime = self.serverless_runtime(config).await?;
		Ok(runtime.handle_request(request).await)
	}

	/// Serves the serverless runtime over core's own HTTP listener until the
	/// registry shuts down. `listener.application` handles requests RivetKit
	/// does not own.
	#[cfg(feature = "native-runtime")]
	pub async fn serve_listener(
		&self,
		listener: ListenerConfig,
		config: ServeConfig,
	) -> Result<()> {
		let runtime = self.serverless_runtime(config).await?;
		serverless_http::serve(runtime, listener, self.shutdown_token.clone()).await
	}

	/// Serves only the host application over core's HTTP listener, beside a
	/// serverful envoy, sharing the registry shutdown token.
	#[cfg(feature = "native-runtime")]
	pub async fn serve_application_listener(
		&self,
		listener: ListenerConfig,
		application: ApplicationFetch,
		max_body_bytes: usize,
	) -> Result<()> {
		serverless_http::serve_application(
			listener,
			application,
			max_body_bytes,
			self.shutdown_token.clone(),
		)
		.await
	}

	/// The `/health` route: 200 only while the active envoy's engine ping is
	/// healthy, otherwise 503 with the phase as the status.
	pub async fn health(&self) -> RouteResponse {
		let version = self.route_package_version();
		let serverless_runtime = {
			let phase = self.phase.lock().await;
			match &*phase {
				HostRegistryPhase::Registering(_) => {
					return RouteResponse::health(503, "not_started", &version);
				}
				HostRegistryPhase::BuildingServerless => {
					return RouteResponse::health(503, "starting", &version);
				}
				HostRegistryPhase::Serving => {
					let status = self
						.serving_envoy
						.lock()
						.as_ref()
						.map(CoreEnvoyHandle::status);
					return match status {
						Some(envoy) => envoy_health(envoy.ping_healthy, &version),
						None => RouteResponse::health(503, "starting", &version),
					};
				}
				HostRegistryPhase::Serverless(runtime) => runtime.clone(),
				HostRegistryPhase::ShuttingDown => {
					return RouteResponse::health(503, "shutting_down", &version);
				}
				HostRegistryPhase::ShutDown => {
					return RouteResponse::health(503, "shut_down", &version);
				}
			}
		};
		match serverless_runtime.active_envoy_status().await {
			Some(envoy) => envoy_health(envoy.ping_healthy, &version),
			None => RouteResponse::health(503, "engine_ping_stale", &version),
		}
	}

	/// The `/metadata` route, cached when serving or building started.
	pub fn metadata(&self) -> Result<RouteResponse> {
		self.route_metadata
			.lock()
			.clone()
			.ok_or_else(|| HostRegistryError::MetadataUnavailable.build())
	}

	/// The `/metrics` route. Metrics are process-wide, so this does not depend
	/// on the registry phase.
	pub fn metrics(&self) -> Result<RouteResponse> {
		let metrics = render_prometheus_metrics()?;
		Ok(RouteResponse {
			status: 200,
			headers: HashMap::from([("content-type".to_owned(), metrics.content_type)]),
			body: metrics.body,
		})
	}

	/// The engine's drain period plus its actor stop threshold in milliseconds,
	/// the longest a graceful shutdown takes, or `None` until an envoy has
	/// exchanged protocol metadata.
	pub async fn shutdown_budget_ms(&self) -> Option<i64> {
		let (active_envoy, serverless_runtime) = {
			let phase = self.phase.lock().await;
			match &*phase {
				HostRegistryPhase::Serving => (self.serving_envoy.lock().clone(), None),
				HostRegistryPhase::Serverless(runtime) => (None, Some(runtime.clone())),
				HostRegistryPhase::Registering(_)
				| HostRegistryPhase::BuildingServerless
				| HostRegistryPhase::ShuttingDown
				| HostRegistryPhase::ShutDown => (None, None),
			}
		};

		if let Some(runtime) = serverless_runtime {
			return runtime.active_envoy_shutdown_budget_ms().await;
		}
		match active_envoy {
			Some(envoy) => envoy.shutdown_budget_ms().await,
			None => None,
		}
	}

	/// Number of actors hosted by the serverful envoy, or zero while it is not serving.
	pub fn active_actor_count(&self) -> usize {
		self.active_actor_envoy.active_actor_count()
	}

	/// Stream of distinct active actor counts, starting with the current one.
	pub fn active_actor_count_changes(&self) -> ActiveActorCountChanges {
		self.active_actor_envoy.active_actor_count_changes()
	}

	/// The token `shutdown` trips. Hosts attach their own listeners to it.
	pub fn shutdown_token(&self) -> CancellationToken {
		self.shutdown_token.clone()
	}

	fn route_package_version(&self) -> String {
		self.route_package_version
			.lock()
			.clone()
			.unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned())
	}
}

fn envoy_health(ping_healthy: bool, version: &str) -> RouteResponse {
	if ping_healthy {
		RouteResponse::health(200, "ok", version)
	} else {
		RouteResponse::health(503, "engine_ping_stale", version)
	}
}

// Test shim keeps moved tests in crate-root tests/ with private-module access.
