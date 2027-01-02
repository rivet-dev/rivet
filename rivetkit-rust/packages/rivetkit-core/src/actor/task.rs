//! Actor lifecycle task orchestration.
//!
//! `ActorTask` deliberately uses four separate unbounded `mpsc` receivers instead
//! of one tagged command queue:
//!
//! - `lifecycle_inbox` carries trusted registry/envoy lifecycle commands:
//!   start, stop, destroy, and driver-alarm wakeups.
//! - `dispatch_inbox` carries client-facing actor work such as actions, raw
//!   HTTP, raw WebSockets, and inspector workflow requests.
//! - `lifecycle_events` carries internal subsystem signals from
//!   `ActorContext`: save requests, activity changes, inspector attach changes,
//!   and sleep ticks.
//! - `actor_event_rx` feeds the user runtime adapter with actor events after
//!   `ActorTask` accepts dispatch work.
//!
//! Keeping these queues split gives the task loop explicit priority boundaries.
//! Client dispatch does not compete directly with lifecycle stop/destroy
//! commands, and internal save/sleep/inspector events do not compete with
//! untrusted client traffic. The main `tokio::select!` is biased so lifecycle
//! commands are observed first, then internal lifecycle events, then dispatch
//! and timers. During sleep grace, the same priority keeps lifecycle handling
//! live while still draining accepted dispatch replies before final teardown.
//!
//! The sender topology follows the trust boundary: registry/envoy owns lifecycle
//! and dispatch senders, core subsystems enqueue lifecycle events through
//! `ActorContext`, and only `ActorTask` forwards accepted work into the
//! actor-event stream consumed by user code.

use std::collections::VecDeque;
use std::future;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use futures::FutureExt;
use rivet_error::RivetError;
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio::task::{JoinError, JoinHandle};
use tokio_util::sync::CancellationToken;
use tracing::{Instrument, instrument::WithSubscriber};

use crate::actor::action::ActionDispatchError;
use crate::actor::connection::{ACTOR_DESTROYED_CLOSE_REASON, ConnHandle};
use crate::actor::context::ActorContext;
use crate::actor::factory::ActorFactory;
use crate::actor::internal_storage;
use crate::actor::lifecycle_hooks::{ActorEvents, ActorStart, Reply};
use crate::actor::messages::{
	ActorEvent, ActorHttpResponse, QueueSendResult, Request, SerializeStateReason, StateDelta,
	WorkflowKvWrite,
};
use crate::actor::metrics::startup_phase::StartupPhase;
use crate::actor::runtime_signals::RuntimeSignals;
use crate::actor::state::{PersistedActor, RequestSaveOpts, StateTransactionClose};
use crate::actor::task_types::ShutdownKind;
use crate::actor::work_registry::ActorWorkKind;
use crate::error::{ActorLifecycle as ActorLifecycleError, ActorRuntime};
use crate::runtime::{RuntimeBoxFuture, RuntimeSpawner, boxed_runtime_future};
use crate::sqlite::SqliteBatchStatement;
use crate::telemetry::{ActorInvocation, IncomingInvocationContext};
use crate::time::{Instant, sleep, sleep_until, timeout};
use crate::types::{SaveStateOpts, format_actor_key};
use crate::websocket::WebSocket;
#[cfg(feature = "sqlite-local")]
use sqlite_embedded::vfs::CorkClose;

pub type ActionDispatchResult = std::result::Result<Vec<u8>, ActionDispatchError>;
pub type HttpDispatchResult = Result<ActorHttpResponse>;

const SERIALIZE_STATE_SHUTDOWN_SANITY_CAP: Duration = Duration::from_secs(15);

/// The share of the shutdown serialize cap a failed start waits for the rollback of a state
/// transaction its hooks left open, after waiting the whole cap for its writes, and then for the
/// SQLite coordinator to drain. A quarter keeps the failed start's teardown well inside twice
/// the cap even when a hook's statement holds the transaction or the coordinator for good.
const FAILED_START_ROLLBACK_CAP_DIVISOR: u32 = 4;
const INSPECTOR_SERIALIZE_STATE_INTERVAL: Duration = Duration::from_millis(50);
const INSPECTOR_OVERLAY_CHANNEL_CAPACITY: usize = 32;

/// How long a fork's start may spend, counted from when the actor received the start (or from the
/// start of `start_actor` when that is unknown), before it stops retrying a refused write of the
/// fork hook's final state with the applied fork. The engine fails a start whose actor has not
/// reported running `ENGINE_START_EFFECT_TIMEOUT` after it dispatched the start (the actor
/// machine's effect timeout, `pegboard::actor_machine::EFFECT_TIMEOUT_MS`, which must change
/// together with this budget) and stops that epoch. This budget stays below it, leaving room for
/// the dispatch and the work after the save, so core fails the start itself, and the next start
/// runs the hook again, before the engine stops an epoch core is still starting. The first write
/// is not bounded by it, since nothing refused it; `ENGINE_START_EFFECT_TIMEOUT` bounds that one.
const FORK_HOOK_SAVE_STARTUP_BUDGET: Duration = Duration::from_secs(10);

/// The engine's start effect timeout, `pegboard::actor_machine::EFFECT_TIMEOUT_MS`
/// (`engine/packages/pegboard/src/actor_machine/mod.rs`); the two must change together. The
/// actor machine fails a start whose actor has not reported running this long after it
/// dispatched the start, plus its retry backoff, and stops that epoch. Core counts this window
/// from when it received the start, which is after the engine's dispatch, so core's window ends
/// at or after the engine's. A Stop the engine sends then queues behind `start_actor`, so the
/// engine's timeout ends core's work only where a fenced write fails it. Core bounds the first
/// write of the fork hook's state by this window from when the start was received, so an adapter
/// that never answers its `SerializeState` fails the start instead of hanging it with the Stop
/// queued behind it.
const ENGINE_START_EFFECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Most serializations of the fork hook's state one start makes. A refused write waits for the
/// state writes in flight, so a pass is normally followed by one more that succeeds; the cap stops
/// a hook that leaves a task running state transactions from making a full-state serialization
/// back to back for the whole budget.
const FORK_HOOK_SAVE_MAX_PASSES: u32 = 8;

/// The pause before the fork hook's state is serialized again, doubled per pass up to
/// `FORK_HOOK_SAVE_MAX_BACKOFF`, so an epoch that keeps moving is not serialized back to back.
const FORK_HOOK_SAVE_INITIAL_BACKOFF: Duration = Duration::from_millis(10);
const FORK_HOOK_SAVE_MAX_BACKOFF: Duration = Duration::from_millis(250);

/// A fork's start could not write the fork hook's final state with the applied fork: a state write
/// the hook started (a save it did not await, or a state transaction it left open) was still in
/// flight when `FORK_HOOK_SAVE_STARTUP_BUDGET` or `FORK_HOOK_SAVE_MAX_PASSES` ran out. The start
/// fails, which discards the held writes, so the next start runs the hook again instead of finding
/// the fork applied without its edits.
#[derive(Debug)]
pub(crate) struct ForkHookStateUnsaved;

impl std::fmt::Display for ForkHookStateUnsaved {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str(
			"a state write the fork hook started was still in flight when the fork's start ran out \
			 of time or retries to save the hook's state with the applied fork; the start fails and \
			 the hook runs again",
		)
	}
}

impl std::error::Error for ForkHookStateUnsaved {}

pub use crate::actor::task_types::LifecycleState;

// Test shim keeps moved tests in crate-root tests/ with private-module access.

pub enum LifecycleCommand {
	Start {
		reply: oneshot::Sender<Result<()>>,
	},
	Stop {
		reason: ShutdownKind,
		reply: oneshot::Sender<Result<()>>,
	},
	FireAlarm {
		reply: oneshot::Sender<Result<()>>,
	},
}

impl LifecycleCommand {
	fn kind(&self) -> &'static str {
		match self {
			Self::Start { .. } => "start",
			Self::Stop { .. } => "stop",
			Self::FireAlarm { .. } => "fire_alarm",
		}
	}

	fn stop_reason(&self) -> Option<&'static str> {
		match self {
			Self::Stop { reason, .. } => Some(shutdown_reason_label(*reason)),
			Self::Start { .. } => None,
			Self::FireAlarm { .. } => None,
		}
	}
}

pub(crate) fn try_send_lifecycle_command(
	sender: &mpsc::UnboundedSender<LifecycleCommand>,
	command: LifecycleCommand,
) -> Result<()> {
	sender
		.send(command)
		.map_err(|_| ActorLifecycleError::NotReady.build())
}

pub enum DispatchCommand {
	Action {
		name: String,
		args: Vec<u8>,
		incoming: IncomingInvocationContext,
		conn: ConnHandle,
		reply: oneshot::Sender<Result<Vec<u8>>>,
	},
	QueueSend {
		name: String,
		body: Vec<u8>,
		incoming: crate::telemetry::IncomingInvocationContext,
		conn: ConnHandle,
		request: Request,
		wait: bool,
		timeout_ms: Option<u64>,
		reply: oneshot::Sender<Result<QueueSendResult>>,
	},
	Http {
		request: Request,
		reply: oneshot::Sender<HttpDispatchResult>,
	},
	OpenWebSocket {
		conn: ConnHandle,
		ws: WebSocket,
		request: Option<Request>,
		reply: oneshot::Sender<Result<()>>,
	},
	WorkflowHistory {
		reply: oneshot::Sender<Result<Option<Vec<u8>>>>,
	},
	WorkflowReplay {
		entry_id: Option<String>,
		reply: oneshot::Sender<Result<Option<Vec<u8>>>>,
	},
}

impl DispatchCommand {
	fn kind(&self) -> &'static str {
		match self {
			Self::Action { .. } => "action",
			Self::QueueSend { .. } => "queue_send",
			Self::Http { .. } => "http",
			Self::OpenWebSocket { .. } => "open_websocket",
			Self::WorkflowHistory { .. } => "workflow_history",
			Self::WorkflowReplay { .. } => "workflow_replay",
		}
	}
}

pub(crate) fn try_send_dispatch_command(
	sender: &mpsc::UnboundedSender<DispatchCommand>,
	command: DispatchCommand,
) -> Result<()> {
	sender
		.send(command)
		.map_err(|_| ActorLifecycleError::NotReady.build())
}

#[derive(Debug)]
pub enum LifecycleEvent {
	SaveRequested {
		immediate: bool,
	},
	WorkflowFlushRequested {
		writes: Vec<WorkflowKvWrite>,
		reply: Reply<()>,
	},
	InspectorSerializeRequested,
	InspectorAttachmentsChanged,
	SleepTick,
	/// A state transaction released the state-save exclusion. The task resumes
	/// saves and workflow flushes it deferred while the transaction was open.
	StateTransactionFinished,
}

impl LifecycleEvent {
	fn kind(&self) -> &'static str {
		match self {
			Self::SaveRequested { .. } => "save_requested",
			Self::WorkflowFlushRequested { .. } => "workflow_flush_requested",
			Self::InspectorSerializeRequested => "inspector_serialize_requested",
			Self::InspectorAttachmentsChanged => "inspector_attachments_changed",
			Self::SleepTick => "sleep_tick",
			Self::StateTransactionFinished => "state_transaction_finished",
		}
	}
}

impl PartialEq for LifecycleEvent {
	fn eq(&self, other: &Self) -> bool {
		match self {
			Self::SaveRequested { immediate: left } => {
				if let Self::SaveRequested { immediate: right } = other {
					left == right
				} else {
					false
				}
			}
			Self::WorkflowFlushRequested { .. } => false,
			Self::InspectorSerializeRequested => {
				matches!(other, Self::InspectorSerializeRequested)
			}
			Self::InspectorAttachmentsChanged => {
				matches!(other, Self::InspectorAttachmentsChanged)
			}
			Self::SleepTick => matches!(other, Self::SleepTick),
			Self::StateTransactionFinished => matches!(other, Self::StateTransactionFinished),
		}
	}
}

impl Eq for LifecycleEvent {}

enum LiveExit {
	Shutdown { reason: ShutdownKind },
	Terminated,
}

struct SleepGraceState {
	deadline: Instant,
	reason: ShutdownKind,
}

struct PersistedStartup {
	actor: PersistedActor,
	run_wake_at: Option<i64>,
	/// The stored inspector token, so the start need not read it again.
	inspector_token: Option<String>,
	/// The individual actor forks behind the actor and the fork whose hook last ran.
	fork: rivetkit_actor_persist::generated::fork_v1::ForkState,
}

struct PendingLifecycleReply {
	command: &'static str,
	reason: Option<&'static str>,
	reply: oneshot::Sender<Result<()>>,
}

pub struct ActorTask {
	// === IDENTITY ===
	pub actor_id: String,
	pub generation: u32,

	// === INBOX CHANNELS ===
	/// Lifecycle commands (Start / Stop / FireAlarm) sent by the registry
	/// in response to engine-driven `EnvoyCallbacks` from the envoy client.
	pub lifecycle_inbox: mpsc::UnboundedReceiver<LifecycleCommand>,
	/// Client-originated work sent by `RegistryDispatcher` in
	/// `registry/dispatch.rs` (Action, OpenWebSocket, Workflow*) and
	/// `registry/http.rs` (Http, QueueSend).
	pub dispatch_inbox: mpsc::UnboundedReceiver<DispatchCommand>,
	/// Internal self-events the actor enqueues onto itself via `ActorContext`
	/// hooks (save/inspector/activity notifications from
	/// `actor/state.rs`, `actor/connection.rs`, `actor/context.rs`).
	pub lifecycle_events: mpsc::UnboundedReceiver<LifecycleEvent>,

	// === RUNTIME STATE ===
	pub lifecycle: LifecycleState,
	pub factory: Arc<ActorFactory>,
	pub ctx: ActorContext,
	/// The foreign runtime that hosts this generation's callbacks, such as a worker thread.
	runtime: Option<RuntimeSignals>,
	/// Set once the runtime was lost. Shutdown then skips every wait on it.
	runtime_gone: bool,

	// === STARTUP ===
	pub start_input: Option<Vec<u8>>,
	/// Whether this start is a fork's first start whose writes, the fork hook's included, are
	/// held in the cork and not yet handed to the startup commit. A start that fails while it
	/// is set drops them.
	fork_start_held: bool,

	// === USER RUNTIME BRIDGE ===
	/// Sends `ActorEvent`s from core subsystems and `ActorTask` to the
	/// user runtime adapter.
	actor_event_tx: Option<mpsc::UnboundedSender<ActorEvent>>,
	/// Receiver half. Not consumed by `ActorTask`. `spawn_run_handle`
	/// `take()`s it and hands it to the user `run` handler via `ActorStart`
	/// so the runtime adapter (e.g. NAPI receive loop) drains events there.
	actor_event_rx: Option<mpsc::UnboundedReceiver<ActorEvent>>,
	/// Join handle for the user `run` task spawned by `spawn_run_handle`.
	/// Awaited as a `select!` arm; cleared on shutdown abort/await.
	run_handle: Option<JoinHandle<Result<()>>>,
	/// One owned state-save or workflow attempt, retaining revision and transaction
	/// epoch until persistence answers. Shutdown joins it after revoking execution.
	pending_persistence: Option<PendingPersistence>,
	/// Set when a persistence-bound serialization failed to persist and no later save is
	/// scheduled for it, because shutdown joined it or a fatal storage error was reported.
	unpersisted_serialization: bool,
	/// Set once saves are abandoned for this generation, so the warning is logged only once.
	saves_abandoned: bool,
	/// An owned, read-only serialization reply. Dropping it during shutdown cannot
	/// discard a storage operation; the external adapter may still retain its sender.
	pending_inspector: Option<RuntimeBoxFuture<Result<Vec<StateDelta>>>>,

	// === INSPECTOR ===
	/// Live count of attached inspector websockets. Read from request-save
	/// hooks to decide whether to debounce a `SerializeState { Inspector }`.
	inspector_attach_count: Arc<AtomicU32>,
	/// Live `StateDelta` stream broadcast to attached inspector WebSockets
	/// so their snapshot stays in sync without re-fetching.
	inspector_overlay_tx: broadcast::Sender<Arc<Vec<u8>>>,

	// === TIMERS ===
	/// Next deadline at which `start_state_save` should flush a deferred
	/// state save. Cleared while no save is requested.
	pub state_save_deadline: Option<Instant>,
	/// Next deadline at which an inspector-driven `SerializeState` should
	/// fire. Debounces inspector overlay refreshes.
	pub inspector_serialize_state_deadline: Option<Instant>,
	/// Next deadline at which the actor becomes eligible for sleep if it
	/// stays idle. Cleared on activity and during sleep grace.
	pub sleep_deadline: Option<Instant>,

	// === SHUTDOWN ===
	/// The single lifecycle reply for shutdown. Engine actor2 sends at most
	/// one Stop command per actor instance; duplicates are a protocol bug.
	shutdown_reply: Option<PendingLifecycleReply>,
	/// Active sleep-grace idle wait. Polled by the main loop so grace keeps the
	/// same inbox/timer handling as the started actor.
	sleep_grace: Option<SleepGraceState>,
	/// Workflow flushes that arrived while a state transaction held the
	/// state-save exclusion, in arrival order. Drained when the transaction
	/// finishes, and rejected at shutdown.
	deferred_workflow_flushes: VecDeque<(Vec<WorkflowKvWrite>, Reply<()>)>,
	/// Explicit SQLite transaction state watched while a state save is deferred
	/// behind an open transaction, such as a manual `BEGIN`. The save is re-armed
	/// once the connection returns to autocommit.
	explicit_transaction_wait: Option<watch::Receiver<bool>>,
}

/// One storage operation at a time preserves state/workflow serialization order.
struct PendingPersistence {
	future: RuntimeBoxFuture<Result<bool>>,
	completion: PersistenceCompletion,
}

enum PersistenceCompletion {
	StateSave,
	Workflow {
		writes: Vec<WorkflowKvWrite>,
		reply: Reply<()>,
	},
}

impl ActorTask {
	pub fn new(
		actor_id: String,
		generation: u32,
		lifecycle_inbox: mpsc::UnboundedReceiver<LifecycleCommand>,
		dispatch_inbox: mpsc::UnboundedReceiver<DispatchCommand>,
		lifecycle_events: mpsc::UnboundedReceiver<LifecycleEvent>,
		factory: Arc<ActorFactory>,
		ctx: ActorContext,
		start_input: Option<Vec<u8>>,
	) -> Self {
		let (actor_event_tx, actor_event_rx) = mpsc::unbounded_channel();
		let (inspector_overlay_tx, _) = broadcast::channel(INSPECTOR_OVERLAY_CHANNEL_CAPACITY);
		let inspector_attach_count = Arc::new(AtomicU32::new(0));
		ctx.configure_inspector_runtime(
			Arc::clone(&inspector_attach_count),
			inspector_overlay_tx.clone(),
		);
		let inspector_ctx = ctx.downgrade();
		let inspector_attach_count_for_hook = Arc::clone(&inspector_attach_count);
		ctx.on_request_save(Box::new(move |_opts| {
			if inspector_attach_count_for_hook.load(Ordering::SeqCst) > 0 {
				if let Some(ctx) = ActorContext::from_weak(&inspector_ctx) {
					ctx.notify_inspector_serialize_requested();
				}
			}
		}));
		Self {
			actor_id,
			generation,
			lifecycle_inbox,
			dispatch_inbox,
			lifecycle_events,
			lifecycle: LifecycleState::default(),
			factory,
			ctx,
			runtime: None,
			runtime_gone: false,
			start_input,
			fork_start_held: false,
			actor_event_tx: Some(actor_event_tx),
			actor_event_rx: Some(actor_event_rx),
			run_handle: None,
			pending_persistence: None,
			unpersisted_serialization: false,
			saves_abandoned: false,
			pending_inspector: None,
			inspector_attach_count,
			inspector_overlay_tx,
			state_save_deadline: None,
			inspector_serialize_state_deadline: None,
			sleep_deadline: None,
			shutdown_reply: None,
			sleep_grace: None,
			deferred_workflow_flushes: VecDeque::new(),
			explicit_transaction_wait: None,
		}
	}

	/// Fails this generation promptly when `runtime` is lost, and refuses work while it does.
	pub(crate) fn with_runtime(mut self, runtime: Option<RuntimeSignals>) -> Self {
		self.runtime = runtime;
		self
	}

	#[tracing::instrument(
		skip_all,
		fields(
			actor_id = %self.actor_id,
			generation = self.generation,
			actor_key = %format_actor_key(self.ctx.key()),
		),
	)]
	pub async fn run(mut self) -> Result<()> {
		// Every exit, including a panic, releases save waiters this task can no longer serve.
		let _unpersisted_saves = FailUnpersistedSavesOnDrop(self.ctx.clone());
		let exit = self.run_live().await;
		let LiveExit::Shutdown { reason } = exit else {
			// Closed inboxes have no grace timer to revoke the adapter or its pending
			// serializer. Revoke first, but still join any dispatched storage operation.
			self.ctx.cancel_actor_abort_signal();
			self.ctx.cancel_shutdown_deadline();
			self.ctx.mark_shutdown_deadline_reached();
			if let Some(handle) = self.run_handle.as_mut() {
				handle.abort();
			}
			self.pending_inspector = None;
			self.finish_pending_persistence().await;
			self.ctx.fail_unpersisted_save_requests();
			self.join_aborted_run_handle().await;
			self.leave_runtime().await;
			self.record_inbox_depths();
			self.ctx.metrics().record_actor_stopped();
			return Ok(());
		};

		let result = match AssertUnwindSafe(self.run_shutdown(reason))
			.catch_unwind()
			.await
		{
			Ok(result) => result,
			Err(_) => Err(anyhow!("shutdown panicked during {reason:?}")),
		};
		self.leave_runtime().await;
		self.deliver_shutdown_reply(reason, &result);
		self.transition_to(LifecycleState::Terminated);
		self.record_inbox_depths();
		self.ctx.metrics().record_actor_stopped();
		result
	}

	async fn run_live(&mut self) -> LiveExit {
		let activity_notify = self.ctx.sleep_activity_notify();

		loop {
			if self.ctx.acknowledge_activity_dirty() {
				if let Some(exit) = self.on_activity_signal().await {
					return exit;
				}
			}
			// TODO: Sample inbox depths periodically instead of on every loop iteration.
			self.record_inbox_depths();
			tokio::select! {
				biased;
				_ = Self::wait_for_runtime_lost(self.runtime.as_ref()), if self.runtime.is_some() && !self.runtime_gone => {
					if let Some(exit) = self.on_runtime_lost() {
						return exit;
					}
				}
				lifecycle_command = self.lifecycle_inbox.recv() => {
					match lifecycle_command {
						Some(command) => {
							if let Some(exit) = self.handle_lifecycle(command).await {
								return exit;
							}
						}
						None => {
							self.log_closed_channel(
								"lifecycle_inbox",
								"actor task terminating because lifecycle command inbox closed",
							);
							return LiveExit::Terminated;
						}
					}
				}
				lifecycle_event = self.lifecycle_events.recv() => {
					match lifecycle_event {
						Some(event) => self.handle_event(event).await,
						None => {
							self.log_closed_channel(
								"lifecycle_events",
								"actor task terminating because lifecycle event inbox closed",
							);
							return LiveExit::Terminated;
						}
					}
				}
				_ = activity_notify.notified() => {
					self.ctx.acknowledge_activity_dirty();
					if let Some(exit) = self.on_activity_signal().await {
						return exit;
					}
				}
				_ = Self::sleep_grace_tick(self.sleep_grace.as_ref().map(|grace| grace.deadline)), if self.sleep_grace.is_some() => {
					if let Some(exit) = self.on_sleep_grace_deadline().await {
						return exit;
					}
				}
				dispatch_command = self.dispatch_inbox.recv(), if self.accepting_dispatch() => {
					match dispatch_command {
						Some(command) => self.handle_dispatch(command).await,
						None => {
							self.log_closed_channel(
								"dispatch_inbox",
								"actor task terminating because dispatch inbox closed",
							);
							return LiveExit::Terminated;
						}
					}
				}
				outcome = Self::wait_for_run_handle(self.run_handle.as_mut()), if self.run_handle.is_some() => {
					if let Some(exit) = self.handle_run_handle_outcome(outcome) {
						return exit;
					}
				}
				outcome = Self::wait_for_persistence(self.pending_persistence.as_mut()), if self.pending_persistence.is_some() => {
					self.complete_persistence(outcome);
					self.drain_deferred_workflow_flushes().await;
					if let Some(exit) = self.try_finish_grace() { return exit; }
				}
				outcome = Self::wait_for_inspector(self.pending_inspector.as_mut()), if self.pending_inspector.is_some() => {
					self.pending_inspector = None;
					self.on_inspector_finished(outcome);
				}
				_ = Self::state_save_tick(self.state_save_deadline), if self.state_save_timer_active() => {
					self.start_state_save();
				}
				_ = Self::explicit_transaction_finished(self.explicit_transaction_wait.as_mut()), if self.explicit_transaction_wait.is_some() => {
					self.on_explicit_transaction_finished();
				}
				_ = Self::inspector_serialize_state_tick(self.inspector_serialize_state_deadline), if self.inspector_serialize_timer_active() => {
					self.start_inspector_serialize_state();
				}
				_ = Self::sleep_tick(self.sleep_deadline), if self.sleep_timer_active() => {
					self.on_sleep_tick().await;
				}
			}

			if self.should_terminate() {
				return LiveExit::Terminated;
			}
		}
	}

	async fn handle_lifecycle(&mut self, command: LifecycleCommand) -> Option<LiveExit> {
		let command_kind = command.kind();
		let reason = command.stop_reason();
		self.log_lifecycle_command_received(command_kind, reason);
		if matches!(
			self.lifecycle,
			LifecycleState::SleepGrace | LifecycleState::DestroyGrace
		) {
			return self
				.handle_sleep_grace_lifecycle(command, command_kind, reason)
				.await;
		}
		match command {
			LifecycleCommand::Start { reply } => {
				let result = self.start_actor().await;
				let failed = result.is_err();
				if failed {
					self.finish_failed_startup().await;
					self.leave_runtime().await;
				}
				self.reply_lifecycle_command(command_kind, reason, reply, result);
				failed.then_some(LiveExit::Terminated)
			}
			LifecycleCommand::Stop { reason, reply } => {
				self.begin_stop(
					reason,
					command_kind,
					Some(shutdown_reason_label(reason)),
					reply,
				)
				.await
			}
			LifecycleCommand::FireAlarm { reply } => {
				let result = self.fire_due_alarms().await;
				self.reply_lifecycle_command(command_kind, reason, reply, result);
				None
			}
		}
	}

	async fn handle_sleep_grace_lifecycle(
		&mut self,
		command: LifecycleCommand,
		command_kind: &'static str,
		command_reason: Option<&'static str>,
	) -> Option<LiveExit> {
		match command {
			LifecycleCommand::Start { reply } => {
				self.reply_lifecycle_command(
					command_kind,
					command_reason,
					reply,
					Err(ActorLifecycleError::Stopping.build()),
				);
				None
			}
			LifecycleCommand::Stop { reason, reply } => {
				let current_reason = self.sleep_grace.as_ref().map(|grace| grace.reason);
				if current_reason != Some(reason) {
					debug_assert!(false, "engine actor2 sends one Stop per actor instance");
					tracing::warn!(
						actor_id = %self.ctx.actor_id(),
						reason = shutdown_reason_label(reason),
						current_reason = ?current_reason,
						"conflicting Stop during grace, ignoring"
					);
				}
				self.reply_lifecycle_command(command_kind, command_reason, reply, Ok(()));
				None
			}
			LifecycleCommand::FireAlarm { reply } => {
				let result = self.fire_due_alarms().await;
				self.reply_lifecycle_command(command_kind, command_reason, reply, result);
				None
			}
		}
	}

	async fn begin_stop(
		&mut self,
		reason: ShutdownKind,
		command: &'static str,
		command_reason: Option<&'static str>,
		reply: oneshot::Sender<Result<()>>,
	) -> Option<LiveExit> {
		match self.lifecycle {
			LifecycleState::Started => {
				self.register_shutdown_reply(command, command_reason, reply);
				self.drain_accepted_dispatch().await;
				self.begin_grace(reason).await;
				if self.runtime_gone {
					// No hook can run in a runtime that is gone, so there is nothing to wait for.
					self.sleep_grace = None;
					return Some(LiveExit::Shutdown { reason });
				}
				self.try_finish_grace()
			}
			LifecycleState::SleepGrace | LifecycleState::DestroyGrace => {
				let current_reason = self.sleep_grace.as_ref().map(|grace| grace.reason);
				if current_reason == Some(reason) {
					self.reply_lifecycle_command(command, command_reason, reply, Ok(()));
					None
				} else {
					debug_assert!(false, "engine actor2 sends one Stop per actor instance");
					tracing::warn!(
						actor_id = %self.ctx.actor_id(),
						reason = shutdown_reason_label(reason),
					current_reason = ?current_reason,
						"conflicting Stop during grace, ignoring"
					);
					self.reply_lifecycle_command(command, command_reason, reply, Ok(()));
					None
				}
			}
			LifecycleState::SleepFinalize | LifecycleState::Destroying => {
				debug_assert!(false, "engine actor2 sends one Stop per actor instance");
				tracing::warn!(
					actor_id = %self.ctx.actor_id(),
					reason = shutdown_reason_label(reason),
					"duplicate Stop after shutdown started, ignoring"
				);
				self.reply_lifecycle_command(command, command_reason, reply, Ok(()));
				None
			}
			LifecycleState::Terminated => {
				self.reply_lifecycle_command(command, command_reason, reply, Ok(()));
				None
			}
			LifecycleState::Loading => {
				self.reply_lifecycle_command(
					command,
					command_reason,
					reply,
					Err(ActorLifecycleError::NotReady.build()),
				);
				None
			}
		}
	}

	async fn drain_accepted_dispatch(&mut self) {
		while self.accepting_dispatch() {
			let Ok(command) = self.dispatch_inbox.try_recv() else {
				break;
			};
			self.handle_dispatch(command).await;
		}
	}

	async fn begin_grace(&mut self, reason: ShutdownKind) {
		tracing::debug!(
			actor_id = %self.ctx.actor_id(),
			reason = shutdown_reason_label(reason),
			"actor grace shutdown started"
		);
		// Teardown is background work on the shared SQLite pool: starting and serving actors go
		// ahead of it.
		self.ctx.sql().mark_background();
		self.ctx.suspend_alarm_dispatch();
		self.ctx.cancel_local_alarm_timeouts();
		self.ctx.set_local_alarm_callback(None);
		self.transition_to(match reason {
			ShutdownKind::Sleep => LifecycleState::SleepGrace,
			ShutdownKind::Destroy => LifecycleState::DestroyGrace,
		});
		// A save deferred behind a transaction that the dead database will never report as
		// finished gets no further attempt. Its waiters fail here, before the shutdown hook runs,
		// because a hook that awaits such a save would otherwise hold grace until its deadline.
		if self.ctx.sql().fatal_reported() {
			self.abandon_saves_on_fatal_database(None);
		}
		self.start_grace(reason);
		if !self.runtime_gone {
			self.emit_grace_events(reason);
		}
	}

	fn emit_grace_events(&mut self, reason: ShutdownKind) {
		// A sleeping actor's clients reconnect to wake it. A destroyed actor's clients must not,
		// because a `getOrCreate` reconnect would create the actor again.
		let close_reason = match reason {
			ShutdownKind::Sleep => None,
			ShutdownKind::Destroy => Some(ACTOR_DESTROYED_CLOSE_REASON),
		};
		let conns: Vec<_> = self.ctx.conns().collect();
		for conn in conns {
			let hibernatable_sleep =
				matches!(reason, ShutdownKind::Sleep) && conn.is_hibernatable();
			if hibernatable_sleep {
				self.ctx.request_hibernation_transport_save(conn.id());
				continue;
			}
			self.ctx.begin_core_dispatched_hook();
			let reply = self.core_dispatched_hook_reply("disconnect_conn");
			let conn_id = conn.id().to_owned();
			if let Err(error) = self.send_actor_event(
				"grace_disconnect_conn",
				ActorEvent::DisconnectConn {
					conn_id,
					reason: close_reason,
					reply,
				},
			) {
				tracing::error!(?error, "failed to enqueue disconnect cleanup event");
			}
		}

		self.ctx.begin_core_dispatched_hook();
		let reply = self.core_dispatched_hook_reply("run_graceful_cleanup");
		if let Err(error) = self.send_actor_event(
			"grace_run_cleanup",
			ActorEvent::RunGracefulCleanup { reason, reply },
		) {
			tracing::error!(?error, "failed to enqueue run cleanup event");
		}
		self.ctx.reset_sleep_timer();
	}

	fn core_dispatched_hook_reply(&self, operation: &'static str) -> Reply<()> {
		let (tx, rx) = oneshot::channel();
		let ctx = self.ctx.clone();
		let task = async move {
			match rx.await {
				Ok(Ok(())) => {}
				Ok(Err(error)) => {
					tracing::error!(?error, operation, "core dispatched hook failed");
				}
				Err(error) => {
					tracing::debug!(?error, operation, "core dispatched hook reply dropped");
				}
			}
			ctx.mark_core_dispatched_hook_completed();
		}
		.in_current_span();
		RuntimeSpawner::spawn(task);
		tx.into()
	}

	async fn handle_event(&mut self, event: LifecycleEvent) {
		tracing::debug!(
			actor_id = %self.ctx.actor_id(),
			event = event.kind(),
			"actor lifecycle event drained"
		);
		match event {
			LifecycleEvent::SaveRequested { immediate } => {
				self.schedule_state_save(immediate);
				self.sync_inspector_serialize_deadline();
			}
			LifecycleEvent::WorkflowFlushRequested { writes, reply } => {
				self.deferred_workflow_flushes.push_back((writes, reply));
				self.drain_deferred_workflow_flushes().await;
			}
			LifecycleEvent::StateTransactionFinished => {
				if self.ctx.save_requested() {
					self.schedule_state_save(self.ctx.save_requested_immediate());
					self.sync_inspector_serialize_deadline();
				}
				self.drain_deferred_workflow_flushes().await;
			}
			LifecycleEvent::InspectorSerializeRequested
			| LifecycleEvent::InspectorAttachmentsChanged => {
				self.sync_inspector_serialize_deadline();
			}
			LifecycleEvent::SleepTick => {
				self.on_sleep_tick().await;
			}
		}
	}

	/// Dispatches one workflow flush, preserving arrival order without waiting in
	/// the lifecycle loop. Open state transactions defer it until their notification.
	async fn drain_deferred_workflow_flushes(&mut self) {
		if self.pending_persistence.is_some() {
			return;
		}
		if !matches!(
			self.lifecycle,
			LifecycleState::Started | LifecycleState::SleepGrace
		) {
			for (_, reply) in self.deferred_workflow_flushes.drain(..) {
				reply.send(Err(ActorLifecycleError::NotReady.build()));
			}
			return;
		}
		if self.ctx.state_transaction_active() {
			return;
		}
		let Some((writes, reply)) = self.deferred_workflow_flushes.pop_front() else {
			return;
		};
		let save_request_revision = self.ctx.save_request_revision();
		let state_transaction_epoch = self.ctx.state_transaction_epoch();
		let (reply_tx, reply_rx) = oneshot::channel();
		if let Err(error) = self.send_actor_event(
			"workflow_flush_serialize_state",
			ActorEvent::SerializeState {
				reason: SerializeStateReason::Save,
				reply: Reply::from(reply_tx),
			},
		) {
			reply.send(Err(error));
			// A closed adapter cannot serialize any of the remaining queued writes.
			for (_, reply) in self.deferred_workflow_flushes.drain(..) {
				reply.send(Err(ActorLifecycleError::NotReady.build()));
			}
			return;
		}
		let ctx = self.ctx.clone();
		let pending_writes = writes.clone();
		let serialize_cap = self.shutdown_serialize_cap();
		self.pending_persistence = Some(PendingPersistence {
			completion: PersistenceCompletion::Workflow { writes, reply },
			future: boxed_runtime_future(async move {
				let deltas = await_save_serialization(
					ctx.shutdown_deadline_token(),
					reply_rx,
					serialize_cap,
					"receive workflow flush serialize-state reply",
				)
				.await?;
				ctx.save_state_and_workflow_batch_at_transaction_epoch(
					deltas,
					pending_writes,
					save_request_revision,
					state_transaction_epoch,
				)
				.await
			}),
		});
	}

	/// Completes the persistence the select arm just polled to its outcome.
	fn complete_persistence(&mut self, outcome: Result<bool>) {
		let Some(pending) = self.pending_persistence.take() else {
			tracing::error!(
				actor_id = %self.ctx.actor_id(),
				"persistence finished without a pending operation"
			);
			return;
		};
		self.on_persistence_finished(pending.completion, outcome);
	}

	fn on_persistence_finished(
		&mut self,
		completion: PersistenceCompletion,
		outcome: Result<bool>,
	) {
		match completion {
			PersistenceCompletion::StateSave => self.on_state_save_finished(outcome),
			PersistenceCompletion::Workflow { writes, reply } => match outcome {
				Ok(true) => reply.send(Ok(())),
				Ok(false) => {
					// The serialized state was discarded, so the retried flush must serialize it again.
					self.ctx.request_save(RequestSaveOpts {
						immediate: true,
						max_wait_ms: None,
					});
					self.deferred_workflow_flushes.push_front((writes, reply));
				}
				Err(error) => {
					reply.send(Err(error));
					if self.ctx.sql().fatal_reported() {
						// The flush consumed the adapter's dirty state too, so an empty final
						// snapshot must not report the abandoned save as written.
						self.unpersisted_serialization = true;
						self.abandon_saves_on_fatal_database(None);
					} else {
						self.request_resave_after_failed_persistence();
					}
				}
			},
		}
	}

	async fn handle_dispatch(&mut self, command: DispatchCommand) {
		let command_kind = command.kind();
		tracing::debug!(
			actor_id = %self.ctx.actor_id(),
			command = command_kind,
			"actor dispatch command received"
		);
		if let Some(error) = self.dispatch_lifecycle_error() {
			// A connection refused during a destroy must not be retried, or a `getOrCreate`
			// reconnect would create the actor again.
			let error = if matches!(command, DispatchCommand::OpenWebSocket { .. })
				&& self.destroy_in_progress()
			{
				ActorLifecycleError::Destroyed.build()
			} else {
				error
			};
			self.reply_dispatch_error(command, error);
			self.log_dispatch_command_handled(command_kind, "rejected_lifecycle");
			return;
		}

		match command {
			DispatchCommand::Action {
				name,
				args,
				incoming,
				conn,
				reply,
			} => {
				let invocation = ActorInvocation::start_action(&self.ctx, &name, incoming);
				let invocation_telemetry = invocation.telemetry();
				tracing::info!(
					actor_id = %self.ctx.actor_id(),
					action_name = %name,
					conn_id = ?conn.id(),
					args_len = args.len(),
					"actor task: handling DispatchCommand::Action"
				);
				let (tracked_reply_tx, tracked_reply_rx) = oneshot::channel();
				let action_name_for_log = name.clone();
				match self.send_actor_event(
					"dispatch_action",
					ActorEvent::Action {
						name,
						args,
						conn: Some(conn),
						scheduled_fire: None,
						invocation_telemetry: Some(invocation_telemetry),
						reply: Reply::from(tracked_reply_tx),
					},
				) {
					Ok(()) => {
						tracing::info!(
							actor_id = %self.ctx.actor_id(),
							action_name = %action_name_for_log,
							"actor task: ActorEvent::Action enqueued"
						);
						self.log_dispatch_command_handled(command_kind, "enqueued");
						let actor_id = self.ctx.actor_id().to_owned();
						let ctx = self.ctx.clone();
						self.ctx.spawn_work(ActorWorkKind::Action, async move {
							let result = match tracked_reply_rx.await {
								Ok(result) => {
									let result = result.map_err(|error| {
										ctx.attach_actor_to_error(started_action_error(error))
									});
									tracing::info!(
										actor_id = %actor_id,
										action_name = %action_name_for_log,
										ok = result.is_ok(),
										"actor task: tracked reply received, forwarding"
									);
									result
								}
								Err(_) => {
									tracing::warn!(
										actor_id = %actor_id,
										action_name = %action_name_for_log,
										"actor task: tracked reply dropped before completion"
									);
									let error = ctx.attach_actor_to_error(
										ActorLifecycleError::DroppedReply.build(),
									);
									Err(error)
								}
							};
							invocation.finish(result.as_ref().err());
							let _ = reply.send(result);
						});
					}
					Err(error) => {
						tracing::warn!(
							actor_id = %self.ctx.actor_id(),
							action_name = %action_name_for_log,
							?error,
							"actor task: failed to enqueue ActorEvent::Action"
						);
						let error = self.attach_actor_to_error(error);
						invocation.finish(Some(&error));
						let _ = reply.send(Err(error));
						self.log_dispatch_command_handled(command_kind, "enqueue_failed");
					}
				}
			}
			DispatchCommand::QueueSend {
				name,
				body,
				incoming,
				conn,
				request,
				wait,
				timeout_ms,
				reply,
			} => {
				let invocation = ActorInvocation::start_queue_send(&self.ctx, &name, incoming);
				match self.send_actor_event(
					"dispatch_queue_send",
					ActorEvent::QueueSend {
						name,
						body,
						conn,
						request,
						wait,
						timeout_ms,
						invocation_telemetry: Some(invocation.telemetry()),
						reply: Reply::from(reply)
							.on_reply(move |result| invocation.finish(result.as_ref().err())),
					},
				) {
					Ok(()) => {
						self.log_dispatch_command_handled(command_kind, "enqueued");
					}
					Err(_error) => {
						self.log_dispatch_command_handled(command_kind, "enqueue_failed");
					}
				}
			}
			DispatchCommand::Http { request, reply } => {
				let incoming = IncomingInvocationContext::from_http_headers(request.headers());
				let invocation = ActorInvocation::start_request(&self.ctx, &request, incoming);
				match self.send_actor_event(
					"dispatch_http",
					ActorEvent::HttpRequest {
						request,
						invocation_telemetry: Some(invocation.telemetry()),
						reply: Reply::from(reply)
							.on_reply(move |result| invocation.finish_request(result.as_ref())),
					},
				) {
					Ok(()) => {
						self.log_dispatch_command_handled(command_kind, "enqueued");
					}
					Err(_error) => {
						self.log_dispatch_command_handled(command_kind, "enqueue_failed");
					}
				}
			}
			DispatchCommand::OpenWebSocket {
				conn,
				ws,
				request,
				reply,
			} => {
				match self.send_actor_event(
					"dispatch_websocket_open",
					ActorEvent::WebSocketOpen {
						conn,
						ws,
						request,
						reply: Reply::from(reply),
					},
				) {
					Ok(()) => {
						self.log_dispatch_command_handled(command_kind, "enqueued");
					}
					Err(_error) => {
						self.log_dispatch_command_handled(command_kind, "enqueue_failed");
					}
				}
			}
			DispatchCommand::WorkflowHistory { reply } => {
				match self.send_actor_event(
					"dispatch_workflow_history",
					ActorEvent::WorkflowHistoryRequested {
						reply: Reply::from(reply),
					},
				) {
					Ok(()) => {
						self.log_dispatch_command_handled(command_kind, "enqueued");
					}
					Err(_error) => {
						self.log_dispatch_command_handled(command_kind, "enqueue_failed");
					}
				}
			}
			DispatchCommand::WorkflowReplay { entry_id, reply } => {
				match self.send_actor_event(
					"dispatch_workflow_replay",
					ActorEvent::WorkflowReplayRequested {
						entry_id,
						reply: Reply::from(reply),
					},
				) {
					Ok(()) => {
						self.log_dispatch_command_handled(command_kind, "enqueued");
					}
					Err(_error) => {
						self.log_dispatch_command_handled(command_kind, "enqueue_failed");
					}
				}
			}
		}
	}

	fn log_dispatch_command_handled(&self, command: &'static str, outcome: &'static str) {
		tracing::debug!(
			actor_id = %self.ctx.actor_id(),
			command,
			outcome,
			"actor dispatch command handled"
		);
	}

	fn send_actor_event(&self, operation: &'static str, event: ActorEvent) -> Result<()> {
		let sender = self
			.actor_event_tx
			.as_ref()
			.ok_or_else(|| ActorLifecycleError::NotReady.build())?;
		tracing::debug!(
			actor_id = %self.ctx.actor_id(),
			operation,
			event = event.kind(),
			"actor event enqueued"
		);
		sender
			.send(event)
			.map_err(|_| ActorLifecycleError::NotReady.build())
	}

	fn reply_dispatch_error(&self, command: DispatchCommand, error: anyhow::Error) {
		let error = self.ctx.attach_actor_to_error(error);
		match command {
			DispatchCommand::Action { reply, .. } => {
				let _ = reply.send(Err(error));
			}
			DispatchCommand::QueueSend { reply, .. } => {
				let _ = reply.send(Err(error));
			}
			DispatchCommand::Http { reply, .. } => {
				let _ = reply.send(Err(error));
			}
			DispatchCommand::OpenWebSocket { reply, .. } => {
				let _ = reply.send(Err(error));
			}
			DispatchCommand::WorkflowHistory { reply } => {
				let _ = reply.send(Err(error));
			}
			DispatchCommand::WorkflowReplay { reply, .. } => {
				let _ = reply.send(Err(error));
			}
		}
	}

	fn attach_actor_to_error(&self, error: anyhow::Error) -> anyhow::Error {
		self.ctx.attach_actor_to_error(error)
	}

	fn destroy_in_progress(&self) -> bool {
		self.ctx.destroy_requested()
			|| matches!(
				self.lifecycle,
				LifecycleState::DestroyGrace | LifecycleState::Destroying
			)
	}

	fn dispatch_lifecycle_error(&self) -> Option<anyhow::Error> {
		if self
			.runtime
			.as_ref()
			.is_some_and(|runtime| runtime.refuses_work.is_cancelled())
		{
			// Clients retry this error and reach the next generation once this one has stopped.
			return Some(ActorLifecycleError::Stopping.build());
		}
		// TODO: Share admission policy with RegistryDispatcher::active_actor.
		if self.ctx.destroy_requested() {
			self.ctx.warn_work_sent_to_stopping_instance("dispatch");
			return Some(ActorLifecycleError::Destroying.build());
		}

		match self.lifecycle {
			LifecycleState::Started | LifecycleState::SleepGrace => None,
			LifecycleState::SleepFinalize | LifecycleState::DestroyGrace => {
				self.ctx.warn_work_sent_to_stopping_instance("dispatch");
				Some(ActorLifecycleError::Stopping.build())
			}
			LifecycleState::Destroying | LifecycleState::Terminated => {
				self.ctx.warn_work_sent_to_stopping_instance("dispatch");
				Some(ActorLifecycleError::Destroying.build())
			}
			LifecycleState::Loading => {
				self.ctx.warn_self_call_risk("dispatch");
				Some(ActorLifecycleError::NotReady.build())
			}
		}
	}

	async fn start_actor(&mut self) -> Result<()> {
		let mut startup_timer = self.ctx.metrics().begin_startup_timer();
		let startup_started_at = Instant::now();
		let actor_id = self.ctx.actor_id().to_owned();
		if !self.ctx.started() {
			self.ctx.configure_sleep(self.factory.config().clone());
			self.ctx
				.configure_connection_runtime(self.factory.config().clone());
		}
		self.ensure_actor_event_channel();
		self.ctx.configure_actor_events(self.actor_event_tx.clone());

		self.ctx.begin_startup_commits();
		let schema_started_at = Instant::now();
		let start_received_at = self.ctx.take_start_received_at();
		// Time before `start_actor` counts against the engine's start timeout too.
		let fork_hook_save_budget_started_at = start_received_at.unwrap_or(startup_started_at);
		// Recorded once the start knows whether the actor is new.
		let before_storage = start_received_at
			.map(|received_at| schema_started_at.saturating_duration_since(received_at));
		let storage_result = crate::actor::migrate_kv_to_sqlite::ensure_startup_storage(&self.ctx)
			.await
			.context("initialize internal sqlite schema");
		let storage_elapsed = schema_started_at.elapsed();
		// A failed start never learns whether the actor is new, so failures are recorded
		// at once with no label; successful steps are recorded once `is_new` is known.
		let mut storage = match storage_result {
			Ok(storage) => storage,
			Err(error) => {
				self.ctx.metrics().observe_startup_phase(
					StartupPhase::StartupStorage,
					None,
					"error",
					storage_elapsed,
				);
				return Err(error);
			}
		};
		let inspector_token_initialized = storage.inspector_token_initialized;
		let bootstrapped = storage.bootstrapped;
		let first_generation = storage.first_generation;
		tracing::debug!(
			actor_id = %actor_id,
			duration_ms = duration_ms_f64(schema_started_at.elapsed()),
			"perf internal: initInternalSqliteSchemaMs"
		);

		let load_state_started_at = Instant::now();
		let load_state_result = self.load_persisted_startup(bootstrapped).await;
		let load_state_elapsed = load_state_started_at.elapsed();
		let persisted = match load_state_result {
			Ok(persisted) => persisted,
			Err(error) => {
				self.ctx.metrics().observe_startup_phase(
					StartupPhase::LoadPersisted,
					None,
					"error",
					load_state_elapsed,
				);
				return Err(error);
			}
		};
		let is_new = !persisted.actor.has_initialized;
		let stored_inspector_token = persisted.inspector_token.clone();
		// The first start of an individual actor fork runs the runtime's fork hook. The
		// start command's input is the fork input; the copied record keeps the source's.
		let pending_fork = crate::actor::fork::pending(
			&persisted.fork,
			self.ctx.take_start_fork(),
			self.start_input.clone(),
		);
		let fork_chain = match &pending_fork {
			Some((next, _)) => crate::actor::fork::chain_of(next),
			None => crate::actor::fork::chain_of(&persisted.fork),
		};
		self.ctx.set_fork_chain(fork_chain);
		startup_timer.set_is_new(is_new);
		self.ctx.metrics().observe_startup_storage(
			is_new,
			storage_elapsed,
			&storage.phases,
			load_state_elapsed,
		);
		if let Some(before_storage) = before_storage {
			self.ctx.metrics().observe_startup_phase(
				StartupPhase::BeforeStorage,
				Some(is_new),
				"success",
				before_storage,
			);
		}
		tracing::debug!(
			actor_id = %actor_id,
			duration_ms = duration_ms_f64(load_state_started_at.elapsed()),
			"perf internal: loadStateMs"
		);

		// A new actor's startup writes, from its staged bootstrap through the runtime's schema
		// migrations to its initial state, stay in memory until PostReady makes them durable
		// as one commit. A start that fails first commits what it wrote when the database
		// closes, as separate commits would have. A fork's first start holds its writes the
		// same way, so its hook's writes and the fork's record commit together; a fork start
		// that fails first drops them instead, since without the applied fork the next start
		// runs the hook again on top of them. The fork's cork drops them on every close,
		// including a panic on the database's worker, not only through the explicit discard,
		// and a fork transaction that would take the cork past one commit fails as too large
		// instead of sending part of it. Only the local backend corks.
		#[cfg(feature = "sqlite-local")]
		let startup_corked = if is_new || pending_fork.is_some() {
			let close = if pending_fork.is_some() {
				CorkClose::Discard
			} else {
				CorkClose::Flush
			};
			self.ctx
				.sql()
				.cork_commits(close)
				.await
				.context("hold new actor startup commits")?
		} else {
			false
		};
		#[cfg(not(feature = "sqlite-local"))]
		let startup_corked = false;
		self.fork_start_held = startup_corked && pending_fork.is_some();
		let mut inspector_mirror_token = storage.inspector_mirror_token.take();

		self.ctx.metrics().set_startup_phase(StartupPhase::CoreInit);
		let core_init_started_at = Instant::now();
		let core_init_result: Result<()> = async {
			self.ctx.load_persisted_actor(persisted.actor);
			self.ctx.load_run_wake_at(persisted.run_wake_at);
			// New manual-startup runtimes must not persist initialization until the
			// runtime startup_ready handshake completes. The runtime preamble owns
			// initial state creation.
			if !is_new || !self.factory.requires_manual_startup_ready() {
				self.ctx.set_has_initialized(true);
				self.ctx
					.persist_state(SaveStateOpts { immediate: true })
					.await
					.context("persist actor initialization")?;
			}
			let init_inspector_token_started_at = Instant::now();
			// A stored token is authoritative, so the start does not wait on the check of its
			// dashboard mirror; the mirror is checked and repaired in the background.
			// A fork's copy holds its source's token; the fork gets its own, so the source's
			// inspector credential does not open it.
			match (
				&stored_inspector_token,
				inspector_token_initialized,
				pending_fork.is_some(),
			) {
				// The fork's startup commit is held, so its new token's mirror is written only
				// after that commit, as a bootstrap's is.
				(_, _, true) => {
					let rotated = crate::inspector::auth::rotate_inspector_token(&self.ctx)
						.await
						.context("rotate forked actor inspector token")?;
					// Without a new token the copy keeps the source's stored token, and writing
					// its mirror again after the commit only restates what the mirror holds.
					if rotated.is_some() {
						inspector_mirror_token = rotated;
					}
				}
				(_, true, false) => {}
				(Some(token), false, false) => {
					spawn_inspector_mirror_check(&self.ctx, token.clone())
				}
				(None, false, false) => crate::inspector::auth::init_inspector_token(&self.ctx)
					.await
					.context("initialize inspector token")?,
			}
			tracing::debug!(
				actor_id = %actor_id,
				duration_ms = duration_ms_f64(init_inspector_token_started_at.elapsed()),
				"perf internal: initInspectorTokenMs"
			);
			// A just-bootstrapped actor has no connections, schedule events or history, so it
			// reads none of them and its staged bootstrap commits with its first transaction.
			if !bootstrapped {
				self.ctx
					.restore_hibernatable_connections()
					.await
					.context("restore hibernatable connections")?;
			}
			// A fork's copied hibernated connections belong to its source's gateway requests.
			Self::settle_hibernated_connections(self.ctx.clone(), pending_fork.is_some())
				.await
				.context("settle hibernated connections")?;
			if bootstrapped {
				self.ctx
					.init_alarms_for_bootstrapped_actor(first_generation);
			} else {
				self.ctx.init_alarms().await;
			}
			Ok(())
		}
		.await;
		self.ctx.metrics().observe_startup_phase_result(
			StartupPhase::CoreInit,
			Some(is_new),
			core_init_started_at,
			core_init_result,
		)?;

		self.transition_to(LifecycleState::Started);
		self.ctx
			.metrics()
			.set_startup_phase(StartupPhase::RuntimePreamble);
		let runtime_preamble_started_at = Instant::now();
		let (fork_state, fork_start) = match pending_fork {
			Some((next, start)) => (Some(next), Some(start)),
			None => (None, None),
		};
		let runtime_preamble_result = self.spawn_run_handle(is_new, fork_start).await;
		self.ctx.metrics().observe_startup_phase_result(
			StartupPhase::RuntimePreamble,
			Some(is_new),
			runtime_preamble_started_at,
			runtime_preamble_result,
		)?;

		self.ctx
			.metrics()
			.set_startup_phase(StartupPhase::PostReady);
		let post_ready_started_at = Instant::now();
		let post_ready_result: Result<()> = async {
			// Manual-startup runtimes usually mark initialization during their preamble.
			// This is the fallback for runtimes that completed startup without doing so.
			if is_new && !self.ctx.persisted_actor().has_initialized {
				self.ctx.set_has_initialized(true);
			}
			// A fork's hook edits state like a new actor's preamble does. The statement that
			// records the applied fork is handed to the startup save, which runs it in the batch
			// that writes the hook's state, so the hook's final state edits and the applied fork
			// are one commit on every backend, held or not. No other state write can carry it.
			// A runtime holds the hook's edits until it is asked to serialize them; on remote
			// SQLite a state transaction the hook commits itself lands at once, without the
			// record.
			let mut unwritten_fork = Vec::new();
			if let Some(fork_state) = &fork_state {
				let encoded = crate::actor::fork::encode_state(fork_state)?;
				unwritten_fork.push(internal_storage::fork_state_statement(encoded));
				self.save_fork_hook_state(&mut unwritten_fork, fork_hook_save_budget_started_at)
					.await
					.context("save the fork hook's state")?;
			}
			if is_new || fork_state.is_some() {
				self.ctx
					.persist_state_carrying(SaveStateOpts { immediate: true }, &mut unwritten_fork)
					.await
					.context("persist actor startup state")?;
			}
			// A hook that left no state to write records the fork on its own.
			if !unwritten_fork.is_empty() {
				self.ctx
					.sql()
					.execute_batch(unwritten_fork)
					.await
					.context("record the applied actor fork")?;
			}
			if startup_corked {
				// The startup commit owns the held writes from here, whatever its outcome.
				self.fork_start_held = false;
				self.spawn_startup_commit(inspector_mirror_token);
			} else if let Some(token) = inspector_mirror_token {
				spawn_inspector_mirror(&self.ctx, token);
			}
			self.reset_sleep_deadline().await;
			// A just-bootstrapped actor had no schedule before this start, and anything its
			// preamble scheduled arms its own alarm. Skipping the read keeps startup from
			// queueing behind the startup commit that its first requests overlap.
			if !bootstrapped {
				self.ctx.drain_overdue_scheduled_events().await?;
			}
			// A startup commit that already failed fails the start, as an awaited one did.
			self.ctx.finish_startup_commits()?;
			Ok(())
		}
		.await;
		self.ctx.metrics().observe_startup_phase_result(
			StartupPhase::PostReady,
			Some(is_new),
			post_ready_started_at,
			post_ready_result,
		)?;
		let startup_elapsed = startup_timer.finish_success();
		tracing::debug!(
			actor_id = %actor_id,
			duration_ms = duration_ms_f64(startup_elapsed),
			is_new,
			"perf internal: startupTotalMs"
		);
		Ok(())
	}

	/// Serializes the state edits a fork's hook requested a save for and writes them with the
	/// statements in `fork_record`, which the write empties, so they join the held startup
	/// commit. Nothing is written, and `fork_record` is left, when the hook requested no save.
	///
	/// A save the hook started and did not await, or a state transaction it left open, makes the
	/// write refuse the serialized state. The hook's final state must still ride the fork record,
	/// so this waits for those writes and serializes again, with a short backoff between passes.
	/// The first pass is not bounded by the startup budget, since a slow start before it must not
	/// fail a write that nothing refused; it is bounded by `ENGINE_START_EFFECT_TIMEOUT` from
	/// `budget_started_at`, past which the engine has failed the start already. Each retry, its
	/// wait for the in-flight writes and its backoff are bounded by `FORK_HOOK_SAVE_STARTUP_BUDGET`
	/// from `budget_started_at`, below the engine's start timeout, and the passes by
	/// `FORK_HOOK_SAVE_MAX_PASSES`. A write still refused then fails the start with
	/// [`ForkHookStateUnsaved`], which discards the held writes, so the next start runs the hook
	/// again instead of finding the fork applied without its edits.
	async fn save_fork_hook_state(
		&mut self,
		fork_record: &mut Vec<SqliteBatchStatement>,
		budget_started_at: Instant,
	) -> Result<()> {
		if !self.ctx.save_requested() {
			return Ok(());
		}

		// The first pass waits for its reply like any other startup step, up to the engine's
		// start window, past which the engine has failed the start.
		let first_reply_cap = self.shutdown_serialize_cap();
		let engine_deadline = budget_started_at + ENGINE_START_EFFECT_TIMEOUT;
		let engine_remaining = engine_deadline.saturating_duration_since(Instant::now());
		let first_pass = timeout(
			engine_remaining,
			self.save_fork_hook_state_pass(fork_record, first_reply_cap),
		)
		.await;
		let first_pass = match first_pass {
			Ok(first_pass) => first_pass,
			Err(elapsed) => {
				tracing::warn!(
					actor_id = %self.ctx.actor_id(),
					elapsed_ms = duration_ms_f64(budget_started_at.elapsed()),
					timeout_ms = duration_ms_f64(ENGINE_START_EFFECT_TIMEOUT),
					"fork hook state was not written within the engine's start effect timeout; failing the start so the hook runs again"
				);
				return Err(elapsed).context(
					"the fork hook's state was not written within the engine's start effect timeout",
				);
			}
		};
		if first_pass? {
			return Ok(());
		}

		// Retries wait for the refusing writes, so they spend the start's budget.
		let deadline = budget_started_at + FORK_HOOK_SAVE_STARTUP_BUDGET;
		let mut backoff = FORK_HOOK_SAVE_INITIAL_BACKOFF;
		for pass in 2..=FORK_HOOK_SAVE_MAX_PASSES {
			let refused_passes = pass - 1;
			let remaining = deadline.saturating_duration_since(Instant::now());
			tracing::debug!(
				actor_id = %self.ctx.actor_id(),
				refused_pass = refused_passes,
				remaining_ms = duration_ms_f64(remaining),
				"fork hook state refused by an in-flight state write, waiting to serialize again"
			);
			if remaining.is_zero() {
				return Err(self.fork_hook_state_unsaved(budget_started_at, refused_passes));
			}
			if timeout(remaining, self.ctx.wait_for_pending_state_writes())
				.await
				.is_err()
			{
				return Err(self.fork_hook_state_unsaved(budget_started_at, refused_passes));
			}

			let remaining = deadline.saturating_duration_since(Instant::now());
			if remaining.is_zero() {
				return Err(self.fork_hook_state_unsaved(budget_started_at, refused_passes));
			}
			sleep(backoff.min(remaining)).await;
			backoff = (backoff * 2).min(FORK_HOOK_SAVE_MAX_BACKOFF);

			let remaining = deadline.saturating_duration_since(Instant::now());
			match timeout(
				remaining,
				self.save_fork_hook_state_pass(fork_record, remaining),
			)
			.await
			{
				Ok(written) => {
					if written? {
						return Ok(());
					}
				}
				Err(_elapsed) => {
					return Err(self.fork_hook_state_unsaved(budget_started_at, refused_passes));
				}
			}
		}
		Err(self.fork_hook_state_unsaved(budget_started_at, FORK_HOOK_SAVE_MAX_PASSES))
	}

	/// Logs why the fork hook's state could not be written and returns [`ForkHookStateUnsaved`].
	/// A hook that is slow every time and leaves a state write in flight fails each start here, so
	/// the warning carries how long the start had run, which tells a spent startup budget apart
	/// from a write refused on every pass.
	fn fork_hook_state_unsaved(
		&self,
		budget_started_at: Instant,
		refused_passes: u32,
	) -> anyhow::Error {
		tracing::warn!(
			actor_id = %self.ctx.actor_id(),
			refused_passes,
			elapsed_ms = duration_ms_f64(budget_started_at.elapsed()),
			budget_ms = duration_ms_f64(FORK_HOOK_SAVE_STARTUP_BUDGET),
			"fork hook state still refused by a state write the hook left in flight; failing the start so the hook runs again"
		);
		ForkHookStateUnsaved.into()
	}

	/// Serializes the fork hook's state once and writes it with `fork_record` if no other state
	/// write refuses it. Returns whether it was written. `reply_cap` bounds the wait for the
	/// serialized state only once shutdown has started.
	async fn save_fork_hook_state_pass(
		&mut self,
		fork_record: &mut Vec<SqliteBatchStatement>,
		reply_cap: Duration,
	) -> Result<bool> {
		let save_request_revision = self.ctx.save_request_revision();
		let state_transaction_epoch = self.ctx.state_transaction_epoch();
		let (reply_tx, reply_rx) = oneshot::channel();
		self.send_actor_event(
			"fork_hook_serialize_state",
			ActorEvent::SerializeState {
				reason: SerializeStateReason::Save,
				reply: Reply::from(reply_tx),
			},
		)?;
		let deltas = await_save_serialization(
			self.ctx.shutdown_deadline_token(),
			reply_rx,
			reply_cap,
			"receive fork hook serialize-state reply",
		)
		.await?;
		self.ctx
			.save_state_carrying_at_transaction_epoch(
				deltas,
				save_request_revision,
				state_transaction_epoch,
				fork_record,
			)
			.await
	}

	/// Makes a new actor's held startup writes durable as one commit in the background, so its
	/// first requests run while the commit is in flight. Responses wait for it. The inspector
	/// token mirror is written once the commit is durable.
	fn spawn_startup_commit(&self, inspector_mirror_token: Option<String>) {
		let ctx = self.ctx.clone();
		self.ctx.run_startup_commit(async move {
			let started_at = Instant::now();
			let vfs_before = ctx.sql().metrics();
			let result = ctx
				.sql()
				.uncork_commits()
				.await
				.context("commit new actor startup writes");
			let outcome = match &result {
				Ok(()) => "success",
				Err(_) => "error",
			};
			ctx.metrics().observe_startup_phase(
				StartupPhase::StartupCommit,
				Some(true),
				outcome,
				started_at.elapsed(),
			);
			result?;
			// The VFS sums each commit's transport time, so the startup commit's own round trip
			// is the difference across it when it was the only commit.
			if let (Some(before), Some(after)) = (vfs_before, ctx.sql().metrics())
				&& after.commit_count == before.commit_count + 1
			{
				let transport_ns = after.transport_ns.saturating_sub(before.transport_ns);
				ctx.metrics().observe_startup_phase(
					StartupPhase::StartupCommitTransport,
					Some(true),
					"success",
					Duration::from_nanos(transport_ns),
				);
			}
			if let Some(token) = inspector_mirror_token {
				spawn_inspector_mirror(&ctx, token);
			}
			Ok(())
		});
	}

	/// Loads the persisted actor. A fresh actor whose storage this startup just bootstrapped
	/// has a finished legacy import and no snapshot, so it reads neither.
	async fn load_persisted_startup(&mut self, bootstrapped: bool) -> Result<PersistedStartup> {
		if bootstrapped {
			return Ok(self.fresh_startup());
		}
		// One read covers the import marker and the snapshot. Only an actor whose legacy KV
		// import is unfinished imports it and reads again.
		let mut read = crate::actor::internal_storage::load_actor_startup(self.ctx.sql())
			.await
			.context("load persisted actor startup data from sqlite")?;
		if read.import_state.as_deref()
			!= Some(crate::actor::migrate_kv_to_sqlite::KV_IMPORT_STATE_DONE)
		{
			crate::actor::migrate_kv_to_sqlite::import_core_state_if_needed(&self.ctx)
				.await
				.context("import legacy core actor storage to sqlite")?;
			read = crate::actor::internal_storage::load_actor_startup(self.ctx.sql())
				.await
				.context("load persisted actor startup data from sqlite")?;
		}
		let fork = crate::actor::fork::state_from_row(read.fork_state)?;
		if let Some(snapshot) = read.snapshot {
			return Ok(PersistedStartup {
				actor: snapshot.actor,
				run_wake_at: snapshot.run_wake_at,
				inspector_token: read.inspector_token,
				fork,
			});
		}
		let mut fresh = self.fresh_startup();
		fresh.inspector_token = read.inspector_token;
		fresh.fork = fork;
		Ok(fresh)
	}

	/// The startup state of an actor with no persisted snapshot.
	fn fresh_startup(&self) -> PersistedStartup {
		PersistedStartup {
			actor: PersistedActor {
				input: self.start_input.clone().map(Into::into),
				..PersistedActor::default()
			},
			run_wake_at: None,
			inspector_token: None,
			fork: crate::actor::fork::empty_state(),
		}
	}

	fn ensure_actor_event_channel(&mut self) {
		if self.actor_event_tx.is_some() && self.actor_event_rx.is_some() {
			return;
		}

		let (actor_event_tx, actor_event_rx) = mpsc::unbounded_channel();
		self.actor_event_tx = Some(actor_event_tx);
		self.actor_event_rx = Some(actor_event_rx);
	}

	async fn spawn_run_handle(
		&mut self,
		is_new: bool,
		fork: Option<crate::actor::fork::ActorForkStart>,
	) -> Result<()> {
		if self.run_handle.is_some() {
			return Ok(());
		}

		let Some(actor_events) = self.actor_event_rx.take() else {
			return Ok(());
		};
		let requires_manual_startup_ready = self.factory.requires_manual_startup_ready();
		let (startup_ready_tx, startup_ready_rx) = if requires_manual_startup_ready {
			let (tx, rx) = oneshot::channel();
			(Some(tx), Some(rx))
		} else {
			(None, None)
		};
		let start = ActorStart {
			ctx: self.ctx.clone(),
			input: self.ctx.persisted_actor().input.clone().map(Into::into),
			is_new,
			snapshot: (!is_new).then(|| self.ctx.state()),
			hibernated: self
				.ctx
				.conns()
				.filter(|conn| conn.is_hibernatable())
				.map(|conn| {
					let bytes = conn.state();
					(conn, bytes)
				})
				.collect(),
			fork,
			events: ActorEvents::new(self.ctx.actor_id().to_owned(), actor_events),
			startup_ready: startup_ready_tx,
		};
		let factory = self.factory.clone();
		let runtime_lost = self.runtime.as_ref().map(|runtime| runtime.lost.clone());
		let run_dispatch = tracing::dispatcher::get_default(Clone::clone);
		self.run_handle = Some(RuntimeSpawner::spawn(
			async move {
				let run = AssertUnwindSafe(factory.start(start)).catch_unwind();
				// Dropping the adapter future is the only way to release work that waits on
				// a runtime that is gone; its callbacks can never answer.
				let outcome = match runtime_lost {
					Some(runtime_lost) => {
						tokio::select! {
							biased;
							_ = runtime_lost.cancelled() => {
								return Err(ActorRuntime::WorkerThreadLost.build());
							}
							outcome = run => outcome,
						}
					}
					None => run.await,
				};
				match outcome {
					Ok(result) => result,
					Err(_) => Err(ActorRuntime::Panicked {
						operation: "run handler".to_owned(),
					}
					.build()),
				}
			}
			.in_current_span()
			.with_subscriber(run_dispatch),
		));
		if let Some(startup_ready_rx) = startup_ready_rx {
			match startup_ready_rx.await {
				Ok(result) => result.context("runtime startup preamble")?,
				Err(_)
					if self
						.runtime
						.as_ref()
						.is_some_and(|runtime| runtime.lost.is_cancelled()) =>
				{
					return Err(ActorRuntime::WorkerThreadLost.build());
				}
				Err(error) => return Err(error).context("receive runtime startup ready reply"),
			}
		}
		Ok(())
	}

	/// Removes the hibernated connections whose gateway request is gone. `drop_all` removes
	/// every one, for a fork's first start, whose copied connections are its source's.
	async fn settle_hibernated_connections(ctx: ActorContext, drop_all: bool) -> Result<()> {
		let actor_id = ctx.actor_id().to_owned();
		let mut dead_conn_ids = Vec::new();
		for conn in ctx.conns().filter(|conn| conn.is_hibernatable()) {
			if drop_all {
				tracing::debug!(
					actor_id = %actor_id,
					conn_id = conn.id(),
					outcome = "dead_forked_copy",
					"hibernated connection settled"
				);
				dead_conn_ids.push(conn.id().to_owned());
				continue;
			}
			let hibernation = conn.hibernation();
			let Some(hibernation) = hibernation else {
				tracing::debug!(
					actor_id = %actor_id,
					conn_id = conn.id(),
					outcome = "dead_missing_hibernation_metadata",
					"hibernated connection settled"
				);
				dead_conn_ids.push(conn.id().to_owned());
				continue;
			};
			let is_live = ctx
				.hibernated_connection_is_live(&hibernation.gateway_id, &hibernation.request_id)?;
			if is_live {
				tracing::debug!(
					actor_id = %actor_id,
					conn_id = conn.id(),
					outcome = "live",
					"hibernated connection settled"
				);
				continue;
			}
			tracing::debug!(
				actor_id = %actor_id,
				conn_id = conn.id(),
				outcome = "dead_not_live",
				"hibernated connection settled"
			);
			dead_conn_ids.push(conn.id().to_owned());
		}

		for conn_id in dead_conn_ids {
			ctx.request_hibernation_transport_removal(conn_id.clone());
			ctx.remove_conn(&conn_id);
			tracing::debug!(
				actor_id = %actor_id,
				conn_id = %conn_id,
				"dead hibernated connection removed"
			);
		}

		Ok(())
	}

	async fn fire_due_alarms(&mut self) -> Result<()> {
		if !matches!(
			self.lifecycle,
			LifecycleState::Started | LifecycleState::SleepGrace | LifecycleState::DestroyGrace
		) {
			return Ok(());
		}

		let due_run_wake = self.ctx.consume_due_run_wake().await?;
		if let Err(error) = self.ctx.drain_overdue_scheduled_events().await {
			if self.lifecycle != LifecycleState::DestroyGrace
				&& let Some((wake_at, wake_revision)) = due_run_wake
				&& let Err(restore_error) = self
					.ctx
					.restore_run_wake_at_if_unchanged(wake_at, wake_revision)
					.await
			{
				tracing::error!(
					?restore_error,
					wake_at,
					"failed to restore run wake after schedule alarm dispatch failed",
				);
			}
			return Err(error);
		}
		// Destroy is terminal. Consume the logical deadline so it cannot keep a
		// past physical alarm armed, but never ensure the foreign run handler
		// after its destroy cleanup has started.
		if self.lifecycle == LifecycleState::DestroyGrace {
			return Ok(());
		}
		if let Some((wake_at, wake_revision)) = due_run_wake {
			let (reply_tx, reply_rx) = oneshot::channel();
			if let Err(error) = self.ctx.try_send_actor_event(
				ActorEvent::RunWake {
					wake_at,
					wake_revision,
					reply: Reply::from(reply_tx),
				},
				"run_wake",
			) {
				self.ctx
					.restore_run_wake_at_if_unchanged(wake_at, wake_revision)
					.await?;
				return Err(error).context("dispatch due run wake");
			}
			let restart_result = match reply_rx.await {
				Ok(result) => result,
				Err(error) => {
					self.ctx
						.restore_run_wake_at_if_unchanged(wake_at, wake_revision)
						.await?;
					return Err(error).context("receive due run wake reply");
				}
			};
			if let Err(error) = restart_result {
				self.ctx
					.restore_run_wake_at_if_unchanged(wake_at, wake_revision)
					.await?;
				return Err(error).context("ensure run handler active for due wake");
			}
		}
		Ok(())
	}

	fn handle_run_handle_outcome(
		&mut self,
		outcome: std::result::Result<Result<()>, JoinError>,
	) -> Option<LiveExit> {
		self.run_handle = None;
		let (clean_exit, crash_message) = match outcome {
			Ok(Ok(())) => (true, None),
			Ok(Err(error)) => {
				log_actor_error(&error, "actor run handler failed");
				(false, Some(format!("{error:#}")))
			}
			Err(error) => {
				tracing::error!(?error, "actor run handler join failed");
				// Deliberate cancellations are not crashes and must not be
				// reported to the engine as one.
				let message =
					(!error.is_cancelled()).then(|| "actor run handler panicked".to_string());
				(false, message)
			}
		};

		if clean_exit && self.lifecycle == LifecycleState::Started {
			tracing::debug!(
				actor_id = %self.ctx.actor_id(),
				"actor run handler exited cleanly while awaiting engine stop"
			);
			return None;
		}

		if self.lifecycle == LifecycleState::Started && self.runtime_gone {
			// `on_runtime_lost` already ended the generation. Its `Stop` is on the way.
			return None;
		}

		if self.lifecycle == LifecycleState::Started {
			// A failed run handler while `Started` must reach the engine as an
			// errored stop instead of dying silently until the lost timeout.
			// Keep the generation alive so the engine's answering `Stop`
			// command still drives the destroy grace hooks; transitioning to
			// `Terminated` here would drop the lifecycle inbox before that
			// command arrives.
			if let Some(message) = crash_message {
				match self.ctx.stop_with_error(message.clone()) {
					Ok(()) => return None,
					Err(error) => {
						if self.ctx.destroy_requested() {
							tracing::debug!(
								?error,
								actor_id = %self.ctx.actor_id(),
								"run handler failed while a stop was already requested"
							);
							return None;
						}
						tracing::error!(
							?error,
							dropped_message = %message,
							actor_id = %self.ctx.actor_id(),
							"failed to report run handler error to engine"
						);
					}
				}
			}
			self.transition_to(LifecycleState::Terminated);
		}

		self.ctx.reset_sleep_timer();
		self.state_save_deadline = None;
		self.inspector_serialize_state_deadline = None;
		self.close_actor_event_channel();

		None
	}

	async fn wait_for_run_handle(
		run_handle: Option<&mut JoinHandle<Result<()>>>,
	) -> std::result::Result<Result<()>, JoinError> {
		let Some(run_handle) = run_handle else {
			future::pending::<()>().await;
			unreachable!();
		};
		run_handle.await
	}

	fn close_actor_event_channel(&mut self) {
		self.actor_event_tx = None;
		self.ctx.configure_actor_events(None);
	}

	async fn wait_for_runtime_lost(runtime: Option<&RuntimeSignals>) {
		match runtime {
			Some(runtime) => runtime.lost.cancelled().await,
			None => future::pending().await,
		}
	}

	/// Ends this generation's use of its worker thread, before the Engine learns that it stopped
	/// and may start the next one. Calls still queued for the thread are skipped from here on, and
	/// a synchronous call that was running has returned once the thread answers. Promises the actor
	/// left pending are not waited for.
	async fn leave_runtime(&mut self) {
		if let Some(runtime) = self.runtime.take() {
			self.ctx.runtime_calls_closed().cancel();
			runtime.wait_for_turn().await;
		}
	}

	/// The runtime hosting this generation's callbacks is gone. Work routed to it fails with
	/// the retryable `actor.stopping`, waits on it end now, and a generation in its stop grace
	/// finishes at once. A started generation stops without waiting for the Engine, unless it
	/// asked to be destroyed: only the Engine's answer to that request destroys the actor.
	fn on_runtime_lost(&mut self) -> Option<LiveExit> {
		self.runtime_gone = true;
		tracing::warn!(
			actor_id = %self.ctx.actor_id(),
			lifecycle = ?self.lifecycle,
			"actor runtime was lost; failing the actor generation"
		);
		self.ctx.cancel_actor_abort_signal();
		self.ctx.cancel_sleep_timer();
		self.ctx.reset_sleep_timer();
		self.ctx.cancel_shutdown_deadline();
		self.ctx.mark_shutdown_deadline_reached();
		self.sleep_deadline = None;
		self.state_save_deadline = None;
		self.inspector_serialize_state_deadline = None;
		self.close_actor_event_channel();
		match self.lifecycle {
			LifecycleState::SleepGrace | LifecycleState::DestroyGrace => {
				let reason = self.sleep_grace.take()?.reason;
				Some(LiveExit::Shutdown { reason })
			}
			LifecycleState::Started => {
				if !self.ctx.destroy_requested() {
					let error = ActorRuntime::WorkerThreadLost.build();
					self.ctx.stop_after_runtime_lost(format!("{error:#}"));
				}
				None
			}
			LifecycleState::Loading
			| LifecycleState::SleepFinalize
			| LifecycleState::Destroying
			| LifecycleState::Terminated => None,
		}
	}

	fn start_grace(&mut self, reason: ShutdownKind) {
		let grace_period = self.factory.config().effective_sleep_grace_period();
		self.sleep_deadline = None;
		self.ctx.cancel_sleep_timer();
		self.ctx.cancel_actor_abort_signal();
		self.sleep_grace = Some(SleepGraceState {
			deadline: Instant::now() + grace_period,
			reason,
		});
		self.ctx.reset_sleep_timer();
	}

	async fn sleep_grace_tick(deadline: Option<Instant>) {
		let Some(deadline) = deadline else {
			future::pending::<()>().await;
			return;
		};

		sleep_until(deadline).await;
	}

	async fn on_activity_signal(&mut self) -> Option<LiveExit> {
		match self.lifecycle {
			LifecycleState::Started => {
				self.reset_sleep_deadline().await;
				None
			}
			LifecycleState::SleepGrace | LifecycleState::DestroyGrace => self.try_finish_grace(),
			// Pre-startup, post-finalize, and tear-down states intentionally
			// drop activity signals: there is no sleep deadline to reset and no
			// grace window left to advance.
			LifecycleState::Loading
			| LifecycleState::SleepFinalize
			| LifecycleState::Destroying
			| LifecycleState::Terminated => None,
		}
	}

	fn try_finish_grace(&mut self) -> Option<LiveExit> {
		// Keep the grace timer live while serialization or persistence is unresolved.
		if self.pending_persistence.is_some() {
			return None;
		}
		let Some(grace) = self.sleep_grace.as_ref() else {
			return None;
		};
		if self.ctx.can_finalize_shutdown(grace.reason) {
			let reason = grace.reason;
			self.sleep_grace = None;
			return Some(LiveExit::Shutdown { reason });
		}
		None
	}

	async fn on_sleep_grace_deadline(&mut self) -> Option<LiveExit> {
		let Some(grace) = self.sleep_grace.take() else {
			return None;
		};
		if let Some(run_handle) = self.run_handle.as_mut() {
			run_handle.abort();
		}
		self.ctx.cancel_shutdown_deadline();
		// The deadline changes teardown from graceful draining to cancellation.
		// Without this marker, final cleanup would wait on work that already
		// exhausted its grace budget.
		self.ctx.mark_shutdown_deadline_reached();
		self.ctx.record_shutdown_timeout(grace.reason);
		tracing::warn!(
			actor_id = %self.ctx.actor_id(),
			reason = shutdown_reason_label(grace.reason),
			deadline_missed_by_ms = Instant::now()
				.saturating_duration_since(grace.deadline)
				.as_millis() as u64,
			core_dispatched_hook_count = self.ctx.core_dispatched_hook_count(),
			shutdown_task_count = self.ctx.shutdown_task_count(),
			sleep_keep_awake_count = self.ctx.sleep_keep_awake_count(),
			sleep_internal_keep_awake_count = self.ctx.sleep_internal_keep_awake_count(),
			active_http_request_count = self.ctx.active_http_request_count(),
			websocket_callback_count = self.ctx.websocket_callback_count(),
			pending_disconnect_count = self.ctx.pending_disconnect_count(),
			connection_count = self.ctx.conns().len(),
			"actor shutdown reached the grace deadline"
		);
		Some(LiveExit::Shutdown {
			reason: grace.reason,
		})
	}

	async fn join_aborted_run_handle(&mut self) {
		let Some(mut run_handle) = self.run_handle.take() else {
			return;
		};
		match (&mut run_handle).await {
			Ok(Ok(())) => {}
			Ok(Err(error)) => {
				log_actor_error(&error, "actor run handler failed during shutdown");
			}
			Err(error) => {
				if !error.is_cancelled() {
					tracing::error!(?error, "actor run handler join failed during shutdown");
				}
			}
		};
	}

	fn log_lifecycle_command_received(&self, command: &'static str, reason: Option<&'static str>) {
		tracing::debug!(
			actor_id = %self.ctx.actor_id(),
			command,
			reason,
			"actor lifecycle command received"
		);
	}

	fn reply_lifecycle_command(
		&self,
		command: &'static str,
		reason: Option<&'static str>,
		reply: oneshot::Sender<Result<()>>,
		result: Result<()>,
	) {
		let result = result.map_err(|error| self.attach_actor_to_error(error));
		let outcome = result_outcome(&result);
		let delivered = reply.send(result).is_ok();
		tracing::debug!(
			actor_id = %self.ctx.actor_id(),
			command,
			reason,
			outcome,
			delivered,
			"actor lifecycle command replied"
		);
	}

	fn register_shutdown_reply(
		&mut self,
		command: &'static str,
		reason: Option<&'static str>,
		reply: oneshot::Sender<Result<()>>,
	) {
		if self.shutdown_reply.is_some() {
			debug_assert!(false, "engine actor2 sends one Stop per actor instance");
			tracing::warn!(
				actor_id = %self.ctx.actor_id(),
				command,
				reason,
				"duplicate Stop after shutdown reply was registered, dropping new reply"
			);
			return;
		}
		self.shutdown_reply = Some(PendingLifecycleReply {
			command,
			reason,
			reply,
		});
	}

	fn deliver_shutdown_reply(&mut self, reason: ShutdownKind, result: &Result<()>) {
		let Some(pending) = self.shutdown_reply.take() else {
			return;
		};
		let outcome = result_outcome(result);
		let delivered = pending.reply.send(clone_shutdown_result(result)).is_ok();
		tracing::debug!(
			actor_id = %self.ctx.actor_id(),
			command = pending.command,
			reason = pending.reason,
			shutdown_reason = shutdown_reason_label(reason),
			outcome,
			delivered,
			"actor lifecycle command replied"
		);
	}

	async fn run_shutdown(&mut self, reason: ShutdownKind) -> Result<()> {
		self.sleep_grace = None;
		let started_at = Instant::now();
		self.state_save_deadline = None;
		self.inspector_serialize_state_deadline = None;
		self.sleep_deadline = None;
		self.transition_to(match reason {
			ShutdownKind::Sleep => LifecycleState::SleepFinalize,
			ShutdownKind::Destroy => LifecycleState::Destroying,
		});
		// Cancellation cannot roll back an already-dispatched SQLite commit. Retain and
		// join that exact save before final state persistence or closing its resources.
		self.pending_inspector = None;
		self.finish_pending_persistence().await;
		// Workflow flushes still waiting on a state transaction are rejected now
		// that the lifecycle has left the started states.
		self.drain_deferred_workflow_flushes().await;
		self.explicit_transaction_wait = None;
		let result: Result<()> = async {
			self.ctx.close_state_transactions().await;
			if let Err(error) = self.ctx.sql().rollback_manual_transaction().await {
				tracing::error!(
					actor_id = %self.ctx.actor_id(),
					?error,
					"failed to roll back manual sqlite transaction before the final state save"
				);
			}
			let final_save = self.save_final_state().await;
			// No later save can run, so outstanding waiters learn their state was not written.
			self.ctx.fail_unpersisted_save_requests();
			final_save?;
			self.close_actor_event_channel();
			self.join_aborted_run_handle().await;
			Self::finish_shutdown_cleanup_with_ctx(self.ctx.clone(), reason).await
		}
		.await;
		if result.is_ok() && matches!(reason, ShutdownKind::Destroy) {
			self.ctx.mark_destroy_completed();
		}
		self.ctx.record_shutdown_wait(reason, started_at.elapsed());
		result
	}

	async fn finish_failed_startup(&mut self) {
		// Failed startup has no grace period. Revoke action execution before cleanup.
		self.ctx.cancel_actor_abort_signal();
		self.ctx.revoke_action_execution();
		self.ctx.cancel_sleep_timer();
		self.ctx.suspend_alarm_dispatch();
		self.ctx.cancel_local_alarm_timeouts();
		self.ctx.set_local_alarm_callback(None);
		self.ctx.configure_lifecycle_events(None);
		self.close_actor_event_channel();
		if let Some(run_handle) = self.run_handle.as_mut() {
			run_handle.abort();
		}
		self.join_aborted_run_handle().await;
		// Abortable waitUntil/registered work cannot hold teardown.
		self.ctx.mark_shutdown_deadline_reached();
		self.ctx.teardown_sleep_state().await;
		self.wait_for_failed_startup_state_writes().await;
		self.ctx.abandon_pending_alarm_pushes();
		// A statement the failed hooks left running would hold every SQLite command queued
		// behind it, including the discard below and the coordinator's rollback, for as long
		// as it runs. Nothing wants its outcome, so interrupt it first. The interrupt does not
		// close the database, because a close would fail the queued discard and send the held
		// writes to depot.
		self.ctx.sql().interrupt();
		// A fork start that failed before its startup commit drops the hook's held writes, so
		// the next start runs the hook on the source's copy, not on top of them. The discard is
		// never refused for a full queue, and from here on no SQL command commits, also one
		// already queued; the close drops the held writes even if the discard failed.
		if std::mem::take(&mut self.fork_start_held)
			&& let Err(error) = self.ctx.sql().discard_corked_commits().await
		{
			tracing::error!(
				actor_id = %self.ctx.actor_id(),
				?error,
				"could not drop a failed fork start's held writes",
			);
		}
		// A statement the failed hooks left running holds the SQLite coordinator until its
		// reply comes: one inside the state transaction holds the transaction's statement
		// lock, and a detached one outside any transaction holds the coordinator's gate. The
		// interrupt above ends a local statement within one VFS request, but a remote one may
		// never reply. So every failed start stops waiting for the coordinator after the
		// rollback's bound. The close still waits for the native worker to relinquish SQLite,
		// which the next generation relies on; see `SqliteDb::close_and_wait_within`.
		let limit = self.shutdown_serialize_cap() / FAILED_START_ROLLBACK_CAP_DIVISOR;
		let closed = self.ctx.sql().close_and_wait_within(limit).await;
		if let Err(error) = closed {
			tracing::error!(
				actor_id = %self.ctx.actor_id(),
				?error,
				"actor resource cleanup failed after startup failure",
			);
		}
		self.ctx.sql().request_allocator_trim();
		self.transition_to(LifecycleState::Terminated);
	}

	/// Waits up to `shutdown_serialize_cap` for the state writes in flight when a start failed,
	/// so the teardown after it does not race them. A state transaction the start's hooks left
	/// open counts as one, and nothing ends it on its own, so past the cap the open transaction
	/// is rolled back and its writes never commit. The rollback itself waits on a hook that is
	/// mid-statement in the transaction, so it is bounded too, by a fraction of the cap; past it
	/// the transaction is left to roll back when its commit runs. The teardown then continues and
	/// the start fails with its original error instead of hanging with the engine's Stop queued
	/// behind it. Logs once, as a warning only when a transaction was open.
	async fn wait_for_failed_startup_state_writes(&mut self) {
		let cap = self.shutdown_serialize_cap();
		let started_at = Instant::now();
		let rollback_cap = cap / FAILED_START_ROLLBACK_CAP_DIVISOR;
		if self.ctx.migration_stopped().is_some() {
			// The abandoned hook can still hold the save lock through a state transaction.
			self.ctx.sql().interrupt();
			if self.ctx.close_state_transactions_within(rollback_cap).await
				== StateTransactionClose::RollbackTimedOut
			{
				return;
			}
		}
		if timeout(cap, self.ctx.wait_for_pending_state_writes())
			.await
			.is_ok()
		{
			return;
		}

		let closed = self.ctx.close_state_transactions_within(rollback_cap).await;
		let elapsed_ms = duration_ms_f64(started_at.elapsed());
		let cap_ms = duration_ms_f64(cap);
		match closed {
			StateTransactionClose::NoneOpen => tracing::debug!(
				actor_id = %self.ctx.actor_id(),
				elapsed_ms,
				cap_ms,
				"state writes still in flight after a failed start and no state transaction is open; continuing the teardown"
			),
			StateTransactionClose::RolledBack => tracing::warn!(
				actor_id = %self.ctx.actor_id(),
				elapsed_ms,
				cap_ms,
				"a hook left a state transaction open after a failed start; rolled it back and continuing the teardown"
			),
			StateTransactionClose::RollbackTimedOut => tracing::warn!(
				actor_id = %self.ctx.actor_id(),
				elapsed_ms,
				cap_ms,
				rollback_cap_ms = duration_ms_f64(rollback_cap),
				"a hook left a state transaction open after a failed start and is still inside it; continuing the teardown, and the transaction rolls back instead of committing"
			),
		}
	}

	async fn save_final_state(&mut self) -> Result<()> {
		if self.runtime_gone {
			tracing::debug!(
				actor_id = %self.ctx.actor_id(),
				"actor runtime was lost; prior persisted state retained"
			);
			return Ok(());
		}
		// Capture the revision before serializing, so a save requested while the snapshot is
		// in flight is not reported as written by a snapshot that predates it.
		let save_request_revision = self.ctx.save_request_revision();
		let (reply_tx, reply_rx) = oneshot::channel();
		if let Err(error) = self.send_actor_event(
			"shutdown_serialize_state",
			ActorEvent::SerializeState {
				reason: SerializeStateReason::Save,
				reply: Reply::from(reply_tx),
			},
		) {
			tracing::error!(?error, "shutdown serialize-state enqueue failed");
			return Ok(());
		}

		// Without a serialized snapshot nothing is written and the prior persisted state is
		// kept. Saving empty deltas here would report outstanding save requests as complete.
		let cap = self.shutdown_serialize_cap();
		let deltas = match timeout(cap, reply_rx).await {
			Ok(Ok(Ok(deltas))) => deltas,
			Ok(Ok(Err(error))) => {
				tracing::error!(?error, "serializeState callback returned error");
				return Ok(());
			}
			Ok(Err(error)) => {
				tracing::warn!(?error, "serializeState reply dropped");
				return Ok(());
			}
			Err(_) => {
				tracing::warn!(
					actor_id = %self.ctx.actor_id(),
					cap_ms = cap.as_millis() as u64,
					"serializeState timed out; prior persisted state retained"
				);
				return Ok(());
			}
		};
		if deltas.is_empty() && self.unpersisted_serialization {
			tracing::warn!(
				actor_id = %self.ctx.actor_id(),
				"final serialization is empty after an unwritten save; prior persisted state retained"
			);
			return Ok(());
		}

		self.ctx
			.save_state_with_revision(deltas, save_request_revision)
			.await
	}

	async fn finish_shutdown_cleanup_with_ctx(
		ctx: ActorContext,
		reason: ShutdownKind,
	) -> Result<()> {
		let reason_label = shutdown_reason_label(reason);
		let actor_id = ctx.actor_id().to_owned();
		ctx.teardown_sleep_state().await;
		tracing::debug!(
			actor_id = %actor_id,
			reason = reason_label,
			step = "teardown_sleep_state",
			"actor shutdown cleanup step completed"
		);
		ctx.wait_for_pending_state_writes().await;
		tracing::debug!(
			actor_id = %actor_id,
			reason = reason_label,
			step = "wait_for_pending_state_writes",
			"actor shutdown cleanup step completed"
		);
		// Sleep resyncs the engine alarm so it can wake the actor. Destroy cancels it instead,
		// with no resync first. Either push must be ordered ahead of the stop report, which
		// `wait_for_pending_alarm_pushes` below ensures.
		match reason {
			ShutdownKind::Sleep => {
				ctx.sync_alarm_before_sleep_logged().await;
				tracing::debug!(
					actor_id = %actor_id,
					reason = reason_label,
					step = "sync_alarm",
					"actor shutdown cleanup step completed"
				);
			}
			ShutdownKind::Destroy => {
				ctx.cancel_driver_alarm_logged();
				tracing::debug!(
					actor_id = %actor_id,
					reason = reason_label,
					step = "cancel_driver_alarm",
					"actor shutdown cleanup step completed"
				);
			}
		}
		ctx.wait_for_pending_alarm_pushes().await;
		tracing::debug!(
			actor_id = %actor_id,
			reason = reason_label,
			step = "wait_for_pending_alarm_pushes",
			"actor shutdown cleanup step completed"
		);
		ctx.sql()
			.cleanup_for_shutdown(reason == ShutdownKind::Sleep)
			.await
			.with_context(|| format!("cleanup sqlite during {reason_label} shutdown"))?;
		// Closing the database freed its native memory; the pool returns it to the OS,
		// coalescing the trims of a burst of shutdowns.
		ctx.sql().request_allocator_trim();
		tracing::debug!(
			actor_id = %actor_id,
			reason = reason_label,
			step = "cleanup_sqlite",
			"actor shutdown cleanup step completed"
		);
		match reason {
			// Match the reference TS runtime: keep the persisted engine alarm armed
			// across sleep so the next instance still has a wake trigger, but abort
			// the local Tokio timer owned by the shutting-down instance.
			ShutdownKind::Sleep => {
				ctx.cancel_local_alarm_timeouts();
				tracing::debug!(
					actor_id = %actor_id,
					reason = reason_label,
					step = "cancel_local_alarm_timeouts",
					"actor shutdown cleanup step completed"
				);
			}
			ShutdownKind::Destroy => {}
		}
		Ok(())
	}

	fn record_inbox_depths(&self) {
		self.ctx
			.metrics()
			.set_lifecycle_inbox_depth(self.lifecycle_inbox.len());
		self.ctx
			.metrics()
			.set_dispatch_inbox_depth(self.dispatch_inbox.len());
		self.ctx
			.metrics()
			.set_lifecycle_event_inbox_depth(self.lifecycle_events.len());
	}

	fn accepting_dispatch(&self) -> bool {
		matches!(
			self.lifecycle,
			LifecycleState::Started | LifecycleState::SleepGrace | LifecycleState::DestroyGrace
		)
	}

	fn sleep_timer_active(&self) -> bool {
		self.sleep_deadline.is_some()
	}

	fn state_save_timer_active(&self) -> bool {
		self.state_save_deadline.is_some() && self.pending_persistence.is_none()
	}

	fn inspector_serialize_timer_active(&self) -> bool {
		self.inspector_serialize_state_deadline.is_some()
			&& self.pending_persistence.is_none()
			&& self.pending_inspector.is_none()
	}

	fn schedule_state_save(&mut self, immediate: bool) {
		if !matches!(
			self.lifecycle,
			LifecycleState::Started | LifecycleState::SleepGrace
		) || !self.ctx.save_requested()
		{
			self.state_save_deadline = None;
			return;
		}

		let next_deadline = self.ctx.save_deadline(immediate);
		self.state_save_deadline = Some(match self.state_save_deadline {
			Some(existing) => existing.min(next_deadline),
			None => next_deadline,
		});
	}

	async fn sleep_tick(deadline: Option<Instant>) {
		let Some(deadline) = deadline else {
			future::pending::<()>().await;
			return;
		};

		sleep_until(deadline).await;
	}

	async fn state_save_tick(deadline: Option<Instant>) {
		let Some(deadline) = deadline else {
			future::pending::<()>().await;
			return;
		};

		sleep_until(deadline).await;
	}

	/// Resolves once the watched connection is back in autocommit mode, or
	/// once the database that published the state is gone.
	async fn explicit_transaction_finished(wait: Option<&mut watch::Receiver<bool>>) {
		let Some(wait) = wait else {
			future::pending::<()>().await;
			return;
		};

		let _ = wait.wait_for(|open| !*open).await;
	}

	fn on_explicit_transaction_finished(&mut self) {
		self.explicit_transaction_wait = None;
		if self.ctx.save_requested() {
			self.schedule_state_save(self.ctx.save_requested_immediate());
			self.sync_inspector_serialize_deadline();
		}
	}

	async fn inspector_serialize_state_tick(deadline: Option<Instant>) {
		let Some(deadline) = deadline else {
			future::pending::<()>().await;
			return;
		};

		sleep_until(deadline).await;
	}

	fn start_state_save(&mut self) {
		if self.pending_persistence.is_some() {
			return;
		}
		self.state_save_deadline = None;
		self.inspector_serialize_state_deadline = None;
		if !matches!(
			self.lifecycle,
			LifecycleState::Started | LifecycleState::SleepGrace
		) || !self.ctx.save_requested()
		{
			return;
		}
		// This check comes before the transaction checks because a transaction on a dead
		// database may never report that it finished. It comes before serialization because
		// the adapter is clean after an abandoned save, and an empty snapshot would mark that
		// save request as completed.
		if self.ctx.sql().fatal_reported() {
			self.abandon_saves_on_fatal_database(None);
			return;
		}
		// A user state transaction owns the state-save exclusion. Leave the save
		// requested and let `LifecycleEvent::StateTransactionFinished` re-arm it
		// instead of waiting on the guard here.
		if self.ctx.state_transaction_active() {
			return;
		}
		// A transaction left open on the SQLite connection, such as a manual
		// `BEGIN` issued through ordinary statements, would make persistence
		// wait inside the coordinator and stall this loop. Leave the save
		// requested and re-arm it when the connection returns to autocommit.
		if let Some(mut explicit_transaction) = self.ctx.sql().subscribe_explicit_transaction()
			&& *explicit_transaction.borrow_and_update()
		{
			tracing::debug!(
				actor_id = %self.ctx.actor_id(),
				"sqlite transaction is open, deferring actor state save until autocommit"
			);
			self.explicit_transaction_wait = Some(explicit_transaction);
			return;
		}

		let save_request_revision = self.ctx.save_request_revision();
		let state_transaction_epoch = self.ctx.state_transaction_epoch();
		let (reply_tx, reply_rx) = oneshot::channel();
		match self.send_actor_event(
			"save_tick",
			ActorEvent::SerializeState {
				reason: SerializeStateReason::Save,
				reply: Reply::from(reply_tx),
			},
		) {
			Ok(()) => {}
			Err(error) => {
				tracing::warn!(?error, "failed to enqueue save tick");
				self.schedule_state_save(true);
				return;
			}
		}

		let ctx = self.ctx.clone();
		let serialize_cap = self.shutdown_serialize_cap();
		self.pending_persistence = Some(PendingPersistence {
			completion: PersistenceCompletion::StateSave,
			future: boxed_runtime_future(async move {
				// Once the reply arrives, persistence runs to its real outcome even after
				// revocation, because the adapter has already consumed its dirty state.
				let deltas = await_save_serialization(
					ctx.shutdown_deadline_token(),
					reply_rx,
					serialize_cap,
					"actor save tick reply dropped",
				)
				.await?;
				let serialized_bytes = state_delta_payload_bytes(&deltas);
				tracing::debug!(
					actor_id = %ctx.actor_id(),
					reason = SerializeStateReason::Save.label(),
					delta_count = deltas.len(),
					serialized_bytes,
					save_request_revision,
					"actor serializeState completed"
				);
				// Persist exactly the revision and transaction epoch captured at dispatch.
				// The context emits StateUpdated only after this operation succeeds.
				ctx.save_state_with_revision_at_transaction_epoch(
					deltas,
					save_request_revision,
					state_transaction_epoch,
				)
				.await
			}),
		});
	}

	async fn wait_for_persistence(save: Option<&mut PendingPersistence>) -> Result<bool> {
		let Some(save) = save else {
			return future::pending().await;
		};
		(&mut save.future).await
	}

	fn on_state_save_finished(&mut self, outcome: Result<bool>) {
		match outcome {
			Ok(true) => {
				if self.ctx.save_requested() {
					self.schedule_state_save(self.ctx.save_requested_immediate());
					self.sync_inspector_serialize_deadline();
				}
			}
			Ok(false) => {
				self.ctx.request_save(RequestSaveOpts {
					immediate: true,
					max_wait_ms: None,
				});
				self.schedule_state_save(true);
				self.sync_inspector_serialize_deadline();
			}
			Err(error) if self.ctx.sql().fatal_reported() => {
				// The adapter cleared its dirty state for this snapshot, so an empty final
				// snapshot must not report the abandoned save as written.
				self.unpersisted_serialization = true;
				self.abandon_saves_on_fatal_database(Some(&error));
			}
			Err(error) => {
				tracing::error!(?error, "failed to persist actor save tick");
				self.request_resave_after_failed_persistence();
			}
		}
	}

	/// Stops saving state for the rest of this generation and fails every save waiter, now and
	/// later. Call it only once the database reported a fatal storage error. Pass the error of
	/// the save that failed, if there is one, so the warning carries it.
	///
	/// A fatal storage error is terminal for the generation, so a retry can never succeed. It
	/// would only keep save waiters pending, and a sleep hook that awaits one would hold sleep
	/// grace until its deadline. Retrying on the save throttle like other failures, or bounding
	/// the retries with a count, would delay the same failure without giving the write another
	/// chance.
	fn abandon_saves_on_fatal_database(&mut self, error: Option<&anyhow::Error>) {
		self.state_save_deadline = None;
		self.ctx.fail_unpersisted_save_requests();
		if !self.saves_abandoned {
			self.saves_abandoned = true;
			tracing::warn!(
				actor_id = %self.ctx.actor_id(),
				?error,
				"abandoned actor state saves because a fatal storage error was reported, generation is stopping"
			);
		}
	}

	/// Marks the actor dirty again after a persistence-bound serialization was not persisted.
	/// The adapter consumed its dirty bit when it serialized, so without this the next
	/// serialization, including the final one at shutdown, would report nothing to save.
	/// The retry waits for the normal save throttle, so a failure that repeats (state the
	/// adapter cannot encode, or storage that keeps refusing the write) cannot spin.
	fn request_resave_after_failed_persistence(&mut self) {
		self.ctx.throttle_failed_save_request();
		self.ctx.request_save(RequestSaveOpts {
			immediate: false,
			max_wait_ms: None,
		});
		self.schedule_state_save(false);
		self.sync_inspector_serialize_deadline();
	}

	/// The longest a persistence-bound serialization reply may pend once shutdown has begun.
	/// It is the larger of the sanity cap and the configured grace period, so large state
	/// writes are not truncated inside the user's own grace budget.
	fn shutdown_serialize_cap(&self) -> Duration {
		SERIALIZE_STATE_SHUTDOWN_SANITY_CAP
			.max(self.factory.config().effective_sleep_grace_period())
	}

	async fn finish_pending_persistence(&mut self) {
		if let Some(save) = self.pending_persistence.take() {
			let outcome = save.future.await;
			if outcome.is_err() {
				// The adapter may have cleared its dirty state for a snapshot that was never
				// written, so an empty final snapshot no longer proves there is nothing to save.
				self.unpersisted_serialization = true;
			}
			self.on_persistence_finished(save.completion, outcome);
		}
	}

	fn start_inspector_serialize_state(&mut self) {
		if self.pending_inspector.is_some() {
			return;
		}
		self.inspector_serialize_state_deadline = None;
		if !matches!(
			self.lifecycle,
			LifecycleState::Started | LifecycleState::SleepGrace
		) || self.inspector_attach_count.load(Ordering::SeqCst) == 0
			|| !self.ctx.save_requested()
		{
			return;
		}

		let (reply_tx, reply_rx) = oneshot::channel();
		match self.send_actor_event(
			"inspector_serialize_state",
			ActorEvent::SerializeState {
				reason: SerializeStateReason::Inspector,
				reply: Reply::from(reply_tx),
			},
		) {
			Ok(()) => {}
			Err(error) => {
				tracing::warn!(?error, "failed to enqueue inspector serialize tick");
				self.sync_inspector_serialize_deadline();
				return;
			}
		}

		let deadline = self.ctx.shutdown_deadline_token();
		self.pending_inspector = Some(boxed_runtime_future(async move {
			tokio::select! {
				biased;
				_ = deadline.cancelled() => Err(ActorLifecycleError::NotReady.build()),
				reply = reply_rx => reply.context("actor inspector serialize tick reply dropped")?,
			}
		}));
	}

	async fn wait_for_inspector(
		save: Option<&mut RuntimeBoxFuture<Result<Vec<StateDelta>>>>,
	) -> Result<Vec<StateDelta>> {
		let Some(save) = save else {
			return future::pending().await;
		};
		save.await
	}

	fn on_inspector_finished(&mut self, outcome: Result<Vec<StateDelta>>) {
		match outcome {
			Ok(deltas) => {
				tracing::debug!(
					actor_id = %self.ctx.actor_id(),
					reason = SerializeStateReason::Inspector.label(),
					delta_count = deltas.len(),
					serialized_bytes = state_delta_payload_bytes(&deltas),
					"actor serializeState completed"
				);
				self.broadcast_inspector_overlay(&deltas);
			}
			Err(error) => {
				tracing::error!(?error, "actor inspector serialize tick failed");
				self.sync_inspector_serialize_deadline();
			}
		}
	}

	async fn on_sleep_tick(&mut self) {
		self.sleep_deadline = None;
		if self.lifecycle != LifecycleState::Started {
			return;
		}

		let can_sleep = self.ctx.can_sleep().await;
		if can_sleep == crate::actor::sleep::CanSleep::Yes {
			tracing::debug!(
				actor_id = %self.ctx.actor_id(),
				sleep_timeout_ms = self.factory.config().sleep_timeout.as_millis() as u64,
				"sleep idle deadline elapsed"
			);
			if let Err(err) = self.ctx.sleep() {
				tracing::debug!(
					actor_id = %self.ctx.actor_id(),
					?err,
					"sleep idle deadline request suppressed"
				);
			}
		} else {
			tracing::warn!(
				actor_id = %self.ctx.actor_id(),
				reason = ?can_sleep,
				"sleep idle deadline elapsed but actor stayed awake"
			);
			self.reset_sleep_deadline().await;
		}
	}

	async fn reset_sleep_deadline(&mut self) {
		if self.lifecycle != LifecycleState::Started {
			self.sleep_deadline = None;
			tracing::debug!(
				actor_id = %self.ctx.actor_id(),
				lifecycle = ?self.lifecycle,
				"sleep activity reset skipped outside started state"
			);
			return;
		}

		let can_sleep = self.ctx.can_sleep().await;
		if can_sleep == crate::actor::sleep::CanSleep::Yes {
			let deadline = Instant::now() + self.factory.config().sleep_timeout;
			self.sleep_deadline = Some(deadline);
			tracing::debug!(
				actor_id = %self.ctx.actor_id(),
				sleep_timeout_ms = self.factory.config().sleep_timeout.as_millis() as u64,
				"sleep activity reset"
			);
		} else {
			self.sleep_deadline = None;
			tracing::debug!(
				actor_id = %self.ctx.actor_id(),
				reason = ?can_sleep,
				"sleep activity reset skipped"
			);
		}
	}

	fn sync_inspector_serialize_deadline(&mut self) {
		if !matches!(
			self.lifecycle,
			LifecycleState::Started | LifecycleState::SleepGrace
		) || self.inspector_attach_count.load(Ordering::SeqCst) == 0
			|| !self.ctx.save_requested()
		{
			self.inspector_serialize_state_deadline = None;
			return;
		}

		self.inspector_serialize_state_deadline
			.get_or_insert_with(|| Instant::now() + INSPECTOR_SERIALIZE_STATE_INTERVAL);
	}

	fn broadcast_inspector_overlay(&self, deltas: &[StateDelta]) {
		if self.inspector_attach_count.load(Ordering::SeqCst) == 0 || deltas.is_empty() {
			return;
		}

		let mut payload = Vec::new();
		if let Err(error) = ciborium::into_writer(deltas, &mut payload) {
			tracing::error!(?error, "failed to encode inspector overlay deltas");
			return;
		}

		let payload = Arc::new(payload);
		let payload_bytes = payload.len();
		match self.inspector_overlay_tx.send(payload) {
			Ok(receiver_count) => {
				tracing::debug!(
					actor_id = %self.ctx.actor_id(),
					delta_count = deltas.len(),
					payload_bytes,
					receiver_count,
					"inspector overlay broadcast"
				);
			}
			Err(error) => {
				tracing::debug!(
					actor_id = %self.ctx.actor_id(),
					delta_count = deltas.len(),
					payload_bytes,
					error = ?error,
					"inspector overlay broadcast dropped"
				);
			}
		}
	}

	fn should_terminate(&self) -> bool {
		matches!(self.lifecycle, LifecycleState::Terminated)
	}

	fn log_closed_channel(&self, channel: &'static str, message: &'static str) {
		tracing::warn!(
			actor_id = %self.ctx.actor_id(),
			channel,
			reason = "all senders dropped",
			"{message}"
		);
	}

	fn transition_to(&mut self, lifecycle: LifecycleState) {
		let old = self.lifecycle;
		tracing::info!(
			actor_id = %self.ctx.actor_id(),
			old = ?old,
			new = ?lifecycle,
			"actor lifecycle transition"
		);
		self.lifecycle = lifecycle;
		if matches!(lifecycle, LifecycleState::Started) {
			// A restarted actor is a new generation. Clear shutdown state that was
			// only meant to stop the previous generation.
			self.ctx.reset_abort_signal_for_start();
			self.ctx.clear_sleep_requested();
		}
		self.ctx.set_started(matches!(
			lifecycle,
			LifecycleState::Started | LifecycleState::SleepGrace
		));
	}
}

/// The error the caller of an action the runtime already took sees for `error`.
///
/// Clients send an action again after `actor.stopping`, which promises that it never ran. A
/// runtime that gives up on a started action, or an action whose late state write teardown
/// refused, fails with the same error after the action may have had effects, so it becomes
/// `actor.shutdown_timeout`, which clients do not retry.
fn started_action_error(error: anyhow::Error) -> anyhow::Error {
	let structured = RivetError::extract(&error);
	if structured.group() == "actor" && structured.code() == "stopping" {
		return ActorLifecycleError::ShutdownTimeout.build();
	}
	error
}

fn shutdown_reason_label(reason: ShutdownKind) -> &'static str {
	match reason {
		ShutdownKind::Sleep => "sleep",
		ShutdownKind::Destroy => "destroy",
	}
}

fn clone_shutdown_result(result: &Result<()>) -> Result<()> {
	match result {
		Ok(()) => Ok(()),
		Err(error) => {
			let error = rivet_error::RivetError::extract(error);
			Err(anyhow::Error::new(error))
		}
	}
}

fn log_actor_error(error: &anyhow::Error, log_message: &'static str) {
	let structured = rivet_error::RivetError::extract(error);
	tracing::error!(
		?error,
		group = structured.group(),
		code = structured.code(),
		message = %structured.message(),
		metadata = ?structured.metadata(),
		"{log_message}"
	);
}

fn result_outcome<T>(result: &Result<T>) -> &'static str {
	match result {
		Ok(_) => "ok",
		Err(_) => "error",
	}
}

/// Fails outstanding save requests when the actor task ends by any path.
struct FailUnpersistedSavesOnDrop(ActorContext);

impl Drop for FailUnpersistedSavesOnDrop {
	fn drop(&mut self) {
		self.0.fail_unpersisted_save_requests();
	}
}

/// Waits for a persistence-bound serialization reply. The adapter consumes its dirty state
/// when it serializes, so a reply is never dropped at the shutdown deadline while it may still
/// carry that state: after the deadline it is awaited for `cap`, the bound the final save also
/// allows, and a reply that is already ready always wins over the deadline.
async fn await_save_serialization(
	shutdown_deadline: CancellationToken,
	mut reply_rx: oneshot::Receiver<Result<Vec<StateDelta>>>,
	cap: Duration,
	dropped_context: &'static str,
) -> Result<Vec<StateDelta>> {
	let reply = tokio::select! {
		biased;
		reply = &mut reply_rx => reply,
		_ = shutdown_deadline.cancelled() => match timeout(cap, &mut reply_rx).await {
			Ok(reply) => reply,
			Err(_) => return Err(ActorLifecycleError::ShutdownTimeout.build()),
		},
	};
	reply.context(dropped_context)?
}

fn state_delta_payload_bytes(deltas: &[StateDelta]) -> usize {
	deltas.iter().map(StateDelta::payload_len).sum()
}

fn duration_ms_f64(duration: Duration) -> f64 {
	duration.as_secs_f64() * 1000.0
}

/// Writes a fresh actor's inspector token KV mirror in the background once its bootstrap is
/// durable. The mirror only serves the token to the dashboard, so a failed write is logged
/// and the next start's inspector init repairs it from SQLite.
fn spawn_inspector_mirror(ctx: &ActorContext, token: String) {
	let task_ctx = ctx.clone();
	ctx.wait_until(async move {
		let started_at = Instant::now();
		let result =
			crate::inspector::auth::persist_inspector_token_mirror(&task_ctx, &token).await;
		let outcome = match &result {
			Ok(()) => "success",
			Err(_) => "error",
		};
		task_ctx.metrics().observe_startup_phase(
			StartupPhase::InspectorToken,
			Some(true),
			outcome,
			started_at.elapsed(),
		);
		if let Err(error) = result {
			tracing::warn!(
				actor_id = %task_ctx.actor_id(),
				?error,
				"inspector token mirror write failed, the next start repairs it"
			);
		}
	});
}

/// Checks a stored inspector token's KV mirror in the background and rewrites it when it is
/// missing or stale. The mirror only serves the token to the dashboard.
fn spawn_inspector_mirror_check(ctx: &ActorContext, token: String) {
	let task_ctx = ctx.clone();
	ctx.wait_until(async move {
		if let Err(error) =
			crate::inspector::auth::ensure_inspector_token_mirror(&task_ctx, &token).await
		{
			tracing::warn!(
				actor_id = %task_ctx.actor_id(),
				?error,
				"inspector token mirror check failed, the next start checks it again"
			);
		}
	});
}
