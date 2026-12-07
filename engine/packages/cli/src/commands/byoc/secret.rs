//! `rivet byoc secret`: secrets for actor nodes, kept as Kubernetes Secrets in the actor node
//! namespace and given to an app with `rivet byoc deploy --secret`. A value is read from a hidden
//! prompt or an environment variable and reaches kubectl only on its stdin, so it never appears in
//! a command line, the output or the kit.

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};

use super::{Kube, kits, reach_cluster, tool, tool_output};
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
pub struct SecretOpts {
	#[command(subcommand)]
	command: SecretCommand,
}

#[derive(Subcommand)]
enum SecretCommand {
	/// Set a secret's value, creating the secret when it does not exist. Node pools whose deploy
	/// uses it restart onto the new value.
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
	#[command(flatten)]
	target: kits::ClusterArgs,
}

#[derive(Parser)]
struct ListOpts {
	#[command(flatten)]
	target: kits::ClusterArgs,
}

#[derive(Parser)]
struct DeleteOpts {
	/// The secret's name.
	name: String,
	#[command(flatten)]
	target: kits::ClusterArgs,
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

/// The names of the Deployments in `deployments` (`kubectl get deployments -o json`) whose pods
/// read the Secret `object`, through an env `secretKeyRef` or an `envFrom` `secretRef`.
pub fn deployments_using(deployments: &Value, object: &str) -> Vec<String> {
	let mut names: Vec<String> = deployments["items"]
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
		.filter_map(|deployment| deployment.pointer("/metadata/name").and_then(Value::as_str))
		.map(str::to_owned)
		.collect();
	names.sort();
	names
}

/// Why `secret set name` is refused when the secret `owner` already holds its place: names that
/// differ only in case are the same secret.
pub fn collision_message(owner: &str, name: &str) -> String {
	format!(
		"secret {owner} already exists, and {name} counts as the same secret since the names differ only in case; use {owner}, or pick another name"
	)
}

/// Why `secret delete name` is refused while the node pools `using` read it. `flag` names the
/// cluster as [`kits::Resolved::flag`] does.
pub fn in_use_message(name: &str, using: &[String], flag: &str) -> String {
	let (pools, them) = match using {
		[pool] => (format!("node pool {pool} reads"), "it"),
		_ => (format!("node pools {} read", using.join(", ")), "each"),
	};
	format!(
		"{pools} secret {name}. Deploy {them} again with --secret for only the secrets to keep; a pool that reads no other secret must be deleted with rivet byoc nodes delete --pool <pool>{flag} and deployed again without it"
	)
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
		let resolved = self.target.resolve()?;
		let (kube, namespace, _) = reach_cluster(&resolved).await?;
		let previous = existing(&kube, &namespace, &object).await?;
		if let Some(owner) = previous.as_ref().and_then(annotated_name)
			&& owner != self.name
		{
			bail!("{}", collision_message(owner, &self.name));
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
		let using = deployments_using(&deployments(&kube, &namespace).await?, &object);
		for deployment in &using {
			let target = format!("deployment/{deployment}");
			tool_output(
				"kubectl",
				&kube.kubectl(&["rollout", "restart", &target, "--namespace", &namespace]),
				None,
			)
			.await
			.with_context(|| format!("restart node pool {deployment}"))?;
		}
		if using.is_empty() {
			eprintln!("Updated secret {}. No node pool uses it yet.", self.name);
		} else {
			eprintln!(
				"Updated secret {}. Restarting node pools {} onto the new value.",
				self.name,
				using.join(", ")
			);
		}
		Ok(())
	}
}

impl ListOpts {
	async fn execute(self) -> Result<()> {
		let resolved = self.target.resolve()?;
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
				println!("{name}  (used by {})", using.join(", "));
			}
		}
		Ok(())
	}
}

impl DeleteOpts {
	async fn execute(self) -> Result<()> {
		let object = object_name(&self.name)?;
		let resolved = self.target.resolve()?;
		let (kube, namespace, _) = reach_cluster(&resolved).await?;
		if existing(&kube, &namespace, &object).await?.is_none() {
			bail!("there is no secret {}", self.name);
		}
		let using = deployments_using(&deployments(&kube, &namespace).await?, &object);
		if !using.is_empty() {
			bail!("{}", in_use_message(&self.name, &using, &resolved.flag));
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
