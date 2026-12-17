//! Injectable facade for host hardware facts that Linux exposes through `/proc` and `/sys`:
//! CPU, memory, the block device under a path and that device's I/O counters.

use crate::fs::FsFuture;
use std::{io, path::Path, sync::Arc};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CpuInfo {
	/// Logical CPUs online on the host, which may exceed what a cgroup quota lets this
	/// process use.
	pub logical_cpus: u32,
	/// Model name as the kernel reports it, when it reports one.
	pub model: Option<String>,
	/// CPU time per second this process's cgroup quota allows, in thousandths of a CPU.
	/// `None` when no cgroup sets a quota.
	pub limit_millicpus: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryInfo {
	pub total_bytes: u64,
	/// Memory limit of this process's cgroup. `None` when the cgroup has no limit.
	pub limit_bytes: Option<u64>,
}

/// The block device holding a filesystem.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockDevice {
	/// Kernel device name, such as `nvme0n1p1`. It names the device in [`Host::disk_io`].
	pub name: String,
	/// Whether the device reports rotating media. `None` when the kernel does not say.
	pub rotational: Option<bool>,
}

/// Cumulative I/O counters of one block device since the host booted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DiskIo {
	pub read_bytes: u64,
	pub written_bytes: u64,
	pub writes_completed: u64,
	/// Time the device had at least one request in flight.
	pub busy_ms: u64,
}

/// Snapshot of host TCP socket states and ephemeral local port capacity from Linux `/proc`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NetworkSockets {
	/// Total ports in `/proc/sys/net/ipv4/ip_local_port_range` (inclusive `high - low + 1`).
	pub ephemeral_port_range_size: u64,
	/// All TCP sockets (IPv4 + IPv6) currently in `ESTABLISHED`.
	pub tcp_established: u64,
	/// All TCP sockets (IPv4 + IPv6) currently in `TIME_WAIT`.
	pub tcp_time_wait: u64,
	/// All TCP sockets (IPv4 + IPv6) currently in `SYN_SENT`.
	pub tcp_syn_sent: u64,
	/// All TCP sockets (IPv4 + IPv6) currently in `CLOSE_WAIT`.
	pub tcp_close_wait: u64,
	/// All TCP sockets (IPv4 + IPv6) in any other state (`LISTEN`, `FIN_WAIT*`, etc.).
	pub tcp_other: u64,
	/// TCP sockets (IPv4 + IPv6) bound to a local port in `ip_local_port_range` in `ESTABLISHED`.
	pub ephemeral_tcp_established: u64,
	/// TCP sockets (IPv4 + IPv6) bound to a local port in `ip_local_port_range` in `TIME_WAIT`.
	pub ephemeral_tcp_time_wait: u64,
	/// TCP sockets (IPv4 + IPv6) bound to a local port in `ip_local_port_range` in `SYN_SENT`.
	pub ephemeral_tcp_syn_sent: u64,
	/// TCP sockets (IPv4 + IPv6) bound to a local port in `ip_local_port_range` in `CLOSE_WAIT`.
	pub ephemeral_tcp_close_wait: u64,
	/// TCP sockets (IPv4 + IPv6) bound to a local port in `ip_local_port_range` in any other state.
	pub ephemeral_tcp_other: u64,
}

/// Backend implemented by the production host and simulations.
pub trait HostBackend: Send + Sync {
	fn cpu(&self) -> FsFuture<'_, CpuInfo>;
	fn memory(&self) -> FsFuture<'_, MemoryInfo>;

	/// Reads the block device under the filesystem holding the existing `path`. Returns
	/// `None` for filesystems without one, such as tmpfs or overlay.
	fn block_device<'a>(&'a self, path: &'a Path) -> FsFuture<'a, Option<BlockDevice>>;

	/// Reads the counters of a device named by [`BlockDevice::name`].
	fn disk_io<'a>(&'a self, device: &'a str) -> FsFuture<'a, DiskIo>;

	/// Reads the host's configured ephemeral port range size and TCP socket counts by state.
	fn network_sockets(&self) -> FsFuture<'_, NetworkSockets> {
		Box::pin(async {
			Err(io::Error::new(
				io::ErrorKind::Unsupported,
				"network socket stats unavailable",
			))
		})
	}
}

/// Cloneable, injected host. An unavailable backend returns Unsupported rather than
/// reading the real host from an environment without this capability.
#[derive(Clone, Default)]
pub struct Host(Option<Arc<dyn HostBackend>>);

impl Host {
	pub fn new(backend: Arc<dyn HostBackend>) -> Self {
		Self(Some(backend))
	}

	fn backend(&self) -> io::Result<&dyn HostBackend> {
		self.0.as_deref().ok_or_else(|| {
			io::Error::new(io::ErrorKind::Unsupported, "host capability unavailable")
		})
	}

	pub async fn cpu(&self) -> io::Result<CpuInfo> {
		self.backend()?.cpu().await
	}

	pub async fn memory(&self) -> io::Result<MemoryInfo> {
		self.backend()?.memory().await
	}

	pub async fn block_device(&self, path: impl AsRef<Path>) -> io::Result<Option<BlockDevice>> {
		self.backend()?.block_device(path.as_ref()).await
	}

	pub async fn disk_io(&self, device: &str) -> io::Result<DiskIo> {
		self.backend()?.disk_io(device).await
	}

	pub async fn network_sockets(&self) -> io::Result<NetworkSockets> {
		self.backend()?.network_sockets().await
	}
}
