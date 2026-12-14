use anyhow::{Result, bail};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize, Clone, Default, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Pegboard {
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
	#[serde(rename = "node_socket_queue_capacity")]
	pub envoy_socket_queue_capacity: Option<usize>,
	/// Messages queued toward one gateway tunnel stream on a node connection (default 128,
	/// 1..=65536).
	#[serde(rename = "node_tunnel_queue_capacity")]
	pub envoy_tunnel_queue_capacity: Option<usize>,
	/// Commands and tunnel messages queued toward one actor on a node connection (default 128,
	/// 1..=65536).
	#[serde(rename = "node_actor_lane_capacity")]
	pub envoy_actor_lane_capacity: Option<usize>,
	/// Events, KV and SQLite requests queued from one actor on a node connection (default 128,
	/// 1..=65536).
	#[serde(rename = "node_actor_inbound_capacity")]
	pub envoy_actor_inbound_capacity: Option<usize>,
	/// Retained actor handles per node connection (default 16384, 1..=65536).
	#[serde(rename = "node_actor_handles_capacity")]
	pub envoy_actor_handles_capacity: Option<usize>,
	/// Longest time a node connection holds a gateway request for an actor generation whose
	/// start command it has not forwarded yet, in milliseconds (default 1000). A gateway sends a
	/// request right behind the start, so this keeps the request from reaching the node first.
	/// When it runs out the request is forwarded anyway, and the node refuses it as not found.
	#[serde(rename = "node_start_wait_ms")]
	pub envoy_start_wait_ms: Option<u64>,
	/// Pool names one process tracks while it refuses node connects because the pool does not
	/// exist (default 1024, 1..=65536). Refusals of one name that persist for a minute log one
	/// warning; when full, a new name is not tracked until a tracked one stops being refused.
	#[serde(rename = "node_missing_pools_capacity")]
	pub envoy_missing_pools_capacity: Option<usize>,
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
	/// parked on the actor's envoy connection (default 1024, 0..=65536). Parked streams count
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
	#[serde(rename = "node_connect_admissions_per_second")]
	pub envoy_connect_admissions_per_second: Option<u32>,
	/// node connects one process can admit in a burst; the budget starts full (default 400,
	/// 1..=1000000).
	#[serde(rename = "node_connect_admission_burst")]
	pub envoy_connect_admission_burst: Option<u32>,
	/// Retry hint sent with a shed node connect. The node waits between one and two hints, so
	/// shed connects return spread out, and caps the hint at 5 s so a shed node still retries
	/// well inside the lost threshold. The same hint goes with a connect refused because storage
	/// could not register the node yet. Unit is in milliseconds (default 1000, 100..=5000).
	#[serde(rename = "node_connect_retry_after_ms")]
	pub envoy_connect_retry_after_ms: Option<u64>,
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

	// === Envoy Settings ===
	/// How long a disconnected node keeps its actors before stopping them, advertised to the
	/// node on connect. The engine waits as long after a connection closes before it judges the
	/// node's actors lost, so both sides agree. It must leave a node time to reconnect after an
	/// engine restart, or that restart stops every actor: the node waits at most 4 seconds between
	/// attempts, or up to 10 seconds when the engine sheds its connect, and never longer than half
	/// this threshold.
	///
	/// Unit is in milliseconds (default 40000).
	#[serde(rename = "node_lost_threshold")]
	pub envoy_lost_threshold: Option<u64>,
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
	#[serde(rename = "node_ping_timeout")]
	pub envoy_ping_timeout: Option<i64>,
	/// Ping interval for node updates in milliseconds.
	#[serde(rename = "node_update_ping_interval")]
	pub envoy_update_ping_interval: Option<u64>,
	/// How often each engine process writes the heartbeats and actor counts of the nodes it
	/// holds to their pool's index, in one write per pool. A node's heartbeat becomes visible to
	/// allocation up to this long after its pong, so keep it well below the 15 second
	/// allocation window. Must be greater than 0.
	///
	/// Unit is in milliseconds. Defaults to 1000.
	#[serde(rename = "node_index_flush_interval")]
	pub envoy_index_flush_interval: Option<u64>,
	/// Time a lifecycle event may spend retrying storage command deadlines before its node
	/// socket is closed for reconnection. Defaults to 120000 ms.
	#[serde(rename = "node_event_delivery_timeout_ms")]
	pub envoy_event_delivery_timeout_ms: Option<u64>,
	/// Maximum age of the process-local node directory that actor allocation reads instead of
	/// listing the node index on every allocation. Must be greater than 0.
	///
	/// Unit is in milliseconds. Defaults to 1000.
	#[serde(rename = "node_directory_cache_ms")]
	pub envoy_directory_cache_ms: Option<u64>,
	/// Maximum age of a node directory listing that allocation still uses while one background
	/// listing replaces it. Allocation waits for a listing only past this age. Must be at least
	/// `node_directory_cache_ms`.
	///
	/// Unit is in milliseconds. Defaults to 5000.
	#[serde(rename = "node_directory_max_stale_ms")]
	pub envoy_directory_max_stale_ms: Option<u64>,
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
	#[serde(rename = "node_index_reaper_max_pending")]
	pub envoy_index_reaper_max_pending: Option<usize>,
	/// Stale node row deletes one reader runs at once (default 8).
	#[serde(rename = "node_index_reaper_max_concurrency")]
	pub envoy_index_reaper_max_concurrency: Option<usize>,
	/// Lifetime of a cached node record read on a routing fallback, in milliseconds
	/// (default 2000).
	#[serde(rename = "node_record_cache_ms")]
	pub envoy_record_cache_ms: Option<u64>,
	/// node records cached for routing fallbacks in one process (default 10000).
	#[serde(rename = "node_record_cache_capacity")]
	pub envoy_record_cache_capacity: Option<u64>,
	/// Actor key reservations and key epochs cached in one process, each (default 100000).
	/// Reservations never change, so a cached one is kept until evicted.
	pub actor_key_cache_capacity: Option<u64>,
	/// Maximum actor index bucket pages one listing reads at once (default 32).
	pub actor_index_list_concurrency: Option<usize>,
	/// Per-class handler concurrency for the storage commands pegboard registers on storage workers.
	#[serde(default)]
	pub command_concurrency: CommandConcurrency,
	/// Legacy: the move of a namespace's actors from before volume groups into its group, which
	/// runs once per namespace upgraded from 3.0.
	#[serde(default)]
	pub backfill: LegacyBackfill,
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
		if !(1..self.envoy_lost_threshold()).contains(&self.envoy_update_ping_interval()) {
			bail!(
				"pegboard.node_update_ping_interval must be positive and less than pegboard.node_lost_threshold"
			);
		}

		if !(1..self.envoy_lost_threshold()).contains(&self.envoy_index_flush_interval()) {
			bail!(
				"pegboard.node_index_flush_interval must be positive and less than pegboard.node_lost_threshold"
			);
		}

		if self.envoy_event_delivery_timeout_ms == Some(0) {
			bail!("pegboard.node_event_delivery_timeout_ms must be greater than 0");
		}

		if self.envoy_directory_cache_ms == Some(0) {
			bail!("pegboard.node_directory_cache_ms must be greater than 0");
		}
		if self.envoy_directory_max_stale_ms() < self.envoy_directory_cache_ms() {
			bail!(
				"pegboard.node_directory_max_stale_ms must be at least pegboard.node_directory_cache_ms"
			);
		}

		if !(1..=256).contains(&self.actor_index_buckets_per_name()) {
			bail!("pegboard.actor_index_buckets_per_name must be in 1..=256");
		}
		if self.envoy_record_cache_ms == Some(0) || self.envoy_record_cache_capacity == Some(0) {
			bail!("pegboard.node_record_cache limits must be greater than 0");
		}
		if self.actor_key_cache_capacity == Some(0) {
			bail!("pegboard.actor_key_cache_capacity must be greater than 0");
		}
		if self.namespace_status_ttl_ms == Some(0) {
			bail!("pegboard.namespace_status_ttl_ms must be greater than 0");
		}
		if !(1..=4096).contains(&self.namespace_status_refresh_max_concurrency()) {
			bail!("pegboard.namespace_status_refresh_max_concurrency must be in 1..=4096");
		}
		if !(1..=1024).contains(&self.namespace_start_waiters_capacity()) {
			bail!("pegboard.namespace_start_waiters_capacity must be in 1..=1024");
		}
		if self.namespace_fork_retry_ms == Some(0) || self.namespace_job_retry_max_ms == Some(0) {
			bail!("pegboard.namespace retry intervals must be greater than 0");
		}
		if self.actor_index_reaper_max_pending == Some(0)
			|| self.actor_index_reaper_max_concurrency == Some(0)
			|| self.envoy_index_reaper_max_pending == Some(0)
			|| self.envoy_index_reaper_max_concurrency == Some(0)
		{
			bail!("pegboard.actor_index_reaper limits must be greater than 0");
		}

		if self.actor_index_list_concurrency == Some(0) {
			bail!("pegboard.actor_index_list_concurrency must be greater than 0");
		}
		if !(1..=256).contains(&self.sqlite_remote_worker_threads()) {
			bail!("pegboard.sqlite_remote_worker_threads must be in 1..=256");
		}
		if self.sqlite_sessions == Some(0) {
			bail!("pegboard.sqlite_sessions must be greater than 0");
		}

		for (key, capacity) in [
			(
				"node_actor_handles_capacity",
				self.envoy_actor_handles_capacity(),
			),
			(
				"node_socket_queue_capacity",
				self.envoy_socket_queue_capacity(),
			),
			(
				"node_tunnel_queue_capacity",
				self.envoy_tunnel_queue_capacity(),
			),
			("node_actor_lane_capacity", self.envoy_actor_lane_capacity()),
			(
				"node_actor_inbound_capacity",
				self.envoy_actor_inbound_capacity(),
			),
			(
				"node_missing_pools_capacity",
				self.envoy_missing_pools_capacity(),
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
		if !(1..=100_000).contains(&self.envoy_connect_admissions_per_second()) {
			bail!("pegboard.node_connect_admissions_per_second must be in 1..=100000");
		}
		if !(1..=1_000_000).contains(&self.envoy_connect_admission_burst()) {
			bail!("pegboard.node_connect_admission_burst must be in 1..=1000000");
		}
		if !(100..=5_000).contains(&self.envoy_connect_retry_after_ms()) {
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

	pub fn envoy_record_cache_ms(&self) -> u64 {
		self.envoy_record_cache_ms.unwrap_or(2_000)
	}

	pub fn envoy_record_cache_capacity(&self) -> u64 {
		self.envoy_record_cache_capacity.unwrap_or(10_000)
	}

	pub fn actor_key_cache_capacity(&self) -> u64 {
		self.actor_key_cache_capacity.unwrap_or(100_000)
	}

	pub fn envoy_index_reaper_max_pending(&self) -> usize {
		self.envoy_index_reaper_max_pending.unwrap_or(256)
	}

	pub fn envoy_index_reaper_max_concurrency(&self) -> usize {
		self.envoy_index_reaper_max_concurrency.unwrap_or(8)
	}

	pub fn actor_index_reaper_max_pending(&self) -> usize {
		self.actor_index_reaper_max_pending.unwrap_or(1024)
	}

	pub fn actor_index_reaper_max_concurrency(&self) -> usize {
		self.actor_index_reaper_max_concurrency.unwrap_or(16)
	}

	pub fn actor_index_list_concurrency(&self) -> usize {
		self.actor_index_list_concurrency.unwrap_or(32)
	}

	pub fn envoy_socket_queue_capacity(&self) -> usize {
		self.envoy_socket_queue_capacity.unwrap_or(128)
	}

	pub fn envoy_tunnel_queue_capacity(&self) -> usize {
		self.envoy_tunnel_queue_capacity.unwrap_or(128)
	}

	pub fn envoy_actor_lane_capacity(&self) -> usize {
		self.envoy_actor_lane_capacity.unwrap_or(128)
	}

	pub fn envoy_actor_inbound_capacity(&self) -> usize {
		self.envoy_actor_inbound_capacity.unwrap_or(128)
	}

	pub fn envoy_actor_handles_capacity(&self) -> usize {
		self.envoy_actor_handles_capacity.unwrap_or(16_384)
	}

	pub fn envoy_start_wait_ms(&self) -> u64 {
		self.envoy_start_wait_ms.unwrap_or(1_000)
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

	pub fn envoy_connect_admissions_per_second(&self) -> u32 {
		self.envoy_connect_admissions_per_second.unwrap_or(200)
	}

	pub fn envoy_connect_admission_burst(&self) -> u32 {
		self.envoy_connect_admission_burst.unwrap_or(400)
	}

	pub fn envoy_connect_retry_after_ms(&self) -> u64 {
		self.envoy_connect_retry_after_ms.unwrap_or(1_000)
	}

	pub fn envoy_missing_pools_capacity(&self) -> usize {
		self.envoy_missing_pools_capacity.unwrap_or(1024)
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

	pub fn envoy_event_delivery_timeout_ms(&self) -> u64 {
		self.envoy_event_delivery_timeout_ms.unwrap_or(120_000)
	}

	pub fn envoy_directory_cache_ms(&self) -> u64 {
		self.envoy_directory_cache_ms.unwrap_or(1_000)
	}

	pub fn envoy_directory_max_stale_ms(&self) -> u64 {
		self.envoy_directory_max_stale_ms.unwrap_or(5_000)
	}

	pub fn envoy_lost_threshold(&self) -> u64 {
		self.envoy_lost_threshold.unwrap_or(40_000)
	}

	pub fn actor_start_threshold(&self) -> u64 {
		self.actor_start_threshold.unwrap_or(30_000)
	}

	pub fn actor_stop_threshold(&self) -> u64 {
		self.actor_stop_threshold.unwrap_or(30_000)
	}

	/// The actor lost threshold. When unset, the default is raised to the start, stop and node
	/// lost thresholds if one of them is longer, so an acknowledged start or stop never gets a
	/// shorter deadline than an unacknowledged one. A set value is used as given; validation
	/// refuses one shorter than those thresholds.
	pub fn alarm_ack_timeout_ms(&self) -> u64 {
		self.alarm_ack_timeout_ms.unwrap_or(300_000)
	}

	pub fn envoy_ping_timeout(&self) -> i64 {
		self.envoy_ping_timeout.unwrap_or(15_000)
	}

	pub fn envoy_index_flush_interval(&self) -> u64 {
		self.envoy_index_flush_interval.unwrap_or(1_000)
	}

	pub fn envoy_update_ping_interval(&self) -> u64 {
		self.envoy_update_ping_interval
			.unwrap_or_else(|| (self.envoy_lost_threshold() / 2).clamp(1, 3_000))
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
		if [self.actor_event, self.actor_read, self.actor, self.index].contains(&Some(0)) {
			bail!("pegboard.command_concurrency values must be greater than 0");
		}
		Ok(())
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
