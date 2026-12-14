//! Guard connection and request telemetry. `kind` is `http` or `websocket_upgrade`; `service`
//! is the router that served a request (`gateway`, `envoy`, `api`, `health`, or `none` when no
//! route matched); `source` is who chose a response's status (`engine`, `actor` or `v2`).

use rivet_metrics::{LIFETIME_BUCKETS, REGISTRY, START_BUCKETS, prometheus::*};

lazy_static::lazy_static! {
	/// Time from accepting a request to its response headers, or to the upgrade response for a
	/// WebSocket. A WebSocket's lifetime after the upgrade is not included.
	pub static ref REQUEST_SECONDS: HistogramVec = register_histogram_vec_with_registry!(
		"guard_request_seconds",
		"Time from guard accepting a request to its response, or to the upgrade response for a WebSocket, by kind: http or websocket_upgrade.",
		&["kind"],
		START_BUCKETS.to_vec(),
		*REGISTRY
	).unwrap();

	pub static ref OPEN_CONNECTIONS: IntGauge = register_int_gauge_with_registry!(
		Opts::new("guard_open_connections",
		"Client connections guard accepted that are still open, including connections upgraded to a WebSocket and handed to a router."),
		*REGISTRY
	).unwrap();
	pub static ref OPEN_WEBSOCKETS: IntGaugeVec = register_int_gauge_vec_with_registry!(
		Opts::new("guard_open_websockets",
		"Open client WebSockets, by the router serving them."),
		&["service"],
		*REGISTRY
	).unwrap();
	pub static ref CONNECTIONS_TOTAL: IntCounter = register_int_counter_with_registry!(
		Opts::new("guard_connections_total",
		"Client connections guard accepted."),
		*REGISTRY
	).unwrap();
	pub static ref CONNECTION_DURATION_SECONDS: HistogramVec = register_histogram_vec_with_registry!(
		"guard_connection_duration_seconds",
		"Lifetime of a client connection, by kind: http, or websocket for one upgraded to a WebSocket.",
		&["kind"],
		LIFETIME_BUCKETS.to_vec(),
		*REGISTRY
	).unwrap();
	pub static ref CONNECTION_ERRORS_TOTAL: IntCounterVec = register_int_counter_vec_with_registry!(
		Opts::new("guard_connection_errors_total",
		"Client connections that ended with an HTTP protocol or I/O error, by error."),
		&["error"],
		*REGISTRY
	).unwrap();

	pub static ref IN_FLIGHT_REQUESTS: IntGaugeVec = register_int_gauge_vec_with_registry!(
		Opts::new("guard_in_flight_requests",
		"Requests guard is serving, by phase: awaiting_response from acceptance until the router returns response headers, then streaming until the response body ends. A WebSocket upgrade's 101 has an empty body, so an open WebSocket leaves the gauge once upgraded."),
		&["kind", "phase"],
		*REGISTRY
	).unwrap();
	pub static ref REQUESTS_TOTAL: IntCounterVec = register_int_counter_vec_with_registry!(
		Opts::new("guard_requests_total",
		"Requests that received a response, by kind, service, source and HTTP status. A WebSocket rejected after its upgrade counts as 101; see guard_websocket_rejections_total."),
		&["kind", "service", "source", "status"],
		*REGISTRY
	).unwrap();
	pub static ref REQUESTS_ABANDONED_TOTAL: IntCounterVec = register_int_counter_vec_with_registry!(
		Opts::new("guard_requests_abandoned_total",
		"Requests dropped before their response, because the client disconnected or the process stopped. A load balancer giving up on a slow request shows here."),
		&["kind", "service"],
		*REGISTRY
	).unwrap();
	pub static ref WEBSOCKET_REJECTIONS_TOTAL: IntCounterVec = register_int_counter_vec_with_registry!(
		Opts::new("guard_websocket_rejections_total",
		"WebSocket upgrades accepted only to be closed with an error, by service and close code."),
		&["service", "close_code"],
		*REGISTRY
	).unwrap();
	pub static ref RESPONSES_TOTAL: IntCounterVec = register_int_counter_vec_with_registry!(
		Opts::new("guard_responses_total",
		"Responses counted when their body ended, by how: complete, error after the headers went out, or dropped before the end. guard_requests_total counts the same responses earlier, when their headers went out."),
		&["service", "source", "result"],
		*REGISTRY
	).unwrap();

	pub static ref UPLOAD_DRAINS: IntGauge = register_int_gauge_with_registry!(
		Opts::new("guard_upload_drains",
		"Request bodies a handler stopped reading that guard is still reading and discarding, so the client can finish sending and read its response."),
		*REGISTRY
	).unwrap();
	pub static ref UPLOAD_DRAINS_CAPACITY: IntGauge = register_int_gauge_with_registry!(
		Opts::new("guard_upload_drains_capacity",
		"Most unread request bodies one guard process drains at once (guard.upload_drains_capacity)."),
		*REGISTRY
	).unwrap();
	pub static ref UPLOAD_DRAINS_TOTAL: IntCounterVec = register_int_counter_vec_with_registry!(
		Opts::new("guard_upload_drains_total",
		"Unread request bodies guard handled, by result: complete when the client finished sending, byte_limit or deadline when guard gave up and dropped the body, error when the connection or stream failed, or refused when guard was at capacity and dropped the body unread."),
		&["result"],
		*REGISTRY
	).unwrap();
	pub static ref UPLOAD_DRAIN_BYTES_TOTAL: IntCounter = register_int_counter_with_registry!(
		Opts::new("guard_upload_drain_bytes_total",
		"Request body bytes guard read and discarded while draining unread uploads."),
		*REGISTRY
	).unwrap();
}
