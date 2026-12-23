//! Callback-shaped actor runtime shared by every host binding (TypeScript on
//! NAPI or wasm, the C ABI). It consumes the raw receive loop exposed by
//! `ActorFactory` and owns the lifecycle order, per-callback budgets,
//! missing-callback defaults, the `run` handler and the shutdown drain; a host
//! binding implements `RuntimeCallbacks` and nothing else.

mod callbacks;
mod dispatch;
mod preamble;
mod run_handler;
mod state;
mod timeouts;

use std::sync::Arc;

use anyhow::Result;
use rivet_error::RivetError;

pub use callbacks::{
	ActionCall, CallbackKind, MigrateCall, QueueSendCall, RunWake, RuntimeCallbacks, StartInfo,
};
pub use state::{CallbackActorState, HostState};

use crate::actor::config::ActorConfig;
use crate::actor::context::ActorContext;
use crate::actor::factory::ActorFactory;
use crate::actor::lifecycle_hooks::{ActorEvents, ActorStart};
use crate::runtime::{TaskSet, boxed_runtime_future};

/// Builds an `ActorFactory` whose entry runs the shared preamble and dispatch
/// loop against `callbacks`. Budgets come from `config`.
pub fn callback_actor_factory(
	config: ActorConfig,
	callbacks: Arc<dyn RuntimeCallbacks>,
) -> ActorFactory {
	let streams_request_body = callbacks.streams_request_body();
	let entry_config = config.clone();
	let factory = ActorFactory::new_with_manual_startup_ready(config, move |start| {
		let callbacks = Arc::clone(&callbacks);
		let config = entry_config.clone();
		boxed_runtime_future(async move { run_callback_actor(callbacks, config, start).await })
	});
	if streams_request_body {
		factory.with_streaming_request_body()
	} else {
		factory
	}
}

/// Runs one actor generation: preamble, `run` handler, event loop, drain.
/// Public so a host that must observe the end of a generation (for example to
/// release the handles it issued for it) can wrap this entry in its own
/// factory instead of `callback_actor_factory`.
pub async fn run_callback_actor(
	callbacks: Arc<dyn RuntimeCallbacks>,
	config: ActorConfig,
	start: ActorStart,
) -> Result<()> {
	let ActorStart {
		ctx,
		input,
		is_new,
		snapshot,
		hibernated,
		fork,
		mut events,
		startup_ready,
	} = start;

	let state = Arc::new(CallbackActorState::new());
	if let Err(error) = ctx.install_callback_state(Arc::clone(&state)) {
		if let Some(reply) = startup_ready {
			let _ = reply.send(Err(anyhow::Error::new(RivetError::extract(&error))));
		}
		return Err(error);
	}

	// Register the dirty hook before the preamble's first save so no save
	// request can slip past the serialization gate.
	ctx.on_request_save(Box::new({
		let state = Arc::clone(&state);
		move |_opts| state.mark_save_dirty()
	}));

	let preamble = preamble::run_preamble(
		&callbacks, &config, &ctx, input, is_new, snapshot, hibernated, fork,
	)
	.await;
	let mut run_handler = match preamble {
		Ok(()) => {
			let run_handler = run_handler::configure_run_handler(&callbacks, &ctx, &state);
			if callbacks.implements(CallbackKind::Run) {
				tokio::task::yield_now().await;
			}
			if let Some(reply) = startup_ready {
				let _ = reply.send(Ok(()));
			}
			run_handler
		}
		Err(error) => {
			// A destroy that cancelled the migration still runs `onDestroy`;
			// core skips it for any other startup failure.
			if callbacks.implements(CallbackKind::Destroy) {
				ctx.run_destroy_after_migration_abort(callbacks.on_destroy(ctx.clone()))
					.await;
			}
			if let Some(reply) = startup_ready {
				let _ = reply.send(Err(anyhow::Error::new(RivetError::extract(&error))));
			}
			return Err(error);
		}
	};

	let mut tasks = TaskSet::new();
	run_event_loop(
		&callbacks,
		&config,
		&ctx,
		&state,
		&mut tasks,
		&mut events,
		&mut run_handler,
	)
	.await;

	run_handler.stop().await;
	state.cancel_dispatch();
	dispatch::drain_tasks(&mut tasks).await;
	Ok(())
}

async fn run_event_loop(
	callbacks: &Arc<dyn RuntimeCallbacks>,
	config: &ActorConfig,
	ctx: &ActorContext,
	state: &Arc<CallbackActorState>,
	tasks: &mut TaskSet,
	events: &mut ActorEvents,
	run_handler: &mut run_handler::RunHandler,
) {
	loop {
		tokio::select! {
			// Reap finished child tasks as they complete. A JoinSet keeps each
			// finished task's allocation until it is joined, so without this the
			// set grows for the whole actor lifetime.
			Some(result) = tasks.join_next(), if !tasks.is_empty() => {
				if let Err(error) = result {
					if !error.is_cancelled() {
						tracing::error!(?error, "host callback task failed to join");
					}
				}
			}
			// Restarts are applied here so the new run task is spawned from the
			// loop's task context, whichever thread or task requested it.
			Some(restart) = run_handler.next_restart() => {
				run_handler.apply_restart(callbacks, ctx, restart);
			}
			event = events.recv() => {
				let Some(event) = event else {
					break;
				};
				dispatch::dispatch_event(event, callbacks, config, ctx, state, tasks).await;
			}
		}
	}
}

// Test shim keeps moved tests in crate-root tests/ with private-module access.
