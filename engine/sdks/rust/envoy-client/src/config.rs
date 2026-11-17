use std::{collections::HashMap, sync::Arc, time::Duration};

// Retain the established `config::*` API while keeping implementations in their domain modules.
pub use crate::{
	callbacks::{ActorStopHandle, BoxFuture, EnvoyCallbacks},
	http::{
		HTTP_BODY_MAX_CHUNK_SIZE, HTTP_BODY_STREAM_CHANNEL_CAPACITY, HttpRequest,
		HttpRequestBodyError, HttpRequestBodyQueue, HttpRequestBodyStream, HttpResponse,
		HttpResponseBodyStream, ResponseChunk,
	},
	websocket::{WebSocketHandler, WebSocketMessage, WebSocketSender},
};

/// Default for `EnvoyConfig::stopped_generation_floor_capacity`.
pub const DEFAULT_STOPPED_GENERATION_FLOOR_CAPACITY: usize = 65_536;

/// Default for `EnvoyConfig::stopped_generation_floor_ttl`. Well above the engine's
/// default command attempt deadline plus its Envoy lost threshold, so it also covers a
/// raised command deadline.
pub const DEFAULT_STOPPED_GENERATION_FLOOR_TTL: Duration = Duration::from_secs(120);

/// Default for `EnvoyConfig::max_queued_requests_per_actor`.
pub const DEFAULT_MAX_QUEUED_REQUESTS_PER_ACTOR: usize = 1024;

pub struct EnvoyConfig {
	pub version: u32,
	pub endpoint: String,
	pub token: Option<String>,
	pub namespace: String,
	pub pool_name: String,
	pub prepopulate_actor_names: HashMap<String, ActorName>,
	pub metadata: Option<serde_json::Value>,
	/// When `start_envoy` is called, create a new envoy every time instead of using a single global envoy
	/// instance for the entire runtime.
	pub not_global: bool,

	/// Debug option to inject artificial latency (in ms) into WebSocket communication.
	pub debug_latency_ms: Option<u64>,

	/// How long an actor's highest stopped generation is remembered, so a late duplicate
	/// start for a stopped generation is dropped. Must exceed the engine's command attempt
	/// deadline plus its Envoy lost threshold.
	pub stopped_generation_floor_ttl: Duration,

	/// Most actors whose stopped generation floor is remembered at once. A backstop for
	/// memory; the least recently stopped actor is forgotten first at the cap.
	pub stopped_generation_floor_capacity: usize,

	/// Most HTTP requests admitted to one actor that its task has not taken from its inbox yet.
	/// Requests wait there while the actor starts. A request past the cap is refused with
	/// `envoy.actor_overloaded` instead of growing the inbox. Also bounds concurrent
	/// WebSocket initializations per actor; excess opens close with 1013.
	pub max_queued_requests_per_actor: usize,

	pub callbacks: Arc<dyn EnvoyCallbacks>,

	/// Opens the byte stream the WebSocket runs over, for hosts with their own transport such
	/// as a simulated network. `None` connects to `endpoint` over TCP, with TLS for `wss`.
	pub connector: Option<Arc<dyn EnvoyConnector>>,
	/// Persistent WASM registries may use an explicit transport factory instead of a
	/// platform global that an application framework has replaced.
	#[cfg(all(target_arch = "wasm32", feature = "wasm-transport"))]
	pub websocket_factory: Option<Arc<WasmWebSocketFactory>>,
}

/// The byte stream a connector returns. Only native builds can supply one.
#[cfg(not(target_arch = "wasm32"))]
pub type EnvoyStream = Box<dyn EnvoyIo>;

#[cfg(target_arch = "wasm32")]
pub type EnvoyStream = std::convert::Infallible;

#[cfg(not(target_arch = "wasm32"))]
pub trait EnvoyIo: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send {}

#[cfg(not(target_arch = "wasm32"))]
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send> EnvoyIo for T {}

/// Opens the stream for the WebSocket at `url` (a `ws://` or `wss://` URL with the Envoy's
/// connect query). The handshake then runs over it unchanged.
pub trait EnvoyConnector: Send + Sync {
	fn connect(&self, url: &str) -> BoxFuture<anyhow::Result<EnvoyStream>>;
}

pub struct ActorName {
	pub metadata: serde_json::Value,
}

/// A JavaScript-thread-owned factory for a persistent WASM Envoy transport.
#[cfg(all(target_arch = "wasm32", feature = "wasm-transport"))]
#[derive(Debug)]
pub struct WasmWebSocketFactory(js_sys::Function);
// WASM transport and its callbacks run exclusively on the local JavaScript task
// set. These marker bounds match Core callback slots; no JS handle is sent to a
// native thread. This type does not exist in native builds.
#[cfg(all(target_arch = "wasm32", feature = "wasm-transport"))]
unsafe impl Send for WasmWebSocketFactory {}
#[cfg(all(target_arch = "wasm32", feature = "wasm-transport"))]
unsafe impl Sync for WasmWebSocketFactory {}
#[cfg(all(target_arch = "wasm32", feature = "wasm-transport"))]
impl WasmWebSocketFactory {
	pub fn new(factory: js_sys::Function) -> Self {
		Self(factory)
	}
	pub(crate) fn create(
		&self,
		url: &str,
		protocols: &wasm_bindgen::JsValue,
	) -> Result<web_sys::WebSocket, wasm_bindgen::JsValue> {
		use wasm_bindgen::{JsCast, JsValue};
		let socket = self
			.0
			.call2(&JsValue::UNDEFINED, &JsValue::from_str(url), protocols)?;
		if !socket.is_object() {
			return Err(js_sys::TypeError::new(
				"WebSocket factory must return a WebSocket-compatible object",
			)
			.into());
		}
		for name in ["send", "close", "addEventListener"] {
			if !js_sys::Reflect::get(&socket, &JsValue::from_str(name))?.is_function() {
				return Err(js_sys::TypeError::new(
					"WebSocket factory result lacks required transport methods",
				)
				.into());
			}
		}
		// A framework global may be a subclass of the provided native constructor,
		// so instanceof the *current* global is not a valid brand check here.
		Ok(socket.unchecked_into())
	}
}
