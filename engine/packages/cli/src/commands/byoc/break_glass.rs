//! `rivet byoc break-glass`: turns the operator's break glass on or off, or shows it. The operator
//! chart renders `breakGlass.enabled` into the ConfigMap `rivet-operator-break-glass`, which the
//! operator reads as it decides each command, so a change takes effect without a restart. These
//! commands patch that ConfigMap; `rivet byoc upgrade` carries its value into the chart upgrade, so
//! an upgrade never turns it back off.
//!
//! - Standard operator: on lets it run `execute` (a script); off, the default, refuses it with
//!   `break_glass_required`.
//! - Enterprise operator: on approves every command at once, the waiting ones included.

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use serde_json::Value;

use anstyle::{AnsiColor, Style};

use super::{ClusterArgs, prompt_cancelled, reach_cluster, tool_output};
use crate::{terminal::is_interactive, util::color_enabled};

/// The ConfigMap the operator chart renders `breakGlass.enabled` into.
pub const CONFIG_MAP: &str = "rivet-operator-break-glass";

#[derive(Parser)]
pub struct BreakGlassOpts {
	#[command(subcommand)]
	action: Action,
}

#[derive(Subcommand)]
enum Action {
	/// Let the operator run what it otherwise refuses or waits for: on the standard edition,
	/// scripts (execute); on the enterprise edition, every command without your approval
	Enable(ChangeOpts),
	/// Turn break glass off again (the default)
	Disable(ChangeOpts),
	/// Show whether break glass is on and what that allows
	Status(StatusOpts),
}

#[derive(Parser)]
struct ChangeOpts {
	#[command(flatten)]
	target: ClusterArgs,
	/// Change it without asking to confirm.
	#[arg(long)]
	yes: bool,
	/// The operator's namespace, when it is not the default `rivet-operator`.
	#[arg(long, default_value = "rivet-operator")]
	operator_namespace: String,
}

#[derive(Parser)]
struct StatusOpts {
	#[command(flatten)]
	target: ClusterArgs,
	/// The operator's namespace, when it is not the default `rivet-operator`.
	#[arg(long, default_value = "rivet-operator")]
	operator_namespace: String,
}

/// The operator chart's edition, from its Deployment's `rivet.dev/edition` annotation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edition {
	Standard,
	Enterprise,
}

impl Edition {
	pub fn parse(label: &str) -> Option<Self> {
		match label.trim() {
			"standard" => Some(Edition::Standard),
			"enterprise" => Some(Edition::Enterprise),
			_ => None,
		}
	}
}

/// Break glass as the ConfigMap holds it, from `kubectl get configmap -o json --ignore-not-found`:
/// `None` when there is no ConfigMap (an operator chart from before break glass reached the
/// standard edition), else whether it is on. Like the operator, anything but `true` is off.
pub fn parse_state(output: &str) -> Result<Option<bool>> {
	if output.trim().is_empty() {
		return Ok(None);
	}
	let config_map: Value =
		serde_json::from_str(output).context("read the break glass ConfigMap")?;
	Ok(Some(
		config_map
			.pointer("/data/enabled")
			.and_then(Value::as_str)
			.is_some_and(|value| value.trim() == "true"),
	))
}

/// The one line every command prints: ENABLED in red or DISABLED in green.
pub fn state_line(on: bool, color: bool) -> String {
	let (text, color_of) = if on {
		("ENABLED", AnsiColor::Red)
	} else {
		("DISABLED", AnsiColor::Green)
	};
	if color {
		let style = Style::new().fg_color(Some(color_of.into()));
		format!(
			"Break glass mode: {}{text}{}",
			style.render(),
			style.render_reset()
		)
	} else {
		format!("Break glass mode: {text}")
	}
}

/// Prints the state line and what it means for the customer.
fn print_state(on: bool) {
	println!("{}", state_line(on, color_enabled()));
	if on {
		println!("You have given Rivet permission to take any emergency actions on your cluster.");
		println!();
		println!("It is recommended to keep this DISABLED unless in need of deep assistance.");
	} else {
		println!("Rivet currently has limited access to your cluster.");
	}
}

/// The merge patch that sets break glass.
pub fn patch(on: bool) -> String {
	serde_json::json!({"data": {"enabled": on.to_string()}}).to_string()
}

impl BreakGlassOpts {
	pub async fn execute(self) -> Result<()> {
		match self.action {
			Action::Enable(opts) => opts.change(true).await,
			Action::Disable(opts) => opts.change(false).await,
			Action::Status(opts) => opts.show().await,
		}
	}
}

/// The operator's edition and break glass, read from the cluster.
async fn read(kube: &super::cluster::Kube, namespace: &str) -> Result<(Edition, Option<bool>)> {
	let label = tool_output(
		"kubectl",
		&kube.kubectl(&[
			"get",
			"deployment",
			"rivet-operator",
			"--namespace",
			namespace,
			"-o",
			"jsonpath={.metadata.annotations.rivet\\.dev/edition}",
		]),
		None,
	)
	.await
	.with_context(|| format!("read the operator's Deployment in namespace {namespace}"))?;
	let Some(edition) = Edition::parse(&label) else {
		bail!(
			"the operator in namespace {namespace} has no edition annotation; update it first with: rivet byoc upgrade"
		);
	};
	let output = tool_output(
		"kubectl",
		&kube.kubectl(&[
			"get",
			"configmap",
			CONFIG_MAP,
			"--namespace",
			namespace,
			"--ignore-not-found",
			"-o",
			"json",
		]),
		None,
	)
	.await
	.context("read the break glass ConfigMap")?;
	Ok((edition, parse_state(&output)?))
}

impl StatusOpts {
	async fn show(self) -> Result<()> {
		let target = self.target.resolve(true).await?;
		let (kube, _, _) = reach_cluster(&target).await?;
		let (_, state) = read(&kube, &self.operator_namespace).await?;
		print_state(state == Some(true));
		Ok(())
	}
}

impl ChangeOpts {
	async fn change(self, on: bool) -> Result<()> {
		let target = self.target.resolve(true).await?;
		let (kube, _, _) = reach_cluster(&target).await?;
		let (edition, state) = read(&kube, &self.operator_namespace).await?;
		let Some(current) = state else {
			bail!(
				"this operator chart predates break glass on the {} edition; update it first with: rivet byoc upgrade",
				match edition {
					Edition::Standard => "standard",
					Edition::Enterprise => "enterprise",
				}
			);
		};
		if current == on {
			print_state(on);
			return Ok(());
		}
		if on && !self.yes {
			if !is_interactive() {
				bail!("no terminal to confirm on; pass --yes to turn break glass on");
			}
			let confirmed = match inquire::Confirm::new("Turn break glass on?")
				.with_default(false)
				.prompt()
			{
				Err(error) if prompt_cancelled(&error) => {
					eprintln!("Nothing was changed.");
					return Ok(());
				}
				confirmed => confirmed.context("confirm break glass")?,
			};
			if !confirmed {
				eprintln!("Nothing was changed.");
				return Ok(());
			}
		}
		let patch = patch(on);
		tool_output(
			"kubectl",
			&kube.kubectl(&[
				"patch",
				"configmap",
				CONFIG_MAP,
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
		.context("change the break glass ConfigMap")?;
		// The operator reads the mounted file, which Kubernetes refreshes within about a minute.
		print_state(on);
		Ok(())
	}
}
