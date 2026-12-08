//! A fixed pool of foreign-runtime worker threads that host actor generations.
//!
//! The host runtime (Node.js or Bun) owns the threads: it spawns a thread when the pool asks
//! for one and reports when a thread stops. Core owns every placement decision. The pool has
//! `max_threads` slots, starts a thread in every slot as soon as it starts, and places each
//! actor generation on the least-loaded ready thread with a free slot. A thread hosts at most
//! `actors_per_thread` generations, counting generations that are starting or stopping.
//!
//! The pool never waits for a thread that is still booting while a ready thread has room, so
//! one slow or broken boot cannot stall starts on healthy threads. A start that finds no room
//! fails at once with `actor.worker_pool_full`, unless a booting thread will have room for it.
//! A thread that fails to boot leaves its slot empty for a backoff that doubles with every
//! consecutive failure, and starts that would need it fail with `actor.worker_spawn_failed`.
//! A thread that exits after it registered fails its actors through `worker_lost`. It is
//! replaced right away once it has stayed up, and otherwise counts as a failed boot, so an
//! entrypoint that crashes its thread soon after import cannot respawn in a tight loop.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::convert::Infallible;
use std::sync::{Arc, Weak};
use std::time::Duration;

use anyhow::Result;
use parking_lot::Mutex;
use rivet_error::RivetError;
use rivet_metrics::{
	GaugeGuardExt, IntGaugeGuard, REGISTRY,
	prometheus::{
		IntCounterVec, IntGauge, Opts, register_int_counter_vec_with_registry,
		register_int_gauge_with_registry,
	},
};
use serde::Serialize;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use crate::actor::factory::ActorFactory;
use crate::error::{ActorLifecycle, ActorRuntime};
use crate::time::{Instant, sleep_until};

pub type WorkerId = u64;

/// How long a spawned thread may take to import its entrypoint and register.
const WORKER_BOOT_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a registered thread must run before its exit no longer counts as a failed boot,
/// unless an actor generation already finished on it.
const WORKER_STAYED_UP_AFTER: Duration = Duration::from_secs(10);
const SPAWN_BACKOFF_INITIAL: Duration = Duration::from_secs(1);
const SPAWN_BACKOFF_MAX: Duration = Duration::from_secs(30);

lazy_static::lazy_static! {
	static ref ACTOR_WORKER_THREADS: IntGauge = register_int_gauge_with_registry!(
		Opts::new(
			"rivetkit_actor_worker_threads",
			"actor worker threads that are registered and accept actors",
		),
		*REGISTRY
	)
	.unwrap();

	static ref ACTOR_WORKER_THREADS_CAPACITY: IntGauge = register_int_gauge_with_registry!(
		Opts::new(
			"rivetkit_actor_worker_threads_capacity",
			"configured maximum number of actor worker threads",
		),
		*REGISTRY
	)
	.unwrap();

	static ref ACTOR_WORKER_LEASES: IntGauge = register_int_gauge_with_registry!(
		Opts::new(
			"rivetkit_actor_worker_leases",
			"actor generations assigned to a worker thread",
		),
		*REGISTRY
	)
	.unwrap();

	static ref ACTOR_WORKER_LEASES_CAPACITY: IntGauge = register_int_gauge_with_registry!(
		Opts::new(
			"rivetkit_actor_worker_leases_capacity",
			"configured maximum number of actor generations across all worker threads",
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

fn record_event(event: &'static str) {
	ACTOR_WORKER_EVENTS_TOTAL.with_label_values(&[event]).inc();
}

#[derive(Clone, Copy, Debug)]
pub struct ActorWorkerPoolConfig {
	actors_per_thread: usize,
	max_threads: usize,
}

impl ActorWorkerPoolConfig {
	pub fn new(actors_per_thread: usize, max_threads: usize) -> Result<Self> {
		if actors_per_thread == 0 || max_threads == 0 {
			return Err(ActorRuntime::InvalidOperation {
				operation: "worker_pool_config".to_owned(),
				reason: "actorsPerThread and maxThreads must be greater than zero".to_owned(),
			}
			.build());
		}
		Ok(Self {
			actors_per_thread,
			max_threads,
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

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
struct ActorGenerationKey {
	actor_id: String,
	generation: u32,
}

struct ReadyWorker {
	id: WorkerId,
	factories: Arc<HashMap<String, Arc<ActorFactory>>>,
	assignments: BTreeSet<ActorGenerationKey>,
	/// Cancelled when the thread exits. Every actor task placed on it observes this token.
	lost: CancellationToken,
	registered_at: Instant,
	/// Set once an actor generation finished on this thread while it was still running.
	finished_a_generation: bool,
	_registered: IntGaugeGuard,
}

impl ReadyWorker {
	/// A thread has stayed up once an actor generation finished on it, or once it ran for
	/// `WORKER_STAYED_UP_AFTER`. Only then does its exit stop counting as a failed boot.
	fn stayed_up(&self, now: Instant) -> bool {
		self.finished_a_generation || now >= self.registered_at + WORKER_STAYED_UP_AFTER
	}
}

enum Slot {
	Empty { not_before: Instant },
	Starting { id: WorkerId, deadline: Instant },
	Ready(ReadyWorker),
}

struct PoolState {
	slots: Vec<Slot>,
	next_worker_id: WorkerId,
	/// Starts parked until a booting thread registers. A start parks only while fewer starts
	/// are parked than the booting threads could host. Nothing is reserved for a parked
	/// start: when a thread registers, any start may take its places.
	parked: usize,
	consecutive_spawn_failures: u32,
	last_spawn_failure: Option<String>,
	full: bool,
	closed: bool,
}

/// Effects decided under the lock and run after it is released.
#[derive(Default)]
struct HostEffects {
	spawn: Vec<WorkerId>,
	terminate: Vec<WorkerId>,
}

pub struct ActorWorkerPool {
	config: ActorWorkerPoolConfig,
	/// Actor name to configuration fingerprint, from the main thread's registry.
	expected_actors: BTreeMap<String, String>,
	callbacks: ActorWorkerPoolCallbacks,
	state: Mutex<PoolState>,
	changed: Notify,
	/// Wakes `enforce_boot_deadlines` when a thread starts booting.
	boot_started: Notify,
}

impl ActorWorkerPool {
	pub fn new(
		config: ActorWorkerPoolConfig,
		expected_actors: impl IntoIterator<Item = (String, String)>,
		callbacks: ActorWorkerPoolCallbacks,
	) -> Arc<Self> {
		ACTOR_WORKER_THREADS_CAPACITY.set(config.max_threads as i64);
		ACTOR_WORKER_LEASES_CAPACITY.set((config.max_threads * config.actors_per_thread) as i64);
		let now = Instant::now();
		Arc::new(Self {
			config,
			expected_actors: expected_actors.into_iter().collect(),
			callbacks,
			state: Mutex::new(PoolState {
				slots: (0..config.max_threads)
					.map(|_| Slot::Empty { not_before: now })
					.collect(),
				next_worker_id: 1,
				parked: 0,
				consecutive_spawn_failures: 0,
				last_spawn_failure: None,
				full: false,
				closed: false,
			}),
			changed: Notify::new(),
			boot_started: Notify::new(),
		})
	}

	/// Spawns a thread in every slot. The host must be able to resolve this pool before it
	/// runs the spawned threads, because each thread attaches to the pool when it boots.
	pub fn start(&self) {
		let effects = {
			let mut state = self.state.lock();
			let mut effects = HostEffects::default();
			self.fill_empty_slots(&mut state, Instant::now(), &mut effects);
			effects
		};
		self.run_effects(effects);
	}

	/// Reserves a thread for one actor generation. Fails fast when the pool is full or its
	/// threads cannot boot, and waits only for a thread that is booting into a free slot.
	/// Gives up at `deadline` or when `cancel` fires, for example when the actor is stopped
	/// while it waits.
	pub async fn acquire(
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
		let actor = ActorGenerationKey {
			actor_id: actor_id.to_owned(),
			generation,
		};
		let mut parked = ParkedStart {
			pool: Arc::downgrade(self),
			parked: false,
		};

		loop {
			if cancel.is_cancelled() {
				return Err(ActorLifecycle::Stopping.build());
			}
			let notified = self.changed.notified();
			tokio::pin!(notified);
			notified.as_mut().enable();

			let now = Instant::now();
			let mut effects = HostEffects::default();
			// Coverage check and parking happen under one lock, so two starts can never
			// both count on the last free slot of a booting thread.
			let decision = {
				let mut state = self.state.lock();
				parked.unpark(&mut state);
				let decision = self.decide(&mut state, &actor, actor_name, now, &mut effects);
				if matches!(decision, Decision::Park { .. }) {
					state.parked += 1;
					parked.parked = true;
				}
				decision
			};
			self.run_effects(effects);

			let wake_at = match decision {
				Decision::Placed(lease) => return Ok(lease),
				Decision::Failed(error) => return Err(error),
				Decision::Park { boot_deadline } => deadline.min(boot_deadline),
			};

			tokio::select! {
				_ = &mut notified => {}
				_ = cancel.cancelled() => {
					return Err(ActorLifecycle::Stopping.build());
				}
				_ = sleep_until(wake_at) => {
					if Instant::now() >= deadline {
						return Err(WorkerPoolError::AcquireTimedOut.build());
					}
				}
			}
		}
	}

	fn decide(
		self: &Arc<Self>,
		state: &mut PoolState,
		actor: &ActorGenerationKey,
		actor_name: &str,
		now: Instant,
		effects: &mut HostEffects,
	) -> Decision {
		if state.closed {
			return Decision::Failed(ActorLifecycle::Stopping.build());
		}
		self.expire_boots(state, now, effects);
		self.fill_empty_slots(state, now, effects);

		if let Some(lease) = self.reserve(state, actor, actor_name) {
			if state.full {
				state.full = false;
				tracing::info!("actor worker pool has free slots again");
			}
			return Decision::Placed(lease);
		}

		let mut booting_slots = 0;
		let mut boot_deadline = None::<Instant>;
		for slot in &state.slots {
			if let Slot::Starting { deadline, .. } = slot {
				booting_slots += self.config.actors_per_thread;
				boot_deadline = Some(boot_deadline.map_or(*deadline, |d| d.min(*deadline)));
			}
		}
		if state.parked < booting_slots
			&& let Some(boot_deadline) = boot_deadline
		{
			return Decision::Park { boot_deadline };
		}

		let backing_off = state
			.slots
			.iter()
			.any(|slot| matches!(slot, Slot::Empty { not_before } if *not_before > now));
		if backing_off && let Some(reason) = &state.last_spawn_failure {
			record_event("start_rejected_spawn_failed");
			return Decision::Failed(
				WorkerPoolError::SpawnFailed {
					reason: reason.clone(),
				}
				.build(),
			);
		}

		record_event("start_rejected_full");
		if !state.full {
			state.full = true;
			tracing::warn!(
				max_threads = self.config.max_threads,
				actors_per_thread = self.config.actors_per_thread,
				"actor worker pool is full; rejecting actor starts until a slot frees. Raise workerThreads.maxThreads or workerThreads.actorsPerThread, or add nodes"
			);
		}
		Decision::Failed(
			WorkerPoolError::Full {
				max_threads: self.config.max_threads,
				actors_per_thread: self.config.actors_per_thread,
			}
			.build(),
		)
	}

	/// Registers a booted thread and its actor factories into the slot reserved for it.
	pub fn register_worker(
		self: &Arc<Self>,
		worker_id: WorkerId,
		factories: HashMap<String, Arc<ActorFactory>>,
	) -> Result<WorkerRegistration> {
		if let Err(error) = self.validate_factories(&factories) {
			self.worker_stopped(worker_id, format!("{error:#}"));
			return Err(error);
		}

		{
			let mut state = self.state.lock();
			if state.closed {
				return Err(ActorLifecycle::Stopping.build());
			}
			let Some(slot) = state
				.slots
				.iter_mut()
				.find(|slot| matches!(slot, Slot::Starting { id, .. } if *id == worker_id))
			else {
				return Err(WorkerPoolError::SpawnFailed {
					reason: format!(
						"worker thread {worker_id} is not booting; it timed out or the pool replaced it"
					),
				}
				.build());
			};
			*slot = Slot::Ready(ReadyWorker {
				id: worker_id,
				factories: Arc::new(factories),
				assignments: BTreeSet::new(),
				lost: CancellationToken::new(),
				registered_at: Instant::now(),
				finished_a_generation: false,
				_registered: ACTOR_WORKER_THREADS.inc_guard(),
			});
			// The failure count resets only once a thread stays up, because a thread that
			// crashes right after it registers is still a failed boot.
			state.last_spawn_failure = None;
		}
		record_event("registered");
		tracing::debug!(worker_id, "actor worker thread registered");
		self.changed.notify_waiters();
		Ok(WorkerRegistration {
			pool: Arc::downgrade(self),
			worker_id,
		})
	}

	/// Reports that a thread stopped, from the host or from the thread's own environment
	/// teardown. A booting thread counts as a failed spawn. A registered thread fails every
	/// actor placed on it. It is replaced at once if it stayed up, and otherwise counts as a
	/// failed spawn. Repeated reports for one thread are ignored.
	pub fn worker_stopped(&self, worker_id: WorkerId, reason: String) {
		let now = Instant::now();
		let mut effects = HostEffects::default();
		let lost = {
			let mut state = self.state.lock();
			let Some(index) = state.slots.iter().position(|slot| match slot {
				Slot::Starting { id, .. } => *id == worker_id,
				Slot::Ready(worker) => worker.id == worker_id,
				Slot::Empty { .. } => false,
			}) else {
				return;
			};
			let lost = match &state.slots[index] {
				Slot::Starting { .. } => {
					self.record_spawn_failure(&mut state, index, reason.clone(), now);
					None
				}
				Slot::Ready(_) => {
					let Slot::Ready(worker) =
						std::mem::replace(&mut state.slots[index], Slot::Empty { not_before: now })
					else {
						unreachable!("slot matched Ready above");
					};
					if worker.stayed_up(now) {
						state.consecutive_spawn_failures = 0;
					} else {
						let uptime = now.saturating_duration_since(worker.registered_at);
						self.record_spawn_failure(
							&mut state,
							index,
							format!(
								"worker thread exited {}ms after it registered: {reason}",
								uptime.as_millis()
							),
							now,
						);
					}
					Some(worker)
				}
				Slot::Empty { .. } => unreachable!("slot position excludes Empty"),
			};
			self.fill_empty_slots(&mut state, now, &mut effects);
			lost
		};

		if let Some(worker) = lost {
			record_event("lost");
			if worker.assignments.is_empty() {
				tracing::debug!(worker_id, %reason, "actor worker thread exited");
			} else {
				tracing::warn!(
					worker_id,
					actor_count = worker.assignments.len(),
					%reason,
					"actor worker thread exited; failing its actors"
				);
			}
			worker.lost.cancel();
		}
		self.changed.notify_waiters();
		self.run_effects(effects);
	}

	/// Rejects new starts and stops replacing threads. Threads stay registered so the actors
	/// on them can finish stopping. The host terminates them after the registry stops serving.
	pub fn shutdown(&self) {
		self.state.lock().closed = true;
		self.changed.notify_waiters();
	}

	fn reserve(
		self: &Arc<Self>,
		state: &mut PoolState,
		actor: &ActorGenerationKey,
		actor_name: &str,
	) -> Option<ActorFactoryLease> {
		let worker = state
			.slots
			.iter_mut()
			.filter_map(|slot| match slot {
				Slot::Ready(worker) if worker.assignments.len() < self.config.actors_per_thread => {
					Some(worker)
				}
				Slot::Ready(_) | Slot::Empty { .. } | Slot::Starting { .. } => None,
			})
			.min_by_key(|worker| (worker.assignments.len(), worker.id))?;
		let factory = worker.factories.get(actor_name)?.clone();
		worker.assignments.insert(actor.clone());
		Some(ActorFactoryLease {
			pool: Arc::downgrade(self),
			actor: actor.clone(),
			worker_id: worker.id,
			factory,
			worker_lost: worker.lost.clone(),
			_lease: ACTOR_WORKER_LEASES.inc_guard(),
		})
	}

	/// Frees a generation's place. A generation that finished on a running thread shows the
	/// thread stays up, so the spawn failure count resets.
	fn release(&self, actor: &ActorGenerationKey, worker_id: WorkerId) {
		let freed = {
			let mut state = self.state.lock();
			let freed = state.slots.iter_mut().any(|slot| {
				if let Slot::Ready(worker) = slot
					&& worker.id == worker_id
					&& worker.assignments.remove(actor)
				{
					worker.finished_a_generation = true;
					true
				} else {
					false
				}
			});
			if freed {
				state.consecutive_spawn_failures = 0;
			}
			freed
		};
		if freed {
			self.changed.notify_waiters();
		}
	}

	/// Fails each boot at its deadline, also when no start is waiting to notice it, so a hung
	/// boot cannot hold its slot forever. Sleeps until the earliest boot deadline and wakes
	/// early when a new boot starts. The registry runs this while it serves.
	pub(crate) async fn enforce_boot_deadlines(&self) -> Infallible {
		loop {
			let boot_started = self.boot_started.notified();
			tokio::pin!(boot_started);
			boot_started.as_mut().enable();

			let mut effects = HostEffects::default();
			let next_deadline = {
				let mut state = self.state.lock();
				self.expire_boots(&mut state, Instant::now(), &mut effects);
				state
					.slots
					.iter()
					.filter_map(|slot| match slot {
						Slot::Starting { deadline, .. } => Some(*deadline),
						Slot::Empty { .. } | Slot::Ready(_) => None,
					})
					.min()
			};
			self.run_effects(effects);

			match next_deadline {
				Some(deadline) => {
					tokio::select! {
						_ = &mut boot_started => {}
						_ = sleep_until(deadline) => {}
					}
				}
				None => boot_started.await,
			}
		}
	}

	/// Fails every boot that passed its deadline and asks the host to terminate its thread.
	fn expire_boots(&self, state: &mut PoolState, now: Instant, effects: &mut HostEffects) {
		for index in 0..state.slots.len() {
			if let Slot::Starting { id, deadline } = state.slots[index]
				&& deadline <= now
			{
				let reason = format!(
					"worker thread did not register within {}s",
					WORKER_BOOT_TIMEOUT.as_secs()
				);
				self.record_spawn_failure(state, index, reason, now);
				effects.terminate.push(id);
			}
		}
	}

	fn fill_empty_slots(&self, state: &mut PoolState, now: Instant, effects: &mut HostEffects) {
		if state.closed {
			return;
		}
		for index in 0..state.slots.len() {
			if let Slot::Empty { not_before } = state.slots[index]
				&& not_before <= now
			{
				let id = state.next_worker_id;
				state.next_worker_id += 1;
				state.slots[index] = Slot::Starting {
					id,
					deadline: now + WORKER_BOOT_TIMEOUT,
				};
				effects.spawn.push(id);
			}
		}
	}

	fn record_spawn_failure(
		&self,
		state: &mut PoolState,
		index: usize,
		reason: String,
		now: Instant,
	) {
		state.consecutive_spawn_failures = state.consecutive_spawn_failures.saturating_add(1);
		let backoff = SPAWN_BACKOFF_INITIAL
			.saturating_mul(1 << (state.consecutive_spawn_failures - 1).min(16))
			.min(SPAWN_BACKOFF_MAX);
		record_event("spawn_failed");
		tracing::error!(
			%reason,
			retry_after_ms = backoff.as_millis() as u64,
			"actor worker thread failed to start; check that workerThreads.entrypoint imports without errors"
		);
		state.last_spawn_failure = Some(reason);
		state.slots[index] = Slot::Empty {
			not_before: now + backoff,
		};
	}

	fn run_effects(&self, effects: HostEffects) {
		for worker_id in effects.terminate {
			if let Err(error) = (self.callbacks.terminate_worker)(worker_id) {
				tracing::warn!(worker_id, ?error, "failed to terminate actor worker thread");
			}
		}
		if !effects.spawn.is_empty() {
			self.boot_started.notify_waiters();
		}
		for worker_id in effects.spawn {
			record_event("spawn_requested");
			if let Err(error) = (self.callbacks.spawn_worker)(worker_id) {
				self.worker_stopped(worker_id, format!("{error:#}"));
			}
		}
	}

	fn validate_factories(&self, factories: &HashMap<String, Arc<ActorFactory>>) -> Result<()> {
		let names_match = factories.len() == self.expected_actors.len()
			&& self
				.expected_actors
				.keys()
				.all(|name| factories.contains_key(name));
		if !names_match {
			let mut found: Vec<_> = factories.keys().cloned().collect();
			found.sort();
			return Err(WorkerPoolError::SpawnFailed {
				reason: format!(
					"the worker thread registry has actors {found:?}, but the main registry has {:?}; workerThreads.entrypoint must export the same registry",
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

enum Decision {
	Placed(ActorFactoryLease),
	Park { boot_deadline: Instant },
	Failed(anyhow::Error),
}

/// Counts a start parked for a booting thread, and uncounts it when the start wakes up or
/// its future is dropped.
struct ParkedStart {
	pool: Weak<ActorWorkerPool>,
	parked: bool,
}

impl ParkedStart {
	fn unpark(&mut self, state: &mut PoolState) {
		if self.parked {
			self.parked = false;
			state.parked = state.parked.saturating_sub(1);
		}
	}
}

impl Drop for ParkedStart {
	fn drop(&mut self) {
		if !self.parked {
			return;
		}
		if let Some(pool) = self.pool.upgrade() {
			let mut state = pool.state.lock();
			self.unpark(&mut state);
		}
	}
}

/// One actor generation's place on a worker thread. Dropping it frees the place, so the
/// registry keeps it alive until the actor task has finished.
pub struct ActorFactoryLease {
	pool: Weak<ActorWorkerPool>,
	actor: ActorGenerationKey,
	worker_id: WorkerId,
	factory: Arc<ActorFactory>,
	worker_lost: CancellationToken,
	_lease: IntGaugeGuard,
}

impl ActorFactoryLease {
	pub fn factory(&self) -> Arc<ActorFactory> {
		self.factory.clone()
	}

	/// Cancelled when the thread hosting this generation exits.
	pub fn worker_lost(&self) -> CancellationToken {
		self.worker_lost.clone()
	}

	pub fn worker_id(&self) -> WorkerId {
		self.worker_id
	}
}

impl Drop for ActorFactoryLease {
	fn drop(&mut self) {
		if let Some(pool) = self.pool.upgrade() {
			pool.release(&self.actor, self.worker_id);
		}
	}
}

/// Handle a registered thread keeps to report its own teardown.
#[derive(Clone)]
pub struct WorkerRegistration {
	pool: Weak<ActorWorkerPool>,
	worker_id: WorkerId,
}

impl WorkerRegistration {
	pub fn worker_id(&self) -> WorkerId {
		self.worker_id
	}

	/// Called when the thread's JavaScript environment is torn down.
	pub fn environment_dropped(&self) {
		if let Some(pool) = self.pool.upgrade() {
			pool.worker_stopped(
				self.worker_id,
				"worker thread environment was torn down".to_owned(),
			);
		}
	}
}

#[derive(RivetError, Serialize)]
#[error("actor")]
enum WorkerPoolError {
	#[error(
		"worker_pool_full",
		"Every worker thread is at its actor limit.",
		"Every worker thread is at its actor limit ({max_threads} threads with {actors_per_thread} actors each)."
	)]
	Full {
		max_threads: usize,
		actors_per_thread: usize,
	},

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
}

