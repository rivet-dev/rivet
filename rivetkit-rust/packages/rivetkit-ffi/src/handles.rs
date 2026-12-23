//! Generational handle slab. Every object the host holds is a `u64` of
//! `generation << 32 | index`, so a released handle is a deterministic
//! `RK_STATUS_INVALID_ARG` rather than a dangling pointer, and the slab can
//! report live counts per kind.

use std::any::Any;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use parking_lot::Mutex;

use crate::types::FfiError;

/// Handle kinds, each with its own C typedef in the header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HandleKind {
	CompletionQueue,
	Registry,
	ActorFactory,
	ActorContext,
	Conn,
	WebSocket,
	SqlTransaction,
	CancelToken,
	Reply,
	Task,
	HttpStream,
	ResponseBody,
}

impl HandleKind {
	pub(crate) const COUNT: usize = 12;

	fn index(self) -> usize {
		self as usize
	}

	pub(crate) fn name(self) -> &'static str {
		match self {
			Self::CompletionQueue => "completion queue",
			Self::Registry => "registry",
			Self::ActorFactory => "actor factory",
			Self::ActorContext => "actor context",
			Self::Conn => "connection",
			Self::WebSocket => "websocket",
			Self::SqlTransaction => "sql transaction",
			Self::CancelToken => "cancel token",
			Self::Reply => "reply",
			Self::Task => "task",
			Self::HttpStream => "http response stream",
			Self::ResponseBody => "response body",
		}
	}
}

struct Entry {
	kind: HandleKind,
	value: Arc<dyn Any + Send + Sync>,
}

struct Slot {
	generation: u32,
	entry: Option<Entry>,
}

#[derive(Default)]
struct SlabInner {
	slots: Vec<Slot>,
	free: Vec<u32>,
}

/// The slab behind one runtime. Locks are held only to touch the vectors,
/// never across a call into core.
pub(crate) struct Slab {
	// Forced-sync: entry points are plain C functions.
	inner: Mutex<SlabInner>,
	live: [AtomicUsize; HandleKind::COUNT],
}

impl Slab {
	pub(crate) fn new() -> Self {
		Self {
			inner: Mutex::new(SlabInner::default()),
			live: std::array::from_fn(|_| AtomicUsize::new(0)),
		}
	}

	pub(crate) fn insert<T>(&self, kind: HandleKind, value: Arc<T>) -> u64
	where
		T: Any + Send + Sync,
	{
		let entry = Entry {
			kind,
			value: value as Arc<dyn Any + Send + Sync>,
		};
		let mut inner = self.inner.lock();
		// Handle indexes are 1-based so that zero stays the null handle; the
		// free list holds handle indexes, not slot positions.
		let index = match inner.free.pop() {
			Some(index) => {
				let slot = &mut inner.slots[(index - 1) as usize];
				slot.entry = Some(entry);
				index
			}
			None => {
				inner.slots.push(Slot {
					generation: 1,
					entry: Some(entry),
				});
				(inner.slots.len()) as u32
			}
		};
		let generation = inner.slots[(index - 1) as usize].generation;
		self.live[kind.index()].fetch_add(1, Ordering::Relaxed);
		encode(index, generation)
	}

	/// Resolves a handle of the expected kind.
	pub(crate) fn get<T>(&self, handle: u64, kind: HandleKind) -> Result<Arc<T>, FfiError>
	where
		T: Any + Send + Sync,
	{
		let (index, generation) = decode(handle);
		let inner = self.inner.lock();
		let slot = index
			.checked_sub(1)
			.and_then(|index| inner.slots.get(index as usize))
			.ok_or_else(|| FfiError::invalid_arg(format!("unknown {} handle", kind.name())))?;
		if slot.generation != generation {
			return Err(FfiError::invalid_arg(format!(
				"{} handle was released",
				kind.name()
			)));
		}
		let entry = slot
			.entry
			.as_ref()
			.ok_or_else(|| FfiError::invalid_arg(format!("{} handle was released", kind.name())))?;
		if entry.kind != kind {
			return Err(FfiError::invalid_arg(format!(
				"handle is a {}, not a {}",
				entry.kind.name(),
				kind.name()
			)));
		}
		Arc::clone(&entry.value).downcast::<T>().map_err(|_| {
			FfiError::invalid_arg(format!("{} handle has the wrong type", kind.name()))
		})
	}

	/// Releases a handle of the expected kind, returning its value.
	pub(crate) fn remove<T>(&self, handle: u64, kind: HandleKind) -> Result<Arc<T>, FfiError>
	where
		T: Any + Send + Sync,
	{
		let (index, generation) = decode(handle);
		let mut inner = self.inner.lock();
		let slot_index = index
			.checked_sub(1)
			.filter(|index| (*index as usize) < inner.slots.len())
			.ok_or_else(|| FfiError::invalid_arg(format!("unknown {} handle", kind.name())))?;
		let slot = &mut inner.slots[slot_index as usize];
		if slot.generation != generation || slot.entry.is_none() {
			return Err(FfiError::invalid_arg(format!(
				"{} handle was released",
				kind.name()
			)));
		}
		if slot.entry.as_ref().is_some_and(|entry| entry.kind != kind) {
			let actual = slot
				.entry
				.as_ref()
				.map(|entry| entry.kind.name())
				.unwrap_or("unknown");
			return Err(FfiError::invalid_arg(format!(
				"handle is a {actual}, not a {}",
				kind.name()
			)));
		}
		let entry = slot.entry.take().expect("checked above");
		slot.generation = slot.generation.wrapping_add(1).max(1);
		inner.free.push(index);
		self.live[kind.index()].fetch_sub(1, Ordering::Relaxed);
		entry.value.downcast::<T>().map_err(|_| {
			FfiError::invalid_arg(format!("{} handle has the wrong type", kind.name()))
		})
	}

	pub(crate) fn live_total(&self) -> usize {
		self.live
			.iter()
			.map(|count| count.load(Ordering::Relaxed))
			.sum()
	}
}

fn encode(index: u32, generation: u32) -> u64 {
	(u64::from(generation) << 32) | u64::from(index)
}

fn decode(handle: u64) -> (u32, u32) {
	((handle & 0xffff_ffff) as u32, (handle >> 32) as u32)
}
