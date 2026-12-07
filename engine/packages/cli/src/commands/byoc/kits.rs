//! Where each cluster's kit lives, so `rivet byoc` commands need no `--kit`. The record is the
//! `byoc` key of `.rivet/project.json`: cluster name to kit folder, relative to the folder holding
//! `.rivet`. It is committed with the repository, so the whole team finds the kit. `apply` and any
//! command given `--kit` write it; nothing searches the filesystem for kits.

use std::{
	collections::BTreeMap,
	path::{Component, Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use clap::Args;

use super::{Cloud, cluster};
use crate::target::{link_path, read_project_file, write_project_file};

/// What apply says when it is run from the home folder, outside any repository.
pub const NOT_RECORDED: &str = "Not saving the kit path, because this is your home folder. Run rivet byoc from your app's repository so later commands find the kit without --kit.";

/// The key of `.rivet/project.json` holding the kit record.
const RECORD_KEY: &str = "byoc";

/// How a command names its cluster: a kit folder, a recorded cluster, or a kubeconfig context.
#[derive(Args, Clone, Debug, Default)]
pub struct ClusterArgs {
	/// The BYOC kit folder of the cluster. Remembered in .rivet/project.json, so later commands
	/// can leave it out.
	#[arg(long, conflicts_with_all = ["kube_context", "cluster"])]
	pub kit: Option<PathBuf>,
	/// The cluster by name, when .rivet/project.json remembers several.
	#[arg(long, conflicts_with = "kube_context")]
	pub cluster: Option<String>,
	/// The cloud, when the kit has clusters on both.
	#[arg(long, value_enum, conflicts_with = "kube_context")]
	pub cloud: Option<Cloud>,
	/// Use this context of your kubeconfig instead of a kit.
	#[arg(long)]
	pub kube_context: Option<String>,
}

/// The cluster a command works on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolved {
	/// The kit folder; `None` only with `--kube-context`.
	pub kit: Option<PathBuf>,
	pub cloud: Option<Cloud>,
	pub kube_context: Option<String>,
	/// What printed hints add after a command so a copied hint reaches the same cluster: empty, or
	/// starting with a space.
	pub flag: String,
}

/// The kit record of a `.rivet/project.json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
	/// The `.rivet/project.json` file.
	pub file: PathBuf,
	/// The folder holding `.rivet`, which recorded paths are relative to.
	pub base: PathBuf,
	/// Cluster name to kit folder.
	pub kits: BTreeMap<String, String>,
}

impl Record {
	fn kit_path(&self, recorded: &str) -> PathBuf {
		self.base.join(recorded)
	}

	fn names(&self) -> String {
		self.kits.keys().cloned().collect::<Vec<_>>().join(", ")
	}

	/// The hint flag for `cluster` found through this record.
	fn flag_for(&self, cluster: &str) -> String {
		if self.kits.len() > 1 {
			format!(" --cluster {cluster}")
		} else {
			String::new()
		}
	}
}

/// Reads the `byoc` map of one `.rivet/project.json`, `None` when it has none.
fn read_record(file: &Path) -> Result<Option<BTreeMap<String, String>>> {
	let object = read_project_file(file)?;
	let Some(value) = object.get(RECORD_KEY) else {
		return Ok(None);
	};
	let map = value.as_object().with_context(|| {
		format!(
			"{}'s {RECORD_KEY} is not a map of cluster names to kit folders",
			file.display()
		)
	})?;
	let mut kits = BTreeMap::new();
	for (name, path) in map {
		let path = path.as_str().with_context(|| {
			format!(
				"{}'s {RECORD_KEY}.{name} is not a kit folder path",
				file.display()
			)
		})?;
		kits.insert(name.clone(), path.to_owned());
	}
	Ok(Some(kits))
}

/// The nearest `.rivet/project.json` above `cwd` holding a kit record.
pub fn find_record(cwd: &Path) -> Result<Option<Record>> {
	find_record_in(cwd, dirs::home_dir().as_deref())
}

/// Whether `dir` is the home folder, whose `.rivet` holds the CLI's own settings rather than a
/// repository's.
fn is_home(dir: &Path, home: Option<&Path>) -> bool {
	let Some(home) = home else {
		return false;
	};
	let canonical = |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
	canonical(dir) == canonical(home)
}

/// [`find_record`] with the home folder given, which is never searched.
fn find_record_in(cwd: &Path, home: Option<&Path>) -> Result<Option<Record>> {
	for dir in cwd.ancestors() {
		if is_home(dir, home) {
			continue;
		}
		let file = link_path(dir);
		if !file.is_file() {
			continue;
		}
		if let Some(kits) = read_record(&file)? {
			return Ok(Some(Record {
				file,
				base: dir.to_owned(),
				kits,
			}));
		}
	}
	Ok(None)
}

/// The repository root above `cwd`: the nearest folder with `.git` or `.jj`.
fn repository_root(cwd: &Path) -> Option<&Path> {
	cwd.ancestors()
		.find(|dir| dir.join(".git").exists() || dir.join(".jj").exists())
}

/// `target` relative to `base`, both absolute: a plain relative path when `target` is inside
/// `base`, with `..` steps when they share a root, else `target` itself.
pub fn relative_path(base: &Path, target: &Path) -> PathBuf {
	let base_parts: Vec<Component> = base.components().collect();
	let target_parts: Vec<Component> = target.components().collect();
	let shared = base_parts
		.iter()
		.zip(&target_parts)
		.take_while(|(left, right)| left == right)
		.count();
	if shared == 0 {
		return target.to_owned();
	}
	let mut relative = PathBuf::new();
	for _ in shared..base_parts.len() {
		relative.push("..");
	}
	for part in &target_parts[shared..] {
		relative.push(part.as_os_str());
	}
	if relative.as_os_str().is_empty() {
		relative.push(".");
	}
	relative
}

/// Records `kit` as `cluster`'s kit, in the nearest `.rivet/project.json` above `cwd` with a
/// record, else in the repository root's (or `cwd`'s) `.rivet/project.json`, keeping the file's
/// other keys. Returns a line to print when the record changed.
pub fn record_kit(cwd: &Path, cluster: &str, kit: &Path) -> Result<Option<String>> {
	record_kit_in(cwd, cluster, kit, dirs::home_dir().as_deref())
}

/// [`record_kit`] with the home folder given. Outside a repository, run from the home folder, it
/// records nothing and says how to have the kit found.
fn record_kit_in(
	cwd: &Path,
	cluster: &str,
	kit: &Path,
	home: Option<&Path>,
) -> Result<Option<String>> {
	let file = match find_record_in(cwd, home)? {
		Some(record) => record.file,
		None => {
			let root = repository_root(cwd).unwrap_or(cwd);
			if is_home(root, home) {
				return Ok(Some(NOT_RECORDED.to_owned()));
			}
			link_path(root)
		}
	};
	let base = file
		.parent()
		.and_then(Path::parent)
		.context("a .rivet/project.json path has a folder")?
		.to_owned();
	let base_absolute = std::fs::canonicalize(&base).unwrap_or(base);
	let kit_absolute = std::fs::canonicalize(cwd.join(kit))
		.with_context(|| format!("find the kit folder {}", kit.display()))?;
	let recorded = relative_path(&base_absolute, &kit_absolute)
		.display()
		.to_string();

	let created = !file.is_file();
	let mut object = if created {
		serde_json::Map::new()
	} else {
		read_project_file(&file)?
	};
	let mut kits = if created {
		BTreeMap::new()
	} else {
		read_record(&file)?.unwrap_or_default()
	};
	if kits.get(cluster) == Some(&recorded) {
		return Ok(None);
	}
	kits.insert(cluster.to_owned(), recorded.clone());
	object.insert(
		RECORD_KEY.to_owned(),
		serde_json::to_value(&kits).context("encode the kit record")?,
	);
	write_project_file(&file, &object)?;

	let shown = relative_path(
		&std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_owned()),
		&std::fs::canonicalize(&file).unwrap_or_else(|_| file.clone()),
	);
	Ok(Some(format!(
		"Saved kit path to {recorded} in {}",
		shown.display()
	)))
}

/// The applied roots of `kit` matching `cloud`, with their cluster names.
fn applied_clusters(kit: &Path, cloud: Option<Cloud>) -> Result<Vec<(String, Cloud)>> {
	let mut clusters = Vec::new();
	for (root, candidate) in cluster::applied_roots(kit) {
		if cloud.is_some_and(|cloud| cloud != candidate) {
			continue;
		}
		if let Some(identity) = cluster::read_identity(&root)? {
			clusters.push((identity.cluster, candidate));
		}
	}
	Ok(clusters)
}

/// Records each applied cluster of `kit`, printing what changed.
pub fn remember(cwd: &Path, kit: &Path, cloud: Option<Cloud>) -> Result<()> {
	let kit = cwd.join(kit);
	for (name, _) in applied_clusters(&kit, cloud)? {
		if let Some(line) = record_kit(cwd, &name, &kit)? {
			eprintln!("{line}");
		}
	}
	Ok(())
}

/// The recorded kit of `name`, checking it is still there and still holds that cluster.
fn recorded_kit(record: &Record, name: &str) -> Result<(PathBuf, Cloud)> {
	let recorded = record.kits.get(name).with_context(|| {
		format!(
			"{} remembers no cluster {name} (it has: {}); pass --kit <path to its kit> once to remember it",
			record.file.display(),
			record.names()
		)
	})?;
	let kit = record.kit_path(recorded);
	let moved = || {
		format!(
			"{name}'s kit is no longer at {recorded}, where {} says it is; pass --kit <new path> once to remember where it is now",
			record.file.display()
		)
	};
	if !cluster::is_kit(&kit) {
		bail!(moved());
	}
	let found = applied_clusters(&kit, None)?
		.into_iter()
		.find(|(cluster, _)| cluster == name)
		.map(|(_, cloud)| cloud);
	match found {
		Some(cloud) => Ok((kit, cloud)),
		None => bail!(moved()),
	}
}

/// What apply tells the user to commit: the kit folder, and the `.rivet/project.json` that
/// remembers it when it records `cluster`, both as paths from `cwd`.
pub fn commit_paths(cwd: &Path, cluster: &str, kit: &Path) -> Result<String> {
	let cwd_real = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_owned());
	let shown = |path: &Path| {
		let real = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
		let relative = relative_path(&cwd_real, &real);
		if relative.as_os_str().is_empty() {
			".".to_owned()
		} else {
			relative.display().to_string()
		}
	};

	let kit_shown = shown(&cwd.join(kit));
	let record = find_record(cwd)?.filter(|record| record.kits.contains_key(cluster));
	Ok(match record {
		Some(record) => format!("the kit folder ({kit_shown}) and {}", shown(&record.file)),
		None => format!("the kit folder ({kit_shown})"),
	})
}

/// The hint flag for `cluster` once it is remembered: empty when it is the only one, else
/// `--cluster <name>`.
pub fn recorded_flag(cwd: &Path, cluster: &str) -> Result<String> {
	Ok(find_record(cwd)?
		.map(|record| record.flag_for(cluster))
		.unwrap_or_default())
}

/// The `--kit` hint for `kit`, with `--cloud` when given.
fn kit_flag(kit: &Path, cloud: Option<Cloud>) -> String {
	let mut flag = format!(" --kit {}", quote(&kit.display().to_string()));
	if let Some(cloud) = cloud {
		flag.push_str(&format!(" --cloud {}", cloud.name()));
	}
	flag
}

/// Quotes `value` for a shell when it needs it.
pub fn quote(value: &str) -> String {
	if value.is_empty() || value.contains(char::is_whitespace) || value.contains('\'') {
		format!("'{}'", value.replace('\'', r"'\''"))
	} else {
		value.to_owned()
	}
}

/// Which cluster `args` names, from `cwd`. In order: `--kube-context`; `--kit`, which is
/// remembered; `--cluster`, looked up in the record; the kit holding `cwd`; the record's only
/// cluster. `apply` (with `allow_unapplied`) accepts a kit with no cluster yet.
pub fn resolve_in(cwd: &Path, args: &ClusterArgs, allow_unapplied: bool) -> Result<Resolved> {
	if let Some(context) = &args.kube_context {
		return Ok(Resolved {
			kit: None,
			cloud: None,
			kube_context: Some(context.clone()),
			flag: format!(" --kube-context {}", quote(context)),
		});
	}

	if let Some(kit) = &args.kit {
		remember(cwd, kit, args.cloud)?;
		return Ok(Resolved {
			kit: Some(kit.clone()),
			cloud: args.cloud,
			kube_context: None,
			flag: kit_flag(kit, args.cloud),
		});
	}

	let record = find_record(cwd)?;
	if let Some(name) = &args.cluster {
		let record = record.with_context(|| {
			format!(
				"no clusters are remembered yet; pass --kit <path to {name}'s kit> once to remember it"
			)
		})?;
		let (kit, cloud) = recorded_kit(&record, name)?;
		return Ok(Resolved {
			kit: Some(kit),
			cloud: Some(cloud),
			kube_context: None,
			flag: record.flag_for(name),
		});
	}

	// Running from inside a kit means that kit.
	if let Some(kit) = cwd.ancestors().find(|dir| cluster::is_kit(dir)) {
		let kit = kit.to_owned();
		let clusters = applied_clusters(&kit, args.cloud)?;
		if let [(name, cloud)] = clusters.as_slice() {
			if let Some(line) = record_kit(cwd, name, &kit)? {
				eprintln!("{line}");
			}
			let record = find_record(cwd)?;
			return Ok(Resolved {
				kit: Some(kit),
				cloud: Some(*cloud),
				kube_context: None,
				flag: record
					.map(|record| record.flag_for(name))
					.unwrap_or_default(),
			});
		}
		if clusters.is_empty() && !allow_unapplied {
			bail!(
				"the kit at {} has no applied cluster{}; run rivet byoc apply there first",
				kit.display(),
				args.cloud
					.map(|cloud| format!(" on {}", cloud.name()))
					.unwrap_or_default()
			);
		}
		return Ok(Resolved {
			flag: kit_flag(&kit, args.cloud),
			kit: Some(kit),
			cloud: args.cloud,
			kube_context: None,
		});
	}

	let missing = if allow_unapplied {
		"pass --kit <path to the kit folder>"
	} else {
		"pass --kit <path to the kit folder>, or --kube-context"
	};
	let Some(record) = record else {
		bail!("{missing}");
	};
	let names: Vec<&String> = record.kits.keys().collect();
	match names.as_slice() {
		[] => bail!("{} remembers no clusters; {missing}", record.file.display()),
		[name] => {
			let name = (*name).clone();
			let (kit, cloud) = recorded_kit(&record, &name)?;
			Ok(Resolved {
				kit: Some(kit),
				cloud: Some(cloud),
				kube_context: None,
				flag: String::new(),
			})
		}
		_ => bail!(
			"{} remembers several clusters ({}); pass --cluster <name>",
			record.file.display(),
			record.names()
		),
	}
}

impl ClusterArgs {
	/// Which cluster these flags name, from the current directory.
	pub fn resolve(&self) -> Result<Resolved> {
		resolve_in(&std::env::current_dir()?, self, false)
	}
}
