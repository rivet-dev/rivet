use rivet_metrics::{BUCKETS, REGISTRY, START_BUCKETS, prometheus::*};

lazy_static::lazy_static! {
	pub(crate) static ref ACTOR_HANDLES: IntGauge = register_int_gauge_with_registry!(
		Opts::new("pegboard_node_actor_handles",
		"Retained actor handles across node connections."),
		*REGISTRY
	).unwrap();
	pub(crate) static ref ACTOR_HANDLE_CAPACITY: IntGauge = register_int_gauge_with_registry!(
		Opts::new("pegboard_node_actor_handles_capacity",
		"Configured actor handle cap per node connection."),
		*REGISTRY
	).unwrap();
	pub(crate) static ref MISSING_POOLS: IntGauge = register_int_gauge_with_registry!(
		Opts::new("pegboard_node_missing_pools",
		"Pool names this process refused node connects for, tracked for the sustained refusal warning."),
		*REGISTRY
	).unwrap();
	pub(crate) static ref MISSING_POOLS_CAPACITY: IntGauge = register_int_gauge_with_registry!(
		Opts::new("pegboard_node_missing_pools_capacity",
		"Configured cap on the pool names one process tracks for refused node connects."),
		*REGISTRY
	).unwrap();
	pub(crate) static ref PARKED_ROUTE_STREAMS: IntGauge = register_int_gauge_with_registry!(
		Opts::new("pegboard_node_parked_route_streams",
		"Gateway route streams parked on this process's node connections, waiting for their actor's next request. Bounded by the gateways' pegboard.gateway_route_handles_capacity and by pubsub.classes.gateway_http."),
		*REGISTRY
	).unwrap();
	pub(crate) static ref ROUTE_STREAMS_TOTAL: IntCounterVec = register_int_counter_vec_with_registry!(
		Opts::new("pegboard_node_route_streams_total",
		"Gateway route streams by how they ended their parking: claimed by a request, closed by their epoch or connection, refused because the epoch does not run on the connection, during a drain, or for another namespace's actor."),
		&["result"],
		*REGISTRY
	).unwrap();
	pub(crate) static ref PENDING_COMMAND_ACKS: IntGauge = register_int_gauge_with_registry!(
		Opts::new("pegboard_node_pending_command_acks",
		"Node command acks held across node connections before delivery to their actors. Each connection holds at most pegboard_node_actor_handles_capacity."),
		*REGISTRY
	).unwrap();
	pub(crate) static ref COMMAND_ACKS_TOTAL: IntCounterVec = register_int_counter_vec_with_registry!(
		Opts::new("pegboard_node_command_acks_total",
		"Node command acks by result: delivered to the actor, discarded because the actor reported running or stopped first, or dropped because the fleet cannot carry them yet or delivery failed."),
		&["result"],
		*REGISTRY
	).unwrap();
	pub(crate) static ref CONNECTIONS: IntGaugeVec = register_int_gauge_vec_with_registry!(
		Opts::new("pegboard_node_connections",
		"Node connections this process holds, from the node's first message until the connection ends."),
		&["namespace", "pool_name", "protocol_version"],
		*REGISTRY
	).unwrap();
	pub(crate) static ref CONNECTIONS_OPENED_TOTAL: IntCounterVec = register_int_counter_vec_with_registry!(
		Opts::new("pegboard_node_connections_opened_total",
		"Node connections opened on this process. A connection counts once the node chooses this process by sending its first message."),
		&["namespace", "pool_name", "protocol_version"],
		*REGISTRY
	).unwrap();
	pub(crate) static ref CONNECTIONS_CLOSED_TOTAL: IntCounterVec = register_int_counter_vec_with_registry!(
		Opts::new("pegboard_node_connections_closed_total",
		"Node connections ended on this process, by reason: node_closed, shutdown, ping_timeout, superseded, admission_lost, rejected or error."),
		&["namespace", "pool_name", "reason"],
		*REGISTRY
	).unwrap();
	pub(crate) static ref PING_RTT_SECONDS: HistogramVec = register_histogram_vec_with_registry!(
		HistogramOpts::new("pegboard_node_ping_rtt_seconds",
		"Time from publishing a ping to a node until its pong is read, in millisecond resolution. Includes time the ping waits for an in-progress socket write and the node's own handling, so it measures a node that is slow to answer as well as the network.")
			.buckets(START_BUCKETS.to_vec()),
		&["namespace", "pool_name"],
		*REGISTRY
	).unwrap();
	pub(crate) static ref PONG_AGE_SECONDS: HistogramVec = register_histogram_vec_with_registry!(
		HistogramOpts::new("pegboard_node_pong_age_seconds",
		"Time since a node's last pong, observed each time a ping is published. A healthy node stays near the ping interval; an unresponsive one climbs toward the ping timeout, where its connection is closed.")
			.buckets(BUCKETS.to_vec()),
		&["namespace", "pool_name"],
		*REGISTRY
	).unwrap();
}
