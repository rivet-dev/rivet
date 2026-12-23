//! Startup preamble: the ordered lifecycle callbacks that run before an actor
//! reports ready. The order is load-bearing: migrations before any user hook,
//! state before vars, `has_initialized` persisted before the first wake hook.

use std::sync::Arc;

use anyhow::Result;

use tokio_util::sync::CancellationToken;

use super::callbacks::{CallbackKind, MigrateCall, RuntimeCallbacks, StartInfo};
use super::timeouts::with_timeout;
use crate::actor::config::ActorConfig;
use crate::actor::connection::ConnHandle;
use crate::actor::context::ActorContext;
use crate::actor::fork::ActorForkStart;
use crate::actor::messages::StateDelta;
use crate::error::ActorRuntime;

pub(super) async fn run_preamble(
	callbacks: &Arc<dyn RuntimeCallbacks>,
	config: &ActorConfig,
	ctx: &ActorContext,
	input: Option<Vec<u8>>,
	is_new: bool,
	snapshot: Option<Vec<u8>>,
	hibernated: Vec<(ConnHandle, Vec<u8>)>,
	fork: Option<ActorForkStart>,
) -> Result<()> {
	let snapshot =
		normalize_startup_snapshot(callbacks.implements(CallbackKind::CreateState), snapshot);

	// Hosts that build an actor value per start do it before anything else,
	// within the migration budget because that is the work it typically does.
	if callbacks.implements(CallbackKind::StartBegin) {
		let start = StartInfo {
			is_new,
			input: input.clone(),
		};
		ctx.time_runtime_callback(
			CallbackKind::StartBegin.name(),
			with_timeout(
				CallbackKind::StartBegin.name(),
				config.on_migrate_timeout,
				callbacks.on_start_begin(ctx.clone(), start),
			),
		)
		.await?;
	}

	// Run database migrations before any user lifecycle hook so the database
	// is usable from createState, onCreate and createVars.
	// The migration stops early when the actor stops; core cancels the tokens
	// it hands the host so host code can stop too.
	if callbacks.implements(CallbackKind::Migrate) {
		let call = MigrateCall {
			is_new,
			cancel: CancellationToken::new(),
			destroy: CancellationToken::new(),
		};
		let (cancel, destroy) = (call.cancel.clone(), call.destroy.clone());
		let migration = ctx.time_runtime_callback(
			CallbackKind::Migrate.name(),
			with_timeout(
				CallbackKind::Migrate.name(),
				config.on_migrate_timeout,
				callbacks.on_migrate(ctx.clone(), call),
			),
		);
		ctx.run_migration(migration, cancel, destroy).await?;
	}

	if is_new {
		if callbacks.implements(CallbackKind::CreateState) {
			let bytes = ctx
				.time_runtime_callback(
					CallbackKind::CreateState.name(),
					with_timeout(
						CallbackKind::CreateState.name(),
						config.create_state_timeout,
						callbacks.create_state(ctx.clone(), input.clone()),
					),
				)
				.await?;
			ctx.set_state_initial(bytes);
		}
		if callbacks.implements(CallbackKind::Create) {
			ctx.time_runtime_callback(
				CallbackKind::Create.name(),
				with_timeout(
					CallbackKind::Create.name(),
					config.on_create_timeout,
					callbacks.on_create(ctx.clone(), input.clone()),
				),
			)
			.await?;
		}
		mark_has_initialized_and_flush(ctx).await?;
	} else if let Some(snapshot) = snapshot {
		ctx.set_state_initial(snapshot);
	} else if callbacks.implements(CallbackKind::CreateState) {
		// A previous process persisted initialization before the host produced
		// initial state, so build it now and persist it with the marker.
		let bytes = ctx
			.time_runtime_callback(
				CallbackKind::CreateState.name(),
				with_timeout(
					CallbackKind::CreateState.name(),
					config.create_state_timeout,
					callbacks.create_state(ctx.clone(), input.clone()),
				),
			)
			.await?;
		ctx.set_state_initial(bytes);
		mark_has_initialized_and_flush(ctx).await?;
	} else {
		return Err(ActorRuntime::InvalidOperation {
			operation: "actor wake".to_owned(),
			reason: "wake path did not include a persisted snapshot".to_owned(),
		}
		.build());
	}

	if !is_new {
		for (conn, bytes) in hibernated {
			conn.set_state_initial(bytes);
		}
	}

	if callbacks.implements(CallbackKind::CreateVars) {
		ctx.time_runtime_callback(
			CallbackKind::CreateVars.name(),
			with_timeout(
				CallbackKind::CreateVars.name(),
				config.create_vars_timeout,
				callbacks.create_vars(ctx.clone()),
			),
		)
		.await?;
	}

	// A fork's first start runs its hook once its state is loaded, before
	// `onWake` and before core drains overdue schedule events, so the hook can
	// cancel inherited schedules and drop copied resources first. Core decides
	// when a fork's hook is due.
	if let Some(fork) = fork
		&& callbacks.implements(CallbackKind::Fork)
	{
		ctx.time_runtime_callback(
			CallbackKind::Fork.name(),
			with_timeout(
				CallbackKind::Fork.name(),
				config.on_create_timeout,
				callbacks.on_fork(ctx.clone(), fork),
			),
		)
		.await?;
	}

	if callbacks.implements(CallbackKind::Wake) {
		ctx.time_runtime_callback(
			CallbackKind::Wake.name(),
			with_timeout(
				CallbackKind::Wake.name(),
				config.on_wake_timeout,
				callbacks.on_wake(ctx.clone()),
			),
		)
		.await?;
	}

	if callbacks.implements(CallbackKind::BeforeActorStart) {
		ctx.time_runtime_callback(
			CallbackKind::BeforeActorStart.name(),
			with_timeout(
				CallbackKind::BeforeActorStart.name(),
				config.on_before_actor_start_timeout,
				callbacks.on_before_actor_start(ctx.clone()),
			),
		)
		.await?;
	}

	Ok(())
}

/// Empty state with `createState` means a previous process persisted
/// initialization before the host produced initial state; treat it as absent.
pub(super) fn normalize_startup_snapshot(
	has_create_state: bool,
	snapshot: Option<Vec<u8>>,
) -> Option<Vec<u8>> {
	match snapshot {
		Some(bytes) if bytes.is_empty() && has_create_state => None,
		other => other,
	}
}

async fn mark_has_initialized_and_flush(ctx: &ActorContext) -> Result<()> {
	ctx.set_has_initialized(true);
	ctx.save_state(vec![StateDelta::ActorState(ctx.state())])
		.await
}
