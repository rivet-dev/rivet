//! A private Docker config for signing in to the cluster's own app registry, so the short-lived
//! ECR or Artifact Registry login never lands in the user's `~/.docker/config.json` (or their
//! keychain). While a [`TempConfig`] is alive, every `docker` run of this process gets
//! `DOCKER_CONFIG` pointing at it (see [`super::tools::command`]); dropping it deletes the folder
//! and the login with it. A push to the user's own `--registry` keeps their normal config, as they
//! signed in to it themselves.
//!
//! The private config keeps what docker needs from the user's: their Docker context (Docker
//! Desktop and remote daemons are reached through it), their CLI plugins (`buildx` is found in
//! `$DOCKER_CONFIG/cli-plugins`, then in the system plugin folders docker always searches), the
//! extra plugin folders Docker Desktop names, proxies for builds, and the credential helpers and
//! saved logins of other registries, for private base images. It never takes the credential
//! store (`credsStore`), where `docker login` would save the cluster's login: the registries
//! signed in to through it get it as their credential helper instead.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result};
use serde_json::{Map, Value};

/// The private config folder in use, if any.
static ACTIVE: Mutex<Option<PathBuf>> = Mutex::new(None);

/// What of the user's Docker config the private config keeps as it is.
const KEPT_SETTINGS: &[&str] = &["currentContext", "cliPluginsExtraDirs", "proxies"];

/// The user's Docker folders the private config links to, read only: CLI plugins and contexts.
const LINKED_FOLDERS: &[&str] = &["cli-plugins", "contexts"];

/// A private Docker config folder (mode 700) that every `docker` run of this process uses until
/// it is dropped, which deletes it.
pub struct TempConfig {
	dir: tempfile::TempDir,
}

impl TempConfig {
	/// Creates the private config for signing in to the registry `host`, from the user's Docker
	/// folder, and makes it the one docker runs use.
	pub fn activate(host: &str) -> Result<Self> {
		let dir = super::work::private_dir("rivet-docker-")?;
		prepare(dir.path(), user_dir().as_deref(), host)?;
		*ACTIVE
			.lock()
			.unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(dir.path().to_owned());
		Ok(Self { dir })
	}
}

impl Drop for TempConfig {
	fn drop(&mut self) {
		let mut active = ACTIVE
			.lock()
			.unwrap_or_else(|poisoned| poisoned.into_inner());
		if active.as_deref() == Some(self.dir.path()) {
			*active = None;
		}
		// The folder itself is deleted when `dir` drops.
	}
}

/// The private config folder docker runs use now, if any.
pub fn active() -> Option<PathBuf> {
	ACTIVE
		.lock()
		.unwrap_or_else(|poisoned| poisoned.into_inner())
		.clone()
}

/// Deletes the private config folder in use now, for an exit that skips destructors, such as
/// stopping on Ctrl+C.
pub fn remove_active() {
	let taken = ACTIVE
		.lock()
		.unwrap_or_else(|poisoned| poisoned.into_inner())
		.take();
	if let Some(path) = taken {
		let _ = std::fs::remove_dir_all(path);
	}
}

/// The user's Docker folder: `DOCKER_CONFIG`, else `~/.docker`.
pub fn user_dir() -> Option<PathBuf> {
	user_dir_from(
		std::env::var_os("DOCKER_CONFIG"),
		dirs::home_dir().as_deref(),
	)
}

/// The user's Docker folder from the `DOCKER_CONFIG` variable `variable` and the home folder.
pub fn user_dir_from(variable: Option<std::ffi::OsString>, home: Option<&Path>) -> Option<PathBuf> {
	match variable {
		Some(value) if !value.is_empty() => Some(PathBuf::from(value)),
		_ => home.map(|home| home.join(".docker")),
	}
}

/// The private config for signing in to the registry `host`, from the user's config `user`: the
/// settings in [`KEPT_SETTINGS`], and the credential helpers and saved logins of other registries;
/// a registry whose login is in the credential store reads it through that store as its helper.
/// Never the credential store itself. The registry gets an empty login, so the config holds a login and
/// docker does not pick a default credential store (such as the macOS keychain) for it:
/// `docker login` then saves the login in this file.
pub fn config_json(user: &Value, host: &str) -> Value {
	let mut config = Map::new();
	for key in KEPT_SETTINGS {
		if let Some(value) = user.get(*key) {
			config.insert((*key).to_owned(), value.clone());
		}
	}
	let others = |key: &str| -> Map<String, Value> {
		user.get(key)
			.and_then(Value::as_object)
			.map(|entries| {
				entries
					.iter()
					.filter(|(registry, _)| !same_registry(registry, host))
					.map(|(registry, value)| (registry.clone(), value.clone()))
					.collect()
			})
			.unwrap_or_default()
	};
	let mut helpers = others("credHelpers");
	let auths = others("auths");
	// With a credential store (Docker Desktop's `desktop`, `osxkeychain`), `auths` only names the
	// registries the user signed in to; their logins are in the store. Each of them reads its
	// login from that store through a credential helper, so the store itself never becomes the
	// default where `docker login` would save the cluster's login.
	if let Some(store) = user
		.get("credsStore")
		.and_then(Value::as_str)
		.filter(|store| !store.is_empty())
	{
		for registry in auths.keys() {
			helpers
				.entry(registry.clone())
				.or_insert_with(|| Value::String(store.to_owned()));
		}
	}
	if !helpers.is_empty() {
		config.insert("credHelpers".to_owned(), Value::Object(helpers));
	}
	let mut auths = auths;
	auths.insert(host.to_owned(), Value::Object(Map::new()));
	config.insert("auths".to_owned(), Value::Object(auths));
	Value::Object(config)
}

/// Whether a registry key of a Docker config, such as `https://host/v1/` or `host`, names `host`.
fn same_registry(key: &str, host: &str) -> bool {
	let key = key
		.strip_prefix("https://")
		.or_else(|| key.strip_prefix("http://"))
		.unwrap_or(key);
	key.split('/').next() == Some(host)
}

/// Fills the private config folder `dir` for signing in to `host`: its `config.json` (mode 600)
/// from the user's Docker folder `user` (see [`config_json`]), and links to the user's CLI plugins
/// and contexts when they have them.
pub fn prepare(dir: &Path, user: Option<&Path>, host: &str) -> Result<()> {
	let settings = user
		.map(|user| user.join("config.json"))
		.and_then(|path| std::fs::read_to_string(path).ok())
		.and_then(|text| serde_json::from_str::<Value>(&text).ok())
		.unwrap_or(Value::Null);
	let path = dir.join("config.json");
	let text = serde_json::to_string_pretty(&config_json(&settings, host))?;
	let mut options = std::fs::OpenOptions::new();
	options.write(true).create_new(true);
	#[cfg(unix)]
	{
		use std::os::unix::fs::OpenOptionsExt;
		options.mode(0o600);
	}
	let mut file = options
		.open(&path)
		.with_context(|| format!("create {}", path.display()))?;
	std::io::Write::write_all(&mut file, text.as_bytes())
		.with_context(|| format!("write {}", path.display()))?;
	if let Some(user) = user {
		for name in LINKED_FOLDERS {
			let target = user.join(name);
			if target.is_dir() {
				link(&target, &dir.join(name))
					.with_context(|| format!("link {}", target.display()))?;
			}
		}
	}
	Ok(())
}

#[cfg(unix)]
fn link(target: &Path, link: &Path) -> std::io::Result<()> {
	std::os::unix::fs::symlink(target, link)
}

#[cfg(not(unix))]
fn link(_target: &Path, _link: &Path) -> std::io::Result<()> {
	Ok(())
}
