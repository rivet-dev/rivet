//! Where a `rivet byoc` command works. A cluster is one Terraform root (`gcp/` or `aws/`) plus its
//! state, and the cluster's state bucket holds the shared copy of both.
//!
//! 1. Inside a Terraform folder (a folder holding `.rivet-cluster.json`): that folder as it is,
//!    with whatever backend its `backend.tf` names. Nothing there writes to Rivet Cloud's state
//!    bucket record.
//! 2. Otherwise the bucket passed with `--state-bucket`, else the one Rivet Cloud has for the
//!    cluster (found with the Rivet login or `RIVET_BYOC_INSTALL_CODE`): its `folder.tar.gz` is
//!    checked out into a folder of its own and the command runs there. A bucket that holds no
//!    snapshot and no state yet, or no bucket at all, is for `setup`'s creation flow only.

use std::fs::File;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::Args;

use super::api::Rivet;
use super::bucket::{self, Bucket, Expected, Lookup};
use super::cluster::{self, Identity, Record};
use super::{Cloud, tool, tool_output};

/// What a command other than setup fails with before the cluster's first setup.
pub const NOT_APPLIED: &str = "this cluster has not been set up yet; run rivet byoc setup first, or run this from the cluster's Terraform folder";

/// The one-line warning for an install code Rivet Cloud no longer takes, when the run finds the
/// cluster without it.
pub const IGNORED_CODE: &str = "warning: RIVET_BYOC_INSTALL_CODE is used up or expired, so it is ignored; only a first setup and --rotate-token need one";

/// What a command fails with when nothing names the cluster.
pub const NO_WHO: &str = "not signed in to Rivet; run rivet login, set RIVET_BYOC_INSTALL_CODE, pass --state-bucket gs://<name> or s3://<name>, or run this from the cluster's Terraform folder";

/// What `--state-bucket` fails with inside a Terraform folder.
pub const IN_FOLDER: &str = "this is a Terraform folder, whose backend.tf says where the state is; run without --state-bucket, or outside the folder";

/// The backend file the CLI writes into a root whose state is in a bucket.
pub const BACKEND_FILE: &str = "backend.tf";

/// How a command names its cluster.
#[derive(Args, Clone, Debug, Default)]
pub struct ClusterArgs {
	/// The cluster by name. Defaults to the cluster of the folder you're in, or asks.
	#[arg(long, env = "RIVET_CLUSTER")]
	pub cluster: Option<String>,
	/// The cluster's state bucket, as gs://<name> or s3://<name>, when it is not the one Rivet
	/// Cloud has. With it no Rivet login is needed, as in CI.
	#[arg(long, env = "RIVET_BYOC_STATE_BUCKET", value_name = "BUCKET")]
	pub state_bucket: Option<String>,
	/// The Rivet organization, when your login belongs to several.
	#[arg(long, env = "RIVET_ORG")]
	pub org: Option<String>,
	/// The Rivet Cloud API, for a Rivet test environment. Inside a Terraform folder, the folder's
	/// own setting is used.
	#[arg(long, value_name = "URL", hide = true, conflicts_with = "kube_context")]
	pub cloud_api: Option<String>,
	/// Reach the cluster through this kubectl context instead of finding it through Rivet. Typed
	/// with --cluster, --state-bucket or --org it is an error; their env values are ignored.
	#[arg(long)]
	pub kube_context: Option<String>,
}

/// The cluster a command works on.
pub struct Target {
	/// The cluster's Terraform root; `None` only with `--kube-context`.
	pub work: Option<Work>,
	pub kube_context: Option<String>,
	/// What printed hints add after a command so a copied hint reaches the same cluster: empty,
	/// or starting with a space.
	pub flag: String,
}

/// The bucket objects as a run first read them, so its upload only goes ahead over them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seen {
	pub folder: Expected,
	pub cluster: Expected,
	/// The revision in the bucket's `cluster.json`, `None` while it has none.
	pub revision: Option<u64>,
}

/// A cluster's Terraform root, ready to run in.
pub struct Work {
	pub root: PathBuf,
	pub record: Record,
	/// The bucket the snapshot goes to: the bucket a checkout came from, or, for a Terraform
	/// folder, its backend's bucket when that holds this cluster's `cluster.json`.
	pub bucket: Option<Bucket>,
	/// Whether `root` is the user's own Terraform folder rather than a checkout of the bucket.
	pub local: bool,
	/// The bucket's versions as the run first read them, or as the checkout pinned them.
	pub seen: Option<Seen>,
	/// Held while the run uses a checkout, so two runs on this machine never share one.
	_lock: Option<File>,
	/// The private folder of a read-only checkout, deleted when the run ends. Such a checkout is
	/// never initialized: its state is read straight from the bucket.
	scratch: Option<tempfile::TempDir>,
}

impl Work {
	/// The cloud the root runs in.
	pub fn cloud(&self) -> Cloud {
		self.record.cloud
	}

	/// The Google Cloud project or AWS account the root runs in, from its settings.
	pub fn account(&self) -> Result<String> {
		let key = self.cloud().account_key();
		super::read_tfvars(&self.root)?
			.get(key)
			.and_then(serde_json::Value::as_str)
			.map(str::to_owned)
			.with_context(|| format!("terraform.tfvars.json has no {key}"))
	}

	/// The Terraform state's text, through `terraform state pull`, which follows the backend
	/// Terraform really uses, after `terraform init`; a read-only checkout reads the bucket's
	/// state object instead. Never printed.
	pub async fn state(&self) -> Result<String> {
		if let (Some(scratch), Some(bucket)) = (&self.scratch, &self.bucket) {
			return read_bucket_state(bucket, scratch.path()).await;
		}
		let root = format!("-chdir={}", self.root.display());
		tool_output("terraform", &[&root, "state", "pull"], None)
			.await
			.context("read the cluster's Terraform state with terraform state pull")
	}

	/// After `terraform init`: a checkout's backend must be the bucket it came from; a Terraform
	/// folder uploads its snapshot only to a backend bucket that holds this cluster's
	/// `cluster.json`.
	pub async fn attach_backend(&mut self) -> Result<()> {
		let backend = initialized_backend(&self.root)?;
		if !self.local {
			let expected = self.bucket.as_ref().map(Bucket::url);
			return match backend {
				Backend::Bucket(found) if Some(found.url()) == expected => Ok(()),
				Backend::Bucket(_) | Backend::Other => bail!(
					"the snapshot in {} has a backend.tf that names another backend; run rivet byoc export to look at it",
					expected.unwrap_or_default()
				),
			};
		}
		self.bucket = None;
		if let Backend::Bucket(mut found) = backend
			&& found.lookup().await? == Lookup::Found
			&& let Some(record) = found.record().await?
			&& record.identity.cluster_id == self.record.identity.cluster_id
		{
			// Uploaded to only when it is in the account the folder runs in, as every bucket.
			found.check_owned(&self.account()?, None).await?;
			self.bucket = Some(found);
		}
		Ok(())
	}

	/// Uploads the creation flow's root and record as revision 0, before Terraform runs, so a
	/// run that stops part way leaves a snapshot: any later run checks it out and shows the plan
	/// before applying, and never asks the first setup's questions again. `cluster.json` goes
	/// first here, as a bucket holding only it is still one the creation flow fills.
	pub async fn upload_first(&mut self) -> Result<()> {
		let bucket = self
			.bucket
			.clone()
			.context("the creation flow has no state bucket")?;
		// Pins the versions: no snapshot, and at most this cluster's own cluster.json from a
		// creation flow that stopped before its folder was saved.
		self.read_seen().await?;
		let seen = self
			.seen
			.clone()
			.context("read the bucket before uploading")?;
		self.upload_operator(&bucket).await?;
		let directory = private_dir("rivet-byoc-upload-")?;
		let folder = directory.path().join(bucket::FOLDER_KEY);
		pack(&self.root, &folder).await?;
		let record = directory.path().join(bucket::CLUSTER_KEY);
		std::fs::write(&record, self.record.to_json()?)?;
		let raced = |error: anyhow::Error| {
			if error.to_string().contains(bucket::CONFLICT) {
				anyhow::anyhow!(
					"{error:#}: another rivet byoc run is setting up this cluster at the same time. Nothing in the cloud was changed; wait for it, then run rivet byoc setup again"
				)
			} else {
				error
			}
		};
		bucket
			.put(bucket::CLUSTER_KEY, &record, &seen.cluster)
			.await
			.map_err(raced)?;
		bucket
			.put(bucket::FOLDER_KEY, &folder, &seen.folder)
			.await
			.map_err(raced)?;
		self.seen = None;
		self.read_seen().await
	}

	/// Reads the bucket's `cluster.json` and `folder.tar.gz` versions, for the stale check and
	/// the conditional upload. Fails when they changed since the run first read them or the
	/// checkout pinned them.
	pub async fn read_seen(&mut self) -> Result<()> {
		let Some(bucket) = &self.bucket else {
			return Ok(());
		};
		let directory = private_dir("rivet-byoc-seen-")?;
		let record_path = directory.path().join(bucket::CLUSTER_KEY);
		let cluster_version = bucket.get(bucket::CLUSTER_KEY, &record_path).await?;
		let revision = match &cluster_version {
			Some(_) => {
				let record = Record::parse(&std::fs::read_to_string(&record_path)?)
					.with_context(|| format!("read {}/cluster.json", bucket.url()))?;
				if record.identity.cluster_id != self.record.identity.cluster_id {
					bail!(
						"{} holds another cluster's cluster.json ({}); nothing was changed",
						bucket.url(),
						record.identity.cluster
					);
				}
				Some(record.applied_revision)
			}
			None => None,
		};
		let current = Seen {
			folder: Expected::of(bucket.version(bucket::FOLDER_KEY).await?),
			cluster: Expected::of(cluster_version),
			revision,
		};
		match &self.seen {
			Some(pinned) if *pinned != current => bail!(
				"{} changed since this run read it: another rivet byoc run uploaded to it. Nothing was changed; run this again",
				bucket.url()
			),
			Some(_) => {}
			None => self.seen = Some(current),
		}
		Ok(())
	}

	/// Uploads the root and its record to the bucket as the next revision, each only over the
	/// version this run read, so a racing upload fails instead of being overwritten. The folder's
	/// own record moves to the new revision only once both uploads succeeded.
	pub async fn upload(&mut self, release_version: &str) -> Result<()> {
		let Some(bucket) = self.bucket.clone() else {
			return Ok(());
		};
		if self.seen.is_none() {
			self.read_seen().await?;
		}
		let seen = self
			.seen
			.clone()
			.context("read the bucket before uploading")?;
		let mut next = self.record.clone();
		next.applied_revision = self.record.applied_revision.max(seen.revision.unwrap_or(0)) + 1;
		next.applied_at = Some(chrono::Utc::now().to_rfc3339());
		next.release_version = release_version.to_owned();

		// The snapshot holds the new record; the folder's copy goes back until the upload is done.
		let directory = private_dir("rivet-byoc-upload-")?;
		let folder = directory.path().join(bucket::FOLDER_KEY);
		cluster::write_record(&self.root, &next)?;
		let packed = pack(&self.root, &folder).await;
		cluster::write_record(&self.root, &self.record)?;
		packed?;
		let record = directory.path().join(bucket::CLUSTER_KEY);
		std::fs::write(&record, next.to_json()?)?;
		let saved = async {
			self.upload_operator(&bucket).await?;
			put_retrying(&bucket, bucket::FOLDER_KEY, &folder, &seen.folder).await?;
			put_retrying(&bucket, bucket::CLUSTER_KEY, &record, &seen.cluster).await
		}
		.await;
		if let Err(error) = saved {
			if is_conflict(&error) {
				return Err(raced(error));
			}
			// A checkout is kept, marked unsaved, so the next run on this machine continues from
			// it rather than from the bucket's older copy.
			let kept = !self.local && write_unsaved(&self.root, &seen).is_ok();
			return Err(anyhow::anyhow!(
				"{}",
				unsaved_message(&bucket.url(), &format!("{error:#}"), self.local, kept)
			));
		}
		if !self.local {
			clear_unsaved(&self.root);
		}

		cluster::write_record(&self.root, &next)?;
		self.record = next;
		self.seen = None;
		Ok(())
	}

	/// Keeps the root's operator image archive in the bucket, once per archive, so a checkout can
	/// import it again after a failed import.
	async fn upload_operator(&self, bucket: &Bucket) -> Result<()> {
		let archive = self.root.join(OPERATOR_ARCHIVE);
		let Some(key) = operator_key(&self.root)? else {
			return Ok(());
		};
		if !archive.is_file() {
			return Ok(());
		}
		bucket
			.put_once(&key, &archive)
			.await
			.context("keep the operator image archive in the state bucket")
	}

	/// After a failed run: when Terraform left state it could not save ([`ERRORED_STATE`]) in a
	/// checkout, marks the checkout unsaved so the next run on this machine continues from it and
	/// saves that state first. Returns whether the root holds such state.
	pub async fn keep_errored_state(&mut self) -> bool {
		if !self.root.join(ERRORED_STATE).is_file() {
			return false;
		}
		if !self.local {
			if self.seen.is_none() {
				let _ = self.read_seen().await;
			}
			if let Some(seen) = &self.seen {
				let _ = write_unsaved(&self.root, seen);
			}
		}
		true
	}

	/// Fails when a Terraform folder is behind the bucket: its applied revision must equal the
	/// bucket's `cluster.json`, unless `force`.
	pub fn check_stale(&self, force: bool) -> Result<()> {
		if !self.local || force {
			return Ok(());
		}
		match self.seen.as_ref().and_then(|seen| seen.revision) {
			Some(revision) if revision != self.record.applied_revision => bail!(
				"the bucket has newer code (revision {revision}, this folder has {}); run rivet byoc export again, or pass --force",
				self.record.applied_revision
			),
			_ => Ok(()),
		}
	}
}

/// A read-only checkout's state: the bucket's own state object, which every backend the CLI writes
/// names (see [`backend_tf`]), downloaded into the private folder `scratch` beside the checkout.
/// Empty when the bucket holds no state yet, as `terraform state pull` prints then.
pub async fn read_bucket_state(bucket: &Bucket, scratch: &Path) -> Result<String> {
	let path = scratch.join("state.json");
	let found = bucket
		.get(bucket::STATE_KEY, &path)
		.await
		.context("read the cluster's record from its state bucket")?;
	let text = match found {
		Some(_) => std::fs::read_to_string(&path)?,
		None => String::new(),
	};
	let _ = std::fs::remove_file(&path);
	Ok(text)
}

/// How many times an upload to the bucket is tried before giving up.
const PUT_ATTEMPTS: u32 = 4;

/// Whether an upload failed because the object changed since this run read it: another run's
/// upload, which trying again cannot fix.
fn is_conflict(error: &anyhow::Error) -> bool {
	format!("{error:#}").contains(bucket::CONFLICT)
}

/// Uploads `from` as `key` over `expected`, trying again with a growing pause after a failure
/// other than a conflict, such as a dropped connection.
async fn put_retrying(bucket: &Bucket, key: &str, from: &Path, expected: &Expected) -> Result<()> {
	let mut pause = std::time::Duration::from_secs(2);
	let mut attempt = 1;
	loop {
		match bucket.put(key, from, expected).await {
			Ok(()) => return Ok(()),
			Err(error) if is_conflict(&error) || attempt >= PUT_ATTEMPTS => return Err(error),
			Err(error) => {
				eprintln!(
					"Saving {key} to {} failed ({error:#}); trying again in {}s.",
					bucket.url(),
					pause.as_secs()
				);
				tokio::time::sleep(pause).await;
				pause *= 2;
				attempt += 1;
			}
		}
	}
}

/// What a run fails with when the folder could not be saved to the bucket `url` after its
/// changes, with the upload's `error`. `local` is the user's own Terraform folder; `kept` a
/// checkout kept and marked unsaved for the next run.
pub fn unsaved_message(url: &str, error: &str, local: bool, kept: bool) -> String {
	let next = if local {
		"Run rivet byoc setup again from this folder to save it.".to_owned()
	} else if kept {
		"This machine keeps the folder, and the next rivet byoc setup on it continues from it and saves it; run it from this machine.".to_owned()
	} else {
		"Run rivet byoc setup again from this machine to save it.".to_owned()
	};
	format!(
		"the cluster was changed, but its Terraform folder was not saved to the state bucket {url} ({error}). {next}"
	)
}

/// The marker beside the checkout at `root` saying its changes never reached the bucket.
fn unsaved_marker(root: &Path) -> PathBuf {
	root.with_extension("unsaved")
}

/// The marker's content: the bucket versions the checkout was taken from.
pub fn unsaved_json(seen: &Seen) -> String {
	let version = |expected: &Expected| match expected {
		Expected::Absent => serde_json::Value::Null,
		Expected::Version(version) => version.clone().into(),
	};
	serde_json::json!({ "folder": version(&seen.folder), "cluster": version(&seen.cluster) })
		.to_string()
}

/// Whether a marker's content `marker` was written over the bucket versions `folder` and
/// `cluster` the bucket still holds, so the kept checkout is newer than the bucket's copy.
pub fn unsaved_matches(marker: &str, folder: &str, cluster: &str) -> bool {
	let Ok(marker) = serde_json::from_str::<serde_json::Value>(marker) else {
		return false;
	};
	marker["folder"].as_str() == Some(folder) && marker["cluster"].as_str() == Some(cluster)
}

fn write_unsaved(root: &Path, seen: &Seen) -> Result<()> {
	std::fs::write(unsaved_marker(root), unsaved_json(seen))?;
	Ok(())
}

fn clear_unsaved(root: &Path) {
	let _ = std::fs::remove_file(unsaved_marker(root));
}

/// A run's upload failed because the bucket changed meanwhile.
fn raced(error: anyhow::Error) -> anyhow::Error {
	if error.to_string().contains(bucket::CONFLICT) {
		anyhow::anyhow!(
			"{error:#}: another rivet byoc run uploaded at the same time. The cluster was set up, but this folder was not saved to the bucket; run rivet byoc export to see the bucket's copy, then run rivet byoc setup again"
		)
	} else {
		error
	}
}

/// The operator image archive in a root.
pub const OPERATOR_ARCHIVE: &str = "operator.tar.gz";

/// The bucket key of the operator archive a root's `release.json` names, by its SHA-256, or `None`
/// when the release names none.
pub fn operator_key(root: &Path) -> Result<Option<String>> {
	let path = root.join("release.json");
	let text = match std::fs::read_to_string(&path) {
		Ok(text) => text,
		Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
		Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
	};
	let release: serde_json::Value =
		serde_json::from_str(&text).with_context(|| format!("{} is not JSON", path.display()))?;
	let sha = release
		.pointer("/artifacts/operator_image_archive/sha256")
		.and_then(serde_json::Value::as_str)
		.filter(|sha| sha.len() == 64 && sha.bytes().all(|byte| byte.is_ascii_hexdigit()));
	Ok(sha.map(|sha| format!("{}{}.tar.gz", bucket::OPERATOR_PREFIX, sha.to_lowercase())))
}

/// The backend `terraform init` set up, from the root's `.terraform/terraform.tfstate`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Backend {
	/// A GCS or S3 bucket.
	Bucket(Bucket),
	/// Local state, Terraform Cloud or any other backend.
	Other,
}

/// Reads the backend Terraform actually uses in `root`.
pub fn initialized_backend(root: &Path) -> Result<Backend> {
	let path = root.join(".terraform/terraform.tfstate");
	let text = match std::fs::read_to_string(&path) {
		Ok(text) => text,
		Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Backend::Other),
		Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
	};
	parse_backend(&text)
}

/// The backend in the text of `.terraform/terraform.tfstate`.
pub fn parse_backend(text: &str) -> Result<Backend> {
	let file: serde_json::Value =
		serde_json::from_str(text).context(".terraform/terraform.tfstate is not JSON")?;
	let kind = file
		.pointer("/backend/type")
		.and_then(serde_json::Value::as_str);
	let config = &file["backend"]["config"];
	let name = config.get("bucket").and_then(serde_json::Value::as_str);
	let cloud = match kind {
		Some("gcs") => Cloud::Gcp,
		Some("s3") => Cloud::Aws,
		_ => return Ok(Backend::Other),
	};
	let Some(name) = name.filter(|name| !name.is_empty()) else {
		return Ok(Backend::Other);
	};
	let mut found = Bucket::new(cloud, name);
	found.region = config
		.get("region")
		.and_then(serde_json::Value::as_str)
		.map(str::to_owned);
	Ok(Backend::Bucket(found))
}

/// The `backend.tf` of a root whose state is in `bucket`: the `state` prefix on GCS, the same
/// key on S3 with S3's own lock file, in the bucket's own region.
pub fn backend_tf(bucket: &Bucket, region: &str) -> String {
	match bucket.cloud {
		Cloud::Gcp => format!(
			"terraform {{\n  backend \"gcs\" {{\n    bucket = \"{}\"\n    prefix = \"state\"\n  }}\n}}\n",
			bucket.name
		),
		Cloud::Aws => format!(
			"terraform {{\n  backend \"s3\" {{\n    bucket       = \"{}\"\n    key          = \"{}\"\n    region       = \"{}\"\n    use_lockfile = true\n  }}\n}}\n",
			bucket.name,
			bucket::STATE_KEY,
			bucket.region.as_deref().unwrap_or(region)
		),
	}
}

/// The nearest Terraform folder at or above `cwd`: a folder holding `.rivet-cluster.json`.
pub fn find_root(cwd: &Path) -> Option<PathBuf> {
	cwd.ancestors()
		.find(|dir| dir.join(cluster::RECORD_FILE).is_file())
		.map(Path::to_owned)
}

/// A private temporary directory, for files that may hold secrets or state.
pub fn private_dir(prefix: &str) -> Result<tempfile::TempDir> {
	let directory = tempfile::Builder::new().prefix(prefix).tempdir()?;
	#[cfg(unix)]
	{
		use std::os::unix::fs::PermissionsExt;
		std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700))?;
	}
	Ok(directory)
}

/// The private folder of this run's read-only checkout, so a Ctrl+C that exits at once can still
/// delete it (see [`remove_active_read`]).
static ACTIVE_READ: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

/// Deletes this run's read-only checkout, for a Ctrl+C handler that exits without destructors.
pub fn remove_active_read() {
	let active = ACTIVE_READ
		.lock()
		.unwrap_or_else(|poisoned| poisoned.into_inner())
		.take();
	if let Some(directory) = active {
		let _ = std::fs::remove_dir_all(directory);
	}
}

/// The per-user folder read-only checkouts go in, so one left behind by a run that was killed is
/// found and deleted by a later one.
pub fn read_parent() -> PathBuf {
	#[cfg(unix)]
	let user = format!("-{}", unsafe { libc::getuid() });
	#[cfg(not(unix))]
	let user = String::new();
	std::env::temp_dir().join(format!("rivet-byoc-read{user}"))
}

/// How old a read-only checkout left behind must be before a later run deletes it.
const STALE_READ: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// Deletes the folders in `parent` last changed more than [`STALE_READ`] ago.
pub fn remove_stale_reads(parent: &Path) {
	let Ok(entries) = std::fs::read_dir(parent) else {
		return;
	};
	for entry in entries.flatten() {
		let stale = entry
			.metadata()
			.and_then(|metadata| metadata.modified())
			.ok()
			.and_then(|modified| modified.elapsed().ok())
			.is_some_and(|age| age > STALE_READ);
		if stale {
			let _ = std::fs::remove_dir_all(entry.path());
		}
	}
}

/// A new private folder for a read-only checkout, in [`read_parent`], after deleting the ones
/// earlier runs left there more than a day ago.
fn read_dir() -> Result<tempfile::TempDir> {
	let parent = read_parent();
	std::fs::create_dir_all(&parent).with_context(|| format!("create {}", parent.display()))?;
	#[cfg(unix)]
	{
		use std::os::unix::fs::PermissionsExt;
		std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o700))
			.with_context(|| format!("make {} private", parent.display()))?;
	}
	remove_stale_reads(&parent);
	let directory = tempfile::Builder::new()
		.prefix("checkout-")
		.tempdir_in(&parent)?;
	#[cfg(unix)]
	{
		use std::os::unix::fs::PermissionsExt;
		std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700))?;
	}
	Ok(directory)
}

/// What the folder snapshot leaves out: the state, Terraform's downloads, plans and crash logs,
/// the operator image (kept in the bucket once per release), this machine's receipts and Git.
pub const PACK_EXCLUDES: &[&str] = &[
	"./.terraform",
	"./generated",
	"./operator.tar.gz",
	".git",
	"crash.log",
	"*.tfstate",
	"*.tfstate.*",
	"*.tfplan",
	".terraform.tfstate.lock.info",
];

/// Packs the root `root` into `archive`.
async fn pack(root: &Path, archive: &Path) -> Result<()> {
	let archive_text = archive.display().to_string();
	let root_text = root.display().to_string();
	let excludes: Vec<String> = PACK_EXCLUDES
		.iter()
		.map(|pattern| format!("--exclude={pattern}"))
		.collect();
	let mut args: Vec<&str> = vec!["-czf", &archive_text];
	args.extend(excludes.iter().map(String::as_str));
	args.extend(["-C", &root_text, "."]);
	tool_output("tar", &args, None)
		.await
		.context("pack the Terraform folder")?;
	Ok(())
}

/// The folder a checkout of the cluster `cluster_id` lives in on this machine, the same path every
/// run so Terraform's provider downloads are kept. The root names its files by paths relative to
/// itself, so a plan is the same from any folder. It is emptied before each checkout, except
/// Terraform's downloads.
fn checkout_dir(cluster_id: &str, cloud: Cloud) -> Result<PathBuf> {
	let base = dirs::cache_dir()
		.or_else(|| dirs::home_dir().map(|home| home.join(".cache")))
		.context("find a cache folder for the cluster's checkout")?;
	let directory = base
		.join("rivet")
		.join("byoc")
		.join(cluster_id)
		.join(cloud.name());
	std::fs::create_dir_all(&directory)
		.with_context(|| format!("create {}", directory.display()))?;
	#[cfg(unix)]
	{
		use std::os::unix::fs::PermissionsExt;
		std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))?;
	}
	// The kit's helpers refuse paths through a symbolic link.
	std::fs::canonicalize(&directory).with_context(|| format!("find {}", directory.display()))
}

/// Takes the lock of the checkout at `directory` for this run.
fn lock_checkout(directory: &Path) -> Result<File> {
	let path = directory.with_extension("lock");
	let file = File::create(&path).with_context(|| format!("create {}", path.display()))?;
	#[cfg(unix)]
	{
		use std::os::unix::io::AsRawFd;
		// SAFETY: flock only takes an advisory lock on the open file, released when it closes.
		let locked = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
		if locked != 0 {
			bail!(
				"another rivet byoc command is running for this cluster on this machine; wait for it to finish"
			);
		}
	}
	Ok(file)
}

/// The state Terraform writes into the root when it cannot save it to the backend after an apply,
/// such as when the cloud login expired part way.
pub const ERRORED_STATE: &str = "errored.tfstate";

/// What a run says when Terraform left [`ERRORED_STATE`] in the root `root`. `rerun` is the
/// command that saves it.
pub fn errored_state_message(root: &Path, rerun: &str) -> String {
	format!(
		"the cluster's record could not be saved to its state bucket, probably because your cloud login expired; it was kept in {}. Sign in to your cloud again, then run {rerun} on this machine: it saves the record first.",
		root.join(ERRORED_STATE).display()
	)
}

/// What a run fails with when the record an earlier run kept ([`ERRORED_STATE`] at `path`) was
/// refused because the cluster changed from another machine since: trying again would not help.
pub fn errored_state_refused_message(path: &Path) -> String {
	format!(
		"this machine kept a record of the cluster that an earlier run could not save, but the cluster was changed from another machine since, so it can't be saved now. Nothing was changed. Contact Rivet support with the file {}; keep it until then",
		path.display()
	)
}

/// Whether Terraform's `output` says `terraform state push` was refused because the backend's
/// state moved on (another lineage, or a newer serial), not because of the login.
pub fn push_refused(output: &str) -> bool {
	let lower = output.to_ascii_lowercase();
	lower.contains("lineage") || lower.contains("serial")
}

/// Saves the record an earlier run kept in `root` ([`ERRORED_STATE`]) with `push`, which runs
/// `terraform state push errored.tfstate` and returns whether it worked and its output. The file
/// goes once saved, and stays otherwise. Returns whether there was one.
pub async fn push_errored_state<F, Fut>(root: &Path, push: F) -> Result<bool>
where
	F: FnOnce() -> Fut,
	Fut: std::future::Future<Output = Result<(bool, String)>>,
{
	let path = root.join(ERRORED_STATE);
	if !path.is_file() {
		return Ok(false);
	}
	eprintln!("Saving the cluster's record an earlier run could not save.");
	let (pushed, output) = push().await?;
	if !pushed {
		if push_refused(&output) {
			bail!("{}", errored_state_refused_message(&path));
		}
		bail!(
			"could not save the cluster's record an earlier run kept in {}; sign in to your cloud again and run this again",
			path.display()
		);
	}
	std::fs::remove_file(&path).with_context(|| format!("remove {}", path.display()))?;
	Ok(true)
}

/// Empties `directory`, keeping Terraform's downloads. A checkout holding a record a failed run
/// could not save is never emptied; `cluster` names the cluster for the command shown.
fn empty_checkout(directory: &Path, cluster: &str) -> Result<()> {
	if directory.join(ERRORED_STATE).is_file() {
		bail!(
			"an unsaved record of cluster {cluster} is in {}; run rivet byoc setup --cluster {cluster} on this machine, or contact Rivet support",
			directory.display()
		);
	}
	for entry in std::fs::read_dir(directory)? {
		let entry = entry?;
		if entry.file_name() == ".terraform" {
			continue;
		}
		let path = entry.path();
		if entry.file_type()?.is_dir() {
			std::fs::remove_dir_all(&path)
		} else {
			std::fs::remove_file(&path)
		}
		.with_context(|| format!("remove {}", path.display()))?;
	}
	Ok(())
}

/// The lock of the checkout at `directory` when it is marked unsaved over the bucket versions
/// `folder` and `cluster` the bucket still holds: it is then newer than the bucket's copy and is
/// kept as it is. A marker the bucket moved past (another run saved since) is dropped.
fn kept_checkout(directory: &Path, folder: &str, cluster: &str) -> Result<Option<File>> {
	// A record a failed run could not save is always kept, whatever the marker says: the next
	// apply saves it first, and is refused if the cluster changed from elsewhere meanwhile.
	if directory.join(ERRORED_STATE).is_file() {
		return lock_checkout(directory).map(Some);
	}
	let Ok(marker) = std::fs::read_to_string(unsaved_marker(directory)) else {
		return Ok(None);
	};
	if !unsaved_matches(&marker, folder, cluster) || !directory.join(cluster::RECORD_FILE).is_file()
	{
		eprintln!(
			"This machine's unsaved copy of the cluster's folder is older than the bucket's, so the bucket's is used."
		);
		clear_unsaved(directory);
		return Ok(None);
	}
	lock_checkout(directory).map(Some)
}

/// The emptied, locked checkout folder of cluster `cluster_id`.
pub fn fresh_checkout(identity: &Identity, cloud: Cloud) -> Result<(PathBuf, File)> {
	let root = checkout_dir(&identity.cluster_id, cloud)?;
	let lock = lock_checkout(&root)?;
	empty_checkout(&root, &identity.cluster)?;
	Ok((root, lock))
}

/// Where a checkout goes.
#[derive(Clone, Copy, Debug)]
pub enum Place<'a> {
	/// The cluster's shared checkout folder on this machine, locked for the run: for commands that
	/// run Terraform in it.
	Shared,
	/// A private temporary folder of this run, never locked or initialized: for commands that only
	/// read the cluster's settings and state.
	Private,
	/// A folder the user named (for `export`).
	Folder(&'a Path),
}

/// Checks the bucket's snapshot out: the record, and the root from `folder.tar.gz` into `place`.
/// `expected` is the cluster id the bucket must hold, when known. With `operator`, the operator
/// image archive of the snapshot's release comes back too, so an apply can import it again. The
/// bucket is checked to be in the account the root runs in before anything is unpacked.
pub async fn checkout(
	found: Bucket,
	expected: Option<&str>,
	place: Place<'_>,
	operator: bool,
) -> Result<Work> {
	let directory = private_dir("rivet-byoc-checkout-")?;
	let record_path = directory.path().join(bucket::CLUSTER_KEY);
	let Some(cluster_version) = found.get(bucket::CLUSTER_KEY, &record_path).await? else {
		bail!(
			"{} has folder.tar.gz but no cluster.json; restore it from the bucket's earlier versions",
			found.url()
		);
	};
	let record = Record::parse(&std::fs::read_to_string(&record_path)?)
		.with_context(|| format!("read {}/cluster.json", found.url()))?;
	if let Some(expected) = expected
		&& !record.identity.cluster_id.eq_ignore_ascii_case(expected)
	{
		bail!(
			"{} holds another cluster ({}); nothing was changed",
			found.url(),
			record.identity.cluster
		);
	}
	let folder_path = directory.path().join(bucket::FOLDER_KEY);
	let Some(folder_version) = found.get(bucket::FOLDER_KEY, &folder_path).await? else {
		bail!(
			"{} has cluster.json but no folder.tar.gz; restore it from the bucket's earlier versions",
			found.url()
		);
	};
	// The bucket must be in the account the root runs in before anything of it is unpacked,
	// into the checkout or the folder `export` was given.
	let account = archived_account(&folder_path, record.cloud).await?;
	found.check_owned(&account, None).await?;

	let mut scratch = None;
	let (root, lock, kept) = match place {
		Place::Folder(into) => (into.to_owned(), None, false),
		Place::Private => {
			let directory = read_dir()?;
			let root = directory.path().join("root");
			std::fs::create_dir(&root)?;
			*ACTIVE_READ
				.lock()
				.unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(directory.path().to_owned());
			scratch = Some(directory);
			(root, None, false)
		}
		Place::Shared => {
			let directory = checkout_dir(&record.identity.cluster_id, record.cloud)?;
			match kept_checkout(&directory, &folder_version, &cluster_version)? {
				Some(lock) => {
					eprintln!(
						"Continuing from this machine's copy of the cluster's folder, which its last run changed the cluster with but could not save to {}.",
						found.url()
					);
					(directory, Some(lock), true)
				}
				None => {
					let (root, lock) = fresh_checkout(&record.identity, record.cloud)?;
					(root, Some(lock), false)
				}
			}
		}
	};
	if !kept {
		let archive = folder_path.display().to_string();
		let target = root.display().to_string();
		tool("tar", &["-xzf", &archive, "-C", &target])
			.await
			.with_context(|| format!("unpack {}/folder.tar.gz", found.url()))?;
	}
	// The record in the bucket is the truth; the snapshot's copy is the same revision.
	cluster::write_record(&root, &record)?;
	if operator && let Some(key) = operator_key(&root)? {
		found.get(&key, &root.join(OPERATOR_ARCHIVE)).await?;
	}

	let revision = record.applied_revision;
	let work = Work {
		root,
		record,
		bucket: Some(found),
		local: matches!(place, Place::Folder(_)),
		seen: Some(Seen {
			folder: Expected::Version(folder_version),
			cluster: Expected::Version(cluster_version),
			revision: Some(revision),
		}),
		_lock: lock,
		scratch,
	};
	Ok(work)
}

/// The Google Cloud project or AWS account in the `terraform.tfvars.json` of the snapshot
/// `archive`, read without unpacking anything else.
async fn archived_account(archive: &Path, cloud: Cloud) -> Result<String> {
	let archive_text = archive.display().to_string();
	let text = tool_output(
		"tar",
		&["-xzOf", &archive_text, "./terraform.tfvars.json"],
		None,
	)
	.await
	.context("read terraform.tfvars.json from the bucket's folder.tar.gz")?;
	let tfvars: serde_json::Value = serde_json::from_str(&text)
		.context("the terraform.tfvars.json in the bucket's folder.tar.gz is not JSON")?;
	let key = cloud.account_key();
	tfvars
		.get(key)
		.and_then(serde_json::Value::as_str)
		.map(str::to_owned)
		.with_context(|| format!("the bucket's folder.tar.gz has no {key}"))
}

/// A Terraform folder on this machine, as it is.
pub fn local(root: PathBuf, record: Record) -> Work {
	Work {
		root,
		record,
		bucket: None,
		local: true,
		seen: None,
		_lock: None,
		scratch: None,
	}
}

/// The root a creation flow renders in its checkout folder, with the state bucket it fills.
pub fn created(root: PathBuf, record: Record, found: Bucket, lock: File) -> Work {
	Work {
		root,
		record,
		bucket: Some(found),
		local: false,
		seen: None,
		_lock: Some(lock),
		scratch: None,
	}
}

/// Runs `terraform init` in `root` quietly, showing Terraform's output only when it fails. A
/// checkout reconfigures, as its `.terraform` may be from another bucket.
pub async fn init_quietly(root: &Path, reconfigure: bool) -> Result<()> {
	let chdir = format!("-chdir={}", root.display());
	let mut args = vec![chdir.as_str(), "init", "-input=false", "-no-color"];
	if reconfigure {
		args.push("-reconfigure");
	}
	tool_output("terraform", &args, None)
		.await
		.map(|_| ())
		.context("prepare the cluster's Terraform folder with terraform init")
}

/// Who a run outside a Terraform folder works for, as Rivet knows it.
pub struct Who {
	pub cloud_api: String,
	pub rivet: Option<Rivet>,
	/// `RIVET_BYOC_INSTALL_CODE`, described. `None` when it was ignored as used up or expired.
	pub code: Option<String>,
	/// Whether `RIVET_BYOC_INSTALL_CODE` was set but ignored, as Rivet Cloud no longer takes it.
	pub ignored_code: bool,
	/// The cluster, unless the run has neither a Rivet login nor an install code.
	pub identity: Option<Identity>,
	/// The state bucket Rivet Cloud has for the cluster.
	pub recorded: Option<String>,
	/// `standard` or `enterprise`, when the Rivet login told.
	pub tier: Option<String>,
}

/// What the bucket holds, for a run outside a Terraform folder.
pub enum Outside {
	/// The bucket's snapshot, checked out.
	Snapshot(Work),
	/// No snapshot yet: the bucket the creation flow fills, or `None` when there is no bucket at
	/// all.
	Empty(Option<Bucket>),
}

/// The flags `--kube-context` replaces. Their env values do not count, only typed flags.
const KUBE_CONTEXT_CONFLICTS: [&str; 3] = ["--cluster", "--state-bucket", "--org"];

/// The first flag in `args` that `--kube-context` cannot be typed with, as `--cluster` or
/// `--cluster=x`. Values clap filled from env vars never appear here.
pub fn typed_target_flag(args: &[String]) -> Option<&'static str> {
	args.iter().take_while(|arg| *arg != "--").find_map(|arg| {
		KUBE_CONTEXT_CONFLICTS.into_iter().find(|flag| {
			arg == flag
				|| arg
					.strip_prefix(flag)
					.is_some_and(|rest| rest.starts_with('='))
		})
	})
}

impl ClusterArgs {
	/// Which cluster these flags name, and where to work on it, for a command that reads or
	/// deploys to an existing cluster. With `init`, a Terraform folder never initialized is
	/// initialized; without it (for `doctor`, which changes nothing) it stops instead.
	pub async fn resolve(&self, init: bool) -> Result<Target> {
		if let Some(context) = &self.kube_context {
			let args: Vec<String> = std::env::args().collect();
			if let Some(flag) = typed_target_flag(&args) {
				bail!("{flag} cannot be used with --kube-context");
			}
			return Ok(Target {
				work: None,
				kube_context: Some(context.clone()),
				flag: format!(" --kube-context {}", quote(context)),
			});
		}
		let cwd = std::env::current_dir()?;

		if let Some(root) = find_root(&cwd) {
			if self.state_bucket.is_some() {
				bail!("{IN_FOLDER}");
			}
			let record = cluster::read_record(&root)?.context("read the cluster record")?;
			check_named(self, &record)?;
			if !root.join(".terraform").is_dir() {
				if !init {
					bail!(
						"{} is not initialized; run terraform init in it first",
						root.display()
					);
				}
				init_quietly(&root, false).await?;
			}
			return Ok(Target {
				work: Some(local(root, record)),
				kube_context: None,
				flag: String::new(),
			});
		}

		// Only read: a private checkout, so this never waits for or blocks another run, such as a
		// setup in the cluster's shared checkout.
		let who = self.who().await?;
		match self.outside_in(&who, Place::Private, false).await? {
			Outside::Snapshot(work) => Ok(Target {
				work: Some(work),
				kube_context: None,
				flag: self.flag(),
			}),
			Outside::Empty(_) => bail!("{NOT_APPLIED}"),
		}
	}

	/// What printed hints add to reach the same cluster from outside a Terraform folder.
	pub fn flag(&self) -> String {
		let mut flag = match (&self.state_bucket, &self.cluster) {
			(Some(url), _) => format!(" --state-bucket {url}"),
			(None, Some(name)) => format!(" --cluster {name}"),
			(None, None) => String::new(),
		};
		if let Ok(url) = self.cloud_api()
			&& url != crate::DEFAULT_CLOUD_API
		{
			flag.push_str(&format!(" --cloud-api {url}"));
		}
		flag
	}

	/// The Cloud API a run outside a Terraform folder talks to: `--cloud-api`, else production.
	pub fn cloud_api(&self) -> Result<String> {
		match &self.cloud_api {
			Some(url) => super::cloud_api_origin(url),
			None => Ok(crate::DEFAULT_CLOUD_API.to_owned()),
		}
	}

	/// The cluster and its state bucket in Rivet: through the Rivet login (`--cluster`, the
	/// install code's cluster, the organization's only one, or one picked on a terminal), else
	/// through `RIVET_BYOC_INSTALL_CODE` alone. A code and a login must name the same cluster by
	/// id. Without either, nothing names the cluster.
	pub async fn who(&self) -> Result<Who> {
		let cloud_api = self.cloud_api()?;
		let mut code = super::install_code();
		let mut described = None;
		let mut ignored_code = false;
		if let Some(given) = &code {
			match cluster::describe_install_code(&cloud_api, given).await {
				Ok(found) => described = Some(found),
				// Used up or expired: only a first setup and --rotate-token need a code, so a
				// login or the bucket's snapshot finds the cluster without it.
				Err(error) if error.to_string() == cluster::INVALID_CODE => ignored_code = true,
				Err(error) => return Err(error),
			}
		}
		if let (Some(name), Some(described)) = (&self.cluster, &described)
			&& described.identity.cluster != *name
		{
			bail!(
				"RIVET_BYOC_INSTALL_CODE is for cluster {}, not {name}",
				described.identity.cluster
			);
		}
		// The code's organization is the one to act in, unless --org says otherwise.
		let organization = self.org.clone().or_else(|| {
			described
				.as_ref()
				.map(|described| described.identity.organization.clone())
		});
		let name = self.cluster.clone().or_else(|| {
			described
				.as_ref()
				.map(|described| described.identity.cluster.clone())
		});
		// Without an install code or --state-bucket, only the login names the cluster.
		let rivet = if code.is_none() && self.state_bucket.is_none() {
			Some(Rivet::require(&cloud_api, organization.as_deref(), name.as_deref()).await?)
		} else {
			Rivet::login(&cloud_api, organization.as_deref(), name.as_deref()).await?
		};
		if ignored_code {
			if rivet.is_none() && self.state_bucket.is_none() {
				bail!("{}", cluster::INVALID_CODE);
			}
			eprintln!("{IGNORED_CODE}");
			code = None;
		}

		let (identity, recorded, tier) = match (&rivet, described) {
			(Some(rivet), described) => {
				let summary = match name {
					Some(name) => rivet.cluster(&name).await?,
					None => rivet.pick_cluster().await?,
				};
				if let Some(described) = &described
					&& !described
						.identity
						.cluster_id
						.eq_ignore_ascii_case(&summary.id)
				{
					bail!(
						"RIVET_BYOC_INSTALL_CODE is for cluster {} ({}), but your Rivet login names cluster {} ({}); pass --org with the code's organization",
						described.identity.cluster,
						described.identity.cluster_id,
						summary.name,
						summary.id
					);
				}
				let identity = Identity {
					cluster: summary.name,
					cluster_id: summary.id,
					organization: organization.unwrap_or_else(|| rivet.organization.clone()),
				}
				.validate()?;
				(Some(identity), summary.state_bucket, summary.tier)
			}
			(None, Some(described)) => (Some(described.identity), described.state_bucket, None),
			(None, None) => (None, None, None),
		};
		Ok(Who {
			cloud_api,
			rivet,
			code,
			ignored_code,
			identity,
			recorded,
			tier,
		})
	}

	/// Finds the cluster's bucket outside a Terraform folder: `--state-bucket`, else Rivet
	/// Cloud's. A bucket that is named but missing stops the run, as it is never created then.
	/// One holding a snapshot is checked out (into `into` when given), with the operator image
	/// archive when `operator`.
	pub async fn outside(&self, who: &Who, into: Option<&Path>, operator: bool) -> Result<Outside> {
		let place = match into {
			Some(into) => Place::Folder(into),
			None => Place::Shared,
		};
		self.outside_in(who, place, operator).await
	}

	/// [`Self::outside`], checking a snapshot out into `place`.
	pub async fn outside_in(&self, who: &Who, place: Place<'_>, operator: bool) -> Result<Outside> {
		if let (Some(given), Some(recorded)) = (&self.state_bucket, &who.recorded)
			&& bucket::parse(given)?.url() != bucket::parse(recorded)?.url()
		{
			let cluster = who
				.identity
				.as_ref()
				.map(|identity| identity.cluster.as_str())
				.unwrap_or("this cluster");
			bail!("{}", other_bucket_message(given, recorded, cluster));
		}
		let Some(url) = self.state_bucket.clone().or_else(|| who.recorded.clone()) else {
			if who.identity.is_none() {
				bail!("{NO_WHO}");
			}
			return Ok(Outside::Empty(None));
		};
		let mut found = bucket::parse(&url)?;
		match found.lookup().await? {
			Lookup::Found => {}
			// The bucket Rivet Cloud records is gone: the cluster was destroyed with its state.
			Lookup::Missing if self.state_bucket.is_none() => bail!(
				"{}",
				bucket::recorded_missing_message(
					&found,
					who.identity
						.as_ref()
						.map(|identity| identity.cluster.as_str())
						.unwrap_or("this cluster")
				)
			),
			Lookup::Missing => bail!("{}", bucket::missing_message(&found)),
			Lookup::NoAccess => bail!("{}", bucket::no_access_message(&found)),
		}
		if found.version(bucket::FOLDER_KEY).await?.is_none() {
			// Only a bucket holding nothing of a cluster gets the creation flow: state without a
			// snapshot is a cluster whose folder is missing, never one to create again.
			if found.holds_state().await? {
				bail!("{}", bucket::state_without_snapshot_message(&found));
			}
			if who.identity.is_none() {
				if who.ignored_code {
					bail!("{}", cluster::INVALID_CODE);
				}
				bail!(
					"{} holds no cluster yet; its first setup needs a Rivet login (rivet login) or RIVET_BYOC_INSTALL_CODE",
					found.url()
				);
			}
			return Ok(Outside::Empty(Some(found)));
		}
		let expected = who
			.identity
			.as_ref()
			.map(|identity| identity.cluster_id.clone());
		let work = checkout(found, expected.as_deref(), place, operator).await?;
		check_named(self, &work.record)?;
		Ok(Outside::Snapshot(work))
	}
}

/// What a run fails with when `--state-bucket` names another bucket than the one Rivet Cloud
/// records for the cluster.
pub fn other_bucket_message(given: &str, recorded: &str, cluster: &str) -> String {
	format!(
		"Rivet Cloud records {recorded} as cluster {cluster}'s state bucket, not {given}; nothing was changed. Run without --state-bucket, or from the Terraform folder whose backend.tf uses {given}"
	)
}

/// Fails when `--cluster` names another cluster than `record`.
pub fn check_named(args: &ClusterArgs, record: &Record) -> Result<()> {
	if let Some(name) = &args.cluster
		&& *name != record.identity.cluster
	{
		bail!(
			"this folder is cluster {}'s, not {name}; run from {name}'s folder, or outside any cluster's folder",
			record.identity.cluster
		);
	}
	Ok(())
}

/// Quotes `value` for a shell when it needs it.
pub fn quote(value: &str) -> String {
	if value.is_empty() || value.contains(char::is_whitespace) || value.contains('\'') {
		format!("'{}'", value.replace('\'', r"'\''"))
	} else {
		value.to_owned()
	}
}
