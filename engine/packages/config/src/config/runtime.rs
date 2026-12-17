use anyhow::{Result, bail};
use std::collections::HashMap;
use std::time::Duration;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::validation::{ensure_min_le_max, ensure_positive_opt};

#[derive(Debug, Clone, Serialize, Deserialize, Default, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Runtime {
	/// Short-lived DNS cache shared by outbound HTTP and WebSocket clients.
	#[serde(default)]
	pub dns: DnsConfig,

	/// Adjusts worker curve around this value (in millecores, i.e. 1000 = 1 core). Is not a hard limit. When
	/// unset, uses /sys/fs/cgroup/cpu.max, and if that is unset uses total host cpu.
	pub worker_cpu_max: Option<usize>,
	/// Time (in seconds) to allow for the gasoline worker engine to stop gracefully after receiving SIGTERM.
	/// Defaults to 30 seconds.
	worker_shutdown_duration: Option<u32>,
	/// Poll interval for pulling workflows and deciding whether a short sleep stays in memory.
	/// Unit is in milliseconds. Defaults to 16000.
	pub(crate) worker_poll_interval_ms: Option<u64>,
	/// Maximum wake condition keys read per workflow name in a single pull. Defaults to 20000, or
	/// 5000 for the storage compaction workflows. Set the "default" key to apply to all workflow
	/// names.
	pub(crate) worker_max_wake_keys_per_workflow_name_per_pull: Option<HashMap<String, usize>>,
	/// Maximum deduplicated workflows considered in a single pull. Defaults to 10000.
	pub(crate) worker_max_deduped_workflows_per_pull: Option<usize>,
	/// Maximum wake condition keys a worker clears when leasing workflows in a single pull.
	/// Defaults to 40000.
	/// Maximum workflows a worker attempts to lease in a single pull. Defaults to 1000.
	pub(crate) worker_max_workflows_per_pull: Option<usize>,
	pub(crate) worker_max_wake_condition_clears_per_pull: Option<usize>,
	/// Maximum concurrently running workflows of a given workflow name for the **entire cluster**.
	pub(crate) worker_max_concurrent_workflows: Option<HashMap<String, usize>>,
	/// Time (in seconds) to allow for guard to wait for pending requests after receiving SIGTERM. Defaults
	/// to nine minutes.
	guard_shutdown_duration: Option<u32>,
	/// Time (in seconds) after which the engine process will forcibly exit after receiving SIGTERM.
	/// Must be greater than or equal to both worker_shutdown_duration and guard_shutdown_duration.
	/// Defaults to nine minutes and 50 seconds, allowing the storage stop wait, singleton handover
	/// and teardown reserve.
	force_shutdown_duration: Option<u32>,
	/// Longest time (in milliseconds) a pending timer waits before reading the boot clock again.
	/// The process's timers pause while the host is suspended, so this bounds how late a timer
	/// fires after a resume. Every pending timer wakes once per period, so a short period costs
	/// CPU on hosts holding many open connections. Set to 0 to never recheck, which suits hosts
	/// that never suspend; a timer then fires late by as long as the host slept. Defaults to 1000.
	clock_suspend_recheck_ms: Option<u64>,
	/// Wait in milliseconds before a failed, panicked or returned service is started again. Must
	/// be greater than 0. Defaults to 1000.
	service_restart_delay_ms: Option<u64>,
	/// Deadline in milliseconds for a single cluster-config object-store read or write. Must be
	/// greater than 0 and at most `cluster_config_operation_timeout_ms`. Defaults to 5000.
	cluster_config_io_timeout_ms: Option<u64>,
	/// Wait in milliseconds after a failed cluster config read or an unresolved write readback
	/// before it is tried again. Must be greater than 0. Defaults to 1000.
	cluster_config_retry_ms: Option<u64>,
	/// Interval in milliseconds at which the cluster config follower reads the stored config,
	/// repairing lost change notifications. Must be greater than 0. Defaults to 60000.
	cluster_config_refresh_interval_ms: Option<u64>,
	/// Deadline in milliseconds for a full cluster-config bootstrap or CLI operation, including
	/// retries. Must be greater than 0 and at least `cluster_config_io_timeout_ms`. Defaults to
	/// 30000.
	cluster_config_operation_timeout_ms: Option<u64>,
}

impl Runtime {
	pub fn validate(&self) -> Result<()> {
		self.dns.validate()?;
		ensure_positive_opt(
			"runtime",
			&[
				("worker_poll_interval_ms", self.worker_poll_interval_ms),
				("service_restart_delay_ms", self.service_restart_delay_ms),
				(
					"cluster_config_io_timeout_ms",
					self.cluster_config_io_timeout_ms,
				),
				("cluster_config_retry_ms", self.cluster_config_retry_ms),
				(
					"cluster_config_refresh_interval_ms",
					self.cluster_config_refresh_interval_ms,
				),
				(
					"cluster_config_operation_timeout_ms",
					self.cluster_config_operation_timeout_ms,
				),
			],
		)?;
		ensure_positive_opt(
			"runtime",
			&[
				(
					"worker_max_deduped_workflows_per_pull",
					self.worker_max_deduped_workflows_per_pull,
				),
				(
					"worker_max_workflows_per_pull",
					self.worker_max_workflows_per_pull,
				),
				(
					"worker_max_wake_condition_clears_per_pull",
					self.worker_max_wake_condition_clears_per_pull,
				),
			],
		)?;
		if let Some(max_wake_keys) = &self.worker_max_wake_keys_per_workflow_name_per_pull {
			for (workflow_name, max) in max_wake_keys {
				if *max == 0 {
					bail!(
						"runtime.worker_max_wake_keys_per_workflow_name_per_pull.{workflow_name} must be greater than 0"
					);
				}
			}
		}
		ensure_min_le_max(
			"runtime",
			&[(
				"cluster_config_io_timeout_ms",
				self.cluster_config_io_timeout_ms(),
				"cluster_config_operation_timeout_ms",
				self.cluster_config_operation_timeout_ms(),
			)],
		)?;

		Ok(())
	}

	pub fn worker_shutdown_duration(&self) -> Duration {
		Duration::from_secs(self.worker_shutdown_duration.unwrap_or(30) as u64)
	}

	pub fn worker_poll_interval(&self) -> Duration {
		Duration::from_millis(self.worker_poll_interval_ms.unwrap_or(16_000))
	}

	pub fn worker_max_wake_keys_per_workflow_name_per_pull(&self, workflow_name: &str) -> usize {
		if let Some(map) = &self.worker_max_wake_keys_per_workflow_name_per_pull {
			if let Some(max) = map.get(workflow_name).or_else(|| map.get("default")) {
				return *max;
			}
		}

		// Compaction workflows wake far more often than they can be leased, so a smaller read keeps
		// their wake subspace from crowding out the rest of the pull.
		match workflow_name {
			"depot_db_manager3"
			| "depot_db_hot_compactor3"
			| "depot_db_cold_compactor3"
			| "depot_db_reclaimer3" => 5_000,
			_ => 20_000,
		}
	}

	pub fn worker_max_deduped_workflows_per_pull(&self) -> usize {
		self.worker_max_deduped_workflows_per_pull.unwrap_or(10_000)
	}

	pub fn worker_max_workflows_per_pull(&self) -> usize {
		self.worker_max_workflows_per_pull.unwrap_or(1_000)
	}

	pub fn worker_max_wake_condition_clears_per_pull(&self) -> usize {
		// Signal wake clears use the largest wake condition key:
		// roughly 100 bytes for `(RIVET, GASOLINE, KV, WAKE, WORKFLOW, workflow_name, ts,
		// workflow_id, SIGNAL, signal_id)`. A 10 MiB transaction fits about
		// 10 * 1024 * 1024 / 100 = 104857 clears.
		// Default pulled wake conditions roughly maxes out at 40k (5k x 4 compaction workflows + 20k actor
		// wfs, the rest are negligible)
		self.worker_max_wake_condition_clears_per_pull
			.unwrap_or(40_000)
	}

	pub fn worker_max_concurrent_workflows(&self) -> HashMap<String, usize> {
		let mut map = HashMap::from([
			("depot_db_manager3".to_string(), 100),
			("depot_db_hot_compactor3".to_string(), 100),
			("depot_db_cold_compactor3".to_string(), 100),
			("depot_db_reclaimer3".to_string(), 100),
		]);

		if let Some(worker_max_concurrent_workflows) = &self.worker_max_concurrent_workflows {
			map.extend(worker_max_concurrent_workflows.clone());
		}

		map
	}

	pub fn guard_shutdown_duration(&self) -> Duration {
		Duration::from_secs(self.guard_shutdown_duration.unwrap_or(9 * 60) as u64)
	}

	/// Returns the force shutdown duration, defaulting to nine minutes and 50 seconds.
	pub fn force_shutdown_duration(&self) -> Duration {
		Duration::from_secs(self.force_shutdown_duration.unwrap_or(9 * 60 + 50) as u64)
	}

	/// Returns the timer recheck period in milliseconds, where 0 never rechecks. One second keeps
	/// a timer's lateness after a resume short while thousands of idle connections stay cheap; at
	/// 100 ms, rechecks alone kept whole cores busy.
	pub fn clock_suspend_recheck_ms(&self) -> u64 {
		self.clock_suspend_recheck_ms.unwrap_or(1_000)
	}

	pub fn service_restart_delay(&self) -> Duration {
		Duration::from_millis(self.service_restart_delay_ms.unwrap_or(1_000))
	}

	pub fn cluster_config_io_timeout_ms(&self) -> u64 {
		self.cluster_config_io_timeout_ms.unwrap_or(5_000)
	}

	pub fn cluster_config_retry_ms(&self) -> u64 {
		self.cluster_config_retry_ms.unwrap_or(1_000)
	}

	pub fn cluster_config_refresh_interval_ms(&self) -> u64 {
		self.cluster_config_refresh_interval_ms.unwrap_or(60_000)
	}

	pub fn cluster_config_operation_timeout_ms(&self) -> u64 {
		self.cluster_config_operation_timeout_ms.unwrap_or(30_000)
	}
}

/// Process-wide DNS caching and concurrency bounds for outbound HTTP and WebSocket clients.
#[derive(Debug, Clone, Serialize, Deserialize, Default, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DnsConfig {
	/// TTL in milliseconds for cached external DNS lookups. Short enough to follow Kubernetes
	/// headless endpoint churn while collapsing reconnect storms. Must be greater than 0.
	/// Defaults to 5000 ms.
	pub cache_ttl_ms: Option<u64>,
	/// TTL in milliseconds for negatively cached failed DNS lookups (such as NXDOMAIN or empty
	/// answers), preventing repeated invalid-hostname bursts from saturating the blocking pool.
	/// Set to 0 to disable negative caching. Defaults to 1000 ms.
	pub negative_cache_ttl_ms: Option<u64>,
	/// Maximum distinct hostnames retained in each outbound client's DNS cache. Must be greater
	/// than 0. Defaults to 1024.
	pub cache_capacity: Option<u64>,
	/// Maximum concurrent uncached DNS resolutions per outbound client, bounding Tokio
	/// blocking-pool usage under distinct-hostname bursts. Must be greater than 0. Defaults to 64.
	pub max_concurrent_lookups: Option<usize>,
}

impl DnsConfig {
	pub fn cache_ttl_ms(&self) -> u64 {
		self.cache_ttl_ms.unwrap_or(5_000)
	}

	pub fn cache_ttl(&self) -> Duration {
		Duration::from_millis(self.cache_ttl_ms())
	}

	pub fn negative_cache_ttl_ms(&self) -> u64 {
		self.negative_cache_ttl_ms.unwrap_or(1_000)
	}

	pub fn negative_cache_ttl(&self) -> Duration {
		Duration::from_millis(self.negative_cache_ttl_ms())
	}

	pub fn cache_capacity(&self) -> u64 {
		self.cache_capacity.unwrap_or(1_024)
	}

	pub fn max_concurrent_lookups(&self) -> usize {
		self.max_concurrent_lookups.unwrap_or(64)
	}

	pub fn validate(&self) -> Result<()> {
		ensure_positive_opt(
			"runtime.dns",
			&[
				("cache_ttl_ms", self.cache_ttl_ms),
				("cache_capacity", self.cache_capacity),
			],
		)?;
		ensure_positive_opt(
			"runtime.dns",
			&[("max_concurrent_lookups", self.max_concurrent_lookups)],
		)?;
		Ok(())
	}
}
