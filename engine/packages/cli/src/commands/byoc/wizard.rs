//! The questions `rivet byoc setup` asks on a kit's first setup, while its `terraform.tfvars.json`
//! still holds the kit's placeholders: the cloud, the account or project, the region and how the
//! Engine is reached. The cluster's name comes from the install code. Flags answer the questions
//! for scripts and agents; without a terminal, a missing answer fails naming its flag.

use anyhow::{Context, Result, bail};
use inquire::{Confirm, Select};

use super::{Cloud, tool_output};

/// AWS regions offering EKS Auto Mode with at least three availability zones for every account,
/// the five most used first. us-west-1 is left out: newer accounts get only two of its zones.
/// Sources: the EKS service endpoints page, the EKS Auto Mode launch announcement ("all AWS
/// Regions, except AWS GovCloud (US) and China") and the AWS Regions page.
pub const AWS_REGIONS: &[&str] = &[
	"us-east-1",
	"us-east-2",
	"us-west-2",
	"eu-west-1",
	"eu-central-1",
	"af-south-1",
	"ap-east-1",
	"ap-east-2",
	"ap-south-1",
	"ap-south-2",
	"ap-southeast-1",
	"ap-southeast-2",
	"ap-southeast-3",
	"ap-southeast-4",
	"ap-southeast-5",
	"ap-southeast-6",
	"ap-southeast-7",
	"ap-northeast-1",
	"ap-northeast-2",
	"ap-northeast-3",
	"ca-central-1",
	"ca-west-1",
	"eu-central-2",
	"eu-north-1",
	"eu-south-1",
	"eu-south-2",
	"eu-west-2",
	"eu-west-3",
	"il-central-1",
	"me-central-1",
	"me-south-1",
	"mx-central-1",
	"sa-east-1",
];

/// AWS regions that must be enabled in the account before use (regions launched after March 2019).
pub const AWS_OPT_IN_REGIONS: &[&str] = &[
	"af-south-1",
	"ap-east-1",
	"ap-east-2",
	"ap-south-2",
	"ap-southeast-3",
	"ap-southeast-4",
	"ap-southeast-5",
	"ap-southeast-6",
	"ap-southeast-7",
	"ca-west-1",
	"eu-central-2",
	"eu-south-1",
	"eu-south-2",
	"il-central-1",
	"me-central-1",
	"me-south-1",
	"mx-central-1",
];

/// Google Cloud regions where GKE Autopilot and the rest of the cluster's services run for any
/// project, the five most used first. me-central2 is left out: only customers in Saudi Arabia
/// buying through Google's reseller there can use it.
pub const GCP_REGIONS: &[&str] = &[
	"us-central1",
	"us-east1",
	"us-east4",
	"europe-west1",
	"europe-west4",
	"africa-south1",
	"asia-east1",
	"asia-east2",
	"asia-northeast1",
	"asia-northeast2",
	"asia-northeast3",
	"asia-south1",
	"asia-south2",
	"asia-southeast1",
	"asia-southeast2",
	"asia-southeast3",
	"australia-southeast1",
	"australia-southeast2",
	"europe-central2",
	"europe-north1",
	"europe-north2",
	"europe-southwest1",
	"europe-west10",
	"europe-west12",
	"europe-west2",
	"europe-west3",
	"europe-west6",
	"europe-west8",
	"europe-west9",
	"me-central1",
	"me-west1",
	"northamerica-northeast1",
	"northamerica-northeast2",
	"northamerica-south1",
	"southamerica-east1",
	"southamerica-west1",
	"us-east5",
	"us-south1",
	"us-west1",
	"us-west2",
	"us-west3",
	"us-west4",
];

/// How the region list shows `region`: its code, and on AWS a note for opt-in regions.
pub fn region_label(cloud: Cloud, region: &str) -> String {
	if cloud == Cloud::Aws && AWS_OPT_IN_REGIONS.contains(&region) {
		format!("{region} (opt-in: enable it in your AWS account first)")
	} else {
		region.to_owned()
	}
}

pub fn regions(cloud: Cloud) -> &'static [&'static str] {
	match cloud {
		Cloud::Aws => AWS_REGIONS,
		Cloud::Gcp => GCP_REGIONS,
	}
}

/// Whether `tfvars` still holds one of the kit's `<PLACEHOLDER>` values, so the first setup must
/// ask for the settings.
pub fn needs_setup(tfvars: &serde_json::Value) -> bool {
	tfvars.as_object().is_some_and(|inputs| {
		inputs.values().any(|value| {
			value
				.as_str()
				.is_some_and(|text| text.starts_with('<') && text.ends_with('>'))
		})
	})
}

/// The settings the wizard fills in.
#[derive(Debug, PartialEq, Eq)]
pub struct Settings {
	pub cluster: String,
	pub account: String,
	pub region: String,
	/// The public hostname, or `None` for private access.
	pub public_hostname: Option<String>,
	pub name: String,
}

/// What flags already answered, or what an earlier run of the wizard saved.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Given {
	pub account: Option<String>,
	pub region: Option<String>,
	pub public_hostname: Option<String>,
	pub private: bool,
}

/// The answers an earlier run saved in `tfvars`, as the defaults when the wizard runs again
/// because that apply did not finish creating the cluster. Nothing for the kit's template.
pub fn saved(cloud: Cloud, tfvars: &serde_json::Value) -> Given {
	if needs_setup(tfvars) {
		return Given::default();
	}
	let text = |key: &str| {
		tfvars
			.get(key)
			.and_then(serde_json::Value::as_str)
			.filter(|value| !value.is_empty())
			.map(str::to_owned)
	};
	let region = tfvars
		.get("regions")
		.and_then(serde_json::Value::as_object)
		.and_then(|regions| regions.values().next())
		.and_then(|entry| entry.get("region"))
		.and_then(serde_json::Value::as_str)
		.map(str::to_owned);
	let account_key = match cloud {
		Cloud::Aws => "aws_account_id",
		Cloud::Gcp => "gcp_project_id",
	};
	let access = text("rivet_endpoint_access");
	Given {
		account: text(account_key),
		region,
		public_hostname: text("rivet_hostname").filter(|_| access.as_deref() == Some("public")),
		private: access.as_deref() == Some("private"),
	}
}

/// The longest deployment `name` each cloud's Terraform accepts.
fn max_name_len(cloud: Cloud) -> usize {
	match cloud {
		Cloud::Aws => 25,
		Cloud::Gcp => 20,
	}
}

/// The deployment name for `cluster`: the cluster name when it fits the cloud's rule (a lowercase
/// letter, then letters, digits and hyphens), else `rivet-` and as much of it as fits.
pub fn default_name(cloud: Cloud, cluster: &str) -> String {
	let max = max_name_len(cloud);
	let fits = |name: &str| {
		(3..=max).contains(&name.len())
			&& name.starts_with(|first: char| first.is_ascii_lowercase())
			&& name
				.bytes()
				.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
	};
	if fits(cluster) {
		return cluster.to_owned();
	}
	let mut name = format!("rivet-{cluster}");
	name.truncate(max);
	let name = name.trim_end_matches('-').to_owned();
	if fits(&name) {
		name
	} else {
		"rivet".to_owned()
	}
}

/// The help line under the public hostname prompt.
pub const HOSTNAME_HELP: &str = "A subdomain you own. Example: rivet.example.com";

/// The hint under the public hostname prompt for a value that is not a valid hostname.
pub const HOSTNAME_HINT: &str =
	"a lowercase subdomain such as rivet.mycompany.com, not a bare domain";

/// The public hostname prompt's hint for the trimmed `value`, or `None` when it is valid.
pub fn hostname_hint(value: &str) -> Option<&'static str> {
	if valid_hostname(value) {
		None
	} else {
		Some(HOSTNAME_HINT)
	}
}

/// Whether `hostname` is a lowercase subdomain such as `rivet.mycompany.com`. A bare domain is
/// refused: the regional name is the first label plus `-<region>` under the same domain, so
/// `mycompany.com` would need `mycompany-us-east1.com`, a domain the customer does not own.
pub fn valid_hostname(hostname: &str) -> bool {
	let labels: Vec<&str> = hostname.split('.').collect();
	hostname.len() <= 253
		&& labels.len() >= 3
		&& labels.iter().all(|label| {
			!label.is_empty()
				&& label.len() <= 63
				&& !label.starts_with('-')
				&& !label.ends_with('-')
				&& label
					.bytes()
					.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
		})
}

/// The regional hostname setup creates next to the public `hostname` for `region`, as the kit's
/// Terraform builds it: the first label plus `-<regions key>` under the same domain, such as
/// `rivet-us-east1.mycompany.com` for `rivet.mycompany.com` (see [`region_key`]).
pub fn regional_hostname(hostname: &str, region: &str) -> String {
	let (first, rest) = hostname.split_once('.').unwrap_or((hostname, ""));
	format!("{first}-{}.{rest}", region_key(region))
}

/// The deployment `name` the kit ships with; a different value is the customer's own choice.
const KIT_DEFAULT_NAME: &str = "rivet-prod";

/// The longest `regions` key the Terraform accepts.
const MAX_REGION_KEY_LEN: usize = 20;

/// The `regions` key for `region`: the region itself, or `primary` when it is too long.
pub fn region_key(region: &str) -> String {
	if region.len() <= MAX_REGION_KEY_LEN {
		region.to_owned()
	} else {
		"primary".to_owned()
	}
}

/// The settings inside the template's region entry that point at existing resources, such as
/// `existing_kubernetes`.
pub fn existing_settings(template: &serde_json::Value) -> Vec<String> {
	template
		.get("regions")
		.and_then(serde_json::Value::as_object)
		.into_iter()
		.flat_map(|regions| regions.values())
		.filter_map(serde_json::Value::as_object)
		.flat_map(|entry| entry.keys())
		.filter(|key| key.starts_with("existing_"))
		.cloned()
		.collect()
}

/// `template` with the wizard's settings written over its placeholders. Every other setting keeps
/// its value: the region entry keeps settings such as `existing_kubernetes` and is re-keyed to
/// the chosen region, and a `name` the customer changed from the kit's default is kept.
pub fn fill_tfvars(
	template: &serde_json::Value,
	cloud: Cloud,
	settings: &Settings,
) -> serde_json::Value {
	let mut inputs = template.clone();
	let mut entry = template
		.get("regions")
		.and_then(serde_json::Value::as_object)
		.and_then(|regions| regions.values().next())
		.and_then(serde_json::Value::as_object)
		.cloned()
		.unwrap_or_default();
	entry.insert("region".into(), settings.region.clone().into());
	// A name an earlier run of the wizard chose for the cluster is not the customer's own choice.
	let chosen_before = template
		.get("rivet_cluster")
		.and_then(serde_json::Value::as_str)
		.map(|cluster| default_name(cloud, cluster));
	let name = match template.get("name").and_then(serde_json::Value::as_str) {
		Some(name)
			if name != KIT_DEFAULT_NAME
				&& !name.starts_with('<')
				&& !name.is_empty()
				&& chosen_before.as_deref() != Some(name) =>
		{
			name.to_owned()
		}
		_ => settings.name.clone(),
	};
	let account_key = match cloud {
		Cloud::Aws => "aws_account_id",
		Cloud::Gcp => "gcp_project_id",
	};
	inputs[account_key] = settings.account.clone().into();
	inputs["rivet_cluster"] = settings.cluster.clone().into();
	inputs["name"] = name.into();
	inputs["regions"] = serde_json::json!({ region_key(&settings.region): entry });
	match &settings.public_hostname {
		Some(hostname) => {
			inputs["rivet_endpoint_access"] = "public".into();
			inputs["rivet_hostname"] = hostname.clone().into();
		}
		None => {
			inputs["rivet_endpoint_access"] = "private".into();
			if let Some(object) = inputs.as_object_mut() {
				object.remove("rivet_hostname");
			}
		}
	}
	inputs
}

/// A non-empty trimmed line of a tool's output, or `None`.
async fn first_line(program: &str, args: &[&str]) -> Option<String> {
	let output = tool_output(program, args, None).await.ok()?;
	let line = output.lines().next()?.trim().to_owned();
	(!line.is_empty() && line != "(unset)").then_some(line)
}

/// The region the cloud CLI is set to use, as the default choice.
async fn configured_region(cloud: Cloud) -> Option<String> {
	match cloud {
		Cloud::Aws => first_line("aws", &["configure", "get", "region"]).await,
		Cloud::Gcp => first_line("gcloud", &["config", "get", "compute/region"]).await,
	}
}

/// Asks which cloud to use.
pub fn ask_cloud() -> Result<Cloud> {
	let choice = Select::new("Cloud:", vec!["AWS", "Google Cloud"])
		.prompt()
		.context("choose the cloud")?;
	Ok(if choice == "AWS" {
		Cloud::Aws
	} else {
		Cloud::Gcp
	})
}

/// What setup fails with on AWS without a terminal and without --account.
pub const AWS_ACCOUNT_NEEDED: &str = "pass --account with the AWS account id; without a terminal to confirm on, setup does not pick your current AWS login's account";

/// The account or project: the flag's, else on AWS the signed-in account confirmed, and on Google
/// Cloud a project picked from those the login can see. Without a terminal, the saved one, else
/// an error asking for --account.
async fn account(
	cloud: Cloud,
	given: Option<String>,
	saved: Option<String>,
	interactive: bool,
) -> Result<String> {
	if let Some(account) = given {
		return Ok(account);
	}
	if !interactive && let Some(account) = saved {
		return Ok(account);
	}
	match cloud {
		// Without a terminal to confirm on, the current login's account is never taken silently:
		// it may not be the account the cluster is meant for.
		Cloud::Aws if !interactive => bail!("{AWS_ACCOUNT_NEEDED}"),
		Cloud::Aws => {
			let account = first_line(
				"aws",
				&[
					"sts",
					"get-caller-identity",
					"--query",
					"Account",
					"--output",
					"text",
					"--no-cli-pager",
				],
			)
			.await
			.context("no AWS login; run aws sso login (or aws configure), or pass --account")?;
			if interactive
				&& !Confirm::new(&format!("Create the cluster in AWS account {account}?"))
					.with_default(true)
					.with_help_message("This is the account of your current AWS login. To use another, set AWS_PROFILE and run again.")
					.prompt()?
			{
				bail!("set AWS_PROFILE to the account you want, or pass --account, and run again");
			}
			Ok(account)
		}
		Cloud::Gcp => {
			if !interactive {
				bail!("pass --account with the Google Cloud project id");
			}
			let current = match saved {
				Some(saved) => Some(saved),
				None => first_line("gcloud", &["config", "get", "project"]).await,
			};
			let listed = tool_output(
				"gcloud",
				&[
					"projects",
					"list",
					"--format=value(projectId)",
					"--sort-by=projectId",
				],
				None,
			)
			.await
			.context("list your Google Cloud projects; run gcloud auth login, or pass --account")?;
			let projects: Vec<String> = listed
				.lines()
				.map(str::trim)
				.filter(|line| !line.is_empty())
				.map(str::to_owned)
				.collect();
			if projects.is_empty() {
				bail!("your Google Cloud login sees no project; create one, or pass --account");
			}
			let start = current
				.as_ref()
				.and_then(|current| projects.iter().position(|project| project == current))
				.unwrap_or(0);
			Ok(Select::new("Google Cloud project:", projects)
				.with_starting_cursor(start)
				.prompt()
				.context("choose the project")?)
		}
	}
}

/// Asks for, or takes from flags, everything the first setup needs besides the install code.
/// `saved` holds an earlier run's answers: the defaults on a terminal, the answers without one.
pub async fn settings(
	cloud: Cloud,
	cluster: &str,
	given: Given,
	saved: Given,
	interactive: bool,
) -> Result<Settings> {
	let account = account(cloud, given.account, saved.account, interactive).await?;

	let region = match given
		.region
		.or_else(|| (!interactive).then_some(saved.region.clone()).flatten())
	{
		Some(region) => {
			if !regions(cloud).contains(&region.as_str()) {
				bail!(
					"--region {region} is not a {} region Rivet supports",
					cloud.name()
				);
			}
			region
		}
		None if interactive => {
			let codes = regions(cloud);
			let options: Vec<String> = codes
				.iter()
				.map(|region| region_label(cloud, region))
				.collect();
			let preferred = match saved.region {
				Some(region) => Some(region),
				None => configured_region(cloud).await,
			};
			let start = preferred
				.and_then(|preferred| codes.iter().position(|region| *region == preferred))
				.unwrap_or(0);
			let chosen = Select::new("Region:", options)
				.with_starting_cursor(start)
				.with_help_message("Type to filter. The cluster serves one region.")
				.prompt()
				.context("choose the region")?;
			chosen.split(' ').next().unwrap_or_default().to_owned()
		}
		None => bail!("pass --region"),
	};

	let (given_public, given_private) = match (given.public_hostname, given.private) {
		(None, false) if !interactive => (saved.public_hostname.clone(), saved.private),
		answered => answered,
	};
	let public_hostname = match (given_public, given_private) {
		(Some(_), true) => bail!("pass --public or --private, not both"),
		(Some(hostname), false) => Some(hostname),
		(None, true) => None,
		(None, false) if interactive => {
			let public = Select::new(
				"How do your apps reach Rivet?",
				vec![
					"Public: over HTTPS at a hostname you own",
					"Private: only from inside your cloud network",
				],
			)
			.with_starting_cursor(usize::from(saved.private))
			.prompt()
			.context("choose the access")?
			.starts_with("Public");
			if public {
				let hostname = crate::text_prompt::run(
					"Public hostname",
					HOSTNAME_HELP,
					saved.public_hostname.as_deref().unwrap_or_default(),
					hostname_hint,
				)?
				.unwrap_or_else(|| crate::target::cancelled());
				eprintln!("\x1b[32m✔\x1b[0m Public hostname: {hostname}");
				Some(hostname)
			} else {
				None
			}
		}
		(None, false) => bail!("pass --private, or --public <hostname>"),
	};
	if let Some(hostname) = &public_hostname
		&& !valid_hostname(hostname)
	{
		bail!(
			"--public {hostname} is not a lowercase subdomain such as rivet.mycompany.com (a bare domain cannot get its regional name)"
		);
	}
	if let Some(hostname) = &public_hostname {
		let regional = regional_hostname(hostname, &region);
		if regional.split('.').next().unwrap_or_default().len() > 63 || regional.len() > 253 {
			bail!(
				"--public {hostname} is too long for its regional hostname {regional}: a DNS label is at most 63 characters; use a shorter first label"
			);
		}
	}

	Ok(Settings {
		cluster: cluster.to_owned(),
		account,
		region,
		public_hostname,
		name: default_name(cloud, cluster),
	})
}

/// Shows `settings` and asks to go on.
pub fn confirm(cloud: Cloud, settings: &Settings, template: &serde_json::Value) -> Result<bool> {
	let account_label = match cloud {
		Cloud::Aws => "AWS account",
		Cloud::Gcp => "Google Cloud project",
	};
	eprintln!();
	eprintln!("  Rivet cluster:  {}", settings.cluster);
	eprintln!("  {account_label}: {}", settings.account);
	eprintln!("  Region:         {}", settings.region);
	match &settings.public_hostname {
		Some(hostname) => eprintln!("  Access:         public at {hostname}"),
		None => eprintln!("  Access:         private"),
	}
	let existing = existing_settings(template);
	if !existing.is_empty() {
		eprintln!("  Uses existing:  {}", existing.join(", "));
	}
	eprintln!();
	match Confirm::new("Save these settings and create the cluster?")
		.with_default(true)
		.prompt()
	{
		// Esc or Ctrl+C answers no.
		Err(error) if super::prompt_cancelled(&error) => Ok(false),
		answer => Ok(answer?),
	}
}
