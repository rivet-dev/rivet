//! `rivet byoc`: install and run a BYOC cluster from an extracted BYOC kit, and deploy actor nodes
//! to it. Every subcommand wraps what the kit's `docs/MANUAL_DEPLOYMENT.md` does by hand with
//! Terraform, Helm and kubectl.

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use tokio::io::AsyncReadExt;

use crate::terminal::is_interactive;

mod approval;
mod cluster;
mod doctor;
mod kits;
mod nodes;
mod secret;
mod tunnel;
mod update;
mod wizard;

use cluster::Kube;

/// The install code variable the kit's Terraform reads on the first apply.
const INSTALL_CODE: &str = "RIVET_BYOC_INSTALL_CODE";

/// Set to 1 in Terraform's environment, with the install code, when apply replaces the cluster
/// token: the kit's token helper then overwrites the token Secrets instead of keeping them.
const REPLACE_TOKEN: &str = "RIVET_BYOC_REPLACE_TOKEN";

#[derive(Parser)]
pub struct Opts {
	#[command(subcommand)]
	command: Commands,
}

#[derive(Subcommand)]
enum Commands {
	/// Create or update the cluster with the kit's Terraform (`terraform init` and `apply`).
	Apply(ApplyOpts),
	/// Bring a newer kit into the kit folder, keeping the cluster's settings and state. Run
	/// `apply` afterwards.
	Update(update::UpdateOpts),
	/// Enterprise edition: review and approve the commands Rivet sends to your operator.
	#[command(subcommand)]
	Ee(EeCommands),
	/// Build and roll out your RivetKit app as a pool of actor nodes in the cluster of a BYOC kit.
	/// Same as `rivet byoc nodes deploy`.
	Deploy(DeployOpts),
	/// Check a BYOC kit's cluster: the Engine, the operator and the actor nodes, with what to do
	/// about each problem found. Only reads.
	Doctor(doctor::DoctorOpts),
	/// Set, list or delete the secrets your app reads, given to it with `rivet byoc deploy
	/// --secret`. Values are never shown.
	Secret(secret::SecretOpts),
	/// Deploy, list or delete the node pools of actor nodes in the cluster.
	Nodes(nodes::NodesOpts),
	/// Reach the cluster's Engine from this machine at a local address, signed in with the
	/// cluster's admin token. Stays open until Ctrl+C.
	Tunnel(tunnel::TunnelOpts),
}

#[derive(Subcommand)]
enum EeCommands {
	/// List the commands Rivet sent to the enterprise operator, waiting or done.
	#[command(visible_alias = "cmds")]
	Commands(CommandsOpts),
	/// Approve a command waiting for approval, so the enterprise operator runs it.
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

	fn root(self) -> &'static str {
		match self {
			Cloud::Aws => "terraform/byoc-aws",
			Cloud::Gcp => "terraform/byoc-gcp",
		}
	}
}

#[derive(Parser)]
pub struct ApplyOpts {
	/// The cloud the cluster runs in. Asked for when the kit has not been applied yet.
	#[arg(long, value_enum)]
	cloud: Option<Cloud>,
	/// The path to the BYOC kit folder. Defaults to the kit you are in, then the one
	/// .rivet/project.json remembers.
	#[arg(long, conflicts_with = "cluster")]
	kit: Option<PathBuf>,
	/// The cluster by name, when .rivet/project.json remembers several.
	#[arg(long)]
	cluster: Option<String>,
	/// Apply without asking, even when the changes delete the cluster or its data. Apply asks only
	/// then; without a terminal it stops instead unless this is given.
	#[arg(long)]
	auto_approve: bool,
	/// First apply only: the AWS account id or Google Cloud project id. Defaults to your login's.
	#[arg(long)]
	account: Option<String>,
	/// First apply only: the region the cluster runs in.
	#[arg(long)]
	region: Option<String>,
	/// First apply only: reach Rivet over HTTPS at this hostname, which you add DNS records for.
	#[arg(long, value_name = "HOSTNAME")]
	public: Option<String>,
	/// First apply only: reach Rivet only from inside your cloud network.
	#[arg(long)]
	private: bool,
	/// First apply only: the Rivet Cloud API to install against, for a Rivet test environment
	/// such as https://cloud-api.staging.rivet.dev. Saved in the kit. Defaults to production.
	#[arg(long, value_name = "URL")]
	cloud_api: Option<String>,
}

#[derive(Parser)]
pub struct CommandsOpts {
	#[command(flatten)]
	target: kits::ClusterArgs,
	/// The operator's namespace, when it is not the default `rivet-operator`.
	#[arg(long, default_value = "rivet-operator")]
	namespace: String,
}

#[derive(Parser)]
pub struct ApproveOpts {
	#[command(flatten)]
	target: kits::ClusterArgs,
	/// The command's number, as `rivet byoc ee commands` lists it, such as `3` or `command-3`.
	command: String,
	/// Approve without asking to confirm, after reviewing the command with `rivet byoc ee commands`.
	#[arg(long)]
	yes: bool,
	/// The operator's namespace, when it is not the default `rivet-operator`.
	#[arg(long, default_value = "rivet-operator")]
	namespace: String,
}

impl Opts {
	pub async fn execute(self) -> Result<()> {
		match self.command {
			Commands::Apply(opts) => opts.execute().await,
			Commands::Update(opts) => opts.execute().await,
			Commands::Ee(EeCommands::Commands(opts)) => opts.execute().await,
			Commands::Ee(EeCommands::Approve(opts)) => opts.execute().await,
			Commands::Deploy(opts) => opts.execute().await,
			Commands::Doctor(opts) => opts.execute().await,
			Commands::Secret(opts) => opts.execute().await,
			Commands::Nodes(opts) => opts.execute().await,
			Commands::Tunnel(opts) => opts.execute().await,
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

/// Runs a tool the kit's docs use, failing with what to install when it is missing.
async fn tool(program: &str, args: &[&str]) -> Result<()> {
	let status = tokio::process::Command::new(program)
		.args(args)
		.env_remove(INSTALL_CODE)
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

/// After an apply, `helm upgrade`s the installed Engine and operator charts, every time, so a
/// template change reaches the cluster even when the kit's chart version was not bumped. An
/// upgrade that changes nothing restarts nothing. It says what changed only for a newer chart or
/// other values than the values files apply wrote. The charts keep the images Rivet set.
async fn upgrade_charts(kit: &Path, root: &Path, cloud: Cloud) -> Result<()> {
	if cluster::read_identity(root)?.is_none() {
		return Ok(());
	}
	let found = cluster::load(kit, Some(cloud))?;
	let kube = Kube::open(&found).await?;
	let targets = read_chart_targets(root)?;
	let releases = [
		("rivet-engine", targets.engine_namespace.as_str()),
		("rivet-operator", targets.operator_namespace.as_str()),
	];
	for (upgrade, (release, namespace)) in
		helm_upgrades(kit, root, &targets).into_iter().zip(releases)
	{
		let list = tool_output(
			"helm",
			&kube.helm(&["list", "--namespace", namespace, "-o", "json"]),
			None,
		)
		.await?;
		let chart_dir = kit.join("charts").join(release);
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
		let newer = chart_is_newer(&wanted, &installed);
		let settings_changed = values_differ(&values_yaml, &installed_values, &set)?;
		let args: Vec<&str> = upgrade.iter().map(String::as_str).collect();
		// Helm's output (its summary, the chart's notes for people running Helm themselves, and
		// cluster warnings) is shown only when the upgrade fails, followed by the refusal in
		// plain words.
		let mut helm = tokio::process::Command::new("helm");
		helm.args(kube.helm(&args))
			.env_remove(INSTALL_CODE)
			.stdin(Stdio::null());
		// A Ctrl-C does not stop Helm part way through an upgrade.
		shield_from_ctrl_c(&mut helm);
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
		if newer || settings_changed {
			eprintln!(
				"{}",
				chart_updated(
					release,
					newer.then_some((installed.as_str(), wanted.as_str()))
				)
			);
		}
	}
	Ok(())
}

/// What apply says after upgrading `release`: from one chart version to another when `versions`
/// is set, or for changed values (the user's settings or the kit's) with the same chart.
pub fn chart_updated(release: &str, versions: Option<(&str, &str)>) -> String {
	match versions {
		Some((from, to)) => {
			format!("Updated {release} from chart {from} to {to}. It keeps the image Rivet set.")
		}
		None => format!("Updated {release}'s settings. It keeps the image Rivet set."),
	}
}

/// The error apply shows when the cluster refuses an Engine or operator chart upgrade.
pub fn chart_upgrade_failure(release: &str, error: &str) -> String {
	let part = match release {
		"rivet-engine" => "the Engine",
		"rivet-operator" => "the operator",
		other => other,
	};
	format!(
		"the cluster did not accept the update to {part}: {}. Nothing else changed; run rivet byoc apply again, or run rivet byoc doctor to see why",
		explain_chart_refusal(error)
	)
}

/// The `helm upgrade` commands of the docs' Upgrades step, from the kit at `kit` and its root.
pub fn helm_upgrades(kit: &Path, root: &Path, targets: &ChartTargets) -> Vec<Vec<String>> {
	let path = |relative: &str| kit.join(relative).display().to_string();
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
		let target = self.target.resolve()?;
		let (kube, _, _) = reach_cluster(&target).await?;
		let output = tool_output(
			"kubectl",
			&kube.kubectl(&[
				"get",
				"rivetcommands",
				"--namespace",
				&self.namespace,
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
		let target = self.target.resolve()?;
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
				&self.namespace,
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
			let confirmed = inquire::Confirm::new(&format!(
				"Approve command {idx}? It runs right away and cannot be undone."
			))
			.with_default(false)
			.prompt()
			.context("confirm the approval")?;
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
				&self.namespace,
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

/// The Terraform root of `cloud` in the kit at `kit`, refusing a directory that is not a BYOC kit.
pub fn terraform_root(kit: &Path, cloud: Cloud) -> Result<PathBuf> {
	if !kit.join("release.json").is_file() || !kit.join("charts/rivet-operator").is_dir() {
		bail!(
			"{} is not an extracted BYOC kit (no release.json and charts/rivet-operator); run this from the kit's directory or pass --kit",
			kit.display()
		);
	}
	let root = kit.join(cloud.root());
	if !root.join("main.tf").is_file() {
		bail!("the kit has no {}", cloud.root());
	}
	Ok(root)
}

/// The DNS records to add for public access, from a `deployment` output's `dns_records`, as lines
/// of type, name and value (one line per value), or `None` when there are none (private access).
pub fn dns_records_text(deployment: &serde_json::Value) -> Option<String> {
	let records = deployment.get("dns_records")?.as_array()?;
	let mut text = String::from("\nAdd these DNS records at your DNS provider:\n");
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
	let mut text = String::from(
		"\nAdd these DNS records at your DNS provider now, and keep them: the certificate for HTTPS needs them.\n",
	);
	text.push_str(&records_table(event.get("records")?.as_array()?)?);
	text.push_str(
		"The apply waits until they validate, up to 75 minutes, then goes on by itself.\n",
	);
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

/// Asks Rivet, at the root's `cloud_api_url`, which cluster `code` is for.
async fn describe_code(root: &Path, code: &str) -> Result<cluster::Identity> {
	let cloud_api_url = cloud_api_url(root)?;
	cluster::describe_install_code(&cloud_api_url, code).await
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
	"https://byoc-otel.staging.rivet.dev",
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
		bail!("--cloud-api takes an https:// origin such as https://cloud-api.staging.rivet.dev");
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

/// Fails unless `identity` is the cluster `rivet_cluster` names.
fn check_cluster(identity: &cluster::Identity, rivet_cluster: &str) -> Result<()> {
	if identity.cluster != rivet_cluster {
		bail!(
			"the install code is for cluster {}, but terraform.tfvars.json has rivet_cluster {rivet_cluster}; use that cluster's install code or fix rivet_cluster",
			identity.cluster
		);
	}
	Ok(())
}

/// The cloud of an apply without `--cloud`: the kit's only root whose settings are filled in, else
/// asked for.
fn apply_cloud(kit: &Path, interactive: bool) -> Result<Cloud> {
	let mut set_up = Vec::new();
	for cloud in [Cloud::Aws, Cloud::Gcp] {
		let root = terraform_root(kit, cloud)?;
		if root.join("terraform.tfvars.json").is_file()
			&& !wizard::needs_setup(&read_tfvars(&root)?)
		{
			set_up.push(cloud);
		}
	}
	match set_up.as_slice() {
		[only] => Ok(*only),
		[] if interactive => wizard::ask_cloud(),
		[] => bail!("pass --cloud aws or --cloud gcp"),
		_ => bail!("the kit has settings for both clouds; pass --cloud"),
	}
}

/// The install code for this apply: `RIVET_BYOC_INSTALL_CODE`, else, when `ask` is set, asked
/// for on a terminal. Only an apply that has not created the cluster yet asks.
async fn install_code(ask: bool) -> Result<Option<String>> {
	if let Ok(code) = std::env::var(INSTALL_CODE) {
		let code = code.trim().to_owned();
		return Ok((!code.is_empty()).then_some(code));
	}
	if !ask || !is_interactive() {
		return Ok(None);
	}
	// Masked rather than hidden, so a paste visibly lands; the code itself is never echoed.
	let code = inquire::Password::new("Install code (create one in the Rivet dashboard):")
		.with_display_mode(inquire::PasswordDisplayMode::Masked)
		.without_confirmation()
		.with_help_message("On your cluster's page, click Create install code.")
		.prompt()
		.context("read the install code")?;
	let code = code.trim().to_owned();
	Ok((!code.is_empty()).then_some(code))
}

/// What apply fails with when a first apply has no install code.
const NO_INSTALL_CODE: &str = "the cluster has not been created yet: create an install code on its page in the Rivet dashboard and paste it, or set RIVET_BYOC_INSTALL_CODE";

/// An install code a new cluster's apply asked for and Rivet checked before any other question.
struct EarlyCode {
	code: String,
	cloud_api_url: String,
	identity: cluster::Identity,
}

/// The Cloud API that checks a new cluster's install code before the cloud may be known:
/// `--cloud-api`, else the known cloud's root, else the first of the kit's roots that names a
/// Cloud API other than production, else production.
fn first_cloud_api_url(kit: &Path, cloud: Option<Cloud>, flag: Option<&str>) -> Result<String> {
	if let Some(url) = flag {
		return cloud_api_origin(url);
	}
	let clouds = match cloud {
		Some(cloud) => vec![cloud],
		None => vec![Cloud::Aws, Cloud::Gcp],
	};
	for cloud in clouds {
		let root = kit.join(cloud.root());
		if !root.is_dir() {
			continue;
		}
		let url = cloud_api_url(&root)?;
		if url.trim_end_matches('/') != crate::DEFAULT_CLOUD_API.trim_end_matches('/') {
			return Ok(url);
		}
	}
	Ok(crate::DEFAULT_CLOUD_API.to_owned())
}

/// Runs `terraform -chdir=<root> <args>`, with the install code in its environment when given.
/// `args` starts with the subcommand. Its output is shown as [`stream_tool`] shows it.
pub async fn terraform(root: &Path, args: &[&str], code: Option<&str>) -> Result<()> {
	let streamed = run_terraform(root, args, code, false).await?;
	if !streamed.status.success() {
		bail!(
			"terraform {} failed ({})",
			args.first().unwrap_or(&""),
			streamed.status
		);
	}
	Ok(())
}

/// Runs `terraform -chdir=<root> apply <args>` like [`terraform_changes`].
pub async fn terraform_apply(
	root: &Path,
	args: &[&str],
	code: Option<&str>,
	replace_token: bool,
) -> Result<()> {
	let mut apply = vec!["apply"];
	apply.extend_from_slice(args);
	terraform_changes(root, &apply, code, replace_token).await
}

/// Runs Terraform's `plan` or `apply` like [`terraform`]. When render.py refused the chart
/// values, it fails with that reason in plain words after Terraform's own error.
async fn terraform_changes(
	root: &Path,
	args: &[&str],
	code: Option<&str>,
	replace_token: bool,
) -> Result<()> {
	let streamed = run_terraform(root, args, code, replace_token).await?;
	if streamed.status.success() {
		return Ok(());
	}

	let errors = String::from_utf8_lossy(&streamed.stderr);
	let output = String::from_utf8_lossy(&without_colors(&streamed.stdout)).into_owned();
	let planning_failed = output.contains(PLANNING_FAILED) || output.contains(PLANNED_BUT_FAILED);
	if let Some(message) = chart_values_refusal(&errors, planning_failed) {
		bail!("{message}");
	}
	if errors.contains(UNFINISHED_INSTALL_MARKER) {
		bail!("{UNFINISHED_INSTALL}");
	}
	bail!(
		"terraform {} failed ({})",
		args.first().unwrap_or(&""),
		streamed.status
	);
}

/// Runs Terraform through [`stream_tool`], without its own colors when the output is dimmed so
/// its color resets do not end the dimming. With `replace_token` and a code, the token helper
/// replaces the cluster token with the code's.
async fn run_terraform(
	root: &Path,
	args: &[&str],
	code: Option<&str>,
	replace_token: bool,
) -> Result<Streamed> {
	let dim = dim_tool_output();
	let mut command = tokio::process::Command::new("terraform");
	command.arg(format!("-chdir={}", root.display()));
	if let Some((subcommand, rest)) = args.split_first() {
		command.arg(subcommand);
		if dim {
			command.arg("-no-color");
		}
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
	let streamed = stream_tool_watching("terraform", &mut command, dim, true).await?;
	if INTERRUPTED.load(Ordering::SeqCst) {
		bail!("{STOPPED}");
	}
	Ok(streamed)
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
/// `rerun`, such as `rivet byoc apply --cluster prod`.
pub fn stopped_message(rerun: &str) -> String {
	format!("stopped part way. Run {rerun} again to continue")
}

/// What apply says when Terraform failed with `error`: how to continue, with `rerun`, such as
/// `rivet byoc apply --cluster prod`.
pub fn failed_message(error: &str, rerun: &str) -> String {
	format!(
		"{error}\n\nFix the problem reported above, then run {rerun} again; it continues from what was already created. The kit's docs/FAQ_AND_DEBUGGING.md lists common failures."
	)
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
/// names the cluster as [`kits::Resolved::flag`] does.
pub fn deploy_stopped_after_install(flag: &str) -> String {
	format!(
		"Stopped. The new deploy is installed and its actor nodes keep starting; check them with: rivet byoc nodes list{flag}"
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
					std::process::exit(130);
				}
				if !DEPLOY_STOPPING.swap(true, Ordering::SeqCst) {
					eprintln!("\n{DEPLOY_FINISHING_STEP}");
					continue;
				}
				interrupt_shielded_child();
				eprintln!("\n{DEPLOY_STOPPED_NOW}");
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

/// What apply says before the questions of a first apply.
pub const NEW_CLUSTER: &str = "New cluster detected! For more details on setting up your BYOC cluster, see https://rivet.dev/docs/deploy/byoc/quickstart";

/// Whether an apply has created the cluster in any of the kit's clouds.
fn kit_has_cluster(kit: &Path) -> bool {
	[Cloud::Aws, Cloud::Gcp].into_iter().any(|cloud| {
		std::fs::read_to_string(kit.join(cloud.root()).join(cluster::STATE_FILE))
			.is_ok_and(|state| cluster_created(&state))
	})
}

/// `text` in bold on a terminal that takes colors, else as is.
fn bold(text: &str) -> String {
	if crate::util::stderr_color_enabled() {
		format!("\x1b[1m{text}\x1b[0m")
	} else {
		text.to_owned()
	}
}

/// Whether tool output is shown dimmed: only on a terminal, and not with `NO_COLOR` set.
fn dim_tool_output() -> bool {
	crate::util::stderr_color_enabled() && std::io::stdout().is_terminal()
}

/// What a tool run by [`stream_tool`] wrote, kept to explain a failure.
pub struct Streamed {
	status: std::process::ExitStatus,
	stdout: Vec<u8>,
	stderr: Vec<u8>,
}

/// Runs `command`, the tool `program`, passing its output and error output on as they arrive,
/// dimmed when `dim` is set, so a prompt such as Terraform's approval shows before its line
/// ends. Stdin stays the user's, for that prompt.
async fn stream_tool(
	program: &str,
	command: &mut tokio::process::Command,
	dim: bool,
) -> Result<Streamed> {
	stream_tool_watching(program, command, dim, false).await
}

/// [`stream_tool`], also showing, undimmed, the DNS records for the AWS certificate as soon as
/// Terraform prints them when `certificates` is set.
async fn stream_tool_watching(
	program: &str,
	command: &mut tokio::process::Command,
	dim: bool,
	certificates: bool,
) -> Result<Streamed> {
	let mut child = command
		.stdout(Stdio::piped())
		.stderr(Stdio::piped())
		.spawn()
		.map_err(|error| match error.kind() {
			std::io::ErrorKind::NotFound if program == "terraform" => anyhow::anyhow!(
				"terraform is not installed or not on PATH; install Terraform 1.9 or later, below 2.0"
			),
			std::io::ErrorKind::NotFound => {
				anyhow::anyhow!("{program} is not installed or not on PATH")
			}
			_ => anyhow::Error::new(error).context(format!("run {program}")),
		})?;

	let stdout = child.stdout.take().context("tool stdout unavailable")?;
	let stderr = child.stderr.take().context("tool stderr unavailable")?;
	let (stdout, stderr) = tokio::try_join!(
		pass_on(stdout, std::io::stdout(), dim, certificates),
		pass_on(stderr, std::io::stderr(), dim, false),
	)?;
	let status = child.wait().await?;
	Ok(Streamed {
		status,
		stdout,
		stderr,
	})
}

/// Copies `from` to `to` as it arrives, dimmed when `dim` is set, and returns all of it. With
/// `certificates` set, the AWS certificate's DNS records follow undimmed once a line holds them.
async fn pass_on(
	mut from: impl tokio::io::AsyncRead + Unpin,
	mut to: impl Write,
	dim: bool,
	certificates: bool,
) -> Result<Vec<u8>> {
	let mut all = Vec::new();
	let mut line_start = 0;
	let mut dimmer = Dimmer::default();
	let mut chunk = [0u8; 8192];
	loop {
		let read = from.read(&mut chunk).await?;
		if read == 0 {
			break;
		}
		let bytes = &chunk[..read];
		all.extend_from_slice(bytes);
		if dim {
			to.write_all(&dimmer.feed(bytes))?;
		} else {
			to.write_all(bytes)?;
		}
		if certificates {
			while let Some(end) = all[line_start..].iter().position(|byte| *byte == b'\n') {
				let line = String::from_utf8_lossy(&all[line_start..line_start + end]).into_owned();
				line_start += end + 1;
				if let Some(records) = certificate_records_text(&line) {
					to.write_all(records.as_bytes())?;
				}
			}
		}
		to.flush()?;
	}
	if dim {
		to.write_all(&dimmer.finish())?;
		to.flush()?;
	}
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
/// in the cluster. Until then every apply is a first apply: it asks for the install code and
/// the settings again.
pub fn cluster_created(state: &str) -> bool {
	created_resources(state, false)
		.iter()
		.any(|(kind, name)| kind == "terraform_data" && name == "byoc_token_secrets")
}

/// The addresses of the token helper's instances in the state file's text, such as
/// `module.byoc.terraform_data.byoc_token_secrets["us-east-1"]`, which apply replaces to replace
/// the cluster token.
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
		let prefix = match resource["module"].as_str() {
			Some(module) => format!("{module}.terraform_data.byoc_token_secrets"),
			None => "terraform_data.byoc_token_secrets".to_owned(),
		};
		for instance in resource["instances"].as_array().into_iter().flatten() {
			// String keys are quoted like JSON, number keys bare.
			addresses.push(match &instance["index_key"] {
				serde_json::Value::Null => prefix.clone(),
				key => format!("{prefix}[{key}]"),
			});
		}
	}
	addresses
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
	/// Whether apply asked to replace the token helper, which replaces the cluster token with the
	/// install code's.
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
/// cluster or its data, and never with `--auto-approve`.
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

/// Plans the cluster's changes into a private file, shows what they are and applies them, asking
/// first only when they delete the cluster or its data (see `asks_before_applying`).
/// `replace_token` lists the token helper's addresses to replace, to replace the cluster token
/// with `code`'s. `cluster` is the Rivet cluster's name, which the user types to confirm.
async fn apply_planned(
	root: &Path,
	cloud: Cloud,
	code: Option<&str>,
	replace_token: &[String],
	auto_approve: bool,
	cluster: &str,
) -> Result<Planned> {
	// The plan holds the settings in full, secrets too, so it stays in a private directory that
	// is deleted afterwards.
	let directory = tempfile::Builder::new()
		.prefix("rivet-byoc-plan-")
		.tempdir()?;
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
	terraform_changes(root, &plan, code, replacing).await?;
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

	for line in summary.lines() {
		eprintln!("{line}");
	}
	if asks_before_applying(auto_approve, &summary) {
		if !is_interactive() {
			bail!(
				"this apply deletes the cluster's data; run it in a terminal to confirm, or pass --auto-approve"
			);
		}
		let typed = inquire::Text::new(&format!("Type the cluster name ({cluster}) to continue:"))
			.prompt()
			.context("confirm the deletion")?;
		if !confirms_deletion(&typed, cluster) {
			return Ok(Planned::Declined);
		}
	}
	eprintln!("{}", leave_it_running(cloud, false));
	terraform_apply(root, &["-input=false", &plan_file], code, replacing).await?;
	Ok(Planned::Applied)
}

impl ApplyOpts {
	async fn execute(self) -> Result<()> {
		let interactive = is_interactive();
		eprintln!("{}", bold("Rivet BYOC"));
		let cwd = std::env::current_dir()?;
		let resolved = kits::resolve_in(
			&cwd,
			&kits::ClusterArgs {
				kit: self.kit.clone(),
				cluster: self.cluster.clone(),
				cloud: self.cloud,
				kube_context: None,
			},
			true,
		)?;
		let kit = resolved
			.kit
			.clone()
			.context("pass --kit <path to the kit folder>")?;
		// A kit with no cluster created in either cloud is a new cluster: say so before the
		// first question.
		let new_cluster = !kit_has_cluster(&kit);
		if new_cluster {
			eprintln!("{NEW_CLUSTER}");
		}

		// Missing tools are reported before any question: the cloud's CLI too when the cloud is
		// known, else only the ones both clouds need, and the cloud's CLI once it is asked for.
		let known_cloud = self.cloud.or(resolved.cloud);
		cluster::check_apply_tools(known_cloud).await?;

		// A new cluster's install code is the first question, and Rivet checks it right away, so
		// a wrong or expired code stops the apply before the cloud and settings questions.
		let early = if new_cluster {
			let cloud_api_url = first_cloud_api_url(&kit, known_cloud, self.cloud_api.as_deref())?;
			let Some(code) = install_code(true).await? else {
				bail!("{NO_INSTALL_CODE}");
			};
			let identity = cluster::describe_install_code(&cloud_api_url, &code).await?;
			Some(EarlyCode {
				code,
				cloud_api_url,
				identity,
			})
		} else {
			None
		};

		let cloud = match known_cloud {
			Some(cloud) => cloud,
			None => apply_cloud(&kit, interactive)?,
		};
		let root = terraform_root(&kit, cloud)?;
		if known_cloud.is_none() {
			cluster::check_apply_tools(Some(cloud)).await?;
		}
		if cloud == Cloud::Gcp {
			cluster::check_gcp_application_default().await?;
		}
		let tfvars = read_tfvars(&root)?;
		let state = match std::fs::read_to_string(root.join(cluster::STATE_FILE)) {
			Ok(state) => state,
			Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
			Err(error) => return Err(error).context("read the kit's terraform.tfstate"),
		};
		// Until an apply has created the cluster, each one is a first apply.
		let first = !cluster_created(&state);
		let given_settings = self.account.is_some()
			|| self.region.is_some()
			|| self.public.is_some()
			|| self.private;
		if !first && given_settings {
			bail!(
				"--account, --region, --public and --private are for a first apply; change {} instead",
				root.join("terraform.tfvars.json").display()
			);
		}
		if let Some(url) = &self.cloud_api {
			let url = cloud_api_origin(url)?;
			let current = cloud_api_url(&root)?;
			if current.trim_end_matches('/') != url {
				if !first {
					bail!(
						"this cluster was installed against {current}; --cloud-api is for a first apply"
					);
				}
				write_cloud_api(&root, &url)?;
			}
		}
		let code = match &early {
			Some(early) => Some(early.code.clone()),
			None => install_code(first).await?,
		};
		if first && code.is_none() {
			bail!("{NO_INSTALL_CODE}");
		}

		// Check the code before applying, record which cluster this is, and on a first apply ask
		// for the settings, starting from those an earlier attempt saved.
		if let Some(code) = &code {
			// The code checked at the start is reused unless the root applies with another
			// Cloud API than the one that checked it.
			let checked = early.filter(|early| {
				cloud_api_url(&root).is_ok_and(|url| {
					url.trim_end_matches('/') == early.cloud_api_url.trim_end_matches('/')
				})
			});
			let identity = match checked {
				Some(early) => early.identity,
				None => describe_code(&root, code).await.map_err(|error| {
					if !first && error.to_string() == cluster::INVALID_CODE {
						anyhow::anyhow!(
							"{error}; if you are not replacing the cluster token, unset {INSTALL_CODE}"
						)
					} else {
						error
					}
				})?,
			};
			if first {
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
					bail!("stopped; nothing was changed");
				}
				let filled = wizard::fill_tfvars(&tfvars, cloud, &settings);
				let path = root.join("terraform.tfvars.json");
				std::fs::write(&path, serde_json::to_string_pretty(&filled)? + "\n")
					.with_context(|| format!("write {}", path.display()))?;
			} else {
				let rivet_cluster = read_chart_targets(&root)?.cluster;
				check_cluster(&identity, &rivet_cluster)?;
			}
			cluster::write_identity(&root, &identity)?;
		}

		// The kit is remembered before Terraform starts, so an apply stopped part way can be run
		// again from the same folder without --kit.
		let identity = cluster::read_identity(&root)?;
		let rerun = match &identity {
			Some(identity) => {
				if let Some(line) = kits::record_kit(&cwd, &identity.cluster, &kit)? {
					eprintln!("{line}");
				}
				format!(
					"rivet byoc apply{}",
					kits::recorded_flag(&cwd, &identity.cluster)?
				)
			}
			None => format!("rivet byoc apply{}", resolved.flag),
		};
		let stopped = |error: anyhow::Error| {
			if INTERRUPTED.load(Ordering::SeqCst) {
				anyhow::anyhow!("{}", stopped_message(&rerun))
			} else {
				anyhow::anyhow!("{}", failed_message(&format!("{error:#}"), &rerun))
			}
		};

		// Terraform's own errors about a cloud login are hard to read.
		let account_key = match cloud {
			Cloud::Aws => "aws_account_id",
			Cloud::Gcp => "gcp_project_id",
		};
		let account = read_tfvars(&root)?
			.get(account_key)
			.and_then(serde_json::Value::as_str)
			.map(str::to_owned)
			.with_context(|| format!("terraform.tfvars.json has no {account_key}"))?;
		cluster::check_login(cloud, &account).await?;

		outlast_interrupts();
		// -upgrade: a kit brought in by `rivet byoc update` may need newer providers.
		terraform(&root, &["init", "-input=false", "-upgrade"], None)
			.await
			.context("prepare the kit's Terraform")
			.map_err(stopped)?;
		let outcome = loop {
			let attempt = if nothing_created(&state) {
				// The wizard's confirmation, or --auto-approve, already agreed to create the
				// cluster.
				eprintln!("{}", leave_it_running(cloud, true));
				terraform_apply(
					&root,
					&["-input=false", "-auto-approve"],
					code.as_deref(),
					false,
				)
				.await
				.map(|()| Planned::Applied)
			} else {
				// A later apply given an install code replaces the cluster token with the code's.
				let replace_token = match (&code, first) {
					(Some(_), false) => token_secrets_addresses(&state),
					_ => Vec::new(),
				};
				let rivet_cluster = read_chart_targets(&root)?.cluster;
				apply_planned(
					&root,
					cloud,
					code.as_deref(),
					&replace_token,
					self.auto_approve,
					&rivet_cluster,
				)
				.await
			};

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
					.with_help_message("Nothing is lost: the Engine's disks are kept.")
					.prompt()
					.context("read the answer")?;
					if !remove {
						bail!("{UNFINISHED_INSTALL}; nothing was changed");
					}
					REMOVE_UNFINISHED.store(true, Ordering::SeqCst);
				}
				attempt => break attempt.map_err(stopped)?,
			}
		};
		match (outcome, identity) {
			(Planned::Declined, _) => {
				eprintln!("The name did not match, so nothing was changed.");
				return Ok(());
			}
			(Planned::Unchanged, Some(identity)) => eprintln!(
				"Cluster {}/{} is already up to date.",
				identity.organization, identity.cluster
			),
			(Planned::Unchanged, None) => eprintln!("The cluster is already up to date."),
			(Planned::Applied, Some(identity)) if first => eprintln!(
				"Created cluster {}/{}. Commit {} to Git now: the kit is the cluster's only record of what was created, and your team runs rivet byoc commands from it. Deploy your app from its folder with: rivet byoc deploy{}.",
				identity.organization,
				identity.cluster,
				kits::commit_paths(&cwd, &identity.cluster, &kit)?,
				kits::recorded_flag(&cwd, &identity.cluster)?
			),
			(Planned::Applied, Some(identity)) => eprintln!(
				"Applied to cluster {}/{}. Commit {} to Git now: the kit is the cluster's only record of what was created.",
				identity.organization,
				identity.cluster,
				kits::commit_paths(&cwd, &identity.cluster, &kit)?
			),
			(Planned::Applied, None) => eprintln!(
				"Applied. To deploy with rivet byoc deploy, run rivet byoc apply once with an install code from the Rivet dashboard in {INSTALL_CODE}."
			),
		}

		// Public access needs DNS records whose values exist only now.
		let state_path = root.join(cluster::STATE_FILE);
		if let Ok(state) = std::fs::read_to_string(&state_path)
			&& let Ok(deployment) = cluster::deployment_from_state(&state)
			&& let Some(records) = dns_records_text(&deployment)
		{
			eprintln!("{records}");
		}

		upgrade_charts(&kit, &root, cloud).await?;
		Ok(())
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

/// The app's route that returns `registry.routes.health()`: 200 while connected to the Engine.
pub const HEALTH_PATH: &str = "/health";

/// Deploys to a linked cluster, through a private kubeconfig built from the user's cloud login.
/// Everything else about the cluster comes from the `rivet-byoc` ConfigMap the kit's Terraform
/// writes.
#[derive(Parser)]
pub struct DeployOpts {
	#[command(flatten)]
	target: kits::ClusterArgs,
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
	/// cluster's app registry the tag is prefixed with the pool, as `<pool>-<tag>`.
	#[arg(long, conflicts_with = "image")]
	tag: Option<String>,
	/// Node pool to deploy: lowercase letters, digits and hyphens.
	#[arg(long, default_value = crate::POOL_NAME)]
	pool: String,
	/// Rivet namespace the actor nodes serve. Defaults to the last deploy's, else `default`.
	#[arg(long)]
	namespace: Option<String>,
	/// Environment variable of the actor nodes, repeatable as KEY=VAL. Giving any replaces the
	/// variables the last deploy set. To drop them all, delete the pool's actor nodes with `rivet
	/// byoc nodes delete` and deploy it again.
	#[arg(long = "env")]
	env_vars: Vec<String>,
	/// A secret the actor nodes read as an environment variable, repeatable as KEY (the secret of
	/// that name) or KEY=SECRET_NAME. Set it first with `rivet byoc secret set`. Giving any
	/// replaces the secrets the last deploy set; `--env` never removes them. To drop them all,
	/// delete the pool's actor nodes with `rivet byoc nodes delete` and deploy it again.
	#[arg(long = "secret", value_name = "KEY[=SECRET_NAME]")]
	secrets: Vec<String>,
	/// CPU each actor node reserves, such as `500m` (half a CPU) or `2`. Nodes may burst above it.
	/// Defaults to 1 on the first deploy.
	#[arg(long)]
	cpu: Option<String>,
	/// Memory of each actor node, such as `512Mi` or `4Gi`. A node never uses more. Defaults to
	/// 2Gi on the first deploy.
	#[arg(long)]
	memory: Option<String>,
	/// Fewest actor nodes the autoscaler keeps. Defaults to 1 on the first deploy.
	#[arg(long)]
	min_scale: Option<u32>,
	/// Most actor nodes the autoscaler adds. Defaults to 10 on the first deploy.
	#[arg(long)]
	max_scale: Option<u32>,
	/// Port your app serves `/health` on, returning `registry.routes.health()`. A node counts as
	/// ready while it returns 200. Defaults to the last deploy's, else 3000.
	#[arg(long)]
	port: Option<u16>,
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
		// The chart names the ServiceAccount after the release, and the default pool's release
		// would collide with the namespace's own `default` ServiceAccount.
		"serviceAccount": { "name": format!("{}-actor-node", settings.pool) },
	});

	if !settings.env.is_empty() || !settings.secrets.is_empty() {
		values["env"] = Value::Array(combined_env(settings)?);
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

	Ok(values)
}

/// Whether an `env` entry is a secret this CLI set: it reads a `rivet byoc secret`.
pub fn is_secret_entry(entry: &serde_json::Value) -> bool {
	entry
		.pointer("/valueFrom/secretKeyRef/name")
		.and_then(serde_json::Value::as_str)
		.is_some_and(|name| name.starts_with("rivet-secret-"))
}

/// The `env` list of this deploy: its plain variables, or the last deploy's when it gives none,
/// then its secrets, or the last deploy's when it gives none. So `--env` and `--secret` each
/// replace only their own kind.
pub fn combined_env(settings: &NodeSettings) -> Result<Vec<serde_json::Value>> {
	let previous: Vec<serde_json::Value> = settings
		.previous_env
		.as_array()
		.cloned()
		.unwrap_or_default();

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

/// The tag of an image in the cluster's app registry: the pool, then the deploy's tag, so the pools
/// sharing the repository never overwrite each other's tags.
pub fn app_image_tag(pool: &str, suffix: &str) -> String {
	format!("{pool}-{suffix}")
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

/// Signs Docker in to the cluster's app registry with a short-lived token from the cloud CLI. The
/// token goes from the cloud CLI's stdout to docker's stdin and is never printed or put in argv.
async fn registry_login(cluster: &cluster::Cluster, repository: &str) -> Result<()> {
	let host = registry_host(repository);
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
	Ok(())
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

/// Runs a tool and returns its stdout, which may hold a secret and is never printed.
async fn tool_output(program: &str, args: &[&str], stdin: Option<&[u8]>) -> Result<String> {
	use tokio::io::AsyncWriteExt;

	let mut command = tokio::process::Command::new(program);
	command
		.args(args)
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
		bail!(
			"{program} {} failed ({}): {}",
			args.first().unwrap_or(&""),
			output.status,
			String::from_utf8_lossy(&output.stderr).trim()
		);
	}
	Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// What the `rivet-byoc` ConfigMap says about the cluster, and the kit's actor node chart.
#[derive(Debug)]
pub struct DeployInfo {
	pub cluster: String,
	pub engine_namespace: String,
	/// The architecture of the cluster's machines, which the app image is built for.
	pub architecture: String,
	/// The kit's actor node chart, as `helm package` wrote it.
	pub chart: Vec<u8>,
}

/// The `cluster.json` of the `rivet-byoc` ConfigMap, which is all a command that does not deploy
/// needs.
#[derive(Debug)]
pub struct ClusterInfo {
	pub cluster: String,
	pub engine_namespace: String,
	/// The architecture of the cluster's machines, which the app image is built for.
	pub architecture: String,
}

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
		architecture: text("architecture")?,
	})
}

/// Parses the `rivet-byoc` ConfigMap as `kubectl get -o json` prints it.
pub fn parse_deploy_info(config_map: &str) -> Result<DeployInfo> {
	use base64::Engine;

	let ClusterInfo {
		cluster,
		engine_namespace,
		architecture,
	} = parse_cluster_info(config_map)?;
	let config_map: serde_json::Value =
		serde_json::from_str(config_map).context("the rivet-byoc ConfigMap is not JSON")?;
	let chart = config_map
		.pointer("/binaryData/rivet-actor-node.tgz")
		.and_then(serde_json::Value::as_str)
		.context("the rivet-byoc ConfigMap has no actor node chart")?;
	let chart = base64::engine::general_purpose::STANDARD
		.decode(chart)
		.context("the rivet-byoc ConfigMap's actor node chart is not base64")?;
	Ok(DeployInfo {
		cluster,
		engine_namespace,
		architecture,
		chart,
	})
}

/// Reaches the cluster `target` names: the one in its kit, through a private kubeconfig, or its
/// context of the user's kubeconfig. Also returns the actor node namespace, which holds the
/// `rivet-byoc` ConfigMap.
async fn reach_cluster(
	target: &kits::Resolved,
) -> Result<(Kube, String, Option<cluster::Cluster>)> {
	if let Some(context) = &target.kube_context {
		return Ok((
			Kube::Context(context.clone()),
			ACTOR_NODE_NAMESPACE.to_owned(),
			None,
		));
	}
	let kit = target
		.kit
		.as_deref()
		.context("pass --kit <path to the kit folder>, or --kube-context")?;
	let found = cluster::load(kit, target.cloud)?;
	let kube = Kube::open(&found).await?;
	let node_ns = found.actor_node_namespace.clone();
	Ok((kube, node_ns, Some(found)))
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
			"the cluster has no BYOC settings ({DEPLOY_INFO} in namespace {namespace}); is it a BYOC cluster? Set it up with rivet byoc apply"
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

		let mut command = tokio::process::Command::new("kubectl");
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
			bail!("kubectl port-forward to the Engine exited")
		})
		.await
		.context("kubectl port-forward to the Engine did not start within 30 seconds")??;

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

/// Whether the Engine has the node pool, which also shows the Engine answers.
async fn pool_exists(
	forward: &EngineForward,
	token: &str,
	namespace: &str,
	pool: &str,
) -> Result<bool> {
	let client = reqwest::Client::new();
	let url = format!("http://127.0.0.1:{}/pools/{pool}", forward.port);
	let query = [("namespace", namespace)];
	let (status, body) = engine_request(
		|| client.get(&url).query(&query).bearer_auth(token),
		"ask the Engine for the node pool",
	)
	.await?;
	if status.is_success() {
		return Ok(true);
	}
	if status != reqwest::StatusCode::NOT_FOUND {
		bail!("GET /pools/{pool}: HTTP {status} {}", truncate(&body, 300));
	}
	Ok(false)
}

/// Creates the node pool in the Engine when it has none of that name. An existing pool is never
/// changed.
async fn ensure_pool(
	forward: &EngineForward,
	token: &str,
	namespace: &str,
	pool: &str,
) -> Result<bool> {
	if pool_exists(forward, token, namespace, pool).await? {
		return Ok(false);
	}
	let client = reqwest::Client::new();
	let url = format!("http://127.0.0.1:{}/pools/{pool}", forward.port);
	let query = [("namespace", namespace)];
	let (status, body) = engine_request(
		|| {
			client
				.put(&url)
				.query(&query)
				.bearer_auth(token)
				.json(&serde_json::json!({}))
		},
		"create the node pool in the Engine",
	)
	.await?;
	if !status.is_success() {
		bail!("PUT /pools/{pool}: HTTP {status} {}", truncate(&body, 300));
	}
	Ok(true)
}

/// Removes a node pool from the Engine. The Engine refuses while nodes are connected.
async fn delete_pool(
	forward: &EngineForward,
	token: &str,
	namespace: &str,
	pool: &str,
) -> Result<()> {
	let client = reqwest::Client::new();
	let url = format!("http://127.0.0.1:{}/pools/{pool}", forward.port);
	let query = [("namespace", namespace)];
	let (status, body) = engine_request(
		|| client.delete(&url).query(&query).bearer_auth(token),
		"remove the node pool from the Engine",
	)
	.await?;
	if !status.is_success() && status != reqwest::StatusCode::NOT_FOUND {
		bail!(
			"DELETE /pools/{pool}: HTTP {status} {}",
			truncate(&body, 300)
		);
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
					"each actor node can use at most {maximum} CPU on this cluster; deploy again with a smaller --cpu"
				);
			}
			if violation.contains("Total memory requested") {
				return format!(
					"each actor node can use at most {maximum} of memory on this cluster; deploy again with a smaller --memory"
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
/// [`kits::Resolved::flag`] does.
pub fn deployed_line(pool: &str, digest: &str, ready: &str, flag: &str) -> String {
	let nodes = if ready == "1" {
		"actor node"
	} else {
		"actor nodes"
	};
	format!(
		"Deployed {pool} ({digest}): {ready} {nodes} ready. See every pool with: rivet byoc nodes list{flag}"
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

/// What deploy says when the actor nodes do not become ready.
pub fn not_ready_message(port: u16, flag: &str) -> String {
	format!(
		"the actor nodes did not become ready. A node is ready once your app answers {HEALTH_PATH} on port {port} with 200 (registry.routes.health()); if your app listens on another port, deploy again with --port <port>. See more with: rivet byoc doctor{flag}"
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
					"--min-scale {min} is more than the pool's most actor nodes, {max} {source}; pass --max-scale too"
				);
			}
		}
		(None, Some(max)) => {
			let (min, source) = kept("minReplicas", DEFAULT_MIN_SCALE);
			if u64::from(max) < min {
				bail!(
					"--max-scale {max} is less than the pool's fewest actor nodes, {min} {source}; pass --min-scale too"
				);
			}
		}
		_ => {}
	}
	Ok(())
}

/// Fails when `--min-scale` or `--max-scale` is 0: a pool always runs at least one actor node.
pub fn check_scale_floor(min: Option<u32>, max: Option<u32>, pool: &str, flag: &str) -> Result<()> {
	for (name, value) in [("--min-scale", min), ("--max-scale", max)] {
		if value == Some(0) {
			bail!(
				"{name} must be 1 or more: a pool always runs at least one actor node. To stop pool {pool}, delete its actor nodes with: rivet byoc nodes delete{}{flag}",
				nodes::pool_flag(pool)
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
/// repair. `flag` names the cluster as [`kits::Resolved::flag`] does.
pub fn stuck_pool_message(pool: &str, flag: &str) -> String {
	format!(
		"an earlier deploy of pool {pool} was stopped part way and could not be undone. Delete the pool's actor nodes with rivet byoc nodes delete{}{flag}, then deploy it again with all its settings",
		nodes::pool_flag(pool)
	)
}

impl DeployOpts {
	async fn execute(self) -> Result<()> {
		let env = crate::util::parse_env_vars(&self.env_vars)?;
		let secrets = parse_secret_args(&self.secrets)?;
		if !valid_pool_name(&self.pool) {
			bail!(
				"--pool {} must be a DNS label: lowercase letters, digits and hyphens, at most 63 characters, starting with a letter",
				self.pool
			);
		}
		if self.min_scale.is_some() && self.max_scale.is_some() {
			check_scale(self.min_scale, self.max_scale, &serde_json::json!({}))?;
		}

		let target = self.target.resolve()?;
		check_scale_floor(self.min_scale, self.max_scale, &self.pool, &target.flag)?;
		watch_deploy_interrupts(&target.flag);
		let (kube, node_ns, found) = reach_cluster(&target).await?;
		let info = read_deploy_info_with(&kube, &node_ns).await?;
		match &found {
			Some(found) if info.cluster != found.identity.cluster => bail!(
				"the cluster {} belongs to Rivet cluster {}, not {}; check which kit you meant",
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
				Some((app_repository, app_image_tag(&self.pool, &suffix), true))
			}
		};
		if let Some((repository, _, _)) = &push_to {
			self.check_build(repository).await?;
		}

		// The last deploy's values, which flags left out keep. Only a missing release is a first
		// deploy; any other failure stops here rather than resetting the pool's settings.
		let status = tool_output(
			"helm",
			&kube.helm(&["status", &self.pool, "--namespace", node_ns, "-o", "json"]),
			None,
		)
		.await;
		let first = match status {
			Ok(status) => {
				self.repair_stopped_deploy(&kube, node_ns, &status, &target.flag)
					.await?
			}
			Err(error) if error.to_string().contains("release: not found") => true,
			Err(error) => {
				return Err(
					error.context(format!("read the current settings of pool {}", self.pool))
				);
			}
		};
		let previous = if first {
			serde_json::json!({})
		} else {
			// A deploy the cluster refused is still recorded as the release's latest revision, so
			// read the settings of the newest revision that was actually deployed.
			let history = tool_output(
				"helm",
				&kube.helm(&[
					"history",
					&self.pool,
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
			let revision = last_deployed_revision(&history)?.map(|revision| revision.to_string());
			let mut args = vec![
				"get",
				"values",
				&self.pool,
				"--namespace",
				node_ns,
				"-o",
				"json",
			];
			if let Some(revision) = &revision {
				args.extend(["--revision", revision.as_str()]);
			}
			let text = tool_output("helm", &kube.helm(&args), None).await?;
			serde_json::from_str(&text).context("helm get values printed no JSON")?
		};
		check_scale(self.min_scale, self.max_scale, &previous)?;
		let namespace = self
			.namespace
			.clone()
			.or_else(|| {
				previous
					.pointer("/rivet/namespace")
					.and_then(serde_json::Value::as_str)
					.map(str::to_owned)
			})
			.unwrap_or_else(|| "default".to_owned());
		let port = probe_port(self.port, &previous["readinessProbe"]);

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
			env: env.into_iter().collect(),
			secrets,
			previous_env: previous["env"].clone(),
			cpu: self.cpu.clone(),
			memory: self.memory.clone(),
			min_scale: self.min_scale,
			max_scale: self.max_scale,
			port,
		};

		// Every secret the nodes will read must exist, or their pods never start.
		let env_list = serde_json::Value::Array(combined_env(&settings)?);
		for object in secret_objects(&env_list) {
			let exists = tool_output(
				"kubectl",
				&kube.kubectl(&[
					"get",
					"secret",
					&object,
					"--namespace",
					node_ns,
					"--ignore-not-found",
					"-o",
					"name",
				]),
				None,
			)
			.await?;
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
				"the cluster has no actor node token yet ({NODE_TOKEN_SECRET} in {node_ns}); run rivet byoc apply with this cluster's kit, which creates it"
			);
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
		let forward = EngineForward::open(&kube, engine_ns)
			.await
			.with_context(not_reachable)?;
		pool_exists(&forward, &token, &namespace, &self.pool)
			.await
			.with_context(not_answering)?;
		drop(forward);
		if first {
			eprintln!("{}", new_pool_line(&self.pool, &namespace));
		}

		// The image: build and push, or the one given, always by digest.
		let (repository, digest) = match (&push_to, &self.image) {
			(Some((repository, tag, signed_in)), _) => {
				if *signed_in {
					let cluster = found.as_ref().context("a kit's cluster")?;
					registry_login(cluster, repository).await?;
				}
				self.build_and_push(repository, tag, &info.architecture, !signed_in)
					.await?
			}
			(None, Some(image)) => {
				// An image in the cluster's own registry is looked up with the cluster's login.
				if let Some(cluster) = &found
					&& let Some(app_repository) = &cluster.app_repository
					&& registry_host(app_repository) == registry_host(image)
				{
					registry_login(cluster, app_repository).await?;
				}
				resolve_image(image, &info.architecture).await?
			}
			(None, None) => bail!("no image to deploy"),
		};
		settings.repository = repository;
		settings.digest = digest.clone();

		// From here until the actor nodes are installed, the first Ctrl+C lets the step finish.
		DEPLOY_CHANGING.store(true, Ordering::SeqCst);
		let forward = EngineForward::open(&kube, engine_ns)
			.await
			.with_context(not_reachable)?;
		let created_pool = ensure_pool(&forward, &token, &namespace, &self.pool)
			.await
			.with_context(not_answering)?;
		if created_pool && !first {
			eprintln!("Created node pool {} in namespace {namespace}.", self.pool);
		}
		drop(forward);

		// The release, keeping what earlier deploys set for flags left out.
		let values = merge_values(previous, node_values(&settings)?);
		let mut file = tempfile::Builder::new().suffix(".json").tempfile()?;
		std::io::Write::write_all(&mut file, values.to_string().as_bytes())?;
		let values_path = file.path().display().to_string();
		let mut chart = tempfile::Builder::new().suffix(".tgz").tempfile()?;
		std::io::Write::write_all(&mut chart, &info.chart)?;
		let chart_path = chart.path().display().to_string();
		eprintln!(
			"Installing the actor nodes. Leave this running until it finishes; stopping it part way can block later deploys of this pool."
		);
		let installed = tool_output(
			"helm",
			&kube.helm(&[
				"upgrade",
				"--install",
				&self.pool,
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
				let removed = match EngineForward::open(&kube, engine_ns).await {
					Ok(forward) => delete_pool(&forward, &token, &namespace, &self.pool).await,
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
					&kube.helm(&["uninstall", &self.pool, "--namespace", node_ns]),
					None,
				)
				.await;
				if uninstalled.is_err() {
					eprintln!("The refused pool {} could not be cleaned up.", self.pool);
				}
			}
			DEPLOY_CHANGING.store(false, Ordering::SeqCst);
			bail!("the cluster did not accept the actor nodes: {reason}");
		}
		DEPLOY_INSTALLED.store(true, Ordering::SeqCst);
		DEPLOY_CHANGING.store(false, Ordering::SeqCst);
		if DEPLOY_STOPPING.load(Ordering::SeqCst) {
			bail!("{}", deploy_stopped_after_install(&target.flag));
		}

		// Ready pods have registered with the Engine.
		let deployment = format!("deployment/{}", self.pool);
		eprintln!("Waiting for actor nodes to be ready…");
		let mut rollout = tokio::process::Command::new("kubectl");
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
		// The cluster says within a minute when it cannot download the image; stop then rather
		// than wait out the rollout.
		let mut check = tokio::time::interval(Duration::from_secs(15));
		check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
		let app_repository = found
			.as_ref()
			.and_then(|found| found.app_repository.as_deref());
		let rolled_out = loop {
			tokio::select! {
				result = &mut rolled_out => break result,
				_ = check.tick() => {
					let pods = tool_output(
						"kubectl",
						&kube.kubectl(&[
							"get",
							"pods",
							"--namespace",
							node_ns,
							"--selector",
							&format!("rivet.dev/pool={}", self.pool),
							"-o",
							"json",
						]),
						None,
					)
					.await;
					let problem = pods.ok().and_then(|pods| {
						image_pull_problem(&pods, &digest, app_repository, &target.flag)
					});
					if let Some(problem) = problem {
						bail!("the actor nodes cannot start: {problem}");
					}
				}
			}
		};
		if !rolled_out.is_ok_and(|streamed| streamed.status.success()) {
			bail!("{}", not_ready_message(port, &target.flag));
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
			deployed_line(&self.pool, &digest, ready, &target.flag)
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
		status: &str,
		flag: &str,
	) -> Result<bool> {
		let pool = self.pool.as_str();
		match release_state(status, chrono::Utc::now())? {
			ReleaseState::Settled => Ok(false),
			ReleaseState::Busy(minutes) => bail!(
				"another deploy of pool {pool} started {minutes} min ago and has not finished. Wait for it and deploy again; if it was stopped part way, deploy again in a few minutes and rivet repairs the pool"
			),
			ReleaseState::StoppedInstall => {
				// Nothing ever ran, so removing what the stopped deploy left loses nothing.
				eprintln!(
					"An earlier first deploy of pool {pool} was stopped part way; removing what it left."
				);
				tool_output(
					"helm",
					&kube.helm(&["uninstall", pool, "--namespace", node_ns]),
					None,
				)
				.await
				.with_context(|| stuck_pool_message(pool, flag))?;
				Ok(true)
			}
			ReleaseState::StoppedUpgrade => {
				let history = tool_output(
					"helm",
					&kube.helm(&[
						"history",
						pool,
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
					bail!("{}", stuck_pool_message(pool, flag));
				};
				eprintln!(
					"An earlier deploy of pool {pool} was stopped part way; returning the pool to its last working deploy first."
				);
				let revision = revision.to_string();
				tool_output(
					"helm",
					&kube.helm(&["rollback", pool, &revision, "--namespace", node_ns]),
					None,
				)
				.await
				.with_context(|| stuck_pool_message(pool, flag))?;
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
