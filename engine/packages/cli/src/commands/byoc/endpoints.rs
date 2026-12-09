//! `rivet byoc endpoints`: the addresses of a cluster's Engine, region by region, and the DNS
//! records public access needs. Reads only the `deployment` output of the cluster's saved
//! Terraform state, so it needs no access to the cluster and changes nothing.

use anyhow::{Context, Result, bail};
use clap::Parser;
use serde_json::Value;

use super::{ClusterArgs, check_state_cluster, cluster, dns_records_text};

/// The Engine's Kubernetes Service and the port of its API.
const ENGINE_SERVICE: &str = "rivet-engine";
const ENGINE_PORT: u16 = 6420;

/// The Engine's namespace when the state names none, as in the kit's Terraform.
const DEFAULT_ENGINE_NAMESPACE: &str = "rivet";

#[derive(Parser)]
// It reads the Terraform state, so it refuses --kube-context; the help leaves it out.
#[command(mut_arg("kube_context", |arg| arg.hide(true)))]
pub struct EndpointsOpts {
	#[command(flatten)]
	target: ClusterArgs,
}

/// A public hostname and the record that points it at the cluster, from the state's
/// `dns_records`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicRecord {
	/// The hostname, without the trailing dot.
	pub host: String,
	/// `A`, `AAAA` or `CNAME`.
	pub kind: String,
	/// The record's values: addresses for `A` and `AAAA`, a hostname for `CNAME`.
	pub values: Vec<String>,
}

/// The records that point the cluster's public hostnames at it, from a `deployment` output's
/// `dns_records`. Certificate validation records (names starting with `_`) are left out, and a
/// private cluster has none.
pub fn public_records(deployment: &Value) -> Vec<PublicRecord> {
	let Some(records) = deployment.get("dns_records").and_then(Value::as_array) else {
		return Vec::new();
	};
	records
		.iter()
		.filter_map(|record| {
			let host = record["name"].as_str()?.trim_end_matches('.');
			let kind = record["type"].as_str()?;
			if host.is_empty() || host.starts_with('_') || !matches!(kind, "A" | "AAAA" | "CNAME") {
				return None;
			}
			let values = record["values"]
				.as_array()?
				.iter()
				.filter_map(Value::as_str)
				.map(|value| value.trim_end_matches('.').to_owned())
				.filter(|value| !value.is_empty())
				.collect::<Vec<_>>();
			(!values.is_empty()).then(|| PublicRecord {
				host: host.to_owned(),
				kind: kind.to_owned(),
				values,
			})
		})
		.collect()
}

/// One region's addresses.
#[derive(Debug, PartialEq, Eq)]
pub struct RegionEndpoints {
	/// The region's key in the cluster's settings.
	pub key: String,
	/// The cloud's region, such as `us-east-1`.
	pub region: String,
	pub leader: bool,
	/// The region's own public URL, when the cluster has public access.
	pub public: Option<String>,
	pub private: String,
	pub in_cluster: String,
}

/// The regions of a `deployment` output, leader first, then by key.
pub fn region_endpoints(deployment: &Value) -> Result<Vec<RegionEndpoints>> {
	let outdated = |what: &str| {
		format!(
			"the cluster's state has no deployment{what}; run rivet byoc setup to bring it up to date"
		)
	};
	let leader = deployment
		.get("leader")
		.and_then(Value::as_str)
		.with_context(|| outdated("/leader"))?;
	let regions = deployment
		.get("regions")
		.and_then(Value::as_object)
		.with_context(|| outdated("/regions"))?;
	let mut keys: Vec<&String> = regions.keys().collect();
	keys.sort_by_key(|key| (key.as_str() != leader, key.as_str()));
	let mut found = Vec::new();
	for key in keys {
		let region = &regions[key];
		let text = |field: &str| {
			region
				.get(field)
				.and_then(Value::as_str)
				.unwrap_or_default()
		};
		let private = text("private_endpoint");
		if private.is_empty() {
			bail!(outdated(&format!("/regions/{key}/private_endpoint")));
		}
		let actor = text("actor_endpoint");
		let namespace = match text("namespace") {
			"" => DEFAULT_ENGINE_NAMESPACE,
			namespace => namespace,
		};
		found.push(RegionEndpoints {
			key: key.clone(),
			region: text("region").to_owned(),
			leader: key == leader,
			public: actor.starts_with("https://").then(|| actor.to_owned()),
			private: private.to_owned(),
			in_cluster: format!(
				"http://{ENGINE_SERVICE}.{namespace}.svc.cluster.local:{ENGINE_PORT}"
			),
		});
	}
	if found.is_empty() {
		bail!(outdated("/regions"));
	}
	Ok(found)
}

/// What `rivet byoc endpoints` prints for a `deployment` output. It holds no secrets.
pub fn endpoints_text(deployment: &Value) -> Result<String> {
	let regions = region_endpoints(deployment)?;
	let mut text = String::new();
	// The hostnames serving every region, such as the global one in front of the regions' own.
	let regional: Vec<&str> = regions
		.iter()
		.filter_map(|region| region.public.as_deref())
		.filter_map(|url| url.strip_prefix("https://"))
		.collect();
	let mut shared: Vec<String> = Vec::new();
	for record in public_records(deployment) {
		if !regional.contains(&record.host.as_str()) && !shared.contains(&record.host) {
			shared.push(record.host);
		}
	}
	for host in &shared {
		text.push_str(&format!("Public, all regions: https://{host}\n"));
	}
	if !shared.is_empty() {
		text.push('\n');
	}
	for (index, region) in regions.iter().enumerate() {
		if index > 0 {
			text.push('\n');
		}
		let mut about = vec![region.region.as_str()];
		if region.leader {
			about.push("leader");
		}
		about.retain(|part| !part.is_empty());
		let about = if about.is_empty() {
			String::new()
		} else {
			format!(" ({})", about.join(", "))
		};
		text.push_str(&format!("Region {}{about}:\n", region.key));
		if let Some(public) = &region.public {
			text.push_str(&format!("  Public:           {public}\n"));
		}
		text.push_str(&format!("  Private network:  {}\n", region.private));
		text.push_str(&format!("  In the cluster:   {}\n", region.in_cluster));
	}
	if let Some(records) = dns_records_text(deployment) {
		text.push_str(&records);
		text.push('\n');
	}
	text.push_str(&format!(
		"\nFrom your machine, rivet byoc tunnel serves the control plane at http://127.0.0.1:{ENGINE_PORT}. rivet byoc token shows where the admin token is."
	));
	Ok(text)
}

impl EndpointsOpts {
	pub async fn execute(self) -> Result<()> {
		if self.target.kube_context.is_some() {
			bail!(
				"rivet byoc endpoints reads the cluster's Terraform state; name the cluster with --cluster or --state-bucket instead of --kube-context"
			);
		}
		let target = self.target.resolve(true).await?;
		let work = target
			.work
			.as_ref()
			.context("name the cluster with --cluster or --state-bucket")?;
		let state = work.state().await?;
		check_state_cluster(&state, &work.record)?;
		let text = endpoints_text(&cluster::deployment_from_state(&state)?)?;
		drop(target);

		println!("{text}");
		Ok(())
	}
}
