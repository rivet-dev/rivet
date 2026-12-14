//! Gateway telemetry. The client WebSocket metrics share guard's prefix because they describe the
//! sockets guard accepted, next to `guard_request_seconds`.

use rivet_metrics::{REGISTRY, prometheus::*};

lazy_static::lazy_static! {
	/// Keepalive ping frames sent on client WebSockets, by `result`: `ok`, or `error` when the
	/// send failed and ended the connection.
	pub(crate) static ref WEBSOCKET_KEEPALIVE_PING_TOTAL: IntCounterVec = register_int_counter_vec_with_registry!(
		Opts::new("guard_websocket_keepalive_ping_total",
		"Total number of keepalive ping frames sent on client WebSockets, by result: ok or error."),
		&["result"],
		*REGISTRY
	).unwrap();

	/// Gateway requests that named no namespace and resolved in `default` because their
	/// credential resolves none either, by `credential` kind.
	pub(crate) static ref GATEWAY_NAMESPACELESS_REQUESTS_TOTAL: IntCounterVec = register_int_counter_vec_with_registry!(
		Opts::new("gateway_namespaceless_requests_total",
		"Total number of gateway requests that named no namespace and resolved in default, by credential kind."),
		&["credential"],
		*REGISTRY
	).unwrap();

	/// Route handles this process keeps, one per running actor recently reached.
	pub(crate) static ref ROUTE_HANDLES: IntGauge = register_int_gauge_with_registry!(
		Opts::new("gateway_route_handles",
		"Route handles this gateway process keeps for running actors."),
		*REGISTRY
	).unwrap();
	pub(crate) static ref ROUTE_HANDLES_CAPACITY: IntGauge = register_int_gauge_with_registry!(
		Opts::new("gateway_route_handles_capacity",
		"Configured cap on the route handles one gateway process keeps."),
		*REGISTRY
	).unwrap();
	/// Idle streams parked on envoy connections by this process's route handles.
	pub(crate) static ref PARKED_ROUTE_STREAMS: IntGauge = register_int_gauge_with_registry!(
		Opts::new("gateway_parked_route_streams",
		"Idle gateway HTTP streams this process's route handles keep parked on node connections."),
		*REGISTRY
	).unwrap();
	/// Requests to a running actor by `result`: `hit` routed through a route handle, `miss`
	/// found none, `fallback` found one that could not serve it.
	pub(crate) static ref ROUTE_HANDLE_REQUESTS_TOTAL: IntCounterVec = register_int_counter_vec_with_registry!(
		Opts::new("gateway_route_handle_requests_total",
		"Gateway requests by whether a route handle served them: hit, miss, or fallback when the handle could not."),
		&["result"],
		*REGISTRY
	).unwrap();
	pub(crate) static ref ROUTE_HANDLE_LEARNS_TOTAL: IntCounterVec = register_int_counter_vec_with_registry!(
		Opts::new("gateway_route_handle_learns_total",
		"Route handles a request to a running actor tried to make, by result: made, full at capacity, or unsupported_peer when the node's worker does not accept parked streams."),
		&["result"],
		*REGISTRY
	).unwrap();
	pub(crate) static ref ROUTE_HANDLE_CLAIMS_TOTAL: IntCounterVec = register_int_counter_vec_with_registry!(
		Opts::new("gateway_route_handle_claims_total",
		"Streams HTTP requests asked a route handle for, by result: claimed, closed, or queue_full."),
		&["result"],
		*REGISTRY
	).unwrap();
	pub(crate) static ref ROUTE_HANDLE_CLOSES_TOTAL: IntCounterVec = register_int_counter_vec_with_registry!(
		Opts::new("gateway_route_handle_closes_total",
		"Route handles closed, by reason: closed_by_node when the actor's epoch or node connection ended, idle, invalidated by a refused request, open_failed, or dropped."),
		&["reason"],
		*REGISTRY
	).unwrap();
}
