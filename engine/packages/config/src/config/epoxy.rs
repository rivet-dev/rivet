use anyhow::{Result, bail};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Epoxy runs in a single datacenter with fixed membership. These settings bound its peer
/// requests, its key reads and the storage commands each replica serves at once; every one is
/// optional and has a default.
#[derive(Debug, Serialize, Deserialize, Clone, Default, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Epoxy {
	/// Deadline in milliseconds for one HTTP request to a peer Epoxy replica. Must be greater
	/// than 0. Defaults to 10000.
	pub request_timeout_ms: Option<u64>,
	/// Deadline in milliseconds for one full Epoxy key read. Must be greater than 0. Defaults
	/// to 10000.
	pub kv_get_timeout_ms: Option<u64>,
	/// Deadline in milliseconds for one Epoxy peer protocol version probe. Must be greater
	/// than 0. Defaults to 5000.
	pub version_probe_timeout_ms: Option<u64>,
	/// Maximum concurrent Epoxy replica commands, and separately replica reads, that one storage
	/// worker runs at once (further bounded by `storage.kv_commands.max_inflight_commands`). Must
	/// be greater than 0. Defaults to 256.
	pub replica_command_concurrency: Option<usize>,
}

impl Epoxy {
	pub fn validate(&self) -> Result<()> {
		if self.request_timeout_ms == Some(0) {
			bail!("epoxy.request_timeout_ms must be greater than 0");
		}
		if self.kv_get_timeout_ms == Some(0) {
			bail!("epoxy.kv_get_timeout_ms must be greater than 0");
		}
		if self.version_probe_timeout_ms == Some(0) {
			bail!("epoxy.version_probe_timeout_ms must be greater than 0");
		}
		if self.replica_command_concurrency == Some(0) {
			bail!("epoxy.replica_command_concurrency must be greater than 0");
		}
		Ok(())
	}

	pub fn request_timeout(&self) -> Duration {
		Duration::from_millis(self.request_timeout_ms.unwrap_or(10_000))
	}

	pub fn kv_get_timeout(&self) -> Duration {
		Duration::from_millis(self.kv_get_timeout_ms.unwrap_or(10_000))
	}

	pub fn version_probe_timeout(&self) -> Duration {
		Duration::from_millis(self.version_probe_timeout_ms.unwrap_or(5_000))
	}

	pub fn replica_command_concurrency(&self) -> usize {
		self.replica_command_concurrency.unwrap_or(256)
	}
}
