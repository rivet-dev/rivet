//! The cluster's state bucket, in the customer's cloud: the shared copy of the cluster's Terraform
//! root (`folder.tar.gz`), its state (under `state/`, written by Terraform's backend), its record
//! (`cluster.json`) and the operator image archive of each release it ran (under `operator/`).
//! Every call goes through the cloud's own CLI (`gcloud storage` or `aws s3api`) with the user's
//! login, like the rest of `rivet byoc`.
//!
//! The two shared objects are written with a precondition (a GCS generation or an S3 ETag read
//! before Terraform ran), so a racing upload fails instead of overwriting the other one.

use std::path::Path;

use anyhow::{Context, Result, bail};

use super::{Cloud, cluster, tool_output};

/// The Terraform state on S3, under the backend's `state` prefix as on GCS.
pub const STATE_KEY: &str = "state/default.tfstate";

/// Where Terraform's backend keeps the state and its lock.
pub const STATE_PREFIX: &str = "state/";

/// The lock files Terraform's backends write next to the state: GCS's under the `state` prefix,
/// and S3's `use_lockfile` lock beside [`STATE_KEY`].
pub const STATE_LOCK_KEYS: &[&str] = &["state/default.tflock", "state/default.tfstate.tflock"];

/// The snapshot of the cluster's Terraform root.
pub const FOLDER_KEY: &str = "folder.tar.gz";

/// The cluster record, the same fields as the root's `.rivet-cluster.json`.
pub const CLUSTER_KEY: &str = "cluster.json";

/// Where the operator image archives are kept, one per archive by its SHA-256. The snapshot leaves
/// the archive out, as it is large and only changes with the release.
pub const OPERATOR_PREFIX: &str = "operator/";

/// A state bucket in a cloud.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bucket {
	pub cloud: Cloud,
	pub name: String,
	/// The AWS region the bucket is in, when known. S3 calls go to it.
	pub region: Option<String>,
}

/// What looking a bucket up found.
#[derive(Debug, PartialEq, Eq)]
pub enum Lookup {
	Missing,
	/// The bucket exists but the login cannot read it.
	NoAccess,
	Found,
}

/// What an object must be for a write to go ahead.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Expected {
	/// The object must not exist yet.
	Absent,
	/// The object must still be this version: a GCS generation or an S3 ETag.
	Version(String),
}

impl Expected {
	pub fn of(version: Option<String>) -> Self {
		match version {
			Some(version) => Self::Version(version),
			None => Self::Absent,
		}
	}
}

/// What a write fails with when the object changed since it was read.
pub const CONFLICT: &str = "changed in the bucket since this run read it";

/// The bucket a `gs://<name>` or `s3://<name>` URL names, as Rivet Cloud stores it and
/// `--state-bucket` takes it.
pub fn parse(url: &str) -> Result<Bucket> {
	let trimmed = url.trim().trim_end_matches('/');
	let (cloud, name) = if let Some(name) = trimmed.strip_prefix("gs://") {
		(Cloud::Gcp, name)
	} else if let Some(name) = trimmed.strip_prefix("s3://") {
		(Cloud::Aws, name)
	} else {
		bail!("{url} is not a state bucket: name it as gs://<name> or s3://<name>");
	};
	if !valid_bucket_name(name) {
		bail!(
			"{url} is not a state bucket name: 3 to 63 lowercase letters, digits and hyphens, starting and ending with a letter or digit"
		);
	}
	Ok(Bucket::new(cloud, name))
}

/// Whether `name` is valid for both GCS and S3, as Rivet Cloud checks it.
pub fn valid_bucket_name(name: &str) -> bool {
	let bytes = name.as_bytes();
	let (Some(first), Some(last)) = (bytes.first(), bytes.last()) else {
		return false;
	};
	let edge = |byte: &u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
	let reserved_prefix = ["goog", "xn--", "sthree-", "amzn-s3-demo-"]
		.iter()
		.any(|prefix| name.starts_with(prefix));
	let reserved_suffix = ["-s3alias", "--ol-s3", "--x-s3", "--table-s3"]
		.iter()
		.any(|suffix| name.ends_with(suffix));
	(3..=63).contains(&bytes.len())
		&& edge(first)
		&& edge(last)
		&& bytes.iter().all(|byte| edge(byte) || *byte == b'-')
		&& !reserved_prefix
		&& !reserved_suffix
		&& google_like(name).is_none()
}

/// Where `name` first holds "google" or a close misspelling GCS refuses too, such as "g00gle":
/// `g[o0]{2,}g+[l1i]`, as Rivet Cloud checks it. Returns the match's start and end.
fn google_like(name: &str) -> Option<(usize, usize)> {
	let bytes = name.as_bytes();
	// How many bytes from `at` on match `matches`.
	let run = |at: usize, matches: fn(u8) -> bool| {
		bytes
			.get(at..)
			.unwrap_or_default()
			.iter()
			.take_while(|byte| matches(**byte))
			.count()
	};
	(0..bytes.len()).find_map(|start| {
		if bytes[start] != b'g' {
			return None;
		}
		let os = run(start + 1, |byte| byte == b'o' || byte == b'0');
		let gs = run(start + 1 + os, |byte| byte == b'g');
		let end = start + 1 + os + gs;
		let ends_well = matches!(bytes.get(end), Some(b'l' | b'1' | b'i'));
		if os >= 2 && gs > 0 && ends_well {
			Some((start, end + 1))
		} else {
			None
		}
	})
}

/// The state bucket the creation flow creates for a cluster: `rivet-byoc-<name>-<the last 8
/// characters of its id>`, with any "google"-like part of the name taken out and the name cut so
/// the whole fits in 63 characters.
pub fn auto_name(cluster: &str, cluster_id: &str) -> String {
	const PREFIX: &str = "rivet-byoc-";
	let id: String = cluster_id
		.chars()
		.filter(char::is_ascii_alphanumeric)
		.collect::<String>()
		.to_ascii_lowercase();
	let id = &id[id.len().saturating_sub(8)..];

	let mut name = cluster.to_ascii_lowercase();
	// The match and an "e" right after it go, so "google" leaves nothing behind.
	while let Some((start, mut end)) = google_like(&name) {
		if name.as_bytes().get(end) == Some(&b'e') {
			end += 1;
		}
		name.replace_range(start..end, "-");
	}
	let mut part = String::new();
	for character in name.chars() {
		if !(part.ends_with('-') && character == '-') {
			part.push(character);
		}
	}
	let longest = 63 - PREFIX.len() - 1 - id.len();
	let part: String = part.trim_matches('-').chars().take(longest).collect();
	let part = part.trim_end_matches('-');
	if part.is_empty() {
		format!("{PREFIX}{id}")
	} else {
		format!("{PREFIX}{part}-{id}")
	}
}

/// What a cloud CLI's error says about a bucket or object.
#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
	Missing,
	Denied,
	PreconditionFailed,
	Other,
}

/// Classifies a `gcloud storage` or `aws s3api` error by the status forms the CLIs print only:
/// `HTTPError 404`, `not found: 404`, `(404)`, `(NoSuchKey)` and the like. A bucket name holds no
/// spaces, colons or parentheses, so it never matches one.
pub fn classify(error: &str) -> Failure {
	let lower = error.to_ascii_lowercase();
	let any = |needles: &[&str]| needles.iter().any(|needle| lower.contains(needle));
	if any(&["httperror 412", "(412)", "(preconditionfailed)"]) {
		Failure::PreconditionFailed
	} else if any(&[
		"httperror 403",
		"httperror 401",
		"(403)",
		"(accessdenied)",
		"does not have storage.buckets.get access",
		"permission 'storage.buckets.get' denied",
	]) {
		Failure::Denied
	} else if any(&[
		"httperror 404",
		"not found: 404",
		"(404)",
		"(nosuchbucket)",
		"(nosuchkey)",
	]) {
		Failure::Missing
	} else {
		Failure::Other
	}
}

/// Whether an `aws` error says the AWS CLI does not know the conditional write options.
pub fn aws_too_old(error: &str) -> bool {
	let lower = error.to_ascii_lowercase();
	lower.contains("unknown options") && lower.contains("--if-")
}

impl Bucket {
	pub fn new(cloud: Cloud, name: &str) -> Self {
		Self {
			cloud,
			name: name.to_owned(),
			region: None,
		}
	}

	/// The bucket as Rivet Cloud stores it and messages name it: `gs://name` or `s3://name`.
	pub fn url(&self) -> String {
		match self.cloud {
			Cloud::Gcp => format!("gs://{}", self.name),
			Cloud::Aws => format!("s3://{}", self.name),
		}
	}

	fn object_url(&self, key: &str) -> String {
		format!("{}/{key}", self.url())
	}

	/// `aws` arguments with the bucket's region, when known, appended.
	fn aws_args<'a>(&'a self, args: &[&'a str]) -> Vec<&'a str> {
		let mut all = args.to_vec();
		if let Some(region) = &self.region {
			all.extend(["--region", region.as_str()]);
		}
		all.extend(["--output", "json", "--no-cli-pager"]);
		all
	}

	/// Whether the bucket exists and the login can read it. On S3 it also learns the bucket's
	/// region.
	pub async fn lookup(&mut self) -> Result<Lookup> {
		let looked_up = match self.cloud {
			Cloud::Gcp => {
				let url = self.url();
				tool_output(
					"gcloud",
					&[
						"storage",
						"buckets",
						"describe",
						&url,
						"--format=value(name)",
					],
					None,
				)
				.await
			}
			Cloud::Aws => {
				tool_output(
					"aws",
					&self.aws_args(&["s3api", "head-bucket", "--bucket", &self.name]),
					None,
				)
				.await
			}
		};
		match looked_up {
			Ok(output) => {
				if self.cloud == Cloud::Aws
					&& let Ok(head) = serde_json::from_str::<serde_json::Value>(&output)
					&& let Some(region) =
						head.get("BucketRegion").and_then(|region| region.as_str())
				{
					self.region = Some(region.to_owned());
				}
				Ok(Lookup::Found)
			}
			Err(error) => match classify(&error.to_string()) {
				Failure::Missing => Ok(Lookup::Missing),
				Failure::Denied => Ok(Lookup::NoAccess),
				Failure::PreconditionFailed | Failure::Other => Err(anyhow::anyhow!(
					"could not look up {}: {}",
					self.url(),
					cluster::without_accounts(&error.to_string())
				)),
			},
		}
	}

	/// Whether the bucket belongs to `account`, the Google Cloud project or AWS account the
	/// cluster runs in. Call only for a bucket [`Bucket::lookup`] found.
	pub async fn in_account(&self, account: &str) -> Result<bool> {
		match self.cloud {
			Cloud::Gcp => {
				let url = self.url();
				let bucket_project = tool_output(
					"gcloud",
					&[
						"storage",
						"buckets",
						"describe",
						&url,
						"--raw",
						"--format=value(projectNumber)",
					],
					None,
				)
				.await
				.with_context(|| format!("read the project of {url}"))?;
				let project = tool_output(
					"gcloud",
					&[
						"projects",
						"describe",
						account,
						"--format=value(projectNumber)",
					],
					None,
				)
				.await
				.with_context(|| format!("read the project number of {account}"))?;
				Ok(!bucket_project.trim().is_empty() && bucket_project.trim() == project.trim())
			}
			Cloud::Aws => {
				let owned = tool_output(
					"aws",
					&self.aws_args(&[
						"s3api",
						"head-bucket",
						"--bucket",
						&self.name,
						"--expected-bucket-owner",
						account,
					]),
					None,
				)
				.await;
				match owned {
					Ok(_) => Ok(true),
					Err(error) => match classify(&error.to_string()) {
						Failure::Denied => Ok(false),
						Failure::Missing | Failure::PreconditionFailed | Failure::Other => {
							Err(error.context(format!("check who owns {}", self.url())))
						}
					},
				}
			}
		}
	}

	/// Fails unless the bucket is in `account` and its `cluster.json`, if any, is cluster
	/// `cluster_id`'s. Every bucket the CLI uses is checked so, so it never runs another
	/// project's or another cluster's Terraform.
	pub async fn check_owned(&self, account: &str, cluster_id: Option<&str>) -> Result<()> {
		if !self.in_account(account).await? {
			let place = match self.cloud {
				Cloud::Gcp => format!("Google Cloud project {account}"),
				Cloud::Aws => format!("AWS account {account}"),
			};
			bail!(
				"the state bucket {} is not in {place}, where the cluster runs; nothing was changed",
				self.url()
			);
		}
		if let Some(cluster_id) = cluster_id
			&& let Some(record) = self.record().await?
			&& record.identity.cluster_id != cluster_id
		{
			bail!(
				"the state bucket {} holds another cluster ({}); nothing was changed",
				self.url(),
				record.identity.cluster
			);
		}
		Ok(())
	}

	/// The bucket's `cluster.json`, when it has one.
	pub async fn record(&self) -> Result<Option<cluster::Record>> {
		let directory = super::work::private_dir("rivet-byoc-record-")?;
		let path = directory.path().join(CLUSTER_KEY);
		if self.get(CLUSTER_KEY, &path).await?.is_none() {
			return Ok(None);
		}
		let record = cluster::Record::parse(&std::fs::read_to_string(&path)?)
			.with_context(|| format!("read {}/{CLUSTER_KEY}", self.url()))?;
		Ok(Some(record))
	}

	/// Creates the bucket in `account` and `region`. [`Bucket::secure`] then sets it up.
	pub async fn create(&mut self, account: &str, region: &str) -> Result<()> {
		match self.cloud {
			Cloud::Gcp => {
				let url = self.url();
				tool_output(
					"gcloud",
					&[
						"storage",
						"buckets",
						"create",
						&url,
						"--project",
						account,
						"--location",
						region,
						"--uniform-bucket-level-access",
						"--public-access-prevention",
					],
					None,
				)
				.await
				.with_context(|| format!("create {url}"))?;
			}
			Cloud::Aws => {
				self.region = Some(region.to_owned());
				let location = format!("LocationConstraint={region}");
				let mut create = vec![
					"s3api",
					"create-bucket",
					"--bucket",
					self.name.as_str(),
					"--object-ownership",
					"BucketOwnerEnforced",
				];
				// us-east-1 is S3's default location and refuses being named.
				if region != "us-east-1" {
					create.extend(["--create-bucket-configuration", location.as_str()]);
				}
				tool_output("aws", &self.aws_args(&create), None)
					.await
					.with_context(|| format!("create {}", self.url()))?;
			}
		}
		Ok(())
	}

	/// Sets the bucket up as a state bucket: object versioning on (to recover the state), uniform
	/// access and public access blocked, with the cloud's default encryption. Setting each again
	/// changes nothing, so a run that stopped half way through creating the bucket finishes it.
	/// Adds no labels or tags.
	pub async fn secure(&self, account: &str) -> Result<()> {
		match self.cloud {
			Cloud::Gcp => {
				let url = self.url();
				tool_output(
					"gcloud",
					&[
						"storage",
						"buckets",
						"update",
						&url,
						"--versioning",
						"--uniform-bucket-level-access",
						"--public-access-prevention",
					],
					None,
				)
				.await
				.with_context(|| format!("turn on versioning and block public access for {url}"))?;
			}
			Cloud::Aws => {
				let steps: [(&[&str], &str); 3] = [
					(
						&[
							"put-public-access-block",
							"--public-access-block-configuration",
							"BlockPublicAcls=true,IgnorePublicAcls=true,BlockPublicPolicy=true,RestrictPublicBuckets=true",
						],
						"block public access",
					),
					(
						&[
							"put-bucket-ownership-controls",
							"--ownership-controls",
							"Rules=[{ObjectOwnership=BucketOwnerEnforced}]",
						],
						"turn off object ACLs",
					),
					(
						&[
							"put-bucket-versioning",
							"--versioning-configuration",
							"Status=Enabled",
						],
						"turn on object versioning",
					),
				];
				for (step, what) in steps {
					let mut args = vec!["s3api"];
					args.extend_from_slice(step);
					args.extend([
						"--bucket",
						self.name.as_str(),
						"--expected-bucket-owner",
						account,
					]);
					tool_output("aws", &self.aws_args(&args), None)
						.await
						.with_context(|| format!("{what} for {}", self.url()))?;
				}
			}
		}
		Ok(())
	}

	/// The current version of `key` (a GCS generation or an S3 ETag), or `None` when the bucket
	/// has no such object.
	pub async fn version(&self, key: &str) -> Result<Option<String>> {
		let described = match self.cloud {
			Cloud::Gcp => {
				let url = self.object_url(key);
				tool_output(
					"gcloud",
					&[
						"storage",
						"objects",
						"describe",
						&url,
						"--format=value(generation)",
					],
					None,
				)
				.await
			}
			Cloud::Aws => tool_output(
				"aws",
				&self.aws_args(&[
					"s3api",
					"head-object",
					"--bucket",
					&self.name,
					"--key",
					key,
					"--query",
					"ETag",
				]),
				None,
			)
			.await
			.map(|etag| serde_json::from_str::<String>(etag.trim()).unwrap_or_default()),
		};
		match described {
			Ok(version) if version.trim().is_empty() => {
				bail!("{} returned no version", self.object_url(key))
			}
			Ok(version) => Ok(Some(version.trim().to_owned())),
			Err(error) => match classify(&error.to_string()) {
				Failure::Missing => Ok(None),
				Failure::Denied | Failure::PreconditionFailed | Failure::Other => {
					Err(self.read_error(key, &error))
				}
			},
		}
	}

	/// Downloads `key` to `to`, returning the version it read, or `None` when the bucket has no
	/// such object. The file is written only by the cloud CLI, never printed.
	pub async fn get(&self, key: &str, to: &Path) -> Result<Option<String>> {
		let path = to.display().to_string();
		match self.cloud {
			Cloud::Gcp => {
				let Some(generation) = self.version(key).await? else {
					return Ok(None);
				};
				// The generation pins the copy to the version described, even if a newer one
				// lands in between.
				let pinned = format!("{}#{generation}", self.object_url(key));
				tool_output("gcloud", &["storage", "cp", &pinned, &path], None)
					.await
					.map_err(|error| self.read_error(key, &error))?;
				Ok(Some(generation))
			}
			Cloud::Aws => {
				let fetched = tool_output(
					"aws",
					&self.aws_args(&[
						"s3api",
						"get-object",
						"--bucket",
						&self.name,
						"--key",
						key,
						&path,
					]),
					None,
				)
				.await;
				match fetched {
					Ok(output) => {
						let head: serde_json::Value =
							serde_json::from_str(&output).with_context(|| {
								format!("aws s3api get-object {key} printed no JSON")
							})?;
						let etag = head
							.get("ETag")
							.and_then(serde_json::Value::as_str)
							.with_context(|| format!("S3 returned no ETag for {key}"))?;
						Ok(Some(etag.to_owned()))
					}
					Err(error) => match classify(&error.to_string()) {
						Failure::Missing => Ok(None),
						Failure::Denied | Failure::PreconditionFailed | Failure::Other => {
							Err(self.read_error(key, &error))
						}
					},
				}
			}
		}
	}

	fn read_error(&self, key: &str, error: &anyhow::Error) -> anyhow::Error {
		anyhow::anyhow!(
			"could not read {}: {}",
			self.object_url(key),
			cluster::without_accounts(&error.to_string())
		)
	}

	/// Uploads `from` as `key`, only if the object is still as `expected`. A changed object fails
	/// with [`CONFLICT`] in the message.
	pub async fn put(&self, key: &str, from: &Path, expected: &Expected) -> Result<()> {
		let path = from.display().to_string();
		let written = match self.cloud {
			Cloud::Gcp => {
				let url = self.object_url(key);
				let condition = match expected {
					Expected::Absent => "--if-generation-match=0".to_owned(),
					Expected::Version(generation) => {
						format!("--if-generation-match={generation}")
					}
				};
				tool_output("gcloud", &["storage", "cp", &path, &url, &condition], None).await
			}
			Cloud::Aws => {
				let (flag, value) = match expected {
					Expected::Absent => ("--if-none-match", "*"),
					Expected::Version(etag) => ("--if-match", etag.as_str()),
				};
				tool_output(
					"aws",
					&self.aws_args(&[
						"s3api",
						"put-object",
						"--bucket",
						&self.name,
						"--key",
						key,
						"--body",
						&path,
						flag,
						value,
					]),
					None,
				)
				.await
			}
		};
		match written {
			Ok(_) => Ok(()),
			Err(error) if self.cloud == Cloud::Aws && aws_too_old(&error.to_string()) => bail!(
				"your AWS CLI is too old for conditional writes (--if-match and --if-none-match); update it to the latest AWS CLI v2, then run this again"
			),
			Err(error) => match classify(&error.to_string()) {
				Failure::PreconditionFailed => {
					bail!("{} {CONFLICT}", self.object_url(key))
				}
				Failure::Missing | Failure::Denied | Failure::Other => bail!(
					"could not write {}: {}",
					self.object_url(key),
					cluster::without_accounts(&error.to_string())
				),
			},
		}
	}

	/// Uploads `from` as `key` unless the bucket has it already. For objects whose key names
	/// their content, such as the operator archives.
	pub async fn put_once(&self, key: &str, from: &Path) -> Result<()> {
		if self.version(key).await?.is_some() {
			return Ok(());
		}
		match self.put(key, from, &Expected::Absent).await {
			Err(error) if error.to_string().contains(CONFLICT) => Ok(()),
			written => written,
		}
	}

	/// Whether the bucket holds any object under [`STATE_PREFIX`]: a Terraform state, or its lock.
	pub async fn holds_state(&self) -> Result<bool> {
		match self.cloud {
			Cloud::Gcp => {
				let pattern = format!("{}/{STATE_PREFIX}**", self.url());
				match tool_output("gcloud", &["storage", "ls", &pattern], None).await {
					Ok(listed) => Ok(listed.lines().any(|line| !line.trim().is_empty())),
					Err(error) if error.to_string().contains("matched no objects") => Ok(false),
					Err(error) => Err(self.read_error(STATE_PREFIX, &error)),
				}
			}
			Cloud::Aws => {
				let listed = tool_output(
					"aws",
					&self.aws_args(&[
						"s3api",
						"list-objects-v2",
						"--bucket",
						&self.name,
						"--prefix",
						STATE_PREFIX,
						"--max-items",
						"1",
					]),
					None,
				)
				.await
				.map_err(|error| self.read_error(STATE_PREFIX, &error))?;
				lists_objects(&listed)
			}
		}
	}

	/// Fails unless a Google Cloud bucket is in `account`. S3 calls name the owner themselves.
	async fn check_gcp_account(&self, account: &str) -> Result<()> {
		if self.cloud == Cloud::Gcp && !self.in_account(account).await? {
			bail!(
				"the state bucket {} is not in Google Cloud project {account}, where the cluster runs; nothing was changed",
				self.url()
			);
		}
		Ok(())
	}

	/// Every key in the bucket, with every kept version of each, as many times as it has versions.
	pub async fn keys(&self, account: &str) -> Result<Vec<String>> {
		self.check_gcp_account(account).await?;
		match self.cloud {
			Cloud::Gcp => {
				let pattern = format!("{}/**", self.url());
				let listed = tool_output(
					"gcloud",
					&["storage", "ls", "--all-versions", &pattern],
					None,
				)
				.await;
				let listed = match listed {
					Ok(listed) => listed,
					Err(error) if error.to_string().contains("matched no objects") => {
						return Ok(Vec::new());
					}
					Err(error) => {
						return Err(error.context(format!("list the objects of {}", self.url())));
					}
				};
				let prefix = format!("{}/", self.url());
				Ok(listed
					.lines()
					.filter_map(|line| line.trim().strip_prefix(&prefix))
					.map(|object| object.split('#').next().unwrap_or(object).to_owned())
					.collect())
			}
			Cloud::Aws => {
				let listed = tool_output(
					"aws",
					&self.aws_args(&[
						"s3api",
						"list-object-versions",
						"--bucket",
						&self.name,
						"--expected-bucket-owner",
						account,
					]),
					None,
				)
				.await
				.with_context(|| format!("list the objects of {}", self.url()))?;
				Ok(versions_to_delete(&listed)?
					.iter()
					.filter_map(|object| object["Key"].as_str().map(str::to_owned))
					.collect())
			}
		}
	}

	/// Deletes the bucket with every object and every kept version of it. On S3 every call names
	/// `account` as the owner, so it never reaches someone else's bucket.
	pub async fn delete(&self, account: &str) -> Result<()> {
		self.check_gcp_account(account).await?;
		match self.cloud {
			Cloud::Gcp => {
				// Removing the bucket recursively removes it too, once it is empty.
				let url = self.url();
				tool_output(
					"gcloud",
					&["storage", "rm", "--recursive", "--all-versions", &url],
					None,
				)
				.await
				.with_context(|| format!("delete {url}"))?;
			}
			Cloud::Aws => {
				// A versioned bucket is empty only once every version and delete marker is gone.
				let mut last: Option<Vec<serde_json::Value>> = None;
				loop {
					let listed = tool_output(
						"aws",
						&self.aws_args(&[
							"s3api",
							"list-object-versions",
							"--bucket",
							&self.name,
							"--expected-bucket-owner",
							account,
							"--max-items",
							"1000",
						]),
						None,
					)
					.await
					.with_context(|| format!("list the objects of {}", self.url()))?;
					let objects = versions_to_delete(&listed)?;
					if objects.is_empty() {
						break;
					}
					// A pass that deleted nothing would list the same versions forever.
					if last.as_ref() == Some(&objects) {
						bail!(
							"could not delete the objects of {}: the same versions are still there after deleting them",
							self.url()
						);
					}
					let requests = delete_requests(&objects);
					last = Some(objects);
					// delete-objects takes at most 1000 keys, versions and delete markers alike, so
					// each batch goes in its own call, read from a file as it can be too long for
					// one argument.
					let directory = super::work::private_dir("rivet-byoc-s3-delete-")?;
					for (index, request) in requests.iter().enumerate() {
						let path = directory.path().join(format!("delete-{index}.json"));
						std::fs::write(&path, request)
							.with_context(|| format!("write {}", path.display()))?;
						let file = format!("file://{}", path.display());
						let deleted = tool_output(
							"aws",
							&self.aws_args(&[
								"s3api",
								"delete-objects",
								"--bucket",
								&self.name,
								"--expected-bucket-owner",
								account,
								"--delete",
								&file,
							]),
							None,
						)
						.await
						.with_context(|| format!("delete the objects of {}", self.url()))?;
						if let Some(error) = delete_error(&deleted)? {
							bail!("could not delete the objects of {}: {error}", self.url());
						}
					}
				}
				tool_output(
					"aws",
					&self.aws_args(&[
						"s3api",
						"delete-bucket",
						"--bucket",
						&self.name,
						"--expected-bucket-owner",
						account,
					]),
					None,
				)
				.await
				.with_context(|| format!("delete {}", self.url()))?;
			}
		}
		Ok(())
	}
}

/// Whether `key` is an object `rivet byoc` or Terraform's backend writes, so `destroy`
/// may delete a bucket holding only such objects: the default workspace's state
/// and its lock, the operator archives (`operator/<sha256>.tar.gz`), the snapshot and the record.
pub fn is_cluster_object(key: &str) -> bool {
	let operator_archive = key
		.strip_prefix(OPERATOR_PREFIX)
		.and_then(|name| name.strip_suffix(".tar.gz"))
		.is_some_and(|sha| sha.len() == 64 && sha.bytes().all(|byte| byte.is_ascii_hexdigit()));
	key == STATE_KEY
		|| STATE_LOCK_KEYS.contains(&key)
		|| operator_archive
		|| key == FOLDER_KEY
		|| key == CLUSTER_KEY
}

/// The first error in `aws s3api delete-objects` output, as `<key>: <code> <message>`, or `None`
/// when every object was deleted.
pub fn delete_error(output: &str) -> Result<Option<String>> {
	if output.trim().is_empty() {
		return Ok(None);
	}
	let output: serde_json::Value =
		serde_json::from_str(output).context("aws s3api delete-objects printed no JSON")?;
	let Some(error) = output["Errors"]
		.as_array()
		.and_then(|errors| errors.first())
	else {
		return Ok(None);
	};
	let text = |field: &str| error[field].as_str().unwrap_or_default().to_owned();
	let count = output["Errors"].as_array().map_or(0, Vec::len);
	Ok(Some(format!(
		"{} ({} {}){}",
		text("Key"),
		text("Code"),
		text("Message"),
		if count > 1 {
			format!(", and {} more", count - 1)
		} else {
			String::new()
		}
	)))
}

/// Whether `aws s3api list-objects-v2` output lists any object.
pub fn lists_objects(output: &str) -> Result<bool> {
	if output.trim().is_empty() {
		return Ok(false);
	}
	let output: serde_json::Value =
		serde_json::from_str(output).context("aws s3api list-objects-v2 printed no JSON")?;
	Ok(output["Contents"]
		.as_array()
		.is_some_and(|contents| !contents.is_empty()))
}

/// What a run fails with when the bucket holds Terraform state but no snapshot of the cluster's
/// folder: the cluster exists, so it is never created again.
pub fn state_without_snapshot_message(bucket: &Bucket) -> String {
	format!(
		"{} holds Terraform state but no folder.tar.gz, so it is a cluster whose Terraform folder is missing; nothing was changed. Restore folder.tar.gz from the bucket's earlier versions, or run rivet byoc from the cluster's Terraform folder",
		bucket.url()
	)
}

/// The `{Key, VersionId}` pairs of every version and delete marker in `aws s3api
/// list-object-versions` output.
pub fn versions_to_delete(listed: &str) -> Result<Vec<serde_json::Value>> {
	if listed.trim().is_empty() {
		return Ok(Vec::new());
	}
	let listed: serde_json::Value =
		serde_json::from_str(listed).context("aws s3api list-object-versions printed no JSON")?;
	let mut objects = Vec::new();
	for field in ["Versions", "DeleteMarkers"] {
		for entry in listed[field].as_array().into_iter().flatten() {
			if let (Some(key), Some(version)) = (entry["Key"].as_str(), entry["VersionId"].as_str())
			{
				objects.push(serde_json::json!({ "Key": key, "VersionId": version }));
			}
		}
	}
	Ok(objects)
}

/// The most keys one S3 delete-objects call takes.
pub const MAX_DELETE_KEYS: usize = 1000;

/// The `--delete` requests that delete `objects` (versions and delete markers), at most
/// [`MAX_DELETE_KEYS`] each.
pub fn delete_requests(objects: &[serde_json::Value]) -> Vec<String> {
	objects
		.chunks(MAX_DELETE_KEYS)
		.map(|batch| serde_json::json!({ "Objects": batch, "Quiet": true }).to_string())
		.collect()
}

/// What a run fails with when the bucket it was given or Rivet Cloud has doesn't exist. It is
/// never created then.
pub fn missing_message(bucket: &Bucket) -> String {
	format!(
		"{} doesn't exist. Pass --state-bucket gs://<name> or s3://<name>.",
		bucket.url()
	)
}

/// How to free a cluster's name in Rivet Cloud once its state bucket is gone, so it can be set up
/// again.
pub const DELETE_IN_DASHBOARD: &str = "To set the cluster up again under this name, delete it in the Rivet dashboard under the cluster's Settings, then create it again.";

/// What setup fails with when the bucket Rivet Cloud records for `cluster` no longer exists, such
/// as after `rivet byoc destroy`.
pub fn recorded_missing_message(bucket: &Bucket, cluster: &str) -> String {
	format!(
		"the state bucket {} that Rivet Cloud records for cluster {cluster} no longer exists, such as after rivet byoc destroy. {DELETE_IN_DASHBOARD}",
		bucket.url()
	)
}

/// What a run fails with when the login cannot read the cluster's bucket.
pub fn no_access_message(bucket: &Bucket) -> String {
	match bucket.cloud {
		Cloud::Gcp => format!(
			"can't read {}; check you're logged in to the project that holds it (gcloud auth login)",
			bucket.url()
		),
		Cloud::Aws => format!(
			"can't read {}; check you're logged in to the AWS account that holds it (aws sso login, or set AWS_PROFILE)",
			bucket.url()
		),
	}
}
