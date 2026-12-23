//! Routes one `ActorEvent` to the host callback that answers it, applying the
//! per-callback budget, the missing-callback default and the reply contract
//! that every host binding shares.

use std::future::Future;
use std::sync::Arc;

use anyhow::Result;

use super::callbacks::{ActionCall, CallbackKind, QueueSendCall, RunWake, RuntimeCallbacks};
use super::state::CallbackActorState;
use super::timeouts::{with_action_timeout, with_dispatch_cancel_token, with_timeout};
use crate::actor::config::ActorConfig;
use crate::actor::context::ActorContext;
use crate::actor::lifecycle_hooks::Reply;
use crate::actor::messages::{ActorEvent, SerializeStateReason, StateDelta};
use crate::actor::task_types::ShutdownKind;
use crate::error::{ActorLifecycle, action_not_found};
use crate::runtime::{RuntimeFuture, RuntimeFutureOutput, TaskSet};
use tokio_util::sync::CancellationToken;

#[tracing::instrument(skip_all, fields(actor_id = %ctx.actor_id()))]
pub(super) async fn dispatch_event(
	event: ActorEvent,
	callbacks: &Arc<dyn RuntimeCallbacks>,
	config: &ActorConfig,
	ctx: &ActorContext,
	state: &Arc<CallbackActorState>,
	tasks: &mut TaskSet,
) {
	let abort = state.dispatch_abort();
	match event {
		ActorEvent::Action {
			name,
			args,
			conn,
			scheduled_fire,
			invocation_telemetry,
			reply,
		} => {
			tracing::debug!(
				action_name = %name,
				args_len = args.len(),
				has_conn = conn.is_some(),
				"dispatching action to host"
			);
			if !callbacks.implements(CallbackKind::Action) {
				reply.send(Err(action_not_found(name)));
				return;
			}
			let callbacks = Arc::clone(callbacks);
			let ctx = ctx.clone();
			let timeout = config.action_timeout;
			spawn_reply(tasks, abort, reply, async move {
				let call = ActionCall {
					name: name.clone(),
					args: args.clone(),
					conn,
					scheduled_fire,
					invocation_telemetry,
				};
				let output = with_dispatch_cancel_token(|cancel_token| {
					with_action_timeout(timeout, callbacks.action(ctx.clone(), call, cancel_token))
				})
				.await?;
				tracing::debug!(
					action_name = %name,
					output_len = output.len(),
					"host action returned"
				);

				if callbacks.implements(CallbackKind::BeforeActionResponse) {
					with_action_timeout(
						timeout,
						callbacks.on_before_action_response(ctx, name, args, output),
					)
					.await
				} else {
					Ok(output)
				}
			});
		}
		ActorEvent::HttpRequest {
			request,
			invocation_telemetry,
			reply,
		} => {
			if !callbacks.implements(CallbackKind::Request) {
				reply.send(Err(super::callbacks::missing_callback(
					CallbackKind::Request,
				)));
				return;
			}
			let callbacks = Arc::clone(callbacks);
			let ctx = ctx.clone();
			let timeout = config.on_request_timeout;
			spawn_reply(tasks, abort, reply, async move {
				with_action_timeout(
					timeout,
					callbacks.on_request(ctx, request, invocation_telemetry),
				)
				.await
			});
		}
		ActorEvent::QueueSend {
			name,
			body,
			conn,
			request,
			wait,
			timeout_ms,
			invocation_telemetry,
			reply,
		} => {
			if !callbacks.implements(CallbackKind::QueueSend) {
				reply.send(Err(super::callbacks::missing_callback(
					CallbackKind::QueueSend,
				)));
				return;
			}
			let callbacks = Arc::clone(callbacks);
			let ctx = ctx.clone();
			let timeout = config.on_request_timeout;
			spawn_reply(tasks, abort, reply, async move {
				let send = QueueSendCall {
					name,
					body,
					conn,
					request,
					wait,
					timeout_ms,
					invocation_telemetry,
				};
				with_dispatch_cancel_token(|cancel_token| {
					with_action_timeout(timeout, callbacks.on_queue_send(ctx, send, cancel_token))
				})
				.await
			});
		}
		ActorEvent::WebSocketOpen {
			conn,
			ws,
			request,
			reply,
		} => {
			if !callbacks.implements(CallbackKind::WebSocket) {
				reply.send(Ok(()));
				return;
			}
			let callbacks = Arc::clone(callbacks);
			let ctx = ctx.clone();
			spawn_reply(tasks, abort, reply, async move {
				callbacks.on_websocket(ctx, conn, ws, request).await
			});
		}
		ActorEvent::ConnectionPreflight {
			conn,
			params,
			request,
			reply,
		} => {
			let callbacks = Arc::clone(callbacks);
			let ctx = ctx.clone();
			let before_connect_timeout = config.on_before_connect_timeout;
			let create_conn_state_timeout = config.create_conn_state_timeout;
			spawn_reply(tasks, abort, reply, async move {
				if callbacks.implements(CallbackKind::BeforeConnect) {
					with_timeout(
						CallbackKind::BeforeConnect.name(),
						before_connect_timeout,
						callbacks.on_before_connect(ctx.clone(), params.clone(), request.clone()),
					)
					.await?;
				}

				if callbacks.implements(CallbackKind::CreateConnState) {
					let state = with_timeout(
						CallbackKind::CreateConnState.name(),
						create_conn_state_timeout,
						callbacks.create_conn_state(ctx, conn.clone(), params, request),
					)
					.await?;
					conn.set_state_initial(state);
				}

				Ok(())
			});
		}
		ActorEvent::ConnectionOpen {
			conn,
			request,
			reply,
		} => {
			if !callbacks.implements(CallbackKind::Connect) {
				reply.send(Ok(()));
				return;
			}
			let callbacks = Arc::clone(callbacks);
			let ctx = ctx.clone();
			let timeout = config.on_connect_timeout;
			spawn_reply(tasks, abort, reply, async move {
				with_timeout(
					CallbackKind::Connect.name(),
					timeout,
					callbacks.on_connect(ctx, conn, request),
				)
				.await
			});
		}
		ActorEvent::ConnectionClosed { conn } => {
			if !callbacks.implements(CallbackKind::DisconnectFinal) {
				return;
			}
			let callbacks = Arc::clone(callbacks);
			let ctx = ctx.clone();
			let timeout = config.on_connect_timeout;
			spawn_task(tasks, abort, async move {
				with_timeout(
					CallbackKind::DisconnectFinal.name(),
					timeout,
					call_on_disconnect_final(&callbacks, &ctx, conn),
				)
				.await
			});
		}
		ActorEvent::SubscribeRequest {
			conn,
			event_name,
			reply,
		} => {
			if !callbacks.implements(CallbackKind::BeforeSubscribe) {
				reply.send(Ok(()));
				return;
			}
			let callbacks = Arc::clone(callbacks);
			let ctx = ctx.clone();
			let timeout = config.on_before_connect_timeout;
			spawn_reply(tasks, abort, reply, async move {
				with_timeout(
					CallbackKind::BeforeSubscribe.name(),
					timeout,
					callbacks.on_before_subscribe(ctx, conn, event_name),
				)
				.await
			});
		}
		ActorEvent::SerializeState { reason, reply } => {
			reply.send(maybe_serialize(callbacks, ctx, state, reason).await);
		}
		ActorEvent::RunGracefulCleanup { reason, reply } => {
			let callbacks = Arc::clone(callbacks);
			let ctx = ctx.clone();
			let shutdown_deadline = ctx.shutdown_deadline_token();
			tasks.spawn(async move {
				let work = async {
					let result: Result<()> = match reason {
						ShutdownKind::Sleep => {
							if callbacks.implements(CallbackKind::Sleep) {
								callbacks.on_sleep(ctx.clone()).await
							} else {
								Ok(())
							}
						}
						ShutdownKind::Destroy => {
							if callbacks.implements(CallbackKind::Destroy) {
								callbacks.on_destroy(ctx.clone()).await
							} else {
								Ok(())
							}
						}
					};
					if let Err(error) = result {
						tracing::error!(
							actor_id = %ctx.actor_id(),
							?error,
							"graceful cleanup callback failed"
						);
					}
				};
				tokio::select! {
					_ = work => {}
					_ = shutdown_deadline.cancelled() => {
						tracing::warn!(
							actor_id = %ctx.actor_id(),
							reason = ?reason,
							"graceful cleanup aborted by shutdown grace deadline"
						);
					}
				}
				reply.send(Ok(()));
			});
		}
		ActorEvent::DisconnectConn {
			conn_id,
			reason,
			reply,
		} => {
			let callbacks = Arc::clone(callbacks);
			let ctx = ctx.clone();
			tasks.spawn(async move {
				let result: Result<()> = async {
					let conn = ctx.conns().find(|conn| conn.id() == conn_id);
					if let Some(conn) = conn {
						// The transport closes before the host callback runs, so a
						// callback that fails or outlasts the grace period cannot keep
						// the client from seeing the reason.
						ctx.disconnect_conn_with_reason(conn_id, reason).await?;
						if callbacks.implements(CallbackKind::DisconnectFinal) {
							call_on_disconnect_final(&callbacks, &ctx, conn).await?;
						}
					}
					Ok(())
				}
				.await;
				if let Err(error) = result {
					tracing::error!(
						actor_id = %ctx.actor_id(),
						?error,
						"disconnect cleanup callback failed"
					);
				}
				reply.send(Ok(()));
			});
		}
		ActorEvent::WorkflowHistoryRequested { reply } => {
			if !callbacks.implements(CallbackKind::WorkflowHistory) {
				// Dropped means unsupported; `Ok(None)` means supported without history.
				drop(reply);
				return;
			}
			let callbacks = Arc::clone(callbacks);
			let ctx = ctx.clone();
			spawn_reply(tasks, abort, reply, async move {
				callbacks.workflow_history(ctx).await
			});
		}
		ActorEvent::WorkflowReplayRequested { entry_id, reply } => {
			if !callbacks.implements(CallbackKind::WorkflowReplay) {
				drop(reply);
				return;
			}
			let callbacks = Arc::clone(callbacks);
			let ctx = ctx.clone();
			spawn_reply(tasks, abort, reply, async move {
				callbacks.workflow_replay(ctx, entry_id).await
			});
		}
		ActorEvent::RunWake {
			wake_at,
			wake_revision,
			reply,
		} => {
			let result = if !callbacks.implements(CallbackKind::Run) || ctx.run_handler_active() {
				Ok(())
			} else {
				state.restart_run_handler(Some(RunWake {
					wake_at,
					wake_revision,
				}))
			};
			reply.send(result);
		}
	}
}

async fn call_on_disconnect_final(
	callbacks: &Arc<dyn RuntimeCallbacks>,
	ctx: &ActorContext,
	conn: crate::actor::connection::ConnHandle,
) -> Result<()> {
	ctx.with_disconnect_callback(|| callbacks.on_disconnect_final(ctx.clone(), conn))
		.await
}

/// Serializes for persistence only while a save is pending; inspector
/// snapshots feed the live overlay and must not consume a pending save.
pub(super) async fn maybe_serialize(
	callbacks: &Arc<dyn RuntimeCallbacks>,
	ctx: &ActorContext,
	state: &CallbackActorState,
	reason: SerializeStateReason,
) -> Result<Vec<StateDelta>> {
	maybe_serialize_with(state, reason, || async {
		if !callbacks.implements(CallbackKind::SerializeState) {
			return Ok(Vec::new());
		}
		callbacks.serialize_state(ctx.clone(), reason).await
	})
	.await
}

pub(super) async fn maybe_serialize_with<F, Fut>(
	state: &CallbackActorState,
	reason: SerializeStateReason,
	serialize: F,
) -> Result<Vec<StateDelta>>
where
	F: FnOnce() -> Fut,
	Fut: Future<Output = Result<Vec<StateDelta>>>,
{
	if reason != SerializeStateReason::Inspector && !state.take_save_dirty() {
		return Ok(Vec::new());
	}
	serialize().await
}

/// Runs `work` as a child task and replies with its result, or with
/// `actor.stopping` if the loop aborts first.
pub(super) fn spawn_reply<T, F>(
	tasks: &mut TaskSet,
	abort: CancellationToken,
	reply: Reply<T>,
	work: F,
) where
	T: RuntimeFutureOutput,
	F: RuntimeFuture<Output = Result<T>>,
{
	tasks.spawn(async move {
		tokio::select! {
			_ = abort.cancelled() => {
				reply.send(Err(ActorLifecycle::Stopping.build()));
			}
			result = work => {
				reply.send(result);
			}
		}
	});
}

/// Runs reply-less host work as a child task, logging a failure.
fn spawn_task<F>(tasks: &mut TaskSet, abort: CancellationToken, work: F)
where
	F: RuntimeFuture<Output = Result<()>>,
{
	tasks.spawn(async move {
		tokio::select! {
			_ = abort.cancelled() => {}
			result = work => {
				if let Err(error) = result {
					tracing::error!(?error, "background host callback failed");
				}
			}
		}
	});
}

/// Reaps every child task with `join_next`; never `JoinSet::shutdown`, which
/// aborts in-flight work and breaks the sleep and destroy ordering.
pub(super) async fn drain_tasks(tasks: &mut TaskSet) {
	while !tasks.is_empty() {
		if let Some(Err(error)) = tasks.join_next().await {
			tracing::error!(?error, "host callback task failed to join");
		}
	}
}
