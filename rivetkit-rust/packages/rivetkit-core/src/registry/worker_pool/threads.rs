//! The worker pool's state: which threads exist, which actors run on them, and which starts wait
//! for a thread.
//!
//! Every method only changes state. The caller holds the lock, passes the time in, and carries
//! out the [`Effects`] after it has released the lock.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use rivet_metrics::{GaugeGuardExt, IntGaugeGuard};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::metrics::{ACTOR_WORKER_THREADS, record_event};
use super::{
	ActorFactoryLease, ActorWorkerPoolConfig, WORKER_HEARTBEAT_INTERVAL, WorkerId, WorkerPoolError,
};
use crate::actor::factory::ActorFactory;
use crate::actor::runtime_signals::{AskForTurn, RuntimeSignals};
use crate::error::ActorLifecycle;
use crate::time::Instant;

// The limits below count watchdog ticks, one per `WORKER_HEARTBEAT_INTERVAL`. `n` ticks span at
// least `n - 1` intervals. Counting ticks instead of comparing clocks makes a pause of the whole
// process (a suspended container, Ctrl-Z) cost one tick, however long it lasts.

/// A thread has 30 s to import its entrypoint, register and, after a failed boot, send a heartbeat.
const BOOT_TICKS: u32 = 7;
/// A thread above `initial_threads` stops once no actor ran on it for 30 s.
const IDLE_TICKS: u32 = 7;
/// A thread that was silent for 10 s is probably blocked, so it takes no new actors.
const SUSPECT_TICKS: u32 = 3;
/// A thread that was silent for 60 s is stuck. This limits how long synchronous code may block a
/// thread, and equals the default `actionTimeout`, so by then the caller of the blocking action
/// already received `actor.action_timed_out`. Under 2.25x CPU overload the worst measured
/// event-loop delay was about 1 s.
pub(super) const STUCK_TICKS: u32 = 13;

const BOOT_BACKOFF_INITIAL: Duration = Duration::from_secs(1);
const BOOT_BACKOFF_MAX: Duration = Duration::from_secs(30);

/// One actor generation, shown as `name/id` in logs.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(super) struct ActorGeneration {
	pub(super) actor_name: String,
	pub(super) actor_id: String,
	pub(super) generation: u32,
}

impl fmt::Display for ActorGeneration {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "{}/{}", self.actor_name, self.actor_id)
	}
}

enum WorkerThread {
	/// `host` is set once the thread registered but still has to prove itself with a heartbeat,
	/// which the pool asks for after a failed boot.
	Booting {
		ticks: u32,
		host: Option<ActorHost>,
	},
	Ready(ReadyThread),
	/// Its JavaScript ended by itself. The exit report follows and tells why.
	Exiting(ActorHost),
	/// Told to stop, and told again on every tick, because a request can arrive before the thread
	/// was spawned or fail. The host keeps its actors until their JavaScript has ended.
	Stopping(Option<ActorHost>),
}

impl WorkerThread {
	/// Whether its JavaScript has ended, so only the exit report is missing.
	fn has_ended(&self) -> bool {
		match self {
			Self::Exiting(_) => true,
			Self::Stopping(Some(host)) => host.signals.lost.is_cancelled(),
			Self::Booting { .. } | Self::Ready(_) | Self::Stopping(None) => false,
		}
	}

	fn stop(&mut self) {
		let host = match std::mem::replace(self, Self::Stopping(None)) {
			Self::Booting { host, .. } | Self::Stopping(host) => host,
			Self::Ready(ReadyThread { host, .. }) | Self::Exiting(host) => Some(host),
		};
		if let Some(host) = &host {
			host.signals.refuses_work.cancel();
		}
		*self = Self::Stopping(host);
	}
}

struct ReadyThread {
	host: ActorHost,
	/// Ticks since the last heartbeat.
	silent_ticks: u32,
	/// Ticks without an actor since the last placement.
	idle_ticks: u32,
	_registered: IntGaugeGuard,
}

impl ReadyThread {
	fn new(host: ActorHost) -> Self {
		Self {
			host,
			silent_ticks: 0,
			idle_ticks: 0,
			_registered: ACTOR_WORKER_THREADS.inc_guard(),
		}
	}
}

pub(super) struct ActorHost {
	factories: Arc<HashMap<String, Arc<ActorFactory>>>,
	/// No longer changes once the thread stops, so it names the actors that were on it.
	pub(super) actors: BTreeSet<ActorGeneration>,
	signals: RuntimeSignals,
}

/// A start waiting for a thread. Dropping `reply` tells it that it is over.
pub(super) struct ParkedStart {
	pub(super) actor: ActorGeneration,
	pub(super) deadline: Instant,
	pub(super) cancel: CancellationToken,
	pub(super) reply: LeaseReply,
}

impl ParkedStart {
	fn is_over(&self, now: Instant) -> bool {
		self.reply.is_closed() || self.cancel.is_cancelled() || now >= self.deadline
	}
}

pub(super) type LeaseReply = oneshot::Sender<Result<ActorFactoryLease>>;

/// A place taken on a thread. The pool wraps it in an `ActorFactoryLease`, which frees it on drop.
pub(super) struct Placement {
	pub(super) worker_id: WorkerId,
	pub(super) actor: ActorGeneration,
	pub(super) factory: Arc<ActorFactory>,
	pub(super) signals: RuntimeSignals,
}

/// Whether the entrypoint can keep a thread running. It is one fact for the whole pool, because
/// every thread loads the same entrypoint.
enum BootHealth {
	/// No thread has sent a heartbeat yet, so even a thread that exits with actors on it may have
	/// crashed because of the entrypoint.
	Unproven,
	Proven,
	/// A boot failed. One thread at a time boots, until one younger than `newest_thread`, the
	/// newest one at the last failure, proves itself with a heartbeat.
	Failing {
		failures: u32,
		newest_thread: WorkerId,
		retry_at: Instant,
		reason: String,
	},
}

/// Something to log and count.
pub(super) enum ThreadEvent {
	BootFailed {
		reason: String,
		retry_after: Duration,
	},
	Idle(WorkerId),
	Stuck {
		worker_id: WorkerId,
		actors: BTreeSet<ActorGeneration>,
	},
	/// `requested` when the pool had told the thread to stop.
	Exited {
		worker_id: WorkerId,
		host: ActorHost,
		requested: bool,
		reason: String,
	},
}

/// What a state change asks the pool to do once the lock is released.
#[derive(Default)]
pub(super) struct Effects {
	pub(super) events: Vec<ThreadEvent>,
	pub(super) replies: Vec<(LeaseReply, Result<Placement>)>,
	pub(super) terminate: Vec<WorkerId>,
	pub(super) spawn: Vec<WorkerId>,
}

pub(super) struct WorkerThreads {
	config: ActorWorkerPoolConfig,
	/// Every thread the host has not reported as exited, oldest first because ids only grow. Never
	/// more than `max_threads`.
	threads: BTreeMap<WorkerId, WorkerThread>,
	last_worker_id: WorkerId,
	/// Oldest first.
	parked: VecDeque<ParkedStart>,
	boot_health: BootHealth,
	closed: bool,
}

impl WorkerThreads {
	pub(super) fn new(config: ActorWorkerPoolConfig) -> Self {
		Self {
			config,
			threads: BTreeMap::new(),
			last_worker_id: 0,
			parked: VecDeque::new(),
			boot_health: BootHealth::Unproven,
			closed: false,
		}
	}

	/// Places the waiting starts, boots the threads that are missing, and refuses the starts that
	/// no thread will have room for soon. The caller runs it after every other method, under the same
	/// lock, so no start waits while a thread has room.
	pub(super) fn settle(&mut self, now: Instant, effects: &mut Effects) {
		if self.closed {
			self.refuse_parked_after(0, effects);
			return;
		}

		self.parked.retain(|start| !start.is_over(now));
		while !self.parked.is_empty()
			&& let Some(worker_id) = self.choose_thread()
			&& let Some(start) = self.parked.pop_front()
		{
			let placement = self.place(worker_id, start.actor);
			effects.replies.push((start.reply, placement));
		}

		let booting = self.boot_missing_threads(now, effects);
		// A thread whose JavaScript ended exits within milliseconds, and then another may boot.
		let ending = self.threads.values().filter(|thread| thread.has_ended());
		let coming = booting + ending.count();
		self.refuse_parked_after(coming * self.config.actors_per_thread, effects);
	}

	/// The thread the next start goes to, or `None` when no responsive thread has room.
	///
	/// The `initial_threads` oldest threads share the load evenly, so a blocked actor has few
	/// neighbours. Younger threads fill up one at a time, so they empty, and stop, as load falls.
	fn choose_thread(&self) -> Option<WorkerId> {
		let ActorWorkerPoolConfig {
			initial_threads,
			actors_per_thread,
			..
		} = self.config;
		self.threads
			.iter()
			.filter_map(|(worker_id, thread)| match thread {
				WorkerThread::Ready(thread) => Some((*worker_id, thread)),
				WorkerThread::Booting { .. }
				| WorkerThread::Exiting(_)
				| WorkerThread::Stopping(_) => None,
			})
			.enumerate()
			.filter(|(_, (_, thread))| {
				thread.host.actors.len() < actors_per_thread && thread.silent_ticks < SUSPECT_TICKS
			})
			.min_by_key(|(age_rank, (worker_id, thread))| {
				let spreads = *age_rank < initial_threads;
				let load = thread.host.actors.len();
				let order = if spreads {
					load
				} else {
					actors_per_thread - load
				};
				(!spreads, order, *worker_id)
			})
			.map(|(_, (worker_id, _))| worker_id)
	}

	/// Takes a place for `actor` on a ready thread. Every thread registers the same actors.
	fn place(&mut self, worker_id: WorkerId, actor: ActorGeneration) -> Result<Placement> {
		let Some(WorkerThread::Ready(thread)) = self.threads.get_mut(&worker_id) else {
			return Err(self.refusal(false));
		};
		let Some(factory) = thread.host.factories.get(&actor.actor_name).cloned() else {
			return Err(self.refusal(false));
		};
		thread.host.actors.insert(actor.clone());
		thread.idle_ticks = 0;
		Ok(Placement {
			worker_id,
			actor,
			factory,
			signals: thread.host.signals.clone(),
		})
	}

	/// Boots threads up to `initial_threads`, and beyond it for the waiting starts. Returns how
	/// many threads are booting.
	fn boot_missing_threads(&mut self, now: Instant, effects: &mut Effects) -> usize {
		let (booting, ready) = self.count_booting_and_ready();
		let for_initial = self.config.initial_threads.saturating_sub(booting + ready);
		let for_parked = self
			.parked
			.len()
			.div_ceil(self.config.actors_per_thread)
			.saturating_sub(booting);
		let room = self.config.max_threads.saturating_sub(self.threads.len());
		let wanted = for_initial.max(for_parked).min(room);
		let boots = match &self.boot_health {
			BootHealth::Unproven | BootHealth::Proven => wanted,
			BootHealth::Failing { retry_at, .. } if *retry_at <= now && booting == 0 => {
				wanted.min(1)
			}
			BootHealth::Failing { .. } => 0,
		};
		for _ in 0..boots {
			self.last_worker_id += 1;
			let thread = WorkerThread::Booting {
				ticks: 0,
				host: None,
			};
			self.threads.insert(self.last_worker_id, thread);
			effects.spawn.push(self.last_worker_id);
		}
		booting + boots
	}

	fn count_booting_and_ready(&self) -> (usize, usize) {
		let (mut booting, mut ready) = (0, 0);
		for thread in self.threads.values() {
			match thread {
				WorkerThread::Booting { .. } => booting += 1,
				WorkerThread::Ready(_) => ready += 1,
				WorkerThread::Exiting(_) | WorkerThread::Stopping(_) => {}
			}
		}
		(booting, ready)
	}

	fn refuse_parked_after(&mut self, kept: usize, effects: &mut Effects) {
		let refused = self.parked.split_off(kept.min(self.parked.len()));
		if refused.is_empty() {
			return;
		}
		// At the limit, a working boot would not help either.
		let (_, ready) = self.count_booting_and_ready();
		let full = ready > 0 && self.threads.len() >= self.config.max_threads;
		for start in refused {
			effects.replies.push((start.reply, Err(self.refusal(full))));
		}
	}

	fn refusal(&self, full: bool) -> anyhow::Error {
		if self.closed {
			return ActorLifecycle::Stopping.build();
		}
		match &self.boot_health {
			BootHealth::Failing { reason, .. } if !full => {
				record_event("start_rejected_spawn_failed");
				WorkerPoolError::SpawnFailed {
					reason: reason.clone(),
				}
				.build()
			}
			BootHealth::Unproven | BootHealth::Proven | BootHealth::Failing { .. } => {
				record_event("start_rejected_full");
				WorkerPoolError::ThreadsFull {
					max_threads: self.config.max_threads,
					actors_per_thread: self.config.actors_per_thread,
				}
				.build()
			}
		}
	}

	pub(super) fn park(&mut self, start: ParkedStart) {
		self.parked.push_back(start);
	}

	/// Frees the actor's place. Its thread may already be gone.
	pub(super) fn release(&mut self, worker_id: WorkerId, actor: &ActorGeneration) {
		if let Some(WorkerThread::Ready(thread)) = self.threads.get_mut(&worker_id) {
			thread.host.actors.remove(actor);
		}
	}

	/// Turns a booting thread into a ready one, or after a failed boot into one that still has to
	/// prove itself. Returns `false` when the pool no longer waits for this thread.
	pub(super) fn register(
		&mut self,
		worker_id: WorkerId,
		factories: Arc<HashMap<String, Arc<ActorFactory>>>,
		ask_for_turn: AskForTurn,
	) -> bool {
		let Some(WorkerThread::Booting { host, .. }) = self.threads.get_mut(&worker_id) else {
			return false;
		};
		if self.closed || host.is_some() {
			return false;
		}
		let registered = ActorHost {
			factories,
			actors: BTreeSet::new(),
			signals: RuntimeSignals::new(ask_for_turn),
		};
		if matches!(self.boot_health, BootHealth::Failing { .. }) {
			*host = Some(registered);
		} else {
			let thread = WorkerThread::Ready(ReadyThread::new(registered));
			self.threads.insert(worker_id, thread);
		}
		true
	}

	pub(super) fn heartbeat(&mut self, worker_id: WorkerId) {
		match self.threads.get_mut(&worker_id) {
			Some(WorkerThread::Ready(thread)) => {
				thread.silent_ticks = 0;
				// A thread that already ran does not show that new ones boot.
				if matches!(self.boot_health, BootHealth::Unproven) {
					self.boot_health = BootHealth::Proven;
				}
			}
			Some(WorkerThread::Booting { host, .. }) => {
				if let Some(host) = host.take() {
					let thread = WorkerThread::Ready(ReadyThread::new(host));
					self.threads.insert(worker_id, thread);
					let older_than_failure = matches!(
						&self.boot_health,
						BootHealth::Failing { newest_thread, .. } if worker_id <= *newest_thread
					);
					if !older_than_failure {
						self.boot_health = BootHealth::Proven;
					}
				}
			}
			Some(WorkerThread::Exiting(_) | WorkerThread::Stopping(_)) | None => {}
		}
	}

	/// Stops a booting thread that cannot host actors.
	pub(super) fn fail_boot(
		&mut self,
		worker_id: WorkerId,
		reason: String,
		now: Instant,
		effects: &mut Effects,
	) {
		if let Some(WorkerThread::Booting { .. }) = self.threads.get(&worker_id) {
			self.threads.insert(worker_id, WorkerThread::Stopping(None));
			effects.terminate.push(worker_id);
			self.back_off(reason, now, effects);
		}
	}

	/// Fails the actors on a thread whose JavaScript can never run again. The thread itself keeps
	/// its place until it has exited.
	pub(super) fn javascript_ended(&mut self, worker_id: WorkerId) {
		let thread = match self.threads.remove(&worker_id) {
			Some(WorkerThread::Ready(thread)) => WorkerThread::Exiting(thread.host),
			Some(thread) => thread,
			None => return,
		};
		if let WorkerThread::Exiting(host) | WorkerThread::Stopping(Some(host)) = &thread {
			host.signals.mark_lost();
		}
		self.threads.insert(worker_id, thread);
	}

	/// Forgets a thread that exited. The entrypoint is at fault when the thread never registered,
	/// when no actor was on it, or while the entrypoint is unproven. Otherwise an actor ended the
	/// thread, and a new one may boot at once.
	pub(super) fn exited(
		&mut self,
		worker_id: WorkerId,
		reason: String,
		now: Instant,
		effects: &mut Effects,
	) {
		let (host, requested) = match self.threads.remove(&worker_id) {
			Some(WorkerThread::Booting { .. }) => return self.back_off(reason, now, effects),
			Some(WorkerThread::Ready(ReadyThread { host, .. }) | WorkerThread::Exiting(host)) => {
				(host, false)
			}
			Some(WorkerThread::Stopping(Some(host))) => (host, true),
			Some(WorkerThread::Stopping(None)) | None => return,
		};
		host.signals.mark_lost();
		let unproven = matches!(self.boot_health, BootHealth::Unproven);
		if !requested && (host.actors.is_empty() || unproven) {
			let reason = format!("the worker thread exited after it registered: {reason}");
			self.back_off(reason, now, effects);
		}
		effects.events.push(ThreadEvent::Exited {
			worker_id,
			host,
			requested,
			reason,
		});
	}

	/// Runs every `WORKER_HEARTBEAT_INTERVAL`. Stops the threads that did not register in time,
	/// the stuck ones, and the youngest idle ones above `initial_threads`.
	pub(super) fn tick(&mut self, now: Instant, effects: &mut Effects) {
		let mut boot_timed_out = false;
		let mut responsive = 0_usize;
		let mut idle = Vec::new();
		for (&worker_id, thread) in &mut self.threads {
			match thread {
				WorkerThread::Booting { ticks, .. } => {
					*ticks += 1;
					if *ticks >= BOOT_TICKS {
						boot_timed_out = true;
						thread.stop();
					}
				}
				WorkerThread::Ready(ready) => {
					if self.config.detect_stuck_threads {
						ready.silent_ticks += 1;
					}
					if ready.host.actors.is_empty() {
						ready.idle_ticks += 1;
					}
					if ready.silent_ticks >= STUCK_TICKS {
						effects.events.push(ThreadEvent::Stuck {
							worker_id,
							actors: ready.host.actors.clone(),
						});
						thread.stop();
					} else if ready.silent_ticks < SUSPECT_TICKS {
						responsive += 1;
						if ready.idle_ticks >= IDLE_TICKS {
							idle.push(worker_id);
						}
					}
				}
				WorkerThread::Exiting(_) | WorkerThread::Stopping(_) => {}
			}
		}

		if boot_timed_out {
			let reason = format!(
				"the worker thread did not finish booting within {}s",
				ticks_to_secs(BOOT_TICKS)
			);
			self.back_off(reason, now, effects);
		}
		let spare = responsive.saturating_sub(self.config.initial_threads);
		for worker_id in idle.into_iter().rev().take(spare) {
			if let Some(thread) = self.threads.get_mut(&worker_id) {
				thread.stop();
				effects.events.push(ThreadEvent::Idle(worker_id));
			}
		}
		for (&worker_id, thread) in &self.threads {
			if matches!(thread, WorkerThread::Stopping(_)) {
				effects.terminate.push(worker_id);
			}
		}
	}

	/// Rejects new starts and boots. Threads stay registered so the actors on them can finish
	/// stopping.
	pub(super) fn close(&mut self) {
		self.closed = true;
	}

	/// Delays the next boot. Threads that fail while the pool already backs off count as one
	/// failure, because they ran the same entrypoint at about the same time.
	fn back_off(&mut self, reason: String, now: Instant, effects: &mut Effects) {
		let previous_failures = match &self.boot_health {
			BootHealth::Failing {
				failures, retry_at, ..
			} if *retry_at > now => failures - 1,
			BootHealth::Failing { failures, .. } => *failures,
			BootHealth::Unproven | BootHealth::Proven => 0,
		};
		let retry_after = BOOT_BACKOFF_INITIAL
			.saturating_mul(1 << previous_failures.min(5))
			.min(BOOT_BACKOFF_MAX);
		effects.events.push(ThreadEvent::BootFailed {
			reason: reason.clone(),
			retry_after,
		});
		self.boot_health = BootHealth::Failing {
			failures: previous_failures.saturating_add(1),
			newest_thread: self.last_worker_id,
			retry_at: now + retry_after,
			reason,
		};
	}
}

/// The time that `ticks` ticks span at least.
pub(super) fn ticks_to_secs(ticks: u32) -> u64 {
	WORKER_HEARTBEAT_INTERVAL.as_secs() * u64::from(ticks - 1)
}
