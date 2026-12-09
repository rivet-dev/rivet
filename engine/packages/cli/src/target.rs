use std::{
	fs,
	io::Write,
	path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use clap::Args;
use reqwest::Method;
use serde::{Deserialize, Serialize};

use crate::{
	DEFAULT_CLOUD_API,
	auth::{
		Auth, AuthSource, github_actions_token, has_explicit_token, in_github_actions, resolve_auth,
	},
	cloud::{CloudClient, TokenInspectResponse},
	terminal::is_interactive,
	util::encode,
};

const LINK_DIR: &str = ".rivet";
const LINK_FILE: &str = "project.json";

#[derive(Args)]
pub struct CloudArgs {
	/// Rivet Cloud API token. Overrides `rivet login`; intended for CI.
	#[arg(long)]
	pub token: Option<String>,
	/// Project name. Defaults to the token's project, then the linked project.
	#[arg(long, env = "RIVET_PROJECT")]
	pub project: Option<String>,
	/// Organization slug. Defaults to the token's organization, then the linked
	/// project's organization. With a cluster, names the organization the
	/// cluster belongs to.
	#[arg(long, env = "RIVET_ORG")]
	pub org: Option<String>,
	/// Cluster name. Selects a cluster instead of a project.
	#[arg(long, env = "RIVET_CLUSTER", conflicts_with = "project")]
	pub cluster: Option<String>,
	/// Cloud API endpoint.
	#[arg(long, default_value = DEFAULT_CLOUD_API)]
	pub cloud_api: String,
}

pub enum Target {
	Project(ProjectTarget),
	Cluster(ClusterTarget),
}

pub struct ProjectTarget {
	pub org: String,
	pub project: String,
}

pub struct ClusterTarget {
	pub cluster: String,
	/// The organization the cluster belongs to, when one was named.
	pub org: Option<String>,
}

struct GitHubActionsCluster {
	org: String,
	cluster: String,
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
pub enum Link {
	Cluster {
		cluster: String,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		org: Option<String>,
	},
	Project {
		org: String,
		project: String,
	},
}

impl CloudArgs {
	pub async fn connect(&self) -> Result<(CloudClient, Auth, Target)> {
		if let Some(connected) = self.connect_github_actions().await? {
			return Ok(connected);
		}

		let auth = resolve_auth(self.token.as_deref(), &self.cloud_api).await?;
		let cloud = CloudClient::new(&self.cloud_api, auth.token.clone())?
			.with_login_refresh(&auth, &self.cloud_api);
		let target = self.resolve_target(&cloud, &auth).await?;
		let cloud = match &target {
			Target::Cluster(cluster) => cloud.with_organization(cluster.org.clone()),
			Target::Project(_) => cloud,
		};
		Ok((cloud, auth, target))
	}

	/// Connects for a command that only works on a cluster, taken from
	/// `--cluster` or a linked cluster. Unlike `connect`, it never inspects a
	/// token, prompts for a project or offers to link the directory.
	pub async fn connect_cluster(&self) -> Result<(CloudClient, ClusterTarget)> {
		let target = self.cluster_target()?;
		let auth = resolve_auth(self.token.as_deref(), &self.cloud_api).await?;
		let cloud = CloudClient::new(&self.cloud_api, auth.token.clone())?
			.with_login_refresh(&auth, &self.cloud_api)
			.with_organization(target.org.clone());
		Ok((cloud, target))
	}

	/// The cluster from `--cluster`, else from a linked cluster unless
	/// `--project` names a project.
	fn cluster_target(&self) -> Result<ClusterTarget> {
		if let Some(cluster) = &self.cluster {
			return Ok(ClusterTarget {
				cluster: cluster.clone(),
				org: self.org.clone(),
			});
		}
		if self.project.is_none()
			&& let Some((Link::Cluster { cluster, org }, _)) = find_link()?
		{
			return Ok(ClusterTarget {
				cluster,
				org: self.org.clone().or(org),
			});
		}
		bail!("no cluster selected; pass --cluster or run `rivet link --cluster <name>`")
	}

	pub async fn connect_project(&self) -> Result<(CloudClient, Auth, ProjectTarget)> {
		let (cloud, auth, target) = self.connect().await?;
		match target {
			Target::Project(project) => Ok((cloud, auth, project)),
			Target::Cluster(ClusterTarget { cluster, .. }) => bail!(
				"this command does not support clusters, but cluster {cluster} is selected; pass --org and --project to target a project"
			),
		}
	}

	/// Connects with a GitHub Actions OIDC token exchanged for a cluster
	/// credential, when the job may request one, no token was given and a
	/// cluster is selected.
	pub async fn connect_github_actions(&self) -> Result<Option<(CloudClient, Auth, Target)>> {
		let Some(target) = self.github_actions_cluster()? else {
			return Ok(None);
		};
		let token = github_actions_token(&self.cloud_api, &target.org, &target.cluster).await?;
		let auth = Auth {
			token: token.clone(),
			source: AuthSource::GitHubActions,
			user: None,
		};
		let cloud = CloudClient::new(&self.cloud_api, token)?
			.with_github_actions_refresh(&self.cloud_api, &target.org, &target.cluster)
			.with_organization(Some(target.org.clone()));
		let target = Target::Cluster(ClusterTarget {
			cluster: target.cluster,
			org: Some(target.org),
		});
		Ok(Some((cloud, auth, target)))
	}

	fn github_actions_cluster(&self) -> Result<Option<GitHubActionsCluster>> {
		if has_explicit_token(self.token.as_deref()) || !in_github_actions() {
			return Ok(None);
		}
		let (cluster, linked_org) = match (&self.cluster, find_link()?) {
			(Some(cluster), _) => (cluster.clone(), None),
			(None, Some((Link::Cluster { cluster, org }, _))) if self.project.is_none() => {
				(cluster, org)
			}
			_ => return Ok(None),
		};
		let org = self.org.clone().or(linked_org).with_context(|| {
			format!("pass --org or set RIVET_ORG to reach cluster {cluster} from GitHub Actions")
		})?;
		Ok(Some(GitHubActionsCluster { org, cluster }))
	}

	async fn resolve_target(&self, cloud: &CloudClient, auth: &Auth) -> Result<Target> {
		if let Some(cluster) = &self.cluster {
			return Ok(Target::Cluster(ClusterTarget {
				cluster: cluster.clone(),
				org: self.org.clone(),
			}));
		}
		if let (Some(org), Some(project)) = (&self.org, &self.project) {
			return Ok(Target::Project(ProjectTarget {
				org: org.clone(),
				project: project.clone(),
			}));
		}

		let link = find_link()?.map(|(link, _)| link);

		// A cluster has no project for a token to name, so a linked cluster
		// applies under any credentials.
		if self.project.is_none()
			&& let Some(Link::Cluster { cluster, org }) = &link
		{
			return Ok(Target::Cluster(ClusterTarget {
				cluster: cluster.clone(),
				org: self.org.clone().or_else(|| org.clone()),
			}));
		}

		// A Cloud API token is bound to one project, so it decides the target
		// before any linked directory.
		if !auth.is_login() {
			tracing::info!("inspecting Rivet Cloud token");
			let inspect: TokenInspectResponse = cloud
				.request(Method::GET, "/tokens/api/inspect", None)
				.await?
				.context("token inspect returned no body")?;
			return Ok(Target::Project(ProjectTarget {
				org: self.org.clone().unwrap_or(inspect.organization),
				project: self.project.clone().unwrap_or(inspect.project),
			}));
		}

		match link {
			Some(Link::Project { org, project }) => {
				return Ok(Target::Project(ProjectTarget {
					org: self.org.clone().unwrap_or(org),
					project: self.project.clone().unwrap_or(project),
				}));
			}
			Some(Link::Cluster { .. }) | None => {}
		}

		if !is_interactive() {
			bail!(
				"no project selected; run `rivet link` in this directory or pass --org and --project"
			);
		}
		let target = pick_target(cloud, self.org.as_deref(), self.project.as_deref()).await?;
		if confirm("link this directory to the selected project?")? {
			let path = write_link(&Link::Project {
				org: target.org.clone(),
				project: target.project.clone(),
			})?;
			eprintln!("linked {}", path.display());
		}
		Ok(Target::Project(target))
	}
}

#[derive(Deserialize)]
struct OrganizationsResponse {
	organizations: Vec<Organization>,
}

#[derive(Deserialize)]
struct Organization {
	name: String,
	slug: String,
}

#[derive(Deserialize)]
struct ProjectsResponse {
	projects: Vec<Project>,
	pagination: Option<Pagination>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Project {
	name: String,
	display_name: Option<String>,
}

#[derive(Deserialize)]
struct Pagination {
	cursor: Option<String>,
}

/// Prompts for one of the signed-in user's organizations and returns its slug.
pub async fn pick_org(cloud: &CloudClient) -> Result<String> {
	let response: OrganizationsResponse = cloud
		.request_ok(Method::GET, "/oauth/organizations", None)
		.await?
		.context("organization list returned no body")?;
	let mut organizations = response.organizations;
	if organizations.is_empty() {
		bail!("your account has no organizations; create one in the dashboard first");
	}
	let labels: Vec<String> = organizations
		.iter()
		.map(|org| format!("{} ({})", org.name, org.slug))
		.collect();
	let index = choose("Select an organization", &labels)?;
	Ok(organizations.swap_remove(index).slug)
}

/// Prompts for the organization and project the caller did not already pass.
pub async fn pick_target(
	cloud: &CloudClient,
	org: Option<&str>,
	project: Option<&str>,
) -> Result<ProjectTarget> {
	let org = match org {
		Some(org) => org.to_string(),
		None => pick_org(cloud).await?,
	};

	let project = match project {
		Some(project) => project.to_string(),
		None => {
			let mut projects = list_projects(cloud, &org).await?;
			if projects.is_empty() {
				bail!("organization {org} has no projects; create one in the dashboard first");
			}
			let labels: Vec<String> = projects
				.iter()
				.map(|project| match &project.display_name {
					Some(display) if display != &project.name => {
						format!("{display} ({})", project.name)
					}
					_ => project.name.clone(),
				})
				.collect();
			let index = choose("Select a project", &labels)?;
			projects.swap_remove(index).name
		}
	};

	Ok(ProjectTarget { org, project })
}

async fn list_projects(cloud: &CloudClient, org: &str) -> Result<Vec<Project>> {
	let mut projects = Vec::new();
	let mut cursor: Option<String> = None;
	loop {
		let mut path = format!("/projects?org={}&limit=100", encode(org));
		if let Some(cursor) = &cursor {
			path.push_str(&format!("&cursor={}", encode(cursor)));
		}
		let response: ProjectsResponse = cloud
			.request_ok(Method::GET, &path, None)
			.await?
			.context("project list returned no body")?;
		projects.extend(response.projects);
		match response.pagination.and_then(|p| p.cursor) {
			Some(next) => cursor = Some(next),
			None => return Ok(projects),
		}
	}
}

/// Asks the user to pick one of `options` with the arrow keys and returns its index. A single
/// option is picked without asking.
pub fn choose(prompt: &str, options: &[String]) -> Result<usize> {
	if options.len() == 1 {
		eprintln!("{prompt}: {}", options[0]);
		return Ok(0);
	}
	let picked = inquire::Select::new(&format!("{prompt}:"), options.to_vec())
		.with_page_size(10)
		.raw_prompt();
	match picked {
		Ok(picked) => Ok(picked.index),
		Err(
			inquire::InquireError::OperationCanceled | inquire::InquireError::OperationInterrupted,
		) => cancelled(),
		Err(error) => Err(error).context("no selection made"),
	}
}

/// What a picker's text names when it is not one of the options.
#[derive(Debug, PartialEq, Eq)]
pub enum LinkText {
	/// Not a URL: filter text for the list.
	NotUrl,
	/// A URL without an `/orgs/<org>` path.
	Invalid,
	Link(DashboardLink),
}

/// The organization and cluster a Rivet dashboard URL points at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DashboardLink {
	pub org: String,
	pub cluster: Option<String>,
}

/// Reads the `/orgs/<org>/clusters/<cluster>` path of a Rivet dashboard URL on any host. Deeper
/// paths are ignored, and the cluster is optional.
pub fn parse_dashboard_link(text: &str) -> LinkText {
	let text = text.trim();
	if !text.contains("://") {
		return LinkText::NotUrl;
	}
	let Ok(url) = url::Url::parse(text) else {
		return LinkText::Invalid;
	};
	let segments: Vec<&str> = match url.path_segments() {
		Some(segments) => segments.filter(|segment| !segment.is_empty()).collect(),
		None => return LinkText::Invalid,
	};
	let Some(at) = segments.iter().position(|segment| *segment == "orgs") else {
		return LinkText::Invalid;
	};
	let Some(org) = segments.get(at + 1) else {
		return LinkText::Invalid;
	};
	let cluster = match (segments.get(at + 2), segments.get(at + 3)) {
		(Some(&"clusters"), Some(cluster)) => Some((*cluster).to_owned()),
		_ => None,
	};
	LinkText::Link(DashboardLink {
		org: (*org).to_owned(),
		cluster,
	})
}

/// What [`choose_or_link`] returns: a picked option or a pasted dashboard link.
pub enum Picked {
	Index(usize),
	Link(DashboardLink),
}

/// The error a picker shows for a URL that names no organization of the user's.
pub const INVALID_URL: &str = "Invalid URL";

/// The error a picker shows for a URL whose cluster the Cloud API does not have.
pub const CLUSTER_NOT_FOUND: &str = "Cluster not found";

/// [`choose`] that also takes a pasted Rivet dashboard URL, on the picker in [`crate::picker`].
/// `check` answers a pasted link with the summary to print or the error to show. Prints one
/// `✔ <summary_label>: <choice>` line once something is picked. `start` is the row highlighted
/// first.
pub fn choose_or_link<F>(
	prompt: &str,
	summary_label: &str,
	options: &[String],
	start: usize,
	check: F,
) -> Result<Picked>
where
	F: Fn(&DashboardLink) -> Result<String, String>,
{
	let (picked, summary) = match crate::picker::run(prompt, options, start, check)? {
		crate::picker::Outcome::Pick(index) => (Picked::Index(index), options[index].clone()),
		crate::picker::Outcome::Link(link, summary) => (Picked::Link(link), summary),
		crate::picker::Outcome::Cancel => cancelled(),
	};
	eprintln!("\x1b[32m✔\x1b[0m {summary_label}: {summary}");
	Ok(picked)
}

/// Esc or Ctrl+C in a picker before anything ran: stop quietly, as a Ctrl+C anywhere else does.
pub(crate) fn cancelled() -> ! {
	// The picker leaves the cursor on its help line; clear that line first.
	eprintln!("\r\x1b[2KNothing was changed.");
	std::process::exit(crate::terminal::INTERRUPTED_EXIT_CODE)
}

fn confirm(prompt: &str) -> Result<bool> {
	eprint!("{prompt} [Y/n] ");
	std::io::stderr().flush()?;
	let mut input = String::new();
	std::io::stdin().read_line(&mut input)?;
	let answer = input.trim().to_ascii_lowercase();
	Ok(answer.is_empty() || answer == "y" || answer == "yes")
}

/// The keys of `.rivet/project.json` that hold the `rivet link` target. Any other key, such as
/// `byoc`, belongs to someone else and survives linking and unlinking.
const LINK_KEYS: [&str; 3] = ["cluster", "org", "project"];

/// Finds the nearest `.rivet/project.json` with a link target, walking up from the current
/// directory. A file holding only other keys is skipped.
pub fn find_link() -> Result<Option<(Link, PathBuf)>> {
	find_link_in(&std::env::current_dir()?)
}

fn find_link_in(cwd: &Path) -> Result<Option<(Link, PathBuf)>> {
	for dir in cwd.ancestors() {
		let path = link_path(dir);
		if !path.is_file() {
			continue;
		}
		let object = read_project_file(&path)?;
		if !LINK_KEYS.iter().any(|key| object.contains_key(*key)) {
			continue;
		}
		let link = serde_json::from_value(serde_json::Value::Object(object))
			.with_context(|| format!("parse {}", path.display()))?;
		return Ok(Some((link, path)));
	}
	Ok(None)
}

/// Writes `link` as the link target of `.rivet/project.json` in the current directory, keeping
/// the file's other keys.
pub fn write_link(link: &Link) -> Result<PathBuf> {
	write_link_in(&std::env::current_dir()?, link)
}

fn write_link_in(dir: &Path, link: &Link) -> Result<PathBuf> {
	let path = link_path(dir);
	let mut object = if path.is_file() {
		read_project_file(&path)?
	} else {
		serde_json::Map::new()
	};
	for key in LINK_KEYS {
		object.remove(key);
	}
	match serde_json::to_value(link)? {
		serde_json::Value::Object(fields) => object.extend(fields),
		_ => bail!("a link is not a JSON object"),
	}
	write_project_file(&path, &object)?;
	Ok(path)
}

/// Removes the link target from `.rivet/project.json` in the current directory, deleting the file
/// when nothing else is left in it. Returns the file's path when it held a link target.
pub fn remove_link() -> Result<Option<PathBuf>> {
	remove_link_in(&std::env::current_dir()?)
}

fn remove_link_in(dir: &Path) -> Result<Option<PathBuf>> {
	let path = link_path(dir);
	if !path.is_file() {
		return Ok(None);
	}
	let mut object = read_project_file(&path)?;
	let removed = LINK_KEYS
		.iter()
		.filter(|key| object.remove(**key).is_some())
		.count();
	if removed == 0 {
		return Ok(None);
	}
	if object.is_empty() {
		fs::remove_file(&path)?;
		if let Some(parent) = path.parent() {
			let _ = fs::remove_dir(parent);
		}
	} else {
		write_project_file(&path, &object)?;
	}
	Ok(Some(path))
}

/// Reads a `.rivet/project.json` as a JSON object.
fn read_project_file(path: &Path) -> Result<serde_json::Map<String, serde_json::Value>> {
	let text = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
	match serde_json::from_str(&text).with_context(|| format!("parse {}", path.display()))? {
		serde_json::Value::Object(object) => Ok(object),
		_ => bail!("{} is not a JSON object", path.display()),
	}
}

/// Writes a `.rivet/project.json`, creating its `.rivet` directory.
fn write_project_file(
	path: &Path,
	object: &serde_json::Map<String, serde_json::Value>,
) -> Result<()> {
	if let Some(parent) = path.parent() {
		fs::create_dir_all(parent)?;
	}
	let text = serde_json::to_string_pretty(object)?;
	fs::write(path, format!("{text}\n")).with_context(|| format!("write {}", path.display()))
}

/// The `.rivet/project.json` path of `dir`.
pub fn link_path(dir: &Path) -> PathBuf {
	dir.join(LINK_DIR).join(LINK_FILE)
}
