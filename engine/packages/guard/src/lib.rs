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
use rivet_guard_core::{ProxyState, RequestContext, ResponseBody, X_RIVET_RAY_ID};
use rivet_util::rng::RngStreamIdExt;
use std::{
	future::Future,
	net::SocketAddr,
	sync::{Arc, Weak},
};
use tokio_util::sync::CancellationToken;
use tower::util::ServiceExt;
use tracing::Instrument;

mod metrics;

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
	let http_tasks = Arc::new(ctx.env().task_scope());
	let result = ctx
		.ingress()
		.until_cancelled(serve(ctx.clone(), &envoys, Arc::downgrade(&http_tasks)))
		.await;
	http_tasks.shutdown().await;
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
	http_tasks: Weak<TaskScope>,
) -> Result<()> {
	// Shared state between all requests
	let proxy_state = ProxyState::new(&ctx);
	let start_waits = pegboard_gateway::start_waits(&ctx);
	// Reading an upload the actor no longer wants can outlast its response; guard's HTTP scope
	// owns those reads, so shutdown cancels and joins them.
	let upload_drains = pegboard_gateway::UploadDrains::new(http_tasks.clone());
	let retry_budget = Arc::new(pegboard_gateway::RetryBudget::from_config(&ctx));
	let router = Router::new()
		.merge(readiness_router(ctx.clone()))
		.route(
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
		)
		.merge(pegboard_gateway::router_with_retry_budget(
			&ctx,
			&start_waits,
			retry_budget.clone(),
		))
		.merge(pegboard_envoy::router(&ctx, envoys))
		.merge(rivet_api_public_shim::router_with_retry_budget(
			&ctx,
			&start_waits,
			retry_budget,
		))
		.layer(axum::Extension(upload_drains));

	// Set up HTTP server
	let http_addr: std::net::SocketAddr =
		(ctx.config().guard().host(), ctx.config().guard().port()).into();
	let listener = ctx.http_server().bind(http_addr).await?;
	// HTTP/2 streams need the same cancellation and join as their HTTP connections.
	let executor = HttpExecutor(http_tasks);
	let server = hyper_util::server::conn::auto::Builder::new(executor.clone());
	let graceful = Arc::new(hyper_util::server::graceful::GracefulShutdown::new());
	let mut shutdown = ctx.shutdown();

	tracing::info!("HTTP server listening on {}", http_addr);

	// Accept connections until we receive a shutdown signal
	let accept: rivet_env::capabilities::http::AcceptConnection = {
		let ctx = ctx.clone();
		let graceful = graceful.clone();
		Box::new(move |connection, remote_addr| {
			process_connection(
				&ctx,
				&proxy_state,
				&router,
				&server,
				&graceful,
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

	// The listener dropped its handle to the connection watcher when it stopped.
	match Arc::try_unwrap(graceful) {
		Ok(graceful) => graceful.shutdown().await,
		Err(_) => {
			tracing::warn!("guard connections still referenced at shutdown; not draining them")
		}
	}

	Ok(())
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
	server: &hyper_util::server::conn::auto::Builder<HttpExecutor>,
	graceful: &hyper_util::server::graceful::GracefulShutdown,
	(connection, remote_addr): (rivet_env::capabilities::http::Connection, SocketAddr),
	executor: &HttpExecutor,
) {
	if ctx.config().guard().tcp_nodelay()
		&& let Err(err) = connection.set_nodelay(true)
	{
		tracing::debug!(?err, "failed to enable tcp nodelay");
	}

	let io = hyper_util::rt::TokioIo::new(connection);
	let client_disconnect_token = CancellationToken::new();

	// Using service_fn to convert our function into a hyper service
	let service = {
		let ctx = ctx.clone();
		let proxy_state = proxy_state.clone();
		let router = router.clone();
		let client_disconnect_token = client_disconnect_token.clone();

		service_fn(move |req| {
			let ctx = ctx.clone();
			let proxy_state = proxy_state.clone();
			let router = router.clone();
			let client_disconnect_token = client_disconnect_token.clone();

			async move {
				serve_request(
					ctx,
					proxy_state,
					router,
					remote_addr,
					client_disconnect_token,
					req,
				)
				.await
			}
		})
	};

	// Serve the connection with graceful shutdown support
	let conn = server.serve_connection_with_upgrades(io, service);
	let conn = graceful.watch(conn.into_owned());

	let disconnected = client_disconnect_token.drop_guard();
	executor.execute(
		async move {
			let _disconnected = disconnected;
			if let Err(err) = conn.await {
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
	remote_addr: SocketAddr,
	client_disconnect_token: CancellationToken,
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
	req.extensions_mut().insert(req_ctx);

	// Route request
	let Ok(mut res) = router.oneshot(req).await;

	// Clients report the ray id with their errors so a failed request can be traced.
	match HeaderValue::from_str(&ray_id.to_string()) {
		Ok(value) => {
			res.headers_mut().insert(X_RIVET_RAY_ID, value);
		}
		Err(error) => {
			tracing::warn!(?error, %ray_id, "ray id is not a valid header value");
		}
	}

	let kind = if is_websocket {
		"websocket_upgrade"
	} else {
		"http"
	};
	metrics::REQUEST_SECONDS
		.with_label_values(&[kind])
		.observe(start_time.elapsed().as_secs_f64());

	Ok(res.map(ResponseBody::Axum))
}
