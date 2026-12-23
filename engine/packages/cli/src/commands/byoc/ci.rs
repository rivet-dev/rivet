//! `rivet byoc ci setup`: sets up GitHub Actions to deploy the app in the current git repository
//! to a BYOC cluster on every push to one branch. It does what the "Deploy from CI" guide does by
//! hand: a cloud identity only GitHub Actions runs of that repository and branch can use (through
//! GitHub's OIDC token, no keys), push access to the cluster's app registry, access to this one
//! cluster, deploy-only Kubernetes RBAC, and the workflow file. Every step is safe to run again,
//! so running setup again repairs it.

use std::path::{Path, PathBuf};

use anstyle::{AnsiColor, Style};
use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use sha2::{Digest, Sha256};

use super::api::Rivet;
use super::cluster::{self, Cluster, Kube};
use super::{Cloud, bucket, prompt_cancelled, tool_output, work};
use crate::{
	terminal::is_interactive,
	util::{color_enabled, stderr_color_enabled},
};

/// What everything this command creates is named after.
pub const NAME: &str = "rivet-byoc-deploy";
/// The workflow file, relative to the repository's root.
pub const WORKFLOW_PATH: &str = ".github/workflows/rivet-byoc-deploy.yaml";

// What the workflow runs while it holds the cloud credentials, pinned so a moved tag or a new
// release can't change it. Bump them together, by commit SHA (dereferenced from the release tag)
// and image digest, and keep the version comments in step.
const CHECKOUT: &str = "actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1";
const GCP_AUTH: &str =
	"google-github-actions/auth@9f7340860df7cdfaba9f643d21e26ff0024a5e77 # v3.1.0";
const SETUP_GCLOUD: &str =
	"google-github-actions/setup-gcloud@aa5489c8933f4cc7a4f7d45035b3b1440c9c10db # v3.0.1";
const GCLOUD_VERSION: &str = "596.0.1";
const AWS_CREDENTIALS: &str =
	"aws-actions/configure-aws-credentials@789683517d297d8e6dae7a179e3ab5483a61a739 # v6.3.3";
const SETUP_BUILDX: &str =
	"docker/setup-buildx-action@f87e5991a6d7451dcb8d9637bfbc97413f497069 # v4.4.1";
const BUILDX_VERSION: &str = "v0.39.1";
const BUILDKIT_IMAGE: &str =
	"moby/buildkit:v0.35.2@sha256:806a47f64ca083ba5729962932a9a5221cce2caf09948e20e671161835091f0c";
/// GitHub's OIDC issuer.
const GITHUB_ISSUER: &str = "https://token.actions.githubusercontent.com";
/// Google Cloud's role for finding and connecting to GKE clusters (`container.clusters.get`,
/// `.list` and `.connect`), which grants nothing inside them: the RBAC below decides that.
const GCP_CLUSTER_ROLE: &str = "roles/container.clusterViewer";
/// How the provider maps a token to its `google.subject`: GitHub's sub.
const GCP_SUBJECT_MAPPING: &str = "assertion.sub";
/// The longest `google.subject` Google Cloud accepts, in bytes.
pub const GCP_SUBJECT_MAX: usize = 127;
/// The longest Google Cloud service account id, workload identity provider id and AWS role name.
const GCP_SERVICE_ACCOUNT_MAX: usize = 30;
const GCP_PROVIDER_MAX: usize = 32;
const AWS_ROLE_MAX: usize = 64;

#[derive(Parser)]
pub struct CiOpts {
	#[command(subcommand)]
	action: Action,
}

#[derive(Subcommand)]
enum Action {
	/// Set up GitHub Actions in this git repository to deploy to your cluster on every push to a
	/// branch: a cloud identity only that repository and branch can use, its access to the
	/// cluster, and the workflow file
	Setup(Opts),
	/// Remove what setup created for this git repository: the cloud identity, its access, its
	/// Kubernetes RBAC and the workflow file
	Teardown(Opts),
}

#[derive(Parser)]
struct Opts {
	/// Don't ask to confirm.
	#[arg(long)]
	yes: bool,
	/// The Rivet organization, when your login belongs to several. Without it a terminal asks,
	/// starting on the one you last used.
	#[arg(long, env = "RIVET_ORG")]
	org: Option<String>,
}

impl CiOpts {
	pub async fn execute(self) -> Result<()> {
		match self.action {
			Action::Setup(opts) => setup(opts).await,
			Action::Teardown(opts) => teardown(opts).await,
		}
	}
}

/// A GitHub repository, from the `origin` remote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitHubRepo {
	pub owner: String,
	pub repo: String,
}

impl GitHubRepo {
	/// `owner/repo`.
	pub fn slug(&self) -> String {
		format!("{}/{}", self.owner, self.repo)
	}
}

/// The nearest folder at or above `cwd` holding `.git`. The search stops before `home` and every
/// folder above it (`~`, `/home`, `/`), so a stray repository there is never used.
pub fn find_git_root(cwd: &Path, home: Option<&Path>) -> Option<PathBuf> {
	for dir in cwd.ancestors() {
		if dir.parent().is_none() || home.is_some_and(|home| home.starts_with(dir)) {
			return None;
		}
		if dir.join(".git").exists() {
			return Some(dir.to_path_buf());
		}
	}
	None
}

/// The GitHub repository a remote URL names, over HTTPS or SSH; `None` for any other host.
pub fn parse_github_remote(url: &str) -> Option<GitHubRepo> {
	let url = url.trim();
	let path = if let Some(path) = url.strip_prefix("git@github.com:") {
		path
	} else {
		let rest = ["https://", "http://", "ssh://", "git://"]
			.iter()
			.find_map(|scheme| url.strip_prefix(scheme))?;
		let (authority, path) = rest.split_once('/')?;
		let host = authority.rsplit('@').next()?;
		let host = host.split(':').next()?;
		if !host.eq_ignore_ascii_case("github.com") && !host.eq_ignore_ascii_case("www.github.com")
		{
			return None;
		}
		path
	};
	let path = path.trim_end_matches('/');
	let path = path.strip_suffix(".git").unwrap_or(path);
	let (owner, repo) = path.split_once('/')?;
	let valid = |part: &str| {
		!part.is_empty()
			&& part
				.chars()
				.all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
	};
	(valid(owner) && valid(repo)).then(|| GitHubRepo {
		owner: owner.to_owned(),
		repo: repo.to_owned(),
	})
}

/// The name of one CI identity, `rivet-byoc-deploy-<cluster>-<hash>` within `max` characters
/// (the cluster part cut when needed). The hash covers the cluster, the GitHub repository's id and
/// the branch, so each repository and branch deploying to a cluster gets its own identity, and a
/// renamed repository keeps it.
pub fn identity_name(cluster: &str, repo_id: u64, branch: &str, max: usize) -> String {
	let digest = Sha256::digest(format!("{cluster}\n{repo_id}\n{branch}").as_bytes());
	let hash = hex::encode(&digest[..3]);
	let head = format!("{NAME}-{cluster}");
	let room = max - hash.len() - 1;
	let head = if head.len() <= room {
		head.as_str()
	} else {
		head[..room].trim_end_matches('-')
	};
	format!("{head}-{hash}")
}

/// The cluster's app registry on Google Cloud, from its URL
/// `<location>-docker.pkg.dev/<project>/<repository>/<path>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GcpRegistry {
	pub location: String,
	pub project: String,
	pub repository: String,
}

pub fn parse_gcp_registry(url: &str) -> Option<GcpRegistry> {
	let mut parts = url.split('/');
	let location = parts.next()?.strip_suffix("-docker.pkg.dev")?;
	let project = parts.next()?;
	let repository = parts.next()?;
	(!location.is_empty() && !project.is_empty() && !repository.is_empty()).then(|| GcpRegistry {
		location: location.to_owned(),
		project: project.to_owned(),
		repository: repository.to_owned(),
	})
}

/// The ECR repository ARN of an app registry URL `<account>.dkr.ecr.<region>.amazonaws.com/<name>`.
pub fn ecr_repository_arn(url: &str) -> Option<String> {
	let (host, name) = url.split_once('/')?;
	let (account, rest) = host.split_once(".dkr.ecr.")?;
	let region = rest.strip_suffix(".amazonaws.com")?;
	(!account.is_empty() && !region.is_empty() && !name.is_empty())
		.then(|| format!("arn:aws:ecr:{region}:{account}:repository/{name}"))
}

/// Everything the setup creates, worked out before anything changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
	/// The cluster's name in Rivet.
	pub cluster: String,
	/// The repository as GitHub spells it.
	pub repo: GitHubRepo,
	/// GitHub's id of the repository, which a rename or a new repository under the old name
	/// doesn't carry over.
	pub repo_id: u64,
	/// GitHub's id of the repository's owner.
	pub repo_owner_id: u64,
	/// What GitHub starts the sub claim of the repository's tokens with, such as
	/// `repo:acme@1/app@2` (immutable subjects) or `repo:acme/app`.
	pub subject_prefix: String,
	pub branch: String,
	pub cloud: Cloud,
	/// The Google Cloud project or AWS account the cluster runs in.
	pub account: String,
	pub region: String,
	/// The GKE or EKS cluster's name.
	pub kubernetes_cluster: String,
	pub registry: String,
	pub engine_namespace: String,
	pub actor_node_namespace: String,
	/// Where the operator runs, and where deploy writes its build ConfigMaps.
	pub operator_namespace: String,
	/// The service account id or IAM role name.
	pub identity_name: String,
	/// Google Cloud only: the workload identity provider id.
	pub provider: String,
	/// The cluster's machines are arm64, so CI builds on an arm64 runner.
	pub arm64: bool,
}

impl Plan {
	pub fn new(
		cluster: &Cluster,
		repo: GitHubRepo,
		(repo_id, repo_owner_id): (u64, u64),
		branch: String,
		operator_namespace: String,
	) -> Result<Self> {
		let registry = cluster.app_repository.clone().with_context(|| {
			format!(
				"cluster {} has no app registry; update it with rivet byoc upgrade",
				cluster.identity.cluster
			)
		})?;
		let name = &cluster.identity.cluster;
		let plan = Self {
			identity_name: match cluster.cloud {
				Cloud::Gcp => identity_name(name, repo_id, &branch, GCP_SERVICE_ACCOUNT_MAX),
				Cloud::Aws => identity_name(name, repo_id, &branch, AWS_ROLE_MAX),
			},
			provider: identity_name(name, repo_id, &branch, GCP_PROVIDER_MAX),
			cluster: name.clone(),
			subject_prefix: format!("repo:{}", repo.slug()),
			arm64: false,
			repo,
			repo_id,
			repo_owner_id,
			branch,
			cloud: cluster.cloud,
			account: cluster.account.clone(),
			region: cluster.region.clone(),
			kubernetes_cluster: cluster.kubernetes_cluster.clone(),
			registry,
			engine_namespace: cluster.engine_namespace.clone(),
			actor_node_namespace: cluster.actor_node_namespace.clone(),
			operator_namespace,
		};
		plan.check_subject()?;
		Ok(plan)
	}

	/// Sets the sub claim prefix GitHub uses for the repository.
	pub fn with_subject_prefix(mut self, prefix: String) -> Result<Self> {
		self.subject_prefix = prefix;
		self.check_subject()?;
		Ok(self)
	}

	fn check_subject(&self) -> Result<()> {
		if self.cloud == Cloud::Gcp && self.subject().len() > GCP_SUBJECT_MAX {
			bail!(
				"the repository and branch name are too long for Google Cloud: GitHub's token names them as {} ({} bytes, at most {GCP_SUBJECT_MAX}); deploy from a branch with a shorter name",
				self.subject(),
				self.subject().len()
			);
		}
		Ok(())
	}

	/// The sub claim of GitHub's OIDC token for a push to the branch.
	pub fn subject(&self) -> String {
		format!("{}:ref:refs/heads/{}", self.subject_prefix, self.branch)
	}

	pub fn service_account(&self) -> String {
		format!(
			"{}@{}.iam.gserviceaccount.com",
			self.identity_name, self.account
		)
	}

	pub fn role_arn(&self) -> String {
		format!("arn:aws:iam::{}:role/{}", self.account, self.identity_name)
	}

	/// The Google Cloud workload identity provider's resource name.
	pub fn provider_name(&self, project_number: &str) -> String {
		format!(
			"projects/{project_number}/locations/global/workloadIdentityPools/{NAME}/providers/{}",
			self.provider
		)
	}

	/// The namespaces the RBAC is in, in order.
	pub fn namespaces(&self) -> [&str; 3] {
		[
			&self.actor_node_namespace,
			&self.engine_namespace,
			&self.operator_namespace,
		]
	}

	fn namespaces_label(&self) -> String {
		let [nodes, engine, operator] = self.namespaces();
		format!("{nodes}, {engine} and {operator}")
	}
}

/// The workflow file in the repository: missing, as setup writes it, or changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Workflow {
	Missing,
	Same,
	Changed,
}

impl Workflow {
	fn read(path: &Path, rendered: &str) -> Result<Self> {
		match std::fs::read_to_string(path) {
			Ok(text) if text == rendered => Ok(Workflow::Same),
			Ok(_) => Ok(Workflow::Changed),
			Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Workflow::Missing),
			Err(error) => Err(error).with_context(|| format!("read {}", path.display())),
		}
	}
}

/// Styles terminal output, or leaves it plain when color is off.
#[derive(Clone, Copy, Debug)]
pub struct Paint(pub bool);

impl Paint {
	fn stdout() -> Self {
		Paint(color_enabled())
	}

	fn with(self, style: Style, text: &str) -> String {
		if self.0 {
			format!("{}{text}{}", style.render(), style.render_reset())
		} else {
			text.to_owned()
		}
	}

	/// What the user confirms: names of things.
	fn bold(self, text: &str) -> String {
		self.with(Style::new().bold(), text)
	}

	/// Details.
	fn dim(self, text: &str) -> String {
		self.with(Style::new().dimmed(), text)
	}

	/// A summary line's label, padded so the values line up.
	fn label(self, text: &str) -> String {
		self.with(
			Style::new().fg_color(Some(AnsiColor::Cyan.into())),
			&format!("{text:<LABEL_WIDTH$}"),
		)
	}

	fn warn(self, text: &str) -> String {
		self.with(Style::new().fg_color(Some(AnsiColor::Yellow.into())), text)
	}
}

/// The widest summary label, "Service account", and a space.
const LABEL_WIDTH: usize = 16;

impl Plan {
	/// The identity's summary label and name.
	fn identity_parts(&self) -> (&'static str, String) {
		match self.cloud {
			Cloud::Gcp => ("Service account", self.service_account()),
			Cloud::Aws => ("IAM role", self.identity_name.clone()),
		}
	}

	fn namespaces_list(&self) -> String {
		self.namespaces().join(", ")
	}
}

/// What setup will do, shown before it asks to continue. Every step runs, each a no-op when its
/// part is already in place.
pub fn summary(plan: &Plan, workflow: Workflow, paint: Paint) -> String {
	let (kind, identity) = plan.identity_parts();
	// Under the value: "  • ", the label, and a space.
	let indent = " ".repeat(5 + LABEL_WIDTH);
	format!(
		"{title}\n  \
		 • {kind} {identity}\n\
		 {indent}{who}\n  \
		 • {access} push to {registry}, connect to {cluster}\n  \
		 • {kube} deploy-only in {namespaces}\n  \
		 • {file} {path}{note}\n",
		title = paint.bold("This will set up:"),
		kind = paint.label(kind),
		identity = paint.bold(&identity),
		who = paint.dim(&format!(
			"only GitHub Actions on {}@{} can use it (OIDC, no keys)",
			plan.repo.slug(),
			plan.branch
		)),
		access = paint.label("Cloud access"),
		registry = plan.registry,
		cluster = plan.kubernetes_cluster,
		kube = paint.label("Kubernetes"),
		namespaces = plan.namespaces_list(),
		file = paint.label("Workflow"),
		path = paint.bold(WORKFLOW_PATH),
		note = match workflow {
			Workflow::Changed => format!(" {}", paint.warn("(replaces the current one)")),
			_ => String::new(),
		},
	)
}

/// What teardown will remove, shown before it asks to continue; `None` when nothing is there.
pub fn teardown_summary(
	plan: &Plan,
	identity: bool,
	rbac: bool,
	workflow: Workflow,
	paint: Paint,
) -> Option<String> {
	if !identity && !rbac && workflow == Workflow::Missing {
		return None;
	}
	let mut text = format!("{}\n", paint.bold("This will remove:"));
	if identity {
		let (kind, name) = plan.identity_parts();
		text.push_str(&format!(
			"  • {} {} {}\n",
			paint.label(kind),
			paint.bold(&name),
			paint.dim("and its registry and cluster access")
		));
	}
	if rbac {
		text.push_str(&format!(
			"  • {} deploy-only access in {}\n",
			paint.label("Kubernetes"),
			plan.namespaces_list()
		));
	}
	if workflow != Workflow::Missing {
		text.push_str(&format!(
			"  • {} {}{}\n",
			paint.label("Workflow"),
			paint.bold(WORKFLOW_PATH),
			match workflow {
				Workflow::Changed => format!(" {}", paint.warn("(differs from what setup writes)")),
				_ => String::new(),
			}
		));
	}
	Some(text)
}

/// Whether this identity is in the cloud: `(all of it, any of it)`. On Google Cloud that is the
/// service account and its workload identity provider; on AWS the role and its access entry.
async fn identity_present(plan: &Plan) -> Result<(bool, bool)> {
	let (first, second) = match plan.cloud {
		Cloud::Gcp => {
			let service_account = plan.service_account();
			let (account, provider) = tokio::join!(
				gcp_service_account_exists(&plan.account, &service_account),
				gcp_provider_state(plan),
			);
			(account?, provider?.is_some_and(|state| state != "DELETED"))
		}
		Cloud::Aws => {
			let arn = plan.role_arn();
			let role_args = [
				"iam",
				"get-role",
				"--role-name",
				&plan.identity_name,
				"--no-cli-pager",
			];
			let entry_args = [
				"eks",
				"describe-access-entry",
				"--cluster-name",
				&plan.kubernetes_cluster,
				"--region",
				&plan.region,
				"--principal-arn",
				&arn,
				"--no-cli-pager",
			];
			let (role, entry) = tokio::join!(lookup("aws", &role_args), lookup("aws", &entry_args));
			(role?.is_some(), entry?.is_some())
		}
	};
	Ok((first && second, first || second))
}

/// How many of the identity's three RoleBindings exist.
async fn rbac_present(kube: &Kube, plan: &Plan) -> Result<usize> {
	let checks = plan.namespaces().map(|namespace| async move {
		tool_output(
			"kubectl",
			&kube.kubectl(&[
				"get",
				"rolebinding",
				&plan.identity_name,
				"--namespace",
				namespace,
				"--ignore-not-found",
				"-o",
				"name",
			]),
			None,
		)
		.await
	});
	let found = futures_util::future::try_join_all(checks).await?;
	Ok(found.iter().filter(|name| !name.trim().is_empty()).count())
}

/// The Kubernetes access the identity gets: deploys in the actor node namespace, the control
/// plane's API through the service proxy, and creating build ConfigMaps. The Roles and the
/// admission policy are shared by every CI identity of the cluster and never removed; each
/// identity has its own RoleBindings.
pub fn render_rbac(plan: &Plan) -> String {
	let subject = match plan.cloud {
		Cloud::Gcp => format!(
			"  - apiGroup: rbac.authorization.k8s.io\n    kind: User\n    name: {}\n",
			plan.service_account()
		),
		Cloud::Aws => format!(
			"  - apiGroup: rbac.authorization.k8s.io\n    kind: Group\n    name: {}\n",
			plan.identity_name
		),
	};
	let binding = |namespace: &str| {
		format!(
			r#"---
apiVersion: rbac.authorization.k8s.io/v1
kind: RoleBinding
metadata:
  name: {name}
  namespace: {namespace}
subjects:
{subject}roleRef:
  apiGroup: rbac.authorization.k8s.io
  kind: Role
  name: {NAME}
"#,
			name = plan.identity_name,
		)
	};
	let nodes = &plan.actor_node_namespace;
	let engine = &plan.engine_namespace;
	let operator = &plan.operator_namespace;
	format!(
		r#"apiVersion: rbac.authorization.k8s.io/v1
kind: Role
metadata:
  name: {NAME}
  namespace: {nodes}
rules:
  - apiGroups: [""]
    resources: [configmaps]
    resourceNames: [rivet-byoc]
    verbs: [get]
  # Helm keeps each release in a Secret it lists by label, and the chart writes the node token
  # Secret; deploy also reads the token and checks the --secret names exist. None of these names
  # are known ahead, so the access cannot be limited by name.
  - apiGroups: [""]
    resources: [secrets]
    verbs: [get, list, create, update, patch, delete]
  - apiGroups: [""]
    resources: [services, serviceaccounts]
    verbs: [get, create, update, patch, delete]
  - apiGroups: [""]
    resources: [pods]
    verbs: [list]
  # Only read when a rollout fails, to say why.
  - apiGroups: [""]
    resources: [pods/log]
    verbs: [get]
  - apiGroups: [""]
    resources: [events]
    verbs: [list]
  - apiGroups: [apps]
    resources: [replicasets]
    verbs: [list]
  - apiGroups: [apps]
    resources: [deployments]
    verbs: [get, list, watch, create, update, patch, delete]
  - apiGroups: [autoscaling]
    resources: [horizontalpodautoscalers]
    verbs: [get, create, update, patch, delete]
  - apiGroups: [policy]
    resources: [poddisruptionbudgets]
    verbs: [get, create, update, patch, delete]
{nodes_binding}---
# The control plane's API (port 6420) through the API server's service proxy, and nothing else
# in this namespace: no pods, no other ports.
apiVersion: rbac.authorization.k8s.io/v1
kind: Role
metadata:
  name: {NAME}
  namespace: {engine}
rules:
  - apiGroups: [""]
    resources: [services/proxy]
    resourceNames: ["rivet-engine:6420"]
    verbs: [get, create, update, patch, delete]
{engine_binding}---
# deploy records each build as a new ConfigMap rivet-build-<digest> here. Create only: CI can't
# change the operator's own ConfigMaps. Kubernetes can't limit create by name.
apiVersion: rbac.authorization.k8s.io/v1
kind: Role
metadata:
  name: {NAME}
  namespace: {operator}
rules:
  - apiGroups: [""]
    resources: [configmaps]
    verbs: [create]
{operator_binding}{policy}"#,
		nodes_binding = binding(nodes),
		engine_binding = binding(engine),
		operator_binding = binding(operator),
		policy = render_admission_policy(nodes),
	)
}

/// The capabilities Kubernetes' baseline Pod Security level lets a container add.
const BASELINE_CAPABILITIES: &str = "'AUDIT_WRITE', 'CHOWN', 'DAC_OVERRIDE', 'FOWNER', 'FSETID', 'KILL', 'MKNOD', 'NET_BIND_SERVICE', 'SETFCAP', 'SETGID', 'SETPCAP', 'SETUID', 'SYS_CHROOT'";

/// An admission policy that holds every CI identity (a user or group named `rivet-byoc-deploy-*`)
/// to the baseline Pod Security level in the actor node namespace: no privileged containers, host
/// namespaces, host paths or ports, or extra capabilities, which would reach the Kubernetes node.
/// Only CI's own requests are checked, so nothing else in the cluster changes.
pub fn render_admission_policy(nodes: &str) -> String {
	format!(
		r#"---
apiVersion: admissionregistration.k8s.io/v1
kind: ValidatingAdmissionPolicy
metadata:
  name: {NAME}
spec:
  failurePolicy: Fail
  matchConstraints:
    resourceRules:
      - apiGroups: [""]
        apiVersions: ["*"]
        operations: [CREATE, UPDATE]
        resources: [pods]
      - apiGroups: [apps]
        apiVersions: ["*"]
        operations: [CREATE, UPDATE]
        resources: [deployments, replicasets]
  matchConditions:
    - name: ci-identity
      expression: >-
        request.userInfo.username.startsWith('{NAME}-') ||
        request.userInfo.groups.exists(g, g.startsWith('{NAME}-'))
  variables:
    - name: spec
      expression: "object.kind == 'Pod' ? object.spec : object.spec.template.spec"
    - name: containers
      expression: >-
        variables.spec.containers +
        (has(variables.spec.initContainers) ? variables.spec.initContainers : [])
  validations:
    - expression: >-
        !(has(variables.spec.hostNetwork) && variables.spec.hostNetwork) &&
        !(has(variables.spec.hostPID) && variables.spec.hostPID) &&
        !(has(variables.spec.hostIPC) && variables.spec.hostIPC)
      message: CI deploys can't use the node's network, process or IPC namespace.
    - expression: >-
        !has(variables.spec.volumes) || variables.spec.volumes.all(v, !has(v.hostPath))
      message: CI deploys can't mount paths of the node.
    - expression: >-
        variables.containers.all(c, !has(c.securityContext) || (
          !(has(c.securityContext.privileged) && c.securityContext.privileged) &&
          !(has(c.securityContext.allowPrivilegeEscalation) && c.securityContext.allowPrivilegeEscalation) &&
          (!has(c.securityContext.capabilities) || !has(c.securityContext.capabilities.add) ||
            c.securityContext.capabilities.add.all(cap, cap in [{BASELINE_CAPABILITIES}]))))
      message: CI deploys can't run privileged containers or add capabilities.
    - expression: >-
        variables.containers.all(c, !has(c.ports) || c.ports.all(p, !has(p.hostPort) || p.hostPort == 0))
      message: CI deploys can't use host ports.
---
apiVersion: admissionregistration.k8s.io/v1
kind: ValidatingAdmissionPolicyBinding
metadata:
  name: {NAME}
spec:
  policyName: {NAME}
  validationActions: [Deny]
  matchResources:
    namespaceSelector:
      matchLabels:
        kubernetes.io/metadata.name: {nodes}
"#
	)
}

/// The workflow file. `provider` is the Google Cloud workload identity provider's resource name
/// (unused on AWS); with `dns_endpoint`, CI reaches the GKE cluster through its DNS endpoint.
pub fn render_workflow(plan: &Plan, provider: &str, dns_endpoint: bool) -> String {
	let (env, sign_in) = match plan.cloud {
		Cloud::Gcp => (
			format!("  PROJECT: {}\n", yaml_quote(&plan.account)),
			format!(
				r#"      - uses: {GCP_AUTH}
        with:
          workload_identity_provider: {provider}
          service_account: {service_account}

      - uses: {SETUP_GCLOUD}
        with:
          version: {GCLOUD_VERSION}
          install_components: gke-gcloud-auth-plugin

      - name: Connect to the cluster
        run: |
          # Some gcloud versions crash in gke-gcloud-auth-plugin with the auth action's override.
          gcloud auth login --cred-file="$GOOGLE_APPLICATION_CREDENTIALS" --quiet
          # The auth action wrote its credentials into the checkout, which is the image's build
          # context. gcloud has them now, so delete the file before anything else runs.
          rm -f "$GOOGLE_APPLICATION_CREDENTIALS"
          export CLOUDSDK_AUTH_CREDENTIAL_FILE_OVERRIDE= GOOGLE_APPLICATION_CREDENTIALS=
          echo "CLOUDSDK_AUTH_CREDENTIAL_FILE_OVERRIDE=" >> "$GITHUB_ENV"
          echo "GOOGLE_APPLICATION_CREDENTIALS=" >> "$GITHUB_ENV"
          gcloud container clusters get-credentials "$CLUSTER" --region "$REGION" --project "$PROJECT"{dns}
          echo "KUBE_CONTEXT=$(kubectl config current-context)" >> "$GITHUB_ENV"
          gcloud auth configure-docker "${{REGISTRY%%/*}}" --quiet
"#,
				service_account = plan.service_account(),
				dns = if dns_endpoint { " --dns-endpoint" } else { "" },
			),
		),
		Cloud::Aws => (
			String::new(),
			format!(
				r#"      - uses: {AWS_CREDENTIALS}
        with:
          role-to-assume: {role}
          aws-region: {region}
          # Fail fast when the role refuses the sign-in, instead of retrying for minutes.
          retry-max-attempts: 2

      - name: Connect to the cluster
        run: |
          aws eks update-kubeconfig --name "$CLUSTER" --region "$REGION"
          echo "KUBE_CONTEXT=$(kubectl config current-context)" >> "$GITHUB_ENV"
          aws ecr get-login-password --region "$REGION" | docker login --username AWS --password-stdin "${{REGISTRY%%/*}}"
"#,
				role = plan.role_arn(),
				region = yaml_quote(&plan.region),
			),
		),
	};
	format!(
		r#"# Written by rivet byoc ci setup. Run it again to update this file.
name: {NAME}

on:
  push:
    branches: [{branch}]

env:
{env}  REGION: {region}
  CLUSTER: {cluster}
  REGISTRY: {registry}

concurrency:
  # One deploy at a time. Never cancel a deploy part way.
  group: {NAME}
  cancel-in-progress: false

permissions:
  contents: read
  id-token: write

jobs:
  deploy:
    runs-on: {runner}
    steps:
      - uses: {CHECKOUT}
        with:
          # The job never pushes, so it keeps no git credentials.
          persist-credentials: false

{sign_in}
      - name: Install the Rivet CLI
        # The version that wrote this file; install scripts off, as the CLI needs none.
        run: npm install -g --ignore-scripts @rivetkit/cli@{cli_version}

      - uses: {SETUP_BUILDX}
        with:
          version: {BUILDX_VERSION}
          driver-opts: image={BUILDKIT_IMAGE}

      - name: Deploy
        run: rivet byoc deploy --kube-context "$KUBE_CONTEXT" --registry "$REGISTRY"

      - name: Actor nodes
        run: rivet byoc nodes list --kube-context "$KUBE_CONTEXT" || true

      - name: How to repair
        if: failure()
        run: echo "::error::If signing in to {cloud_name} or reaching the cluster failed, run rivet byoc ci setup again from this repository to repair CI access."
"#,
		branch = yaml_quote(&plan.branch),
		cloud_name = match plan.cloud {
			Cloud::Gcp => "Google Cloud",
			Cloud::Aws => "AWS",
		},
		runner = if plan.arm64 {
			"ubuntu-24.04-arm"
		} else {
			"ubuntu-24.04"
		},
		cli_version = env!("CARGO_PKG_VERSION"),
		region = yaml_quote(&plan.region),
		cluster = yaml_quote(&plan.kubernetes_cluster),
		registry = yaml_quote(&plan.registry),
	)
}

/// `value` as a YAML flow scalar: bare when it is plainly a name, else single-quoted.
fn yaml_quote(value: &str) -> String {
	let plain = !value.is_empty()
		&& value
			.chars()
			.all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '/' | '.'))
		&& value.starts_with(|c: char| c.is_ascii_alphabetic());
	if plain {
		value.to_owned()
	} else {
		format!("'{}'", value.replace('\'', "''"))
	}
}

/// The branch a workflow file deploys, from `on.push.branches`.
pub fn workflow_branch(text: &str) -> Option<String> {
	let parsed: serde_yaml::Value = serde_yaml::from_str(text).ok()?;
	parsed["on"]["push"]["branches"][0]
		.as_str()
		.map(str::to_owned)
}

fn check_line(text: &str) {
	if color_enabled() {
		let style = Style::new().fg_color(Some(AnsiColor::Green.into()));
		println!("{}✓{} {text}", style.render(), style.render_reset());
	} else {
		println!("✓ {text}");
	}
}

/// Whether a cloud CLI's error `text` says the thing is missing. A permission error never counts,
/// even when it adds "or it may not exist" as Google Cloud's 403s do: treating it as missing would
/// report something removed that wasn't.
pub fn missing(text: &str) -> bool {
	if [
		"PERMISSION_DENIED",
		"AccessDenied",
		"UnauthorizedOperation",
		"403",
	]
	.iter()
	.any(|sign| text.contains(sign))
	{
		return false;
	}
	let lower = text.to_ascii_lowercase();
	[
		"not_found",
		"not found",
		"nosuchentity",
		"resourcenotfoundexception",
		"does not exist",
		"unknown service account",
	]
	.iter()
	.any(|sign| lower.contains(sign))
}

fn not_found(error: &anyhow::Error) -> bool {
	missing(&format!("{error:#}"))
}

/// Runs `program` and returns its stdout, or `None` when it reports the thing missing.
async fn lookup(program: &str, args: &[&str]) -> Result<Option<String>> {
	match tool_output(program, args, None).await {
		Ok(output) => Ok(Some(output.trim().to_owned())),
		Err(error) if not_found(&error) => Ok(None),
		Err(error) => Err(error),
	}
}

/// Runs `program`, trying again for up to a minute while a just-created identity is not yet
/// visible to IAM.
async fn run_retrying(program: &str, args: &[&str]) -> Result<String> {
	let mut attempt = 0;
	loop {
		match tool_output(program, args, None).await {
			// EKS rejects a role IAM hasn't propagated yet as "invalid principal".
			Err(error)
				if attempt < 12
					&& (not_found(&error)
						|| format!("{error:#}").contains("invalid principal")) =>
			{
				attempt += 1;
				tokio::time::sleep(std::time::Duration::from_secs(5)).await;
			}
			result => return result,
		}
	}
}

/// Runs a removal; an "already gone" failure counts as done.
async fn remove(program: &str, args: &[&str]) -> Result<()> {
	match tool_output(program, args, None).await {
		Err(error) if !not_found(&error) => Err(error),
		_ => Ok(()),
	}
}

async fn git(root: &Path, args: &[&str]) -> Result<String> {
	let output = tokio::process::Command::new("git")
		.arg("-C")
		.arg(root)
		.args(args)
		.stdin(std::process::Stdio::null())
		.output()
		.await
		.context("run git")?;
	if !output.status.success() {
		bail!(
			"git {} failed: {}",
			args.join(" "),
			String::from_utf8_lossy(&output.stderr).trim()
		);
	}
	Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// The error a cancelled or failed prompt stops the run with.
fn cancelled(error: inquire::InquireError) -> anyhow::Error {
	if prompt_cancelled(&error) {
		anyhow::anyhow!("cancelled; nothing was changed")
	} else {
		anyhow::Error::new(error)
	}
}

/// Asks `question` on a terminal; `yes` (or no terminal, which needs `yes`) skips it.
fn confirm(question: &str, default: bool, yes: bool) -> Result<bool> {
	if yes {
		return Ok(true);
	}
	inquire::Confirm::new(question)
		.with_default(default)
		.prompt()
		.map_err(cancelled)
}

/// The branch CI deploys from: the remote's default branch, which a terminal can change.
async fn ask_branch(root: &Path, yes: bool) -> Result<String> {
	let default = git(
		root,
		&["symbolic-ref", "--quiet", "refs/remotes/origin/HEAD"],
	)
	.await
	.ok()
	.and_then(|head| head.strip_prefix("refs/remotes/origin/").map(str::to_owned))
	.filter(|branch| !branch.is_empty())
	.unwrap_or_else(|| "main".to_owned());
	if yes || !is_interactive() {
		return Ok(default);
	}
	let branch = inquire::Text::new("Branch to deploy from:")
		.with_default(&default)
		.prompt()
		.map_err(cancelled)?
		.trim()
		.to_owned();
	if branch.is_empty() {
		bail!("the branch cannot be empty");
	}
	Ok(branch)
}

fn cluster_label(cluster: &Cluster) -> String {
	let cloud = match cluster.cloud {
		Cloud::Gcp => "GCP",
		Cloud::Aws => "AWS",
	};
	format!(
		"{}  {cloud} · {} · {}",
		cluster.identity.cluster, cluster.account, cluster.region
	)
}

/// The cluster from its state bucket's record and state.
async fn load_cluster(url: &str) -> Result<Cluster> {
	let found = bucket::parse(url)?;
	let record = found
		.record()
		.await?
		.with_context(|| format!("{url} holds no cluster"))?;
	let scratch = work::private_dir("rivet-byoc-ci-")?;
	let state = work::read_bucket_state(&found, scratch.path()).await?;
	if state.trim().is_empty() {
		bail!("cluster {} is not set up yet", record.identity.cluster);
	}
	cluster::load(&record, &state)
}

/// The organization's set-up cluster: the only one, or the one picked on a terminal.
async fn pick_cluster(org: Option<&str>) -> Result<Cluster> {
	let org = org.filter(|org| !org.is_empty());
	let rivet = Rivet::require(crate::DEFAULT_CLOUD_API, org, None).await?;
	let summaries = rivet.clusters().await?;
	let loads = summaries.iter().map(|summary| async move {
		let Some(url) = &summary.state_bucket else {
			return (summary.name.clone(), Err(anyhow::anyhow!("not set up yet")));
		};
		(summary.name.clone(), load_cluster(url).await)
	});
	let mut clusters = Vec::new();
	for (name, loaded) in futures_util::future::join_all(loads).await {
		match loaded {
			Ok(cluster) => clusters.push(cluster),
			Err(error) => eprintln!(
				"{}",
				Paint(stderr_color_enabled()).dim(&format!("Skipping cluster {name}: {error:#}"))
			),
		}
	}
	match clusters.len() {
		0 => bail!(
			"your organization has no BYOC cluster that is set up; run rivet byoc setup first"
		),
		1 => {
			let cluster = clusters.swap_remove(0);
			let paint = Paint::stdout();
			let label = cluster_label(&cluster);
			let details = label
				.strip_prefix(cluster.identity.cluster.as_str())
				.unwrap_or_default();
			println!(
				"Cluster: {}{}",
				paint.bold(&cluster.identity.cluster),
				paint.dim(details)
			);
			Ok(cluster)
		}
		_ if !is_interactive() => {
			bail!("your organization has several BYOC clusters; run this on a terminal to pick one")
		}
		_ => {
			let labels: Vec<String> = clusters.iter().map(cluster_label).collect();
			let picked = inquire::Select::new("Select a BYOC cluster", labels)
				.raw_prompt()
				.map_err(cancelled)?;
			Ok(clusters.swap_remove(picked.index))
		}
	}
}

/// The repository's name as GitHub spells it, and its id, from GitHub's API response.
/// The repository, its id and its owner's id from GitHub's `repos/<slug>` answer.
pub fn parse_github_api(json: &str) -> Option<(GitHubRepo, (u64, u64))> {
	let value: serde_json::Value = serde_json::from_str(json).ok()?;
	let (owner, repo) = value["full_name"].as_str()?.split_once('/')?;
	let ids = (value["id"].as_u64()?, value["owner"]["id"].as_u64()?);
	Some((
		GitHubRepo {
			owner: owner.to_owned(),
			repo: repo.to_owned(),
		},
		ids,
	))
}

/// The prefix of the sub claim from GitHub's `actions/oidc/customization/sub` response for the
/// repository `slug`.
pub fn parse_sub_customization(json: &str, slug: &str) -> Result<String> {
	let value: serde_json::Value =
		serde_json::from_str(json).context("read GitHub's OIDC subject settings")?;
	if value["use_default"] == false {
		let keys: Vec<&str> = value["include_claim_keys"]
			.as_array()
			.into_iter()
			.flatten()
			.filter_map(|key| key.as_str())
			.collect();
		bail!(
			"github.com/{slug} uses a custom OIDC subject template ({}), which rivet byoc ci setup doesn't support; reset it to the default to use this",
			keys.join(", ")
		);
	}
	Ok(match value["sub_claim_prefix"].as_str() {
		Some(prefix) if !prefix.is_empty() => prefix.to_owned(),
		_ => format!("repo:{slug}"),
	})
}

/// Why a GitHub API request failed.
#[derive(Debug, PartialEq, Eq)]
enum GitHubFailure {
	/// GitHub says there is no such repository, or it is private and we can't see it.
	Missing,
	/// GitHub had an outage or rate limit, or didn't answer: worth trying again.
	Temporary(String),
}

/// Whether `gh api`'s error says GitHub itself failed (an HTTP 5xx), not the request.
pub fn gh_server_error(stderr: &str) -> bool {
	stderr.contains("(HTTP 5")
}

/// GETs a GitHub API path once: through `gh` when it is signed in (private repositories), else
/// unauthenticated.
async fn github_get_once(path: &str) -> Result<String, GitHubFailure> {
	if let Ok(output) = tokio::process::Command::new("gh")
		.args(["api", path])
		.stdin(std::process::Stdio::null())
		.output()
		.await
	{
		if output.status.success() {
			return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
		}
		let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
		if gh_server_error(&stderr) {
			return Err(GitHubFailure::Temporary(stderr));
		}
	}
	let response = reqwest::Client::new()
		.get(format!("https://api.github.com/{path}"))
		.header("User-Agent", "rivet-cli")
		.header("Accept", "application/vnd.github+json")
		.timeout(std::time::Duration::from_secs(20))
		.send()
		.await
		.map_err(|error| GitHubFailure::Temporary(error.to_string()))?;
	let status = response.status();
	if status.is_success() {
		return response
			.text()
			.await
			.map_err(|error| GitHubFailure::Temporary(error.to_string()));
	}
	let rate_limited = response
		.headers()
		.get("x-ratelimit-remaining")
		.is_some_and(|left| left == "0");
	if status.is_server_error() || status.as_u16() == 429 || rate_limited {
		return Err(GitHubFailure::Temporary(format!("HTTP {status}")));
	}
	Err(GitHubFailure::Missing)
}

/// [`github_get_once`], tried up to 3 times while GitHub fails temporarily.
async fn github_get(path: &str) -> Result<String, GitHubFailure> {
	let mut attempt = 1;
	loop {
		match github_get_once(path).await {
			Err(GitHubFailure::Temporary(_)) if attempt < 3 => {
				attempt += 1;
				tokio::time::sleep(std::time::Duration::from_secs(2)).await;
			}
			result => return result,
		}
	}
}

/// The repository as GitHub has it: its name, id, and the sub claim prefix of its tokens.
async fn github_repo(repo: &GitHubRepo) -> Result<(GitHubRepo, (u64, u64), String)> {
	let slug = repo.slug();
	let failed = |failure: GitHubFailure| match failure {
		GitHubFailure::Missing => anyhow::anyhow!(
			"couldn't find github.com/{slug}. If it is private, install the GitHub CLI and sign in with gh auth login, then run this again"
		),
		GitHubFailure::Temporary(detail) => anyhow::anyhow!(
			"GitHub failed to answer for github.com/{slug} ({detail}); try again in a minute"
		),
	};
	let text = github_get(&format!("repos/{slug}")).await.map_err(failed)?;
	let (repo, ids) = parse_github_api(&text)
		.with_context(|| format!("GitHub's answer for github.com/{slug} has no repository id"))?;
	let text = github_get(&format!(
		"repos/{}/actions/oidc/customization/sub",
		repo.slug()
	))
	.await
	.map_err(failed)?;
	let prefix = parse_sub_customization(&text, &repo.slug())?;
	Ok((repo, ids, prefix))
}

/// The git repository the run is in, and its GitHub repository.
async fn find_repo() -> Result<(PathBuf, GitHubRepo)> {
	let cwd = std::env::current_dir()?;
	let home = dirs::home_dir();
	let Some(root) = find_git_root(&cwd, home.as_deref()) else {
		bail!("No git repo found");
	};
	let origin = git(&root, &["remote", "get-url", "origin"])
		.await
		.map_err(|_| {
			anyhow::anyhow!(
				"{} has no origin remote; add the GitHub repository as origin first",
				root.display()
			)
		})?;
	let repo = parse_github_remote(&origin).with_context(|| {
		format!(
			"the origin remote ({origin}) is not a GitHub repository; only GitHub Actions is supported"
		)
	})?;
	let paint = Paint::stdout();
	println!(
		"Found git repo: {}  {}",
		paint.bold(&root.display().to_string()),
		paint.dim(&format!("github.com/{}", repo.slug()))
	);
	Ok((root, repo))
}

/// Everything both commands start with: the repository, the cluster (reached with the user's
/// cloud login, through its DNS endpoint on GKE when it takes outside traffic), the branch
/// (`branch`, else asked), and the plan.
async fn start(
	yes: bool,
	org: Option<&str>,
	branch: Option<String>,
) -> Result<(PathBuf, Kube, Plan)> {
	let (root, repo) = find_repo().await?;
	if !is_interactive() && !yes {
		bail!("no terminal to confirm on; pass --yes");
	}
	let (repo, ids, prefix) = github_repo(&repo).await?;
	let found = pick_cluster(org).await?;
	cluster::check_login(found.cloud, &found.account).await?;
	let kube = Kube::open_with(&found, true).await?;
	let info = super::read_deploy_info_with(&kube, &found.actor_node_namespace)
		.await
		.context("read the cluster's deploy settings")?;
	let branch = match branch {
		Some(branch) => branch,
		None => ask_branch(&root, yes).await?,
	};
	let mut plan = Plan::new(&found, repo, ids, branch, info.operator_namespace)?
		.with_subject_prefix(prefix)?;
	plan.arm64 = info.architecture == "arm64";
	Ok((root, kube, plan))
}

/// The workflow setup writes for `plan`.
async fn rendered_workflow(plan: &Plan) -> Result<String> {
	Ok(match plan.cloud {
		Cloud::Gcp => {
			let number = gcp_project_number(&plan.account).await?;
			render_workflow(
				plan,
				&plan.provider_name(&number),
				gcp_dns_endpoint(plan).await?,
			)
		}
		Cloud::Aws => render_workflow(plan, "", false),
	})
}

async fn setup(opts: Opts) -> Result<()> {
	let yes = opts.yes;
	let (root, kube, plan) = start(yes, opts.org.as_deref(), None).await?;
	let path = root.join(WORKFLOW_PATH);
	let workflow = rendered_workflow(&plan).await?;
	let (identity, rbac) = tokio::join!(identity_present(&plan), rbac_present(&kube, &plan));
	let state = Workflow::read(&path, &workflow)?;
	// When it all looks in place, every step still runs without asking: each is a no-op when its
	// part is right, and repairs a part that only looks right, such as a removed permission.
	let in_place = identity?.0 && rbac? == 3 && state == Workflow::Same;
	if in_place {
		let paint = Paint::stdout();
		println!(
			"Already set up: {} → cluster {}. Checking every part.",
			paint.bold(&format!("{}@{}", plan.repo.slug(), plan.branch)),
			paint.bold(&plan.kubernetes_cluster)
		);
	} else {
		println!();
		print!("{}", summary(&plan, state, Paint::stdout()));
		if !confirm("Continue?", true, yes)? {
			println!("Nothing was changed.");
			return Ok(());
		}
	}

	match plan.cloud {
		Cloud::Gcp => setup_gcp(&plan).await?,
		Cloud::Aws => setup_aws(&plan).await?,
	}
	tool_output(
		"kubectl",
		&kube.kubectl(&["apply", "-f", "-"]),
		Some(render_rbac(&plan).as_bytes()),
	)
	.await
	.context("apply the Kubernetes access")?;
	check_line(&format!(
		"Kubernetes access in namespaces {}",
		plan.namespaces_label()
	));
	if state == Workflow::Same {
		check_line(&format!("{WORKFLOW_PATH} is up to date"));
		return Ok(());
	}
	if let Some(parent) = path.parent() {
		std::fs::create_dir_all(parent)?;
	}
	std::fs::write(&path, &workflow).with_context(|| format!("write {}", path.display()))?;
	check_line(&format!("Wrote {WORKFLOW_PATH}"));
	println!();
	println!(
		"{} commit and push the workflow. Pushes to {} will deploy.",
		Paint::stdout().bold("Next:"),
		plan.branch
	);
	Ok(())
}

async fn teardown(opts: Opts) -> Result<()> {
	let yes = opts.yes;
	let root_path = find_git_root(&std::env::current_dir()?, dirs::home_dir().as_deref());
	// The workflow names the branch whose identity to remove; without it, ask.
	let branch = root_path
		.as_ref()
		.and_then(|root| std::fs::read_to_string(root.join(WORKFLOW_PATH)).ok())
		.as_deref()
		.and_then(workflow_branch);
	let (root, kube, plan) = start(yes, opts.org.as_deref(), branch).await?;
	let path = root.join(WORKFLOW_PATH);
	let workflow = Workflow::read(&path, &rendered_workflow(&plan).await?)?;
	let (identity, rbac) = tokio::join!(identity_present(&plan), rbac_present(&kube, &plan));
	let (identity, rbac) = (identity?.1, rbac? > 0);
	let Some(text) = teardown_summary(&plan, identity, rbac, workflow, Paint::stdout()) else {
		println!("Nothing to remove.");
		return Ok(());
	};
	println!();
	print!("{text}");
	if !confirm("Continue?", true, yes)? {
		println!("Nothing was changed.");
		return Ok(());
	}

	if rbac {
		for namespace in plan.namespaces() {
			tool_output(
				"kubectl",
				&kube.kubectl(&[
					"delete",
					"rolebinding",
					&plan.identity_name,
					"--namespace",
					namespace,
					"--ignore-not-found",
				]),
				None,
			)
			.await
			.with_context(|| format!("remove the Kubernetes access in namespace {namespace}"))?;
		}
		check_line(&format!(
			"Removed its Kubernetes access in namespaces {}",
			plan.namespaces_label()
		));
	}
	if identity {
		match plan.cloud {
			Cloud::Gcp => teardown_gcp(&plan).await?,
			Cloud::Aws => teardown_aws(&plan).await?,
		}
	}
	if workflow != Workflow::Missing {
		std::fs::remove_file(&path).with_context(|| format!("delete {}", path.display()))?;
		check_line(&format!("Deleted {WORKFLOW_PATH}"));
		println!();
		println!(
			"{} commit the removed workflow.",
			Paint::stdout().bold("Next:")
		);
	}
	Ok(())
}

/// The provider's condition: only tokens whose sub is the one for pushes to the branch.
pub fn gcp_condition(plan: &Plan) -> String {
	let quote = |value: &str| value.replace('\\', "\\\\").replace('\'', "\\'");
	// Only pushes running this workflow file: no other workflow or event on the branch (schedule,
	// workflow_dispatch, issue_comment) gets the identity. The ids stop a renamed or recreated
	// repository under the same name.
	format!(
		"assertion.sub == '{sub}' && assertion.repository_id == '{repo_id}' && assertion.repository_owner_id == '{owner_id}' && assertion.event_name == 'push' && assertion.workflow_ref.startsWith('{workflow}@')",
		sub = quote(&plan.subject()),
		repo_id = plan.repo_id,
		owner_id = plan.repo_owner_id,
		workflow = quote(&format!("{}/{WORKFLOW_PATH}", plan.repo.slug())),
	)
}

/// `--workload-identity-pool rivet-byoc-deploy --location=global --project <project>`.
fn gcp_pool_args(project: &str) -> [&str; 5] {
	[
		"--workload-identity-pool",
		NAME,
		"--location=global",
		"--project",
		project,
	]
}

/// The state of this identity's workload identity provider, `None` when it doesn't exist.
async fn gcp_provider_state(plan: &Plan) -> Result<Option<String>> {
	lookup(
		"gcloud",
		&[
			&[
				"iam",
				"workload-identity-pools",
				"providers",
				"describe",
				&plan.provider,
			][..],
			&gcp_pool_args(&plan.account)[..],
			&["--format=value(state)"][..],
		]
		.concat(),
	)
	.await
}

/// The Google Cloud side. Each step creates or updates, so it is safe to run again.
async fn setup_gcp(plan: &Plan) -> Result<()> {
	let project = plan.account.as_str();
	let registry = parse_gcp_registry(&plan.registry).with_context(|| {
		format!(
			"the app registry {} is not an Artifact Registry URL",
			plan.registry
		)
	})?;
	let number = gcp_project_number(project).await?;
	let service_account = plan.service_account();

	if !gcp_service_account_exists(project, &service_account).await? {
		tool_output(
			"gcloud",
			&[
				"iam",
				"service-accounts",
				"create",
				&plan.identity_name,
				"--project",
				project,
				"--display-name",
				&format!("Rivet BYOC deploy ({})", plan.kubernetes_cluster),
				"--format=none",
			],
			None,
		)
		.await
		.context("create the service account")?;
	}
	check_line(&format!("Service account {service_account}"));

	// The pool, shared by every CI identity in the project and never removed, and this identity's
	// provider, which only accepts tokens for pushes to the branch of the repository. Deleted ones
	// linger for 30 days under their id, so they are restored rather than created.
	let location = ["--location=global", "--project", project];
	let pool = lookup(
		"gcloud",
		&[
			&["iam", "workload-identity-pools", "describe", NAME][..],
			&location[..],
			&["--format=value(state)"][..],
		]
		.concat(),
	)
	.await?;
	let pool_verb = match pool.as_deref() {
		None => Some("create"),
		Some("DELETED") => Some("undelete"),
		Some(_) => None,
	};
	if let Some(verb) = pool_verb {
		tool_output(
			"gcloud",
			&[
				&["iam", "workload-identity-pools", verb, NAME][..],
				&location[..],
				&["--format=none"][..],
			]
			.concat(),
			None,
		)
		.await
		.context("set up the workload identity pool")?;
	}
	let provider = gcp_provider_state(plan).await?;
	let pool_args = gcp_pool_args(project);
	if provider.as_deref() == Some("DELETED") {
		tool_output(
			"gcloud",
			&[
				&[
					"iam",
					"workload-identity-pools",
					"providers",
					"undelete",
					&plan.provider,
				][..],
				&pool_args[..],
				&["--format=none"][..],
			]
			.concat(),
			None,
		)
		.await?;
	}
	let verb = if provider.is_some() {
		"update-oidc"
	} else {
		"create-oidc"
	};
	let mapping = format!("--attribute-mapping=google.subject={GCP_SUBJECT_MAPPING}");
	run_retrying(
		"gcloud",
		&[
			&[
				"iam",
				"workload-identity-pools",
				"providers",
				verb,
				&plan.provider,
			][..],
			&pool_args[..],
			&[
				"--issuer-uri",
				GITHUB_ISSUER,
				&mapping,
				"--attribute-condition",
				&gcp_condition(plan),
				"--format=none",
			][..],
		]
		.concat(),
	)
	.await
	.context("set up the workload identity provider")?;
	// The exact subject: a principal set on the repository id would also take the pool's other
	// providers, such as another branch's.
	let member = format!(
		"principal://iam.googleapis.com/projects/{number}/locations/global/workloadIdentityPools/{NAME}/subject/{}",
		plan.subject()
	);
	run_retrying(
		"gcloud",
		&[
			"iam",
			"service-accounts",
			"add-iam-policy-binding",
			&service_account,
			"--project",
			project,
			"--role=roles/iam.workloadIdentityUser",
			"--member",
			&member,
			"--format=none",
		],
	)
	.await
	.context("let GitHub Actions use the service account")?;
	check_line(&format!(
		"Trusted by GitHub Actions on {} branch {}",
		plan.repo.slug(),
		plan.branch
	));

	// Unconditioned: the DNS endpoint's connect check fails with any resource.name condition.
	let sa_member = format!("serviceAccount:{service_account}");
	run_retrying(
		"gcloud",
		&[
			"projects",
			"add-iam-policy-binding",
			project,
			"--member",
			&sa_member,
			"--role",
			GCP_CLUSTER_ROLE,
			"--condition=None",
			"--format=none",
		],
	)
	.await
	.context("let the service account connect to the cluster")?;
	check_line(&format!("Cluster access to {}", plan.kubernetes_cluster));

	run_retrying(
		"gcloud",
		&[
			"artifacts",
			"repositories",
			"add-iam-policy-binding",
			&registry.repository,
			"--location",
			&registry.location,
			"--project",
			&registry.project,
			"--role=roles/artifactregistry.writer",
			"--member",
			&sa_member,
			"--format=none",
		],
	)
	.await
	.context("let the service account push to the app registry")?;
	check_line(&format!("Push access to {}", plan.registry));
	Ok(())
}

/// Whether the service account exists. Listed rather than described: describing a deleted one
/// fails with a permission error.
async fn gcp_service_account_exists(project: &str, email: &str) -> Result<bool> {
	let filter = format!("--filter=email={email}");
	let listed = tool_output(
		"gcloud",
		&[
			"iam",
			"service-accounts",
			"list",
			"--project",
			project,
			&filter,
			"--format=value(email)",
		],
		None,
	)
	.await?;
	Ok(listed
		.lines()
		.any(|line| line.trim().eq_ignore_ascii_case(email)))
}

/// Whether CI reaches the GKE cluster through its DNS endpoint: when it takes outside traffic
/// (the IP endpoint may only allow listed networks, which GitHub's runners are not in).
async fn gcp_dns_endpoint(plan: &Plan) -> Result<bool> {
	Ok(tool_output(
		"gcloud",
		&[
			"container",
			"clusters",
			"describe",
			&plan.kubernetes_cluster,
			"--region",
			&plan.region,
			"--project",
			&plan.account,
			"--format=value(controlPlaneEndpointsConfig.dnsEndpointConfig.allowExternalTraffic)",
		],
		None,
	)
	.await?
	.trim()
	.eq_ignore_ascii_case("true"))
}

async fn gcp_project_number(project: &str) -> Result<String> {
	Ok(tool_output(
		"gcloud",
		&[
			"projects",
			"describe",
			project,
			"--format=value(projectNumber)",
		],
		None,
	)
	.await?
	.trim()
	.to_owned())
}

/// The role's trust policy: only GitHub Actions runs for pushes to the branch, by the token's
/// sub as GitHub writes it for the repository (with immutable subjects, its owner and repository
/// ids are in it, so a new repository under the old name doesn't match).
pub fn aws_trust_policy(plan: &Plan) -> String {
	serde_json::json!({
		"Version": "2012-10-17",
		"Statement": [{
			"Effect": "Allow",
			"Principal": {"Federated": format!("arn:aws:iam::{}:oidc-provider/token.actions.githubusercontent.com", plan.account)},
			"Action": "sts:AssumeRoleWithWebIdentity",
			"Condition": {"StringEquals": {
				"token.actions.githubusercontent.com:aud": "sts.amazonaws.com",
				"token.actions.githubusercontent.com:sub": plan.subject(),
			}},
		}],
	})
	.to_string()
}

/// The role's permissions: find this one cluster, push to its app registry.
pub fn aws_role_policy(plan: &Plan) -> Result<String> {
	let repository = ecr_repository_arn(&plan.registry)
		.with_context(|| format!("the app registry {} is not an ECR URL", plan.registry))?;
	Ok(serde_json::json!({
		"Version": "2012-10-17",
		"Statement": [
			{"Effect": "Allow", "Action": "eks:DescribeCluster",
			 "Resource": format!("arn:aws:eks:{}:{}:cluster/{}", plan.region, plan.account, plan.kubernetes_cluster)},
			{"Effect": "Allow", "Action": "ecr:GetAuthorizationToken", "Resource": "*"},
			{"Effect": "Allow", "Action": [
				"ecr:BatchCheckLayerAvailability", "ecr:BatchGetImage", "ecr:GetDownloadUrlForLayer",
				"ecr:DescribeImages", "ecr:InitiateLayerUpload", "ecr:UploadLayerPart",
				"ecr:CompleteLayerUpload", "ecr:PutImage"],
			 "Resource": repository},
		],
	})
	.to_string())
}

/// The AWS side. Each step creates or updates, so it is safe to run again.
async fn setup_aws(plan: &Plan) -> Result<()> {
	let role = plan.identity_name.as_str();
	let providers = tool_output(
		"aws",
		&[
			"iam",
			"list-open-id-connect-providers",
			"--output",
			"json",
			"--no-cli-pager",
		],
		None,
	)
	.await?;
	if !providers.contains("oidc-provider/token.actions.githubusercontent.com\"") {
		tool_output(
			"aws",
			&[
				"iam",
				"create-open-id-connect-provider",
				"--url",
				GITHUB_ISSUER,
				"--client-id-list",
				"sts.amazonaws.com",
				"--no-cli-pager",
			],
			None,
		)
		.await
		.context("add GitHub as an OIDC provider")?;
	} else {
		// One added by hand may not list STS as an audience, which fails every sign-in.
		let arn = format!(
			"arn:aws:iam::{}:oidc-provider/token.actions.githubusercontent.com",
			plan.account
		);
		let provider = tool_output(
			"aws",
			&[
				"iam",
				"get-open-id-connect-provider",
				"--open-id-connect-provider-arn",
				&arn,
				"--output",
				"json",
				"--no-cli-pager",
			],
			None,
		)
		.await?;
		if !provider.contains("\"sts.amazonaws.com\"") {
			tool_output(
				"aws",
				&[
					"iam",
					"add-client-id-to-open-id-connect-provider",
					"--open-id-connect-provider-arn",
					&arn,
					"--client-id",
					"sts.amazonaws.com",
					"--no-cli-pager",
				],
				None,
			)
			.await
			.context("add STS as an audience of GitHub's OIDC provider")?;
		}
	}

	let trust = aws_trust_policy(plan);
	let exists = lookup(
		"aws",
		&["iam", "get-role", "--role-name", role, "--no-cli-pager"],
	)
	.await?
	.is_some();
	if exists {
		tool_output(
			"aws",
			&[
				"iam",
				"update-assume-role-policy",
				"--role-name",
				role,
				"--policy-document",
				&trust,
				"--no-cli-pager",
			],
			None,
		)
		.await?;
	} else {
		tool_output(
			"aws",
			&[
				"iam",
				"create-role",
				"--role-name",
				role,
				"--assume-role-policy-document",
				&trust,
				"--description",
				&format!(
					"Rivet BYOC deploy to {} from GitHub Actions",
					plan.kubernetes_cluster
				),
				"--no-cli-pager",
			],
			None,
		)
		.await
		.context("create the IAM role")?;
	}
	check_line(&format!(
		"IAM role {role}, trusted by GitHub Actions on {} branch {}",
		plan.repo.slug(),
		plan.branch
	));

	tool_output(
		"aws",
		&[
			"iam",
			"put-role-policy",
			"--role-name",
			role,
			"--policy-name",
			NAME,
			"--policy-document",
			&aws_role_policy(plan)?,
			"--no-cli-pager",
		],
		None,
	)
	.await?;
	check_line(&format!("Push access to {}", plan.registry));

	let arn = plan.role_arn();
	let entry = [
		"--cluster-name",
		plan.kubernetes_cluster.as_str(),
		"--region",
		plan.region.as_str(),
		"--principal-arn",
		arn.as_str(),
		"--no-cli-pager",
	];
	let has_entry = lookup(
		"aws",
		&[&["eks", "describe-access-entry"][..], &entry[..]].concat(),
	)
	.await?
	.is_some();
	let verb = if has_entry {
		"update-access-entry"
	} else {
		"create-access-entry"
	};
	run_retrying(
		"aws",
		&[
			&["eks", verb][..],
			&entry[..],
			&["--kubernetes-groups", role][..],
		]
		.concat(),
	)
	.await
	.context("give the role an access entry to the cluster")?;
	check_line(&format!("Cluster access to {}", plan.kubernetes_cluster));
	Ok(())
}

/// Removes the service account, its bindings and its provider. The pool is shared and stays.
async fn teardown_gcp(plan: &Plan) -> Result<()> {
	let project = plan.account.as_str();
	let service_account = plan.service_account();
	let member = format!("serviceAccount:{service_account}");

	// The bindings first: once the account is gone they can't be named any more.
	if let Some(registry) = parse_gcp_registry(&plan.registry) {
		remove(
			"gcloud",
			&[
				"artifacts",
				"repositories",
				"remove-iam-policy-binding",
				&registry.repository,
				"--location",
				&registry.location,
				"--project",
				&registry.project,
				"--role=roles/artifactregistry.writer",
				"--member",
				&member,
				"--format=none",
			],
		)
		.await
		.context("remove the push access to the app registry")?;
	}
	remove(
		"gcloud",
		&[
			"projects",
			"remove-iam-policy-binding",
			project,
			"--member",
			&member,
			"--role",
			GCP_CLUSTER_ROLE,
			"--condition=None",
			"--format=none",
		],
	)
	.await
	.context("remove the cluster access")?;
	if gcp_service_account_exists(project, &service_account).await? {
		tool_output(
			"gcloud",
			&[
				"iam",
				"service-accounts",
				"delete",
				&service_account,
				"--project",
				project,
				"--quiet",
			],
			None,
		)
		.await
		.context("delete the service account")?;
	}
	if gcp_provider_state(plan)
		.await?
		.is_some_and(|state| state != "DELETED")
	{
		remove(
			"gcloud",
			&[
				&[
					"iam",
					"workload-identity-pools",
					"providers",
					"delete",
					&plan.provider,
				][..],
				&gcp_pool_args(project)[..],
				&["--quiet"][..],
			]
			.concat(),
		)
		.await
		.context("delete the workload identity provider")?;
	}
	check_line(&format!(
		"Removed service account {service_account}, its access and its workload identity provider"
	));
	Ok(())
}

/// Removes the role, its policy and its access entry. The account's GitHub OIDC provider stays:
/// other roles may trust it.
async fn teardown_aws(plan: &Plan) -> Result<()> {
	let role = plan.identity_name.as_str();
	let arn = plan.role_arn();
	remove(
		"aws",
		&[
			"eks",
			"delete-access-entry",
			"--cluster-name",
			&plan.kubernetes_cluster,
			"--region",
			&plan.region,
			"--principal-arn",
			&arn,
			"--no-cli-pager",
		],
	)
	.await
	.context("delete the access entry")?;
	remove(
		"aws",
		&[
			"iam",
			"delete-role-policy",
			"--role-name",
			role,
			"--policy-name",
			NAME,
			"--no-cli-pager",
		],
	)
	.await
	.context("delete the role's policy")?;
	remove(
		"aws",
		&["iam", "delete-role", "--role-name", role, "--no-cli-pager"],
	)
	.await
	.context("delete the IAM role")?;
	check_line(&format!(
		"Removed IAM role {role}, its policy and its access to {}",
		plan.kubernetes_cluster
	));
	Ok(())
}
