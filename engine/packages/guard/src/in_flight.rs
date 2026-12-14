//! Counts a request in `guard_in_flight_requests` through its two phases. A request awaits its
//! response until the router returns headers, then streams until its body ends. Only the first
//! phase can be a hang: a long SSE stream or download is a normal streaming request, and an
//! upgraded WebSocket leaves the gauge with its empty 101 body.

use rivet_metrics::{GaugeGuardExt, IntGaugeGuard};

use crate::metrics;

/// A request the router has not answered yet.
pub(crate) struct AwaitingResponse {
	kind: &'static str,
	_gauge: IntGaugeGuard,
}

/// A request whose response headers are sent and whose body has not ended.
pub(crate) struct Streaming {
	_gauge: IntGaugeGuard,
}

impl AwaitingResponse {
	pub(crate) fn start(kind: &'static str) -> Self {
		Self {
			kind,
			_gauge: metrics::IN_FLIGHT_REQUESTS
				.with_label_values(&[kind, "awaiting_response"])
				.inc_guard(),
		}
	}

	/// Moves the request to the streaming phase. The streaming count rises before the awaiting
	/// count falls, so the request is never briefly absent from the gauge.
	pub(crate) fn answered(self) -> Streaming {
		let gauge = metrics::IN_FLIGHT_REQUESTS
			.with_label_values(&[self.kind, "streaming"])
			.inc_guard();
		drop(self);
		Streaming { _gauge: gauge }
	}
}
