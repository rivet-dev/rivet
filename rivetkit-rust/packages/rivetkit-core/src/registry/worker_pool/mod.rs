//! A pool of foreign-runtime worker threads that host actor generations.
//!
//! The host runtime (Node.js or Bun) owns the threads: it spawns or terminates one when the pool
//! asks, and reports when its JavaScript has ended and when it has exited. Core decides which
//! threads run and where actors go.
//!
//! - A thread never holds more than `actors_per_thread` generations, so an actor that blocks its
//!   thread delays at most `actors_per_thread - 1` others.
//! - A pool never holds more than `max_threads` threads, counting those that are booting or still
//!   exiting, so memory is bounded. Each registry has its own pool.
//! - A start that no thread can take, now or after a boot in progress, fails at once. Other starts
//!   wait until a thread has room, their deadline passes, or the actor is stopped.
//! - The pool keeps `initial_threads` threads, boots more while starts wait, and stops the extra
//!   ones once they are idle.
//! - A thread that stops sending heartbeats is stuck, usually because an actor runs synchronous
//!   code that never yields. JavaScript cannot preempt it, so the pool refuses new work for the
//!   thread's actors and terminates it. Without this, actors that keep receiving requests would
//!   never go idle and would stay frozen until the process restarts.
//! - An actor counts as stopped only once its thread has left the actor's synchronous code, so that
//!   code never runs beside the actor's next generation on this node. Promises the actor left
//!   pending, and an Engine that gave up on this node, are not covered. A thread blocked in native
//!   code cannot be terminated, so its actors stay unavailable here until it returns.
//! - Boots back off only when the entrypoint is at fault, so an actor that crashes its threads
//!   cannot keep other actors from starting.
//!
//! [`WorkerThreads`] makes every decision. [`ActorWorkerPool`] adds the lock, the clock, and the
//! calls to the host.

mod metrics;
mod threads;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::convert::Infallible;
use std::sync::{Arc, Weak};
use std::time::Duration;

use anyhow::Result;
use parking_lot::Mutex;
use rivet_error::RivetError;
use rivet_metrics::{GaugeGuardExt, IntGaugeGuard};
use serde::Serialize;
use tokio::sync::oneshot;
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;

use self::metrics::{
	ACTOR_WORKER_LEASES, ACTOR_WORKER_LEASES_CAPACITY, ACTOR_WORKER_THREADS_CAPACITY, record_event,
};
use self::threads::{
	ActorGeneration, Effects, ParkedStart, Placement, STUCK_TICKS, ThreadEvent, WorkerThreads,
	ticks_to_secs,
};
use crate::actor::factory::ActorFactory;
use crate::actor::runtime_signals::{AskForTurn, RuntimeSignals};
use crate::error::{ActorLifecycle, ActorRuntime};
use crate::time::{Instant, sleep_until};

pub type WorkerId = u64;

/// How often a registered thread must send a heartbeat. The host reads it from `attachWorker`.
pub const WORKER_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug)]
pub struct ActorWorkerPoolConfig {
	initial_threads: usize,
	max_threads: usize,
	actors_per_thread: usize,
	detect_stuck_threads: bool,
}

impl ActorWorkerPoolConfig {
	/// The pool keeps `initial_threads` threads (clamped to `max_threads`), grows to
	/// `max_threads`, and places at most `actors_per_thread` generations on one thread.
	/// `detect_stuck_threads` turns the heartbeat watchdog on. Hosts turn it off while a
	/// debugger is attached, because a breakpoint pauses a thread's event loop.
	pub fn new(
		initial_threads: usize,
		max_threads: usize,
		actors_per_thread: usize,
		detect_stuck_threads: bool,
	) -> Result<Self> {
		for (name, value) in [
			("maxThreads", max_threads),
			("maxActorsPerThread", actors_per_thread),
		] {
			if value == 0 {
				return Err(ActorRuntime::InvalidOperation {
					operation: "worker_pool_config".to_owned(),
					reason: format!("{name} must be greater than zero"),
				}
				.build());
			}
		}
		Ok(Self {
			initial_threads: initial_threads.clamp(1, max_threads),
			max_threads,
			actors_per_thread,
			detect_stuck_threads,
		})
	}
}

/// Host operations the pool requests. Both are called without the pool lock held and must not
/// block: a host queues the work on its own event loop.
#[derive(Clone)]
pub struct ActorWorkerPoolCallbacks {
	spawn_worker: Arc<dyn Fn(WorkerId) -> Result<()> + Send + Sync>,
	terminate_worker: Arc<dyn Fn(WorkerId) -> Result<()> + Send + Sync>,
}

impl ActorWorkerPoolCallbacks {
	pub fn new(
		spawn_worker: impl Fn(WorkerId) -> Result<()> + Send + Sync + 'static,
		terminate_worker: impl Fn(WorkerId) -> Result<()> + Send + Sync + 'static,
	) -> Self {
		Self {
			spawn_worker: Arc::new(spawn_worker),
			terminate_worker: Arc::new(terminate_worker),
		}
	}
}

pub struct ActorWorkerPool {
	/// Actor name to configuration fingerprint, from the main thread's registry.
	expected_actors: BTreeMap<String, [u8; 32]>,
	callbacks: ActorWorkerPoolCallbacks,
	threads: Mutex<WorkerThreads>,
	_capacity: [IntGaugeGuard; 2],
}

impl ActorWorkerPool {
	pub(crate) fn new(
		config: ActorWorkerPoolConfig,
		expected_actors: impl IntoIterator<Item = (String, [u8; 32])>,
		callbacks: ActorWorkerPoolCallbacks,
	) -> Arc<Self> {
		let threads = config.max_threads as i64;
		Arc::new(Self {
			expected_actors: expected_actors.into_iter().collect(),
			callbacks,
			threads: Mutex::new(WorkerThreads::new(config)),
			_capacity: [
				ACTOR_WORKER_THREADS_CAPACITY.add_guard(threads),
				ACTOR_WORKER_LEASES_CAPACITY
					.add_guard(threads.saturating_mul(config.actors_per_thread as i64)),
			],
		})
	}

	/// Spawns the initial threads. The host must be able to resolve this pool before it
	/// runs the spawned threads, because each thread attaches to the pool when it boots.
	pub fn start(self: &Arc<Self>) {
		self.apply(|_, _, _| ());
	}

	/// Places one actor generation on a thread, waiting while a thread that could take it is
	/// booting, until `deadline` arrives or `cancel` fires. Fails at once with
	/// `actor.worker_threads_full` when no thread can take another actor at `max_threads`, and
	/// with `actor.worker_spawn_failed` while boots are backing off.
	pub(crate) async fn acquire(
		self: &Arc<Self>,
		actor_id: &str,
		generation: u32,
		actor_name: &str,
		deadline: Instant,
		cancel: &CancellationToken,
	) -> Result<ActorFactoryLease> {
		if !self.expected_actors.contains_key(actor_name) {
			return Err(ActorRuntime::NotRegistered {
				actor_name: actor_name.to_owned(),
			}
			.build());
		}
		let actor = ActorGeneration {
			actor_name: actor_name.to_owned(),
			actor_id: actor_id.to_owned(),
			generation,
		};
		let (reply, answer) = oneshot::channel();
		let start = ParkedStart {
			actor,
			deadline,
			cancel: cancel.clone(),
			reply,
		};
		self.apply(|threads, _, _| threads.park(start));
		// A lease that arrives once the start is over is dropped here, which frees its place.
		tokio::select! {
			biased;
			_ = cancel.cancelled() => Err(ActorLifecycle::Stopping.build()),
			_ = sleep_until(deadline) => Err(WorkerPoolError::AcquireTimedOut.build()),
			answer = answer => answer.unwrap_or_else(|_| Err(WorkerPoolError::AcquireTimedOut.build())),
		}
	}

	/// Registers a booted thread and its actor factories. `ask_for_turn` is called without the pool
	/// lock held.
	pub fn register_worker(
		self: &Arc<Self>,
		worker_id: WorkerId,
		factories: HashMap<String, Arc<ActorFactory>>,
		ask_for_turn: AskForTurn,
	) -> Result<()> {
		if let Err(error) = self.validate_factories(&factories) {
			self.worker_boot_failed(worker_id, format!("{error:#}"));
			return Err(error);
		}
		// Keeps what a refused thread handed over alive until the lock is released.
		let factories = Arc::new(factories);
		if !self.apply(|threads, _, _| {
			threads.register(worker_id, factories.clone(), ask_for_turn.clone())
		}) {
			return Err(WorkerPoolError::SpawnFailed {
				reason: format!(
					"worker thread {worker_id} is not booting; it registered too late or the pool shut down"
				),
			}
			.build());
		}
		record_event("registered");
		tracing::debug!(worker_id, "actor worker thread registered");
		Ok(())
	}

	/// Reports that a booting thread cannot host actors. The pool terminates it.
	pub fn worker_boot_failed(self: &Arc<Self>, worker_id: WorkerId, reason: String) {
		self.apply(|threads, now, effects| threads.fail_boot(worker_id, reason, now, effects));
	}

	/// Records that a registered thread's event loop is running. Heartbeats from a thread the
	/// pool no longer tracks are ignored.
	pub fn worker_heartbeat(self: &Arc<Self>, worker_id: WorkerId) {
		self.apply(|threads, _, _| threads.heartbeat(worker_id));
	}

	/// Reports that a thread's JavaScript can never run again, from the teardown of its
	/// environment. Fails every actor on it.
	pub fn worker_javascript_ended(self: &Arc<Self>, worker_id: WorkerId) {
		self.apply(|threads, _, _| threads.javascript_ended(worker_id));
	}

	/// Reports that a thread has exited or could not be spawned, which frees its place. Fails
	/// every actor still on it.
	pub fn worker_stopped(self: &Arc<Self>, worker_id: WorkerId, reason: String) {
		self.apply(|threads, now, effects| threads.exited(worker_id, reason, now, effects));
	}

	/// Rejects new starts and stops replacing threads. Threads stay registered so the actors
	/// on them can finish stopping. The host terminates them after the registry stops serving.
	pub fn shutdown(self: &Arc<Self>) {
		self.apply(|threads, _, _| threads.close());
	}

	/// Watches for threads that are stuck, idle, or never finish booting. The registry runs this
	/// while it serves.
	pub(crate) async fn watch_threads(self: &Arc<Self>) -> Infallible {
		let mut ticks = tokio::time::interval(WORKER_HEARTBEAT_INTERVAL);
		// Not `Skip`: the limits count ticks, so ticks must stay one interval apart, also right
		// after the process was paused.
		ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
		loop {
			ticks.tick().await;
			self.apply(WorkerThreads::tick);
		}
	}

	/// Changes the state with `event`, then carries out what follows from it. Nothing that can
	/// call back into the pool, such as a host callback or a lease's drop, runs under the lock.
	fn apply<R>(
		self: &Arc<Self>,
		event: impl FnOnce(&mut WorkerThreads, Instant, &mut Effects) -> R,
	) -> R {
		let mut effects = Effects::default();
		let mut threads = self.threads.lock();
		let now = Instant::now();
		let result = event(&mut threads, now, &mut effects);
		threads.settle(now, &mut effects);
		drop(threads);
		self.run_effects(effects);
		result
	}

	fn run_effects(self: &Arc<Self>, effects: Effects) {
		for event in effects.events {
			log_thread_event(event);
		}
		for (reply, result) in effects.replies {
			let lease = result.map(|placement| ActorFactoryLease {
				pool: Arc::downgrade(self),
				placement,
				_lease: ACTOR_WORKER_LEASES.inc_guard(),
			});
			// A start that gave up hands its lease back, and dropping it frees the place.
			let _ = reply.send(lease);
		}
		for worker_id in effects.terminate {
			if let Err(error) = (self.callbacks.terminate_worker)(worker_id) {
				tracing::warn!(worker_id, ?error, "failed to terminate actor worker thread");
			}
		}
		for worker_id in effects.spawn {
			record_event("spawn_requested");
			if let Err(error) = (self.callbacks.spawn_worker)(worker_id) {
				self.worker_stopped(worker_id, format!("{error:#}"));
			}
		}
	}

	fn validate_factories(&self, factories: &HashMap<String, Arc<ActorFactory>>) -> Result<()> {
		let mut found: Vec<_> = factories.keys().collect();
		found.sort();
		if !found.iter().copied().eq(self.expected_actors.keys()) {
			return Err(WorkerPoolError::SpawnFailed {
				reason: format!(
					"the worker thread registry has actors {found:?}, but the main registry has {:?}; the worker thread entrypoint (workerThreads.entrypoint, by default the file that calls setup()) must build the same registry",
					self.expected_actors.keys().collect::<Vec<_>>()
				),
			}
			.build());
		}
		for (name, expected) in &self.expected_actors {
			if factories[name].config().worker_pool_fingerprint() != *expected {
				return Err(WorkerPoolError::SpawnFailed {
					reason: format!(
						"actor {name:?} evaluated to a different configuration in the worker thread than in the main thread"
					),
				}
				.build());
			}
		}
		Ok(())
	}
}

fn log_thread_event(event: ThreadEvent) {
	match event {
		ThreadEvent::BootFailed {
			reason,
			retry_after,
		} => {
			record_event("spawn_failed");
			tracing::error!(
				%reason,
				retry_after_ms = retry_after.as_millis() as u64,
				"actor worker thread failed to start; check that the worker thread entrypoint (workerThreads.entrypoint, by default the file that calls setup()) imports without errors"
			);
		}
		ThreadEvent::Idle(worker_id) => {
			record_event("retired");
			tracing::info!(worker_id, "stopping an idle actor worker thread");
		}
		ThreadEvent::Stuck { worker_id, actors } => {
			record_event("stuck");
			tracing::error!(
				worker_id,
				actor_count = actors.len(),
				actors = %actor_names(&actors),
				silent_for_secs = ticks_to_secs(STUCK_TICKS),
				"actor worker thread is stuck; terminating it. One of its actors likely runs synchronous code that never yields"
			);
		}
		ThreadEvent::Exited {
			worker_id,
			host,
			requested: false,
			reason,
		} => {
			record_event("lost");
			tracing::warn!(
				worker_id,
				actor_count = host.actors.len(),
				actors = %actor_names(&host.actors),
				%reason,
				"actor worker thread exited; failing its actors"
			);
		}
		ThreadEvent::Exited {
			worker_id,
			requested: true,
			..
		} => tracing::debug!(worker_id, "actor worker thread exited"),
	}
}

fn actor_names(actors: &BTreeSet<ActorGeneration>) -> String {
	let names: Vec<_> = actors.iter().map(ToString::to_string).collect();
	names.join(", ")
}

/// One actor generation's lease on a worker thread. Dropping it frees the place, so the
/// registry keeps it alive until the actor task has finished.
pub(crate) struct ActorFactoryLease {
	pool: Weak<ActorWorkerPool>,
	placement: Placement,
	_lease: IntGaugeGuard,
}

impl ActorFactoryLease {
	pub(crate) fn factory(&self) -> Arc<ActorFactory> {
		self.placement.factory.clone()
	}

	pub(crate) fn signals(&self) -> RuntimeSignals {
		self.placement.signals.clone()
	}
}

impl Drop for ActorFactoryLease {
	fn drop(&mut self) {
		if let Some(pool) = self.pool.upgrade() {
			pool.apply(|threads, _, _| {
				threads.release(self.placement.worker_id, &self.placement.actor)
			});
		}
	}
}

#[derive(RivetError, Serialize)]
#[error("actor")]
enum WorkerPoolError {
	#[error(
		"worker_spawn_failed",
		"A worker thread failed to start.",
		"A worker thread failed to start: {reason}"
	)]
	SpawnFailed { reason: String },

	#[error(
		"worker_acquire_timed_out",
		"Timed out waiting for a worker thread to start."
	)]
	AcquireTimedOut,

	#[error(
		"worker_threads_full",
		"No worker thread can take another actor.",
		"No worker thread can take another actor. This registry is at its limit of {max_threads} threads (workerThreads.maxThreads), each for at most {actors_per_thread} actors (workerThreads.maxActorsPerThread), and a thread that stopped responding takes no new ones. Raise maxThreads, or run more processes."
	)]
	ThreadsFull {
		max_threads: usize,
		actors_per_thread: usize,
	},
}
