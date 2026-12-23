//! Where a BYOC cluster runs. The cluster's Terraform root holds `.rivet-cluster.json` (the
//! cluster's name, id and organization in Rivet, its cloud and region, the release it runs and the
//! revision last applied), and the cluster's state holds the `deployment` output naming the cloud
//! account and the Kubernetes cluster. Commands build their own kubeconfig from the user's cloud
//! login, so they never read or change kubectl's contexts.

use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use super::{Cloud, tool_output};

/// The file in a Terraform root naming its cluster in Rivet, written by `apply`. A folder holding
/// it is a Rivet root.
pub const RECORD_FILE: &str = ".rivet-cluster.json";

/// The Cloud API path that names an install code's cluster without using the code up.
const DESCRIBE_PATH: &str = "/v2/byoc/install-code/describe";

/// Who a cluster is in Rivet: its name (unique within its organization), its id and its
/// organization's slug, or the organization's id when it has no slug.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
	pub cluster: String,
	pub cluster_id: String,
	pub organization: String,
}

impl Identity {
	/// Refuses values that did not come from Rivet.
	pub fn validate(self) -> Result<Self> {
		if !is_dns_label(&self.cluster) {
			bail!("the cluster name {:?} is not a DNS label", self.cluster);
		}
		if !is_uuid(&self.cluster_id) {
			bail!("the cluster id {:?} is not a UUID", self.cluster_id);
		}
		let organization_valid = !self.organization.is_empty()
			&& self.organization.len() <= 128
			&& self
				.organization
				.bytes()
				.all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_');
		if !organization_valid {
			bail!(
				"the organization {:?} is not a slug or id",
				self.organization
			);
		}
		Ok(Self {
			cluster_id: self.cluster_id.to_lowercase(),
			..self
		})
	}
}

/// What Rivet says about an install code: its cluster, and the cluster's state bucket, so a run
/// holding only the code finds the cluster's state without a Rivet login.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Described {
	#[serde(flatten)]
	pub identity: Identity,
	/// `gs://<name>` or `s3://<name>`; `None` until the creation flow saved one.
	#[serde(default)]
	pub state_bucket: Option<String>,
}

/// A cluster and where it runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cluster {
	pub identity: Identity,
	pub cloud: Cloud,
	/// The GCP project or AWS account the cluster runs in.
	pub account: String,
	pub region: String,
	/// The GKE or EKS cluster's name.
	pub kubernetes_cluster: String,
	pub engine_namespace: String,
	pub actor_node_namespace: String,
	/// Where `deploy` pushes app images by default: the repository apply created, or `None` for
	/// a kit applied before it existed or one using an existing AWS registry.
	pub app_repository: Option<String>,
	/// The records that point the cluster's public hostnames at it; empty for a private cluster.
	pub public_dns: Vec<super::endpoints::PublicRecord>,
}

impl Cluster {
	/// How messages name the cluster: `<organization>/<cluster>`.
	pub fn display_name(&self) -> String {
		format!("{}/{}", self.identity.organization, self.identity.cluster)
	}
}

/// Whether `value` is a UUID in its hyphenated form.
fn is_uuid(value: &str) -> bool {
	let groups: Vec<&str> = value.split('-').collect();
	let lengths = [8, 4, 4, 4, 12];
	groups.len() == lengths.len()
		&& groups.iter().zip(lengths).all(|(group, length)| {
			group.len() == length && group.bytes().all(|byte| byte.is_ascii_hexdigit())
		})
}

fn is_dns_label(value: &str) -> bool {
	let bytes = value.as_bytes();
	!bytes.is_empty()
		&& bytes.len() <= 63
		&& bytes
			.iter()
			.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
		&& bytes[0] != b'-'
		&& bytes[bytes.len() - 1] != b'-'
}

/// The Cloud API's describe endpoint under `cloud_api_url`: HTTPS, or plain HTTP to this machine
/// for a local Cloud API.
pub fn describe_url(cloud_api_url: &str) -> Result<String> {
	let url = reqwest::Url::parse(cloud_api_url)
		.with_context(|| format!("cloud_api_url {cloud_api_url} is not a URL"))?;
	let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
	let origin_only = url.path() == "/"
		&& url.query().is_none()
		&& url.fragment().is_none()
		&& url.username().is_empty()
		&& url.password().is_none();
	if !origin_only || !(url.scheme() == "https" || (url.scheme() == "http" && local)) {
		bail!("cloud_api_url must be an HTTPS origin (plain HTTP only to localhost)");
	}
	Ok(format!(
		"{}{DESCRIBE_PATH}",
		cloud_api_url.trim_end_matches('/')
	))
}

/// What the install code check fails with when Rivet Cloud rejects the code.
pub const INVALID_CODE: &str = "the install code is invalid or expired; create a new one with rivet byoc install-code --cluster <name>, or unset RIVET_BYOC_INSTALL_CODE and run rivet login, then rivet byoc setup without one";

/// Asks Rivet which cluster `code` is for, and its state bucket, without using the code up. The
/// code is sent only in the request body and never printed.
pub async fn describe_install_code(cloud_api_url: &str, code: &str) -> Result<Described> {
	let url = describe_url(cloud_api_url)?;
	let client = reqwest::Client::builder()
		.redirect(reqwest::redirect::Policy::none())
		.timeout(std::time::Duration::from_secs(30))
		.build()?;
	let response = client
		.post(&url)
		.json(&serde_json::json!({ "code": code }))
		.send()
		.await
		.with_context(|| {
			format!("reach Rivet Cloud at {url}; check cloud_api_url and network access")
		})?;
	let status = response.status();
	if matches!(status.as_u16(), 400 | 401 | 410) {
		bail!("{INVALID_CODE}");
	}
	// Rivet Cloud answers a bad code with 400 or 401, so a 404 means the route itself is missing:
	// the Cloud API is older than this CLI.
	if status.as_u16() == 404 {
		bail!(
			"Rivet Cloud at {cloud_api_url} cannot check install codes yet; it runs an older Cloud API than this rivet CLI"
		);
	}
	if !status.is_success() {
		bail!("Rivet Cloud answered HTTP {status} to the install code check at {url}; try again");
	}
	let described: Described = response
		.json()
		.await
		.context("Rivet Cloud's install code check answer is not the expected JSON")?;
	Ok(Described {
		identity: described.identity.validate()?,
		..described
	})
}

/// The cluster record of a Terraform root (`.rivet-cluster.json`) and of its bucket
/// (`cluster.json`): who the cluster is, where it runs, the release it runs and the revision of
/// the root last applied. The revision goes up by one with every upload to the bucket.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
	#[serde(flatten)]
	pub identity: Identity,
	pub cloud: Cloud,
	pub region: String,
	pub release_version: String,
	pub applied_revision: u64,
	/// When the revision was applied, as RFC 3339. `None` before the first setup finished.
	#[serde(default)]
	pub applied_at: Option<String>,
}

impl Record {
	/// Parses a record, refusing an identity that did not come from Rivet.
	pub fn parse(text: &str) -> Result<Self> {
		let record: Record =
			serde_json::from_str(text).context("the cluster record is not the expected JSON")?;
		Ok(Self {
			identity: record.identity.clone().validate()?,
			..record
		})
	}

	pub fn to_json(&self) -> Result<String> {
		Ok(serde_json::to_string_pretty(self)? + "\n")
	}
}

/// Reads the `.rivet-cluster.json` of the Terraform root `root`.
pub fn read_record(root: &Path) -> Result<Option<Record>> {
	let path = root.join(RECORD_FILE);
	let text = match std::fs::read_to_string(&path) {
		Ok(text) => text,
		Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
		Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
	};
	Record::parse(&text)
		.with_context(|| format!("read {}", path.display()))
		.map(Some)
}

/// Writes `record` as the `.rivet-cluster.json` of the Terraform root `root`.
pub fn write_record(root: &Path, record: &Record) -> Result<()> {
	let path = root.join(RECORD_FILE);
	std::fs::write(&path, record.to_json()?).with_context(|| format!("write {}", path.display()))
}

/// The cluster of a Terraform root of `cloud`, from its identity and its state's `deployment`
/// output.
pub fn cluster_from_deployment(
	cloud: Cloud,
	identity: Identity,
	deployment: &serde_json::Value,
) -> Result<Cluster> {
	let text = |pointer: &str| -> Result<String> {
		deployment
			.pointer(pointer)
			.and_then(serde_json::Value::as_str)
			.map(str::to_owned)
			.with_context(|| format!("the cluster's state has no deployment{pointer}"))
	};
	let account = match cloud {
		Cloud::Gcp => text("/gcp_project_id")?,
		Cloud::Aws => text("/aws_account_id")?,
	};
	let leader = text("/leader")?;
	let region = deployment
		.pointer("/regions")
		.and_then(|regions| regions.get(&leader))
		.with_context(|| format!("the cluster's state has no region {leader}"))?;
	let field = |key: &str| -> Result<String> {
		region
			.get(key)
			.and_then(serde_json::Value::as_str)
			.map(str::to_owned)
			.with_context(|| {
				format!("the cluster's state has no deployment/regions/{leader}/{key}")
			})
	};
	Ok(Cluster {
		identity,
		cloud,
		account,
		region: field("region")?,
		kubernetes_cluster: field("cluster")?,
		engine_namespace: field("namespace")?,
		actor_node_namespace: text("/actor_node_namespace")?,
		app_repository: deployment
			.pointer("/app_repository")
			.and_then(serde_json::Value::as_str)
			.filter(|repository| !repository.is_empty())
			.map(str::to_owned),
		public_dns: super::endpoints::public_records(deployment),
	})
}

/// The `deployment` output of a state file's text.
pub fn deployment_from_state(state: &str) -> Result<serde_json::Value> {
	let state: serde_json::Value =
		serde_json::from_str(state).context("the cluster's Terraform state is not JSON")?;
	state
		.pointer("/outputs/deployment/value")
		.cloned()
		.context("the cluster's state has no deployment yet; finish rivet byoc setup first")
}

/// The cluster `record` names, from the `deployment` output of its Terraform state's text.
pub fn load(record: &Record, state: &str) -> Result<Cluster> {
	super::check_state_cluster(state, record)?;
	cluster_from_deployment(
		record.cloud,
		record.identity.clone(),
		&deployment_from_state(state)?,
	)
}

/// The private kubeconfig for `cluster`: the cluster's endpoint and CA as the cloud reports them, and
/// credentials from the cloud CLI's login.
pub fn kubeconfig(cluster: &Cluster, host: &str, ca: &str) -> serde_json::Value {
	const CONTEXT: &str = "rivet-byoc";
	let mut exec = serde_json::json!({
		"apiVersion": "client.authentication.k8s.io/v1beta1",
		"interactiveMode": "Never",
	});
	match cluster.cloud {
		Cloud::Aws => {
			exec["command"] = "aws".into();
			exec["args"] = serde_json::json!([
				"eks",
				"get-token",
				"--cluster-name",
				cluster.kubernetes_cluster,
				"--region",
				cluster.region,
				"--output",
				"json"
			]);
		}
		Cloud::Gcp => {
			exec["command"] = "gke-gcloud-auth-plugin".into();
			exec["args"] = serde_json::json!([]);
		}
	}
	serde_json::json!({
		"apiVersion": "v1",
		"kind": "Config",
		"current-context": CONTEXT,
		// No CA for a GKE DNS endpoint, whose certificate is publicly trusted.
		"clusters": [{ "name": CONTEXT, "cluster": if ca.is_empty() {
			serde_json::json!({ "server": host })
		} else {
			serde_json::json!({ "server": host, "certificate-authority-data": ca })
		} }],
		"users": [{ "name": CONTEXT, "user": { "exec": exec } }],
		"contexts": [{ "name": CONTEXT, "context": { "cluster": CONTEXT, "user": CONTEXT, "namespace": cluster.actor_node_namespace } }],
	})
}

/// Whether `program` can be started at all, so a missing tool gets an install hint instead of a
/// failure further down.
pub async fn installed(program: &str) -> bool {
	match tokio::process::Command::new(program)
		.arg("--version")
		.stdin(std::process::Stdio::null())
		.stdout(std::process::Stdio::null())
		.stderr(std::process::Stdio::null())
		.status()
		.await
	{
		Ok(_) => true,
		Err(error) => error.kind() != std::io::ErrorKind::NotFound,
	}
}

/// Whether `python3` is Python 3.11 or later, the oldest the kit's helpers run on.
async fn python_is_recent() -> bool {
	tokio::process::Command::new("python3")
		.args([
			"-c",
			"import sys; sys.exit(0 if sys.version_info >= (3, 11) else 1)",
		])
		.stdin(std::process::Stdio::null())
		.stdout(std::process::Stdio::null())
		.stderr(std::process::Stdio::null())
		.status()
		.await
		.is_ok_and(|status| status.success())
}

/// Whether `aws --version` reports version 2. Version 1 prints its version to stderr, so both
/// streams are read.
async fn aws_is_v2() -> bool {
	match tokio::process::Command::new("aws")
		.arg("--version")
		.stdin(std::process::Stdio::null())
		.output()
		.await
	{
		Ok(output) => {
			let text = [output.stdout, output.stderr].concat();
			String::from_utf8_lossy(&text)
				.trim_start()
				.starts_with("aws-cli/2.")
		}
		// Can't tell; later commands report their own errors.
		Err(_) => true,
	}
}

/// Fails with how to install the cloud CLI `cloud` needs, and on Google Cloud the plugin kubectl
/// signs in with, when they are missing.
pub async fn check_cloud_cli(cloud: Cloud) -> Result<()> {
	match cloud {
		Cloud::Aws => {
			if !installed("aws").await {
				bail!(
					"the AWS CLI is not installed; install version 2 from https://docs.aws.amazon.com/cli/latest/userguide/getting-started-install.html and sign in with aws sso login (or aws configure)"
				);
			}
			if !aws_is_v2().await {
				bail!(
					"the AWS CLI is version 1; install version 2 from https://docs.aws.amazon.com/cli/latest/userguide/getting-started-install.html"
				);
			}
		}
		Cloud::Gcp => {
			if !installed("gcloud").await {
				bail!(
					"the Google Cloud CLI is not installed; install it from https://cloud.google.com/sdk/docs/install and sign in with gcloud auth login"
				);
			}
			if !installed("gke-gcloud-auth-plugin").await {
				bail!(
					"gke-gcloud-auth-plugin is not installed; install it with: gcloud components install gke-gcloud-auth-plugin"
				);
			}
		}
	}
	Ok(())
}

/// The tools `rivet byoc setup` needs installed, each with how to install it: Python and Docker,
/// which the kit's helpers run (Docker imports the operator image), and, once `cloud` is known,
/// that cloud's CLI. Terraform, Helm and kubectl are not here: rivet byoc downloads its own (see
/// [`super::tools`]).
pub fn apply_tools(cloud: Option<Cloud>) -> Vec<(&'static str, &'static str)> {
	let mut tools = vec![
		(
			"python3",
			"Python 3.11 or later: https://www.python.org/downloads/",
		),
		("docker", DOCKER_INSTALL),
	];
	match cloud {
		None => {}
		Some(Cloud::Aws) => tools.push((
			"aws",
			"AWS CLI version 2: https://docs.aws.amazon.com/cli/latest/userguide/getting-started-install.html",
		)),
		Some(Cloud::Gcp) => {
			tools.push((
				"gcloud",
				"Google Cloud CLI: https://cloud.google.com/sdk/docs/install",
			));
			tools.push((
				"gke-gcloud-auth-plugin",
				"gke-gcloud-auth-plugin: gcloud components install gke-gcloud-auth-plugin",
			));
		}
	}
	tools
}

/// How to install Docker, which imports the operator image into the cluster's registry.
const DOCKER_INSTALL: &str =
	"Docker, running Linux containers: https://docs.docker.com/get-docker/";

/// The message for the tools in `missing`, each with how to install it.
pub fn missing_tools_message(missing: &[&str]) -> String {
	let mut message = String::from(
		"some tools rivet byoc setup needs are not installed. Install them, then run it again:",
	);
	for install in missing {
		message.push_str("\n  ");
		message.push_str(install);
	}
	message
}

/// Fails, listing every missing tool at once, unless all the tools apply runs are installed. Before
/// the cloud is known (`None`), only the tools both clouds need are checked.
pub async fn check_apply_tools(cloud: Option<Cloud>) -> Result<()> {
	check_tools(cloud, true).await
}

/// Like [`check_apply_tools`], without Docker: destroy imports no image, so a cluster whose setup
/// stopped at an unusable Docker can still be destroyed.
pub async fn check_destroy_tools(cloud: Cloud) -> Result<()> {
	check_tools(Some(cloud), false).await
}

async fn check_tools(cloud: Option<Cloud>, docker: bool) -> Result<()> {
	let mut missing = Vec::new();
	for (program, install) in apply_tools(cloud) {
		if program == "docker" && !docker {
			continue;
		}
		let usable = if program == "python3" {
			python_is_recent().await
		} else {
			installed(program).await
		};
		if !usable {
			missing.push(install);
		}
	}
	if !missing.is_empty() {
		bail!("{}", missing_tools_message(&missing));
	}
	if !docker {
		return Ok(());
	}

	// Installed is not enough: the operator image import needs a running daemon.
	let os_type = tokio::process::Command::new("docker")
		.args(["info", "--format", "{{.OSType}}"])
		.stdin(std::process::Stdio::null())
		.stderr(std::process::Stdio::null())
		.output()
		.await;
	match os_type {
		Ok(output) if output.status.success() => {
			if String::from_utf8_lossy(&output.stdout).trim() != "linux" {
				bail!("{DOCKER_NOT_LINUX}");
			}
		}
		_ => bail!("{DOCKER_NOT_RUNNING}"),
	}

	// The operator image import runs docker image push --platform, which older Docker lacks.
	let version = tokio::process::Command::new("docker")
		.args(["version", "--format", "{{.Client.Version}}"])
		.stdin(std::process::Stdio::null())
		.stderr(std::process::Stdio::null())
		.output()
		.await;
	if let Ok(output) = version
		&& let Some(message) = docker_too_old(String::from_utf8_lossy(&output.stdout).trim())
	{
		bail!("{message}");
	}
	Ok(())
}

/// The oldest Docker major version apply works with, as the docs say.
pub const DOCKER_MIN_MAJOR: u32 = 27;

/// What apply fails with when the Docker client's version `version` (from
/// `docker version --format {{.Client.Version}}`, such as `27.3.1` or `20.10.24+dfsg1`) is older
/// than [`DOCKER_MIN_MAJOR`]. A version that cannot be read is let through.
pub fn docker_too_old(version: &str) -> Option<String> {
	let major: u32 = version
		.trim()
		.trim_start_matches('v')
		.split(|c: char| !c.is_ascii_digit())
		.next()?
		.parse()
		.ok()?;
	(major < DOCKER_MIN_MAJOR).then(|| {
		format!(
			"Docker {} is too old; rivet byoc needs Docker {DOCKER_MIN_MAJOR} or newer. Update Docker (https://docs.docker.com/engine/install/), then run it again",
			version.trim()
		)
	})
}

/// What apply fails with when Docker is installed but its daemon does not answer.
pub const DOCKER_NOT_RUNNING: &str = "Docker is installed but not running. Start Docker (Docker Desktop, or the docker service), then run rivet byoc setup again";

/// What apply fails with when Docker runs Windows containers.
pub const DOCKER_NOT_LINUX: &str = "Docker is running Windows containers; switch it to Linux containers, then run rivet byoc setup again";

/// Fails with what to do unless the cloud login can use `account`, the AWS account or Google Cloud
/// project the kit's settings create the cluster in: an expired login, another AWS account, or a
/// project the login cannot use. Checked before Terraform, whose own errors are hard to read.
pub async fn check_login(cloud: Cloud, account: &str) -> Result<()> {
	match cloud {
		Cloud::Aws => {
			let login = tool_output(
				"aws",
				&[
					"sts",
					"get-caller-identity",
					"--query",
					"Account",
					"--output",
					"text",
					"--no-cli-pager",
				],
				None,
			)
			.await
			.map_err(|error| anyhow::anyhow!(account_error(cloud, account, &error.to_string())))?;
			if login.trim() != account {
				bail!(
					"your AWS login is for account {}, but this cluster is in account {account}; set AWS_PROFILE to a profile for {account}, then try again",
					login.trim()
				);
			}
		}
		Cloud::Gcp => {
			tool_output(
				"gcloud",
				&["projects", "describe", account, "--format=value(projectId)"],
				None,
			)
			.await
			.map_err(|error| anyhow::anyhow!(account_error(cloud, account, &error.to_string())))?;
		}
	}
	Ok(())
}

/// Why the cloud CLI could not use `account` before an apply, from its error `error`.
pub fn account_error(cloud: Cloud, account: &str, error: &str) -> String {
	let place = match cloud {
		Cloud::Gcp => format!("Google Cloud project {account}"),
		Cloud::Aws => format!("AWS account {account}"),
	};
	let sign_in = sign_in_command(cloud);
	match failure(error) {
		Failure::Expired => {
			format!("your cloud login has expired or is missing; run {sign_in}, then try again")
		}
		Failure::Denied | Failure::Missing => format!(
			"your cloud login cannot use {place}, where this cluster is created; sign in with an account that has access, or ask for access"
		),
		Failure::Other => format!(
			"could not check your cloud login for {place}; check your network and run {sign_in}{}",
			cloud_said(&without_accounts(error))
		),
	}
}

/// A cloud CLI's error `error`, on its own dimmed line after ours. When it already ends with a
/// tool's text (from the tool runner's error), that is shown as is; otherwise it gets a `cloud CLI`
/// prefix.
fn cloud_said(error: &str) -> String {
	if error.contains('\n') {
		format!(": {error}")
	} else {
		format!(".{}", super::tool_said("cloud CLI", error))
	}
}

/// A cloud CLI's error text with every email address, such as the signed-in account gcloud names,
/// replaced by "your account".
pub fn without_accounts(error: &str) -> String {
	error
		.split(' ')
		.map(|word| {
			let bare = word.trim_matches(|character: char| "[]()<>'\",.:;".contains(character));
			let is_email = bare
				.split_once('@')
				.is_some_and(|(user, domain)| !user.is_empty() && domain.contains('.'));
			if is_email {
				word.replace(bare, "your account")
			} else {
				word.to_owned()
			}
		})
		.collect::<Vec<_>>()
		.join(" ")
}

/// What a cloud CLI's error says went wrong.
enum Failure {
	Expired,
	Denied,
	Missing,
	Other,
}

fn failure(error: &str) -> Failure {
	let lower = error.to_ascii_lowercase();
	let expired = [
		"reauthentication",
		"refreshing your current auth tokens",
		"invalid_grant",
		"gcloud auth login",
		"token has expired",
		"expiredtoken",
		"sso session",
		"unable to locate credentials",
		"you do not currently have an active account",
	];
	let denied = [
		"permission_denied",
		"permission denied",
		"does not have permission",
		"403",
		"accessdenied",
		"not authorized",
	];
	let missing = [
		"not_found",
		"not found",
		"resourcenotfoundexception",
		"no cluster named",
	];
	if expired.iter().any(|needle| lower.contains(needle)) {
		Failure::Expired
	} else if denied.iter().any(|needle| lower.contains(needle)) {
		Failure::Denied
	} else if missing.iter().any(|needle| lower.contains(needle)) {
		Failure::Missing
	} else {
		Failure::Other
	}
}

/// How to sign in to `cloud`'s CLI again.
fn sign_in_command(cloud: Cloud) -> &'static str {
	match cloud {
		Cloud::Gcp => "gcloud auth login",
		Cloud::Aws => "aws sso login (or set AWS_PROFILE)",
	}
}

/// Fails unless Google Cloud's application default credentials, which the cluster's setup uses,
/// are signed in. The token it prints is read and dropped, never shown.
pub async fn check_gcp_application_default() -> Result<()> {
	if tool_output(
		"gcloud",
		&["auth", "application-default", "print-access-token"],
		None,
	)
	.await
	.is_err()
	{
		bail!(
			"Google Cloud application default credentials are not set up; run: gcloud auth application-default login"
		);
	}
	Ok(())
}

/// Why the cloud CLI could not find `cluster`, from its error `error`: the login expired, the
/// login cannot read the account, or the cluster is gone, each with what to do.
pub fn lookup_error(cluster: &Cluster, error: &str) -> String {
	let sign_in = sign_in_command(cluster.cloud);
	let place = match cluster.cloud {
		Cloud::Gcp => format!("Google Cloud project {}", cluster.account),
		Cloud::Aws => format!("AWS account {} in {}", cluster.account, cluster.region),
	};
	match failure(error) {
		Failure::Expired => {
			format!("your cloud login has expired or is missing; run {sign_in}, then try again")
		}
		Failure::Denied => format!(
			"your cloud login cannot read {place}, where {} runs; sign in with an account that has access, or ask for access",
			cluster.display_name()
		),
		Failure::Missing => format!(
			"{} is not in {place}; it may have been deleted, or this folder is for another cluster",
			cluster.display_name()
		),
		Failure::Other => format!(
			"could not look up {} in {place}; check your network and run {sign_in}{}",
			cluster.display_name(),
			cloud_said(&without_accounts(error))
		),
	}
}

/// How kubectl and Helm reach a cluster: a private kubeconfig for a linked cluster, deleted when
/// dropped, or a context of the user's own kubeconfig named with `--kube-context`.
pub enum Kube {
	Linked {
		_directory: tempfile::TempDir,
		path: String,
	},
	Context(String),
}

impl Kube {
	/// Checks that the cloud login reaches `cluster`'s account and cluster, and writes its kubeconfig.
	pub async fn open(cluster: &Cluster) -> Result<Self> {
		Self::open_with(cluster, false).await
	}

	/// [`Self::open`]; with `dns_endpoint`, a GKE cluster whose DNS endpoint takes traffic from
	/// outside Google Cloud is reached through it instead of its IP endpoint, which may only allow
	/// listed networks.
	pub async fn open_with(cluster: &Cluster, dns_endpoint: bool) -> Result<Self> {
		check_cloud_cli(cluster.cloud).await?;
		let (host, ca) = match cluster.cloud {
			Cloud::Aws => {
				let account = tool_output(
					"aws",
					&[
						"sts",
						"get-caller-identity",
						"--query",
						"Account",
						"--output",
						"text",
						"--no-cli-pager",
					],
					None,
				)
				.await
				.context("check your AWS login; run aws sso login or set AWS_PROFILE")?;
				if account.trim() != cluster.account {
					bail!(
						"your AWS login is for account {}, but {} runs in {}; set AWS_PROFILE",
						account.trim(),
						cluster.display_name(),
						cluster.account
					);
				}
				let described = tool_output(
					"aws",
					&[
						"eks",
						"describe-cluster",
						"--name",
						&cluster.kubernetes_cluster,
						"--region",
						&cluster.region,
						"--query",
						"cluster.{host:endpoint,ca:certificateAuthority.data}",
						"--output",
						"json",
						"--no-cli-pager",
					],
					None,
				)
				.await
				.map_err(|error| anyhow::anyhow!(lookup_error(cluster, &error.to_string())))?;
				let described: serde_json::Value = serde_json::from_str(&described)?;
				(
					described["host"].as_str().unwrap_or_default().to_owned(),
					described["ca"].as_str().unwrap_or_default().to_owned(),
				)
			}
			Cloud::Gcp => {
				let described = tool_output(
					"gcloud",
					&[
						"container",
						"clusters",
						"describe",
						&cluster.kubernetes_cluster,
						"--project",
						&cluster.account,
						"--region",
						&cluster.region,
						"--format=json(endpoint,masterAuth.clusterCaCertificate,controlPlaneEndpointsConfig.dnsEndpointConfig)",
					],
					None,
				)
				.await
				.map_err(|error| anyhow::anyhow!(lookup_error(cluster, &error.to_string())))?;
				let described: serde_json::Value = serde_json::from_str(&described)?;
				let dns = described.pointer("/controlPlaneEndpointsConfig/dnsEndpointConfig");
				let dns_host = dns
					.filter(|dns| dns["allowExternalTraffic"].as_bool() == Some(true))
					.and_then(|dns| dns["endpoint"].as_str())
					.filter(|host| !host.is_empty());
				if dns_endpoint && let Some(host) = dns_host {
					return Self::write(cluster, &format!("https://{host}"), "");
				}
				let endpoint = described["endpoint"].as_str().unwrap_or_default();
				(
					if endpoint.is_empty() {
						String::new()
					} else {
						format!("https://{endpoint}")
					},
					described
						.pointer("/masterAuth/clusterCaCertificate")
						.and_then(serde_json::Value::as_str)
						.unwrap_or_default()
						.to_owned(),
				)
			}
		};
		if host.is_empty() || ca.is_empty() {
			bail!(
				"the cloud reported no endpoint or CA for {}",
				cluster.kubernetes_cluster
			);
		}

		Self::write(cluster, &host, &ca)
	}

	/// Writes the private kubeconfig reaching `host`; `ca` is empty for a publicly trusted one.
	fn write(cluster: &Cluster, host: &str, ca: &str) -> Result<Self> {
		let directory = tempfile::Builder::new().prefix("rivet-byoc-").tempdir()?;
		let path = directory.path().join("kubeconfig.json");
		let mut options = std::fs::OpenOptions::new();
		options.write(true).create_new(true);
		#[cfg(unix)]
		{
			use std::os::unix::fs::OpenOptionsExt;
			options.mode(0o600);
		}
		let mut file = options.open(&path)?;
		std::io::Write::write_all(
			&mut file,
			kubeconfig(cluster, host, ca).to_string().as_bytes(),
		)?;
		super::kube_error::register(
			&path.display().to_string(),
			super::kube_error::ClusterInfo {
				cloud: cluster.cloud,
				name: cluster.kubernetes_cluster.clone(),
				region: cluster.region.clone(),
				account: cluster.account.clone(),
				endpoint: host.to_owned(),
			},
		);
		Ok(Self::Linked {
			path: path.display().to_string(),
			_directory: directory,
		})
	}

	/// kubectl's `args`, reaching this cluster.
	pub fn kubectl<'a>(&'a self, args: &[&'a str]) -> Vec<&'a str> {
		// The connection flags go last, so a failure is reported by the tool's subcommand.
		let mut all = args.to_vec();
		match self {
			Self::Linked { path, .. } => all.extend(["--kubeconfig", path.as_str()]),
			Self::Context(context) => all.extend(["--context", context.as_str()]),
		}
		all
	}

	/// Helm's `args`, reaching this cluster.
	pub fn helm<'a>(&'a self, args: &[&'a str]) -> Vec<&'a str> {
		// The connection flags go last, so a failure is reported by the tool's subcommand.
		let mut all = args.to_vec();
		match self {
			Self::Linked { path, .. } => all.extend(["--kubeconfig", path.as_str()]),
			Self::Context(context) => all.extend(["--kube-context", context.as_str()]),
		}
		all
	}
}
