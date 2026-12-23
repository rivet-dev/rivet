//! The long-lived `run` callback: spawned once after the preamble, restarted on
//! a persisted wake or a host request, and stopped when the loop exits.
//!
//! Restarts are applied by the loop task rather than by the requester. A host
//! entry point can run outside any task context (on wasm, a JavaScript
//! microtask is outside the `LocalSet` that polls the actor), so the requester
//! only takes the active marker and queues the request; the loop, which always
//! runs inside the actor's task context, aborts the old run and spawns the new
//! one.

use std::future::Future;
use std::sync::Arc;

use anyhow::Result;
use rivet_error::RivetError;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use super::callbacks::{CallbackKind, RunWake, RuntimeCallbacks};
use super::state::CallbackActorState;
use crate::actor::context::ActorContext;
use crate::error::ActorLifecycle;
use crate::runtime::RuntimeSpawner;

/// Marks the run callback active for sleep gating while it is alive. Created
/// synchronously by whoever requests a run so the sleep timer resets before
/// the task is spawned.
pub(super) struct RunHandlerActiveGuard {
	ctx: ActorContext,
}

impl RunHandlerActiveGuard {
	pub(super) fn new(ctx: ActorContext) -> Self {
		ctx.begin_run_handler();
		Self { ctx }
	}
}

impl Drop for RunHandlerActiveGuard {
	fn drop(&mut self) {
		self.ctx.end_run_handler();
	}
}

/// One queued restart. Dropping it unanswered releases the active marker, so
/// a request the loop never applies cannot keep the actor awake.
pub(super) struct RunRestart {
	wake: Option<RunWake>,
	active: RunHandlerActiveGuard,
}

type RunRestartSender = mpsc::UnboundedSender<RunRestart>;

/// The loop's handle on the current run task and the queue of restarts
/// waiting to be applied to it.
pub(super) struct RunHandler {
	task: Option<JoinHandle<()>>,
	restart_rx: mpsc::UnboundedReceiver<RunRestart>,
	// Keeps the channel open for the loop's lifetime, so `next_restart` only
	// ever yields requests and a host without a `run` callback does not close
	// it immediately.
	_restart_tx: RunRestartSender,
}

impl RunHandler {
	/// Resolves once a restart is queued. Never resolves while no `run`
	/// callback is configured, because nothing can send a request then.
	pub(super) async fn next_restart(&mut self) -> Option<RunRestart> {
		self.restart_rx.recv().await
	}

	/// Replaces the current run task with one answering `restart`. Called on
	/// the loop task so the spawn lands in the actor's task context.
	pub(super) fn apply_restart(
		&mut self,
		callbacks: &Arc<dyn RuntimeCallbacks>,
		ctx: &ActorContext,
		restart: RunRestart,
	) {
		if let Some(task) = self.task.take() {
			task.abort();
		}
		self.task = Some(spawn_run_handler(
			Arc::clone(callbacks),
			ctx.clone(),
			restart.wake,
			restart.active,
		));
	}

	/// Aborts the current run task and waits for it to unwind.
	pub(super) async fn stop(&mut self) {
		if let Some(task) = self.task.take() {
			task.abort();
			let _ = task.await;
		}
	}
}

// Core drops the actor's future when the worker thread hosting it exits; the
// run task must not outlive it while it waits on a thread that is gone.
impl Drop for RunHandler {
	fn drop(&mut self) {
		if let Some(task) = self.task.take() {
			task.abort();
		}
	}
}

/// Installs the restart hook and spawns the first run when the host declares
/// a `run` callback. Returns the handler the loop drives.
pub(super) fn configure_run_handler(
	callbacks: &Arc<dyn RuntimeCallbacks>,
	ctx: &ActorContext,
	state: &CallbackActorState,
) -> RunHandler {
	let (restart_tx, restart_rx) = mpsc::unbounded_channel();
	let mut handler = RunHandler {
		task: None,
		restart_rx,
		_restart_tx: restart_tx.clone(),
	};
	if !callbacks.implements(CallbackKind::Run) {
		return handler;
	}

	let hook_ctx = ctx.clone();
	state.set_run_restart(Arc::new(move |wake| {
		let active = RunHandlerActiveGuard::new(hook_ctx.clone());
		restart_tx
			.send(RunRestart { wake, active })
			.map_err(|_| ActorLifecycle::Stopping.build())
	}));

	let active = RunHandlerActiveGuard::new(ctx.clone());
	handler.task = Some(spawn_run_handler(
		Arc::clone(callbacks),
		ctx.clone(),
		None,
		active,
	));
	handler
}

fn spawn_run_handler(
	callbacks: Arc<dyn RuntimeCallbacks>,
	ctx: ActorContext,
	wake: Option<RunWake>,
	active: RunHandlerActiveGuard,
) -> JoinHandle<()> {
	RuntimeSpawner::spawn(async move {
		match callbacks.run(ctx.clone(), wake).await {
			Ok(accepted) => {
				let restore_ctx = ctx.clone();
				if let Err(error) =
					restore_suppressed_run_wake(active, accepted, wake, move |wake| async move {
						restore_ctx
							.restore_run_wake_at_if_unchanged(wake.wake_at, wake.wake_revision)
							.await
							.map(|_| ())
					})
					.await
				{
					tracing::error!(
						actor_id = %ctx.actor_id(),
						?wake,
						?error,
						"failed to restore run wake suppressed by the host"
					);
				}
				if accepted {
					tracing::debug!(actor_id = %ctx.actor_id(), "run handler exited cleanly");
				}
			}
			Err(error) => {
				drop(active);
				let extracted = RivetError::extract(&error);
				if extracted.group() == "actor" && extracted.code() == "aborted" {
					// The run handler was unwound because the actor is going to
					// sleep. This is the expected exit, not a failure.
					tracing::debug!(actor_id = %ctx.actor_id(), "run handler aborted for sleep");
				} else {
					tracing::error!(actor_id = %ctx.actor_id(), ?error, "run handler failed");
				}
			}
		}
	})
}

/// Clears the active marker, then restores a wake the host declined to
/// consume. Restoring first would let an immediately due alarm be consumed
/// under the assumption that the run is active.
pub(super) async fn restore_suppressed_run_wake<F, Fut>(
	active: RunHandlerActiveGuard,
	accepted: bool,
	wake: Option<RunWake>,
	restore: F,
) -> Result<()>
where
	F: FnOnce(RunWake) -> Fut,
	Fut: Future<Output = Result<()>>,
{
	drop(active);
	if !accepted && let Some(wake) = wake {
		restore(wake).await?;
	}
	Ok(())
}
