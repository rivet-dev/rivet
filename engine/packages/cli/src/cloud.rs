use std::{collections::BTreeMap, time::Duration};

use anyhow::{Context, Result, bail};
use reqwest::{
	Method, StatusCode,
	header::{HeaderName, HeaderValue},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tokio::time::sleep;
use url::Url;

use crate::{
	auth::{Auth, github_actions_token, login_access_token},
	util::encode,
};

pub mod v2;

#[derive(Deserialize)]
pub struct TokenInspectResponse {
	pub project: String,
	pub organization: String,
}

#[derive(Deserialize)]
pub struct NamespaceResponse {
	pub namespace: Namespace,
}

#[derive(Deserialize)]
struct TokenResponse {
	token: String,
}

#[derive(Deserialize)]
struct NamespacesResponse {
	namespaces: Vec<Namespace>,
	pagination: Option<Pagination>,
}

#[derive(Deserialize)]
struct Pagination {
	cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Namespace {
	pub name: String,
	pub display_name: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LogEntry {
	pub timestamp: String,
	pub severity: String,
	pub message: String,
	pub region: String,
	pub insert_id: String,
	pub stream: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ManagedPoolResponse {
	managed_pool: Option<ManagedPool>,
}

#[derive(Deserialize)]
struct ManagedPool {
	status: Option<String>,
	error: Option<ManagedPoolError>,
}

#[derive(Deserialize)]
struct ManagedPoolError {
	message: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ManagedPoolsListResponse {
	managed_pools: Vec<PoolSummary>,
	pagination: Option<Pagination>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PoolSummary {
	pub name: String,
	pub status: Option<String>,
	#[serde(default)]
	pub config: Option<PoolConfig>,
	#[serde(default)]
	pub error: Option<PoolError>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PoolConfig {
	pub display_name: Option<String>,
	#[serde(default)]
	pub image: Option<ImageRef>,
	#[serde(default)]
	pub resources: Option<PoolResources>,
	#[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
	pub environment: BTreeMap<String, String>,
}

#[derive(Deserialize, Serialize)]
pub struct ImageRef {
	pub repository: String,
	pub tag: String,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PoolResources {
	pub cpu: Option<f64>,
	pub memory: Option<String>,
	pub min_scale: Option<u32>,
	pub max_scale: Option<u32>,
	pub instance_request_concurrency: Option<u32>,
}

#[derive(Deserialize, Serialize)]
pub struct PoolError {
	pub message: String,
}

/// Names the organization an OAuth caller acts in on API v2.
const ORGANIZATION_HEADER: &str = "x-rivet-organization";

pub struct CloudClient {
	http: reqwest::Client,
	base: Url,
	token: tokio::sync::RwLock<String>,
	/// Set when the token expires after minutes: a `rivet login` session's
	/// access token, or a credential exchanged for a GitHub Actions OIDC token.
	refresh: Option<Refresh>,
	/// The organization a cluster request acts in, sent as
	/// `x-rivet-organization`. A login token names only the user, so API v2
	/// needs it when the user belongs to several organizations.
	organization: Option<String>,
}

struct Refresh {
	cloud_api: String,
	source: RefreshSource,
	/// Serializes refreshes, because a refresh rotates the refresh token and a
	/// second one with the old token would fail.
	lock: tokio::sync::Mutex<()>,
}

enum RefreshSource {
	Login,
	/// Exchanged again once the credential expires.
	GitHubActions {
		organization: String,
		cluster: String,
	},
}

/// How long a Cloud API connection may take to open.
const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// How long one buffered Cloud API call may take in full, so an unanswered call fails rather than
/// hanging.
const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

impl CloudClient {
	pub fn new(base: &str, token: String) -> Result<Self> {
		Ok(Self {
			http: reqwest::Client::builder()
				.connect_timeout(CONNECT_TIMEOUT)
				.build()
				.context("set up the Cloud API client")?,
			base: Url::parse(base).context("invalid Cloud API endpoint")?,
			token: tokio::sync::RwLock::new(token),
			refresh: None,
			organization: None,
		})
	}

	/// Keeps a `rivet login` session's access token fresh for the life of the
	/// client. Tokens from `--token` or `RIVET_CLOUD_TOKEN` are used as they are.
	pub fn with_login_refresh(self, auth: &Auth, cloud_api: &str) -> Self {
		if auth.is_login() {
			return self.with_refresh(cloud_api, RefreshSource::Login);
		}
		self
	}

	/// Exchanges a new GitHub Actions OIDC token when the cluster credential
	/// expires, so a deploy may outlast it.
	pub fn with_github_actions_refresh(
		self,
		cloud_api: &str,
		organization: &str,
		cluster: &str,
	) -> Self {
		self.with_refresh(
			cloud_api,
			RefreshSource::GitHubActions {
				organization: organization.to_string(),
				cluster: cluster.to_string(),
			},
		)
	}

	fn with_refresh(mut self, cloud_api: &str, source: RefreshSource) -> Self {
		self.refresh = Some(Refresh {
			cloud_api: cloud_api.to_string(),
			source,
			lock: tokio::sync::Mutex::new(()),
		});
		self
	}

	async fn token(&self, force_refresh: bool) -> Result<String> {
		let Some(refresh) = &self.refresh else {
			return Ok(self.token.read().await.clone());
		};
		let _guard = refresh.lock.lock().await;
		let token = match &refresh.source {
			RefreshSource::Login => login_access_token(&refresh.cloud_api, force_refresh).await?,
			RefreshSource::GitHubActions {
				organization,
				cluster,
			} => {
				if !force_refresh {
					return Ok(self.token.read().await.clone());
				}
				github_actions_token(&refresh.cloud_api, organization, cluster).await?
			}
		};
		*self.token.write().await = token.clone();
		Ok(token)
	}

	/// Sends a request. A `rivet login` session's token is refreshed before it
	/// expires, and a request answered `401` is retried once with a refreshed
	/// token in case it expired in flight.
	pub async fn send(
		&self,
		method: Method,
		path: &str,
		body: Option<Value>,
	) -> Result<reqwest::Response> {
		self.send_with_headers(method, path, body, &[]).await
	}

	/// `send`, adding `headers` to the request.
	pub async fn send_with_headers(
		&self,
		method: Method,
		path: &str,
		body: Option<Value>,
		headers: &[(HeaderName, HeaderValue)],
	) -> Result<reqwest::Response> {
		let response = self
			.request_with_headers(method.clone(), path, body.clone(), headers)
			.await?
			.send()
			.await
			.context("Cloud API request failed")?;
		if response.status() != StatusCode::UNAUTHORIZED || self.refresh.is_none() {
			return Ok(response);
		}
		self.token(true).await?;
		self.request_with_headers(method, path, body, headers)
			.await?
			.send()
			.await
			.context("Cloud API request failed")
	}

	async fn request_with_headers(
		&self,
		method: Method,
		path: &str,
		body: Option<Value>,
		headers: &[(HeaderName, HeaderValue)],
	) -> Result<reqwest::RequestBuilder> {
		let mut request = self.build_request(method, path, body).await?;
		for (name, value) in headers {
			request = request.header(name.clone(), value.clone());
		}
		Ok(request)
	}

	pub fn with_organization(mut self, organization: Option<String>) -> Self {
		self.organization = organization;
		self
	}

	/// Builds an authenticated JSON request. A bodyless non-GET request gets an
	/// explicit `Content-Length: 0`, since some Cloud API frontends (e.g.
	/// Google's load balancer) reject a bodyless POST/PUT/DELETE with 411 Length
	/// Required.
	pub async fn build_request(
		&self,
		method: Method,
		path: &str,
		body: Option<Value>,
	) -> Result<reqwest::RequestBuilder> {
		let url = self.base.join(path.trim_start_matches('/'))?;
		let needs_content_length = !matches!(method, Method::GET | Method::HEAD);
		let token = self.token(false).await?;
		let mut request = self
			.http
			.request(method, url)
			.bearer_auth(token)
			.header("Content-Type", "application/json")
			// Streams (`get_builder`) have no overall limit; these JSON calls do.
			.timeout(REQUEST_TIMEOUT);
		if let Some(organization) = &self.organization {
			request = request.header(ORGANIZATION_HEADER, organization);
		}
		match body {
			Some(body) => request = request.json(&body),
			None if needs_content_length => {
				request = request.header(reqwest::header::CONTENT_LENGTH, "0")
			}
			None => {}
		}
		Ok(request)
	}

	pub async fn request<T: DeserializeOwned>(
		&self,
		method: Method,
		path: &str,
		body: Option<Value>,
	) -> Result<Option<T>> {
		let response = self.send(method, path, body).await?;
		if response.status() == StatusCode::NOT_FOUND {
			return Ok(None);
		}
		let status = response.status();
		let text = response.text().await.unwrap_or_default();
		if !status.is_success() {
			bail!("Cloud API error {status}: {text}");
		}
		if text.trim().is_empty() {
			return Ok(None);
		}
		Ok(Some(serde_json::from_str(&text).with_context(|| {
			format!("Cloud API returned invalid JSON for {path}")
		})?))
	}

	/// Builds an authenticated GET request for the given path. Used for
	/// streaming responses (e.g. SSE log tails) that the buffered `request`
	/// helpers cannot consume.
	pub async fn get_builder(&self, path: &str) -> Result<reqwest::RequestBuilder> {
		let url = self.base.join(path.trim_start_matches('/'))?;
		let token = self.token(false).await?;
		Ok(self.http.request(Method::GET, url).bearer_auth(token))
	}

	pub async fn request_ok<T: DeserializeOwned>(
		&self,
		method: Method,
		path: &str,
		body: Option<Value>,
	) -> Result<Option<T>> {
		let response = self.send(method, path, body).await?;
		let status = response.status();
		let text = response.text().await.unwrap_or_default();
		if !status.is_success() {
			bail!("Cloud API error {status}: {text}");
		}
		if text.trim().is_empty() {
			return Ok(None);
		}
		Ok(Some(serde_json::from_str(&text).with_context(|| {
			format!("Cloud API returned invalid JSON for {path}")
		})?))
	}
}

/// Resolves a namespace by its machine name or display name. First tries a
/// direct lookup by name, then falls back to listing namespaces and matching
/// either the machine name or the (case-insensitive) display name. This lets a
/// user pass a display name like `production` when the real machine name is
/// something like `production-qvra`. Returns `None` when no namespace matches.
async fn resolve_namespace(
	cloud: &CloudClient,
	project: &str,
	org: &str,
	namespace: &str,
) -> Result<Option<Namespace>> {
	let path = format!(
		"/projects/{}/namespaces/{}?org={}",
		encode(project),
		encode(namespace),
		encode(org)
	);
	if let Some(response) = cloud
		.request::<NamespaceResponse>(Method::GET, &path, None)
		.await?
	{
		return Ok(Some(response.namespace));
	}

	let mut cursor: Option<String> = None;
	loop {
		let mut list_path = format!(
			"/projects/{}/namespaces?org={}&limit=100",
			encode(project),
			encode(org)
		);
		if let Some(cursor) = &cursor {
			list_path.push_str(&format!("&cursor={}", encode(cursor)));
		}

		let Some(response) = cloud
			.request::<NamespacesResponse>(Method::GET, &list_path, None)
			.await?
		else {
			return Ok(None);
		};

		let next_cursor = response.pagination.and_then(|p| p.cursor);
		if let Some(found) = response.namespaces.into_iter().find(|ns| {
			ns.name == namespace
				|| ns
					.display_name
					.as_ref()
					.is_some_and(|display| display.eq_ignore_ascii_case(namespace))
		}) {
			return Ok(Some(found));
		}

		match next_cursor {
			Some(next) => cursor = Some(next),
			None => return Ok(None),
		}
	}
}

pub async fn ensure_namespace(
	cloud: &CloudClient,
	project: &str,
	org: &str,
	namespace: &str,
) -> Result<Namespace> {
	if let Some(found) = resolve_namespace(cloud, project, org, namespace).await? {
		return Ok(found);
	}

	tracing::info!(%namespace, "creating namespace");
	let create_path = format!(
		"/projects/{}/namespaces?org={}",
		encode(project),
		encode(org)
	);
	let response: NamespaceResponse = cloud
		.request(
			Method::POST,
			&create_path,
			Some(json!({ "displayName": namespace })),
		)
		.await?
		.context("namespace create returned no body")?;
	Ok(response.namespace)
}

/// Looks up an existing namespace, erroring if it does not exist. Unlike
/// `ensure_namespace`, this never creates the namespace, which is the correct
/// behavior for read-only commands.
pub async fn get_namespace(
	cloud: &CloudClient,
	project: &str,
	org: &str,
	namespace: &str,
) -> Result<Namespace> {
	resolve_namespace(cloud, project, org, namespace)
		.await?
		.with_context(|| format!("namespace not found: {namespace}"))
}

pub async fn create_or_update_pool(
	cloud: &CloudClient,
	project: &str,
	org: &str,
	namespace: &str,
	pool: &str,
	body: Value,
) -> Result<()> {
	let path = format!(
		"/projects/{}/namespaces/{}/managed-pools/{}?org={}",
		encode(project),
		encode(namespace),
		encode(pool),
		encode(org)
	);
	let _: Option<Value> = cloud.request_ok(Method::PUT, &path, Some(body)).await?;
	Ok(())
}

/// Returns whether a managed pool already exists for the namespace. Used by
/// `--reuse-image` deploys, which must not enable a new pool and instead require
/// an existing one to reuse its image.
pub async fn pool_exists(
	cloud: &CloudClient,
	project: &str,
	org: &str,
	namespace: &str,
	pool: &str,
) -> Result<bool> {
	Ok(get_pool(cloud, project, org, namespace, pool)
		.await?
		.is_some())
}

async fn get_pool(
	cloud: &CloudClient,
	project: &str,
	org: &str,
	namespace: &str,
	pool: &str,
) -> Result<Option<ManagedPool>> {
	let path = format!(
		"/projects/{}/namespaces/{}/managed-pools/{}?org={}",
		encode(project),
		encode(namespace),
		encode(pool),
		encode(org)
	);
	Ok(cloud
		.request::<ManagedPoolResponse>(Method::GET, &path, None)
		.await?
		.and_then(|r| r.managed_pool))
}

pub async fn wait_for_pool(
	cloud: &CloudClient,
	project: &str,
	org: &str,
	namespace: &str,
	pool: &str,
	throw_on_error: bool,
) -> Result<()> {
	// Include the pool name in status logs only when it is not the default, so
	// the common single-pool case stays uncluttered. A `None` field is omitted.
	let pool_field = (pool != crate::POOL_NAME).then_some(pool);
	for _ in 0..180 {
		let pool = get_pool(cloud, project, org, namespace, pool)
			.await?
			.context("managed pool disappeared while polling")?;
		let status = pool.status.unwrap_or_else(|| "unknown".to_string());
		tracing::info!(pool = pool_field, %status, "pool status");
		match status.as_str() {
			"ready" => return Ok(()),
			"error" if throw_on_error => {
				bail!(
					"managed pool entered error state: {}",
					pool.error
						.and_then(|e| e.message)
						.unwrap_or_else(|| "unknown error".to_string())
				);
			}
			"error" => return Ok(()),
			_ => sleep(Duration::from_secs(2)).await,
		}
	}
	bail!("timed out waiting for managed pool to become ready")
}

pub async fn list_pools(
	cloud: &CloudClient,
	project: &str,
	org: &str,
	namespace: &str,
) -> Result<Vec<PoolSummary>> {
	let mut pools = Vec::new();
	let mut cursor: Option<String> = None;
	loop {
		let mut path = format!(
			"/projects/{}/namespaces/{}/managed-pools?org={}&limit=100",
			encode(project),
			encode(namespace),
			encode(org)
		);
		if let Some(cursor) = &cursor {
			path.push_str(&format!("&cursor={}", encode(cursor)));
		}
		let Some(response) = cloud
			.request::<ManagedPoolsListResponse>(Method::GET, &path, None)
			.await?
		else {
			break;
		};
		pools.extend(response.managed_pools);
		match response.pagination.and_then(|p| p.cursor) {
			Some(next) => cursor = Some(next),
			None => break,
		}
	}
	Ok(pools)
}

/// Deletes a managed pool. The Cloud API is fire-and-forget: it starts the
/// teardown and returns without waiting for it to finish.
pub async fn delete_pool(
	cloud: &CloudClient,
	project: &str,
	org: &str,
	namespace: &str,
	pool: &str,
) -> Result<()> {
	let path = format!(
		"/projects/{}/namespaces/{}/managed-pools/{}?org={}",
		encode(project),
		encode(namespace),
		encode(pool),
		encode(org)
	);
	let response = cloud.send(Method::DELETE, &path, None).await?;
	let status = response.status();
	if status == StatusCode::NOT_FOUND {
		bail!("pool not found: {pool}");
	}
	if !status.is_success() {
		let text = response.text().await.unwrap_or_default();
		bail!("Cloud API error {status}: {text}");
	}
	Ok(())
}

/// Mints a namespace-scoped token via `POST .../tokens/{kind}`, where `kind` is
/// the Cloud API path segment (`secret`, `publishable`, or `connection`). These
/// endpoints are get-or-create: repeated calls return the same token.
pub async fn create_token(
	cloud: &CloudClient,
	project: &str,
	org: &str,
	namespace: &str,
	kind: &str,
) -> Result<String> {
	let path = format!(
		"/projects/{}/namespaces/{}/tokens/{}?org={}",
		encode(project),
		encode(namespace),
		kind,
		encode(org)
	);
	let response: TokenResponse = cloud
		.request_ok(Method::POST, &path, None)
		.await?
		.context("token create returned no body")?;
	Ok(response.token)
}

pub struct ApiToken {
	pub id: String,
	pub token: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateApiTokenResponse {
	id: String,
	api_token: String,
}

/// Mints a project API token for `docker login`, since the registry does not
/// accept login sessions. Expires on its own if revocation never happens.
pub async fn create_registry_token(
	cloud: &CloudClient,
	project: &str,
	org: &str,
) -> Result<ApiToken> {
	let path = format!(
		"/projects/{}/tokens/api?org={}",
		encode(project),
		encode(org)
	);
	let expires_at = chrono::Utc::now() + chrono::Duration::hours(1);
	let response: CreateApiTokenResponse = cloud
		.request_ok(
			Method::POST,
			&path,
			Some(json!({
				"name": "rivet deploy (temporary)",
				"expiresAt": expires_at.to_rfc3339(),
			})),
		)
		.await?
		.context("API token create returned no body")?;
	Ok(ApiToken {
		id: response.id,
		token: response.api_token,
	})
}

pub async fn revoke_api_token(
	cloud: &CloudClient,
	project: &str,
	org: &str,
	id: &str,
) -> Result<()> {
	let path = format!(
		"/projects/{}/tokens/api/{}/revoke?org={}",
		encode(project),
		encode(id),
		encode(org)
	);
	cloud
		.request_ok::<serde_json::Value>(Method::POST, &path, None)
		.await?;
	Ok(())
}

pub fn registry_endpoint(cloud_api: &str) -> Result<String> {
	let url = derive_endpoint(cloud_api, "registry")?;
	// Strip the scheme for Docker image references
	Ok(url
		.trim_start_matches("https://")
		.trim_start_matches("http://")
		.to_string())
}

pub fn dashboard_endpoint(cloud_api: &str) -> Result<String> {
	derive_endpoint(cloud_api, "dashboard")
}

fn derive_endpoint(input: &str, subdomain: &str) -> Result<String> {
	let mut url = Url::parse(input)?;
	let host = url.host_str().context("endpoint missing host")?;
	let next_host = if let Some(rest) = host.strip_prefix("cloud-api.") {
		format!("{subdomain}.{rest}")
	} else if let Some(rest) = host.strip_prefix("api.") {
		format!("{subdomain}.{rest}")
	} else {
		format!("{subdomain}.{host}")
	};
	url.set_host(Some(&next_host))?;
	url.set_path("");
	url.set_query(None);
	url.set_fragment(None);
	Ok(url.as_str().trim_end_matches('/').to_string())
}
