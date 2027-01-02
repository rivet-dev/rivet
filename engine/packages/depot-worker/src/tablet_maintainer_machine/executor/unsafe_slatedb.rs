//! `storage.cold_store.unsafe_slatedb`: SlateDB settings Depot has no setting of its own for,
//! merged over the settings Depot builds for a tablet's database.
//!
//! Where a cold-store setting lives:
//!
//! - A setting Depot overrides from SlateDB's default, or that Depot's code depends on, is an
//!   explicit `storage.cold_store` field with Depot's name, default and validation. An override
//!   may not name it, so it has one source.
//! - Every other SlateDB setting keeps SlateDB's default and is reachable only here, in
//!   SlateDB's own names and formats. Depot has no opinion on those; they exist so that an
//!   operator can change one in an incident without a new build. Promote one to an explicit
//!   field the first time Depot's code or our guidance relies on it.
//!
//! After a SlateDB upgrade, review [`DENIED`] and the settings snapshot in
//! `tests/unit/unsafe_slatedb.rs`: a setting SlateDB added is overridable until it is listed.

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde_json::{Map, Value};
use slatedb::config::{Settings, SizeTieredCompactionSchedulerOptions};
use std::collections::HashMap;

/// The file config key, for error messages.
pub(crate) const KEY: &str = "storage.cold_store.unsafe_slatedb";

const SCHEDULER_OPTIONS: &str = "compactor_options.scheduler_options";

/// Settings an override may not name, each with the reason. The setting itself, everything
/// under it and a replacement of anything above it are all refused.
pub(crate) const DENIED: &[(&str, &str)] = &[
	(
		"flush_interval",
		"Depot flushes a partition database itself",
	),
	("wal_enabled", "the volume log is the write-ahead log"),
	(
		"l0_sst_size_bytes",
		"Depot fits it to each partition's share of storage.cold_store.unflushed_budget_bytes; set storage.cold_store.l0_sst_bytes",
	),
	(
		"max_unflushed_bytes",
		"Depot fits it to each partition's share of storage.cold_store.unflushed_budget_bytes; set storage.cold_store.max_partition_unflushed_bytes",
	),
	("l0_max_ssts", "set storage.cold_store.l0_max_ssts"),
	("l0_max_ssts_per_key", "set storage.cold_store.l0_max_ssts"),
	(
		"min_filter_keys",
		"reads rely on every SST of a partition having filters",
	),
	(
		"manifest_poll_interval",
		"set storage.cold_store.manifest_poll_interval_ms",
	),
	("compression_codec", "set storage.cold_store_compression"),
	(
		"object_store_cache_options",
		"set the storage.cold_store.disk_cache settings",
	),
	(
		"garbage_collector_options",
		"it decides when files are deleted, and a checkpoint or clone may still read them",
	),
	("default_ttl_millis", "it expires stored rows"),
	(
		"max_wal_flushes_before_l0_flush",
		"only SlateDB's write-ahead log reads it, and Depot turns that log off",
	),
	(
		"compactor_options.poll_interval",
		"set storage.cold_store.compactor_poll_interval_ms",
	),
	(
		"compactor_options.commit_compacted_interval",
		"set storage.cold_store.compactor_commit_interval_ms",
	),
	(
		"compactor_options.max_concurrent_compactions",
		"set storage.cold_store.max_concurrent_compactions",
	),
	(
		"compactor_options.checkpoint_lifetime",
		"it protects the files a running compaction reads from garbage collection",
	),
	(
		"compactor_options.enable_trivial_move",
		"a trivial move skips the compaction filter that reclaims space",
	),
	(
		"compactor_options.scheduler_options.min_compaction_sources",
		"set storage.cold_store.min_compaction_sources",
	),
	(
		"compactor_options.scheduler_options.max_compaction_sources",
		"set storage.cold_store.l0_max_ssts",
	),
	(
		"compactor_options.scheduler_options.include_size_threshold",
		"set storage.cold_store.include_size_threshold",
	),
	(
		"compactor_options.scheduler_options.sorted_run_consolidation_threshold",
		"set storage.cold_store.sorted_run_consolidation_threshold",
	),
	(
		"compactor_options.worker.compactions_poll_interval",
		"set storage.cold_store.compactor_poll_interval_ms",
	),
	(
		"compactor_options.worker.max_concurrent_compactions",
		"set storage.cold_store.max_concurrent_compactions",
	),
	(
		"compactor_options.worker.max_sst_size",
		"set storage.cold_store.compacted_sst_bytes",
	),
	(
		"compactor_options.worker.max_fetch_tasks",
		"a compaction fetches its input before it holds its permits, so Depot keeps that small",
	),
	(
		"compactor_options.worker.bytes_to_fetch",
		"a compaction fetches its input before it holds its permits, so Depot keeps that small",
	),
	(
		"compactor_options.worker.max_subcompactions",
		"the compaction filter needs each compaction in one piece",
	),
	(
		"compactor_options.worker.min_filter_keys",
		"reads rely on every SST of a partition having filters",
	),
	(
		"compactor_options.worker.compression_codec",
		"set storage.cold_store_compression",
	),
];

/// The dotted path of every value `overrides` sets. An empty object is a path too, so that it
/// meets the same checks as a value.
pub(crate) fn paths(overrides: &Map<String, Value>) -> Vec<String> {
	fn walk(prefix: &str, object: &Map<String, Value>, out: &mut Vec<String>) {
		for (key, value) in object {
			let path = if prefix.is_empty() {
				key.clone()
			} else {
				format!("{prefix}.{key}")
			};
			match value {
				Value::Object(inner) if !inner.is_empty() => walk(&path, inner, out),
				_ => out.push(path),
			}
		}
	}
	let mut out = Vec::new();
	walk("", overrides, &mut out);
	out.sort();
	out
}

fn within(path: &str, ancestor: &str) -> bool {
	path.strip_prefix(ancestor)
		.is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
}

fn lookup<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
	path.split('.')
		.try_fold(value, |value, key| value.as_object()?.get(key))
}

fn merge(base: &mut Value, overrides: &Map<String, Value>) {
	if !base.is_object() {
		*base = Value::Object(Map::new());
	}
	let base = base.as_object_mut().expect("just made an object");
	for (key, value) in overrides {
		match value {
			Value::Object(inner) => merge(base.entry(key.clone()).or_insert(Value::Null), inner),
			_ => {
				base.insert(key.clone(), value.clone());
			}
		}
	}
}

/// SlateDB takes scheduler options as strings, ignores a name it does not know and falls back
/// to its default for a value it cannot parse, so both are checked here.
fn check_scheduler_options(overrides: &Map<String, Value>) -> Result<()> {
	let Some(options) = lookup_map(overrides, SCHEDULER_OPTIONS) else {
		return Ok(());
	};
	let known: HashMap<String, String> = SizeTieredCompactionSchedulerOptions::default().into();
	for (name, value) in options {
		let path = format!("{KEY}.{SCHEDULER_OPTIONS}.{name}");
		if !known.contains_key(name) {
			bail!("{path} is not a SlateDB scheduler option");
		}
		let Value::String(value) = value else {
			bail!("{path} must be a string, which is how SlateDB takes scheduler options");
		};
		// SlateDB's own parser decides: what it could not read is still at its default.
		let alone = HashMap::from([(name.clone(), value.clone())]);
		let read: HashMap<String, String> =
			SizeTieredCompactionSchedulerOptions::from(&alone).into();
		let number = |text: &String| text.parse::<f64>().ok().filter(|number| number.is_finite());
		ensure!(
			number(value).is_some() && number(value) == read.get(name).and_then(number),
			"{path} is {value:?}, which SlateDB cannot read as this option's value"
		);
	}
	Ok(())
}

fn lookup_map<'a>(overrides: &'a Map<String, Value>, path: &str) -> Option<&'a Map<String, Value>> {
	path.split('.')
		.try_fold(overrides, |object, key| object.get(key)?.as_object())
}

/// `settings` with `overrides` merged over it. A frozen database runs no compactor, so the
/// compactor's overrides are left out for it.
///
/// Fails for a setting SlateDB does not have, a value of the wrong type and a setting in
/// [`DENIED`], so that nothing an operator wrote is dropped without a word.
pub(crate) fn apply(
	settings: Settings,
	overrides: &Map<String, Value>,
	frozen: bool,
) -> Result<Settings> {
	fn dotted_key(object: &Map<String, Value>) -> Option<&str> {
		object.iter().find_map(|(key, value)| {
			if key.contains('.') {
				return Some(key.as_str());
			}
			value.as_object().and_then(dotted_key)
		})
	}
	// A path is spelled as nested objects. A key holding a dot would name a nested setting in
	// the checks below and set nothing.
	if let Some(key) = dotted_key(overrides) {
		bail!("{KEY} has the key {key:?}: write a nested setting as nested objects");
	}
	for path in paths(overrides) {
		if let Some((denied, reason)) = DENIED
			.iter()
			.find(|(denied, _)| within(&path, denied) || within(denied, &path))
		{
			bail!("{KEY}.{path} cannot be overridden ({denied}): {reason}");
		}
	}
	check_scheduler_options(overrides)?;

	let mut overrides = overrides.clone();
	if frozen {
		overrides.remove("compactor_options");
	}
	let mut merged = serde_json::to_value(&settings).context("encode SlateDB settings")?;
	merge(&mut merged, &overrides);
	let settings: Settings = serde_json::from_value(merged)
		.with_context(|| format!("{KEY} holds a value SlateDB's settings cannot take"))?;

	// SlateDB ignores a setting it does not know, which would hide a typo or a setting that an
	// upgrade removed. What it kept is what it writes back.
	let kept = serde_json::to_value(&settings).context("encode SlateDB settings")?;
	for path in paths(&overrides) {
		ensure!(
			lookup(&kept, &path).is_some(),
			"{KEY}.{path} is not a SlateDB setting"
		);
	}
	// SlateDB runs this check when a database opens, where a failure would stop every tablet
	// after the worker has started.
	settings
		.validate()
		.map_err(|error| anyhow!("{KEY} gives settings SlateDB refuses: {error}"))?;
	// SlateDB cancels a compaction whose worker has not reported within the timeout, so a
	// timeout near the interval would cancel long merges and rewrites over and over.
	if let Some(compactor) = settings.compactor_options.as_ref()
		&& let Some(worker) = compactor.worker.as_ref()
	{
		ensure!(
			!worker.heartbeat_interval.is_zero()
				&& compactor.worker_heartbeat_timeout >= worker.heartbeat_interval * 2,
			"{KEY}: compactor_options.worker_heartbeat_timeout must be at least twice compactor_options.worker.heartbeat_interval, which must not be zero"
		);
	}
	Ok(settings)
}
