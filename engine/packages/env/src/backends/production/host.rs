//! Production adapter for `rivet_env::host`, reading Linux `/proc` and `/sys`.

#![allow(
	clippy::disallowed_methods,
	clippy::disallowed_types,
	reason = "production host adapter owns reads of kernel pseudo-files"
)]

use crate::{
	fs::FsFuture,
	host::{BlockDevice, CpuInfo, DiskIo, HostBackend, MemoryInfo, NetworkSockets},
};
use std::{
	io,
	path::{Component, Path, PathBuf},
};

/// `/proc/diskstats` counts sectors of 512 bytes regardless of the device's sector size.
const DISKSTATS_SECTOR_BYTES: u64 = 512;

/// cgroup v1 reports "no limit" as a page-rounded `i64::MAX`. Anything this large is not a
/// real limit.
const CGROUP_V1_UNLIMITED: u64 = 1 << 60;

pub struct ProductionHost;

impl HostBackend for ProductionHost {
	fn cpu(&self) -> FsFuture<'_, CpuInfo> {
		Box::pin(blocking(|| {
			// SAFETY: sysconf has no preconditions.
			let online = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) };
			let logical_cpus = u32::try_from(online)
				.ok()
				.filter(|count| *count > 0)
				.ok_or_else(|| io::Error::other("sysconf reported no online CPUs"))?;
			let model = match std::fs::read_to_string("/proc/cpuinfo") {
				Ok(text) => parse_cpu_model(&text),
				Err(error) => {
					tracing::debug!(%error, "cannot read /proc/cpuinfo; reporting no cpu model");
					None
				}
			};
			Ok(CpuInfo {
				logical_cpus,
				model,
				limit_millicpus: cgroup_cpu_limit(),
			})
		}))
	}

	fn memory(&self) -> FsFuture<'_, MemoryInfo> {
		Box::pin(blocking(|| {
			let meminfo = std::fs::read_to_string("/proc/meminfo")?;
			let total_bytes = parse_meminfo_total(&meminfo)
				.ok_or_else(|| io::Error::other("/proc/meminfo has no MemTotal"))?;
			Ok(MemoryInfo {
				total_bytes,
				limit_bytes: cgroup_memory_limit(),
			})
		}))
	}

	fn block_device<'a>(&'a self, path: &'a Path) -> FsFuture<'a, Option<BlockDevice>> {
		let path = path.to_path_buf();
		Box::pin(blocking(move || block_device(&path)))
	}

	fn disk_io<'a>(&'a self, device: &'a str) -> FsFuture<'a, DiskIo> {
		let device = device.to_owned();
		Box::pin(blocking(move || {
			let text = std::fs::read_to_string("/proc/diskstats")?;
			parse_diskstats(&text, &device).ok_or_else(|| {
				io::Error::new(
					io::ErrorKind::NotFound,
					format!("{device} is not in /proc/diskstats"),
				)
			})
		}))
	}

	fn network_sockets(&self) -> FsFuture<'_, NetworkSockets> {
		#[cfg(target_os = "linux")]
		{
			Box::pin(blocking(|| {
				let port_range = std::fs::read_to_string("/proc/sys/net/ipv4/ip_local_port_range")?;
				let (low, high) = parse_local_port_range_bounds(&port_range).ok_or_else(|| {
					io::Error::other("invalid /proc/sys/net/ipv4/ip_local_port_range")
				})?;
				let mut counts = NetworkSockets {
					ephemeral_port_range_size: u64::from(high) - u64::from(low) + 1,
					..Default::default()
				};
				let tcp4 = std::fs::File::open("/proc/net/tcp")?;
				accumulate_proc_net_tcp_reader(io::BufReader::new(tcp4), (low, high), &mut counts)?;
				match std::fs::File::open("/proc/net/tcp6") {
					Ok(tcp6) => {
						accumulate_proc_net_tcp_reader(
							io::BufReader::new(tcp6),
							(low, high),
							&mut counts,
						)?;
					}
					Err(error) if error.kind() == io::ErrorKind::NotFound => {}
					Err(error) => return Err(error),
				}
				Ok(counts)
			}))
		}
		#[cfg(not(target_os = "linux"))]
		{
			Box::pin(async {
				Err(io::Error::new(
					io::ErrorKind::Unsupported,
					"network socket stats are only available on Linux",
				))
			})
		}
	}
}

/// Runs a pseudo-file read on Tokio's blocking pool; sysfs reads can stall on slow drivers.
async fn blocking<T: Send + 'static>(
	work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
	tokio::task::spawn_blocking(work)
		.await
		.map_err(io::Error::other)?
}

fn block_device(path: &Path) -> io::Result<Option<BlockDevice>> {
	use std::os::unix::fs::MetadataExt;

	let dev = std::fs::metadata(path)?.dev();
	let (major, minor) = split_dev(dev);
	// Major 0 is the anonymous device of tmpfs, overlay and other virtual filesystems.
	if major == 0 {
		return Ok(None);
	}

	let sys = PathBuf::from(format!("/sys/dev/block/{major}:{minor}"));
	let uevent = match std::fs::read_to_string(sys.join("uevent")) {
		Ok(text) => text,
		Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
		Err(error) => return Err(error),
	};
	let Some(name) = parse_uevent_devname(&uevent) else {
		return Ok(None);
	};

	// A partition has no queue of its own; its parent disk's queue describes the media.
	let rotational = ["queue/rotational", "../queue/rotational"]
		.iter()
		.find_map(|relative| std::fs::read_to_string(sys.join(relative)).ok())
		.and_then(|text| match text.trim() {
			"0" => Some(false),
			"1" => Some(true),
			_ => None,
		});

	Ok(Some(BlockDevice { name, rotational }))
}

/// Splits a Linux `dev_t` into its major and minor numbers using the kernel's encoding.
pub(crate) fn split_dev(dev: u64) -> (u64, u64) {
	let major = ((dev >> 32) & 0xffff_f000) | ((dev >> 8) & 0x0fff);
	let minor = ((dev >> 12) & 0xffff_ff00) | (dev & 0x00ff);
	(major, minor)
}

/// Reads the effective memory limit in the process's cgroup hierarchy.
fn cgroup_memory_limit() -> Option<u64> {
	let membership = std::fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
	cgroup_memory_limit_under(Path::new("/sys/fs/cgroup"), &membership)
}

fn cgroup_memory_limit_under(root: &Path, membership: &str) -> Option<u64> {
	let v2 = visible_cgroup_path(membership, "");
	cgroup_ancestor_limit(root, v2, "memory.max").or_else(|| {
		let root = root.join("memory");
		let v1 = visible_cgroup_path(membership, "memory");
		// v1 reports inherited limits in memory.stat, even above the mounted subtree.
		let hierarchy_limit = std::fs::read_to_string(root.join(v1).join("memory.stat"))
			.ok()
			.and_then(|text| {
				text.lines()
					.find_map(|line| line.strip_prefix("hierarchical_memory_limit "))
					.and_then(parse_cgroup_limit)
			});
		hierarchy_limit.or_else(|| cgroup_ancestor_limit(&root, v1, "memory.limit_in_bytes"))
	})
}

/// Reads the tightest CPU quota in the process's cgroup hierarchy.
fn cgroup_cpu_limit() -> Option<u64> {
	let membership = std::fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
	cgroup_cpu_limit_under(Path::new("/sys/fs/cgroup"), &membership)
}

fn cgroup_cpu_limit_under(root: &Path, membership: &str) -> Option<u64> {
	let v2 = visible_cgroup_path(membership, "");
	let v2_limit = v2
		.ancestors()
		.filter_map(|path| std::fs::read_to_string(root.join(path).join("cpu.max")).ok())
		.filter_map(|text| parse_cpu_max(&text))
		.min();
	v2_limit.or_else(|| {
		let root = root.join("cpu");
		let v1 = visible_cgroup_path(membership, "cpu");
		v1.ancestors()
			.filter_map(|path| {
				let directory = root.join(path);
				let quota = std::fs::read_to_string(directory.join("cpu.cfs_quota_us")).ok()?;
				let period = std::fs::read_to_string(directory.join("cpu.cfs_period_us")).ok()?;
				parse_cfs_quota(&quota, &period)
			})
			.min()
	})
}

fn visible_cgroup_path<'a>(membership: &'a str, controller: &str) -> &'a Path {
	let relative = parse_cgroup_path(membership, controller).unwrap_or_default();
	let path = Path::new(relative.trim_start_matches('/'));
	// The kernel uses ".." for membership outside the visible cgroup namespace.
	if path.components().any(|part| part == Component::ParentDir) {
		Path::new("")
	} else {
		path
	}
}

fn cgroup_ancestor_limit(root: &Path, leaf: &Path, file: &str) -> Option<u64> {
	leaf.ancestors()
		.filter_map(|path| std::fs::read_to_string(root.join(path).join(file)).ok())
		.filter_map(|text| parse_cgroup_limit(&text))
		.min()
}

/// The first model line of `/proc/cpuinfo`, with runs of whitespace collapsed.
pub(crate) fn parse_cpu_model(cpuinfo: &str) -> Option<String> {
	["model name", "Processor", "cpu model"]
		.iter()
		.find_map(|key| {
			cpuinfo.lines().find_map(|line| {
				let (name, value) = line.split_once(':')?;
				if name.trim() != *key {
					return None;
				}
				let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
				if value.is_empty() { None } else { Some(value) }
			})
		})
}

pub(crate) fn parse_meminfo_total(meminfo: &str) -> Option<u64> {
	meminfo.lines().find_map(|line| {
		let value = line.strip_prefix("MemTotal:")?;
		let kib = value
			.trim()
			.strip_suffix("kB")?
			.trim()
			.parse::<u64>()
			.ok()?;
		kib.checked_mul(1024)
	})
}

/// Reads a controller's membership path. The unified v2 hierarchy has an empty controller list.
fn parse_cgroup_path<'a>(text: &'a str, controller: &str) -> Option<&'a str> {
	text.lines()
		.filter_map(|line| line.split_once(':')?.1.split_once(':'))
		.find(|(controllers, _)| controllers.split(',').any(|name| name == controller))
		.map(|(_, path)| path.trim_end_matches('/'))
}

/// Parses `memory.max` or `memory.limit_in_bytes`. Both spellings of "no limit" map to `None`.
pub(crate) fn parse_cgroup_limit(text: &str) -> Option<u64> {
	let value = text.trim();
	if value == "max" {
		return None;
	}
	value
		.parse::<u64>()
		.ok()
		.filter(|limit| *limit < CGROUP_V1_UNLIMITED)
}

/// Parses cgroup v2 `cpu.max`, `<quota> <period>` in microseconds, into thousandths of a CPU.
/// A quota of `max` is no limit.
pub(crate) fn parse_cpu_max(text: &str) -> Option<u64> {
	let mut fields = text.split_whitespace();
	let quota = fields.next()?;
	let period = fields.next().unwrap_or("100000");
	if quota == "max" {
		return None;
	}
	quota_millicpus(quota.parse().ok()?, period.parse().ok()?)
}

/// Parses cgroup v1 `cpu.cfs_quota_us` and `cpu.cfs_period_us` into thousandths of a CPU. A
/// negative quota is no limit.
pub(crate) fn parse_cfs_quota(quota: &str, period: &str) -> Option<u64> {
	let quota = u64::try_from(quota.trim().parse::<i64>().ok()?).ok()?;
	quota_millicpus(quota, period.trim().parse().ok()?)
}

fn quota_millicpus(quota_us: u64, period_us: u64) -> Option<u64> {
	if period_us == 0 {
		return None;
	}
	quota_us.checked_mul(1000).map(|scaled| scaled / period_us)
}

pub(crate) fn parse_uevent_devname(uevent: &str) -> Option<String> {
	uevent
		.lines()
		.find_map(|line| line.strip_prefix("DEVNAME="))
		.map(str::to_owned)
		.filter(|name| !name.is_empty())
}

/// Finds `device` in `/proc/diskstats`. Columns after the name are reads, merged reads,
/// sectors read, read ms, writes, merged writes, sectors written, write ms, in-flight
/// requests and busy ms.
pub(crate) fn parse_diskstats(text: &str, device: &str) -> Option<DiskIo> {
	text.lines().find_map(|line| {
		let fields: Vec<&str> = line.split_whitespace().collect();
		if fields.get(2) != Some(&device) {
			return None;
		}
		let field = |index: usize| fields.get(index)?.parse::<u64>().ok();
		Some(DiskIo {
			read_bytes: field(5)?.saturating_mul(DISKSTATS_SECTOR_BYTES),
			writes_completed: field(7)?,
			written_bytes: field(9)?.saturating_mul(DISKSTATS_SECTOR_BYTES),
			busy_ms: field(12)?,
		})
	})
}

/// Parses `/proc/sys/net/ipv4/ip_local_port_range` (`"<low> <high>"`) into inclusive
/// `(low, high)` bounds.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn parse_local_port_range_bounds(text: &str) -> Option<(u16, u16)> {
	let mut parts = text.split_whitespace();
	let low: u16 = parts.next()?.parse().ok()?;
	let high: u16 = parts.next()?.parse().ok()?;
	if high < low {
		return None;
	}
	Some((low, high))
}

/// Parses the local port from column 1 (`<hex_ip>:<hex_port>`) of `/proc/net/tcp{,6}`.
fn parse_proc_net_local_port(local_address: &str) -> Option<u16> {
	let (_, port_hex) = local_address.split_once(':')?;
	u16::from_str_radix(port_hex, 16).ok()
}

/// Streams `/proc/net/tcp` or `/proc/net/tcp6` line by line without buffering the whole table.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn accumulate_proc_net_tcp_reader<R: io::BufRead>(
	mut reader: R,
	ephemeral_range: (u16, u16),
	counts: &mut NetworkSockets,
) -> io::Result<()> {
	let mut line = String::new();
	// Skip header line.
	if reader.read_line(&mut line)? == 0 {
		return Ok(());
	}
	loop {
		line.clear();
		if reader.read_line(&mut line)? == 0 {
			break;
		}
		accumulate_proc_net_tcp_line(&line, ephemeral_range, counts);
	}
	Ok(())
}

/// Accumulates TCP socket counts by state from `/proc/net/tcp` or `/proc/net/tcp6`.
/// Column 1 (`local_address`) is matched against `ephemeral_range` to separate sockets consuming
/// local ephemeral ports from inbound server connections on fixed listening ports.
/// Column 3 (`st`) holds the hex Linux `TCP_*` enum value: `01` ESTABLISHED, `02` SYN_SENT,
/// `06` TIME_WAIT, `08` CLOSE_WAIT.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn accumulate_proc_net_tcp(
	text: &str,
	ephemeral_range: (u16, u16),
	counts: &mut NetworkSockets,
) {
	for line in text.lines().skip(1) {
		accumulate_proc_net_tcp_line(line, ephemeral_range, counts);
	}
}

fn accumulate_proc_net_tcp_line(
	line: &str,
	ephemeral_range: (u16, u16),
	counts: &mut NetworkSockets,
) {
	let mut parts = line.split_whitespace();
	let _slot = parts.next();
	let Some(local_address) = parts.next() else {
		return;
	};
	let _rem_address = parts.next();
	let Some(state) = parts.next() else {
		return;
	};
	let is_ephemeral = parse_proc_net_local_port(local_address)
		.is_some_and(|port| (ephemeral_range.0..=ephemeral_range.1).contains(&port));
	match state {
		"01" => {
			counts.tcp_established += 1;
			if is_ephemeral {
				counts.ephemeral_tcp_established += 1;
			}
		}
		"02" => {
			counts.tcp_syn_sent += 1;
			if is_ephemeral {
				counts.ephemeral_tcp_syn_sent += 1;
			}
		}
		"06" => {
			counts.tcp_time_wait += 1;
			if is_ephemeral {
				counts.ephemeral_tcp_time_wait += 1;
			}
		}
		"08" => {
			counts.tcp_close_wait += 1;
			if is_ephemeral {
				counts.ephemeral_tcp_close_wait += 1;
			}
		}
		_ if state.len() == 2 && state.bytes().all(|b| b.is_ascii_hexdigit()) => {
			counts.tcp_other += 1;
			if is_ephemeral {
				counts.ephemeral_tcp_other += 1;
			}
		}
		_ => {}
	}
}
