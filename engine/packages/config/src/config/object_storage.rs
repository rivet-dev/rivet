use std::time::Duration;

use anyhow::{Result, ensure};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::secret::Secret;

#[derive(Debug, Serialize, Deserialize, Clone, Default, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ObjectStorageConfig {
	#[serde(default)]
	pub primary: ObjectStoreBackend,
	/// Milliseconds the first attempt of a small GET or HEAD may wait for response headers
	/// before the client cuts it off and retries it with its normal timeouts. A request on a
	/// stalled connection otherwise waits the full 30 s client timeout. Default 250, set
	/// from the load cluster's Azure account, where about 0.02% of small requests took
	/// longer; 0 disables it. Response bodies are never cut off.
	#[serde(default)]
	pub read_first_attempt_ms: Option<u64>,
	/// Milliseconds the first attempt of a small conditional PUT (a lease, heartbeat or
	/// manifest) may wait for response headers, before the upload time its body needs at
	/// `write_first_attempt_bytes_per_second`. Unset by default, which disables it. Healthy
	/// conditional PUT latency is calibrated only on Azure; a healthy GCS PUT can take over
	/// 250 ms. GCS also allows about one write per second to one object, so a retry shortly
	/// after a cut-off on the same lease or heartbeat object risks a 429, an unknown outcome
	/// and an extra readback. Set it only from measured conditional PUT latency of the
	/// backend.
	#[serde(default)]
	pub write_first_attempt_ms: Option<u64>,
	/// The upload rate a conditional PUT's first attempt may fall to before it is cut off,
	/// which extends `write_first_attempt_ms` by the body's size. Default 8 MiB/s.
	#[serde(default)]
	pub write_first_attempt_bytes_per_second: Option<u64>,
	/// Milliseconds the object-store client allows one request attempt, from connecting until
	/// the response body ends. Must be greater than 0 when set. Unset keeps the client library's
	/// default of 30000 ms (30 s) and any value its environment variables set.
	#[serde(default)]
	pub request_timeout_ms: Option<u64>,
	/// Milliseconds the object-store client allows one connection attempt. Must be greater than 0
	/// when set. Unset keeps the client library's default of 5000 ms (5 s) and any value its
	/// environment variables set.
	#[serde(default)]
	pub connect_timeout_ms: Option<u64>,
	/// Times the object-store client retries a failed request. Must be at least 1 when set,
	/// because a small request cut off by its short first attempt relies on a retry. Unset keeps
	/// the client library's default of 10.
	#[serde(default)]
	pub max_retries: Option<usize>,
	/// Milliseconds after a request's first attempt past which the object-store client starts
	/// no further retry. Must be greater than 0 when set. Unset keeps the client library's
	/// default of 180000 ms (3 minutes).
	#[serde(default)]
	pub retry_timeout_ms: Option<u64>,
}

impl ObjectStorageConfig {
	/// The read first-attempt deadline, or `None` when disabled.
	pub fn read_first_attempt_ms(&self) -> Option<u64> {
		match self.read_first_attempt_ms.unwrap_or(250) {
			0 => None,
			ms => Some(ms),
		}
	}

	/// The conditional PUT first-attempt deadline, or `None` when disabled.
	pub fn write_first_attempt_ms(&self) -> Option<u64> {
		self.write_first_attempt_ms.filter(|ms| *ms > 0)
	}

	pub fn write_first_attempt_bytes_per_second(&self) -> u64 {
		self.write_first_attempt_bytes_per_second
			.filter(|rate| *rate > 0)
			.unwrap_or(8 * 1024 * 1024)
	}

	/// The configured per-attempt request timeout, or `None` to keep the client's own.
	pub fn request_timeout(&self) -> Option<Duration> {
		self.request_timeout_ms.map(Duration::from_millis)
	}

	/// The configured connect timeout, or `None` to keep the client's own.
	pub fn connect_timeout(&self) -> Option<Duration> {
		self.connect_timeout_ms.map(Duration::from_millis)
	}

	/// The configured retry count, or `None` to keep the client's own.
	pub fn max_retries(&self) -> Option<usize> {
		self.max_retries
	}

	/// The configured retry window, or `None` to keep the client's own.
	pub fn retry_timeout(&self) -> Option<Duration> {
		self.retry_timeout_ms.map(Duration::from_millis)
	}

	pub fn validate(&self) -> Result<()> {
		ensure!(
			self.request_timeout_ms != Some(0),
			"object_storage.request_timeout_ms must be greater than 0"
		);
		ensure!(
			self.connect_timeout_ms != Some(0),
			"object_storage.connect_timeout_ms must be greater than 0"
		);
		ensure!(
			self.max_retries != Some(0),
			"object_storage.max_retries must be greater than 0"
		);
		ensure!(
			self.retry_timeout_ms != Some(0),
			"object_storage.retry_timeout_ms must be greater than 0"
		);
		Ok(())
	}
}

#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ObjectStoreBackend {
	#[default]
	InMemory,
	/// A local directory, for a single engine process that keeps its data across restarts.
	FileSystem(FileSystemObjectStoreConfig),
	S3(S3ObjectStoreConfig),
	Azure(AzureObjectStoreConfig),
	Gcs(GcsObjectStoreConfig),
}

/// A local directory used by one engine process at a time. Conditional writes are atomic
/// only among requests of that process.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FileSystemObjectStoreConfig {
	/// Created when it does not exist.
	pub path: std::path::PathBuf,
}

/// Google Cloud Storage; defaults to the adapter's application default credentials.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GcsObjectStoreConfig {
	pub bucket: String,
	#[serde(default)]
	pub prefix: Option<String>,
	/// Optional JSON service account credential override.
	#[serde(default)]
	pub service_account_key: Option<Secret<String>>,
}

/// Azure Blob storage used by SlateDB, topology, and cluster configuration.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AzureObjectStoreConfig {
	pub account: String,
	pub container: String,
	#[serde(default)]
	pub prefix: Option<String>,
	/// Optional override; otherwise use the adapter's environment/managed identity credentials.
	#[serde(default)]
	pub access_key: Option<Secret<String>>,
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct S3ObjectStoreConfig {
	pub bucket: String,
	#[serde(default)]
	pub prefix: Option<String>,
	#[serde(default)]
	pub region: Option<String>,
	#[serde(default)]
	pub endpoint: Option<String>,
	#[serde(default)]
	pub access_key_id: Option<String>,
	#[serde(default)]
	pub secret_access_key: Option<Secret<String>>,
}
