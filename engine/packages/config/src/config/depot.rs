use anyhow::{Result, bail, ensure};
use rivet_config_defaults::{
	cold_store, coordinator, log_shard, maintainer, read_session, topology, volume_client,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::validation::{ensure_min_le_max, ensure_positive, ensure_positive_opt};

/// Longest `storage.zone`, which every worker's heartbeat carries.
const MAX_ZONE_BYTES: usize = 128;
/// SlateDB cache bytes of a config whose memory defaults were never resolved from the host, as
/// in tests and embedded callers.
const UNRESOLVED_SLATE_CACHE_BYTES: u64 = 512 * 1024 * 1024;
/// The most either SlateDB cache defaulted to in releases before the defaults followed large
/// hosts. A deployment sized under those releases expects no more.
const RELEASED_SLATE_CACHE_CAP_BYTES: u64 = 512 * 1024 * 1024;
const UNFLUSHED_BUDGET_CAP_BYTES: u64 = 1024 * 1024 * 1024;
const FILESYSTEM_CACHE_CAP_BYTES: usize = 1024 * 1024 * 1024;

#[derive(Debug, Serialize, Deserialize, Clone, Default, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "StorageConfig")]
pub struct DepotConfig {
	/// Bounded, deadline-driven volume alarm delivery.
	#[serde(default)]
	pub alarms: AlarmConfig,
	#[serde(default)]
	pub balancing: TabletBalancingConfig,
	#[serde(default)]
	pub checkpoints: CheckpointConfig,
	#[serde(default)]
	pub cold_store: ColdStoreConfig,
	/// Cluster-wide storage events every storage worker polls: group forks and archives.
	#[serde(default)]
	pub events: EventsConfig,
	#[serde(default)]
	pub filesystem: FilesystemConfig,
	#[serde(default)]
	pub forks: ForkConfig,
	/// Volume groups: the lineage depth cap and the inline metadata threshold.
	#[serde(default)]
	pub groups: GroupsConfig,
	/// Background heartbeat reclamation; separate from membership lease expiration.
	#[serde(default)]
	pub heartbeat_gc: HeartbeatGcConfig,
	#[serde(default)]
	pub kv_commands: KvCommandConfig,
	/// Optional overrides for the shard's disk, memory and operation bounds.
	#[serde(default)]
	pub log_shard: LogShardConfig,
	#[serde(default)]
	pub volume_client: VolumeClientConfig,

	/// Permanently retire this worker on SIGTERM once a live successor can serve alone.
	#[serde(default)]
	pub retire_on_sigterm: bool,
	/// Stop-permit retry interval. Defaults to one second.
	pub stop_poll_ms: Option<u64>,
	/// Maximum coordinated stop wait from the first signal. Defaults to eight minutes.
	pub stop_timeout_ms: Option<u64>,
	/// Teardown budget after a stop permit or timeout. Defaults to one minute.
	pub stop_teardown_ms: Option<u64>,
	/// Cold-write age from the first unflushed entry, plus up to a tenth of it as jitter.
	/// Defaults to one minute. Storage workers require the age with its jitter to stay below
	/// `stop_timeout_ms`, so a stopping worker never waits on a slower tiering cadence than
	/// its own stop budget.
	pub write_to_cold_after_ms: Option<u64>,
	pub idle_unload_after_ms: Option<u64>,
	/// How long a partition replica-set change may stay in Learning before the coordinator
	/// aborts it and the partition returns to its old members. Defaults to one hour and must be
	/// at least `maintainer_membership_holder_wait_ms` plus 30 minutes (45 minutes by default).
	/// It counts from the phase's start, not from the learner's progress, so it must outlast
	/// the membership holder wait plus the copy of the largest log suffix a learner may have to
	/// catch up.
	pub learning_deadline_ms: Option<u64>,
	/// Committed suffix threshold, default 64 MiB and maximum 256 MiB.
	pub write_to_cold_above_bytes: Option<u64>,
	/// Unflushed applied bytes at which a volume joins a partition flush another volume
	/// requested. Defaults to 16 KiB.
	pub flush_piggyback_min_bytes: Option<u64>,
	/// Throttle for memtable flushes that nobody urgently waits on: a pass that comes due
	/// waits up to this long, so passes that come due close together share one upload and
	/// one L0 SST. Defaults to ten seconds.
	pub memtable_flush_throttle_ms: Option<u64>,
	/// Exact replica subject capacity, shared by local clients and the shard. Defaults to 2048.
	pub log_request_capacity: Option<usize>,
	/// Log shard requests a client keeps in flight to one storage worker. Later requests queue
	/// and go out together as one batch when a slot frees. Defaults to 2.
	pub log_client_inflight_per_worker: Option<usize>,
	/// Exact coordinator subject capacity. Defaults to 256.
	pub coordinator_request_capacity: Option<usize>,
	/// Existing directory owned by one storage process. Required when storage services start.
	pub log_directory: Option<std::path::PathBuf>,
	/// The failure domain this storage worker runs in, such as a cloud availability zone. An
	/// opaque label compared only for equality, advertised in the worker's heartbeat. A storage
	/// worker without one stops shortly after starting if another live storage worker has one, so
	/// set it on every storage worker.
	pub zone: Option<String>,
	/// Creates this many partitions over this storage worker when the cluster has none, so a
	/// single-process engine serves actors without an operator. A restart finishes a run that
	/// stopped partway; partitions it did not start are left alone. Clusters with several storage
	/// workers leave it unset and run `storage partition provision` instead.
	#[serde(rename = "auto_provision_partitions")]
	pub auto_provision_tablets: Option<usize>,
	/// Fallback interval for re-reading the partition manifest. Routing misses and
	/// `NotMaintainer` replies refresh it at once. Defaults to 30 seconds.
	pub manifest_refresh_ms: Option<u64>,
	/// Per-subject lifecycle request capacity, isolated from other UPS traffic. Defaults to 1024.
	pub volume_request_capacity: Option<usize>,
	/// Entire lifecycle RPC budget, including route refreshes. Defaults to five seconds.
	pub volume_request_timeout_ms: Option<u64>,
	/// Maximum cached endpoint hints, including missing workers. Defaults to 4096.
	#[serde(default)]
	pub endpoint_cache_capacity: Option<usize>,
	/// Minimum milliseconds between miss-triggered membership refresh attempts, including failures.
	pub membership_refresh_cooldown_ms: Option<u64>,
	/// Concurrent topology endpoint lookups and heartbeat inspections admitted per process. Defaults to 128.
	pub lookup_request_capacity: Option<usize>,
	/// Interval in milliseconds between topology heartbeat lease renewals. Must be greater than
	/// 0 and strictly below 13500 ms, the point at which the worker stops admitting new ownership
	/// and reports late renewals (half of the 27000 ms serving window); leave headroom below
	/// 13500 ms for object-store write latency. Additionally, `topology_renew_interval_ms +
	/// topology_io_timeout_ms` and `topology_renew_interval_ms + topology_heartbeat_attempt_ms`
	/// must each stay below 27000 ms (30000 ms TTL minus 3000 ms safety margin), and
	/// `balancing.destination_stability_ms` must exceed `32000 + topology_renew_interval_ms`.
	/// Defaults to 3000.
	pub topology_renew_interval_ms: Option<u64>,
	/// Deadline in milliseconds for a single topology object-store read or write, and the retry
	/// delay after a failure. Must be greater than 0, `topology_renew_interval_ms +
	/// topology_io_timeout_ms` must stay below 27000 ms, and must not exceed
	/// `topology_watch_poll_interval_ms`. Defaults to 1000.
	pub topology_io_timeout_ms: Option<u64>,
	/// Delay in milliseconds before starting a parallel hedged heartbeat renewal write while an
	/// earlier attempt is still stalled in object storage. Must be greater than 0, and
	/// `topology_renew_interval_ms + topology_heartbeat_attempt_ms` must stay below 27000 ms.
	/// Defaults to 3000.
	pub topology_heartbeat_attempt_ms: Option<u64>,
	/// Interval in milliseconds between background storage worker discovery listings. Must be
	/// greater than 0. Defaults to 10000.
	pub topology_discovery_interval_ms: Option<u64>,
	/// Maximum time in milliseconds a starting worker may take to register its topology lease
	/// before aborting startup. Must exceed 36000 ms (30000 ms lease TTL plus 2000 ms takeover
	/// grace, 1000 ms timestamp uncertainty, and 3000 ms safety margin). Defaults to 60000.
	pub topology_boot_timeout_ms: Option<u64>,
	/// Deadline in milliseconds for one full storage worker discovery listing. Must be greater
	/// than 0. Defaults to 5000.
	pub topology_discovery_timeout_ms: Option<u64>,
	/// Maximum concurrent object-store reads one process runs for worker endpoint lookups and
	/// heartbeat inspections (as distinct from `lookup_request_capacity`, which bounds admitted
	/// requests). Must be in 1..=64. Defaults to 32.
	pub topology_lookup_concurrency: Option<usize>,
	/// Cache lifetime in milliseconds for a missing worker lookup, and the minimum cache
	/// lifetime for a found worker endpoint (found endpoints otherwise stay cached until their
	/// lease expires). Must be greater than 0. Defaults to 2000.
	pub topology_lookup_ttl_ms: Option<u64>,
	/// Minimum age in milliseconds since a cached worker endpoint was last confirmed before a
	/// request timeout evicts it. Set to 0 to evict on every timeout. Defaults to 5000.
	pub topology_endpoint_timeout_invalidate_after_ms: Option<u64>,
	/// Interval in milliseconds at which background crash-cleanup watches poll watched stateless
	/// workers' heartbeats (for example, to unload volumes left open by crashed processes). Must
	/// be greater than 0 and at least `topology_io_timeout_ms`. Defaults to 120000.
	pub topology_watch_poll_interval_ms: Option<u64>,
	/// Most events of one durable state machine applied in one commit. Events that arrive while
	/// a commit is in flight are grouped up to this bound. Defaults to 16.
	pub durable_max_events_per_commit: Option<u32>,
	/// Floor for every typed storage command deadline, in milliseconds. Each command keeps its own
	/// default (30 seconds unless the command specifies otherwise). When set, the larger of the two
	/// bounds both the client's retry budget and the maintainer's handler timeout. Unset keeps the
	/// per-command defaults.
	pub command_timeout_ms: Option<u64>,
	/// Client cold-store reads in flight per partition maintainer: session opens, lifecycle row
	/// lookups and session reads share this window. A cold wake's reads fan out through it, so
	/// a narrow window serializes them. Object storage throughput scales almost linearly to
	/// about 32 parallel GETs, and a read slot is not always a GET, so 64 keeps a cold wake's
	/// reads from waiting on slots; on the load cluster a fully cold wake took about 850 ms at
	/// 4, 430 ms at 64 and 390 ms at 512. Defaults to 64.
	pub max_cold_reads: Option<u32>,
	/// Client session reads of one volume a partition maintainer admits while reads of other volumes wait, so one large scan cannot hold every client cold-read slot. Slots no other volume waits for still go to that volume. Unset or 0 admits client reads in arrival order.
	pub max_cold_reads_per_volume: Option<u32>,
	/// Chunk runs of at least this many chunks (4 KiB each) are read with the bulk scan settings below, as a table scan's read-ahead windows are. Unset or 0 reads every run with the normal settings.
	pub bulk_read_min_chunks: Option<usize>,
	/// Whether SST blocks a bulk run fetches enter the shared block cache. Defaults to true; false keeps large scans from evicting other volumes' hot blocks.
	pub bulk_read_cache_blocks: Option<bool>,
	/// Concurrent SST block fetches inside one bulk run's scan. Defaults to 1; 0 is treated as 1.
	pub bulk_read_fetch_tasks: Option<usize>,
	/// Bytes per second that bulk runs may read across every partition of this process, with a burst of a quarter second (at least 4 MiB). Bulk runs wait for their bytes; point reads never wait. Unset or 0 leaves bulk runs unpaced.
	pub bulk_read_bytes_per_sec: Option<u64>,
	/// Size of each background cold-read window per partition maintainer: held-image source reads
	/// for forks, replica log reads for applies, fork jobs and fork cleanup jobs are each bounded
	/// by it separately, so they never take client read slots. Defaults to 4.
	pub max_background_cold_reads: Option<u32>,
	/// Reads of one inherited layer a partition maintainer serves at once for fork children:
	/// each page or metadata row a child has not rewritten is one of these on its ancestor's
	/// partition, made for a live client. Past the cap a read is refused as retryable
	/// `depot.overloaded` with a hint, which the child's caller sends again. Separate from
	/// `max_background_cold_reads`, so a mass wake of fork children never takes the parent's
	/// background windows. Defaults to 64; must be positive.
	pub max_base_reads: Option<u32>,
	/// Simulation only: processing time each filesystem read request costs a partition maintainer, in
	/// microseconds, spent on the simulated clock so a maintainer busy with reads queues them
	/// as a loaded one does. Unset in deployments, where real processing time passes on its own.
	pub simulated_fs_read_cost_us: Option<u64>,
	/// Filesystem read sessions per partition maintainer. A session lives while its volume is
	/// being read and ends after `read_session_idle_ms` without a read, so this bounds how many
	/// volumes a partition serves reads for at once. Opens past it are refused as overloaded. A
	/// held session retains about 1.2 KiB of maintainer heap, so the default of 16,384 holds under
	/// 20 MiB per partition. Must be positive.
	pub max_read_sessions: Option<usize>,
	/// How long a read session stays registered after its last read, in milliseconds. Each
	/// read extends it up to the session's lifetime, and a client reopens an ended session on
	/// its next read, so sessions track volumes being read rather than volumes open. Must be
	/// positive. Defaults to 2,000.
	pub read_session_idle_ms: Option<u64>,
	/// How long a session opened at the latest position stays registered after its last read,
	/// in milliseconds. An HTTP directory cursor resumes such a session between pages, and no
	/// client reopens it at its position, so a paging client keeps its cursor for this long
	/// between pages. Must be greater than 0 and at most `read_session_max_ms`. Defaults to
	/// `read_session_max_ms` (30000 ms by default).
	pub read_cursor_session_idle_ms: Option<u64>,
	/// Codec for SlateDB SST blocks in the cold store; defaults to `lz4`. Each SST records
	/// its own codec, so changing it keeps existing SSTs readable.
	pub cold_store_compression: Option<ColdStoreCompression>,
	/// Volume records whose old rows one partition filesystem flush reads at once while it
	/// stages. Staging excludes every other store operation of the partition. Defaults to 16.
	pub flush_stage_concurrency: Option<usize>,
	/// Filesystem applies and loads one partition maintainer admits to its store at once. They
	/// run concurrently, one task each, and their replica reads stay bounded by the cold
	/// byte budget, so the cap sizes concurrency for a burst of volume creates rather than
	/// memory. Must be positive. Defaults to 256.
	pub store_max_keyed_in_flight: Option<u32>,
	/// Partition filesystem flushes one partition maintainer lets stage at once. Staging writes the
	/// flush's records into the store. Must be positive. Defaults to 1.
	pub store_max_flush_staging: Option<u32>,
	/// Partition filesystem flushes one partition maintainer keeps in flight at once, staging or
	/// uploading; a staging flush counts because it uploads next. Must be at least
	/// `store_max_flush_staging`. Defaults to 2.
	pub store_max_flush_uploads: Option<u32>,
	/// Queued store items one admission pass looks at past work that cannot start yet.
	/// Work beyond it waits for the next pass. Must be positive. Defaults to 1024.
	pub store_admission_scan_limit: Option<u32>,
	/// Volume lock stripes of each partition filesystem store. Two volumes on one stripe
	/// serialize their store work. Must be positive. Defaults to 1024.
	pub store_volume_lock_stripes: Option<usize>,
	/// Which store work takes volume stripes. `core` (the default) trusts the maintainer
	/// core to order applies, loads, session opens, lifecycle lookups and the flush
	/// retention publish, so they take only the partition lock; stripes then guard only
	/// checkpoint-session opens against hold releases, checkpoint deletions and sweeps.
	/// `stripes` keeps a stripe on every operation, as before.
	pub store_volume_locks: Option<StoreVolumeLocks>,
	/// Queued events one partition maintainer accepts before it rejects new requests as
	/// overloaded. Every volume open, read, apply and status notice for the partition passes
	/// through it, so a burst of actor starts on one partition needs room for several events per
	/// start. Must be positive. Defaults to 4096.
	pub maintainer_inbox_capacity: Option<u32>,
	/// Client requests one partition maintainer tracks at once before it rejects more as
	/// overloaded. Must be positive. Defaults to 1024.
	pub maintainer_max_requests: Option<u32>,
	/// Volume opens queued in one partition maintainer's inbox, not yet taken by its processing task, at
	/// which a new open is refused as overloaded at once instead of joining the inbox. Other
	/// inbox events do not count. Opens queued past this would mostly expire before
	/// admission. Must be positive. Defaults to 1024.
	pub maintainer_max_queued_opens: Option<u32>,
	/// Volumes one partition maintainer holds loaded at once, before opens of more are refused as
	/// overloaded. A loaded volume costs about 1.8 KiB of maintainer heap, so the default of
	/// 500,000 holds under 1 GiB per partition. Must be positive.
	pub maintainer_max_loaded_volumes: Option<u32>,
	/// Delay in milliseconds before retrying a cold-store deletion sweep that was deferred
	/// because an active read session or hold pinned the data, when no hold-releasing store
	/// operation completes sooner. Must be greater than 0. Defaults to 60000.
	pub maintainer_delete_sweep_retry_ms: Option<u64>,
	/// Maximum volume deletion steps (delete claims, cold tombstone sweeps, and final replica
	/// forgets) one partition maintainer keeps in flight at once. Must be greater than 0.
	/// Defaults to 16.
	pub maintainer_max_delete_requests: Option<u32>,
	/// Maximum filesystem row tombstones one partition maintainer processes in a single
	/// cold-store deletion sweep. Must be greater than 0. Defaults to 1024.
	pub maintainer_max_delete_rows: Option<u32>,
	/// Maximum concurrent volume log recovery sessions one partition maintainer runs at once
	/// (for crash or membership repair). Must be greater than 0. Defaults to 4.
	pub maintainer_max_repairs: Option<u32>,
	/// Quiet interval in milliseconds across which two fresh replica listings must observe
	/// unchanged client claims and log tails before a volume repair proceeds. Must be greater
	/// than 0 and at most `maintainer_membership_holder_wait_ms`. Defaults to 1000.
	pub maintainer_repair_quiet_ms: Option<u64>,
	/// Maximum time in milliseconds a volume reopen waits behind an in-progress learner
	/// membership recovery before canceling that recovery so a slow learner cannot stall opens.
	/// Must be greater than 0. Defaults to 1000.
	pub maintainer_repair_open_wait_ms: Option<u64>,
	/// Maximum volume replicas returned per page when the partition maintainer lists a log
	/// replica member. Must be greater than 0. Defaults to 128.
	pub maintainer_listing_page_size: Option<u32>,
	/// Deadline in milliseconds for a single replica, coordinator, or store operation by a
	/// partition maintainer. Must be greater than 0 and less than `maintainer_creation_retry_ms`,
	/// so a retry never overlaps the prior attempt. Defaults to 5000.
	pub maintainer_operation_timeout_ms: Option<u64>,
	/// Deadline in milliseconds for cold-store reads, writes, and metadata operations by a
	/// partition maintainer. Must be greater than 0. Defaults to 60000.
	pub maintainer_cold_io_timeout_ms: Option<u64>,
	/// Maximum volume metadata rows one partition maintainer writes in a single cold-store pass.
	/// Must be greater than 0. Defaults to 128.
	pub maintainer_max_rows_per_pass: Option<u32>,
	/// Maximum volume records published in one partition filesystem cold-store flush, bounding
	/// the partition's unload rate to roughly this many volumes per flush upload. Must be greater
	/// than 0. Defaults to 1024.
	pub maintainer_max_flush_records: Option<u32>,
	/// Maximum unload forget requests one partition maintainer keeps in flight to log replicas at
	/// once. Must be greater than 0. Defaults to 32.
	pub maintainer_max_forget_requests: Option<u32>,
	/// Maximum total bytes of inline initial write payloads retained in memory across
	/// unacknowledged volume creations on one partition for retries. Opens past this budget
	/// create the volume empty and write initial data afterward. Must be at least 262144
	/// (256 KiB), the largest initial write one creation carries. Defaults to 16777216 (16 MiB).
	pub maintainer_max_pending_initial_bytes: Option<u64>,
	/// Base delay in milliseconds before retrying a failed or refused partition maintainer step,
	/// and the base of doubling backoffs for member reloads, fork copies, and group reads. Must
	/// be greater than 0 and at most `maintainer_member_repair_max_backoff_ms`,
	/// `maintainer_materialize_max_backoff_ms`, and `maintainer_group_read_max_backoff_ms`.
	/// Defaults to 1000.
	pub maintainer_retry_ms: Option<u64>,
	/// Maximum concurrent background reloads of missing log-replica members for loaded volumes on
	/// one partition. Set to 0 to disable background member reloads (missing members are then
	/// reloaded on the volume's next open). Defaults to 16.
	pub maintainer_max_member_repair_loads: Option<u32>,
	/// Maximum status requests one partition maintainer keeps in flight to log replica members at
	/// once. Must be greater than 0. Defaults to 16.
	pub maintainer_max_status_requests: Option<u32>,
	/// Maximum volumes queried in one batched status request to a log replica member. Must be
	/// greater than 0. Defaults to 256.
	pub maintainer_max_status_batch_volumes: Option<u32>,
	/// Maximum replica trim requests one partition maintainer keeps in flight at once, bounding
	/// how fast a burst of volume unloads drains. Must be greater than 0. Defaults to 512.
	pub maintainer_max_trim_requests: Option<u32>,
	/// Base interval in milliseconds between status polls for a loaded volume that needs an
	/// observation from its replicas. Must be greater than 0. Defaults to 2000.
	pub maintainer_status_poll_ms: Option<u64>,
	/// Idle time in milliseconds after which a volume held by a known worker process starts
	/// periodic liveness checks on that holder, and the interval between checks. Setting this to
	/// at least `idle_unload_after_ms` (default 600000) disables holder checks so held volumes
	/// idle-unload normally. Must be greater than 0 and at most
	/// `maintainer_membership_holder_wait_ms`. Defaults to 300000.
	pub maintainer_holder_check_after_ms: Option<u64>,
	/// Maximum time in milliseconds a partition membership change waits for a held volume's
	/// active writer to adopt the new replica set before recovery claims the volume and fences
	/// that writer. Must be greater than 0, at least `maintainer_holder_check_after_ms` and
	/// `maintainer_repair_quiet_ms`, and `learning_deadline_ms` must be at least
	/// `maintainer_membership_holder_wait_ms + 1800000` (30 minutes). Defaults to 900000.
	pub maintainer_membership_holder_wait_ms: Option<u64>,
	/// Maximum time in milliseconds an apply or fork copy may hold a row whose data format
	/// version is newer than the current partition grant negotiated before the maintainer
	/// releases the grant so a new grant re-negotiates versions from updated topology. Must be
	/// greater than 0. Defaults to 30000.
	pub maintainer_version_mismatch_hold_ms: Option<u64>,
	/// Deadline in milliseconds for one operator-initiated repair cycle of a volume. Must be
	/// greater than 0. Defaults to 60000.
	pub maintainer_repair_timeout_ms: Option<u64>,
	/// Wait in milliseconds before resending an unacknowledged volume creation. Must exceed
	/// `maintainer_operation_timeout_ms`, so a retry never overlaps the attempt before it.
	/// Defaults to 60000.
	pub maintainer_creation_retry_ms: Option<u64>,
	/// Coalescing window in milliseconds for grouping ready cold-store writes from different
	/// volumes into one flush pass. Set to 0 to start each pass immediately. Defaults to 10.
	pub maintainer_cold_batch_delay_ms: Option<u64>,
	/// Maximum wait in milliseconds for the doubling backoff (starting from `maintainer_retry_ms`)
	/// between failed background reloads of a missing log-replica member. Must be at least
	/// `maintainer_retry_ms`. Defaults to 30000.
	pub maintainer_member_repair_max_backoff_ms: Option<u64>,
	/// Maximum bytes of in-flight cold-store reads and writes one partition maintainer holds in
	/// memory at once. Must be at least 8396928 bytes (two 4 MiB cold reads plus 4 KiB keys and
	/// 64 B framing each). Defaults to 67108864 (64 MiB).
	pub maintainer_max_cold_io_bytes: Option<u64>,
	/// Maximum encoded bytes of unflushed maintainer log entries and pending log operations held
	/// in memory per partition before new operations are refused as overloaded until cold-store
	/// flushes trim the log. Must be greater than 0. Defaults to 16777216 (16 MiB).
	pub maintainer_max_log_bytes: Option<u64>,
	/// Time in milliseconds a requested volume close waits for replica status notices confirming
	/// the writer's final appends before unloading decides which replicas may be forgotten.
	/// Should exceed `storage.log_shard.append_notice_delay_ms`. Must be greater than 0. Defaults
	/// to 500.
	pub maintainer_close_notice_wait_ms: Option<u64>,
	/// Estimated bytes of unapplied log entries past which opens of that volume are temporarily
	/// refused with a retry hint so the maintainer's apply can catch up. Must be greater than 0.
	/// Defaults to 67108864 (64 MiB).
	pub maintainer_open_apply_lag_bytes: Option<u64>,
	/// Maximum time in milliseconds a lagging volume's apply may make no progress while opens are
	/// refused; after this, opens are admitted again and replay unapplied entries themselves. Set
	/// to 0 to never refuse opens for apply lag. Defaults to 5000.
	pub maintainer_open_apply_stall_ms: Option<u64>,
	/// Deadline in milliseconds for the object-store fencing and recovery steps that open a
	/// partition's cold store. Must be greater than 0. Defaults to 60000.
	pub maintainer_cold_open_timeout_ms: Option<u64>,
	/// Deadline in milliseconds for a partition split's cold-store checkpoint or clone step;
	/// expiry fences the grant and waits for storage cleanup. Must be greater than 0. Defaults
	/// to 60000.
	pub maintainer_split_storage_timeout_ms: Option<u64>,
	/// Maximum wait in milliseconds for the doubling backoff (starting from `maintainer_retry_ms`)
	/// between failed fork image materialization copy attempts. Must be at least
	/// `maintainer_retry_ms`. Defaults to 60000.
	pub maintainer_materialize_max_backoff_ms: Option<u64>,
	/// Maximum wait in milliseconds for the doubling backoff (starting from `maintainer_retry_ms`)
	/// between failed volume group record reads. Must be at least `maintainer_retry_ms`. Defaults
	/// to 30000.
	pub maintainer_group_read_max_backoff_ms: Option<u64>,
	/// Maximum time in milliseconds a membership change waits for a held volume's writer to adopt
	/// new members while this storage worker is stopping, replacing
	/// `maintainer_membership_holder_wait_ms`. Must be greater than 0. Defaults to 15000.
	pub maintainer_stop_holder_wait_ms: Option<u64>,
	/// Duration in milliseconds a partition's cold-store memtable budget may stay full before
	/// queued reads and volume opens waiting behind store work are shed as overloaded (and
	/// further waiting reads and opens are refused at admission until space frees). Must be
	/// greater than 0. Defaults to 1000.
	pub maintainer_memtable_full_shed_after_ms: Option<u64>,
	/// Duration in milliseconds a partition may remain unrecovered after startup before readiness
	/// logs a warning. Must be greater than 0. Defaults to 120000.
	pub maintainer_startup_readiness_warn_after_ms: Option<u64>,
	/// Minimum interval in milliseconds between repeated readiness warnings for the same
	/// unrecovered partition. Must be greater than 0. Defaults to 60000.
	pub maintainer_startup_readiness_warn_interval_ms: Option<u64>,
	/// Maximum number of sample volume names included in each unrecovered-partition readiness
	/// warning. Set to 0 to omit sample volume names. Defaults to 4.
	pub maintainer_startup_readiness_sample_limit: Option<usize>,
	/// Deadline in milliseconds for one partition coordinator manifest read, conditional write,
	/// or disk probe. Must be greater than 0 and should exceed the object store's conditional
	/// write latency. Defaults to 5000.
	pub coordinator_operation_timeout_ms: Option<u64>,
	/// Delay in milliseconds before the partition coordinator retries a failed manifest step or
	/// handoff. Must be greater than 0. Defaults to 100.
	pub coordinator_retry_ms: Option<u64>,
	/// Maximum commands queued inside the partition coordinator state machine before new commands
	/// are refused as overloaded (distinct from `coordinator_request_capacity`, which bounds
	/// transport admission). Also bounds concurrent stop rounds. Must be greater than 0. Defaults
	/// to 128.
	pub coordinator_max_requests: Option<usize>,
	/// Minimum interval in milliseconds between partition manifest writes to object storage.
	/// Backends that rate-limit single-object mutations (such as GCS) require spacing; set to 0
	/// to write immediately. Defaults to 1000 on GCS and 0 on other backends.
	pub manifest_write_interval_ms: Option<u64>,
	/// Deadline in milliseconds for a storage worker supervisor's partition manifest read. Must
	/// be greater than 0 and should stay below `manifest_refresh_ms`. Defaults to 5000.
	pub manifest_read_timeout_ms: Option<u64>,
	/// Base delay in milliseconds between startup readiness checks waiting for every partition to
	/// recover (actual waits are jittered uniformly between this value and twice this value).
	/// Must be greater than 0. Defaults to 2500.
	pub startup_readiness_recheck_ms: Option<u64>,
	/// Maximum lifetime in milliseconds of a filesystem read session, regardless of read
	/// activity; readers reopen expired sessions on their next read. Must be greater than 0 and
	/// at least both `read_session_idle_ms` and `read_cursor_session_idle_ms` (which defaults to
	/// this value). Defaults to 30000.
	pub read_session_max_ms: Option<u64>,
}

/// The default data block and metadata cache bytes of a host with `memory_bytes` of RAM whose
/// unflushed and filesystem cache budgets are already resolved.
///
/// The unflushed and filesystem cache budgets take an eighth of RAM each, the block cache a
/// sixteenth and the metadata cache a thirty-second, which together leave about two thirds of
/// RAM free. The first two stop growing at their caps, on hosts above 8 GiB. The RAM they leave
/// unclaimed there goes to the two SlateDB caches, so a large host keeps the share of RAM a
/// small one gives Depot instead of holding the caches at a size that covers a shrinking part
/// of its cold data. It first raises the metadata cache to the size of the block cache, and the
/// rest is split evenly. Keeping the two to one proportion of a small host instead starves the
/// metadata cache of a host that holds much cold data: the indexes and filters of its SSTs grow
/// with that data and every read needs them, so once they outgrow their cache each read loads
/// whole indexes from object storage, while a data block miss loads one block.
///
/// A budget an operator raised above its cap claims its RAM back from the caches, so the four
/// together stay within the same share. One set below its default frees nothing for them: an
/// operator who lowers a budget is lowering Depot's memory, not moving it.
fn slate_cache_defaults(
	memory_bytes: u64,
	unflushed_budget_bytes: u64,
	filesystem_cache_bytes: u64,
) -> (u64, u64) {
	let eighth = memory_bytes / 8;
	let unflushed_claim = unflushed_budget_bytes.max(eighth.min(UNFLUSHED_BUDGET_CAP_BYTES));
	let filesystem_claim =
		filesystem_cache_bytes.max(eighth.min(FILESYSTEM_CACHE_CAP_BYTES as u64));
	let unclaimed =
		eighth.saturating_sub(unflushed_claim) + eighth.saturating_sub(filesystem_claim);

	let block_share = memory_bytes / 16;
	let meta_share = memory_bytes / 32;
	let meta_catch_up = unclaimed.min(block_share - meta_share);
	let half_of_rest = (unclaimed - meta_catch_up) / 2;

	let block_cache_bytes = block_share + half_of_rest;
	let meta_cache_bytes = meta_share + meta_catch_up + half_of_rest;
	(block_cache_bytes.max(1), meta_cache_bytes.max(1))
}

impl DepotConfig {
	/// Leave about two thirds of RAM for other Engine allocations and the OS page cache.
	pub(crate) fn set_memory_defaults(&mut self, detected_memory_bytes: Option<u64>) {
		let memory_bytes = detected_memory_bytes.unwrap_or(1024 * 1024 * 1024);
		let unflushed_budget_bytes = *self
			.cold_store
			.unflushed_budget_bytes
			.get_or_insert((memory_bytes / 8).clamp(1, UNFLUSHED_BUDGET_CAP_BYTES));
		let filesystem_cache_bytes = *self
			.filesystem
			.max_process_cache_bytes
			.get_or_insert((memory_bytes / 8).clamp(1, FILESYSTEM_CACHE_CAP_BYTES as u64) as usize);

		// The SlateDB caches default to what the two budgets above leave of Depot's share.
		let (default_block_cache_bytes, default_meta_cache_bytes) = slate_cache_defaults(
			memory_bytes,
			unflushed_budget_bytes,
			filesystem_cache_bytes as u64,
		);
		let block_cache_bytes = *self
			.cold_store
			.block_cache_bytes
			.get_or_insert(default_block_cache_bytes);
		let meta_cache_bytes = *self
			.cold_store
			.meta_cache_bytes
			.get_or_insert(default_meta_cache_bytes);
		tracing::info!(
			?detected_memory_bytes,
			memory_bytes,
			block_cache_bytes,
			meta_cache_bytes,
			unflushed_budget_bytes,
			filesystem_cache_bytes,
			"resolved Depot memory budgets"
		);
		let total_bytes = u128::from(block_cache_bytes)
			+ u128::from(meta_cache_bytes)
			+ u128::from(unflushed_budget_bytes)
			+ filesystem_cache_bytes as u128;
		if let Some(limit) = detected_memory_bytes
			&& total_bytes * 5 > u128::from(limit) * 3
		{
			tracing::warn!(
				memory_bytes = limit,
				%total_bytes,
				"configured Depot memory budgets exceed 60% of the detected memory limit"
			);
		}
	}

	/// Fills the process compaction limit from the CPUs this process may use.
	pub(crate) fn set_cpu_defaults(&mut self, detected_cpus: Option<usize>) {
		let at_least = self.cold_store.max_process_compactions();
		let max_process_compactions = *self
			.cold_store
			.max_process_compactions
			.get_or_insert(detected_cpus.unwrap_or(0).max(at_least));
		tracing::info!(
			?detected_cpus,
			max_process_compactions,
			max_process_merges = self.cold_store.max_process_merges(),
			"resolved Depot compaction limits"
		);
	}

	pub fn stop_poll_ms(&self) -> u64 {
		self.stop_poll_ms.unwrap_or(1000)
	}
	pub fn stop_timeout_ms(&self) -> u64 {
		self.stop_timeout_ms.unwrap_or(8 * 60 * 1000)
	}
	pub fn stop_teardown_ms(&self) -> u64 {
		self.stop_teardown_ms.unwrap_or(60 * 1000)
	}
	pub fn learning_deadline_ms(&self) -> u64 {
		self.learning_deadline_ms
			.unwrap_or(coordinator::DEFAULT_LEARNING_DEADLINE_MS)
	}
	pub fn write_to_cold_after_ms(&self) -> u64 {
		self.write_to_cold_after_ms.unwrap_or(60 * 1000)
	}
	/// The longest tiering age a volume can wait: the configured age plus its jitter of up to a
	/// tenth, as the partition maintainer schedules it.
	pub fn max_write_to_cold_age_ms(&self) -> u64 {
		let age = self.write_to_cold_after_ms();
		age.saturating_add(age / 10)
	}
	/// Only storage processes need the permit wait; service selection owns this validation.
	pub fn validate_storage_shutdown(&self, force: std::time::Duration) -> Result<()> {
		self.validate()?;
		ensure_positive(
			"storage",
			&[
				("stop_poll_ms", self.stop_poll_ms()),
				("stop_timeout_ms", self.stop_timeout_ms()),
				("stop_teardown_ms", self.stop_teardown_ms()),
			],
		)?;
		let Some(total) = self.stop_timeout_ms().checked_add(self.stop_teardown_ms()) else {
			bail!("storage.stop_timeout_ms + storage.stop_teardown_ms overflows u64");
		};
		if force <= std::time::Duration::from_millis(total) {
			bail!(
				"runtime.force_shutdown_duration must exceed storage.stop_timeout_ms + storage.stop_teardown_ms for storage workers"
			);
		}
		if self.max_write_to_cold_age_ms() >= self.stop_timeout_ms() {
			bail!(
				"storage.write_to_cold_after_ms plus its 10% jitter ({} ms) must stay below storage.stop_timeout_ms ({} ms) for storage workers",
				self.max_write_to_cold_age_ms(),
				self.stop_timeout_ms()
			);
		}
		Ok(())
	}

	pub fn log_request_capacity(&self) -> usize {
		self.log_request_capacity.unwrap_or(2048)
	}

	pub fn log_client_inflight_per_worker(&self) -> usize {
		self.log_client_inflight_per_worker.unwrap_or(2)
	}

	pub fn coordinator_request_capacity(&self) -> usize {
		self.coordinator_request_capacity.unwrap_or(256)
	}

	pub fn manifest_refresh_ms(&self) -> u64 {
		self.manifest_refresh_ms.unwrap_or(30_000)
	}

	pub fn volume_request_capacity(&self) -> usize {
		self.volume_request_capacity.unwrap_or(1024)
	}

	pub fn volume_request_timeout_ms(&self) -> u64 {
		self.volume_request_timeout_ms.unwrap_or(5000)
	}

	pub fn endpoint_cache_capacity(&self) -> usize {
		self.endpoint_cache_capacity
			.unwrap_or(topology::ENDPOINT_CAPACITY)
	}

	pub fn membership_refresh_cooldown(&self) -> std::time::Duration {
		std::time::Duration::from_millis(
			self.membership_refresh_cooldown_ms
				.unwrap_or(topology::LEASE_REFRESH_HINT_INTERVAL_MS),
		)
	}

	pub fn lookup_request_capacity(&self) -> usize {
		self.lookup_request_capacity
			.unwrap_or(topology::LOOKUP_REQUEST_CAPACITY)
	}

	pub fn topology_renew_interval_ms(&self) -> u64 {
		self.topology_renew_interval_ms
			.unwrap_or(topology::LEASE_RENEW_INTERVAL_MS)
	}

	pub fn topology_io_timeout_ms(&self) -> u64 {
		self.topology_io_timeout_ms
			.unwrap_or(topology::LEASE_IO_TIMEOUT_MS)
	}

	pub fn topology_heartbeat_attempt_ms(&self) -> u64 {
		self.topology_heartbeat_attempt_ms
			.unwrap_or(topology::LEASE_HEARTBEAT_ATTEMPT_MS)
	}

	pub fn topology_discovery_interval_ms(&self) -> u64 {
		self.topology_discovery_interval_ms
			.unwrap_or(topology::DEFAULT_REFRESH_INTERVAL_MS)
	}

	pub fn topology_boot_timeout_ms(&self) -> u64 {
		self.topology_boot_timeout_ms
			.unwrap_or(topology::LEASE_BOOT_TIMEOUT_MS)
	}

	pub fn topology_discovery_timeout_ms(&self) -> u64 {
		self.topology_discovery_timeout_ms
			.unwrap_or(topology::DISCOVERY_TIMEOUT_MS)
	}

	pub fn topology_lookup_concurrency(&self) -> usize {
		self.topology_lookup_concurrency
			.unwrap_or(topology::LOOKUP_CONCURRENCY)
	}

	pub fn topology_lookup_ttl_ms(&self) -> u64 {
		self.topology_lookup_ttl_ms
			.unwrap_or(topology::LOOKUP_TTL_MS)
	}

	pub fn topology_endpoint_timeout_invalidate_after_ms(&self) -> u64 {
		self.topology_endpoint_timeout_invalidate_after_ms
			.unwrap_or(topology::ENDPOINT_TIMEOUT_INVALIDATE_AFTER_MS)
	}

	pub fn topology_watch_poll_interval_ms(&self) -> u64 {
		self.topology_watch_poll_interval_ms
			.unwrap_or(topology::WATCH_POLL_INTERVAL_MS)
	}

	pub fn durable_max_events_per_commit(&self) -> u32 {
		self.durable_max_events_per_commit.unwrap_or(16)
	}

	/// `None` keeps each command's own deadline; see `command_timeout_ms`.
	pub fn command_timeout_floor(&self) -> Option<std::time::Duration> {
		self.command_timeout_ms
			.map(std::time::Duration::from_millis)
	}

	pub fn max_read_sessions(&self) -> usize {
		self.max_read_sessions
			.unwrap_or(read_session::DEFAULT_MAX_SESSIONS)
	}

	pub fn read_session_max_ms(&self) -> u64 {
		self.read_session_max_ms
			.unwrap_or(read_session::DEFAULT_READ_SESSION_MS)
	}

	pub fn read_session_idle_ms(&self) -> u64 {
		self.read_session_idle_ms
			.unwrap_or(read_session::DEFAULT_READ_SESSION_IDLE_MS)
	}

	pub fn read_cursor_session_idle_ms(&self) -> u64 {
		self.read_cursor_session_idle_ms
			.unwrap_or_else(|| self.read_session_max_ms())
	}

	pub fn coordinator_operation_timeout_ms(&self) -> u64 {
		self.coordinator_operation_timeout_ms
			.unwrap_or(coordinator::OPERATION_TIMEOUT_MS)
	}

	pub fn coordinator_retry_ms(&self) -> u64 {
		self.coordinator_retry_ms.unwrap_or(coordinator::RETRY_MS)
	}

	pub fn coordinator_max_requests(&self) -> usize {
		self.coordinator_max_requests
			.unwrap_or(coordinator::MAX_REQUESTS)
	}

	pub fn manifest_read_timeout_ms(&self) -> u64 {
		self.manifest_read_timeout_ms.unwrap_or(5_000)
	}

	pub fn startup_readiness_recheck_ms(&self) -> u64 {
		self.startup_readiness_recheck_ms.unwrap_or(2_500)
	}

	pub fn maintainer_delete_sweep_retry_ms(&self) -> u64 {
		self.maintainer_delete_sweep_retry_ms
			.unwrap_or(maintainer::HELD_SWEEP_RETRY_MS)
	}

	pub fn maintainer_max_delete_requests(&self) -> u32 {
		self.maintainer_max_delete_requests
			.unwrap_or(maintainer::MAX_DELETE_REQUESTS)
	}

	pub fn maintainer_max_delete_rows(&self) -> u32 {
		self.maintainer_max_delete_rows
			.unwrap_or(maintainer::MAX_DELETE_ROWS)
	}

	pub fn maintainer_max_repairs(&self) -> u32 {
		self.maintainer_max_repairs
			.unwrap_or(maintainer::MAX_REPAIRS)
	}

	pub fn maintainer_repair_quiet_ms(&self) -> u64 {
		self.maintainer_repair_quiet_ms
			.unwrap_or(maintainer::REPAIR_QUIET_MS)
	}

	pub fn maintainer_repair_open_wait_ms(&self) -> u64 {
		self.maintainer_repair_open_wait_ms
			.unwrap_or(maintainer::REPAIR_OPEN_WAIT_MS)
	}

	pub fn maintainer_listing_page_size(&self) -> u32 {
		self.maintainer_listing_page_size
			.unwrap_or(maintainer::LISTING_PAGE_SIZE)
	}

	pub fn maintainer_operation_timeout_ms(&self) -> u64 {
		self.maintainer_operation_timeout_ms
			.unwrap_or(maintainer::OPERATION_TIMEOUT_MS)
	}

	pub fn maintainer_cold_io_timeout_ms(&self) -> u64 {
		self.maintainer_cold_io_timeout_ms
			.unwrap_or(maintainer::COLD_IO_TIMEOUT_MS)
	}

	pub fn maintainer_max_rows_per_pass(&self) -> u32 {
		self.maintainer_max_rows_per_pass
			.unwrap_or(maintainer::MAX_ROWS_PER_PASS)
	}

	pub fn maintainer_max_flush_records(&self) -> u32 {
		self.maintainer_max_flush_records
			.unwrap_or(maintainer::MAX_FLUSH_RECORDS)
	}

	pub fn maintainer_max_forget_requests(&self) -> u32 {
		self.maintainer_max_forget_requests
			.unwrap_or(maintainer::MAX_FORGETS_IN_FLIGHT)
	}

	pub fn maintainer_max_pending_initial_bytes(&self) -> u64 {
		self.maintainer_max_pending_initial_bytes
			.unwrap_or(maintainer::MAX_PENDING_INITIAL_BYTES)
	}

	pub fn maintainer_retry_ms(&self) -> u64 {
		self.maintainer_retry_ms.unwrap_or(maintainer::RETRY_MS)
	}

	pub fn maintainer_max_member_repair_loads(&self) -> u32 {
		self.maintainer_max_member_repair_loads
			.unwrap_or(maintainer::MAX_MEMBER_REPAIR_LOADS)
	}

	pub fn maintainer_max_status_requests(&self) -> u32 {
		self.maintainer_max_status_requests
			.unwrap_or(maintainer::MAX_STATUS_REQUESTS)
	}

	pub fn maintainer_max_status_batch_volumes(&self) -> u32 {
		self.maintainer_max_status_batch_volumes
			.unwrap_or(maintainer::MAX_STATUS_BATCH_VOLUMES)
	}

	pub fn maintainer_max_trim_requests(&self) -> u32 {
		self.maintainer_max_trim_requests
			.unwrap_or(maintainer::MAX_TRIM_REQUESTS)
	}

	pub fn maintainer_status_poll_ms(&self) -> u64 {
		self.maintainer_status_poll_ms
			.unwrap_or(maintainer::STATUS_POLL_MS)
	}

	pub fn maintainer_holder_check_after_ms(&self) -> u64 {
		self.maintainer_holder_check_after_ms
			.unwrap_or(maintainer::HOLDER_CHECK_AFTER_MS)
	}

	pub fn maintainer_membership_holder_wait_ms(&self) -> u64 {
		self.maintainer_membership_holder_wait_ms
			.unwrap_or(maintainer::MEMBERSHIP_HOLDER_WAIT_MS)
	}

	pub fn maintainer_version_mismatch_hold_ms(&self) -> u64 {
		self.maintainer_version_mismatch_hold_ms
			.unwrap_or(maintainer::INEXPRESSIBLE_HOLD_MS)
	}

	pub fn maintainer_repair_timeout_ms(&self) -> u64 {
		self.maintainer_repair_timeout_ms
			.unwrap_or(maintainer::REPAIR_TIMEOUT_MS)
	}

	pub fn maintainer_creation_retry_ms(&self) -> u64 {
		self.maintainer_creation_retry_ms
			.unwrap_or(maintainer::CREATION_RETRY_MS)
	}

	pub fn maintainer_cold_batch_delay_ms(&self) -> u64 {
		self.maintainer_cold_batch_delay_ms
			.unwrap_or(maintainer::COLD_BATCH_DELAY_MS)
	}

	pub fn maintainer_member_repair_max_backoff_ms(&self) -> u64 {
		self.maintainer_member_repair_max_backoff_ms
			.unwrap_or(maintainer::MEMBER_REPAIR_MAX_BACKOFF_MS)
	}

	pub fn maintainer_max_cold_io_bytes(&self) -> u64 {
		self.maintainer_max_cold_io_bytes
			.unwrap_or(maintainer::MAX_COLD_BYTES)
	}

	pub fn maintainer_max_log_bytes(&self) -> u64 {
		self.maintainer_max_log_bytes
			.unwrap_or(maintainer::MAX_LOG_BYTES)
	}

	pub fn maintainer_close_notice_wait_ms(&self) -> u64 {
		self.maintainer_close_notice_wait_ms
			.unwrap_or(maintainer::CLOSE_NOTICE_WAIT_MS)
	}

	pub fn maintainer_open_apply_lag_bytes(&self) -> u64 {
		self.maintainer_open_apply_lag_bytes
			.unwrap_or(maintainer::OPEN_APPLY_LAG_BYTES)
	}

	pub fn maintainer_open_apply_stall_ms(&self) -> u64 {
		self.maintainer_open_apply_stall_ms
			.unwrap_or(maintainer::OPEN_APPLY_STALL_MS)
	}

	pub fn maintainer_cold_open_timeout_ms(&self) -> u64 {
		self.maintainer_cold_open_timeout_ms
			.unwrap_or(maintainer::COLD_OPEN_TIMEOUT_MS)
	}

	pub fn maintainer_split_storage_timeout_ms(&self) -> u64 {
		self.maintainer_split_storage_timeout_ms
			.unwrap_or(maintainer::SPLIT_STORAGE_TIMEOUT_MS)
	}

	pub fn maintainer_materialize_max_backoff_ms(&self) -> u64 {
		self.maintainer_materialize_max_backoff_ms
			.unwrap_or(maintainer::MATERIALIZE_MAX_BACKOFF_MS)
	}

	pub fn maintainer_group_read_max_backoff_ms(&self) -> u64 {
		self.maintainer_group_read_max_backoff_ms
			.unwrap_or(maintainer::GROUP_READ_MAX_BACKOFF_MS)
	}

	pub fn maintainer_stop_holder_wait_ms(&self) -> u64 {
		self.maintainer_stop_holder_wait_ms
			.unwrap_or(maintainer::STOP_HOLDER_WAIT_MS)
	}

	pub fn maintainer_memtable_full_shed_after_ms(&self) -> u64 {
		self.maintainer_memtable_full_shed_after_ms
			.unwrap_or(maintainer::MEMTABLE_FULL_SHED_AFTER_MS)
	}

	pub fn maintainer_startup_readiness_warn_after_ms(&self) -> u64 {
		self.maintainer_startup_readiness_warn_after_ms
			.unwrap_or(maintainer::STARTUP_READINESS_WARN_AFTER_MS)
	}

	pub fn maintainer_startup_readiness_warn_interval_ms(&self) -> u64 {
		self.maintainer_startup_readiness_warn_interval_ms
			.unwrap_or(maintainer::STARTUP_READINESS_WARN_INTERVAL_MS)
	}

	pub fn maintainer_startup_readiness_sample_limit(&self) -> usize {
		self.maintainer_startup_readiness_sample_limit
			.unwrap_or(maintainer::STARTUP_READINESS_SAMPLE_LIMIT)
	}

	/// Mirrors the partition maintainer's own start checks, so a bad value fails at process
	/// startup instead of at every partition grant.
	fn validate_maintainer(&self) -> Result<()> {
		ensure_positive(
			"storage",
			&[
				(
					"maintainer_delete_sweep_retry_ms",
					self.maintainer_delete_sweep_retry_ms(),
				),
				(
					"maintainer_repair_quiet_ms",
					self.maintainer_repair_quiet_ms(),
				),
				(
					"maintainer_repair_open_wait_ms",
					self.maintainer_repair_open_wait_ms(),
				),
				(
					"maintainer_operation_timeout_ms",
					self.maintainer_operation_timeout_ms(),
				),
				(
					"maintainer_cold_io_timeout_ms",
					self.maintainer_cold_io_timeout_ms(),
				),
				("maintainer_retry_ms", self.maintainer_retry_ms()),
				(
					"maintainer_status_poll_ms",
					self.maintainer_status_poll_ms(),
				),
				(
					"maintainer_holder_check_after_ms",
					self.maintainer_holder_check_after_ms(),
				),
				(
					"maintainer_membership_holder_wait_ms",
					self.maintainer_membership_holder_wait_ms(),
				),
				(
					"maintainer_version_mismatch_hold_ms",
					self.maintainer_version_mismatch_hold_ms(),
				),
				(
					"maintainer_repair_timeout_ms",
					self.maintainer_repair_timeout_ms(),
				),
				(
					"maintainer_creation_retry_ms",
					self.maintainer_creation_retry_ms(),
				),
				(
					"maintainer_member_repair_max_backoff_ms",
					self.maintainer_member_repair_max_backoff_ms(),
				),
				("maintainer_max_log_bytes", self.maintainer_max_log_bytes()),
				(
					"maintainer_close_notice_wait_ms",
					self.maintainer_close_notice_wait_ms(),
				),
				(
					"maintainer_open_apply_lag_bytes",
					self.maintainer_open_apply_lag_bytes(),
				),
				(
					"maintainer_cold_open_timeout_ms",
					self.maintainer_cold_open_timeout_ms(),
				),
				(
					"maintainer_split_storage_timeout_ms",
					self.maintainer_split_storage_timeout_ms(),
				),
				(
					"maintainer_materialize_max_backoff_ms",
					self.maintainer_materialize_max_backoff_ms(),
				),
				(
					"maintainer_group_read_max_backoff_ms",
					self.maintainer_group_read_max_backoff_ms(),
				),
				(
					"maintainer_stop_holder_wait_ms",
					self.maintainer_stop_holder_wait_ms(),
				),
				(
					"maintainer_memtable_full_shed_after_ms",
					self.maintainer_memtable_full_shed_after_ms(),
				),
				(
					"maintainer_startup_readiness_warn_after_ms",
					self.maintainer_startup_readiness_warn_after_ms(),
				),
				(
					"maintainer_startup_readiness_warn_interval_ms",
					self.maintainer_startup_readiness_warn_interval_ms(),
				),
			],
		)?;
		ensure_positive(
			"storage",
			&[
				(
					"maintainer_max_delete_requests",
					self.maintainer_max_delete_requests(),
				),
				(
					"maintainer_max_delete_rows",
					self.maintainer_max_delete_rows(),
				),
				("maintainer_max_repairs", self.maintainer_max_repairs()),
				(
					"maintainer_listing_page_size",
					self.maintainer_listing_page_size(),
				),
				(
					"maintainer_max_rows_per_pass",
					self.maintainer_max_rows_per_pass(),
				),
				(
					"maintainer_max_flush_records",
					self.maintainer_max_flush_records(),
				),
				(
					"maintainer_max_forget_requests",
					self.maintainer_max_forget_requests(),
				),
				(
					"maintainer_max_status_requests",
					self.maintainer_max_status_requests(),
				),
				(
					"maintainer_max_status_batch_volumes",
					self.maintainer_max_status_batch_volumes(),
				),
				(
					"maintainer_max_trim_requests",
					self.maintainer_max_trim_requests(),
				),
			],
		)?;
		if self.maintainer_operation_timeout_ms() >= self.maintainer_creation_retry_ms() {
			bail!(
				"storage.maintainer_operation_timeout_ms must stay below storage.maintainer_creation_retry_ms"
			);
		}
		if self.maintainer_max_cold_io_bytes() < maintainer::MIN_COLD_BYTES {
			bail!(
				"storage.maintainer_max_cold_io_bytes must be at least {}, two of the largest cold reads with their keys",
				maintainer::MIN_COLD_BYTES
			);
		}
		if self.maintainer_max_pending_initial_bytes() < maintainer::MAX_INITIAL_BYTES {
			bail!(
				"storage.maintainer_max_pending_initial_bytes must be at least {}, the largest initial write of one creation",
				maintainer::MAX_INITIAL_BYTES
			);
		}
		if self.maintainer_membership_holder_wait_ms() < self.maintainer_holder_check_after_ms() {
			bail!(
				"storage.maintainer_membership_holder_wait_ms must be at least storage.maintainer_holder_check_after_ms"
			);
		}
		if self.maintainer_membership_holder_wait_ms() < self.maintainer_repair_quiet_ms() {
			bail!(
				"storage.maintainer_membership_holder_wait_ms must be at least storage.maintainer_repair_quiet_ms"
			);
		}
		ensure_min_le_max(
			"storage",
			&[
				(
					"maintainer_retry_ms",
					self.maintainer_retry_ms(),
					"maintainer_member_repair_max_backoff_ms",
					self.maintainer_member_repair_max_backoff_ms(),
				),
				(
					"maintainer_retry_ms",
					self.maintainer_retry_ms(),
					"maintainer_materialize_max_backoff_ms",
					self.maintainer_materialize_max_backoff_ms(),
				),
				(
					"maintainer_retry_ms",
					self.maintainer_retry_ms(),
					"maintainer_group_read_max_backoff_ms",
					self.maintainer_group_read_max_backoff_ms(),
				),
			],
		)?;
		Ok(())
	}

	/// Mirrors `TopologyConfig::validate` against the fixed cluster lease constants, so an
	/// invalid topology timing fails at config load instead of when topology starts.
	fn validate_topology(&self) -> Result<()> {
		ensure_positive_opt(
			"storage",
			&[
				(
					"topology_renew_interval_ms",
					self.topology_renew_interval_ms,
				),
				("topology_io_timeout_ms", self.topology_io_timeout_ms),
				(
					"topology_heartbeat_attempt_ms",
					self.topology_heartbeat_attempt_ms,
				),
				(
					"topology_discovery_interval_ms",
					self.topology_discovery_interval_ms,
				),
				("topology_boot_timeout_ms", self.topology_boot_timeout_ms),
				(
					"topology_discovery_timeout_ms",
					self.topology_discovery_timeout_ms,
				),
				("topology_lookup_ttl_ms", self.topology_lookup_ttl_ms),
				(
					"topology_watch_poll_interval_ms",
					self.topology_watch_poll_interval_ms,
				),
			],
		)?;
		ensure!(
			(1..=topology::MAX_LOOKUP_CONCURRENCY).contains(&self.topology_lookup_concurrency()),
			"storage.topology_lookup_concurrency must be between 1 and {}",
			topology::MAX_LOOKUP_CONCURRENCY
		);
		let renew_ms = self.topology_renew_interval_ms();
		let io_ms = self.topology_io_timeout_ms();
		let attempt_ms = self.topology_heartbeat_attempt_ms();
		let serving_ms =
			topology::lease_serving_ms(topology::LEASE_TTL_MS, topology::LEASE_SAFETY_MARGIN_MS);
		let degrade_after_ms = topology::lease_degrade_after_ms(
			topology::LEASE_TTL_MS,
			topology::LEASE_SAFETY_MARGIN_MS,
		);
		ensure!(
			renew_ms < degrade_after_ms,
			"storage.topology_renew_interval_ms ({renew_ms}) must stay below {degrade_after_ms} ms (half of the {serving_ms} ms serving window, after which the worker stops admitting new ownership and reports late renewals)"
		);
		ensure!(
			topology::LEASE_TTL_MS
				> topology::LEASE_SAFETY_MARGIN_MS
					.saturating_add(renew_ms)
					.saturating_add(io_ms),
			"storage.topology_renew_interval_ms ({renew_ms}) + storage.topology_io_timeout_ms ({io_ms}) must stay below {serving_ms} ms (fixed lease TTL minus safety margin)"
		);
		ensure!(
			topology::LEASE_TTL_MS
				> topology::LEASE_SAFETY_MARGIN_MS
					.saturating_add(renew_ms)
					.saturating_add(attempt_ms),
			"storage.topology_renew_interval_ms ({renew_ms}) + storage.topology_heartbeat_attempt_ms ({attempt_ms}) must stay below {serving_ms} ms (fixed lease TTL minus safety margin)"
		);
		let min_boot_exclusive_ms = topology::LEASE_TTL_MS
			.saturating_add(topology::LEASE_ZOMBIE_GRACE_MS)
			.saturating_add(topology::LEASE_STORE_TIMESTAMP_UNCERTAINTY_MS)
			.saturating_add(topology::LEASE_SAFETY_MARGIN_MS);
		ensure!(
			self.topology_boot_timeout_ms() > min_boot_exclusive_ms,
			"storage.topology_boot_timeout_ms must exceed {min_boot_exclusive_ms} ms to outlast a same-ID takeover wait"
		);
		ensure_min_le_max(
			"storage",
			&[(
				"topology_io_timeout_ms",
				io_ms,
				"topology_watch_poll_interval_ms",
				self.topology_watch_poll_interval_ms(),
			)],
		)?;
		Ok(())
	}

	pub fn validate(&self) -> Result<()> {
		self.balancing.validate()?;
		if let Some(zone) = &self.zone
			&& (zone.is_empty() || zone.len() > MAX_ZONE_BYTES)
		{
			bail!("storage.zone must be between 1 and {MAX_ZONE_BYTES} bytes");
		}
		if self.auto_provision_tablets == Some(0) {
			bail!("storage.auto_provision_partitions must be greater than 0");
		}
		self.validate_maintainer()?;
		self.validate_topology()?;
		let listed_after_death_ms = topology::LEASE_TTL_MS
			.saturating_add(self.topology_renew_interval_ms())
			.saturating_add(topology::LEASE_ZOMBIE_GRACE_MS);
		ensure!(
			self.balancing.destination_stability_ms > listed_after_death_ms,
			"storage.balancing.destination_stability_ms must exceed {listed_after_death_ms} ms (fixed lease TTL + storage.topology_renew_interval_ms + takeover grace)"
		);
		let min_learning_deadline_ms = self
			.maintainer_membership_holder_wait_ms()
			.saturating_add(coordinator::LEARNING_COPY_MARGIN_MS);
		if self.learning_deadline_ms() < min_learning_deadline_ms {
			bail!(
				"storage.learning_deadline_ms must be at least {min_learning_deadline_ms}: the partition maintainer waits storage.maintainer_membership_holder_wait_ms for a held writer to match a learner, and a shorter Learning phase aborts replacements that are still making progress"
			);
		}
		ensure_positive(
			"storage",
			&[
				("stop_poll_ms", self.stop_poll_ms()),
				("stop_timeout_ms", self.stop_timeout_ms()),
				("stop_teardown_ms", self.stop_teardown_ms()),
				("manifest_refresh_ms", self.manifest_refresh_ms()),
				(
					"volume_request_timeout_ms",
					self.volume_request_timeout_ms(),
				),
			],
		)?;
		ensure_positive(
			"storage",
			&[
				("log_request_capacity", self.log_request_capacity()),
				(
					"log_client_inflight_per_worker",
					self.log_client_inflight_per_worker(),
				),
				(
					"coordinator_request_capacity",
					self.coordinator_request_capacity(),
				),
				("volume_request_capacity", self.volume_request_capacity()),
			],
		)?;
		self.volume_client.validate()?;
		self.heartbeat_gc.validate()?;
		self.filesystem.validate()?;
		self.checkpoints.validate()?;
		self.forks.validate()?;
		self.events.validate()?;
		self.groups.validate()?;
		ensure_positive_opt(
			"storage",
			&[
				("idle_unload_after_ms", self.idle_unload_after_ms),
				("write_to_cold_after_ms", self.write_to_cold_after_ms),
				("command_timeout_ms", self.command_timeout_ms),
				("read_session_idle_ms", self.read_session_idle_ms),
				(
					"read_cursor_session_idle_ms",
					self.read_cursor_session_idle_ms,
				),
				("read_session_max_ms", self.read_session_max_ms),
				(
					"coordinator_operation_timeout_ms",
					self.coordinator_operation_timeout_ms,
				),
				("coordinator_retry_ms", self.coordinator_retry_ms),
				("manifest_read_timeout_ms", self.manifest_read_timeout_ms),
				(
					"startup_readiness_recheck_ms",
					self.startup_readiness_recheck_ms,
				),
			],
		)?;
		ensure_positive_opt(
			"storage",
			&[
				("max_read_sessions", self.max_read_sessions),
				("coordinator_max_requests", self.coordinator_max_requests),
				("flush_stage_concurrency", self.flush_stage_concurrency),
				("store_volume_lock_stripes", self.store_volume_lock_stripes),
			],
		)?;
		ensure_positive_opt(
			"storage",
			&[
				("max_cold_reads", self.max_cold_reads),
				("max_background_cold_reads", self.max_background_cold_reads),
				("max_base_reads", self.max_base_reads),
				("store_max_keyed_in_flight", self.store_max_keyed_in_flight),
				("store_max_flush_staging", self.store_max_flush_staging),
				("store_max_flush_uploads", self.store_max_flush_uploads),
				(
					"store_admission_scan_limit",
					self.store_admission_scan_limit,
				),
				("maintainer_inbox_capacity", self.maintainer_inbox_capacity),
				("maintainer_max_requests", self.maintainer_max_requests),
				(
					"maintainer_max_queued_opens",
					self.maintainer_max_queued_opens,
				),
				(
					"maintainer_max_loaded_volumes",
					self.maintainer_max_loaded_volumes,
				),
			],
		)?;
		if self
			.write_to_cold_above_bytes
			.is_some_and(|bytes| !(1..=256 * 1024 * 1024).contains(&bytes))
		{
			bail!("storage.write_to_cold_above_bytes must be between 1 and 268435456 (256 MiB)");
		}
		if self.store_max_flush_uploads.unwrap_or(2) < self.store_max_flush_staging.unwrap_or(1) {
			bail!(
				"storage.store_max_flush_uploads must be at least storage.store_max_flush_staging"
			);
		}
		ensure_min_le_max(
			"storage",
			&[
				(
					"read_session_idle_ms",
					self.read_session_idle_ms(),
					"read_session_max_ms",
					self.read_session_max_ms(),
				),
				(
					"read_cursor_session_idle_ms",
					self.read_cursor_session_idle_ms(),
					"read_session_max_ms",
					self.read_session_max_ms(),
				),
			],
		)?;
		if self.endpoint_cache_capacity() == 0
			|| i64::try_from(self.endpoint_cache_capacity()).is_err()
		{
			bail!("storage.endpoint_cache_capacity must be between 1 and i64::MAX");
		}
		if self.membership_refresh_cooldown().is_zero() {
			bail!("storage.membership_refresh_cooldown_ms must be greater than 0");
		}
		if self.lookup_request_capacity() == 0
			|| i64::try_from(self.lookup_request_capacity()).is_err()
		{
			bail!("storage.lookup_request_capacity must be between 1 and i64::MAX");
		}
		if !(1..=1_024).contains(&self.durable_max_events_per_commit()) {
			bail!("storage.durable_max_events_per_commit must be between 1 and 1024");
		}
		self.cold_store.validate()?;
		self.kv_commands.validate()?;
		self.log_shard.validate()?;
		Ok(())
	}
}

/// Static partition placement policy; membership and lease timings remain topology-owned.
#[derive(Debug, Serialize, Deserialize, Clone, JsonSchema)]
#[serde(default, deny_unknown_fields)]
#[schemars(rename = "PartitionBalancingConfig")]
pub struct TabletBalancingConfig {
	/// Whether the partition coordinator places, splits and replaces partitions on its own. When
	/// disabled, the layout changes only through operator commands: a new cluster gets no
	/// first partition until an operator creates one, and a missing worker is never replaced.
	pub enabled: bool,
	#[serde(rename = "partitions_per_core")]
	pub tablets_per_core: u32,
	/// How long a new worker must be listed in discovery, and pass one disk probe, before the
	/// coordinator places partitions on it. Must exceed the topology worker lease plus one renewal
	/// and the takeover grace, about 35 s, so a worker that crashes soon after it first appears has
	/// left discovery before it qualifies. Startup refuses a shorter value.
	pub destination_stability_ms: u64,
	/// How long an assigned worker must be missing from discovery before its replicas are
	/// replaced. Counted from when discovery drops it, which is itself one lease after its
	/// last renewal.
	pub missing_worker_ms: u64,
	/// How long an assigned worker that exited after receiving a durable stop permit may stay
	/// missing from discovery before the balancer shrinks its replica sets or treats it as gone.
	/// Defaults to 600000 ms (10 minutes), or `missing_worker_ms` if larger. Must be at least
	/// `missing_worker_ms`.
	pub planned_stop_missing_worker_ms: Option<u64>,
	/// Maximum concurrent disk admission requests made by the partition coordinator.
	pub max_disk_probes: u32,
}
impl Default for TabletBalancingConfig {
	fn default() -> Self {
		Self {
			enabled: true,
			tablets_per_core: 2,
			destination_stability_ms: 60_000,
			missing_worker_ms: 120_000,
			planned_stop_missing_worker_ms: None,
			max_disk_probes: 4,
		}
	}
}
impl TabletBalancingConfig {
	/// Unit conversion for the CPU capacity advertised by storage workers.
	pub const MILLICORES_PER_CORE: u32 = 1000;

	/// Default grace period for a worker that exited under a durable planned-stop permit before
	/// its replicas are shrunk or treated as gone.
	pub const DEFAULT_PLANNED_STOP_MISSING_WORKER_MS: u64 = 600_000;

	pub fn planned_stop_missing_worker_ms(&self) -> u64 {
		self.planned_stop_missing_worker_ms.unwrap_or_else(|| {
			self.missing_worker_ms
				.max(Self::DEFAULT_PLANNED_STOP_MISSING_WORKER_MS)
		})
	}

	pub fn validate(&self) -> Result<()> {
		ensure_positive(
			"storage.balancing",
			&[
				("partitions_per_core", self.tablets_per_core),
				("max_disk_probes", self.max_disk_probes),
			],
		)?;
		ensure_positive(
			"storage.balancing",
			&[
				("destination_stability_ms", self.destination_stability_ms),
				("missing_worker_ms", self.missing_worker_ms),
			],
		)?;
		if let Some(planned_ms) = self.planned_stop_missing_worker_ms {
			ensure_min_le_max(
				"storage.balancing",
				&[(
					"missing_worker_ms",
					self.missing_worker_ms,
					"planned_stop_missing_worker_ms",
					planned_ms,
				)],
			)?;
		}
		Ok(())
	}
}

/// Which partition store operations take volume lock stripes.
#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StoreVolumeLocks {
	/// Only work the maintainer core does not order takes a stripe.
	Core,
	/// Every store operation takes its volumes' stripes.
	Stripes,
}

/// Block compression for cold-store SSTs.
#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ColdStoreCompression {
	None,
	Lz4,
}

/// Optional overrides for topology's bounded heartbeat cleanup service, which runs under the
/// storage owner's singleton election. Topology defines the resolved defaults.
#[derive(Debug, Serialize, Deserialize, Clone, Default, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HeartbeatGcConfig {
	/// Defaults to 24 hours; clean shutdown markers remain available during this window.
	pub retention_ms: Option<u64>,
	/// LIST entries examined per batch, 1 to 1000. Defaults to 128.
	pub batch_size: Option<usize>,
	/// Conditional deletes in flight per batch, 1 to `batch_size`. Defaults to 4.
	pub delete_concurrency: Option<usize>,
	/// Time budget of one batch. Defaults to 2 seconds.
	pub batch_timeout_ms: Option<u64>,
	/// Pause between the batches of one pass. Defaults to 10 seconds.
	pub batch_interval_ms: Option<u64>,
	/// Time between the starts of consecutive passes over both heartbeat prefixes. Defaults
	/// to one hour.
	pub pass_interval_ms: Option<u64>,
}

impl HeartbeatGcConfig {
	/// Rejects zero and out-of-range bounds. Retention against the lease timing, and the
	/// concurrency against a defaulted batch size, are checked where the collector starts,
	/// because topology owns those defaults.
	fn validate(&self) -> Result<()> {
		ensure_positive_opt(
			"storage.heartbeat_gc",
			&[
				("retention_ms", self.retention_ms),
				("batch_timeout_ms", self.batch_timeout_ms),
				("batch_interval_ms", self.batch_interval_ms),
				("pass_interval_ms", self.pass_interval_ms),
			],
		)?;
		ensure_positive_opt(
			"storage.heartbeat_gc",
			&[
				("batch_size", self.batch_size),
				("delete_concurrency", self.delete_concurrency),
			],
		)?;
		if self.batch_size.is_some_and(|size| size > 1000) {
			bail!("storage.heartbeat_gc.batch_size must be 1..=1000");
		}
		if let (Some(concurrency), Some(size)) = (self.delete_concurrency, self.batch_size) {
			if concurrency > size {
				bail!(
					"storage.heartbeat_gc.delete_concurrency must not exceed storage.heartbeat_gc.batch_size"
				);
			}
		}

		Ok(())
	}
}

/// Optional process ownership overrides; the volume client defines the resolved defaults.
#[derive(Debug, Serialize, Deserialize, Clone, Default, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct VolumeClientConfig {
	/// Volumes one engine process holds open at once; defaults to 32768. A held volume costs
	/// about 14 KiB of client state and under 64 KiB with its filesystem owner, so the default
	/// stays under 2 GiB. Page caches are bounded separately by the process cache budget.
	pub max_loaded_volumes: Option<usize>,
	pub max_requests: Option<usize>,
	pub max_volume_key_bytes: Option<usize>,
	pub sweep_interval_ms: Option<u64>,
	pub close_after_idle_ms: Option<u64>,
	/// Time an open waits for volume recovery before failing; defaults to 3000 ms.
	pub open_timeout_ms: Option<u64>,
	/// Codec for logged write payloads: `lz4` (the default) or `none`. Each log entry records
	/// its codec, so changing this affects only new writes.
	pub payload_codec: Option<VolumePayloadCodec>,
	/// Deadline in milliseconds for one claim round against a volume's log replicas. Must be
	/// greater than 0. Defaults to 2000.
	pub claim_timeout_ms: Option<u64>,
	/// Maximum claim rounds a volume open attempts before failing. Must be greater than 0.
	/// Defaults to 5.
	pub claim_attempts: Option<u32>,
	/// Deadline in milliseconds for a quorum of log replicas to acknowledge a write. Must be
	/// greater than 0. Defaults to 3000.
	pub quorum_timeout_ms: Option<u64>,
	/// Maximum time in milliseconds a held volume may make no write progress before its client
	/// fails it. Must be greater than 0. Defaults to 30000.
	pub stall_timeout_ms: Option<u64>,
	/// Deadline in milliseconds for a recovering client to finish replaying and committing
	/// unconfirmed tail entries to remaining log replicas. Must be greater than 0. Defaults to
	/// 10000.
	pub finish_recovery_timeout_ms: Option<u64>,
	/// Maximum queued writes one volume holds before refusing new writes. Must be greater than 0.
	/// Defaults to 1024.
	pub max_pending_writes: Option<u32>,
	/// Maximum queued write payload bytes one volume may buffer in memory. Must be greater than
	/// 0. Defaults to 67108864 (64 MiB).
	pub max_memory_bytes: Option<u64>,
	/// Maximum write appends one volume keeps in flight per log replica. Must be greater than 0.
	/// Defaults to 16.
	pub max_in_flight_appends: Option<u32>,
	/// Maximum idle volumes released in a single volume-client sweep. Must be greater than 0.
	/// Defaults to 32.
	pub max_idle_releases: Option<usize>,
	/// Initial wait in milliseconds of the doubling backoff between failed replica repair
	/// attempts for a volume. Must be greater than 0 and at most `repair_backoff_max_ms`.
	/// Defaults to 50.
	pub repair_backoff_base_ms: Option<u64>,
	/// Maximum wait in milliseconds of the doubling backoff between failed replica repair
	/// attempts for a volume. Must be at least `repair_backoff_base_ms`. Defaults to 3000.
	pub repair_backoff_max_ms: Option<u64>,
}

/// Codec for a volume's logged write payloads.
#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum VolumePayloadCodec {
	None,
	Lz4,
}

impl VolumeClientConfig {
	fn validate(&self) -> Result<()> {
		ensure_positive_opt(
			"storage.volume_client",
			&[
				("max_loaded_volumes", self.max_loaded_volumes),
				("max_requests", self.max_requests),
				("max_volume_key_bytes", self.max_volume_key_bytes),
				("max_idle_releases", self.max_idle_releases),
			],
		)?;
		ensure_positive_opt(
			"storage.volume_client",
			&[
				("sweep_interval_ms", self.sweep_interval_ms),
				("close_after_idle_ms", self.close_after_idle_ms),
				("open_timeout_ms", self.open_timeout_ms),
				("claim_timeout_ms", self.claim_timeout_ms),
				("quorum_timeout_ms", self.quorum_timeout_ms),
				("stall_timeout_ms", self.stall_timeout_ms),
				(
					"finish_recovery_timeout_ms",
					self.finish_recovery_timeout_ms,
				),
				("max_memory_bytes", self.max_memory_bytes),
				("repair_backoff_base_ms", self.repair_backoff_base_ms),
				("repair_backoff_max_ms", self.repair_backoff_max_ms),
			],
		)?;
		ensure_positive_opt(
			"storage.volume_client",
			&[
				("claim_attempts", self.claim_attempts),
				("max_pending_writes", self.max_pending_writes),
				("max_in_flight_appends", self.max_in_flight_appends),
			],
		)?;
		ensure_min_le_max(
			"storage.volume_client",
			&[(
				"repair_backoff_base_ms",
				self.repair_backoff_base_ms
					.unwrap_or(volume_client::REPAIR_BACKOFF_BASE_MS),
				"repair_backoff_max_ms",
				self.repair_backoff_max_ms
					.unwrap_or(volume_client::REPAIR_BACKOFF_MAX_MS),
			)],
		)?;
		Ok(())
	}
}

/// The log shard owns resolved defaults and validates relationships between these limits.
#[derive(Debug, Serialize, Deserialize, Clone, Default, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LogShardConfig {
	pub max_memory_requests: Option<u32>,
	pub inbox_capacity: Option<usize>,
	pub max_memory_bytes: Option<u64>,
	pub max_batch_bytes: Option<u32>,
	pub max_write_bytes: Option<u64>,
	/// Disk bytes the shard's log may hold. When unset, a storage worker sizes it from the
	/// free space of its filesystem at startup, shared with the cold-store disk cache.
	pub max_disk_bytes: Option<u64>,
	/// Early cold-write watermark, 1..99 percent of the disk cap; defaults to 75.
	pub write_to_cold_at_disk_percent: Option<u8>,
	/// Memory, in bytes, that one log shard's loaded replicas may hold, charged at 1.5 KiB per
	/// replica, the measured heap of a quiet loaded replica with headroom. A load past it is
	/// refused as `too_many_loaded_volumes`, a typed refusal its open retries. The default of
	/// 1.5 GiB holds 1,048,576 replicas (default 1.5 GiB).
	pub max_loaded_volume_bytes: Option<u64>,
	/// A count backstop to `max_loaded_volume_bytes`; unset by default, so the byte budget alone
	/// sets the shard's replica cap.
	pub max_loaded_volumes: Option<u32>,
	pub write_to_disk_timeout_ms: Option<u64>,
	/// How long log shard recovery may go without finishing another file before the shard
	/// fails (default 120 s). It does not bound the whole scan, which grows with the log.
	pub recovery_timeout_ms: Option<u64>,
	pub manifest_refresh_timeout_ms: Option<u64>,
	pub checkpoint_timeout_ms: Option<u64>,
	pub remove_segments_timeout_ms: Option<u64>,
	pub segment_bytes: Option<u64>,
	/// Writes log segments into files zero-filled to `segment_bytes` ahead of use, so each
	/// commit overwrites allocated blocks and syncs only its data instead of journaling a
	/// file size change. On the load cluster's disks this halves the sync and commit latency.
	/// The unused allocation of the active segment and one spare segment count toward
	/// `max_disk_bytes`. Each write also records, in a header slot synced with it, how far
	/// earlier syncs reached, so a disk that returns synced pages as zeros is reported as
	/// corruption rather than read as free space. Needs `segment_bytes` above 8 KiB.
	/// Defaults to true.
	pub preallocate_segments: Option<bool>,
	pub checkpoint_bytes: Option<u64>,
	/// Encoded bytes of synced log entry payloads the shard keeps in memory for reads;
	/// defaults to a sixteenth of `max_memory_bytes`. Older payloads are read from disk. It is
	/// a soft limit: the reported usage also counts payloads not yet synced, which only
	/// `max_memory_bytes` bounds, so usage can exceed it under write load.
	pub max_retained_payload_bytes: Option<u64>,
	/// Synced payload bytes one volume replica keeps after each disk write; defaults to
	/// 32 KiB.
	pub max_retained_payload_bytes_per_volume: Option<u64>,
	/// How long a volume replica appends nothing before its synced payloads leave memory;
	/// defaults to 5000.
	pub release_idle_payloads_after_ms: Option<u64>,
	/// Most reads waiting on the shard's disk at once; a read that needs disk beyond it is
	/// rejected as overloaded and retried by the caller. Defaults to 256.
	pub max_disk_reads: Option<u32>,
	/// Disk reads executing at once beside the shard's write queue. Each holds one scan
	/// buffer of two maximum batches from `max_memory_bytes`. Defaults to 8.
	pub disk_read_concurrency: Option<u32>,
	/// Longest wait, in milliseconds, of a request other than an append in the shard's
	/// inbox. A request that waited longer is refused as overloaded before any work, with a
	/// retry hint, so a saturated shard sheds load instead of queueing past the volume
	/// client's quorum timeout. Defaults to 1000.
	pub max_admission_wait_ms: Option<u64>,
	/// The same bound for appends, commit announcements, trims and forgets, which carry
	/// writes a volume client already admitted or free memory and disk, so opens and other
	/// new work are shed first. At least `max_admission_wait_ms` and just under the volume
	/// client's 2 s append timeout, past which the client has resent the append anyway.
	/// Defaults to 1800.
	pub max_append_admission_wait_ms: Option<u64>,
	/// Retry hint, in milliseconds, on a request refused because the inbox or a request
	/// budget is full. Defaults to 100.
	pub overload_retry_after_ms: Option<u64>,
	/// Coalescing delay in milliseconds that the log shard holds a replica's status notice to
	/// batch additional appends into it. Set to 0 to send each notice immediately. Defaults to
	/// 100.
	pub append_notice_delay_ms: Option<u64>,
	/// Maximum bytes of committed log entries inlined per volume in one status notice to the
	/// partition maintainer. Set to 0 to disable inlining (the maintainer then reads entries on
	/// demand). Must be at most 4294967295 (u32::MAX). Defaults to 65536 (64 KiB).
	pub max_notice_entry_bytes: Option<u64>,
	/// Maximum total bytes of inlined committed log entries carried across all volumes in one
	/// batched status notice request. Must be greater than 0. Defaults to 1048576 (1 MiB).
	pub max_notice_request_entry_bytes: Option<u64>,
	/// Deadline in milliseconds for one status notice request from the log shard to a partition
	/// maintainer. Must be greater than 0 and should exceed `storage.volume_request_timeout_ms`.
	/// Defaults to 10000.
	pub notice_timeout_ms: Option<u64>,
	/// Initial wait in milliseconds of the doubling backoff before resending a failed status
	/// notice. Must be greater than 0 and at most `notice_retry_max_ms`. Defaults to 500.
	pub notice_retry_base_ms: Option<u64>,
	/// Maximum wait in milliseconds of the doubling backoff before resending a failed status
	/// notice. Must be at least `notice_retry_base_ms`. Defaults to 30000.
	pub notice_retry_max_ms: Option<u64>,
	/// Duration in milliseconds an in-flight disk write must run before the log shard treats it
	/// as slow-disk evidence and shrinks the queued write batch limit to match the observed disk
	/// rate. Must be greater than 0. Defaults to 100.
	pub slow_write_ms: Option<u64>,
}

impl LogShardConfig {
	/// Rejects zero bounds for the notice settings; the log shard validates the rest of its
	/// limits and their relationships when it starts.
	fn validate(&self) -> Result<()> {
		ensure_positive_opt(
			"storage.log_shard",
			&[
				(
					"max_notice_request_entry_bytes",
					self.max_notice_request_entry_bytes,
				),
				("notice_timeout_ms", self.notice_timeout_ms),
				("notice_retry_base_ms", self.notice_retry_base_ms),
				("notice_retry_max_ms", self.notice_retry_max_ms),
				("slow_write_ms", self.slow_write_ms),
			],
		)?;
		ensure_min_le_max(
			"storage.log_shard",
			&[(
				"notice_retry_base_ms",
				self.notice_retry_base_ms
					.unwrap_or(log_shard::NOTICE_RETRY_BASE_MS),
				"notice_retry_max_ms",
				self.notice_retry_max_ms
					.unwrap_or(log_shard::NOTICE_RETRY_MAX_MS),
			)],
		)?;
		if self
			.max_notice_entry_bytes
			.is_some_and(|bytes| bytes > u32::MAX as u64)
		{
			bail!("storage.log_shard.max_notice_entry_bytes must fit in 32 bits");
		}
		Ok(())
	}
}

/// SlateDB caches shared by every cold-store database of one engine process.
///
/// These budgets are separate from those of the log shard, filesystems, and KV volumes.
#[derive(Debug, Serialize, Deserialize, Clone, Default, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ColdStoreConfig {
	/// Data block cache bytes for the whole process. Defaults to 1/16 of available RAM on a
	/// host with up to 8 GiB. A larger host also shares out the RAM that
	/// `unflushed_budget_bytes` and `filesystem.max_process_cache_bytes` leave unclaimed once
	/// they reach their 1 GiB caps: first to the `meta_cache_bytes` default until it equals this
	/// one, then evenly to both, so the four budgets together stay at about a third of RAM. That
	/// is 1.75 GiB with 16 GiB of RAM, 4.5 GiB with 32 GiB and 10 GiB with 64 GiB. On such a
	/// host, raising either of those two budgets above 1 GiB takes the added bytes out of these
	/// two defaults, which never go below 1/16 and 1/32 of RAM.
	pub block_cache_bytes: Option<u64>,
	/// Index, filter and statistics cache bytes for the whole process. Defaults to 1/32 of
	/// available RAM on a host with up to 8 GiB, and grows to the size of the default
	/// `block_cache_bytes` on a larger one: 1.75 GiB with 16 GiB of RAM, 4.5 GiB with 32 GiB and
	/// 10 GiB with 64 GiB. Raise it when the indexes and filters of the process's cold data
	/// outgrow it, since every read needs them.
	/// An index miss loads and decodes the SST's whole index, about 2% of its size.
	pub meta_cache_bytes: Option<u64>,
	/// Unflushed memtable bytes for the whole process, split evenly across the partitions this
	/// worker maintains (capped per partition by `max_partition_unflushed_bytes`, default
	/// 512 MiB). Defaults to 1/8 of available RAM, up to 1 GiB.
	pub unflushed_budget_bytes: Option<u64>,
	/// Concurrent compactions per partition database, within the process limits of
	/// `max_process_compactions` and `max_process_merges`. Space reclamation needs at least 2,
	/// so flushed SSTs keep draining beside a rewrite. With 2 or more, one always stays free of
	/// merges of sorted runs, unless L0 cannot drain before one ends. Must be greater than 0.
	/// Defaults to 2.
	pub max_concurrent_compactions: Option<usize>,
	/// Compactions of any kind that run at once in the process, across every partition it
	/// maintains. Further ones wait in line. Must be at least 2 and greater than
	/// `max_process_merges`. Defaults to the number of CPUs the process may use, within its
	/// cgroup CPU limit, but at least 3 and at least one more than a configured
	/// `max_process_merges`.
	pub max_process_compactions: Option<usize>,
	/// How many of `max_process_compactions` may merge sorted runs at once, space-reclamation
	/// rewrites included. The rest stay available to compactions that drain L0, whose delay
	/// stalls writes. A space-reclamation rewrite starts only while it leaves another merge
	/// free, except with a limit of 1, where a rewrite may take the only one and other merges
	/// wait until it ends. Must be greater than 0 and less than `max_process_compactions`.
	/// Defaults to half of `max_process_compactions` but at least 2, or 1 when
	/// `max_process_compactions` is 2.
	pub max_process_merges: Option<usize>,
	/// L0 SSTs a partition database holds before SlateDB stalls memtable flushes until a
	/// compaction drains them. One compaction takes up to this many sources, so it drains a
	/// full L0 at once. Higher values absorb flush bursts at the cost of more SSTs per read.
	/// Defaults to 16.
	pub l0_max_ssts: Option<usize>,
	/// Largest SST a compaction writes before it starts the next one. A read whose index is
	/// not cached loads and decodes the SST's whole index, about 2% of the SST's bytes, so
	/// smaller compacted SSTs keep that cost small once the indexes of a growing database
	/// outgrow `meta_cache_bytes`. Defaults to 16 MiB.
	pub compacted_sst_bytes: Option<u64>,
	/// Directory for the local disk cache of cold-store object parts. Defaults to
	/// `cold-cache` inside `storage.log_directory`. Its contents are disposable.
	pub disk_cache_directory: Option<std::path::PathBuf>,
	/// Disk cache capacity in bytes; 0 disables the cache. When unset, a storage worker
	/// sizes it from the free space of its filesystem at startup, next to the log shard.
	pub disk_cache_bytes: Option<u64>,
	/// Bytes fetched per cache miss and stored per cache file, a multiple of 1 KiB.
	/// Defaults to 1 MiB.
	pub disk_cache_part_bytes: Option<u64>,
	/// Writes each SST a partition flush uploads into the disk cache as well, so its first reads
	/// are local. Defaults to true.
	pub disk_cache_on_flush: Option<bool>,
	/// Writes each SST a compaction uploads into the disk cache as well. Compaction output of
	/// large databases is mostly cold, and caching it costs local disk writes on the disk the
	/// log shard shares, so write-heavy deployments turn it off. Defaults to true.
	pub disk_cache_on_compaction: Option<bool>,
	/// Interval in milliseconds at which each partition database's SlateDB compactor polls for
	/// compaction work. Must be greater than 0. Defaults to 5000.
	pub compactor_poll_interval_ms: Option<u64>,
	/// Interval in milliseconds at which each partition database rereads its SlateDB manifest.
	/// Must be greater than 0. Defaults to 5000.
	pub manifest_poll_interval_ms: Option<u64>,
	/// Interval in milliseconds at which a running compaction commits progress to the SlateDB
	/// manifest. Must be greater than 0. Defaults to 250.
	pub compactor_commit_interval_ms: Option<u64>,
	/// Minimum number of L0 SSTs required to trigger a compaction. Must be at least 2 and at most
	/// `l0_max_ssts`. Defaults to 4.
	pub min_compaction_sources: Option<usize>,
	/// How many times the smallest sorted run of a group an older run may be and still join that
	/// group's merge. At least 1. Defaults to 8; SlateDB's own default is 4.
	///
	/// A merge needs `min_compaction_sources` neighbouring runs that pass this test, so a run
	/// more than this many times its newer neighbours is a wall: the runs in front of it wait
	/// until they have merged and grown to within the threshold. A partition's flushes vary
	/// widely in size, so at 4 walls are common and its run count climbs without limit, while
	/// every read checks a filter in nearly every run.
	///
	/// Why 8. Replaying a day of the real run history of each partition of a busy cluster:
	///
	/// | Threshold | Mean runs | Most runs | Bytes compaction writes |
	/// |---|---|---|---|
	/// | 4 | 21.7 | 85 | 1.0x |
	/// | 8 | 8.3 | 19 | 1.1x |
	/// | 16 | 6.6 | 10 | 1.2x |
	///
	/// 8 takes most of the gain for a tenth more rewriting. 16 adds little, and it has more of
	/// the cost below.
	///
	/// What a higher threshold costs. Larger runs are rewritten along with the small ones they
	/// are grouped with. And an ordinary merge takes in a partition's oldest run once
	/// `min_compaction_sources - 1` newer runs are each within the threshold of it: with 4
	/// sources that is newer data of at least 75% of the oldest run at a threshold of 4, 37.5%
	/// at 8 and 19% at 16. Below `reclaim_amplification_percent` that merge comes before the
	/// paced rewrite and is not paced by the `reclaim_*` settings. It needs three large runs of
	/// similar size, which steady small writes do not produce and a bulk load can.
	///
	/// Raise this before lowering `sorted_run_consolidation_threshold`: this lowers the usual
	/// count, and that only caps it, at the price of rewriting a partition's newest run on
	/// every drain once the partition sits at the cap.
	///
	/// Watch the mean of `depot_cold_store_sorted_runs` and `depot_cold_store_sorted_runs_max`
	/// for the count, and `depot_cold_store_slatedb_bytes_total` with `stat="compacted"`
	/// against `stat="l0_flush"` for the cost. `depot_cold_store_include_size_threshold` reports
	/// the value a worker runs with.
	pub include_size_threshold: Option<f64>,
	/// Sorted runs a partition database may hold before compaction merges its newest runs
	/// whatever their sizes. 0 turns this off; otherwise at least 2. Defaults to 48.
	///
	/// Size-tiered compaction only merges `min_compaction_sources` neighbouring runs of similar
	/// size, and nothing else bounds the number of runs: a space-reclamation rewrite waits for
	/// bytes, not for a count. A partition's flushes vary from a few KiB to a few MiB, and a
	/// large run that lands in front of fewer than `min_compaction_sources - 1` smaller ones
	/// leaves all of them waiting, so the count climbs while the partition stays far below
	/// `reclaim_amplification_percent`. Every read checks a filter in nearly every run, so the
	/// count sets read CPU.
	///
	/// Above this count, a compaction that finds no similar-sized group merges the newest runs
	/// instead, just enough of them to return to the count and at most `l0_max_ssts` at once.
	///
	/// This is a ceiling, not the way to keep the count low. A partition that reaches it stays
	/// at it: each drain's new run is merged into the run before it, which is rewritten every
	/// time and grows until size-tiered compaction or a rewrite for amplification takes it. 48
	/// is high enough that only a partition far above the usual count reaches it, and low
	/// enough to bound read cost. A lower value puts more partitions at the ceiling and costs
	/// more of those rewrites. To lower the usual count instead, lower
	/// `min_compaction_sources`, which lets smaller groups of similar runs merge.
	///
	/// Watch `depot_cold_store_sorted_runs_max` against
	/// `depot_cold_store_sorted_run_consolidation_threshold`: a partition above the threshold
	/// for long is either mid-rewrite, which holds its other merges back, or not getting merge
	/// permits. The count of
	/// `depot_cold_store_compaction_admission_wait_seconds` with `kind="merge"` and the
	/// compaction output in `depot_cold_store_slatedb_bytes_total` show what they cost.
	pub sorted_run_consolidation_threshold: Option<usize>,
	/// Maximum unflushed memtable bytes a single partition database may hold, capped by its share
	/// of `unflushed_budget_bytes`. Must be at least 2, and must exceed `l0_sst_bytes` when
	/// `l0_sst_bytes` is explicitly set. Defaults to 536870912 (512 MiB).
	pub max_partition_unflushed_bytes: Option<u64>,
	/// Memtable size in bytes at which SlateDB flushes an L0 SST (a partition flush pass starts
	/// at three quarters of this size; at runtime capped to half the partition's share of
	/// `unflushed_budget_bytes`). Must be greater than 0 and less than
	/// `max_partition_unflushed_bytes`. Defaults to 67108864 (64 MiB).
	pub l0_sst_bytes: Option<u64>,
	/// Maximum concurrent cold-store space-reclamation probes and merges one storage worker runs
	/// across its partitions. Probes look for deletes a rewrite can drop, and only in partitions
	/// that hold at most `reclaim_pace_bytes`. 0 turns space reclamation off: no new rewrite
	/// starts, neither for a delete nor for amplification, so overwritten versions and deleted
	/// rows stay until ordinary compaction happens to merge them. A rewrite that already started
	/// runs to completion, including one this worker takes over from a partition's previous
	/// owner. Defaults to 2.
	pub reclaim_concurrency: Option<usize>,
	/// Minimum interval in milliseconds between full-segment space-reclamation rewrites of a
	/// single partition. It is also the least time a partition database stays open before its
	/// first rewrite, the longest a rewrite for amplification waits for an empty L0, and how long one
	/// of the `reclaim_concurrency` merge permits stays reserved for a rewrite that has not
	/// started merging. Must be greater than 0. Defaults to 900000 (15 minutes).
	pub reclaim_min_interval_ms: Option<u64>,
	/// Compacted bytes a single partition's space-reclamation rewrites may take per
	/// `reclaim_min_interval_ms`. A rewrite takes every sorted run of the partition, so a
	/// partition that holds more waits proportionally longer before its next rewrite: with the
	/// defaults, one holding 8 GiB is rewritten at most every 16 hours. The wait is kept in
	/// memory while the partition is open, so a restart or a move to another worker allows one
	/// rewrite after `reclaim_min_interval_ms` plus, for a partition that holds more than this, a
	/// random time up to that longer wait or four times `reclaim_min_interval_ms`, whichever is
	/// shorter. With the defaults that is 15 minutes plus up to one hour. A partition that holds
	/// more is also rewritten for amplification only, never searched or rewritten for a single
	/// delete. Must be greater than 0. Defaults to 134217728 (128 MiB).
	pub reclaim_pace_bytes: Option<u64>,
	/// Maximum compacted bytes rewritten in a single space-reclamation compaction pass. A
	/// partition that holds more is never rewritten, so it keeps the overwritten versions and
	/// deleted rows of its oldest sorted run for as long as it is above the limit. Must be
	/// greater than 0. Defaults to no limit, which leaves `reclaim_pace_bytes` to bound the
	/// cost of rewriting a large partition.
	pub reclaim_max_input_bytes: Option<u64>,
	/// Rewrites an idle partition's sorted runs into one when the runs above its oldest sorted
	/// run hold at least this percentage of the oldest run's bytes. Size-tiered compaction
	/// rarely merges the oldest run of a large partition again, so without this it keeps the
	/// overwritten versions and deleted rows it holds. Lower values reclaim sooner and rewrite
	/// more often, within the `reclaim_min_interval_ms` and `reclaim_pace_bytes` bounds.
	/// 0 disables this trigger alone and leaves rewrites that drop a found delete on, which only
	/// partitions within `reclaim_pace_bytes` get; set `reclaim_concurrency` to 0 to turn off
	/// both. Defaults to 50.
	pub reclaim_amplification_percent: Option<u64>,
	/// Unsafe, for incidents: SlateDB settings that have no `storage.cold_store` setting of
	/// their own, merged over the settings each partition database opens with. Unset by
	/// default.
	///
	/// A setting that Depot overrides from SlateDB's default, or that Depot's code depends on,
	/// is an explicit `storage.cold_store` setting with its own name, default and validation.
	/// Every other SlateDB setting keeps SlateDB's default and can only be changed here. A
	/// setting moves from here to an explicit one the first time Depot relies on it.
	///
	/// The object uses SlateDB's own setting names and formats, which follow the SlateDB
	/// version this engine was built with and carry no stability promise: an upgrade can
	/// rename or remove one. Durations are strings such as `"5s"`. For example,
	/// `{ "compactor_options": { "manifest_update_timeout": "45s" } }`
	/// lets the compactor retry a manifest update for 45 seconds before giving up.
	///
	/// Set it in the config file. A storage worker reads it at startup and refuses to start when it names a
	/// setting SlateDB does not have, a value of the wrong type, a setting that has an explicit
	/// `storage.cold_store` setting, or one that Depot's write path, compaction filter or space
	/// reclamation depends on. A change applies when the worker restarts.
	/// `depot_cold_store_unsafe_slatedb_overrides` counts the settings a worker overrides.
	///
	/// Left out of the generated config schema, and so out of the config reference, on purpose:
	/// it is not a supported setting.
	#[schemars(skip)]
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub unsafe_slatedb: Option<serde_json::Map<String, serde_json::Value>>,
}

impl ColdStoreConfig {
	pub fn memory_cache_bytes(&self) -> (u64, u64) {
		(
			self.block_cache_bytes
				.unwrap_or(UNRESOLVED_SLATE_CACHE_BYTES),
			self.meta_cache_bytes
				.unwrap_or(UNRESOLVED_SLATE_CACHE_BYTES),
		)
	}

	/// The data block and metadata cache sizes, if one of them was left unset in `configured`
	/// and its default from host memory is above the 512 MiB cap of earlier releases. These are
	/// the caches that grow with the node when the process has no memory limit of its own.
	pub fn defaulted_caches_above_released_cap(
		&self,
		configured: &ColdStoreConfig,
	) -> Option<(u64, u64)> {
		let (block_cache_bytes, meta_cache_bytes) = self.memory_cache_bytes();
		let block_grew = configured.block_cache_bytes.is_none()
			&& block_cache_bytes > RELEASED_SLATE_CACHE_CAP_BYTES;
		let meta_grew = configured.meta_cache_bytes.is_none()
			&& meta_cache_bytes > RELEASED_SLATE_CACHE_CAP_BYTES;
		(block_grew || meta_grew).then_some((block_cache_bytes, meta_cache_bytes))
	}

	pub fn unflushed_budget_bytes(&self) -> usize {
		self.unflushed_budget_bytes
			.unwrap_or(UNFLUSHED_BUDGET_CAP_BYTES)
			.min(usize::MAX as u64) as usize
	}

	pub fn max_concurrent_compactions(&self) -> usize {
		self.max_concurrent_compactions.unwrap_or(2)
	}

	/// The CPU count is only known once startup detects it, so a configuration built without it
	/// gets the limit of the smallest host. An unset limit always exceeds a configured
	/// `max_process_merges`, which would otherwise be valid on one host and not on another.
	pub fn max_process_compactions(&self) -> usize {
		self.max_process_compactions.unwrap_or_else(|| {
			let above_merges = self
				.max_process_merges
				.map_or(0, |merges| merges.saturating_add(1));
			cold_store::MIN_PROCESS_COMPACTIONS.max(above_merges)
		})
	}

	pub fn max_process_merges(&self) -> usize {
		self.max_process_merges
			.unwrap_or_else(|| cold_store::process_merges(self.max_process_compactions()))
	}

	pub fn l0_max_ssts(&self) -> usize {
		self.l0_max_ssts.unwrap_or(cold_store::L0_MAX_SSTS)
	}

	pub fn include_size_threshold(&self) -> f64 {
		self.include_size_threshold
			.unwrap_or(cold_store::INCLUDE_SIZE_THRESHOLD)
	}

	/// 0 when consolidation is off.
	pub fn sorted_run_consolidation_threshold(&self) -> usize {
		self.sorted_run_consolidation_threshold
			.unwrap_or(cold_store::SORTED_RUN_CONSOLIDATION_THRESHOLD)
	}

	pub fn compacted_sst_bytes(&self) -> usize {
		self.compacted_sst_bytes.map_or(16 * 1024 * 1024, |bytes| {
			bytes.min(usize::MAX as u64) as usize
		})
	}

	pub fn disk_cache_part_bytes(&self) -> u64 {
		self.disk_cache_part_bytes.unwrap_or(1024 * 1024)
	}

	pub fn disk_cache_on_flush(&self) -> bool {
		self.disk_cache_on_flush.unwrap_or(true)
	}

	pub fn disk_cache_on_compaction(&self) -> bool {
		self.disk_cache_on_compaction.unwrap_or(true)
	}

	fn validate(&self) -> Result<()> {
		ensure_positive_opt(
			"storage.cold_store",
			&[
				("unflushed_budget_bytes", self.unflushed_budget_bytes),
				("compacted_sst_bytes", self.compacted_sst_bytes),
				("disk_cache_part_bytes", self.disk_cache_part_bytes),
				(
					"compactor_poll_interval_ms",
					self.compactor_poll_interval_ms,
				),
				("manifest_poll_interval_ms", self.manifest_poll_interval_ms),
				(
					"compactor_commit_interval_ms",
					self.compactor_commit_interval_ms,
				),
				(
					"max_partition_unflushed_bytes",
					self.max_partition_unflushed_bytes,
				),
				("l0_sst_bytes", self.l0_sst_bytes),
				("reclaim_min_interval_ms", self.reclaim_min_interval_ms),
				("reclaim_pace_bytes", self.reclaim_pace_bytes),
				("reclaim_max_input_bytes", self.reclaim_max_input_bytes),
			],
		)?;
		ensure_positive_opt(
			"storage.cold_store",
			&[
				(
					"max_concurrent_compactions",
					self.max_concurrent_compactions,
				),
				("max_process_compactions", self.max_process_compactions),
				("max_process_merges", self.max_process_merges),
			],
		)?;
		if self.max_process_compactions.is_some_and(|limit| limit < 2) {
			bail!("storage.cold_store.max_process_compactions must be at least 2");
		}
		if self.max_process_merges() >= self.max_process_compactions() {
			bail!(
				"storage.cold_store.max_process_merges must be less than storage.cold_store.max_process_compactions, so that an L0 drain can run beside the merges"
			);
		}
		if self.disk_cache_part_bytes.is_some_and(|b| b % 1024 != 0) {
			bail!("storage.cold_store.disk_cache_part_bytes must be a multiple of 1024");
		}
		if self.l0_max_ssts.is_some_and(|ssts| ssts < 4) {
			bail!("storage.cold_store.l0_max_ssts must be at least 4");
		}
		if let Some(min_sources) = self.min_compaction_sources {
			if min_sources < 2 {
				bail!("storage.cold_store.min_compaction_sources must be at least 2");
			}
			if min_sources > self.l0_max_ssts() {
				bail!(
					"storage.cold_store.min_compaction_sources must not exceed storage.cold_store.l0_max_ssts"
				);
			}
		}
		if let Some(threshold) = self.include_size_threshold {
			if !threshold.is_finite() || threshold < 1.0 {
				bail!("storage.cold_store.include_size_threshold must be a number of at least 1");
			}
		}
		if self.sorted_run_consolidation_threshold == Some(1) {
			bail!(
				"storage.cold_store.sorted_run_consolidation_threshold must be 0, which turns consolidation off, or at least 2"
			);
		}
		if let Some(unflushed) = self.max_partition_unflushed_bytes {
			ensure!(
				unflushed >= 2,
				"storage.cold_store.max_partition_unflushed_bytes must be at least 2"
			);
		}
		// Checked only when l0_sst_bytes is set; lowering max_partition_unflushed_bytes alone
		// automatically scales l0_sst_size_bytes down to half the per-partition share.
		if let Some(l0_sst_bytes) = self.l0_sst_bytes {
			let max_unflushed = self
				.max_partition_unflushed_bytes
				.unwrap_or(cold_store::MAX_PARTITION_UNFLUSHED_BYTES);
			ensure!(
				l0_sst_bytes < max_unflushed,
				"storage.cold_store.l0_sst_bytes must stay below storage.cold_store.max_partition_unflushed_bytes"
			);
		}
		for (key, permits) in [
			("reclaim_concurrency", self.reclaim_concurrency),
			("max_process_compactions", self.max_process_compactions),
			("max_process_merges", self.max_process_merges),
		] {
			ensure!(
				permits.is_none_or(|permits| permits <= tokio::sync::Semaphore::MAX_PERMITS),
				"storage.cold_store.{key} must be at most {}",
				tokio::sync::Semaphore::MAX_PERMITS
			);
		}
		Ok(())
	}
}

/// Optional limits for typed commands and maintainer-owned filesystems.
#[derive(Debug, Serialize, Deserialize, Clone, Default, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct KvCommandConfig {
	/// KV commands one worker holds received and unanswered, and that one caller may have
	/// outstanding to one worker, isolated from volume lifecycle requests. A full window refuses
	/// a command at once as overloaded, and the caller retries it within its deadline. Each
	/// partition's host admits at most the sum of its commands' concurrency caps (4,608 with the
	/// default caps and the engine's commands), so the default of 32,768 lets those caps, not this
	/// window, refuse load first on a worker that maintains up to seven partitions. Defaults to 32,768.
	pub request_capacity: Option<usize>,
	/// KV command volumes one partition's host holds open at once, closing ones included. Defaults
	/// to the worker-wide cap, so by default only the worker's memory budget limits a partition.
	pub max_open_volumes: Option<usize>,
	/// Memory, in bytes, that the KV command volumes of this worker may hold together across
	/// every partition it maintains, closing ones included. Each open volume is charged 80 KiB, its
	/// measured fixed cost with allocator headroom: its host slot, volume client and filesystem
	/// owner, plus the log replicas and maintainer state its open loads. Caches and command
	/// payloads are bounded separately. One worker-wide budget bounds memory however many
	/// partitions the worker holds, and a create burst opens one volume per new key, so the
	/// default of 5 GiB holds 65,536 volumes (default 5 GiB).
	pub max_worker_open_volume_bytes: Option<u64>,
	/// A count backstop to `max_worker_open_volume_bytes`; unset by default, so the byte budget
	/// alone sets the worker's cap.
	pub max_worker_open_volumes: Option<usize>,
	/// Maximum simultaneous handlers per registered command class.
	pub max_inflight_commands: Option<usize>,
	pub max_command_bytes: Option<usize>,
	/// Received bytes of the KV commands one partition's host has admitted and not finished. A
	/// command that would exceed it is refused at once as unavailable, which callers retry
	/// within their deadline. Must hold at least one command of `max_command_bytes`. Defaults to
	/// 64 MiB, so a worker maintaining four partitions holds at most 256 MiB of command payloads.
	pub max_inflight_command_bytes: Option<usize>,
	/// Defaults to 60 seconds.
	pub volume_idle_close_ms: Option<u64>,
	/// Warns on eviction below this idle time; defaults to 15 seconds.
	pub evicted_idle_warn_ms: Option<u64>,
	/// Idle KV command volumes one partition's host closes at once to make room past its cap or
	/// the worker's budget. Each open refused at a full cap starts one such close, so a burst
	/// admits at this many closes per close latency. A closing volume keeps its memory charge
	/// until its close finishes. Defaults to 32.
	pub max_eviction_closes: Option<usize>,
	/// Idle close for volumes of short-lived commands, such as one Epoxy key per volume.
	/// Closing also begins the volume's unload. Defaults to 2 seconds.
	pub short_idle_close_ms: Option<u64>,
	/// Delay in milliseconds before retrying an idle KV command volume release that could not run
	/// because the volume was busy. Must be greater than 0. Defaults to 20.
	pub sweep_interval_ms: Option<u64>,
	/// Initial wait in milliseconds of the doubling backoff before reopening a KV command volume
	/// whose previous open failed. Must be greater than 0 and at most `reopen_backoff_max_ms`.
	/// Defaults to 100.
	pub reopen_backoff_base_ms: Option<u64>,
	/// Maximum wait in milliseconds of the doubling backoff before reopening a KV command volume
	/// whose previous open failed. Must be at least `reopen_backoff_base_ms`. Defaults to 5000.
	pub reopen_backoff_max_ms: Option<u64>,
}

impl KvCommandConfig {
	pub fn request_capacity(&self) -> usize {
		self.request_capacity.unwrap_or(32_768)
	}

	pub fn max_worker_open_volume_bytes(&self) -> u64 {
		self.max_worker_open_volume_bytes
			.unwrap_or(5 * 1024 * 1024 * 1024)
	}

	pub fn max_inflight_command_bytes(&self) -> usize {
		self.max_inflight_command_bytes.unwrap_or(64 * 1024 * 1024)
	}

	pub fn max_eviction_closes(&self) -> usize {
		self.max_eviction_closes.unwrap_or(32)
	}

	pub fn short_idle_close(&self) -> std::time::Duration {
		std::time::Duration::from_millis(self.short_idle_close_ms.unwrap_or(2_000))
	}

	pub fn sweep_interval_ms(&self) -> u64 {
		self.sweep_interval_ms.unwrap_or(20)
	}

	pub fn reopen_backoff_base_ms(&self) -> u64 {
		self.reopen_backoff_base_ms.unwrap_or(100)
	}

	pub fn reopen_backoff_max_ms(&self) -> u64 {
		self.reopen_backoff_max_ms.unwrap_or(5_000)
	}

	fn validate(&self) -> Result<()> {
		ensure_positive_opt(
			"storage.kv_commands",
			&[
				("request_capacity", self.request_capacity),
				("max_open_volumes", self.max_open_volumes),
				("max_worker_open_volumes", self.max_worker_open_volumes),
				("max_inflight_commands", self.max_inflight_commands),
				("max_command_bytes", self.max_command_bytes),
				(
					"max_inflight_command_bytes",
					self.max_inflight_command_bytes,
				),
				("max_eviction_closes", self.max_eviction_closes),
			],
		)?;
		ensure_positive_opt(
			"storage.kv_commands",
			&[
				(
					"max_worker_open_volume_bytes",
					self.max_worker_open_volume_bytes,
				),
				("volume_idle_close_ms", self.volume_idle_close_ms),
				("short_idle_close_ms", self.short_idle_close_ms),
				("sweep_interval_ms", self.sweep_interval_ms),
				("reopen_backoff_base_ms", self.reopen_backoff_base_ms),
				("reopen_backoff_max_ms", self.reopen_backoff_max_ms),
			],
		)?;
		ensure_min_le_max(
			"storage.kv_commands",
			&[(
				"reopen_backoff_base_ms",
				self.reopen_backoff_base_ms(),
				"reopen_backoff_max_ms",
				self.reopen_backoff_max_ms(),
			)],
		)?;
		Ok(())
	}
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, Eq, PartialEq, Hash)]
#[serde(default, deny_unknown_fields)]
pub struct FilesystemConfig {
	pub max_memory_bytes: usize,
	/// Bytes one filesystem's row cache may retain, a fairness ceiling inside
	/// `max_process_cache_bytes`.
	pub max_cache_bytes: usize,
	pub max_operation_bytes: usize,
	pub max_snapshot_age_ms: u64,
	pub max_snapshots: usize,
	pub max_conflict_window_bytes: usize,
	pub max_value_bytes: usize,
	pub request_timeout_ms: u64,
	pub max_pending_commits: usize,
	/// Maximum application bytes in one filesystem transaction.
	pub max_transaction_bytes: usize,
	pub max_transaction_age_ms: u64,
	/// Bytes all filesystem row caches in one process may retain together. Defaults to 1/8 of
	/// available RAM, up to 1 GiB.
	pub max_process_cache_bytes: Option<usize>,
	/// Bytes of checkpoint and head metadata all filesystem rollbacks in one process may hold
	/// together while they plan. A rollback that would pass it is refused as overloaded before
	/// it writes anything, and may be sent again shortly.
	pub max_rollback_bytes: usize,
	/// Metadata rows one rollback reads from each of the checkpoint and the current state at
	/// most. A volume with more is refused as too large before anything is written.
	pub max_rollback_rows: usize,
	/// How long a write's overlay notes ("this page is at this sequence") outlive the write
	/// before the filesystem drops them and keeps their rows only as cache. A later miss on one
	/// of those rows reads it from the maintainer once it has applied the write. About ten
	/// times the usual apply latency.
	pub note_ttl_ms: u64,
	/// Most payload bytes one opening may have admitted ahead of the newest position its
	/// partition's maintainer reported applied. A new write past it is refused with a retry hint
	/// before it is built, so a writer faster than the apply, as under a slow cold store or
	/// compaction, waits at admission instead of growing an unbounded backlog.
	pub max_unapplied_bytes: usize,
}

impl Default for FilesystemConfig {
	fn default() -> Self {
		Self {
			max_memory_bytes: 64 * 1024 * 1024,
			max_cache_bytes: 8 * 1024 * 1024,
			max_operation_bytes: 8 * 1024 * 1024,
			max_snapshot_age_ms: 30_000,
			max_snapshots: 128,
			max_conflict_window_bytes: 4 * 1024 * 1024,
			max_value_bytes: 1024 * 1024,
			request_timeout_ms: 30_000,
			max_pending_commits: 128,
			max_transaction_bytes: 128 * 1024 * 1024,
			max_transaction_age_ms: 300_000,
			max_process_cache_bytes: None,
			max_rollback_bytes: 512 * 1024 * 1024,
			max_rollback_rows: 1 << 20,
			note_ttl_ms: 1_000,
			max_unapplied_bytes: 256 * 1024 * 1024,
		}
	}
}

impl FilesystemConfig {
	pub fn max_process_cache_bytes(&self) -> usize {
		self.max_process_cache_bytes
			.unwrap_or(FILESYSTEM_CACHE_CAP_BYTES)
	}

	pub fn validate(&self) -> Result<()> {
		ensure_positive(
			"storage.filesystem",
			&[
				("max_memory_bytes", self.max_memory_bytes),
				("max_operation_bytes", self.max_operation_bytes),
				("max_snapshots", self.max_snapshots),
				("max_conflict_window_bytes", self.max_conflict_window_bytes),
				("max_value_bytes", self.max_value_bytes),
				("max_pending_commits", self.max_pending_commits),
				("max_transaction_bytes", self.max_transaction_bytes),
				("max_unapplied_bytes", self.max_unapplied_bytes),
				("max_rollback_bytes", self.max_rollback_bytes),
				("max_rollback_rows", self.max_rollback_rows),
			],
		)?;
		ensure_positive(
			"storage.filesystem",
			&[
				("max_transaction_age_ms", self.max_transaction_age_ms),
				("note_ttl_ms", self.note_ttl_ms),
				("max_snapshot_age_ms", self.max_snapshot_age_ms),
				("request_timeout_ms", self.request_timeout_ms),
			],
		)?;
		Ok(())
	}
}

/// Global checkpoint defaults; individual volume records can override retention.
#[derive(Debug, Serialize, Deserialize, Clone, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CheckpointConfig {
	#[serde(default = "default_named_checkpoints")]
	pub max_named_checkpoints_per_volume: u32,
	pub retention: Option<RetentionPolicy>,
}
fn default_named_checkpoints() -> u32 {
	64
}
impl Default for CheckpointConfig {
	fn default() -> Self {
		Self {
			max_named_checkpoints_per_volume: 64,
			retention: None,
		}
	}
}
#[derive(Debug, Serialize, Deserialize, Clone, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RetentionPolicy {
	pub interval_ms: u64,
	pub count: u32,
}
impl CheckpointConfig {
	pub fn validate(&self) -> Result<()> {
		ensure!(
			(1..=65536).contains(&self.max_named_checkpoints_per_volume),
			"storage.checkpoints.max_named_checkpoints_per_volume must be in 1..=65536"
		);
		if let Some(policy) = &self.retention {
			ensure!(
				policy.count <= 1024,
				"storage.checkpoints.retention.count must be at most 1024"
			);
			ensure!(
				policy.count == 0 || policy.interval_ms > 0,
				"storage.checkpoints.retention.interval_ms must be greater than 0 when retention.count is nonzero"
			);
		}
		Ok(())
	}
}

/// Global bounds for source hold cleanup and background cross-region copies.
#[derive(Debug, Serialize, Deserialize, Clone, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ForkConfig {
	/// Minimum age before an unfinished fork's destination is checked.
	pub check_grace_ms: u64,
	pub max_concurrent_materializations: u32,
	/// Further bounded by the maintainer's row and byte budgets.
	pub materialize_batch_chunks: u32,
}
impl Default for ForkConfig {
	fn default() -> Self {
		Self {
			check_grace_ms: 60_000,
			max_concurrent_materializations: 2,
			materialize_batch_chunks: 1024,
		}
	}
}
impl ForkConfig {
	pub fn validate(&self) -> Result<()> {
		ensure_positive("storage.forks", &[("check_grace_ms", self.check_grace_ms)])?;
		ensure_positive(
			"storage.forks",
			&[
				(
					"max_concurrent_materializations",
					self.max_concurrent_materializations,
				),
				("materialize_batch_chunks", self.materialize_batch_chunks),
			],
		)?;
		Ok(())
	}
}

/// The event shards of a region and how often a storage worker polls them. Shards are
/// unprefixed KV volumes; growing the count changes nothing for readers, since an event may be
/// posted to any shard and nothing relies on their order.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct EventsConfig {
	pub shards: Option<u16>,
	pub poll_interval_ms: Option<u64>,
	/// Most rows one event shard keeps. Each post trims the row this many below it, so a
	/// storage worker whose cursor falls further behind than this misses rows and reads every
	/// cached group's record again. Must be positive.
	pub retained_rows: Option<u64>,
}

impl EventsConfig {
	pub fn shards(&self) -> u16 {
		self.shards.unwrap_or(16)
	}

	pub fn poll_interval_ms(&self) -> u64 {
		self.poll_interval_ms.unwrap_or(1_000)
	}

	pub fn retained_rows(&self) -> u64 {
		self.retained_rows.unwrap_or(100_000)
	}

	pub fn validate(&self) -> Result<()> {
		ensure_positive("storage.events", &[("shards", self.shards())])?;
		ensure_positive(
			"storage.events",
			&[
				("poll_interval_ms", self.poll_interval_ms()),
				("retained_rows", self.retained_rows()),
			],
		)?;
		Ok(())
	}
}

/// Volume group limits. `max_lineage_depth` counts the root: 4 allows a root and three forks
/// below it, and raising it later is a check, not a migration. `inline_metadata_bytes` is the
/// most metadata an acquire reply carries for a lazily forked volume.
/// `max_open_waiters_per_volume` is how many opens of one grouped volume a tablet maintainer
/// holds while the volume's lazy fork or a group read it needs is in progress; an open
/// arriving with that many already waiting is refused as overloaded. `max_wanted_forks` is how
/// many fork numbers a tablet maintainer's group cache wants read at once, and
/// `max_pin_wait_children` how many child groups it learns the status of at once for the fork
/// pins its loaded volumes left waiting; work past either waits for the cache to drain.
/// `max_reads_in_flight` is how many group volume reads a tablet maintainer's group cache has
/// in flight at once; further reads start as these finish. `max_absent_lazy_forks` is how many
/// volumes each tablet maintainer remembers a lazy fork found absent at the fork, so a process
/// holds up to this many per tablet it maintains; past it the oldest is forgotten, and that
/// volume's next open runs a lazy fork job again, which adds a lineage walk, a store round and a
/// caller round trip, or is refused as overloaded when no job is free. `max_lazy_fork_jobs` is
/// how many lazy fork jobs each tablet maintainer runs at once, apart from the
/// `storage.max_background_cold_reads` window of other fork jobs, so a wake of many fork
/// children and an actor fork never take each other's jobs; an open of a grouped volume with no
/// record that finds every lazy fork job taken is refused as overloaded (default 32).
/// `max_parked_lazy_fork_jobs` is how many lazy fork jobs each tablet maintainer keeps parked
/// behind a parent whose tail is unproven, waiting for the next open of their volume; a parked
/// job is a few hundred bytes of memory and does no I/O, and past the cap the oldest is dropped,
/// so its volume's next open resumes its stored fork with one more store round (default 1024).
/// `max_archive_fences` is how many recoveries each tablet maintainer runs at once to fence the
/// writers of an archived group's loaded volumes, apart from the crash repair slots; further
/// volumes wait for a slot (default 16). `max_cached_records` is how many group records a
/// storage worker process keeps in the cache its tablet maintainers share, so a tablet with no
/// loaded volume of a group answers a create's lineage walk and fork stamp, and a due alarm's
/// archived check, without reading the group volume; the events poll keeps it current, and past
/// the cap the least recently used group is dropped and read again on its next use (default
/// 65,536).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct GroupsConfig {
	pub max_lineage_depth: Option<u8>,
	pub inline_metadata_bytes: Option<u64>,
	pub max_open_waiters_per_volume: Option<u32>,
	pub max_wanted_forks: Option<u32>,
	pub max_pin_wait_children: Option<u32>,
	pub max_reads_in_flight: Option<u32>,
	pub max_absent_lazy_forks: Option<u32>,
	pub max_lazy_fork_jobs: Option<u32>,
	pub max_parked_lazy_fork_jobs: Option<u32>,
	pub max_archive_fences: Option<u32>,
	pub max_cached_records: Option<u32>,
}

impl GroupsConfig {
	pub fn max_lineage_depth(&self) -> u8 {
		self.max_lineage_depth.unwrap_or(4)
	}

	pub fn inline_metadata_bytes(&self) -> u64 {
		self.inline_metadata_bytes.unwrap_or(256 * 1024)
	}

	pub fn max_open_waiters_per_volume(&self) -> u32 {
		self.max_open_waiters_per_volume.unwrap_or(64)
	}

	pub fn max_wanted_forks(&self) -> u32 {
		self.max_wanted_forks.unwrap_or(16_384)
	}

	pub fn max_pin_wait_children(&self) -> u32 {
		self.max_pin_wait_children.unwrap_or(16_384)
	}

	pub fn max_reads_in_flight(&self) -> u32 {
		self.max_reads_in_flight.unwrap_or(64)
	}

	pub fn max_absent_lazy_forks(&self) -> u32 {
		self.max_absent_lazy_forks.unwrap_or(65_536)
	}

	pub fn max_lazy_fork_jobs(&self) -> u32 {
		self.max_lazy_fork_jobs.unwrap_or(32)
	}

	pub fn max_parked_lazy_fork_jobs(&self) -> u32 {
		self.max_parked_lazy_fork_jobs.unwrap_or(1024)
	}

	pub fn max_archive_fences(&self) -> u32 {
		self.max_archive_fences.unwrap_or(16)
	}

	pub fn max_cached_records(&self) -> u32 {
		self.max_cached_records.unwrap_or(65_536)
	}

	pub fn validate(&self) -> Result<()> {
		if self.max_lineage_depth() == 0 {
			bail!("storage.groups.max_lineage_depth must be at least 1");
		}
		if self.max_open_waiters_per_volume() == 0 {
			bail!("storage.groups.max_open_waiters_per_volume must be at least 1");
		}
		// A read asks for at least one fork, so a cap of zero would hold every pin forever.
		if self.max_wanted_forks() == 0 {
			bail!("storage.groups.max_wanted_forks must be at least 1");
		}
		// Every group record read waits for a slot, so a cap of zero would read nothing.
		if self.max_reads_in_flight() == 0 {
			bail!("storage.groups.max_reads_in_flight must be at least 1");
		}
		// The open that follows an absent walk reads the mark, so a cap of zero would walk the
		// lineage again on every open of a volume that does not exist at the fork.
		if self.max_absent_lazy_forks() == 0 {
			bail!("storage.groups.max_absent_lazy_forks must be at least 1");
		}
		// Every open of a grouped volume with no record needs a job, so zero would refuse them all.
		if self.max_lazy_fork_jobs() == 0 {
			bail!("storage.groups.max_lazy_fork_jobs must be at least 1");
		}
		// A lazy fork behind an unproven parent tail parks; with no room it could only ask
		// again on a timer.
		if self.max_parked_lazy_fork_jobs() == 0 {
			bail!("storage.groups.max_parked_lazy_fork_jobs must be at least 1");
		}
		// An archived group's loaded volumes wait for a fence, so zero would never close them.
		if self.max_archive_fences() == 0 {
			bail!("storage.groups.max_archive_fences must be at least 1");
		}
		// A read fills the cache before its answer is used, so zero would cache nothing.
		if self.max_cached_records() == 0 {
			bail!("storage.groups.max_cached_records must be at least 1");
		}
		Ok(())
	}
}

/// Optional overrides for the partition frontier and worker-owned callback pool.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct AlarmConfig {
	pub max_candidates: Option<u32>,
	pub max_operations: Option<u32>,
	pub max_callbacks: Option<u32>,
	pub page_size: Option<u32>,
	pub handler_timeout_ms: Option<u64>,
	pub io_timeout_ms: Option<u64>,
	pub retry_min_ms: Option<u64>,
	pub retry_max_ms: Option<u64>,
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn topology_renew_interval_default_and_valid_custom_values() {
		let default_cfg = DepotConfig::default();
		assert_eq!(default_cfg.topology_renew_interval_ms(), 3_000);
		default_cfg
			.validate()
			.expect("default DepotConfig should validate");

		for valid_ms in [1, 3_000, 10_000, 13_499] {
			let cfg = DepotConfig {
				topology_renew_interval_ms: Some(valid_ms),
				..Default::default()
			};
			assert_eq!(cfg.topology_renew_interval_ms(), valid_ms);
			cfg.validate()
				.unwrap_or_else(|err| panic!("expected {valid_ms} ms to validate, got: {err}"));
		}
	}

	#[test]
	fn topology_renew_interval_rejects_zero_and_degrade_threshold() {
		let zero_cfg = DepotConfig {
			topology_renew_interval_ms: Some(0),
			..Default::default()
		};
		let err = zero_cfg
			.validate()
			.expect_err("0 ms renew interval must be rejected");
		assert!(
			err.to_string()
				.contains("storage.topology_renew_interval_ms must be greater than 0"),
			"unexpected error: {err}"
		);

		for invalid_ms in [13_500, 15_000, 23_999] {
			let cfg = DepotConfig {
				topology_renew_interval_ms: Some(invalid_ms),
				..Default::default()
			};
			let err = cfg
				.validate()
				.expect_err("renew interval at or above degrade threshold must be rejected");
			assert!(
				err.to_string().contains(&format!(
					"storage.topology_renew_interval_ms ({invalid_ms}) must stay below 13500 ms"
				)),
				"expected error for {invalid_ms} ms to mention 13500 ms degrade threshold, got: {err}"
			);
		}
	}

	#[test]
	fn topology_renew_interval_still_checks_io_and_attempt_budgets() {
		// Higher stall/retry budgets alongside the default 3 s renewal interval stay valid
		// as long as renew + timeout stays under the 27 s serving window.
		let elevated_timeouts = DepotConfig {
			topology_renew_interval_ms: Some(3_000),
			topology_io_timeout_ms: Some(15_000),
			topology_heartbeat_attempt_ms: Some(15_000),
			..Default::default()
		};
		elevated_timeouts
			.validate()
			.expect("3 s renew interval with 15 s io/attempt timeouts should validate");

		let io_exceeded = DepotConfig {
			topology_renew_interval_ms: Some(10_000),
			topology_io_timeout_ms: Some(17_000),
			..Default::default()
		};
		let io_err = io_exceeded
			.validate()
			.expect_err("renew_ms + io_ms == serving_ms must fail");
		assert!(
			io_err.to_string().contains(
				"storage.topology_renew_interval_ms (10000) + storage.topology_io_timeout_ms (17000) must stay below 27000 ms"
			),
			"unexpected error: {io_err}"
		);

		let attempt_exceeded = DepotConfig {
			topology_renew_interval_ms: Some(10_000),
			topology_heartbeat_attempt_ms: Some(17_000),
			..Default::default()
		};
		let attempt_err = attempt_exceeded
			.validate()
			.expect_err("renew_ms + attempt_ms == serving_ms must fail");
		assert!(
			attempt_err.to_string().contains(
				"storage.topology_renew_interval_ms (10000) + storage.topology_heartbeat_attempt_ms (17000) must stay below 27000 ms"
			),
			"unexpected error: {attempt_err}"
		);
	}

	#[test]
	fn topology_renew_interval_deserializes_under_storage_section() {
		let root: crate::config::Root =
			serde_json::from_str(r#"{"storage":{"topology_renew_interval_ms":10000}}"#)
				.expect("valid JSON");
		assert_eq!(root.depot().topology_renew_interval_ms(), 10_000);
		root.depot().validate().expect("10000 ms should validate");

		let bad_root: crate::config::Root =
			serde_json::from_str(r#"{"storage":{"topology_renew_interval_ms":13500}}"#)
				.expect("valid JSON");
		let bad_err = bad_root
			.depot()
			.validate()
			.expect_err("13500 ms from deserialized config must fail");
		assert!(
			bad_err
				.to_string()
				.contains("storage.topology_renew_interval_ms (13500) must stay below 13500 ms"),
			"unexpected error: {bad_err}"
		);
	}
}
