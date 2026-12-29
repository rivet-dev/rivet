//! The Terraform, Helm and kubectl that `rivet byoc` runs. Each is a pinned version, downloaded
//! on first use into `~/.rivet/tools/<tool>/<version>/` and checked against a pinned SHA-256
//! before it is used. Whatever is on PATH is never run, so every user runs the same versions.
//! The one way to run another binary is its override variable ([`Tool::override_var`], such as
//! `RIVET_BYOC_TERRAFORM=/path/to/terraform`), which is used as is, with a warning when its
//! version is not the pinned one.
//!
//! An install is visible only once complete: the download is verified and unpacked in a temporary
//! folder next to its final place, and that folder is renamed into place. A second `rivet byoc`
//! installing at the same time renames its own copy, finds the place taken and uses the first
//! copy; a download stopped part way never reaches the final place, and its temporary folder is
//! cleaned up by a later install.
//!
//! Terraform runs the kit's helpers, which run `helm` and `kubectl` from PATH, so Terraform gets a
//! private folder first on its PATH holding only links named `terraform`, `helm` and `kubectl` to
//! the binaries chosen here.

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};

/// A tool `rivet byoc` downloads instead of taking from PATH.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
	Terraform,
	Helm,
	Kubectl,
}

/// Every tool `rivet byoc` downloads.
pub const TOOLS: [Tool; 3] = [Tool::Terraform, Tool::Helm, Tool::Kubectl];

/// A pinned version of a tool, with the SHA-256 of its download for each platform: linux and
/// darwin, amd64 and arm64.
pub struct Pin {
	pub version: &'static str,
	/// `(os, arch, sha256 of the download)`.
	pub checksums: [(&'static str, &'static str, &'static str); 4],
}

// The pinned versions and checksums. To bump one, take the new checksums from the source named
// above it, never from a download you made yourself, and check that source's signature once (the
// HashiCorp GPG signature of SHA256SUMS, Helm's `.asc` with the keys in helm/helm's KEYS file,
// kubectl's cosign signature). The unit tests check the versions against the kit's constraints.
//
// Terraform: the `required_version` of the BYOC roots and of the modules they call
// (`>= 1.10, < 2.0`). Checksums from
// https://releases.hashicorp.com/terraform/1.17.3/terraform_1.17.3_SHA256SUMS.
const TERRAFORM: Pin = Pin {
	version: "1.17.3",
	checksums: [
		(
			"linux",
			"amd64",
			"c020da3e2b9e6ab1484119034bfe4233aa2b1669fc10e2455edded020ccd0510",
		),
		(
			"linux",
			"arm64",
			"f776c79bfd8ab9c2ddef36a2a2c27b8b44f9cd0ab56f7e6ce1e39e5884a985db",
		),
		(
			"darwin",
			"amd64",
			"f5dc415ff9368b0856f3c97c90191bf4715f9f9cfcbd6e9c9926515cd1f9f2c4",
		),
		(
			"darwin",
			"arm64",
			"1ec818694f4905a016f34daf131ea6e8a058d1c8fb031eca3b63a19d1f22d184",
		),
	],
};

// Helm: the kit's chart install helper needs Helm 3 (terraform/scripts/chart_install.py), so this
// is the newest 3.x. Checksums from
// https://get.helm.sh/helm-v3.22.2-<os>-<arch>.tar.gz.sha256sum.
const HELM: Pin = Pin {
	version: "3.22.2",
	checksums: [
		(
			"linux",
			"amd64",
			"ceb5ab7ba9f8e973a79c23fe68b5932dbf4f943cb2de0679aaf54e68794a9ffd",
		),
		(
			"linux",
			"arm64",
			"1206981b10ab2ec836a94c9b9041712baf465d58bf89841d57366d4e04c80e7d",
		),
		(
			"darwin",
			"amd64",
			"207f2af3587941c4556e78ed8ef00ec6cefd0c4bb9e467aed7e468c2038b7896",
		),
		(
			"darwin",
			"arm64",
			"b27f240a5dd58a5a13173b90427fcd6a231f99dc8f3a5ae0246bac3766d0f189",
		),
	],
};

// kubectl: works with clusters one minor version either side, and the kit creates EKS 1.37 and
// GKE on the regular channel (1.36), so 1.36. Checksums from
// https://dl.k8s.io/release/v1.36.8/bin/<os>/<arch>/kubectl.sha256.
const KUBECTL: Pin = Pin {
	version: "1.36.8",
	checksums: [
		(
			"linux",
			"amd64",
			"ce77dd448bc306a1dee7b5913fa805b2dd1d6039340b8032b17be1b1c0c79f4d",
		),
		(
			"linux",
			"arm64",
			"3ad73beb978d0457a1f5368c79dd8bbc0b2205bce24ed74c7a14c305bb7b7beb",
		),
		(
			"darwin",
			"amd64",
			"3266fe6a3af0e866d93ec3d81fe2d46b75469f673d03054911918f9f2e7623fd",
		),
		(
			"darwin",
			"arm64",
			"b25a51b25b06b80e594916ed7eea9011db3847f10cd12e1c9bf7010084961fb8",
		),
	],
};

impl Tool {
	/// The tool named `program` on a command line, if `rivet byoc` downloads it.
	pub fn from_program(program: &str) -> Option<Self> {
		TOOLS.into_iter().find(|tool| tool.binary() == program)
	}

	/// The name of its binary.
	pub fn binary(self) -> &'static str {
		match self {
			Tool::Terraform => "terraform",
			Tool::Helm => "helm",
			Tool::Kubectl => "kubectl",
		}
	}

	/// The environment variable that, when set, names a binary to run instead of the pinned one.
	pub fn override_var(self) -> &'static str {
		match self {
			Tool::Terraform => "RIVET_BYOC_TERRAFORM",
			Tool::Helm => "RIVET_BYOC_HELM",
			Tool::Kubectl => "RIVET_BYOC_KUBECTL",
		}
	}

	/// The arguments that make it print its version.
	fn version_args(self) -> &'static [&'static str] {
		match self {
			Tool::Terraform => &["version"],
			Tool::Helm => &["version", "--short"],
			Tool::Kubectl => &["version", "--client"],
		}
	}

	/// Its name in messages.
	pub fn display_name(self) -> &'static str {
		match self {
			Tool::Terraform => "Terraform",
			Tool::Helm => "Helm",
			Tool::Kubectl => "kubectl",
		}
	}

	pub fn pin(self) -> &'static Pin {
		match self {
			Tool::Terraform => &TERRAFORM,
			Tool::Helm => &HELM,
			Tool::Kubectl => &KUBECTL,
		}
	}

	/// The pinned SHA-256 of its download for `os` and `arch`.
	pub fn checksum(self, os: &str, arch: &str) -> Option<&'static str> {
		self.pin()
			.checksums
			.iter()
			.find(|(pinned_os, pinned_arch, _)| *pinned_os == os && *pinned_arch == arch)
			.map(|(_, _, checksum)| *checksum)
	}

	/// Where its pinned version downloads from for `os` and `arch`.
	pub fn url(self, os: &str, arch: &str) -> String {
		let version = self.pin().version;
		match self {
			Tool::Terraform => format!(
				"https://releases.hashicorp.com/terraform/{version}/terraform_{version}_{os}_{arch}.zip"
			),
			Tool::Helm => format!("https://get.helm.sh/helm-v{version}-{os}-{arch}.tar.gz"),
			Tool::Kubectl => {
				format!("https://dl.k8s.io/release/v{version}/bin/{os}/{arch}/kubectl")
			}
		}
	}

	/// Where its pinned version is installed under the tools folder `root`.
	pub fn installed_path(self, root: &Path) -> PathBuf {
		root.join(self.binary())
			.join(self.pin().version)
			.join(self.binary())
	}

	/// The path of the binary inside its download for `os` and `arch`, or `None` when the
	/// download is the binary itself.
	fn archive_entry(self, os: &str, arch: &str) -> Option<String> {
		match self {
			Tool::Terraform => Some("terraform".to_owned()),
			Tool::Helm => Some(format!("{os}-{arch}/helm")),
			Tool::Kubectl => None,
		}
	}
}

/// This machine's OS and architecture as the tools' downloads name them.
pub fn platform() -> Result<(&'static str, &'static str)> {
	platform_of(std::env::consts::OS, std::env::consts::ARCH)
}

/// [`platform`] for Rust's names of an OS and architecture.
pub fn platform_of(os: &str, arch: &str) -> Result<(&'static str, &'static str)> {
	let os = match os {
		"linux" => "linux",
		"macos" => "darwin",
		other => bail!("rivet byoc runs on Linux and macOS, not {other}"),
	};
	let arch = match arch {
		"x86_64" => "amd64",
		"aarch64" => "arm64",
		other => bail!("rivet byoc runs on x86-64 and ARM64 machines, not {other}"),
	};
	Ok((os, arch))
}

/// The folder tools are installed in: `~/.rivet/tools`.
pub fn tools_root() -> Result<PathBuf> {
	Ok(dirs::home_dir()
		.context("could not find your home folder")?
		.join(".rivet")
		.join("tools"))
}

/// One install at a time in this process, so tools run side by side (as doctor does) download
/// once. Other processes are handled by the rename in [`install`].
static INSTALLING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The path of `tool`'s pinned binary, downloading and verifying it first if this is its first
/// use, or the binary its override variable names. Every run of Terraform, Helm or kubectl by
/// `rivet byoc` goes through here.
pub async fn path(tool: Tool) -> Result<PathBuf> {
	if let Some(binary) = override_path(tool, std::env::var_os(tool.override_var()))? {
		warn_unless_pinned(tool, &binary).await;
		return Ok(binary);
	}
	let root = tools_root()?;
	let installed = tool.installed_path(&root);
	if installed.is_file() {
		return Ok(installed);
	}
	let (os, arch) = platform()?;
	let checksum = tool
		.checksum(os, arch)
		.with_context(|| format!("no pinned {} for {os} {arch}", tool.display_name()))?;
	let client = reqwest::Client::builder()
		.https_only(true)
		.connect_timeout(std::time::Duration::from_secs(30))
		// A download that stalls fails instead of hanging; a slow one still finishes.
		.read_timeout(std::time::Duration::from_secs(60))
		.build()
		.context("set up downloads")?;
	let _installing = INSTALLING.lock().await;
	if installed.is_file() {
		return Ok(installed);
	}
	let name = format!("{} {}", tool.display_name(), tool.pin().version);
	// Under a running step the download shows as a ✔ line above its spinner; on its own it gets
	// a spinner of its own.
	let own = (!crate::progress::spinner_active())
		.then(|| crate::progress::Spinner::start(format!("Downloading {name}")));
	let binary = install(
		&client,
		&root,
		tool,
		os,
		arch,
		&tool.url(os, arch),
		checksum,
	)
	.await?;
	match own {
		Some(spinner) => spinner.finish(&format!("Downloaded {name}")),
		None => crate::progress::println_done(&format!("Downloaded {name}")),
	}
	Ok(binary)
}

/// Downloads every tool not installed yet, so a later call bounded by a time limit (as doctor's
/// are) never includes a first download.
pub async fn install_all() -> Result<()> {
	for tool in TOOLS {
		path(tool).await?;
	}
	Ok(())
}

/// The binary `value`, the value of `tool`'s override variable, names, or `None` when it is unset
/// or empty. A relative path is taken from the current folder. Its file name does not matter:
/// Terraform's helpers reach it through a link named as the tool is (see [`link_dir`]).
pub fn override_path(tool: Tool, value: Option<std::ffi::OsString>) -> Result<Option<PathBuf>> {
	let Some(value) = value.filter(|value| !value.is_empty()) else {
		return Ok(None);
	};
	let var = tool.override_var();
	let binary = std::path::absolute(&value)
		.with_context(|| format!("{var} is set to {}", Path::new(&value).display()))?;
	if !binary.is_file() {
		bail!(
			"{var} is set to {}, which is not a file. Point it at a {} binary, or unset it to use the one rivet byoc downloads",
			binary.display(),
			tool.display_name()
		);
	}
	Ok(Some(binary))
}

/// The tools whose override has been checked in this process, so the warning shows once.
static OVERRIDES_CHECKED: std::sync::Mutex<Vec<Tool>> = std::sync::Mutex::new(Vec::new());

/// Prints a one-line warning, once per process, when the override `binary` for `tool` is not the
/// pinned version or its version cannot be told.
async fn warn_unless_pinned(tool: Tool, binary: &Path) {
	{
		let mut checked = OVERRIDES_CHECKED
			.lock()
			.unwrap_or_else(|poisoned| poisoned.into_inner());
		if checked.contains(&tool) {
			return;
		}
		checked.push(tool);
	}
	let output = tokio::process::Command::new(binary)
		.args(tool.version_args())
		// Terraform otherwise asks HashiCorp whether it is up to date.
		.env("CHECKPOINT_DISABLE", "1")
		.stdin(std::process::Stdio::null())
		.output()
		.await;
	let version = output
		.ok()
		.filter(|output| output.status.success())
		.and_then(|output| version_in(&String::from_utf8_lossy(&output.stdout)));
	if let Some(warning) = override_warning(tool, binary, version.as_deref()) {
		crate::progress::println_above(&warning);
	}
}

/// The warning for running `binary`, of version `version` (`None` when it could not be told),
/// in place of `tool`'s pinned version, or `None` when it is the pinned version.
pub fn override_warning(tool: Tool, binary: &Path, version: Option<&str>) -> Option<String> {
	let (var, name, pinned) = (tool.override_var(), tool.display_name(), tool.pin().version);
	match version {
		Some(version) if version == pinned => None,
		Some(version) => Some(format!(
			"warning: {var} runs {name} {version} from {}; rivet byoc is tested with {pinned}",
			binary.display()
		)),
		None => Some(format!(
			"warning: {var} runs {}, whose version could not be told; rivet byoc is tested with {name} {pinned}",
			binary.display()
		)),
	}
}

/// The first `1.2.3` style version in a tool's version output, without a leading `v` or a
/// `+build` / `-pre` suffix: `Terraform v1.17.3`, `v3.22.2+g1a2b3c`, `Client Version: v1.35.11`.
pub fn version_in(text: &str) -> Option<String> {
	text.split(|c: char| c.is_whitespace() || c == '"' || c == ',')
		.map(|word| word.strip_prefix('v').unwrap_or(word))
		.map(|word| word.split(['+', '-']).next().unwrap_or(word))
		.find(|word| {
			let parts: Vec<&str> = word.split('.').collect();
			parts.len() == 3
				&& parts
					.iter()
					.all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
		})
		.map(str::to_owned)
}

/// What `rivet byoc --help` says about the tools. The pinned versions and override variables are
/// in the docs.
pub fn help() -> String {
	"Downloads its own Terraform, Helm, and kubectl into ~/.rivet/tools on first use".to_string()
}

/// Installs `tool` for `os` and `arch` under `root` from `url`, refusing a download whose SHA-256
/// is not `checksum`, and returns its path. An install already in place is used as is.
pub async fn install(
	client: &reqwest::Client,
	root: &Path,
	tool: Tool,
	os: &str,
	arch: &str,
	url: &str,
	checksum: &str,
) -> Result<PathBuf> {
	let installed = tool.installed_path(root);
	if installed.is_file() {
		return Ok(installed);
	}
	let version_dir = installed
		.parent()
		.context("tool path has no folder")?
		.to_path_buf();
	let tool_dir = version_dir
		.parent()
		.context("tool path has no folder")?
		.to_path_buf();
	std::fs::create_dir_all(&tool_dir).with_context(|| format!("create {}", tool_dir.display()))?;
	remove_leftovers(&tool_dir, LEFTOVER_AGE);
	// In the same folder as the final place, so the rename into place cannot cross filesystems.
	// Removed when dropped, whatever happens below.
	let staging = tempfile::Builder::new()
		.prefix(".download-")
		.tempdir_in(&tool_dir)
		.with_context(|| format!("create a temporary folder in {}", tool_dir.display()))?;
	let download = staging.path().join("download");
	let name = tool.display_name();

	let digest = fetch(client, url, &download)
		.await
		.with_context(|| format!("could not download {name} from {url}"))?;
	if !digest.eq_ignore_ascii_case(checksum) {
		bail!(
			"the {name} download from {url} is not the file Rivet expects (its checksum does not match), so it was not used. Try again; if this keeps happening, your network may be changing downloads"
		);
	}

	let unpacked = staging.path().join("unpacked");
	std::fs::create_dir(&unpacked).with_context(|| format!("create {}", unpacked.display()))?;
	let binary = unpacked.join(tool.binary());
	match tool.archive_entry(os, arch) {
		None => std::fs::rename(&download, &binary)
			.with_context(|| format!("move {name} into {}", unpacked.display()))?,
		Some(entry) => {
			let (archive, out) = (download.clone(), binary.clone());
			tokio::task::spawn_blocking(move || extract(tool, &archive, &entry, &out))
				.await
				.context("unpack task failed")?
				.with_context(|| format!("unpack the {name} download"))?;
		}
	}
	make_executable(&binary)?;

	match std::fs::rename(&unpacked, &version_dir) {
		Ok(()) => {}
		// Another rivet byoc installed it first: use that one.
		Err(_) if installed.is_file() => {}
		// A folder left without its binary, such as one a user emptied: moved aside under a name
		// of its own, never deleted in place, so two runs repairing it at once cannot delete the
		// copy the other just put there.
		Err(_) => {
			let aside = staging.path().join("broken");
			match std::fs::rename(&version_dir, &aside) {
				Ok(()) => {}
				// Another run moved it aside first.
				Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
				Err(_) if installed.is_file() => {}
				Err(error) => {
					return Err(error).with_context(|| {
						format!("move the broken {} aside", version_dir.display())
					});
				}
			}
			match std::fs::rename(&unpacked, &version_dir) {
				Ok(()) => {}
				// Another run put its copy in place meanwhile: use that one.
				Err(_) if installed.is_file() => {}
				Err(error) => {
					return Err(error)
						.with_context(|| format!("move {name} into {}", version_dir.display()));
				}
			}
		}
	}
	tracing::debug!(tool = name, path = %installed.display(), "installed tool");
	Ok(installed)
}

/// How old a temporary download folder must be before an install removes it as left over.
pub const LEFTOVER_AGE: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// Removes the temporary folders (`.download-*`) in the tool folder `tool_dir` older than `age`:
/// ones a run stopped part way left behind. Younger ones may be another run's, still in use.
/// Best effort: what cannot be removed stays for a later install.
pub fn remove_leftovers(tool_dir: &Path, age: std::time::Duration) {
	let Ok(entries) = std::fs::read_dir(tool_dir) else {
		return;
	};
	for entry in entries.flatten() {
		let leftover = entry
			.file_name()
			.to_str()
			.is_some_and(|name| name.starts_with(".download-"));
		let old = entry
			.metadata()
			.and_then(|metadata| metadata.modified())
			.ok()
			.and_then(|modified| modified.elapsed().ok())
			.is_some_and(|elapsed| elapsed >= age);
		if leftover && old {
			let _ = std::fs::remove_dir_all(entry.path());
		}
	}
}

/// The largest download accepted. The pinned tools are well under it; anything larger is not one.
pub const MAX_DOWNLOAD_BYTES: u64 = 256 * 1024 * 1024;

/// Downloads `url` into the file `to` and returns the hex SHA-256 of what was downloaded. Stops
/// past [`MAX_DOWNLOAD_BYTES`].
async fn fetch(client: &reqwest::Client, url: &str, to: &Path) -> Result<String> {
	let mut response = client
		.get(url)
		.send()
		.await
		.context("check your internet connection")?
		.error_for_status()?;
	let too_large = || {
		anyhow::anyhow!(
			"the download is larger than {} MB, so it is not the file Rivet expects",
			MAX_DOWNLOAD_BYTES / 1024 / 1024
		)
	};
	if response
		.content_length()
		.is_some_and(|length| length > MAX_DOWNLOAD_BYTES)
	{
		return Err(too_large());
	}
	let mut file = std::fs::File::create(to).with_context(|| format!("create {}", to.display()))?;
	let mut hasher = Sha256::new();
	let mut received: u64 = 0;
	while let Some(chunk) = response
		.chunk()
		.await
		.context("the download stopped part way")?
	{
		received += chunk.len() as u64;
		if received > MAX_DOWNLOAD_BYTES {
			return Err(too_large());
		}
		hasher.update(&chunk);
		file.write_all(&chunk)
			.with_context(|| format!("write {}", to.display()))?;
	}
	file.sync_all()
		.with_context(|| format!("write {}", to.display()))?;
	Ok(hex::encode(hasher.finalize()))
}

/// Copies the file `entry` out of the downloaded archive `archive` (a zip for Terraform, a
/// gzipped tar for Helm) to `out`. Only that entry is read, so no other path in the archive is
/// ever written.
fn extract(tool: Tool, archive: &Path, entry: &str, out: &Path) -> Result<()> {
	let file =
		std::fs::File::open(archive).with_context(|| format!("open {}", archive.display()))?;
	let mut target =
		std::fs::File::create(out).with_context(|| format!("create {}", out.display()))?;
	if tool == Tool::Terraform {
		let mut zip = zip::ZipArchive::new(file).context("the download is not a zip file")?;
		let mut found = zip
			.by_name(entry)
			.with_context(|| format!("the download has no {entry}"))?;
		std::io::copy(&mut found, &mut target).with_context(|| format!("unpack {entry}"))?;
	} else {
		let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(file));
		let mut copied = false;
		for item in tar.entries().context("the download is not a tar.gz file")? {
			let mut item = item.context("read the download")?;
			if item.path().context("read the download")?.as_ref() == Path::new(entry) {
				std::io::copy(&mut item, &mut target).with_context(|| format!("unpack {entry}"))?;
				copied = true;
				break;
			}
		}
		if !copied {
			bail!("the download has no {entry}");
		}
	}
	target
		.sync_all()
		.with_context(|| format!("write {}", out.display()))?;
	Ok(())
}

#[cfg(unix)]
fn make_executable(path: &Path) -> Result<()> {
	use std::os::unix::fs::PermissionsExt;
	std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
		.with_context(|| format!("make {} executable", path.display()))
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) -> Result<()> {
	Ok(())
}

/// A command for `program`. Terraform, Helm and kubectl are the pinned binaries from [`path`];
/// Terraform also gets [`link_dir`] first on its PATH, for the kit's helpers that run Helm and
/// kubectl. Any other program is looked up on PATH as usual; `docker` uses the run's private
/// Docker config while one is active (see [`super::docker`]).
pub async fn command(program: &str) -> Result<tokio::process::Command> {
	let Some(tool) = Tool::from_program(program) else {
		let mut command = tokio::process::Command::new(program);
		if program == "docker"
			&& let Some(config) = super::docker::active()
		{
			command.env("DOCKER_CONFIG", config);
		}
		return Ok(command);
	};
	let binary = path(tool).await?;
	let mut command = tokio::process::Command::new(&binary);
	if tool == Tool::Terraform {
		let mut binaries = Vec::new();
		for each in TOOLS {
			binaries.push((each, path(each).await?));
		}
		let links = link_dir(&tools_root()?, &binaries)?;
		command.env("PATH", search_path(&[links], std::env::var_os("PATH"))?);
	}
	Ok(command)
}

/// A folder holding only links named `terraform`, `helm` and `kubectl` to `binaries`, for the
/// front of Terraform's PATH: the kit's helpers then run exactly these, and nothing else from an
/// override binary's own folder. Kept under `root` in `bin/<hash of the binaries' paths>`, so
/// every run choosing the same binaries shares it; each link is put in place atomically.
pub fn link_dir(root: &Path, binaries: &[(Tool, PathBuf)]) -> Result<PathBuf> {
	let mut hasher = Sha256::new();
	for (tool, binary) in binaries {
		hasher.update(tool.binary().as_bytes());
		hasher.update([0]);
		hasher.update(binary.as_os_str().as_encoded_bytes());
		hasher.update([0]);
	}
	let digest = hex::encode(hasher.finalize());
	let dir = root.join("bin").join(&digest[..16]);
	std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
	for (tool, binary) in binaries {
		let link = dir.join(tool.binary());
		if std::fs::read_link(&link).is_ok_and(|target| target == *binary) {
			continue;
		}
		let staging = tempfile::Builder::new()
			.prefix(".link-")
			.tempdir_in(&dir)
			.with_context(|| format!("create a temporary folder in {}", dir.display()))?;
		let staged = staging.path().join(tool.binary());
		symlink(binary, &staged)
			.with_context(|| format!("link {} to {}", staged.display(), binary.display()))?;
		std::fs::rename(&staged, &link)
			.with_context(|| format!("link {} to {}", link.display(), binary.display()))?;
	}
	Ok(dir)
}

#[cfg(unix)]
fn symlink(target: &Path, link: &Path) -> std::io::Result<()> {
	std::os::unix::fs::symlink(target, link)
}

#[cfg(not(unix))]
fn symlink(_target: &Path, _link: &Path) -> std::io::Result<()> {
	Err(std::io::Error::other(
		"rivet byoc runs on Linux and macOS only",
	))
}

/// The PATH `dirs` first, then `existing`.
pub fn search_path(
	dirs: &[PathBuf],
	existing: Option<std::ffi::OsString>,
) -> Result<std::ffi::OsString> {
	let mut all: Vec<PathBuf> = dirs.to_vec();
	if let Some(existing) = existing {
		all.extend(std::env::split_paths(&existing));
	}
	std::env::join_paths(all).context("a tool folder's path has a character PATH cannot hold")
}
