//! Per-start state the callback loop shares with its host binding. One
//! instance is created for every `ActorStart` and dropped with the loop, so a
//! new generation never sees the previous one's abort token or restart hook.

use std::any::Any;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use anyhow::Result;
use parking_lot::Mutex;
use tokio_util::sync::CancellationToken;

use super::callbacks::RunWake;
use crate::error::{ActorRuntime, CallbackNotConfigured};

#[cfg(not(feature = "wasm-runtime"))]
pub(super) type RunRestartHook = Arc<dyn Fn(Option<RunWake>) -> Result<()> + Send + Sync + 'static>;

#[cfg(feature = "wasm-runtime")]
pub(super) type RunRestartHook = Arc<dyn Fn(Option<RunWake>) -> Result<()> + 'static>;

/// Host-owned data attached to one actor start, such as a JavaScript runtime
/// state bag or a table of host-visible region ids.
#[cfg(not(feature = "wasm-runtime"))]
pub type HostState = Box<dyn Any + Send + Sync>;

#[cfg(feature = "wasm-runtime")]
pub type HostState = Box<dyn Any>;

pub struct CallbackActorState {
	/// Cancelled when the callback loop exits. Child tasks race it so an
	/// in-flight callback replies `actor.stopping` instead of hanging.
	dispatch_abort: CancellationToken,
	// Forced-sync: the hook is installed once by the loop and read from sync host
	// entry points; it is never held across an await.
	run_restart: Mutex<Option<RunRestartHook>>,
	/// Set by `request_save`; a `Save` serialization is skipped while clear.
	save_dirty: AtomicBool,
	host: OnceLock<HostState>,
}

// Wasm runs single-threaded; the host slot holds JavaScript values that are
// not `Send`, so the state carries the same unsafe marker as `ActorFactory`.
#[cfg(feature = "wasm-runtime")]
unsafe impl Send for CallbackActorState {}

#[cfg(feature = "wasm-runtime")]
unsafe impl Sync for CallbackActorState {}

impl CallbackActorState {
	pub(super) fn new() -> Self {
		Self {
			dispatch_abort: CancellationToken::new(),
			run_restart: Mutex::new(None),
			save_dirty: AtomicBool::new(false),
			host: OnceLock::new(),
		}
	}

	pub fn dispatch_abort(&self) -> CancellationToken {
		self.dispatch_abort.clone()
	}

	pub fn dispatch_aborted(&self) -> bool {
		self.dispatch_abort.is_cancelled()
	}

	pub(super) fn cancel_dispatch(&self) {
		self.dispatch_abort.cancel();
	}

	pub fn mark_save_dirty(&self) {
		self.save_dirty.store(true, Ordering::Release);
	}

	pub fn save_dirty(&self) -> bool {
		self.save_dirty.load(Ordering::Acquire)
	}

	pub(super) fn take_save_dirty(&self) -> bool {
		self.save_dirty.swap(false, Ordering::AcqRel)
	}

	pub(super) fn set_run_restart(&self, hook: RunRestartHook) {
		*self.run_restart.lock() = Some(hook);
	}

	/// Whether a `run` callback is configured for this generation.
	pub fn run_restart_configured(&self) -> bool {
		self.run_restart.lock().is_some()
	}

	/// Queues a restart of the `run` callback: the current run, if any, is
	/// aborted and started again by the loop. The active marker is taken here,
	/// synchronously, so sleep gating sees the restart before this returns.
	/// `wake` carries the persisted deadline a wake-driven restart answers.
	/// Fails with `actor.stopping` once the loop has exited.
	pub fn restart_run_handler(&self, wake: Option<RunWake>) -> Result<()> {
		let restart = self.run_restart.lock().clone().ok_or_else(|| {
			CallbackNotConfigured {
				callback: "run".to_owned(),
			}
			.build()
		})?;
		restart(wake)
	}

	/// Stores the host's per-start data. Fails if the host already stored one.
	pub fn set_host_state(&self, state: HostState) -> Result<()> {
		self.host.set(state).map_err(|_| {
			ActorRuntime::InvalidOperation {
				operation: "set host state".to_owned(),
				reason: "already set for this actor generation".to_owned(),
			}
			.build()
		})
	}

	pub fn host_state<T: 'static>(&self) -> Option<&T> {
		self.host.get().and_then(|state| state.downcast_ref::<T>())
	}
}

impl std::fmt::Debug for CallbackActorState {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("CallbackActorState")
			.field("dispatch_aborted", &self.dispatch_aborted())
			.field("run_restart_configured", &self.run_restart_configured())
			.field("save_dirty", &self.save_dirty())
			.field("has_host_state", &self.host.get().is_some())
			.finish()
	}
}
