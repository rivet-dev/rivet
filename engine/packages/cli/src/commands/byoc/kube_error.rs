//! Plain words for kubectl and Helm failing to reach or get into a cluster. [`super::tool_output`]
//! turns such a failure into a [`ClusterAccessError`] naming the cluster (when [`Kube::open`]
//! wrote the kubeconfig the tool used) and saying how to get access, followed by the tool's own
//! last line. Only the API server's own login and RBAC answers count: a quota, admission or
//! policy denial, or an app that refuses a connection through the API server, is not about
//! access and keeps the tool's message.
//!
//! [`Kube::open`]: super::cluster::Kube::open

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use super::Cloud;

/// The cluster a private kubeconfig reaches, for the messages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClusterInfo {
	pub cloud: Cloud,
	/// The GKE or EKS cluster's name.
	pub name: String,
	pub region: String,
	/// The Google Cloud project or AWS account.
	pub account: String,
	/// The API server URL in the kubeconfig.
	pub endpoint: String,
}

/// Why kubectl or Helm could not work with the cluster.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
	/// 401: the cluster did not take the login.
	Unauthenticated,
	/// 403 from RBAC: the login is known but not allowed this action.
	Forbidden(String),
	/// The API server did not answer.
	Unreachable,
}

/// The error a run stops with; its text is the whole message.
#[derive(Debug)]
pub struct ClusterAccessError(pub String);

impl std::fmt::Display for ClusterAccessError {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str(&self.0)
	}
}

impl std::error::Error for ClusterAccessError {}

fn registry() -> &'static Mutex<HashMap<String, ClusterInfo>> {
	static REGISTRY: OnceLock<Mutex<HashMap<String, ClusterInfo>>> = OnceLock::new();
	REGISTRY.get_or_init(Default::default)
}

/// Records which cluster the kubeconfig at `path` reaches.
pub fn register(path: &str, info: ClusterInfo) {
	if let Ok(mut map) = registry().lock() {
		map.insert(path.to_owned(), info);
	}
}

/// The cluster the `--kubeconfig` in `args` reaches, when [`register`]ed.
pub fn lookup(args: &[&str]) -> Option<ClusterInfo> {
	let path = args
		.windows(2)
		.find(|pair| pair[0] == "--kubeconfig")
		.map(|pair| pair[1])?;
	registry().lock().ok()?.get(path).cloned()
}

/// What kind of failure the tool's stderr shows, if any of these.
pub fn classify(stderr: &str) -> Option<Failure> {
	let lower = stderr.to_ascii_lowercase();
	if [
		"provide credentials",
		"must be logged in",
		"(unauthorized)",
		"error: unauthorized",
	]
	.iter()
	.any(|sign| lower.contains(sign))
	{
		return Some(Failure::Unauthenticated);
	}
	// RBAC says `User "x" cannot <verb> resource ...`; other "forbidden" answers (quotas,
	// PodSecurity, admission policies, RBAC escalation checks) are about the request, not access.
	if lower.contains("forbidden")
		&& let Some(action) = forbidden_action(stderr)
	{
		return Some(Failure::Forbidden(action));
	}
	if [
		"unable to connect to the server",
		"kubernetes cluster unreachable",
	]
	.iter()
	.any(|sign| lower.contains(sign))
	{
		return Some(Failure::Unreachable);
	}
	None
}

/// The action of a Kubernetes "forbidden" message: `User "x" cannot delete resource "roles" in API
/// group "rbac.authorization.k8s.io" in the namespace "rivet"` gives `delete roles in namespace
/// rivet`.
pub fn forbidden_action(stderr: &str) -> Option<String> {
	let at = stderr.find(" cannot ")?;
	if !stderr[..at].contains("User \"") {
		return None;
	}
	let rest = &stderr[at + " cannot ".len()..];
	let (verb, rest) = rest.split_once(" resource \"")?;
	let (resource, rest) = rest.split_once('"')?;
	let mut action = format!("{verb} {resource}");
	if let Some(at) = rest.find("in the namespace \"") {
		let namespace = &rest[at + "in the namespace \"".len()..];
		if let Some((namespace, _)) = namespace.split_once('"') {
			action.push_str(&format!(" in namespace {namespace}"));
		}
	} else if rest.contains("at the cluster scope") {
		action.push_str(" across the cluster");
	}
	Some(action)
}

/// The message for `failure` on `cluster` (unknown for a `--kube-context`).
pub fn message(failure: &Failure, cluster: Option<&ClusterInfo>) -> String {
	let what = match failure {
		Failure::Forbidden(action) => format!("isn't allowed to {action} in"),
		_ => "can't access".to_owned(),
	};
	let Some(cluster) = cluster else {
		return match failure {
			Failure::Unreachable => {
				"can't reach the cluster's Kubernetes API. Check your network and kubectl context."
					.to_owned()
			}
			_ => format!(
				"your login {what} the cluster. Check that your cloud login is the one with access to it."
			),
		};
	};
	let name = &cluster.name;
	match (failure, cluster.cloud) {
		(Failure::Unreachable, Cloud::Gcp) => format!(
			"can't reach the Kubernetes API of cluster {name} at {}. If its IP endpoint only accepts listed networks, turn on its DNS endpoint:\n  gcloud container clusters update {name} --region {} --project {} --enable-dns-access",
			cluster.endpoint, cluster.region, cluster.account
		),
		(Failure::Unreachable, Cloud::Aws) => format!(
			"can't reach the Kubernetes API of cluster {name} at {}.",
			cluster.endpoint
		),
		(_, Cloud::Aws) => format!(
			"your AWS login {what} cluster {name}. A cluster admin needs to give your IAM user or role an EKS access entry with AmazonEKSClusterAdminPolicy."
		),
		(_, Cloud::Gcp) => format!(
			"your Google account {what} cluster {name}. It needs roles/container.admin on project {} (or Kubernetes RBAC admin).",
			cluster.account
		),
	}
}

/// The plain error for kubectl or Helm failing with `stderr`, when it is one of these failures.
pub fn explain(program: &str, args: &[&str], stderr: &str) -> Option<ClusterAccessError> {
	let name = std::path::Path::new(program)
		.file_name()
		.and_then(|name| name.to_str())
		.unwrap_or(program);
	if name != "kubectl" && name != "helm" {
		return None;
	}
	let failure = classify(stderr)?;
	tracing::debug!(program, stderr, "cluster access failed");
	let said = stderr
		.lines()
		.rev()
		.map(str::trim)
		.find(|line| !line.is_empty())
		.unwrap_or_default();
	Some(ClusterAccessError(format!(
		"{}\n{name}: {said}",
		message(&failure, lookup(args).as_ref())
	)))
}
