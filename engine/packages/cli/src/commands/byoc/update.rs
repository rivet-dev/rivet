//! `rivet byoc update`: brings a newer BYOC kit into an existing kit folder. The new kit's code,
//! charts and docs replace the old ones, while each Terraform root keeps what makes it this
//! cluster's: its settings, state, identity and values files. `rivet byoc apply` then applies the
//! new Terraform and upgrades the charts.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::Parser;

use super::{cluster, kits, tool, tool_output};
use crate::terminal::is_interactive;

/// Folders the kit owns outright: files the new kit no longer ships are removed from them. Files
/// elsewhere are never removed.
const OWNED_DIRECTORIES: &[&str] = &[
	"charts",
	"docs",
	"grafana",
	"scripts",
	"terraform/modules",
	"terraform/scripts",
	"terraform/gcp-operator-bootstrap",
];

/// Files earlier kits had at the kit root that now live elsewhere in the kit: an update removes
/// them when the new kit no longer has them, like files in [`OWNED_DIRECTORIES`].
const RETIRED_FILES: &[&str] = &["FAQ_AND_DEBUGGING.md"];

#[derive(Parser)]
pub struct UpdateOpts {
	/// The path to the BYOC kit folder to update. Defaults to the kit you are in, then the one
	/// .rivet/project.json remembers.
	#[arg(long, conflicts_with = "cluster")]
	kit: Option<PathBuf>,
	/// The cluster by name, when .rivet/project.json remembers several.
	#[arg(long)]
	cluster: Option<String>,
	/// The new kit: a downloaded kit archive, or its HTTPS link: https://releases.rivet.dev/byoc/latest/setup-kit.tar.gz
	/// for the standard kit, or the enterprise kit link Rivet sent you.
	#[arg(long)]
	archive: String,
	/// Update without asking. Not needed when the kit folder is committed to Git, which never asks.
	#[arg(long)]
	yes: bool,
	/// List every file the update adds, replaces or removes.
	#[arg(long)]
	verbose: bool,
}

/// Whether `relative`, a path inside the kit, belongs to this cluster and must survive an update:
/// a BYOC Terraform root's settings, state, identity, values files and Terraform's own files.
pub fn is_cluster_file(relative: &Path) -> bool {
	let parts: Vec<&str> = relative
		.components()
		.filter_map(|part| part.as_os_str().to_str())
		.collect();
	let [first, root, rest @ ..] = parts.as_slice() else {
		return false;
	};
	if *first != "terraform" || !root.starts_with("byoc-") || rest.is_empty() {
		return false;
	}
	if matches!(rest[0], "generated" | ".terraform") {
		return true;
	}
	if rest.len() != 1 {
		return false;
	}
	let name = rest[0];
	matches!(
		name,
		"terraform.tfvars.json"
			| "terraform.tfstate"
			| "terraform.tfstate.backup"
			| "backend.tf"
			| ".terraform.lock.hcl"
			| "operator-values.yaml"
	) || name == cluster::IDENTITY_FILE
		|| name.ends_with(".auto.tfvars.json")
		|| (name.starts_with("values") && name.ends_with(".yaml"))
}

/// The latest standard kit. Enterprise kits come from Rivet directly, never from this link.
pub const STANDARD_KIT_URL: &str = "https://releases.rivet.dev/byoc/latest/setup-kit.tar.gz";

/// Where a newer kit comes from, for a kit of the edition `enterprise` (`None` when unknown).
pub fn newer_kit(enterprise: Option<bool>) -> String {
	match enterprise {
		Some(false) => STANDARD_KIT_URL.to_owned(),
		Some(true) => "<the newest enterprise kit link Rivet sent you>".to_owned(),
		None => format!(
			"{STANDARD_KIT_URL} (or, for the enterprise kit, the newest link Rivet sent you)"
		),
	}
}

/// Whether the kit at `dir` is the enterprise edition: its BYOC settings name the enterprise
/// operator.
pub fn is_enterprise(dir: &Path) -> bool {
	["terraform/byoc-aws", "terraform/byoc-gcp"]
		.iter()
		.any(|root| {
			std::fs::read_to_string(dir.join(root).join("terraform.tfvars.json"))
				.ok()
				.and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
				.and_then(|inputs| {
					inputs
						.get("operator_edition")
						.and_then(serde_json::Value::as_str)
						.map(|edition| edition == "enterprise")
				})
				.unwrap_or(false)
		})
}

/// The release version in the kit's `release.json`, such as `2026-11-30-125352`.
pub fn kit_version(dir: &Path) -> Result<String> {
	let path = dir.join("release.json");
	let text =
		std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
	let release: serde_json::Value =
		serde_json::from_str(&text).with_context(|| format!("{} is not JSON", path.display()))?;
	release
		.get("version")
		.and_then(serde_json::Value::as_str)
		.map(str::to_owned)
		.with_context(|| format!("{} has no version", path.display()))
}

/// Fails unless the kit at `new` may replace the kit at `current`: both BYOC kits of the same
/// edition, the new one a newer release or the same release's other kit. Release versions are
/// timestamps, so they order as text.
pub fn check_update(current: &Path, new: &Path) -> Result<(String, String)> {
	if !cluster::is_kit(new) {
		bail!("the archive is not a BYOC kit");
	}
	match (is_enterprise(current), is_enterprise(new)) {
		(true, false) => bail!(
			"this is an enterprise kit, and the new kit is the standard edition; use the enterprise kit Rivet sent you with --archive"
		),
		(false, true) => bail!(
			"this is a standard kit, and the new kit is the enterprise edition; switching editions is agreed with Rivet"
		),
		(true, true) | (false, false) => {}
	}
	let from = kit_version(current)?;
	let to = kit_version(new)?;
	// One release ships both editions' kits with the same version but different release files,
	// so a switch to the enterprise kit from the same release is an update too.
	if to == from && same_contents(&current.join("release.json"), &new.join("release.json"))? {
		bail!("the kit is already up to date ({from})");
	}
	if to < from {
		bail!("the new kit ({to}) is older than this one ({from})");
	}
	Ok((from, to))
}

/// Whether a file or folder named `name` is a cache Python writes next to the kit's scripts, which
/// an update neither copies nor removes.
pub fn is_cache(name: &std::ffi::OsStr) -> bool {
	name == "__pycache__"
		|| Path::new(name)
			.extension()
			.is_some_and(|extension| extension == "pyc")
}

/// Every file under `dir`, as paths relative to it, leaving out Python's caches.
fn files(dir: &Path) -> Result<BTreeSet<PathBuf>> {
	let mut found = BTreeSet::new();
	let mut pending = vec![dir.to_owned()];
	while let Some(current) = pending.pop() {
		let entries = match std::fs::read_dir(&current) {
			Ok(entries) => entries,
			Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
			Err(error) => {
				return Err(error).with_context(|| format!("read {}", current.display()));
			}
		};
		for entry in entries {
			let entry = entry?;
			if is_cache(&entry.file_name()) {
				continue;
			}
			let path = entry.path();
			if entry.file_type()?.is_dir() {
				pending.push(path);
			} else {
				found.insert(path.strip_prefix(dir)?.to_owned());
			}
		}
	}
	Ok(found)
}

/// What an update changes, by path relative to the kit.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct UpdatePlan {
	/// Files only the new kit has, copied in.
	pub add: Vec<PathBuf>,
	/// Files both kits have with different contents, replaced with the new kit's.
	pub change: Vec<PathBuf>,
	/// The old kit's files in the kit's own folders that the new one dropped.
	pub remove: Vec<PathBuf>,
	/// The new kit's templates not copied because the cluster's own file is kept.
	pub kept: Vec<PathBuf>,
	/// Terraform files the new kit does not ship, left in place: the old kit may have shipped
	/// them, or the customer added them, and only the customer knows which.
	pub left: Vec<PathBuf>,
}

impl UpdatePlan {
	/// How many files the update adds, replaces and removes.
	pub fn changed_files(&self) -> usize {
		self.add.len() + self.change.len() + self.remove.len()
	}

	/// The lines `update` shows before asking. Every file it adds, replaces and removes is listed
	/// only when `verbose`; the Terraform files it leaves are always listed, because they can
	/// change what apply does.
	pub fn describe(&self, verbose: bool) -> Vec<String> {
		let mut lines = Vec::new();
		let mut section = |title: &str, files: &[PathBuf]| {
			if files.is_empty() {
				return;
			}
			lines.push(title.to_owned());
			for file in files {
				lines.push(format!("  {}", file.display()));
			}
		};
		if verbose {
			section("Adds:", &self.add);
			section("Replaces:", &self.change);
			section("Removes, as the new kit no longer has them:", &self.remove);
		}
		section(
			"Leaves alone, though the new kit does not have them. Terraform still reads them: delete any you did not add yourself.",
			&self.left,
		);
		lines
	}
}

/// Plans replacing the kit at `kit` with the extracted kit at `new`. Cluster files are never
/// overwritten or removed, and files outside the kit's own folders are never removed, so the
/// customer's additions survive.
pub fn plan_update(kit: &Path, new: &Path) -> Result<UpdatePlan> {
	let new_files = files(new)?;
	let old_files = files(kit)?;
	let mut plan = UpdatePlan::default();
	for file in &new_files {
		if !old_files.contains(file) {
			plan.add.push(file.clone());
		} else if is_cluster_file(file) {
			plan.kept.push(file.clone());
		} else if !same_contents(&kit.join(file), &new.join(file))? {
			plan.change.push(file.clone());
		}
	}
	for file in &old_files {
		if new_files.contains(file) || is_cluster_file(file) {
			continue;
		}
		let owned = OWNED_DIRECTORIES
			.iter()
			.any(|directory| file.starts_with(directory))
			|| RETIRED_FILES
				.iter()
				.any(|retired| file == Path::new(retired));
		if owned {
			plan.remove.push(file.clone());
		} else if file.starts_with("terraform")
			&& file.extension().is_some_and(|extension| extension == "tf")
		{
			plan.left.push(file.clone());
		}
	}
	Ok(plan)
}

/// Whether the files at `a` and `b` hold the same bytes.
fn same_contents(a: &Path, b: &Path) -> Result<bool> {
	let read =
		|path: &Path| std::fs::read(path).with_context(|| format!("read {}", path.display()));
	Ok(read(a)? == read(b)?)
}

/// Carries out `plan`, copying from `new` into `kit`.
///
/// Removals run first: on a case-insensitive filesystem (macOS, Windows) a file the new kit only
/// renames by case, such as `docs/storage.md` to `docs/STORAGE.md`, is the same file, so removing
/// the old name after writing the new one would delete it.
pub fn apply_plan(kit: &Path, new: &Path, plan: &UpdatePlan) -> Result<()> {
	for file in &plan.remove {
		let target = kit.join(file);
		std::fs::remove_file(&target).with_context(|| format!("remove {}", target.display()))?;
	}
	for file in plan.add.iter().chain(&plan.change) {
		let target = kit.join(file);
		if let Some(parent) = target.parent() {
			std::fs::create_dir_all(parent)
				.with_context(|| format!("create {}", parent.display()))?;
		}
		std::fs::copy(new.join(file), &target)
			.with_context(|| format!("write {}", target.display()))?;
	}
	Ok(())
}

/// Whether every file in `kit` is committed to Git, so `git checkout` can undo an update. False
/// outside a Git repository, without git, or with any uncommitted or untracked file in the kit.
async fn kit_is_committed(kit: &Path) -> bool {
	let kit = kit.display().to_string();
	// An ignored or untracked folder shows nothing in `git status`, so git must
	// also track files in it for the update to be undoable.
	let tracked = match tool_output("git", &["-C", &kit, "ls-files", "--", "."], None).await {
		Ok(files) => !files.trim().is_empty(),
		Err(_) => false,
	};
	if !tracked {
		return false;
	}
	match tool_output(
		"git",
		&["-C", &kit, "status", "--porcelain", "--", "."],
		None,
	)
	.await
	{
		Ok(status) => status.trim().is_empty(),
		Err(_) => false,
	}
}

impl UpdateOpts {
	pub async fn execute(self) -> Result<()> {
		let resolved = kits::resolve_in(
			&std::env::current_dir()?,
			&kits::ClusterArgs {
				kit: self.kit.clone(),
				cluster: self.cluster.clone(),
				..Default::default()
			},
			true,
		)?;
		let kit = resolved
			.kit
			.clone()
			.context("pass --kit <path to the kit folder>")?;
		if !cluster::is_kit(&kit) {
			bail!(
				"{} is not a BYOC kit folder; pass --kit <path to kit>",
				kit.display()
			);
		}
		let temporary = tempfile::Builder::new()
			.prefix("rivet-byoc-update-")
			.tempdir()?;
		let archive = match archive_url(&self.archive)? {
			Some(url) => {
				let path = temporary.path().join("setup-kit.tar.gz");
				download(&url, &path).await?;
				path
			}
			None => {
				let path = PathBuf::from(&self.archive);
				if !path.is_file() {
					bail!(
						"--archive {} is neither a file nor an https:// link",
						self.archive
					);
				}
				path
			}
		};
		let extracted = temporary.path().join("kit");
		std::fs::create_dir_all(&extracted)?;
		let archive_text = archive.display().to_string();
		let extracted_text = extracted.display().to_string();
		tool("tar", &["-xzf", &archive_text, "-C", &extracted_text])
			.await
			.context("extract the new kit")?;

		let (from, to) = check_update(&kit, &extracted)?;
		let plan = plan_update(&kit, &extracted)?;
		eprintln!(
			"Updating the kit from {from} to {to} ({} files).",
			plan.changed_files()
		);
		eprintln!("Your cluster's settings, state and values stay as they are.");
		for line in plan.describe(self.verbose) {
			eprintln!("{line}");
		}
		// A committed kit can be restored with git, so there is nothing to confirm.
		let committed = kit_is_committed(&kit).await;
		if committed {
			eprintln!("The kit folder is committed, so git can undo this update.");
		}
		if !self.yes && !committed {
			// Asked only now, so a kit that is already up to date says so first.
			if !is_interactive() {
				bail!("no terminal to confirm on; pass --yes to update the kit without asking");
			}
			let confirmed = inquire::Confirm::new("Update the kit folder?")
				.with_default(true)
				.prompt()
				.context("confirm the update")?;
			if !confirmed {
				eprintln!("Nothing was changed.");
				return Ok(());
			}
		}
		apply_plan(&kit, &extracted, &plan)?;
		eprintln!(
			"Updated the kit from {from} to {to}: {} files added, {} replaced, {} removed.",
			plan.add.len(),
			plan.change.len(),
			plan.remove.len()
		);
		eprintln!(
			"Run rivet byoc apply{}, then commit the kit folder.",
			resolved.flag
		);
		Ok(())
	}
}

/// `archive` as a download link, or `None` for a local file. Links must be HTTPS, or plain HTTP
/// to this machine.
pub fn archive_url(archive: &str) -> Result<Option<reqwest::Url>> {
	if !archive.starts_with("https://") && !archive.starts_with("http://") {
		return Ok(None);
	}
	let url = reqwest::Url::parse(archive)
		.with_context(|| format!("--archive {} is not a valid link", redacted(archive)))?;
	let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
	if url.scheme() != "https" && !local {
		bail!("--archive must be an https:// link (plain http only to localhost)");
	}
	Ok(Some(url))
}

/// `url` without its query, which for a signed link holds the signature.
pub fn redacted(url: &str) -> &str {
	url.split(['?', '#']).next().unwrap_or(url)
}

/// Downloads `url` to `path`. Messages name the link without its query.
async fn download(url: &reqwest::Url, path: &Path) -> Result<()> {
	let shown = redacted(url.as_str()).to_owned();
	let response = reqwest::get(url.clone()).await.map_err(|error| {
		anyhow::anyhow!("download the kit from {shown}: {}", error.without_url())
	})?;
	if !response.status().is_success() {
		bail!(
			"downloading the kit from {shown} answered HTTP {}",
			response.status()
		);
	}
	let bytes = response.bytes().await.map_err(|error| {
		anyhow::anyhow!("download the kit from {shown}: {}", error.without_url())
	})?;
	std::fs::write(path, &bytes).with_context(|| format!("write {}", path.display()))
}
