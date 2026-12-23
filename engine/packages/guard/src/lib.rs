use anyhow::Result;
use axum::{Router, extract::Json, routing::get};
use hyper::service::service_fn;
use hyper::{
	Request, Response,
	body::Incoming,
	header::{HeaderName, HeaderValue},
	rt::Executor,
};
use rivet_engine_context::EngineContext;
use rivet_env::TaskScope;
use rivet_guard_core::{
	BodyOutcome, ProxyState, RequestContext, ResponseBody, ResponseSource, Service,
	WebSocketRejected, X_RIVET_RAY_ID,
};
use rivet_util::rng::RngStreamIdExt;
use std::{
	future::Future,
	net::SocketAddr,
	sync::{Arc, Weak},
};
use tokio_util::sync::CancellationToken;
use tower::util::ServiceExt;
use tracing::Instrument;

mod connection;
mod in_flight;
mod metrics;
mod upload_drain;

use connection::{ConnectionDrain, ConnectionLifecycle, TrackedConnection};
use upload_drain::{DrainLimits, UploadDrains};

pub const X_FORWARDED_FOR: HeaderName = HeaderName::from_static("x-forwarded-for");

/// Runtime name reported by `/health` and `rivet-engine --runtime-info`.
pub const ENGINE_RUNTIME: &str = "engine";

/// Architecture reported by `/health` and `rivet-engine --runtime-info`. Local RivetKit hosts
/// refuse engines that do not report it, because v2 engines report the same runtime and version.
pub const ENGINE_ARCHITECTURE: &str = "v3";

pub async fn start(ctx: EngineContext) -> Result<()> {
	let Some(_ingress) = ctx.ingress().enter() else {
		return Ok(());
	};
	let envoys = pegboard_envoy::service(&ctx);
	let _shutdown = envoys.shutdown_owner();
	let gateway_websockets = pegboard_gateway::WebSocketDrains::from_config(&ctx);
	let _ws_shutdown = gateway_websockets.shutdown_owner();
	let http_tasks = Arc::new(ctx.env().task_scope());

	let result = ctx
		.ingress()
		.until_cancelled(serve(
			ctx.clone(),
			&envoys,
			&gateway_websockets,
			Arc::downgrade(&http_tasks),
		))
		.await;

	// Signal immediate close before shutting down HTTP tasks so any stalled pre-upgrade HTTP
	// handler releases its WebSocket admission guard immediately, then wait briefly for detached
	// upgraded WebSockets to flush their close frames.
	let early_exit = !matches!(result, Some(Ok(())));
	if early_exit {
		gateway_websockets.signal_immediate_drain();
	}
	http_tasks.shutdown().await;
	if early_exit {
		gateway_websockets.wait_immediate_drain().await;
	}
	// Error paths must also release and join accepted upgrades before storage closes.
	envoys.drain_connections().await;

	result.unwrap_or(Ok(()))?;

	tracing::info!("guard shutdown complete");

	Ok(())
}

#[derive(Clone)]
struct HttpExecutor(Weak<TaskScope>);

impl<F: Future<Output = ()> + Send + 'static> Executor<F> for HttpExecutor {
	fn execute(&self, future: F) {
		if let Some(tasks) = self.0.upgrade() {
			tasks.spawn(future);
		}
	}
}

async fn serve(
	ctx: EngineContext,
	envoys: &pegboard_envoy::Service,
	gateway_websockets: &pegboard_gateway::WebSocketDrains,
	http_tasks: Weak<TaskScope>,
) -> Result<()> {
	// Shared state between all requests
	let proxy_state = ProxyState::new(&ctx);
	let start_waits = pegboard_gateway::start_waits(&ctx);
	let retry_budget = Arc::new(pegboard_gateway::RetryBudget::from_config(&ctx));
	let health = readiness_router(ctx.clone()).route(
		"/health",
		get(|| async {
			Json(serde_json::json!({
				"runtime": ENGINE_RUNTIME,
				"status": "ok",
				"version": env!("CARGO_PKG_VERSION"),
				// Local hosts refuse to reuse an engine without this field, because v2
				// engines report the same runtime and version.
				"architecture": ENGINE_ARCHITECTURE,
			}))
		}),
	);
	let gateway = pegboard_gateway::router_with_services(
		&ctx,
		&start_waits,
		retry_budget.clone(),
		gateway_websockets.clone(),
	);
	let envoy = pegboard_envoy::router(&ctx, envoys);
	let api = rivet_api_public_shim::router_with_retry_budget(&ctx, &start_waits, retry_budget);
	let router = Router::new()
		.merge(with_service(health, Service::Health))
		.merge(with_service(gateway, Service::Gateway))
		.merge(with_service(envoy, Service::Envoy))
		.merge(with_service(api, Service::Api));

	// Set up HTTP server
	let http_addr: std::net::SocketAddr =
		(ctx.config().guard().host(), ctx.config().guard().port()).into();
	let listener = ctx.http_server().bind(http_addr).await?;
	// Upload drains belong to their connections, so they share the connections' task scope.
	let guard_config = ctx.config().guard();
	let upload_drains = UploadDrains::new(
		ctx.env().clock(),
		http_tasks.clone(),
		DrainLimits {
			capacity: guard_config.upload_drains_capacity(),
			timeout: std::time::Duration::from_millis(guard_config.upload_drain_timeout_ms()),
			max_bytes: guard_config.upload_drain_max_bytes(),
		},
	);
	// HTTP/2 streams need the same cancellation and join as their HTTP connections.
	let executor = HttpExecutor(http_tasks);
	let server = hyper_util::server::conn::auto::Builder::new(executor.clone());
	let drain = Arc::new(ConnectionDrain::new());
	let mut shutdown = ctx.shutdown();

	tracing::info!("HTTP server listening on {}", http_addr);

	// Accept connections until we receive a shutdown signal
	let accept: rivet_env::capabilities::http::AcceptConnection = {
		let ctx = ctx.clone();
		let drain = drain.clone();
		Box::new(move |connection, remote_addr| {
			process_connection(
				&ctx,
				&proxy_state,
				&router,
				&upload_drains,
				&server,
				&drain,
				(connection, remote_addr),
				&executor,
			);
		})
	};
	let stopped = Box::pin(async move {
		if let Err(error) = shutdown.recv().await {
			tracing::warn!(%error, "shutdown signal failed; stopping guard");
		}
	});
	listener.serve_connections(accept, stopped).await?;
	tracing::info!(
		open_connections = metrics::OPEN_CONNECTIONS.get(),
		"guard stopped accepting; draining connections"
	);

	// Drain non-upgraded HTTP connections and staggered gateway WebSockets concurrently so both share
	// the shutdown window instead of stacking sequentially.
	let clock = ctx.env().clock();
	let guard_budget_ms = u64::try_from(ctx.config().runtime.guard_shutdown_duration().as_millis())
		.unwrap_or(u64::MAX);
	tokio::join!(
		drain_http_connections(
			&drain,
			clock.as_ref(),
			guard_config.http_drain_timeout_ms().min(guard_budget_ms),
		),
		gateway_websockets.drain(),
	);
	// Envoy connections drain after serve returns.

	Ok(())
}

/// Drains non-upgraded HTTP connections after the listener stops accepting, bounded by
/// `timeout_ms` so a single stalled or idle client connection cannot hang shutdown until the
/// process termination grace expires.
async fn drain_http_connections(
	drain: &ConnectionDrain,
	clock: &dyn rivet_env::Clock,
	timeout_ms: u64,
) {
	let timeout = std::time::Duration::from_millis(timeout_ms);
	match rivet_env::timeout(clock, timeout, drain.drain()).await {
		Ok(()) => {
			tracing::info!(
				open_connections = metrics::OPEN_CONNECTIONS.get(),
				"guard drained its HTTP connections"
			);
		}
		Err(rivet_env::TimeoutError::Elapsed) => {
			tracing::warn!(
				open_connections = metrics::OPEN_CONNECTIONS.get(),
				timeout_ms,
				"guard HTTP graceful shutdown timed out; continuing shutdown"
			);
		}
		Err(rivet_env::TimeoutError::Clock(error)) => {
			tracing::warn!(
				?error,
				open_connections = metrics::OPEN_CONNECTIONS.get(),
				"guard HTTP graceful shutdown clock failed; continuing shutdown"
			);
		}
	}
}

/// Records `service` in each request's `RequestContext` before `router` handles it, so guard's
/// request metrics name the router that served it.
fn with_service(router: Router, service: Service) -> Router {
	router.layer(axum::middleware::map_request(
		move |request: axum::extract::Request| async move {
			if let Some(req_ctx) = request.extensions().get::<RequestContext>() {
				req_ctx.set_service(service);
			}
			request
		},
	))
}

/// Keep liveness independent of replica catch-up: recovery must not cause kubelet restarts.
fn readiness_router(ctx: EngineContext) -> Router {
	Router::new().route(
		"/ready",
		get(move || {
			let ctx = ctx.clone();
			async move {
				let (status, state) = if ctx.is_ready() {
					(hyper::StatusCode::OK, "ok")
				} else {
					(hyper::StatusCode::SERVICE_UNAVAILABLE, "not_ready")
				};
				(status, Json(serde_json::json!({"status": state})))
			}
		}),
	)
}

// Helper function to process regular connections
#[tracing::instrument(skip_all, fields(?remote_addr))]
fn process_connection(
	ctx: &EngineContext,
	proxy_state: &ProxyState,
	router: &Router,
	upload_drains: &Arc<UploadDrains>,
	server: &hyper_util::server::conn::auto::Builder<HttpExecutor>,
	drain: &ConnectionDrain,
	(connection, remote_addr): (rivet_env::capabilities::http::Connection, SocketAddr),
	executor: &HttpExecutor,
) {
	if ctx.config().guard().tcp_nodelay()
		&& let Err(err) = connection.set_nodelay(true)
	{
		tracing::debug!(?err, "failed to enable tcp nodelay");
	}

	let lifecycle = Arc::new(ConnectionLifecycle::default());
	let io = hyper_util::rt::TokioIo::new(TrackedConnection::new(connection, lifecycle.clone()));
	let connection_lifecycle = lifecycle.clone();
	let client_disconnect_token = CancellationToken::new();

	// Using service_fn to convert our function into a hyper service
	let service = {
		let ctx = ctx.clone();
		let proxy_state = proxy_state.clone();
		let router = router.clone();
		let upload_drains = upload_drains.clone();
		let client_disconnect_token = client_disconnect_token.clone();

		service_fn(move |req| {
			let ctx = ctx.clone();
			let proxy_state = proxy_state.clone();
			let router = router.clone();
			let upload_drains = upload_drains.clone();
			let client_disconnect_token = client_disconnect_token.clone();
			let lifecycle = lifecycle.clone();

			async move {
				serve_request(
					ctx,
					proxy_state,
					router,
					upload_drains,
					remote_addr,
					client_disconnect_token,
					lifecycle,
					req,
				)
				.await
			}
		})
	};

	let conn = server
		.serve_connection_with_upgrades(io, service)
		.into_owned();
	let watcher = drain.watcher();

	let disconnected = client_disconnect_token.drop_guard();
	executor.execute(
		async move {
			let _disconnected = disconnected;
			let served =
				connection::serve_until_drained(conn, watcher, &connection_lifecycle).await;
			if let Err(err) = served {
				metrics::CONNECTION_ERRORS_TOTAL
					.with_label_values(&[connection::error_label(err.as_ref())])
					.inc();
				tracing::warn!("HTTP connection error: {}", err);
			}

			tracing::debug!("HTTP connection dropped: {}", remote_addr);
		}
		.instrument(tracing::debug_span!(parent: None, "process_connection_task")),
	);
}

async fn serve_request(
	ctx: EngineContext,
	proxy_state: ProxyState,
	router: Router,
	upload_drains: Arc<UploadDrains>,
	remote_addr: SocketAddr,
	client_disconnect_token: CancellationToken,
	lifecycle: Arc<ConnectionLifecycle>,
	mut req: Request<Incoming>,
) -> Result<Response<ResponseBody>> {
	#[allow(clippy::disallowed_methods, reason = "metrics use real time")]
	let start_time = std::time::Instant::now();
	let ray_id = ctx.env().rng("guard.ray-id").id_v1(ctx.config().dc_label());

	// Extract IP address from X-Forwarded-For header or fall back to remote_addr
	let client_ip = req
		.headers()
		.get(X_FORWARDED_FOR)
		.and_then(|h| h.to_str().ok())
		.and_then(|forwarded| {
			// X-Forwarded-For can be a comma-separated list, take the first IP
			forwarded.split(',').next().map(|s| s.trim())
		})
		.and_then(|ip_str| ip_str.parse::<std::net::IpAddr>().ok())
		.unwrap_or_else(|| remote_addr.ip());
	let is_websocket = hyper_tungstenite::is_upgrade_request(&req);
	let kind = if is_websocket {
		"websocket_upgrade"
	} else {
		"http"
	};
	let awaiting_response = in_flight::AwaitingResponse::start(kind);
	// The connection's graceful shutdown waits for this handshake, so a drain cannot add
	// `close` to the `Connection` header of its `101`.
	let handshake = if is_websocket {
		Some(lifecycle.begin_upgrade_handshake())
	} else {
		None
	};

	let req_ctx = RequestContext::new(
		proxy_state,
		remote_addr,
		ray_id,
		req.uri().clone(),
		req.method().clone(),
		req.headers().clone(),
		is_websocket,
		client_ip,
		start_time,
		client_disconnect_token,
	);
	req.extensions_mut().insert(req_ctx.clone());
	let pending = PendingRequest {
		kind,
		req_ctx: req_ctx.clone(),
		answered: false,
	};

	// Route request. A body the router leaves unread is drained after the response.
	let Ok(mut res) = router.oneshot(upload_drains.wrap(req)).await;
	pending.answered();
	let streaming = awaiting_response.answered();

	// Clients report the ray id with their errors so a failed request can be traced.
	match HeaderValue::from_str(&ray_id.to_string()) {
		Ok(value) => {
			res.headers_mut().insert(X_RIVET_RAY_ID, value);
		}
		Err(error) => {
			tracing::warn!(?error, %ray_id, "ray id is not a valid header value");
		}
	}

	metrics::REQUEST_SECONDS
		.with_label_values(&[kind])
		.observe(start_time.elapsed().as_secs_f64());

	// Record the response, and keep the request counted as streaming until its body ends.
	let service = service_label(&req_ctx);
	let source = res
		.extensions()
		.get::<ResponseSource>()
		.map_or("engine", |source| source.label());
	let status = res.status();
	metrics::REQUESTS_TOTAL
		.with_label_values(&[kind, service, source, status.as_str()])
		.inc();
	if let Some(rejected) = res.extensions().get::<WebSocketRejected>() {
		metrics::WEBSOCKET_REJECTIONS_TOTAL
			.with_label_values(&[service, &rejected.close_code.to_string()])
			.inc();
	}
	if status == hyper::StatusCode::SWITCHING_PROTOCOLS {
		lifecycle.mark_upgraded(req_ctx.service());
	}
	// A `101` keeps the handshake in flight until hyper has written it; any other answer
	// settles it now, because a `Connection: close` on a refusal is harmless.
	if let Some(handshake) = handshake
		&& status == hyper::StatusCode::SWITCHING_PROTOCOLS
	{
		handshake.switched();
	}

	Ok(res.map(|body| {
		ResponseBody::Axum(body).with_outcome(move |outcome| {
			let _streaming = streaming;
			let result = match outcome {
				BodyOutcome::Complete => "complete",
				BodyOutcome::Error => "error",
				BodyOutcome::Dropped => "dropped",
			};
			metrics::RESPONSES_TOTAL
				.with_label_values(&[service, source, result])
				.inc();
		})
	}))
}

/// The `service` label for a request, `none` when no router matched it.
fn service_label(req_ctx: &RequestContext) -> &'static str {
	req_ctx.service().map_or("none", Service::label)
}

/// Counts a request as abandoned when its future is dropped before the router answered,
/// which happens when the client disconnects or the process stops.
struct PendingRequest {
	kind: &'static str,
	req_ctx: RequestContext,
	answered: bool,
}

impl PendingRequest {
	fn answered(mut self) {
		self.answered = true;
	}
}

impl Drop for PendingRequest {
	fn drop(&mut self) {
		if !self.answered {
			metrics::REQUESTS_ABANDONED_TOTAL
				.with_label_values(&[self.kind, service_label(&self.req_ctx)])
				.inc();
		}
	}
}
