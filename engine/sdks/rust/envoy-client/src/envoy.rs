use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::OnceLock;
use std::sync::atomic::Ordering;

use anyhow::Context;
#[cfg(not(target_arch = "wasm32"))]
use parking_lot::Mutex;

use crate::async_counter::AsyncCounter;
use rivet_envoy_protocol as protocol;
use tokio::sync::mpsc;
use tokio::sync::oneshot;
use tracing::Instrument;

use crate::actor::ToActor;
use crate::commands::handle_commands;
use crate::config::EnvoyConfig;
use crate::connection::{start_connection, ws_send};
use crate::context::{SharedContext, WsTxMessage};
use crate::deadlines::sleep_until_deadline;
use crate::events::{handle_ack_events, handle_send_events, resend_unacknowledged_events};
use crate::handle::EnvoyHandle;
use crate::kv::{
	KvRequestEntry, handle_kv_request, handle_kv_response, process_unsent_kv_requests,
};
use crate::metrics;
use crate::sqlite::{
	RemoteSqliteRequest, RemoteSqliteRequestEntry, RemoteSqliteResponseEnvelope, SqliteRequest,
	SqliteRequestEntry, SqliteResponse, fail_remote_sqlite_requests_with_shutdown,
	fail_sqlite_requests_with_shutdown, handle_remote_sqlite_exec_response,
	handle_remote_sqlite_execute_batch_response, handle_remote_sqlite_execute_response,
	handle_remote_sqlite_request, handle_sqlite_commit_finalize_response,
	handle_sqlite_commit_response, handle_sqlite_commit_stage_begin_response,
	handle_sqlite_commit_stage_segment_response, handle_sqlite_connection_closed,
	handle_sqlite_get_pages_response, handle_sqlite_request, process_unsent_remote_sqlite_requests,
	process_unsent_sqlite_requests,
};
use crate::time::Instant;
use crate::tunnel::{
	CompletedHttpRequests, HttpRequestCancellationKey, handle_tunnel_message, make_ws_key,
	resend_buffered_tunnel_messages, send_hibernatable_ws_message_ack,
};
use crate::utils::{BufferMap, EnvoyShutdownError, spawn_detached};

/// Process-wide envoy slot. Holds the handle inside a mutex so a stopped
/// handle (e.g. from a shutdown-during-build race in serverless mode) can be
/// replaced on the next `start_envoy_sync` call. Registration rejections stay
/// cached until process restart.
#[cfg(not(target_arch = "wasm32"))]
static GLOBAL_ENVOY: OnceLock<Mutex<Option<EnvoyHandle>>> = OnceLock::new();

pub struct EnvoyContext {
	pub shared: Arc<SharedContext>,
	pub shutdown: crate::shutdown_machine::State,
	pub actors: HashMap<String, HashMap<u32, ActorEntry>>,
	/// Accepted generations whose local task completion has not reached this loop,
	/// including generations retired from routing after connection loss.
	pub unfinished_actors: BTreeSet<(String, u32)>,
	pub pending_events: HashMap<(String, u32), PendingActorEvents>,
	pub pending_events_ack_waiters: Vec<oneshot::Sender<()>>,
	pub buffered_actor_messages: HashMap<String, Vec<BufferedActorMessage>>,
	pub kv_requests: HashMap<u32, KvRequestEntry>,
	pub next_kv_request_id: u32,
	pub sqlite_requests: HashMap<u32, SqliteRequestEntry>,
	pub next_sqlite_request_id: u32,
	pub remote_sqlite_requests: HashMap<u32, RemoteSqliteRequestEntry>,
	pub next_remote_sqlite_request_id: u32,
	pub request_to_actor: BufferMap<WebSocketRoute>,
	pub http_request_routes: BufferMap<HttpRequestRoute>,
	pub http_message_indices: BufferMap<protocol::MessageIndex>,
	/// Recently cancelled exact-generation requests. This prevents a delayed
	/// `RequestStart` from reaching the actor after its cancellation arrived.
	pub http_request_cancellations: HashMap<HttpRequestCancellationKey, crate::time::Instant>,
	/// Recently finished requests. Gateway can still send body frames, its own body cancel,
	/// or response credit for them, and those frames must not abort the finished response.
	pub completed_http_requests: CompletedHttpRequests,
	pub buffered_messages: Vec<protocol::ToRivetTunnelMessage>,
	/// Highest stopped generation per actor, so a late duplicate start is dropped.
	pub stopped_generation_floors: crate::commands::StoppedGenerationFloors,
	/// Highest command index processed per `(actor_id, generation)`, used to
	/// drop repeated commands for a hosted generation. `remove_actor` forgets the
	/// generation's entry and `handle_commands` forgets entries of generations it
	/// does not host, so the map is bounded by the hosted generations.
	pub processed_command_idx: HashMap<(String, u32), i64>,
	/// Deadlines of in-flight requests and retired event sets. The loop sleeps until the
	/// earliest one.
	pub deadlines: crate::deadlines::Deadlines,
}

pub struct HttpRequestRoute {
	pub actor_id: String,
	pub actor_generation: Option<u32>,
	pub session: u64,
	pub gateway_id: protocol::GatewayId,
	pub request_id: protocol::RequestId,
}

#[derive(Clone)]
pub struct WebSocketRoute {
	pub actor_id: String,
	pub actor_generation: Option<u32>,
}

pub struct ActorEntry {
	pub(crate) startup_stop: Option<tokio::sync::watch::Sender<Option<protocol::StopActorReason>>>,
	drain_admission: DrainAdmission,
	pub handle: mpsc::UnboundedSender<ToActor>,
	pub active_http_request_count: Arc<AsyncCounter>,
	pub name: String,
	pub last_command_idx: i64,
	pub received_stop: bool,
	/// HTTP requests admitted to this generation and still in its inbox.
	pub queued_requests: Arc<crate::actor::QueuedRequests>,
}

/// Eligibility for fresh requests during node shutdown. A local sleep, destroy or
/// runtime loss can precede the engine's stop command (`received_stop`).
#[derive(PartialEq, Eq)]
enum DrainAdmission {
	/// The generation has an inbox but has not reported running.
	Starting,
	/// The generation reported running and has not requested retirement.
	Serving,
	/// Local retirement or an unpaced shutdown closed admission permanently.
	Closed,
}

impl ActorEntry {
	pub(crate) fn mark_running(&mut self) {
		// Startup may finish after a local retirement request. Never reopen that generation.
		if self.drain_admission == DrainAdmission::Starting {
			self.drain_admission = DrainAdmission::Serving;
		}
	}

	pub(crate) fn signal_startup_stop(&self, reason: protocol::StopActorReason) {
		if let Some(stop) = &self.startup_stop {
			stop.send_if_modified(|previous| {
				if previous.is_some() {
					return false;
				}
				*previous = Some(reason);
				true
			});
		}
	}
}

#[derive(Default)]
pub struct PendingActorEvents {
	pub events: Vec<protocol::EventWrapper>,
	pub ack_waiters: Vec<crate::events::EventAckWaiter>,
	pub retired_at: Option<crate::time::Instant>,
}

pub enum BufferedActorMessage {
	WsMsg {
		message_id: protocol::MessageId,
		msg: protocol::ToEnvoyWebSocketMessage,
	},
	WsClose {
		message_id: protocol::MessageId,
		close: protocol::ToEnvoyWebSocketClose,
	},
}

pub enum ToEnvoyMessage {
	ConnMessage {
		message: protocol::ToEnvoy,
		session: u64,
	},
	ConnClose {
		evict: bool,
		session: u64,
		/// The established native session's original contact deadline, if known.
		contact_deadline: Option<Instant>,
	},
	/// **When**
	///
	/// The native transport has closed a session whose Engine contact deadline elapsed.
	///
	/// **State**
	///
	/// Retires that session and any hosted generations. Clears the disconnected lost timer
	/// because the negotiated loss budget has already elapsed.
	///
	/// **Effects**
	///
	/// Classifies in-flight storage requests, stops actors, and either ends this envoy as
	/// lost or tells an idle or draining envoy's transport it can reconnect under the same key.
	ContactExpired {
		session: u64,
		resume: oneshot::Sender<()>,
	},
	/// **When**
	///
	/// A transport receives `pool.not_found` while registering its current session.
	///
	/// **State**
	///
	/// Retains a terminal diagnostic, disables reconnection, and retires hosted generations.
	///
	/// **Effects**
	///
	/// Fails pending storage requests, tells actors they are lost, and closes the transport.
	/// The host reports the error and must restart before registering again.
	RegistrationRejected {
		session: u64,
		ray_id: Option<String>,
	},
	SendEvents {
		events: Vec<crate::events::OutgoingEvent>,
	},
	/// **When**
	///
	/// The actor task wrapper observes local teardown complete, after the actor's
	/// final report has been enqueued and its request tasks have been joined.
	///
	/// **State**
	///
	/// Removes only this generation's unfinished marker. Wire reports, synthetic
	/// stopped reports, routing retirement, and inbox closure cannot remove it.
	///
	/// **Effects**
	///
	/// Shutdown reconciliation may advance to waiting for event acknowledgements.
	ActorFinished {
		actor_id: String,
		generation: u32,
	},
	KvRequest {
		actor_id: String,
		data: protocol::KvRequestData,
		response_tx: oneshot::Sender<anyhow::Result<protocol::KvResponseData>>,
	},
	SqliteRequest {
		trace: Option<crate::sqlite::SqliteTrace>,
		request: SqliteRequest,
		response_tx: oneshot::Sender<anyhow::Result<SqliteResponse>>,
	},
	RemoteSqliteRequest {
		request: RemoteSqliteRequest,
		expected_session: Option<u64>,
		response_tx: oneshot::Sender<anyhow::Result<RemoteSqliteResponseEnvelope>>,
	},
	SendOrBufferTunnelMsg {
		msg: protocol::ToRivetTunnelMessage,
	},
	/// **When**
	///
	/// The host requests sleep or destruction of an actor.
	///
	/// **State**
	///
	/// The selected generation cannot serve new requests during a drain.
	///
	/// **Effects**
	///
	/// Forwards the intent to the actor. The engine still owns the stop command.
	ActorIntent {
		actor_id: String,
		generation: Option<u32>,
		intent: protocol::ActorIntent,
		error: Option<String>,
	},
	/// **When**
	///
	/// The host lost the runtime of a running generation, so nothing in it can run a stop hook.
	///
	/// **State**
	///
	/// Closes the generation to new requests during drain. Its stopped report removes routing.
	///
	/// **Effects**
	///
	/// The actor stops without an engine command and reports stopped with `error`. A stop already
	/// in progress wins.
	ActorLost {
		actor_id: String,
		generation: Option<u32>,
		error: String,
	},
	SetAlarm {
		actor_id: String,
		generation: Option<u32>,
		alarm_ts: Option<i64>,
		ack_tx: Option<oneshot::Sender<()>>,
		delivery_tx: Option<oneshot::Sender<anyhow::Result<()>>>,
	},
	AckAlarm {
		actor_id: String,
		generation: Option<u32>,
		through_ts: i64,
	},
	AlarmProgress {
		actor_id: String,
		generation: Option<u32>,
	},
	HwsAck {
		gateway_id: protocol::GatewayId,
		request_id: protocol::RequestId,
		envoy_message_index: u16,
	},
	RebindWebSocket {
		actor_id: String,
		generation: u32,
		gateway_id: protocol::GatewayId,
		request_id: protocol::RequestId,
		response_tx: oneshot::Sender<bool>,
	},
	HttpRequestComplete {
		gateway_id: protocol::GatewayId,
		request_id: protocol::RequestId,
	},
	/// **When**
	///
	/// An actor dropped its side of a WebSocket that does not hibernate.
	///
	/// **State**
	///
	/// Removes the socket's route and liveness entry.
	///
	/// **Effects**
	///
	/// None. The engine already closed the gateway's side, or does so on the stopped report.
	WebSocketEnded {
		gateway_id: protocol::GatewayId,
		request_id: protocol::RequestId,
	},
	/// **When**
	///
	/// An actor closed a WebSocket and its close was sent to the gateway. The gateway sends no
	/// close back for it.
	///
	/// **State**
	///
	/// Removes the socket's route if it still belongs to the generation that closed it.
	///
	/// **Effects**
	///
	/// Tells that generation the socket closed, so it drops the socket and runs its close
	/// handlers. A stopped generation gets nothing.
	WebSocketClosedByActor {
		actor_id: String,
		actor_generation: u32,
		gateway_id: protocol::GatewayId,
		request_id: protocol::RequestId,
		close: protocol::ToEnvoyWebSocketClose,
	},
	GetActor {
		actor_id: String,
		generation: Option<u32>,
		response_tx: oneshot::Sender<Option<ActorInfo>>,
	},
	WaitForEventsAcked(oneshot::Sender<()>),
	MarkStopping(oneshot::Sender<bool>),
	/// **When**
	///
	/// A host requests graceful shutdown.
	///
	/// **State**
	///
	/// Closes actor starts and latches the protocol stop deadline once. Callers observe the
	/// shared termination outcome after transport cleanup.
	///
	/// **Effects**
	///
	/// Announces stopping so the engine can pace stops, then sweeps any stragglers. The loop
	/// keeps processing storage, stop reports and ACKs until completion or the deadline.
	Shutdown,
	Stop,
}

/// Information about an actor, returned by `EnvoyHandle::get_actor`.
#[derive(Clone)]
pub struct ActorInfo {
	pub name: String,
	pub generation: u32,
	pub active_http_request_count: Arc<AsyncCounter>,
}

impl EnvoyContext {
	pub(crate) fn rebind_websocket(
		&mut self,
		actor_id: &str,
		generation: u32,
		gateway_id: &protocol::GatewayId,
		request_id: &protocol::RequestId,
	) -> bool {
		if let Some(route) = self.request_to_actor.get_mut(&[gateway_id, request_id]) {
			if route.actor_id != actor_id {
				return false;
			}
			if route.actor_generation.is_some() {
				route.actor_generation = Some(generation);
			}
		} else {
			// A hibernating actor may be restored on a different Envoy process. Its
			// authoritative start command carries the hibernating request ids, while
			// the original process owns the old ephemeral route map.
			self.request_to_actor.insert(
				&[gateway_id, request_id],
				WebSocketRoute {
					actor_id: actor_id.to_owned(),
					actor_generation: Some(generation),
				},
			);
		}

		self.shared
			.live_tunnel_requests
			.lock()
			.expect("shared live tunnel request registry poisoned")
			.insert(make_ws_key(gateway_id, request_id), actor_id.to_owned());
		true
	}

	pub fn insert_actor(
		&mut self,
		actor_id: String,
		generation: u32,
		handle: mpsc::UnboundedSender<ToActor>,
		active_http_request_count: Arc<AsyncCounter>,
		name: String,
		last_command_idx: i64,
	) {
		self.unfinished_actors
			.insert((actor_id.clone(), generation));
		let buffered_actor_id = actor_id.clone();
		let buffered_handle = handle.clone();
		self.actors
			.entry(actor_id.clone())
			.or_insert_with(HashMap::new)
			.insert(
				generation,
				ActorEntry {
					startup_stop: None,
					drain_admission: DrainAdmission::Starting,
					handle: handle.clone(),
					active_http_request_count: active_http_request_count.clone(),
					name,
					last_command_idx,
					received_stop: false,
					queued_requests: Default::default(),
				},
			);
		let mut shared = self
			.shared
			.actors
			.lock()
			.expect("shared actor registry poisoned");
		let replaced = shared.entry(actor_id).or_insert_with(HashMap::new).insert(
			generation,
			crate::context::SharedActorEntry {
				handle,
				active_http_request_count,
			},
		);
		if replaced.is_none() {
			self.shared.hosted_actors.fetch_add(1, Ordering::AcqRel);
		}
		drop(shared);

		self.shared.actors_notify.notify_waiters();

		if let Some(messages) = self.buffered_actor_messages.remove(&buffered_actor_id) {
			for message in messages {
				match message {
					BufferedActorMessage::WsMsg { message_id, msg } => {
						let _ = buffered_handle.send(ToActor::WsMsg { message_id, msg });
					}
					BufferedActorMessage::WsClose { message_id, close } => {
						let _ = buffered_handle.send(ToActor::WsClose { message_id, close });
					}
				}
			}
		}
	}

	pub fn remove_actor(&mut self, actor_id: &str, generation: u32) {
		// The floor, not the command index, keeps a stopped generation from starting again.
		self.processed_command_idx
			.remove(&(actor_id.to_owned(), generation));
		self.stopped_generation_floors.record(
			actor_id,
			generation,
			crate::time::Instant::now(),
			self.shared.config.stopped_generation_floor_ttl,
			self.shared.config.stopped_generation_floor_capacity,
		);
		crate::events::retire(self, actor_id, generation);
		if let Some(generations) = self.actors.get_mut(actor_id) {
			generations.remove(&generation);
			if generations.is_empty() {
				self.actors.remove(actor_id);
			}
		}

		let mut shared = self
			.shared
			.actors
			.lock()
			.expect("shared actor registry poisoned");
		if let Some(generations) = shared.get_mut(actor_id) {
			if generations.remove(&generation).is_some() {
				self.shared.hosted_actors.fetch_sub(1, Ordering::AcqRel);
			}
			if generations.is_empty() {
				shared.remove(actor_id);
			}
		}
		drop(shared);
		self.shared.actors_notify.notify_waiters();
	}

	pub(crate) fn http_request_route(
		&self,
		message_id: &protocol::MessageId,
	) -> Option<&HttpRequestRoute> {
		self.http_request_routes
			.get(&[&message_id.gateway_id, &message_id.request_id])
	}

	fn highest_live_generation(gens: &HashMap<u32, ActorEntry>) -> Option<u32> {
		gens.iter()
			.filter(|(_, entry)| !entry.handle.is_closed())
			.map(|(&generation, _)| generation)
			.max()
	}

	pub fn get_actor(&self, actor_id: &str, generation: Option<u32>) -> Option<&ActorEntry> {
		let gens = self.actors.get(actor_id)?;
		let generation = generation.or_else(|| Self::highest_live_generation(gens))?;
		gens.get(&generation)
			.filter(|entry| !entry.handle.is_closed())
	}

	/// Latch the local decision before forwarding it to the actor's asynchronous inbox.
	fn retiring_actor(&mut self, actor_id: &str, generation: Option<u32>) -> Option<&ActorEntry> {
		let gens = self.actors.get_mut(actor_id)?;
		let generation = generation.or_else(|| Self::highest_live_generation(gens))?;
		let actor = gens
			.get_mut(&generation)
			.filter(|entry| !entry.handle.is_closed())?;
		actor.drain_admission = DrainAdmission::Closed;
		Some(actor)
	}

	/// Selects an actor for a new request. Exact-generation continuations use
	/// `get_actor` directly so an already admitted stream can finish during stop.
	pub fn get_actor_for_admission(
		&self,
		actor_id: &str,
		generation: Option<u32>,
	) -> Option<&ActorEntry> {
		let actor = self.get_actor(actor_id, generation)?;
		if generation.is_some() && actor.received_stop {
			return None;
		}
		// Only the specific generation the gateway routed to can serve during a drain.
		if self.shutdown.is_draining()
			&& (generation.is_none()
				|| actor.drain_admission != DrainAdmission::Serving
				|| !self.shutdown.before_sweep(Instant::now()))
		{
			return None;
		}
		Some(actor)
	}

	pub fn get_actor_entry_mut(
		&mut self,
		actor_id: &str,
		generation: u32,
	) -> Option<&mut ActorEntry> {
		self.actors
			.get_mut(actor_id)
			.and_then(|gens| gens.get_mut(&generation))
	}
}

/// Starts an envoy and waits until the engine has sent its init message.
///
/// Returns an error if the envoy loop exits before init, for example when the
/// engine evicts the connection. The wait is unbounded while the engine stays
/// unreachable, so callers that must stay responsive should use
/// [`start_envoy_sync`] and bound [`EnvoyHandle::started`] themselves.
pub async fn start_envoy(config: EnvoyConfig) -> anyhow::Result<EnvoyHandle> {
	let handle = start_envoy_sync(config);
	handle
		.started()
		.await
		.context("envoy failed to start before returning handle")?;
	Ok(handle)
}

pub fn start_envoy_sync(config: EnvoyConfig) -> EnvoyHandle {
	#[cfg(target_arch = "wasm32")]
	{
		start_envoy_sync_inner(config)
	}

	#[cfg(not(target_arch = "wasm32"))]
	{
		if config.not_global {
			return start_envoy_sync_inner(config);
		}

		let slot = GLOBAL_ENVOY.get_or_init(|| Mutex::new(None));
		let mut guard = slot.lock();
		if let Some(handle) = guard.as_ref() {
			// A rejected registration requires a host restart.
			if !handle.is_stopped() || handle.terminal_error().is_some() {
				return handle.clone();
			}
		}
		let handle = start_envoy_sync_inner(config);
		*guard = Some(handle.clone());
		handle
	}
}

fn start_envoy_sync_inner(config: EnvoyConfig) -> EnvoyHandle {
	metrics::ACTOR_QUEUED_REQUESTS_CAPACITY.set(config.max_queued_requests_per_actor as i64);
	let (envoy_tx, envoy_rx) = mpsc::unbounded_channel::<ToEnvoyMessage>();
	let (start_tx, start_rx) = tokio::sync::watch::channel(None);
	let (stopped_tx, _stopped_rx) =
		tokio::sync::watch::channel(crate::context::StopStatus::Running);
	let (connection_session_tx, _connection_session_rx) = tokio::sync::watch::channel(0);

	let envoy_key = uuid::Uuid::new_v4().to_string();
	let shared = Arc::new(SharedContext {
		config,
		envoy_key,
		envoy_tx: envoy_tx.clone(),
		actors: Arc::new(std::sync::Mutex::new(HashMap::new())),
		actors_notify: Arc::new(tokio::sync::Notify::new()),
		live_tunnel_requests: Arc::new(std::sync::Mutex::new(HashMap::new())),
		pending_hibernation_restores: Arc::new(std::sync::Mutex::new(HashMap::new())),
		ws_tx: Arc::new(tokio::sync::Mutex::new(None)),
		http_ws_tx: Arc::new(tokio::sync::Mutex::new(None)),
		connection_session: std::sync::atomic::AtomicU64::new(0),
		next_connection_session: std::sync::atomic::AtomicU64::new(0),
		connection_session_tx,
		expired_connection_session: std::sync::atomic::AtomicU64::new(0),
		protocol_metadata: Arc::new(tokio::sync::Mutex::new(None)),
		shutting_down: std::sync::atomic::AtomicBool::new(false),
		last_ping_ts: std::sync::atomic::AtomicI64::new(0),
		contact_before_install_ms: std::sync::atomic::AtomicI64::new(0),
		last_contact_ms: std::sync::atomic::AtomicI64::new(0),
		hosted_actors: std::sync::atomic::AtomicU32::new(0),
		stopped_tx,
	});

	let handle = EnvoyHandle {
		shared: shared.clone(),
		startup_stop: None,
		started_rx: start_rx,
	};

	let connection_task = start_connection(shared.clone());

	let ctx = EnvoyContext {
		shared: shared.clone(),
		shutdown: Default::default(),
		actors: HashMap::new(),
		unfinished_actors: BTreeSet::new(),
		pending_events: HashMap::new(),
		pending_events_ack_waiters: Vec::new(),
		buffered_actor_messages: HashMap::new(),
		kv_requests: HashMap::new(),
		next_kv_request_id: 0,
		sqlite_requests: HashMap::new(),
		next_sqlite_request_id: 0,
		remote_sqlite_requests: HashMap::new(),
		next_remote_sqlite_request_id: 0,
		request_to_actor: BufferMap::new(),
		http_request_routes: BufferMap::new(),
		http_message_indices: BufferMap::new(),
		http_request_cancellations: HashMap::new(),
		completed_http_requests: CompletedHttpRequests::default(),
		buffered_messages: Vec::new(),
		stopped_generation_floors: Default::default(),
		processed_command_idx: HashMap::new(),
		deadlines: Default::default(),
	};

	tracing::info!(envoy_key = %shared.envoy_key, "starting envoy");
	let span = tracing::info_span!("envoy_client", envoy_key = %shared.envoy_key);
	spawn_detached(envoy_loop(ctx, envoy_rx, start_tx, connection_task).instrument(span));

	handle
}

async fn envoy_loop(
	mut ctx: EnvoyContext,
	mut rx: mpsc::UnboundedReceiver<ToEnvoyMessage>,
	start_tx: tokio::sync::watch::Sender<Option<String>>,
	connection_task: Option<tokio::task::JoinHandle<()>>,
) {
	let mut lost_deadline: Option<Instant> = None;
	let mut acknowledged_shutdown = false;
	let mut lost = false;

	loop {
		let now = crate::time::Instant::now();
		if let Some(completion) = ctx.shutdown.reconcile(
			now,
			!ctx.unfinished_actors.is_empty(),
			!ctx.pending_events.is_empty(),
		) {
			acknowledged_shutdown = matches!(
				completion,
				crate::shutdown_machine::Completion::Acknowledged
			);
			if !acknowledged_shutdown {
				tracing::warn!(
					actors = ctx.unfinished_actors.len(),
					pending_event_sets = ctx.pending_events.len(),
					"node shutdown deadline reached before actor stops were acknowledged"
				);
			}
			break;
		}
		let iter_start = now;
		if lost_deadline.is_some_and(|deadline| now >= deadline) {
			lost_deadline = None;
			let hosted = stop_all_actors_lost(&mut ctx);
			observe_envoy_loop_iteration("lost_timeout", iter_start);
			if hosted > 0 && !ctx.shutdown.is_draining() {
				lost = true;
				break;
			}
		}
		#[allow(unused_assignments)]
		let mut branch: &'static str = "unknown";
		tokio::select! {
			_ = sleep_until_deadline(ctx.shutdown.next_wake()) => {
				sweep_due_actors(&mut ctx);
				continue;
			}
			msg = rx.recv() => {
				branch = "envoy_msg";
				let Some(msg) = msg else {
					observe_envoy_loop_iteration(branch, iter_start);
					break;
				};
				metrics::ENVOY_TX_DEPTH.dec();

				match msg {
					ToEnvoyMessage::ConnMessage { message, session } => {
						let expired = ctx.shared.expired_connection_session.load(Ordering::Acquire);
						if expired != 0 && session <= expired {
							continue;
						}
						match handle_conn_message(&mut ctx, &start_tx, lost_deadline, message, session).await {
							AfterMessage::Continue(deadline) => lost_deadline = deadline,
							AfterMessage::Lost => {
								lost = true;
								observe_envoy_loop_iteration(branch, iter_start);
								break;
							}
						}
					}
					ToEnvoyMessage::ConnClose { evict, session, contact_deadline } => {
						close_session(&mut ctx, session);
						lost_deadline = Some(lost_deadline_after_close(&ctx, lost_deadline, contact_deadline));
						if evict {
							observe_envoy_loop_iteration(branch, iter_start);
							break;
						}
					}
					ToEnvoyMessage::ContactExpired { session, resume } => {
						close_session(&mut ctx, session);
						lost_deadline = None;
						if stop_all_actors_lost(&mut ctx) > 0 && !ctx.shutdown.is_draining() {
							lost = true;
							observe_envoy_loop_iteration(branch, iter_start);
							break;
						}
						let _ = resume.send(());
					}
					ToEnvoyMessage::RegistrationRejected { session, ray_id } => {
						remove_http_routes_for_session(&mut ctx, session);
						let message = format!(
							"node pool `{}` in namespace `{}` was not found (pool.not_found); check the namespace and pool configuration or restore the original engine storage before restarting the node. Recreating a pool does not restore lost actor data.",
							ctx.shared.config.pool_name, ctx.shared.config.namespace,
						);
						tracing::error!(%message, ?ray_id, "node registration rejected");
						start_tx.send_replace(Some(message));
						ctx.shared.shutting_down.store(true, Ordering::Release);
						stop_all_actors_lost(&mut ctx);
						observe_envoy_loop_iteration(branch, iter_start);
						break;
					}
					ToEnvoyMessage::SendEvents { events } => {
						handle_send_events(&mut ctx, events).await;
					}
					ToEnvoyMessage::ActorFinished { actor_id, generation } => {
						ctx.unfinished_actors.remove(&(actor_id, generation));
						// A task that ended without a stopped report keeps its entry, but its closed
						// handle changes the count.
						ctx.shared.actors_notify.notify_waiters();
					}
					ToEnvoyMessage::KvRequest { actor_id, data, response_tx } => {
						handle_kv_request(&mut ctx, actor_id, data, response_tx).await;
					}
					ToEnvoyMessage::SqliteRequest { request, response_tx, trace } => {
						handle_sqlite_request(&mut ctx, request, response_tx, trace).await;
					}
					ToEnvoyMessage::RemoteSqliteRequest { request, expected_session, response_tx } => {
						handle_remote_sqlite_request(&mut ctx, request, expected_session, response_tx).await;
					}
					ToEnvoyMessage::SendOrBufferTunnelMsg { msg } => {
						crate::tunnel::send_or_buffer_tunnel_message(&mut ctx, msg).await;
					}
					ToEnvoyMessage::ActorIntent { actor_id, generation, intent, error } => {
						if let Some(entry) = ctx.retiring_actor(&actor_id, generation) {
							let _ = entry.handle.send(ToActor::Intent { intent, error });
						}
					}
					ToEnvoyMessage::ActorLost { actor_id, generation, error } => {
						if let Some(entry) = ctx.retiring_actor(&actor_id, generation) {
							let _ = entry.handle.send(ToActor::Lost { error });
						}
					}
					ToEnvoyMessage::SetAlarm { actor_id, generation, alarm_ts, ack_tx, delivery_tx } => {
						if let Some(entry) = ctx.get_actor(&actor_id, generation) {
							if let Err(error) = entry.handle.send(ToActor::SetAlarm {
								alarm_ts,
								ack_tx,
								delivery_tx,
							}) {
								if let ToActor::SetAlarm { ack_tx, delivery_tx, .. } = error.0 {
									if let Some(ack_tx) = ack_tx {
										let _ = ack_tx.send(());
									}
									if let Some(delivery_tx) = delivery_tx {
										let _ = delivery_tx.send(Err(anyhow::anyhow!(
											"actor {actor_id} stopped before alarm event could be queued"
										)));
									}
								}
							}
						} else {
							if let Some(ack_tx) = ack_tx {
								let _ = ack_tx.send(());
							}
							if let Some(delivery_tx) = delivery_tx {
								let _ = delivery_tx.send(Err(anyhow::anyhow!(
									"actor {actor_id} is not hosted on this envoy"
								)));
							}
						}
					}
					ToEnvoyMessage::AckAlarm { actor_id, generation, through_ts } => {
						if let Some(entry) = ctx.get_actor(&actor_id, generation) {
							let _ = entry.handle.send(ToActor::AckAlarm { through_ts });
						}
					}
					ToEnvoyMessage::AlarmProgress { actor_id, generation } => {
						if let Some(entry) = ctx.get_actor(&actor_id, generation) {
							let _ = entry.handle.send(ToActor::AlarmProgress);
						}
					}
					ToEnvoyMessage::HwsAck { gateway_id, request_id, envoy_message_index } => {
						send_hibernatable_ws_message_ack(&mut ctx, gateway_id, request_id, envoy_message_index);
					}
					ToEnvoyMessage::RebindWebSocket { actor_id, generation, gateway_id, request_id, response_tx } => {
						let rebound = ctx.rebind_websocket(
							&actor_id,
							generation,
							&gateway_id,
							&request_id,
						);
						let _ = response_tx.send(rebound);
					}
					ToEnvoyMessage::HttpRequestComplete { gateway_id, request_id } => {
						crate::tunnel::complete_http_request(&mut ctx, gateway_id, request_id);
					}
					ToEnvoyMessage::WebSocketEnded { gateway_id, request_id } => {
						crate::tunnel::remove_websocket_route(&mut ctx, gateway_id, request_id);
					}
					ToEnvoyMessage::WebSocketClosedByActor { actor_id, actor_generation, gateway_id, request_id, close } => {
						let message_id = protocol::MessageId {
							gateway_id,
							request_id,
							message_index: 0,
						};
						crate::tunnel::handle_ws_closed_by_actor(
							&mut ctx,
							&actor_id,
							actor_generation,
							message_id,
							close,
						);
					}
					ToEnvoyMessage::GetActor { actor_id, generation, response_tx } => {
						let info = ctx.get_actor(&actor_id, generation).map(|entry| {
							let actor_gen = generation.unwrap_or_else(|| {
								ctx.actors
									.get(&actor_id)
									.and_then(EnvoyContext::highest_live_generation)
									.unwrap_or(0)
							});
							ActorInfo {
								name: entry.name.clone(),
								generation: actor_gen,
								active_http_request_count: entry
									.active_http_request_count
									.clone(),
							}
						});
						let _ = response_tx.send(info);
					}
					ToEnvoyMessage::WaitForEventsAcked(response_tx) => {
						if ctx.pending_events.is_empty() {
							let _ = response_tx.send(());
						} else {
							ctx.pending_events_ack_waiters.push(response_tx);
						}
					}
					ToEnvoyMessage::MarkStopping(response_tx) => {
						let sent = !ws_send(&ctx.shared, protocol::ToRivet::ToRivetStopping).await;
						let _ = response_tx.send(sent);
					}
					ToEnvoyMessage::Shutdown => {
						handle_shutdown(&mut ctx).await;
					}
					ToEnvoyMessage::Stop => {
						observe_envoy_loop_iteration(branch, iter_start);
						break;
					}
				}
			}
			_ = sleep_until_deadline(ctx.deadlines.next_at()) => {
				branch = "request_deadline";
				crate::deadlines::expire_due(&mut ctx);
			}
			_ = sleep_until_deadline(lost_deadline) => { continue; }
		}
		observe_envoy_loop_iteration(branch, iter_start);
	}

	// Only final closure disables reconnects. Draining may need a new connection
	// to flush storage requests and replay stopped reports before its deadline.
	ctx.shared.shutting_down.store(true, Ordering::Release);
	if !acknowledged_shutdown {
		// Revoke local execution as well as the connection. An interrupted drain
		// cannot promise persistence; actors still need the existing lost cleanup
		// path when the Engine never answered their sleep intents.
		stop_all_actors_lost(&mut ctx);
	}
	// Cleanup
	let close_queued = {
		let guard = ctx.shared.ws_tx.lock().await;
		match guard.as_ref() {
			Some(tx) => tx.send(WsTxMessage::Close).is_ok(),
			None => false,
		}
	};
	if let Some(connection_task) = connection_task {
		stop_connection_task(connection_task, close_queued).await;
	}
	let session = ctx.shared.connection_session.load(Ordering::Acquire);
	if session != 0 {
		crate::connection::remove_connection_for_session(&ctx.shared, session).await;
	}

	for (_id, request) in ctx.kv_requests.drain() {
		let _ = request
			.response_tx
			.send(Err(anyhow::anyhow!("envoy shutting down")));
	}
	fail_sqlite_requests_with_shutdown(&mut ctx);
	fail_remote_sqlite_requests_with_shutdown(&mut ctx);
	crate::events::fail_all_event_ack_waiters(&mut ctx, || anyhow::anyhow!(EnvoyShutdownError));

	ctx.actors.clear();
	clear_shared_actors(&ctx.shared);

	tracing::info!("envoy stopped");

	ctx.shared.config.callbacks.on_shutdown();

	// Latched signal: waiters on `EnvoyHandle::wait_stopped` observe this and
	// any future callers of `wait_stopped` resolve immediately because watch
	// retains the last value.
	// A local development shutdown may finish before its caller starts waiting.
	// Keep the stopped state even when no receiver is subscribed yet.
	let status = if lost {
		crate::context::StopStatus::Lost
	} else if acknowledged_shutdown {
		crate::context::StopStatus::Acknowledged
	} else {
		crate::context::StopStatus::Interrupted
	};
	ctx.shared.stopped_tx.send_replace(status);
}

/// What the loop does after a connection message: carry on with the lost timer as it now
/// stands, or end because the lost threshold stopped hosted actors.
enum AfterMessage {
	Continue(Option<Instant>),
	Lost,
}

pub(crate) fn remove_http_routes_for_session(ctx: &mut EnvoyContext, session: u64) {
	let closed_routes = ctx
		.http_request_routes
		.remove_where(|route| route.session == session);
	for route in closed_routes {
		ctx.http_message_indices
			.remove(&[&route.gateway_id, &route.request_id]);
	}
}

fn observe_envoy_loop_iteration(branch: &'static str, start: crate::time::Instant) {
	let elapsed = start.elapsed();
	metrics::ENVOY_LOOP_ITERATION_DURATION_SECONDS
		.with_label_values(&[branch])
		.observe(elapsed.as_secs_f64());
}

/// Send a message into the envoy_loop's mpsc and bump the depth gauge.
/// Producers should prefer this over calling `shared.envoy_tx.send` directly
/// so the `envoy_tx_depth` gauge stays in sync.
pub fn send_to_envoy_tx(
	shared: &crate::context::SharedContext,
	msg: ToEnvoyMessage,
) -> Result<(), tokio::sync::mpsc::error::SendError<ToEnvoyMessage>> {
	match shared.envoy_tx.send(msg) {
		Ok(()) => {
			metrics::ENVOY_TX_DEPTH.inc();
			Ok(())
		}
		Err(e) => Err(e),
	}
}

async fn handle_conn_message(
	ctx: &mut EnvoyContext,
	start_tx: &tokio::sync::watch::Sender<Option<String>>,
	mut lost_deadline: Option<Instant>,
	message: protocol::ToEnvoy,
	session: u64,
) -> AfterMessage {
	match message {
		protocol::ToEnvoy::ToEnvoyInit(init) => {
			{
				let mut guard = ctx.shared.protocol_metadata.lock().await;
				*guard = Some(init.metadata.clone());
			}
			tracing::info!(?init.metadata, "received init");

			// An envoy that went its lost threshold without a ping, for example while its
			// process was paused or its network partitioned, may notice the close only now
			// and reconnect before its lost timer runs out. The engine may already have ended
			// the epochs it holds, so they stop before anything resumes on this connection.
			// The silence is judged now, when the actors would resume, so it covers every
			// delay between the close and this init.
			let contact_ms = ctx
				.shared
				.contact_before_install_ms
				.swap(0, Ordering::AcqRel);
			let silence_ms = if contact_ms == 0 {
				0
			} else {
				crate::time::now_millis().saturating_sub(contact_ms)
			};
			#[allow(
				clippy::disallowed_methods,
				reason = "The standalone SDK owns its connection and actor-loss deadlines."
			)]
			let budget_elapsed = lost_deadline.is_some_and(|deadline| Instant::now() >= deadline);
			if budget_elapsed || silence_ms > init.metadata.envoy_lost_threshold {
				tracing::warn!(
					silence_ms,
					lost_threshold_ms = init.metadata.envoy_lost_threshold,
					"reconnected after the envoy lost threshold without a ping; stopping all actors"
				);
				if stop_all_actors_lost(ctx) > 0 && !ctx.shutdown.is_draining() {
					return AfterMessage::Lost;
				}
			}

			lost_deadline = None;
			if ctx.shutdown.is_draining() {
				ws_send(&ctx.shared, protocol::ToRivet::ToRivetStopping).await;
			}
			resend_unacknowledged_events(ctx).await;
			process_unsent_kv_requests(ctx).await;
			process_unsent_sqlite_requests(ctx).await;
			process_unsent_remote_sqlite_requests(ctx).await;
			resend_buffered_tunnel_messages(ctx).await;

			let _ = start_tx.send(None);
		}
		protocol::ToEnvoy::ToEnvoyCommands(commands) => {
			handle_commands(ctx, commands).await;
		}
		protocol::ToEnvoy::ToEnvoyAckEvents(ack) => {
			handle_ack_events(ctx, ack);
		}
		protocol::ToEnvoy::ToEnvoyKvResponse(response) => {
			handle_kv_response(ctx, response).await;
		}
		protocol::ToEnvoy::ToEnvoySqliteGetPagesResponse(response) => {
			handle_sqlite_get_pages_response(ctx, response).await;
		}
		protocol::ToEnvoy::ToEnvoySqliteCommitResponse(response) => {
			handle_sqlite_commit_response(ctx, response).await;
		}
		protocol::ToEnvoy::ToEnvoySqliteCommitStageBeginResponse(response) => {
			handle_sqlite_commit_stage_begin_response(ctx, response).await;
		}
		protocol::ToEnvoy::ToEnvoySqliteCommitStageSegmentResponse(response) => {
			handle_sqlite_commit_stage_segment_response(ctx, response).await;
		}
		protocol::ToEnvoy::ToEnvoySqliteCommitFinalizeResponse(response) => {
			handle_sqlite_commit_finalize_response(ctx, response).await;
		}
		protocol::ToEnvoy::ToEnvoySqliteExecResponse(response) => {
			handle_remote_sqlite_exec_response(ctx, response).await;
		}
		protocol::ToEnvoy::ToEnvoySqliteExecuteResponse(response) => {
			handle_remote_sqlite_execute_response(ctx, response).await;
		}
		protocol::ToEnvoy::ToEnvoySqliteExecuteBatchResponse(response) => {
			handle_remote_sqlite_execute_batch_response(ctx, response).await;
		}
		protocol::ToEnvoy::ToEnvoyTunnelMessage(tunnel_msg) => {
			handle_tunnel_message(ctx, session, tunnel_msg).await;
		}
		protocol::ToEnvoy::ToEnvoyPing(_) => {
			// Should be handled by connection task
		}
		protocol::ToEnvoy::ToEnvoySqliteProveTail(request) => {
			// The engine worker holding the actor's database answers this request itself, so it
			// never reaches the WebSocket. One that does is from a faulty engine and is ignored.
			tracing::warn!(
				actor_id = %request.actor_id,
				generation = request.generation,
				"ignoring an engine-internal SQLite tail proof request sent to the envoy; the engine forwarded a message it should answer"
			);
		}
		protocol::ToEnvoy::ToEnvoyRouteBind(bind) => {
			// Pegboard-envoy parks the gateway stream this binds and answers it itself, so it
			// never reaches the WebSocket. One that does is from a faulty engine and is ignored.
			tracing::warn!(
				actor_id = %bind.actor_id,
				generation = bind.generation,
				"ignoring an engine-internal gateway route bind sent to the envoy; the engine forwarded a message it should answer"
			);
		}
		protocol::ToEnvoy::ToEnvoyPreConnect(_) => {
			// The connection task consumes the pre-connect before the session starts.
			tracing::warn!("ignoring a pre-connect message after the connection was chosen");
		}
	}

	AfterMessage::Continue(lost_deadline)
}

/// Stops every actor after registration is rejected or the engine's lost threshold expires,
/// and returns how many generations were hosted. In-flight KV and SQLite requests fail, and
/// each actor is told it is lost and forgotten.
///
/// When generations were hosted the loop ends with `StopStatus::Lost` rather than reconnecting:
/// a reconnect under the same key would hand the engine's record of those generations to an
/// envoy that no longer runs them. A fresh envoy registers under a new key, and the engine
/// expires this one like a dead envoy. An idle envoy keeps its key and reconnects, and so does
/// a draining one: its owner is shutting down, and the reconnect carries the stopped reports
/// of the actors it tears down.
/// Empties the shared actor registry and zeroes its hosted count under the same lock.
fn clear_shared_actors(shared: &SharedContext) {
	let mut actors = shared
		.actors
		.lock()
		.expect("shared actor registry poisoned");
	actors.clear();
	shared.hosted_actors.store(0, Ordering::Release);
}

fn stop_all_actors_lost(ctx: &mut EnvoyContext) -> usize {
	for (_id, request) in ctx.kv_requests.drain() {
		let _ = request
			.response_tx
			.send(Err(anyhow::anyhow!(EnvoyShutdownError)));
	}
	fail_sqlite_requests_with_shutdown(ctx);
	fail_remote_sqlite_requests_with_shutdown(ctx);
	crate::events::fail_all_event_ack_waiters(ctx, || anyhow::anyhow!(EnvoyShutdownError));

	let hosted: usize = ctx.actors.values().map(|gens| gens.len()).sum();
	if hosted > 0 {
		tracing::warn!(
			generations = hosted,
			"stopping all actors after losing the engine connection or registration"
		);
		for (_actor_id, gens) in &ctx.actors {
			for (_g, entry) in gens {
				if !entry.handle.is_closed() {
					entry.signal_startup_stop(protocol::StopActorReason::Lost);
					let _ = entry.handle.send(ToActor::Lost {
						error: "actor lost due to timeout".to_owned(),
					});
				}
			}
		}
		ctx.actors.clear();
		clear_shared_actors(&ctx.shared);
		ctx.shared.actors_notify.notify_waiters();
	}
	hosted
}

fn close_session(ctx: &mut EnvoyContext, session: u64) {
	remove_http_routes_for_session(ctx, session);
	for generations in ctx.actors.values() {
		for actor in generations.values() {
			let _ = actor.handle.send(ToActor::ConnectionClosed { session });
		}
	}
	handle_sqlite_connection_closed(ctx, session);
}

fn lost_deadline_after_close(
	ctx: &EnvoyContext,
	previous: Option<Instant>,
	contact: Option<Instant>,
) -> Instant {
	if let Some(deadline) = previous.into_iter().chain(contact).min() {
		return deadline;
	}

	// Read threshold from protocol metadata, fall back to 10 seconds
	let lost_threshold = {
		let metadata = ctx.shared.protocol_metadata.try_lock().ok();
		metadata
			.and_then(|guard| guard.as_ref().map(|m| m.envoy_lost_threshold as u64))
			.unwrap_or(10_000)
	};

	tracing::debug!(ms = lost_threshold, "starting envoy lost timeout");

	#[allow(
		clippy::disallowed_methods,
		reason = "The standalone SDK owns its connection and actor-loss deadlines."
	)]
	let now = Instant::now();
	now + std::time::Duration::from_millis(lost_threshold)
}

/// The longest a stopping envoy waits for its connection to write the frames queued before its
/// close frame, send the close and read the engine's reply.
const SHUTDOWN_CLOSE_TIMEOUT_MS: u64 = 1_000;

/// Stops the connection task. When a close frame was queued, the task first gets to write it and
/// finish the closing handshake, after which it ends on its own because the envoy is shutting
/// down; aborting it right away drops the socket before the frame is written, and the engine
/// sees a reset instead of `envoy.shutdown`. A connection with no close queued, or one whose
/// socket stalls past `SHUTDOWN_CLOSE_TIMEOUT_MS`, is aborted.
async fn stop_connection_task(
	mut connection_task: tokio::task::JoinHandle<()>,
	close_queued: bool,
) {
	if close_queued {
		let timeout = std::time::Duration::from_millis(SHUTDOWN_CLOSE_TIMEOUT_MS);
		tokio::select! {
			_ = &mut connection_task => return,
			_ = crate::utils::sleep(timeout) => {
				tracing::warn!(
					timeout_ms = SHUTDOWN_CLOSE_TIMEOUT_MS,
					"connection did not close in time, likely a stalled socket; dropping it without a close frame"
				);
			}
		}
	}
	connection_task.abort();
	let _ = connection_task.await;
}

/// The longest the envoy waits after the drain period for the engine's last stop commands
/// before it asks the remaining actors to sleep itself. It covers the engine's last eviction
/// batch, which runs on the first heartbeat after the period ends.
const DRAIN_SWEEP_GRACE_MS: u64 = 5_000;

/// Begins a graceful shutdown. The envoy tells the engine it is stopping and waits for the
/// engine to stop its actors over the advertised drain period, so a rolling deploy does not
/// wake every actor elsewhere at once. Each actor then has `actor_stop_threshold` to stop, so the
/// drain ends after the period plus that threshold. A sweep shortly after the period asks any
/// actor the engine has not stopped to sleep. Without metadata from the engine, nothing will
/// drive the drain, so the sweep runs at once.
async fn handle_shutdown(ctx: &mut EnvoyContext) {
	let metadata = ctx
		.shared
		.protocol_metadata
		.lock()
		.await
		.as_ref()
		.map(|metadata| (metadata.actor_stop_threshold, metadata.envoy_drain_period));
	let (stop_threshold_ms, drain_period_ms, sweep_grace_ms) = match metadata {
		Some((actor_stop_threshold, envoy_drain_period)) => {
			let stop_threshold_ms = actor_stop_threshold.max(1) as u64;
			let drain_period_ms = envoy_drain_period.max(0) as u64;
			// The sweep leaves swept actors at least half the stop threshold.
			let sweep_grace_ms = DRAIN_SWEEP_GRACE_MS.min(stop_threshold_ms / 2);
			(stop_threshold_ms, drain_period_ms, sweep_grace_ms)
		}
		None => (30_000, 0, 0),
	};
	let sweep_after_ms = drain_period_ms.saturating_add(sweep_grace_ms);
	let budget_ms = drain_period_ms.saturating_add(stop_threshold_ms);
	if !ctx.shutdown.begin(
		crate::time::Instant::now(),
		std::time::Duration::from_millis(sweep_after_ms),
		std::time::Duration::from_millis(budget_ms),
	) {
		return;
	}
	// With no eviction window, even the first batch is due immediately. The sweep
	// grace only gives stop commands time to arrive. A reconnect cannot reopen admission.
	if drain_period_ms == 0 {
		for actor in ctx.actors.values_mut().flat_map(|gens| gens.values_mut()) {
			actor.drain_admission = DrainAdmission::Closed;
		}
	}
	ws_send(&ctx.shared, protocol::ToRivet::ToRivetStopping).await;
	sweep_due_actors(ctx);
}

/// Runs the shutdown sweep if it is due: asks every actor the engine has not stopped to sleep.
/// Actor inboxes exist before asynchronous startup begins, so sleep intents queue behind
/// startup; generations already processing an engine stop retain its reason.
fn sweep_due_actors(ctx: &mut EnvoyContext) {
	if !ctx.shutdown.take_due_sweep(crate::time::Instant::now()) {
		return;
	}
	let mut swept = 0usize;
	for generations in ctx.actors.values() {
		for actor in generations.values() {
			if !actor.received_stop {
				swept += 1;
				let _ = actor.handle.send(ToActor::Intent {
					intent: protocol::ActorIntent::ActorIntentSleep,
					error: None,
				});
			}
		}
	}
	if swept > 0 {
		tracing::info!(
			swept,
			"asking actors the engine has not stopped to sleep before the node shutdown deadline"
		);
	}
}
