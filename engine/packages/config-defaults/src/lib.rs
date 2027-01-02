//! Shared default values and fixed protocol bounds referenced by both `rivet-config`
//! (for config resolution and validation) and lower-level state machine crates (including
//! `wasm32` builds that cannot depend on `rivet-config`).
//!
//! Keep every value defined in one place here so config defaults, validation floors, and
//! runtime defaults cannot drift apart.

/// Partition maintainer defaults and fixed protocol bounds.
pub mod maintainer {
	pub const HELD_SWEEP_RETRY_MS: u64 = 60_000;
	pub const MAX_DELETE_REQUESTS: u32 = 16;
	pub const MAX_DELETE_ROWS: u32 = 1_024;
	pub const MAX_REPAIRS: u32 = 4;
	pub const REPAIR_QUIET_MS: u64 = 1_000;
	pub const REPAIR_OPEN_WAIT_MS: u64 = 1_000;
	/// Fixed protocol bound: longest volume key accepted by maintainer and shards.
	pub const MAX_VOLUME_KEY_BYTES: u32 = 4_096;
	pub const LISTING_PAGE_SIZE: u32 = 128;
	pub const OPERATION_TIMEOUT_MS: u64 = 5_000;
	pub const COLD_IO_TIMEOUT_MS: u64 = 60_000;
	pub const MAX_ROWS_PER_PASS: u32 = 128;
	pub const MAX_FLUSH_RECORDS: u32 = 1_024;
	pub const MAX_FORGETS_IN_FLIGHT: u32 = 32;
	/// Fixed protocol bound: largest initial write payload one volume creation carries.
	pub const MAX_INITIAL_BYTES: u64 = 256 * 1024;
	pub const MAX_PENDING_INITIAL_BYTES: u64 = 16 * 1024 * 1024;
	pub const RETRY_MS: u64 = 1_000;
	pub const MAX_MEMBER_REPAIR_LOADS: u32 = 16;
	/// Fixed protocol bound: largest cold-read page size.
	pub const MAX_COLD_READ_BYTES: u32 = 4 * 1024 * 1024;
	/// Two of the largest cold reads with the longest volume key and 64 bytes of framing each.
	pub const MIN_COLD_BYTES: u64 =
		2 * (MAX_COLD_READ_BYTES as u64 + MAX_VOLUME_KEY_BYTES as u64 + 64);
	pub const MAX_STATUS_REQUESTS: u32 = 16;
	pub const MAX_STATUS_BATCH_VOLUMES: u32 = 256;
	pub const MAX_TRIM_REQUESTS: u32 = 512;
	pub const STATUS_POLL_MS: u64 = 2_000;
	pub const HOLDER_CHECK_AFTER_MS: u64 = 300_000;
	pub const MEMBERSHIP_HOLDER_WAIT_MS: u64 = 900_000;
	pub const INEXPRESSIBLE_HOLD_MS: u64 = 30_000;
	pub const REPAIR_TIMEOUT_MS: u64 = 60_000;
	pub const CREATION_RETRY_MS: u64 = 60_000;
	pub const COLD_BATCH_DELAY_MS: u64 = 10;
	pub const MEMBER_REPAIR_MAX_BACKOFF_MS: u64 = 30_000;
	pub const MAX_COLD_BYTES: u64 = 64 * 1024 * 1024;
	pub const MAX_LOG_BYTES: u64 = 16 * 1024 * 1024;
	/// Five times the log shard's default append notice delay.
	pub const CLOSE_NOTICE_WAIT_MS: u64 = 500;
	pub const OPEN_APPLY_LAG_BYTES: u64 = 64 * 1024 * 1024;
	pub const OPEN_APPLY_STALL_MS: u64 = 5_000;
	pub const COLD_OPEN_TIMEOUT_MS: u64 = 60_000;
	pub const SPLIT_STORAGE_TIMEOUT_MS: u64 = 60_000;
	pub const MATERIALIZE_MAX_BACKOFF_MS: u64 = 60_000;
	pub const GROUP_READ_MAX_BACKOFF_MS: u64 = 30_000;
	pub const STOP_HOLDER_WAIT_MS: u64 = 15_000;
	pub const MEMTABLE_FULL_SHED_AFTER_MS: u64 = 1_000;
	pub const STARTUP_READINESS_WARN_AFTER_MS: u64 = 120_000;
	pub const STARTUP_READINESS_WARN_INTERVAL_MS: u64 = 60_000;
	pub const STARTUP_READINESS_SAMPLE_LIMIT: usize = 4;
}

/// Worker topology lease, discovery, lookup, and watch defaults.
pub mod topology {
	/// Fixed cluster-wide heartbeat TTL; every worker must agree on it.
	pub const LEASE_TTL_MS: u64 = 30_000;
	pub const LEASE_RENEW_INTERVAL_MS: u64 = 3_000;
	/// Fixed cluster-wide lease safety margin; every worker must agree on it.
	pub const LEASE_SAFETY_MARGIN_MS: u64 = 3_000;
	/// Fixed cluster-wide same-ID takeover grace; every worker must agree on it.
	pub const LEASE_ZOMBIE_GRACE_MS: u64 = 2_000;
	pub const LEASE_IO_TIMEOUT_MS: u64 = 1_000;
	pub const LEASE_HEARTBEAT_ATTEMPT_MS: u64 = 3_000;
	pub const DEFAULT_REFRESH_INTERVAL_MS: u64 = 10_000;
	pub const LEASE_REFRESH_HINT_INTERVAL_MS: u64 = 1_000;
	pub const LEASE_BOOT_TIMEOUT_MS: u64 = 60_000;
	/// Fixed bound on object store `Last-Modified` truncation error.
	pub const LEASE_STORE_TIMESTAMP_UNCERTAINTY_MS: u64 = 1_000;
	pub const DISCOVERY_TIMEOUT_MS: u64 = 5_000;
	pub const ENDPOINT_CAPACITY: usize = 4_096;
	pub const LOOKUP_CONCURRENCY: usize = 32;
	pub const MAX_LOOKUP_CONCURRENCY: usize = 64;
	pub const LOOKUP_TTL_MS: u64 = 2_000;
	pub const LOOKUP_REQUEST_CAPACITY: usize = 128;
	pub const ENDPOINT_TIMEOUT_INVALIDATE_AFTER_MS: u64 = 5_000;
	pub const WATCH_POLL_INTERVAL_MS: u64 = 120_000;

	/// How long a worker may serve after a confirmed heartbeat write's send time.
	pub const fn lease_serving_ms(ttl_ms: u64, safety_margin_ms: u64) -> u64 {
		ttl_ms.saturating_sub(safety_margin_ms)
	}

	/// How long after a confirmed heartbeat write's send time a worker still admits new ownership.
	/// Half the serving window; at or past this point, renewals are reported late until a fresh confirmation lands.
	pub const fn lease_degrade_after_ms(ttl_ms: u64, safety_margin_ms: u64) -> u64 {
		lease_serving_ms(ttl_ms, safety_margin_ms) / 2
	}
}

/// Log shard status-notice and slow-disk defaults.
pub mod log_shard {
	pub const APPEND_NOTICE_DELAY_MS: u64 = 100;
	pub const MAX_NOTICE_ENTRY_BYTES: u32 = 64 * 1024;
	pub const MAX_NOTICE_REQUEST_ENTRY_BYTES: u64 = 1024 * 1024;
	pub const NOTICE_TIMEOUT_MS: u64 = 10_000;
	pub const NOTICE_RETRY_BASE_MS: u64 = 500;
	pub const NOTICE_RETRY_MAX_MS: u64 = 30_000;
	pub const SLOW_WRITE_MS: u64 = 100;
}

/// Volume client repair backoff defaults.
pub mod volume_client {
	pub const REPAIR_BACKOFF_BASE_MS: u64 = 50;
	pub const REPAIR_BACKOFF_MAX_MS: u64 = 3_000;
}

/// Filesystem read session defaults shared between `depot-fs-core`, `depot-worker`, and
/// `rivet-config`.
pub mod read_session {
	/// Read sessions one partition holds at once. A held session retains about 1.2 KiB of
	/// maintainer heap, so this holds under 20 MiB per partition.
	pub const DEFAULT_MAX_SESSIONS: usize = 16_384;
	/// Longest a read session lives, however often it is read.
	pub const DEFAULT_READ_SESSION_MS: u64 = 30_000;
	/// How long a read session stays registered after its last read.
	pub const DEFAULT_READ_SESSION_IDLE_MS: u64 = 2_000;
	/// Idle timeout of a session opened at the latest position, matching the session lifetime.
	pub const DEFAULT_LATEST_SESSION_IDLE_MS: u64 = 30_000;
}

/// Partition coordinator defaults and learning deadline margins.
pub mod coordinator {
	/// Default bound on a Learning phase. It must outlast the membership holder wait (15
	/// minutes by default) plus the copy of a large log suffix, so a slow but progressing
	/// learner finishes; a learner that cannot be reached or cannot catch up is aborted.
	pub const DEFAULT_LEARNING_DEADLINE_MS: u64 = 60 * 60 * 1000;
	/// Time `learning_deadline_ms` must leave for the learner's copy beyond
	/// `maintainer_membership_holder_wait_ms`.
	pub const LEARNING_COPY_MARGIN_MS: u64 = 30 * 60 * 1000;
	pub const OPERATION_TIMEOUT_MS: u64 = 5_000;
	pub const RETRY_MS: u64 = 100;
	pub const MAX_REQUESTS: usize = 128;
}

/// Cold-store per-partition memtable and compaction defaults.
pub mod cold_store {
	pub const L0_SST_BYTES: u64 = 64 * 1024 * 1024;
	pub const MAX_PARTITION_UNFLUSHED_BYTES: u64 = 512 * 1024 * 1024;
	pub const MIN_COMPACTION_SOURCES: usize = 4;
	/// How many times the smallest run of a group an older sorted run may be and still join its
	/// merge. SlateDB's own default is 4; see `storage.cold_store.include_size_threshold` for
	/// why Depot uses 8.
	pub const INCLUDE_SIZE_THRESHOLD: f64 = 8.0;
	/// Sorted runs a partition database holds before its newest runs are merged whatever their
	/// sizes. See `storage.cold_store.sorted_run_consolidation_threshold` for why 48.
	pub const SORTED_RUN_CONSOLIDATION_THRESHOLD: usize = 48;
	pub const L0_MAX_SSTS: usize = 16;
	pub const COMPACTOR_POLL_INTERVAL_MS: u64 = 5_000;
	pub const MANIFEST_POLL_INTERVAL_MS: u64 = 5_000;
	pub const COMPACTOR_COMMIT_INTERVAL_MS: u64 = 250;
	/// Fewest compactions a process allows at once by default: an L0 drain beside two merges, so
	/// a reclaim rewrite can run and leave a merge permit for the other partitions.
	pub const MIN_PROCESS_COMPACTIONS: usize = 3;
	pub const CLEANUP_CONCURRENCY: usize = 2;
	pub const RECLAIM_MIN_INTERVAL_MS: u64 = 15 * 60 * 1000;
	pub const RECLAIM_PACE_BYTES: u64 = 128 * 1024 * 1024;
	pub const RECLAIM_AMPLIFICATION_PERCENT: u64 = 50;

	/// Default number of a process's `max_process_compactions` that may be sorted-run merges:
	/// half, but two where that leaves one compaction for L0 drains, because a reclaim rewrite
	/// only starts when another merge permit stays free.
	pub const fn process_merges(max_process_compactions: usize) -> usize {
		match max_process_compactions {
			0..=2 => 1,
			3..=5 => 2,
			_ => max_process_compactions / 2,
		}
	}
}
