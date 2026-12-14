//! Production reqwest and `tokio-tungstenite` clients for HTTP and WebSocket servers outside the
//! cluster.

use crate::capabilities::{
	http::{
		ClientWebSocket, DestinationPolicy, DestinationRefused, ExternalHttpClient, HttpBody,
		HttpFuture, Request, Response, WebSocketSink, WebSocketStream,
	},
	websocket::{CloseFrame, Message},
};
use anyhow::{Context, Result, bail};
use futures_util::{SinkExt, StreamExt};
use std::{net::SocketAddr, sync::Arc, time::Duration};
use tokio_tungstenite::tungstenite::{
	self, client::IntoClientRequest, protocol::frame::coding::CloseCode,
};

/// How long a connection attempt to an external server may take. The caller's deadline still
/// bounds the whole request.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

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
}

impl ExternalReqwestClient {
	/// A client with no redirects and no request or read timeout. HTTP/2 is used only when TLS
	/// negotiates it.
	pub fn new(user_agent: &str) -> Result<Self> {
		let client = reqwest::Client::builder()
			.user_agent(user_agent)
			.redirect(reqwest::redirect::Policy::none())
			.connect_timeout(CONNECT_TIMEOUT)
			.build()?;
		Ok(Self { client })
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

			let (socket, response) =
				tokio_tungstenite::connect_async_with_config(handshake, None, true)
					.await
					.context("external WebSocket handshake failed")?;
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
		let resolver = Arc::new(ScreeningResolver {
			policy: policy.clone(),
		});
		let client = reqwest::Client::builder()
			.user_agent(user_agent)
			.redirect(reqwest::redirect::Policy::none())
			.connect_timeout(CONNECT_TIMEOUT)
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
	policy: Arc<dyn DestinationPolicy>,
}

impl reqwest::dns::Resolve for ScreeningResolver {
	fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
		let policy = self.policy.clone();
		let host = name.as_str().to_owned();
		Box::pin(async move {
			// The connector replaces the port with the URL's.
			let resolved = tokio::net::lookup_host((host.as_str(), 0))
				.await?
				.map(|address| address.ip())
				.collect();
			let allowed = policy.filter_addrs(&host, resolved)?;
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
