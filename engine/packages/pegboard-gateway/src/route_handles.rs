//! Route handles: where a running actor's requests go, kept between requests.
//!
//! A request that reached a running actor leaves behind a route handle for it: the epoch, the
//! envoy connection it runs on, and a pool of streams to that connection. The next request to
//! the actor takes a stream from the pool and sends at once, with no actor read and no stream
//! open on its path.
//!
//! The pool keeps one idle stream parked on the actor's envoy connection, bound to the epoch by
//! the stream's first message, the envoy protocol's engine-internal `ToEnvoyRouteBind` (see
//! `pegboard-envoy`'s `parked_routes`). The connection closes it when the epoch begins to
//! stop or has stopped, or when the connection ends or drains, and the handle closes with it, so
//! the request after a sleep, a move or an envoy reconnect routes by reading the actor as before.
//! Each request takes a stream and, in the same step, the pool opens a replacement. Requests that
//! find no idle stream wait for the opens in flight, and the pool opens one stream per waiting
//! request plus the spare, in parallel up to `pegboard.gateway_route_handle_open_concurrency`.
//! A stream that finishes opening with no request waiting becomes the spare, or is dropped when
//! a spare is already parked, so a handle never parks more than one stream.
//!
//! A handle also closes after `pegboard.gateway_route_handle_idle_ms` without a request, when an
//! open fails, and when a request routed through it is refused before admission. The process
//! keeps at most `pegboard.gateway_route_handles_capacity` handles; past it, requests route by
//! reading the actor. Only engine workers that read envoy protocol v13 park streams, so a handle
//! is made only for an envoy connection on such a worker.
use crate::start_waits::WaitKey;
use anyhow::{Context, Result};
use futures_util::{StreamExt, stream::FuturesUnordered};
use pegboard::envoy_check::Route;
use rivet_engine_context::EngineContext;
use rivet_metrics::GaugeGuardExt;
use rivet_util::Id;
use std::{
	collections::VecDeque,
	pin::Pin,
	sync::{
		Arc, Weak,
		atomic::{AtomicBool, Ordering},
	},
	time::Duration,
};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, mpsc, oneshot};
use universalpubsub::{DuplexStream, RequestClass, StreamOptions};
use vbare::Versioned;

/// Requests that may wait on one handle's pool per stream it may open at once. Past it a
/// request routes by reading the actor.
const WAITERS_PER_OPEN: usize = 16;

/// The process's route handles, one per running actor that requests recently reached.
pub(crate) struct RouteHandles {
	ctx: EngineContext,
	handles: scc::HashMap<WaitKey, Arc<RouteHandle>>,
	/// One permit per handle, held by the handle until it closes.
	slots: Arc<Semaphore>,
	_capacity: rivet_metrics::IntGaugeGuard,
}

/// What a request that reached a running actor learned about its route, for later requests.
pub(crate) struct LearnedRoute {
	pub(crate) epoch: u32,
	pub(crate) route: Route,
	/// The legacy namespace of an actor at the legacy unprefixed keys, from its record, so a
	/// later request by id can be checked against its namespace without reading it. `None` for
	/// an actor in a group or reached by key, whose namespace the request itself proves.
	pub(crate) legacy_namespace: Option<String>,
}

pub(crate) struct RouteHandle {
	key: WaitKey,
	pub(crate) actor_id: Id,
	pub(crate) epoch: u32,
	pub(crate) route: Route,
	legacy_namespace: Option<String>,
	claims: mpsc::Sender<oneshot::Sender<DuplexStream>>,
	/// Set once the handle stops serving requests; its task then removes it from the map.
	closed: AtomicBool,
	invalidated: Notify,
	_slot: OwnedSemaphorePermit,
	_live: rivet_metrics::IntGaugeGuard,
}

impl RouteHandles {
	pub(crate) fn new(ctx: &EngineContext) -> Arc<Self> {
		let capacity = ctx.config().pegboard().gateway_route_handles_capacity();
		Arc::new(Self {
			ctx: ctx.clone(),
			handles: scc::HashMap::new(),
			slots: Arc::new(Semaphore::new(capacity)),
			_capacity: crate::metrics::ROUTE_HANDLES_CAPACITY.add_guard(capacity as i64),
		})
	}

	/// The open handle for `actor_id` in `group`, if a request recently reached it running.
	pub(crate) async fn get(
		&self,
		group: Option<rivet_keys::keys::codec::GroupId>,
		actor_id: Id,
	) -> Option<Arc<RouteHandle>> {
		let handle = self
			.handles
			.read_async(&WaitKey { group, actor_id }, |_, handle| handle.clone())
			.await?;
		match handle.closed.load(Ordering::Acquire) {
			true => None,
			false => Some(handle),
		}
	}

	/// Keeps a handle for a running actor a request just reached, replacing one for an older
	/// epoch or route. Makes nothing when the process holds its capacity of handles or the
	/// envoy connection's worker does not accept parked streams.
	pub(crate) async fn learn(
		self: &Arc<Self>,
		group: Option<rivet_keys::keys::codec::GroupId>,
		actor_id: Id,
		learned: LearnedRoute,
	) {
		let key = WaitKey { group, actor_id };
		if let Some(current) = self
			.handles
			.read_async(&key, |_, handle| handle.clone())
			.await && !current.closed.load(Ordering::Acquire)
		{
			if current.epoch == learned.epoch && current.route == learned.route {
				return;
			}
			current.invalidate();
		}
		if !pegboard::envoy_protocol::parks_routes(&self.ctx, &learned.route.worker) {
			crate::metrics::ROUTE_HANDLE_LEARNS_TOTAL
				.with_label_values(&["unsupported_peer"])
				.inc();
			return;
		}
		let Ok(slot) = self.slots.clone().try_acquire_owned() else {
			crate::metrics::ROUTE_HANDLE_LEARNS_TOTAL
				.with_label_values(&["full"])
				.inc();
			return;
		};

		let open_concurrency = self
			.ctx
			.config()
			.pegboard()
			.gateway_route_handle_open_concurrency();
		let (claims, claimed) = mpsc::channel(open_concurrency * WAITERS_PER_OPEN);
		let handle = Arc::new(RouteHandle {
			key,
			actor_id,
			epoch: learned.epoch,
			route: learned.route,
			legacy_namespace: learned.legacy_namespace,
			claims,
			closed: AtomicBool::new(false),
			invalidated: Notify::new(),
			_slot: slot,
			_live: crate::metrics::ROUTE_HANDLES.inc_guard(),
		});
		// A handle that replaced the current one between the read above and here wins; the
		// newer of two concurrent learns is not knowable here, and either routes correctly
		// until its connection closes it.
		let inserted = match self.handles.entry_async(key).await {
			scc::hash_map::Entry::Occupied(mut entry) => {
				if entry.get().closed.load(Ordering::Acquire) {
					entry.insert(handle.clone());
					true
				} else {
					false
				}
			}
			scc::hash_map::Entry::Vacant(entry) => {
				entry.insert_entry(handle.clone());
				true
			}
		};
		if !inserted {
			return;
		}
		crate::metrics::ROUTE_HANDLE_LEARNS_TOTAL
			.with_label_values(&["made"])
			.inc();

		let task = HandleTask {
			ctx: self.ctx.clone(),
			handles: Arc::downgrade(self),
			handle,
		};
		let _detached = self.ctx.env().spawn(Box::pin(task.run(claimed)));
	}

	/// Removes `handle` from the map unless a newer handle already replaced it.
	async fn remove(&self, handle: &Arc<RouteHandle>) {
		self.handles
			.remove_if_async(&handle.key, |current| Arc::ptr_eq(current, handle))
			.await;
	}
}

impl RouteHandle {
	/// Whether a request in `namespace` may route to this actor without reading it: a grouped
	/// key or an actor key already proves its namespace, and a legacy actor reached by id must
	/// have had its record read in this namespace.
	pub(crate) fn in_namespace(&self, namespace: &str, keyed: bool) -> bool {
		self.key.group.is_some() || keyed || self.legacy_namespace.as_deref() == Some(namespace)
	}

	/// Takes a stream for one HTTP request, waiting for an open in flight when no stream is
	/// parked, until `deadline_boot_ms`. `None` when the handle closed or its pool is full; the
	/// request then routes by reading the actor.
	pub(crate) async fn claim(
		&self,
		clock: &dyn rivet_env::Clock,
		deadline_boot_ms: u64,
	) -> Option<DuplexStream> {
		let (claim, claimed) = oneshot::channel();
		if self.claims.try_send(claim).is_err() {
			crate::metrics::ROUTE_HANDLE_CLAIMS_TOTAL
				.with_label_values(&["queue_full"])
				.inc();
			return None;
		}
		match rivet_env::timeout_at(clock, deadline_boot_ms, claimed).await {
			Ok(Ok(stream)) => {
				crate::metrics::ROUTE_HANDLE_CLAIMS_TOTAL
					.with_label_values(&["claimed"])
					.inc();
				Some(stream)
			}
			Ok(Err(_)) | Err(_) => {
				crate::metrics::ROUTE_HANDLE_CLAIMS_TOTAL
					.with_label_values(&["closed"])
					.inc();
				None
			}
		}
	}

	/// Closes the handle because a request found its route stale. Requests already holding a
	/// stream keep it.
	pub(crate) fn invalidate(&self) {
		self.closed.store(true, Ordering::Release);
		self.invalidated.notify_one();
	}
}

/// The task that runs one handle's stream pool until the handle closes.
struct HandleTask {
	ctx: EngineContext,
	handles: Weak<RouteHandles>,
	handle: Arc<RouteHandle>,
}

type Opening = Pin<Box<dyn Future<Output = Result<DuplexStream>> + Send>>;

/// What woke a handle's task.
enum Wake {
	Claim(Option<oneshot::Sender<DuplexStream>>),
	Opened(Result<DuplexStream>),
	ParkedClosed,
	Ended(CloseReason),
}

/// Why a handle's task closed it.
#[derive(Clone, Copy)]
enum CloseReason {
	/// The bind could not be encoded at the version the connection's worker reads.
	BindFailed,
	/// The clock could not arm the idle deadline.
	ClockFailed,
	/// Every sender of claims is gone, so no request can reach the handle.
	Dropped,
	/// A stream to the envoy connection could not be opened.
	OpenFailed,
	/// The envoy connection closed the parked stream: the epoch is stopping or the connection
	/// ended.
	ClosedByNode,
	/// No request used the handle for `pegboard.gateway_route_handle_idle_ms`.
	Idle,
	/// A request routed through the handle was refused before admission.
	Invalidated,
}

impl CloseReason {
	/// The `reason` label of `gateway_route_handle_closes_total`.
	fn as_str(self) -> &'static str {
		match self {
			CloseReason::BindFailed => "bind_failed",
			CloseReason::ClockFailed => "clock_failed",
			CloseReason::Dropped => "dropped",
			CloseReason::OpenFailed => "open_failed",
			CloseReason::ClosedByNode => "closed_by_node",
			CloseReason::Idle => "idle",
			CloseReason::Invalidated => "invalidated",
		}
	}
}

impl HandleTask {
	async fn run(self, mut claims: mpsc::Receiver<oneshot::Sender<DuplexStream>>) {
		let clock = self.ctx.env().clock();
		let pegboard = self.ctx.config().pegboard();
		let idle = Duration::from_millis(pegboard.gateway_route_handle_idle_ms());
		let open_concurrency = pegboard.gateway_route_handle_open_concurrency();
		let bind = match self.bind() {
			Ok(bind) => bind,
			Err(error) => {
				tracing::warn!(
					?error,
					"could not encode a gateway route bind; routing this actor by reading it"
				);
				self.close(CloseReason::BindFailed).await;
				return;
			}
		};
		let mut parked: Option<(DuplexStream, rivet_metrics::IntGaugeGuard)> = None;
		let mut opening: FuturesUnordered<Opening> = FuturesUnordered::new();
		let mut waiters: VecDeque<oneshot::Sender<DuplexStream>> = VecDeque::new();
		let mut idle_deadline = match rivet_env::deadline_after(clock.as_ref(), idle) {
			Ok(deadline) => deadline,
			Err(_) => {
				self.close(CloseReason::ClockFailed).await;
				return;
			}
		};

		let reason = loop {
			let missing = opens_to_start(
				waiters.len(),
				parked.is_some(),
				opening.len(),
				open_concurrency,
			);
			for _ in 0..missing {
				opening.push(self.open(bind.clone()));
			}

			let wake = rivet_env::select_biased!("claims, opens and closes of one route handle",
				claim = claims.recv() => Wake::Claim(claim),
				opened = next_opened(&mut opening) => Wake::Opened(opened),
				_ = parked_closed(&mut parked) => Wake::ParkedClosed,
				end = ended(clock.as_ref(), idle_deadline, &self.handle) => Wake::Ended(end),
			);
			match wake {
				Wake::Claim(None) => break CloseReason::Dropped,
				Wake::Claim(Some(claim)) => {
					if let Ok(deadline) = rivet_env::deadline_after(clock.as_ref(), idle) {
						idle_deadline = deadline;
					}
					match parked.take() {
						Some((stream, _parked)) => {
							if let Err(stream) = claim.send(stream) {
								// The request gave up; the stream is still unclaimed.
								parked = Some((
									stream,
									crate::metrics::PARKED_ROUTE_STREAMS.inc_guard(),
								));
							}
						}
						None => waiters.push_back(claim),
					}
				}
				Wake::Opened(Ok(stream)) => {
					let unclaimed = serve(&mut waiters, stream);
					if let Some(stream) = unclaimed
						&& parked.is_none()
					{
						parked = Some((stream, crate::metrics::PARKED_ROUTE_STREAMS.inc_guard()));
					}
				}
				Wake::Opened(Err(error)) => {
					tracing::debug!(?error, actor_id = %self.handle.key.actor_id, "gateway route stream open failed; closing the actor's route handle");
					break CloseReason::OpenFailed;
				}
				Wake::ParkedClosed => break CloseReason::ClosedByNode,
				Wake::Ended(reason) => break reason,
			}
		};
		self.close(reason).await;
	}

	/// Encodes the bind every stream of this handle opens with, at the envoy protocol version the
	/// connection's worker reads, which carries the bind since the handle was made.
	fn bind(&self) -> Result<bytes::Bytes> {
		let bind = rivet_envoy_protocol::ToEnvoy::ToEnvoyRouteBind(
			rivet_envoy_protocol::ToEnvoyRouteBind {
				actor_id: self.handle.key.actor_id.to_string().into(),
				generation: self.handle.epoch,
				group: self.handle.key.group.map(|group| group.to_vec().into()),
			},
		);
		let version = pegboard::envoy_protocol::version_for_worker(
			&self.ctx,
			&self.handle.route.worker,
			pegboard::envoy_protocol::InternalMessage::RouteBind,
		);
		let encoded = rivet_envoy_protocol::versioned::ToEnvoy::serialize_with_embedded_version(
			&bind, version,
		)
		.context("encode gateway route bind")?;
		Ok(encoded.into())
	}

	/// Opens one stream to the handle's envoy connection and binds it to the handle's epoch.
	fn open(&self, bind: bytes::Bytes) -> Opening {
		let ctx = self.ctx.clone();
		let route = self.handle.route.clone();
		Box::pin(async move {
			let mut stream = ctx
				.ups()?
				.open_bidirectional_stream(
					&route.worker,
					route.subject(),
					StreamOptions::new(RequestClass::GatewayHttp),
				)
				.await?;
			stream.send(bind).await?;
			Ok(stream)
		})
	}

	/// Marks the handle closed and removes it from the map. Its parked stream and opens in flight
	/// drop with the task, and requests waiting on the pool route by reading the actor.
	async fn close(&self, reason: CloseReason) {
		self.handle.closed.store(true, Ordering::Release);
		if let Some(handles) = self.handles.upgrade() {
			handles.remove(&self.handle).await;
		}
		crate::metrics::ROUTE_HANDLE_CLOSES_TOTAL
			.with_label_values(&[reason.as_str()])
			.inc();
	}
}

/// How many stream opens to start so every waiting request gets a stream and one more stays
/// parked: all of them at once, never past `open_concurrency` in flight. A burst of requests on
/// a handle with one parked stream thus opens the rest of its streams in parallel.
fn opens_to_start(waiters: usize, parked: bool, opening: usize, open_concurrency: usize) -> usize {
	let wanted = waiters + 1;
	let have = usize::from(parked) + opening;
	let room = open_concurrency.saturating_sub(opening);
	wanted.saturating_sub(have).min(room)
}

/// Hands `stream` to the oldest request still waiting. Returns it when none is.
fn serve(
	waiters: &mut VecDeque<oneshot::Sender<DuplexStream>>,
	mut stream: DuplexStream,
) -> Option<DuplexStream> {
	while let Some(waiter) = waiters.pop_front() {
		match waiter.send(stream) {
			Ok(()) => return None,
			// That request gave up; offer the stream to the next one.
			Err(unclaimed) => stream = unclaimed,
		}
	}
	Some(stream)
}

/// The next open to finish, or never while none is in flight.
async fn next_opened(opening: &mut FuturesUnordered<Opening>) -> Result<DuplexStream> {
	match opening.next().await {
		Some(opened) => opened,
		None => std::future::pending().await,
	}
}

/// Completes when the envoy connection closes the parked stream, or never while none is parked.
/// The connection sends nothing on a parked stream other than its `ToRivetRouteClosed`, so any
/// packet, end or error means it is gone. Reading is cancel safe, so a claim may take the stream between reads.
async fn parked_closed(parked: &mut Option<(DuplexStream, rivet_metrics::IntGaugeGuard)>) {
	match parked {
		Some((stream, _)) => {
			let _ = stream.recv().await;
		}
		None => std::future::pending().await,
	}
}

/// Completes when the handle is invalidated or its idle deadline passes.
async fn ended(
	clock: &dyn rivet_env::Clock,
	idle_deadline: u64,
	handle: &RouteHandle,
) -> CloseReason {
	if handle.closed.load(Ordering::Acquire) {
		return CloseReason::Invalidated;
	}
	rivet_env::select_biased!("an invalidation ends a route handle before its idle deadline",
		_ = handle.invalidated.notified() => CloseReason::Invalidated,
		slept = clock.sleep_until(idle_deadline) => match slept {
			Ok(()) => CloseReason::Idle,
			Err(_) => CloseReason::ClockFailed,
		},
	)
}
