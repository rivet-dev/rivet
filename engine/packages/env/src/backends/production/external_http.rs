//! Production reqwest and `tokio-tungstenite` clients for HTTP and WebSocket servers outside the
//! cluster, sharing a [`CachedDnsResolver`] to prevent reconnect storms from exhausting Tokio's
//! blocking thread pool.

use super::dns::{CachedDnsResolver, DnsCacheConfig, RotatedIps};
use crate::capabilities::{
	http::{
		ClientWebSocket, DestinationPolicy, DestinationRefused, ExternalHttpClient, HttpBody,
		HttpFuture, Request, Response, WebSocketSink, WebSocketStream,
	},
	websocket::{CloseFrame, Message},
};
use anyhow::{Context, Result, bail};
use futures_util::{SinkExt, StreamExt, stream::FuturesUnordered};
use std::{future::Future, net::SocketAddr, sync::Arc, time::Duration};
use tokio_tungstenite::tungstenite::{
	self, client::IntoClientRequest, protocol::frame::coding::CloseCode,
};

/// How long a connection attempt to an external server may take unless the constructor names
/// another limit. The caller's deadline still bounds the whole request.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// RFC 8305 section 5 Connection Attempt Delay between staggered parallel TCP connect attempts
/// when a hostname resolves to multiple addresses (dual-stack or headless endpoints).
const HAPPY_EYEBALLS_DELAY: Duration = Duration::from_millis(250);

/// Handshake headers the WebSocket adapter writes itself. `host` is not one of them: the
/// adapter writes it from the URI, and a caller's `host` replaces that (see `connect_websocket`).
const WEBSOCKET_HANDSHAKE_HEADERS: [&str; 5] = [
	"connection",
	"upgrade",
	"sec-websocket-version",
	"sec-websocket-key",
	"sec-websocket-extensions",
];

/// [`ExternalHttpClient`] for URLs from operator config, which it reaches wherever they point,
/// through the proxy the `HTTP_PROXY`, `HTTPS_PROXY` or `ALL_PROXY` variables name, if any.
pub struct ExternalReqwestClient {
	client: reqwest::Client,
	resolver: Arc<CachedDnsResolver>,
	connect_timeout: Duration,
}

impl ExternalReqwestClient {
	/// A client with no redirects and no request or read timeout. HTTP/2 is used only when TLS
	/// negotiates it.
	pub fn new(user_agent: &str) -> Result<Self> {
		Self::with_options(user_agent, CONNECT_TIMEOUT, DnsCacheConfig::default())
	}

	/// [`ExternalReqwestClient::new`] with an explicit connection attempt limit.
	pub fn with_connect_timeout(user_agent: &str, connect_timeout: Duration) -> Result<Self> {
		Self::with_options(user_agent, connect_timeout, DnsCacheConfig::default())
	}

	pub fn with_dns_config(user_agent: &str, dns_config: DnsCacheConfig) -> Result<Self> {
		Self::with_options(user_agent, CONNECT_TIMEOUT, dns_config)
	}

	pub fn with_options(
		user_agent: &str,
		connect_timeout: Duration,
		dns_config: DnsCacheConfig,
	) -> Result<Self> {
		Self::with_resolver_and_timeout(
			user_agent,
			connect_timeout,
			Arc::new(CachedDnsResolver::with_config(dns_config)),
		)
	}

	fn with_resolver_and_timeout(
		user_agent: &str,
		connect_timeout: Duration,
		resolver: Arc<CachedDnsResolver>,
	) -> Result<Self> {
		let client = reqwest::Client::builder()
			.user_agent(user_agent)
			.redirect(reqwest::redirect::Policy::none())
			.connect_timeout(connect_timeout)
			.dns_resolver(resolver.clone())
			.build()?;
		Ok(Self {
			client,
			resolver,
			connect_timeout,
		})
	}
}

impl ExternalHttpClient for ExternalReqwestClient {
	fn execute(&self, request: Request<HttpBody>) -> HttpFuture<'_, Response<HttpBody>> {
		Box::pin(send(&self.client, request))
	}

	fn connect_websocket(&self, request: Request<()>) -> HttpFuture<'_, ClientWebSocket> {
		Box::pin(async move {
			let (parts, ()) = request.into_parts();
			let uri = websocket_uri(&parts.uri)?;
			let (host, port) = websocket_host_port(&uri)?;
			let ips = self.resolver.resolve_ips_rotated(&host).await?;
			let mut handshake = uri.into_client_request()?;
			for (name, value) in &parts.headers {
				if WEBSOCKET_HANDSHAKE_HEADERS.contains(&name.as_str()) {
					continue;
				}
				if name == http::header::HOST {
					// Replaces the host `into_client_request` wrote from the URI. Appending would
					// send the URI's: tungstenite writes only the first `Host` and drops the rest.
					// The connection still goes to the URI's host.
					handshake.headers_mut().insert(name.clone(), value.clone());
				} else {
					handshake.headers_mut().append(name.clone(), value.clone());
				}
			}

			let tcp_stream = connect_tcp(ips, port, self.connect_timeout).await?;
			let (socket, response) = connect_websocket_over_tcp(handshake, tcp_stream).await?;
			let response = response.map(|_| ());
			let (sink, stream) = socket.split();
			let sink: WebSocketSink = Box::pin(
				sink.sink_map_err(anyhow::Error::from)
					.with(|message: Message| async move { Ok(to_tungstenite(message)) }),
			);
			let stream: WebSocketStream = stream
				.filter_map(|message| async move {
					match message {
						Ok(message) => from_tungstenite(message).map(Ok),
						Err(error) => Some(Err(anyhow::Error::from(error))),
					}
				})
				.boxed();
			Ok(ClientWebSocket {
				response,
				sink,
				stream,
			})
		})
	}
}

#[allow(
	clippy::disallowed_methods,
	clippy::disallowed_types,
	reason = "production WebSocket adapter opens TCP sockets directly to cached resolved IPs"
)]
async fn connect_tcp(
	ips: RotatedIps,
	port: u16,
	connect_timeout: Duration,
) -> Result<tokio::net::TcpStream> {
	let stream = connect_addrs_happy_eyeballs(
		ips.map(|ip| SocketAddr::new(ip, port)),
		connect_timeout,
		HAPPY_EYEBALLS_DELAY,
		|addr| async move { tokio::net::TcpStream::connect(addr).await },
	)
	.await?;
	if let Err(error) = stream.set_nodelay(true) {
		tracing::debug!(?error, "failed to set TCP_NODELAY on outbound WebSocket");
	}
	Ok(stream)
}

/// Dials candidate socket addresses using RFC 8305 Happy Eyeballs staggering: tries the first
/// address immediately, starts the next candidate after `stagger_delay` (or immediately on an
/// early error), and returns the first connection that succeeds within `connect_timeout`.
#[allow(
	clippy::disallowed_methods,
	clippy::disallowed_types,
	reason = "production WebSocket adapter bounds direct TCP dialing on the Tokio clock"
)]
async fn connect_addrs_happy_eyeballs<I, T, F, Fut>(
	addrs: I,
	connect_timeout: Duration,
	stagger_delay: Duration,
	mut dial: F,
) -> Result<T>
where
	I: IntoIterator<Item = SocketAddr>,
	I::IntoIter: ExactSizeIterator,
	F: FnMut(SocketAddr) -> Fut,
	Fut: Future<Output = std::io::Result<T>>,
{
	let mut addrs = addrs.into_iter();
	let Some(first_addr) = addrs.next() else {
		bail!("TCP connect received no candidate addresses");
	};
	if addrs.len() == 0 {
		return match tokio::time::timeout(connect_timeout, dial(first_addr)).await {
			Ok(Ok(stream)) => Ok(stream),
			Ok(Err(error)) => {
				Err(anyhow::Error::new(error)
					.context(format!("TCP connect to {first_addr} failed")))
			}
			Err(_) => bail!("TCP connect to {first_addr} timed out"),
		};
	}

	async fn attempt<T, Fut: Future<Output = std::io::Result<T>>>(
		addr: SocketAddr,
		fut: Fut,
	) -> (SocketAddr, std::io::Result<T>) {
		(addr, fut.await)
	}

	let deadline = tokio::time::Instant::now() + connect_timeout;
	let mut pending = FuturesUnordered::new();
	pending.push(attempt(first_addr, dial(first_addr)));
	let mut next_launch = tokio::time::Instant::now() + stagger_delay;
	let mut last_error = None;

	loop {
		let now = tokio::time::Instant::now();
		if now >= deadline {
			break;
		}
		if pending.is_empty() {
			let Some(addr) = addrs.next() else {
				break;
			};
			pending.push(attempt(addr, dial(addr)));
			next_launch = tokio::time::Instant::now() + stagger_delay;
			continue;
		}

		let has_more = addrs.len() > 0;
		let wake_at = if has_more {
			next_launch.min(deadline)
		} else {
			deadline
		};
		tokio::select! {
			biased;
			finished = pending.next() => {
				if let Some((addr, outcome)) = finished {
					match outcome {
						Ok(stream) => return Ok(stream),
						Err(error) => {
							last_error = Some(
								anyhow::Error::new(error)
									.context(format!("TCP connect to {addr} failed")),
							);
							// On an immediate error (for example ENETUNREACH or ECONNREFUSED),
							// start the next candidate right away instead of waiting out the
							// stagger delay.
							if let Some(next_addr) = addrs.next() {
								pending.push(attempt(next_addr, dial(next_addr)));
								next_launch = tokio::time::Instant::now() + stagger_delay;
							}
						}
					}
				}
			}
			_ = tokio::time::sleep_until(wake_at) => {
				if tokio::time::Instant::now() >= deadline {
					break;
				}
				if let Some(next_addr) = addrs.next() {
					pending.push(attempt(next_addr, dial(next_addr)));
					next_launch = tokio::time::Instant::now() + stagger_delay;
				}
			}
		}
	}

	Err(last_error.unwrap_or_else(|| anyhow::anyhow!("TCP connect timed out")))
}

#[allow(
	clippy::disallowed_methods,
	clippy::disallowed_types,
	reason = "production WebSocket adapter performs TLS and WS handshake over pre-connected TCP"
)]
async fn connect_websocket_over_tcp(
	handshake: tungstenite::handshake::client::Request,
	stream: tokio::net::TcpStream,
) -> Result<(
	tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
	tungstenite::handshake::client::Response,
)> {
	tokio_tungstenite::client_async_tls_with_config(handshake, stream, None, None)
		.await
		.context("external WebSocket handshake failed")
}

/// [`ExternalHttpClient`] for URLs users supply, which reaches only the destinations its
/// [`DestinationPolicy`] allows. It checks each URL before connecting and resolves host names
/// itself, connecting only to the addresses the policy keeps. It uses no proxy, since a proxy
/// would resolve the destination outside the policy, and it opens no WebSockets.
pub struct ScreenedReqwestClient {
	client: reqwest::Client,
	policy: Arc<dyn DestinationPolicy>,
}

impl ScreenedReqwestClient {
	/// A client with no redirects, no proxy and no request or read timeout. HTTP/2 is used only
	/// when TLS negotiates it.
	pub fn new(user_agent: &str, policy: Arc<dyn DestinationPolicy>) -> Result<Self> {
		Self::with_options(
			user_agent,
			policy,
			CONNECT_TIMEOUT,
			DnsCacheConfig::default(),
		)
	}

	/// [`ScreenedReqwestClient::new`] with an explicit connection attempt limit.
	pub fn with_connect_timeout(
		user_agent: &str,
		policy: Arc<dyn DestinationPolicy>,
		connect_timeout: Duration,
	) -> Result<Self> {
		Self::with_options(
			user_agent,
			policy,
			connect_timeout,
			DnsCacheConfig::default(),
		)
	}

	pub fn with_dns_config(
		user_agent: &str,
		policy: Arc<dyn DestinationPolicy>,
		dns_config: DnsCacheConfig,
	) -> Result<Self> {
		Self::with_options(user_agent, policy, CONNECT_TIMEOUT, dns_config)
	}

	pub fn with_options(
		user_agent: &str,
		policy: Arc<dyn DestinationPolicy>,
		connect_timeout: Duration,
		dns_config: DnsCacheConfig,
	) -> Result<Self> {
		let resolver = Arc::new(ScreeningResolver {
			dns: Arc::new(CachedDnsResolver::with_config(dns_config)),
			policy: policy.clone(),
		});
		let client = reqwest::Client::builder()
			.user_agent(user_agent)
			.redirect(reqwest::redirect::Policy::none())
			.connect_timeout(connect_timeout)
			.dns_resolver(resolver)
			.no_proxy()
			.build()?;
		Ok(Self { client, policy })
	}
}

impl ExternalHttpClient for ScreenedReqwestClient {
	fn execute(&self, request: Request<HttpBody>) -> HttpFuture<'_, Response<HttpBody>> {
		Box::pin(async move {
			let url = url::Url::parse(&request.uri().to_string())
				.context("the request's URL is not a valid absolute URL")?;
			self.policy.check_url(&url).map_err(UrlRefused)?;
			send(&self.client, request).await
		})
	}

	fn connect_websocket(&self, _request: Request<()>) -> HttpFuture<'_, ClientWebSocket> {
		Box::pin(async move {
			bail!("screened destinations are reached over HTTP only, not WebSockets")
		})
	}
}

/// A URL the [`DestinationPolicy`] refused. The policy's own error is its source, so a caller
/// walking the chain can downcast to it.
#[derive(Debug)]
struct UrlRefused(DestinationRefused);

impl std::fmt::Display for UrlRefused {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str("the destination policy refuses this URL")
	}
}

impl std::error::Error for UrlRefused {
	fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
		Some(&*self.0)
	}
}

/// Resolves host names for [`ScreenedReqwestClient`] and drops every address the policy refuses.
/// reqwest connects to exactly the addresses this returns, so the policy judges the address that
/// is actually reached.
struct ScreeningResolver {
	dns: Arc<CachedDnsResolver>,
	policy: Arc<dyn DestinationPolicy>,
}

impl reqwest::dns::Resolve for ScreeningResolver {
	fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
		let dns = self.dns.clone();
		let policy = self.policy.clone();
		Box::pin(async move {
			// The connector replaces the port with the URL's.
			let host = name.as_str();
			let resolved = dns.resolve_ips(host).await.map_err(|error| {
				Box::new(std::io::Error::other(error.to_string()))
					as Box<dyn std::error::Error + Send + Sync>
			})?;
			let allowed = policy.filter_addrs(host, resolved)?;
			let addrs: reqwest::dns::Addrs = Box::new(
				allowed
					.into_iter()
					.map(|ip| SocketAddr::new(ip, 0))
					.collect::<Vec<_>>()
					.into_iter(),
			);
			Ok(addrs)
		})
	}
}

/// Sends `request` through `client` with no timeout of its own, since callers bound each call
/// through Env, and redacts the URL from every error.
async fn send(client: &reqwest::Client, request: Request<HttpBody>) -> Result<Response<HttpBody>> {
	let mut request = reqwest::Request::try_from(request.map(reqwest::Body::wrap_stream))?;
	*request.timeout_mut() = None;
	let response = client.execute(request).await.map_err(redact_url)?;

	let mut builder = Response::builder()
		.status(response.status())
		.version(response.version());
	if let Some(headers) = builder.headers_mut() {
		*headers = response.headers().clone();
	}
	let body = response
		.bytes_stream()
		.map(|chunk| chunk.map_err(|error| anyhow::Error::from(redact_url(error))))
		.boxed();
	Ok(builder.body(body)?)
}

/// Reduces the URL a reqwest error names to its scheme, host and port, so the error can be
/// logged. Callers put credentials in the path or query, like a webhook token, and reqwest
/// writes the whole URL into the error's message.
fn redact_url(mut error: reqwest::Error) -> reqwest::Error {
	if let Some(url) = error.url_mut() {
		// Only a URL that cannot be a base refuses these, and an HTTP URL always can be.
		let _ = url.set_username("");
		let _ = url.set_password(None);
		url.set_path("/");
		url.set_query(None);
		url.set_fragment(None);
	}
	error
}

/// The `ws` or `wss` form of `uri`, so callers may address a WebSocket by its HTTP URL.
fn websocket_uri(uri: &http::Uri) -> Result<http::Uri> {
	let scheme = match uri.scheme_str() {
		Some("http") | Some("ws") => "ws",
		Some("https") | Some("wss") => "wss",
		Some(other) => bail!("unsupported WebSocket scheme {other}"),
		None => bail!("WebSocket URI has no scheme"),
	};
	let mut parts = uri.clone().into_parts();
	parts.scheme = Some(scheme.parse()?);
	Ok(http::Uri::from_parts(parts)?)
}

fn websocket_host_port(uri: &http::Uri) -> Result<(String, u16)> {
	let host = uri.host().context("WebSocket URI has no host")?.to_owned();
	let port = match uri.port_u16() {
		Some(port) => port,
		None => match uri.scheme_str() {
			Some("wss") => 443,
			Some("ws") => 80,
			other => bail!("unsupported WebSocket scheme {other:?}"),
		},
	};
	Ok((host, port))
}

fn to_tungstenite(message: Message) -> tungstenite::Message {
	match message {
		Message::Text(text) => tungstenite::Message::text(text.as_str()),
		Message::Binary(bytes) => tungstenite::Message::Binary(bytes),
		Message::Ping(bytes) => tungstenite::Message::Ping(bytes),
		Message::Pong(bytes) => tungstenite::Message::Pong(bytes),
		Message::Close(frame) => {
			tungstenite::Message::Close(frame.map(|frame| tungstenite::protocol::CloseFrame {
				code: CloseCode::from(frame.code),
				reason: frame.reason.as_str().into(),
			}))
		}
	}
}

/// Raw frames are never produced while reading, so they map to nothing.
fn from_tungstenite(message: tungstenite::Message) -> Option<Message> {
	match message {
		tungstenite::Message::Text(text) => Some(Message::Text(text.as_str().into())),
		tungstenite::Message::Binary(bytes) => Some(Message::Binary(bytes)),
		tungstenite::Message::Ping(bytes) => Some(Message::Ping(bytes)),
		tungstenite::Message::Pong(bytes) => Some(Message::Pong(bytes)),
		tungstenite::Message::Close(frame) => Some(Message::Close(frame.map(|frame| CloseFrame {
			code: u16::from(frame.code),
			reason: frame.reason.as_str().into(),
		}))),
		tungstenite::Message::Frame(_) => None,
	}
}
