//! `rivet byoc nodes`: deploying a node pool (the same command as `rivet byoc deploy`), listing the
//! node pools deployed in the actor node namespace from their Helm releases and Deployments, and
//! deleting a pool's actor nodes by uninstalling its release. The Engine keeps the pool, and
//! secrets and the control plane are left alone.
//!
//! A node pool belongs to one Rivet namespace: its Helm release is `<namespace>-<pool>`, so the
//! `default` pool of namespace `staging` and that of `production` are two releases.

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use clap::{Parser, Subcommand};
use serde_json::Value;

use super::{ClusterArgs, Kube, reach_cluster, tool_output, valid_pool_name};

/// How the actor node chart's releases are told apart in `helm list`, whose `chart` field is the
/// chart name and version.
const CHART_PREFIX: &str = "rivet-actor-node-";

#[derive(Parser)]
pub struct NodesOpts {
	#[command(subcommand)]
	command: NodesCommand,
}

#[derive(Subcommand)]
enum NodesCommand {
	/// Build and roll out your RivetKit app as a pool of Actor nodes. `rivet byoc deploy` is the
	/// same command.
	Deploy(super::DeployOpts),
	/// List the node pools deployed in the cluster: ready and total Actor nodes, image, CPU,
	/// memory, scale and when each was last deployed.
	List(ListOpts),
	/// Delete a node pool's Actor nodes, stopping its Actors until you deploy it again. The pool's
	/// settings are forgotten; your secrets and the control plane are unchanged.
	Delete(DeleteOpts),
}

#[derive(Parser)]
struct ListOpts {
	#[command(flatten)]
	target: ClusterArgs,
}

#[derive(Parser)]
struct DeleteOpts {
	/// Node pool whose Actor nodes to delete.
	#[arg(long, default_value = crate::POOL_NAME)]
	pool: String,
	/// Rivet namespace the pool belongs to.
	#[arg(long, default_value = DEFAULT_NAMESPACE)]
	namespace: String,
	/// Delete without asking to confirm. Required without a terminal.
	#[arg(long)]
	yes: bool,
	#[command(flatten)]
	target: ClusterArgs,
}

impl NodesOpts {
	pub async fn execute(self) -> Result<()> {
		match self.command {
			NodesCommand::Deploy(opts) => opts.execute().await,
			NodesCommand::List(opts) => opts.execute().await,
			NodesCommand::Delete(opts) => opts.execute().await,
		}
	}
}

/// The Rivet namespace `deploy` and `nodes delete` use when `--namespace` is left out.
pub const DEFAULT_NAMESPACE: &str = "default";

/// The longest release name Helm accepts.
pub const MAX_RELEASE_NAME: usize = 53;

/// The Helm release of `pool` in the Rivet namespace `namespace`, `<namespace>-<pool>`. The chart
/// names the pool's Deployment, Service, autoscaler and disruption budget after it.
pub fn release_name(namespace: &str, pool: &str) -> String {
	format!("{namespace}-{pool}")
}

/// Checks `--namespace` and `--pool` and returns the pool's release name: both must be DNS labels
/// starting with a letter, and the release name at most [`MAX_RELEASE_NAME`] characters.
pub fn checked_release_name(namespace: &str, pool: &str) -> Result<String> {
	if !valid_pool_name(pool) {
		bail!(
			"--pool {pool} must be a DNS label: lowercase letters, digits and hyphens, at most 63 characters, starting with a letter"
		);
	}
	if !valid_pool_name(namespace) {
		bail!(
			"--namespace {namespace} must be lowercase letters, digits and hyphens, starting with a letter and not ending with a hyphen, to name the pool's Kubernetes objects"
		);
	}
	let release = release_name(namespace, pool);
	if release.len() > MAX_RELEASE_NAME {
		bail!(
			"--namespace {namespace} and --pool {pool} together are too long: the pool's Helm release {release} has {} characters, and Helm allows at most {MAX_RELEASE_NAME}. Pick a shorter --pool",
			release.len()
		);
	}
	Ok(release)
}

/// The Rivet namespace and pool a release was deployed for, from its values (`helm get values`),
/// or `None` when they do not say.
pub fn release_owner(values: &Value) -> Option<(&str, &str)> {
	let namespace = values.pointer("/rivet/namespace").and_then(Value::as_str)?;
	let pool = values.pointer("/rivet/pool").and_then(Value::as_str)?;
	(!namespace.is_empty() && !pool.is_empty()).then_some((namespace, pool))
}

/// Fails when the release `release`, whose values are `values`, belongs to another namespace's
/// pool: `<namespace>-<pool>` names the same release for, say, namespace `a-b` and pool `c` as for
/// namespace `a` and pool `b-c`.
pub fn check_release_owner(values: &Value, namespace: &str, pool: &str) -> Result<()> {
	match release_owner(values) {
		Some(owner) if owner != (namespace, pool) => bail!(
			"the Helm release {} belongs to {}, not {}; pick another --pool",
			release_name(namespace, pool),
			pool_named(owner.0, owner.1),
			pool_named(namespace, pool)
		),
		_ => Ok(()),
	}
}

/// A pool in a sentence: `pool <pool>`, naming its Rivet namespace unless it is the default one.
pub fn pool_named(namespace: &str, pool: &str) -> String {
	if namespace == DEFAULT_NAMESPACE {
		format!("pool {pool}")
	} else {
		format!("pool {pool} in namespace {namespace}")
	}
}

/// A pool in a list: `<pool>`, then its Rivet namespace unless it is the default one.
pub fn pool_label(namespace: &str, pool: &str) -> String {
	if namespace == DEFAULT_NAMESPACE {
		pool.to_owned()
	} else {
		format!("{pool} (namespace {namespace})")
	}
}

/// One deployed node pool, as `nodes list` shows it.
#[derive(Debug, PartialEq, Eq)]
pub struct PoolRow {
	pub namespace: String,
	pub pool: String,
	pub ready: u64,
	pub total: u64,
	pub image: String,
	pub cpu: String,
	pub memory: String,
	pub scale: String,
	pub deployed: String,
}

/// ` --namespace <namespace> --pool <pool>` for a hint, leaving out each that is the default.
pub fn pool_flags(namespace: &str, pool: &str) -> String {
	let mut flags = String::new();
	if namespace != DEFAULT_NAMESPACE {
		flags.push_str(&format!(" --namespace {namespace}"));
	}
	if pool != crate::POOL_NAME {
		flags.push_str(&format!(" --pool {pool}"));
	}
	flags
}

/// What `nodes delete` forgets: the settings a deploy keeps for flags left out.
const FORGOTTEN_SETTINGS: &str =
	"its settings (env vars, which secrets it reads, CPU, memory, scale and port)";

/// The question `nodes delete` asks before deleting the `nodes` actor nodes of `pool` in the Rivet
/// namespace `namespace`.
pub fn delete_question(namespace: &str, pool: &str, nodes: u64) -> String {
	let pool = pool_named(namespace, pool);
	let what = match nodes {
		0 => format!("the Actor nodes of {pool}? None are running now, and"),
		1 => {
			format!("the Actor node of {pool}? Its Actors stop until you deploy it again, and")
		}
		nodes => format!(
			"the {nodes} Actor nodes of {pool}? Its Actors stop until you deploy it again, and"
		),
	};
	format!("Delete {what} {FORGOTTEN_SETTINGS} are forgotten: pass them again on the next deploy.")
}

/// What `nodes delete` prints once the pool's actor nodes are deleted. `flag` names the cluster as
/// [`super::work::Target::flag`] does.
pub fn deleted_line(namespace: &str, pool: &str, flag: &str) -> String {
	format!(
		"Deleted the Actor nodes of {}. Your secrets are kept, but {FORGOTTEN_SETTINGS} are forgotten: pass them again when you deploy with rivet byoc deploy{}{flag}",
		pool_named(namespace, pool),
		pool_flags(namespace, pool)
	)
}

/// The releases of the actor node chart in `helm list -o json`.
pub fn pool_releases(list: &Value) -> Vec<&Value> {
	list.as_array()
		.into_iter()
		.flatten()
		.filter(|release| {
			release["chart"]
				.as_str()
				.is_some_and(|chart| chart.starts_with(CHART_PREFIX))
		})
		.collect()
}

/// The Deployment `name` in `kubectl get deployments -o json`. A pool's Deployment is named after
/// its release.
pub fn deployment_named<'a>(deployments: &'a Value, name: &str) -> Option<&'a Value> {
	deployments["items"]
		.as_array()
		.into_iter()
		.flatten()
		.find(|deployment| {
			deployment.pointer("/metadata/name").and_then(Value::as_str) == Some(name)
		})
}

/// A Deployment's actor nodes: `(ready, total)`. Kubernetes leaves a count out when it is zero.
pub fn node_counts(deployment: Option<&Value>) -> (u64, u64) {
	let count = |field: &str| {
		deployment
			.and_then(|deployment| deployment["status"][field].as_u64())
			.unwrap_or(0)
	};
	(count("readyReplicas"), count("replicas"))
}

/// When Helm last deployed a release, from `helm list`'s `updated`, such as
/// `2026-11-30 10:23:45.123456789 +0000 UTC`.
pub fn parse_helm_time(updated: &str) -> Option<DateTime<Utc>> {
	let without_zone_name = updated.rsplit_once(' ').map_or(updated, |(time, _)| time);
	DateTime::parse_from_str(without_zone_name, "%Y-%m-%d %H:%M:%S%.f %z")
		.ok()
		.map(|time| time.with_timezone(&Utc))
}

/// When a pool was last deployed: the later of Helm's last release and the Deployment's last
/// rollout (its `Progressing` condition's `lastUpdateTime`). A deploy from the dashboard or the
/// operator changes the Deployment without a new Helm release, so Helm's time alone goes stale.
pub fn deployed_at(release: &Value, deployment: Option<&Value>) -> Option<DateTime<Utc>> {
	let helm = release["updated"].as_str().and_then(parse_helm_time);
	let rollout = deployment
		.and_then(|deployment| deployment.pointer("/status/conditions"))
		.and_then(Value::as_array)
		.and_then(|conditions| {
			conditions
				.iter()
				.find(|condition| condition["type"] == "Progressing")
		})
		.and_then(|condition| condition["lastUpdateTime"].as_str())
		.and_then(|time| DateTime::parse_from_rfc3339(time).ok())
		.map(|time| time.with_timezone(&Utc));
	helm.max(rollout)
}

/// How long before `now` something happened, such as `5m ago` or `3d ago`.
pub fn time_ago(then: DateTime<Utc>, now: DateTime<Utc>) -> String {
	let minutes = (now - then).num_minutes();
	if minutes < 1 {
		"just now".to_owned()
	} else if minutes < 60 {
		format!("{minutes}m ago")
	} else if minutes < 48 * 60 {
		format!("{}h ago", minutes / 60)
	} else {
		format!("{}d ago", minutes / (24 * 60))
	}
}

/// A value of the chart, which may be a string such as `"500m"` or a number such as `1`.
fn quantity(values: &Value, pointer: &str) -> Option<String> {
	match values.pointer(pointer)? {
		Value::String(text) if !text.is_empty() => Some(text.clone()),
		Value::Number(number) => Some(number.to_string()),
		_ => None,
	}
}

/// A digest such as `sha256:<hex>`, shortened to 12 hex digits.
fn short_digest(digest: &str) -> String {
	let (algorithm, hex) = digest.split_once(':').unwrap_or(("sha256", digest));
	let short: String = hex.chars().take(12).collect();
	format!("{algorithm}:{short}")
}

/// The image a pool runs. The Deployment's `actor-node` container comes first: a deploy from the
/// dashboard changes the Deployment, not the release's values. Without a Deployment, the
/// release's digest, since deploy always deploys by digest.
pub fn short_image(values: &Value, deployment: Option<&Value>) -> String {
	let running = deployment
		.and_then(|deployment| deployment.pointer("/spec/template/spec/containers"))
		.and_then(Value::as_array)
		.and_then(|containers| {
			containers
				.iter()
				.find(|container| container["name"] == "actor-node")
		})
		.and_then(|container| container["image"].as_str())
		.and_then(|image| image.split_once('@'))
		.map(|(_, digest)| digest);
	if let Some(digest) = running {
		return short_digest(digest);
	}
	match values.pointer("/image/digest").and_then(Value::as_str) {
		Some(digest) if !digest.is_empty() => short_digest(digest),
		_ => quantity(values, "/image/tag").unwrap_or_else(|| "-".to_owned()),
	}
}

/// The autoscaler's range as `min-max`, or the fixed node count when autoscaling is off.
pub fn scale(values: &Value) -> String {
	let autoscaling = values.get("autoscaling");
	let enabled = autoscaling
		.and_then(|autoscaling| autoscaling["enabled"].as_bool())
		.unwrap_or(true);
	if !enabled {
		return quantity(values, "/replicaCount").unwrap_or_else(|| "-".to_owned());
	}
	let min = quantity(values, "/autoscaling/minReplicas").unwrap_or_else(|| "?".to_owned());
	let max = quantity(values, "/autoscaling/maxReplicas").unwrap_or_else(|| "?".to_owned());
	format!("{min}-{max}")
}

/// The row of the release `release` (an entry of `helm list -o json`), whose computed values are
/// `values` (`helm get values --all -o json`) and whose Deployment is `deployment`.
pub fn pool_row(
	release: &Value,
	values: &Value,
	deployment: Option<&Value>,
	now: DateTime<Utc>,
) -> PoolRow {
	let (ready, total) = node_counts(deployment);
	let deployed = deployed_at(release, deployment)
		.map_or_else(|| "-".to_owned(), |updated| time_ago(updated, now));
	let memory = quantity(values, "/resources/limits/memory")
		.or_else(|| quantity(values, "/resources/requests/memory"));
	// The values name the namespace and pool; the release name alone cannot tell where one ends.
	let (namespace, pool) =
		release_owner(values).unwrap_or(("-", release["name"].as_str().unwrap_or("?")));
	PoolRow {
		namespace: namespace.to_owned(),
		pool: pool.to_owned(),
		ready,
		total,
		image: short_image(values, deployment),
		cpu: quantity(values, "/resources/requests/cpu").unwrap_or_else(|| "-".to_owned()),
		memory: memory.unwrap_or_else(|| "-".to_owned()),
		scale: scale(values),
		deployed,
	}
}

/// The `nodes list` output: a header and one aligned line per pool.
pub fn listing(rows: &[PoolRow]) -> Vec<String> {
	let header = [
		"NAMESPACE",
		"POOL",
		"READY",
		"IMAGE",
		"CPU",
		"MEMORY",
		"SCALE",
		"DEPLOYED",
	]
	.map(str::to_owned);
	let mut table = vec![header.to_vec()];
	for row in rows {
		table.push(vec![
			row.namespace.clone(),
			row.pool.clone(),
			format!("{}/{}", row.ready, row.total),
			row.image.clone(),
			row.cpu.clone(),
			row.memory.clone(),
			row.scale.clone(),
			row.deployed.clone(),
		]);
	}
	let columns = header.len();
	let widths: Vec<usize> = (0..columns)
		.map(|column| {
			table
				.iter()
				.map(|cells| cells[column].chars().count())
				.max()
				.unwrap_or(0)
		})
		.collect();
	table
		.iter()
		.map(|cells| {
			let mut line = String::new();
			for (column, cell) in cells.iter().enumerate() {
				if column + 1 == columns {
					line.push_str(cell);
				} else {
					let padding = widths[column] - cell.chars().count() + 2;
					line.push_str(cell);
					line.push_str(&" ".repeat(padding));
				}
			}
			line
		})
		.collect()
}

/// The Helm releases in the actor node namespace, as `helm list -o json` prints them, including
/// ones not deployed yet.
async fn releases(kube: &Kube, namespace: &str) -> Result<Value> {
	let output = tool_output(
		"helm",
		&kube.helm(&["list", "--all", "--namespace", namespace, "-o", "json"]),
		None,
	)
	.await
	.context("reach the cluster's Kubernetes API")?;
	serde_json::from_str(&output).context("helm list printed no JSON")
}

/// The Deployments of the actor node namespace, as `kubectl get deployments -o json` prints them.
async fn deployments(kube: &Kube, namespace: &str) -> Result<Value> {
	let output = tool_output(
		"kubectl",
		&kube.kubectl(&["get", "deployments", "--namespace", namespace, "-o", "json"]),
		None,
	)
	.await?;
	serde_json::from_str(&output).context("kubectl printed no Deployment list")
}

impl ListOpts {
	async fn execute(self) -> Result<()> {
		let resolved = self.target.resolve(true).await?;
		let (kube, namespace, _) = reach_cluster(&resolved).await?;
		let list = releases(&kube, &namespace).await?;
		let pools = pool_releases(&list);
		if pools.is_empty() {
			println!(
				"No Actor nodes deployed; run rivet byoc deploy{}",
				resolved.flag
			);
			return Ok(());
		}
		let deployments = deployments(&kube, &namespace).await?;
		let now = Utc::now();
		let mut rows = Vec::new();
		for release in pools {
			let name = release["name"].as_str().unwrap_or_default();
			let output = tool_output(
				"helm",
				&kube.helm(&[
					"get",
					"values",
					name,
					"--all",
					"--namespace",
					&namespace,
					"-o",
					"json",
				]),
				None,
			)
			.await?;
			let values: Value =
				serde_json::from_str(&output).context("helm get values printed no JSON")?;
			rows.push(pool_row(
				release,
				&values,
				deployment_named(&deployments, name),
				now,
			));
		}
		rows.sort_by(|a, b| (&a.namespace, &a.pool).cmp(&(&b.namespace, &b.pool)));
		for line in listing(&rows) {
			println!("{line}");
		}
		Ok(())
	}
}

impl DeleteOpts {
	async fn execute(self) -> Result<()> {
		let release = checked_release_name(&self.namespace, &self.pool)?;
		let pool = pool_named(&self.namespace, &self.pool);
		let resolved = self.target.resolve(true).await?;
		let (kube, namespace, _) = reach_cluster(&resolved).await?;
		let list = releases(&kube, &namespace).await?;
		let deployed = pool_releases(&list)
			.into_iter()
			.any(|found| found["name"].as_str() == Some(release.as_str()));
		if !deployed {
			bail!(
				"no Actor nodes deployed in {pool}; rivet byoc nodes list{} shows what is deployed",
				resolved.flag
			);
		}
		let values = tool_output(
			"helm",
			&kube.helm(&[
				"get",
				"values",
				&release,
				"--namespace",
				&namespace,
				"-o",
				"json",
			]),
			None,
		)
		.await?;
		let values: Value =
			serde_json::from_str(&values).context("helm get values printed no JSON")?;
		check_release_owner(&values, &self.namespace, &self.pool)?;

		if !self.yes {
			let deployments = deployments(&kube, &namespace).await?;
			let (_, nodes) = node_counts(deployment_named(&deployments, &release));
			let confirmed = crate::terminal::confirm(
				&delete_question(&self.namespace, &self.pool, nodes),
				"delete the Actor nodes",
			)?;
			if !confirmed {
				eprintln!("Not deleted.");
				return Ok(());
			}
		}

		tool_output(
			"helm",
			&kube.helm(&["uninstall", &release, "--namespace", &namespace]),
			None,
		)
		.await
		.with_context(|| format!("delete the Actor nodes of {pool}"))?;
		eprintln!(
			"{}",
			deleted_line(&self.namespace, &self.pool, &resolved.flag)
		);
		Ok(())
	}
}
