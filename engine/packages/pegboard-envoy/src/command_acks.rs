//! Holds an envoy's command acks for a short while before delivering them to the actor state
//! machine. An ack only moves a start's or stop's deadline from its own threshold to the actor
//! lost threshold, and most starts report running, and most stops report stopped, well before
//! the hold ends. Their running or stopped report discards the held ack, so a quick start or stop
//! costs no extra actor state machine commit on the wake path. An ack whose start or stop is still
//! outstanding when the hold ends is delivered then, well inside the deadline it extends.
//!
//! Holding is safe to lose: an ack that is never delivered leaves the start or stop on its own
//! shorter deadline, which is how it behaved before acks were delivered at all.
use crate::metrics::{COMMAND_ACKS_TOTAL, PENDING_COMMAND_ACKS};
use rivet_metrics::{GaugeGuardExt, IntGaugeGuard};
use rivet_state_machine::IndexedDeadlineQueue;
use tokio::sync::{Mutex, Notify};

/// The actor id and epoch an ack names.
pub(crate) type AckKey = (String, u32);

/// The most due acks taken in one pass, so a burst does not hold the deadline lock for long.
const TAKE_DUE_LIMIT: usize = 256;

/// One connection's held acks.
pub(crate) struct CommandAcks {
	/// When each held ack is delivered. Every key here has an entry in `held`, and both change
	/// only while this lock is held.
	deadlines: Mutex<IndexedDeadlineQueue<AckKey>>,
	held: scc::HashMap<AckKey, HeldAck>,
	/// Notified when an ack is held, so the flusher re-reads the earliest deadline.
	changed: Notify,
	/// How long an ack is held before it is delivered.
	hold_ms: u64,
	/// The most acks held at once. An ack past it is delivered at once instead.
	capacity: usize,
}

struct HeldAck {
	/// The highest command index the envoy acknowledged for the epoch.
	command_index: i64,
	_gauge: IntGaugeGuard,
}

/// What [`CommandAcks::hold`] did with an ack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Hold {
	/// The ack is held, or raised the index of one already held for the same epoch.
	Held,
	/// The table is at capacity, so the caller delivers the ack at once.
	Full,
}

impl CommandAcks {
	pub(crate) fn new(hold_ms: u64, capacity: usize) -> Self {
		Self {
			deadlines: Mutex::new(IndexedDeadlineQueue::new()),
			held: scc::HashMap::new(),
			changed: Notify::new(),
			hold_ms,
			capacity,
		}
	}

	/// Holds the ack of `key`'s commands through `command_index`, received at `now_boot_ms`. A
	/// repeated ack of the same epoch keeps the first one's deadline and the highest index.
	pub(crate) async fn hold(&self, key: AckKey, command_index: i64, now_boot_ms: u64) -> Hold {
		let mut deadlines = self.deadlines.lock().await;

		if deadlines.scheduled_at(&key).is_some() {
			if let Some(mut held) = self.held.get_async(&key).await {
				let held = held.get_mut();
				held.command_index = held.command_index.max(command_index);
			}
			return Hold::Held;
		}
		if deadlines.len() >= self.capacity {
			return Hold::Full;
		}

		let due_boot_ms = now_boot_ms.saturating_add(self.hold_ms);
		deadlines.schedule(key.clone(), due_boot_ms);
		let held = HeldAck {
			command_index,
			_gauge: PENDING_COMMAND_ACKS.inc_guard(),
		};
		let _ = self.held.insert_async(key, held).await;
		drop(deadlines);

		self.changed.notify_one();
		Hold::Held
	}

	/// Drops the held ack of `actor_id`'s `epoch`, if any, because the epoch reported running or
	/// stopped and its deadline no longer needs moving.
	pub(crate) async fn discard(&self, actor_id: &str, epoch: u32) {
		let key = (actor_id.to_owned(), epoch);
		let mut deadlines = self.deadlines.lock().await;

		if deadlines.cancel(&key).is_some() {
			self.held.remove_async(&key).await;
			COMMAND_ACKS_TOTAL.with_label_values(&["discarded"]).inc();
		}
	}

	/// Removes and returns up to [`TAKE_DUE_LIMIT`] acks whose hold ended by `now_boot_ms`, with
	/// the highest command index acknowledged for each.
	pub(crate) async fn take_due(&self, now_boot_ms: u64) -> Vec<(AckKey, i64)> {
		let mut deadlines = self.deadlines.lock().await;
		let due = deadlines.pop_due(now_boot_ms, TAKE_DUE_LIMIT);

		let mut acks = Vec::with_capacity(due.len());
		for (_, key) in due {
			if let Some((key, held)) = self.held.remove_async(&key).await {
				acks.push((key, held.command_index));
			}
		}
		acks
	}

	/// When the earliest held ack is due, or `None` when none is held.
	pub(crate) async fn next_due(&self) -> Option<u64> {
		self.deadlines.lock().await.next_at()
	}

	/// Resolves once an ack is held after the last call. A permit stored by a notification
	/// between calls resolves the next call at once, so the flusher cannot miss a new deadline.
	pub(crate) async fn changed(&self) {
		self.changed.notified().await;
	}
}
