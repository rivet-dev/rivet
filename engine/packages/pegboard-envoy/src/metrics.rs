use rivet_metrics::{REGISTRY, prometheus::*};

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
}
