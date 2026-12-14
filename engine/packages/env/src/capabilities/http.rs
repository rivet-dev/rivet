//! Injectable upstream `http` requests/responses and Axum listeners. Routing, authentication and
//! destination policy remain with callers; adapters own sockets and DNS.

pub use ::http::{Method, Request, Response, StatusCode};
use anyhow::Result;
use bytes::Bytes;
#[cfg(not(target_arch = "wasm32"))]
use std::net::SocketAddr;
use std::{future::Future, pin::Pin};

pub type HttpFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

pub type HttpBody = futures_util::stream::BoxStream<'static, Result<Bytes>>;

pub type ShutdownFuture = Pin<Box<dyn Future<Output = ()> + Send>>;

/// The adapter failed to establish a connection, before sending any request bytes.
/// Other HTTP errors have uncertain outcomes and must not carry this marker.
#[derive(Debug)]
pub struct RequestNotSent;

impl std::fmt::Display for RequestNotSent {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str("HTTP connection failed before the request was sent")
	}
}
impl std::error::Error for RequestNotSent {}

#[derive(Debug)]
pub struct ResponseTooLarge;

/// Which set of peer connections a streaming request uses. Unary requests and long-lived
/// streams keep separate connections, so a stalled stream cannot hold up requests, and each
/// set spreads its traffic over several connections by `key`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeerRoute {
	pub lane: PeerLane,
	/// Chooses the connection within the lane. Requests with the same key share one.
	pub key: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeerLane {
	/// A request with one input and one reply.
	Request,
	/// A stream that may stay open and carry many messages either way.
	Stream,
}

impl PeerLane {
	pub fn as_str(self) -> &'static str {
		match self {
			Self::Request => "request",
			Self::Stream => "stream",
		}
	}
}

impl std::fmt::Display for ResponseTooLarge {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str("HTTP response exceeds configured limit")
	}
}

impl std::error::Error for ResponseTooLarge {}

/// The HTTP/2 client engine workers reach each other with. Only for worker destinations found
/// through topology; servers outside the cluster use [`ExternalHttpClient`].
pub trait HttpClient: Send + Sync {
	/// Full-duplex HTTP/2. Returns after response headers without collecting either
	/// body. Callers own frame limits, deadlines, and application retry policy.
	fn execute_stream(&self, request: Request<HttpBody>) -> HttpFuture<'_, Response<HttpBody>>;

	/// Cancellation stops local I/O, but may leave remote work running.
	fn execute(
		&self,
		request: Request<Bytes>,
		max_response_bytes: usize,
	) -> HttpFuture<'_, Response<Bytes>>;
}

/// Frames written to an outbound WebSocket. They use the server socket's message type, so a
/// proxy forwards frames between the two sockets as they are.
#[cfg(not(target_arch = "wasm32"))]
pub type WebSocketSink = Pin<
	Box<
		dyn futures_util::Sink<crate::capabilities::websocket::Message, Error = anyhow::Error>
			+ Send,
	>,
>;

/// Frames read from an outbound WebSocket. The stream ends when the connection closes.
#[cfg(not(target_arch = "wasm32"))]
pub type WebSocketStream =
	futures_util::stream::BoxStream<'static, Result<crate::capabilities::websocket::Message>>;

/// An open outbound WebSocket and the server's handshake response.
#[cfg(not(target_arch = "wasm32"))]
pub struct ClientWebSocket {
	/// The `101` response, whose headers carry the negotiated subprotocol.
	pub response: Response<()>,
	pub sink: WebSocketSink,
	pub stream: WebSocketStream,
}

/// HTTP and WebSocket clients for servers outside the cluster. Engine context holds two: one for
/// URLs from operator config and one, screened by a destination policy, for URLs users supply.
/// Unlike [`HttpClient`], which reaches only engine workers, it speaks HTTP/1.1, or HTTP/2 when TLS
/// negotiates it, and it keeps the status, headers and body of every response. It follows no
/// redirects and has no ambient deadline, so callers bound each call through Env.
#[cfg(not(target_arch = "wasm32"))]
pub trait ExternalHttpClient: Send + Sync {
	/// Returns after the response headers. Both bodies stream, and an error status is a
	/// response, not an error.
	fn execute(&self, request: Request<HttpBody>) -> HttpFuture<'_, Response<HttpBody>>;

	/// Opens a WebSocket to the `ws`, `wss`, `http` or `https` URI. The adapter writes the
	/// handshake headers, and the request's other headers, such as `sec-websocket-protocol`,
	/// are sent as given. A request's `host` replaces the one written from the URI, which the
	/// connection still goes to. A handshake the server refuses is an error.
	fn connect_websocket(&self, request: Request<()>) -> HttpFuture<'_, ClientWebSocket>;
}

/// The error a [`DestinationPolicy`] refuses with. The screened client keeps it in the request
/// error's source chain, so a caller can tell a refusal from a failure by downcasting.
#[cfg(not(target_arch = "wasm32"))]
pub type DestinationRefused = Box<dyn std::error::Error + Send + Sync>;

/// Which destinations the screened [`ExternalHttpClient`] may reach. The adapter checks each URL
/// before it connects, resolves host names itself and connects only to the addresses
/// [`DestinationPolicy::filter_addrs`] keeps, so a name cannot point at a refused address between
/// the check and the connection.
#[cfg(not(target_arch = "wasm32"))]
pub trait DestinationPolicy: Send + Sync {
	/// Refuses a URL on what it shows before any lookup: its scheme, embedded credentials, or an
	/// address literal, which is never resolved.
	fn check_url(&self, url: &url::Url) -> std::result::Result<(), DestinationRefused>;

	/// The addresses `host` resolved to that may be reached. An error refuses the host.
	fn filter_addrs(
		&self,
		host: &str,
		addrs: Vec<std::net::IpAddr>,
	) -> std::result::Result<Vec<std::net::IpAddr>, DestinationRefused>;
}

#[cfg(not(target_arch = "wasm32"))]
pub trait HttpServer: Send + Sync {
	fn bind(&self, address: SocketAddr) -> HttpFuture<'_, Box<dyn HttpListener>>;
}

#[cfg(not(target_arch = "wasm32"))]
pub trait HttpListener: Send {
	fn local_addr(&self) -> Result<SocketAddr>;

	fn serve(
		self: Box<Self>,
		router: axum::Router,
		shutdown: ShutdownFuture,
	) -> HttpFuture<'static, ()>;

	/// Hands each accepted connection and its remote address to `accept`, for a server that
	/// runs its own connection loop, such as guard. The listener owns accepting and stops at
	/// `shutdown`; `accept` owns serving and draining what it was handed. `accept` is called
	/// once per connection, so a request never crosses a dynamic call here.
	fn serve_connections(
		self: Box<Self>,
		accept: AcceptConnection,
		shutdown: ShutdownFuture,
	) -> HttpFuture<'static, ()>;
}

/// Receives each connection a listener accepts. It must not block: spawn the serving.
#[cfg(not(target_arch = "wasm32"))]
pub type AcceptConnection = Box<dyn FnMut(Connection, SocketAddr) + Send>;

/// One accepted connection. Each read and write matches on the transport an adapter produced,
/// so the production path keeps the concrete socket with no dynamic dispatch.
#[cfg(not(target_arch = "wasm32"))]
pub struct Connection(ConnectionIo);

#[cfg(not(target_arch = "wasm32"))]
#[allow(
	clippy::disallowed_types,
	reason = "the production adapter owns the accepted socket"
)]
enum ConnectionIo {
	Tcp(tokio::net::TcpStream),
	Memory(tokio::io::DuplexStream),
}

#[cfg(not(target_arch = "wasm32"))]
impl Connection {
	#[allow(
		clippy::disallowed_types,
		reason = "the production adapter owns the accepted socket"
	)]
	pub(crate) fn tcp(stream: tokio::net::TcpStream) -> Self {
		Self(ConnectionIo::Tcp(stream))
	}

	/// An in-memory connection for adapters that serve without a socket.
	#[allow(
		dead_code,
		reason = "only the simulation backend builds memory connections"
	)]
	pub fn memory(stream: tokio::io::DuplexStream) -> Self {
		Self(ConnectionIo::Memory(stream))
	}

	/// Disables Nagle on a socket. In-memory connections have none to disable.
	pub fn set_nodelay(&self, nodelay: bool) -> std::io::Result<()> {
		match &self.0 {
			ConnectionIo::Tcp(stream) => stream.set_nodelay(nodelay),
			ConnectionIo::Memory(_) => Ok(()),
		}
	}
}

#[cfg(not(target_arch = "wasm32"))]
impl tokio::io::AsyncRead for Connection {
	fn poll_read(
		self: Pin<&mut Self>,
		cx: &mut std::task::Context<'_>,
		buf: &mut tokio::io::ReadBuf<'_>,
	) -> std::task::Poll<std::io::Result<()>> {
		match &mut self.get_mut().0 {
			ConnectionIo::Tcp(stream) => Pin::new(stream).poll_read(cx, buf),
			ConnectionIo::Memory(stream) => Pin::new(stream).poll_read(cx, buf),
		}
	}
}

#[cfg(not(target_arch = "wasm32"))]
impl tokio::io::AsyncWrite for Connection {
	fn poll_write(
		self: Pin<&mut Self>,
		cx: &mut std::task::Context<'_>,
		buf: &[u8],
	) -> std::task::Poll<std::io::Result<usize>> {
		match &mut self.get_mut().0 {
			ConnectionIo::Tcp(stream) => Pin::new(stream).poll_write(cx, buf),
			ConnectionIo::Memory(stream) => Pin::new(stream).poll_write(cx, buf),
		}
	}

	fn poll_write_vectored(
		self: Pin<&mut Self>,
		cx: &mut std::task::Context<'_>,
		bufs: &[std::io::IoSlice<'_>],
	) -> std::task::Poll<std::io::Result<usize>> {
		match &mut self.get_mut().0 {
			ConnectionIo::Tcp(stream) => Pin::new(stream).poll_write_vectored(cx, bufs),
			ConnectionIo::Memory(stream) => Pin::new(stream).poll_write_vectored(cx, bufs),
		}
	}

	fn is_write_vectored(&self) -> bool {
		match &self.0 {
			ConnectionIo::Tcp(stream) => stream.is_write_vectored(),
			ConnectionIo::Memory(stream) => stream.is_write_vectored(),
		}
	}

	fn poll_flush(
		self: Pin<&mut Self>,
		cx: &mut std::task::Context<'_>,
	) -> std::task::Poll<std::io::Result<()>> {
		match &mut self.get_mut().0 {
			ConnectionIo::Tcp(stream) => Pin::new(stream).poll_flush(cx),
			ConnectionIo::Memory(stream) => Pin::new(stream).poll_flush(cx),
		}
	}

	fn poll_shutdown(
		self: Pin<&mut Self>,
		cx: &mut std::task::Context<'_>,
	) -> std::task::Poll<std::io::Result<()>> {
		match &mut self.get_mut().0 {
			ConnectionIo::Tcp(stream) => Pin::new(stream).poll_shutdown(cx),
			ConnectionIo::Memory(stream) => Pin::new(stream).poll_shutdown(cx),
		}
	}
}
