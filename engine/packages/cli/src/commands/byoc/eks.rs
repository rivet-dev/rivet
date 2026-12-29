//! Moves a BYOC cluster's EKS clusters up to the Kubernetes version a kit creates, during `rivet
//! byoc upgrade`. EKS upgrades one minor version at a time and Terraform can't wait between them,
//! so the kit ignores the version after creation and this steps it: 1.34 to 1.35, to 1.36, and so
//! on. Each step is an in-place control plane upgrade; EKS Auto Mode then replaces the nodes.
//! Rerunning picks up from whatever version a cluster is on.

use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde_json::Value;

use super::tool_output;

/// The kit's AWS module, inside a cluster's Terraform root.
const AWS_MODULE_MAIN: &str = "terraform/modules/aws/main.tf";

/// How long one version step may take before the CLI stops waiting. EKS usually takes 10 to 15
/// minutes.
const STEP_TIMEOUT: Duration = Duration::from_secs(60 * 60);
/// EKS offers no notification for a finished update, so the CLI polls it, as `aws eks wait` does.
const POLL: Duration = Duration::from_secs(20);

/// An EKS cluster Terraform created for the BYOC cluster.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EksCluster {
	pub name: String,
	pub region: String,
	/// Its Kubernetes minor version, 34 for 1.34.
	pub minor: u32,
}

/// The minor of a Kubernetes `1.N` version, ignoring a patch: 35 for "1.35" or "1.35.2".
pub fn minor(version: &str) -> Option<u32> {
	let mut parts = version.trim().trim_start_matches('v').split('.');
	if parts.next()? != "1" {
		return None;
	}
	parts.next()?.parse().ok()
}

/// The minor version the kit in `root` creates EKS clusters on: the `version` of its
/// `aws_eks_cluster` resource. `None` for a kit without the AWS module.
pub fn kit_minor(root: &Path) -> Result<Option<u32>> {
	let path = root.join(AWS_MODULE_MAIN);
	let text = match std::fs::read_to_string(&path) {
		Ok(text) => text,
		Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
		Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
	};
	kit_minor_in(&text)
		.map(Some)
		.with_context(|| format!("{} has no EKS cluster version", path.display()))
}

/// The `version` of the `aws_eks_cluster` resource in the AWS module's `main.tf` text.
pub fn kit_minor_in(text: &str) -> Option<u32> {
	let block = &text[text.find("resource \"aws_eks_cluster\"")?..];
	block.lines().find_map(|line| {
		let (key, value) = line.split_once('=')?;
		if key.trim() != "version" {
			return None;
		}
		minor(value.trim().trim_matches('"'))
	})
}

/// The EKS clusters Terraform created, from the state's text. Clusters a customer brought
/// (`existing_kubernetes`) aren't in it: they're theirs to upgrade.
pub fn created_clusters(state: &str) -> Result<Vec<EksCluster>> {
	let state: Value =
		serde_json::from_str(state).context("the cluster's Terraform state is not JSON")?;
	let mut clusters = Vec::new();
	for resource in state["resources"].as_array().into_iter().flatten() {
		if resource["mode"] != "managed" || resource["type"] != "aws_eks_cluster" {
			continue;
		}
		for instance in resource["instances"].as_array().into_iter().flatten() {
			let attributes = &instance["attributes"];
			let text = |key: &str| attributes[key].as_str().unwrap_or_default().to_owned();
			let name = text("name");
			// The ARN is arn:aws:eks:<region>:<account>:cluster/<name>.
			let region = Some(text("region"))
				.filter(|region| !region.is_empty())
				.or_else(|| text("arn").split(':').nth(3).map(str::to_owned))
				.unwrap_or_default();
			let version = text("version");
			let Some(minor) = minor(&version) else {
				bail!("the state's EKS cluster {name} has an unexpected version {version:?}");
			};
			if name.is_empty() || region.is_empty() {
				bail!("the state has an EKS cluster without a name or region");
			}
			clusters.push(EksCluster {
				name,
				region,
				minor,
			});
		}
	}
	clusters.sort_by(|a, b| (&a.region, &a.name).cmp(&(&b.region, &b.name)));
	Ok(clusters)
}

/// `clusters` with the version EKS reports now. The state keeps the version of the last apply, so
/// after a run that stopped between steps the cluster is already further along than it says.
pub async fn with_live_versions(clusters: Vec<EksCluster>) -> Result<Vec<EksCluster>> {
	let mut live = Vec::with_capacity(clusters.len());
	for mut cluster in clusters {
		let described = aws(&cluster, &["describe-cluster", "--name", &cluster.name])
			.await
			.with_context(|| format!("read {}", cluster.name))?;
		let version = described["cluster"]["version"].as_str().unwrap_or_default();
		cluster.minor = minor(version)
			.with_context(|| format!("{} has an unexpected version {version:?}", cluster.name))?;
		live.push(cluster);
	}
	Ok(live)
}

/// The versions `cluster` goes through to reach `target`, one minor at a time. Empty when it is
/// already there or newer (AWS upgraded it, or a newer kit created it).
pub fn steps(cluster: &EksCluster, target: u32) -> Vec<u32> {
	(cluster.minor + 1..=target).collect()
}

/// What upgrade prints for the clusters that need steps, before it asks.
pub fn plan_lines(clusters: &[EksCluster], target: u32) -> Vec<String> {
	clusters
		.iter()
		.filter(|cluster| !steps(cluster, target).is_empty())
		.map(|cluster| {
			let count = steps(cluster, target).len();
			format!(
				"Kubernetes on {} goes from 1.{} to 1.{target}, one version at a time ({count} {}, about {} minutes). Your Actors keep running; their nodes are replaced after each step.",
				cluster.name,
				cluster.minor,
				if count == 1 { "step" } else { "steps" },
				count * 15,
			)
		})
		.collect()
}

async fn aws(cluster: &EksCluster, args: &[&str]) -> Result<Value> {
	let mut full = vec!["eks"];
	full.extend_from_slice(args);
	full.extend_from_slice(&[
		"--region",
		&cluster.region,
		"--output",
		"json",
		"--no-cli-pager",
	]);
	let output = tool_output("aws", &full, None).await?;
	serde_json::from_str(&output).with_context(|| format!("read aws eks {}", args[0]))
}

/// The upgrade blockers AWS found for the versions `cluster` steps through, such as an API the
/// next version removes, as lines to print. Insights AWS reports only as warnings don't block.
pub fn blocking_insights(insights: &Value) -> Vec<String> {
	insights["insights"]
		.as_array()
		.into_iter()
		.flatten()
		.filter(|insight| insight["insightStatus"]["status"] == "ERROR")
		.map(|insight| {
			format!(
				"{} (Kubernetes {}): {}",
				insight["name"].as_str().unwrap_or("an upgrade insight"),
				insight["kubernetesVersion"].as_str().unwrap_or("?"),
				insight["insightStatus"]["reason"]
					.as_str()
					.unwrap_or_default()
			)
		})
		.collect()
}

/// Stops before anything changes when AWS's upgrade insights find a blocker for any step.
pub async fn check_insights(clusters: &[EksCluster], target: u32) -> Result<()> {
	for cluster in clusters {
		let steps = steps(cluster, target);
		if steps.is_empty() {
			continue;
		}
		let versions = steps
			.iter()
			.map(|minor| format!("1.{minor}"))
			.collect::<Vec<_>>()
			.join(",");
		let filter = format!("kubernetesVersions={versions},categories=UPGRADE_READINESS");
		let insights = aws(
			cluster,
			&[
				"list-insights",
				"--cluster-name",
				&cluster.name,
				"--filter",
				&filter,
			],
		)
		.await
		.with_context(|| format!("read the upgrade insights of {}", cluster.name))?;
		let blockers = blocking_insights(&insights);
		if !blockers.is_empty() {
			bail!(
				"AWS found problems that block upgrading {} to Kubernetes 1.{target}:\n  {}\nNothing was changed. Fix them, or send this to Rivet, then run rivet byoc upgrade again.",
				cluster.name,
				blockers.join("\n  ")
			);
		}
	}
	Ok(())
}

/// Steps every cluster up to `target`, one minor version at a time, waiting for each.
pub async fn step_up(clusters: &[EksCluster], target: u32) -> Result<()> {
	for cluster in clusters {
		// A step a stopped run started is still going: wait for it, then read where it got to.
		let mut current = wait_active(cluster).await?;
		while current < target {
			let next = current + 1;
			eprintln!(
				"Upgrading Kubernetes on {} from 1.{current} to 1.{next}...",
				cluster.name
			);
			let started = Instant::now();
			let update = aws(
				cluster,
				&[
					"update-cluster-version",
					"--name",
					&cluster.name,
					"--kubernetes-version",
					&format!("1.{next}"),
				],
			)
			.await
			.with_context(|| format!("start upgrading {} to Kubernetes 1.{next}", cluster.name))?;
			let id = update["update"]["id"]
				.as_str()
				.context("aws eks update-cluster-version returned no update id")?
				.to_owned();
			wait_update(cluster, &id, next).await?;
			eprintln!(
				"{} is on Kubernetes 1.{next} ({} min).",
				cluster.name,
				started.elapsed().as_secs() / 60
			);
			current = next;
		}
	}
	Ok(())
}

/// Waits while `cluster` is updating, and returns its minor version once it is active.
async fn wait_active(cluster: &EksCluster) -> Result<u32> {
	let deadline = Instant::now() + STEP_TIMEOUT;
	let mut said = false;
	loop {
		let described = aws(cluster, &["describe-cluster", "--name", &cluster.name])
			.await
			.with_context(|| format!("read {}", cluster.name))?;
		let status = described["cluster"]["status"].as_str().unwrap_or_default();
		let version = described["cluster"]["version"].as_str().unwrap_or_default();
		if status == "ACTIVE" {
			let current = minor(version).with_context(|| {
				format!("{} has an unexpected version {version:?}", cluster.name)
			})?;
			if said {
				eprintln!("{} is on Kubernetes 1.{current}.", cluster.name);
			}
			return Ok(current);
		}
		if status != "UPDATING" || Instant::now() > deadline {
			bail!(
				"{} is {status}, not ACTIVE; run rivet byoc upgrade again once it is",
				cluster.name
			);
		}
		if !said {
			eprintln!(
				"Waiting for an earlier update of {} to finish...",
				cluster.name
			);
			said = true;
		}
		tokio::time::sleep(POLL).await;
	}
}

/// Waits for the update `id` of `cluster` to finish.
async fn wait_update(cluster: &EksCluster, id: &str, next: u32) -> Result<()> {
	let deadline = Instant::now() + STEP_TIMEOUT;
	loop {
		tokio::time::sleep(POLL).await;
		let described = aws(
			cluster,
			&[
				"describe-update",
				"--name",
				&cluster.name,
				"--update-id",
				id,
			],
		)
		.await
		.with_context(|| format!("read the upgrade of {}", cluster.name))?;
		match described["update"]["status"].as_str().unwrap_or_default() {
			"Successful" => return Ok(()),
			"InProgress" if Instant::now() < deadline => continue,
			"InProgress" => bail!(
				"{} is still upgrading to Kubernetes 1.{next} after an hour; run rivet byoc upgrade again to keep waiting",
				cluster.name
			),
			status => bail!(
				"upgrading {} to Kubernetes 1.{next} ended {status}: {}\nRun rivet byoc upgrade again, or send this to Rivet.",
				cluster.name,
				described["update"]["errors"]
			),
		}
	}
}

/// Where an EKS cluster stands with AWS support: its version, its upgrade policy, and whether AWS
/// still gives that version standard support.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Support {
	pub version: String,
	/// `STANDARD` or `EXTENDED`.
	pub policy: String,
	/// `STANDARD_SUPPORT` or `EXTENDED_SUPPORT`.
	pub status: String,
	/// The day standard support of the version ends, as `YYYY-MM-DD`.
	pub standard_ends: String,
}

/// Reads the support of the EKS cluster `name` in `region`, for doctor.
pub async fn support(name: &str, region: &str) -> Result<Support> {
	let cluster = EksCluster {
		name: name.to_owned(),
		region: region.to_owned(),
		minor: 0,
	};
	let described = aws(&cluster, &["describe-cluster", "--name", name]).await?;
	let version = described["cluster"]["version"]
		.as_str()
		.context("aws eks describe-cluster returned no version")?
		.to_owned();
	let versions = aws(
		&cluster,
		&["describe-cluster-versions", "--cluster-versions", &version],
	)
	.await?;
	let listed = &versions["clusterVersions"][0];
	let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
	Ok(Support {
		policy: text(&described["cluster"]["upgradePolicy"]["supportType"]),
		status: text(&listed["versionStatus"]),
		standard_ends: text(&listed["endOfStandardSupportDate"])
			.chars()
			.take(10)
			.collect(),
		version,
	})
}
