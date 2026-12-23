//! The completion queue: every host-bound event (callbacks from the core
//! runtime, results of submitted operations, cancellations, registry
//! lifecycle) is pushed here without blocking, and the host drains it from
//! as many threads as it likes with `rk_cq_wait`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender, TrySendError};
use parking_lot::Mutex;
use rivetkit_core::error::ActorLifecycle;

use crate::handles::HandleKind;
use crate::payloads::{Completion, Record};
use crate::runtime::{enter, rk_runtime};
use crate::types::{FfiError, rk_error, rk_status};

// The prometheus registration macros build their label maps as HashMap.
#[allow(clippy::disallowed_types, reason = "macro-internal label maps")]
mod metrics {
	lazy_static::lazy_static! {
		pub(super) static ref CQ_DEPTH: prometheus::IntGaugeVec = prometheus::register_int_gauge_vec_with_registry!(
			"rivetkit_ffi_cq_depth",
			"Completions waiting for the host to drain the queue.",
			&["queue"],
			*rivet_metrics::REGISTRY,
		)
		.unwrap();
		pub(super) static ref CQ_CAPACITY: prometheus::IntGaugeVec = prometheus::register_int_gauge_vec_with_registry!(
			"rivetkit_ffi_cq_capacity",
			"Configured capacity of the host completion queue.",
			&["queue"],
			*rivet_metrics::REGISTRY,
		)
		.unwrap();
		pub(super) static ref CQ_SHED_TOTAL: prometheus::IntCounterVec = prometheus::register_int_counter_vec_with_registry!(
			"rivetkit_ffi_cq_shed_total",
			"Pushes refused because the queue lane was full.",
			&["queue", "lane"],
			*rivet_metrics::REGISTRY,
		)
		.unwrap();
	}
}

use self::metrics::{CQ_CAPACITY, CQ_DEPTH, CQ_SHED_TOTAL};

/// Which capacity rule a push follows. Data-plane pushes stop at the
/// lifecycle reserve so a non-draining host sees actions refused while
/// sleep, destroy and the preamble still complete.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Lane {
	Data,
	Lifecycle,
}

impl Lane {
	fn label(self) -> &'static str {
		match self {
			Self::Data => "data",
			Self::Lifecycle => "lifecycle",
		}
	}
}

pub(crate) struct CompletionQueue {
	id: u64,
	label: String,
	tx: Sender<Completion>,
	rx: Receiver<Completion>,
	capacity: usize,
	data_limit: usize,
	closed: AtomicBool,
	// Forced-sync: the close signal is taken from a plain C entry point.
	close_tx: Mutex<Option<Sender<()>>>,
	close_rx: Receiver<()>,
	// Sync methods only: the map is touched from plain C entry points and no
	// async task ever waits on it.
	batches: scc::HashMap<u64, Vec<Record>>,
	next_batch: AtomicU64,
	warned_high: AtomicBool,
}

static NEXT_CQ_ID: AtomicU64 = AtomicU64::new(1);

impl CompletionQueue {
	pub(crate) fn new(capacity: usize) -> Arc<Self> {
		let capacity = capacity.max(16);
		let reserve = (capacity / 10).max(16).min(capacity - 1);
		let (tx, rx) = crossbeam_channel::bounded(capacity);
		let (close_tx, close_rx) = crossbeam_channel::bounded(1);
		let id = NEXT_CQ_ID.fetch_add(1, Ordering::Relaxed);
		let label = id.to_string();
		CQ_CAPACITY
			.with_label_values(&[&label])
			.set(capacity as i64);
		Arc::new(Self {
			id,
			label,
			tx,
			rx,
			capacity,
			data_limit: capacity - reserve,
			closed: AtomicBool::new(false),
			close_tx: Mutex::new(Some(close_tx)),
			close_rx,
			batches: scc::HashMap::new(),
			next_batch: AtomicU64::new(1),
			warned_high: AtomicBool::new(false),
		})
	}

	pub(crate) fn is_closed(&self) -> bool {
		self.closed.load(Ordering::Acquire)
	}

	/// Pushes without blocking. A full lane refuses the push; the caller turns
	/// that into `actor.overloaded` for the engine or `RK_STATUS_OVERLOADED`
	/// for a submitted operation.
	pub(crate) fn push(&self, lane: Lane, completion: Completion) -> Result<(), FfiError> {
		if self.is_closed() {
			return Err(FfiError::status(rk_status::RK_STATUS_CLOSED));
		}
		let depth = self.rx.len();
		if lane == Lane::Data && depth >= self.data_limit {
			return Err(self.shed(lane));
		}
		match self.tx.try_send(completion) {
			Ok(()) => {
				self.observe_depth(depth + 1);
				Ok(())
			}
			Err(TrySendError::Full(_)) => Err(self.shed(lane)),
			Err(TrySendError::Disconnected(_)) => {
				Err(FfiError::status(rk_status::RK_STATUS_CLOSED))
			}
		}
	}

	fn shed(&self, lane: Lane) -> FfiError {
		CQ_SHED_TOTAL
			.with_label_values(&[&self.label, lane.label()])
			.inc();
		FfiError {
			status: rk_status::RK_STATUS_OVERLOADED,
			error: Some(
				ActorLifecycle::Overloaded {
					channel: "host_completion_queue".to_owned(),
					capacity: self.capacity,
					operation: format!("push {} completion", lane.label()),
				}
				.build(),
			),
		}
	}

	fn observe_depth(&self, depth: usize) {
		CQ_DEPTH.with_label_values(&[&self.label]).set(depth as i64);
		let high = depth * 10 >= self.capacity * 8;
		if high && !self.warned_high.swap(true, Ordering::Relaxed) {
			tracing::warn!(
				queue = self.id,
				depth,
				capacity = self.capacity,
				"host completion queue is above 80 percent of capacity; the host is draining too slowly"
			);
		} else if !high && self.warned_high.load(Ordering::Relaxed) && depth * 2 < self.capacity {
			self.warned_high.store(false, Ordering::Relaxed);
			tracing::info!(
				queue = self.id,
				depth,
				"host completion queue drained below half capacity"
			);
		}
	}

	/// Blocks the calling host thread for the next batch. Returns the batch
	/// and whether the queue is closed and drained.
	pub(crate) fn wait(&self, max: usize, timeout: Option<Duration>) -> (Vec<Completion>, bool) {
		let mut batch = Vec::new();
		// Drain anything already queued before deciding to block.
		while batch.len() < max {
			match self.rx.try_recv() {
				Ok(completion) => batch.push(completion),
				Err(_) => break,
			}
		}
		if batch.is_empty() {
			if self.is_closed() {
				return (batch, true);
			}
			let first = match timeout {
				Some(timeout) => crossbeam_channel::select! {
					recv(self.rx) -> completion => completion.ok(),
					recv(self.close_rx) -> _ => None,
					default(timeout) => None,
				},
				None => crossbeam_channel::select! {
					recv(self.rx) -> completion => completion.ok(),
					recv(self.close_rx) -> _ => None,
				},
			};
			match first {
				Some(completion) => batch.push(completion),
				None => return (batch, self.is_closed() && self.rx.is_empty()),
			}
			while batch.len() < max {
				match self.rx.try_recv() {
					Ok(completion) => batch.push(completion),
					Err(_) => break,
				}
			}
		}
		self.observe_depth(self.rx.len());
		(batch, false)
	}

	pub(crate) fn store_batch(&self, records: Vec<Record>) -> u64 {
		let id = self.next_batch.fetch_add(1, Ordering::Relaxed);
		// Ids never repeat, so the insert cannot collide; a dropped batch
		// would only lose payload memory the host never saw.
		let _ = self.batches.insert_sync(id, records);
		id
	}

	pub(crate) fn release_batch(&self, id: u64) -> bool {
		self.batches.remove_sync(&id).is_some()
	}

	/// Marks the queue closed and wakes every waiter. Idempotent.
	pub(crate) fn close(&self) {
		self.closed.store(true, Ordering::Release);
		// Dropping the sender disconnects `close_rx`, which wakes every select.
		drop(self.close_tx.lock().take());
	}
}

impl Drop for CompletionQueue {
	fn drop(&mut self) {
		let _ = CQ_DEPTH.remove_label_values(&[&self.label]);
		let _ = CQ_CAPACITY.remove_label_values(&[&self.label]);
	}
}

/// Creates a bounded completion queue. `capacity` below 16 is raised to 16;
/// ten percent (at least 16 slots) is reserved for lifecycle pushes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_cq_new(
	runtime: *mut rk_runtime,
	capacity: usize,
	out: *mut u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		if out.is_null() {
			return Err(FfiError::invalid_arg("out is null"));
		}
		let cq = CompletionQueue::new(capacity);
		runtime.cqs.lock().push(Arc::downgrade(&cq));
		let handle = runtime.slab.insert(HandleKind::CompletionQueue, cq);
		// SAFETY: `out` is a writable slot supplied by the caller.
		unsafe { *out = handle };
		Ok(())
	})
}

/// Blocks until at least one completion is available, the timeout elapses
/// (`timeout_ms` of zero waits forever), or the queue closes. Fills up to
/// `capacity` entries of `out`, writes the count to `out_count` and the batch
/// id to `out_batch`; payload memory stays valid until `rk_cq_release`
/// is called with that batch id. Returns `RK_STATUS_CLOSED` once the queue is
/// closed and drained.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_cq_wait(
	runtime: *mut rk_runtime,
	cq: u64,
	out: *mut crate::payloads::rk_completion,
	capacity: usize,
	timeout_ms: u64,
	out_count: *mut usize,
	out_batch: *mut u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		if out.is_null() || out_count.is_null() || out_batch.is_null() || capacity == 0 {
			return Err(FfiError::invalid_arg(
				"out, out_count, out_batch and capacity are required",
			));
		}
		let queue = runtime
			.slab
			.get::<CompletionQueue>(cq, HandleKind::CompletionQueue)?;
		let timeout = if timeout_ms == 0 {
			None
		} else {
			Some(Duration::from_millis(timeout_ms))
		};
		let (batch, closed) = queue.wait(capacity, timeout);
		if batch.is_empty() {
			// SAFETY: writable slots supplied by the caller.
			unsafe {
				*out_count = 0;
				*out_batch = 0;
			}
			return if closed {
				Err(FfiError::status(rk_status::RK_STATUS_CLOSED))
			} else {
				Ok(())
			};
		}
		let records: Vec<Record> = batch
			.into_iter()
			.map(|completion| completion.into_record())
			.collect();
		let count = records.len();
		for (index, record) in records.iter().enumerate() {
			// SAFETY: `out` has room for `capacity >= count` entries.
			unsafe { *out.add(index) = record.flat };
		}
		let batch_id = queue.store_batch(records);
		// SAFETY: writable slots supplied by the caller.
		unsafe {
			*out_count = count;
			*out_batch = batch_id;
		}
		Ok(())
	})
}

/// Releases the payload memory of a batch returned by `rk_cq_wait`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_cq_release(
	runtime: *mut rk_runtime,
	cq: u64,
	batch: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let queue = runtime
			.slab
			.get::<CompletionQueue>(cq, HandleKind::CompletionQueue)?;
		if queue.release_batch(batch) {
			Ok(())
		} else {
			Err(FfiError::invalid_arg("unknown completion batch"))
		}
	})
}

/// Closes the queue and wakes every `rk_cq_wait` caller. Producers that push
/// afterwards get `RK_STATUS_CLOSED`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_cq_close(
	runtime: *mut rk_runtime,
	cq: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let queue = runtime
			.slab
			.get::<CompletionQueue>(cq, HandleKind::CompletionQueue)?;
		queue.close();
		Ok(())
	})
}

/// Frees the queue handle. Fails with `RK_STATUS_INVALID_STATE` while a
/// registry or client created with it is still alive, or a batch is still
/// held.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_cq_free(
	runtime: *mut rk_runtime,
	cq: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let queue = runtime
			.slab
			.get::<CompletionQueue>(cq, HandleKind::CompletionQueue)?;
		// One reference is ours, one is the slab's.
		if Arc::strong_count(&queue) > 2 {
			return Err(FfiError::invalid_state(
				"completion queue still has producers; shut down the registry or client first",
			));
		}
		if !queue.batches.is_empty() {
			return Err(FfiError::invalid_state(
				"completion queue still has unreleased batches",
			));
		}
		queue.close();
		drop(queue);
		runtime
			.slab
			.remove::<CompletionQueue>(cq, HandleKind::CompletionQueue)?;
		Ok(())
	})
}
