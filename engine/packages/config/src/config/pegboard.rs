use anyhow::{Result, bail};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::validation::{ensure_min_le_max, ensure_positive_opt};

/// Bytes of one SQLite page, which the prefetch reply cap is counted in.
const SQLITE_PAGE_BYTES: u64 = 4096;

/// Most a counted actor start failure retry is delayed past its wait, drawn per retry so actors
/// that failed together do not retry in lockstep.
pub const ACTOR_FAILURE_RETRY_JITTER_MS: u64 = 2 * 1000;
/// How long after the last counted failure the next one starts a new streak at one. Must exceed
/// `actor_failure_retry_max_ms + ACTOR_FAILURE_RETRY_JITTER_MS + actor_start_threshold`, or a
/// crash loop resets its streak every round and never terminates.
pub const ACTOR_FAILURE_RETRY_RESET_MS: u64 = 5 * 60 * 1000;
/// Default first wait before a failed actor state machine effect is tried again.
pub const DEFAULT_ACTOR_EFFECT_BACKOFF_BASE_MS: u64 = 250;
/// Default longest wait before a failed actor state machine effect is tried again.
pub const DEFAULT_ACTOR_EFFECT_BACKOFF_MAX_MS: u64 = 30_000;

#[derive(Debug, Serialize, Deserialize, Clone, Default, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Pegboard {
	/// Legacy: the move of a namespace's actors from before volume groups into its group, which
	/// runs once per namespace upgraded from 3.0.
	#[serde(default)]
	pub backfill: LegacyBackfill,
	/// Per-class handler concurrency for the storage commands pegboard registers on storage workers.
	#[serde(default)]
	pub command_concurrency: CommandConcurrency,

	/// Maximum actor storage lanes retained by one node connection (default 4000).
	/// Explicit overrides must be positive; each lane retains its database volume until stop.
	pub sqlite_sessions: Option<usize>,
	/// Idle time after which a remote SQL session is closed and reopened on next use.
	///
	/// Unit is in milliseconds (default 30000).
	pub sqlite_remote_idle_ms: Option<u64>,
	/// Threads shared by every remote SQL session in this process (default 4).
	pub sqlite_remote_worker_threads: Option<usize>,
	/// Largest response, in logical bytes, that one remote SQL request may return. A larger
	/// result fails the request instead of being sent.
	///
	/// Unit is in bytes (default 25165824, 24 MiB; at most 64 MiB).
	pub sqlite_remote_max_response_bytes: Option<usize>,
	/// Sends SQLite pages the client is likely to read next along with the pages it asked for
	/// (default true). When off, the engine sends only requested pages but keeps maintaining its
	/// prefetch hints, so turning it back on needs no rebuild. Runtime configurable.
	pub sqlite_server_prefetch: Option<bool>,
	/// Messages queued in each of one node connection's separate inbound, data and control
	/// lanes (default 128 per lane, 1..=65536). Inbound storage and lifecycle wire bytes each
	/// have a separate 32 MiB cap, including executing work.
	pub node_socket_queue_capacity: Option<usize>,
	/// Messages queued toward one gateway tunnel stream on a node connection (default 128,
	/// 1..=65536).
	pub node_tunnel_queue_capacity: Option<usize>,
	/// Commands and tunnel messages queued toward one actor on a node connection (default 128,
	/// 1..=65536).
	pub node_actor_lane_capacity: Option<usize>,
	/// Events, KV and SQLite requests queued from one actor on a node connection (default 128,
	/// 1..=65536).
	pub node_actor_inbound_capacity: Option<usize>,
	/// Retained actor handles per node connection (default 16384, 1..=65536).
	pub node_actor_handles_capacity: Option<usize>,
	/// Longest time a node connection holds a gateway request for an actor generation whose
	/// start command it has not forwarded yet, in milliseconds (default 1000). A gateway sends a
	/// request right behind the start, so this keeps the request from reaching the node first.
	/// When it runs out the request is forwarded anyway, and the node refuses it as not found.
	pub node_start_wait_ms: Option<u64>,
	/// Pool names one process tracks while it refuses node connects because the pool does not
	/// exist (default 1024, 1..=65536). Refusals of one name that persist for
	/// `node_missing_pool_warn_after_ms` (default 60000 ms) log one warning; when full, a new
	/// name is not tracked until a tracked one stops being refused.
	pub node_missing_pools_capacity: Option<usize>,
	/// Gateway workers one actor keeps waiting for its start (default 64, 1..=1024). A request
	/// that finds the list full waits on its fallback poll alone.
	pub actor_start_waiters_capacity: Option<u32>,
	/// Timeout of one start notice to a waiting gateway worker. Unit is in milliseconds (default
	/// 2000, 100..=30000).
	pub actor_start_notice_timeout_ms: Option<u64>,
	/// Actors one gateway process waits on at once for a start notice (default 65536,
	/// 1..=1048576). When full, a new request waits on its fallback poll alone.
	pub gateway_start_waits_capacity: Option<usize>,
	/// Running actors one gateway process keeps a route handle for, each with one idle stream
	/// parked on the actor's node connection (default 1024, 0..=65536). Parked streams count
	/// against `pubsub.classes.gateway_http` on both workers, so keep this well below that cap.
	/// When full, a request to an actor without a handle routes by reading the actor; 0 turns
	/// route handles off.
	pub gateway_route_handles_capacity: Option<usize>,
	/// How long a route handle with no request stays open before it closes its parked stream.
	/// Unit is in milliseconds (default 60000, 1000..=3600000).
	pub gateway_route_handle_idle_ms: Option<u64>,
	/// Streams one route handle opens at once for a burst of requests that find no parked
	/// stream (default 16, 1..=256). A burst larger than this waits for the opens in flight.
	pub gateway_route_handle_open_concurrency: Option<usize>,
	/// Retries of refused requests one gateway process allows, as a percentage of the requests
	/// it receives (default 10, 0..=100). A refused request past this budget fails with
	/// `guard.service_unavailable` and its retry hint, so the client owns the next attempt.
	pub gateway_retry_budget_percent: Option<u32>,
	/// Retries one gateway process can bank for a burst of refusals; the budget starts full
	/// (default 100, 0..=100000).
	pub gateway_retry_budget_max_tokens: Option<u32>,
	/// node connects one process admits per second once its burst is spent (default 200,
	/// 1..=100000). A connect past the budget is closed at once with
	/// `node.connect_overloaded` and a retry hint, before any work, so a fleet reconnecting
	/// after an outage cannot overwhelm guard.
	pub node_connect_admissions_per_second: Option<u32>,
	/// node connects one process can admit in a burst; the budget starts full (default 400,
	/// 1..=1000000).
	pub node_connect_admission_burst: Option<u32>,
	/// Retry hint sent with a shed node connect. The node waits between one and two hints, so
	/// shed connects return spread out, and caps the hint at 5 s so a shed node still retries
	/// well inside the lost threshold. The same hint goes with a connect refused because storage
	/// could not register the node yet. Unit is in milliseconds (default 1000, 100..=5000).
	pub node_connect_retry_after_ms: Option<u64>,
	/// Time after a gateway request starts waiting for an actor's start notice before its first
	/// fallback read. Unit is in milliseconds (default 2000, 100..=30000).
	pub gateway_start_poll_after_ms: Option<u64>,
	/// Time between later fallback reads while a gateway request waits for an actor's start.
	/// Unit is in milliseconds (default 2000, 100..=30000).
	pub gateway_start_poll_interval_ms: Option<u64>,
	/// Time an actor WebSocket upgrade may wait for its actor, as while storage recovers after an
	/// engine restart. Past it the gateway accepts the upgrade and closes it with
	/// `guard.service_unavailable` and a retry hint, so a client without a connect timeout
	/// retries instead of waiting forever. Unit is in milliseconds (default 15000, 1000..=45000).
	pub gateway_websocket_open_timeout_ms: Option<u64>,
	/// Port for the new partition-backed gateway and node Hyper listener (default 6422).
	pub gateway_port: Option<u16>,

	// === Node Settings ===
	/// How long a disconnected node keeps its actors before stopping them, advertised to the
	/// node on connect. The engine waits as long after a connection closes before it judges the
	/// node's actors lost, so both sides agree. It must leave a node time to reconnect after an
	/// engine restart, or that restart stops every actor: the node waits at most 4 seconds between
	/// attempts, or up to 10 seconds when the engine sheds its connect, and never longer than half
	/// this threshold.
	///
	/// Unit is in milliseconds (default 40000).
	pub node_lost_threshold: Option<u64>,
	/// How long the engine waits after sending an actor's start for the node to acknowledge
	/// receiving it. Past it the start is given up: the node is told to stop that epoch, and the
	/// actor starts again once the node reports it stopped, is proven gone, or the stop
	/// threshold passes. Once the node acknowledges the start, the actor may take as long as it
	/// needs to report running: the engine only checks that its node is still alive, and stops
	/// waiting once the node is proven gone.
	///
	/// Unit is in milliseconds (default 30000, 30 seconds).
	pub actor_start_threshold: Option<u64>,
	/// Maximum time for a node to acknowledge an actor's stop before the actor is considered
	/// lost. The engine resends an unacknowledged stop, and once the longer of this threshold
	/// and `node_lost_threshold`, plus a 5 second margin, has passed since the first stop it ends
	/// the actor's run as lost and moves on, as if the node were gone. Once the node acknowledges
	/// the stop, the actor may take as long as it needs to report stopped: the engine resends the
	/// stop once per `node_lost_threshold` to check that its node is still alive, and ends the run
	/// once the node is proven gone. It is also advertised to the node on connect as the time each
	/// actor is given to stop: a node
	/// shutting down drains its actors within its pool's eviction delay and period plus this
	/// budget, and RivetKit uses that sum as the default shutdown grace period.
	///
	/// Unit is in milliseconds (default 30000, 30 seconds).
	pub actor_stop_threshold: Option<u64>,
	/// Deprecated and ignored: once a node acknowledges an actor's start or stop, the engine
	/// waits for as long as the node lives, checking its liveness once per `node_lost_threshold`.
	///
	/// Legacy: 3.1.2-rc.10 bounded the wait for an acknowledged start or stop by this threshold.
	/// It is still accepted, so a config that sets it keeps loading, and setting it only logs a
	/// warning at startup.
	#[serde(
		rename = "actor_lost_threshold",
		skip_serializing_if = "Option::is_none"
	)]
	#[deprecated(
		note = "acknowledged starts and stops wait on node liveness; remove pegboard.actor_lost_threshold"
	)]
	pub legacy_actor_lost_threshold: Option<u64>,
	/// How long the engine waits, after an actor's alarm fired, for the node to acknowledge
	/// that every scheduled action due by then ran, or to report that a pass is still running.
	/// Past it the engine stops the actor, puts it to sleep and lists it in the namespace's
	/// lost actors. It is advertised to the node on connect, and RivetKit times a scheduled
	/// action out below it so a hung action is acknowledged as failed instead.
	///
	/// Unit is in milliseconds (default 300000, 5 minutes).
	pub alarm_ack_timeout_ms: Option<u64>,
	/// Max time since last pong before the node connection is terminated. Unit is in milliseconds.
	pub node_ping_timeout: Option<i64>,
	/// Ping interval for node updates in milliseconds.
	pub node_update_ping_interval: Option<u64>,
	/// How often each engine process writes the heartbeats and actor counts of the nodes it
	/// holds to their pool's index, in one write per pool. A node's heartbeat becomes visible to
	/// allocation up to this long after its pong, so keep it well below the 15 second
	/// allocation window. Must be greater than 0.
	///
	/// Unit is in milliseconds. Defaults to 1000.
	pub node_index_flush_interval: Option<u64>,
	/// Time a lifecycle event may spend retrying storage command deadlines before its node
	/// socket is closed for reconnection. Defaults to 120000 ms.
	pub node_event_delivery_timeout_ms: Option<u64>,
	/// Maximum age of the process-local node directory that actor allocation reads instead of
	/// listing the node index on every allocation. Must be greater than 0.
	///
	/// Unit is in milliseconds. Defaults to 1000.
	pub node_directory_cache_ms: Option<u64>,
	/// Maximum age of a node directory listing that allocation still uses while one background
	/// listing replaces it. Allocation waits for a listing only past this age. Must be at least
	/// `node_directory_cache_ms`.
	///
	/// Unit is in milliseconds. Defaults to 5000.
	pub node_directory_max_stale_ms: Option<u64>,
	/// Hashed index bucket volumes for each namespace and actor name (default 8, 1..=256).
	///
	/// This is part of the index address format. Changing it on a running cluster strands
	/// existing rows in buckets that listing and destroy no longer target, so treat it as fixed
	/// per cluster.
	pub actor_index_buckets_per_name: Option<u64>,
	/// How long an engine process trusts a namespace's cached status before it reads the
	/// namespace's volume again, in milliseconds (default 10000). Existence is cached for good.
	/// A request past it is answered from the cached status while one background read per
	/// namespace replaces it.
	pub namespace_status_ttl_ms: Option<u64>,
	/// Background namespace status reads one engine process runs at once (default 64,
	/// 1..=4096). A stale namespace that finds every slot taken is answered from its cached
	/// status and read again by a later request.
	pub namespace_status_refresh_max_concurrency: Option<usize>,
	/// Creates that may wait at once for one namespace's fork to finish (default 64). A create
	/// left out of a full list waits for its deadline and reads the namespace then.
	pub namespace_start_waiters_capacity: Option<u32>,
	/// How long a namespace fork waits for its group writes before sending them again, in
	/// milliseconds (default 15000); later attempts back off up to `namespace_job_retry_max_ms`.
	pub namespace_fork_retry_ms: Option<u64>,
	/// The longest wait between two attempts of a namespace's fork, group archive or index
	/// write, in milliseconds (default 30000).
	pub namespace_job_retry_max_ms: Option<u64>,
	/// Rows an actor listing's lazy orphan deletes may queue at once (default 1024).
	pub actor_index_reaper_max_pending: Option<usize>,
	/// Lazy orphan deletes an actor listing runs at once (default 16).
	pub actor_index_reaper_max_concurrency: Option<usize>,
	/// Stale node row deletes one reader may queue at once (default 256).
	pub node_index_reaper_max_pending: Option<usize>,
	/// Stale node row deletes one reader runs at once (default 8).
	pub node_index_reaper_max_concurrency: Option<usize>,
	/// Lifetime of a cached node record read on a routing fallback, in milliseconds
	/// (default 2000).
	pub node_record_cache_ms: Option<u64>,
	/// node records cached for routing fallbacks in one process (default 10000).
	pub node_record_cache_capacity: Option<u64>,
	/// Actor key reservations and key epochs cached in one process, each (default 100000).
	/// Reservations never change, so a cached one is kept until evicted.
	pub actor_key_cache_capacity: Option<u64>,
	/// Maximum actor index bucket pages one listing reads at once (default 32).
	pub actor_index_list_concurrency: Option<usize>,
	/// Initial wait in milliseconds before an actor that crashed while starting is woken again;
	/// the wait doubles per crash (plus up to 2000 ms random jitter). Must be greater than 0 and
	/// at most `actor_failure_retry_max_ms`. Defaults to 1000.
	pub actor_failure_retry_base_ms: Option<u64>,
	/// Maximum wait in milliseconds for the actor startup-crash retry backoff. Must be at least
	/// `actor_failure_retry_base_ms`, and `actor_failure_retry_max_ms + 2000 + actor_start_threshold`
	/// must stay below 300000 ms (the 5 minute crash-streak reset window). Defaults to 30000.
	pub actor_failure_retry_max_ms: Option<u64>,
	/// Initial wait in milliseconds before a due alarm is retried when no node in its pool is
	/// connected; the wait doubles per retry. Must be greater than 0 and at most
	/// `alarm_no_node_retry_max_ms`. Defaults to 1000.
	pub alarm_no_node_retry_base_ms: Option<u64>,
	/// Maximum wait in milliseconds before a due alarm is retried when no node in its pool is
	/// connected. Must be at least `alarm_no_node_retry_base_ms`. Defaults to 30000.
	pub alarm_no_node_retry_max_ms: Option<u64>,
	/// Wait in milliseconds before an unacknowledged stop command is sent to the actor's node
	/// again. Must be greater than 0 and should stay below `actor_stop_threshold`. Defaults to
	/// 5000.
	pub actor_stop_resend_ms: Option<u64>,
	/// Initial wait in milliseconds before retrying a failed actor lifecycle side effect (such as
	/// a node command or index update); the wait doubles per failure. Must be greater than 0 and
	/// at most `actor_effect_backoff_max_ms`. Defaults to 250.
	pub actor_effect_backoff_base_ms: Option<u64>,
	/// Maximum wait in milliseconds before retrying a failed actor lifecycle side effect. Must be
	/// at least `actor_effect_backoff_base_ms`. Defaults to 30000.
	pub actor_effect_backoff_max_ms: Option<u64>,
	/// Deadline in milliseconds for choosing a node to start an actor on, further capped by the
	/// command's own deadline. Must be greater than 0. Defaults to 5000.
	pub actor_select_timeout_ms: Option<u64>,
	/// Cooldown in milliseconds after a failed namespace status refresh before the next request
	/// attempts another background refresh. Must be greater than 0. Defaults to 1000.
	pub namespace_refresh_failure_cooldown_ms: Option<u64>,
	/// Lifetime in milliseconds of a cached status for a namespace that is still being created.
	/// Must be greater than 0. Defaults to 250.
	pub namespace_creating_status_ttl_ms: Option<u64>,
	/// Fill level of a node connection queue, as a percentage of its capacity, at which the queue
	/// reports pressure and logs a warning. Must be in 1..=100. Defaults to 90.
	pub node_queue_pressure_percent: Option<u32>,
	/// Minimum interval in milliseconds between two pressure warnings for one node connection
	/// queue. Must be greater than 0. Defaults to 30000.
	pub node_queue_pressure_warn_interval_ms: Option<u64>,
	/// Duration in milliseconds that node connects for one missing pool are refused before a
	/// warning is logged. Must be greater than 0. Defaults to 60000.
	pub node_missing_pool_warn_after_ms: Option<u64>,
	/// Initial wait in milliseconds before a node-reported actor event is retried after a
	/// refusal; the wait doubles per attempt within `node_event_delivery_timeout_ms`. Must be
	/// greater than 0 and at most `node_event_retry_max_ms`. Defaults to 10.
	pub node_event_retry_base_ms: Option<u64>,
	/// Maximum wait in milliseconds for retrying delivery of a node-reported actor event after a
	/// refusal. Must be at least `node_event_retry_base_ms`. Defaults to 500.
	pub node_event_retry_max_ms: Option<u64>,
	/// Maximum time in milliseconds a shutting-down node connection waits for its close frame to
	/// be queued. Must be greater than 0 and should stay below `runtime.guard_shutdown_duration`.
	/// Defaults to 5000.
	pub node_shutdown_close_timeout_ms: Option<u64>,
	/// Maximum time in milliseconds a closing node connection waits for each gateway tunnel
	/// stream to end. Must be greater than 0. Defaults to 2000.
	pub node_tunnel_end_timeout_ms: Option<u64>,
	/// Maximum time in milliseconds a remote SQLite request retries retryable refusals from
	/// storage (such as a partition maintainer handoff or transient overload) before failing.
	/// Must be greater than 0. Defaults to 10000.
	pub sqlite_refusal_budget_ms: Option<u64>,
	/// Initial wait in milliseconds before retrying a remote SQLite request refused by storage
	/// (within `sqlite_refusal_budget_ms`); the wait doubles per refusal. Must be greater than 0
	/// and at most `sqlite_refusal_backoff_max_ms`. Defaults to 25.
	pub sqlite_refusal_backoff_base_ms: Option<u64>,
	/// Maximum wait in milliseconds between retries of a remote SQLite request refused by
	/// storage. Must be at least `sqlite_refusal_backoff_base_ms`. Defaults to 1000.
	pub sqlite_refusal_backoff_max_ms: Option<u64>,
	/// Maximum number of 4 KiB SQLite pages (requested and prefetched combined) returned in one
	/// page-protocol reply. Must be greater than 0, and `sqlite_prefetch_max_reply_pages * 4096`
	/// must not exceed `sqlite_remote_max_response_bytes`. Defaults to 1024.
	pub sqlite_prefetch_max_reply_pages: Option<u32>,
	/// Maximum prefetched SQLite page bytes one actor may have in flight at once. Requested pages
	/// are never refused for prefetch. Must be greater than 0. Defaults to 4194304 (4 MiB).
	pub sqlite_prefetch_max_actor_bytes: Option<u64>,
	/// Maximum number of 4 KiB SQLite pages prefetched ahead with the first read after a database
	/// opens. Must be greater than 0. Defaults to 512.
	pub sqlite_prefetch_max_opening_pages: Option<u32>,
	/// Duration in milliseconds the server remembers which SQLite pages it already sent a client
	/// so it does not prefetch them again. Must be greater than 0. Defaults to 30000.
	pub sqlite_prefetch_sent_ttl_ms: Option<u64>,
	/// Maximum time in milliseconds a gateway HTTP request or WebSocket stream reopen waits for
	/// its target actor to become routable before failing. Initial WebSocket upgrades are also
	/// bounded by `gateway_websocket_open_timeout_ms`. Must be greater than 0. Defaults to 45000.
	pub gateway_acquire_timeout_ms: Option<u64>,
	/// Initial wait in milliseconds before a gateway reopens a failed stream to an actor's node;
	/// the wait doubles per attempt. Must be greater than 0 and at most
	/// `gateway_stream_retry_max_ms`. Defaults to 50.
	pub gateway_stream_retry_base_ms: Option<u64>,
	/// Maximum wait in milliseconds before a gateway retries reopening a failed stream to an
	/// actor's node. Must be at least `gateway_stream_retry_base_ms`. Defaults to 500.
	pub gateway_stream_retry_max_ms: Option<u64>,
	/// Initial wait in milliseconds before a gateway retries a refused request within the retry
	/// budget; the wait doubles per retry. Must be greater than 0 and at most
	/// `gateway_retry_backoff_max_ms`. Defaults to 25.
	pub gateway_retry_backoff_base_ms: Option<u64>,
	/// Maximum wait in milliseconds between gateway retries of a refused request within the retry
	/// budget. Must be at least `gateway_retry_backoff_base_ms`. Defaults to 1000.
	pub gateway_retry_backoff_max_ms: Option<u64>,
	/// Maximum retries a gateway makes for one request refused due to overload, an interrupted
	/// read, or an in-progress legacy move before returning the refusal to the client. Set to 0
	/// to disable these retries (unresolved worker-route retries remain bounded by the gateway
	/// retry budget and request deadline). Defaults to 4.
	pub gateway_retry_max_per_request: Option<u32>,
}

impl Pegboard {
	/// Legacy: whether the config sets the deprecated `pegboard.actor_lost_threshold`, which the
	/// engine ignores.
	#[allow(
		deprecated,
		reason = "reading the deprecated field is how its warning is raised"
	)]
	pub fn legacy_sets_actor_lost_threshold(&self) -> bool {
		self.legacy_actor_lost_threshold.is_some()
	}

	pub fn validate(&self) -> Result<()> {
		if self.actor_start_threshold() == 0 {
			bail!("pegboard.actor_start_threshold must be greater than 0");
		}
		if self.actor_stop_threshold() == 0 {
			bail!("pegboard.actor_stop_threshold must be greater than 0");
		}
		if !(1_000..=3_600_000).contains(&self.alarm_ack_timeout_ms()) {
			bail!("pegboard.alarm_ack_timeout_ms must be in 1000..=3600000");
		}
		if !(1..self.node_lost_threshold()).contains(&self.node_update_ping_interval()) {
			bail!(
				"pegboard.node_update_ping_interval must be positive and less than pegboard.node_lost_threshold"
			);
		}
		if self.node_ping_timeout.is_some_and(|ms| ms <= 0) {
			bail!("pegboard.node_ping_timeout must be greater than 0");
		}

		if !(1..self.node_lost_threshold()).contains(&self.node_index_flush_interval()) {
			bail!(
				"pegboard.node_index_flush_interval must be positive and less than pegboard.node_lost_threshold"
			);
		}

		if self.node_directory_max_stale_ms() < self.node_directory_cache_ms() {
			bail!(
				"pegboard.node_directory_max_stale_ms must be at least pegboard.node_directory_cache_ms"
			);
		}

		if !(1..=256).contains(&self.actor_index_buckets_per_name()) {
			bail!("pegboard.actor_index_buckets_per_name must be in 1..=256");
		}
		if !(1..=4096).contains(&self.namespace_status_refresh_max_concurrency()) {
			bail!("pegboard.namespace_status_refresh_max_concurrency must be in 1..=4096");
		}
		if !(1..=1024).contains(&self.namespace_start_waiters_capacity()) {
			bail!("pegboard.namespace_start_waiters_capacity must be in 1..=1024");
		}
		if !(1..=256).contains(&self.sqlite_remote_worker_threads()) {
			bail!("pegboard.sqlite_remote_worker_threads must be in 1..=256");
		}

		for (key, capacity) in [
			(
				"node_actor_handles_capacity",
				self.node_actor_handles_capacity(),
			),
			(
				"node_socket_queue_capacity",
				self.node_socket_queue_capacity(),
			),
			(
				"node_tunnel_queue_capacity",
				self.node_tunnel_queue_capacity(),
			),
			("node_actor_lane_capacity", self.node_actor_lane_capacity()),
			(
				"node_actor_inbound_capacity",
				self.node_actor_inbound_capacity(),
			),
			(
				"node_missing_pools_capacity",
				self.node_missing_pools_capacity(),
			),
		] {
			if !(1..=65_536).contains(&capacity) {
				bail!("pegboard.{key} must be in 1..=65536");
			}
		}

		if !(1..=1024).contains(&self.actor_start_waiters_capacity()) {
			bail!("pegboard.actor_start_waiters_capacity must be in 1..=1024");
		}
		if !(1..=1_048_576).contains(&self.gateway_start_waits_capacity()) {
			bail!("pegboard.gateway_start_waits_capacity must be in 1..=1048576");
		}
		if self.gateway_route_handles_capacity() > 65_536 {
			bail!("pegboard.gateway_route_handles_capacity must be in 0..=65536");
		}
		if !(1_000..=3_600_000).contains(&self.gateway_route_handle_idle_ms()) {
			bail!("pegboard.gateway_route_handle_idle_ms must be in 1000..=3600000");
		}
		if !(1..=256).contains(&self.gateway_route_handle_open_concurrency()) {
			bail!("pegboard.gateway_route_handle_open_concurrency must be in 1..=256");
		}
		if self.gateway_retry_budget_percent() > 100 {
			bail!("pegboard.gateway_retry_budget_percent must be in 0..=100");
		}
		if self.gateway_retry_budget_max_tokens() > 100_000 {
			bail!("pegboard.gateway_retry_budget_max_tokens must be in 0..=100000");
		}
		if !(1..=100_000).contains(&self.node_connect_admissions_per_second()) {
			bail!("pegboard.node_connect_admissions_per_second must be in 1..=100000");
		}
		if !(1..=1_000_000).contains(&self.node_connect_admission_burst()) {
			bail!("pegboard.node_connect_admission_burst must be in 1..=1000000");
		}
		if !(100..=5_000).contains(&self.node_connect_retry_after_ms()) {
			bail!("pegboard.node_connect_retry_after_ms must be in 100..=5000");
		}
		if !(1_000..=45_000).contains(&self.gateway_websocket_open_timeout_ms()) {
			bail!("pegboard.gateway_websocket_open_timeout_ms must be in 1000..=45000");
		}
		for (key, value) in [
			(
				"actor_start_notice_timeout_ms",
				self.actor_start_notice_timeout_ms(),
			),
			(
				"gateway_start_poll_after_ms",
				self.gateway_start_poll_after_ms(),
			),
			(
				"gateway_start_poll_interval_ms",
				self.gateway_start_poll_interval_ms(),
			),
		] {
			if !(100..=30_000).contains(&value) {
				bail!("pegboard.{key} must be in 100..=30000");
			}
		}

		ensure_positive_opt(
			"pegboard",
			&[
				(
					"node_event_delivery_timeout_ms",
					self.node_event_delivery_timeout_ms,
				),
				("node_directory_cache_ms", self.node_directory_cache_ms),
				("node_record_cache_ms", self.node_record_cache_ms),
				(
					"node_record_cache_capacity",
					self.node_record_cache_capacity,
				),
				("actor_key_cache_capacity", self.actor_key_cache_capacity),
				("namespace_status_ttl_ms", self.namespace_status_ttl_ms),
				("namespace_fork_retry_ms", self.namespace_fork_retry_ms),
				(
					"namespace_job_retry_max_ms",
					self.namespace_job_retry_max_ms,
				),
				(
					"actor_failure_retry_base_ms",
					self.actor_failure_retry_base_ms,
				),
				(
					"actor_failure_retry_max_ms",
					self.actor_failure_retry_max_ms,
				),
				(
					"alarm_no_node_retry_base_ms",
					self.alarm_no_node_retry_base_ms,
				),
				(
					"alarm_no_node_retry_max_ms",
					self.alarm_no_node_retry_max_ms,
				),
				("actor_stop_resend_ms", self.actor_stop_resend_ms),
				(
					"actor_effect_backoff_base_ms",
					self.actor_effect_backoff_base_ms,
				),
				(
					"actor_effect_backoff_max_ms",
					self.actor_effect_backoff_max_ms,
				),
				("actor_select_timeout_ms", self.actor_select_timeout_ms),
				(
					"namespace_refresh_failure_cooldown_ms",
					self.namespace_refresh_failure_cooldown_ms,
				),
				(
					"namespace_creating_status_ttl_ms",
					self.namespace_creating_status_ttl_ms,
				),
				(
					"node_queue_pressure_warn_interval_ms",
					self.node_queue_pressure_warn_interval_ms,
				),
				(
					"node_missing_pool_warn_after_ms",
					self.node_missing_pool_warn_after_ms,
				),
				("node_event_retry_base_ms", self.node_event_retry_base_ms),
				("node_event_retry_max_ms", self.node_event_retry_max_ms),
				(
					"node_shutdown_close_timeout_ms",
					self.node_shutdown_close_timeout_ms,
				),
				(
					"node_tunnel_end_timeout_ms",
					self.node_tunnel_end_timeout_ms,
				),
				("sqlite_refusal_budget_ms", self.sqlite_refusal_budget_ms),
				(
					"sqlite_refusal_backoff_base_ms",
					self.sqlite_refusal_backoff_base_ms,
				),
				(
					"sqlite_refusal_backoff_max_ms",
					self.sqlite_refusal_backoff_max_ms,
				),
				(
					"sqlite_prefetch_max_actor_bytes",
					self.sqlite_prefetch_max_actor_bytes,
				),
				(
					"sqlite_prefetch_sent_ttl_ms",
					self.sqlite_prefetch_sent_ttl_ms,
				),
				(
					"gateway_acquire_timeout_ms",
					self.gateway_acquire_timeout_ms,
				),
				(
					"gateway_stream_retry_base_ms",
					self.gateway_stream_retry_base_ms,
				),
				(
					"gateway_stream_retry_max_ms",
					self.gateway_stream_retry_max_ms,
				),
				(
					"gateway_retry_backoff_base_ms",
					self.gateway_retry_backoff_base_ms,
				),
				(
					"gateway_retry_backoff_max_ms",
					self.gateway_retry_backoff_max_ms,
				),
			],
		)?;
		ensure_positive_opt(
			"pegboard",
			&[
				(
					"sqlite_prefetch_max_reply_pages",
					self.sqlite_prefetch_max_reply_pages,
				),
				(
					"sqlite_prefetch_max_opening_pages",
					self.sqlite_prefetch_max_opening_pages,
				),
			],
		)?;
		ensure_positive_opt(
			"pegboard",
			&[
				(
					"actor_index_reaper_max_pending",
					self.actor_index_reaper_max_pending,
				),
				(
					"actor_index_reaper_max_concurrency",
					self.actor_index_reaper_max_concurrency,
				),
				(
					"node_index_reaper_max_pending",
					self.node_index_reaper_max_pending,
				),
				(
					"node_index_reaper_max_concurrency",
					self.node_index_reaper_max_concurrency,
				),
				(
					"actor_index_list_concurrency",
					self.actor_index_list_concurrency,
				),
				("sqlite_sessions", self.sqlite_sessions),
			],
		)?;
		if !(1..=100).contains(&self.node_queue_pressure_percent()) {
			bail!("pegboard.node_queue_pressure_percent must be in 1..=100");
		}
		ensure_min_le_max(
			"pegboard",
			&[
				(
					"actor_failure_retry_base_ms",
					self.actor_failure_retry_base_ms(),
					"actor_failure_retry_max_ms",
					self.actor_failure_retry_max_ms(),
				),
				(
					"alarm_no_node_retry_base_ms",
					self.alarm_no_node_retry_base_ms(),
					"alarm_no_node_retry_max_ms",
					self.alarm_no_node_retry_max_ms(),
				),
				(
					"actor_effect_backoff_base_ms",
					self.actor_effect_backoff_base_ms(),
					"actor_effect_backoff_max_ms",
					self.actor_effect_backoff_max_ms(),
				),
				(
					"node_event_retry_base_ms",
					self.node_event_retry_base_ms(),
					"node_event_retry_max_ms",
					self.node_event_retry_max_ms(),
				),
				(
					"sqlite_refusal_backoff_base_ms",
					self.sqlite_refusal_backoff_base_ms(),
					"sqlite_refusal_backoff_max_ms",
					self.sqlite_refusal_backoff_max_ms(),
				),
				(
					"gateway_stream_retry_base_ms",
					self.gateway_stream_retry_base_ms(),
					"gateway_stream_retry_max_ms",
					self.gateway_stream_retry_max_ms(),
				),
				(
					"gateway_retry_backoff_base_ms",
					self.gateway_retry_backoff_base_ms(),
					"gateway_retry_backoff_max_ms",
					self.gateway_retry_backoff_max_ms(),
				),
			],
		)?;
		let failure_retry_round_ms = self
			.actor_failure_retry_max_ms()
			.saturating_add(ACTOR_FAILURE_RETRY_JITTER_MS)
			.saturating_add(self.actor_start_threshold());
		if failure_retry_round_ms >= ACTOR_FAILURE_RETRY_RESET_MS {
			bail!(
				"pegboard.actor_failure_retry_max_ms ({}) + {ACTOR_FAILURE_RETRY_JITTER_MS} ms jitter + pegboard.actor_start_threshold ({}) must stay below the {ACTOR_FAILURE_RETRY_RESET_MS} ms crash streak reset",
				self.actor_failure_retry_max_ms(),
				self.actor_start_threshold(),
			);
		}
		// Checked only when set, so a config that lowers the response cap alone keeps loading.
		if let Some(pages) = self.sqlite_prefetch_max_reply_pages
			&& u64::from(pages).saturating_mul(SQLITE_PAGE_BYTES)
				> self.sqlite_remote_max_response_bytes() as u64
		{
			bail!(
				"pegboard.sqlite_prefetch_max_reply_pages of {SQLITE_PAGE_BYTES} byte pages must fit in pegboard.sqlite_remote_max_response_bytes"
			);
		}

		self.command_concurrency.validate()?;
		self.backfill.validate()?;

		Ok(())
	}

	pub fn actor_index_buckets_per_name(&self) -> u64 {
		self.actor_index_buckets_per_name.unwrap_or(8)
	}

	pub fn namespace_status_ttl_ms(&self) -> u64 {
		self.namespace_status_ttl_ms.unwrap_or(10_000)
	}

	pub fn namespace_status_refresh_max_concurrency(&self) -> usize {
		self.namespace_status_refresh_max_concurrency.unwrap_or(64)
	}

	pub fn namespace_start_waiters_capacity(&self) -> u32 {
		self.namespace_start_waiters_capacity.unwrap_or(64)
	}

	pub fn namespace_fork_retry_ms(&self) -> u64 {
		self.namespace_fork_retry_ms.unwrap_or(15_000)
	}

	pub fn namespace_job_retry_max_ms(&self) -> u64 {
		self.namespace_job_retry_max_ms.unwrap_or(30_000)
	}

	pub fn node_record_cache_ms(&self) -> u64 {
		self.node_record_cache_ms.unwrap_or(2_000)
	}

	pub fn node_record_cache_capacity(&self) -> u64 {
		self.node_record_cache_capacity.unwrap_or(10_000)
	}

	pub fn actor_key_cache_capacity(&self) -> u64 {
		self.actor_key_cache_capacity.unwrap_or(100_000)
	}

	pub fn node_index_reaper_max_pending(&self) -> usize {
		self.node_index_reaper_max_pending.unwrap_or(256)
	}

	pub fn node_index_reaper_max_concurrency(&self) -> usize {
		self.node_index_reaper_max_concurrency.unwrap_or(8)
	}

	pub fn actor_index_reaper_max_pending(&self) -> usize {
		self.actor_index_reaper_max_pending.unwrap_or(1024)
	}

	pub fn actor_index_reaper_max_concurrency(&self) -> usize {
		self.actor_index_reaper_max_concurrency.unwrap_or(16)
	}

	pub fn actor_failure_retry_base_ms(&self) -> u64 {
		self.actor_failure_retry_base_ms.unwrap_or(1_000)
	}

	pub fn actor_failure_retry_max_ms(&self) -> u64 {
		self.actor_failure_retry_max_ms.unwrap_or(30_000)
	}

	pub fn alarm_no_node_retry_base_ms(&self) -> u64 {
		self.alarm_no_node_retry_base_ms.unwrap_or(1_000)
	}

	pub fn alarm_no_node_retry_max_ms(&self) -> u64 {
		self.alarm_no_node_retry_max_ms.unwrap_or(30_000)
	}

	pub fn actor_stop_resend_ms(&self) -> u64 {
		self.actor_stop_resend_ms.unwrap_or(5_000)
	}

	pub fn actor_effect_backoff_base_ms(&self) -> u64 {
		self.actor_effect_backoff_base_ms
			.unwrap_or(DEFAULT_ACTOR_EFFECT_BACKOFF_BASE_MS)
	}

	pub fn actor_effect_backoff_max_ms(&self) -> u64 {
		self.actor_effect_backoff_max_ms
			.unwrap_or(DEFAULT_ACTOR_EFFECT_BACKOFF_MAX_MS)
	}

	pub fn actor_select_timeout_ms(&self) -> u64 {
		self.actor_select_timeout_ms.unwrap_or(5_000)
	}

	pub fn namespace_refresh_failure_cooldown_ms(&self) -> u64 {
		self.namespace_refresh_failure_cooldown_ms.unwrap_or(1_000)
	}

	pub fn namespace_creating_status_ttl_ms(&self) -> u64 {
		self.namespace_creating_status_ttl_ms.unwrap_or(250)
	}

	pub fn node_queue_pressure_percent(&self) -> u32 {
		self.node_queue_pressure_percent.unwrap_or(90)
	}

	pub fn node_queue_pressure_warn_interval_ms(&self) -> u64 {
		self.node_queue_pressure_warn_interval_ms.unwrap_or(30_000)
	}

	pub fn node_missing_pool_warn_after_ms(&self) -> u64 {
		self.node_missing_pool_warn_after_ms.unwrap_or(60_000)
	}

	pub fn node_event_retry_base_ms(&self) -> u64 {
		self.node_event_retry_base_ms.unwrap_or(10)
	}

	pub fn node_event_retry_max_ms(&self) -> u64 {
		self.node_event_retry_max_ms.unwrap_or(500)
	}

	pub fn node_shutdown_close_timeout_ms(&self) -> u64 {
		self.node_shutdown_close_timeout_ms.unwrap_or(5_000)
	}

	pub fn node_tunnel_end_timeout_ms(&self) -> u64 {
		self.node_tunnel_end_timeout_ms.unwrap_or(2_000)
	}

	pub fn sqlite_refusal_budget_ms(&self) -> u64 {
		self.sqlite_refusal_budget_ms.unwrap_or(10_000)
	}

	pub fn sqlite_refusal_backoff_base_ms(&self) -> u64 {
		self.sqlite_refusal_backoff_base_ms.unwrap_or(25)
	}

	pub fn sqlite_refusal_backoff_max_ms(&self) -> u64 {
		self.sqlite_refusal_backoff_max_ms.unwrap_or(1_000)
	}

	/// Configured reply page cap, or `None` to keep `sqlite-prefetch`'s default (1024).
	pub fn sqlite_prefetch_max_reply_pages(&self) -> Option<u32> {
		self.sqlite_prefetch_max_reply_pages
	}

	/// Configured per-actor prefetch byte budget, or `None` to keep `sqlite-prefetch`'s default (4 MiB).
	pub fn sqlite_prefetch_max_actor_bytes(&self) -> Option<u64> {
		self.sqlite_prefetch_max_actor_bytes
	}

	/// Configured opening-read prefetch pages, or `None` to keep `sqlite-prefetch`'s default (512).
	pub fn sqlite_prefetch_max_opening_pages(&self) -> Option<u32> {
		self.sqlite_prefetch_max_opening_pages
	}

	/// Configured prefetch sent-page TTL, or `None` to keep `sqlite-prefetch`'s default (30 s).
	pub fn sqlite_prefetch_sent_ttl_ms(&self) -> Option<u64> {
		self.sqlite_prefetch_sent_ttl_ms
	}

	pub fn gateway_acquire_timeout_ms(&self) -> u64 {
		self.gateway_acquire_timeout_ms.unwrap_or(45_000)
	}

	pub fn gateway_stream_retry_base_ms(&self) -> u64 {
		self.gateway_stream_retry_base_ms.unwrap_or(50)
	}

	pub fn gateway_stream_retry_max_ms(&self) -> u64 {
		self.gateway_stream_retry_max_ms.unwrap_or(500)
	}

	pub fn gateway_retry_backoff_base_ms(&self) -> u64 {
		self.gateway_retry_backoff_base_ms.unwrap_or(25)
	}

	pub fn gateway_retry_backoff_max_ms(&self) -> u64 {
		self.gateway_retry_backoff_max_ms.unwrap_or(1_000)
	}

	pub fn gateway_retry_max_per_request(&self) -> u32 {
		self.gateway_retry_max_per_request.unwrap_or(4)
	}

	pub fn actor_index_list_concurrency(&self) -> usize {
		self.actor_index_list_concurrency.unwrap_or(32)
	}

	pub fn node_socket_queue_capacity(&self) -> usize {
		self.node_socket_queue_capacity.unwrap_or(128)
	}

	pub fn node_tunnel_queue_capacity(&self) -> usize {
		self.node_tunnel_queue_capacity.unwrap_or(128)
	}

	pub fn node_actor_lane_capacity(&self) -> usize {
		self.node_actor_lane_capacity.unwrap_or(128)
	}

	pub fn node_actor_inbound_capacity(&self) -> usize {
		self.node_actor_inbound_capacity.unwrap_or(128)
	}

	pub fn node_actor_handles_capacity(&self) -> usize {
		self.node_actor_handles_capacity.unwrap_or(16_384)
	}

	pub fn node_start_wait_ms(&self) -> u64 {
		self.node_start_wait_ms.unwrap_or(1_000)
	}

	pub fn actor_start_waiters_capacity(&self) -> u32 {
		self.actor_start_waiters_capacity.unwrap_or(64)
	}

	pub fn actor_start_notice_timeout_ms(&self) -> u64 {
		self.actor_start_notice_timeout_ms.unwrap_or(2_000)
	}

	pub fn gateway_route_handles_capacity(&self) -> usize {
		self.gateway_route_handles_capacity.unwrap_or(1_024)
	}

	pub fn gateway_route_handle_idle_ms(&self) -> u64 {
		self.gateway_route_handle_idle_ms.unwrap_or(60_000)
	}

	pub fn gateway_route_handle_open_concurrency(&self) -> usize {
		self.gateway_route_handle_open_concurrency.unwrap_or(16)
	}

	pub fn gateway_websocket_open_timeout_ms(&self) -> u64 {
		self.gateway_websocket_open_timeout_ms.unwrap_or(15_000)
	}

	pub fn gateway_start_poll_after_ms(&self) -> u64 {
		self.gateway_start_poll_after_ms.unwrap_or(2_000)
	}

	pub fn gateway_start_poll_interval_ms(&self) -> u64 {
		self.gateway_start_poll_interval_ms.unwrap_or(2_000)
	}

	pub fn gateway_start_waits_capacity(&self) -> usize {
		self.gateway_start_waits_capacity.unwrap_or(65_536)
	}

	pub fn gateway_retry_budget_percent(&self) -> u32 {
		self.gateway_retry_budget_percent.unwrap_or(10)
	}

	pub fn gateway_retry_budget_max_tokens(&self) -> u32 {
		self.gateway_retry_budget_max_tokens.unwrap_or(100)
	}

	pub fn node_connect_admissions_per_second(&self) -> u32 {
		self.node_connect_admissions_per_second.unwrap_or(200)
	}

	pub fn node_connect_admission_burst(&self) -> u32 {
		self.node_connect_admission_burst.unwrap_or(400)
	}

	pub fn node_connect_retry_after_ms(&self) -> u64 {
		self.node_connect_retry_after_ms.unwrap_or(1_000)
	}

	pub fn node_missing_pools_capacity(&self) -> usize {
		self.node_missing_pools_capacity.unwrap_or(1024)
	}

	pub fn sqlite_sessions(&self) -> usize {
		self.sqlite_sessions.unwrap_or(4_000)
	}

	pub fn sqlite_server_prefetch(&self) -> bool {
		self.sqlite_server_prefetch.unwrap_or(true)
	}

	pub fn sqlite_remote_idle_ms(&self) -> u64 {
		self.sqlite_remote_idle_ms.unwrap_or(30_000)
	}

	pub fn sqlite_remote_worker_threads(&self) -> usize {
		self.sqlite_remote_worker_threads.unwrap_or(4)
	}

	pub fn sqlite_remote_max_response_bytes(&self) -> usize {
		self.sqlite_remote_max_response_bytes
			.unwrap_or(24 * 1024 * 1024)
			.clamp(1, 64 * 1024 * 1024)
	}

	pub fn node_event_delivery_timeout_ms(&self) -> u64 {
		self.node_event_delivery_timeout_ms.unwrap_or(120_000)
	}

	pub fn node_directory_cache_ms(&self) -> u64 {
		self.node_directory_cache_ms.unwrap_or(1_000)
	}

	pub fn node_directory_max_stale_ms(&self) -> u64 {
		self.node_directory_max_stale_ms.unwrap_or(5_000)
	}

	pub fn node_lost_threshold(&self) -> u64 {
		self.node_lost_threshold.unwrap_or(40_000)
	}

	pub fn actor_start_threshold(&self) -> u64 {
		self.actor_start_threshold.unwrap_or(30_000)
	}

	pub fn actor_stop_threshold(&self) -> u64 {
		self.actor_stop_threshold.unwrap_or(30_000)
	}

	/// How long the engine waits after an actor's alarm fired for the node to acknowledge that
	/// every scheduled action due by then ran, or to report progress.
	pub fn alarm_ack_timeout_ms(&self) -> u64 {
		self.alarm_ack_timeout_ms.unwrap_or(300_000)
	}

	pub fn node_ping_timeout(&self) -> i64 {
		self.node_ping_timeout.unwrap_or(15_000)
	}

	pub fn node_index_flush_interval(&self) -> u64 {
		self.node_index_flush_interval.unwrap_or(1_000)
	}

	pub fn node_update_ping_interval(&self) -> u64 {
		self.node_update_ping_interval
			.unwrap_or_else(|| (self.node_lost_threshold() / 2).clamp(1, 3_000))
	}
}

/// Legacy: the backfill that moves a namespace's actors from before volume groups into its group.
#[derive(Debug, Serialize, Deserialize, Clone, Default, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LegacyBackfill {
	/// How long after a namespace moves into its group its backfill waits before starting, and
	/// between two checks of the fleet while older binaries run, in milliseconds (default 600000,
	/// 10 minutes). The backfill starts only once every storage worker reads namespace volumes,
	/// and stateless workers are never listed, so this wait is what lets a rolling upgrade of the
	/// stateless workers finish first. A stateless worker from before groups that still runs
	/// after it can serve a moved actor's old copy, whose writes are then lost. The legacy
	/// namespace row pass waits the same delay between its two fleet checks before moving the
	/// catalog's legacy namespace rows. The wait is a persisted timer, so a lowered delay applies
	/// only after the timer armed under the previous delay fires.
	pub start_delay_ms: Option<u64>,
	/// Actors one backfill page moves, one after another (default 16, 1..=256).
	pub page_size: Option<u32>,
	/// How long one backfill page may run before it is sent again, in milliseconds (default
	/// 120000). A page starts no new move after half of this, stops a move that runs past three
	/// quarters of it, and is aborted at its end. A shorter value is raised so that half of it
	/// covers an actor's stop deadline, the longer of `actor_stop_threshold` and
	/// `node_lost_threshold` plus 5 seconds, with 15 seconds to spare.
	pub page_timeout_ms: Option<u64>,
	/// Sends of one backfill page that may fail at the same actor before the backfill gives up
	/// on that actor, records it as skipped and moves on (default 10). A namespace with a
	/// skipped actor still finishes its backfill, and refuses forks and archives until an
	/// operator resolves it.
	pub max_actor_attempts: Option<u32>,
	/// Actor names one process remembers having recorded for the backfill after a legacy
	/// fallback read, so each is written once (default 100000). Past it, reads record no new
	/// names and count each name they skip in `pegboard_backfill_name_records_skipped_total`; the
	/// backfill then finds those names only in the namespace's node records.
	pub recorded_names_capacity: Option<usize>,
	/// Name record writes one process runs at once in the background, off the request path
	/// (default 64). A read that finds every slot taken records nothing, counts the skip, and
	/// leaves the name for a later read to record.
	pub name_record_writes_in_flight: Option<usize>,
	/// Actors one namespace's running backfill may give up on (default 1000, 1..=1000). Every
	/// page carries the list, and a finished backfill lists them all so each stays reachable.
	/// At the cap, a page that reaches `max_actor_attempts` fails and is sent again after
	/// `page_timeout_ms` instead of giving up on another actor, logging an error and counting
	/// `pegboard_backfill_give_ups_refused_total`, so the backfill waits for an operator.
	pub max_skipped: Option<usize>,
	/// Poll interval in milliseconds used by a legacy backfill move while waiting for an actor to
	/// stop, initialize, or finish destroying, and the base wait for `claim_retry_max_ms`. Must
	/// be greater than 0 and at most `claim_retry_max_ms`. Defaults to 250.
	pub move_poll_interval_ms: Option<u64>,
	/// Maximum wait in milliseconds of the doubling backoff (starting from `move_poll_interval_ms`,
	/// and further capped at `page_timeout_ms / 16`) when a legacy backfill move retries claiming
	/// an old actor's database or re-sending sleep to a still-running old actor. Must be greater
	/// than 0 and at least `move_poll_interval_ms`. Defaults to 5000.
	pub claim_retry_max_ms: Option<u64>,
}

impl LegacyBackfill {
	pub fn validate(&self) -> Result<()> {
		if self.start_delay_ms == Some(0) {
			bail!("pegboard.backfill.start_delay_ms must be greater than 0");
		}
		if !(1..=256).contains(&self.page_size()) {
			bail!("pegboard.backfill.page_size must be in 1..=256");
		}
		if !(1_000..=3_600_000).contains(&self.page_timeout_ms()) {
			bail!("pegboard.backfill.page_timeout_ms must be in 1000..=3600000");
		}
		if self.max_actor_attempts() == 0 {
			bail!("pegboard.backfill.max_actor_attempts must be greater than 0");
		}
		if self.recorded_names_capacity() == 0 {
			bail!("pegboard.backfill.recorded_names_capacity must be greater than 0");
		}
		if self.name_record_writes_in_flight() == 0 {
			bail!("pegboard.backfill.name_record_writes_in_flight must be greater than 0");
		}
		if !(1..=1_000).contains(&self.max_skipped()) {
			bail!(
				"pegboard.backfill.max_skipped must be in 1..=1000, the most skipped actors a finished backfill lists"
			);
		}
		ensure_positive_opt(
			"pegboard.backfill",
			&[
				("move_poll_interval_ms", self.move_poll_interval_ms),
				("claim_retry_max_ms", self.claim_retry_max_ms),
			],
		)?;
		ensure_min_le_max(
			"pegboard.backfill",
			&[(
				"move_poll_interval_ms",
				self.move_poll_interval_ms(),
				"claim_retry_max_ms",
				self.claim_retry_max_ms(),
			)],
		)?;
		Ok(())
	}

	pub fn start_delay_ms(&self) -> u64 {
		self.start_delay_ms.unwrap_or(600_000)
	}

	pub fn page_size(&self) -> u32 {
		self.page_size.unwrap_or(16)
	}

	pub fn page_timeout_ms(&self) -> u64 {
		self.page_timeout_ms.unwrap_or(120_000)
	}

	pub fn max_actor_attempts(&self) -> u32 {
		self.max_actor_attempts.unwrap_or(10)
	}

	pub fn recorded_names_capacity(&self) -> usize {
		self.recorded_names_capacity.unwrap_or(100_000)
	}

	pub fn name_record_writes_in_flight(&self) -> usize {
		self.name_record_writes_in_flight.unwrap_or(64)
	}

	pub fn max_skipped(&self) -> usize {
		self.max_skipped.unwrap_or(1_000)
	}

	pub fn move_poll_interval_ms(&self) -> u64 {
		self.move_poll_interval_ms.unwrap_or(250)
	}

	pub fn claim_retry_max_ms(&self) -> u64 {
		self.claim_retry_max_ms.unwrap_or(5_000)
	}
}

/// Maximum simultaneous handlers per pegboard command class on one storage worker. Each value is
/// further capped by `storage.kv_commands.max_inflight_commands`.
#[derive(Debug, Serialize, Deserialize, Clone, Default, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CommandConcurrency {
	/// Actor state machine events, including node lifecycle reports. Defaults to 256.
	pub actor_event: Option<usize>,
	/// Actor record reads by the gateway, the API and storage fencing. Defaults to 256.
	pub actor_read: Option<usize>,
	/// Actor creation. Defaults to 256.
	pub actor: Option<usize>,
	/// Index inserts, deletes and listings, including the namespace index's writes and
	/// listings, the namespace pool catalog's writes and listings, and pool administration.
	/// Defaults to 256.
	pub index: Option<usize>,
}

impl CommandConcurrency {
	pub fn validate(&self) -> Result<()> {
		ensure_positive_opt(
			"pegboard.command_concurrency",
			&[
				("actor_event", self.actor_event),
				("actor_read", self.actor_read),
				("actor", self.actor),
				("index", self.index),
			],
		)
	}

	pub fn actor_event(&self) -> usize {
		self.actor_event.unwrap_or(256)
	}

	pub fn actor_read(&self) -> usize {
		self.actor_read.unwrap_or(256)
	}

	pub fn actor(&self) -> usize {
		self.actor.unwrap_or(256)
	}

	pub fn index(&self) -> usize {
		self.index.unwrap_or(256)
	}
}
