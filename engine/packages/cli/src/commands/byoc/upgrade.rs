//! `rivet byoc upgrade`: moves a cluster to a newer kit's release. The new kit's root (`gcp/` or
//! `aws/`) replaces the code, charts and docs of the cluster's root, while the root keeps what
//! makes it this cluster's: its settings, backend, record and values files. The upgrade is then
//! applied, which uploads the upgraded root to the cluster's state bucket.

use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::Parser;
use futures_util::StreamExt;

use super::eks;
use super::work::{self, ClusterArgs};
use super::{
	APPLY_COMMITTED, ApplyRun, Cloud, apply_checks, apply_in, cluster, init_work, root_cloud, tool,
	tool_output,
};
use crate::terminal::is_interactive;

/// Folders the kit owns outright: files the new kit no longer ships are removed from them. Files
/// elsewhere are never removed.
const OWNED_DIRECTORIES: &[&str] = &["charts", "docs", "grafana", "scripts", "terraform"];

#[derive(Parser)]
pub struct UpgradeOpts {
	/// The cluster by name. Defaults to the cluster of the folder you're in, or asks.
	#[arg(long, env = "RIVET_CLUSTER")]
	cluster: Option<String>,
	/// The cluster's state bucket, as gs://<name> or s3://<name>, when it is not the one Rivet
	/// Cloud has. With it no Rivet login is needed.
	#[arg(long, env = "RIVET_BYOC_STATE_BUCKET", value_name = "BUCKET")]
	state_bucket: Option<String>,
	/// The Rivet organization, when your login belongs to several.
	#[arg(long, env = "RIVET_ORG")]
	org: Option<String>,
	/// The new kit: a downloaded kit archive, or its HTTPS link. Defaults to the latest standard
	/// kit; the enterprise edition takes the enterprise kit link Rivet sent you, which also
	/// switches a standard cluster to the enterprise edition.
	#[arg(long, value_name = "LINK_OR_ARCHIVE")]
	kit: Option<String>,
	/// Upgrade without asking, even when the changes delete the cluster or its data.
	#[arg(long)]
	yes: bool,
	/// List every file the upgrade adds, replaces or removes.
	#[arg(long)]
	verbose: bool,
	/// From an exported folder: upgrade even when the state bucket holds newer files than it.
	#[arg(long)]
	force: bool,
	/// The Rivet Cloud API, for a Rivet test environment. Inside a Terraform folder, the folder's
	/// own setting is used.
	#[arg(long, value_name = "URL", hide = true)]
	cloud_api: Option<String>,
}

/// Whether `relative`, a path inside a Terraform root, belongs to this cluster and must survive an
/// upgrade: its settings, state, backend, record, values files and Terraform's own files.
pub fn is_cluster_file(relative: &Path) -> bool {
	let parts: Vec<&str> = relative
		.components()
		.filter_map(|part| part.as_os_str().to_str())
		.collect();
	let Some(first) = parts.first() else {
		return false;
	};
	if matches!(*first, "generated" | ".terraform") {
		return true;
	}
	if parts.len() != 1 {
		return false;
	}
	let name = *first;
	matches!(
		name,
		"terraform.tfvars.json"
			| "terraform.tfstate"
			| "terraform.tfstate.backup"
			| "backend.tf"
			| ".terraform.lock.hcl"
			| "operator-values.yaml"
	) || name == cluster::RECORD_FILE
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

/// Whether the Terraform root at `root` is the enterprise edition: its settings name the
/// enterprise operator.
pub fn is_enterprise(root: &Path) -> bool {
	std::fs::read_to_string(root.join("terraform.tfvars.json"))
		.ok()
		.and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
		.and_then(|inputs| {
			inputs
				.get("operator_edition")
				.and_then(serde_json::Value::as_str)
				.map(|edition| edition == "enterprise")
		})
		.unwrap_or(false)
}

/// Whether moving the root at `current` to the kit root at `new` switches a standard cluster to
/// the enterprise edition.
pub fn switches_to_enterprise(current: &Path, new: &Path) -> bool {
	!is_enterprise(current) && is_enterprise(new)
}

/// Sets `operator_edition` to `enterprise` in the `terraform.tfvars.json` of the root at `root`,
/// which an upgrade otherwise keeps as it is, so the enterprise kit's chart and operator are set
/// up with the edition they need.
pub fn set_enterprise_edition(root: &Path) -> Result<()> {
	let path = root.join("terraform.tfvars.json");
	let text =
		std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
	let mut inputs: serde_json::Value =
		serde_json::from_str(&text).with_context(|| format!("{} is not JSON", path.display()))?;
	let Some(object) = inputs.as_object_mut() else {
		bail!("{} is not a JSON object", path.display());
	};
	object.insert("operator_edition".into(), "enterprise".into());
	std::fs::write(&path, serde_json::to_string_pretty(&inputs)? + "\n")
		.with_context(|| format!("write {}", path.display()))
}

/// The line upgrade prints once a cluster runs the enterprise edition. `flag` names the cluster
/// for the command it shows: empty, or starting with a space.
pub fn enterprise_switched_message(cluster: &str, flag: &str) -> String {
	format!(
		"{cluster} now runs the enterprise edition: Rivet's commands wait for your approval. List them with: rivet byoc ee commands{flag}"
	)
}

/// The release version in a Terraform root's `release.json`, such as `2026-11-30-125352`.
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

/// The release of the root at `current` when the kit root at `new` is that same release with the
/// same release file, so there is nothing to upgrade to; None otherwise, including when either
/// root has no release to compare.
pub fn already_latest(current: &Path, new: &Path) -> Result<Option<String>> {
	let (Ok(from), Ok(to)) = (kit_version(current), kit_version(new)) else {
		return Ok(None);
	};
	if to == from && same_contents(&current.join("release.json"), &new.join("release.json"))? {
		return Ok(Some(from));
	}
	Ok(None)
}

/// What upgrade says, and exits 0 with, when the cluster already runs the newest release.
pub fn already_latest_message(version: &str) -> String {
	format!("Already on the latest release ({version}).")
}

/// Whether the last apply of the root at `root`, whose record is `record`, did not finish: the
/// folder's release is not the one last saved to the bucket, or no setup finished at all.
pub fn apply_unfinished(root: &Path, record: &cluster::Record) -> bool {
	record.applied_at.is_none()
		|| kit_version(root).is_ok_and(|version| version != record.release_version)
}

/// What upgrade says when the folder is on the latest release but its last setup did not finish,
/// before running setup with it.
pub fn unfinished_message(version: &str) -> String {
	format!(
		"Already on the latest release ({version}), but the last setup with it did not finish, so setup runs again."
	)
}

/// The files an upgrade changes in the root, saved first so a declined or failed setup can put the
/// folder back: every file the plan adds, replaces or removes, the release file, the settings
/// (an edition switch changes them) and Terraform's lock file (`terraform init -upgrade` may).
pub fn backup_files(plan: &UpgradePlan) -> Vec<PathBuf> {
	let mut files: BTreeSet<PathBuf> = plan
		.add
		.iter()
		.chain(&plan.change)
		.chain(&plan.remove)
		.cloned()
		.collect();
	for file in [RELEASE_FILE, "terraform.tfvars.json", ".terraform.lock.hcl"] {
		files.insert(PathBuf::from(file));
	}
	files.into_iter().collect()
}

/// The kit's release file, which names the release a folder is on.
const RELEASE_FILE: &str = "release.json";

/// Files of a root as they were before an upgrade changed them, in a private folder.
pub struct FolderBackup {
	root: PathBuf,
	directory: tempfile::TempDir,
	/// The files that existed, copied into `directory`.
	saved: Vec<PathBuf>,
	/// The files that did not exist, removed again on restore.
	absent: Vec<PathBuf>,
}

impl FolderBackup {
	/// Saves `files`, relative to `root`, as they are now.
	pub fn save(root: &Path, files: &[PathBuf]) -> Result<Self> {
		let directory = work::private_dir("rivet-byoc-upgrade-backup-")?;
		let mut saved = Vec::new();
		let mut absent = Vec::new();
		for file in files {
			let from = root.join(file);
			if from.is_file() {
				let to = directory.path().join(file);
				if let Some(parent) = to.parent() {
					std::fs::create_dir_all(parent)?;
				}
				std::fs::copy(&from, &to).with_context(|| format!("save {}", from.display()))?;
				saved.push(file.clone());
			} else {
				absent.push(file.clone());
			}
		}
		Ok(Self {
			root: root.to_owned(),
			directory,
			saved,
			absent,
		})
	}

	/// Puts the saved files back and removes the ones that did not exist, the release file last.
	pub fn restore(&self) -> Result<()> {
		for file in &self.absent {
			let path = self.root.join(file);
			match std::fs::remove_file(&path) {
				Ok(()) => {}
				Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
				Err(error) => {
					return Err(error).with_context(|| format!("remove {}", path.display()));
				}
			}
		}
		let (release, others): (Vec<&PathBuf>, Vec<&PathBuf>) = self
			.saved
			.iter()
			.partition(|file| file.as_path() == Path::new(RELEASE_FILE));
		for file in others.into_iter().chain(release) {
			let target = self.root.join(file);
			if let Some(parent) = target.parent() {
				std::fs::create_dir_all(parent)?;
			}
			std::fs::copy(self.directory.path().join(file), &target)
				.with_context(|| format!("put back {}", target.display()))?;
		}
		Ok(())
	}
}

/// Fails unless the kit root at `new` may replace the root at `current`: both BYOC roots of the
/// same cloud and edition, or a standard root moving to the enterprise edition, the new one a
/// newer release or the same release's other kit. Release versions are timestamps, so they order
/// as text.
pub fn check_upgrade(current: &Path, new: &Path) -> Result<(String, String)> {
	if root_cloud(new).is_none() {
		bail!("the archive is not a BYOC kit");
	}
	if root_cloud(new) != root_cloud(current) && root_cloud(current).is_some() {
		bail!("the new kit's root is for another cloud");
	}
	// A standard cluster may switch to the enterprise edition, never back.
	if is_enterprise(current) && !is_enterprise(new) {
		bail!(
			"this is an enterprise kit, and the new kit is the standard edition; use the enterprise kit Rivet sent you with --kit"
		);
	}
	let from = kit_version(current)?;
	let to = kit_version(new)?;
	// One release ships both editions' kits with the same version but different release files,
	// so a switch to the enterprise kit from the same release is an upgrade too.
	if to == from && same_contents(&current.join("release.json"), &new.join("release.json"))? {
		bail!("the kit is already up to date ({from})");
	}
	if to < from {
		bail!("the new kit ({to}) is older than this one ({from})");
	}
	Ok((from, to))
}

/// Whether a file or folder named `name` is a cache Python writes next to the kit's scripts, which
/// an upgrade neither copies nor removes.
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

/// What an upgrade changes, by path relative to the kit.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct UpgradePlan {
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

/// Top-level Terraform files a past kit shipped and a later one dropped, which an upgrade of a
/// checkout of the state bucket removes. Any other leftover `.tf` may be the user's own (added in
/// an exported folder and saved to the bucket), so it is kept. When a release drops a top-level
/// `.tf` file, add its name here.
pub const DROPPED_KIT_FILES: &[&str] = &[];

impl UpgradePlan {
	/// For a checkout of the state bucket: the leftover Terraform files named in `dropped` (see
	/// [`DROPPED_KIT_FILES`]) are removed rather than kept.
	pub fn remove_old_kit_files(&mut self, dropped: &[&str]) {
		let (old, kept): (Vec<PathBuf>, Vec<PathBuf>) = std::mem::take(&mut self.left)
			.into_iter()
			.partition(|file| dropped.iter().any(|name| file.as_path() == Path::new(name)));
		self.remove.extend(old);
		self.remove.sort();
		self.left = kept;
	}

	/// How many files the upgrade adds, replaces and removes.
	pub fn changed_files(&self) -> usize {
		self.add.len() + self.change.len() + self.remove.len()
	}

	/// The lines `upgrade` shows before asking. Every file it adds and replaces is listed only
	/// when `verbose`; the files it removes and the Terraform files it keeps are always listed,
	/// because they can change what apply does. `local` is the user's own Terraform folder,
	/// rather than a checkout of the state bucket.
	pub fn describe(&self, verbose: bool, local: bool) -> Vec<String> {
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
		}
		section("Removes, as the new kit no longer has them:", &self.remove);
		if local {
			section(
				"Leaves alone, though the new kit does not have them. Terraform still reads them: delete any you did not add yourself.",
				&self.left,
			);
		} else {
			for file in &self.left {
				lines.push(format!(
					"kept: {} is not part of the new release",
					file.display()
				));
			}
		}
		lines
	}
}

/// Plans replacing the kit at `kit` with the extracted kit at `new`. Cluster files are never
/// overwritten or removed, and files outside the kit's own folders are never removed, so the
/// customer's additions survive.
pub fn plan_upgrade(kit: &Path, new: &Path) -> Result<UpgradePlan> {
	let new_files = files(new)?;
	let old_files = files(kit)?;
	let mut plan = UpgradePlan::default();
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
			.any(|directory| file.starts_with(directory));
		if owned {
			plan.remove.push(file.clone());
		} else if file.extension().is_some_and(|extension| extension == "tf") {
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
/// the old name after writing the new one would delete it. The release file is copied last, so a
/// copy that stops part way never claims the new release.
pub fn apply_plan(kit: &Path, new: &Path, plan: &UpgradePlan) -> Result<()> {
	for file in &plan.remove {
		let target = kit.join(file);
		std::fs::remove_file(&target).with_context(|| format!("remove {}", target.display()))?;
	}
	let (release, others): (Vec<&PathBuf>, Vec<&PathBuf>) = plan
		.add
		.iter()
		.chain(&plan.change)
		.partition(|file| file.as_path() == Path::new(RELEASE_FILE));
	for file in others.into_iter().chain(release) {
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

impl UpgradeOpts {
	pub async fn execute(self) -> Result<()> {
		let args = ClusterArgs {
			cluster: self.cluster.clone(),
			state_bucket: self.state_bucket.clone(),
			org: self.org.clone(),
			cloud_api: self.cloud_api.clone(),
			kube_context: None,
		};
		let cwd = std::env::current_dir()?;
		let (mut work, flag) = match work::find_root(&cwd) {
			Some(root) => {
				if self.state_bucket.is_some() {
					bail!("{}", work::IN_FOLDER);
				}
				let record = cluster::read_record(&root)?.context("read the cluster record")?;
				work::check_named(&args, &record)?;
				(work::local(root, record), String::new())
			}
			None => {
				let who = args.who().await?;
				match args.outside(&who, None, false).await? {
					work::Outside::Snapshot(work) => (work, args.flag()),
					work::Outside::Empty(_) => bail!("{}", work::NOT_APPLIED),
				}
			}
		};
		let root = work.root.clone();
		let cloud = work.cloud();

		// The new kit is fetched first, so a cluster already on it says so without running
		// Terraform at all.
		let archive = match &self.kit {
			Some(kit) => kit.clone(),
			None if is_enterprise(&root) => bail!(
				"this cluster runs the enterprise edition; pass --kit with the newest enterprise kit link Rivet sent you"
			),
			None => STANDARD_KIT_URL.to_owned(),
		};
		let temporary = work::private_dir("rivet-byoc-upgrade-")?;
		let new = temporary.path().join("root");
		std::fs::create_dir_all(&new)?;
		fetch_root(&archive, cloud, &new).await?;
		let latest = already_latest(&root, &new)?;
		let to_enterprise = switches_to_enterprise(&root, &new);
		// On the latest release already, only a setup that did not finish is left to do.
		let unfinished =
			latest.is_some() && (to_enterprise || apply_unfinished(&root, &work.record));
		if let Some(version) = &latest
			&& !unfinished
		{
			eprintln!("{}", already_latest_message(version));
			return Ok(());
		}

		// Everything setup checks before it changes anything runs before the folder changes, so
		// a missing tool or login fails with the folder as it was.
		apply_checks(cloud, &work.account()?).await?;
		// The stale check needs the bucket the folder's backend uses.
		init_work(&mut work, false).await?;
		work.check_stale(self.force)?;

		// EKS clusters on an older Kubernetes than the new kit creates step up to it before
		// Terraform runs, since EKS moves one minor version at a time and the kit ignores the
		// version after creation. AWS's upgrade insights are checked first, before anything changes.
		let eks_target = match cloud {
			Cloud::Aws => eks::kit_minor(&new)?,
			Cloud::Gcp => None,
		};
		let eks_clusters = match eks_target {
			Some(target) => {
				let clusters =
					eks::with_live_versions(eks::created_clusters(&work.state().await?)?).await?;
				eks::check_insights(&clusters, target).await?;
				clusters
			}
			None => Vec::new(),
		};

		let cluster_name = work.record.identity.cluster.clone();
		let (from, to, plan) = match &latest {
			Some(version) => {
				eprintln!("{}", unfinished_message(version));
				(version.clone(), version.clone(), UpgradePlan::default())
			}
			None => {
				let (from, to) = check_upgrade(&root, &new)?;
				let mut plan = plan_upgrade(&root, &new)?;
				if !work.local {
					plan.remove_old_kit_files(DROPPED_KIT_FILES);
				}
				eprintln!(
					"Updating cluster {cluster_name} from {from} to {to} ({} files).",
					plan.changed_files()
				);
				eprintln!("Your cluster's settings, state and values stay as they are.");
				for line in plan.describe(self.verbose, work.local) {
					eprintln!("{line}");
				}
				(from, to, plan)
			}
		};
		if let Some(target) = eks_target {
			for line in eks::plan_lines(&eks_clusters, target) {
				eprintln!("{line}");
			}
		}
		if !self.yes {
			// Asked only now, so a cluster that is already up to date says so first.
			if !is_interactive() {
				bail!("no terminal to confirm on; pass --yes to upgrade without asking");
			}
			let question = if to_enterprise {
				format!("Switch {cluster_name} to the enterprise edition?")
			} else if latest.is_some() {
				"Run setup with it?".to_owned()
			} else {
				"Upgrade the cluster to the new kit and run setup?".to_owned()
			};
			let confirmed = match inquire::Confirm::new(&question)
				.with_default(!to_enterprise)
				.prompt()
			{
				Err(error) if super::prompt_cancelled(&error) => false,
				confirmed => confirmed.context("confirm the upgrade")?,
			};
			if !confirmed {
				eprintln!("Nothing was changed.");
				return Ok(());
			}
		}

		// Before the folder changes: a step that fails leaves the folder as it was, and running
		// upgrade again picks up from the version the cluster reached.
		if let Some(target) = eks_target {
			eks::step_up(&eks_clusters, target).await?;
		}

		// The folder's files as they are now, put back if setup is declined or fails before it
		// changes the cluster.
		let backup = FolderBackup::save(&root, &backup_files(&plan))?;
		let changed = apply_plan(&root, &new, &plan).and_then(|()| {
			if to_enterprise {
				set_enterprise_edition(&root)?;
			}
			Ok(())
		});
		if let Err(error) = changed {
			backup.restore()?;
			return Err(error.context("upgrade the folder; it was put back as it was"));
		}
		if latest.is_none() {
			eprintln!(
				"Upgraded the folder from {from} to {to}: {} files added, {} replaced, {} removed. Setting the cluster up with it.",
				plan.add.len(),
				plan.change.len(),
				plan.remove.len()
			);
		}
		let run = ApplyRun {
			auto_approve: self.yes,
			// The folder was checked against the bucket above, before it changed.
			force: true,
			rotate_token: false,
			org: self.org.clone(),
			flag: flag.clone(),
			creating: false,
			checked: true,
		};
		APPLY_COMMITTED.store(false, std::sync::atomic::Ordering::SeqCst);
		let applied = apply_in(work, &run).await;
		let committed = APPLY_COMMITTED.load(std::sync::atomic::Ordering::SeqCst);
		match applied {
			Ok(true) => {
				if to_enterprise {
					eprintln!("{}", enterprise_switched_message(&cluster_name, &flag));
				}
				Ok(())
			}
			// Declined or cancelled at the deletion prompt: nothing reached the cluster.
			Ok(false) => {
				backup.restore()?;
				eprintln!("{}", put_back_message(&from));
				Ok(())
			}
			Err(error) if !committed => {
				backup.restore()?;
				Err(anyhow::anyhow!("{error:#}\n\n{}", put_back_message(&from)))
			}
			Err(error) => Err(error),
		}
	}
}

/// What upgrade says once it put the folder back on release `from`, because setup stopped before
/// it changed the cluster.
pub fn put_back_message(from: &str) -> String {
	format!("The cluster was not changed, and its folder was put back on release {from}.")
}

/// Takes the root of `cloud` (`gcp/` or `aws/`) from the kit `archive` (a file, or an HTTPS link)
/// into the empty folder `into`.
pub async fn fetch_root(archive: &str, cloud: Cloud, into: &Path) -> Result<()> {
	let temporary = work::private_dir("rivet-byoc-kit-")?;
	let archive = match archive_url(archive)? {
		Some(url) => {
			let path = temporary.path().join("setup-kit.tar.gz");
			download(&url, &path).await?;
			path
		}
		None => {
			let path = PathBuf::from(archive);
			if !path.is_file() {
				bail!("--kit {archive} is neither a file nor an https:// link");
			}
			path
		}
	};
	let extracted = temporary.path().join("kit");
	std::fs::create_dir_all(&extracted)?;
	let archive_text = archive.display().to_string();
	let extracted_text = extracted.display().to_string();
	// Listed first, so a kit without the root fails in plain words rather than with tar's
	// "Not found in archive".
	let listing = tool_output("tar", &["-tzf", &archive_text], None)
		.await
		.context("read the kit archive")?;
	check_kit_listing(&listing, cloud)?;
	let prefix = format!("./{}", cloud.root());
	tool(
		"tar",
		&["-xzf", &archive_text, "-C", &extracted_text, &prefix],
	)
	.await
	.with_context(|| format!("extract the kit's {} root", cloud.root()))?;
	let root = extracted.join(cloud.root());
	if root_cloud(&root) != Some(cloud) {
		bail!("the archive is not a BYOC kit with a {} root", cloud.root());
	}
	// The root moves into place file by file, so `into` keeps its own permissions and any
	// Terraform downloads already in it.
	for entry in std::fs::read_dir(&root)? {
		let entry = entry?;
		let target = into.join(entry.file_name());
		if target.exists() {
			bail!("{} already exists", target.display());
		}
		move_path(&entry.path(), &target)?;
	}
	Ok(())
}

/// What a run fails with for a kit without a root per cloud at its top: one from an older release,
/// which kept them in `terraform/byoc-gcp` and `terraform/byoc-aws`.
pub const OLD_KIT: &str = "this kit is from an older release and does not work with this version of rivet. Update rivet, or pass --kit with a newer kit";

/// Fails unless the kit archive whose `tar -t` listing is `listing` has the root of `cloud` at its
/// top (`./gcp/` or `./aws/`), the only part of the kit extracted.
pub fn check_kit_listing(listing: &str, cloud: Cloud) -> Result<()> {
	let has_root = |cloud: Cloud| {
		let root = format!("./{}", cloud.root());
		listing
			.lines()
			.any(|line| line.trim_end_matches('/') == root || line.starts_with(&format!("{root}/")))
	};
	if has_root(cloud) {
		Ok(())
	} else if has_root(Cloud::Aws) || has_root(Cloud::Gcp) {
		bail!("the archive is not a BYOC kit with a {} root", cloud.root())
	} else {
		bail!("{OLD_KIT}")
	}
}

/// Moves `from` to `to`, copying when they are on different filesystems.
fn move_path(from: &Path, to: &Path) -> Result<()> {
	if std::fs::rename(from, to).is_ok() {
		return Ok(());
	}
	if from.is_dir() {
		std::fs::create_dir_all(to).with_context(|| format!("create {}", to.display()))?;
		for entry in std::fs::read_dir(from)? {
			let entry = entry?;
			move_path(&entry.path(), &to.join(entry.file_name()))?;
		}
		Ok(())
	} else {
		std::fs::copy(from, to)
			.map(|_| ())
			.with_context(|| format!("write {}", to.display()))
	}
}

/// `archive` as a download link, or `None` for a local file. Links must be HTTPS, or plain HTTP
/// to this machine.
pub fn archive_url(archive: &str) -> Result<Option<reqwest::Url>> {
	if !archive.starts_with("https://") && !archive.starts_with("http://") {
		return Ok(None);
	}
	let url = reqwest::Url::parse(archive)
		.with_context(|| format!("--kit {} is not a valid link", redacted(archive)))?;
	let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
	if url.scheme() != "https" && !local {
		bail!("--kit must be an https:// link (plain http only to localhost)");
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
	let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
	let client = reqwest::Client::builder()
		// Plain HTTP only to this machine, as `archive_url` allows.
		.https_only(!local)
		.connect_timeout(std::time::Duration::from_secs(30))
		// Generous for a slow link, but a stalled download fails instead of hanging.
		.timeout(std::time::Duration::from_secs(10 * 60))
		.build()
		.context("set up the kit download")?;
	let response = client.get(url.clone()).send().await.map_err(|error| {
		anyhow::anyhow!("download the kit from {shown}: {}", error.without_url())
	})?;
	if !response.status().is_success() {
		bail!(
			"downloading the kit from {shown} answered HTTP {}",
			response.status()
		);
	}
	let total = response.content_length();
	let mut spinner = crate::progress::Spinner::start("Downloading the BYOC kit");
	spinner.set_detail(crate::progress::download_detail(0, total));
	let mut file =
		std::fs::File::create(path).with_context(|| format!("write {}", path.display()))?;
	let mut downloaded = 0u64;
	let mut chunks = response.bytes_stream();
	while let Some(chunk) = chunks.next().await {
		let chunk = chunk.map_err(|error| {
			anyhow::anyhow!("download the kit from {shown}: {}", error.without_url())
		})?;
		file.write_all(&chunk)
			.with_context(|| format!("write {}", path.display()))?;
		downloaded += chunk.len() as u64;
		spinner.set_detail(crate::progress::download_detail(downloaded, total));
	}
	spinner.finish(&format!(
		"Downloaded the BYOC kit ({} MiB)",
		crate::progress::mib(downloaded)
	));
	Ok(())
}
