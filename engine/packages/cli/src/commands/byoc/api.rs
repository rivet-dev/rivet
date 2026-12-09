//! What `rivet byoc` asks Rivet Cloud: the organization's BYOC clusters with their state bucket,
//! install codes, and the one write of the state bucket the creation flow makes. Rivet Cloud never
//! stores the state, the Terraform folder or any cloud credential, only the bucket's URL.

use anyhow::{Context, Result, bail};
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::auth::{self, resolve_auth};
use crate::cloud::CloudClient;
use crate::target::{CLUSTER_NOT_FOUND, DashboardLink, INVALID_URL, Picked, choose_or_link};
use crate::terminal::is_interactive;
use crate::util::encode;

use super::cluster::Identity;

/// A Rivet login: `rivet login`, or a token in `RIVET_CLOUD_TOKEN`.
pub struct Rivet {
	pub client: CloudClient,
	pub cloud_api: String,
	/// The organization requests act in: `--org`, the one a `rivet login` session picked, or the
	/// one a Cloud API token belongs to.
	pub organization: String,
	/// The cluster a dashboard link pasted into the organization picker named, picked without
	/// asking again.
	pub linked_cluster: Option<String>,
}

/// What a run fails with when it cannot tell the organization of the Rivet login.
pub const NO_ORGANIZATION: &str = "could not tell which Rivet organization your Rivet token belongs to; pass --org <slug> or set RIVET_ORG";

/// What a run fails with when Rivet Cloud has no cluster named `cluster` for the login: none in
/// the organization, or a token this Rivet Cloud does not know, as with the wrong --cloud-api.
pub fn cluster_not_found(cluster: &str) -> String {
	format!("Cluster \"{cluster}\" not found.")
}

/// What a run naming no cluster fails with when this Rivet Cloud does not know the token.
fn unknown_token(cloud_api: &str) -> String {
	format!(
		"Rivet Cloud at {cloud_api} does not know your Rivet token; pass --cloud-api with the Rivet Cloud your cluster is on"
	)
}

/// What a run fails with when Rivet Cloud refuses the Rivet token (HTTP 401): it expired, was
/// revoked, or is for another Rivet Cloud.
pub fn rejected_token(cloud_api: &str) -> String {
	if cloud_api.trim_end_matches('/') == crate::DEFAULT_CLOUD_API {
		return "Rivet Cloud doesn't accept your login.\n\nRun: rivet login".to_owned();
	}
	format!(
		"Rivet Cloud at {cloud_api} doesn't accept your login.\n\nRun: rivet login --cloud-api {cloud_api}"
	)
}

/// What a run on a terminal says before it signs in.
pub const SIGNING_IN: &str = "You're not signed in to Rivet.";

/// What a run without a terminal fails with when it needs the Rivet login and has none.
pub const NOT_SIGNED_IN: &str = "You're not signed in to Rivet. Run rivet login and approve it in the browser (an agent can run it and ask you to approve), or set RIVET_BYOC_INSTALL_CODE.";

/// What a run says when its sign-in fails or is cancelled.
pub const NOTHING_CHANGED: &str = "Nothing was changed.";

/// Why a run that needs the Rivet login has none to use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoginFound {
	No,
	/// A `rivet login` session Rivet Cloud no longer refreshes.
	Expired,
}

/// What a run that needs the Rivet login and has none does next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoginStep {
	SignIn,
	Fail,
}

/// Signs in on a terminal when there is no login or it expired; without a terminal, fails.
pub fn login_step(found: LoginFound, interactive: bool) -> LoginStep {
	match (found, interactive) {
		(LoginFound::No | LoginFound::Expired, true) => LoginStep::SignIn,
		(LoginFound::No | LoginFound::Expired, false) => LoginStep::Fail,
	}
}

/// A BYOC cluster as Rivet Cloud lists it.
#[derive(Clone, Debug, Deserialize)]
pub struct ClusterSummary {
	pub id: String,
	pub name: String,
	/// The cluster's state bucket as `gs://<name>` or `s3://<name>`, set once by the creation flow.
	#[serde(default)]
	pub state_bucket: Option<String>,
	/// `standard` or `enterprise`.
	#[serde(default)]
	pub tier: Option<String>,
}

#[derive(Deserialize)]
struct ApiError {
	message: String,
}

#[derive(Deserialize)]
struct Organization {
	slug: String,
	name: String,
}

#[derive(Deserialize)]
struct Organizations {
	organizations: Vec<Organization>,
}

#[derive(Deserialize)]
struct Clusters {
	items: Vec<ClusterSummary>,
}

#[derive(Deserialize)]
struct InstallCode {
	code: String,
}

impl Rivet {
	/// The Rivet login for `cloud_api`, or `None` when there is none. `organization` names the one
	/// to act in; without it, a `rivet login` session's only organization or one picked on a
	/// terminal, or the organization a Cloud API token belongs to. Never guessed: without one the
	/// login fails. A token Rivet Cloud refuses says to sign in again.
	pub async fn login(
		cloud_api: &str,
		organization: Option<&str>,
		cluster: Option<&str>,
	) -> Result<Option<Self>> {
		// Only having no login at all is "not signed in"; a session that could not be refreshed or
		// an unreadable credentials file says so itself.
		let auth = match resolve_auth(None, cloud_api).await {
			Ok(auth) => auth,
			Err(error) if crate::auth::is_not_signed_in(&error) => return Ok(None),
			Err(error) => return Err(error),
		};
		let client =
			CloudClient::new(cloud_api, auth.token.clone())?.with_login_refresh(&auth, cloud_api);
		let (organization, linked_cluster) = match organization {
			Some(organization) => (organization.to_owned(), None),
			None if auth.is_login() => pick_organization(&client, cloud_api, &auth.token).await?,
			None => (token_organization(&client, cloud_api, cluster).await?, None),
		};
		crate::last_choice::save(cloud_api, &organization, linked_cluster.as_deref());
		Ok(Some(Self {
			client: client.with_organization(Some(organization.clone())),
			cloud_api: cloud_api.to_owned(),
			organization,
			linked_cluster,
		}))
	}

	/// [`Rivet::login`] for a run that needs the login. Without one, or with an expired `rivet
	/// login` session, it signs in with the same browser flow as `rivet login` on a terminal, and
	/// fails without one.
	pub async fn require(
		cloud_api: &str,
		organization: Option<&str>,
		cluster: Option<&str>,
	) -> Result<Self> {
		let (found, expired) = match Self::login(cloud_api, organization, cluster).await {
			Ok(Some(rivet)) => return Ok(rivet),
			Ok(None) => (LoginFound::No, None),
			Err(error) if auth::is_session_expired(&error) => (LoginFound::Expired, Some(error)),
			Err(error) => return Err(error),
		};
		match login_step(found, is_interactive()) {
			LoginStep::Fail => {
				return Err(expired.unwrap_or_else(|| anyhow::anyhow!("{NOT_SIGNED_IN}")));
			}
			LoginStep::SignIn => sign_in(cloud_api).await?,
		}
		Self::login(cloud_api, organization, cluster)
			.await?
			.context("the sign-in saved no Rivet login")
	}

	/// Sends a request and returns the JSON answer, failing with Rivet Cloud's own message.
	async fn call(&self, method: Method, path: &str, body: Option<Value>) -> Result<(u16, Value)> {
		let response = self
			.client
			.send(method, path, body)
			.await
			.with_context(|| format!("reach Rivet Cloud at {}", self.cloud_api))?;
		let status = response.status().as_u16();
		if status == 401 {
			bail!("{}", rejected_token(&self.cloud_api));
		}
		let text = response.text().await.unwrap_or_default();
		if (200..300).contains(&status) {
			let value = if text.trim().is_empty() {
				Value::Null
			} else {
				serde_json::from_str(&text)
					.with_context(|| format!("Rivet Cloud returned invalid JSON for {path}"))?
			};
			return Ok((status, value));
		}
		let message = serde_json::from_str::<ApiError>(&text)
			.map(|error| error.message)
			.unwrap_or_else(|_| format!("HTTP {status}"));
		Ok((status, json!({ "error": message })))
	}

	/// [`Rivet::call`], failing on anything but success.
	async fn call_ok(&self, method: Method, path: &str, body: Option<Value>) -> Result<Value> {
		let (status, value) = self.call(method, path, body).await?;
		if !(200..300).contains(&status) {
			bail!(
				"Rivet Cloud: {}",
				value["error"].as_str().unwrap_or("request failed")
			);
		}
		Ok(value)
	}

	/// The organization's BYOC clusters, newest first.
	pub async fn clusters(&self) -> Result<Vec<ClusterSummary>> {
		let value = self.call_ok(Method::GET, "/v2/byoc/clusters", None).await?;
		let clusters: Clusters = serde_json::from_value(value)
			.context("Rivet Cloud's cluster list is not as expected")?;
		Ok(clusters.items)
	}

	/// The cluster named `cluster`, saved as the last one acted on.
	pub async fn cluster(&self, cluster: &str) -> Result<ClusterSummary> {
		let found = self.fetch_cluster(cluster).await?;
		self.remember(&found);
		Ok(found)
	}

	/// Saves `cluster` as the last one acted on.
	fn remember(&self, cluster: &ClusterSummary) {
		crate::last_choice::save(&self.cloud_api, &self.organization, Some(&cluster.name));
	}

	/// The cluster named `cluster`, without saving it.
	async fn fetch_cluster(&self, cluster: &str) -> Result<ClusterSummary> {
		let path = format!("/v2/byoc/clusters/{}", encode(cluster));
		let (status, value) = self.call(Method::GET, &path, None).await?;
		if status == 404 {
			bail!("{}", cluster_not_found(cluster));
		}
		if !(200..300).contains(&status) {
			bail!(
				"Rivet Cloud: {}",
				value["error"].as_str().unwrap_or("request failed")
			);
		}
		serde_json::from_value(value).context("Rivet Cloud's cluster is not as expected")
	}

	/// Saves the cluster's state bucket in Rivet Cloud. Rivet Cloud takes it only while the
	/// cluster has none (the same one again is fine), so it is set once.
	pub async fn set_state_bucket(&self, cluster: &str, url: &str) -> Result<()> {
		let path = format!("/v2/byoc/clusters/{}/state-bucket", encode(cluster));
		let (status, value) = self
			.call(Method::PUT, &path, Some(json!({ "state_bucket": url })))
			.await?;
		check_saved(status, &value["error"], url)
	}

	/// Fails unless the cluster named `identity.cluster` is the cluster `identity.cluster_id`, so a
	/// write or an install code never reaches another cluster of the same name.
	pub async fn verify(&self, identity: &Identity) -> Result<()> {
		let found = self.cluster(&identity.cluster).await?;
		if !found.id.eq_ignore_ascii_case(&identity.cluster_id) {
			bail!(
				"the cluster named {} in your Rivet organization is not the cluster this is for ({}); pass --org with the cluster's organization",
				identity.cluster,
				identity.cluster_id
			);
		}
		Ok(())
	}

	/// A new install code for the cluster. It is used only to redeem the cluster's token during
	/// apply, and is shown only by `rivet byoc install-code`.
	pub async fn create_install_code(&self, cluster: &str) -> Result<String> {
		let path = format!("/v2/byoc/clusters/{}/install-code", encode(cluster));
		let value = self.call_ok(Method::POST, &path, None).await.context(
			"create an install code for the cluster; only an owner or an admin of the organization may",
		)?;
		let code: InstallCode =
			serde_json::from_value(value).context("Rivet Cloud returned no install code")?;
		Ok(code.code)
	}
}

/// Signs in to `cloud_api` with the `rivet login` browser flow and saves the session as it does.
/// Esc or Ctrl-C cancels; a failed or cancelled sign-in says nothing was changed.
async fn sign_in(cloud_api: &str) -> Result<()> {
	eprintln!("{SIGNING_IN}");
	let failed = |error: anyhow::Error| anyhow::anyhow!("{error:#}\n{NOTHING_CHANGED}");
	let pending = auth::start_login(cloud_api, true, &[])
		.await
		.map_err(failed)?;
	let mut keys = CancelKeys::start();
	if keys.is_some() {
		eprintln!("Press Esc to cancel.");
	}
	let session = tokio::select! {
		session = pending.wait() => Some(session),
		() = cancelled(&mut keys) => None,
	};
	// The key reader has exited before anything else, such as the organization picker, reads
	// the terminal.
	if let Some(keys) = keys {
		keys.finish().await;
	}
	let Some(session) = session else {
		bail!("Sign-in was cancelled.\n{NOTHING_CHANGED}");
	};
	let session = session.map_err(failed)?;
	eprintln!("signed in as {}", session.user.email);
	Ok(())
}

/// Resolves once the sign-in is cancelled: Esc or Ctrl-C read from the terminal in raw mode, or
/// Ctrl-C as a signal when raw mode is not available. Never resolves when the terminal can't be
/// read.
async fn cancelled(keys: &mut Option<CancelKeys>) {
	match keys {
		Some(keys) => {
			if (&mut keys.reader).await.unwrap_or(false) {
				return;
			}
		}
		None => {
			if tokio::signal::ctrl_c().await.is_ok() {
				return;
			}
		}
	}
	std::future::pending::<()>().await
}

/// The terminal in raw mode with a thread reading it for Esc or Ctrl-C, so Ctrl-C arrives as a
/// key rather than ending the process. Raw mode ends once the thread has exited.
struct CancelKeys {
	/// Whether Esc or Ctrl-C was pressed; false once stopped or the terminal can't be read.
	reader: tokio::task::JoinHandle<bool>,
	stop: StopOnDrop,
	_raw: RawMode,
}

struct RawMode;

impl Drop for RawMode {
	fn drop(&mut self) {
		let _ = crossterm::terminal::disable_raw_mode();
	}
}

struct StopOnDrop(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Drop for StopOnDrop {
	fn drop(&mut self) {
		self.0.store(true, std::sync::atomic::Ordering::SeqCst);
	}
}

impl CancelKeys {
	/// `None` when the terminal can't be put in raw mode.
	fn start() -> Option<Self> {
		use std::sync::{
			Arc,
			atomic::{AtomicBool, Ordering},
		};

		use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};

		crossterm::terminal::enable_raw_mode().ok()?;
		let raw = RawMode;
		let stop = Arc::new(AtomicBool::new(false));
		let stopped = stop.clone();
		let reader = tokio::task::spawn_blocking(move || {
			while !stopped.load(Ordering::SeqCst) {
				match event::poll(std::time::Duration::from_millis(100)) {
					Ok(false) => {}
					// Stopped while polling: the key is left for whatever reads the terminal next.
					Ok(true) if stopped.load(Ordering::SeqCst) => return false,
					Ok(true) => match event::read() {
						Ok(Event::Key(key)) if key.kind == KeyEventKind::Press => {
							let ctrl_c = key.code == KeyCode::Char('c')
								&& key.modifiers.contains(KeyModifiers::CONTROL);
							if key.code == KeyCode::Esc || ctrl_c {
								return true;
							}
						}
						Ok(_) => {}
						Err(_) => return false,
					},
					Err(_) => return false,
				}
			}
			false
		});
		Some(Self {
			reader,
			stop: StopOnDrop(stop),
			_raw: raw,
		})
	}

	/// Stops the reader and waits for its thread to exit, then leaves raw mode.
	async fn finish(self) {
		self.stop.0.store(true, std::sync::atomic::Ordering::SeqCst);
		// A finished reader was already awaited by `cancelled`, or has nothing to wait for.
		if !self.reader.is_finished() {
			let _ = self.reader.await;
		}
	}
}

/// Saves the cluster's state bucket in Rivet Cloud with an install code alone, as an agent's
/// first setup does. Only a valid code not redeemed yet may.
pub async fn set_state_bucket_with_code(
	cloud_api: &str,
	code: &str,
	cluster: &str,
	url: &str,
) -> Result<()> {
	let endpoint = format!(
		"{}/v2/byoc/clusters/{}/state-bucket",
		cloud_api.trim_end_matches('/'),
		encode(cluster)
	);
	let client = reqwest::Client::builder()
		.redirect(reqwest::redirect::Policy::none())
		.timeout(std::time::Duration::from_secs(30))
		.build()?;
	let response = client
		.put(&endpoint)
		.bearer_auth(code)
		.json(&json!({ "state_bucket": url }))
		.send()
		.await
		.with_context(|| format!("reach Rivet Cloud at {cloud_api}"))?;
	let status = response.status().as_u16();
	let text = response.text().await.unwrap_or_default();
	let message = serde_json::from_str::<ApiError>(&text)
		.map(|error| Value::String(error.message))
		.unwrap_or(Value::Null);
	check_saved(status, &message, url)
}

/// How saving the state bucket went, from Rivet Cloud's answer.
fn check_saved(status: u16, message: &Value, url: &str) -> Result<()> {
	let message = message.as_str().unwrap_or("request failed");
	match status {
		200..=299 => Ok(()),
		409 => bail!(
			"Rivet Cloud already has another state bucket for this cluster, so {url} was not saved; run rivet byoc setup again to use it"
		),
		_ => bail!("save the state bucket {url} in Rivet Cloud: {message}"),
	}
}

/// The organization a `rivet login` session acts in: its only one, or one picked on a terminal,
/// with the cluster a pasted dashboard link named.
async fn pick_organization(
	client: &CloudClient,
	cloud_api: &str,
	token: &str,
) -> Result<(String, Option<String>)> {
	let response: Organizations = client
		.request_ok(Method::GET, "/oauth/organizations", None)
		.await?
		.context("organization list returned no body")?;
	let mut organizations = response.organizations;
	match organizations.len() {
		0 => bail!("your account has no organizations; create one in the Rivet dashboard first"),
		1 => Ok((organizations.swap_remove(0).slug, None)),
		_ if !is_interactive() => {
			let slugs: Vec<String> = organizations.iter().map(|org| org.slug.clone()).collect();
			bail!(
				"you belong to several organizations ({}); pass --org <slug> or set RIVET_ORG",
				slugs.join(", ")
			)
		}
		_ => {
			let labels: Vec<String> = organizations
				.iter()
				.map(|org| format!("{} ({})", org.name, org.slug))
				.collect();
			let slugs: Vec<String> = organizations.iter().map(|org| org.slug.clone()).collect();
			let start = crate::last_choice::org_index(&crate::last_choice::load(cloud_api), &slugs);
			let cloud_api = cloud_api.to_owned();
			let token = token.to_owned();
			let known: Vec<(String, String)> = organizations
				.iter()
				.zip(&labels)
				.map(|(org, label)| (org.slug.clone(), label.clone()))
				.collect();
			let check = move |link: &DashboardLink| -> Result<String, String> {
				let Some((_, label)) = known.iter().find(|(slug, _)| *slug == link.org) else {
					return Err(INVALID_URL.to_owned());
				};
				match &link.cluster {
					Some(cluster) => {
						linked_cluster_exists(&cloud_api, &token, &link.org, cluster)?;
						Ok(format!("{label}\n\x1b[32m✔\x1b[0m Cluster: {cluster}"))
					}
					None => Ok(label.clone()),
				}
			};
			match choose_or_link(
				"Select an organization",
				"Organization",
				&labels,
				start,
				check,
			)? {
				Picked::Index(index) => Ok((organizations.swap_remove(index).slug, None)),
				Picked::Link(link) => Ok((link.org, link.cluster)),
			}
		}
	}
}

/// Whether the Cloud API at `cloud_api` has `cluster` in `org`, as a picker error. Runs while the
/// picker draws, so it blocks on the running runtime.
fn linked_cluster_exists(
	cloud_api: &str,
	token: &str,
	org: &str,
	cluster: &str,
) -> Result<(), String> {
	let found = tokio::task::block_in_place(|| {
		tokio::runtime::Handle::current().block_on(async {
			let client = CloudClient::new(cloud_api, token.to_owned())?
				.with_organization(Some(org.to_owned()));
			let rivet = Rivet {
				client,
				cloud_api: cloud_api.to_owned(),
				organization: org.to_owned(),
				linked_cluster: None,
			};
			rivet.fetch_cluster(cluster).await
		})
	});
	match found {
		Ok(_) => Ok(()),
		Err(error) if error.to_string() == cluster_not_found(cluster) => {
			Err(CLUSTER_NOT_FOUND.to_owned())
		}
		Err(error) => Err(format!("{error:#}")),
	}
}

/// The organization a Cloud API token (`RIVET_CLOUD_TOKEN`) belongs to, as Rivet Cloud tells it.
/// A token Rivet Cloud refuses (401) says to sign in again. One the inspect route does not know
/// (404) has no cluster here, so a run naming `cluster` fails with it not found.
async fn token_organization(
	client: &CloudClient,
	cloud_api: &str,
	cluster: Option<&str>,
) -> Result<String> {
	let response = client
		.send(Method::GET, "/tokens/api/inspect", None)
		.await
		.context("reach Rivet Cloud to inspect your Rivet token")?;
	let status = response.status().as_u16();
	if status == 401 {
		bail!("{}", rejected_token(cloud_api));
	}
	if status == 404 {
		match cluster {
			Some(cluster) => bail!("{}", cluster_not_found(cluster)),
			None => bail!("{}", unknown_token(cloud_api)),
		}
	}
	let text = response.text().await.unwrap_or_default();
	if !(200..300).contains(&status) {
		bail!("{NO_ORGANIZATION} (Rivet Cloud answered HTTP {status})");
	}
	let inspected: crate::cloud::TokenInspectResponse =
		serde_json::from_str(&text).context(NO_ORGANIZATION)?;
	if inspected.organization.trim().is_empty() {
		bail!("{NO_ORGANIZATION}");
	}
	Ok(inspected.organization)
}

impl Rivet {
	/// The cluster to act on when none was named: the one a pasted dashboard link named, the
	/// organization's only one, or one picked on a terminal, where a dashboard link also works.
	pub async fn pick_cluster(&self) -> Result<ClusterSummary> {
		if let Some(cluster) = &self.linked_cluster {
			return self.cluster(cluster).await;
		}
		let mut clusters = self.clusters().await?;
		let names: Vec<String> = clusters
			.iter()
			.map(|cluster| cluster.name.clone())
			.collect();
		match clusters.len() {
			0 => {
				bail!(
					"your organization has no BYOC cluster; create one in the Rivet dashboard first"
				)
			}
			// Without a terminal there is no one to ask, so the only cluster is taken. On a
			// terminal the picker shows even for one, so the choice is always visible.
			1 if !is_interactive() => {
				let cluster = clusters.swap_remove(0);
				self.remember(&cluster);
				Ok(cluster)
			}
			_ if !is_interactive() => {
				bail!(
					"your organization has several BYOC clusters ({}); pass --cluster <name>",
					names.join(", ")
				)
			}
			_ => {
				let organization = self.organization.clone();
				let known: Vec<(String, String)> = clusters
					.iter()
					.map(|cluster| (cluster.name.clone(), cluster.id.clone()))
					.collect();
				let check = move |link: &DashboardLink| -> Result<String, String> {
					if link.org != organization {
						return Err(INVALID_URL.to_owned());
					}
					match &link.cluster {
						Some(cluster) => match known
							.iter()
							.find(|(name, id)| name == cluster || id == cluster)
						{
							Some((name, _)) => Ok(name.clone()),
							None => Err(CLUSTER_NOT_FOUND.to_owned()),
						},
						None => Err("Pick one from the list or paste a cluster link".to_owned()),
					}
				};
				let saved = crate::last_choice::load(&self.cloud_api);
				let start = crate::last_choice::cluster_index(&saved, &self.organization, &names);
				match choose_or_link("Select a BYOC cluster", "Cluster", &names, start, check)? {
					Picked::Index(index) => {
						let cluster = clusters.swap_remove(index);
						self.remember(&cluster);
						Ok(cluster)
					}
					Picked::Link(link) => {
						let wanted = link.cluster.unwrap_or_default();
						let index = clusters
							.iter()
							.position(|cluster| cluster.name == wanted || cluster.id == wanted)
							.with_context(|| cluster_not_found(&wanted))?;
						let cluster = clusters.swap_remove(index);
						self.remember(&cluster);
						Ok(cluster)
					}
				}
			}
		}
	}
}
