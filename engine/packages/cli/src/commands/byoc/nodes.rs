//! `rivet byoc nodes`: deploying a node pool (the same command as `rivet byoc deploy`), listing the
//! node pools deployed in the actor node namespace from their Helm releases and Deployments, and
//! deleting a pool's actor nodes by uninstalling its release. The Engine keeps the pool, and
//! secrets and the control plane are left alone.

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use clap::{Parser, Subcommand};
use serde_json::Value;

use super::{Kube, kits, reach_cluster, tool_output, valid_pool_name};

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
	/// Build and roll out your RivetKit app as a pool of actor nodes. `rivet byoc deploy` is the
	/// same command.
	Deploy(super::DeployOpts),
	/// List the node pools deployed in the cluster: ready and total actor nodes, image, CPU,
	/// memory, scale and when each was last deployed.
	List(ListOpts),
	/// Delete a node pool's actor nodes, stopping its Actors until you deploy it again. The pool's
	/// settings are forgotten; your secrets and the control plane are unchanged.
	Delete(DeleteOpts),
}

#[derive(Parser)]
struct ListOpts {
	#[command(flatten)]
	target: kits::ClusterArgs,
}

#[derive(Parser)]
struct DeleteOpts {
	/// Node pool whose actor nodes to delete.
	#[arg(long, default_value = crate::POOL_NAME)]
	pool: String,
	/// Delete without asking to confirm. Required without a terminal.
	#[arg(long)]
	yes: bool,
	#[command(flatten)]
	target: kits::ClusterArgs,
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

/// One deployed node pool, as `nodes list` shows it.
#[derive(Debug, PartialEq, Eq)]
pub struct PoolRow {
	pub pool: String,
	pub ready: u64,
	pub total: u64,
	pub image: String,
	pub cpu: String,
	pub memory: String,
	pub scale: String,
	pub deployed: String,
}

/// ` --pool <pool>` for a hint, or nothing for the default pool.
pub fn pool_flag(pool: &str) -> String {
	if pool == crate::POOL_NAME {
		String::new()
	} else {
		format!(" --pool {pool}")
	}
}

/// What `nodes delete` forgets: the settings a deploy keeps for flags left out.
const FORGOTTEN_SETTINGS: &str =
	"its settings (namespace, env vars, which secrets it reads, CPU, memory, scale and port)";

/// The question `nodes delete` asks before deleting the `nodes` actor nodes of `pool`.
pub fn delete_question(pool: &str, nodes: u64) -> String {
	let what = match nodes {
		0 => format!("the actor nodes of pool {pool}? None are running now, and"),
		1 => {
			format!("the actor node of pool {pool}? Its Actors stop until you deploy it again, and")
		}
		nodes => format!(
			"the {nodes} actor nodes of pool {pool}? Its Actors stop until you deploy it again, and"
		),
	};
	format!("Delete {what} {FORGOTTEN_SETTINGS} are forgotten: pass them again on the next deploy.")
}

/// What `nodes delete` prints once the pool's actor nodes are deleted. `flag` names the cluster as
/// [`kits::Resolved::flag`] does.
pub fn deleted_line(pool: &str, flag: &str) -> String {
	format!(
		"Deleted the actor nodes of pool {pool}. Your secrets are kept, but {FORGOTTEN_SETTINGS} are forgotten: pass them again when you deploy with rivet byoc deploy{}{flag}",
		pool_flag(pool)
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

/// The image a release runs: its digest, shortened to 12 hex digits, since deploy always deploys
/// by digest.
pub fn short_image(values: &Value) -> String {
	match values.pointer("/image/digest").and_then(Value::as_str) {
		Some(digest) if !digest.is_empty() => {
			let (algorithm, hex) = digest.split_once(':').unwrap_or(("sha256", digest));
			let short: String = hex.chars().take(12).collect();
			format!("{algorithm}:{short}")
		}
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
	let deployed = release["updated"]
		.as_str()
		.and_then(parse_helm_time)
		.map_or_else(|| "-".to_owned(), |updated| time_ago(updated, now));
	let memory = quantity(values, "/resources/limits/memory")
		.or_else(|| quantity(values, "/resources/requests/memory"));
	PoolRow {
		pool: release["name"].as_str().unwrap_or("?").to_owned(),
		ready,
		total,
		image: short_image(values),
		cpu: quantity(values, "/resources/requests/cpu").unwrap_or_else(|| "-".to_owned()),
		memory: memory.unwrap_or_else(|| "-".to_owned()),
		scale: scale(values),
		deployed,
	}
}

/// The `nodes list` output: a header and one aligned line per pool.
pub fn listing(rows: &[PoolRow]) -> Vec<String> {
	let header = [
		"POOL", "READY", "IMAGE", "CPU", "MEMORY", "SCALE", "DEPLOYED",
	]
	.map(str::to_owned);
	let mut table = vec![header.to_vec()];
	for row in rows {
		table.push(vec![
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
		let resolved = self.target.resolve()?;
		let (kube, namespace, _) = reach_cluster(&resolved).await?;
		let list = releases(&kube, &namespace).await?;
		let pools = pool_releases(&list);
		if pools.is_empty() {
			println!(
				"No actor nodes deployed; run rivet byoc deploy{}",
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
		rows.sort_by(|a, b| a.pool.cmp(&b.pool));
		for line in listing(&rows) {
			println!("{line}");
		}
		Ok(())
	}
}

impl DeleteOpts {
	async fn execute(self) -> Result<()> {
		if !valid_pool_name(&self.pool) {
			bail!(
				"--pool {} must be a DNS label: lowercase letters, digits and hyphens, at most 63 characters, starting with a letter",
				self.pool
			);
		}
		let resolved = self.target.resolve()?;
		let (kube, namespace, _) = reach_cluster(&resolved).await?;
		let list = releases(&kube, &namespace).await?;
		let deployed = pool_releases(&list)
			.into_iter()
			.any(|release| release["name"].as_str() == Some(self.pool.as_str()));
		if !deployed {
			bail!(
				"no actor nodes deployed in pool {}; rivet byoc nodes list{} shows what is deployed",
				self.pool,
				resolved.flag
			);
		}

		if !self.yes {
			let deployments = deployments(&kube, &namespace).await?;
			let (_, nodes) = node_counts(deployment_named(&deployments, &self.pool));
			let confirmed = crate::terminal::confirm(
				&delete_question(&self.pool, nodes),
				"delete the actor nodes",
			)?;
			if !confirmed {
				eprintln!("Not deleted.");
				return Ok(());
			}
		}

		tool_output(
			"helm",
			&kube.helm(&["uninstall", &self.pool, "--namespace", &namespace]),
			None,
		)
		.await
		.with_context(|| format!("delete the actor nodes of pool {}", self.pool))?;
		eprintln!("{}", deleted_line(&self.pool, &resolved.flag));
		Ok(())
	}
}
