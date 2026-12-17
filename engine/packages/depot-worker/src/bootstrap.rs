//! Selects the storage worker's identity before topology and UPS are constructed.

use anyhow::{Context, Result, ensure};
use depot_log::log_shard_machine::{
	executor::LogShardExecutor,
	state::LogShardState,
	types::{LOADED_REPLICA_BYTES, LogShardConfig},
};
use depot_types::{
	keys::fs::{LogShardFile, LogShardKey},
	log_shard::read_format,
};
use rivet_env::{Env, fs::File};
use rivet_keys::keys::codec::KeyAddress;
use rivet_topology::{heartbeat::DirectoryLock, worker::WorkerIdentity};
use std::{
	io::ErrorKind,
	path::{Path, PathBuf},
	sync::Arc,
};

const RETIRING: &str = "retiring";
const RETIRED: &str = "retired";

/// Retained by process bootstrap until the shard and its filesystem tasks have joined.
/// Dropping it releases the directory lock, including after an abrupt process exit.
///
/// The lock is also death evidence for the next process of this worker, and topology
/// advertises `lock` in every heartbeat. A later process that takes the lock under the same
/// scope knows the process that advertised it has released it, and claims its heartbeat
/// without waiting out the lease. That is only sound if releasing the lock means the process
/// can no longer touch storage, so the engine keeps this directory until its runtime has
/// dropped every task, and the lock ends only with the process. Never release it earlier
/// while the process keeps running, for example to reopen the directory in the same process.
pub struct StorageDirectory {
	pub identity: WorkerIdentity,
	/// The scope of the lock this directory holds, or `None` when the filesystem cannot name
	/// one, in which case a restart waits out the previous process's lease.
	pub lock: Option<DirectoryLock>,
	/// The shard limits the directory was opened with, including its resolved disk capacity.
	pub limits: LogShardConfig,
	pub retirement_pending: bool,
	root: PathBuf,
	directory: File,
}

impl StorageDirectory {
	/// Locks an existing directory and initializes only an empty shard. An existing FORMAT
	/// restores the shared worker ID; the process incarnation is always newly generated.
	/// This does not start recovery or any background service.
	#[tracing::instrument(skip_all)]
	pub async fn open(env: Arc<dyn Env>, root: &Path, config: &LogShardConfig) -> Result<Self> {
		// Validate before touching disk, then exclude another process for the entire lifetime.
		LogShardState::validate_config(config)?;
		let fs = env.fs();
		fs.read_dir(root)
			.await
			.context("Depot log_directory must already exist")?;
		let directory = fs.open(root).await?;
		directory
			.try_lock()
			.await
			.context("Depot log_directory is already in use or cannot be locked")?;
		let retirement_pending = match fs.open(root.join(RETIRED)).await {
			Ok(_) => anyhow::bail!("this Depot log directory has been permanently retired"),
			Err(error) if error.kind() == ErrorKind::NotFound => {
				marker_exists(&fs, &root.join(RETIRING)).await?
			}
			Err(error) => return Err(error.into()),
		};
		let lock = match directory.lock_scope().await {
			Ok(scope) => Some(DirectoryLock {
				kernel_boot_id: scope.kernel_boot_id,
				device: scope.device,
				inode: scope.inode,
			}),
			Err(error) => {
				tracing::warn!(
					?error,
					"log directory lock has no scope; a restart waits out the previous process's lease"
				);
				None
			}
		};

		// Never replace malformed or foreign-version storage with a fresh identity.
		let mut identity = WorkerIdentity::new(&mut env.rng("depot.identity"));
		let format_path = root.join(LogShardKey::new(LogShardFile::Format).pack());
		let disk_incarnation = match fs.read(&format_path).await {
			Ok(bytes) => {
				let format = read_format(&bytes, &config.read_versions)?;
				identity.worker_id = format.worker_id;
				fs.open(&format_path).await?.sync_all().await?;
				format.disk_incarnation
			}
			Err(error) if error.kind() == ErrorKind::NotFound => {
				let disk_incarnation = env.rng("depot.disk-incarnation").uuid_v4();
				LogShardExecutor::create(
					fs,
					root.to_owned(),
					&identity.worker_id,
					disk_incarnation,
					config.max_batch_bytes as usize,
					config.segment_bytes,
				)
				.await?;
				disk_incarnation
			}
			Err(error) => return Err(error.into()),
		};

		crate::metrics::observe_storage_identity(
			identity.worker_id.as_bytes(),
			disk_incarnation.as_bytes(),
		);
		tracing::info!(worker_id = %identity.worker_id, %disk_incarnation, "selected storage worker identity");
		Ok(Self {
			identity,
			lock,
			limits: config.clone(),
			retirement_pending,
			root: root.to_owned(),
			directory,
		})
	}

	/// A restart of this directory must resume the request if the process exits midway.
	pub async fn begin_retirement(&self, fs: &rivet_env::fs::Fs) -> Result<()> {
		let path = self.root.join(RETIRING);
		let marker = fs
			.open_options()
			.write(true)
			.create(true)
			.open(path)
			.await?;
		marker.sync_all().await?;
		self.directory.sync_all().await?;
		Ok(())
	}

	/// Fence a same-disk restart before allowing this process to exit with its stop permit.
	pub async fn finish_retirement(&self, fs: &rivet_env::fs::Fs) -> Result<()> {
		let retired = self.root.join(RETIRED);
		if !marker_exists(fs, &retired).await? {
			fs.rename(self.root.join(RETIRING), retired).await?;
		}
		self.directory.sync_all().await?;
		Ok(())
	}
}

async fn marker_exists(fs: &rivet_env::fs::Fs, path: &Path) -> Result<bool> {
	match fs.open(path).await {
		Ok(_) => Ok(true),
		Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
		Err(error) => Err(error.into()),
	}
}

/// The shard's replica cap: its byte budget at the shard's per-replica charge, capped by the
/// optional count.
fn loaded_replica_cap(
	config: &rivet_config::config::depot::LogShardConfig,
	default: u32,
) -> Result<u32> {
	let by_bytes = match config.max_loaded_volume_bytes {
		Some(bytes) => {
			let replicas = bytes / LOADED_REPLICA_BYTES;
			u32::try_from(replicas).unwrap_or(u32::MAX)
		}
		None => default,
	};
	let cap = match config.max_loaded_volumes {
		Some(count) => by_bytes.min(count),
		None => by_bytes,
	};
	ensure!(
		cap > 0,
		"storage.log_shard.max_loaded_volume_bytes and max_loaded_volumes must allow at least one replica"
	);
	Ok(cap)
}

/// Resolves configuration at the service boundary; the shard remains the owner of defaults.
pub fn log_shard_config(
	config: &rivet_config::config::depot::LogShardConfig,
) -> Result<LogShardConfig> {
	let defaults = LogShardConfig::default();
	let max_memory_bytes = config.max_memory_bytes.unwrap_or(defaults.max_memory_bytes);
	let max_admission_wait_ms = config
		.max_admission_wait_ms
		.unwrap_or(defaults.max_admission_wait_ms);
	let resolved = LogShardConfig {
		max_memory_requests: config
			.max_memory_requests
			.unwrap_or(defaults.max_memory_requests),
		inbox_capacity: config.inbox_capacity.unwrap_or(defaults.inbox_capacity),
		max_memory_bytes,
		max_batch_bytes: config.max_batch_bytes.unwrap_or(defaults.max_batch_bytes),
		max_write_bytes: config.max_write_bytes.unwrap_or(defaults.max_write_bytes),
		max_disk_bytes: config.max_disk_bytes.unwrap_or(defaults.max_disk_bytes),
		write_to_cold_at_disk_percent: config
			.write_to_cold_at_disk_percent
			.unwrap_or(defaults.write_to_cold_at_disk_percent),
		max_loaded_volumes: loaded_replica_cap(config, defaults.max_loaded_volumes)?,
		write_to_disk_timeout_ms: config
			.write_to_disk_timeout_ms
			.unwrap_or(defaults.write_to_disk_timeout_ms),
		recovery_timeout_ms: config
			.recovery_timeout_ms
			.unwrap_or(defaults.recovery_timeout_ms),
		manifest_refresh_timeout_ms: config
			.manifest_refresh_timeout_ms
			.unwrap_or(defaults.manifest_refresh_timeout_ms),
		checkpoint_timeout_ms: config
			.checkpoint_timeout_ms
			.unwrap_or(defaults.checkpoint_timeout_ms),
		remove_segments_timeout_ms: config
			.remove_segments_timeout_ms
			.unwrap_or(defaults.remove_segments_timeout_ms),
		segment_bytes: config.segment_bytes.unwrap_or(defaults.segment_bytes),
		preallocate_segments: config.preallocate_segments.unwrap_or(true),
		checkpoint_bytes: config.checkpoint_bytes.unwrap_or(defaults.checkpoint_bytes),
		// The storage service gives the maintainer this same limit for its forget and trim
		// batches.
		max_forget_batch_volumes: defaults.max_forget_batch_volumes,
		max_retained_payload_bytes: config
			.max_retained_payload_bytes
			.unwrap_or(max_memory_bytes / 16),
		max_retained_payload_bytes_per_volume: config
			.max_retained_payload_bytes_per_volume
			.unwrap_or(defaults.max_retained_payload_bytes_per_volume),
		release_idle_payloads_after_ms: config
			.release_idle_payloads_after_ms
			.unwrap_or(defaults.release_idle_payloads_after_ms),
		max_disk_reads: config.max_disk_reads.unwrap_or(defaults.max_disk_reads),
		disk_read_concurrency: config
			.disk_read_concurrency
			.unwrap_or(defaults.disk_read_concurrency),
		append_notice_delay_ms: config
			.append_notice_delay_ms
			.unwrap_or(defaults.append_notice_delay_ms),
		max_notice_entry_bytes: match config.max_notice_entry_bytes {
			Some(bytes) => u32::try_from(bytes)
				.context("storage.log_shard.max_notice_entry_bytes must fit in 32 bits")?,
			None => defaults.max_notice_entry_bytes,
		},
		max_notice_request_entry_bytes: config
			.max_notice_request_entry_bytes
			.unwrap_or(defaults.max_notice_request_entry_bytes),
		notice_timeout_ms: config
			.notice_timeout_ms
			.unwrap_or(defaults.notice_timeout_ms),
		notice_retry_base_ms: config
			.notice_retry_base_ms
			.unwrap_or(defaults.notice_retry_base_ms),
		notice_retry_max_ms: config
			.notice_retry_max_ms
			.unwrap_or(defaults.notice_retry_max_ms),
		slow_write_ms: config.slow_write_ms.unwrap_or(defaults.slow_write_ms),
		// What this binary advertises in its topology registration.
		read_versions: defaults.read_versions,
		max_admission_wait_ms,
		max_append_admission_wait_ms: config.max_append_admission_wait_ms.unwrap_or(
			defaults
				.max_append_admission_wait_ms
				.max(max_admission_wait_ms),
		),
		overload_retry_after_ms: config
			.overload_retry_after_ms
			.unwrap_or(defaults.overload_retry_after_ms),
		// Only the system sim models runner time; deployments spend real time.
		simulated_request_cost_us: 0,
		// The storage service reads only resource gauges from its shard snapshot.
		publish_replica_views: false,
	};
	LogShardState::validate_config(&resolved)?;
	Ok(resolved)
}
