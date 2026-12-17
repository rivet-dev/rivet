//! Process bootstrap: builds the Tokio runtime that the production `Env` runs on and samples
//! its metrics. It sits below the environment boundary, so it uses the runtime APIs directly.
#![allow(
	clippy::disallowed_methods,
	reason = "process bootstrap owns the Tokio runtime below the Env boundary"
)]

use std::{
	env,
	future::Future,
	ops::Range,
	sync::{
		Arc, OnceLock,
		atomic::{AtomicU64, Ordering},
	},
	time::Duration,
};

use rivet_metrics_server::init_otel_providers;
#[cfg(all(target_os = "linux", target_env = "gnu"))]
mod malloc_trim;
mod metrics;
mod traces;

pub use traces::{reload_log_filter, reset_log_filter, sentry_layer, validate_log_filter};

/// Builds the process runtime, installs tracing and runtime metrics, and runs `f` to completion.
pub fn run<F: Future>(f: F) -> F::Output {
	run_inner(f, false)
}

/// Runs a command that reserves stdout for its result.
pub fn run_with_stderr_logs<F: Future>(f: F) -> F::Output {
	run_inner(f, true)
}

/// Tokio's default maximum number of threads in the blocking pool when `TOKIO_MAX_BLOCKING_THREADS`
/// is unset.
const DEFAULT_MAX_BLOCKING_THREADS: usize = 512;

fn run_inner<F: Future>(f: F, logs_to_stderr: bool) -> F::Output {
	let (mut rt_builder, max_blocking_threads) = build_tokio_runtime_builder();
	let rt = rt_builder.build().expect("failed to build tokio runtime");
	rt.block_on(async move {
		// Must be called from within a tokio context
		let providers = init_otel_providers();
		traces::init_tracing_subscriber(&providers, logs_to_stderr);

		let handle = tokio::runtime::Handle::current();
		metrics::TOKIO_WORKER_COUNT.set(handle.metrics().num_workers() as i64);
		metrics::TOKIO_BLOCKING_THREAD_MAX.set(max_blocking_threads as i64);
		tokio::spawn(sample_runtime_metrics(handle.clone()));
		tokio::spawn(sample_blocking_schedule_delay(handle));
		#[cfg(all(target_os = "linux", target_env = "gnu"))]
		if let Some(interval) = malloc_trim::trim_interval() {
			tokio::spawn(malloc_trim::trim_malloc_periodically(interval));
		}

		f.await
	})
}

/// Polls on one worker thread between reads of the poll time histogram.
const POLL_SAMPLE_INTERVAL: u32 = 1024;

thread_local! {
	static POLLS_SINCE_SAMPLE: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
	/// This worker's thread CPU time when it last unparked.
	static WORKER_CPU_AT_UNPARK: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
}

/// CPU time the calling thread has used, or `None` where the platform cannot report it.
fn thread_cpu_time() -> Option<Duration> {
	#[cfg(unix)]
	{
		let mut spec = libc::timespec {
			tv_sec: 0,
			tv_nsec: 0,
		};
		// SAFETY: `spec` is a valid, writable timespec and the clock id is a constant.
		let result = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut spec) };
		if result != 0 {
			return None;
		}
		let seconds = u64::try_from(spec.tv_sec).ok()?;
		let nanos = u32::try_from(spec.tv_nsec).ok()?;
		Some(Duration::new(seconds, nanos))
	}
	#[cfg(not(unix))]
	{
		None
	}
}

fn build_tokio_runtime_builder() -> (tokio::runtime::Builder, usize) {
	let mut rt_builder = tokio::runtime::Builder::new_multi_thread();
	rt_builder.enable_all();

	rt_builder.on_thread_start(move || {
		metrics::TOKIO_THREAD_COUNT.inc();
	});
	rt_builder.on_thread_stop(move || {
		metrics::TOKIO_THREAD_COUNT.dec();
	});

	rt_builder.on_task_spawn(move |_| metrics::TOKIO_TASK_TOTAL.inc());

	if env::var("TOKIO_RUNTIME_METRICS").is_ok() {
		// Worker CPU between unpark and park, against the busy wall time sampled from the
		// runtime, shows whether busy workers compute or wait inside their polls.
		rt_builder.on_thread_unpark(|| {
			WORKER_CPU_AT_UNPARK.with(|at| at.set(thread_cpu_time()));
		});
		rt_builder.on_thread_park(|| {
			let unparked = WORKER_CPU_AT_UNPARK.with(|at| at.take());
			if let (Some(unparked), Some(now)) = (unparked, thread_cpu_time()) {
				metrics::TOKIO_WORKER_BUSY_CPU_SECONDS_TOTAL
					.inc_by(now.saturating_sub(unparked).as_secs_f64());
			}
		});

		let last_seen_poll_counts = Arc::new(OnceLock::new());

		rt_builder.on_before_task_poll(move |_| {
			// Tokio's bucket counts are cumulative, so reading them on a fraction of
			// polls still exports every poll. Reading all workers' buckets on every
			// poll cost several percent of the process's CPU under load.
			let sample = POLLS_SINCE_SAMPLE.with(|polls| {
				let next = polls.get().wrapping_add(1);
				polls.set(next % POLL_SAMPLE_INTERVAL);
				next == POLL_SAMPLE_INTERVAL
			});
			if !sample {
				return;
			}
			let metrics = tokio::runtime::Handle::current().metrics();
			let buckets = metrics.poll_time_histogram_num_buckets();
			let last_seen_poll_counts = last_seen_poll_counts
				.get_or_init(|| poll_count_state(metrics.num_workers(), buckets));

			// Only the poll time histogram is read here. Everything else the runtime
			// exposes is sampled at scrape time by `rivet_metrics::tokio_runtime`,
			// which does not cost anything on the poll path.
			for worker in 0..metrics.num_workers() {
				if let Some(worker_counts) = last_seen_poll_counts.get(worker) {
					for bucket in 0..buckets {
						if let Some(last_seen_count) = worker_counts.get(bucket) {
							let range = metrics.poll_time_histogram_bucket_range(bucket);
							let count = metrics.poll_time_histogram_bucket_count(worker, bucket);
							let diff = poll_bucket_delta(last_seen_count, count);
							let observe_value = poll_bucket_observe_value(range);

							for _ in 0..diff {
								metrics::TOKIO_TASK_POLL_DURATION_SECONDS.observe(observe_value);
							}
						}
					}
				}
			}
		});

		rt_builder.metrics_poll_time_histogram_configuration(
			tokio::runtime::HistogramConfiguration::log(
				tokio::runtime::LogHistogram::builder()
					.min_value(Duration::from_micros(20))
					.max_value(Duration::from_millis(32))
					.precision_exact(0)
					.max_buckets(20)
					.unwrap(),
			),
		);
		rt_builder.enable_metrics_poll_time_histogram();
	}

	if let Ok(thread_stack_size) = env::var("TOKIO_THREAD_STACK_SIZE") {
		rt_builder.thread_stack_size(thread_stack_size.parse().unwrap());
	} else {
		// Leave stack headroom for Engine service futures.
		rt_builder.thread_stack_size(8 * 1024 * 1024);
	}

	// Sets the thread count to available_parallelism - N
	if let Ok(subtract_worker_threads) = env::var("TOKIO_WORKER_THREADS_SUBTRACT") {
		rt_builder.worker_threads(
			std::thread::available_parallelism()
				.map_or(1, std::num::NonZeroUsize::get)
				.saturating_sub(subtract_worker_threads.parse().unwrap())
				.max(1),
		);
	}

	let max_blocking_threads =
		if let Ok(max_blocking_threads) = env::var("TOKIO_MAX_BLOCKING_THREADS") {
			max_blocking_threads.parse().unwrap()
		} else {
			DEFAULT_MAX_BLOCKING_THREADS
		};
	rt_builder.max_blocking_threads(max_blocking_threads);

	if let Ok(global_queue_interval) = env::var("TOKIO_GLOBAL_QUEUE_INTERVAL") {
		rt_builder.global_queue_interval(global_queue_interval.parse().unwrap());
	}

	if let Ok(event_interval) = env::var("TOKIO_EVENT_INTERVAL") {
		rt_builder.event_interval(event_interval.parse().unwrap());
	}

	if let Ok(thread_keep_alive) = env::var("TOKIO_THREAD_KEEP_ALIVE") {
		rt_builder.thread_keep_alive(Duration::from_millis(thread_keep_alive.parse().unwrap()));
	}

	(rt_builder, max_blocking_threads)
}

/// Measures how long a no-op blocking task waits in Tokio's blocking pool queue before starting.
/// Runs in its own task so blocking-pool saturation cannot stall `sample_runtime_metrics`.
async fn sample_blocking_schedule_delay(handle: tokio::runtime::Handle) {
	let mut interval = tokio::time::interval(RUNTIME_METRICS_INTERVAL);
	interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

	loop {
		interval.tick().await;
		let enqueued_at = std::time::Instant::now();
		let Ok(delay) = handle.spawn_blocking(move || enqueued_at.elapsed()).await else {
			return;
		};
		metrics::TOKIO_BLOCKING_SCHEDULE_DELAY_SECONDS.observe(delay.as_secs_f64());
	}
}

/// How often runtime state is read. Everything sampled here is either an
/// instantaneous depth or a monotonic total, so the interval only needs to be
/// finer than the scrape interval.
const RUNTIME_METRICS_INTERVAL: Duration = Duration::from_secs(5);

/// Records the runtime state that can be read from a handle.
///
/// This used to run from an `on_before_task_poll` hook, which paid for a full
/// sweep of every worker on the hot path to produce values that are only read
/// at scrape time. Sampling on an interval costs the same per scrape and
/// nothing per poll. The poll time histogram still needs the hook because it
/// has to see each poll.
async fn sample_runtime_metrics(handle: tokio::runtime::Handle) {
	let mut interval = tokio::time::interval(RUNTIME_METRICS_INTERVAL);
	interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

	// Tokio reports cumulative totals while a prometheus counter only advances
	// by a delta, so each total keeps its last reading.
	let workers = handle.metrics().num_workers();
	let mut last_busy_nanos = vec![0u64; workers];
	let mut last_worker_totals = vec![WorkerTotals::default(); workers];
	let mut last_runtime_totals = RuntimeTotals::default();

	loop {
		interval.tick().await;

		let yield_started_at = std::time::Instant::now();
		tokio::task::yield_now().await;
		metrics::TOKIO_RUNTIME_SCHEDULE_DELAY_SECONDS
			.observe(yield_started_at.elapsed().as_secs_f64());

		let metrics = handle.metrics();

		metrics::TOKIO_GLOBAL_QUEUE_DEPTH.set(metrics.global_queue_depth() as i64);
		metrics::TOKIO_BLOCKING_QUEUE_DEPTH.set(metrics.blocking_queue_depth() as i64);
		metrics::TOKIO_ACTIVE_TASK_COUNT.set(metrics.num_alive_tasks() as i64);
		metrics::TOKIO_BLOCKING_THREAD_COUNT.set(metrics.num_blocking_threads() as i64);
		metrics::TOKIO_IDLE_BLOCKING_THREAD_COUNT.set(metrics.num_idle_blocking_threads() as i64);

		let runtime_totals = RuntimeTotals::read(&metrics);
		metrics::TOKIO_REMOTE_SCHEDULES_TOTAL.inc_by(counter_delta(
			last_runtime_totals.remote_schedules,
			runtime_totals.remote_schedules,
		));
		metrics::TOKIO_BUDGET_FORCED_YIELDS_TOTAL.inc_by(counter_delta(
			last_runtime_totals.budget_forced_yields,
			runtime_totals.budget_forced_yields,
		));
		metrics::TOKIO_IO_DRIVER_READY_EVENTS_TOTAL.inc_by(counter_delta(
			last_runtime_totals.io_driver_ready_events,
			runtime_totals.io_driver_ready_events,
		));
		metrics::TOKIO_IO_DRIVER_FD_REGISTERED_TOTAL.inc_by(counter_delta(
			last_runtime_totals.io_driver_fd_registered,
			runtime_totals.io_driver_fd_registered,
		));
		metrics::TOKIO_IO_DRIVER_FD_DEREGISTERED_TOTAL.inc_by(counter_delta(
			last_runtime_totals.io_driver_fd_deregistered,
			runtime_totals.io_driver_fd_deregistered,
		));
		metrics::TOKIO_IO_DRIVER_FD_COUNT.set(
			runtime_totals
				.io_driver_fd_registered
				.saturating_sub(runtime_totals.io_driver_fd_deregistered) as i64,
		);
		last_runtime_totals = runtime_totals;

		for worker in 0..metrics.num_workers() {
			let label = worker.to_string();
			let labels = [label.as_str()];

			metrics::TOKIO_WORKER_OVERFLOW_COUNT
				.with_label_values(&labels)
				.set(metrics.worker_overflow_count(worker) as i64);
			metrics::TOKIO_WORKER_LOCAL_QUEUE_DEPTH
				.with_label_values(&labels)
				.set(metrics.worker_local_queue_depth(worker) as i64);
			metrics::TOKIO_WORKER_MEAN_POLL_DURATION_SECONDS
				.with_label_values(&labels)
				.set(metrics.worker_mean_poll_time(worker).as_secs_f64());

			if let Some(last) = last_worker_totals.get_mut(worker) {
				let current = WorkerTotals::read(&metrics, worker);
				metrics::TOKIO_WORKER_POLLS_TOTAL
					.with_label_values(&labels)
					.inc_by(counter_delta(last.polls, current.polls));
				metrics::TOKIO_WORKER_PARKS_TOTAL
					.with_label_values(&labels)
					.inc_by(counter_delta(last.parks, current.parks));
				metrics::TOKIO_WORKER_NOOPS_TOTAL
					.with_label_values(&labels)
					.inc_by(counter_delta(last.noops, current.noops));
				metrics::TOKIO_WORKER_STOLEN_TASKS_TOTAL
					.with_label_values(&labels)
					.inc_by(counter_delta(last.stolen_tasks, current.stolen_tasks));
				metrics::TOKIO_WORKER_STEAL_OPERATIONS_TOTAL
					.with_label_values(&labels)
					.inc_by(counter_delta(
						last.steal_operations,
						current.steal_operations,
					));
				metrics::TOKIO_WORKER_LOCAL_SCHEDULES_TOTAL
					.with_label_values(&labels)
					.inc_by(counter_delta(last.local_schedules, current.local_schedules));
				*last = current;
			}

			let Some(last_busy_nanos) = last_busy_nanos.get_mut(worker) else {
				continue;
			};
			let busy_nanos = metrics.worker_total_busy_duration(worker).as_nanos() as u64;
			let delta_nanos = busy_nanos.saturating_sub(*last_busy_nanos);
			*last_busy_nanos = busy_nanos;
			metrics::TOKIO_WORKER_BUSY_DURATION_SECONDS_TOTAL
				.with_label_values(&labels)
				.inc_by(delta_nanos as f64 / 1_000_000_000.0);
		}
	}
}

/// The last reading of one worker's cumulative Tokio counters.
#[derive(Clone, Copy, Default)]
struct WorkerTotals {
	polls: u64,
	parks: u64,
	noops: u64,
	stolen_tasks: u64,
	steal_operations: u64,
	local_schedules: u64,
}

impl WorkerTotals {
	fn read(metrics: &tokio::runtime::RuntimeMetrics, worker: usize) -> Self {
		Self {
			polls: metrics.worker_poll_count(worker),
			parks: metrics.worker_park_count(worker),
			noops: metrics.worker_noop_count(worker),
			stolen_tasks: metrics.worker_steal_count(worker),
			steal_operations: metrics.worker_steal_operations(worker),
			local_schedules: metrics.worker_local_schedule_count(worker),
		}
	}
}

/// The last reading of the runtime-wide cumulative Tokio counters.
#[derive(Clone, Copy, Default)]
struct RuntimeTotals {
	remote_schedules: u64,
	budget_forced_yields: u64,
	io_driver_ready_events: u64,
	io_driver_fd_registered: u64,
	io_driver_fd_deregistered: u64,
}

impl RuntimeTotals {
	fn read(metrics: &tokio::runtime::RuntimeMetrics) -> Self {
		Self {
			remote_schedules: metrics.remote_schedule_count(),
			budget_forced_yields: metrics.budget_forced_yield_count(),
			io_driver_ready_events: metrics.io_driver_ready_count(),
			io_driver_fd_registered: metrics.io_driver_fd_registered_count(),
			io_driver_fd_deregistered: metrics.io_driver_fd_deregistered_count(),
		}
	}
}

/// The amount a cumulative Tokio counter advanced since its last reading.
fn counter_delta(last: u64, current: u64) -> u64 {
	current.saturating_sub(last)
}

fn poll_count_state(workers: usize, buckets: usize) -> Vec<Vec<AtomicU64>> {
	(0..workers)
		.map(|_| (0..buckets).map(|_| AtomicU64::new(0)).collect())
		.collect()
}

fn poll_bucket_delta(last_seen: &AtomicU64, current: u64) -> u64 {
	loop {
		let previous = last_seen.load(Ordering::Relaxed);
		if current <= previous {
			return 0;
		}

		if last_seen
			.compare_exchange(previous, current, Ordering::Relaxed, Ordering::Relaxed)
			.is_ok()
		{
			return current - previous;
		}
	}
}

fn poll_bucket_observe_value(range: Range<Duration>) -> f64 {
	let start = range.start.as_secs_f64();
	if range.end == Duration::from_nanos(u64::MAX) {
		return start * 2.0;
	}

	start + (range.end.as_secs_f64() - start) / 2.0
}
