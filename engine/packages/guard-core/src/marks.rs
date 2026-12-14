//! Labels a response carries back to guard, so guard's request metrics can say which router
//! served it and who chose its status.

/// The merged router that served a request. Each router's layer records it in the request's
/// [`crate::RequestContext`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Service {
	Gateway,
	Envoy,
	Api,
	Health,
}

impl Service {
	pub fn label(self) -> &'static str {
		match self {
			Service::Gateway => "gateway",
			Service::Envoy => "envoy",
			Service::Api => "api",
			Service::Health => "health",
		}
	}
}

/// A response extension naming who chose the response's status when the engine only relayed
/// it. A response without one carries a status the engine chose, so an engine 5xx is never
/// confused with an actor's or V2's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResponseSource {
	/// An actor answered through the tunnel.
	Actor,
	/// The V2 engine answered a passthrough request.
	V2,
}

impl ResponseSource {
	pub fn label(self) -> &'static str {
		match self {
			ResponseSource::Actor => "actor",
			ResponseSource::V2 => "v2",
		}
	}
}

/// A response extension on a WebSocket upgrade that was accepted only to be closed with
/// `close_code`. Its status is 101 like an accepted socket's, so guard reads this to count the
/// rejection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WebSocketRejected {
	pub close_code: u16,
}
