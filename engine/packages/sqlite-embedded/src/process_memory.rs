//! The memory limit of the actor process, for budgets that must scale with the machine.
//!
//! This crate runs in the actor process, outside the engine's `rivet_env` host adapter, so it
//! reads the kernel's files itself. Only Linux reports a limit; other systems return `None`
//! and callers keep their fixed default.

#![allow(
	clippy::disallowed_methods,
	reason = "reads kernel pseudo-files once per process; rivet_env is not available in the actor process"
)]

/// The memory the process may use: the tightest cgroup limit above it, or the machine's total
/// memory when no cgroup limits it. `None` when neither can be read.
#[cfg(target_os = "linux")]
pub(crate) fn process_memory_limit_bytes() -> Option<u64> {
	let total = std::fs::read_to_string("/proc/meminfo")
		.ok()
		.and_then(|meminfo| linux::parse_meminfo_total(&meminfo));
	let cgroup = linux::cgroup_memory_limit();
	match (total, cgroup) {
		(Some(total), Some(cgroup)) => Some(total.min(cgroup)),
		(total, cgroup) => total.or(cgroup),
	}
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn process_memory_limit_bytes() -> Option<u64> {
	None
}

#[cfg(target_os = "linux")]
mod linux {
	use std::path::{Component, Path};

	/// cgroup v1 reports "no limit" as a page-rounded `i64::MAX`. Anything this large is not a
	/// real limit.
	const CGROUP_V1_UNLIMITED: u64 = 1 << 60;

	pub(super) fn parse_meminfo_total(meminfo: &str) -> Option<u64> {
		meminfo.lines().find_map(|line| {
			let kib = line
				.strip_prefix("MemTotal:")?
				.trim()
				.strip_suffix("kB")?
				.trim()
				.parse::<u64>()
				.ok()?;
			kib.checked_mul(1024)
		})
	}

	/// The tightest memory limit on the process's cgroup and its ancestors, v2 first, then v1.
	pub(super) fn cgroup_memory_limit() -> Option<u64> {
		let membership = std::fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
		let root = Path::new("/sys/fs/cgroup");
		let v2 = visible_cgroup_path(&membership, "");
		ancestor_limit(root, v2, "memory.max").or_else(|| {
			let root = root.join("memory");
			let v1 = visible_cgroup_path(&membership, "memory");
			// v1 reports inherited limits in memory.stat, even above the mounted subtree.
			let hierarchical = std::fs::read_to_string(root.join(v1).join("memory.stat"))
				.ok()
				.and_then(|stat| {
					stat.lines()
						.find_map(|line| line.strip_prefix("hierarchical_memory_limit "))
						.and_then(parse_cgroup_limit)
				});
			hierarchical.or_else(|| ancestor_limit(&root, v1, "memory.limit_in_bytes"))
		})
	}

	/// The process's path in a controller's hierarchy, relative to its mount. The unified v2
	/// hierarchy has an empty controller list.
	fn visible_cgroup_path<'a>(membership: &'a str, controller: &str) -> &'a Path {
		let relative = membership
			.lines()
			.filter_map(|line| line.split_once(':')?.1.split_once(':'))
			.find(|(controllers, _)| controllers.split(',').any(|name| name == controller))
			.map(|(_, path)| path.trim_end_matches('/'))
			.unwrap_or_default();
		let path = Path::new(relative.trim_start_matches('/'));
		// The kernel uses ".." for membership outside the visible cgroup namespace.
		if path.components().any(|part| part == Component::ParentDir) {
			Path::new("")
		} else {
			path
		}
	}

	fn ancestor_limit(root: &Path, leaf: &Path, file: &str) -> Option<u64> {
		leaf.ancestors()
			.filter_map(|path| std::fs::read_to_string(root.join(path).join(file)).ok())
			.filter_map(|text| parse_cgroup_limit(&text))
			.min()
	}

	/// Parses `memory.max` or `memory.limit_in_bytes`. Both spellings of "no limit" are `None`.
	fn parse_cgroup_limit(text: &str) -> Option<u64> {
		let value = text.trim();
		if value == "max" {
			return None;
		}
		value
			.parse::<u64>()
			.ok()
			.filter(|limit| *limit < CGROUP_V1_UNLIMITED)
	}
}
