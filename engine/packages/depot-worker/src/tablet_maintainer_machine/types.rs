//! Correlation identities and bounds for one tablet maintainer lifetime.

use rivet_topology::worker::WorkerId;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct RequestId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct OpId(pub u64);

/// What the maintainer established about an incarnation's record before applying its
/// entries. Entries only ever write rows under the incarnation's own keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ApplyAuthority {
	/// The incarnation is live: the store refuses the apply once its own record is Deleted.
	Current,
	/// A recovered delete applies the final tail its tombstones kept, so a fork of the
	/// deleted incarnation keeps the rows its base chain reads. The record may already say
	/// Deleted.
	RetiredTail,
}

/// Why a filesystem apply stopped before its last entry. A failed replica reread and a row the
/// store cannot encode yet are safe to replay under the same store grant: partial rows remain
/// hidden at their original commit sequence until replay finishes, and replaying from the
/// unchanged resolver stages the same rows again. Any other failure fences the maintainer.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, thiserror::Error)]
pub enum FilesystemApplyError {
	#[error("transaction reread from {worker:?} failed: {message}")]
	ReplicaRead { worker: WorkerId, message: String },
	/// An entry writes a row the store's current `depot.fs_rows` version cannot express but
	/// the version the grant selected can, such as a KV range whiteout of a volume read
	/// through its base while the store still encodes at version 1. The store refused the entry
	/// before staging any of its own rows. The pass that makes the raised rows mark durable lets the replay encode it.
	#[error(
		"{row} row needs depot.fs_rows above version {version}; waiting for the raised rows mark"
	)]
	RowsMarkPending { row: String, version: u16 },
	/// An entry writes a row that no version this grant reaches can express: `reachable`, the
	/// higher of the selected version and the durable mark, is below the version the row
	/// needs, as during a deploy that mixes versions or after a grant selected from a stale
	/// topology view. The store refused the entry before staging any of its own rows. Nothing
	/// in this grant resolves it; the maintainer hands the grant back after
	/// `MaintainerTuning::inexpressible_hold_ms`, and the next grant selects again.
	#[error(
		"{row} row needs depot.fs_rows above version {reachable}, the highest this grant reaches"
	)]
	RowsInexpressible { row: String, reachable: u16 },
	#[error("{0}")]
	Storage(String),
}

/// What a grouped volume's load learned from its fork pin rows beyond its pinned-through fork.
/// Empty for a volume outside any group, for a claim log, whose base volume's load runs the
/// pass on the same rows, and for a stop-proof load, which runs no pin pass.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LoadedForkPins {
	/// The distinct child groups the pins the pass kept still wait on, bounded by the pins it
	/// read times their waiters. The group cache learns each one's status, so a later pass can
	/// drop the ones it finds archived although nothing on this tablet knew them when the
	/// volume loaded.
	pub waiting: Vec<[u8; 16]>,
	/// The fork ranges, `first_fork..=last_fork`, of the kept pins that still wait on someone.
	/// One per pin, so bounded like `waiting`. The group cache weighs reading the parent's fork
	/// rows over these ranges against reading each waiting child's record.
	pub waiting_forks: Vec<(u64, u64)>,
	/// The pass deleted a pin through a fork that neither the stored record's
	/// `fork_pinned_through` nor a remaining pin covers. The record is stored again, or a later
	/// load would rebuild a lower value and the next pin would cover those forks again.
	pub record_lags: bool,
}

/// The fork children of the parent's group the maintainer's cache knows, by fork number, with
/// whether each child is archived: those from the lowest fork an idle parent of the group was
/// found to need through the acquired one, or none before any was found. The store plans the
/// pin of a parent volume its tablet does not hold loaded with them, and asks for the forks
/// after the parent's last pin when they do not cover them, so the pin's waiting list is
/// complete without reading forks an earlier pin already covers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct GroupChildren {
	pub children: std::collections::BTreeMap<u64, ([u8; 16], bool)>,
}

/// The most fork child rows one `GroupRead` returns; a reader that needs more pages.
pub const GROUP_READ_MAX_CHILDREN: usize = 256;

/// At most this many pending-work keys are visited per discovery page.
pub const MAX_ORPHAN_SCAN_KEYS: u32 = 128;

/// Keys one open may ask to read back; a larger request is answered without them.
pub const MAX_OPEN_READ_KEYS: u32 = 64;

/// Entries a volume's apply may lag what its members prove committed before an open of it
/// is refused with a retry hint. An opener replays the unapplied entries itself, one page of
/// at most 1024 entries per round trip within its open deadline, so this is one page.
/// Further behind, the open waits for the maintainer's apply, which keeps its progress.
pub const OPEN_APPLY_LAG_ENTRIES: u64 = 1024;

/// The first `depot.fs_rows` version with a fork pin row. A store writing an older version
/// cannot take a pin, so the maintainer refuses the group fork that needs one until every
/// storage worker reads this version and a grant selects it.
pub const FORK_PIN_ROW_VERSION: u16 = 2;

/// The versions one grant writes its tablet's data at. The supervisor selects them from the
/// topology's read floor when it starts the grant, so a rolling deploy never writes a version
/// that a live storage worker cannot read. They stay fixed for the grant; a floor that rises
/// later takes effect at the tablet's next grant.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TabletWriteVersions {
	/// `depot.fs_rows`, the SlateDB row values. The marks rise to it, and the store encodes
	/// rows at it once a durable mark covers it.
	pub fs_rows: u16,
	/// `depot.maintainer_log`: log entries, the record row and replica creation evidence.
	pub maintainer_log: u16,
}

impl TabletWriteVersions {
	/// The versions `versions` selects for a grant starting now.
	pub fn select(versions: &dyn rivet_topology::versions::WriteVersions) -> anyhow::Result<Self> {
		use rivet_data::families::VersionFamily;
		Ok(Self {
			fs_rows: versions.write_version(VersionFamily::DEPOT_FS_ROWS)?,
			maintainer_log: versions.write_version(VersionFamily::DEPOT_MAINTAINER_LOG)?,
		})
	}

	/// The lowest versions this binary writes, which every binary of a one-step rolling
	/// deploy reads.
	pub fn lowest() -> Self {
		use rivet_data::families::VersionFamily;
		let lowest = |family: VersionFamily| family.info().map_or(1, |info| info.min_read);
		Self {
			fs_rows: lowest(VersionFamily::DEPOT_FS_ROWS),
			maintainer_log: lowest(VersionFamily::DEPOT_MAINTAINER_LOG),
		}
	}

	/// Checks that this binary encodes both versions.
	pub fn validate(&self) -> anyhow::Result<()> {
		use rivet_data::families::VersionFamily;
		for (family, version) in [
			(VersionFamily::DEPOT_FS_ROWS, self.fs_rows),
			(VersionFamily::DEPOT_MAINTAINER_LOG, self.maintainer_log),
		] {
			let info = family
				.info()
				.ok_or_else(|| anyhow::anyhow!("this binary does not know family {family}"))?;
			anyhow::ensure!(
				(info.min_read..=info.max_write).contains(&version),
				"this binary does not write family {family} at version {version}"
			);
		}
		Ok(())
	}
}

/// Maintainer bounds and intervals. [`MaintainerTuning::PRODUCTION`] holds the defaults;
/// storage workers resolve them from `storage.maintainer` with
/// [`MaintainerTuning::from_config`], and tests override them to reach a bound or a deadline
/// quickly.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MaintainerTuning {
	/// Wait before a held pending sweep is tried again when no store operation that can
	/// release its hold has finished. Read sessions expire inside the store.
	pub held_sweep_retry_ms: u64,
	/// Shared window for delete claims, tombstones, and final forgets.
	pub max_delete_requests: u32,
	/// Maximum filesystem row tombstones in one cold deletion sweep.
	pub max_delete_rows: u32,
	/// Maximum concurrently owned recovery-only clients.
	pub max_repairs: u32,
	/// Two fresh listings must observe unchanged clients and tails across this interval.
	pub repair_quiet_ms: u64,
	/// A reopen parked behind a membership recovery that must match a learner cancels that
	/// recovery after this long, so a slow learner cannot hold an actor wake. The serving
	/// client matches the learner while it serves.
	pub repair_open_wait_ms: u64,
	/// Longest volume key a request may name; longer keys are refused.
	pub max_volume_key_bytes: u32,
	/// Replicas one member listing page returns.
	pub listing_page_size: u32,
	/// Deadline for one replica, coordinator or store operation.
	pub operation_timeout_ms: u64,
	/// Deadline for cold-store reads, writes, and metadata operations.
	pub cold_io_timeout_ms: u64,
	/// Volume rows one cold pass writes.
	pub max_rows_per_pass: u32,
	/// Volume records one filesystem flush publishes. A flush makes the whole memtable
	/// durable, and each record is one small row, so this bounds only the SST's record count.
	/// Every unload of a written volume waits for a flush carrying its record, so this caps
	/// the tablet's unload rate at about this many per flush upload.
	pub max_flush_records: u32,
	/// Unload forget requests in flight. Each request may carry up to
	/// `max_forget_batch_volumes` volumes for one member.
	pub max_forgets_in_flight: u32,
	/// Payload bytes of initial writes one creating open may send with its loads. Larger
	/// initial writes are not sent: the volume is created empty and its opener writes them
	/// after its claim entry. It must leave room for the creation's frames in one log shard write.
	pub max_initial_bytes: u64,
	/// Payload bytes of initial entries all unacknowledged creations of this tablet retain
	/// for their retries. An open that would exceed it is created without its initial writes.
	pub max_pending_initial_bytes: u64,
	/// Wait before a failed or refused step is tried again.
	pub retry_ms: u64,
	/// Reloads of members missing from loaded volumes in flight at once; more wait in order.
	/// Zero disables these reloads, leaving a missing member to the next open.
	pub max_member_repair_loads: u32,
	/// Bytes one cold read returns.
	pub max_cold_read_bytes: u32,
	/// Status requests in flight to members at once.
	pub max_status_requests: u32,
	/// Volumes named in one batched status request to a member.
	pub max_status_batch_volumes: u32,
	/// Replica trims in flight. A flush asks every member to trim each volume it published,
	/// and an unload forgets a member only after its trim, so this bounds how fast a burst
	/// of unloads drains. The replica transport coalesces queued trims to one member.
	pub max_trim_requests: u32,
	/// Base interval between status polls of a loaded volume. A push, hint or changed
	/// observation returns a volume to it.
	pub status_poll_ms: u64,
	/// Whether every loaded volume is polled at `status_poll_ms` for as long as it is loaded,
	/// for runtimes whose members push no status notices. With notices, the default, a
	/// volume is polled only while an observation of it is needed: once after it loads, on a
	/// targeted request, and while a commit waits on a failed read source. Lost notices are
	/// resent by the log shard and refused ones turn into targeted polls here, so an idle
	/// volume costs no status reads.
	pub poll_loaded_volumes: bool,
	/// Quiet time after which a volume whose claim names its holder parks under that holder
	/// process, and the interval at which each holder process is asked whether it is gone. A
	/// live holder keeps its parked volumes loaded; a gone holder's volumes unload. A value at
	/// or above `idle_unload_after_ms` disables the check, and held volumes then idle-unload.
	pub holder_check_after_ms: u64,
	/// How long a membership change waits for a held volume's live writer to match the new
	/// members itself. Past it, membership recovery claims the volume anyway, which fences
	/// that writer and makes its owner open it again, so one writer that cannot match never
	/// holds the tablet's change open indefinitely.
	pub membership_holder_wait_ms: u64,
	/// How long an apply or fork copy may hold a row no `depot.fs_rows` version of this grant
	/// can express before the maintainer hands the grant back. The grant's selected version is
	/// fixed for its lifetime and may come from a stale topology view, as right after a worker
	/// restart, so only a new grant can select again; a fleet that still mixes versions repeats
	/// the hand-back at this interval.
	pub inexpressible_hold_ms: u64,
	/// Deadline for one operator repair cycle of a volume.
	pub repair_timeout_ms: u64,
	/// Wait before an unacknowledged volume creation is sent again. It exceeds
	/// `operation_timeout_ms`, so a retry never overlaps the attempt before it.
	pub creation_retry_ms: u64,
	/// Brief coalescing window for ready cuts from different volumes. Zero starts each flush
	/// at once.
	pub cold_batch_delay_ms: u64,
	/// Ceiling of the doubling backoff, from `retry_ms`, between failed reloads of one member.
	pub member_repair_max_backoff_ms: u64,
	/// Bytes of cold reads and cold writes the maintainer holds in memory at once. It fits two
	/// of the largest cold reads with their keys.
	pub max_cold_bytes: u64,
	/// Encoded bytes of maintainer log entries above cold, and ops waiting for an entry, at
	/// which new ops are refused as overloaded until passes trim the log.
	pub max_log_bytes: u64,
	/// How long a requested close waits for the members' notices of the writer's last
	/// appends before its unload decides what it may forget. Writers announce no commits, so
	/// those notices are what prove the tail committed. It should exceed the log shard's
	/// append notice delay; a member still unproven after it is probed once.
	pub close_notice_wait_ms: u64,
	/// Estimated bytes of unapplied entries past which an open is refused, as
	/// `OPEN_APPLY_LAG_ENTRIES` is for their count: about a second of an opener's replay on a
	/// 1 Gbit/s link, a third of its default open deadline.
	pub open_apply_lag_bytes: u64,
	/// How long a volume's apply may make no progress while opens of it are refused. After
	/// that, opens are admitted again and replay the unapplied entries themselves, so an apply
	/// that cannot advance never makes its volume unopenable. Zero never refuses an open for a
	/// stalled apply.
	pub open_apply_stall_ms: u64,
	/// Deadline for opening the cold store. Opening performs multiple sequential object-store
	/// fencing and recovery steps. It is not a serving request; admission remains closed until
	/// discovery completes.
	pub cold_open_timeout_ms: u64,
	/// Deadline for a checkpoint or projected clone; expiry fences and waits for storage cleanup.
	pub split_storage_timeout_ms: u64,
	/// Ceiling of the doubling backoff between failed fork image copy attempts.
	pub materialize_max_backoff_ms: u64,
	/// Ceiling of the doubling backoff, from `retry_ms`, between failed group record reads.
	pub group_read_max_backoff_ms: u64,
	/// How long a membership change waits for a held volume's writer to match the new members
	/// while this worker is stopping, in place of `membership_holder_wait_ms`. A normal holder
	/// allowance outlasts a pod drain, so this reserves time for ownership transfer and
	/// cleanup. The renewable goal deadline remains the single source of its time origin.
	pub stop_holder_wait_ms: u64,
	/// How long the tablet store's memtable budget must stay full before reads and opens that
	/// would wait behind store work are refused. A write blocked behind one upload on a
	/// healthy store goes through within this, and reads that wait for it still finish; a slow
	/// store holds the budget full for tens of seconds or minutes, past any caller's deadline.
	pub memtable_full_shed_after_ms: u64,
	/// How long the tablet may stay unrecovered after startup before readiness warns about it.
	pub startup_readiness_warn_after_ms: u64,
	/// Least time between two readiness warnings about the same unrecovered tablet.
	pub startup_readiness_warn_interval_ms: u64,
	/// Volumes one readiness warning names as samples of what keeps the tablet unrecovered.
	pub startup_readiness_sample_limit: usize,
}

impl MaintainerTuning {
	pub const PRODUCTION: Self = Self {
		held_sweep_retry_ms: rivet_config_defaults::maintainer::HELD_SWEEP_RETRY_MS,
		max_delete_requests: rivet_config_defaults::maintainer::MAX_DELETE_REQUESTS,
		max_delete_rows: rivet_config_defaults::maintainer::MAX_DELETE_ROWS,
		max_repairs: rivet_config_defaults::maintainer::MAX_REPAIRS,
		repair_quiet_ms: rivet_config_defaults::maintainer::REPAIR_QUIET_MS,
		repair_open_wait_ms: rivet_config_defaults::maintainer::REPAIR_OPEN_WAIT_MS,
		max_volume_key_bytes: rivet_config_defaults::maintainer::MAX_VOLUME_KEY_BYTES,
		listing_page_size: rivet_config_defaults::maintainer::LISTING_PAGE_SIZE,
		operation_timeout_ms: rivet_config_defaults::maintainer::OPERATION_TIMEOUT_MS,
		cold_io_timeout_ms: rivet_config_defaults::maintainer::COLD_IO_TIMEOUT_MS,
		max_rows_per_pass: rivet_config_defaults::maintainer::MAX_ROWS_PER_PASS,
		max_flush_records: rivet_config_defaults::maintainer::MAX_FLUSH_RECORDS,
		max_forgets_in_flight: rivet_config_defaults::maintainer::MAX_FORGETS_IN_FLIGHT,
		max_initial_bytes: rivet_config_defaults::maintainer::MAX_INITIAL_BYTES,
		max_pending_initial_bytes: rivet_config_defaults::maintainer::MAX_PENDING_INITIAL_BYTES,
		retry_ms: rivet_config_defaults::maintainer::RETRY_MS,
		max_member_repair_loads: rivet_config_defaults::maintainer::MAX_MEMBER_REPAIR_LOADS,
		max_cold_read_bytes: rivet_config_defaults::maintainer::MAX_COLD_READ_BYTES,
		max_status_requests: rivet_config_defaults::maintainer::MAX_STATUS_REQUESTS,
		max_status_batch_volumes: rivet_config_defaults::maintainer::MAX_STATUS_BATCH_VOLUMES,
		max_trim_requests: rivet_config_defaults::maintainer::MAX_TRIM_REQUESTS,
		status_poll_ms: rivet_config_defaults::maintainer::STATUS_POLL_MS,
		poll_loaded_volumes: false,
		// A dead engine's volumes unload within about two of these intervals.
		holder_check_after_ms: rivet_config_defaults::maintainer::HOLDER_CHECK_AFTER_MS,
		// Several replica set hand-off rounds, so an idle writer adopts the change and matches first.
		membership_holder_wait_ms: rivet_config_defaults::maintainer::MEMBERSHIP_HOLDER_WAIT_MS,
		// Several topology listings, so a stale view at grant start has refreshed.
		inexpressible_hold_ms: rivet_config_defaults::maintainer::INEXPRESSIBLE_HOLD_MS,
		repair_timeout_ms: rivet_config_defaults::maintainer::REPAIR_TIMEOUT_MS,
		creation_retry_ms: rivet_config_defaults::maintainer::CREATION_RETRY_MS,
		cold_batch_delay_ms: rivet_config_defaults::maintainer::COLD_BATCH_DELAY_MS,
		member_repair_max_backoff_ms:
			rivet_config_defaults::maintainer::MEMBER_REPAIR_MAX_BACKOFF_MS,
		max_cold_bytes: rivet_config_defaults::maintainer::MAX_COLD_BYTES,
		max_log_bytes: rivet_config_defaults::maintainer::MAX_LOG_BYTES,
		// Five times the log shard's default append notice delay.
		close_notice_wait_ms: rivet_config_defaults::maintainer::CLOSE_NOTICE_WAIT_MS,
		open_apply_lag_bytes: rivet_config_defaults::maintainer::OPEN_APPLY_LAG_BYTES,
		open_apply_stall_ms: rivet_config_defaults::maintainer::OPEN_APPLY_STALL_MS,
		cold_open_timeout_ms: rivet_config_defaults::maintainer::COLD_OPEN_TIMEOUT_MS,
		split_storage_timeout_ms: rivet_config_defaults::maintainer::SPLIT_STORAGE_TIMEOUT_MS,
		materialize_max_backoff_ms: rivet_config_defaults::maintainer::MATERIALIZE_MAX_BACKOFF_MS,
		group_read_max_backoff_ms: rivet_config_defaults::maintainer::GROUP_READ_MAX_BACKOFF_MS,
		stop_holder_wait_ms: rivet_config_defaults::maintainer::STOP_HOLDER_WAIT_MS,
		memtable_full_shed_after_ms: rivet_config_defaults::maintainer::MEMTABLE_FULL_SHED_AFTER_MS,
		startup_readiness_warn_after_ms:
			rivet_config_defaults::maintainer::STARTUP_READINESS_WARN_AFTER_MS,
		startup_readiness_warn_interval_ms:
			rivet_config_defaults::maintainer::STARTUP_READINESS_WARN_INTERVAL_MS,
		startup_readiness_sample_limit:
			rivet_config_defaults::maintainer::STARTUP_READINESS_SAMPLE_LIMIT,
	};
}

#[cfg(not(target_arch = "wasm32"))]
impl MaintainerTuning {
	/// The bounds a storage worker runs with: `storage.maintainer_*` overrides, and
	/// [`MaintainerTuning::PRODUCTION`] for the fields no deployment sets. An empty config
	/// resolves to exactly [`MaintainerTuning::PRODUCTION`].
	pub fn from_config(config: &rivet_config::config::depot::DepotConfig) -> Self {
		Self {
			held_sweep_retry_ms: config.maintainer_delete_sweep_retry_ms(),
			max_delete_requests: config.maintainer_max_delete_requests(),
			max_delete_rows: config.maintainer_max_delete_rows(),
			max_repairs: config.maintainer_max_repairs(),
			repair_quiet_ms: config.maintainer_repair_quiet_ms(),
			repair_open_wait_ms: config.maintainer_repair_open_wait_ms(),
			max_volume_key_bytes: Self::PRODUCTION.max_volume_key_bytes,
			listing_page_size: config.maintainer_listing_page_size(),
			operation_timeout_ms: config.maintainer_operation_timeout_ms(),
			cold_io_timeout_ms: config.maintainer_cold_io_timeout_ms(),
			max_rows_per_pass: config.maintainer_max_rows_per_pass(),
			max_flush_records: config.maintainer_max_flush_records(),
			max_forgets_in_flight: config.maintainer_max_forget_requests(),
			max_initial_bytes: Self::PRODUCTION.max_initial_bytes,
			max_pending_initial_bytes: config.maintainer_max_pending_initial_bytes(),
			retry_ms: config.maintainer_retry_ms(),
			max_member_repair_loads: config.maintainer_max_member_repair_loads(),
			max_cold_read_bytes: Self::PRODUCTION.max_cold_read_bytes,
			max_status_requests: config.maintainer_max_status_requests(),
			max_status_batch_volumes: config.maintainer_max_status_batch_volumes(),
			max_trim_requests: config.maintainer_max_trim_requests(),
			status_poll_ms: config.maintainer_status_poll_ms(),
			poll_loaded_volumes: Self::PRODUCTION.poll_loaded_volumes,
			holder_check_after_ms: config.maintainer_holder_check_after_ms(),
			membership_holder_wait_ms: config.maintainer_membership_holder_wait_ms(),
			inexpressible_hold_ms: config.maintainer_version_mismatch_hold_ms(),
			repair_timeout_ms: config.maintainer_repair_timeout_ms(),
			creation_retry_ms: config.maintainer_creation_retry_ms(),
			cold_batch_delay_ms: config.maintainer_cold_batch_delay_ms(),
			member_repair_max_backoff_ms: config.maintainer_member_repair_max_backoff_ms(),
			max_cold_bytes: config.maintainer_max_cold_io_bytes(),
			max_log_bytes: config.maintainer_max_log_bytes(),
			close_notice_wait_ms: config.maintainer_close_notice_wait_ms(),
			open_apply_lag_bytes: config.maintainer_open_apply_lag_bytes(),
			open_apply_stall_ms: config.maintainer_open_apply_stall_ms(),
			cold_open_timeout_ms: config.maintainer_cold_open_timeout_ms(),
			split_storage_timeout_ms: config.maintainer_split_storage_timeout_ms(),
			materialize_max_backoff_ms: config.maintainer_materialize_max_backoff_ms(),
			group_read_max_backoff_ms: config.maintainer_group_read_max_backoff_ms(),
			stop_holder_wait_ms: config.maintainer_stop_holder_wait_ms(),
			memtable_full_shed_after_ms: config.maintainer_memtable_full_shed_after_ms(),
			startup_readiness_warn_after_ms: config.maintainer_startup_readiness_warn_after_ms(),
			startup_readiness_warn_interval_ms: config
				.maintainer_startup_readiness_warn_interval_ms(),
			startup_readiness_sample_limit: config.maintainer_startup_readiness_sample_limit(),
		}
	}
}

impl Default for MaintainerTuning {
	fn default() -> Self {
		Self::PRODUCTION
	}
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MaintainerConfig {
	/// Retry intervals, deadlines and request windows. Storage workers set it from
	/// `storage.maintainer_*`.
	pub tuning: MaintainerTuning,
	pub alarms: crate::alarms::Limits,
	/// The versions this grant writes its tablet's data at. The supervisor sets them from
	/// the topology for every grant; the default is the lowest versions this binary writes.
	pub write_versions: TabletWriteVersions,
	pub idle_unload_after_ms: u64,
	/// Existing topology datacenter label, supplied by process bootstrap.
	pub local_region: u16,
	/// The worker this maintainer runs on, set by the tablet supervisor from its grant. A
	/// granted maintainer always holds a replica of each of its volumes there, so reads that
	/// may come from any in-sync replica prefer this one and stay in process.
	pub local_worker: Option<WorkerId>,
	/// Minimum wall-clock age before checking an unfinished fork's destination.
	pub fork_check_grace_ms: u64,
	/// Bounded background image copies per maintainer.
	pub max_concurrent_materializations: u32,
	/// Maximum sparse candidate chunks retained by one copy page.
	pub materialize_batch_chunks: u32,
	pub checkpoints: depot_fs_core::checkpoints::CheckpointConfig,
	pub max_requests: u32,
	/// Opens of one grouped volume held while its lazy fork or a group read its open needs is
	/// in progress. An open arriving with this many already waiting is refused as overloaded.
	/// Production sets it from `depot.groups.max_open_waiters_per_volume`.
	pub max_lazy_fork_waiters_per_volume: u32,
	/// Fork numbers the group cache may want read at once across the tablet's groups. A pin
	/// or acquire that needs more asks for the rest once reads drain these. Production sets
	/// it from `depot.groups.max_wanted_forks`.
	pub max_group_wanted_forks: u32,
	/// Child groups whose status the group cache may be learning at once for the fork pins
	/// loaded volumes left waiting. A load past it leaves its other children waiting in the
	/// store until the volume's next pin or load. Production sets it from
	/// `depot.groups.max_pin_wait_children`.
	pub max_group_pin_wait_children: u32,
	/// Group volume reads the group cache has in flight at once across the tablet's groups.
	/// An entry due for a read past it waits for a read to finish. Production sets it from
	/// `depot.groups.max_reads_in_flight`.
	pub max_group_reads_in_flight: u32,
	/// Volumes this maintainer remembers a lazy fork found absent at the fork. Past it the
	/// oldest mark is forgotten, and that volume's next open runs a lazy fork job again, or is
	/// refused as overloaded when no job is free.
	/// Production sets it from `depot.groups.max_absent_lazy_forks`.
	pub max_absent_lazy_forks: u32,
	/// Lazy fork jobs (group forks an open starts) running at once. Other fork jobs use the
	/// `max_background_cold_reads` window, so neither kind takes the other's jobs. Production
	/// sets it from `depot.groups.max_lazy_fork_jobs`.
	pub max_lazy_fork_jobs: u32,
	/// Lazy fork jobs parked behind an unproven parent tail, which hold only memory: no I/O,
	/// no timer and no slot of `max_lazy_fork_jobs`. At the cap the oldest parked job is
	/// dropped, and its destination's next open resumes its stored fork. Production sets it
	/// from `depot.groups.max_parked_lazy_fork_jobs`.
	pub max_parked_lazy_fork_jobs: u32,
	/// Recoveries that fence the writers of an archived group's loaded volumes, running at
	/// once. Apart from `max_repairs`, so an archive never takes crash repairs' slots.
	/// Production sets it from `depot.groups.max_archive_fences`.
	pub max_archive_fences: u32,
	/// Queued events the maintainer's inbox holds before senders are rejected as overloaded.
	pub inbox_capacity: u32,
	/// Volume opens queued in the inbox, not yet taken by the runner, at which a new open is
	/// refused at submit. Other inbox events do not count.
	pub max_queued_opens: u32,
	/// Union of member listings, including orphan incarnations. Size for all three shards.
	/// A loaded volume costs about 1.8 KiB of maintainer heap (the `maintainer_memory` test),
	/// so the default of 500,000 holds under 1 GiB per tablet.
	pub max_loaded_volumes: u32,
	/// Maximum batching age from the first unflushed log entry, plus up to 10% jitter.
	/// Production sets it from `DepotConfig::write_to_cold_after_ms`.
	pub write_to_cold_after_ms: u64,
	/// Committed encoded suffix bytes that bypass the age timer (at most 256 MiB).
	pub write_to_cold_above_bytes: u64,
	/// Throttle for memtable flushes that nobody urgently waits on, such as tiering passes
	/// of volumes that reached their batching age. Every flush makes one L0 SST, so passes
	/// that come due close together wait up to this long and share one, which keeps L0
	/// within reach of compaction. The data is already on the log shards' disks, so waiting
	/// costs only replay length.
	pub memtable_flush_throttle_ms: u64,
	/// Unflushed applied bytes at which a volume that did not request a flush joins one
	/// that another volume requested. A flush makes the whole tablet memtable durable, so
	/// publishing such a volume's cold position costs only its record row. The largest
	/// volumes join first, up to `max_flush_records` records. `u64::MAX` disables it.
	pub flush_piggyback_min_bytes: u64,
	/// Bytes applied on the tablet since its last pass at which a pass starts at once,
	/// carrying the volumes with the most unflushed bytes. SlateDB uploads a memtable by
	/// itself when it reaches its L0 SST size, but only a pass records the cold positions
	/// that let the logs trim, so the pass must come first. The supervisor sets it to three
	/// quarters of the tablet's L0 SST size.
	pub tablet_flush_above_bytes: u64,
	/// Volumes in one batched forget or trim. It must not exceed the log shards'
	/// `max_forget_batch_volumes`, which rejects larger batches; the storage service sets it
	/// from that same setting.
	pub max_forget_batch_volumes: u32,
	/// Client cold reads in flight at once: session opens, lifecycle row lookups and
	/// session reads together share this window.
	pub max_cold_reads: u32,
	/// Session reads of one volume admitted while reads of other volumes wait, so one large
	/// scan cannot hold every client read slot of its tablet. Slots no other volume waits
	/// for still go to the capped volume. Zero admits session reads in arrival order only.
	pub max_cold_reads_per_volume: u32,
	/// Size of each background cold-read window: held-image source reads, replica log
	/// reads, fork jobs and fork cleanup jobs are each bounded by it separately, so raising
	/// the client window never widens them.
	pub max_background_cold_reads: u32,
	/// Reads of one inherited layer served at once for fork children (base chunk and base row
	/// reads). They serve live clients, so they never take a background window; past this cap
	/// they are refused as retryable overload.
	pub max_base_reads: u32,
	/// Simulation only: runner time each admitted filesystem read request costs, spent on the
	/// simulated clock so a maintainer busy with reads queues them as a loaded one does. Zero
	/// in deployments, where real processing time passes on its own.
	pub simulated_fs_read_cost_us: u64,
	/// Filesystem applies and loads admitted to the tablet store at once. It bounds how
	/// much keyed work runs ahead of a tablet-wide operation or a newly queued read.
	pub max_keyed_in_flight: u32,
	/// Flushes that may stage at once.
	pub max_flush_staging: u32,
	/// Flushes in flight at once, staging or uploading. A staging
	/// flush counts because it uploads next.
	pub max_flush_uploads: u32,
	/// Queued store items one admission pass looks at past work that cannot start yet.
	pub admission_scan_limit: u32,
}

impl Default for MaintainerConfig {
	fn default() -> Self {
		Self {
			tuning: MaintainerTuning::PRODUCTION,
			alarms: Default::default(),
			write_versions: TabletWriteVersions::lowest(),
			idle_unload_after_ms: 600_000,
			local_worker: None,
			local_region: 0,
			fork_check_grace_ms: 60_000,
			max_concurrent_materializations: 2,
			materialize_batch_chunks: 1024,
			checkpoints: Default::default(),
			max_requests: 1024,
			max_lazy_fork_waiters_per_volume: 64,
			max_group_wanted_forks: 16_384,
			max_group_pin_wait_children: 16_384,
			max_group_reads_in_flight: 64,
			max_absent_lazy_forks: 65_536,
			max_lazy_fork_jobs: 32,
			max_parked_lazy_fork_jobs: 1024,
			max_archive_fences: 16,
			inbox_capacity: 4096,
			max_queued_opens: 1024,
			max_loaded_volumes: 500_000,
			write_to_cold_after_ms: 60_000,
			write_to_cold_above_bytes: 64 * 1024 * 1024,
			memtable_flush_throttle_ms: 10_000,
			flush_piggyback_min_bytes: 16 * 1024,
			tablet_flush_above_bytes: 48 * 1024 * 1024,
			max_forget_batch_volumes: depot_types::log_shard::DEFAULT_MAX_GRANT_BATCH_VOLUMES,
			max_cold_reads_per_volume: 0,
			max_cold_reads: 64,
			max_background_cold_reads: 4,
			max_base_reads: 64,
			simulated_fs_read_cost_us: 0,
			max_keyed_in_flight: 256,
			max_flush_staging: 1,
			max_flush_uploads: 2,
			admission_scan_limit: 1024,
		}
	}
}

impl MaintainerConfig {
	/// The maintainer's bounds and intervals.
	pub fn tuning(&self) -> &MaintainerTuning {
		&self.tuning
	}
}

/// One replica's synced state from its log shard. `state` is absent when the replica
/// is no longer loaded there. `entries` are synced entries the replica learned are
/// committed since its previous notice, as a read from the first of them would return.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct StatusNotice {
	pub volume_log_key: depot_types::VolumeLogKey,
	pub state: Option<rivet_data::generated::depot_log_shard_v1::VolumeLogReplicaState>,
	pub cold_write:
		Option<rivet_data::generated::depot_storage_worker_protocol_v1::ColdWriteStatus>,
	pub entries: Vec<rivet_data::generated::depot_log_shard_v1::VolumeLogEntry>,
}

/// What a `ReadRowRequest` reads from the store.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RowRead {
	/// The name's pointer, the newest stored incarnation, which an open of an unloaded name reads.
	Pointer,
	/// That incarnation's own row, which an unload of a known incarnation reads.
	Incarnation([u8; 16]),
	/// That incarnation's own row and its pin mark, the last fork its pin rows, stored pin mark
	/// or creation stamp cover, which a delete of it reads: a delete recovered from tombstones
	/// whose Deleted record never landed stamps the fork its pin reached.
	Deleting([u8; 16]),
}

/// A caller's identity is retained independently of executor operation attempts.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum OpenMode {
	/// Requires an existing volume and returns its open evidence.
	Existing,
	/// Creates if absent and returns the create response with reusable open evidence.
	Create,
	/// Creates if absent through VolumeOpenRequest and returns an open response.
	CreateIfAbsent,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct OpenVolume {
	pub retention: Option<depot_fs_core::FsRetentionPolicy>,
	/// Original UPS deadline, retained across row lookup and replica loading.
	pub deadline_boot_ms: u64,
	/// Logical client identity, reused across create/open retries. Internal recovery may omit it.
	pub client_incarnation: Option<[u8; 16]>,
	pub request_id: RequestId,
	pub worker_id: WorkerId,
	/// The opening process, kept with the claim this open grants. Admission keeps it only when
	/// it names `worker_id`, the transport's source; otherwise the claim's holder is unknown.
	pub holder: Option<rivet_data::generated::shared_depot_types_v1::VolumeHolder>,
	pub volume_key: depot_types::VolumeKey,
	pub mode: OpenMode,
	/// The opener's first writes, written with the replicas when this open creates the volume.
	/// See `VolumeCreateOptions.initial`.
	pub initial: Vec<rivet_data::generated::depot_log_shard_v1::PayloadWrite>,
	/// Keys to read back when the open finds the volume existing with no log tail. See
	/// `VolumeCreateOptions.read`.
	pub read: Option<rivet_data::generated::depot_client_protocol_v2::VolumeReadKeys>,
	/// When the volume has no record and its group has a base, make it from the parent
	/// group's copy at the fork before anything else; see `VolumeOpenRequest.lazyFork`.
	pub lazy_fork: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum MaintainerTimer {
	/// A failed group record read is queued again for a read slot.
	GroupReadRetry(rivet_keys::keys::codec::GroupId),
	/// **When**
	///
	/// The earliest cached alarm or retry deadline becomes due while serving.
	///
	/// **State**
	///
	/// Drains due candidates and frees bounded frontier capacity.
	///
	/// **Effects**
	///
	/// Refills bounded ordered pages when capacity frees and arms the next known deadline.
	Alarms,
	/// **When**
	///
	/// The earliest idle check of a loaded volume is due. It is armed at the head of
	/// the idle check queue after every event while serving and cancelled when the
	/// queue is empty or the maintainer stops serving.
	///
	/// **State**
	///
	/// Takes a bounded number of due volumes and rechecks each against its current
	/// `last_activity`. A volume that became active is rescheduled at its new deadline.
	/// An idle volume that orphan cleanup can prove is an orphaned minority is left to
	/// that cleanup. Any other idle live volume without a pending open begins an idle
	/// unload. Neither is queued again: a cancelled unload and a finished open schedule
	/// the next check from the volume's activity. During an operator repair every due
	/// volume is parked until the repair ends.
	///
	/// **Effects**
	///
	/// Starts the existing recovery, flush and forget path, and `ForgetVolumeRequest`s
	/// for due orphans. The timer is rearmed at the new queue head, at once when due
	/// volumes remain.
	IdleUnload,
	/// **When**
	///
	/// An open waiting for its read-back reaches its reply budget, armed when the read began.
	///
	/// **State**
	///
	/// Drops the pending read-back. A read still in flight completes into nothing.
	///
	/// **Effects**
	///
	/// Replies to the open without the read-back values.
	OpenRead(RequestId),
	/// **When**
	///
	/// A fork caller reaches its original deadline.
	///
	/// **State**
	///
	/// Drops only the waiting reply while durable coordination remains owned.
	///
	/// **Effects**
	///
	/// Replies unavailable without cancelling the job.
	ForkRequest(RequestId),

	/// **When**
	///
	/// An uncertain source attempt reaches its retry delay, a failure op waits for the log
	/// to serve, or a group fork's Inspect or Prepare the store refused as busy waits to be
	/// sent again.
	///
	/// **State**
	///
	/// Restores the exact prepared image/cursor as ready, submits the failure op again, or
	/// queues the refused store step again.
	///
	/// **Effects**
	///
	/// The normal drive pass dispatches one new attempt; a queued store step goes to the
	/// store, or is held again until the rows mark lands.
	ForkRetry(depot_types::VolumeKey),

	/// **When**
	///
	/// A materialization's source read failed or was refused, and its backoff ended.
	///
	/// **State**
	///
	/// Hands the scope's volume back to discovery: scanned now when a job is free, else kept
	/// with the work skipped for want of a job.
	///
	/// **Effects**
	///
	/// At most one scan of that volume's pending rows, which resumes the durable cursor.
	MaterializeRetry(depot_fs_core::keys::slatedb::Scope),

	/// **When**
	///
	/// Persisted sweep discovery is due after startup, after the previous bounded page,
	/// or after a finished store operation that can write pending rows marked the volume
	/// keys it touched. It is never armed once discovery is `Done`.
	///
	/// **State**
	///
	/// Reserves the waiting scan's next page, of every pending row or of one marked volume
	/// key's rows, when its earlier sweeps have drained, otherwise waits `retry_ms` for them.
	///
	/// **Effects**
	///
	/// Queues the scan on the existing store owner.
	PendingWorkTick,
	/// **When**
	///
	/// `held_sweep_retry_ms` after a sweep found its incarnation held by an unexpired read
	/// session. Read sessions expire inside the store, so their release produces no event.
	/// A sweep held by a checkpoint or fork hold arms no deadline; the release of that hold
	/// queues it again.
	///
	/// **State**
	///
	/// Moves every sweep waiting in memory back onto the store queue.
	///
	/// **Effects**
	///
	/// The store queue issues `SweepPendingRequest` for each.
	HeldSweepRetry,
	/// **When**
	///
	/// The earliest queued fork check or release in `fork_cleanup.due` is due. It is
	/// armed at the queue head after every event while serving and cancelled when the
	/// queue is empty or the maintainer stops serving.
	///
	/// **State**
	///
	/// Takes a bounded number of due checks and releases and queues an inspection of
	/// each whose cleanup job is not already running. One that finds the cleanup jobs
	/// full is queued again `retry_ms` later.
	///
	/// **Effects**
	///
	/// The store queue issues `ForkCleanupRequest` with `Action::Inspect` for each; the
	/// timer is rearmed at the new queue head, at once when due entries remain.
	ForkCleanupDue,

	/// **When**
	///
	/// The earliest retention check of a registered volume with a retention policy is
	/// due, even when no new client write arrives. It is armed at the head of the
	/// retention queue after every event while serving.
	///
	/// **State**
	///
	/// Takes a bounded number of due volumes and rederives each deadline from
	/// `retention_checked_boot_ms` and the current policy. An elapsed policy marks the
	/// volume for a coalesced flush at completed applied progress; the flush that
	/// records the new check time schedules it again. A volume that is not due yet is
	/// rescheduled at its deadline, a deleting or quiescing one retries after
	/// `retry_ms`, and one without an active policy is dropped until a record with a
	/// policy schedules it again.
	///
	/// **Effects**
	///
	/// Queues the existing filesystem flush. The timer is rearmed at the new queue head.
	RetentionDue,

	/// **When**
	///
	/// The caller's original checkpoint administration deadline expires, or half of what was
	/// left of it when a `Latest` checkpoint entered `Proving`.
	///
	/// **State**
	///
	/// Removes the waiting caller; an already sent mutation remains owned. A checkpoint that
	/// left `Proving` before its deadline keeps waiting.
	///
	/// **Effects**
	///
	/// Replies `TailUnproven` to a checkpoint still proving, and an unavailable outcome to any
	/// other, without cancelling durable work. A checkpoint that left `Proving` has the timer
	/// armed again at its full deadline.
	CheckpointRequest(RequestId),
	/// **When**
	///
	/// A reference caller reaches its original deadline.
	///
	/// **State**
	///
	/// Removes its waiting reply while retaining dispatched mutations.
	///
	/// **Effects**
	///
	/// Replies unavailable; the operation still consumes its eventual durable result.
	ForkReferenceRequest(RequestId),

	/// **When**
	///
	/// The first unflushed filesystem entry reaches its age deadline.
	///
	/// **State**
	///
	/// Marks the current applied position due without extending the deadline.
	///
	/// **Effects**
	///
	/// Coalesces a record flush through the store queue.
	///
	FilesystemDue(depot_types::VolumeLogKey),
	/// **When**
	///
	/// A failed committed read or a hot leftover's cold-row lookup reaches its retry delay.
	///
	/// **State**
	///
	/// Releases that volume for another qualified read or queues the cold-row lookup.
	///
	/// **Effects**
	///
	/// The shared dispatch reads from a current InSync source or the durable store.
	///
	FilesystemRetry(depot_types::VolumeLogKey),
	/// **When**
	///
	/// The filesystem flush coalescing window ends: `MaintainerTuning::cold_batch_delay_ms`
	/// after a prompt flush request, or `memtable_flush_throttle_ms` after a throttled one
	/// when nothing prompt moved it earlier.
	///
	/// **State**
	///
	/// Clears the scheduled deadline, so the next request arms a new window, and retains
	/// the due positions while waiting for the store.
	///
	/// **Effects**
	///
	/// Queues one shared record flush.
	///
	FilesystemFlushBatch,

	/// **When**
	///
	/// The open's answer deadline passes: half of the caller's remaining time when the open
	/// was admitted, so the refusal reaches the caller before its own deadline.
	///
	/// **State**
	///
	/// Retires only the matching caller; late loads remain observations for cleanup.
	///
	/// **Effects**
	///
	/// Releases the caller and schedules orphan cleanup.
	OpenRequest(RequestId),

	/// **When**
	///
	/// A reopen parked behind a membership recovery with a required learner has waited
	/// `repair_open_wait_ms` without that recovery joining.
	///
	/// **State**
	///
	/// Marks the key's recovery jobs cancelled when the same caller still waits; the open
	/// resumes once they join, and the serving client matches the learner.
	///
	/// **Effects**
	///
	/// Cancels each running recovery through its executor.
	RepairWait(RequestId),
	/// **When**
	///
	/// The runtime fires after Learning begins serving, or after the previous copy round.
	///
	/// **State**
	///
	/// An idle Learning maintainer starts preparation; other phases or active rounds ignore it.
	///
	/// **Effects**
	///
	/// Starts a bounded status round and queues a cold pass before learner loads and suffix reads.
	CatchUp,
	/// Releases only caller bookkeeping; deletion continues after its uncertain reply.
	DeleteRequest(depot_types::VolumeLogKey),
	/// Makes failed member work eligible for another bounded attempt, and re-drives a delete
	/// waiting to log its volume's fork pin.
	DeleteRetry(depot_types::VolumeLogKey),
	/// Resumes the same checkpoint, child clone or coordinator report after backoff.
	SplitRetry,
	/// **When**
	///
	/// A pinned parent, a failed forget of its log, or a failed cleanup/report reaches its
	/// retry interval.
	///
	/// **State**
	///
	/// Makes only the assigned waiting cleanup eligible for another attempt; a log forget
	/// drops members that left the replica set.
	///
	/// **Effects**
	///
	/// Dispatch queues deletion, forgets the next member's log replica, or repeats the
	/// coordinator report under the current grant.
	RetiredRetry([u8; 16]),
	/// **When**
	///
	/// An unaccepted parent log import report reaches its retry interval.
	///
	/// **State**
	///
	/// Makes the report due again.
	///
	/// **Effects**
	///
	/// The next drive reports the import again under the current grant.
	ParentLogReportRetry,
	/// **When**
	///
	/// An unaccepted version marks report reaches its retry interval.
	///
	/// **State**
	///
	/// Clears the retry wait.
	///
	/// **Effects**
	///
	/// Dispatch reports the current marks again if the manifest still lacks them.
	VersionMarksRetry,
	/// Releases the bounded retry wait for a closed volume recovery client.
	UnloadRecoveryRetry(depot_types::VolumeLogKey),
	/// Retries unavailable conditional forgets after their backoff.
	UnloadRetry(depot_types::VolumeLogKey),
	/// **When**
	///
	/// A requested close began its unload, armed for `MaintainerTuning::close_notice_wait_ms`:
	/// the window in which the members' shards notice the writer's last appends.
	///
	/// **State**
	///
	/// Ends the unload's wait for notices. A stale timer for an unload that is gone or no
	/// longer waiting changes nothing.
	///
	/// **Effects**
	///
	/// A targeted status probe of the volume when a member still shows a tail above what
	/// the members prove committed; otherwise none. The unload is marked for its next drive.
	CloseNotices(depot_types::VolumeLogKey),
	/// **When**
	///
	/// The earliest retry of a holder watch topology refused is due. Armed at the head of the
	/// retry queue after every event while serving; nothing arms it while every watch holds.
	///
	/// **State**
	///
	/// Takes a bounded number of due holders and marks them for `finish_event`.
	///
	/// **Effects**
	///
	/// `WatchHolderRequest` for each due holder that still has a parked volume here.
	HolderWatchRetry,
	ReadRequest(RequestId),
	Operation(OpId),
	ListRetry(WorkerId),
	/// **When**
	///
	/// A failed promotion listing reaches its retry interval.
	///
	/// **State**
	///
	/// Releases that worker's retry wait under the current Joint assignment.
	///
	/// **Effects**
	///
	/// Dispatch retries a bounded version-fenced listing if it is still needed.
	PromotionRetry(WorkerId),
	/// **When**
	///
	/// A forget, an abandoned create or a finished or expired open asked for orphan
	/// cleanup to run again after `retry_ms`. It is never armed periodically.
	///
	/// **State**
	///
	/// Collects idle loaded volumes that lost their replica quorum, within the forget
	/// window, when every member of a stable replica set has been listed.
	///
	/// **Effects**
	///
	/// `ForgetVolumeRequest`s for orphaned replicas.
	OrphanSweep,
	/// **When**
	///
	/// The age fallback for creation rows expires: `write_to_cold_after_ms` after the
	/// first row entered an empty `pending_rows` queue, or after serving began with rows
	/// waiting. It is cancelled when a pass takes the last waiting row, so nothing is
	/// armed while no row waits.
	///
	/// **State**
	///
	/// Queues one cold-store pass on the store queue.
	///
	/// **Effects**
	///
	/// None directly; the store queue dispatches `WriteToColdRequest`.
	WriteToCold,
	/// **When** The first ready cut or deletion row's coalescing window expires.
	/// **State** Releases the scheduled batch and queues one store pass.
	/// **Effects** Writes ready rows and cuts subject to the existing byte and volume caps.
	ColdBatch,
	/// **When**
	///
	/// A retained creation reaches its retry deadline, including after its caller expires.
	///
	/// **State**
	///
	/// Releases initial entry buffers and reconciles quorum-held creation metadata. A
	/// minority remains retained until idle; its expiry is rearmed while it is active.
	///
	/// **Effects**
	///
	/// Queues ordinary cold work, schedules another expiry, or collects proven orphans.
	CreationExpired(depot_types::VolumeLogKey),
	/// **When**
	///
	/// The earliest scheduled status check of a loaded volume is due. It is armed at
	/// the head of the status schedule after every event and cancelled when the
	/// schedule is empty or the maintainer stops serving.
	///
	/// **State**
	///
	/// Clears the armed marker. The poll drive that follows takes due volumes, in
	/// check-time order, and reschedules each with its backed-off interval.
	///
	/// **Effects**
	///
	/// Batched `ReadVolumeLogStatusRequest`s to every member for the due volumes, and
	/// the timer rearmed at the new head.
	Poll,
	TrimRetry(depot_types::VolumeLogKey, WorkerId),
	/// **When**
	///
	/// A failed reload of a member missing from a loaded volume waited its backoff. Armed
	/// when the load fails or times out while the member is still eligible.
	///
	/// **State**
	///
	/// Requeues the member's repair as ready. A repair that is gone or no longer waiting,
	/// after a fence or an earlier drop, is left alone.
	///
	/// **Effects**
	///
	/// A `LoadVolumeRequest` to the member when a load slot is free and the volume is still
	/// eligible; otherwise none.
	MemberRepairRetry(depot_types::VolumeLogKey, WorkerId),
	/// **When**
	///
	/// The earliest background cold-voter repair deadline in `member_repairs.cold_voters` is
	/// due. Armed at the queue head after every event while serving and cancelled when the
	/// queue is empty or the maintainer stops serving.
	///
	/// **State**
	///
	/// Pops a bounded batch of due loaded volumes that hold a voter quorum without an in-sync
	/// quorum and at least one intact `Repairing` voter, advancing each through cold-record
	/// lookup, lagging cold trim, fresh status barrier, or `match_at_cold` promotion. Volumes
	/// that are no longer eligible or are proven unpromotable are untracked.
	///
	/// **Effects**
	///
	/// Queues `FilesystemLoadRequest` (`StopProof`), lagging trims, `ReadVolumeLogStatusRequest`
	/// volume barriers, or bounded `ClaimRequest`/`MarkInSyncRequest` cold matches, and rearms
	/// the timer at the next queue head.
	ColdVoterRepair,
	/// **When**
	///
	/// The oldest maintainer log entry whose ops are all applied reached the tiering age.
	/// Armed at that age while serving, moved when the oldest such entry changes, and
	/// cancelled when none is left above cold.
	///
	/// **State**
	///
	/// Marks the log as owed a pass.
	///
	/// **Effects**
	///
	/// Schedules the throttled pass, which covers the log's applied entries and writes the
	/// cold position it may trim to.
	MaintainerLogDue,
	/// **When**
	///
	/// The tablet store's memtable budget has stayed full for
	/// `MaintainerTuning::memtable_full_shed_after_ms` since it filled.
	///
	/// **State**
	///
	/// Starts shedding: reads that would wait for an apply or queued store work, and opens
	/// whose row lookup would queue behind store work, are refused.
	///
	/// **Effects**
	///
	/// Refuses as overloaded every read already parked for an apply or queued behind store
	/// work, and every open whose row lookup is queued behind store work.
	MemtableBudgetShed,
	/// **When**
	///
	/// `MaintainerTuning::inexpressible_hold_ms` after an apply or fork copy first held a row
	/// no `depot.fs_rows` version of this grant can express, while one still holds. One timer
	/// serves the whole tablet: it is armed when the first such hold appears and cancelled
	/// when the last one is released or dropped.
	///
	/// **State**
	///
	/// While serving with such a hold, ends the lifetime gracefully as a drain does
	/// (`Draining`, then `Stopped` once the cold store closes); the supervisor then takes a
	/// fresh grant, which selects versions again. Otherwise changes nothing.
	///
	/// **Effects**
	///
	/// Cancels the lifetime's timers and work and emits `CloseCold`, as a drain does.
	InexpressibleHoldDeadline,
	/// **When**
	///
	/// A maintainer log request to this member failed or was refused, and its retry delay
	/// passed.
	///
	/// **State**
	///
	/// Lets the member take its next request again.
	///
	/// **Effects**
	///
	/// The next drive sends the member the request its replica needs.
	MaintainerLogRetry(WorkerId),
}

/// Immutable recovery work the maintainer selected for one volume.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RecoveryRequest {
	/// Optional matching allowance; required membership work uses the existing owner budget.
	pub finish_recovery_timeout_ms: Option<u64>,
	/// Captured required destinations. The admitted replica set and assignment cancellation
	/// retain their version/disk binding; matching still checks each replica incarnation.
	pub required_members: std::collections::BTreeSet<WorkerId>,
	pub volume_log_key: depot_types::VolumeLogKey,
	pub row: rivet_data::generated::shared_depot_fs_v2::FsVolumeRecord,
	pub replica_set: rivet_data::generated::shared_depot_types_v1::TabletReplicaSet,
	pub timeout_ms: u64,
	/// The claim epoch this maintainer issued for the recovery client, which never chooses
	/// its own.
	pub claim_epoch: u64,
}

/// What applying a replayed maintainer log op left to do.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ReplayOutcome {
	/// The op's change is in the store.
	Applied,
	/// A retention checkpoint pass ran for `key`. `checkpoint_seq` is the volume seq of the
	/// newest retention checkpoint the store holds after it, or `None` when none exists; a
	/// check while the volume is still applied at that seq takes nothing.
	RetentionChecked {
		key: depot_types::VolumeLogKey,
		checkpoint_seq: Option<u64>,
	},
	/// A fork publication whose copied metadata may not have reached cold before the move.
	/// The store holds the fork's preparation again; the op is done once the fork has copied
	/// its metadata again and published.
	ResumeFork(depot_fs_core::FsForkSpec),
	/// A fork pin of `key` through `last_fork` is in the store, so the volume's entries may
	/// apply past the pin's cut.
	ForkPinned {
		key: depot_types::VolumeLogKey,
		last_fork: u64,
	},
}

/// The outcome of one deletion sweep step.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DeleteSweepResult {
	/// A read session or a fork or checkpoint hold keeps the data; the step runs again later.
	Held,
	/// The record is released and the data belongs to a pending sweep.
	Complete,
}

/// What an operator inspection read from the store for one name: its pointer row, the fork or
/// restore prepared for it, and the own record row of each incarnation it asked about, in the
/// order asked. Read without ordering against store writes, so it may predate a change in
/// flight; every repair call checks its own fence again.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RepairRecords {
	pub pointer: Option<rivet_data::generated::shared_depot_fs_v2::FsVolumeRecord>,
	pub pending_fork: Option<rivet_data::generated::shared_depot_fs_v2::FsPendingFork>,
	pub incarnations: Vec<(
		[u8; 16],
		Option<rivet_data::generated::shared_depot_fs_v2::FsVolumeRecord>,
	)>,
}

/// A repair claim's client to open: a serving volume client over the maintainer's replica
/// transport, claiming `volume_log_key` at the maintainer-issued `claim_epoch` from `row`'s
/// cold position.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RepairClaimOpen {
	pub volume_log_key: depot_types::VolumeLogKey,
	pub row: rivet_data::generated::shared_depot_fs_v2::FsVolumeRecord,
	pub replica_set: rivet_data::generated::shared_depot_types_v1::TabletReplicaSet,
	pub claim_epoch: u64,
	pub timeout_ms: u64,
}

/// What an opened repair claim holds: its identity, its committed claim entry, and the members
/// that acknowledged the entry or did not.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RepairClaimOpened {
	pub client: rivet_data::generated::shared_depot_types_v1::ClientIdentity,
	pub claim_entry: rivet_data::generated::shared_depot_types_v1::VolumeLogPosition,
	pub in_sync: Vec<WorkerId>,
	pub incomplete: Vec<WorkerId>,
}

/// Why a repair claim's append failed: nothing was written, or the entry may have been.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RepairAppendFailure {
	NotExecuted(String),
	Unknown(String),
}
