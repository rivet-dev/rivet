//! `rivet byoc secret`: secrets for actor nodes, kept as Kubernetes Secrets in the actor node
//! namespace and given to an app with `rivet byoc deploy --secret`. A value is read from a hidden
//! prompt or an environment variable and reaches kubectl only on its stdin, so it never appears in
//! a command line, the output or the Terraform folder.

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};

use super::{ClusterArgs, Kube, reach_cluster, tool, tool_output};
use crate::terminal::prompt_hidden;

/// The prefix of every Secret this command manages, so a secret never collides with the chart's
/// own Secrets in the namespace.
const OBJECT_PREFIX: &str = "rivet-secret-";

/// The label marking the Secrets this command manages.
const MANAGED_BY: &str = "rivet-byoc";

/// The annotation holding a secret's name as the user wrote it, since the object name is lowercase.
pub const NAME_ANNOTATION: &str = "rivet.dev/secret-name";

/// The key of a secret's value in its Secret.
pub const VALUE_KEY: &str = "value";

#[derive(Parser)]
#[command(arg_required_else_help = true)]
pub struct SecretOpts {
	#[command(subcommand)]
	command: SecretCommand,
}

#[derive(Subcommand)]
enum SecretCommand {
	/// Set a secret's value, at most 32 KiB. Pools using it restart, after you confirm.
	Set(SetOpts),
	/// List the secrets and the node pools using each. Values are never shown.
	List(ListOpts),
	/// Delete a secret. Refused while a node pool uses it.
	Delete(DeleteOpts),
}

#[derive(Parser)]
struct SetOpts {
	/// The secret's name, such as `DATABASE_URL`: letters, digits and underscores.
	name: String,
	/// Read the value from this environment variable, such as a CI secret, instead of asking.
	#[arg(long, value_name = "VAR")]
	from_env: Option<String>,
	/// Restart the node pools that use the secret without asking to confirm. Required without a
	/// terminal when any pool uses it.
	#[arg(long)]
	yes: bool,
	#[command(flatten)]
	target: ClusterArgs,
}

#[derive(Parser)]
struct ListOpts {
	#[command(flatten)]
	target: ClusterArgs,
}

#[derive(Parser)]
struct DeleteOpts {
	/// The secret's name.
	name: String,
	/// Delete without asking to confirm. Required without a terminal.
	#[arg(long)]
	yes: bool,
	#[command(flatten)]
	target: ClusterArgs,
}

impl SecretOpts {
	pub async fn execute(self) -> Result<()> {
		match self.command {
			SecretCommand::Set(opts) => opts.execute().await,
			SecretCommand::List(opts) => opts.execute().await,
			SecretCommand::Delete(opts) => opts.execute().await,
		}
	}
}

/// The Kubernetes Secret holding the secret `name`: `rivet-secret-` and the name lowercased, with
/// underscores as hyphens. Fails unless `name` is a valid environment variable name whose object
/// name is a valid Kubernetes name.
pub fn object_name(name: &str) -> Result<String> {
	let mut bytes = name.bytes();
	let valid = bytes
		.next()
		.is_some_and(|first| first.is_ascii_alphabetic() || first == b'_')
		&& bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
	if !valid {
		bail!(
			"secret name {name:?} must be letters, digits and underscores, not starting with a digit, such as DATABASE_URL"
		);
	}
	let object = format!(
		"{OBJECT_PREFIX}{}",
		name.to_ascii_lowercase().replace('_', "-")
	);
	if object.ends_with('-') || object.len() > 253 {
		bail!(
			"secret name {name:?} must not end with an underscore or be longer than 240 characters"
		);
	}
	Ok(object)
}

/// A secret's likely name from its object name, for messages about a secret an earlier deploy
/// named: the object name without its prefix, uppercased, with hyphens as underscores.
pub fn name_of_object(object: &str) -> String {
	object
		.strip_prefix(OBJECT_PREFIX)
		.unwrap_or(object)
		.to_ascii_uppercase()
		.replace('-', "_")
}

/// Refuses a value of the secret `name` over [`super::MAX_ENV_VALUE_BYTES`], the most an `--env`
/// value may be.
pub fn check_value_size(name: &str, value: &str) -> Result<()> {
	if value.len() > super::MAX_ENV_VALUE_BYTES {
		bail!(
			"{name} is {} KiB; secret values can be at most {} KiB.",
			super::kib(value.len()),
			super::MAX_ENV_VALUE_BYTES / 1024
		);
	}
	Ok(())
}

/// The Secret manifest for `name` holding `value`, which only ever goes to kubectl's stdin.
pub fn manifest(name: &str, namespace: &str, value: &str) -> Result<Value> {
	use base64::Engine;

	Ok(json!({
		"apiVersion": "v1",
		"kind": "Secret",
		"type": "Opaque",
		"metadata": {
			"name": object_name(name)?,
			"namespace": namespace,
			"labels": { "app.kubernetes.io/managed-by": MANAGED_BY },
			"annotations": { NAME_ANNOTATION: name },
		},
		"data": { VALUE_KEY: base64::engine::general_purpose::STANDARD.encode(value) },
	}))
}

/// A Deployment whose pods read a secret, and the node pool it runs.
#[derive(Debug, PartialEq, Eq)]
pub struct SecretUser {
	pub deployment: String,
	/// The pool as messages name it in a list, such as `default (namespace staging)`, from the
	/// chart's labels; the Deployment's name for one the chart did not make.
	pub label: String,
}

/// The Deployments in `deployments` (`kubectl get deployments -o json`) whose pods read the Secret
/// `object`, through an env `secretKeyRef` or an `envFrom` `secretRef`.
pub fn deployments_using(deployments: &Value, object: &str) -> Vec<SecretUser> {
	let mut users: Vec<SecretUser> = deployments["items"]
		.as_array()
		.into_iter()
		.flatten()
		.filter(|deployment| {
			let spec = &deployment["spec"]["template"]["spec"];
			["containers", "initContainers"].iter().any(|kind| {
				spec[kind]
					.as_array()
					.into_iter()
					.flatten()
					.any(|container| {
						let in_env =
							container["env"]
								.as_array()
								.into_iter()
								.flatten()
								.any(|entry| {
									entry
										.pointer("/valueFrom/secretKeyRef/name")
										.and_then(Value::as_str) == Some(object)
								});
						let in_env_from = container["envFrom"]
							.as_array()
							.into_iter()
							.flatten()
							.any(|entry| {
								entry.pointer("/secretRef/name").and_then(Value::as_str)
									== Some(object)
							});
						in_env || in_env_from
					})
			})
		})
		.filter_map(|deployment| {
			let name = deployment
				.pointer("/metadata/name")
				.and_then(Value::as_str)?;
			let labels = deployment.pointer("/spec/template/metadata/labels");
			let label = |key: &str| {
				labels
					.and_then(|labels| labels.get(key))
					.and_then(Value::as_str)
			};
			let label = match (label("rivet.dev/namespace"), label("rivet.dev/pool")) {
				(Some(namespace), Some(pool)) => super::nodes::pool_label(namespace, pool),
				_ => name.to_owned(),
			};
			Some(SecretUser {
				deployment: name.to_owned(),
				label,
			})
		})
		.collect();
	users.sort_by(|a, b| a.label.cmp(&b.label));
	users
}

/// The pools of `users` as messages name them.
fn labels(users: &[SecretUser]) -> Vec<String> {
	users.iter().map(|user| user.label.clone()).collect()
}

/// Why `secret set name` is refused when the secret `owner` already holds its place: names that
/// differ only in case are the same secret.
pub fn collision_message(owner: &str, name: &str) -> String {
	format!(
		"secret {owner} already exists, and {name} counts as the same secret since the names differ only in case; use {owner}, or pick another name"
	)
}

/// Why `secret delete name` is refused while the node pools `using` read it. `flag` names the
/// cluster as [`super::work::Target::flag`] does.
pub fn in_use_message(name: &str, using: &[String], flag: &str) -> String {
	let (pools, them) = match using {
		[pool] => (format!("node pool {pool} reads"), "it"),
		_ => (format!("node pools {} read", using.join(", ")), "each"),
	};
	format!(
		"{pools} secret {name}. Deploy {them} again with --secret for only the secrets to keep; a pool that reads no other secret must be deleted with rivet byoc nodes delete --namespace <namespace> --pool <pool>{flag} and deployed again without it"
	)
}

/// The question `secret set` asks before changing an existing secret that the node pools `using`
/// read, as they restart onto the new value; None when it does not ask: a new secret (`existing`
/// false), no pool using it, or `--yes`.
pub fn restart_question(existing: bool, using: &[String], yes: bool) -> Option<String> {
	if !existing || yes {
		return None;
	}
	let pools = match using {
		[] => return None,
		[pool] => format!("pool {pool}"),
		_ => format!("pools {}", using.join(", ")),
	};
	Some(format!("This will restart {pools}. Continue?"))
}

/// The name an existing Secret was set under, from its annotation.
fn annotated_name(secret: &Value) -> Option<&str> {
	secret
		.pointer("/metadata/annotations")
		.and_then(|annotations| annotations.get(NAME_ANNOTATION))
		.and_then(Value::as_str)
}

/// The Secret `object` in `namespace`, or `None` when it does not exist.
async fn existing(kube: &Kube, namespace: &str, object: &str) -> Result<Option<Value>> {
	// The data is read only to tell whether the Secret exists and whose it is; it is never shown.
	let output = tool_output(
		"kubectl",
		&kube.kubectl(&[
			"get",
			"secret",
			object,
			"--namespace",
			namespace,
			"--ignore-not-found",
			"-o",
			"json",
		]),
		None,
	)
	.await?;
	if output.trim().is_empty() {
		return Ok(None);
	}
	let mut secret: Value = serde_json::from_str(&output).context("kubectl printed no Secret")?;
	if let Some(object) = secret.as_object_mut() {
		object.remove("data");
	}
	Ok(Some(secret))
}

/// The Deployments of `namespace`, as `kubectl get deployments -o json` prints them.
async fn deployments(kube: &Kube, namespace: &str) -> Result<Value> {
	let output = tool_output(
		"kubectl",
		&kube.kubectl(&["get", "deployments", "--namespace", namespace, "-o", "json"]),
		None,
	)
	.await?;
	serde_json::from_str(&output).context("kubectl printed no Deployment list")
}

impl SetOpts {
	async fn execute(self) -> Result<()> {
		let object = object_name(&self.name)?;
		// Reach the cluster before asking for the value, so a wrong cluster fails first.
		let resolved = self.target.resolve(true).await?;
		let (kube, namespace, _) = reach_cluster(&resolved).await?;
		let previous = existing(&kube, &namespace, &object).await?;
		if let Some(owner) = previous.as_ref().and_then(annotated_name)
			&& owner != self.name
		{
			bail!("{}", collision_message(owner, &self.name));
		}
		// Changing a secret restarts the pools that read it, so that is confirmed first, before
		// the value is asked for or anything is written.
		let using = match &previous {
			Some(_) => deployments_using(&deployments(&kube, &namespace).await?, &object),
			None => Vec::new(),
		};
		if let Some(question) = restart_question(previous.is_some(), &labels(&using), self.yes)
			&& !crate::terminal::confirm(&question, "restart the node pools")?
		{
			eprintln!("Not changed.");
			return Ok(());
		}

		let value = match &self.from_env {
			Some(variable) => std::env::var(variable)
				.with_context(|| format!("environment variable {variable} is not set"))?,
			None => {
				if !crate::terminal::is_interactive() {
					bail!("no terminal to ask for the value; pass --from-env <VAR>");
				}
				prompt_hidden(
					format!("Value of {}: ", self.name),
					"paste the value on one line, or pass --from-env <VAR>",
				)
				.await?
			}
		};
		if value.is_empty() {
			bail!("the value of {} is empty", self.name);
		}
		check_value_size(&self.name, &value)?;

		let manifest = manifest(&self.name, &namespace, &value)?;
		tool_output(
			"kubectl",
			&kube.kubectl(&[
				"apply",
				"--server-side",
				"--force-conflicts",
				"--field-manager=rivet-byoc",
				"-f",
				"-",
			]),
			Some(manifest.to_string().as_bytes()),
		)
		.await
		.with_context(|| format!("store secret {}", self.name))?;

		if previous.is_none() {
			let flag = &resolved.flag;
			eprintln!(
				"Created secret {}. Give it to your app with: rivet byoc deploy{flag} --secret {}",
				self.name, self.name
			);
			return Ok(());
		}
		for user in &using {
			let target = format!("deployment/{}", user.deployment);
			tool_output(
				"kubectl",
				&kube.kubectl(&["rollout", "restart", &target, "--namespace", &namespace]),
				None,
			)
			.await
			.with_context(|| format!("restart node pool {}", user.label))?;
		}
		if using.is_empty() {
			eprintln!("Updated secret {}. No node pool uses it yet.", self.name);
		} else {
			let pools = if using.len() == 1 {
				"node pool"
			} else {
				"node pools"
			};
			eprintln!(
				"Updated secret {}. Restarting {pools} {} onto the new value.",
				self.name,
				labels(&using).join(", ")
			);
		}
		Ok(())
	}
}

impl ListOpts {
	async fn execute(self) -> Result<()> {
		let resolved = self.target.resolve(true).await?;
		let (kube, namespace, _) = reach_cluster(&resolved).await?;
		let selector = format!("app.kubernetes.io/managed-by={MANAGED_BY}");
		let output = tool_output(
			"kubectl",
			&kube.kubectl(&[
				"get",
				"secrets",
				"--namespace",
				&namespace,
				"-l",
				&selector,
				"-o",
				r#"jsonpath={range .items[*]}{.metadata.name}{"\t"}{.metadata.annotations.rivet\.dev/secret-name}{"\n"}{end}"#,
			]),
			None,
		)
		.await?;
		let secrets: Vec<(String, String)> = output
			.lines()
			.filter_map(|line| line.split_once('\t'))
			.map(|(object, name)| (object.to_owned(), name.to_owned()))
			.collect();
		if secrets.is_empty() {
			println!(
				"No secrets. Add one with: rivet byoc secret set <NAME>{}",
				resolved.flag
			);
			return Ok(());
		}
		let deployments = deployments(&kube, &namespace).await?;
		for (object, name) in secrets {
			let using = deployments_using(&deployments, &object);
			if using.is_empty() {
				println!("{name}");
			} else {
				println!("{name}  (used by {})", labels(&using).join(", "));
			}
		}
		Ok(())
	}
}

/// What `secret delete` asks before deleting the secret `name`.
pub fn delete_question(name: &str) -> String {
	format!("Delete secret {name}? Its value cannot be recovered.")
}

impl DeleteOpts {
	async fn execute(self) -> Result<()> {
		let object = object_name(&self.name)?;
		let resolved = self.target.resolve(true).await?;
		let (kube, namespace, _) = reach_cluster(&resolved).await?;
		if existing(&kube, &namespace, &object).await?.is_none() {
			bail!("there is no secret {}", self.name);
		}
		let using = deployments_using(&deployments(&kube, &namespace).await?, &object);
		if !using.is_empty() {
			bail!(
				"{}",
				in_use_message(&self.name, &labels(&using), &resolved.flag)
			);
		}
		if !self.yes {
			let confirmed =
				crate::terminal::confirm(&delete_question(&self.name), "delete the secret")?;
			if !confirmed {
				eprintln!("Not deleted.");
				return Ok(());
			}
		}
		tool(
			"kubectl",
			&kube.kubectl(&["delete", "secret", &object, "--namespace", &namespace]),
		)
		.await?;
		eprintln!("Deleted secret {}.", self.name);
		Ok(())
	}
}
