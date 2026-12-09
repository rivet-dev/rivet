//! `rivet byoc token`: where the cluster's admin token is. The kit keeps it in the cloud's secret
//! store (AWS Secrets Manager or Google Cloud Secret Manager), and the cluster's Terraform state
//! names the secret in its `deployment` output. Only the secret's name and a console link are
//! shown, never its value.

use anyhow::{Context, Result, bail};
use clap::Parser;
use url::form_urlencoded::byte_serialize;

use super::{Cloud, ClusterArgs, check_state_cluster, cluster};

#[derive(Parser)]
// It reads the Terraform state, so it refuses --kube-context; the help leaves it out.
#[command(mut_arg("kube_context", |arg| arg.hide(true)))]
pub struct TokenOpts {
	#[command(flatten)]
	target: ClusterArgs,
}

/// The secret holding a cluster's admin token.
#[derive(Debug, PartialEq, Eq)]
pub struct AdminSecret {
	pub cloud: Cloud,
	/// The secret's name, as the console shows it.
	pub name: String,
	/// The AWS region or Google Cloud project the secret is in.
	pub location: String,
	/// The secret's ARN on AWS, or its resource name (`projects/<project>/secrets/<name>`) on
	/// Google Cloud.
	pub id: String,
}

impl AdminSecret {
	/// The secret's page in the cloud console.
	pub fn console_url(&self) -> String {
		let name = encode(&self.name);
		let location = encode(&self.location);
		match self.cloud {
			Cloud::Aws => format!(
				"https://{location}.console.aws.amazon.com/secretsmanager/secret?name={name}&region={location}"
			),
			Cloud::Gcp => format!(
				"https://console.cloud.google.com/security/secret-manager/secret/{name}/versions?project={location}"
			),
		}
	}

	/// What `rivet byoc token` shows: the secret's name and its console link, never its value.
	pub fn describe(&self) -> String {
		let store = match self.cloud {
			Cloud::Aws => format!("AWS Secrets Manager ({})", self.location),
			Cloud::Gcp => format!("Google Cloud Secret Manager (project {})", self.location),
		};
		format!(
			"Your admin token is the secret {} in {store}:\n{}\nKeep it on your servers, never in a browser",
			self.name,
			self.console_url()
		)
	}
}

/// Percent-encodes `value` for a URL query or path segment.
fn encode(value: &str) -> String {
	byte_serialize(value.as_bytes()).collect()
}

/// The admin token's secret, from the `deployment` output of a cluster's Terraform state: on AWS
/// the leader region's `admin_secret` ARN, on Google Cloud the `admin_secret` resource name.
pub fn admin_secret(cloud: Cloud, deployment: &serde_json::Value) -> Result<AdminSecret> {
	let text = |pointer: &str| -> Result<String> {
		deployment
			.pointer(pointer)
			.and_then(serde_json::Value::as_str)
			.filter(|value| !value.is_empty())
			.map(str::to_owned)
			.with_context(|| {
				format!(
					"the cluster's state has no deployment{pointer}; run rivet byoc setup to bring it up to date"
				)
			})
	};
	match cloud {
		Cloud::Aws => {
			let leader = text("/leader")?;
			let arn = text(&format!("/regions/{leader}/admin_secret"))?;
			let (region, name) = parse_secret_arn(&arn)?;
			Ok(AdminSecret {
				cloud,
				name,
				location: region,
				id: arn,
			})
		}
		Cloud::Gcp => {
			let id = text("/admin_secret")?;
			let (project, name) = match id.split('/').collect::<Vec<_>>().as_slice() {
				["projects", project, "secrets", name]
					if !project.is_empty() && !name.is_empty() =>
				{
					((*project).to_owned(), (*name).to_owned())
				}
				_ => bail!("the cluster's admin secret {id} is not a Secret Manager secret name"),
			};
			Ok(AdminSecret {
				cloud,
				name,
				location: project,
				id,
			})
		}
	}
}

/// The region and name of a Secrets Manager ARN,
/// `arn:<partition>:secretsmanager:<region>:<account>:secret:<name>-<6 characters>`.
pub fn parse_secret_arn(arn: &str) -> Result<(String, String)> {
	let invalid =
		|| anyhow::anyhow!("the cluster's admin secret {arn} is not a Secrets Manager ARN");
	let parts: Vec<&str> = arn.splitn(7, ':').collect();
	let ["arn", _, "secretsmanager", region, _, "secret", full] = parts.as_slice() else {
		return Err(invalid());
	};
	// Secrets Manager adds a hyphen and six random characters to the name in the ARN.
	let split = full.len().checked_sub(7).ok_or_else(invalid)?;
	if region.is_empty()
		|| split == 0
		|| !full.is_char_boundary(split)
		|| &full[split..split + 1] != "-"
	{
		return Err(invalid());
	}
	Ok(((*region).to_owned(), full[..split].to_owned()))
}

impl TokenOpts {
	pub async fn execute(self) -> Result<()> {
		if self.target.kube_context.is_some() {
			bail!(
				"rivet byoc token finds the token through the cluster's Terraform state; name the cluster with --cluster or --state-bucket instead of --kube-context"
			);
		}
		let target = self.target.resolve(true).await?;
		let work = target
			.work
			.as_ref()
			.context("name the cluster with --cluster or --state-bucket")?;
		let state = work.state().await?;
		check_state_cluster(&state, &work.record)?;
		let secret = admin_secret(work.cloud(), &cluster::deployment_from_state(&state)?)?;
		drop(target);

		println!("{}", secret.describe());
		Ok(())
	}
}
