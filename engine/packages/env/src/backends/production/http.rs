//! Production peer HTTP execution over hyper and reqwest, and Tokio/Axum socket listeners.

#![allow(
	clippy::disallowed_types,
	reason = "this production adapter owns TCP listeners and streams"
)]

use crate::capabilities::http::{
	AcceptConnection, Connection, HttpBody, HttpClient, HttpFuture, HttpListener, HttpServer,
	PeerLane, PeerRoute, Request, RequestNotSent, Response, ResponseTooLarge, ShutdownFuture,
};
use anyhow::Result;
use bytes::Bytes;
use futures_util::{StreamExt, future::BoxFuture};
use http_body_util::{BodyDataStream, BodyExt, StreamBody, combinators::UnsyncBoxBody};
use hyper::body::Frame;
use hyper_util::{
	client::legacy::{Client, connect::HttpConnector},
	rt::{TokioExecutor, TokioTimer},
};
use rivet_metrics::GaugeGuardExt;
use std::{
	net::SocketAddr,
	task::{Context, Poll},
	time::Duration,
};

lazy_static::lazy_static! {
	static ref SERVER_CONNECTIONS: rivet_metrics::prometheus::IntGauge =
		rivet_metrics::prometheus::register_int_gauge_with_registry!(
			rivet_metrics::prometheus::Opts::new(
				"http_server_connections",
				"Live HTTP connections this process's server holds open. Each peer keeps a few per lane, so a sudden drop means connections were reset.",
			),
			*rivet_metrics::REGISTRY
		)
		.unwrap();
	static ref PEER_CONNECTIONS_OPENED: rivet_metrics::prometheus::IntCounterVec =
		rivet_metrics::prometheus::register_int_counter_vec_with_registry!(
			rivet_metrics::prometheus::Opts::new(
				"http_peer_connections_opened_total",
				"Peer HTTP/2 connections opened. Each stays open while it is used, so a steady rise means connections are failing and being replaced.",
			),
			&["lane"],
			*rivet_metrics::REGISTRY
		)
		.unwrap();
	static ref SERVER_CONNECTIONS_CAPACITY: rivet_metrics::prometheus::IntGauge =
		rivet_metrics::prometheus::register_int_gauge_with_registry!(
			rivet_metrics::prometheus::Opts::new(
				"http_server_connections_capacity",
				"Configured maximum live HTTP connections across active listeners.",
			),
			*rivet_metrics::REGISTRY
		).unwrap();
	static ref SERVER_CONNECTIONS_REJECTED: rivet_metrics::prometheus::IntCounter =
		rivet_metrics::prometheus::register_int_counter_with_registry!(
			rivet_metrics::prometheus::Opts::new(
				"http_server_connections_rejected_total",
				"TCP connections closed at accept because the server connection cap was full.",
			),
			*rivet_metrics::REGISTRY
		).unwrap();
}

/// Peer connection sets. Each peer client keeps one HTTP/2 connection per peer, so a set of N
/// clients gives N connections to every peer with no custom pool.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerTransport {
	pub request_connections: usize,
	pub stream_connections: usize,
	pub request_connection_window_bytes: u32,
	pub request_stream_window_bytes: u32,
	pub stream_connection_window_bytes: u32,
	pub stream_stream_window_bytes: u32,
	/// How long a peer client waits for a TCP connection to a peer.
	pub connect_timeout: Duration,
	pub keep_alive_interval: Duration,
	pub keep_alive_timeout: Duration,
	/// Defaults to `PEER_MAX_CONCURRENT_RESET_STREAMS`.
	pub max_concurrent_reset_streams: usize,
	/// Defaults to `PEER_MAX_LOCAL_ERROR_RESET_STREAMS`.
	pub max_local_error_reset_streams: usize,
}

impl Default for PeerTransport {
	fn default() -> Self {
		Self {
			request_connections: 4,
			stream_connections: 2,
			request_connection_window_bytes: 16 * 1024 * 1024,
			request_stream_window_bytes: 4 * 1024 * 1024,
			stream_connection_window_bytes: PEER_CONNECTION_WINDOW_BYTES,
			stream_stream_window_bytes: 1024 * 1024,
			connect_timeout: PEER_CONNECT_TIMEOUT,
			keep_alive_interval: PEER_KEEP_ALIVE_INTERVAL,
			keep_alive_timeout: PEER_KEEP_ALIVE_TIMEOUT,
			max_concurrent_reset_streams: PEER_MAX_CONCURRENT_RESET_STREAMS,
			max_local_error_reset_streams: PEER_MAX_LOCAL_ERROR_RESET_STREAMS,
		}
	}
}

/// Settings of the peer HTTP server, which serves every request and stream from other workers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerServer {
	/// TCP connections the server holds at once; it closes further connections at accept.
	pub connection_capacity: usize,
	pub keep_alive_interval: Duration,
	pub keep_alive_timeout: Duration,
	/// Defaults to `PEER_MAX_PENDING_ACCEPT_RESET_STREAMS`.
	pub max_pending_accept_reset_streams: usize,
	/// Defaults to `PEER_MAX_LOCAL_ERROR_RESET_STREAMS`.
	pub max_local_error_reset_streams: usize,
	/// Defaults to `PEER_CONNECTION_WINDOW_BYTES`.
	pub connection_window_bytes: u32,
	/// Defaults to `PEER_STREAM_WINDOW_BYTES`.
	pub stream_window_bytes: u32,
}

impl Default for PeerServer {
	fn default() -> Self {
		Self {
			connection_capacity: 8192,
			keep_alive_interval: PEER_KEEP_ALIVE_INTERVAL,
			keep_alive_timeout: PEER_KEEP_ALIVE_TIMEOUT,
			max_pending_accept_reset_streams: PEER_MAX_PENDING_ACCEPT_RESET_STREAMS,
			max_local_error_reset_streams: PEER_MAX_LOCAL_ERROR_RESET_STREAMS,
			connection_window_bytes: PEER_CONNECTION_WINDOW_BYTES,
			stream_window_bytes: PEER_STREAM_WINDOW_BYTES,
		}
	}
}

/// A peer HTTP/2 client: one connection to each peer, shared by every stream to it.
type PeerClient = Client<PeerConnector, UnsyncBoxBody<Bytes, anyhow::Error>>;

pub struct PeerHttpClient {
	buffered: reqwest::Client,
	user_agent: http::HeaderValue,
	/// Connections for unary requests, chosen by the route key.
	requests: Vec<PeerClient>,
	/// Connections for long-lived streams, chosen by the route key.
	streams: Vec<PeerClient>,
}

impl PeerHttpClient {
	/// Trusted peer HTTP with no redirects or ambient request/read deadline.
	/// Build here rather than accepting preconfigured clients whose hidden timeouts
	/// can race the caller's injected clock. The caller must bound execute through Env.
	pub fn for_peers(user_agent: &str) -> Result<Self> {
		Self::for_peers_with(user_agent, &PeerTransport::default())
	}

	/// [`PeerHttpClient::for_peers`] with explicit connection sets.
	pub fn for_peers_with(user_agent: &str, transport: &PeerTransport) -> Result<Self> {
		anyhow::ensure!(
			transport.request_connections > 0 && transport.stream_connections > 0,
			"peer connection sets must not be empty"
		);
		let requests = (0..transport.request_connections)
			.map(|_| {
				peer_client(
					PeerLane::Request,
					transport,
					transport.request_connection_window_bytes,
					transport.request_stream_window_bytes,
				)
			})
			.collect::<Vec<_>>();
		let streams = (0..transport.stream_connections)
			.map(|_| {
				peer_client(
					PeerLane::Stream,
					transport,
					transport.stream_connection_window_bytes,
					transport.stream_stream_window_bytes,
				)
			})
			.collect::<Vec<_>>();
		Ok(Self {
			buffered: reqwest::Client::builder()
				.user_agent(user_agent)
				.redirect(reqwest::redirect::Policy::none())
				.build()?,
			user_agent: http::HeaderValue::from_str(user_agent)?,
			requests,
			streams,
		})
	}

	/// The client a streaming request uses. A request without a route takes the first
	/// stream connection.
	fn streaming(&self, route: Option<&PeerRoute>) -> &PeerClient {
		let (clients, key) = match route {
			Some(PeerRoute {
				lane: PeerLane::Request,
				key,
			}) => (&self.requests, *key),
			Some(PeerRoute {
				lane: PeerLane::Stream,
				key,
			}) => (&self.streams, *key),
			None => (&self.streams, 0),
		};
		&clients[(key % clients.len() as u64) as usize]
	}
}

/// How long a peer client waits for a TCP connection to a peer.
const PEER_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// How often both ends of an idle peer connection send an HTTP/2 keepalive ping.
const PEER_KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(30);

/// How long a keepalive ping waits for its acknowledgement before the connection is closed.
const PEER_KEEP_ALIVE_TIMEOUT: Duration = Duration::from_secs(10);

/// Locally reset streams a peer client remembers, so DATA a peer sent before it saw the reset is
/// ignored.
///
/// A caller that drops a stream while the peer is still sending makes h2 reset it, and the
/// frames already in flight arrive afterwards. h2 ignores them while it remembers the stream,
/// which is for a few seconds and only for this many of the latest resets. Past that, each late
/// frame makes h2 send a STREAM_CLOSED reset of its own, counted toward
/// [`PEER_MAX_LOCAL_ERROR_RESET_STREAMS`] for the connection's whole life. One connection
/// carries every stream between two workers, so if a burst of cancellations, as when clients
/// abandon gateway tunnels, outran this memory, those late frames would keep counting toward
/// the limit until h2 closed the connection with GOAWAY and failed every stream on it. Set
/// explicitly because h2's default depends on its version and the connection's settings.
const PEER_MAX_CONCURRENT_RESET_STREAMS: usize = 8_192;

/// One peer HTTP/2 client, which keeps a single connection to each peer.
fn peer_client(
	lane: PeerLane,
	transport: &PeerTransport,
	connection_window_bytes: u32,
	stream_window_bytes: u32,
) -> PeerClient {
	let mut http = HttpConnector::new();
	// A blackholed peer would otherwise hold a connection attempt for the kernel's SYN retry
	// budget, about two minutes.
	http.set_connect_timeout(Some(transport.connect_timeout));
	// Peer streams carry small packets, which Nagle's algorithm would hold for an ACK.
	http.set_nodelay(true);

	Client::builder(TokioExecutor::new())
		.timer(TokioTimer::new())
		.pool_timer(TokioTimer::new())
		.http2_only(true)
		.http2_keep_alive_interval(transport.keep_alive_interval)
		.http2_keep_alive_timeout(transport.keep_alive_timeout)
		.http2_initial_connection_window_size(connection_window_bytes)
		.http2_initial_stream_window_size(stream_window_bytes)
		.http2_max_concurrent_reset_streams(transport.max_concurrent_reset_streams)
		.http2_max_local_error_reset_streams(transport.max_local_error_reset_streams)
		.build(PeerConnector { http, lane })
}

/// Opens peer TCP connections and counts each in `http_peer_connections_opened_total`.
#[derive(Clone)]
struct PeerConnector {
	http: HttpConnector,
	lane: PeerLane,
}

impl tower::Service<http::Uri> for PeerConnector {
	type Response = <HttpConnector as tower::Service<http::Uri>>::Response;
	type Error = <HttpConnector as tower::Service<http::Uri>>::Error;
	type Future = BoxFuture<'static, Result<Self::Response, Self::Error>>;

	fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
		self.http.poll_ready(cx)
	}

	fn call(&mut self, uri: http::Uri) -> Self::Future {
		let lane = self.lane;
		let connecting = self.http.call(uri);
		Box::pin(async move {
			let connection = connecting.await?;
			PEER_CONNECTIONS_OPENED
				.with_label_values(&[lane.as_str()])
				.inc();
			Ok(connection)
		})
	}
}

impl HttpClient for PeerHttpClient {
	fn execute_stream(&self, request: Request<HttpBody>) -> HttpFuture<'_, Response<HttpBody>> {
		Box::pin(async move {
			let client = self.streaming(request.extensions().get::<PeerRoute>());
			let mut request = request.map(|body| {
				StreamBody::new(body.map(|chunk| chunk.map(Frame::data))).boxed_unsync()
			});
			request
				.headers_mut()
				.entry(http::header::USER_AGENT)
				.or_insert_with(|| self.user_agent.clone());

			let response = client.request(request).await.map_err(|error| {
				if error.is_connect() {
					anyhow::Error::from(error).context(RequestNotSent)
				} else {
					error.into()
				}
			})?;
			anyhow::ensure!(
				response.version() == http::Version::HTTP_2,
				"streaming requires HTTP/2"
			);

			let response = response.map(|body| {
				BodyDataStream::new(body)
					.map(|chunk| chunk.map_err(anyhow::Error::from))
					.boxed()
			});
			Ok(response)
		})
	}

	fn execute(
		&self,
		request: Request<Bytes>,
		max_response_bytes: usize,
	) -> HttpFuture<'_, Response<Bytes>> {
		Box::pin(async move {
			let mut request = reqwest::Request::try_from(request)?;
			// Clear any reqwest timeout extension carried by an interoperable HTTP request.
			*request.timeout_mut() = None;
			let mut response = self.buffered.execute(request).await?;
			let status = response.status();
			let mut builder = Response::builder()
				.status(status)
				.version(response.version());
			*builder.headers_mut().expect("valid HTTP response builder") =
				response.headers().clone();
			// Callers classify protocol failures by status, without waiting for an error body.
			if !status.is_success() {
				return Ok(builder.body(Bytes::new())?);
			}
			let mut body = Vec::new();
			while let Some(chunk) = response.chunk().await? {
				if body.len().saturating_add(chunk.len()) > max_response_bytes {
					return Err(ResponseTooLarge.into());
				}
				body.extend_from_slice(&chunk);
			}
			Ok(builder.body(Bytes::from(body))?)
		})
	}
}

pub struct AxumServer;

/// An HTTP listener with configured peer server settings.
pub struct BoundedAxumServer {
	settings: PeerServer,
}

impl AxumServer {
	pub fn with_settings(settings: PeerServer) -> BoundedAxumServer {
		BoundedAxumServer { settings }
	}
}

struct Listener(tokio::net::TcpListener, PeerServer);

impl HttpServer for AxumServer {
	fn bind(&self, address: SocketAddr) -> HttpFuture<'_, Box<dyn HttpListener>> {
		Box::pin(async move {
			let listener = tokio::net::TcpListener::bind(address).await?;
			Ok(Box::new(Listener(listener, PeerServer::default())) as Box<dyn HttpListener>)
		})
	}
}

impl HttpServer for BoundedAxumServer {
	fn bind(&self, address: SocketAddr) -> HttpFuture<'_, Box<dyn HttpListener>> {
		let settings = self.settings.clone();
		Box::pin(async move {
			let listener = tokio::net::TcpListener::bind(address).await?;
			Ok(Box::new(Listener(listener, settings)) as Box<dyn HttpListener>)
		})
	}
}

impl HttpListener for Listener {
	fn local_addr(&self) -> Result<SocketAddr> {
		Ok(self.0.local_addr()?)
	}

	fn serve(
		self: Box<Self>,
		router: axum::Router,
		shutdown: ShutdownFuture,
	) -> HttpFuture<'static, ()> {
		Box::pin(serve(self.0, router, shutdown, self.1))
	}

	fn serve_connections(
		self: Box<Self>,
		mut accept: AcceptConnection,
		mut shutdown: ShutdownFuture,
	) -> HttpFuture<'static, ()> {
		let listener = self.0;
		Box::pin(async move {
			loop {
				crate::select_biased!("stop accepting at shutdown",
					_ = &mut shutdown => break,
					accepted = listener.accept() => match accepted {
						Ok((stream, remote)) => accept(Connection::tcp(stream), remote),
						Err(error) => {
							tracing::debug!(?error, "HTTP listener accept failed");
							tokio::time::sleep(Duration::from_secs(1)).await;
						}
					},
				);
			}
			Ok(())
		})
	}
}

/// Remote stream resets the peer server tolerates before the stream is accepted.
///
/// When a UPS caller's deadline passes, it drops the request and the client cancels the
/// stream with RST_STREAM. Under load the server often has not accepted that stream
/// yet. hyper's default limit of 20 such resets guards public servers against rapid
/// reset attacks, but here it closed the whole peer connection with ENHANCE_YOUR_CALM.
/// Every request multiplexed on that connection then failed at once, so one burst of
/// deadlines between two workers failed all their other traffic. Peers are trusted
/// workers, so the limit only needs to stop a runaway peer: 65,536 is above the
/// streams one connection carries during a burst of actor starts.
const PEER_MAX_PENDING_ACCEPT_RESET_STREAMS: usize = 65_536;

/// Stream resets a peer client or server may send for peer errors on one connection, counted
/// for the connection's whole life.
///
/// When this limit is reached, h2 also closes the connection with ENHANCE_YOUR_CALM. It
/// uses the same value as the pending accept limit, for the same reason.
const PEER_MAX_LOCAL_ERROR_RESET_STREAMS: usize = 65_536;

/// Receive window of one peer HTTP/2 connection, for both the server and the client.
///
/// h2 closes a connection with ENHANCE_YOUR_CALM (`too_many_data_frames`) once the small
/// DATA frames buffered but not yet read across all its streams exceed half this window.
/// Each frame under 256 bytes costs `256 - len` of that budget, so it is reached long
/// before flow control would pause the sender. UPS stream packets are small, and one
/// connection carries every stream between two workers, including thousands of held
/// gateway tunnels whose readers lag during a burst of actor starts. With the 1 MiB server
/// default, about 3,000 unread packets closed the connection and failed every stream on
/// it. This window allows about 100,000 unread small packets per connection, while UPS
/// stream and class caps still bound what is buffered.
const PEER_CONNECTION_WINDOW_BYTES: u32 = 32 * 1024 * 1024;

/// Receive window of one stream on the peer server.
///
/// A peer channel carries every unary request from one caller over a single stream, so with
/// hyper's 1 MiB default a large request crawls at about 1 MiB per round trip and holds the
/// requests queued behind it. This matches the default stream window callers use for replies.
/// The connection window above still bounds what one connection buffers across its streams.
const PEER_STREAM_WINDOW_BYTES: u32 = 4 * 1024 * 1024;

async fn serve(
	listener: tokio::net::TcpListener,
	router: axum::Router,
	mut shutdown: ShutdownFuture,
	settings: PeerServer,
) -> Result<()> {
	use hyper_util::{
		rt::{TokioExecutor, TokioIo, TokioTimer},
		server::{conn::auto::Builder, graceful::GracefulShutdown},
		service::TowerToHyperService,
	};

	let mut builder = Builder::new(TokioExecutor::new());
	// Peers may keep application streams idle forever. Probe from both ends so a
	// partitioned client cannot leave an idle server response alive indefinitely.
	builder
		.http2()
		.timer(TokioTimer::new())
		.keep_alive_interval(settings.keep_alive_interval)
		.keep_alive_timeout(settings.keep_alive_timeout)
		// UPS bounds incoming/outgoing operations and rejects excess work at admission.
		// A second, smaller H2 stream limit silently queues dependency RPCs behind
		// long-lived waits on the same peer connection, preventing those waits from
		// completing. Let application admission see each request instead.
		.max_concurrent_streams(None)
		// Stream reset limits and the connection window keep h2's abuse guards from
		// closing a peer connection that every request between two workers shares.
		.max_pending_accept_reset_streams(settings.max_pending_accept_reset_streams)
		.max_local_error_reset_streams(settings.max_local_error_reset_streams)
		.initial_connection_window_size(settings.connection_window_bytes)
		.initial_stream_window_size(settings.stream_window_bytes);
	let graceful = GracefulShutdown::new();
	let capacity = settings.connection_capacity;
	let mut connections = tokio::task::JoinSet::new();
	let slots = std::sync::Arc::new(tokio::sync::Semaphore::new(capacity));
	let _capacity = SERVER_CONNECTIONS_CAPACITY.add_guard(capacity as i64);
	let mut warned_full = false;

	loop {
		crate::select_biased!("stop accepting before draining completed connections",
			_ = &mut shutdown => break,
			_ = crate::tokio::when(!connections.is_empty(), connections.join_next()) => {},
			accepted = listener.accept() => {
				let (stream, _) = match accepted {
					Ok(accepted) => accepted,
					Err(error) => {
						tracing::warn!(?error, "HTTP listener accept failed");
						tokio::time::sleep(Duration::from_secs(1)).await;
						continue;
					}
				};
				let slot = match slots.clone().try_acquire_owned() {
					Ok(slot) => {
						warned_full = false;
						slot
					}
					Err(_) => {
						SERVER_CONNECTIONS_REJECTED.inc();
						if !warned_full {
							tracing::warn!(capacity, "HTTP server connection capacity reached");
							warned_full = true;
						}
						continue;
					}
				};
				// Upgraded Envoy sockets carry latency-sensitive bidirectional RPC.
				// Nagle can coalesce requests separated by tens of milliseconds,
				// making independent handlers arrive as a batch at the runtime.
				stream.set_nodelay(true)?;
				let connection = builder.serve_connection_with_upgrades(
					TokioIo::new(stream), TowerToHyperService::new(router.clone())
				).into_owned();
				let connection = graceful.watch(connection);
				let live = SERVER_CONNECTIONS.inc_guard();
				connections.spawn(async move {
					let _slot = slot;
					let _live = live;
					if let Err(error) = connection.await {
						tracing::debug!(?error, "HTTP connection closed");
					}
				});
			},
		);
	}

	drop(listener);
	graceful.shutdown().await;
	while connections.join_next().await.is_some() {}
	Ok(())
}
