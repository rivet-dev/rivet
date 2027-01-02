//! `rivet byoc`: install and run a BYOC cluster, and deploy actor nodes to it. A cluster is one
//! Terraform root of the BYOC kit (`gcp/` or `aws/`) plus its state; the cluster's state bucket, in
//! the customer's cloud, holds the shared copy of both, so every command works from any machine
//! (see `work`). Every subcommand wraps what the Terraform quickstart
//! (<https://rivet.dev/docs/deploy/byoc/guide/terraform/>) and the kit's `docs/TERRAFORM.md`
//! do by hand with Terraform, Helm and kubectl.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use tokio::io::AsyncReadExt;

use crate::progress;
use crate::terminal::is_interactive;

mod api;
mod approval;
mod break_glass;
mod bucket;
mod ci;
mod cluster;
mod docker;
mod doctor;
mod eks;
mod endpoints;
mod install_code;
mod kube_error;
mod nodes;
mod secret;
mod token;
mod tools;
mod tunnel;
mod upgrade;
mod wizard;
mod work;

use api::Rivet;
use bucket::{Bucket, Lookup};
use cluster::Kube;
use work::ClusterArgs;

/// The install code variable the kit's Terraform reads when the cluster has no token yet. Agents
/// set it with a code from `createInstallCode`; otherwise apply creates one with the Rivet login.
const INSTALL_CODE: &str = "RIVET_BYOC_INSTALL_CODE";

/// Set to 1 in Terraform's environment, with the install code, when `setup --rotate-token`
/// replaces the cluster token: the kit's token helper then overwrites the token Secrets instead of
/// keeping them.
const REPLACE_TOKEN: &str = "RIVET_BYOC_REPLACE_TOKEN";

#[derive(Parser)]
#[command(after_help = tools::help())]
pub struct Opts {
	#[command(subcommand)]
	command: Commands,
}

#[derive(Subcommand)]
enum Commands {
	/// Create or reconcile your cluster in your cloud account
	Setup(SetupOpts),
	/// Update your cluster in place to the latest Rivet release
	Upgrade(upgrade::UpgradeOpts),
	/// Export your cluster's Terraform files and state into a folder for manual use
	Export(ExportOpts),
	/// Delete your cluster and everything it created in your cloud account
	Destroy(DestroyOpts),
	/// Enterprise edition: review and approve the commands Rivet sends to your operator
	#[command(subcommand)]
	Ee(EeCommands),
	/// Turn the operator's break glass on or off, or show it. Off by default: the standard
	/// operator then refuses scripts; the enterprise operator waits for your approval
	BreakGlass(break_glass::BreakGlassOpts),
	/// Build and deploy your RivetKit app as Actor nodes to your cluster. Alias for `rivet byoc
	/// nodes deploy`
	Deploy(DeployOpts),
	/// Diagnose problems in your cluster with read-only checks of the control plane, operator, and
	/// Actor nodes
	Doctor(doctor::DoctorOpts),
	/// Set, list, or delete secrets your cluster's Actor nodes read
	Secret(secret::SecretOpts),
	/// Deploy, list, or delete Actor nodes in your cluster
	Nodes(nodes::NodesOpts),
	/// Reach your cluster's control plane with your cluster's admin token
	Tunnel(tunnel::TunnelOpts),
	/// Access your cluster's admin token
	Token(token::TokenOpts),
	/// Show your cluster's addresses and desired DNS records
	Endpoints(endpoints::EndpointsOpts),
	/// Create an install code for manual Helm or Terraform deployments
	InstallCode(install_code::InstallCodeOpts),
	/// Deploy from CI: set up GitHub Actions in this git repository to deploy to your cluster
	Ci(ci::CiOpts),
}

#[derive(Subcommand)]
enum EeCommands {
	/// List the commands Rivet queued to your cluster
	#[command(visible_alias = "cmds")]
	Commands(CommandsOpts),
	/// Approve a command waiting for approval
	Approve(ApproveOpts),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Cloud {
	Aws,
	Gcp,
}

impl Cloud {
	fn name(self) -> &'static str {
		match self {
			Cloud::Aws => "aws",
			Cloud::Gcp => "gcp",
		}
	}

	/// The cloud's Terraform root in the BYOC kit.
	fn root(self) -> &'static str {
		match self {
			Cloud::Aws => "aws",
			Cloud::Gcp => "gcp",
		}
	}

	/// The input naming the AWS account or Google Cloud project the cluster runs in.
	/// The cloud an account names: AWS for a 12-digit account id, Google Cloud for a project id
	/// (6 to 30 lowercase letters, digits and hyphens, starting with a letter).
	pub fn of_account(account: &str) -> Option<Self> {
		let bytes = account.as_bytes();
		if bytes.len() == 12 && bytes.iter().all(u8::is_ascii_digit) {
			return Some(Self::Aws);
		}
		let project = (6..=30).contains(&bytes.len())
			&& bytes[0].is_ascii_lowercase()
			&& bytes
				.iter()
				.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
			&& bytes[bytes.len() - 1] != b'-';
		project.then_some(Self::Gcp)
	}

	fn account_key(self) -> &'static str {
		match self {
			Cloud::Aws => "aws_account_id",
			Cloud::Gcp => "gcp_project_id",
		}
	}
}

#[derive(Parser)]
pub struct SetupOpts {
	/// First setup only: the cloud to create the cluster in. Left out, it follows --account (a
	/// 12-digit AWS account id, else a Google Cloud project id) or --state-bucket, or is asked for.
	#[arg(long, value_enum)]
	cloud: Option<Cloud>,
	/// The cluster by name. Defaults to the cluster of the folder you're in, or asks.
	#[arg(long, env = "RIVET_CLUSTER")]
	cluster: Option<String>,
	/// The cluster's state bucket, as gs://<name> or s3://<name>. A bucket you name must already
	/// exist. Leave it out and the first setup creates rivet-byoc-<cluster>-<id>.
	#[arg(long, env = "RIVET_BYOC_STATE_BUCKET", value_name = "BUCKET")]
	state_bucket: Option<String>,
	/// The Rivet organization, when your login belongs to several.
	#[arg(long, env = "RIVET_ORG")]
	org: Option<String>,
	/// Set up without asking, even when the changes delete the cluster or its data. A later setup
	/// shows what it changes and asks only then; without a terminal it stops instead unless this
	/// is given. The first setup never asks once its settings are confirmed.
	#[arg(long)]
	yes: bool,
	/// From an exported folder: set up even when the state bucket holds newer files than it.
	#[arg(long)]
	force: bool,
	/// Replace the cluster token: setup creates an install code with your Rivet login (or uses
	/// RIVET_BYOC_INSTALL_CODE) and puts its new token in the cluster. The old token stops working
	/// and the operator and the metrics export restart.
	#[arg(long)]
	rotate_token: bool,
	/// First setup only: the AWS account id or Google Cloud project id. Defaults to your login's.
	#[arg(long)]
	account: Option<String>,
	/// First setup only: the region the cluster runs in.
	#[arg(long)]
	region: Option<String>,
	/// First setup only: reach Rivet over HTTPS at this hostname, which you add DNS records for.
	/// Setup also creates a regional hostname next to it, its first label plus -<region>:
	/// rivet.example.com gets rivet-us-east1.example.com in us-east1 (rivet-primary.example.com
	/// for a region name over 20 characters).
	#[arg(long, value_name = "HOSTNAME")]
	public: Option<String>,
	/// First setup only: reach Rivet only from inside your cloud network.
	#[arg(long)]
	private: bool,
	/// The Rivet Cloud API, for a Rivet test environment. The first setup installs against it and
	/// saves it in the cluster's folder; later runs use it to find the cluster. Defaults to
	/// production.
	#[arg(long, value_name = "URL", hide = true)]
	cloud_api: Option<String>,
	/// First setup only: the BYOC kit to create the cluster from, as a downloaded kit archive or
	/// its HTTPS link. Defaults to the latest standard kit; the enterprise edition takes the
	/// enterprise kit link Rivet sent you.
	#[arg(long, value_name = "LINK_OR_ARCHIVE")]
	kit: Option<String>,
}

#[derive(Parser)]
pub struct ExportOpts {
	/// The folder to copy the cluster's Terraform files into. It must be new or empty.
	folder: PathBuf,
	/// The cluster by name, or asks.
	#[arg(long, env = "RIVET_CLUSTER")]
	cluster: Option<String>,
	/// The cluster's state bucket, as gs://<name> or s3://<name>, when it is not the one Rivet
	/// Cloud has.
	#[arg(long, env = "RIVET_BYOC_STATE_BUCKET", value_name = "BUCKET")]
	state_bucket: Option<String>,
	/// The Rivet organization, when your login belongs to several.
	#[arg(long, env = "RIVET_ORG")]
	org: Option<String>,
	/// The Rivet Cloud API, for a Rivet test environment.
	#[arg(long, value_name = "URL", hide = true)]
	cloud_api: Option<String>,
}

#[derive(Parser)]
pub struct DestroyOpts {
	/// The cluster by name. Defaults to the cluster of the folder you're in, or asks.
	#[arg(long, env = "RIVET_CLUSTER")]
	cluster: Option<String>,
	/// The cluster's state bucket, as gs://<name> or s3://<name>, when it is not the one Rivet
	/// Cloud has.
	#[arg(long, env = "RIVET_BYOC_STATE_BUCKET", value_name = "BUCKET")]
	state_bucket: Option<String>,
	/// The Rivet organization, when your login belongs to several.
	#[arg(long, env = "RIVET_ORG")]
	org: Option<String>,
	/// Keep the state bucket. Without it, a destroy that finishes deletes the bucket setup created,
	/// never one you named with --state-bucket or one holding files rivet byoc did not write.
	#[arg(long)]
	keep_state: bool,
	/// Destroy without asking to type the cluster's name. Without a terminal it stops unless this
	/// is given.
	#[arg(long)]
	yes: bool,
	/// The Rivet Cloud API, for a Rivet test environment. Inside a Terraform folder, the folder's
	/// own setting is used.
	#[arg(long, value_name = "URL", hide = true)]
	cloud_api: Option<String>,
}

#[derive(Parser)]
pub struct CommandsOpts {
	#[command(flatten)]
	target: ClusterArgs,
	/// The operator's namespace, when it is not the default `rivet-operator`.
	#[arg(long, default_value = "rivet-operator")]
	operator_namespace: String,
}

#[derive(Parser)]
pub struct ApproveOpts {
	#[command(flatten)]
	target: ClusterArgs,
	/// The command's number, as `rivet byoc ee commands` lists it, such as `3` or `command-3`.
	command: String,
	/// Approve without asking to confirm, after reviewing the command with `rivet byoc ee commands`.
	#[arg(long)]
	yes: bool,
	/// The operator's namespace, when it is not the default `rivet-operator`.
	#[arg(long, default_value = "rivet-operator")]
	operator_namespace: String,
}

impl Opts {
	pub async fn execute(self) -> Result<()> {
		match self.command {
			Commands::Setup(opts) => opts.execute().await,
			Commands::Upgrade(opts) => opts.execute().await,
			Commands::Export(opts) => opts.execute().await,
			Commands::Destroy(opts) => opts.execute().await,
			Commands::Ee(EeCommands::Commands(opts)) => opts.execute().await,
			Commands::Ee(EeCommands::Approve(opts)) => opts.execute().await,
			Commands::BreakGlass(opts) => opts.execute().await,
			Commands::Deploy(opts) => opts.execute().await,
			Commands::Doctor(opts) => opts.execute().await,
			Commands::Secret(opts) => opts.execute().await,
			Commands::Nodes(opts) => opts.execute().await,
			Commands::Tunnel(opts) => opts.execute().await,
			Commands::Token(opts) => opts.execute().await,
			Commands::Endpoints(opts) => opts.execute().await,
			Commands::InstallCode(opts) => opts.execute().await,
			Commands::Ci(opts) => opts.execute().await,
		}
	}
}

/// What `helm upgrade` needs from the cluster's Terraform inputs: the cluster slug and the Engine
/// and operator namespaces, with Terraform's defaults.
#[derive(Debug, PartialEq, Eq)]
pub struct ChartTargets {
	pub cluster: String,
	pub engine_namespace: String,
	pub operator_namespace: String,
}

pub fn chart_targets(tfvars: &str) -> Result<ChartTargets> {
	let inputs: serde_json::Value =
		serde_json::from_str(tfvars).context("terraform.tfvars.json is not JSON")?;
	let text = |key: &str, default: Option<&str>| -> Result<String> {
		match (inputs.get(key).and_then(serde_json::Value::as_str), default) {
			(Some(value), _) => Ok(value.to_owned()),
			(None, Some(default)) => Ok(default.to_owned()),
			(None, None) => bail!("terraform.tfvars.json has no {key}"),
		}
	};
	Ok(ChartTargets {
		cluster: text("rivet_cluster", None)?,
		engine_namespace: text("kubernetes_namespace", Some("rivet"))?,
		operator_namespace: text("kubernetes_operator_namespace", Some("rivet-operator"))?,
	})
}

/// The `terraform.tfvars.json` of the Terraform root `root`.
fn read_tfvars(root: &Path) -> Result<serde_json::Value> {
	let path = root.join("terraform.tfvars.json");
	let tfvars =
		std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
	serde_json::from_str(&tfvars).context("terraform.tfvars.json is not JSON")
}

/// The chart targets from the `terraform.tfvars.json` of the Terraform root `root`.
fn read_chart_targets(root: &Path) -> Result<ChartTargets> {
	let path = root.join("terraform.tfvars.json");
	let tfvars =
		std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
	chart_targets(&tfvars)
}

/// Environment for `tar`. Archives made on macOS carry Apple extended headers (provenance
/// and other xattrs) that GNU tar warns about once per file, and macOS tar adds them unless
/// told not to. `TAR_OPTIONS` is read only by GNU tar; `COPYFILE_DISABLE` only by macOS tar.
fn tar_env(program: &str) -> Vec<(&'static str, &'static str)> {
	if program != "tar" {
		return Vec::new();
	}
	vec![
		("TAR_OPTIONS", "--warning=no-unknown-keyword"),
		("COPYFILE_DISABLE", "1"),
	]
}

/// Runs a tool the kit's docs use, failing with what to install when it is missing. Its output
/// goes to stderr, as stdout is kept for results.
async fn tool(program: &str, args: &[&str]) -> Result<()> {
	let status = tools::command(program)
		.await?
		.args(args)
		.envs(tar_env(program))
		.env_remove(INSTALL_CODE)
		.stdout(std::io::stderr())
		.status()
		.await
		.map_err(|error| match error.kind() {
			std::io::ErrorKind::NotFound => {
				anyhow::anyhow!("{program} is not installed or not on PATH")
			}
			_ => anyhow::Error::new(error).context(format!("run {program}")),
		})?;
	if !status.success() {
		bail!(
			"{program} {} failed ({status})",
			args.first().unwrap_or(&"")
		);
	}
	Ok(())
}

/// A top-level field, such as `name` or `version`, of a chart folder's `Chart.yaml`.
fn chart_field(chart: &Path, field: &str) -> Result<String> {
	let path = chart.join("Chart.yaml");
	let text =
		std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
	let prefix = format!("{field}:");
	text.lines()
		.find_map(|line| line.strip_prefix(prefix.as_str()))
		.map(|value| value.trim().trim_matches('"').to_owned())
		.with_context(|| format!("{} has no {field}", path.display()))
}

/// The version in a chart folder's `Chart.yaml`.
pub fn chart_version(chart: &Path) -> Result<String> {
	chart_field(chart, "version")
}

/// The chart name in a chart folder's `Chart.yaml`, which can differ from its folder and release
/// (the Engine chart is `rivet-engine-v3` in `charts/rivet-engine`).
pub fn chart_name(chart: &Path) -> Result<String> {
	chart_field(chart, "name")
}

/// Whether chart version `a` is newer than `b`, comparing their dotted numbers.
pub fn chart_is_newer(a: &str, b: &str) -> bool {
	let numbers = |version: &str| -> Vec<u64> {
		version
			.split(['-', '+'])
			.next()
			.unwrap_or_default()
			.split('.')
			.map(|part| part.parse().unwrap_or(0))
			.collect()
	};
	numbers(a) > numbers(b)
}

/// The chart version of Helm release `release`, from `helm list -o json` (whose `chart` is
/// `<chart name>-<version>`), or `None` when it is not installed or runs another chart.
pub fn installed_chart_version(list: &str, release: &str, chart: &str) -> Option<String> {
	let releases: serde_json::Value = serde_json::from_str(list).ok()?;
	let installed = releases
		.as_array()?
		.iter()
		.find(|entry| entry.get("name").and_then(serde_json::Value::as_str) == Some(release))?
		.get("chart")?
		.as_str()?;
	installed
		.strip_prefix(&format!("{chart}-"))
		.map(str::to_owned)
}

/// Whether a release's values (`helm get values -o json`) differ from the values file it should
/// have (`values_yaml`) plus the `--set` values (`set`).
pub fn values_differ(
	values_yaml: &str,
	installed_json: &str,
	set: &[(&str, &str)],
) -> Result<bool> {
	let mut wanted: serde_json::Value =
		serde_yaml::from_str(values_yaml).context("the values file is not YAML")?;
	if wanted.is_null() {
		wanted = serde_json::json!({});
	}
	for (key, value) in set {
		wanted[*key] = serde_json::Value::String((*value).to_owned());
	}
	let installed: serde_json::Value =
		serde_json::from_str(installed_json).context("helm get values printed no JSON")?;
	let installed = if installed.is_null() {
		serde_json::json!({})
	} else {
		installed
	};
	Ok(wanted != installed)
}

/// Whether the operator's break glass is on now, from the ConfigMap `rivet byoc break-glass`
/// patches. No ConfigMap (a chart from before break glass) is off.
async fn current_break_glass(kube: &Kube, namespace: &str) -> Result<bool> {
	let output = tool_output(
		"kubectl",
		&kube.kubectl(&[
			"get",
			"configmap",
			break_glass::CONFIG_MAP,
			"--namespace",
			namespace,
			"--ignore-not-found",
			"-o",
			"json",
		]),
		None,
	)
	.await
	.context("read the operator's break glass ConfigMap")?;
	Ok(break_glass::parse_state(&output)?.unwrap_or(false))
}

/// `helm get values -o json` without `breakGlass`, which an upgrade carries from the cluster rather
/// than from the values file.
pub fn without_break_glass(installed_json: &str) -> Result<String> {
	let mut installed: serde_json::Value =
		serde_json::from_str(installed_json).context("helm get values printed no JSON")?;
	if let Some(values) = installed.as_object_mut() {
		values.remove("breakGlass");
	}
	Ok(installed.to_string())
}

/// The values file without `breakGlass`, for the same comparison as [`without_break_glass`].
pub fn without_break_glass_yaml(values_yaml: &str) -> Result<String> {
	let mut values: serde_json::Value =
		serde_yaml::from_str(values_yaml).context("the values file is not YAML")?;
	if let Some(values) = values.as_object_mut() {
		values.remove("breakGlass");
	}
	serde_yaml::to_string(&values).context("write the values file back")
}

/// After an apply, `helm upgrade`s the installed Engine and operator charts, every time, so a
/// template change reaches the cluster even when the kit's chart version was not bumped. An
/// upgrade that changes nothing restarts nothing. It says what changed only for a newer chart or
/// other values than the values files apply wrote. The charts keep the images Rivet set.
async fn upgrade_charts(root: &Path, found: &cluster::Cluster, rerun: &str) -> Result<()> {
	let kube = Kube::open(found).await?;
	let targets = read_chart_targets(root)?;
	let releases = [
		("rivet-engine", targets.engine_namespace.as_str()),
		("rivet-operator", targets.operator_namespace.as_str()),
	];
	for (upgrade, (release, namespace)) in helm_upgrades(root, &targets).into_iter().zip(releases) {
		let list = tool_output(
			"helm",
			&kube.helm(&["list", "--namespace", namespace, "-o", "json"]),
			None,
		)
		.await?;
		let chart_dir = root.join("charts").join(release);
		let Some(installed) = installed_chart_version(&list, release, &chart_name(&chart_dir)?)
		else {
			continue;
		};
		let wanted = chart_version(&chart_dir)?;
		let values_file = if release == "rivet-engine" {
			"values.yaml"
		} else {
			"operator-values.yaml"
		};
		let values_yaml = std::fs::read_to_string(root.join(values_file))
			.with_context(|| format!("read {}", root.join(values_file).display()))?;
		let installed_values = tool_output(
			"helm",
			&kube.helm(&[
				"get",
				"values",
				release,
				"--namespace",
				namespace,
				"-o",
				"json",
			]),
			None,
		)
		.await?;
		let set: Vec<(&str, &str)> = if release == "rivet-operator" {
			vec![("cluster", targets.cluster.as_str())]
		} else {
			Vec::new()
		};
		// Break glass lives in the ConfigMap `rivet byoc break-glass` patches. The values file only
		// holds the tfvars' setting at install, so the upgrade carries the cluster's current setting
		// instead of resetting it, and it never counts as a changed setting.
		let break_glass = if release == "rivet-operator" {
			Some(format!(
				"breakGlass.enabled={}",
				current_break_glass(&kube, namespace).await?
			))
		} else {
			None
		};
		let installed_values = without_break_glass(&installed_values)?;
		let values_yaml = without_break_glass_yaml(&values_yaml)?;
		if release == "rivet-operator" {
			adopt_deploy_info(&kube, &found.actor_node_namespace, namespace).await?;
		}
		let newer = chart_is_newer(&wanted, &installed);
		let settings_changed = values_differ(&values_yaml, &installed_values, &set)?;
		let mut args: Vec<&str> = upgrade.iter().map(String::as_str).collect();
		if let Some(break_glass) = &break_glass {
			args.extend(["--set", break_glass.as_str()]);
		}
		// Helm's output (its summary, the chart's notes for people running Helm themselves, and
		// cluster warnings) is shown only when the upgrade fails, followed by the refusal in
		// plain words.
		// The release's own container, whose image `chart_updated` reports when it changed.
		let container = if release == "rivet-operator" {
			"operator"
		} else {
			"rivet-engine"
		};
		let image_before = release_image(&kube, namespace, container).await;
		let mut helm = tools::command("helm").await?;
		helm.args(kube.helm(&args))
			.env_remove(INSTALL_CODE)
			.stdin(Stdio::null());
		// A Ctrl-C does not stop Helm part way through an upgrade: Helm runs in its own process
		// group, so the terminal's Ctrl+C does not reach it, and apply, which outlasts Ctrl+C
		// (see `outlast_interrupts`), stops after it.
		#[cfg(unix)]
		helm.process_group(0);
		let output = helm.output().await.context("run helm")?;
		if !output.status.success() {
			let dim = dim_tool_output();
			let mut stderr = std::io::stderr();
			for text in [&output.stdout, &output.stderr] {
				if dim {
					stderr.write_all(&dimmed(text))?;
				} else {
					stderr.write_all(text)?;
				}
			}
			let errors = String::from_utf8_lossy(&output.stderr);
			bail!("{}", chart_upgrade_failure(release, &errors));
		}
		let image_after = release_image(&kube, namespace, container).await;
		// Only an image read both times counts as changed.
		let new_image =
			image_after.filter(|after| image_before.as_ref().is_some_and(|before| before != after));
		if newer || settings_changed || new_image.is_some() {
			eprintln!(
				"{}",
				chart_updated(
					release,
					newer.then_some((installed.as_str(), wanted.as_str())),
					new_image.as_deref(),
				)
			);
		}
		if INTERRUPTED.load(Ordering::SeqCst) {
			bail!("{}", stopped_message(rerun));
		}
	}
	Ok(())
}

/// Earlier kits' Terraform wrote the rivet-byoc ConfigMap itself; the operator chart renders it
/// now, and Helm refuses to take over an object it did not create. So before the operator upgrade
/// such a ConfigMap gets Helm's ownership metadata for the operator release in `release_namespace`,
/// and the upgrade adopts it in place. It is never deleted, so deploy can read it throughout, and
/// a failed upgrade leaves it as it was.
async fn adopt_deploy_info(kube: &Kube, namespace: &str, release_namespace: &str) -> Result<()> {
	let config_map = tool_output(
		"kubectl",
		&kube.kubectl(&[
			"get",
			"configmap",
			DEPLOY_INFO,
			"--namespace",
			namespace,
			"--ignore-not-found",
			"-o",
			"json",
		]),
		None,
	)
	.await?;
	if !deploy_info_predates_chart(&config_map) {
		return Ok(());
	}
	let [annotate, label] = adopt_args(namespace, release_namespace);
	for args in [annotate, label] {
		let args: Vec<&str> = args.iter().map(String::as_str).collect();
		tool_output("kubectl", &kube.kubectl(&args), None)
			.await
			.context("let the operator chart take over the rivet-byoc ConfigMap")?;
	}
	Ok(())
}

/// The kubectl commands that give the rivet-byoc ConfigMap in `namespace` the metadata Helm
/// checks before adopting an existing object into the `rivet-operator` release in
/// `release_namespace`: its release annotations, then its managed-by label.
pub fn adopt_args(namespace: &str, release_namespace: &str) -> [Vec<String>; 2] {
	let common = |verb: &str| {
		vec![
			verb.to_owned(),
			"configmap".to_owned(),
			DEPLOY_INFO.to_owned(),
			"--namespace".to_owned(),
			namespace.to_owned(),
			"--overwrite".to_owned(),
		]
	};
	let mut annotate = common("annotate");
	annotate.push("meta.helm.sh/release-name=rivet-operator".to_owned());
	annotate.push(format!(
		"meta.helm.sh/release-namespace={release_namespace}"
	));
	let mut label = common("label");
	label.push("app.kubernetes.io/managed-by=Helm".to_owned());
	[annotate, label]
}

/// Whether `kubectl get -o json` printed a rivet-byoc ConfigMap that no Helm release owns: one an
/// earlier kit's Terraform wrote.
pub fn deploy_info_predates_chart(config_map: &str) -> bool {
	let Ok(config_map) = serde_json::from_str::<serde_json::Value>(config_map) else {
		return false;
	};
	config_map
		.pointer("/metadata/annotations/meta.helm.sh~1release-name")
		.is_none()
		&& config_map.pointer("/metadata/name").is_some()
}

/// The images of the container `container` in the Deployments and StatefulSets of `namespace`,
/// one per line, or `None` when they cannot be read or there are none.
async fn release_image(kube: &Kube, namespace: &str, container: &str) -> Option<String> {
	let template = format!(
		"jsonpath={{range .items[*]}}{{.spec.template.spec.containers[?(@.name==\"{container}\")].image}}{{\"\\n\"}}{{end}}"
	);
	let images = tool_output(
		"kubectl",
		&kube.kubectl(&[
			"get",
			"deployments,statefulsets",
			"--namespace",
			namespace,
			"-o",
			&template,
		]),
		None,
	)
	.await
	.ok()?;
	let images: Vec<&str> = images
		.lines()
		.map(str::trim)
		.filter(|image| !image.is_empty())
		.collect();
	(!images.is_empty()).then(|| images.join(", "))
}

/// What apply says after upgrading `release`: from one chart version to another when `versions`
/// is set, or for changed values (the user's settings or the kit's) with the same chart.
/// `new_image` is the image the upgrade moved the release to, when it changed it.
pub fn chart_updated(
	release: &str,
	versions: Option<(&str, &str)>,
	new_image: Option<&str>,
) -> String {
	let what = match versions {
		Some((from, to)) => format!("Updated {release} from chart {from} to {to}."),
		None => format!("Updated {release}'s settings."),
	};
	match new_image {
		Some(image) => format!("{what} Its image is now {image}."),
		None => format!("{what} It keeps the image Rivet set."),
	}
}

/// The error apply shows when the cluster refuses a control plane or operator chart upgrade, which
/// runs after Terraform applied and saved its changes.
pub fn chart_upgrade_failure(release: &str, error: &str) -> String {
	let part = match release {
		"rivet-engine" => "the control plane",
		"rivet-operator" => "the operator",
		other => other,
	};
	format!(
		"the cluster did not accept the update to {part}: {}. The rest of setup was applied and saved; run rivet byoc setup again to retry the update, or run rivet byoc doctor to see why",
		explain_chart_refusal(error)
	)
}

/// The `helm upgrade` commands of the docs' Upgrades step, from the Terraform root `root`, which
/// holds the charts.
pub fn helm_upgrades(root: &Path, targets: &ChartTargets) -> Vec<Vec<String>> {
	let path = |relative: &str| root.join(relative).display().to_string();
	vec![
		vec![
			"upgrade".into(),
			"rivet-engine".into(),
			path("charts/rivet-engine"),
			"--namespace".into(),
			targets.engine_namespace.clone(),
			"-f".into(),
			root.join("values.yaml").display().to_string(),
		],
		vec![
			"upgrade".into(),
			"rivet-operator".into(),
			path("charts/rivet-operator"),
			"--namespace".into(),
			targets.operator_namespace.clone(),
			"-f".into(),
			root.join("operator-values.yaml").display().to_string(),
			"--set".into(),
			format!("cluster={}", targets.cluster),
		],
	]
}

impl CommandsOpts {
	async fn execute(self) -> Result<()> {
		let target = self.target.resolve(true).await?;
		let (kube, _, _) = reach_cluster(&target).await?;
		let output = tool_output(
			"kubectl",
			&kube.kubectl(&[
				"get",
				"rivetcommands",
				"--namespace",
				&self.operator_namespace,
				"-o",
				"json",
			]),
			None,
		)
		.await
		.context("list RivetCommand resources; only the enterprise operator keeps them")?;
		let list: serde_json::Value =
			serde_json::from_str(&output).context("kubectl printed no RivetCommand list")?;
		let commands: Vec<approval::Command> = list
			.get("items")
			.and_then(serde_json::Value::as_array)
			.map(|items| items.iter().map(approval::Command::parse).collect())
			.unwrap_or_default();
		if commands.is_empty() {
			eprintln!("No commands from Rivet yet.");
			return Ok(());
		}
		for line in approval::listing(&commands, chrono::Utc::now()) {
			println!("{line}");
		}
		Ok(())
	}
}

impl ApproveOpts {
	async fn execute(self) -> Result<()> {
		let idx = approval::parse_idx(&self.command)?;
		let name = format!("command-{idx}");
		let target = self.target.resolve(true).await?;
		let (kube, _, _) = reach_cluster(&target).await?;
		let flag = target.flag.clone();

		// Show what the command does, and refuse one that is not waiting for approval.
		let output = tool_output(
			"kubectl",
			&kube.kubectl(&[
				"get",
				"rivetcommand",
				&name,
				"--namespace",
				&self.operator_namespace,
				"--ignore-not-found",
				"-o",
				"json",
			]),
			None,
		)
		.await
		.context("read the RivetCommand; only the enterprise operator keeps them")?;
		let command = approval::Command::parse(&approval::require_found(&output, idx)?);
		if let Some(reason) = approval::refusal(&command, chrono::Utc::now()) {
			bail!("{reason}");
		}
		for line in approval::describe(&command, chrono::Utc::now()) {
			eprintln!("{line}");
		}
		eprintln!();

		if !self.yes {
			if !is_interactive() {
				bail!(
					"no terminal to confirm on; review the command above, then pass --yes to approve it"
				);
			}
			let confirmed = match inquire::Confirm::new(&format!(
				"Approve command {idx}? It runs right away and cannot be undone."
			))
			.with_default(false)
			.prompt()
			{
				Err(error) if prompt_cancelled(&error) => {
					eprintln!("Nothing was changed.");
					return Ok(());
				}
				confirmed => confirmed.context("confirm the approval")?,
			};
			if !confirmed {
				eprintln!("Not approved. It stays waiting until it expires.");
				return Ok(());
			}
		}

		// The prompt may have waited past the expiry.
		if let Some(reason) = approval::refusal(&command, chrono::Utc::now()) {
			bail!("{reason}");
		}
		let patch = approval::approve_patch(&command.resource_version);
		tool_output(
			"kubectl",
			&kube.kubectl(&[
				"patch",
				"rivetcommand",
				&name,
				"--namespace",
				&self.operator_namespace,
				"--type",
				"merge",
				"-p",
				&patch,
			]),
			None,
		)
		.await
		.map_err(|error| {
			let text = format!("{error:#}");
			if text.contains("Conflict") || text.contains("the object has been modified") {
				anyhow::anyhow!(
					"command {idx} changed while you were reviewing it and was not approved; run this again to see it as it is now"
				)
			} else {
				error.context("approve the RivetCommand")
			}
		})?;
		eprintln!(
			"Approved command {idx}. Approval cannot be withdrawn. Follow it with: rivet byoc ee commands{flag}"
		);
		Ok(())
	}
}

/// The cloud of the BYOC Terraform root at `dir`, or `None` when `dir` is not one: the kit's
/// Terraform code with its charts and `release.json`, whose settings name the cloud.
pub fn root_cloud(dir: &Path) -> Option<Cloud> {
	if !dir.join("main.tf").is_file()
		|| !dir.join("release.json").is_file()
		|| !dir.join("charts/rivet-operator").is_dir()
	{
		return None;
	}
	let tfvars = read_tfvars(dir).ok()?;
	[Cloud::Gcp, Cloud::Aws]
		.into_iter()
		.find(|cloud| tfvars.get(cloud.account_key()).is_some())
}

/// The DNS records to add for public access, from a `deployment` output's `dns_records`, as lines
/// of type, name and value (one line per value), or `None` when there are none (private access).
pub fn dns_records_text(deployment: &serde_json::Value) -> Option<String> {
	let records = deployment.get("dns_records")?.as_array()?;
	let mut text = format!(
		"\n{}\n",
		yellow("Add these DNS records at your DNS provider:")
	);
	text.push_str(&records_table(records)?);
	text.push_str("HTTPS starts working once they validate.");
	Some(text)
}

/// The DNS records the AWS certificate check prints while apply runs, from a line of Terraform's
/// output, as soon as they are known: apply waits until they are added and validate.
pub fn certificate_records_text(line: &str) -> Option<String> {
	const PHASE: &str = r#""phase": "certificate_dns_validation""#;
	let plain = String::from_utf8_lossy(&without_colors(line.as_bytes())).into_owned();
	if !plain.contains(PHASE) {
		return None;
	}
	let event: serde_json::Value =
		serde_json::from_str(plain.get(plain.find('{')?..)?.trim()).ok()?;
	let mut text = format!(
		"\n{}\n",
		yellow(
			"Add these DNS records at your DNS provider now, and keep them: the certificate for HTTPS needs them."
		)
	);
	text.push_str(&records_table(event.get("records")?.as_array()?)?);
	text.push_str("Setup waits until they validate, up to 75 minutes, then goes on by itself.\n");
	Some(text)
}

/// `records` as aligned lines of type, name and value (one line per value), or `None` when
/// there are none.
fn records_table(records: &[serde_json::Value]) -> Option<String> {
	let mut rows: Vec<(String, String, String)> = Vec::new();
	for record in records {
		let kind = record["type"].as_str().unwrap_or_default().to_owned();
		let name = record["name"]
			.as_str()
			.unwrap_or_default()
			.trim_end_matches('.')
			.to_owned();
		for value in record["values"].as_array().into_iter().flatten() {
			let value = value
				.as_str()
				.unwrap_or_default()
				.trim_end_matches('.')
				.to_owned();
			rows.push((kind.clone(), name.clone(), value));
		}
	}
	if rows.is_empty() {
		return None;
	}
	let kind_width = rows.iter().map(|row| row.0.len()).max().unwrap_or(0);
	let name_width = rows.iter().map(|row| row.1.len()).max().unwrap_or(0);
	let mut text = String::new();
	for (kind, name, value) in rows {
		text.push_str(&format!(
			"  {kind:kind_width$}  {name:name_width$}  {value}\n"
		));
	}
	Some(text)
}

/// The Cloud API the root applies with, by Terraform's precedence: a `*.auto.tfvars.json` file
/// (in name order, the last one wins) over `terraform.tfvars.json`, else production. Rivet's
/// non-production setups put it in `rivet.auto.tfvars.json`.
pub fn cloud_api_url(root: &Path) -> Result<String> {
	let mut files = vec![root.join("terraform.tfvars.json")];
	let mut auto: Vec<PathBuf> = std::fs::read_dir(root)
		.with_context(|| format!("read {}", root.display()))?
		.filter_map(|entry| entry.ok().map(|entry| entry.path()))
		.filter(|path| {
			path.file_name()
				.and_then(|name| name.to_str())
				.is_some_and(|name| name.ends_with(".auto.tfvars.json"))
		})
		.collect();
	auto.sort();
	files.extend(auto);

	let mut url = crate::DEFAULT_CLOUD_API.to_owned();
	for file in files {
		let Ok(text) = std::fs::read_to_string(&file) else {
			continue;
		};
		let inputs: serde_json::Value = serde_json::from_str(&text)
			.with_context(|| format!("{} is not JSON", file.display()))?;
		if let Some(value) = inputs
			.get("cloud_api_url")
			.and_then(serde_json::Value::as_str)
		{
			url = value.to_owned();
		}
	}
	Ok(url)
}

/// The file `--cloud-api` writes, which [`cloud_api_url`] reads over `terraform.tfvars.json`.
pub const CLOUD_API_FILE: &str = "rivet.auto.tfvars.json";

/// Rivet's metrics ingest for each Cloud API other than production, whose ingest is the kit's
/// default. The dashboard's `cluster-config.ts` holds the same list.
const METRICS_ENDPOINTS: &[(&str, &str)] = &[(
	"https://cloud-api.staging.rivet.dev",
	"https://otel.staging.rivet.dev",
)];

/// The origin of a `--cloud-api` URL: HTTPS, or plain HTTP to this machine, without a path.
pub fn cloud_api_origin(url: &str) -> Result<String> {
	let parsed = url::Url::parse(url).with_context(|| format!("--cloud-api {url} is not a URL"))?;
	let local = matches!(parsed.host_str(), Some("localhost" | "127.0.0.1"));
	if !(parsed.scheme() == "https" || (parsed.scheme() == "http" && local))
		|| parsed.path() != "/"
		|| parsed.query().is_some()
		|| !parsed.username().is_empty()
	{
		bail!("--cloud-api takes an https:// origin, without a path");
	}
	Ok(parsed.origin().ascii_serialization())
}

/// Saves `url` as the root's Cloud API in [`CLOUD_API_FILE`], with its metrics ingest when known,
/// keeping the file's other inputs.
pub fn write_cloud_api(root: &Path, url: &str) -> Result<()> {
	let path = root.join(CLOUD_API_FILE);
	let mut inputs = match std::fs::read_to_string(&path) {
		Ok(text) => serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&text)
			.with_context(|| format!("{} is not a JSON object", path.display()))?,
		Err(error) if error.kind() == std::io::ErrorKind::NotFound => serde_json::Map::new(),
		Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
	};
	inputs.insert("cloud_api_url".to_owned(), url.into());
	match METRICS_ENDPOINTS.iter().find(|(api, _)| *api == url) {
		Some((_, ingest)) => {
			inputs.insert("metrics_endpoint".to_owned(), (*ingest).into());
		}
		None => {
			inputs.remove("metrics_endpoint");
		}
	}
	std::fs::write(&path, serde_json::to_string_pretty(&inputs)? + "\n")
		.with_context(|| format!("write {}", path.display()))
}

/// `RIVET_BYOC_INSTALL_CODE`, when set: an install code an agent created for the cluster.
fn install_code() -> Option<String> {
	std::env::var(INSTALL_CODE)
		.ok()
		.map(|code| code.trim().to_owned())
		.filter(|code| !code.is_empty())
}

/// Runs `terraform -chdir=<root> <args>`, with the install code in its environment when given.
/// `args` starts with the subcommand. Its output is shown as [`run_terraform`] shows it.
pub async fn terraform(root: &Path, args: &[&str], code: Option<&str>) -> Result<()> {
	let streamed = run_terraform(root, args, code, false, false).await?;
	if !streamed.status.success() {
		bail!(
			"terraform {} failed ({})",
			args.first().unwrap_or(&""),
			streamed.status
		);
	}
	Ok(())
}

/// [`terraform`] without showing its output unless it fails, for `terraform init`, whose report
/// tells the user nothing when it works.
pub async fn terraform_quiet(root: &Path, args: &[&str]) -> Result<()> {
	let streamed = run_terraform(root, args, None, false, true).await?;
	if !streamed.status.success() {
		bail!(
			"terraform {} failed ({})",
			args.first().unwrap_or(&""),
			streamed.status
		);
	}
	Ok(())
}

/// Runs Terraform's `plan` or `apply` like [`terraform`]. When render.py refused the chart
/// values, it fails with that reason in plain words after Terraform's own error. With
/// `replace_token` and a code, the token helper replaces the cluster token with the code's.
async fn terraform_changes(
	root: &Path,
	args: &[&str],
	code: Option<&str>,
	replace_token: bool,
) -> Result<()> {
	let streamed = run_terraform(root, args, code, replace_token, false).await?;
	if streamed.status.success() {
		return Ok(());
	}

	let errors = String::from_utf8_lossy(&streamed.stderr);
	let output = String::from_utf8_lossy(&without_colors(&streamed.stdout)).into_owned();
	let planning_failed = output.contains(PLANNING_FAILED) || output.contains(PLANNED_BUT_FAILED);
	let locked = errors.contains(STATE_LOCKED) || output.contains(STATE_LOCKED);
	let message = match chart_values_refusal(&errors, planning_failed) {
		Some(message) => message,
		None if locked => {
			let backend = std::fs::read_to_string(root.join(".terraform/terraform.tfstate"))
				.unwrap_or_default();
			state_locked_message(&format!("{errors}\n{output}"), &backend)
		}
		None if errors.contains(UNFINISHED_INSTALL_MARKER) => UNFINISHED_INSTALL.to_owned(),
		None => format!(
			"terraform {} failed ({})",
			args.first().unwrap_or(&""),
			streamed.status
		),
	};
	if planning_failed || locked {
		return Err(BeforeChanges(message).into());
	}
	Err(anyhow::anyhow!("{message}"))
}

/// How Terraform starts its error when another run holds the state lock.
const STATE_LOCKED: &str = "Error acquiring the state lock";

/// The value of the field `name` (such as `Who`) in the `Lock Info:` block Terraform prints with
/// a lock error, when it is there and not empty.
fn lock_field<'a>(output: &'a str, name: &str) -> Option<&'a str> {
	let label = format!("{name}:");
	output
		.lines()
		.map(str::trim)
		.find_map(|line| line.strip_prefix(label.as_str()))
		.map(str::trim)
		.filter(|value| !value.is_empty())
}

/// The command that deletes the state lock of the backend Terraform set up, from the text of the
/// root's `.terraform/terraform.tfstate`: the gcs backend's `<prefix>/default.tflock` object, or
/// the s3 backend's `<key>.tflock` object with `use_lockfile`.
pub fn unlock_command(backend: &str) -> Option<String> {
	let file: serde_json::Value = serde_json::from_str(backend).ok()?;
	let config = &file["backend"]["config"];
	let bucket = config["bucket"]
		.as_str()
		.filter(|bucket| !bucket.is_empty())?;
	match file.pointer("/backend/type")?.as_str()? {
		"gcs" => {
			let prefix = config["prefix"].as_str().unwrap_or("").trim_matches('/');
			let object = if prefix.is_empty() {
				"default.tflock".to_owned()
			} else {
				format!("{prefix}/default.tflock")
			};
			Some(format!("gcloud storage rm gs://{bucket}/{object}"))
		}
		"s3" if config["use_lockfile"].as_bool() == Some(true) => {
			let key = config["key"].as_str().filter(|key| !key.is_empty())?;
			Some(format!("aws s3 rm s3://{bucket}/{key}.tflock"))
		}
		_ => None,
	}
}

/// How [`state_locked_message`] starts.
const LOCK_HELD: &str = "another rivet byoc run holds this cluster's lock";

/// What a run fails with when another run holds the cluster's state lock: Terraform's `output`
/// names who took it and when, and `backend` is the text of the root's
/// `.terraform/terraform.tfstate`, which says where the lock is.
pub fn state_locked_message(output: &str, backend: &str) -> String {
	let held = match (lock_field(output, "Who"), lock_field(output, "Created")) {
		(Some(who), Some(created)) => format!(" (taken by {who} at {created})"),
		(Some(who), None) => format!(" (taken by {who})"),
		(None, Some(created)) => format!(" (taken at {created})"),
		(None, None) => String::new(),
	};
	let unlock = match unlock_command(backend) {
		Some(command) => format!("delete the lock with: {command}"),
		None => "delete the lock in the cluster's Terraform backend".to_owned(),
	};
	format!(
		"{LOCK_HELD}{held}, so nothing was changed. Wait for it to finish, then run this again. If no run is going, as when one was stopped part way, {unlock}"
	)
}

/// A Terraform failure before it changed anything: planning failed, or the state was locked.
/// The bucket then gets no snapshot, as the folder applied nothing.
#[derive(Debug)]
pub struct BeforeChanges(pub String);

impl std::fmt::Display for BeforeChanges {
	fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		formatter.write_str(&self.0)
	}
}

impl std::error::Error for BeforeChanges {}

/// Whether Terraform got past planning before `error`, so the folder may have changed the cloud.
pub fn past_planning(error: &anyhow::Error) -> bool {
	error.downcast_ref::<BeforeChanges>().is_none()
}

/// Runs Terraform, all its output on stderr (dimmed on a terminal), without its own colors so its
/// color resets do not end the dimming and its log file stays plain. What it prints that users
/// have no use for is left out (see [`TerraformFilter`]); with `quiet`, nothing is shown unless it
/// fails. Its full output also goes to the run's log file, whose path a failure prints. With a
/// code, the token helper redeems it for the cluster token when the cluster has none, or, with
/// `replace_token`, in place of its token.
async fn run_terraform(
	root: &Path,
	args: &[&str],
	code: Option<&str>,
	replace_token: bool,
	quiet: bool,
) -> Result<Streamed> {
	let dim = dim_tool_output();
	let mut command = tools::command("terraform").await?;
	command.arg(format!("-chdir={}", root.display()));
	if let Some((subcommand, rest)) = args.split_first() {
		command.arg(subcommand);
		command.arg("-no-color");
		command.args(rest);
	}
	match code {
		Some(code) => command.env(INSTALL_CODE, code),
		None => command.env_remove(INSTALL_CODE),
	};
	match code {
		Some(_) if replace_token => command.env(REPLACE_TOKEN, "1"),
		_ => command.env_remove(REPLACE_TOKEN),
	};
	if REMOVE_UNFINISHED.load(Ordering::SeqCst) {
		command.env(REMOVE_UNFINISHED_VARIABLE, "1");
	} else {
		command.env_remove(REMOVE_UNFINISHED_VARIABLE);
	}
	let log = open_terraform_log(args);
	let streamed = stream(
		"terraform",
		&mut command,
		Shown {
			dim,
			certificates: true,
			terraform: true,
			quiet,
			label: terraform_label(
				args.first().copied().unwrap_or_default(),
				RESUMING.load(Ordering::SeqCst),
			),
		},
		log,
	)
	.await?;
	if !streamed.status.success() {
		if quiet {
			let mut stderr = std::io::stderr();
			for text in [&streamed.stdout, &streamed.stderr] {
				if dim {
					stderr.write_all(&dimmed(text))?;
				} else {
					stderr.write_all(text)?;
				}
			}
		}
		if let Some(path) = TERRAFORM_LOG.get() {
			eprintln!("{}", terraform_log_line(path));
		}
	}
	if INTERRUPTED.load(Ordering::SeqCst) {
		bail!("{STOPPED}");
	}
	Ok(streamed)
}

/// Whether this run continues a first setup that stopped part way: the state holds resources,
/// but not the finished cluster.
static RESUMING: AtomicBool = AtomicBool::new(false);

/// The step line for the Terraform `subcommand`, or empty for one shown without it. A first
/// setup that stopped part way says it resumes rather than plans.
pub fn terraform_label(subcommand: &str, resuming: bool) -> &'static str {
	match subcommand {
		"plan" if resuming => "Resuming cluster provisioning",
		"plan" => "Planning the changes",
		"apply" => "Applying the changes",
		_ => "",
	}
}

/// The file this run of `rivet byoc` writes Terraform's full output to, once
/// [`start_terraform_log`] named it.
static TERRAFORM_LOG: OnceLock<PathBuf> = OnceLock::new();

/// Where a run started at `at` writes Terraform's full output for cluster `cluster`, under the
/// cache folder `cache`: `<cache>/rivet/byoc/<cluster>/logs/<timestamp>.log`.
pub fn terraform_log_path(
	cache: &Path,
	cluster: &str,
	at: chrono::DateTime<chrono::Utc>,
) -> PathBuf {
	cache
		.join("rivet")
		.join("byoc")
		.join(cluster)
		.join("logs")
		.join(format!("{}.log", at.format("%Y%m%d-%H%M%S")))
}

/// What a failed Terraform run says about the log file at `path`.
pub fn terraform_log_line(path: &Path) -> String {
	format!("The full Terraform output is in {}", path.display())
}

/// Names this run's Terraform log file, for cluster `cluster`. The first call wins, so an upgrade
/// and the setup it runs share one file. Without a cache folder there is no log.
fn start_terraform_log(cluster: &str) {
	let Some(cache) =
		dirs::cache_dir().or_else(|| dirs::home_dir().map(|home| home.join(".cache")))
	else {
		return;
	};
	let _ = TERRAFORM_LOG.set(terraform_log_path(&cache, cluster, chrono::Utc::now()));
}

/// The run's log file, opened to append one Terraform run with the command as its header, or
/// None when there is no log or it cannot be written. The log holds what Terraform printed, so
/// only the user can read it.
fn open_terraform_log(args: &[&str]) -> Option<std::fs::File> {
	let path = TERRAFORM_LOG.get()?;
	let directory = path.parent()?;
	std::fs::create_dir_all(directory).ok()?;
	let mut options = std::fs::OpenOptions::new();
	options.create(true).append(true);
	#[cfg(unix)]
	{
		use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
		let _ = std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700));
		options.mode(0o600);
	}
	let mut file = options.open(path).ok()?;
	writeln!(file, "\n$ terraform {}", args.join(" ")).ok()?;
	Some(file)
}

/// Drops, from Terraform's standard output, what it prints that users of `rivet byoc` have no use
/// for, line by line: the hint to apply the saved plan by hand (`rivet byoc` applies it), and the
/// dumps of the root's outputs, both the plan's "Changes to Outputs:" and the "Outputs:" an apply
/// ends with. The plan's resource changes and summary and the apply's progress stay. It works on
/// Terraform's plain output (`-no-color`), ignoring any color codes.
#[derive(Default)]
pub struct TerraformFilter {
	/// The start of a line whose end has not arrived yet.
	partial: Vec<u8>,
	/// A separator line and the blank lines after it, held until the next line shows whether the
	/// saved plan's hint, which they introduce, follows.
	held: Vec<Vec<u8>>,
	skip: Skip,
}

/// What [`TerraformFilter`] is leaving out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Skip {
	#[default]
	Nothing,
	/// "Saved the plan to: ..." up to its `terraform apply "<plan>"` line.
	SavedPlan,
	/// A plan's "Changes to Outputs:" block: its blank and indented lines.
	PlannedOutputs,
	/// An apply's "Outputs:", which ends its output.
	Outputs,
}

impl TerraformFilter {
	/// Takes Terraform's next bytes and returns the whole lines among them to show.
	pub fn feed(&mut self, bytes: &[u8]) -> Vec<u8> {
		self.partial.extend_from_slice(bytes);
		let mut shown = Vec::new();
		while let Some(end) = self.partial.iter().position(|byte| *byte == b'\n') {
			let line: Vec<u8> = self.partial.drain(..=end).collect();
			self.line(line, &mut shown);
		}
		shown
	}

	/// What is left to show once Terraform is done.
	pub fn finish(&mut self) -> Vec<u8> {
		let mut shown = Vec::new();
		if !self.partial.is_empty() {
			let line = std::mem::take(&mut self.partial);
			self.line(line, &mut shown);
		}
		if self.skip == Skip::Nothing {
			for held in self.held.drain(..) {
				shown.extend_from_slice(&held);
			}
		}
		shown
	}

	fn line(&mut self, line: Vec<u8>, shown: &mut Vec<u8>) {
		let plain = String::from_utf8_lossy(&without_colors(&line)).into_owned();
		let text = plain.trim_end();
		match self.skip {
			Skip::Outputs => return,
			Skip::SavedPlan => {
				if text.trim_start().starts_with("terraform apply") {
					self.skip = Skip::Nothing;
				}
				return;
			}
			Skip::PlannedOutputs => {
				if text.is_empty() || text.starts_with(char::is_whitespace) {
					return;
				}
				self.skip = Skip::Nothing;
			}
			Skip::Nothing => {}
		}
		if text.starts_with("Saved the plan to:") {
			self.held.clear();
			self.skip = Skip::SavedPlan;
			return;
		}
		if text == "Changes to Outputs:" || text == "Outputs:" {
			self.held.clear();
			self.skip = if text == "Outputs:" {
				Skip::Outputs
			} else {
				Skip::PlannedOutputs
			};
			return;
		}
		if text.starts_with('─') {
			for held in self.held.drain(..) {
				shown.extend_from_slice(&held);
			}
			self.held.push(line);
			return;
		}
		if text.is_empty() && !self.held.is_empty() {
			self.held.push(line);
			return;
		}
		for held in self.held.drain(..) {
			shown.extend_from_slice(&held);
		}
		shown.extend_from_slice(&line);
	}
}

/// What the kit's chart install helper prints when a chart's first install never finished.
const UNFINISHED_INSTALL_MARKER: &str = "first install did not finish";

/// What apply fails with when a chart's first install never finished and was not removed.
const UNFINISHED_INSTALL: &str = "the first install of Rivet in your cluster did not finish";

/// Set to 1 in Terraform's environment once the user agreed to remove an unfinished first install;
/// the chart install helper then uninstalls it before installing again.
const REMOVE_UNFINISHED_VARIABLE: &str = "RIVET_BYOC_REMOVE_UNFINISHED_INSTALL";

/// Whether the user agreed, during this apply, to remove an unfinished first install.
static REMOVE_UNFINISHED: AtomicBool = AtomicBool::new(false);

/// Whether Ctrl+C was pressed while Terraform ran.
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

/// What Terraform's runs fail with once they stopped after a Ctrl+C; apply replaces it with
/// [`stopped_message`].
const STOPPED: &str = "stopped part way";

/// What apply says once Terraform has stopped after a Ctrl+C, with the command that continues:
/// `rerun`, such as `rivet byoc setup --cluster prod`.
pub fn stopped_message(rerun: &str) -> String {
	format!("stopped part way. Run {rerun} again to continue")
}

/// What apply says when Terraform failed with `error`: how to continue, with `rerun`, such as
/// `rivet byoc setup --cluster prod`.
pub fn failed_message(error: &str, rerun: &str) -> String {
	// A held lock says what to do itself; nothing was created to continue from.
	if error.contains(LOCK_HELD) {
		return error.to_owned();
	}
	format!(
		"{error}\n\nFix the problem reported above, then run {rerun} again; it continues from what was already created. Once the cluster exists, rivet byoc doctor checks it and says what to do."
	)
}

/// Fails with [`STOPPED`] once Ctrl+C was pressed, so a run stops before its next step.
fn check_not_interrupted() -> Result<()> {
	if INTERRUPTED.load(Ordering::SeqCst) {
		bail!("{STOPPED}");
	}
	Ok(())
}

/// A file's content as it was read, written back by [`KeptFile::restore`] or, on any other way
/// out, when dropped.
pub struct KeptFile {
	path: PathBuf,
	contents: Vec<u8>,
	restored: bool,
}

impl KeptFile {
	pub fn read(path: &Path) -> Result<Self> {
		let contents = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
		Ok(Self {
			path: path.to_owned(),
			contents,
			restored: false,
		})
	}

	/// Writes the content back now.
	pub fn restore(mut self) -> Result<()> {
		self.restored = true;
		std::fs::write(&self.path, &self.contents)
			.with_context(|| format!("write {}", self.path.display()))
	}
}

impl Drop for KeptFile {
	fn drop(&mut self) {
		if !self.restored && std::fs::write(&self.path, &self.contents).is_err() {
			eprintln!("Could not put {} back as it was.", self.path.display());
		}
	}
}

/// From now on, Ctrl+C no longer ends this process. Terraform, which gets the Ctrl+C from the
/// terminal too, stops by itself after saving what it made; quitting first would leave it running
/// unseen, or kill it before it saves. Its output keeps showing until it exits.
fn outlast_interrupts() {
	static ONCE: std::sync::Once = std::sync::Once::new();
	ONCE.call_once(|| {
		tokio::spawn(async {
			while tokio::signal::ctrl_c().await.is_ok() {
				if !INTERRUPTED.swap(true, Ordering::SeqCst) {
					eprintln!(
						"\nStopping once the current step has finished and saved what it made: wait for it. Pressing Ctrl+C again can lose track of what was created."
					);
				}
			}
		});
	});
}

/// Whether a deploy is in the steps that change the cluster: creating the node pool and
/// installing the actor nodes. Stopping part way through them can leave the pool stuck.
static DEPLOY_CHANGING: AtomicBool = AtomicBool::new(false);

/// Whether the deploy has installed the actor nodes, so only the read-only wait for them is left.
static DEPLOY_INSTALLED: AtomicBool = AtomicBool::new(false);

/// Whether Ctrl+C was pressed while the deploy changed the cluster, so it stops once that is done.
static DEPLOY_STOPPING: AtomicBool = AtomicBool::new(false);

/// The process group of the tool the deploy runs while it changes the cluster, or 0 for none.
/// Those steps run one tool at a time.
static SHIELDED_CHILD: AtomicU32 = AtomicU32::new(0);

/// The flag that names the deploy's cluster in the commands Ctrl+C prints, set once per deploy.
static DEPLOY_FLAG: OnceLock<String> = OnceLock::new();

/// What deploy says when Ctrl+C stops it before it changed the cluster.
pub const DEPLOY_STOPPED_BEFORE: &str = "Stopped. Nothing in the cluster was changed.";

/// What deploy says when it stops after installing the actor nodes, before they are ready. `flag`
/// names the cluster as [`work::Target::flag`] does.
pub fn deploy_stopped_after_install(flag: &str) -> String {
	format!(
		"Stopped. The new deploy is installed and its Actor nodes keep starting; check them with: rivet byoc nodes list{flag}"
	)
}

/// What deploy says on the first Ctrl+C while it changes the cluster.
pub const DEPLOY_FINISHING_STEP: &str = "Finishing the current step so the pool is not left half deployed, then stopping. Press Ctrl+C again to stop now, which can leave the pool stuck until a later rivet byoc deploy repairs it.";

/// What deploy says on a second Ctrl+C, which stops it at once.
pub const DEPLOY_STOPPED_NOW: &str = "Stopped now. If the pool was left stuck, run rivet byoc deploy again in 5 minutes and it repairs the pool.";

/// Handles Ctrl+C during a deploy. Before the deploy changes the cluster, and while it only waits
/// for the actor nodes, stopping is safe: the deploy ends at once, and the tools it runs end with
/// it, as the terminal's Ctrl+C reaches them too. While it creates the pool or installs the actor
/// nodes, those tools run in their own process group (see [`shield_from_ctrl_c`]) so the first
/// Ctrl+C does not cut them off: the step finishes and the deploy stops after it. A second Ctrl+C
/// interrupts that tool and ends the deploy at once.
fn watch_deploy_interrupts(flag: &str) {
	static ONCE: std::sync::Once = std::sync::Once::new();
	let _ = DEPLOY_FLAG.set(flag.to_owned());
	ONCE.call_once(|| {
		tokio::spawn(async {
			while tokio::signal::ctrl_c().await.is_ok() {
				if !DEPLOY_CHANGING.load(Ordering::SeqCst) {
					let flag = DEPLOY_FLAG.get().map(String::as_str).unwrap_or_default();
					if DEPLOY_INSTALLED.load(Ordering::SeqCst) {
						eprintln!("\n{}", deploy_stopped_after_install(flag));
					} else {
						eprintln!("\n{DEPLOY_STOPPED_BEFORE}");
					}
					// Exiting skips destructors, so the registry login and the private checkout
					// go now.
					docker::remove_active();
					work::remove_active_read();
					std::process::exit(130);
				}
				if !DEPLOY_STOPPING.swap(true, Ordering::SeqCst) {
					eprintln!("\n{DEPLOY_FINISHING_STEP}");
					continue;
				}
				interrupt_shielded_child();
				eprintln!("\n{DEPLOY_STOPPED_NOW}");
				docker::remove_active();
				work::remove_active_read();
				std::process::exit(130);
			}
		});
	});
}

/// While a deploy changes the cluster, starts `command` in its own process group, so the
/// terminal's Ctrl+C does not reach it (see [`watch_deploy_interrupts`]). Elsewhere, and off Unix,
/// the tool gets Ctrl+C from the terminal as usual.
fn shield_from_ctrl_c(command: &mut tokio::process::Command) {
	#[cfg(unix)]
	if DEPLOY_CHANGING.load(Ordering::SeqCst) {
		command.process_group(0);
	}
	#[cfg(not(unix))]
	let _ = command;
}

/// Remembers a tool started by [`shield_from_ctrl_c`] while it runs, so a second Ctrl+C can
/// interrupt it.
struct Shielded(u32);

impl Shielded {
	fn register(child: &tokio::process::Child) -> Option<Self> {
		if !DEPLOY_CHANGING.load(Ordering::SeqCst) {
			return None;
		}
		let pid = child.id()?;
		SHIELDED_CHILD.store(pid, Ordering::SeqCst);
		Some(Self(pid))
	}
}

impl Drop for Shielded {
	fn drop(&mut self) {
		let _ = SHIELDED_CHILD.compare_exchange(self.0, 0, Ordering::SeqCst, Ordering::SeqCst);
	}
}

/// Sends Ctrl+C's signal to the process group of the shielded tool that is running, if any.
fn interrupt_shielded_child() {
	let pid = SHIELDED_CHILD.load(Ordering::SeqCst);
	#[cfg(unix)]
	if let Ok(group) = libc::pid_t::try_from(pid)
		&& group > 0
	{
		// SAFETY: killpg only sends a signal; the group is the one the running tool leads.
		unsafe {
			libc::killpg(group, libc::SIGINT);
		}
	}
	#[cfg(not(unix))]
	let _ = pid;
}

/// How Terraform starts its report of a plan that failed with no other changes to make.
const PLANNING_FAILED: &str = "Planning failed.";

/// How Terraform starts its report of a plan that failed after finding other changes to make.
const PLANNED_BUT_FAILED: &str =
	"Terraform planned the following actions, but then encountered a problem:";

/// What apply says before the questions of a first setup.
pub const NEW_CLUSTER: &str = "New cluster detected!";

/// The docs line printed under [`NEW_CLUSTER`].
pub const NEW_CLUSTER_DOCS: &str = "Cluster setup docs: https://rivet.dev/docs/deploy/byoc/guide";

/// `text` dimmed on a terminal that takes colors, else as is.
pub(crate) fn dim(text: &str) -> String {
	if crate::util::stderr_color_enabled() {
		format!("\x1b[2m{text}\x1b[0m")
	} else {
		text.to_owned()
	}
}

/// What a tool such as gcloud or kubectl printed, for the end of an error of ours: on its own new
/// line, prefixed with the tool's name and dimmed on a terminal that takes colors, so it reads as
/// the tool's and not ours. Empty when the tool printed nothing.
pub fn tool_said(program: &str, text: &str) -> String {
	let text = text.trim();
	if text.is_empty() {
		return String::new();
	}
	let name = Path::new(program)
		.file_name()
		.map(|name| name.to_string_lossy().into_owned())
		.unwrap_or_else(|| program.to_owned());
	format!("\n{}", dim(&format!("{name}: {text}")))
}

/// `text` in green on a terminal that takes colors, else as is.
fn green(text: &str) -> String {
	if crate::util::stderr_color_enabled() {
		format!("\x1b[32m{text}\x1b[0m")
	} else {
		text.to_owned()
	}
}

/// `text` in yellow on a terminal that takes colors, else as is.
fn yellow(text: &str) -> String {
	doctor::paint(text, "33", crate::util::stderr_color_enabled())
}

/// `text` in bold on a terminal that takes colors, else as is.
fn bold(text: &str) -> String {
	if crate::util::stderr_color_enabled() {
		format!("\x1b[1m{text}\x1b[0m")
	} else {
		text.to_owned()
	}
}

/// Whether tool output, all of it on stderr, is shown dimmed: only on a terminal, and not with
/// `NO_COLOR` set.
fn dim_tool_output() -> bool {
	crate::util::stderr_color_enabled()
}

/// What a tool run by [`stream_tool`] wrote, kept to explain a failure.
pub struct Streamed {
	status: std::process::ExitStatus,
	stdout: Vec<u8>,
	stderr: Vec<u8>,
}

/// Runs `command`, the tool `program`, passing its output and error output on to stderr as they
/// arrive, dimmed when `dim` is set, so a prompt shows before its line ends. Stdout is kept for
/// results. Stdin stays the user's, for that prompt.
async fn stream_tool(
	program: &str,
	command: &mut tokio::process::Command,
	dim: bool,
) -> Result<Streamed> {
	stream(
		program,
		command,
		Shown {
			dim,
			..Shown::default()
		},
		None,
	)
	.await
}

/// How [`stream`] shows a tool's output.
#[derive(Clone, Copy, Debug, Default)]
struct Shown {
	/// Dimmed, on a terminal.
	dim: bool,
	/// Also show, undimmed, the DNS records for the AWS certificate as soon as Terraform prints
	/// them.
	certificates: bool,
	/// Terraform's output, left out as [`TerraformFilter`] says.
	terraform: bool,
	/// Show nothing; the caller shows what it kept if the tool fails.
	quiet: bool,
	/// The step the tool runs for, such as `Applying the changes`. When set, a terminal shows it
	/// with a spinner and the tool's last lines in a rolling window under it.
	label: &'static str,
}

/// [`stream_tool`] as `shown` says, also writing everything the tool printed to `log`.
async fn stream(
	program: &str,
	command: &mut tokio::process::Command,
	shown: Shown,
	log: Option<std::fs::File>,
) -> Result<Streamed> {
	let error_log = log.as_ref().and_then(|file| file.try_clone().ok());
	let labelled = !shown.quiet && !shown.label.is_empty();
	let live = (labelled && shown.dim).then(|| Arc::new(crate::progress::Live::new(shown.label)));
	let started = std::time::Instant::now();
	if labelled && live.is_none() {
		eprintln!("{}.", shown.label);
	}
	let mut child = command
		.stdout(Stdio::piped())
		.stderr(Stdio::piped())
		.spawn()
		.map_err(|error| match error.kind() {
			std::io::ErrorKind::NotFound => {
				anyhow::anyhow!("{program} is not installed or not on PATH")
			}
			_ => anyhow::Error::new(error).context(format!("run {program}")),
		})?;

	let stdout = child.stdout.take().context("tool stdout unavailable")?;
	let stderr = child.stderr.take().context("tool stderr unavailable")?;
	// Terraform's errors are shown as they are.
	let errors = Shown {
		certificates: false,
		terraform: false,
		..shown
	};
	let ticker = live.clone().map(|live| {
		tokio::spawn(async move {
			let mut ticks = tokio::time::interval(std::time::Duration::from_millis(80));
			loop {
				ticks.tick().await;
				live.tick().await;
			}
		})
	});
	let passed = tokio::try_join!(
		pass_on(stdout, shown, log, live.clone()),
		pass_on(stderr, errors, error_log, live.clone()),
	);
	let status = child.wait().await;
	if let Some(ticker) = ticker {
		ticker.abort();
	}
	let success = matches!(&status, Ok(status) if status.success()) && passed.is_ok();
	if let Some(live) = &live {
		live.finish(success).await;
	} else if labelled {
		let elapsed = crate::progress::elapsed_text(started.elapsed());
		if success {
			eprintln!("{} finished ({elapsed}).", shown.label);
		} else {
			eprintln!("{} failed ({elapsed}).", shown.label);
		}
	}
	let (stdout, stderr) = passed?;
	let status = status?;
	Ok(Streamed {
		status,
		stdout,
		stderr,
	})
}

/// Copies `from` to stderr as it arrives, as `shown` says, and to `log` as it is, and returns all
/// of it. With `shown.certificates`, the AWS certificate's DNS records follow undimmed once a line
/// holds them.
async fn pass_on(
	mut from: impl tokio::io::AsyncRead + Unpin,
	shown: Shown,
	mut log: Option<std::fs::File>,
	live: Option<Arc<crate::progress::Live>>,
) -> Result<Vec<u8>> {
	let mut to = std::io::stderr();
	let mut all = Vec::new();
	let mut line_start = 0;
	let mut dimmer = Dimmer::default();
	let mut filter = shown.terraform.then(TerraformFilter::default);
	let mut chunk = [0u8; 8192];
	// The start of a UTF-8 character whose last bytes are still to come, for the window.
	let mut pending = Vec::new();
	loop {
		let read = from.read(&mut chunk).await?;
		if read == 0 {
			break;
		}
		let bytes = &chunk[..read];
		all.extend_from_slice(bytes);
		if let Some(file) = &mut log
			&& file.write_all(bytes).is_err()
		{
			log = None;
		}
		if shown.quiet {
			continue;
		}
		let kept;
		let bytes = match &mut filter {
			Some(filter) => {
				kept = filter.feed(bytes);
				kept.as_slice()
			}
			None => bytes,
		};
		if let Some(live) = &live {
			pending.extend_from_slice(bytes);
			let rest = pending.split_off(complete_utf8_len(&pending));
			let ready = std::mem::replace(&mut pending, rest);
			live.feed(&String::from_utf8_lossy(&ready)).await;
		} else if shown.dim {
			to.write_all(&dimmer.feed(bytes))?;
		} else {
			to.write_all(bytes)?;
		}
		if shown.certificates {
			while let Some(end) = all[line_start..].iter().position(|byte| *byte == b'\n') {
				let line = String::from_utf8_lossy(&all[line_start..line_start + end]).into_owned();
				line_start += end + 1;
				if let Some(records) = certificate_records_text(&line) {
					match &live {
						Some(live) => live.print_above(&records).await,
						None => to.write_all(records.as_bytes())?,
					}
				}
			}
		}
		to.flush()?;
	}
	if shown.quiet {
		return Ok(all);
	}
	let rest = filter
		.as_mut()
		.map(TerraformFilter::finish)
		.unwrap_or_default();
	if let Some(live) = &live {
		pending.extend_from_slice(&rest);
		live.feed(&String::from_utf8_lossy(&pending)).await;
	} else if shown.dim {
		to.write_all(&dimmer.feed(&rest))?;
		to.write_all(&dimmer.finish())?;
	} else {
		to.write_all(&rest)?;
	}
	to.flush()?;
	Ok(all)
}

/// Turns on faint text (SGR 2).
const DIM: &[u8] = b"\x1b[2m";

/// Turns every text style off again.
const RESET: &[u8] = b"\x1b[0m";

/// Dims a tool's output piece by piece. Each piece is shown at once with its own reset, so the
/// CLI's lines in between stay plain; a character split between reads waits for its last byte.
#[derive(Default)]
pub struct Dimmer {
	/// The start of a UTF-8 character whose remaining bytes have not arrived yet.
	pending: Vec<u8>,
}

impl Dimmer {
	/// Takes the next bytes the tool wrote and returns them dimmed, ready to show.
	pub fn feed(&mut self, bytes: &[u8]) -> Vec<u8> {
		self.pending.extend_from_slice(bytes);
		let complete = complete_utf8_len(&self.pending);
		let rest = self.pending.split_off(complete);
		let ready = std::mem::replace(&mut self.pending, rest);
		dimmed(&ready)
	}

	/// The bytes still waiting once the tool is done, dimmed.
	pub fn finish(&mut self) -> Vec<u8> {
		let rest = std::mem::take(&mut self.pending);
		dimmed(&rest)
	}
}

/// `bytes` between [`DIM`] and [`RESET`], or nothing for no bytes.
fn dimmed(bytes: &[u8]) -> Vec<u8> {
	if bytes.is_empty() {
		return Vec::new();
	}
	let mut dimmed = Vec::with_capacity(DIM.len() + bytes.len() + RESET.len());
	dimmed.extend_from_slice(DIM);
	dimmed.extend_from_slice(bytes);
	dimmed.extend_from_slice(RESET);
	dimmed
}

/// How many bytes of `bytes` can be shown without cutting a UTF-8 character at the end.
fn complete_utf8_len(bytes: &[u8]) -> usize {
	// A character is at most 4 bytes, so only the last 3 can start an unfinished one.
	for back in 1..=bytes.len().min(3) {
		let start = bytes.len() - back;
		let byte = bytes[start];
		let length = match byte {
			// A byte inside a character; its start is further back.
			0x80..=0xbf => continue,
			0xc0..=0xdf => 2,
			0xe0..=0xef => 3,
			0xf0..=0xf7 => 4,
			_ => return bytes.len(),
		};
		if back < length {
			return start;
		}
		return bytes.len();
	}
	bytes.len()
}

/// `bytes` without terminal color and style codes. An unfinished code at the end is dropped.
pub fn without_colors(bytes: &[u8]) -> Vec<u8> {
	let mut plain = Vec::with_capacity(bytes.len());
	let mut rest = bytes.iter();
	while let Some(&byte) = rest.next() {
		if byte != 0x1b {
			plain.push(byte);
			continue;
		}
		// A control sequence is ESC, then [ and parameters, then a final byte from @ to ~.
		if rest.next() == Some(&b'[') {
			for &code in rest.by_ref() {
				if (0x40..=0x7e).contains(&code) {
					break;
				}
			}
		}
	}
	plain
}

/// What render.py prints before its reason when it refuses the chart values.
const CHART_VALUES_REFUSAL: &str = "invalid chart values inputs:";

/// The reason render.py gives when the standard edition narrows or turns off the metrics export.
const METRICS_EXPORT_NEEDS_ENTERPRISE: &str =
	"metrics_export can narrow or turn off the export only with operator_edition enterprise";

/// The message apply fails with when Terraform's error output `errors` holds render.py's refusal
/// of the chart values, or None for any other failure. `planning_failed` says whether Terraform
/// stopped while planning, before changing anything.
pub fn chart_values_refusal(errors: &str, planning_failed: bool) -> Option<String> {
	let plain = String::from_utf8_lossy(&without_colors(errors.as_bytes())).into_owned();
	// Terraform draws a bar before each line of an error and wraps long lines, so the reason
	// runs on until the error's next blank line.
	let lines: Vec<&str> = plain
		.lines()
		.map(|line| {
			let line = line.trim_start();
			line.strip_prefix('│').unwrap_or(line).trim()
		})
		.collect();
	let start = lines
		.iter()
		.position(|line| line.contains(CHART_VALUES_REFUSAL))?;
	let (_, first) = lines[start].split_once(CHART_VALUES_REFUSAL)?;
	let mut reason = first.trim().to_owned();
	for line in lines[start + 1..]
		.iter()
		.take_while(|line| !line.is_empty())
	{
		reason.push(' ');
		reason.push_str(line);
	}

	let reason = if reason.starts_with(METRICS_EXPORT_NEEDS_ENTERPRISE) {
		"Narrowing or turning off the metrics export needs the enterprise edition".to_owned()
	} else {
		reason.trim_end_matches(['.', ' ']).to_owned()
	};
	if planning_failed {
		Some(format!("{reason}. Nothing was changed."))
	} else {
		Some(format!("{reason}."))
	}
}

/// The resources a state file's text holds that Terraform created, by type and name; without
/// `tainted`, leaving out ones a failed step left to be replaced.
fn created_resources(state: &str, tainted: bool) -> Vec<(String, String)> {
	let Ok(state) = serde_json::from_str::<serde_json::Value>(state) else {
		return Vec::new();
	};
	let resources = state
		.get("resources")
		.and_then(serde_json::Value::as_array)
		.cloned()
		.unwrap_or_default();
	resources
		.iter()
		.filter(|resource| resource["mode"] == "managed")
		.filter(|resource| {
			resource["instances"].as_array().is_some_and(|instances| {
				instances
					.iter()
					.any(|instance| tainted || instance["status"] != "tainted")
			})
		})
		.map(|resource| {
			let text = |key: &str| resource[key].as_str().unwrap_or_default().to_owned();
			(text("type"), text("name"))
		})
		.collect()
}

/// Whether the state file's text shows the cluster created: its token from the install code is
/// in the cluster. Until then every apply is a first setup: it asks for the install code and
/// the settings again.
pub fn cluster_created(state: &str) -> bool {
	created_resources(state, false)
		.iter()
		.any(|(kind, name)| kind == "terraform_data" && name == "byoc_token_secrets")
}

/// The `rivet_cluster_id` output in the state file's text: the cluster id the first setup set, or
/// `None` while the state has none.
pub fn state_cluster_id(state: &str) -> Option<String> {
	serde_json::from_str::<serde_json::Value>(state)
		.ok()?
		.pointer("/outputs/rivet_cluster_id/value")?
		.as_str()
		.filter(|id| !id.is_empty())
		.map(str::to_owned)
}

/// Fails when the state file's text is another cluster's: its `rivet_cluster_id` output is set and
/// is not `record`'s cluster id. Nothing is ever run against another cluster's state.
pub fn check_state_cluster(state: &str, record: &cluster::Record) -> Result<()> {
	match state_cluster_id(state) {
		Some(id) if !id.eq_ignore_ascii_case(&record.identity.cluster_id) => bail!(
			"this Terraform state is cluster {id}'s, not cluster {} ({}); nothing was changed",
			record.identity.cluster,
			record.identity.cluster_id
		),
		_ => Ok(()),
	}
}

/// The addresses of the token helper's instances in the state file's text, such as
/// `module.byoc.terraform_data.byoc_token_secrets["us-east-1"]`, which `setup --rotate-token`
/// replaces to replace the cluster token.
pub fn token_secrets_addresses(state: &str) -> Vec<String> {
	let Ok(state) = serde_json::from_str::<serde_json::Value>(state) else {
		return Vec::new();
	};
	let mut addresses = Vec::new();
	for resource in state["resources"].as_array().into_iter().flatten() {
		if resource["mode"] != "managed"
			|| resource["type"] != "terraform_data"
			|| resource["name"] != "byoc_token_secrets"
		{
			continue;
		}
		let prefix = resource_address(resource);
		for instance in resource["instances"].as_array().into_iter().flatten() {
			addresses.push(instance_address(&prefix, instance));
		}
	}
	addresses
}

/// The address of a managed resource in the state, such as
/// `module.byoc.google_container_cluster.region`.
fn resource_address(resource: &serde_json::Value) -> String {
	let kind = resource["type"].as_str().unwrap_or_default();
	let name = resource["name"].as_str().unwrap_or_default();
	match resource["module"].as_str() {
		Some(module) => format!("{module}.{kind}.{name}"),
		None => format!("{kind}.{name}"),
	}
}

/// The address of one instance of the resource at `prefix`. String keys are quoted like JSON,
/// number keys bare.
fn instance_address(prefix: &str, instance: &serde_json::Value) -> String {
	match &instance["index_key"] {
		serde_json::Value::Null => prefix.to_owned(),
		key => format!("{prefix}[{key}]"),
	}
}

/// Whether a resource of type `kind` whose state attributes are `attributes` still has the kit's
/// deletion protection on, which makes `terraform destroy` fail part way or keep what it holds:
/// clusters with `deletion_protection`, storage buckets and image repositories that are not
/// emptied on delete, and AWS secrets kept for a recovery window (so their names stay taken).
/// `None` for the types deletion protection does not touch. An attribute the state lacks counts
/// as on.
fn deletion_protected(kind: &str, attributes: &serde_json::Value) -> Option<bool> {
	let is = |key: &str, off: serde_json::Value| attributes.get(key) != Some(&off);
	Some(match kind {
		"google_container_cluster" | "aws_eks_cluster" => {
			is("deletion_protection", serde_json::Value::Bool(false))
		}
		"google_storage_bucket" | "aws_s3_bucket" => is("force_destroy", true.into()),
		"aws_ecr_repository" => is("force_delete", true.into()),
		"aws_secretsmanager_secret" => is("recovery_window_in_days", 0.into()),
		_ => return None,
	})
}

/// What destroy runs before `terraform destroy` to turn the kit's deletion protection off, from
/// the state file's text. Only the resources that still have it on are applied, never the whole
/// root, which would finish a setup that stopped part way.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Unprotect {
	/// Tainted instances among them, untainted first: apply replaces a tainted instance rather
	/// than updating it, and cannot delete it while it is protected.
	pub untaint: Vec<String>,
	/// The resources to apply with `-target`, which have an instance with protection on.
	pub targets: Vec<String>,
}

pub fn unprotect_plan(state: &str) -> Unprotect {
	let mut plan = Unprotect::default();
	let Ok(state) = serde_json::from_str::<serde_json::Value>(state) else {
		return plan;
	};
	for resource in state["resources"].as_array().into_iter().flatten() {
		if resource["mode"] != "managed" {
			continue;
		}
		let kind = resource["type"].as_str().unwrap_or_default();
		let address = resource_address(resource);
		let mut protected = false;
		for instance in resource["instances"].as_array().into_iter().flatten() {
			if deletion_protected(kind, &instance["attributes"]) != Some(true) {
				continue;
			}
			protected = true;
			if instance["status"] == "tainted" {
				plan.untaint.push(instance_address(&address, instance));
			}
		}
		if protected {
			plan.targets.push(address);
		}
	}
	plan
}

/// The `terraform apply` arguments that apply only `targets` (and what they depend on).
pub fn unprotect_apply_args(targets: &[String]) -> Vec<String> {
	let mut args: Vec<String> = ["apply", "-input=false", "-auto-approve"]
		.map(str::to_owned)
		.to_vec();
	args.extend(targets.iter().map(|target| format!("-target={target}")));
	args
}

/// Whether the state file's text holds nothing Terraform created yet.
pub fn nothing_created(state: &str) -> bool {
	created_resources(state, true).is_empty()
}

/// What a saved plan changes, from `terraform show -json`.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct PlanSummary {
	pub add: usize,
	pub change: usize,
	pub destroy: usize,
	/// What the plan deletes, or deletes and creates again, that holds the cluster or its data,
	/// in plain words. Apply asks before deleting any of them.
	pub protected: Vec<String>,
	/// Whether only Terraform's saved outputs change, nothing in the cloud.
	pub outputs_only: bool,
	/// Whether apply asked to replace the token helper (`--rotate-token`), which replaces the
	/// cluster token with the install code's.
	pub replaces_token: bool,
}

impl PlanSummary {
	pub fn changes_resources(&self) -> bool {
		self.add + self.change + self.destroy > 0
	}

	/// What apply shows before asking, undimmed.
	pub fn lines(&self) -> Vec<String> {
		let mut lines = vec![format!(
			"Updating the cluster's cloud resources: {} to add, {} to change, {} to remove.",
			self.add, self.change, self.destroy
		)];
		if !self.protected.is_empty() {
			lines.push("WARNING: it deletes these, and what they hold is lost:".to_owned());
			for resource in &self.protected {
				lines.push(format!("  {resource}"));
			}
		}
		if self.replaces_token {
			lines.push(
				"It replaces the cluster token with the install code's. The operator and the metrics export restart."
					.to_owned(),
			);
		}
		lines
	}
}

/// The summary of the plan `terraform show -json` printed as `plan`.
pub fn plan_summary(plan: &serde_json::Value) -> PlanSummary {
	let mut summary = PlanSummary::default();
	for resource in plan["resource_changes"].as_array().into_iter().flatten() {
		let actions: Vec<&str> = resource["change"]["actions"]
			.as_array()
			.into_iter()
			.flatten()
			.filter_map(serde_json::Value::as_str)
			.collect();
		if resource["type"] == "terraform_data"
			&& resource["name"] == "byoc_token_secrets"
			&& resource["action_reason"] == "replace_by_request"
		{
			summary.replaces_token = true;
		}
		match actions.as_slice() {
			["create"] => summary.add += 1,
			["update"] => summary.change += 1,
			["delete"] => {
				summary.destroy += 1;
				if let Some(protected) = protected_resource(resource, false) {
					summary.protected.push(protected);
				}
			}
			["delete", "create"] | ["create", "delete"] => {
				summary.add += 1;
				summary.destroy += 1;
				if let Some(protected) = protected_resource(resource, true) {
					summary.protected.push(protected);
				}
			}
			_ => {}
		}
	}
	let outputs_change = plan["output_changes"]
		.as_object()
		.into_iter()
		.flat_map(|outputs| outputs.values())
		.any(|output| output["change"]["actions"] != serde_json::json!(["no-op"]));
	summary.outputs_only = !summary.changes_resources() && outputs_change;
	summary
}

/// A resource in a plan's `resource_changes` that holds the cluster or its data, in plain words:
/// the Kubernetes cluster, the storage bucket, the network, and the secrets holding tokens.
/// Deleting anything else loses nothing that apply cannot create again, so it is not asked about.
fn protected_resource(resource: &serde_json::Value, recreated: bool) -> Option<String> {
	let before = &resource["change"]["before"];
	let name = |field: &str| before[field].as_str().unwrap_or("unnamed").to_owned();
	let what = match resource["type"].as_str().unwrap_or_default() {
		"google_container_cluster" | "aws_eks_cluster" => {
			format!(
				"the Kubernetes cluster {}, with everything running on it",
				name("name")
			)
		}
		"google_storage_bucket" => {
			format!(
				"the storage bucket {}, which holds your Actors' data",
				name("name")
			)
		}
		"aws_s3_bucket" => {
			format!(
				"the storage bucket {}, which holds your Actors' data",
				name("bucket")
			)
		}
		"google_compute_network" => format!("the cluster's network {}", name("name")),
		"aws_vpc" => format!("the cluster's network {}", name("id")),
		"google_secret_manager_secret" => format!("the secret {}", name("secret_id")),
		"aws_secretsmanager_secret" => format!("the secret {}", name("name")),
		_ => return None,
	};
	Some(if recreated {
		format!("{what} (deleted, then created again empty)")
	} else {
		what
	})
}

/// What apply says before Terraform starts changing the cluster, as stopping part way is not safe.
pub fn leave_it_running(cloud: Cloud, creating: bool) -> &'static str {
	match (creating, cloud) {
		(true, Cloud::Aws) => {
			"Creating the cluster takes about 25 minutes. Leave it running: stopping it part way can leave the cluster half created."
		}
		(true, Cloud::Gcp) => {
			"Creating the cluster takes about 20 minutes. Leave it running: stopping it part way can leave the cluster half created."
		}
		(false, _) => {
			"Leave it running until it finishes: stopping it part way can leave the cluster half changed."
		}
	}
}

/// Whether apply asks before applying a plan summed up as `summary`: only when it deletes the
/// cluster or its data, and never with `--yes`.
pub fn asks_before_applying(auto_approve: bool, summary: &PlanSummary) -> bool {
	!auto_approve && !summary.protected.is_empty()
}

/// Whether `typed` confirms deleting cluster `cluster`'s data.
pub fn confirms_deletion(typed: &str, cluster: &str) -> bool {
	typed.trim() == cluster
}

/// What became of a planned apply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Planned {
	/// The user said no.
	Declined,
	/// Nothing in the cloud had to change.
	Unchanged,
	Applied,
}

/// Plans the cluster's changes into a private file and applies them. With `ask`, it shows what
/// they are first and asks when they delete the cluster or its data (see
/// `asks_before_applying`); the creation flow applies without either, its settings confirmed.
/// `replace_token` lists the token helper's addresses to replace, to replace the cluster token
/// with `code`'s. `cluster` is the Rivet cluster's name, which the user types to confirm. A
/// failure while planning is a [`BeforeChanges`].
async fn apply_planned(
	root: &Path,
	cloud: Cloud,
	code: Option<&str>,
	replace_token: &[String],
	ask: Option<bool>,
	cluster: &str,
) -> Result<Planned> {
	// The plan holds the settings in full, secrets too, so it stays in a private directory that
	// is deleted afterwards.
	let directory = work::private_dir("rivet-byoc-plan-")?;
	let plan_file = directory
		.path()
		.join("cluster.tfplan")
		.display()
		.to_string();
	let out = format!("-out={plan_file}");
	let replace: Vec<String> = replace_token
		.iter()
		.map(|address| format!("-replace={address}"))
		.collect();
	let mut plan = vec!["plan", "-input=false", out.as_str()];
	plan.extend(replace.iter().map(String::as_str));
	let replacing = !replace_token.is_empty();
	terraform_changes(root, &plan, code, replacing)
		.await
		.map_err(|error| match error.downcast::<BeforeChanges>() {
			Ok(before) => anyhow::Error::new(before),
			Err(error) => anyhow::Error::new(BeforeChanges(format!("{error:#}"))),
		})?;
	#[cfg(unix)]
	{
		use std::os::unix::fs::PermissionsExt;
		std::fs::set_permissions(&plan_file, std::fs::Permissions::from_mode(0o600))?;
	}
	let shown = tool_output(
		"terraform",
		&[
			&format!("-chdir={}", root.display()),
			"show",
			"-json",
			&plan_file,
		],
		None,
	)
	.await
	.context("read Terraform's plan")?;
	let summary =
		plan_summary(&serde_json::from_str(&shown).context("Terraform's plan is not JSON")?);
	if !summary.changes_resources() {
		// Only Terraform's saved outputs change, which deploy reads: save them without showing
		// Terraform's output, as nothing in the cloud changes.
		if summary.outputs_only {
			APPLY_COMMITTED.store(true, Ordering::SeqCst);
			tool_output(
				"terraform",
				&[
					&format!("-chdir={}", root.display()),
					"apply",
					"-input=false",
					"-no-color",
					&plan_file,
				],
				None,
			)
			.await
			.context("save Terraform's outputs")?;
		}
		return Ok(Planned::Unchanged);
	}

	// `ask` is `Some(auto_approve)` for every apply but the creation flow's.
	let creating = ask.is_none();
	if let Some(auto_approve) = ask {
		for line in summary.lines() {
			eprintln!("{line}");
		}
		if asks_before_applying(auto_approve, &summary) {
			if !is_interactive() {
				return Err(BeforeChanges(
					"this setup deletes the cluster's data; run it in a terminal to confirm, or pass --yes"
						.to_owned(),
				)
				.into());
			}
			let typed =
				inquire::Text::new(&format!("Type the cluster name ({cluster}) to continue:"))
					.prompt();
			let typed = match typed {
				Err(error) if prompt_cancelled(&error) => return Ok(Planned::Declined),
				typed => typed.context("confirm the deletion")?,
			};
			if !confirms_deletion(&typed, cluster) {
				eprintln!("The name did not match.");
				return Ok(Planned::Declined);
			}
		}
	}
	eprintln!("{}", leave_it_running(cloud, creating));
	APPLY_COMMITTED.store(true, Ordering::SeqCst);
	terraform_changes(
		root,
		&["apply", "-input=false", &plan_file],
		code,
		replacing,
	)
	.await?;
	Ok(Planned::Applied)
}

/// Whether a prompt ended because the user pressed Esc or Ctrl+C, which answers no.
pub fn prompt_cancelled(error: &inquire::InquireError) -> bool {
	matches!(
		error,
		inquire::InquireError::OperationCanceled | inquire::InquireError::OperationInterrupted
	)
}

/// What setup fails with when a later setup is given first-setup settings.
const FIRST_APPLY_ONLY: &str = "--account, --region, --public, --private, --cloud and --kit are for a cluster's first setup, which saved them, and setup never changes them: run rivet byoc setup again without them. To take a newer kit, run rivet byoc upgrade --kit <kit link>. To change the project or account, region or access (--public or --private), run rivet byoc destroy first, then delete the cluster in the Rivet dashboard and create it again";

/// Whether this run's apply got to the point where the cluster or its bucket may have changed:
/// Terraform started applying, or the folder is being saved. Before it, an upgrade can put the
/// folder back as it was.
pub static APPLY_COMMITTED: AtomicBool = AtomicBool::new(false);

/// The checks before an apply in `cloud` with `account`: the tools, Google's application default
/// credentials, and the cloud login, whose errors from Terraform itself are hard to read.
pub async fn apply_checks(cloud: Cloud, account: &str) -> Result<()> {
	cluster::check_apply_tools(Some(cloud)).await?;
	if cloud == Cloud::Gcp {
		cluster::check_gcp_application_default().await?;
	}
	cluster::check_login(cloud, account).await
}

/// The kit release the cluster runs, from the `kit_version` its operator chart writes into the
/// rivet-byoc ConfigMap, or `None` when the cluster or the ConfigMap cannot be read. Fails only
/// when the cluster refuses the user's cloud login, which the apply's own kubectl calls would hit
/// too with a far less clear error.
async fn cluster_kit_version(record: &cluster::Record, state: &str) -> Result<Option<String>> {
	let Ok(found) = cluster::load(record, state) else {
		return Ok(None);
	};
	let Ok(kube) = Kube::open(&found).await else {
		return Ok(None);
	};
	check_cluster_access(&kube, &found).await?;
	Ok(cluster_kit_version_with(&kube, &found).await)
}

/// [`cluster_kit_version`] once the cluster is reached.
async fn cluster_kit_version_with(kube: &Kube, found: &cluster::Cluster) -> Option<String> {
	let config_map = tool_output(
		"kubectl",
		&kube.kubectl(&[
			"get",
			"configmap",
			DEPLOY_INFO,
			"--namespace",
			&found.actor_node_namespace,
			"--ignore-not-found",
			"--request-timeout=20s",
			"-o",
			"json",
		]),
		None,
	)
	.await
	.ok()?;
	deploy_info_kit_version(&config_map)
}

/// The `kit_version` in the cluster.json of a rivet-byoc ConfigMap (`kubectl get -o json`).
pub fn deploy_info_kit_version(config_map: &str) -> Option<String> {
	let config_map: serde_json::Value = serde_json::from_str(config_map).ok()?;
	let cluster: serde_json::Value =
		serde_json::from_str(config_map.pointer("/data/cluster.json")?.as_str()?).ok()?;
	cluster
		.get("kit_version")?
		.as_str()
		.map(str::to_owned)
		.filter(|version| !version.is_empty())
}

/// Whether `version` is a kit release version, a timestamp such as `2026-11-30-125352`, which
/// orders as text. The chart's own version stands in when no kit set one, and is not compared.
fn is_release_version(version: &str) -> bool {
	version.len() == 17
		&& version
			.bytes()
			.enumerate()
			.all(|(index, byte)| match index {
				4 | 7 | 10 => byte == b'-',
				_ => byte.is_ascii_digit(),
			})
}

/// Fails when the folder's kit release `folder` is older than the one the cluster runs,
/// `running`. `flag` names the cluster for the commands shown.
pub fn check_kit_not_older(running: &str, folder: &str, flag: &str) -> Result<()> {
	if is_release_version(running) && is_release_version(folder) && folder < running {
		bail!(
			"this cluster's folder is kit {folder}, but the cluster runs kit {running}, set up from a newer folder that was not saved; applying this one would move the cluster back, so nothing was changed. Take kit {running} or newer with rivet byoc upgrade{flag} --kit <kit link>"
		);
	}
	Ok(())
}

/// How an apply runs, whichever folder it runs in.
pub struct ApplyRun {
	pub auto_approve: bool,
	/// Apply a Terraform folder even when the bucket holds newer code.
	pub force: bool,
	/// Replace the cluster token with a new install code's (`--rotate-token`).
	pub rotate_token: bool,
	/// The Rivet organization, for the Rivet login. Defaults to the cluster record's.
	pub org: Option<String>,
	/// What hints add after `rivet byoc setup` to reach the same cluster.
	pub flag: String,
	/// The creation flow's first setup, which applies without showing the plan or asking.
	pub creating: bool,
	/// The tool, cloud login and Rivet Cloud checks already ran (see [`apply_checks`]), as
	/// upgrade runs them before it changes the folder.
	pub checked: bool,
}

impl SetupOpts {
	fn cluster_args(&self) -> ClusterArgs {
		ClusterArgs {
			cluster: self.cluster.clone(),
			state_bucket: self.state_bucket.clone(),
			org: self.org.clone(),
			cloud_api: self.cloud_api.clone(),
			kube_context: None,
		}
	}

	fn settings_given(&self) -> bool {
		self.account.is_some()
			|| self.region.is_some()
			|| self.public.is_some()
			|| self.private
			|| self.cloud.is_some()
			|| self.kit.is_some()
	}

	fn run(&self, flag: String, creating: bool) -> ApplyRun {
		ApplyRun {
			auto_approve: self.yes,
			force: self.force,
			rotate_token: self.rotate_token,
			org: self.org.clone(),
			flag,
			creating,
			checked: false,
		}
	}

	async fn execute(self) -> Result<()> {
		eprintln!("{}", bold("Rivet BYOC Setup"));
		let cwd = std::env::current_dir()?;
		let args = self.cluster_args();

		// Inside a Terraform folder: apply that folder as it is, with whatever backend it has.
		if let Some(root) = work::find_root(&cwd) {
			if self.state_bucket.is_some() {
				bail!("{}", work::IN_FOLDER);
			}
			if self.settings_given() {
				bail!("{FIRST_APPLY_ONLY}");
			}
			let record = cluster::read_record(&root)?.context("read the cluster record")?;
			work::check_named(&args, &record)?;
			return apply_in(work::local(root, record), &self.run(String::new(), false))
				.await
				.map(drop);
		}

		let who = args.who().await?;
		match args.outside(&who, None, true).await? {
			work::Outside::Snapshot(work) => {
				if self.settings_given() {
					bail!("{FIRST_APPLY_ONLY}");
				}
				apply_in(work, &self.run(args.flag(), false))
					.await
					.map(drop)
			}
			work::Outside::Empty(found) => self.create(&args, who, found).await,
		}
	}

	/// The cloud of the creation flow: the state bucket's, else --cloud, else the cloud --account
	/// names, else asked for.
	fn first_cloud(&self, found: Option<&Bucket>, interactive: bool) -> Result<Cloud> {
		let named = self
			.cloud
			.or(self.account.as_deref().and_then(Cloud::of_account));
		match (found, named) {
			(Some(found), Some(cloud)) if cloud != found.cloud => bail!(
				"the state bucket {} is in {}, not {}",
				found.url(),
				found.cloud.name(),
				cloud.name()
			),
			(Some(found), _) => Ok(found.cloud),
			(None, Some(cloud)) => Ok(cloud),
			(None, None) if interactive => wizard::ask_cloud(),
			(None, None) => bail!("pass --cloud aws or --cloud gcp"),
		}
	}

	/// The creation flow, for a cluster whose bucket holds no snapshot yet (`found`) or that has
	/// no bucket at all: the settings, the state bucket (`found`, else
	/// `rivet-byoc-<cluster>-<id>` created now) saved to Rivet Cloud before Terraform runs, the
	/// root rendered from the kit, then the first setup.
	async fn create(
		&self,
		args: &ClusterArgs,
		who: work::Who,
		found: Option<Bucket>,
	) -> Result<()> {
		let identity = who.identity.clone().context(work::NO_WHO)?;
		let interactive = is_interactive();
		eprintln!("\n{}\n{NEW_CLUSTER_DOCS}", green(NEW_CLUSTER));

		let cloud = self.first_cloud(found.as_ref(), interactive)?;
		let kit = match &self.kit {
			Some(kit) => kit.clone(),
			None if who.tier.as_deref() == Some("enterprise") => bail!(
				"cluster {} runs the enterprise edition; pass --kit with the enterprise kit link Rivet sent you",
				identity.cluster
			),
			None => upgrade::STANDARD_KIT_URL.to_owned(),
		};
		cluster::check_apply_tools(Some(cloud)).await?;
		if cloud == Cloud::Gcp {
			cluster::check_gcp_application_default().await?;
		}
		// Download Terraform, Helm and kubectl now, on first use, rather than between questions.
		tools::install_all().await?;
		let (root, lock) = work::fresh_checkout(&identity, cloud)?;
		upgrade::fetch_root(&kit, cloud, &root).await?;
		if self.cloud_api.is_some() {
			write_cloud_api(&root, &who.cloud_api)?;
		}

		// The settings.
		let tfvars = read_tfvars(&root)?;
		let given = wizard::Given {
			account: self.account.clone(),
			region: self.region.clone(),
			public_hostname: self.public.clone(),
			private: self.private,
		};
		let saved = wizard::saved(cloud, &tfvars);
		let settings =
			wizard::settings(cloud, &identity.cluster, given, saved, interactive).await?;
		if interactive && !wizard::confirm(cloud, &settings, &tfvars)? {
			eprintln!("Nothing was changed.");
			return Ok(());
		}
		let mut filled = wizard::fill_tfvars(&tfvars, cloud, &settings);
		filled["rivet_cluster_id"] = identity.cluster_id.clone().into();
		let path = root.join("terraform.tfvars.json");
		std::fs::write(&path, serde_json::to_string_pretty(&filled)? + "\n")
			.with_context(|| format!("write {}", path.display()))?;
		progress::step(
			"Checking your cloud login",
			"Checked your cloud login",
			cluster::check_login(cloud, &settings.account),
		)
		.await?;

		// The state bucket: a named one must exist; only the cluster's own is created.
		let named = found.is_some();
		let mut found = found.unwrap_or_else(|| {
			Bucket::new(
				cloud,
				&bucket::auto_name(&identity.cluster, &identity.cluster_id),
			)
		});
		let lookup = progress::step(
			"Looking for the state bucket",
			"Looked for the state bucket",
			found.lookup(),
		)
		.await?;
		match lookup {
			// The cluster's own bucket from an earlier run: filled only while it holds nothing of
			// a cluster yet, as a named one is.
			Lookup::Found if !named => {
				if found.version(bucket::FOLDER_KEY).await?.is_some() {
					bail!(
						"{} already holds a cluster's Terraform folder, but Rivet Cloud has no state bucket for cluster {}; nothing was changed. Run rivet byoc setup --state-bucket {} to continue from it",
						found.url(),
						identity.cluster,
						found.url()
					);
				}
				if found.holds_state().await? {
					bail!("{}", bucket::state_without_snapshot_message(&found));
				}
			}
			Lookup::Found => {}
			Lookup::Missing if named => bail!("{}", bucket::missing_message(&found)),
			Lookup::Missing => {
				let url = found.url();
				progress::step(
					&format!("Creating state bucket {url}"),
					&format!("Created state bucket {url}"),
					found.create(&settings.account, &settings.region),
				)
				.await?;
			}
			Lookup::NoAccess => bail!(
				"the state bucket {} exists, but your login cannot read it; bucket names are global, so it may belong to someone else. Nothing was changed",
				found.url()
			),
		}
		progress::step(
			"Securing the state bucket",
			"Secured the state bucket",
			async {
				found
					.check_owned(&settings.account, Some(&identity.cluster_id))
					.await?;
				found.secure(&settings.account).await
			},
		)
		.await?;
		if who.recorded.is_none() {
			progress::step(
				"Saving the state bucket in Rivet Cloud",
				"Saved the state bucket in Rivet Cloud",
				save_state_bucket(&who, &identity, &found),
			)
			.await?;
		}

		let backend = root.join(work::BACKEND_FILE);
		std::fs::write(&backend, work::backend_tf(&found, &settings.region))
			.with_context(|| format!("write {}", backend.display()))?;
		let record = cluster::Record {
			identity,
			cloud,
			region: settings.region.clone(),
			release_version: upgrade::kit_version(&root)?,
			applied_revision: 0,
			applied_at: None,
		};
		cluster::write_record(&root, &record)?;
		let mut work = work::created(root, record, found, lock);
		// Saved before Terraform runs, so any later run, from any machine, continues from it with
		// the plan shown first. On S3 it is also the first conditional write, so an AWS CLI too
		// old for them stops the run here, before anything is created.
		progress::step(
			"Uploading the cluster's folder and operator image",
			"Uploaded the cluster's folder and operator image",
			work.upload_first(),
		)
		.await?;
		apply_in(work, &self.run(args.flag(), true)).await.map(drop)
	}
}

/// Saves the creation flow's state bucket in Rivet Cloud, before Terraform runs: with the Rivet
/// login, once the cluster's id is checked, else with the install code alone.
async fn save_state_bucket(
	who: &work::Who,
	identity: &cluster::Identity,
	found: &Bucket,
) -> Result<()> {
	match (&who.rivet, &who.code) {
		(Some(rivet), _) => {
			rivet.verify(identity).await?;
			rivet
				.set_state_bucket(&identity.cluster, &found.url())
				.await
		}
		(None, Some(code)) => {
			api::set_state_bucket_with_code(&who.cloud_api, code, &identity.cluster, &found.url())
				.await
		}
		(None, None) => bail!("{}", work::NO_WHO),
	}
}

/// The `terraform init` of an apply or destroy, shown only if it fails, which also names the run's
/// Terraform log file, then the bucket the run uploads to: a checkout's
/// (reconfigured, as its `.terraform` may be from another bucket), or a Terraform folder's
/// backend bucket when it holds this cluster. `upgrade` takes newer providers a new kit may need.
async fn init_work(work: &mut work::Work, upgrade: bool) -> Result<()> {
	let mut init = vec!["init", "-input=false"];
	if upgrade {
		init.push("-upgrade");
	}
	if !work.local {
		init.push("-reconfigure");
	}
	start_terraform_log(&work.record.identity.cluster);
	progress::step(
		"Preparing Terraform",
		"Prepared Terraform",
		terraform_quiet(&work.root, &init),
	)
	.await
	.context("prepare the cluster's Terraform")?;
	// A record an earlier run could not save goes to the backend before anything else reads it.
	let root = work.root.clone();
	work::push_errored_state(&root, || async {
		let streamed = run_terraform(
			&root,
			&["state", "push", work::ERRORED_STATE],
			None,
			false,
			true,
		)
		.await?;
		let output = format!(
			"{}{}",
			String::from_utf8_lossy(&streamed.stdout),
			String::from_utf8_lossy(&streamed.stderr)
		);
		Ok((streamed.status.success(), output))
	})
	.await?;
	work.attach_backend().await?;
	work.read_seen().await
}

/// Applies the cluster's root in `work`: `terraform init`, the stale check, Terraform, then the
/// upload of the root and its record to the bucket and the chart upgrades.
async fn apply_in(mut work: work::Work, run: &ApplyRun) -> Result<bool> {
	let interactive = is_interactive();
	let cloud = work.cloud();
	let root = work.root.clone();
	let cloud_api = cloud_api_url(&root)?;
	let account = work.account()?;
	if !run.checked {
		progress::step(
			"Checking your tools and cloud login",
			"Checked your tools and cloud login",
			apply_checks(cloud, &account),
		)
		.await?;
	}
	let rerun = format!("rivet byoc setup{}", run.flag);
	let stopped = |error: anyhow::Error| {
		if INTERRUPTED.load(Ordering::SeqCst) {
			anyhow::anyhow!("{}", stopped_message(&rerun))
		} else {
			anyhow::anyhow!("{}", failed_message(&format!("{error:#}"), &rerun))
		}
	};

	// A run that is sure to need the Rivet login signs in before Ctrl+C is held back for the steps
	// below, as signing in changes nothing: a new cluster or --rotate-token without a given code.
	let identity = work.record.identity.clone();
	let organization = run
		.org
		.clone()
		.unwrap_or_else(|| identity.organization.clone());
	let mut signed_in = match (run.creating || run.rotate_token) && install_code().is_none() {
		true => {
			Some(Rivet::require(&cloud_api, Some(&organization), Some(&identity.cluster)).await?)
		}
		false => None,
	};

	outlast_interrupts();
	init_work(&mut work, true).await.map_err(stopped)?;
	work.check_stale(run.force)?;

	// A code is redeemed only while the cluster has no token, or with --rotate-token in place of
	// its token: the given one, else one created with the Rivet login. A given code is described
	// every run and must be this cluster's.
	let state = work.state().await?;
	check_state_cluster(&state, &work.record)?;
	let first = !cluster_created(&state);
	RESUMING.store(first && !nothing_created(&state), Ordering::SeqCst);
	// A folder older than the kit the cluster runs would move it back, such as one whose newer
	// copy never reached the bucket.
	if !first && let Some(running) = cluster_kit_version(&work.record, &state).await? {
		check_kit_not_older(&running, &upgrade::kit_version(&root)?, &run.flag)?;
	}
	let mut given = install_code();
	if let Some(code) = given.clone() {
		match cluster::describe_install_code(&cloud_api, &code).await {
			Ok(described) if described.identity.cluster_id != identity.cluster_id => bail!(
				"RIVET_BYOC_INSTALL_CODE is for cluster {} ({}), but this is cluster {} ({})",
				described.identity.cluster,
				described.identity.cluster_id,
				identity.cluster,
				identity.cluster_id
			),
			Ok(_) => {}
			// Used up or expired: only a first setup and --rotate-token need one.
			Err(error)
				if error.to_string() == cluster::INVALID_CODE && !first && !run.rotate_token =>
			{
				eprintln!("{}", work::IGNORED_CODE);
				given = None;
			}
			Err(error) => return Err(error),
		}
	}
	let code = match (first || run.rotate_token, given) {
		(false, _) => None,
		(true, Some(code)) => Some(code),
		(true, None) => {
			let rivet = match signed_in.take() {
				Some(rivet) => rivet,
				None => {
					Rivet::require(&cloud_api, Some(&organization), Some(&identity.cluster)).await?
				}
			};
			rivet.verify(&identity).await?;
			Some(rivet.create_install_code(&identity.cluster).await?)
		}
	};
	// --rotate-token on a cluster with a token replaces the token helper, which then replaces the
	// token with the code's; a cluster without one just gets the code's.
	let replace_token = if run.rotate_token && !first {
		token_secrets_addresses(&state)
	} else {
		Vec::new()
	};

	let ask = match run.creating {
		true => None,
		false => Some(run.auto_approve),
	};
	let outcome = loop {
		let attempt = apply_planned(
			&root,
			cloud,
			code.as_deref(),
			&replace_token,
			ask,
			&identity.cluster,
		)
		.await;

		// A chart's first install that never finished blocks every apply until it is removed.
		match attempt {
			Err(error)
				if error.to_string() == UNFINISHED_INSTALL
					&& !INTERRUPTED.load(Ordering::SeqCst)
					&& !REMOVE_UNFINISHED.load(Ordering::SeqCst) =>
			{
				if !interactive {
					bail!(
						"{UNFINISHED_INSTALL}. Run {rerun} in a terminal to remove it and install it again"
					);
				}
				let remove = inquire::Confirm::new(
					"The first install of Rivet in your cluster didn't finish last time. Remove it and install it again?",
				)
				.with_default(true)
				.with_help_message("Nothing is lost: the control plane's disks are kept.")
				.prompt();
				let remove = match remove {
					Err(error) if prompt_cancelled(&error) => break Ok(Planned::Declined),
					remove => remove.context("read the answer")?,
				};
				if !remove {
					bail!("{UNFINISHED_INSTALL}; nothing was changed");
				}
				REMOVE_UNFINISHED.store(true, Ordering::SeqCst);
			}
			attempt => break attempt,
		}
	};

	// The bucket gets the root even after a failed apply that changed something, so a retry from
	// any machine continues from it.
	let release_version = upgrade::kit_version(&root)?;
	let outcome = match outcome {
		Ok(Planned::Declined) => {
			eprintln!("Nothing was changed.");
			return Ok(false);
		}
		Ok(outcome) => {
			APPLY_COMMITTED.store(true, Ordering::SeqCst);
			work.upload(&release_version).await?;
			outcome
		}
		Err(error) => {
			if past_planning(&error)
				&& let Err(upload) = work.upload(&release_version).await
			{
				eprintln!("The cluster's folder was not saved to its bucket: {upload:#}");
			}
			if work.keep_errored_state().await {
				let error = stopped(error);
				return Err(anyhow::anyhow!(
					"{error:#}\n\n{}",
					work::errored_state_message(&root, &rerun)
				));
			}
			return Err(stopped(error));
		}
	};

	let name = format!("{}/{}", identity.organization, identity.cluster);
	let saved = match &work.bucket {
		Some(found) => format!(
			"Any machine can run rivet byoc commands on it: its Terraform folder and state are in {}",
			found.url()
		),
		None => format!(
			"Keep {}: it holds the cluster's Terraform folder, and rivet byoc commands run from it.",
			root.display()
		),
	};
	// Public access needs DNS records whose values exist only now.
	let state = work.state().await?;
	if let Ok(deployment) = cluster::deployment_from_state(&state)
		&& let Some(records) = dns_records_text(&deployment)
	{
		eprintln!("{records}");
	}
	let found = cluster::load(&work.record, &state)?;
	upgrade_charts(&root, &found, &rerun).await?;

	match outcome {
		Planned::Unchanged => eprintln!("Cluster {name} is already up to date."),
		Planned::Applied if first => eprintln!(
			"\n{}\n\n{}",
			green(&format!("Created cluster {name}.")),
			created_next_steps(
				upgrade::is_enterprise(&root),
				&run.flag,
				&cluster_dashboard_url(&cloud_api, &identity.organization, &identity.cluster),
			)
		),
		Planned::Applied => eprintln!("Updated cluster {name}. {saved}"),
		Planned::Declined => {}
	}
	Ok(true)
}

/// The deploy guide's section on deploying your app.
pub const DEPLOY_APP_GUIDE: &str = "https://rivet.dev/docs/deploy/byoc/guide/#deploy";

/// The cluster's page in the Rivet dashboard that belongs to `cloud_api`: `cloud-api.<domain>`
/// maps to `dashboard.<domain>`, and anything else to the production dashboard.
pub fn cluster_dashboard_url(cloud_api: &str, organization: &str, cluster: &str) -> String {
	let host = cloud_api
		.trim_end_matches('/')
		.strip_prefix("https://cloud-api.")
		.map(|domain| format!("https://dashboard.{domain}"))
		.unwrap_or_else(|| "https://dashboard.rivet.dev".to_owned());
	format!("{host}/orgs/{organization}/clusters/{cluster}")
}

/// What the first setup says once the cluster exists: Rivet installs the control plane on its own
/// (on the enterprise edition once approved), then where to manage the cluster and how to deploy.
/// `flag` names the cluster for the commands shown.
pub fn created_next_steps(enterprise: bool, flag: &str, dashboard: &str) -> String {
	let install = if enterprise {
		format!(
			"Rivet now sends the control plane install, which waits for your approval: list it with `rivet byoc ee commands{flag}` and approve it with `rivet byoc ee approve <number>{flag}`. Rivet then installs it within a few minutes."
		)
	} else {
		"Rivet installs the control plane within a few minutes.".to_owned()
	};
	format!(
		"You may now manage it with `rivet byoc` commands. {install}\n\nNext:\n- Manage your cluster on its dashboard page\n  {dashboard}\n- Begin deploying Actor nodes\n  {DEPLOY_APP_GUIDE}\n"
	)
}

impl ExportOpts {
	async fn execute(self) -> Result<()> {
		if self.folder.exists() {
			let empty = std::fs::read_dir(&self.folder)
				.with_context(|| format!("read {}", self.folder.display()))?
				.next()
				.is_none();
			if !empty {
				bail!(
					"{} is not empty; export into a new or empty folder",
					self.folder.display()
				);
			}
		}
		let args = ClusterArgs {
			cluster: self.cluster.clone(),
			state_bucket: self.state_bucket.clone(),
			org: self.org.clone(),
			cloud_api: self.cloud_api.clone(),
			kube_context: None,
		};
		let who = args.who().await?;
		std::fs::create_dir_all(&self.folder)
			.with_context(|| format!("create {}", self.folder.display()))?;
		let work = match args.outside(&who, Some(&self.folder), true).await? {
			work::Outside::Snapshot(work) => work,
			work::Outside::Empty(_) => bail!("{}", work::NOT_APPLIED),
		};
		let bucket = work.bucket.as_ref().map(Bucket::url).unwrap_or_default();
		eprintln!(
			"Exported cluster {} (revision {}) to {}. Its backend.tf points at the state in {bucket}; run rivet byoc commands from that folder.",
			work.record.identity.cluster,
			work.record.applied_revision,
			self.folder.display()
		);
		Ok(())
	}
}

impl DestroyOpts {
	async fn execute(self) -> Result<()> {
		eprintln!("{}", bold("Rivet BYOC"));
		let args = ClusterArgs {
			cluster: self.cluster.clone(),
			state_bucket: self.state_bucket.clone(),
			org: self.org.clone(),
			cloud_api: self.cloud_api.clone(),
			kube_context: None,
		};
		let cwd = std::env::current_dir()?;
		let (mut work, flag) = match work::find_root(&cwd) {
			Some(root) => {
				if self.state_bucket.is_some() {
					bail!("{}", work::IN_FOLDER);
				}
				let record = cluster::read_record(&root)?.context("read the cluster record")?;
				work::check_named(&args, &record)?;
				(work::local(root, record), String::new())
			}
			None => {
				let who = args.who().await?;
				// Without the operator image archive: destroy never runs a full apply, so never
				// imports it.
				match args.outside(&who, None, false).await? {
					work::Outside::Snapshot(work) => (work, args.flag()),
					work::Outside::Empty(Some(found)) => {
						eprintln!(
							"Nothing to destroy: {} holds no Terraform state for this cluster.",
							found.url()
						);
						return Ok(());
					}
					work::Outside::Empty(None) => bail!("{}", work::NOT_APPLIED),
				}
			}
		};
		let root = work.root.clone();
		let cloud = work.cloud();
		let account = work.account()?;
		let cluster_name = work.record.identity.cluster.clone();

		// Destroying loses every Actor's data, so it is always confirmed.
		if !self.yes {
			if !is_interactive() {
				bail!(
					"destroying deletes the cluster and all its data; run it in a terminal to confirm, or pass --yes"
				);
			}
			let own_bucket = work
				.bucket
				.as_ref()
				.is_some_and(|found| is_own_bucket(found, &work.record.identity));
			let what = if !self.keep_state && own_bucket {
				"the cluster, all its data and its state bucket"
			} else {
				"the cluster and all its data"
			};
			let typed = match inquire::Text::new(&format!(
				"This deletes {what}. Type the cluster name ({cluster_name}) to continue:"
			))
			.prompt()
			{
				Err(error) if prompt_cancelled(&error) => {
					eprintln!("Nothing was changed.");
					return Ok(());
				}
				typed => typed.context("confirm the destroy")?,
			};
			if !confirms_deletion(&typed, &cluster_name) {
				eprintln!("The name did not match, so nothing was changed.");
				return Ok(());
			}
		}

		cluster::check_destroy_tools(cloud).await?;
		cluster::check_login(cloud, &account).await?;
		let rerun = format!("rivet byoc destroy{flag}");
		outlast_interrupts();
		init_work(&mut work, false).await?;
		// Checked after init, which tells the bucket the state is really in.
		let found = work.bucket.clone();
		let kept = match &found {
			Some(found) => {
				keep_reason(self.keep_state, found, &work.record.identity, &account).await?
			}
			None => None,
		};
		let state = work.state().await?;
		check_state_cluster(&state, &work.record)?;

		if nothing_created(&state) {
			eprintln!(
				"Nothing to destroy: the Terraform state of cluster {cluster_name} holds no cloud resources."
			);
			if let Some(found) = found.filter(|_| kept.is_none()) {
				found.delete(&account).await?;
				eprintln!(
					"Deleted state bucket: {}\n{}",
					found.url(),
					bucket::DELETE_IN_DASHBOARD
				);
			}
			return Ok(());
		}

		// The operator goes first, so it does not act on the cluster while it is torn down.
		let uninstalled = match cluster::load(&work.record, &state) {
			Ok(found) => match Kube::open(&found).await {
				Ok(kube) => {
					let namespace = read_chart_targets(&root)?.operator_namespace;
					tool_output(
						"helm",
						&kube.helm(&[
							"uninstall",
							"rivet-operator",
							"--namespace",
							&namespace,
							"--ignore-not-found",
						]),
						None,
					)
					.await
					.map(|_| ())
				}
				Err(error) => Err(error),
			},
			Err(error) => Err(error),
		};
		match uninstalled {
			Ok(()) => {}
			// A setup that stopped part way may have no operator, or no cluster to reach.
			Err(_) if !cluster_created(&state) => {
				eprintln!("Setup did not finish, so there is no operator to remove first.")
			}
			Err(error) => {
				eprintln!("Could not remove the operator first ({error:#}); destroying anyway.")
			}
		}

		eprintln!(
			"Destroying cluster {cluster_name}. Leave it running until it finishes; run {rerun} again to continue if it stops."
		);
		let destroyed = async {
			// A Ctrl+C while the operator was removed stops here, before Terraform changes
			// anything.
			if INTERRUPTED.load(Ordering::SeqCst) {
				return Err(BeforeChanges(STOPPED.to_owned()).into());
			}
			// Deletion protection makes destroy fail half way, so it is turned off first, on only
			// the resources that hold it. A full apply would instead finish a setup that stopped
			// part way: create what is missing, import the operator image and ask for an install
			// code. The settings file gets its own content back right after, and on every way out
			// (`kept` restores it when dropped), so the saved settings keep protection on.
			let path = root.join("terraform.tfvars.json");
			let kept = KeptFile::read(&path)?;
			let mut tfvars = read_tfvars(&root)?;
			tfvars["deletion_protection"] = false.into();
			std::fs::write(&path, serde_json::to_string_pretty(&tfvars)? + "\n")
				.with_context(|| format!("write {}", path.display()))?;
			let unprotect = unprotect_plan(&state);
			for address in &unprotect.untaint {
				check_not_interrupted()?;
				terraform(&root, &["untaint", address], None).await?;
			}
			if !unprotect.targets.is_empty() {
				check_not_interrupted()?;
				let args = unprotect_apply_args(&unprotect.targets);
				let args: Vec<&str> = args.iter().map(String::as_str).collect();
				terraform_changes(&root, &args, None, false).await?;
			}
			kept.restore()?;
			check_not_interrupted()?;
			terraform_changes(
				&root,
				&["destroy", "-input=false", "-auto-approve"],
				None,
				false,
			)
			.await
		}
		.await;
		let release_version = upgrade::kit_version(&root)?;
		if let Err(error) = destroyed {
			if past_planning(&error)
				&& let Err(upload) = work.upload(&release_version).await
			{
				eprintln!("The cluster's folder was not saved to its bucket: {upload:#}");
			}
			if work.keep_errored_state().await {
				eprintln!("{}", work::errored_state_message(&root, &rerun));
			}
			if INTERRUPTED.load(Ordering::SeqCst) {
				return Err(anyhow::anyhow!("{}", stopped_message(&rerun)));
			}
			return Err(anyhow::anyhow!(
				"{}",
				failed_message(&format!("{error:#}"), &rerun)
			));
		}

		// Only a destroy that ran to the end may delete the bucket.
		match (found, kept) {
			(Some(found), None) => {
				found.delete(&account).await?;
				eprintln!(
					"Destroyed cluster {cluster_name} and deleted state bucket: {}\n{}",
					found.url(),
					bucket::DELETE_IN_DASHBOARD
				);
			}
			(Some(found), Some(reason)) => {
				work.upload(&release_version).await?;
				eprintln!(
					"Destroyed cluster {cluster_name}. {}",
					kept_message(&found, &reason, &flag)
				);
			}
			(None, _) => eprintln!("Destroyed cluster {cluster_name}."),
		}
		Ok(())
	}
}

/// Why a destroy keeps the cluster's state bucket instead of deleting it.
#[derive(Debug, PartialEq, Eq)]
pub enum KeepReason {
	/// `--keep-state` was given.
	Asked,
	/// The bucket was named with `--state-bucket` at setup, so it is the user's.
	Named,
	/// The bucket holds this object, which rivet byoc did not write.
	Others(String),
}

/// Whether `found` is the bucket setup created for the cluster, rather than one the user named.
pub fn is_own_bucket(found: &bucket::Bucket, identity: &cluster::Identity) -> bool {
	found.name == bucket::auto_name(&identity.cluster, &identity.cluster_id)
}

/// Why the destroy keeps `found`, or None when it may delete it once the destroy finished.
async fn keep_reason(
	keep_state: bool,
	found: &bucket::Bucket,
	identity: &cluster::Identity,
	account: &str,
) -> Result<Option<KeepReason>> {
	if keep_state {
		return Ok(Some(KeepReason::Asked));
	}
	if !is_own_bucket(found, identity) {
		return Ok(Some(KeepReason::Named));
	}

	let other = found
		.keys(account)
		.await?
		.into_iter()
		.find(|key| !bucket::is_cluster_object(key));
	Ok(other.map(KeepReason::Others))
}

/// What a destroy that kept the state bucket tells the user.
pub fn kept_message(found: &bucket::Bucket, reason: &KeepReason, flag: &str) -> String {
	let url = found.url();
	match reason {
		KeepReason::Asked => {
			format!("Kept state bucket: {url}\nDelete it with: rivet byoc destroy{flag}")
		}
		KeepReason::Named => format!(
			"Kept state bucket {url}, which you named at setup. Delete it yourself when you no longer need it"
		),
		KeepReason::Others(other) => format!(
			"Kept state bucket {url}: it holds {other}, which rivet byoc did not write. Delete it yourself when you no longer need it"
		),
	}
}

/// The Secret in the actor node namespace the actor node chart reads the Engine token from, which
/// apply creates.
const NODE_TOKEN_SECRET: &str = "rivet-actor-node-token";

/// The namespace actor nodes run in: the kit's `kubernetes_actor_node_namespace` default.
const ACTOR_NODE_NAMESPACE: &str = "rivet-actor-nodes";

/// The ConfigMap the kit's Terraform writes in the actor node namespace for `deploy`.
const DEPLOY_INFO: &str = "rivet-byoc";

/// The port actor nodes serve `/health` on when no deploy has set one.
pub const DEFAULT_APP_PORT: u16 = 3000;
/// Seconds before a node's first readiness check. Most apps listen within 2s, so the first check
/// passes instead of failing and waiting a full 5s period for the next.
pub const DEFAULT_READY_DELAY: u32 = 2;

/// The app's route that returns `registry.routes.health()`: 200 while connected to the Engine.
pub const HEALTH_PATH: &str = "/health";

/// The variables the actor node chart sets itself (`rivet-actor-node`'s `deployment.yaml`), plus
/// the two older names its `env` check also refuses (`_helpers.tpl`). `--env` and `--secret`
/// refuse them unless `--dangerously-override-preset-env` is given.
pub const PRESET_ENV: [&str; 8] = [
	"RIVET_ENDPOINT",
	"RIVET_NAMESPACE",
	"RIVET_POOL",
	"RIVET_TOKEN",
	"RIVET_NODE_VERSION",
	"RIVETKIT_METRICS_PORT",
	"RIVET_ENGINE",
	"RIVET_ENVOY_VERSION",
];

/// The actor node chart value that lets its `env` replace the variables it sets itself.
const OVERRIDE_PRESET_ENV_VALUE: &str = "dangerouslyOverridePresetEnv";

/// The largest value of one `--env` variable or `rivet byoc secret`, in bytes.
pub const MAX_ENV_VALUE_BYTES: usize = 32 * 1024;

/// The largest total of a deploy's `--env` names and values, in bytes. Secrets don't count.
pub const MAX_ENV_TOTAL_BYTES: usize = 256 * 1024;

/// `bytes` in KiB, rounded up, so a value just over a limit never reads as at the limit.
pub fn kib(bytes: usize) -> usize {
	bytes.div_ceil(1024)
}

/// Checks the `--env` and `--secret` flags of one deploy: no variable in [`PRESET_ENV`] unless
/// `override_preset`, and the `--env` sizes within [`MAX_ENV_VALUE_BYTES`] and
/// [`MAX_ENV_TOTAL_BYTES`]. Returns the preset variables overridden.
pub fn check_env_args(
	env: &[(String, String)],
	secrets: &[(String, String)],
	override_preset: bool,
) -> Result<Vec<String>> {
	let mut overridden = Vec::new();
	let names = env
		.iter()
		.map(|(name, _)| (name, "--env"))
		.chain(secrets.iter().map(|(variable, _)| (variable, "--secret")));
	for (name, flag) in names {
		if PRESET_ENV.contains(&name.as_str()) {
			if !override_preset {
				bail!("{name} is set by Rivet; it can't be passed with {flag}");
			}
			overridden.push(name.clone());
		}
	}

	let mut total = 0;
	for (name, value) in env {
		if value.len() > MAX_ENV_VALUE_BYTES {
			bail!(
				"--env {name} is {} KiB; values can be at most {} KiB. Put large data in a file or your own storage.",
				kib(value.len()),
				MAX_ENV_VALUE_BYTES / 1024
			);
		}
		total += name.len() + value.len();
	}
	if total > MAX_ENV_TOTAL_BYTES {
		bail!(
			"--env values total {} KiB; they can be at most {} KiB together.",
			kib(total),
			MAX_ENV_TOTAL_BYTES / 1024
		);
	}
	Ok(overridden)
}

/// Deploys to a linked cluster, through a private kubeconfig built from the user's cloud login.
/// Everything else about the cluster comes from the `rivet-byoc` ConfigMap the kit's Terraform
/// writes.
#[derive(Parser)]
pub struct DeployOpts {
	#[command(flatten)]
	target: ClusterArgs,
	/// Push the built image to this repository instead of the cluster's app registry, for example
	/// `123456789012.dkr.ecr.us-east-1.amazonaws.com/my-app`. The cluster's machines must be able
	/// to pull from it, and you must be signed in to it with docker login.
	#[arg(long, conflicts_with = "image")]
	registry: Option<String>,
	/// Deploy an image already pushed, as `repository@sha256:...` or `repository:tag`.
	#[arg(long)]
	image: Option<String>,
	/// Dockerfile to build.
	#[arg(long, default_value = "Dockerfile", conflicts_with = "image")]
	dockerfile: PathBuf,
	/// Docker build context.
	#[arg(long, default_value = ".", conflicts_with = "image")]
	build_context: PathBuf,
	/// Image tag. Defaults to the current git short SHA and the time, or a timestamp outside git. In the
	/// cluster's app registry the tag is prefixed with the namespace and pool, as
	/// `<namespace>-<pool>-<tag>`.
	#[arg(long, conflicts_with = "image")]
	tag: Option<String>,
	/// Node pool to deploy: lowercase letters, digits and hyphens.
	#[arg(long, default_value = crate::POOL_NAME)]
	pool: String,
	/// Rivet namespace the Actor nodes serve. Each namespace has its own pools, so the same --pool
	/// in two namespaces is two pools with their own settings.
	#[arg(long, default_value = nodes::DEFAULT_NAMESPACE)]
	namespace: String,
	/// Environment variable of the Actor nodes, repeatable as KEY=VAL. Giving any replaces the
	/// variables the last deploy set, after asking if that drops any. To drop them all, delete the pool's Actor nodes with `rivet
	/// byoc nodes delete` and deploy it again. Each value can be at most 32 KiB, and all names and
	/// values together 256 KiB. The variables Rivet sets itself, such as RIVET_ENDPOINT, are
	/// refused.
	#[arg(long = "env")]
	env_vars: Vec<String>,
	/// A secret the Actor nodes read as an environment variable, repeatable as KEY (the secret of
	/// that name) or KEY=SECRET_NAME. Set it first with `rivet byoc secret set`. Giving any
	/// replaces the secrets the last deploy set, after asking if that drops any; `--env` never
	/// removes them. To drop them all,
	/// delete the pool's Actor nodes with `rivet byoc nodes delete` and deploy it again. KEY can't
	/// be a variable Rivet sets itself, such as RIVET_TOKEN.
	#[arg(long = "secret", value_name = "KEY[=SECRET_NAME]")]
	secrets: Vec<String>,
	/// Let `--env` and `--secret` replace the variables Rivet sets itself: RIVET_ENDPOINT,
	/// RIVET_NAMESPACE, RIVET_POOL, RIVET_TOKEN, RIVET_NODE_VERSION and RIVETKIT_METRICS_PORT. A
	/// wrong value can cut the Actor nodes off from Rivet.
	#[arg(long)]
	dangerously_override_preset_env: bool,
	/// Deploy without asking when `--env` or `--secret` drops variables or secrets the last deploy
	/// set. Required then without a terminal.
	#[arg(long)]
	yes: bool,
	/// CPU each Actor node reserves, such as `500m` (half a CPU) or `2`. Nodes may burst above it.
	/// Defaults to 1 on the first deploy.
	#[arg(long)]
	cpu: Option<String>,
	/// Memory of each Actor node, such as `512Mi` or `4Gi`. A node never uses more. Defaults to
	/// 2Gi on the first deploy.
	#[arg(long)]
	memory: Option<String>,
	/// Fewest Actor nodes the autoscaler keeps. Defaults to 1 on the first deploy.
	#[arg(long)]
	min_scale: Option<u32>,
	/// Most Actor nodes the autoscaler adds. Defaults to 10 on the first deploy.
	#[arg(long)]
	max_scale: Option<u32>,
	/// Port your app serves `/health` on, returning `registry.routes.health()`. A node counts as
	/// ready while it returns 200. Defaults to the last deploy's, else 3000.
	#[arg(long)]
	port: Option<u16>,
	/// Seconds to wait after a node starts before checking `/health`. Set it to about how long
	/// your app takes to start listening, so rollouts don't log "Readiness probe failed ...
	/// connection refused" while it boots. Deploy fails if the port is still closed 30 seconds
	/// after this. Defaults to the last deploy's, else 2.
	#[arg(long, value_name = "SECONDS")]
	ready_delay: Option<u32>,
}

/// What one deploy sets in the actor node chart's values. Settings left as `None` keep what the
/// last deploy set (see [`merge_values`]).
#[derive(Debug, Default)]
pub struct NodeSettings {
	pub repository: String,
	pub digest: String,
	pub engine_namespace: String,
	pub namespace: String,
	pub pool: String,
	pub env: Vec<(String, String)>,
	/// Secrets as `(variable, secret name)`. Empty keeps the last deploy's.
	pub secrets: Vec<(String, String)>,
	/// The last deploy's `env` list, whose plain variables or secrets are kept when this deploy
	/// gives none of that kind.
	pub previous_env: serde_json::Value,
	pub cpu: Option<String>,
	pub memory: Option<String>,
	pub min_scale: Option<u32>,
	pub max_scale: Option<u32>,
	/// The port the app serves `/health` on.
	pub port: u16,
	/// Seconds after a node starts before its readiness probe first runs.
	pub ready_delay: u32,
}

/// The actor node chart values of one deploy.
pub fn node_values(settings: &NodeSettings) -> Result<serde_json::Value> {
	use serde_json::{Map, Value, json};

	let mut values = json!({
		"image": { "repository": settings.repository, "digest": settings.digest },
		"rivet": {
			"endpoint": format!(
				"http://rivet-engine.{}.svc.cluster.local:6420",
				settings.engine_namespace
			),
			"namespace": settings.namespace,
			"pool": settings.pool,
			"tokenSecret": { "name": NODE_TOKEN_SECRET, "key": "token" },
		},
		// The ServiceAccount of the pool's release, named apart from the actor node namespace's
		// own `default` ServiceAccount.
		"serviceAccount": {
			"name": format!(
				"{}-actor-node",
				nodes::release_name(&settings.namespace, &settings.pool)
			)
		},
	});

	if !settings.env.is_empty() || !settings.secrets.is_empty() {
		let env = combined_env(settings)?;
		let names_preset = |env: &[Value]| {
			env.iter().any(|entry| {
				entry["name"]
					.as_str()
					.is_some_and(|name| PRESET_ENV.contains(&name))
			})
		};
		// The chart refuses an `env` naming a variable it sets, unless told to skip its own entry.
		// Set only when this or the last deploy overrode one, so a cluster's older chart without
		// the value still takes a deploy.
		let previous = settings
			.previous_env
			.as_array()
			.map(Vec::as_slice)
			.unwrap_or_default();
		if names_preset(&env) || names_preset(previous) {
			values[OVERRIDE_PRESET_ENV_VALUE] = json!(names_preset(&env));
		}
		values["env"] = Value::Array(env);
	}

	let mut resources = Map::new();
	if let Some(cpu) = &settings.cpu {
		resources.insert("requests".into(), json!({ "cpu": cpu }));
	}
	if let Some(memory) = &settings.memory {
		let requests = resources.entry("requests").or_insert_with(|| json!({}));
		requests["memory"] = json!(memory);
		resources.insert("limits".into(), json!({ "memory": memory }));
	}
	if !resources.is_empty() {
		values["resources"] = Value::Object(resources);
	}

	let mut autoscaling = Map::new();
	if let Some(min) = settings.min_scale {
		autoscaling.insert("minReplicas".into(), json!(min));
	}
	if let Some(max) = settings.max_scale {
		autoscaling.insert("maxReplicas".into(), json!(max));
	}
	if !autoscaling.is_empty() {
		values["autoscaling"] = Value::Object(autoscaling);
	}

	// `/health` returns `registry.routes.health()`: 200 only while the node is connected to the
	// Engine. Readiness only: as a liveness check, an Engine outage would restart every node.
	values["readinessProbe"] = json!({
		"httpGet": { "path": HEALTH_PATH, "port": settings.port },
		"periodSeconds": 5,
	});
	// Written even when 0, so the next deploy keeps an explicit `--ready-delay 0`.
	values["readinessProbe"]["initialDelaySeconds"] = json!(settings.ready_delay);

	Ok(values)
}

/// Whether an `env` entry is a secret this CLI set: it reads a `rivet byoc secret`.
pub fn is_secret_entry(entry: &serde_json::Value) -> bool {
	entry
		.pointer("/valueFrom/secretKeyRef/name")
		.and_then(serde_json::Value::as_str)
		.is_some_and(|name| name.starts_with("rivet-secret-"))
}

/// The names of `settings`' last deploy entries a flag of this deploy moves to the other kind: a
/// carried-over plain variable now given with `--secret`, or a carried-over secret now given with
/// `--env`. Each as `(name, now a secret)`.
pub fn moved_entries(settings: &NodeSettings) -> Vec<(String, bool)> {
	let previous = settings
		.previous_env
		.as_array()
		.map(Vec::as_slice)
		.unwrap_or_default();
	previous
		.iter()
		.filter_map(|entry| {
			let name = entry["name"].as_str()?;
			let secret = is_secret_entry(entry);
			let to_secret = !secret
				&& settings.env.is_empty()
				&& settings.secrets.iter().any(|(given, _)| given == name);
			let to_plain = secret
				&& settings.secrets.is_empty()
				&& settings.env.iter().any(|(given, _)| given == name);
			(to_secret || to_plain).then(|| (name.to_owned(), to_secret))
		})
		.collect()
}

/// The `env` list of this deploy: its plain variables, or the last deploy's when it gives none,
/// then its secrets, or the last deploy's when it gives none. So `--env` and `--secret` each
/// replace only their own kind. A carried-over entry the other flag now names moves to that kind.
pub fn combined_env(settings: &NodeSettings) -> Result<Vec<serde_json::Value>> {
	let moved: Vec<String> = moved_entries(settings)
		.into_iter()
		.map(|(name, _)| name)
		.collect();
	let previous: Vec<serde_json::Value> = settings
		.previous_env
		.as_array()
		.cloned()
		.unwrap_or_default()
		.into_iter()
		.filter(|entry| {
			entry["name"]
				.as_str()
				.is_none_or(|name| !moved.iter().any(|moved| moved == name))
		})
		.collect();

	let mut env: Vec<serde_json::Value> = if settings.env.is_empty() {
		previous
			.iter()
			.filter(|entry| !is_secret_entry(entry))
			.cloned()
			.collect()
	} else {
		settings
			.env
			.iter()
			.map(|(name, value)| serde_json::json!({ "name": name, "value": value }))
			.collect()
	};

	if settings.secrets.is_empty() {
		env.extend(previous.into_iter().filter(is_secret_entry));
	} else {
		for (variable, secret_name) in &settings.secrets {
			env.push(serde_json::json!({
				"name": variable,
				"valueFrom": { "secretKeyRef": {
					"name": secret::object_name(secret_name)?,
					"key": secret::VALUE_KEY,
				} },
			}));
		}
	}

	let mut seen = std::collections::BTreeSet::new();
	for entry in &env {
		if let Some(name) = entry["name"].as_str()
			&& !seen.insert(name.to_owned())
		{
			bail!("{name} is both an --env variable and a --secret; pass it once");
		}
	}
	Ok(env)
}

/// What a deploy says before it drops variables or secrets the last deploy set: a line per kind
/// whose list `--env` or `--secret` replaces, naming the ones no longer set, then a line per
/// variable moved between the two. Empty when nothing is dropped or moved, including when neither
/// flag is given and both lists are kept.
pub fn removal_notice(settings: &NodeSettings) -> Vec<String> {
	let previous = settings
		.previous_env
		.as_array()
		.map(Vec::as_slice)
		.unwrap_or_default();
	let kept = |name: &str| {
		settings.env.iter().any(|(kept, _)| kept == name)
			|| settings.secrets.iter().any(|(kept, _)| kept == name)
	};
	let mut notice = Vec::new();
	for (replaced, secrets, one, many) in [
		(
			!settings.env.is_empty(),
			false,
			"environment variable",
			"environment variables",
		),
		(!settings.secrets.is_empty(), true, "secret", "secrets"),
	] {
		if !replaced {
			continue;
		}
		let dropped: Vec<&str> = previous
			.iter()
			.filter(|entry| is_secret_entry(entry) == secrets)
			.filter_map(|entry| entry["name"].as_str())
			.filter(|name| !kept(name))
			.collect();
		if !dropped.is_empty() {
			let kind = if dropped.len() == 1 { one } else { many };
			notice.push(format!(
				"{REMOVING}{} ({kind} set by the last deploy).",
				dropped.join(", ")
			));
		}
	}
	for (name, to_secret) in moved_entries(settings) {
		notice.push(if to_secret {
			format!("Moving {name} from --env to --secret.")
		} else {
			format!("Moving {name} from --secret to --env.")
		});
	}
	notice
}

/// The question a deploy asks after its [`removal_notice`]; None when nothing is dropped or with
/// `--yes`.
pub fn removal_question(notice: &[String], yes: bool) -> Option<&'static str> {
	// A variable moved between --env and --secret is still set, so only a removal asks.
	let removes = notice.iter().any(|line| line.starts_with(REMOVING));
	(removes && !yes).then_some("Deploy anyway?")
}

/// How a [`removal_notice`] line about dropped variables or secrets starts.
const REMOVING: &str = "Removing ";

/// The `--secret` flags as `(variable, secret name)`: `KEY` reads the secret `KEY`, and
/// `KEY=SECRET_NAME` another one.
pub fn parse_secret_args(args: &[String]) -> Result<Vec<(String, String)>> {
	let mut parsed: Vec<(String, String)> = Vec::new();
	for arg in args {
		let (variable, name) = arg.split_once('=').unwrap_or((arg, arg));
		secret::object_name(variable).with_context(|| format!("--secret {arg}"))?;
		secret::object_name(name).with_context(|| format!("--secret {arg}"))?;
		if parsed.iter().any(|(existing, _)| existing == variable) {
			bail!("--secret {variable} is given more than once");
		}
		parsed.push((variable.to_owned(), name.to_owned()));
	}
	Ok(parsed)
}

/// The secrets an `env` list reads, as their Secret object names.
pub fn secret_objects(env: &serde_json::Value) -> Vec<String> {
	env.as_array()
		.into_iter()
		.flatten()
		.filter(|entry| is_secret_entry(entry))
		.filter_map(|entry| {
			entry
				.pointer("/valueFrom/secretKeyRef/name")
				.and_then(serde_json::Value::as_str)
				.map(str::to_owned)
		})
		.collect()
}

/// Whether `pool` can name the pool's Helm release and Deployment: the chart's DNS label rule.
pub fn valid_pool_name(pool: &str) -> bool {
	let bytes = pool.as_bytes();
	let (Some(first), Some(last)) = (bytes.first(), bytes.last()) else {
		return false;
	};
	bytes.len() <= 63
		&& first.is_ascii_lowercase()
		&& (last.is_ascii_lowercase() || last.is_ascii_digit())
		&& bytes
			.iter()
			.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
}

/// The port of this deploy's probes: `--port`, else the port of the last deploy's readiness probe,
/// `previous` (an HTTP or an earlier TCP check), else [`DEFAULT_APP_PORT`].
pub fn probe_port(port: Option<u16>, previous: &serde_json::Value) -> u16 {
	let previous_port = previous
		.pointer("/httpGet/port")
		.or_else(|| previous.pointer("/tcpSocket/port"))
		.and_then(serde_json::Value::as_u64)
		.and_then(|port| u16::try_from(port).ok());
	port.or(previous_port).unwrap_or(DEFAULT_APP_PORT)
}

/// The delay before this deploy's readiness probe first runs: `--ready-delay`, else the last
/// deploy's readiness probe, `previous`, else [`DEFAULT_READY_DELAY`].
pub fn probe_delay(delay: Option<u32>, previous: &serde_json::Value) -> u32 {
	let previous_delay = previous
		.get("initialDelaySeconds")
		.and_then(serde_json::Value::as_u64)
		.and_then(|delay| u32::try_from(delay).ok());
	delay.or(previous_delay).unwrap_or(DEFAULT_READY_DELAY)
}

/// The values of this deploy over the last deploy's, `previous` (`helm get values`). Maps merge
/// key by key; lists and the readiness probe are replaced whole, since Helm cannot remove a key
/// from merged values and a probe holds exactly one check.
pub fn merge_values(previous: serde_json::Value, update: serde_json::Value) -> serde_json::Value {
	fn merge(into: &mut serde_json::Value, from: serde_json::Value, top: bool) {
		match (into, from) {
			(serde_json::Value::Object(into), serde_json::Value::Object(from)) => {
				for (key, value) in from {
					let replace = top && key == "readinessProbe";
					match into.get_mut(&key) {
						Some(existing) if !replace => merge(existing, value, false),
						_ => {
							into.insert(key, value);
						}
					}
				}
			}
			(into, from) => *into = from,
		}
	}

	let mut merged = match previous {
		serde_json::Value::Object(_) => previous,
		_ => serde_json::json!({}),
	};
	merge(&mut merged, update, true);
	merged
}

/// The tag a deploy without `--tag` pushes: the commit, then the time, so every deploy gets a new
/// tag and a registry that refuses overwriting a tag still takes a redeploy of the same commit.
pub fn deploy_tag(commit: &str, at: chrono::DateTime<chrono::Utc>) -> String {
	format!("{commit}-{}", at.format("%Y%m%d%H%M%S"))
}

/// The tag of an image in the cluster's app registry: the pool's release (`<namespace>-<pool>`),
/// then the deploy's tag, so the pools sharing the repository never overwrite each other's tags.
pub fn app_image_tag(release: &str, suffix: &str) -> String {
	format!("{release}-{suffix}")
}

/// The registry host of an image repository: everything before its first `/`.
pub fn registry_host(repository: &str) -> &str {
	repository.split('/').next().unwrap_or(repository)
}

/// The region of an ECR registry host, `<account>.dkr.ecr.<region>.amazonaws.com`.
pub fn ecr_region(host: &str) -> Option<&str> {
	let rest = host.split_once(".dkr.ecr.")?.1;
	rest.strip_suffix(".amazonaws.com")
		.filter(|region| !region.is_empty() && !region.contains('.'))
}

/// Signs Docker in to the cluster's app registry with a short-lived token from the cloud CLI, in a
/// private Docker config that every docker run uses until the returned guard drops and deletes
/// it, so the login never reaches the user's own config. The token goes from the cloud CLI's
/// stdout to docker's stdin and is never printed or put in argv.
async fn registry_login(
	cluster: &cluster::Cluster,
	repository: &str,
) -> Result<docker::TempConfig> {
	let host = registry_host(repository);
	let config = docker::TempConfig::activate(host).context("create a private Docker config")?;
	let (token, username, server) = match cluster.cloud {
		Cloud::Gcp => (
			tool_output("gcloud", &["auth", "print-access-token"], None)
				.await
				.context("get a token for the app registry; run gcloud auth login")?,
			"oauth2accesstoken",
			format!("https://{host}"),
		),
		Cloud::Aws => {
			let region =
				ecr_region(host).with_context(|| format!("{host} is not an ECR registry"))?;
			(
				tool_output(
					"aws",
					&["ecr", "get-login-password", "--region", region],
					None,
				)
				.await
				.context("get a token for the app registry; check your AWS login")?,
				"AWS",
				host.to_owned(),
			)
		}
	};
	tool_output(
		"docker",
		&["login", "--username", username, "--password-stdin", &server],
		Some(token.trim().as_bytes()),
	)
	.await
	.with_context(|| format!("sign Docker in to {host}"))?;
	Ok(config)
}

/// Splits `repository@sha256:<hex>` into its repository and digest.
pub fn split_digest_reference(reference: &str) -> Option<(&str, &str)> {
	let (repository, digest) = reference.rsplit_once('@')?;
	let hex = digest.strip_prefix("sha256:")?;
	let valid = !repository.is_empty()
		&& hex.len() == 64
		&& hex.bytes().all(|byte| byte.is_ascii_hexdigit());
	if !valid {
		return None;
	}
	Some((repository, digest))
}

/// The repository of `repository[:tag]`, telling a tag apart from a registry port.
pub fn repository_of(reference: &str) -> &str {
	let name_start = reference.rfind('/').map_or(0, |slash| slash + 1);
	match reference[name_start..].rfind(':') {
		Some(colon) => &reference[..name_start + colon],
		None => reference,
	}
}

/// The local port of a `kubectl port-forward` "Forwarding from 127.0.0.1:<port> -> ..." line.
pub fn forwarded_port(line: &str) -> Option<u16> {
	let rest = line.strip_prefix("Forwarding from 127.0.0.1:")?;
	let (port, _) = rest.split_once(' ')?;
	port.parse().ok()
}

/// The local port of a `kubectl proxy` "Starting to serve on 127.0.0.1:<port>" line.
pub fn proxied_port(line: &str) -> Option<u16> {
	line.trim()
		.strip_prefix("Starting to serve on 127.0.0.1:")?
		.parse()
		.ok()
}

/// The path under a `kubectl proxy` that reaches the control plane's API: the Kubernetes service
/// proxy for port 6420 of `rivet-engine`. RBAC can grant exactly this (`services/proxy`, resource
/// name `rivet-engine:6420`), unlike a port-forward, which reaches every port of every pod.
pub fn engine_proxy_path(engine_namespace: &str) -> String {
	format!("/api/v1/namespaces/{engine_namespace}/services/rivet-engine:6420/proxy")
}

/// Runs a tool and returns its stdout, which may hold a secret and is never printed.
async fn tool_output(program: &str, args: &[&str], stdin: Option<&[u8]>) -> Result<String> {
	use tokio::io::AsyncWriteExt;

	let mut command = tools::command(program).await?;
	command
		.args(args)
		.envs(tar_env(program))
		.env_remove(INSTALL_CODE)
		.stdin(if stdin.is_some() {
			Stdio::piped()
		} else {
			Stdio::null()
		})
		.stdout(Stdio::piped())
		.stderr(Stdio::piped())
		// A caller that gives up on the tool, such as doctor on a timeout, stops it too.
		.kill_on_drop(true);
	shield_from_ctrl_c(&mut command);
	let mut child = command.spawn().map_err(|error| match error.kind() {
		std::io::ErrorKind::NotFound => {
			anyhow::anyhow!("{program} is not installed or not on PATH")
		}
		_ => anyhow::Error::new(error).context(format!("run {program}")),
	})?;
	let _shielded = Shielded::register(&child);
	if let Some(input) = stdin {
		let mut pipe = child.stdin.take().context("stdin unavailable")?;
		pipe.write_all(input).await?;
		drop(pipe);
	}
	let output = child.wait_with_output().await?;
	if !output.status.success() {
		let stderr = String::from_utf8_lossy(&output.stderr);
		if let Some(error) = kube_error::explain(program, args, &stderr) {
			return Err(error.into());
		}
		bail!(
			"{program} {} failed ({}){}",
			args.first().unwrap_or(&""),
			output.status,
			tool_said(program, String::from_utf8_lossy(&output.stderr).trim())
		);
	}
	Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// What the `rivet-byoc` ConfigMap says about the cluster, and the kit's actor node chart.
#[derive(Debug)]
pub struct DeployInfo {
	pub cluster: String,
	pub engine_namespace: String,
	/// Where the operator runs, and where deploy writes its build ConfigMaps.
	pub operator_namespace: String,
	/// The architecture of the cluster's machines, which the app image is built for.
	pub architecture: String,
	/// The kit's Actor node chart, as `helm package` wrote it.
	pub chart: Vec<u8>,
}

/// The `cluster.json` of the `rivet-byoc` ConfigMap, which is all a command that does not deploy
/// needs.
#[derive(Debug)]
pub struct ClusterInfo {
	pub cluster: String,
	pub engine_namespace: String,
	/// Where the operator runs. A ConfigMap written by an older kit has none: the chart's default.
	pub operator_namespace: String,
	/// The architecture of the cluster's machines, which the app image is built for.
	pub architecture: String,
}

/// The operator's namespace when the rivet-byoc ConfigMap does not name it.
pub const DEFAULT_OPERATOR_NAMESPACE: &str = "rivet-operator";

/// Parses the `cluster.json` of the `rivet-byoc` ConfigMap as `kubectl get -o json` prints it.
pub fn parse_cluster_info(config_map: &str) -> Result<ClusterInfo> {
	let config_map: serde_json::Value =
		serde_json::from_str(config_map).context("the rivet-byoc ConfigMap is not JSON")?;
	let cluster_json = config_map
		.pointer("/data/cluster.json")
		.and_then(serde_json::Value::as_str)
		.context("the rivet-byoc ConfigMap has no cluster.json")?;
	let cluster: serde_json::Value = serde_json::from_str(cluster_json)
		.context("the rivet-byoc ConfigMap's cluster.json is not JSON")?;
	let text = |key: &str| -> Result<String> {
		cluster
			.get(key)
			.and_then(serde_json::Value::as_str)
			.map(str::to_owned)
			.with_context(|| format!("the rivet-byoc ConfigMap's cluster.json has no {key}"))
	};
	Ok(ClusterInfo {
		cluster: text("cluster")?,
		engine_namespace: text("engine_namespace")?,
		operator_namespace: match cluster.get("operator_namespace") {
			None => DEFAULT_OPERATOR_NAMESPACE.to_owned(),
			Some(_) => text("operator_namespace")?,
		},
		architecture: text("architecture")?,
	})
}

/// The prefix of the ConfigMaps the operator reports to Rivet as builds, so the dashboard can deploy
/// them again.
pub const BUILD_CONFIG_MAP_PREFIX: &str = "rivet-build-";

/// The build ConfigMap for the image `repository@digest`, pushed as `tag` by a deploy of the pool
/// whose Deployment (and Helm release) is `pushed_for_pool`, `<namespace>-<pool>`: the name the
/// operator reports the pool by and Rivet Cloud deploys builds to.
/// `rivet-build-<first 12 hex of the digest>` in the operator's namespace. A cluster has one app
/// registry, so the build is the cluster's: any pool can run it, and the same image pushed for
/// another pool is the same build.
pub fn build_config_map(
	operator_namespace: &str,
	pushed_for_pool: &str,
	repository: &str,
	digest: &str,
	tag: &str,
	commit: Option<&str>,
	pushed_at: chrono::DateTime<chrono::Utc>,
) -> Result<serde_json::Value> {
	let hex = digest
		.strip_prefix("sha256:")
		.filter(|hex| hex.len() >= 12)
		.with_context(|| format!("{digest} is not a sha256 digest"))?;
	let mut data = serde_json::json!({
		"image": format!("{repository}@{digest}"),
		"tag": tag,
		"pushed_at": pushed_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
		"pushed_for_pool": pushed_for_pool,
	});
	if let Some(commit) = commit {
		data["commit"] = commit.into();
	}
	Ok(serde_json::json!({
		"apiVersion": "v1",
		"kind": "ConfigMap",
		"metadata": {
			"name": format!("{BUILD_CONFIG_MAP_PREFIX}{}", &hex[..12]),
			"namespace": operator_namespace,
		},
		"data": data,
	}))
}

/// The tag a build ConfigMap records for an `--image` deploy: the reference's tag, or the first 12
/// hex of the digest for a reference by digest.
pub fn image_build_tag(image: &str, digest: &str) -> String {
	if !image.contains('@') {
		let repository = repository_of(image);
		if let Some(tag) = image
			.get(repository.len() + 1..)
			.filter(|tag| !tag.is_empty())
		{
			return tag.to_owned();
		}
	}
	let hex = digest.strip_prefix("sha256:").unwrap_or(digest);
	hex.get(..12).unwrap_or(hex).to_owned()
}

/// Writes the build ConfigMap for an image, so the operator reports it to Rivet. `commit` is the checkout's for an image deploy built, none for `--image`. The image
/// is already pushed, so a failure only warns: the build is missing from the dashboard's list.
async fn write_build_config_map(
	kube: &Kube,
	operator_namespace: &str,
	pool: &str,
	repository: &str,
	digest: &str,
	tag: &str,
	commit: Option<String>,
) {
	let written = async {
		let config_map = build_config_map(
			operator_namespace,
			pool,
			repository,
			digest,
			tag,
			commit.as_deref(),
			chrono::Utc::now(),
		)?;
		// Created, never changed: builds are named by digest, so one already there is this build,
		// and CI may only create ConfigMaps in the operator's namespace, not patch its config.
		match tool_output(
			"kubectl",
			&kube.kubectl(&["create", "-f", "-", "-o", "name"]),
			Some(config_map.to_string().as_bytes()),
		)
		.await
		{
			Err(error)
				if ["AlreadyExists", "already exists"]
					.iter()
					.any(|sign| format!("{error:#}").contains(sign)) =>
			{
				Ok(String::new())
			}
			result => result,
		}
	}
	.await;
	if let Err(error) = written {
		eprintln!(
			"Warning: could not record this build for the dashboard ({error:#}); the deploy goes on."
		);
	}
}

/// The actor node container's RIVET_NODE_VERSION in a pool Deployment: `None` when it is not
/// set, `Some(Err(value))` when it is set but not an integer.
pub fn deployment_node_version(deployment: &serde_json::Value) -> Option<Result<u64, String>> {
	let variable = deployment
		.pointer("/spec/template/spec/containers")?
		.as_array()?
		.iter()
		.find(|container| container["name"] == "actor-node")?["env"]
		.as_array()?
		.iter()
		.find(|variable| variable["name"] == "RIVET_NODE_VERSION")?;
	Some(match variable["value"].as_str() {
		Some(value) => value.parse().map_err(|_| value.to_owned()),
		None => Err(variable["value"].to_string()),
	})
}

/// The node version a deploy sets: `now` (Unix seconds), or one past the running version
/// (`current`) when that is higher, so the Engine always treats the new actor nodes as the newest.
/// A missing or unreadable running version counts as 1.
/// kubectl arguments reading a pool's running Deployment, which the chart names after the Helm
/// release (`<namespace>-<pool>`), not the pool.
pub fn running_deployment_args<'a>(release: &'a str, node_ns: &'a str) -> [&'a str; 8] {
	[
		"get",
		"deployment",
		release,
		"--namespace",
		node_ns,
		"--ignore-not-found",
		"-o",
		"json",
	]
}

pub fn next_node_version(current: u64, now: u64) -> u64 {
	now.max(current.saturating_add(1))
}

/// Parses the `rivet-byoc` ConfigMap as `kubectl get -o json` prints it.
pub fn parse_deploy_info(config_map: &str) -> Result<DeployInfo> {
	use base64::Engine;

	let ClusterInfo {
		cluster,
		engine_namespace,
		operator_namespace,
		architecture,
	} = parse_cluster_info(config_map)?;
	let config_map: serde_json::Value =
		serde_json::from_str(config_map).context("the rivet-byoc ConfigMap is not JSON")?;
	let chart = config_map
		.pointer("/binaryData/rivet-actor-node.tgz")
		.and_then(serde_json::Value::as_str)
		.context("the rivet-byoc ConfigMap has no Actor node chart")?;
	let chart = base64::engine::general_purpose::STANDARD
		.decode(chart)
		.context("the rivet-byoc ConfigMap's Actor node chart is not base64")?;
	Ok(DeployInfo {
		cluster,
		engine_namespace,
		operator_namespace,
		architecture,
		chart,
	})
}

/// Reaches the cluster `target` names: the one its Terraform root and state describe, through a
/// private kubeconfig, or its context of the user's kubeconfig. Also returns the actor node
/// namespace, which holds the `rivet-byoc` ConfigMap.
async fn reach_cluster(target: &work::Target) -> Result<(Kube, String, Option<cluster::Cluster>)> {
	if let Some(context) = &target.kube_context {
		return Ok((
			Kube::Context(context.clone()),
			ACTOR_NODE_NAMESPACE.to_owned(),
			None,
		));
	}
	let work = target
		.work
		.as_ref()
		.context("name the cluster with --cluster, or pass --kube-context")?;
	let found = cluster::load(&work.record, &work.state().await?)?;
	let kube = Kube::open(&found).await?;
	let node_ns = found.actor_node_namespace.clone();
	check_cluster_access(&kube, &found).await?;
	Ok((kube, node_ns, Some(found)))
}

/// Fails with plain words, and on AWS the commands that grant access, when the cluster refuses the
/// user's cloud login. Any other failure is left to the calls that follow.
async fn check_cluster_access(kube: &Kube, found: &cluster::Cluster) -> Result<()> {
	let probe = tool_output(
		"kubectl",
		&kube.kubectl(&[
			"get",
			"configmap",
			DEPLOY_INFO,
			"--namespace",
			&found.actor_node_namespace,
			"--ignore-not-found",
			"--request-timeout=15s",
			"-o",
			"name",
		]),
		None,
	)
	.await;
	match probe {
		Err(error) if error.is::<kube_error::ClusterAccessError>() => Err(error),
		Err(error) if doctor::access_denied(&format!("{error:#}")) => {
			bail!("{}", doctor::no_access_message(Some(found)))
		}
		_ => Ok(()),
	}
}

/// Reads the `rivet-byoc` ConfigMap from the actor node namespace `namespace`.
async fn read_deploy_info_with(kube: &Kube, namespace: &str) -> Result<DeployInfo> {
	let config_map = tool_output(
		"kubectl",
		&kube.kubectl(&[
			"get",
			"configmap",
			DEPLOY_INFO,
			"--namespace",
			namespace,
			"--ignore-not-found",
			"-o",
			"json",
		]),
		None,
	)
	.await
	.context("reach the cluster's Kubernetes API")?;
	if config_map.trim().is_empty() {
		bail!(
			"the cluster has no BYOC settings ({DEPLOY_INFO} in namespace {namespace}); is it a BYOC cluster? Set it up with rivet byoc setup"
		);
	}
	parse_deploy_info(&config_map)
}

/// A `kubectl port-forward` to the Engine's API, stopped when dropped.
struct EngineForward {
	child: tokio::process::Child,
	port: u16,
	_shielded: Option<Shielded>,
}

impl EngineForward {
	async fn open(kube: &Kube, engine_namespace: &str) -> Result<Self> {
		use std::process::Stdio;
		use tokio::io::{AsyncBufReadExt, BufReader};

		let mut command = tools::command("kubectl").await?;
		command
			.args(kube.kubectl(&[
				"port-forward",
				"--namespace",
				engine_namespace,
				"svc/rivet-engine",
				":6420",
			]))
			.stdin(Stdio::null())
			.stdout(Stdio::piped())
			.stderr(Stdio::inherit())
			.kill_on_drop(true);
		shield_from_ctrl_c(&mut command);
		let mut child = command.spawn().context("run kubectl port-forward")?;
		let shielded = Shielded::register(&child);
		let stdout = child
			.stdout
			.take()
			.context("port-forward stdout unavailable")?;
		let mut lines = BufReader::new(stdout).lines();

		let found = tokio::time::timeout(std::time::Duration::from_secs(30), async {
			while let Some(line) = lines.next_line().await? {
				if let Some(port) = forwarded_port(&line) {
					return Ok(port);
				}
			}
			bail!("kubectl port-forward to the control plane exited")
		})
		.await
		.context("kubectl port-forward to the control plane did not start within 30 seconds")??;

		// Keep reading so kubectl never blocks writing its per-connection lines.
		tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
		Ok(Self {
			child,
			port: found,
			_shielded: shielded,
		})
	}

	/// Resolves when the port-forward stops, such as when its Engine pod goes away.
	async fn exited(&mut self) {
		let _ = self.child.wait().await;
	}
}

/// The control plane's API through a `kubectl proxy` and the Kubernetes service proxy, stopped when
/// dropped. The API server replaces `Authorization` on the way, so requests carry the token as
/// `x-rivet-token`.
struct EngineApi {
	_child: tokio::process::Child,
	base: String,
	_shielded: Option<Shielded>,
}

impl EngineApi {
	async fn open(kube: &Kube, engine_namespace: &str) -> Result<Self> {
		use std::process::Stdio;
		use tokio::io::{AsyncBufReadExt, BufReader};

		let mut command = tools::command("kubectl").await?;
		command
			.args(kube.kubectl(&["proxy", "--port=0", "--address=127.0.0.1"]))
			.stdin(Stdio::null())
			.stdout(Stdio::piped())
			.stderr(Stdio::inherit())
			.kill_on_drop(true);
		shield_from_ctrl_c(&mut command);
		let mut child = command.spawn().context("run kubectl proxy")?;
		let shielded = Shielded::register(&child);
		let stdout = child
			.stdout
			.take()
			.context("kubectl proxy stdout unavailable")?;
		let mut lines = BufReader::new(stdout).lines();
		let port = tokio::time::timeout(std::time::Duration::from_secs(30), async {
			while let Some(line) = lines.next_line().await? {
				if let Some(port) = proxied_port(&line) {
					return Ok(port);
				}
			}
			bail!("kubectl proxy exited")
		})
		.await
		.context("kubectl proxy did not start within 30 seconds")??;
		tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
		Ok(Self {
			_child: child,
			base: format!(
				"http://127.0.0.1:{port}{}",
				engine_proxy_path(engine_namespace)
			),
			_shielded: shielded,
		})
	}

	fn url(&self, path: &str) -> String {
		format!("{}{path}", self.base)
	}
}

/// The header the control plane reads its token from besides `Authorization`.
const TOKEN_HEADER: &str = "x-rivet-token";

/// How long deploy keeps retrying an Engine that says it is busy, such as while it rolls out.
const ENGINE_RETRY_BUDGET: Duration = Duration::from_secs(120);

/// The wait before retrying an Engine answer, or `None` when it is not worth retrying. The Engine
/// marks a refusal it expects to clear with `metadata.retry_after_ms`; a 502, 503 or 504 without
/// one (a gateway or a pod still starting) is retried too. `attempt` starts at 0 and backs off
/// exponentially up to 5 seconds, never below what the Engine asked for.
pub fn engine_retry_delay(status: u16, body: &str, attempt: u32) -> Option<Duration> {
	let asked = serde_json::from_str::<serde_json::Value>(body)
		.ok()
		.and_then(|body| body.pointer("/metadata/retry_after_ms")?.as_u64());
	if asked.is_none() && !matches!(status, 429 | 502 | 503 | 504) {
		return None;
	}

	let backoff_ms = 250u64.saturating_mul(1u64 << attempt.min(5)).min(5_000);
	let wait_ms = backoff_ms.max(asked.unwrap_or(0));
	Some(Duration::from_millis(wait_ms))
}

/// Adds up to a quarter of `wait` so several clients do not retry in step.
fn with_jitter(wait: Duration) -> Duration {
	let nanos = SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.map(|now| now.subsec_nanos())
		.unwrap_or(0);
	let extra_ms = wait.as_millis() as u64 / 4;
	if extra_ms == 0 {
		return wait;
	}
	wait + Duration::from_millis(u64::from(nanos) % extra_ms)
}

/// Sends the request `build` makes, retrying while the Engine says it is busy, up to
/// `ENGINE_RETRY_BUDGET`. Returns the final status and body.
async fn engine_request(
	build: impl Fn() -> reqwest::RequestBuilder,
	what: &str,
) -> Result<(reqwest::StatusCode, String)> {
	let started = Instant::now();
	let mut said_waiting = false;
	let mut attempt = 0u32;
	loop {
		let response = build().send().await.with_context(|| what.to_owned())?;
		let status = response.status();
		let body = response.text().await.unwrap_or_default();
		if status.is_success() {
			return Ok((status, body));
		}

		let Some(wait) = engine_retry_delay(status.as_u16(), &body, attempt) else {
			return Ok((status, body));
		};
		if started.elapsed() + wait > ENGINE_RETRY_BUDGET {
			return Ok((status, body));
		}
		if !said_waiting {
			eprintln!(
				"The control plane is busy, probably still starting up; waiting for it (up to 2 minutes)."
			);
			said_waiting = true;
		}
		tokio::time::sleep(with_jitter(wait)).await;
		attempt += 1;
	}
}

/// An answer the Engine refused a request with, as opposed to no answer at all, so deploy shows
/// it as it is.
#[derive(Debug)]
struct EngineRefused(String);

impl std::fmt::Display for EngineRefused {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str(&self.0)
	}
}

impl std::error::Error for EngineRefused {}

/// Whether the Engine answered `status` and `body` because the Rivet namespace does not exist.
pub fn namespace_missing(status: reqwest::StatusCode, body: &str) -> bool {
	let Ok(body) = serde_json::from_str::<serde_json::Value>(body) else {
		return false;
	};
	status == reqwest::StatusCode::NOT_FOUND
		&& body["group"].as_str() == Some("namespace")
		&& body["code"].as_str() == Some("not_found")
}

/// What to say when the Engine refuses `request`, such as `PUT /pools/default`, for `namespace`
/// with `status` and `body`: plain words for a namespace that does not exist, otherwise the
/// Engine's answer.
pub fn engine_refusal(
	request: &str,
	namespace: &str,
	status: reqwest::StatusCode,
	body: &str,
) -> String {
	if namespace_missing(status, body) {
		return format!("the namespace {namespace} does not exist in the cluster's control plane");
	}
	format!("{request}: HTTP {status} {}", truncate(body, 300))
}

/// How long a request to the control plane may take to connect, and in all.
const ENGINE_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const ENGINE_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// The HTTP client for the control plane's API, with time limits so a hung port-forward fails
/// instead of waiting forever.
fn engine_client() -> Result<reqwest::Client> {
	reqwest::Client::builder()
		.connect_timeout(ENGINE_CONNECT_TIMEOUT)
		.timeout(ENGINE_REQUEST_TIMEOUT)
		.build()
		.context("set up the HTTP client")
}

/// Whether a node pool exists, which also shows the Engine answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PoolState {
	Exists,
	Missing,
	/// The Rivet namespace does not exist, so neither does the pool.
	NoNamespace,
}

/// Whether the Engine has the node pool, which also shows the Engine answers.
async fn pool_exists(
	api: &EngineApi,
	token: &str,
	namespace: &str,
	pool: &str,
) -> Result<PoolState> {
	let client = engine_client()?;
	let url = api.url(&format!("/pools/{pool}"));
	let query = [("namespace", namespace)];
	let (status, body) = engine_request(
		|| client.get(&url).query(&query).header(TOKEN_HEADER, token),
		"ask the control plane for the node pool",
	)
	.await?;
	if status.is_success() {
		return Ok(PoolState::Exists);
	}
	if namespace_missing(status, &body) {
		return Ok(PoolState::NoNamespace);
	}
	if status != reqwest::StatusCode::NOT_FOUND {
		return Err(EngineRefused(engine_refusal(
			&format!("GET /pools/{pool}"),
			namespace,
			status,
			&body,
		))
		.into());
	}
	Ok(PoolState::Missing)
}

/// Creates the Rivet namespace in the Engine. One created meanwhile by someone else is kept.
async fn create_namespace(api: &EngineApi, token: &str, namespace: &str) -> Result<()> {
	let client = engine_client()?;
	let url = api.url("/namespaces");
	let (status, body) = engine_request(
		|| {
			client
				.post(&url)
				.header(TOKEN_HEADER, token)
				.json(&serde_json::json!({ "name": namespace }))
		},
		"create the namespace in the control plane",
	)
	.await?;
	let taken = serde_json::from_str::<serde_json::Value>(&body)
		.is_ok_and(|body| body["code"].as_str() == Some("name_not_unique"));
	if !status.is_success() && !taken {
		return Err(EngineRefused(format!(
			"could not create the namespace {namespace}: HTTP {status} {}",
			truncate(&body, 300)
		))
		.into());
	}
	Ok(())
}

/// Creates the node pool in the Engine when it has none of that name, and its Rivet namespace
/// first when that does not exist either. An existing pool is never changed.
async fn ensure_pool(api: &EngineApi, token: &str, namespace: &str, pool: &str) -> Result<bool> {
	match pool_exists(api, token, namespace, pool).await? {
		PoolState::Exists => return Ok(false),
		PoolState::Missing => {}
		PoolState::NoNamespace => {
			create_namespace(api, token, namespace).await?;
			eprintln!("Created namespace {namespace}.");
		}
	}
	let client = engine_client()?;
	let url = api.url(&format!("/pools/{pool}"));
	let query = [("namespace", namespace)];
	let (status, body) = engine_request(
		|| {
			client
				.put(&url)
				.query(&query)
				.header(TOKEN_HEADER, token)
				.json(&serde_json::json!({}))
		},
		"create the node pool in the control plane",
	)
	.await?;
	if !status.is_success() {
		return Err(EngineRefused(engine_refusal(
			&format!("PUT /pools/{pool}"),
			namespace,
			status,
			&body,
		))
		.into());
	}
	Ok(true)
}

/// Adds `context` to an Engine call's error unless the Engine answered with a refusal, which is
/// shown as it is.
fn unless_refused(error: anyhow::Error, context: String) -> anyhow::Error {
	if error.is::<EngineRefused>() {
		error
	} else {
		error.context(context)
	}
}

/// Removes a node pool from the Engine. The Engine refuses while nodes are connected.
async fn delete_pool(api: &EngineApi, token: &str, namespace: &str, pool: &str) -> Result<()> {
	let client = engine_client()?;
	let url = api.url(&format!("/pools/{pool}"));
	let query = [("namespace", namespace)];
	let (status, body) = engine_request(
		|| {
			client
				.delete(&url)
				.query(&query)
				.header(TOKEN_HEADER, token)
		},
		"remove the node pool from the control plane",
	)
	.await?;
	if !status.is_success() && status != reqwest::StatusCode::NOT_FOUND {
		bail!(engine_refusal(
			&format!("DELETE /pools/{pool}"),
			namespace,
			status,
			&body
		));
	}
	Ok(())
}

/// The newest revision in `helm history -o json` that was deployed, if any. A refused upgrade is
/// recorded as a newer `failed` revision while the earlier one keeps running.
fn last_deployed_revision(history: &str) -> Result<Option<u64>> {
	let entries: Vec<serde_json::Value> =
		serde_json::from_str(history).context("helm history printed no JSON")?;
	let revision = entries
		.iter()
		.filter(|entry| entry["status"].as_str() == Some("deployed"))
		.filter_map(|entry| entry["revision"].as_u64())
		.max();
	Ok(revision)
}

/// Says in plain words why the cluster refused a chart, from the chart tool's error text. GKE
/// Autopilot's limits and the values the chart's schema refuses get the flag to change; anything
/// else keeps the tool's own reason, without its prefixes.
pub fn explain_chart_refusal(error: &str) -> String {
	let violations: Vec<String> = error
		.lines()
		.filter_map(|line| line.trim().strip_prefix("Violations details: "))
		.filter_map(|details| serde_json::from_str::<serde_json::Value>(details).ok())
		.flat_map(|details| {
			details
				.as_object()
				.map(|map| {
					map.values()
						.filter_map(serde_json::Value::as_array)
						.flatten()
						.filter_map(serde_json::Value::as_str)
						.map(str::to_owned)
						.collect::<Vec<_>>()
				})
				.unwrap_or_default()
		})
		.collect();

	for violation in &violations {
		let maximum = violation
			.split("maximum of '")
			.nth(1)
			.and_then(|rest| rest.split('\'').next());
		if let Some(maximum) = maximum {
			if violation.contains("Total cpu requested") {
				return format!(
					"each Actor node can use at most {maximum} CPU on this cluster; deploy again with a smaller --cpu"
				);
			}
			if violation.contains("Total memory requested") {
				return format!(
					"each Actor node can use at most {maximum} of memory on this cluster; deploy again with a smaller --memory"
				);
			}
		}
	}
	if !violations.is_empty() {
		return violations.join("; ");
	}

	// Helm lists what the chart's schema refuses on the lines after its first one.
	let lines: Vec<&str> = error.lines().map(str::trim).collect();
	if let Some(start) = lines.iter().position(|line| line.contains(SCHEMA_REFUSAL)) {
		let problems: Vec<String> = lines[start + 1..]
			.iter()
			.filter_map(|line| line.strip_prefix("- "))
			.map(schema_problem)
			.collect();
		if problems.is_empty() {
			return "some settings are not allowed".to_owned();
		}
		return format!("some settings are not allowed: {}", problems.join("; "));
	}

	// The tool's own first reason, after its "Error:" and list markers.
	let reason = error.split_once("Error:").map_or(error, |(_, rest)| rest);
	reason
		.lines()
		.map(|line| line.trim().trim_start_matches('*').trim())
		.find(|line| !line.is_empty() && !line.ends_with("error occurred:"))
		.unwrap_or("no reason given")
		.to_owned()
}

/// How Helm starts its list of the values a chart's schema refuses.
const SCHEMA_REFUSAL: &str = "don't meet the specifications of the schema";

/// One value a chart's schema refused, as Helm lists it, in plain words when it comes from a
/// deploy flag.
fn schema_problem(problem: &str) -> String {
	let flags = [
		("minReplicas", "--min-scale must be 1 or more"),
		("maxReplicas", "--max-scale must be 1 or more"),
	];
	for (key, plain) in flags {
		if problem.contains(key) {
			return plain.to_owned();
		}
	}
	problem.to_owned()
}

fn truncate(text: &str, max: usize) -> &str {
	match text.char_indices().nth(max) {
		Some((end, _)) => &text[..end],
		None => text,
	}
}

/// What deploy prints once the actor nodes are ready. `flag` names the cluster as
/// [`work::Target::flag`] does.
pub fn deployed_line(namespace: &str, pool: &str, digest: &str, ready: &str, flag: &str) -> String {
	let nodes = if ready == "1" {
		"Actor node"
	} else {
		"Actor nodes"
	};
	format!(
		"Deployed {} ({digest}): {ready} {nodes} ready. See every pool with: rivet byoc nodes list{flag}",
		nodes::pool_named(namespace, pool)
	)
}

/// What deploy prints when the pool has no actor nodes yet, so it is created.
pub fn new_pool_line(pool: &str, namespace: &str) -> String {
	format!("Creating pool {pool} for namespace {namespace}.")
}

/// Why the pool's actor nodes cannot download the image `digest` names, from `kubectl get pods -o
/// json`, once the cluster's answer is final: the image does not exist, the cluster may not read
/// it, or it is for another processor type. `flag` is added to the commands the advice prints.
pub fn image_pull_problem(
	pods: &str,
	digest: &str,
	app_repository: Option<&str>,
	flag: &str,
) -> Option<String> {
	let pods: serde_json::Value = serde_json::from_str(pods).ok()?;
	let statuses = pods["items"]
		.as_array()?
		.iter()
		.filter_map(|pod| pod.pointer("/status/containerStatuses")?.as_array())
		.flatten();
	for status in statuses {
		let image = status["image"].as_str().unwrap_or_default();
		let reason = status
			.pointer("/state/waiting/reason")
			.and_then(serde_json::Value::as_str)
			.unwrap_or_default();
		if !image.contains(digest) || !matches!(reason, "ErrImagePull" | "ImagePullBackOff") {
			continue;
		}
		let message = status
			.pointer("/state/waiting/message")
			.and_then(serde_json::Value::as_str)
			.unwrap_or_default();
		let (kind, summary) = doctor::pull_failure(image, message, app_repository);
		if matches!(kind, "image-missing" | "image-denied" | "image-platform") {
			let advice = doctor::advice(doctor::Component::ActorNodes, kind, flag);
			return Some(format!("{summary}. {advice}"));
		}
	}
	None
}

/// Whether Kubernetes is deleting `pod`, as when it drains the pod's machine. Its app shuts down
/// and stops answering, which says nothing about the deploy: a replacement takes its place.
fn terminating(pod: &serde_json::Value) -> bool {
	pod.pointer("/metadata/deletionTimestamp").is_some()
}

/// The pods of `pods` (`kubectl get pods -o json`) that run the image `digest`, so a deploy only
/// judges its own new Actor nodes, not the old ones it replaces nor ones being deleted.
fn pods_with_digest<'a>(pods: &'a serde_json::Value, digest: &str) -> Vec<&'a serde_json::Value> {
	pods["items"]
		.as_array()
		.into_iter()
		.flatten()
		.filter(|pod| !terminating(pod))
		.filter(|pod| {
			pod.pointer("/spec/containers")
				.and_then(serde_json::Value::as_array)
				.into_iter()
				.flatten()
				.any(|container| {
					container["image"]
						.as_str()
						.is_some_and(|image| image.contains(digest))
				})
		})
		.collect()
}

/// The `pod-template-hash` of the Deployment's current ReplicaSet, the one with the highest
/// `deployment.kubernetes.io/revision`, from `kubectl get replicasets -o json`. Only its pods are
/// this deploy's: the image digest alone also matches old pods when it did not change.
pub fn current_template_hash(replicasets: &str) -> Option<String> {
	let replicasets: serde_json::Value = serde_json::from_str(replicasets).ok()?;
	replicasets["items"]
		.as_array()?
		.iter()
		.filter_map(|set| {
			let revision = set
				.pointer("/metadata/annotations/deployment.kubernetes.io~1revision")?
				.as_str()?
				.parse::<u64>()
				.ok()?;
			let hash = set
				.pointer("/metadata/labels/pod-template-hash")?
				.as_str()?;
			Some((revision, hash))
		})
		.max_by_key(|(revision, _)| *revision)
		.map(|(_, hash)| hash.to_owned())
}

/// The pods of `pods` (`kubectl get pods -o json`) of the ReplicaSet whose `pod-template-hash` is
/// `hash`, except ones being deleted.
fn pods_of_template<'a>(pods: &'a serde_json::Value, hash: &str) -> Vec<&'a serde_json::Value> {
	pods["items"]
		.as_array()
		.into_iter()
		.flatten()
		.filter(|pod| !terminating(pod))
		.filter(|pod| pod["metadata"]["labels"]["pod-template-hash"].as_str() == Some(hash))
		.collect()
}

/// How many restarts in a row make a crash final for a deploy's wait.
const ROLLOUT_CRASH_RESTARTS: u64 = 3;

/// Whether a container of `pod` is crash looping now: waiting in CrashLoopBackOff after at least
/// [`ROLLOUT_CRASH_RESTARTS`] restarts. A pod running again, or on its first back-off, may still
/// become ready.
fn crash_looping(pod: &serde_json::Value) -> bool {
	pod.pointer("/status/containerStatuses")
		.and_then(serde_json::Value::as_array)
		.into_iter()
		.flatten()
		.any(|status| {
			status
				.pointer("/state/waiting/reason")
				.and_then(serde_json::Value::as_str)
				== Some("CrashLoopBackOff")
				&& status["restartCount"].as_u64().unwrap_or(0) >= ROLLOUT_CRASH_RESTARTS
		})
}

/// Whether doctor's finding `kind` on `pod` stops a deploy's wait: the new Actor node will not
/// become ready on its own.
fn stops_rollout(kind: &str, pod: &serde_json::Value) -> bool {
	match kind {
		"crash" | "oom" => crash_looping(pod),
		"token" | "setting" | "unscheduled" => true,
		kind => kind.starts_with("secret-"),
	}
}

/// The first problem doctor finds on this deploy's Actor nodes (the pods of the ReplicaSet whose
/// `pod-template-hash` is `hash`; none when it is unknown) in `pods` (`kubectl get pods -o json`)
/// that stops a deploy's wait: crash looping, running out of memory over and over, a missing
/// secret or setting, or waiting for a machine past doctor's grace.
pub fn rollout_problem(
	pods: &str,
	hash: Option<&str>,
	now: chrono::DateTime<chrono::Utc>,
	flag: &str,
	app_repository: Option<&str>,
) -> Option<doctor::Finding> {
	let hash = hash?;
	let pods: serde_json::Value = serde_json::from_str(pods).ok()?;
	pods_of_template(&pods, hash).into_iter().find_map(|pod| {
		doctor::pod_findings(
			pod,
			doctor::Component::ActorNodes,
			now,
			flag,
			app_repository,
		)
		.into_iter()
		.find(|finding| {
			finding.severity == doctor::Severity::Problem && stops_rollout(&finding.kind, pod)
		})
	})
}

/// What deploy fails with for a [`rollout_problem`], with the container's last log lines when
/// they could be read. `flag` names the cluster for the commands shown.
pub fn rollout_problem_message(
	finding: &doctor::Finding,
	logs: Option<&str>,
	flag: &str,
) -> String {
	// Doctor speaks of one instance; deploy of the pool's Actor nodes.
	let summary = [
		("it keeps ", "they keep "),
		("it was ", "they were "),
		("it ", "they "),
	]
	.iter()
	.find_map(|(one, many)| {
		finding
			.summary
			.strip_prefix(one)
			.map(|rest| format!("{many}{rest}"))
	})
	.unwrap_or_else(|| finding.summary.clone());
	let Some(logs) = logs else {
		let advice = finding.advice.replace(" Its last log lines are below.", "");
		let more = if finding.logs.is_some() {
			format!(" See its last log lines with: rivet byoc doctor{flag}")
		} else {
			String::new()
		};
		return format!("the Actor nodes cannot start: {summary}. {advice}{more}");
	};
	let mut message = format!(
		"the Actor nodes cannot start: {summary}. {}\nLast log lines (may include your app's data):",
		finding.advice
	);
	for line in logs.lines() {
		message.push_str("\n  ");
		message.push_str(line);
	}
	message
}

/// The last log lines of `source`'s container in `namespace`: its last run, else its current
/// one. `None` when there are none.
async fn last_log_lines(
	kube: &Kube,
	namespace: &str,
	source: &doctor::LogSource,
) -> Option<String> {
	for previous in [source.previous, false] {
		let mut args = vec![
			"logs",
			source.pod.as_str(),
			"--namespace",
			namespace,
			"--container",
			source.container.as_str(),
			"--tail",
			"20",
			"--request-timeout=20s",
		];
		if previous {
			args.push("--previous");
		}
		if let Ok(output) = tool_output("kubectl", &kube.kubectl(&args), None).await
			&& doctor::has_log_lines(&output)
		{
			return Some(output.trim_end().to_owned());
		}
	}
	None
}

/// Whether one of the new Actor nodes in `pods` (`kubectl get pods -o json`) has its app running
/// but not ready, which only the app's `/health` answer explains. The new ones are the current
/// ReplicaSet's (`hash`), else those running `digest`.
pub fn running_but_unready(pods: &str, hash: Option<&str>, digest: &str) -> bool {
	let Ok(pods) = serde_json::from_str::<serde_json::Value>(pods) else {
		return false;
	};
	let new = match hash {
		Some(hash) => pods_of_template(&pods, hash),
		None => pods_with_digest(&pods, digest),
	};
	new.into_iter().any(|pod| {
		pod.pointer("/status/containerStatuses")
			.and_then(serde_json::Value::as_array)
			.into_iter()
			.flatten()
			.any(|status| {
				status.pointer("/state/running").is_some()
					&& status["ready"].as_bool() != Some(true)
			})
	})
}

/// How long a new Actor node's app runs with its port refusing the readiness probe, counted from
/// its first probe, before deploy stops waiting: an app opens its port within seconds of starting.
const HEALTH_REFUSED_AFTER: chrono::Duration = chrono::Duration::seconds(30);
/// How long a new Actor node's app may answer `/health` with an error, counted from its first
/// probe, before deploy stops waiting: it answers 503 until it connects to the control plane,
/// which can take a moment.
const HEALTH_STATUS_AFTER: chrono::Duration = chrono::Duration::minutes(2);

/// A new Actor node in `pods` (`kubectl get pods -o json`, new as for [`running_but_unready`])
/// whose app has run unready long enough, with its readiness probe failing as `events`
/// (`kubectl get events -o json`) record, to stop waiting: the pod's name and why. The time counts
/// from the first probe, `ready_delay` seconds (`--ready-delay`) after the container starts.
pub fn failing_health(
	pods: &str,
	events: &str,
	hash: Option<&str>,
	digest: &str,
	ready_delay: u32,
	now: chrono::DateTime<chrono::Utc>,
) -> Option<(String, doctor::HealthFailure)> {
	let pods = serde_json::from_str::<serde_json::Value>(pods).ok()?;
	let events = serde_json::from_str::<serde_json::Value>(events).ok()?;
	let new = match hash {
		Some(hash) => pods_of_template(&pods, hash),
		None => pods_with_digest(&pods, digest),
	};
	new.into_iter().find_map(|pod| {
		let name = pod.pointer("/metadata/name")?.as_str()?;
		let started = pod
			.pointer("/status/containerStatuses")?
			.as_array()?
			.iter()
			.filter(|status| status["ready"].as_bool() != Some(true))
			.filter_map(|status| status.pointer("/state/running/startedAt")?.as_str())
			.filter_map(|time| chrono::DateTime::parse_from_rfc3339(time).ok())
			.map(|time| time.with_timezone(&chrono::Utc))
			.min()?;
		let (failure, _) = doctor::pod_health_failure(&events, name)?;
		let after = match failure {
			doctor::HealthFailure::Refused { .. } => HEALTH_REFUSED_AFTER,
			doctor::HealthFailure::Status { .. } => HEALTH_STATUS_AFTER,
			doctor::HealthFailure::Other => return None,
		};
		let first_probe = started + chrono::Duration::seconds(i64::from(ready_delay));
		(now - first_probe >= after).then(|| (name.to_owned(), failure))
	})
}

/// What deploy fails with for a [`failing_health`] pod, or `None` when the failure has no words.
/// A refused probe names the deploy's `port`, which is what the probe checks.
pub fn failing_health_message(
	pod: &str,
	failure: &doctor::HealthFailure,
	port: u16,
	namespace: &str,
	links: bool,
) -> Option<String> {
	let failure = match failure {
		doctor::HealthFailure::Refused { .. } => doctor::HealthFailure::Refused { port },
		other => other.clone(),
	};
	let (summary, advice) = failure.explain(pod, namespace, links)?;
	Some(format!(
		"{summary}\n{}\nYour previous version is still serving.",
		advice.join("\n")
	))
}

/// What deploy says when the actor nodes do not become ready.
pub fn not_ready_message(port: u16, flag: &str) -> String {
	format!(
		"the Actor nodes did not become ready. A node is ready once your app answers {HEALTH_PATH} on port {port} with 200 (registry.routes.health()); if your app listens on another port, deploy again with --port <port>. See more with: rivet byoc doctor{flag}"
	)
}

/// The chart's autoscaler range when no deploy has set one.
const DEFAULT_MIN_SCALE: u64 = 1;
const DEFAULT_MAX_SCALE: u64 = 10;

/// Checks that `--min-scale` and `--max-scale`, with what the last deploy set (`previous`, its
/// values) for the one left out, still make a range.
pub fn check_scale(min: Option<u32>, max: Option<u32>, previous: &serde_json::Value) -> Result<()> {
	let kept = |key: &str, default: u64| {
		previous
			.pointer(&format!("/autoscaling/{key}"))
			.and_then(serde_json::Value::as_u64)
			.map_or((default, "by default"), |value| {
				(value, "from the last deploy")
			})
	};
	match (min, max) {
		(Some(min), Some(max)) if min > max => {
			bail!("--min-scale {min} is more than --max-scale {max}")
		}
		(Some(min), None) => {
			let (max, source) = kept("maxReplicas", DEFAULT_MAX_SCALE);
			if u64::from(min) > max {
				bail!(
					"--min-scale {min} is more than the pool's most Actor nodes, {max} {source}; pass --max-scale too"
				);
			}
		}
		(None, Some(max)) => {
			let (min, source) = kept("minReplicas", DEFAULT_MIN_SCALE);
			if u64::from(max) < min {
				bail!(
					"--max-scale {max} is less than the pool's fewest Actor nodes, {min} {source}; pass --min-scale too"
				);
			}
		}
		_ => {}
	}
	Ok(())
}

/// Fails when `--min-scale` or `--max-scale` is 0: a pool always runs at least one actor node.
pub fn check_scale_floor(
	min: Option<u32>,
	max: Option<u32>,
	namespace: &str,
	pool: &str,
	flag: &str,
) -> Result<()> {
	for (name, value) in [("--min-scale", min), ("--max-scale", max)] {
		if value == Some(0) {
			bail!(
				"{name} must be 1 or more: a pool always runs at least one Actor node. To stop {}, delete its Actor nodes with: rivet byoc nodes delete{}{flag}",
				nodes::pool_named(namespace, pool),
				nodes::pool_flags(namespace, pool)
			);
		}
	}
	Ok(())
}

/// How long a deploy's install step may be under way before it is taken as stopped part way. The
/// step itself takes seconds.
const STOPPED_DEPLOY_AFTER: chrono::Duration = chrono::Duration::minutes(5);

/// What `helm status -o json` says about a pool's release.
#[derive(Debug, PartialEq, Eq)]
pub enum ReleaseState {
	/// Not in the middle of anything: deploy as usual.
	Settled,
	/// Another deploy started this many minutes ago and may still be running.
	Busy(i64),
	/// A first deploy was stopped part way: nothing was ever running.
	StoppedInstall,
	/// A later deploy, or a return to an earlier one, was stopped part way.
	StoppedUpgrade,
}

/// Reads `helm status -o json` of a pool's release at `now`.
pub fn release_state(status: &str, now: chrono::DateTime<chrono::Utc>) -> Result<ReleaseState> {
	let status: serde_json::Value =
		serde_json::from_str(status).context("helm status printed no JSON")?;
	let state = status
		.pointer("/info/status")
		.and_then(serde_json::Value::as_str)
		.unwrap_or_default();
	if !state.starts_with("pending-") {
		return Ok(ReleaseState::Settled);
	}
	let started = status
		.pointer("/info/last_deployed")
		.and_then(serde_json::Value::as_str)
		.and_then(|time| chrono::DateTime::parse_from_rfc3339(time).ok());
	if let Some(started) = started {
		let running = now - started.with_timezone(&chrono::Utc);
		if running < STOPPED_DEPLOY_AFTER {
			return Ok(ReleaseState::Busy(running.num_minutes().max(0)));
		}
	}
	Ok(if state == "pending-install" {
		ReleaseState::StoppedInstall
	} else {
		ReleaseState::StoppedUpgrade
	})
}

/// What to do about a pool whose earlier deploy was stopped part way and that rivet could not
/// repair. `flag` names the cluster as [`work::Target::flag`] does.
pub fn stuck_pool_message(namespace: &str, pool: &str, flag: &str) -> String {
	format!(
		"an earlier deploy of {} was stopped part way and could not be undone. Delete the pool's Actor nodes with rivet byoc nodes delete{}{flag}, then deploy it again with all its settings",
		nodes::pool_named(namespace, pool),
		nodes::pool_flags(namespace, pool)
	)
}

/// The deploy guide's section on deploying, linked under every deploy error.
pub const DEPLOY_DOCS_URL: &str = "https://rivet.dev/docs/deploy/byoc/guide/#deploy";

/// `text` as an OSC 8 terminal hyperlink to `url` when `enabled`, else `text` as is.
pub fn hyperlink(text: &str, url: &str, enabled: bool) -> String {
	if enabled {
		format!("\x1b]8;;{url}\x1b\\{text}\x1b]8;;\x1b\\")
	} else {
		text.to_owned()
	}
}

/// The line printed under a deploy error, linking the deploy docs.
pub fn deploy_docs_line(enabled: bool) -> String {
	format!(
		"Deploy docs: {}",
		hyperlink(DEPLOY_DOCS_URL, DEPLOY_DOCS_URL, enabled)
	)
}

impl DeployOpts {
	/// Runs the deploy, adding a link to the deploy docs under any error.
	pub(crate) async fn execute(self) -> Result<()> {
		self.run().await.map_err(|err| {
			let err = format!("{err:#}");
			// An error with its own docs link needs no second one.
			if err.contains("\nDocs: ") {
				anyhow::anyhow!("{err}")
			} else {
				anyhow::anyhow!(
					"{err}\n{}",
					deploy_docs_line(crate::util::stderr_color_enabled())
				)
			}
		})
	}

	async fn run(self) -> Result<()> {
		let env: Vec<(String, String)> = crate::util::parse_env_vars(&self.env_vars)?
			.into_iter()
			.collect();
		let secrets = parse_secret_args(&self.secrets)?;
		let overridden = check_env_args(&env, &secrets, self.dangerously_override_preset_env)?;
		if !overridden.is_empty() {
			eprintln!(
				"Warning: overriding {}, which Rivet sets itself. A wrong value can cut the Actor nodes off from Rivet.",
				overridden.join(", ")
			);
		}
		let release = nodes::checked_release_name(&self.namespace, &self.pool)?;
		let release = release.as_str();
		let namespace = self.namespace.clone();
		let pool_named = nodes::pool_named(&namespace, &self.pool);
		if self.min_scale.is_some() && self.max_scale.is_some() {
			check_scale(self.min_scale, self.max_scale, &serde_json::json!({}))?;
		}

		let target = self.target.resolve(true).await?;
		check_scale_floor(
			self.min_scale,
			self.max_scale,
			&namespace,
			&self.pool,
			&target.flag,
		)?;
		watch_deploy_interrupts(&target.flag);
		let (kube, node_ns, found, info) = progress::step(
			"Connecting to your cluster",
			"Connected to your cluster",
			async {
				let (kube, node_ns, found) = reach_cluster(&target).await?;
				let info = read_deploy_info_with(&kube, &node_ns).await?;
				Ok((kube, node_ns, found, info))
			},
		)
		.await?;
		match &found {
			Some(found) if info.cluster != found.identity.cluster => bail!(
				"the cluster {} belongs to Rivet cluster {}, not {}; check which cluster you meant",
				found.kubernetes_cluster,
				info.cluster,
				found.display_name()
			),
			Some(found) => eprintln!("Deploying to BYOC cluster {}.", found.display_name()),
			None => eprintln!("Deploying to BYOC cluster {}.", info.cluster),
		}
		let engine_ns = info.engine_namespace.as_str();
		let node_ns = node_ns.as_str();

		// Where a build pushes, as `(repository, tag, signed in by rivet)`, and what the build
		// needs, all checked before anything changes in the cluster.
		let suffix = match &self.tag {
			Some(tag) => tag.clone(),
			None => match crate::util::git_short_sha() {
				Some(commit) => deploy_tag(&commit, chrono::Utc::now()),
				None => crate::util::default_image_tag(),
			},
		};
		let push_to = match (&self.registry, &self.image) {
			(_, Some(_)) => None,
			(Some(registry), None) => Some((registry.clone(), suffix.clone(), false)),
			(None, None) => {
				let found = found.as_ref().context(
					"with --kube-context, pass --registry <repository> to push the image to, or --image to deploy one already pushed",
				)?;
				let app_repository = found.app_repository.clone().context(
					"the cluster has no app registry: pass --registry <repository> to push elsewhere, or --image",
				)?;
				Some((app_repository, app_image_tag(release, &suffix), true))
			}
		};
		if let Some((repository, _, _)) = &push_to {
			progress::step(
				"Checking your Dockerfile and Docker",
				"Checked your Dockerfile and Docker",
				self.check_build(repository),
			)
			.await?;
		}

		// The last deploy's values, which flags left out keep. Only a missing release is a first
		// deploy; any other failure stops here rather than resetting the pool's settings.
		let status = progress::step(
			&format!("Reading the current settings of {pool_named}"),
			&format!("Read the current settings of {pool_named}"),
			async {
				Ok(tool_output(
					"helm",
					&kube.helm(&["status", release, "--namespace", node_ns, "-o", "json"]),
					None,
				)
				.await)
			},
		)
		.await?;
		let first = match status {
			Ok(status) => {
				// The release's values (`config`) say whose it is, before anything changes it.
				let parsed: serde_json::Value =
					serde_json::from_str(&status).context("helm status printed no JSON")?;
				nodes::check_release_owner(&parsed["config"], &namespace, &self.pool)?;
				self.repair_stopped_deploy(&kube, node_ns, release, &status, &target.flag)
					.await?
			}
			Err(error) if error.to_string().contains("release: not found") => true,
			Err(error) => {
				return Err(error.context(format!("read the current settings of {pool_named}")));
			}
		};
		let previous = if first {
			serde_json::json!({})
		} else {
			progress::step(
				"Reading the last deploy's settings",
				"Read the last deploy's settings",
				async {
					// A deploy the cluster refused is still recorded as the release's latest revision, so
					// read the settings of the newest revision that was actually deployed.
					let history = tool_output(
						"helm",
						&kube.helm(&[
							"history",
							release,
							"--namespace",
							node_ns,
							"--max",
							"20",
							"-o",
							"json",
						]),
						None,
					)
					.await?;
					let revision =
						last_deployed_revision(&history)?.map(|revision| revision.to_string());
					let mut args = vec![
						"get",
						"values",
						release,
						"--namespace",
						node_ns,
						"-o",
						"json",
					];
					if let Some(revision) = &revision {
						args.extend(["--revision", revision.as_str()]);
					}
					let text = tool_output("helm", &kube.helm(&args), None).await?;
					serde_json::from_str(&text).context("helm get values printed no JSON")
				},
			)
			.await?
		};
		check_scale(self.min_scale, self.max_scale, &previous)?;
		let port = probe_port(self.port, &previous["readinessProbe"]);
		let ready_delay = probe_delay(self.ready_delay, &previous["readinessProbe"]);

		// This deploy's settings; the image is filled in once built.
		let secret_names: Vec<(String, String)> = secrets
			.iter()
			.map(|(_, name)| Ok((secret::object_name(name)?, name.clone())))
			.collect::<Result<_>>()?;
		let mut settings = NodeSettings {
			repository: String::new(),
			digest: String::new(),
			engine_namespace: engine_ns.to_owned(),
			namespace: namespace.clone(),
			pool: self.pool.clone(),
			env,
			secrets,
			previous_env: previous["env"].clone(),
			cpu: self.cpu.clone(),
			memory: self.memory.clone(),
			min_scale: self.min_scale,
			max_scale: self.max_scale,
			port,
			ready_delay,
		};

		// Every secret the nodes will read must exist, or their pods never start.
		let env_list = serde_json::Value::Array(combined_env(&settings)?);
		let token = progress::step(
			"Checking the pool's secrets and node token",
			"Checked the pool's secrets and node token",
			async {
		// Looked up side by side, as each kubectl call takes a second or so.
		let objects = secret_objects(&env_list);
		let kube = &kube;
		let found = futures_util::future::try_join_all(objects.iter().map(|object| async move {
			tool_output(
				"kubectl",
				&kube.kubectl(&[
					"get",
					"secret",
					object,
					"--namespace",
					node_ns,
					"--ignore-not-found",
					"-o",
					"name",
				]),
				None,
			)
			.await
		}))
		.await?;
		for (object, exists) in objects.into_iter().zip(found) {
			if exists.trim().is_empty() {
				let name = secret_names
					.iter()
					.find(|(known, _)| *known == object)
					.map_or_else(|| secret::name_of_object(&object), |(_, name)| name.clone());
				bail!(
					"secret {name} does not exist; set it first with: rivet byoc secret set {name}{}",
					target.flag
				);
			}
		}

		// The token apply put in the actor node namespace. It never leaves kubectl's stdout.
		let token = tool_output(
			"kubectl",
			&kube.kubectl(&[
				"get",
				"secret",
				NODE_TOKEN_SECRET,
				"--namespace",
				node_ns,
				"--ignore-not-found",
				"-o",
				r#"go-template={{if .data.token}}{{.data.token | base64decode}}{{end}}"#,
			]),
			None,
		)
		.await?;
		let token = token.trim().to_owned();
		if token.is_empty() {
			bail!(
				"the cluster has no Actor node token yet ({NODE_TOKEN_SECRET} in {node_ns}); run rivet byoc setup{}, which creates it",
				doctor::setup_flag(&target.flag, Some(&info.cluster))
			);
		}
		Ok(token)
			},
		)
		.await?;

		// Say what replacing the last deploy's lists drops, and ask before changing anything.
		let notice = removal_notice(&settings);
		for line in &notice {
			eprintln!("{line}");
		}
		if let Some(question) = removal_question(&notice, self.yes)
			&& !crate::terminal::confirm(question, "deploy")?
		{
			eprintln!("Not deployed.");
			return Ok(());
		}

		// The control plane must answer before anything is built. The pool itself is created only
		// after the build, so a failed or stopped build leaves nothing behind.
		let not_reachable = || {
			format!(
				"the control plane is not reachable. Rivet installs it within a few minutes of the cluster being created; check it with: rivet byoc doctor{}",
				target.flag
			)
		};
		let not_answering = || {
			format!(
				"the control plane did not answer; check it with: rivet byoc doctor{}",
				target.flag
			)
		};
		progress::step(
			"Reaching the control plane",
			"Reached the control plane",
			async {
				let api = EngineApi::open(&kube, engine_ns)
					.await
					.with_context(not_reachable)?;
				pool_exists(&api, &token, &namespace, &self.pool)
					.await
					.map_err(|error| unless_refused(error, not_answering()))
			},
		)
		.await?;
		if first {
			eprintln!("{}", new_pool_line(&self.pool, &namespace));
		}

		// The image: build and push, or the one given, always by digest. The cluster's registry
		// login lives in a private Docker config, deleted once the image is pushed or looked up;
		// the user's own registry uses their normal Docker config.
		let (repository, digest) = match (&push_to, &self.image) {
			(Some((repository, tag, signed_in)), _) => {
				let _login = if *signed_in {
					let cluster = found.as_ref().context("a kit's cluster")?;
					Some(registry_login(cluster, repository).await?)
				} else {
					None
				};
				let pushed = self
					.build_and_push(repository, tag, &info.architecture, !signed_in)
					.await?;
				// Recorded for `--registry` too, as CI deploys pass it: the cluster pulled the image
				// for this deploy, so the dashboard can deploy it again.
				write_build_config_map(
					&kube,
					&info.operator_namespace,
					release,
					&pushed.0,
					&pushed.1,
					tag,
					crate::util::git_short_sha(),
				)
				.await;
				pushed
			}
			(None, Some(image)) => {
				// An image in the cluster's own registry is looked up with the cluster's login.
				let app_repository = found
					.as_ref()
					.and_then(|cluster| cluster.app_repository.as_deref());
				let own = found.as_ref().and_then(|cluster| {
					let app_repository = app_repository?;
					(registry_host(app_repository) == registry_host(image))
						.then_some((cluster, app_repository))
				});
				let _login = match own {
					Some((cluster, app_repository)) => {
						Some(registry_login(cluster, app_repository).await?)
					}
					None => None,
				};
				let resolved = resolve_image(image, &info.architecture).await?;
				// An image in the app registry is a build the dashboard can deploy too. It was not
				// built from this checkout, so it records no commit; a build Rivet already knows
				// keeps what it first recorded.
				if app_repository == Some(resolved.0.as_str()) {
					write_build_config_map(
						&kube,
						&info.operator_namespace,
						release,
						&resolved.0,
						&resolved.1,
						&image_build_tag(image, &resolved.1),
						None,
					)
					.await;
				}
				resolved
			}
			(None, None) => bail!("no image to deploy"),
		};
		settings.repository = repository;
		settings.digest = digest.clone();

		// From here until the actor nodes are installed, the first Ctrl+C lets the step finish.
		DEPLOY_CHANGING.store(true, Ordering::SeqCst);
		let api = EngineApi::open(&kube, engine_ns)
			.await
			.with_context(not_reachable)?;
		let created_pool = ensure_pool(&api, &token, &namespace, &self.pool)
			.await
			.map_err(|error| unless_refused(error, not_answering()))?;
		if created_pool && !first {
			eprintln!("Created node pool {} in namespace {namespace}.", self.pool);
		}
		drop(api);

		// A node version above the running one, so the Engine moves new actors to the new actor
		// nodes and drains the old ones. Only a missing Deployment is a first deploy.
		let running = tool_output(
			"kubectl",
			&kube.kubectl(&running_deployment_args(release, node_ns)),
			None,
		)
		.await
		.with_context(|| format!("read the node version of pool {}", self.pool))?;
		let current = if running.trim().is_empty() {
			1
		} else {
			let deployment: serde_json::Value =
				serde_json::from_str(&running).context("kubectl get deployment printed no JSON")?;
			match deployment_node_version(&deployment) {
				Some(Ok(current)) => current,
				Some(Err(value)) => {
					eprintln!(
						"Warning: RIVET_NODE_VERSION of pool {} is {value}, not an integer; counting from 1.",
						self.pool
					);
					1
				}
				None => 1,
			}
		};
		let now = u64::try_from(chrono::Utc::now().timestamp()).unwrap_or_default();
		let node_version = next_node_version(current, now);

		// The release, keeping what earlier deploys set for flags left out.
		let mut values = merge_values(previous, node_values(&settings)?);
		// A string: Helm reads a JSON number as a float, which renders as 1.765012345e+09.
		values["rivet"]["nodeVersion"] = node_version.to_string().into();
		let mut file = tempfile::Builder::new().suffix(".json").tempfile()?;
		std::io::Write::write_all(&mut file, values.to_string().as_bytes())?;
		let values_path = file.path().display().to_string();
		let mut chart = tempfile::Builder::new().suffix(".tgz").tempfile()?;
		std::io::Write::write_all(&mut chart, &info.chart)?;
		let chart_path = chart.path().display().to_string();
		eprintln!(
			"Installing the Actor nodes. Leave this running until it finishes; stopping it part way can block later deploys of this pool."
		);
		let installed = tool_output(
			"helm",
			&kube.helm(&[
				"upgrade",
				"--install",
				release,
				&chart_path,
				"--namespace",
				node_ns,
				"--reset-values",
				"-f",
				&values_path,
			]),
			None,
		)
		.await;
		drop(file);
		drop(chart);
		if let Err(error) = installed {
			let reason = explain_chart_refusal(&format!("{error:#}"));
			// A pool this deploy created has no nodes, so remove it rather than leave an empty
			// pool behind. An existing pool keeps its nodes and settings.
			if created_pool {
				let removed = match EngineApi::open(&kube, engine_ns).await {
					Ok(api) => delete_pool(&api, &token, &namespace, &self.pool).await,
					Err(error) => Err(error),
				};
				if removed.is_err() {
					eprintln!(
						"Node pool {} in namespace {namespace} was left in the control plane without nodes.",
						self.pool
					);
				}
			}
			// A refused first deploy leaves a failed release with nothing running; remove it so
			// the pool does not show up anywhere. A refused redeploy keeps the running nodes.
			if first {
				let uninstalled = tool_output(
					"helm",
					&kube.helm(&["uninstall", release, "--namespace", node_ns]),
					None,
				)
				.await;
				if uninstalled.is_err() {
					eprintln!("The refused {pool_named} could not be cleaned up.");
				}
			}
			DEPLOY_CHANGING.store(false, Ordering::SeqCst);
			bail!("the cluster did not accept the Actor nodes: {reason}");
		}
		DEPLOY_INSTALLED.store(true, Ordering::SeqCst);
		DEPLOY_CHANGING.store(false, Ordering::SeqCst);
		if DEPLOY_STOPPING.load(Ordering::SeqCst) {
			bail!("{}", deploy_stopped_after_install(&target.flag));
		}

		// Ready pods have registered with the Engine.
		let deployment = format!("deployment/{release}");
		eprintln!("Waiting for Actor nodes to be ready…");
		let mut rollout = tools::command("kubectl").await?;
		rollout
			.args(kube.kubectl(&[
				"rollout",
				"status",
				&deployment,
				"--namespace",
				node_ns,
				"--timeout=10m",
			]))
			.env_remove(INSTALL_CODE)
			.kill_on_drop(true);
		let rolled_out = stream_tool("kubectl", &mut rollout, dim_tool_output());
		tokio::pin!(rolled_out);
		// The cluster says within a minute when it cannot download the image, and the new Actor
		// nodes show a crash or a missing secret soon after they start; stop then, with doctor's
		// reason, rather than wait out the rollout.
		// The first check waits a full interval, so the new ReplicaSet exists before pods are judged.
		let mut check = tokio::time::interval_at(
			tokio::time::Instant::now() + Duration::from_secs(15),
			Duration::from_secs(15),
		);
		check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
		let app_repository = found
			.as_ref()
			.and_then(|found| found.app_repository.as_deref());
		let selector = format!(
			"rivet.dev/namespace={namespace},rivet.dev/pool={}",
			self.pool
		);
		let pod_args = [
			"get",
			"pods",
			"--namespace",
			node_ns,
			"--selector",
			selector.as_str(),
			"-o",
			"json",
		];
		let mut replicaset_args = pod_args;
		replicaset_args[1] = "replicasets";
		let template_hash = || async {
			tool_output("kubectl", &kube.kubectl(&replicaset_args), None)
				.await
				.ok()
				.and_then(|sets| current_template_hash(&sets))
		};
		let rolled_out = loop {
			tokio::select! {
				result = &mut rolled_out => break result,
				_ = check.tick() => {
					let Ok(pods) = tool_output("kubectl", &kube.kubectl(&pod_args), None).await
					else {
						continue;
					};
					let hash = template_hash().await;
					if let Some(problem) =
						image_pull_problem(&pods, &digest, app_repository, &target.flag)
					{
						bail!("the Actor nodes cannot start: {problem}");
					}
					let now = chrono::Utc::now();
					if let Some(finding) =
						rollout_problem(&pods, hash.as_deref(), now, &target.flag, app_repository)
					{
						let logs = match &finding.logs {
							Some(source) => last_log_lines(&kube, node_ns, source).await,
							None => None,
						};
						bail!(
							"{}",
							rollout_problem_message(&finding, logs.as_deref(), &target.flag)
						);
					}
					if let Ok(events) = tool_output(
						"kubectl",
						&kube.kubectl(&["get", "events", "--namespace", node_ns, "-o", "json"]),
						None,
					)
					.await
						&& let Some((pod, failure)) =
							failing_health(
								&pods,
								&events,
								hash.as_deref(),
								&digest,
								ready_delay,
								now,
							)
						&& let Some(message) = failing_health_message(
							&pod,
							&failure,
							port,
							node_ns,
							crate::util::stderr_color_enabled(),
						) {
						bail!("{message}");
					}
				}
			}
		};
		if !rolled_out.is_ok_and(|streamed| streamed.status.success()) {
			let pods = tool_output("kubectl", &kube.kubectl(&pod_args), None)
				.await
				.unwrap_or_default();
			let hash = template_hash().await;
			if running_but_unready(&pods, hash.as_deref(), &digest) {
				bail!("{}", not_ready_message(port, &target.flag));
			}
			bail!(
				"the Actor nodes did not become ready; run rivet byoc doctor{} to see why",
				target.flag
			);
		}
		let ready = tool_output(
			"kubectl",
			&kube.kubectl(&[
				"get",
				&deployment,
				"--namespace",
				node_ns,
				"-o",
				"jsonpath={.status.readyReplicas}",
			]),
			None,
		)
		.await?;
		let ready = match ready.trim() {
			"" => "0",
			count => count,
		};
		eprintln!(
			"{}",
			deployed_line(&namespace, &self.pool, &digest, ready, &target.flag)
		);
		Ok(())
	}

	/// Checks what a build needs before anything changes: the Dockerfile, a `--registry` without a
	/// tag, and a running Docker.
	async fn check_build(&self, repository: &str) -> Result<()> {
		if !self.dockerfile.exists() {
			bail!(
				"Dockerfile not found: {}; pass --dockerfile <path>, or --image to deploy an image already pushed",
				self.dockerfile.display()
			);
		}
		if repository_of(repository) != repository || repository.contains('@') {
			bail!(
				"--registry {repository} must be a repository without a tag or digest; pass the tag with --tag"
			);
		}
		tool_output("docker", &["info", "--format", "{{.ServerVersion}}"], None)
			.await
			.map_err(|error| {
				if error.to_string().contains("not installed") {
					error
				} else {
					error.context(
						"Docker is not running or cannot be reached; start Docker and deploy again",
					)
				}
			})?;
		Ok(())
	}

	/// Repairs a pool whose earlier deploy was stopped part way, from its `helm status -o json`,
	/// and returns whether this deploy is now its first.
	async fn repair_stopped_deploy(
		&self,
		kube: &Kube,
		node_ns: &str,
		release: &str,
		status: &str,
		flag: &str,
	) -> Result<bool> {
		let (namespace, pool) = (self.namespace.as_str(), self.pool.as_str());
		let named = nodes::pool_named(namespace, pool);
		match release_state(status, chrono::Utc::now())? {
			ReleaseState::Settled => Ok(false),
			ReleaseState::Busy(minutes) => bail!(
				"another deploy of {named} started {minutes} min ago and has not finished. Wait for it and deploy again; if it was stopped part way, deploy again in a few minutes and rivet repairs the pool"
			),
			ReleaseState::StoppedInstall => {
				// Nothing ever ran, so removing what the stopped deploy left loses nothing.
				eprintln!(
					"An earlier first deploy of {named} was stopped part way; removing what it left."
				);
				tool_output(
					"helm",
					&kube.helm(&["uninstall", release, "--namespace", node_ns]),
					None,
				)
				.await
				.with_context(|| stuck_pool_message(namespace, pool, flag))?;
				Ok(true)
			}
			ReleaseState::StoppedUpgrade => {
				let history = tool_output(
					"helm",
					&kube.helm(&[
						"history",
						release,
						"--namespace",
						node_ns,
						"--max",
						"20",
						"-o",
						"json",
					]),
					None,
				)
				.await?;
				let Some(revision) = last_deployed_revision(&history)? else {
					bail!("{}", stuck_pool_message(namespace, pool, flag));
				};
				eprintln!(
					"An earlier deploy of {named} was stopped part way; returning the pool to its last working deploy first."
				);
				let revision = revision.to_string();
				tool_output(
					"helm",
					&kube.helm(&["rollback", release, &revision, "--namespace", node_ns]),
					None,
				)
				.await
				.with_context(|| stuck_pool_message(namespace, pool, flag))?;
				Ok(false)
			}
		}
	}

	/// Builds the Dockerfile for the cluster's architecture and pushes it, returning the pushed
	/// repository and digest.
	async fn build_and_push(
		&self,
		registry: &str,
		tag: &str,
		architecture: &str,
		users_registry: bool,
	) -> Result<(String, String)> {
		let platform = format!("linux/{architecture}");
		let reference = format!("{registry}:{tag}");
		let metadata = tempfile::Builder::new().suffix(".json").tempfile()?;
		let metadata_path = metadata.path().display().to_string();
		let dockerfile = self.dockerfile.display().to_string();
		let context = self.build_context.display().to_string();
		let built = tool(
			"docker",
			&[
				"buildx",
				"build",
				"--platform",
				&platform,
				"--push",
				"--metadata-file",
				&metadata_path,
				"-f",
				&dockerfile,
				"-t",
				&reference,
				&context,
			],
		)
		.await;
		if built.is_err() {
			let host = registry_host(registry);
			if users_registry {
				bail!(
					"building or pushing the image failed; the docker output above says why. If {host} refused the push, sign in with: docker login {host}"
				);
			}
			bail!("building or pushing the image failed; the docker output above says why");
		}
		let written: serde_json::Value =
			serde_json::from_str(&std::fs::read_to_string(metadata.path())?)
				.context("docker buildx wrote no metadata")?;
		let digest = written
			.get("containerimage.digest")
			.and_then(serde_json::Value::as_str)
			.context("docker buildx reported no pushed digest")?;
		Ok((registry.to_owned(), digest.to_owned()))
	}
}

/// The Linux architectures an image index lists, or `None` for a single-platform manifest.
pub fn index_architectures(manifest: &serde_json::Value) -> Option<Vec<String>> {
	let entries = manifest.get("manifests")?.as_array()?;
	let architectures = entries
		.iter()
		.filter(|entry| {
			entry
				.pointer("/platform/os")
				.and_then(serde_json::Value::as_str)
				== Some("linux")
		})
		.filter_map(|entry| {
			entry
				.pointer("/platform/architecture")
				.and_then(serde_json::Value::as_str)
		})
		.map(str::to_owned)
		.collect();
	Some(architectures)
}

/// Why `--image` could not be looked up in its registry, from the error `docker buildx imagetools`
/// gave.
pub fn image_lookup_error(image: &str, error: &str) -> String {
	let lower = error.to_ascii_lowercase();
	if lower.contains("not found") || lower.contains("manifest unknown") {
		return format!(
			"the image {image} does not exist; check its name and tag or digest, or deploy without --image to build your app"
		);
	}
	let denied = ["unauthorized", "denied", "forbidden", "401", "403"];
	if denied.iter().any(|needle| lower.contains(needle)) {
		let host = registry_host(image);
		return format!(
			"could not read the image {image}; sign Docker in to its registry with: docker login {host}"
		);
	}
	format!("could not look up the image {image}: {error}")
}

/// The repository and digest of `--image`, checking with the local Docker credentials that it
/// exists and runs on the cluster's `architecture`. A tag is looked up for its digest.
async fn resolve_image(image: &str, architecture: &str) -> Result<(String, String)> {
	let by_digest = split_digest_reference(image);
	if by_digest.is_none() && image.contains('@') {
		bail!("--image {image} is not repository@sha256:<64 hex digits>");
	}
	let manifest = tool_output(
		"docker",
		&[
			"buildx",
			"imagetools",
			"inspect",
			image,
			"--format",
			"{{json .Manifest}}",
		],
		None,
	)
	.await
	.map_err(|error| anyhow::anyhow!("{}", image_lookup_error(image, &format!("{error:#}"))))?;
	let manifest: serde_json::Value =
		serde_json::from_str(&manifest).context("docker buildx printed no manifest")?;
	let (repository, digest) = match by_digest {
		Some((repository, digest)) => (repository, digest),
		None => {
			let digest = manifest
				.get("digest")
				.and_then(serde_json::Value::as_str)
				.with_context(|| format!("{image} has no digest"))?;
			(repository_of(image), digest)
		}
	};

	// A single-platform manifest names its architecture in its image config.
	let architectures = match index_architectures(&manifest) {
		Some(architectures) => architectures,
		None => {
			let config = tool_output(
				"docker",
				&[
					"buildx",
					"imagetools",
					"inspect",
					image,
					"--format",
					"{{json .Image}}",
				],
				None,
			)
			.await
			.with_context(|| format!("read the image config of {image}"))?;
			let config: serde_json::Value =
				serde_json::from_str(&config).context("docker buildx printed no image config")?;
			config
				.get("architecture")
				.and_then(serde_json::Value::as_str)
				.map(|architecture| vec![architecture.to_owned()])
				.unwrap_or_default()
		}
	};
	if !architectures
		.iter()
		.any(|candidate| candidate == architecture)
	{
		bail!(
			"{image} has no linux/{architecture} image, which the cluster's machines run (it has: {}). Build it with --platform linux/{architecture}, or use --registry",
			architectures.join(", ")
		);
	}
	Ok((repository.to_owned(), digest.to_owned()))
}
