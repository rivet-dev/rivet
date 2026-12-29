//! `rivet byoc doctor`: reads the state of a BYOC cluster (or a kubectl context) and prints
//! each problem in an app developer's words, with what to do about it. It never changes the
//! cluster. Every call it makes has a time limit, and a section it cannot read is reported and
//! skipped rather than ending the run.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::net::IpAddr;

use anyhow::{Result, bail};
use chrono::{DateTime, Duration, Utc};
use clap::Parser;
use serde_json::Value;

use super::endpoints::PublicRecord;
use super::nodes::{DEFAULT_NAMESPACE, pool_flags, pool_named, release_owner};
use super::{
	ClusterArgs, DEPLOY_INFO, Kube, NODE_TOKEN_SECRET, parse_cluster_info, reach_cluster,
	read_chart_targets, tool_output,
};

/// The Engine image tag the kit installs before Rivet sends the first `engine_upgrade`.
const AWAITING_UPGRADE_TAG: &str = "awaiting-engine-upgrade";

/// The operator's namespace when neither the cluster's settings nor `--operator-namespace` name another.
const DEFAULT_OPERATOR_NAMESPACE: &str = "rivet-operator";

/// How far back restarts, failed instances and warning events count. Older ones are history.
const RECENT_MINUTES: i64 = 60;

/// How long an instance may start or be unready before it counts as a problem. Rollouts take
/// about this long.
const GRACE_MINUTES: i64 = 5;

/// How long an instance may wait for a machine before it counts as a problem: adding a machine
/// to the cluster takes several minutes.
const MACHINE_GRACE_MINUTES: i64 = 10;

/// How long a control plane instance may be unready while it starts, such as during a rollout,
/// before it counts as a problem: the chart's startup check allows 10 minutes.
const ENGINE_START_MINUTES: i64 = 10;

/// How long a pool may have no ready actor node before it counts as a problem. Starting a pool
/// can take longer than one instance, as the cluster may add a machine first.
const POOL_GRACE_MINUTES: i64 = 5;

/// Warning events printed per section, newest first.
const MAX_EVENTS: usize = 10;

/// Log lines printed for a container that crashed or is not ready.
const LOG_LINES: usize = 20;

/// Log lines read from an unready operator to find why it stopped reaching Rivet Cloud. Its
/// warning is logged once, after which a failed poll is logged each interval.
const OPERATOR_LOG_LINES: usize = 200;

/// The start of the warning the operator logs once when no poll has succeeded for 3 minutes.
const OPERATOR_STALL_WARNING: &str = "no successful poll for 3m";

/// The warning the operator logs for each failed poll, with the error in its `error` field.
const OPERATOR_POLL_FAILED: &str = "poll failed, will retry";

/// How a failed poll's error reads when Rivet Cloud answered 401, as reqwest prints the status
/// the operator checks for a rejected token.
const UNAUTHORIZED_STATUS: &str = "401 Unauthorized";

/// How long kubectl waits for the cluster's API on each request.
const REQUEST_TIMEOUT: &str = "--request-timeout=20s";

/// How long doctor waits for any one kubectl call before giving up on it.
const CALL_TIMEOUT_SECONDS: u64 = 30;

/// How long doctor waits to sign in to the cluster through the cloud CLI.
const SIGN_IN_TIMEOUT_SECONDS: u64 = 90;

/// How long doctor waits to find the cluster: Rivet Cloud, its state bucket and, outside a
/// Terraform folder, a private checkout of it.
const FIND_TIMEOUT_SECONDS: u64 = 180;

/// How long doctor waits for any one DNS lookup.
const DNS_TIMEOUT_SECONDS: u64 = 10;

/// The title of doctor's Actor node section.
const ACTOR_NODES: &str = "Actor Nodes";

/// The label the actor node chart puts on its Deployments.
const ACTOR_NODE_CHART: &str = "rivet-actor-node";

#[derive(Parser)]
pub struct DoctorOpts {
	#[command(flatten)]
	target: ClusterArgs,
	/// The operator's namespace. Read from the cluster's settings; only needed with --kube-context when the
	/// operator is not in `rivet-operator`.
	#[arg(long)]
	operator_namespace: Option<String>,
}

/// Why doctor stops when the cluster has no `rivet-byoc` ConfigMap: an operator without it means
/// the kit that installed it is older than this CLI. `enterprise` is the kit's edition, `None`
/// without a kit folder.
pub fn missing_setup_message(
	operator_installed: bool,
	flag: &str,
	enterprise: Option<bool>,
) -> String {
	if operator_installed {
		format!(
			"this cluster was set up with an older kit than this rivet CLI reads; upgrade it to the latest kit with rivet byoc upgrade{flag} --kit {}",
			super::upgrade::newer_kit(enterprise)
		)
	} else {
		format!("this cluster has no Rivet setup; run rivet byoc setup{flag}")
	}
}

/// The flag `setup`, `upgrade` and `endpoints` take to reach the cluster doctor checks with
/// `flag`: those commands have no `--kube-context`, so a context flag gives way to `--cluster`
/// with the cluster's name when it is known (`cluster`), else to nothing.
pub fn setup_flag(flag: &str, cluster: Option<&str>) -> String {
	if flag.trim_start().starts_with("--kube-context") {
		cluster
			.map(|cluster| format!(" --cluster {cluster}"))
			.unwrap_or_default()
	} else {
		flag.to_owned()
	}
}

/// What a set of instances is, which decides the advice for its problems.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Component {
	Engine,
	/// The collectors that send metrics to Rivet, which run next to the Engine.
	MetricsExport,
	Operator,
	ActorNodes,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
	/// Something is broken.
	Problem,
	/// Nothing is broken, but the cluster cannot be used yet, such as before Rivet installs the
	/// Engine.
	Waiting,
	/// Worth knowing, but nothing to fix now.
	Note,
	/// Nothing is broken, but something waits for the customer, such as a command to approve.
	Action,
	/// Nothing in the cluster is broken, but something outside it is not set up yet, such as the
	/// DNS records of public access.
	Warning,
}

/// The logs worth printing with a finding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogSource {
	pub pod: String,
	pub container: String,
	/// The container's last run, for one that crashed, rather than the running one.
	pub previous: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
	pub severity: Severity,
	/// What the finding is about, such as `pool default`, `Engine` or `command 3`.
	pub subject: String,
	pub summary: String,
	pub advice: String,
	pub logs: Option<LogSource>,
	/// What went wrong, so the same problem on several instances is reported once.
	pub kind: String,
	/// How many instances have this problem.
	pub count: usize,
}

/// The Rivet namespace and node pool an actor node pod belongs to, from the chart's labels.
pub fn pool_of(pod: &Value) -> Option<(&str, &str)> {
	pool_labels(pod.pointer("/metadata/labels"))
}

/// The Rivet namespace and node pool in a pod's labels `labels`.
fn pool_labels(labels: Option<&Value>) -> Option<(&str, &str)> {
	let labels = labels?;
	let pool = labels.get("rivet.dev/pool").and_then(Value::as_str)?;
	let namespace = labels
		.get("rivet.dev/namespace")
		.and_then(Value::as_str)
		.unwrap_or(DEFAULT_NAMESPACE);
	Some((namespace, pool))
}

fn text<'a>(value: &'a Value, pointer: &str) -> &'a str {
	value.pointer(pointer).and_then(Value::as_str).unwrap_or("")
}

fn timestamp(value: &Value, pointer: &str) -> Option<DateTime<Utc>> {
	let raw = value.pointer(pointer).and_then(Value::as_str)?;
	DateTime::parse_from_rfc3339(raw)
		.ok()
		.map(|time| time.with_timezone(&Utc))
}

fn conditions(pod: &Value) -> Vec<Value> {
	pod.pointer("/status/conditions")
		.and_then(Value::as_array)
		.cloned()
		.unwrap_or_default()
}

fn condition<'a>(conditions: &'a [Value], kind: &str) -> Option<&'a Value> {
	conditions
		.iter()
		.find(|condition| text(condition, "/type") == kind)
}

/// When a failed pod stopped: its latest condition change, else when it was created.
fn failed_at(pod: &Value) -> Option<DateTime<Utc>> {
	conditions(pod)
		.iter()
		.filter_map(|condition| timestamp(condition, "/lastTransitionTime"))
		.max()
		.or_else(|| timestamp(pod, "/status/startTime"))
		.or_else(|| timestamp(pod, "/metadata/creationTimestamp"))
}

/// Pods kubectl listed, without ones being deleted, ones that finished on purpose, and ones that
/// failed more than `RECENT_MINUTES` before `now`, such as an old eviction a replacement took over
/// from.
pub fn live_pods(list: &Value, now: DateTime<Utc>) -> Vec<&Value> {
	let Some(items) = list.get("items").and_then(Value::as_array) else {
		return Vec::new();
	};
	items
		.iter()
		.filter(|pod| pod.pointer("/metadata/deletionTimestamp").is_none())
		.filter(|pod| match text(pod, "/status/phase") {
			"Succeeded" => false,
			"Failed" => failed_at(pod)
				.is_some_and(|failed| now - failed <= Duration::minutes(RECENT_MINUTES)),
			_ => true,
		})
		.collect()
}

/// The pods of `pods` that have not finished or failed.
pub fn running_pods<'a>(pods: &[&'a Value]) -> Vec<&'a Value> {
	pods.iter()
		.copied()
		.filter(|pod| !matches!(text(pod, "/status/phase"), "Failed" | "Succeeded"))
		.collect()
}

/// How many instances the Engine's StatefulSet in `statefulsets` (as `kubectl get -o json` lists
/// them) asks for, or `None` without one.
pub fn engine_replicas(statefulsets: &Value) -> Option<usize> {
	statefulsets
		.get("items")
		.and_then(Value::as_array)?
		.iter()
		.find(|set| {
			container_image(set, "/spec/template/spec/containers", ENGINE_CONTAINER).is_some()
		})
		.map(|set| {
			set.pointer("/spec/replicas")
				.and_then(Value::as_u64)
				.unwrap_or(1) as usize
		})
}

/// Whether a pod is Ready, which for an actor node means it registered with the Engine.
pub fn is_ready(pod: &Value) -> bool {
	condition(&conditions(pod), "Ready").is_some_and(|ready| text(ready, "/status") == "True")
}

/// Since when a pod has not been ready: its Ready condition's last change, else its creation.
fn unready_since(pod: &Value) -> Option<DateTime<Utc>> {
	condition(&conditions(pod), "Ready")
		.and_then(|ready| timestamp(ready, "/lastTransitionTime"))
		.or_else(|| timestamp(pod, "/metadata/creationTimestamp"))
}

/// Whether `since` is longer than `GRACE_MINUTES` before `now`. Unknown times count as long ago,
/// so a pod kubectl reports without times is still checked.
fn past_grace(since: Option<DateTime<Utc>>, now: DateTime<Utc>) -> bool {
	past_minutes(since, now, GRACE_MINUTES)
}

/// Whether `since` is longer than `minutes` before `now`, unknown times counting as long ago.
fn past_minutes(since: Option<DateTime<Utc>>, now: DateTime<Utc>, minutes: i64) -> bool {
	since.is_none_or(|since| now - since > Duration::minutes(minutes))
}

/// `since` as a duration before `now`, such as `5m` or `2h 3m`.
fn age(since: Option<DateTime<Utc>>, now: DateTime<Utc>) -> String {
	match since {
		Some(since) => super::approval::human_duration(now - since),
		None => "a while".to_owned(),
	}
}

fn awaiting_upgrade(image: &str) -> bool {
	image.ends_with(&format!(":{AWAITING_UPGRADE_TAG}"))
}

/// The Engine container's name in the Engine chart's StatefulSet and its pods.
const ENGINE_CONTAINER: &str = "rivet-engine";

/// The image of the container `name` in a pod spec at `pointer` of `value`.
fn container_image<'a>(value: &'a Value, pointer: &str, name: &str) -> Option<&'a str> {
	value
		.pointer(pointer)
		.and_then(Value::as_array)?
		.iter()
		.find(|container| text(container, "/name") == name)
		.map(|container| text(container, "/image"))
}

/// How far an Engine upgrade has rolled out, as `(updated, total)` instances: when the Engine's
/// StatefulSet in `statefulsets` (as `kubectl get -o json` lists them) already names a real
/// Engine image, not the placeholder the kit installs, and some of its instances in `pods` still
/// run the placeholder or an older image. None when nothing is rolling out, and while Rivet has
/// not installed the Engine yet.
pub fn engine_rollout(statefulsets: &Value, pods: &[&Value]) -> Option<(usize, usize)> {
	let (name, image, total) = statefulsets
		.get("items")
		.and_then(Value::as_array)?
		.iter()
		.find_map(|set| {
			let image = container_image(set, "/spec/template/spec/containers", ENGINE_CONTAINER)?;
			let total = set
				.pointer("/spec/replicas")
				.and_then(Value::as_u64)
				.unwrap_or(1) as usize;
			Some((text(set, "/metadata/name"), image, total))
		})?;
	if image.is_empty() || awaiting_upgrade(image) {
		return None;
	}
	let instances: Vec<&&Value> = pods
		.iter()
		.filter(|pod| {
			pod.pointer("/metadata/ownerReferences")
				.and_then(Value::as_array)
				.is_some_and(|owners| {
					owners.iter().any(|owner| {
						text(owner, "/kind") == "StatefulSet" && text(owner, "/name") == name
					})
				})
		})
		.collect();
	let updated = instances
		.iter()
		.filter(|pod| container_image(pod, "/spec/containers", ENGINE_CONTAINER) == Some(image))
		.count();
	(updated < instances.len()).then_some((updated, total.max(instances.len())))
}

/// The finding doctor reports instead of "Rivet has not installed the control plane yet" while an Engine
/// upgrade rolls out: `updated` of `total` instances run the new image.
pub fn rollout_finding(updated: usize, total: usize) -> Finding {
	Finding {
		severity: Severity::Waiting,
		subject: "control plane".into(),
		summary: format!("upgrade rolling out ({updated} of {total} updated)"),
		advice: "Rivet installed a new control plane version, and its instances move to it one at a time. Run rivet byoc doctor again in a few minutes.".into(),
		logs: None,
		kind: ROLLING_OUT.into(),
		count: 1,
	}
}

/// The kind of [`rollout_finding`], which counts as starting rather than waiting for Rivet.
pub const ROLLING_OUT: &str = "rolling-out";

/// The kind of a control plane instance still within its startup time, which also counts as
/// starting rather than waiting for Rivet.
pub const ENGINE_STARTING: &str = "engine-starting";

/// The Engine's findings while an upgrade rolls out (`rollout`, from [`engine_rollout`]): the
/// rollout in place of "Rivet has not installed the control plane yet", which instances still on the
/// placeholder image report though Rivet has installed it.
pub fn with_rollout(findings: Vec<Finding>, rollout: Option<(usize, usize)>) -> Vec<Finding> {
	let Some((updated, total)) = rollout else {
		return findings;
	};
	let mut findings: Vec<Finding> = findings
		.into_iter()
		.filter(|finding| finding.kind != "awaiting-engine" && finding.kind != ENGINE_STARTING)
		.collect();
	findings.insert(0, rollout_finding(updated, total));
	findings
}

/// What a pod in the Engine's namespace is: an Engine instance or a metrics collector.
pub fn engine_component(pod: &Value) -> Component {
	let name = text(pod, "/metadata/name");
	let collector = ["otel", "collector", "kube-state-metrics"]
		.iter()
		.any(|part| name.contains(part));
	if collector {
		Component::MetricsExport
	} else {
		Component::Engine
	}
}

/// Whether `pod` is one of the Engine's own instances, which the header counts. The chart runs
/// them as its only StatefulSet; the metrics export's collector and kube-state-metrics run as
/// Deployments beside them and are reported under their own name. Instances that finished or
/// failed are reported as findings but not counted.
pub fn is_engine_instance(pod: &Value) -> bool {
	if engine_component(pod) != Component::Engine {
		return false;
	}
	if matches!(text(pod, "/status/phase"), "Failed" | "Succeeded") {
		return false;
	}
	pod.pointer("/metadata/ownerReferences")
		.and_then(Value::as_array)
		.is_some_and(|owners| {
			owners
				.iter()
				.any(|owner| text(owner, "/kind") == "StatefulSet")
		})
}

/// The names of the objects a section's warnings may be about: its pods, what owns them (a
/// ReplicaSet's Deployment and autoscaler share the Deployment's name), and `extra`, such as
/// Deployments that have no pods yet.
pub fn related_objects(pods: &[&Value], extra: &[String]) -> BTreeSet<String> {
	let mut names: BTreeSet<String> = extra.iter().cloned().collect();
	for pod in pods {
		names.insert(text(pod, "/metadata/name").to_owned());
		let owners = pod
			.pointer("/metadata/ownerReferences")
			.and_then(Value::as_array)
			.into_iter()
			.flatten();
		for owner in owners {
			let name = text(owner, "/name");
			names.insert(name.to_owned());
			if text(owner, "/kind") == "ReplicaSet"
				&& let Some((deployment, _hash)) = name.rsplit_once('-')
			{
				names.insert(deployment.to_owned());
			}
		}
	}
	names.remove("");
	names
}

/// Whether a warning about the object `name` belongs to a section whose objects are `related`. A
/// volume claim is named after its instance, such as `data-rivet-engine-0`.
fn is_related(name: &str, related: &BTreeSet<String>) -> bool {
	related.contains(name)
		|| related
			.iter()
			.any(|object| name.ends_with(&format!("-{object}")))
}

/// What findings about `component` call the thing they are about.
fn subject(component: Component, pod: &Value) -> String {
	match component {
		Component::Engine => "control plane".to_owned(),
		Component::MetricsExport => "metrics export".to_owned(),
		Component::Operator => "operator".to_owned(),
		Component::ActorNodes => match pool_of(pod) {
			Some((namespace, pool)) => pool_named(namespace, pool),
			None => format!("instance {}", text(pod, "/metadata/name")),
		},
	}
}

const SEND_TO_RIVET: &str = "If it persists, send this output to Rivet.";

/// The advice for an operator whose cluster token Rivet Cloud rejects, such as after another
/// install code or a rotation replaced it. `flag` names the cluster for setup (see
/// [`setup_flag`]): empty, or starting with a space.
pub fn replace_token(flag: &str) -> String {
	format!("Replace the cluster token with rivet byoc setup --rotate-token{flag}.")
}

/// For a problem the CLI cannot repair, such as a part of the cluster that was removed or scaled
/// down: `rivet byoc setup` only installs what is missing or changed, so it would not help.
const SEND_TO_RIVET_NOW: &str = "rivet byoc cannot repair this; send this output to Rivet.";

/// What to tell the customer about a kind of problem in `component`. `flag` reaches the same
/// cluster when added to a printed command: empty, or starting with a space.
pub fn advice(component: Component, problem: &str, flag: &str) -> String {
	match (component, problem) {
		(Component::ActorNodes, "unscheduled") => format!(
			"The cluster adds machines within a few minutes. If it stays like this, the cluster may have reached its machine limit or your cloud quota: lower --cpu, --memory or --max-scale on rivet byoc deploy{flag}, raise your cloud quota, or send this output to Rivet to raise the machine limit."
		),
		(_, "unscheduled") => format!(
			"The cluster adds machines within a few minutes. If it stays like this, check your cloud quota. {SEND_TO_RIVET}"
		),
		(Component::ActorNodes, "image-missing") => format!(
			"Check the image name and tag, or run rivet byoc deploy{flag} without --image to build and push your app."
		),
		(Component::ActorNodes, "image-denied") => format!(
			"The cluster can only download images from its own registry and public ones. Run rivet byoc deploy{flag} without --image or --registry to build your app and push it to the cluster's registry, or make the image public."
		),
		(Component::ActorNodes, "image-platform") => format!(
			"The image is built for another processor type than the cluster's machines. Run rivet byoc deploy{flag} without --image to build it for the cluster."
		),
		(Component::ActorNodes, kind) if kind.starts_with("image") => format!(
			"Check that the image exists and that the cluster can reach its registry, then run rivet byoc deploy{flag} again."
		),
		(_, kind) if kind.starts_with("image") => format!(
			"The cluster cannot download its image; check that it can reach the internet. {SEND_TO_RIVET}"
		),
		(_, "token") => format!(
			"Run rivet byoc setup{} to put them back.",
			setup_flag(flag, None)
		),
		(Component::ActorNodes, "setting") => {
			format!("Run rivet byoc deploy{flag} again. {SEND_TO_RIVET}")
		}
		(_, "setting") => format!(
			"Run rivet byoc setup{} again. {SEND_TO_RIVET}",
			setup_flag(flag, None)
		),
		(Component::ActorNodes, "oom") => format!(
			"The app used more memory than its limit. Raise --memory on rivet byoc deploy{flag}, or lower the app's memory use."
		),
		(_, "oom") => format!("It used more memory than its limit. {SEND_TO_RIVET}"),
		(Component::ActorNodes, "crash") => {
			"The app keeps exiting. Its last log lines are below.".to_owned()
		}
		(Component::ActorNodes, "restarted") => {
			"It stopped once and started again on its own. If it happens again, its last log lines below show why.".to_owned()
		}
		(Component::ActorNodes, "restarted-oom") => format!(
			"It ran out of memory once and started again on its own. If it happens again, lower the app's memory use or raise --memory with: rivet byoc deploy{flag}"
		),
		(_, "restarted" | "restarted-oom") => {
			format!("It started again on its own. {SEND_TO_RIVET}")
		}
		(Component::ActorNodes, "unready") => format!(
			"The app is not answering 200 on /health. It must serve registry.routes.health() at /health on its port (3000 unless rivet byoc deploy{flag} --port sets another), which returns 503 until the app connects to Rivet. Its last log lines are below."
		),
		(Component::Engine, "unready") => format!(
			"The control plane is running but not ready, often because its storage is unreachable. {SEND_TO_RIVET}"
		),
		(Component::ActorNodes, "evicted-memory") => format!(
			"A replacement starts on its own. If this keeps happening, raise --memory with: rivet byoc deploy{flag}"
		),
		(Component::ActorNodes, "evicted-disk") => "A replacement starts on its own. If this keeps happening, have the app write less to local files; keep data in Rivet Actors' state instead.".to_owned(),
		(_, "evicted" | "evicted-memory" | "evicted-disk" | "failed") => {
			format!("A replacement starts on its own. {SEND_TO_RIVET}")
		}
		(_, "awaiting-engine") => "Rivet installs it within a few minutes of the operator connecting; on the enterprise edition you approve the install Rivet sends (see the operator below). rivet byoc deploy works once it is installed. If it does not arrive within 15 minutes, send this output to Rivet.".to_owned(),
		(_, "stuck") => format!("Something stops it from starting. {SEND_TO_RIVET}"),
		(_, _) => SEND_TO_RIVET.to_owned(),
	}
}

/// What the scheduler's `message` means, in plain words.
pub fn scheduling_reason(message: &str) -> String {
	let lower = message.to_ascii_lowercase();
	let cpu = lower.contains("insufficient cpu");
	let memory = lower.contains("insufficient memory");
	if cpu && memory {
		"no machine has enough CPU and memory free for it".to_owned()
	} else if cpu {
		"no machine has enough CPU free for it".to_owned()
	} else if memory {
		"no machine has enough memory free for it".to_owned()
	} else if lower.contains("quota") || lower.contains("exceeded") {
		"your cloud quota is used up".to_owned()
	} else if lower.contains("affinity") || lower.contains("selector") {
		"no machine of the kind it needs (processor type or zone)".to_owned()
	} else if message.is_empty() {
		"no machine has taken it yet".to_owned()
	} else {
		// A reason with no plain translation is shown as the cluster reported it.
		format!("no machine has taken it yet ({message})")
	}
}

/// What an image pull failure's `message` means: a kind for the advice and a summary.
/// `app_repository` is the cluster's own app registry, which its machines can always read, so a
/// refusal from it means the image is not there. ECR answers a missing digest that way.
pub fn pull_failure(
	image: &str,
	message: &str,
	app_repository: Option<&str>,
) -> (&'static str, String) {
	// The image's own name and digest are left out, so a digest holding 401 or 403 reads as
	// neither.
	let lower = message.replace(image, "").to_ascii_lowercase();
	let missing = ("image-missing", format!("the image {image} does not exist"));
	let without_digest = image.split('@').next().unwrap_or(image);
	let in_app_repository = app_repository.is_some_and(|repository| {
		!repository.is_empty() && super::repository_of(without_digest) == repository
	});
	if lower.contains("not found") || lower.contains("manifest unknown") {
		missing
	} else if [
		"denied",
		"unauthorized",
		"forbidden",
		"403 forbidden",
		"401 unauthorized",
		"permission",
	]
	.iter()
	.any(|needle| lower.contains(needle))
	{
		if in_app_repository {
			return missing;
		}
		(
			"image-denied",
			format!("the cluster is not allowed to download {image}"),
		)
	} else if lower.contains("no match for platform") || lower.contains("exec format") {
		(
			"image-platform",
			format!("{image} is built for another processor type"),
		)
	} else {
		("image", format!("cannot download {image}"))
	}
}

/// The Kubernetes object a `CreateContainerConfigError` names as missing, such as the secret in
/// `secret "rivet-secret-database-url" not found` or `couldn't find key token in Secret ns/name`.
pub fn missing_object(message: &str) -> Option<&str> {
	if let Some(rest) = message
		.find("secret \"")
		.map(|at| &message[at + "secret \"".len()..])
	{
		return rest.split('"').next().filter(|name| !name.is_empty());
	}
	let at = message.find(" in Secret ")?;
	let object = &message[at + " in Secret ".len()..];
	let object = object.split_whitespace().next()?;
	Some(object.rsplit('/').next().unwrap_or(object))
}

/// Whether a `CreateContainerConfigError` says the secret exists but lacks the key read from it.
pub fn missing_key(message: &str) -> bool {
	message.contains("couldn't find key")
}

/// The problems of one pod. A container's restart counts only when it ended within
/// `RECENT_MINUTES` of `now`; waiting for a machine, starting and being unready count only past
/// `GRACE_MINUTES`. `flag` is added to the commands the advice prints. `app_repository` is the
/// cluster's own app registry, when known.
pub fn pod_findings(
	pod: &Value,
	component: Component,
	now: DateTime<Utc>,
	flag: &str,
	app_repository: Option<&str>,
) -> Vec<Finding> {
	let name = text(pod, "/metadata/name").to_owned();
	let about = subject(component, pod);
	let mut findings = Vec::new();
	let finding =
		|severity: Severity, summary: String, kind: &str, logs: Option<LogSource>| Finding {
			severity,
			subject: about.clone(),
			summary,
			advice: advice(component, kind, flag),
			logs,
			kind: kind.to_owned(),
			count: 1,
		};
	let problem = |summary: String, kind: &str, logs: Option<LogSource>| {
		finding(Severity::Problem, summary, kind, logs)
	};

	// An instance the cluster gave up on, such as an eviction for disk or memory pressure.
	if text(pod, "/status/phase") == "Failed" {
		let reason = text(pod, "/status/reason");
		if reason == "Evicted" {
			let message = text(pod, "/status/message").to_ascii_lowercase();
			let (resource, kind) = if message.contains("memory") {
				("memory", "evicted-memory")
			} else if message.contains("storage") || message.contains("disk") {
				("disk space", "evicted-disk")
			} else {
				("memory or disk", "evicted")
			};
			findings.push(problem(
				format!("an instance was stopped because its machine ran low on {resource}"),
				kind,
				None,
			));
		} else {
			let reason = if reason.is_empty() { "unknown" } else { reason };
			findings.push(problem(
				format!("an instance stopped ({reason})"),
				"failed",
				None,
			));
		}
		return findings;
	}

	// An instance no machine has taken. The cluster may still be adding one.
	let pod_conditions = conditions(pod);
	let unscheduled = pod_conditions.iter().find(|condition| {
		text(condition, "/type") == "PodScheduled" && text(condition, "/status") == "False"
	});
	if let Some(condition) = unscheduled {
		let since = timestamp(condition, "/lastTransitionTime");
		let reason = scheduling_reason(text(condition, "/message"));
		if past_minutes(since, now, MACHINE_GRACE_MINUTES) {
			findings.push(problem(
				format!("waiting for a machine for {}: {reason}", age(since, now)),
				"unscheduled",
				None,
			));
		} else {
			findings.push(finding(
				Severity::Note,
				format!("waiting for a machine: {reason}"),
				"scheduling",
				None,
			));
		}
		return findings;
	}

	let unready_long = !is_ready(pod) && past_grace(unready_since(pod), now);
	let containers = [
		("/status/initContainerStatuses", true),
		("/status/containerStatuses", false),
	];
	for (pointer, init) in containers {
		let Some(statuses) = pod.pointer(pointer).and_then(Value::as_array) else {
			continue;
		};
		for status in statuses {
			let container = text(status, "/name").to_owned();
			let image = text(status, "/image");
			let restarts = status
				.get("restartCount")
				.and_then(Value::as_u64)
				.unwrap_or(0);
			let last_reason = text(status, "/lastState/terminated/reason");
			let last_exit = status
				.pointer("/lastState/terminated/exitCode")
				.and_then(Value::as_i64);
			let ended_recently = timestamp(status, "/lastState/terminated/finishedAt")
				.is_some_and(|finished| now - finished <= Duration::minutes(RECENT_MINUTES));
			let previous_logs = Some(LogSource {
				pod: name.clone(),
				container: container.clone(),
				previous: true,
			});
			let what = if init { "its setup step" } else { "it" };

			let waiting = text(status, "/state/waiting/reason");
			let waiting_message = text(status, "/state/waiting/message");
			match waiting {
				"ImagePullBackOff" | "ErrImagePull" | "InvalidImageName" => {
					if component == Component::Engine && awaiting_upgrade(image) {
						findings.push(finding(
							Severity::Waiting,
							"not installed by Rivet yet".into(),
							"awaiting-engine",
							None,
						));
					} else {
						let (kind, summary) = pull_failure(image, waiting_message, app_repository);
						findings.push(problem(summary, kind, None));
					}
					continue;
				}
				"CreateContainerConfigError" | "CreateContainerError" => {
					match missing_object(waiting_message) {
						Some(NODE_TOKEN_SECRET) => findings.push(problem(
							"the cluster's Actor node credentials are missing".into(),
							"token",
							None,
						)),
						Some(object) if object.starts_with("rivet-secret-") => {
							let secret = super::secret::name_of_object(object);
							let summary = if missing_key(waiting_message) {
								format!("secret {secret} has no value")
							} else {
								format!("secret {secret} does not exist")
							};
							let mut missing = problem(summary, &format!("secret-{secret}"), None);
							missing.advice = format!(
								"Set it with rivet byoc secret set {secret}{flag}, then run rivet byoc deploy{flag} again."
							);
							findings.push(missing);
						}
						_ => findings.push(problem(
							"a setting it needs to start is missing".into(),
							"setting",
							None,
						)),
					}
					continue;
				}
				"CrashLoopBackOff" => {
					let kind = if last_reason == "OOMKilled" {
						"oom"
					} else {
						"crash"
					};
					let last = match (last_reason, last_exit) {
						("OOMKilled", _) => "out of memory".to_owned(),
						(reason, Some(code)) if !reason.is_empty() => {
							format!("{reason}, exit code {code}")
						}
						(_, Some(code)) => format!("exit code {code}"),
						(_, None) => "unknown".to_owned(),
					};
					findings.push(problem(
						format!(
							"{what} keeps crashing ({}, last: {last})",
							plural(restarts as usize, "restart", "restarts")
						),
						kind,
						previous_logs,
					));
					continue;
				}
				_ => {}
			}

			// Restarted lately but running again. A single restart is reported apart from repeated
			// ones, and becomes a note once its section recovers (see `recovered_as_notes`).
			if restarts == 1 && ended_recently {
				let (summary, kind) = if last_reason == "OOMKilled" {
					(
						format!("{what} ran out of memory once and started again"),
						"restarted-oom",
					)
				} else {
					let code = last_exit
						.map(|code| format!(", exit code {code}"))
						.unwrap_or_default();
					let reason = if last_reason.is_empty() {
						"unknown"
					} else {
						last_reason
					};
					(
						format!("{what} stopped once and started again (last: {reason}{code})"),
						"restarted",
					)
				};
				let logs = if kind == "restarted" {
					previous_logs
				} else {
					None
				};
				findings.push(problem(summary, kind, logs));
				continue;
			}
			if restarts > 1 && ended_recently {
				if last_reason == "OOMKilled" {
					findings.push(problem(
						format!(
							"{what} was stopped for running out of memory ({})",
							plural(restarts as usize, "restart", "restarts")
						),
						"oom",
						None,
					));
				} else {
					let code = last_exit
						.map(|code| format!(", exit code {code}"))
						.unwrap_or_default();
					let reason = if last_reason.is_empty() {
						"unknown"
					} else {
						last_reason
					};
					findings.push(problem(
						format!(
							"{what} restarted ({}, last: {reason}{code})",
							plural(restarts as usize, "restart", "restarts")
						),
						"crash",
						previous_logs,
					));
				}
				continue;
			}

			// Running, but its readiness check has failed for longer than a rollout takes. A setup
			// step is never ready while it runs, so only the app's own containers count.
			let running = status.pointer("/state/running").is_some();
			let ready = status
				.get("ready")
				.and_then(Value::as_bool)
				.unwrap_or(false);
			if !init && running && !ready && unready_long {
				let since = unready_since(pod);
				if component == Component::Engine && !past_minutes(since, now, ENGINE_START_MINUTES)
				{
					// The chart's startup check gives a starting control plane this long.
					findings.push(finding(
						Severity::Waiting,
						format!("an instance is still starting ({} so far)", age(since, now)),
						ENGINE_STARTING,
						None,
					));
					continue;
				}
				findings.push(problem(
					format!("running but not ready for {}", age(since, now)),
					"unready",
					Some(LogSource {
						pod: name.clone(),
						container,
						previous: false,
					}),
				));
			}
		}
	}

	// Still starting long after it should have, with no reason above, such as a volume that cannot
	// be attached.
	let scheduled = condition(&pod_conditions, "PodScheduled")
		.is_some_and(|scheduled| text(scheduled, "/status") == "True");
	let started = pod
		.pointer("/status/containerStatuses")
		.and_then(Value::as_array)
		.is_some_and(|statuses| {
			statuses
				.iter()
				.any(|status| status.pointer("/state/running").is_some())
		});
	if findings.is_empty() && scheduled && !started && unready_long {
		findings.push(problem(
			format!(
				"an instance has been starting for {}",
				age(unready_since(pod), now)
			),
			"stuck",
			None,
		));
	}
	findings
}

/// Merges findings with the same subject, severity and kind, such as the same crash on three
/// actor nodes of one pool, keeping the first one's logs and counting the rest.
pub fn group_findings(findings: Vec<Finding>) -> Vec<Finding> {
	let mut grouped: Vec<Finding> = Vec::new();
	for finding in findings {
		let same = grouped.iter_mut().find(|existing| {
			existing.subject == finding.subject
				&& existing.severity == finding.severity
				&& existing.kind == finding.kind
		});
		match same {
			Some(existing) => existing.count += finding.count,
			None => grouped.push(finding),
		}
	}
	grouped
}

/// Kinds of problem that are over once the section is back at its target, such as an eviction a
/// replacement took over from.
const RECOVERABLE_KINDS: [&str; 8] = [
	"restarted",
	"restarted-oom",
	"crash",
	"oom",
	"evicted",
	"evicted-memory",
	"evicted-disk",
	"failed",
];

/// Turns restarts, crashes, evictions and stopped instances into notes for the subjects
/// `recovered` says are back at their ready target.
pub fn recovered_as_notes(findings: &mut [Finding], recovered: impl Fn(&str) -> bool) {
	for finding in findings.iter_mut() {
		let recoverable = RECOVERABLE_KINDS.contains(&finding.kind.as_str());
		if finding.severity == Severity::Problem && recoverable && recovered(&finding.subject) {
			finding.severity = Severity::Note;
			// The logs of the run that ended are old by now, and the running one is fine.
			finding.logs = None;
		}
	}
}

/// Whether the control plane is down, so Actor node problems come from it: one of its own
/// instances has a problem, or none of them is ready (`ready`). Metrics collectors and sections
/// doctor could not read do not count, nor does a rollout with instances still ready.
pub fn engine_down(findings: &[Finding], ready: usize) -> bool {
	ready == 0
		|| findings.iter().any(|finding| {
			finding.subject == "control plane"
				&& finding.severity == Severity::Problem
				&& finding.kind != "unchecked"
		})
}

/// The Actor Nodes header when no pool is deployed: deploy works only once the control plane is
/// installed and ready (`waiting` says it is not yet).
pub fn no_pools_line(waiting: bool, flag: &str) -> String {
	if waiting {
		"no Actor nodes deployed yet; deploy them once the control plane is ready".to_owned()
	} else {
		format!("no Actor nodes deployed yet; run rivet byoc deploy{flag}")
	}
}

/// Rewords actor node findings that come from the control plane being down, such as nodes that
/// cannot register, so the app's `/health` route or settings are not blamed for them.
pub fn blame_control_plane(findings: &mut [Finding]) {
	for finding in findings.iter_mut() {
		let from_control_plane = matches!(
			finding.kind.as_str(),
			"unready" | "crash" | "restarted" | "stuck"
		);
		if finding.severity != Severity::Problem || !from_control_plane {
			continue;
		}
		finding.kind = "control-plane".into();
		finding.advice = "Actor nodes connect only once the control plane works. Fix the problem in the Control Plane section above first.".into();
		finding.logs = None;
	}
}

/// The one line that stands for every instance still waiting for a machine within the grace
/// period. The scheduler's own reasons only matter once the wait is long, so they are left out.
const MACHINES_JOINING: &str = "machines are still being added, which is normal for several minutes after the first setup or when more are needed";

/// One deployed pool: its Rivet namespace and name, how many actor nodes it should run, and how
/// many it runs and have connected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PoolState {
	pub namespace: String,
	pub pool: String,
	pub desired: u64,
	pub total: usize,
	pub ready: usize,
	/// Why the cluster could not create its actor nodes, as it reported it.
	pub create_failure: Option<String>,
	/// Since when the pool has had too few ready actor nodes to count as available, if it has.
	pub unavailable_since: Option<DateTime<Utc>>,
}

/// The pools `rivet byoc deploy` made, from `kubectl get deployments -o json`, with their live
/// pods. A pool appears even when it has no pods, so it can say why.
pub fn pool_states(deployments: &Value, pods: &[&Value]) -> Vec<PoolState> {
	let mut states: BTreeMap<(String, String), PoolState> = BTreeMap::new();
	let items = deployments
		.get("items")
		.and_then(Value::as_array)
		.cloned()
		.unwrap_or_default();
	for deployment in &items {
		if text(deployment, "/metadata/labels/app.kubernetes.io~1name") != ACTOR_NODE_CHART {
			continue;
		}
		let Some((namespace, pool)) =
			pool_labels(deployment.pointer("/spec/template/metadata/labels"))
		else {
			continue;
		};
		if pool.is_empty() {
			continue;
		}
		let desired = deployment
			.pointer("/spec/replicas")
			.and_then(Value::as_u64)
			.unwrap_or(1);
		let create_failure = deployment
			.pointer("/status/conditions")
			.and_then(Value::as_array)
			.and_then(|conditions| {
				conditions.iter().find(|condition| {
					text(condition, "/type") == "ReplicaFailure"
						&& text(condition, "/status") == "True"
				})
			})
			.map(|condition| text(condition, "/message").to_owned());
		let unavailable_since = deployment
			.pointer("/status/conditions")
			.and_then(Value::as_array)
			.and_then(|conditions| {
				conditions.iter().find(|condition| {
					text(condition, "/type") == "Available" && text(condition, "/status") == "False"
				})
			})
			.and_then(|condition| timestamp(condition, "/lastTransitionTime"));
		states.insert(
			(namespace.to_owned(), pool.to_owned()),
			PoolState {
				namespace: namespace.to_owned(),
				pool: pool.to_owned(),
				desired,
				total: 0,
				ready: 0,
				create_failure,
				unavailable_since,
			},
		);
	}
	for pod in pods {
		// Other workloads in the namespace, which the actor node chart did not make.
		let Some((namespace, pool)) = pool_of(pod) else {
			continue;
		};
		if text(pod, "/status/phase") == "Failed" {
			continue;
		}
		let key = (namespace.to_owned(), pool.to_owned());
		let state = states.entry(key).or_insert_with(|| PoolState {
			namespace: namespace.to_owned(),
			pool: pool.to_owned(),
			desired: 0,
			total: 0,
			ready: 0,
			create_failure: None,
			unavailable_since: None,
		});
		state.total += 1;
		if is_ready(pod) {
			state.ready += 1;
		}
	}
	states.into_values().collect()
}

impl PoolState {
	/// What findings about the pool call it, such as `pool default`.
	pub fn subject(&self) -> String {
		pool_named(&self.namespace, &self.pool)
	}
}

/// The problem of a pool that should run actor nodes but has none, or the note of a pool scaled
/// to zero.
pub fn empty_pool_finding(state: &PoolState, flag: &str) -> Option<Finding> {
	if state.total > 0 {
		return None;
	}
	if state.desired == 0 {
		return Some(Finding {
			severity: Severity::Note,
			subject: state.subject(),
			summary: "is scaled to zero, so it runs no Actor nodes".into(),
			advice: format!(
				"Run rivet byoc deploy{} --min-scale 1{flag} to run it again.",
				pool_flags(&state.namespace, &state.pool)
			),
			logs: None,
			kind: "scaled-to-zero".into(),
			count: 1,
		});
	}
	let summary = match &state.create_failure {
		// The cluster's own reason, such as a quota, has no plain translation worth guessing at.
		Some(reason) => format!("has no Actor nodes; the cluster cannot create them: {reason}"),
		None => "has no Actor nodes".to_owned(),
	};
	Some(Finding {
		severity: Severity::Problem,
		subject: state.subject(),
		summary,
		advice: format!(
			"Run rivet byoc deploy{}{flag} again. {SEND_TO_RIVET}",
			pool_flags(&state.namespace, &state.pool)
		),
		logs: None,
		kind: "empty".into(),
		count: 1,
	})
}

/// The problem of a pool that has had too few ready actor nodes for longer than starting takes,
/// when nothing in `findings` explains it already. Its advice points at the app's `/health` route,
/// with the logs of one of its unready actor nodes.
pub fn unready_pool_finding(
	state: &PoolState,
	pods: &[&Value],
	findings: &[Finding],
	now: DateTime<Utc>,
	flag: &str,
) -> Option<Finding> {
	let subject = state.subject();
	let explained = findings.iter().any(|finding| finding.subject == subject);
	let since = state.unavailable_since?;
	if explained || state.total == 0 || now - since <= Duration::minutes(POOL_GRACE_MINUTES) {
		return None;
	}
	let logs = pods
		.iter()
		.filter(|pod| {
			pool_of(pod) == Some((state.namespace.as_str(), state.pool.as_str())) && !is_ready(pod)
		})
		.find_map(|pod| {
			let container = pod.pointer("/status/containerStatuses/0/name")?.as_str()?;
			Some(LogSource {
				pod: text(pod, "/metadata/name").to_owned(),
				container: container.to_owned(),
				previous: false,
			})
		});
	Some(Finding {
		severity: Severity::Problem,
		subject,
		summary: format!(
			"{} of {} Actor nodes ready for {}",
			state.ready,
			state.total.max(state.desired as usize),
			age(Some(since), now)
		),
		advice: advice(Component::ActorNodes, "unready", flag),
		logs,
		kind: "unready".into(),
		count: 1,
	})
}

/// A pool whose last deploy is still marked as under way: one is running, or one was stopped part
/// way and left the pool stuck.
#[derive(Debug, PartialEq, Eq)]
pub struct StuckDeploy {
	/// The pool's Helm release.
	pub release: String,
	/// The pool's Rivet namespace and name, from the release's values, when they could be read.
	pub owner: Option<(String, String)>,
	/// How long ago the deploy started, when known.
	pub minutes: Option<i64>,
}

/// The pools whose deploy is still under way, from `helm list --all -o json`. Their owners are
/// left for the caller to read from each release's values.
pub fn stuck_deploys(list: &str, now: DateTime<Utc>) -> Vec<StuckDeploy> {
	let Ok(Value::Array(releases)) = serde_json::from_str::<Value>(list) else {
		return Vec::new();
	};
	releases
		.iter()
		.filter(|release| text(release, "/status").starts_with("pending-"))
		.map(|release| {
			// Helm prints times as `2026-12-01 17:20:00.123456789 +0000 UTC`, in the zone of the
			// machine that deployed.
			let started = super::nodes::parse_helm_time(text(release, "/updated"));
			StuckDeploy {
				release: text(release, "/name").to_owned(),
				owner: None,
				minutes: started.map(|started| (now - started).num_minutes()),
			}
		})
		.collect()
}

/// What doctor says about a deploy still marked as under way. Deploy repairs a pool whose deploy
/// started more than 5 minutes ago.
pub fn stuck_deploy_finding(stuck: &StuckDeploy, flag: &str) -> Finding {
	let (subject, flags) = match &stuck.owner {
		Some((namespace, pool)) => (pool_named(namespace, pool), pool_flags(namespace, pool)),
		None => (
			format!("release {}", stuck.release),
			" --namespace <namespace> --pool <pool>".to_owned(),
		),
	};
	let deploy = format!("rivet byoc deploy{flags}{flag}");
	let (severity, summary, advice) = match stuck.minutes {
		// Without a start time it may be a deploy running now.
		None => (
			Severity::Note,
			"a deploy has not finished; when it started is unknown".to_owned(),
			format!(
				"If no deploy is running, it was stopped part way: run {deploy} again and it repairs the pool."
			),
		),
		Some(minutes) if minutes < STUCK_DEPLOY_MINUTES => (
			Severity::Note,
			format!("a deploy started {minutes} min ago and has not finished"),
			format!(
				"If no deploy is running, it was stopped part way: run {deploy} again in a few minutes and it repairs the pool."
			),
		),
		Some(_) => (
			Severity::Problem,
			"a deploy was stopped part way, so the pool is stuck".to_owned(),
			format!(
				"Run {deploy} again: it returns the pool to its last working deploy, then deploys."
			),
		),
	};
	Finding {
		severity,
		subject,
		summary,
		advice,
		logs: None,
		kind: "stuck-deploy".into(),
		count: 1,
	}
}

/// How long a deploy may be under way before deploy repairs the pool, in minutes.
const STUCK_DEPLOY_MINUTES: i64 = 5;

/// Whether a pool runs fewer ready actor nodes than it should, such as during a rollout.
pub fn pool_starting(state: &PoolState) -> bool {
	state.ready < state.total || (state.ready as u64) < state.desired
}

/// The header of one pool, such as `pool default: 1/2 ready`, counting the actor nodes it should
/// run when the cluster has not created them all yet.
pub fn pool_line(state: &PoolState) -> String {
	if state.desired == 0 && state.total == 0 {
		return format!("{}: scaled to zero", state.subject());
	}
	let target = state.total.max(state.desired as usize);
	format!("{}: {}/{target} ready", state.subject(), state.ready)
}

/// The names of the actor node chart's Deployments, so warnings about a pool with no instances,
/// such as its autoscaler failing, still show.
pub fn actor_node_deployments(deployments: &Value) -> Vec<String> {
	deployments
		.get("items")
		.and_then(Value::as_array)
		.into_iter()
		.flatten()
		.filter(|deployment| {
			text(deployment, "/metadata/labels/app.kubernetes.io~1name") == ACTOR_NODE_CHART
		})
		.map(|deployment| text(deployment, "/metadata/name").to_owned())
		.collect()
}

/// One `Warning` event line: why, and how often.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventLine {
	pub object: String,
	pub reason: String,
	pub message: String,
	pub count: u64,
	pub last_seen: DateTime<Utc>,
}

/// Autoscaler warnings that only say it has no CPU readings, which it never gets from instances
/// that are not ready. They would hide the warning about why they are not ready.
const AUTOSCALER_NO_METRICS: [&str; 2] =
	["FailedComputeMetricsReplicas", "FailedGetResourceMetric"];

/// The `Warning` events about one of the `related` objects last seen within `RECENT_MINUTES` of
/// `now`, one line per object and reason, newest first, at most `MAX_EVENTS`. Warnings about the
/// rest of the cluster belong to another section or to nobody's problem, so they are left out,
/// as are the autoscaler's missing readings while `unready` (some instance is not ready).
pub fn recent_warnings(
	list: &Value,
	related: &BTreeSet<String>,
	unready: bool,
	now: DateTime<Utc>,
) -> Vec<EventLine> {
	let Some(items) = list.get("items").and_then(Value::as_array) else {
		return Vec::new();
	};
	let mut lines: BTreeMap<(String, String), EventLine> = BTreeMap::new();
	for event in items
		.iter()
		.filter(|event| text(event, "/type") == "Warning")
		.filter(|event| is_related(text(event, "/involvedObject/name"), related))
		.filter(|event| !(unready && AUTOSCALER_NO_METRICS.contains(&text(event, "/reason"))))
	{
		let Some(last_seen) = timestamp(event, "/lastTimestamp")
			.or_else(|| timestamp(event, "/eventTime"))
			.or_else(|| timestamp(event, "/metadata/creationTimestamp"))
		else {
			continue;
		};
		if now - last_seen > Duration::minutes(RECENT_MINUTES) {
			continue;
		}
		let object = format!(
			"{}/{}",
			text(event, "/involvedObject/kind").to_lowercase(),
			text(event, "/involvedObject/name")
		);
		let reason = text(event, "/reason").to_owned();
		let count = event.get("count").and_then(Value::as_u64).unwrap_or(1);
		let line = lines
			.entry((object.clone(), reason.clone()))
			.or_insert_with(|| EventLine {
				object,
				reason,
				message: String::new(),
				count: 0,
				last_seen,
			});
		line.count += count;
		if last_seen >= line.last_seen || line.message.is_empty() {
			line.last_seen = last_seen;
			line.message = text(event, "/message").to_owned();
		}
	}
	let mut lines: Vec<EventLine> = lines.into_values().collect();
	lines.sort_by(|a, b| b.last_seen.cmp(&a.last_seen));
	lines.truncate(MAX_EVENTS);
	lines
}

/// Commands the enterprise operator holds for the customer's approval, from `kubectl get
/// rivetcommands -o json`, each with the command that approves it. One past its expiry is
/// reported as expired, without an approve hint. The operator runs in `operator_namespace`; a
/// non-default one is passed on to `rivet byoc ee approve`, with `cluster_flag` naming the
/// cluster: empty, or starting with a space (`--state-bucket <bucket>`, `--cluster <name>` or
/// `--kube-context <name>`).
pub fn approval_findings(
	list: &Value,
	operator_namespace: &str,
	cluster_flag: &str,
	now: DateTime<Utc>,
) -> Vec<Finding> {
	let Some(items) = list.get("items").and_then(Value::as_array) else {
		return Vec::new();
	};
	let namespace_flag = if operator_namespace == DEFAULT_OPERATOR_NAMESPACE {
		String::new()
	} else {
		format!(" --operator-namespace {operator_namespace}")
	};
	items
		.iter()
		.map(super::approval::Command::parse)
		.filter(|command| command.phase == super::approval::REQUIRES_APPROVAL && !command.approved)
		.map(|command| {
			let idx = command.idx().to_owned();
			let expired = command.expires_at.is_some_and(|expires| expires <= now);
			if expired {
				return Finding {
					severity: Severity::Note,
					subject: format!("command {idx}"),
					summary: format!("expired before it was approved: {}", command.summary),
					advice: "It will not run. Tell Rivet, and they will send the command again."
						.into(),
					logs: None,
					kind: "expired".into(),
					count: 1,
				};
			}
			Finding {
				severity: Severity::Action,
				subject: format!("command {idx}"),
				summary: format!(
					"waiting for your approval: {} ({})",
					command.summary,
					super::approval::time_left(&command, now)
				),
				advice: format!(
					"Rivet's change does not run until you approve it; if it expires, tell Rivet and they will send it again. Review and approve it with: rivet byoc ee approve {idx}{cluster_flag}{namespace_flag}"
				),
				logs: None,
				kind: "approval".into(),
				count: 1,
			}
		})
		.collect()
}

/// Whether listing commands failed only because the cluster has no command resource type, as on
/// the standard edition.
pub fn no_command_type(error: &str) -> bool {
	error.contains("doesn't have a resource type") || error.contains("no matches for kind")
}

/// Where to read one pool's metrics, from the chart's metrics annotations on one of its pods.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MetricsTarget {
	pub namespace: String,
	pub pool: String,
	pub pod: String,
	pub port: String,
	pub path: String,
	/// Whether the port is a separate metrics port, which the chart gives the app as
	/// `RIVETKIT_METRICS_PORT`, rather than the app's own port.
	pub separate: bool,
}

/// The variable the actor node chart sets to a separate metrics port.
const METRICS_PORT_VARIABLE: &str = "RIVETKIT_METRICS_PORT";

/// Where to read one pool's metrics: a Ready pod of each pool that has the chart's metrics
/// annotations.
pub fn metrics_targets(pods: &[&Value]) -> Vec<MetricsTarget> {
	let mut targets: BTreeMap<(String, String), MetricsTarget> = BTreeMap::new();
	for pod in pods.iter().filter(|pod| is_ready(pod)) {
		let Some((namespace, pool)) = pool_of(pod) else {
			continue;
		};
		let port = text(pod, "/metadata/annotations/rivet.dev~1metrics-port");
		let path = text(pod, "/metadata/annotations/rivet.dev~1metrics-path");
		if port.is_empty() || path.is_empty() {
			continue;
		}
		let separate = pod
			.pointer("/spec/containers")
			.and_then(Value::as_array)
			.into_iter()
			.flatten()
			.filter_map(|container| container.get("env").and_then(Value::as_array))
			.flatten()
			.any(|variable| {
				text(variable, "/name") == METRICS_PORT_VARIABLE && text(variable, "/value") == port
			});
		targets
			.entry((namespace.to_owned(), pool.to_owned()))
			.or_insert_with(|| MetricsTarget {
				namespace: namespace.to_owned(),
				pool: pool.to_owned(),
				pod: text(pod, "/metadata/name").to_owned(),
				port: port.to_owned(),
				path: path.to_owned(),
				separate,
			});
	}
	targets.into_values().collect()
}

/// The note for a pool whose actor node answered its metrics port with `response` (the body, or
/// kubectl's error), or `None` when it serves RivetKit's metrics. Missing metrics never stop the
/// app, so they are a note, not a problem. `separate` says the port is a separate metrics port
/// (`RIVETKIT_METRICS_PORT`) rather than the app's own port.
pub fn metrics_finding(
	namespace: &str,
	pool: &str,
	port: &str,
	path: &str,
	separate: bool,
	response: Result<&str, &str>,
) -> Option<Finding> {
	let advice = if separate {
		format!(
			"Serve registry.routes.prometheusMetrics() at {path} on the port in {METRICS_PORT_VARIABLE} ({port}). Without it Rivet sees only whether the Actor nodes run, not the Actors on them."
		)
	} else {
		format!(
			"Serve registry.routes.prometheusMetrics() at {path} on your app's port ({port}), next to /health. Without it Rivet sees only whether the Actor nodes run, not the Actors on them."
		)
	};
	let lower = match response {
		Ok(_) => String::new(),
		Err(error) => error.to_ascii_lowercase(),
	};
	// Only a refused connection or a missing path is the app's answer. Anything else, such as a
	// timeout or a refusal from the cluster's API, may be the cluster's network or doctor's access.
	let app_answered = lower.contains("connection refused")
		|| lower.contains("notfound")
		|| lower.contains("not found")
		|| lower.contains("could not find");
	let (summary, advice) = match response {
		Ok(body) if body.contains("rivetkit_") => return None,
		Ok(_) => (
			format!("serves {path} on port {port}, but not RivetKit's metrics"),
			advice,
		),
		Err(_) if app_answered => (
			format!("does not serve metrics at {path} on port {port}"),
			advice,
		),
		Err(_) => (
			format!("could not check its metrics at {path} on port {port}"),
			"Doctor reads them through the cluster's API, which the cluster's network or your access may not allow. This is not a problem with your app.".to_owned(),
		),
	};
	Some(Finding {
		severity: Severity::Note,
		subject: pool_named(namespace, pool),
		summary,
		advice,
		logs: None,
		kind: "metrics".into(),
		count: 1,
	})
}

/// What a DNS lookup found: the addresses, or why there are none.
pub type Lookup = std::result::Result<Vec<IpAddr>, String>;

/// The warning for a public hostname that does not point at the cluster yet, or `None` when it
/// does: `host` is what the hostname resolves to from this machine, and `expected` what the
/// record the cluster's state names resolves to (its addresses for `A`, its target's for `CNAME`).
/// Comparing addresses works without a DNS library, and a lookup that fails gives the warning.
pub fn dns_finding(
	record: &PublicRecord,
	host: &Lookup,
	expected: &Lookup,
	flag: &str,
) -> Option<Finding> {
	let why = match (host, expected) {
		(Ok(found), Ok(wanted))
			if !wanted.is_empty() && found.iter().any(|ip| wanted.contains(ip)) =>
		{
			return None;
		}
		(Err(_), _) => "it does not resolve from this machine".to_owned(),
		(Ok(found), _) if found.is_empty() => "it does not resolve from this machine".to_owned(),
		(Ok(_), Err(_)) => format!(
			"could not look up {}, which it should point at",
			record.values.join(", ")
		),
		(Ok(found), Ok(_)) => format!(
			"it resolves to {}, not to the cluster's {} record ({})",
			found
				.iter()
				.map(ToString::to_string)
				.collect::<Vec<_>>()
				.join(", "),
			record.kind,
			record.values.join(", ")
		),
	};
	Some(Finding {
		severity: Severity::Warning,
		subject: record.host.clone(),
		summary: format!("does not point at your cluster yet; {why}"),
		advice: format!(
			"Add the DNS records rivet byoc endpoints{flag} shows. New records can take a few minutes to reach every DNS server."
		),
		logs: None,
		kind: "dns".into(),
		count: 1,
	})
}

/// The warnings for the cluster's public hostnames that do not point at it yet, one per
/// hostname, looking names up with `resolve`.
pub async fn public_dns_findings<F, Fut>(
	records: &[PublicRecord],
	flag: &str,
	resolve: F,
) -> Vec<Finding>
where
	F: Fn(String) -> Fut,
	Fut: Future<Output = Lookup>,
{
	let mut findings = Vec::new();
	for record in records {
		let host = resolve(record.host.clone()).await;
		let expected = if record.kind == "CNAME" {
			let mut addresses = Vec::new();
			let mut error = None;
			for target in &record.values {
				match resolve(target.clone()).await {
					Ok(found) => addresses.extend(found),
					Err(failed) => error = Some(failed),
				}
			}
			match error {
				Some(error) if addresses.is_empty() => Err(error),
				_ => Ok(addresses),
			}
		} else {
			record
				.values
				.iter()
				.map(|value| value.parse::<IpAddr>().map_err(|error| error.to_string()))
				.collect()
		};
		findings.extend(dns_finding(record, &host, &expected, flag));
	}
	findings
}

/// Looks `host` up through the system's resolver, within doctor's time limit.
async fn resolve_host(host: String) -> Lookup {
	match tokio::time::timeout(
		std::time::Duration::from_secs(DNS_TIMEOUT_SECONDS),
		tokio::net::lookup_host((host.as_str(), 443)),
	)
	.await
	{
		Ok(Ok(addresses)) => Ok(addresses.map(|address| address.ip()).collect()),
		Ok(Err(error)) => Err(error.to_string()),
		Err(_) => Err(format!("no answer within {DNS_TIMEOUT_SECONDS} seconds")),
	}
}

/// The problem of a section doctor could not read, such as one it has no permission for.
pub fn unchecked_finding(what: &str, error: &str) -> Finding {
	let (summary, advice) = if access_denied(error) {
		(
			"could not check it: your login is not allowed to read it".to_owned(),
			"Ask whoever set up the cluster to give your login full access to it.".to_owned(),
		)
	} else {
		(
			format!("could not check it: {error}"),
			SEND_TO_RIVET.to_owned(),
		)
	};
	Finding {
		severity: Severity::Problem,
		subject: what.to_owned(),
		summary,
		advice,
		logs: None,
		kind: "unchecked".into(),
		count: 1,
	}
}

/// Whether kubectl failed because the cluster does not accept the user's login, as for a teammate
/// whose cloud login works but who was never given access to the cluster.
pub fn access_denied(error: &str) -> bool {
	[
		"Unauthorized",
		"must be logged in",
		"Forbidden",
		"forbidden",
	]
	.iter()
	.any(|sign| error.contains(sign))
}

/// The warning for an EKS cluster that AWS bills, or will bill, at the extended support rate:
/// its version is past standard support, or its upgrade policy keeps it there once it is.
pub fn support_finding(
	cluster: &str,
	support: &super::eks::Support,
	setup_flag: &str,
) -> Option<Finding> {
	let summary = if support.status == "EXTENDED_SUPPORT" {
		format!(
			"Kubernetes {} is in AWS extended support, billed at 6x the standard rate",
			support.version
		)
	} else if support.policy == "EXTENDED" {
		format!(
			"AWS will bill it at 6x the standard rate after {}, when Kubernetes {} leaves standard support",
			support.standard_ends, support.version
		)
	} else {
		return None;
	};
	Some(Finding {
		severity: Severity::Warning,
		subject: cluster.to_owned(),
		summary,
		advice: format!("Run rivet byoc upgrade{setup_flag} to fix it."),
		logs: None,
		kind: "eks-support".into(),
		count: 1,
	})
}

/// The note for an EKS cluster whose support doctor could not read.
fn support_unchecked(cluster: &str, error: &str) -> Finding {
	Finding {
		severity: Severity::Note,
		subject: cluster.to_owned(),
		summary: format!("could not check its AWS support: {error}"),
		advice: "Nothing is broken; this only affects the cluster's AWS bill.".to_owned(),
		logs: None,
		kind: "eks-support-unchecked".into(),
		count: 1,
	}
}

/// What to say when the cluster `found` (when known) does not accept the user's login, with how
/// to give it access on its cloud.
pub fn no_access_message(found: Option<&super::cluster::Cluster>) -> String {
	match found {
		Some(found) if found.cloud == super::Cloud::Aws => {
			let (name, region) = (&found.kubernetes_cluster, &found.region);
			format!(
				"your AWS login works, but the cluster does not let it in: at first only the identity that created an AWS cluster can reach it. Ask an admin who can reach it (such as whoever ran its first rivet byoc setup) to give your IAM role or user access, with its ARN in place of <arn>:\n  aws eks create-access-entry --cluster-name {name} --region {region} --principal-arn <arn>\n  aws eks associate-access-policy --cluster-name {name} --region {region} --principal-arn <arn> --policy-arn arn:aws:eks::aws:cluster-access-policy/AmazonEKSClusterAdminPolicy --access-scope type=cluster"
			)
		}
		Some(found) => format!(
			"your Google Cloud login works, but the cluster does not let it in. Ask an owner of project {} to grant your account the Kubernetes Engine Developer role (roles/container.developer) there, or Kubernetes Engine Admin (roles/container.admin) to also run rivet byoc setup.",
			found.account
		),
		None => "your login works, but the cluster does not let it in. Ask whoever manages the cluster to give your login access to it.".to_owned(),
	}
}

/// What the end of a run says, from the counts of each severity, or the error when there are
/// problems.
pub fn closing(
	problems: usize,
	waiting: usize,
	warnings: usize,
	actions: usize,
	starting: bool,
) -> Result<String> {
	if problems > 0 {
		let them = if problems == 1 { "it" } else { "them" };
		bail!(
			"found {}. If the advice above does not fix {them}, send this output to Rivet; review the logs in it first, as they may include your app's data",
			plural(problems, "problem", "problems")
		);
	}
	let mut line = if waiting > 0 {
		"Nothing is broken, but Rivet has not installed the control plane yet, so rivet byoc deploy does not work yet.".to_owned()
	} else if starting {
		"Nothing is broken, but some parts are still starting. Run rivet byoc doctor again in a few minutes.".to_owned()
	} else if warnings > 0 {
		format!(
			"No problems found, {} above.",
			plural(warnings, "warning", "warnings")
		)
	} else {
		"No problems found.".to_owned()
	};
	if actions > 0 {
		let waits = if actions == 1 { "waits" } else { "wait" };
		line.push_str(&format!(
			" {} from Rivet {waits} for your approval (see above).",
			plural(actions, "command", "commands")
		));
	}
	Ok(line)
}

/// `count` with the noun `one` or `many` after it, such as `1 warning` or `2 warnings`.
fn plural(count: usize, one: &str, many: &str) -> String {
	format!("{count} {}", if count == 1 { one } else { many })
}

/// Runs kubectl with doctor's time limits and returns its stdout, which is never printed.
async fn kubectl(kube: &Kube, args: &[&str]) -> Result<String> {
	let mut args = args.to_vec();
	args.push(REQUEST_TIMEOUT);
	kubectl_limited(kube, &args).await
}

/// Runs `kubectl get --raw <path>` bounded only by doctor's call timeout. kubectl adds
/// `--request-timeout` to a raw path as a `?timeout=` query, which reaches the app behind a pod
/// proxy and makes an exact-path `/metrics` handler answer 404.
async fn kubectl_raw(kube: &Kube, path: &str) -> Result<String> {
	kubectl_limited(kube, &["get", "--raw", path]).await
}

/// Runs kubectl, giving up after `CALL_TIMEOUT_SECONDS`.
async fn kubectl_limited(kube: &Kube, args: &[&str]) -> Result<String> {
	let full = kube.kubectl(args);
	let call = tool_output("kubectl", &full, None);
	match tokio::time::timeout(std::time::Duration::from_secs(CALL_TIMEOUT_SECONDS), call).await {
		Ok(output) => output,
		Err(_) => bail!(
			"the cluster did not answer within {CALL_TIMEOUT_SECONDS} seconds; if it only accepts connections from inside your cloud network, run this from there"
		),
	}
}

/// Runs Helm, giving up after `CALL_TIMEOUT_SECONDS`.
async fn helm_limited(kube: &Kube, args: &[&str]) -> Result<String> {
	let full = kube.helm(args);
	let call = tool_output("helm", &full, None);
	match tokio::time::timeout(std::time::Duration::from_secs(CALL_TIMEOUT_SECONDS), call).await {
		Ok(output) => output,
		Err(_) => bail!("the cluster did not answer within {CALL_TIMEOUT_SECONDS} seconds"),
	}
}

/// The JSON kubectl prints for `get <kind> -o json` in `namespace`.
async fn list(kube: &Kube, kind: &str, namespace: &str) -> Result<Value> {
	let output = kubectl(kube, &["get", kind, "--namespace", namespace, "-o", "json"]).await?;
	Ok(serde_json::from_str(&output)?)
}

/// The last log lines of `source` and which run they are from, or why they could not be read.
/// A crashed container's last run is often gone already (the cluster keeps only one), so its
/// current run is read instead.
async fn logs(
	kube: &Kube,
	namespace: &str,
	source: &LogSource,
	lines: usize,
) -> (&'static str, String) {
	let tail = lines.to_string();
	let read = |previous: bool| {
		let mut args = vec![
			"logs",
			source.pod.as_str(),
			"--namespace",
			namespace,
			"--container",
			source.container.as_str(),
			"--tail",
			tail.as_str(),
		];
		if previous {
			args.push("--previous");
		}
		async move { kubectl(kube, &args).await }
	};

	if source.previous {
		match read(true).await {
			Ok(output) if has_log_lines(&output) => return ("its last run", output),
			_ => {}
		}
	}
	match read(false).await {
		Ok(output) if has_log_lines(&output) => ("its current run", output),
		Ok(_) => (
			"its last run",
			"(no log lines kept; run the app locally with the same settings to see why it stops)"
				.to_owned(),
		),
		Err(error) => ("its last run", format!("(could not read logs: {error})")),
	}
}

/// Whether kubectl printed real log lines rather than nothing or its note that the lines are gone.
pub fn has_log_lines(output: &str) -> bool {
	!output.trim().is_empty() && !output.contains("unable to retrieve container logs")
}

/// A crash whose logs show the app could not reach the Engine, which is not the app's own bug.
/// Returns the summary and advice to show instead.
pub fn engine_unreachable(finding: &Finding, logs: &str) -> Option<(String, String)> {
	if finding.kind != "crash" {
		return None;
	}
	let unreachable = [
		"did not register with the Engine",
		"failed to lookup address information",
	]
	.iter()
	.any(|sign| logs.contains(sign));
	if !unreachable {
		return None;
	}
	Some((
		"keeps restarting because the app cannot reach the control plane".to_owned(),
		"Do not set RIVET_ENDPOINT yourself: rivet byoc deploy sets it. If you did not set it, send this output to Rivet.".to_owned(),
	))
}

/// Why the operator stopped reaching Rivet Cloud, from the warning it logs once no poll has
/// succeeded for 3 minutes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OperatorStall {
	/// Rivet Cloud answered 401, so the cluster token is no longer accepted.
	TokenRejected,
	/// Any other failure, with the operator's last error.
	Unreachable { last_error: String },
}

/// Why the operator cannot reach Rivet Cloud, from its JSON log lines. The newest stall warning
/// wins. Without one, as when it scrolled out of the lines read, the newest failed poll's error
/// decides. Lines that are not JSON, such as a kubectl note, are skipped.
pub fn operator_stall(logs: &str) -> Option<OperatorStall> {
	let mut newest_warning = None;
	let mut newest_poll_error = None;
	for line in logs.lines() {
		let Ok(entry) = serde_json::from_str::<Value>(line.trim()) else {
			continue;
		};
		let message = text(&entry, "/fields/message");
		if message.starts_with(OPERATOR_STALL_WARNING) {
			let stall = if message.contains("cluster token") {
				OperatorStall::TokenRejected
			} else {
				OperatorStall::Unreachable {
					last_error: text(&entry, "/fields/last_error").to_owned(),
				}
			};
			newest_warning = Some(stall);
		} else if message == OPERATOR_POLL_FAILED {
			newest_poll_error = Some(text(&entry, "/fields/error").to_owned());
		}
	}
	if newest_warning.is_some() {
		return newest_warning;
	}

	let error = newest_poll_error?;
	if error.contains(UNAUTHORIZED_STATUS) {
		Some(OperatorStall::TokenRejected)
	} else {
		Some(OperatorStall::Unreachable { last_error: error })
	}
}

/// The summary, advice and optional detail line for an unready operator whose logs say why it
/// cannot reach Rivet Cloud. `None` keeps the finding's own wording.
pub fn operator_unreachable(
	finding: &Finding,
	logs: &str,
	setup_flag: &str,
) -> Option<(String, String, Option<String>)> {
	if finding.subject != "operator" || finding.kind != "unready" {
		return None;
	}
	match operator_stall(logs)? {
		OperatorStall::TokenRejected => Some((
			"Rivet Cloud rejects its cluster token".to_owned(),
			replace_token(setup_flag),
			None,
		)),
		OperatorStall::Unreachable { last_error } => {
			let detail = if last_error.is_empty() {
				None
			} else {
				Some(format!("last error: {}", hide_tokens(&last_error)))
			};
			Some((
				"cannot reach Rivet Cloud".to_owned(),
				format!(
					"Check that the cluster allows outbound HTTPS to Rivet Cloud (a firewall, proxy or DNS change). It reconnects on its own once it can. {SEND_TO_RIVET}"
				),
				detail,
			))
		}
	}
}

/// `text` with every word that looks like a token or key replaced. The operator's errors carry
/// none, but a detail line must never print one if that changes.
pub fn hide_tokens(text: &str) -> String {
	text.split(' ')
		.map(|word| {
			let core = word.trim_matches(|c: char| !c.is_ascii_alphanumeric());
			let token_like = core.len() >= 24
				&& core
					.chars()
					.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
				&& core.chars().any(|c| c.is_ascii_digit())
				&& core.chars().any(|c| c.is_ascii_alphabetic());
			if token_like {
				word.replace(core, "(hidden)")
			} else {
				word.to_owned()
			}
		})
		.collect::<Vec<_>>()
		.join(" ")
}

/// How a section's header starts: `ok: ` only when nothing is wrong, waited for or still
/// starting.
pub fn header_mark(findings: &[Finding], starting: bool) -> &'static str {
	let problems = findings
		.iter()
		.any(|finding| finding.severity == Severity::Problem);
	let waiting = findings
		.iter()
		.any(|finding| matches!(finding.severity, Severity::Waiting | Severity::Warning));
	if problems || waiting {
		""
	} else if starting {
		"starting: "
	} else {
		"ok: "
	}
}

const BOLD: &str = "1";

/// The ANSI color code for a status word: green for ok, red for problems, yellow for warnings
/// and things that need the user, cyan for things still in progress, none for notes.
pub fn mark_color(mark: &str) -> &'static str {
	match mark {
		"ok" | "No problems found" => "32",
		"problem" | "error" => "31",
		"warning" | "action needed" => "33",
		"starting" | "waiting" => "36",
		_ => "",
	}
}

/// `text` wrapped in the ANSI style `code` when `enabled`, else as is.
pub fn paint(text: &str, code: &str, enabled: bool) -> String {
	if enabled && !code.is_empty() {
		format!("\x1b[{code}m{text}\x1b[0m")
	} else {
		text.to_owned()
	}
}

/// A [`header_mark`] such as `ok: ` with its word colored.
pub fn color_mark(mark: &str, enabled: bool) -> String {
	match mark.strip_suffix(": ") {
		Some(word) => format!("{}: ", paint(word, mark_color(word), enabled)),
		None => mark.to_owned(),
	}
}

/// The closing line colored: green when nothing is wrong, cyan while things are starting or
/// waited for, yellow with warnings.
pub fn color_closing(line: &str, enabled: bool) -> String {
	let code = if line.starts_with("Nothing is broken") {
		"36"
	} else if line.starts_with("No problems found.") && !line.contains("approval") {
		"32"
	} else {
		"33"
	};
	paint(line, code, enabled)
}

/// Prints one section's findings, and when it has problems the recent warnings the cluster
/// recorded, returning its problem count. `starting` says the section runs fewer ready instances
/// than it should, so its header never reads ok.
#[allow(clippy::too_many_arguments)]
async fn report(
	kube: &Kube,
	title: &str,
	namespace: &str,
	(healthy, starting): (&str, bool),
	findings: &[Finding],
	warnings: &[EventLine],
	unit: &str,
	setup_flag: &str,
) -> usize {
	let color = crate::util::color_enabled();
	println!("{}", paint(title, BOLD, color));
	let problems = findings
		.iter()
		.filter(|finding| finding.severity == Severity::Problem)
		.count();
	println!(
		"  {}{healthy}",
		color_mark(header_mark(findings, starting), color)
	);
	let joining = findings.iter().any(|finding| finding.kind == "scheduling");
	if joining {
		println!(
			"  {}: {MACHINES_JOINING}.",
			paint("note", mark_color("note"), color)
		);
	}
	for finding in findings
		.iter()
		.filter(|finding| finding.kind != "scheduling")
	{
		let mark = match finding.severity {
			Severity::Problem => "problem",
			Severity::Waiting => "waiting",
			Severity::Note => "note",
			Severity::Action => "action needed",
			Severity::Warning => "warning",
		};
		let count = if finding.count > 1 {
			format!(" (on {} {unit})", finding.count)
		} else {
			String::new()
		};
		// An unready operator's logs are read further back, for the warning that says why it
		// cannot reach Rivet Cloud.
		let operator_stall_possible = finding.subject == "operator" && finding.kind == "unready";
		let lines = if operator_stall_possible {
			OPERATOR_LOG_LINES
		} else {
			LOG_LINES
		};
		let read = match &finding.logs {
			Some(source) => Some(logs(kube, namespace, source, lines).await),
			None => None,
		};
		let mut detail = None;
		let reworded = read.as_ref().and_then(|(_, text)| {
			if let Some((summary, advice, stall_detail)) =
				operator_unreachable(finding, text, setup_flag)
			{
				detail = stall_detail;
				return Some((summary, advice));
			}
			// Only an Actor node can fail to reach the control plane.
			if title == ACTOR_NODES {
				engine_unreachable(finding, text)
			} else {
				None
			}
		});
		let (summary, advice) = match &reworded {
			Some((summary, advice)) => (summary.as_str(), advice.as_str()),
			None => (finding.summary.as_str(), finding.advice.as_str()),
		};
		println!(
			"  {}: {}: {summary}{count}",
			paint(mark, mark_color(mark), color),
			finding.subject
		);
		println!("    {advice}");
		if let Some(detail) = &detail {
			println!("    {detail}");
		}
		if let Some((which, text)) = &read {
			println!("    last log lines from {which} (may include your app's data):");
			let all: Vec<&str> = text.lines().collect();
			let shown = &all[all.len().saturating_sub(LOG_LINES)..];
			for line in shown {
				println!("      {line}");
			}
		}
	}
	// The cluster's own warnings help Rivet's support with a problem doctor has no words for. They
	// are shown as the cluster recorded them, and only when something is wrong.
	if problems > 0 && !warnings.is_empty() {
		println!("  details for Rivet support (recent warnings):");
		for event in warnings {
			println!("    {} (x{}): {}", event.reason, event.count, event.message);
		}
	}
	println!();
	problems
}

/// The findings of `pods` in `component`, grouped across instances.
fn findings_of(
	pods: &[&Value],
	now: DateTime<Utc>,
	flag: &str,
	app_repository: Option<&str>,
	component: impl Fn(&Value) -> Component,
) -> Vec<Finding> {
	group_findings(
		pods.iter()
			.flat_map(|pod| pod_findings(pod, component(pod), now, flag, app_repository))
			.collect(),
	)
}

impl DoctorOpts {
	pub async fn execute(self) -> Result<()> {
		let target = match tokio::time::timeout(
			std::time::Duration::from_secs(FIND_TIMEOUT_SECONDS),
			self.target.resolve(false),
		)
		.await
		{
			Ok(target) => target?,
			Err(_) => bail!(
				"finding the cluster took more than {FIND_TIMEOUT_SECONDS} seconds; check your network, your Rivet login and access to the cluster's state bucket"
			),
		};
		// After the Rivet login check above, and before the time-limited calls below, so a first
		// download counts against none of them.
		super::tools::install_all().await?;
		let flag = target.flag.clone();
		let (kube, node_ns, found) = match tokio::time::timeout(
			std::time::Duration::from_secs(SIGN_IN_TIMEOUT_SECONDS),
			reach_cluster(&target),
		)
		.await
		{
			Ok(reached) => reached?,
			Err(_) => bail!(
				"signing in to the cluster took more than {SIGN_IN_TIMEOUT_SECONDS} seconds; check your network and your cloud login"
			),
		};

		// The cluster's Rivet setup, which apply writes.
		let config_map = kubectl(
			&kube,
			&[
				"get",
				"configmap",
				DEPLOY_INFO,
				"--namespace",
				&node_ns,
				"--ignore-not-found",
				"-o",
				"json",
			],
		)
		.await
		.map_err(|error| {
			if access_denied(&format!("{error:#}")) {
				anyhow::anyhow!(no_access_message(found.as_ref()))
			} else {
				error
			}
		})?;
		if config_map.trim().is_empty() {
			// Kits before the rivet-byoc ConfigMap still install the operator, so a cluster with
			// the operator but no ConfigMap was set up by an older kit than this CLI reads.
			let operator_namespace = self
				.operator_namespace
				.as_deref()
				.unwrap_or(DEFAULT_OPERATOR_NAMESPACE);
			let operator = kubectl(
				&kube,
				&[
					"get",
					"deployment",
					"rivet-operator",
					"--namespace",
					operator_namespace,
					"--ignore-not-found",
					"-o",
					"name",
				],
			)
			.await
			.unwrap_or_default();
			bail!(
				"{}",
				missing_setup_message(
					!operator.trim().is_empty(),
					&setup_flag(&flag, None),
					target
						.work
						.as_ref()
						.map(|work| super::upgrade::is_enterprise(&work.root))
				)
			);
		}
		let info = parse_cluster_info(&config_map)?;
		let setup_flag = setup_flag(&flag, Some(&info.cluster));
		match &found {
			Some(found) if info.cluster != found.identity.cluster => bail!(
				"the Kubernetes cluster {} holds Rivet cluster {}, not {}; check which cluster you meant",
				found.kubernetes_cluster,
				info.cluster,
				found.display_name()
			),
			Some(found) => println!("Checking BYOC cluster {}.\n", found.display_name()),
			None => println!("Checking BYOC cluster {}.\n", info.cluster),
		}
		let operator_ns = match (&self.operator_namespace, &target.work) {
			(Some(namespace), _) => namespace.clone(),
			(None, Some(work)) => read_chart_targets(&work.root)
				.map(|targets| targets.operator_namespace)
				.unwrap_or_else(|_| DEFAULT_OPERATOR_NAMESPACE.to_owned()),
			(None, None) => DEFAULT_OPERATOR_NAMESPACE.to_owned(),
		};
		let now = Utc::now();
		let app_repository = found
			.as_ref()
			.and_then(|found| found.app_repository.as_deref());
		let mut starting = false;
		let mut problems = 0;
		let mut waiting = 0;
		let mut warned = 0;
		let mut actions = 0;
		let mut tally = |findings: &[Finding]| {
			for finding in findings {
				match finding.severity {
					// A rollout is the Engine still starting, which the closing line says.
					Severity::Waiting
						if matches!(finding.kind.as_str(), ROLLING_OUT | ENGINE_STARTING) => {}
					Severity::Waiting => waiting += 1,
					Severity::Action => actions += 1,
					Severity::Warning => warned += 1,
					Severity::Problem | Severity::Note => {}
				}
			}
		};

		// The Engine and the collectors that send its metrics to Rivet.
		let engine_ns = info.engine_namespace.as_str();
		let mut related = BTreeSet::new();
		let mut unready = false;
		let mut engine_starting = false;
		let mut control_plane_down = false;
		let mut control_plane_waiting = false;
		let (findings, healthy) = match list(&kube, "pods", engine_ns).await {
			Ok(engine_list) => {
				let engine_pods = live_pods(&engine_list, now);
				related = related_objects(&engine_pods, &[]);
				unready = engine_pods.iter().any(|pod| !is_ready(pod));
				let findings =
					findings_of(&engine_pods, now, &flag, app_repository, engine_component);
				// Right after Rivet installs or upgrades the Engine, instances still on the old
				// image are a rollout in progress, not a missing install.
				let sets = list(&kube, "statefulsets", engine_ns).await.ok();
				let rollout = sets
					.as_ref()
					.and_then(|sets| engine_rollout(sets, &engine_pods));
				let replicas = sets.as_ref().and_then(engine_replicas);
				let mut findings = with_rollout(findings, rollout);
				let engines: Vec<&&Value> = engine_pods
					.iter()
					.filter(|pod| is_engine_instance(pod))
					.collect();
				if engines.is_empty() {
					findings.push(Finding {
						severity: Severity::Problem,
						subject: "control plane".into(),
						summary: "is not running".into(),
						advice: SEND_TO_RIVET_NOW.to_owned(),
						logs: None,
						kind: "missing".into(),
						count: 1,
					});
				}
				let ready = engines.iter().filter(|pod| is_ready(pod)).count();
				// Measured against the instances the StatefulSet asks for, so one that has not
				// been recreated yet counts as missing.
				let wanted = replicas.unwrap_or(engines.len());
				engine_starting = ready < wanted || rollout.is_some();
				recovered_as_notes(&mut findings, |_| !engine_starting && !engines.is_empty());
				control_plane_down = engine_down(&findings, ready);
				control_plane_waiting = ready == 0
					|| findings
						.iter()
						.any(|finding| finding.kind == "awaiting-engine");
				(findings, format!("{ready} of {wanted} running and ready"))
			}
			Err(error) => (
				vec![unchecked_finding("control plane", &error.to_string())],
				"could not be checked".to_owned(),
			),
		};
		tally(&findings);
		starting |= engine_starting;
		let warnings = recent_warnings(
			&list(&kube, "events", engine_ns)
				.await
				.unwrap_or(Value::Null),
			&related,
			unready,
			now,
		);
		problems += report(
			&kube,
			"Control Plane",
			engine_ns,
			(&healthy, engine_starting),
			&findings,
			&warnings,
			"instances",
			&setup_flag,
		)
		.await;

		// The operator, which is how Rivet manages the cluster.
		related = BTreeSet::new();
		unready = false;
		let (mut findings, healthy) = match list(&kube, "pods", &operator_ns).await {
			Ok(operator_list) => {
				let operator_pods = live_pods(&operator_list, now);
				related = related_objects(&operator_pods, &[]);
				// A pod that failed, such as one evicted, is reported but not waited for: its
				// replacement is the one that has to be ready.
				let running = running_pods(&operator_pods);
				unready = running.is_empty() || running.iter().any(|pod| !is_ready(pod));
				let mut findings = findings_of(&operator_pods, now, &flag, app_repository, |_| {
					Component::Operator
				});
				let operator_ready = !running.is_empty() && !unready;
				recovered_as_notes(&mut findings, |_| operator_ready);
				if operator_pods.is_empty() {
					let elsewhere = if target.kube_context.is_some() {
						" If it runs in another namespace, pass --operator-namespace."
					} else {
						""
					};
					findings.push(Finding {
						severity: Severity::Problem,
						subject: "operator".into(),
						summary:
							"is not running, so Rivet cannot install or upgrade the control plane"
								.into(),
						advice: format!("{SEND_TO_RIVET_NOW}{elsewhere}"),
						logs: None,
						kind: "missing".into(),
						count: 1,
					});
				}
				let healthy = if running.is_empty() {
					"not running".to_owned()
				} else if unready {
					"not ready yet".to_owned()
				} else {
					"running".to_owned()
				};
				(findings, healthy)
			}
			Err(error) => (
				vec![unchecked_finding("operator", &error.to_string())],
				"could not be checked".to_owned(),
			),
		};
		// The enterprise operator's commands. The standard edition has no command resource type.
		match list(&kube, "rivetcommands", &operator_ns).await {
			Ok(commands) => findings.extend(approval_findings(&commands, &operator_ns, &flag, now)),
			Err(error) if no_command_type(&error.to_string()) => {}
			Err(error) => {
				findings.push(unchecked_finding("commands from Rivet", &error.to_string()))
			}
		}
		tally(&findings);
		starting |= unready;
		let warnings = recent_warnings(
			&list(&kube, "events", &operator_ns)
				.await
				.unwrap_or(Value::Null),
			&related,
			unready,
			now,
		);
		problems += report(
			&kube,
			"Operator",
			&operator_ns,
			(&healthy, unready),
			&findings,
			&warnings,
			"instances",
			&setup_flag,
		)
		.await;

		// Actor nodes, pool by pool, whether their credentials exist, and whether each pool serves
		// RivetKit's metrics.
		let node_ns = node_ns.as_str();
		related = BTreeSet::new();
		unready = false;
		let mut nodes_starting = false;
		let (mut findings, healthy) = match list(&kube, "pods", node_ns).await {
			Ok(node_list) => {
				let node_pods = live_pods(&node_list, now);
				unready = node_pods.iter().any(|pod| !is_ready(pod));
				let mut findings = findings_of(&node_pods, now, &flag, app_repository, |_| {
					Component::ActorNodes
				});
				let deployments = match list(&kube, "deployments", node_ns).await {
					Ok(deployments) => Some(deployments),
					Err(error) => {
						findings.push(unchecked_finding("Actor node pools", &error.to_string()));
						None
					}
				};
				let deployments = deployments.unwrap_or(Value::Null);
				let pools_read = !deployments.is_null();
				related = related_objects(&node_pods, &actor_node_deployments(&deployments));
				let states = pool_states(&deployments, &node_pods);
				findings.extend(
					states
						.iter()
						.filter_map(|state| empty_pool_finding(state, &flag)),
				);
				recovered_as_notes(&mut findings, |subject| {
					states
						.iter()
						.any(|state| subject == state.subject() && !pool_starting(state))
				});
				let unready_pools: Vec<Finding> = states
					.iter()
					.filter_map(|state| {
						unready_pool_finding(state, &node_pods, &findings, now, &flag)
					})
					.collect();
				findings.extend(unready_pools);
				nodes_starting = states.iter().any(pool_starting);

				// A deploy stopped part way leaves its pool stuck until the next deploy repairs it.
				let releases = helm_limited(
					&kube,
					&["list", "--all", "--namespace", node_ns, "-o", "json"],
				)
				.await;
				match releases {
					Ok(list) => {
						for mut stuck in stuck_deploys(&list, now) {
							// The release's values name its namespace and pool.
							let values = helm_limited(
								&kube,
								&[
									"get",
									"values",
									&stuck.release,
									"--namespace",
									node_ns,
									"-o",
									"json",
								],
							)
							.await;
							stuck.owner = values
								.ok()
								.and_then(|values| serde_json::from_str::<Value>(&values).ok())
								.and_then(|values| {
									release_owner(&values).map(|(namespace, pool)| {
										(namespace.to_owned(), pool.to_owned())
									})
								});
							findings.push(stuck_deploy_finding(&stuck, &flag));
						}
					}
					Err(error) => {
						findings.push(unchecked_finding("Actor node deploys", &error.to_string()))
					}
				}
				if control_plane_down {
					blame_control_plane(&mut findings);
				}

				let token = kubectl(
					&kube,
					&[
						"get",
						"secret",
						NODE_TOKEN_SECRET,
						"--namespace",
						node_ns,
						"--ignore-not-found",
						"-o",
						"name",
					],
				)
				.await;
				match token {
					Ok(name) if name.trim().is_empty() => {
						let already = findings.iter().any(|finding| finding.kind == "token");
						if !already {
							findings.push(Finding {
								severity: Severity::Problem,
								subject: "Actor nodes".into(),
								summary: "the cluster's Actor node credentials are missing".into(),
								advice: advice(Component::ActorNodes, "token", &flag),
								logs: None,
								kind: "token".into(),
								count: 1,
							});
						}
					}
					Ok(_) => {}
					Err(error) => findings.push(unchecked_finding(
						"Actor node credentials",
						&error.to_string(),
					)),
				}

				for target in metrics_targets(&node_pods) {
					let MetricsTarget {
						namespace,
						pool,
						pod,
						port,
						path,
						separate,
					} = target;
					let raw_path =
						format!("/api/v1/namespaces/{node_ns}/pods/{pod}:{port}/proxy{path}");
					let response = kubectl_raw(&kube, &raw_path).await;
					let error_text;
					let response = match &response {
						Ok(body) => Ok(body.as_str()),
						Err(error) => {
							error_text = error.to_string();
							Err(error_text.as_str())
						}
					};
					findings.extend(metrics_finding(
						&namespace, &pool, &port, &path, separate, response,
					));
				}

				let healthy = if !states.is_empty() {
					states.iter().map(pool_line).collect::<Vec<_>>().join(", ")
				} else if pools_read {
					no_pools_line(control_plane_waiting, &flag)
				} else {
					"could not be checked".to_owned()
				};
				(findings, healthy)
			}
			Err(error) => (
				vec![unchecked_finding("Actor nodes", &error.to_string())],
				"could not be checked".to_owned(),
			),
		};
		let node_events = list(&kube, "events", node_ns).await.unwrap_or(Value::Null);
		// An unready app's readiness probe events say why /health fails.
		let links = crate::util::color_enabled();
		for finding in findings
			.iter_mut()
			.filter(|finding| finding.kind == "unready")
		{
			let Some(pod) = finding.logs.as_ref().map(|source| source.pod.clone()) else {
				continue;
			};
			if let Some((summary, advice)) = pod_health_failure(&node_events, &pod)
				.and_then(|(failure, _)| failure.explain(&pod, node_ns, links))
			{
				finding.summary = summary;
				finding.advice = advice.join("\n    ");
			}
		}
		tally(&findings);
		starting |= nodes_starting;
		let warnings = recent_warnings(&node_events, &related, unready, now);
		problems += report(
			&kube,
			ACTOR_NODES,
			node_ns,
			(&healthy, nodes_starting),
			&findings,
			&warnings,
			"Actor nodes",
			&setup_flag,
		)
		.await;

		// Public access, from this machine: whether each public hostname points at the cluster.
		if let Some(found) = &found
			&& !found.public_dns.is_empty()
		{
			let findings = public_dns_findings(&found.public_dns, &setup_flag, resolve_host).await;
			tally(&findings);
			let healthy = if findings.is_empty() {
				let hosts: Vec<&str> = found
					.public_dns
					.iter()
					.map(|record| record.host.as_str())
					.collect();
				format!("{} point at your cluster", hosts.join(", "))
			} else {
				"DNS is not set up yet".to_owned()
			};
			problems += report(
				&kube,
				"Public Access",
				"",
				(&healthy, false),
				&findings,
				&[],
				"hostnames",
				&setup_flag,
			)
			.await;
		}

		// AWS support: a version past standard support costs six times as much per hour.
		if let Some(found) = &found
			&& found.cloud == super::Cloud::Aws
		{
			let support = tokio::time::timeout(
				std::time::Duration::from_secs(30),
				super::eks::support(&found.kubernetes_cluster, &found.region),
			)
			.await;
			let findings: Vec<Finding> = match support {
				Ok(Ok(support)) => {
					support_finding(&found.kubernetes_cluster, &support, &setup_flag)
						.into_iter()
						.collect()
				}
				// Only a cost check: a failed read is worth a note, not a problem.
				Ok(Err(error)) => vec![support_unchecked(
					&found.kubernetes_cluster,
					&error.to_string(),
				)],
				Err(_) => vec![support_unchecked(
					&found.kubernetes_cluster,
					"AWS did not answer within 30 seconds",
				)],
			};
			tally(&findings);
			let healthy = match findings.first() {
				None => "on AWS standard support",
				Some(finding) if finding.severity == Severity::Note => "not checked",
				Some(_) => "not on AWS standard support",
			};
			problems += report(
				&kube,
				"Kubernetes",
				"",
				(healthy, false),
				&findings,
				&[],
				"clusters",
				&setup_flag,
			)
			.await;
		}

		let line = closing(problems, waiting, warned, actions, starting).map_err(|err| {
			anyhow::anyhow!(paint(
				&err.to_string(),
				"31",
				crate::util::stderr_color_enabled()
			))
		})?;
		println!("{}", color_closing(&line, crate::util::color_enabled()));
		Ok(())
	}
}

/// The docs page on giving a RivetKit app its own HTTP server for `/health` and `/metrics`.
pub const HTTP_SERVER_DOCS_URL: &str = "https://rivet.dev/docs/actors/http-server";

/// Why an Actor node's `/health` readiness probe fails, read from the kubelet's event message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HealthFailure {
	/// Nothing listens on the probe's port.
	Refused { port: u16 },
	/// The app answers with an HTTP status other than 200.
	Status { code: u16 },
	/// Anything else, such as a timeout.
	Other,
}

/// Classifies a readiness probe event message, such as `Readiness probe failed: Get
/// "http://10.0.0.1:3000/health": dial tcp 10.0.0.1:3000: connect: connection refused` or
/// `Readiness probe failed: HTTP probe failed with statuscode: 503`.
pub fn health_failure(message: &str) -> HealthFailure {
	if let Some(rest) = message.split("statuscode: ").nth(1) {
		let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
		if let Ok(code) = digits.parse() {
			return HealthFailure::Status { code };
		}
	}
	if message.contains("connection refused") {
		let port = message
			.split("://")
			.nth(1)
			.and_then(|rest| rest.split(['/', '"']).next())
			.and_then(|host| host.rsplit_once(':'))
			.and_then(|(_, port)| port.parse().ok());
		if let Some(port) = port {
			return HealthFailure::Refused { port };
		}
	}
	HealthFailure::Other
}

/// The newest readiness probe failure the kubelet recorded for `pod` in `events` (`kubectl get
/// events -o json`), with how many times it was seen.
pub fn pod_health_failure(events: &Value, pod: &str) -> Option<(HealthFailure, u64)> {
	events
		.get("items")?
		.as_array()?
		.iter()
		.filter(|event| text(event, "/involvedObject/name") == pod)
		.filter(|event| text(event, "/message").starts_with("Readiness probe failed"))
		.max_by_key(|event| {
			timestamp(event, "/lastTimestamp")
				.or_else(|| timestamp(event, "/eventTime"))
				.or_else(|| timestamp(event, "/metadata/creationTimestamp"))
		})
		.map(|event| {
			let count = event.get("count").and_then(Value::as_u64).unwrap_or(1);
			(health_failure(text(event, "/message")), count)
		})
}

impl HealthFailure {
	/// The headline and the advice lines for this failure of `pod` in `namespace`, or `None` for
	/// [`HealthFailure::Other`]. `links` turns the docs URL into a terminal hyperlink.
	pub fn explain(
		&self,
		pod: &str,
		namespace: &str,
		links: bool,
	) -> Option<(String, Vec<String>)> {
		match self {
			HealthFailure::Refused { port } => Some((
				format!("Your app isn't serving /health on port {port}"),
				vec![
					"RivetKit's registry.start() doesn't open a port; add a small HTTP server for /health and /metrics.".to_owned(),
					format!(
						"Docs: {}",
						super::hyperlink(HTTP_SERVER_DOCS_URL, HTTP_SERVER_DOCS_URL, links)
					),
				],
			)),
			HealthFailure::Status { code } => Some((
				format!(
					"Your app answers /health with {code}: it isn't connected to the control plane yet."
				),
				vec![format!(
					"Check its logs: kubectl logs {pod} --namespace {namespace}"
				)],
			)),
			HealthFailure::Other => None,
		}
	}
}
