//! `rivet byoc install-code`: a one-time install code for a cluster that exists in Rivet, for
//! Terraform users to pass to `terraform apply` as `RIVET_BYOC_INSTALL_CODE`. Needs only the Rivet
//! login, no state bucket or Terraform state. Only the code goes to stdout, so `$(...)` takes it.

use anyhow::Result;
use clap::Parser;

use super::api::{Rivet, cluster_not_found};
use super::{INSTALL_CODE, cloud_api_origin};

#[derive(Parser)]
pub struct InstallCodeOpts {
	/// The cluster by name, as created in the Rivet dashboard. Defaults to your only cluster, or
	/// asks.
	#[arg(long, env = "RIVET_CLUSTER")]
	cluster: Option<String>,
	/// The Rivet organization, when your login belongs to several.
	#[arg(long, env = "RIVET_ORG")]
	org: Option<String>,
	/// The Rivet Cloud API, for a Rivet test environment. Defaults to production.
	#[arg(long, value_name = "URL", hide = true)]
	cloud_api: Option<String>,
}

/// What the command fails with when Rivet has no cluster named `cluster`: it never creates one.
pub fn not_found_message(cluster: &str) -> String {
	format!(
		"{} Create it in the Rivet dashboard first.",
		cluster_not_found(cluster)
	)
}

/// The hint printed to stderr after the code.
pub fn hint() -> String {
	format!(
		"It works once and expires in 2 hours; pass it to rivet byoc setup or terraform apply as {INSTALL_CODE}."
	)
}

impl InstallCodeOpts {
	pub async fn execute(self) -> Result<()> {
		let cloud_api = match &self.cloud_api {
			Some(url) => cloud_api_origin(url)?,
			None => crate::DEFAULT_CLOUD_API.to_owned(),
		};
		let with_hint = |error: anyhow::Error| match &self.cluster {
			Some(name) if error.to_string() == cluster_not_found(name) => {
				anyhow::anyhow!(not_found_message(name))
			}
			_ => error,
		};
		let rivet = Rivet::require(&cloud_api, self.org.as_deref(), self.cluster.as_deref())
			.await
			.map_err(with_hint)?;
		let cluster = match &self.cluster {
			Some(name) => rivet.cluster(name).await.map_err(with_hint)?.name,
			None => rivet.pick_cluster().await?.name,
		};
		let code = rivet.create_install_code(&cluster).await?;

		println!("{code}");
		eprintln!("{}", hint());
		Ok(())
	}
}
