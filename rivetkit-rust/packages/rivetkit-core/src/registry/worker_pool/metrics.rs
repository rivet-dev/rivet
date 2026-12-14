use rivet_metrics::{
	REGISTRY,
	prometheus::{
		IntCounterVec, IntGauge, Opts, register_int_counter_vec_with_registry,
		register_int_gauge_with_registry,
	},
};

lazy_static::lazy_static! {
	pub(super) static ref ACTOR_WORKER_THREADS: IntGauge = register_int_gauge_with_registry!(
		Opts::new(
			"rivetkit_actor_worker_threads",
			"actor worker threads that are registered and were not told to stop",
		),
		*REGISTRY
	)
	.unwrap();

	pub(super) static ref ACTOR_WORKER_THREADS_CAPACITY: IntGauge = register_int_gauge_with_registry!(
		Opts::new(
			"rivetkit_actor_worker_threads_capacity",
			"most actor worker threads the pools of this process may run (maxThreads)",
		),
		*REGISTRY
	)
	.unwrap();

	pub(super) static ref ACTOR_WORKER_LEASES: IntGauge = register_int_gauge_with_registry!(
		Opts::new(
			"rivetkit_actor_worker_leases",
			"actor generations assigned to a worker thread",
		),
		*REGISTRY
	)
	.unwrap();

	pub(super) static ref ACTOR_WORKER_LEASES_CAPACITY: IntGauge = register_int_gauge_with_registry!(
		Opts::new(
			"rivetkit_actor_worker_leases_capacity",
			"most actor generations the pools of this process may place (maxThreads x maxActorsPerThread)",
		),
		*REGISTRY
	)
	.unwrap();

	static ref ACTOR_WORKER_EVENTS_TOTAL: IntCounterVec = register_int_counter_vec_with_registry!(
		Opts::new(
			"rivetkit_actor_worker_events_total",
			"actor worker pool events by kind",
		),
		&["event"],
		*REGISTRY
	)
	.unwrap();
}

pub(super) fn record_event(event: &'static str) {
	ACTOR_WORKER_EVENTS_TOTAL.with_label_values(&[event]).inc();
}
