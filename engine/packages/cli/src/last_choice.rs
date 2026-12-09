//! The organization and cluster `rivet byoc` last acted on, per Cloud API, in
//! `~/.rivet/byoc.json`. The pickers start on them. Never fails a command: a missing or
//! unreadable file is no saved choice, and a failed save is ignored.

use std::{
	collections::BTreeMap,
	fs,
	path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// The saved choice for one Cloud API. The cluster belongs to the organization.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub org: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub cluster: Option<String>,
}

/// The file's contents, keyed by Cloud API origin.
pub type Choices = BTreeMap<String, Choice>;

fn key(cloud_api: &str) -> String {
	crate::credentials::session_key(cloud_api)
}

fn path() -> Option<PathBuf> {
	Some(dirs::home_dir()?.join(".rivet").join("byoc.json"))
}

/// The file at `path`; empty when it is missing or corrupt.
pub fn read_from(path: &Path) -> Choices {
	fs::read_to_string(path)
		.ok()
		.and_then(|text| serde_json::from_str(&text).ok())
		.unwrap_or_default()
}

/// Writes `choices` to `path` through a temp file and a rename.
pub fn write_to(path: &Path, choices: &Choices) -> Result<()> {
	if let Some(parent) = path.parent() {
		fs::create_dir_all(parent)?;
	}
	let temp = path.with_extension(format!("json.tmp.{}", std::process::id()));
	fs::write(&temp, serde_json::to_string_pretty(choices)?)
		.with_context(|| format!("write {}", temp.display()))?;
	fs::rename(&temp, path).with_context(|| format!("rename {}", temp.display()))
}

/// `choice` after acting on `org`, and on `cluster` when one is given. A different organization
/// drops the old cluster.
pub fn updated(choice: Choice, org: &str, cluster: Option<&str>) -> Choice {
	let kept = if choice.org.as_deref() == Some(org) {
		choice.cluster
	} else {
		None
	};
	Choice {
		org: Some(org.to_owned()),
		cluster: cluster.map(str::to_owned).or(kept),
	}
}

/// The saved choice for `cloud_api`.
pub fn load(cloud_api: &str) -> Choice {
	path()
		.map(|path| read_from(&path).remove(&key(cloud_api)).unwrap_or_default())
		.unwrap_or_default()
}

/// Saves `org`, and `cluster` when given, as the last choice for `cloud_api`.
pub fn save(cloud_api: &str, org: &str, cluster: Option<&str>) {
	let Some(path) = path() else { return };
	let mut choices = read_from(&path);
	let choice = choices.remove(&key(cloud_api)).unwrap_or_default();
	choices.insert(key(cloud_api), updated(choice, org, cluster));
	let _ = write_to(&path, &choices);
}

/// The row the organization picker starts on: the saved organization's, else the first.
pub fn org_index(choice: &Choice, slugs: &[String]) -> usize {
	choice
		.org
		.as_ref()
		.and_then(|org| slugs.iter().position(|slug| slug == org))
		.unwrap_or(0)
}

/// The row the cluster picker in `org` starts on: the saved cluster's when it belongs to `org`,
/// else the first.
pub fn cluster_index(choice: &Choice, org: &str, names: &[String]) -> usize {
	if choice.org.as_deref() != Some(org) {
		return 0;
	}
	choice
		.cluster
		.as_ref()
		.and_then(|cluster| names.iter().position(|name| name == cluster))
		.unwrap_or(0)
}
