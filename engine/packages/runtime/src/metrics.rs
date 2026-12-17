use rivet_metrics::{MICRO_BUCKETS, REGISTRY, TASK_POLL_BUCKETS, prometheus::*};

lazy_static::lazy_static! {
	// MARK: Tokio
	pub static ref TOKIO_THREAD_COUNT: IntGauge = register_int_gauge_with_registry!(
		Opts::new("tokio_thread_count",
		"Total number of Tokio threads."),
		*REGISTRY
	).unwrap();
	pub static ref TOKIO_GLOBAL_QUEUE_DEPTH: IntGauge = register_int_gauge_with_registry!(
		Opts::new("tokio_global_queue_depth",
		"Number of pending tasks in the global queue."),
		*REGISTRY
	).unwrap();
	pub static ref TOKIO_BLOCKING_QUEUE_DEPTH: IntGauge = register_int_gauge_with_registry!(
		Opts::new("tokio_blocking_queue_depth",
		"Number of tasks queued for the blocking thread pool."),
		*REGISTRY
	).unwrap();
	pub static ref TOKIO_TASK_TOTAL: IntCounter = register_int_counter_with_registry!(
		Opts::new("tokio_task_total",
		"Total number of spawned tasks."),
		*REGISTRY
	).unwrap();
	pub static ref TOKIO_ACTIVE_TASK_COUNT: IntGauge = register_int_gauge_with_registry!(
		Opts::new("tokio_active_task_count",
		"Total number of active (running or sleeping) tasks."),
		*REGISTRY
	).unwrap();
	pub static ref TOKIO_BLOCKING_THREAD_COUNT: IntGauge = register_int_gauge_with_registry!(
		Opts::new("tokio_blocking_thread_count",
		"Number of threads in the blocking thread pool."),
		*REGISTRY
	).unwrap();
	pub static ref TOKIO_IDLE_BLOCKING_THREAD_COUNT: IntGauge = register_int_gauge_with_registry!(
		Opts::new("tokio_idle_blocking_thread_count",
		"Number of idle threads in the blocking thread pool."),
		*REGISTRY
	).unwrap();
	pub static ref TOKIO_BLOCKING_THREAD_MAX: IntGauge = register_int_gauge_with_registry!(
		Opts::new("tokio_blocking_thread_max",
		"Configured maximum number of threads in the Tokio blocking thread pool."),
		*REGISTRY
	).unwrap();
	pub static ref TOKIO_BLOCKING_SCHEDULE_DELAY_SECONDS: Histogram = register_histogram_with_registry!(
		"tokio_blocking_schedule_delay_seconds",
		"Time a no-op spawn_blocking probe waits in the Tokio blocking pool queue before running.",
		MICRO_BUCKETS.to_vec(),
		*REGISTRY
	).unwrap();
	pub static ref TOKIO_RUNTIME_SCHEDULE_DELAY_SECONDS: Histogram = register_histogram_with_registry!(
		"tokio_runtime_schedule_delay_seconds",
		"Time a yielded probe task waits in the Tokio async scheduler before being polled again.",
		MICRO_BUCKETS.to_vec(),
		*REGISTRY
	).unwrap();
	pub static ref TOKIO_WORKER_OVERFLOW_COUNT: IntGaugeVec = register_int_gauge_vec_with_registry!(
		Opts::new("tokio_worker_overflow_count",
		"Number of times the given worker thread saturated its local queue."),
		&["worker"],
		*REGISTRY
	).unwrap();
	pub static ref TOKIO_WORKER_LOCAL_QUEUE_DEPTH: IntGaugeVec = register_int_gauge_vec_with_registry!(
		Opts::new("tokio_worker_local_queue_depth",
		"Number of pending tasks in a worker's queue."),
		&["worker"],
		*REGISTRY
	).unwrap();
	pub static ref TOKIO_WORKER_BUSY_DURATION_SECONDS_TOTAL: CounterVec = register_counter_vec_with_registry!(
		Opts::new("tokio_worker_busy_duration_seconds_total",
		"Seconds a worker has spent polling tasks. Its rate against wall clock time is the worker's busy fraction, which separates a saturated runtime from one whose workers are parked."),
		&["worker"],
		*REGISTRY
	).unwrap();
	pub static ref TOKIO_WORKER_COUNT: IntGauge = register_int_gauge_with_registry!(
		Opts::new("tokio_worker_count",
		"Number of worker threads in the runtime."),
		*REGISTRY
	).unwrap();
	pub static ref TOKIO_WORKER_POLLS_TOTAL: IntCounterVec = register_int_counter_vec_with_registry!(
		Opts::new("tokio_worker_polls_total",
		"Tasks polled by a worker. A rising rate with flat request traffic means tasks are waking without work, for example timers rechecking."),
		&["worker"],
		*REGISTRY
	).unwrap();
	pub static ref TOKIO_WORKER_PARKS_TOTAL: IntCounterVec = register_int_counter_vec_with_registry!(
		Opts::new("tokio_worker_parks_total",
		"Times a worker parked because it had nothing to run. Few parks with a high busy fraction means the worker never runs out of work."),
		&["worker"],
		*REGISTRY
	).unwrap();
	pub static ref TOKIO_WORKER_NOOPS_TOTAL: IntCounterVec = register_int_counter_vec_with_registry!(
		Opts::new("tokio_worker_noops_total",
		"Times a worker unparked and parked again without finding a task to run."),
		&["worker"],
		*REGISTRY
	).unwrap();
	pub static ref TOKIO_WORKER_STOLEN_TASKS_TOTAL: IntCounterVec = register_int_counter_vec_with_registry!(
		Opts::new("tokio_worker_stolen_tasks_total",
		"Tasks a worker stole from other workers' local queues."),
		&["worker"],
		*REGISTRY
	).unwrap();
	pub static ref TOKIO_WORKER_STEAL_OPERATIONS_TOTAL: IntCounterVec = register_int_counter_vec_with_registry!(
		Opts::new("tokio_worker_steal_operations_total",
		"Number of steal operations a worker performed. With tokio_worker_stolen_tasks_total, gives the average tasks per steal."),
		&["worker"],
		*REGISTRY
	).unwrap();
	pub static ref TOKIO_WORKER_LOCAL_SCHEDULES_TOTAL: IntCounterVec = register_int_counter_vec_with_registry!(
		Opts::new("tokio_worker_local_schedules_total",
		"Tasks scheduled onto a worker's local queue. Compare with tokio_remote_schedules_total for global-queue contention."),
		&["worker"],
		*REGISTRY
	).unwrap();
	pub static ref TOKIO_WORKER_MEAN_POLL_DURATION_SECONDS: GaugeVec = register_gauge_vec_with_registry!(
		Opts::new("tokio_worker_mean_poll_duration_seconds",
		"Exponentially weighted moving average poll duration per worker reported directly by Tokio."),
		&["worker"],
		*REGISTRY
	).unwrap();
	pub static ref TOKIO_REMOTE_SCHEDULES_TOTAL: IntCounter = register_int_counter_with_registry!(
		Opts::new("tokio_remote_schedules_total",
		"Tasks woken from outside a worker thread and scheduled through the global queue."),
		*REGISTRY
	).unwrap();
	pub static ref TOKIO_BUDGET_FORCED_YIELDS_TOTAL: IntCounter = register_int_counter_with_registry!(
		Opts::new("tokio_budget_forced_yields_total",
		"Times a task was forced to yield after exhausting its cooperative budget. A high rate points at tasks that loop over ready work without yielding."),
		*REGISTRY
	).unwrap();
	pub static ref TOKIO_IO_DRIVER_READY_EVENTS_TOTAL: IntCounter = register_int_counter_with_registry!(
		Opts::new("tokio_io_driver_ready_events_total",
		"Readiness events the I/O driver received for sockets and other file descriptors."),
		*REGISTRY
	).unwrap();
	pub static ref TOKIO_IO_DRIVER_FD_COUNT: IntGauge = register_int_gauge_with_registry!(
		Opts::new("tokio_io_driver_fd_count",
		"File descriptors currently registered with Tokio's I/O driver (registered minus deregistered)."),
		*REGISTRY
	).unwrap();
	pub static ref TOKIO_IO_DRIVER_FD_REGISTERED_TOTAL: IntCounter = register_int_counter_with_registry!(
		Opts::new("tokio_io_driver_fd_registered_total",
		"Total file descriptors registered with Tokio's I/O driver."),
		*REGISTRY
	).unwrap();
	pub static ref TOKIO_IO_DRIVER_FD_DEREGISTERED_TOTAL: IntCounter = register_int_counter_with_registry!(
		Opts::new("tokio_io_driver_fd_deregistered_total",
		"Total file descriptors deregistered from Tokio's I/O driver."),
		*REGISTRY
	).unwrap();
	pub static ref TOKIO_WORKER_BUSY_CPU_SECONDS_TOTAL: Counter = register_counter_with_registry!(
		Opts::new("tokio_worker_busy_cpu_seconds_total",
		"CPU time worker threads used between unpark and park, summed over workers. Against tokio_worker_busy_duration_seconds_total, the wall time workers were busy, the gap is time busy workers spent blocked in a syscall or lock or waiting for a CPU instead of computing."),
		*REGISTRY
	).unwrap();
	pub static ref TOKIO_TASK_POLL_DURATION_SECONDS: Histogram = register_histogram_with_registry!(
		"tokio_task_poll_duration_seconds",
		"Duration to poll a task.",
		TASK_POLL_BUCKETS.to_vec(),
		*REGISTRY
	).unwrap();
}
