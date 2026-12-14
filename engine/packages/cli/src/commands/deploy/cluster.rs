use std::{
	collections::{BTreeMap, BTreeSet},
	fs::File,
	io::Read,
	path::{Path, PathBuf},
	time::Duration,
};

use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use tokio::time::{Instant, sleep};

use crate::{
	cloud::{
		CloudClient,
		v2::{self, BuildFailure, BuildStatus, EnvValue, PoolUpsert, State},
	},
	cluster_env::{EnvChange, check_secrets_exist, edit_env, unpinned_list},
	util::{default_image_tag, docker_build, run_command},
};

/// The largest tar the Cloud API accepts, since a build uploads in one PUT.
const MAX_BUILD_BYTES: u64 = 5 * 1024 * 1024 * 1024;
const POLL_INTERVAL: Duration = Duration::from_secs(2);
/// How long a build may take to verify and prepare. Preparing its boot image
/// usually takes about 3 minutes, and the platform gives up on it after 30.
const BUILD_TIMEOUT: Duration = Duration::from_secs(35 * 60);
const BUILD_POLL_INTERVAL: Duration = Duration::from_secs(5);
/// How often a build that stays in one step is reported as still waiting.
const BUILD_PROGRESS_INTERVAL: Duration = Duration::from_secs(30);
const ROLLOUT_POLL_ATTEMPTS: u32 = 450;
/// How long a new cluster may refuse builds while its bucket comes up.
const UPLOAD_READY_INTERVAL: Duration = Duration::from_secs(10);
const UPLOAD_READY_ATTEMPTS: u32 = 60;

/// The context of a failure after which the same command is safe to run again.
#[derive(Debug)]
pub struct TemporaryFailure;

impl std::fmt::Display for TemporaryFailure {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str("temporary failure; it is safe to run this command again")
	}
}

/// Marks a transient failure of a step that is safe to repeat.
fn retryable(error: anyhow::Error) -> anyhow::Error {
	if v2::is_transient(&error) {
		error.context(TemporaryFailure)
	} else {
		error
	}
}

pub struct ClusterDeploy {
	pub cluster: String,
	pub pool: String,
	pub region: Option<String>,
	pub build: Option<String>,
	pub dockerfile: PathBuf,
	pub build_context: PathBuf,
	pub image: Option<String>,
	pub tag: Option<String>,
	/// Variables to set on the pool, by name: strings, and secrets by name.
	pub env: BTreeMap<String, EnvValue>,
}

/// A build `rivet build prepare` uploads, which no pool runs yet.
pub struct ClusterUpload {
	pub cluster: String,
	pub dockerfile: PathBuf,
	pub build_context: PathBuf,
	pub image: Option<String>,
	pub tag: Option<String>,
}

/// The pool's variables after a deploy that sets `env`, which overwrites the
/// same names and keeps the rest. `None` when the deploy changes none, so the
/// upsert leaves the pool's variables, and any rollback pins, as they are.
pub fn deployed_env(
	current: &BTreeMap<String, EnvValue>,
	env: &BTreeMap<String, EnvValue>,
) -> Option<EnvChange> {
	edit_env(current, env, &BTreeSet::new())
}

pub async fn deploy(cloud: &CloudClient, opts: ClusterDeploy) -> Result<()> {
	let cluster = opts.cluster.as_str();
	let pool = opts.pool.as_str();
	let region = v2::resolve_region(cloud, cluster, opts.region)
		.await
		.map_err(retryable)?;

	// Check the variables before the build, so a missing secret does not
	// surface only after a long build and upload.
	let names_secret = opts.env.values().any(|value| match value {
		EnvValue::Secret(_) => true,
		EnvValue::String(_) => false,
	});
	if names_secret {
		let secrets = v2::list_secrets(cloud, cluster).await.map_err(retryable)?;
		check_secrets_exist(cluster, &opts.env, &secrets)?;
	}

	// After an upload, running the command again would upload a second build.
	let uploads = opts.build.is_none();
	let before_rollout = |error| if uploads { error } else { retryable(error) };
	let build_id = match opts.build {
		Some(build_id) => build_id,
		None => {
			upload_image(
				cloud,
				cluster,
				&opts.build_context,
				&opts.dockerfile,
				&image_ref(cluster, opts.image, opts.tag),
			)
			.await?
		}
	};

	// A pool refuses a build until its boot image is ready, including one passed
	// with --build that is still being prepared.
	wait_for_build(cloud, cluster, &build_id)
		.await
		.map_err(before_rollout)?;

	// The upsert replaces the allowlist, so an existing pool's is sent back,
	// and the variables this deploy sets are merged into the pool's own.
	let existing = v2::find_runner_pool(cloud, cluster, &region, pool)
		.await
		.map_err(before_rollout)?;
	let (cidr_allowlist, current_env) = match existing {
		Some(pool) => (pool.cidr_allowlist, pool.env),
		None => (Vec::new(), BTreeMap::new()),
	};
	let env = deployed_env(&current_env, &opts.env);

	tracing::info!(%cluster, %region, %pool, %build_id, "rolling out build");
	upsert_runner_pool(
		cloud,
		cluster,
		&region,
		pool,
		&build_id,
		&cidr_allowlist,
		env.as_ref().map(|change| &change.env),
	)
	.await?;
	if let Some(change) = &env
		&& !change.unpinned.is_empty()
	{
		let unpinned = unpinned_list(&change.unpinned);
		tracing::info!(
			%pool,
			%unpinned,
			"unpinned variables a rollback had pinned; they now take the secret's latest version"
		);
	}
	if let Some(url) = wait_for_rollout(cloud, cluster, &region, pool, &build_id).await? {
		tracing::info!(%pool, %url, "deployed; the pool serves the app's PORT at this URL");
	}

	// The build id is the command's result; print it to stdout so it can be
	// captured by scripts and passed back as `--build`.
	println!("{build_id}");
	Ok(())
}

/// Builds and uploads a new build without rolling it out, then prints its id.
/// It returns once the upload is complete, while the platform still verifies
/// it and prepares its boot image; a later `rivet deploy --build <id>` waits
/// for that and reports a build that failed.
pub async fn upload(cloud: &CloudClient, opts: ClusterUpload) -> Result<()> {
	let cluster = opts.cluster.as_str();
	let (build_id, build) = upload_build(
		cloud,
		cluster,
		&opts.build_context,
		&opts.dockerfile,
		&image_ref(cluster, opts.image, opts.tag),
	)
	.await?;

	// Completing the upload may already refuse the build, such as one that
	// fails verification. Nothing is waited for past what completion returned.
	build_step(&build_id, &build)?;
	tracing::info!(
		%cluster,
		%build_id,
		"uploaded build without rolling it out; its boot image is being prepared, roll it out with `rivet deploy --build`"
	);

	// The build id is the command's result; print it to stdout so it can be
	// captured by scripts and passed back as `--build`.
	println!("{build_id}");
	Ok(())
}

/// The image name recorded on a build, defaulting to the cluster name and the
/// git short SHA.
fn image_ref(cluster: &str, image: Option<String>, tag: Option<String>) -> String {
	format!(
		"{}:{}",
		image.as_deref().unwrap_or(cluster),
		tag.unwrap_or_else(default_image_tag)
	)
}

/// Creates the build, waiting while a new cluster refuses uploads because its
/// bucket is not ready yet.
async fn create_build_when_ready(
	cloud: &CloudClient,
	cluster: &str,
	image: &str,
	content_length: u64,
	content_md5: &str,
) -> Result<v2::CreatedBuild> {
	for _ in 0..UPLOAD_READY_ATTEMPTS {
		if let Some(build) =
			v2::create_build(cloud, cluster, image, content_length, content_md5).await?
		{
			return Ok(build);
		}
		tracing::info!(%cluster, "cluster is not ready for uploads yet; retrying");
		sleep(UPLOAD_READY_INTERVAL).await;
	}
	bail!("cluster {cluster} did not become ready for uploads; check its status in the dashboard")
}

/// Builds and uploads a new build and returns its id; `wait_for_build` checks
/// it before any rollout.
async fn upload_image(
	cloud: &CloudClient,
	cluster: &str,
	build_context: &Path,
	dockerfile: &Path,
	image_ref: &str,
) -> Result<String> {
	let (build_id, _) = upload_build(cloud, cluster, build_context, dockerfile, image_ref).await?;
	Ok(build_id)
}

/// Builds and uploads a new build, returning its id and the build as
/// completing the upload left it.
async fn upload_build(
	cloud: &CloudClient,
	cluster: &str,
	build_context: &Path,
	dockerfile: &Path,
	image_ref: &str,
) -> Result<(String, v2::Build)> {
	tracing::info!("building Docker image");
	docker_build(build_context, dockerfile, image_ref)?;

	let dir = tempfile::tempdir().context("create temporary directory for the image tar")?;
	let tar = dir.path().join("image.tar");
	tracing::info!("saving Docker image");
	run_command(
		"docker",
		&["image", "save", image_ref, "-o", &tar.to_string_lossy()],
		None,
	)?;

	let digest_tar = tar.clone();
	let (content_length, content_md5) = tokio::task::spawn_blocking(move || digest(&digest_tar))
		.await
		.context("image digest task failed")??;
	if content_length > MAX_BUILD_BYTES {
		bail!(
			"image tar is {content_length} bytes, over the {MAX_BUILD_BYTES} byte build limit; reduce the image size"
		);
	}

	// A failed create may leave a build behind, but without an upload no pool can run it.
	let build = create_build_when_ready(cloud, cluster, image_ref, content_length, &content_md5)
		.await
		.map_err(retryable)?;
	tracing::info!(build_id = %build.build_id, content_length, "uploading build");
	v2::upload_build(cloud, &build.upload_url, &tar, content_length, &content_md5).await?;
	let completed = v2::complete_build(cloud, cluster, &build.build_id).await?;
	Ok((build.build_id, completed))
}

/// Returns the file's size and its base64 MD5 digest, as `Content-MD5` carries it.
fn digest(path: &Path) -> Result<(u64, String)> {
	let mut file = File::open(path).with_context(|| format!("open {}", path.display()))?;
	let mut context = md5::Context::new();
	let mut buffer = vec![0u8; 1024 * 1024];
	let mut length = 0u64;
	loop {
		let read = file
			.read(&mut buffer)
			.with_context(|| format!("read {}", path.display()))?;
		if read == 0 {
			break;
		}
		context.consume(&buffer[..read]);
		length += read as u64;
	}
	Ok((length, STANDARD.encode(context.compute().0)))
}

/// Sets the pool's build. A conflict on a build that is not ready yet waits for
/// it and tries once more; any other conflict is the caller's to fix.
async fn upsert_runner_pool(
	cloud: &CloudClient,
	cluster: &str,
	region: &str,
	pool: &str,
	build_id: &str,
	cidr_allowlist: &[String],
	env: Option<&BTreeMap<String, EnvValue>>,
) -> Result<()> {
	let message =
		match v2::put_runner_pool(cloud, cluster, region, pool, build_id, cidr_allowlist, env)
			.await?
		{
			PoolUpsert::Applied => return Ok(()),
			PoolUpsert::Conflict(message) => message,
		};
	match v2::get_build(cloud, cluster, build_id).await?.status {
		BuildStatus::Ready | BuildStatus::Failed | BuildStatus::Expired | BuildStatus::Deleting => {
			bail!("runner pool {pool} refused build {build_id}: {message}")
		}
		BuildStatus::Uploading | BuildStatus::Completing | BuildStatus::Preparing => {
			tracing::info!(%pool, %build_id, %message, "build is not ready yet; waiting for it");
		}
	}
	wait_for_build(cloud, cluster, build_id).await?;
	match v2::put_runner_pool(cloud, cluster, region, pool, build_id, cidr_allowlist, env).await? {
		PoolUpsert::Applied => Ok(()),
		PoolUpsert::Conflict(message) => {
			bail!("runner pool {pool} refused build {build_id}: {message}")
		}
	}
}

/// Polls the build through `completing` and `preparing` until it is ready.
async fn wait_for_build(cloud: &CloudClient, cluster: &str, build_id: &str) -> Result<()> {
	let started = Instant::now();
	let deadline = started + BUILD_TIMEOUT;
	let mut last_status: Option<BuildStatus> = None;
	let mut last_report = started;
	let mut last_retry: Option<String> = None;
	loop {
		let build = v2::get_build(cloud, cluster, build_id).await?;
		let Some(step) = build_step(build_id, &build)? else {
			if last_status.is_some() {
				tracing::info!(%build_id, elapsed_s = started.elapsed().as_secs(), "build is ready");
			}
			return Ok(());
		};

		// A preparing build carries the platform failure it is retrying.
		let retry = build.failure.map(|failure| failure.message);
		if retry != last_retry {
			if let Some(message) = &retry {
				tracing::warn!(%build_id, %message, "preparing the build failed on the platform side; retrying");
			}
			last_retry = retry;
		}

		let now = Instant::now();
		if last_status != Some(build.status)
			|| now.duration_since(last_report) >= BUILD_PROGRESS_INTERVAL
		{
			tracing::info!(%build_id, step, elapsed_s = started.elapsed().as_secs(), "build in progress");
			last_status = Some(build.status);
			last_report = now;
		}

		if now + BUILD_POLL_INTERVAL > deadline {
			bail!(
				"timed out after {} minutes waiting for build {build_id} to become ready; check it in the dashboard",
				BUILD_TIMEOUT.as_secs() / 60
			);
		}
		sleep(BUILD_POLL_INTERVAL).await;
	}
}

/// Says why a build failed and whose fault it was, so a platform failure is not
/// mistaken for a problem with the image.
/// What a build is waiting on, `None` once it is ready, or an error for a build
/// that can never become ready.
fn build_step(build_id: &str, build: &v2::Build) -> Result<Option<&'static str>> {
	match build.status {
		BuildStatus::Ready => Ok(None),
		BuildStatus::Uploading => Ok(Some("waiting for the upload")),
		BuildStatus::Completing => Ok(Some("verifying the upload")),
		BuildStatus::Preparing => Ok(Some(
			"preparing the boot image, which usually takes about 3 minutes",
		)),
		BuildStatus::Failed => bail!("{}", failure_message(build_id, build.failure.as_ref())),
		BuildStatus::Expired => {
			bail!("build {build_id} expired before the upload arrived; upload a new build")
		}
		BuildStatus::Deleting => bail!("build {build_id} was deleted before it became ready"),
	}
}

fn failure_message(build_id: &str, failure: Option<&BuildFailure>) -> String {
	let Some(failure) = failure else {
		return format!("build {build_id} failed; upload a new build");
	};
	let advice = match failure.fault {
		v2::Fault::User => "fix the image and upload a new build",
		v2::Fault::Platform => {
			"this is a platform problem, not your image; upload a new build to retry"
		}
	};
	format!(
		"build {build_id} failed ({} fault, {}): {}; {advice}",
		failure.fault.as_str(),
		failure.code,
		failure.message
	)
}

/// Waits until every machine runs the build, then returns the pool's public URL.
async fn wait_for_rollout(
	cloud: &CloudClient,
	cluster: &str,
	region: &str,
	pool: &str,
	build_id: &str,
) -> Result<Option<String>> {
	let mut last_message: Option<String> = None;
	for _ in 0..ROLLOUT_POLL_ATTEMPTS {
		let current = v2::find_runner_pool(cloud, cluster, region, pool)
			.await?
			.with_context(|| format!("runner pool {pool} disappeared while rolling out"))?;
		if current.build_id.as_deref() != Some(build_id) {
			bail!("runner pool {pool} was moved to another build while rolling out");
		}
		let status = current.status;
		if status.rolled_out() {
			return Ok(current.endpoints.public);
		}
		match status.state {
			State::Deleting => bail!("runner pool {pool} is being deleted"),
			State::Degraded | State::Down if status.action_needed => bail!(
				"runner pool {pool} failed: {}",
				status
					.message
					.as_deref()
					.unwrap_or("the deployed build failed")
			),
			State::Ready
			| State::Provisioning
			| State::Updating
			| State::Degraded
			| State::Down => {
				if status.message != last_message {
					if let Some(message) = &status.message {
						tracing::info!(%pool, %message, "rollout in progress");
					}
					last_message = status.message;
				}
				sleep(POLL_INTERVAL).await;
			}
		}
	}
	bail!("timed out waiting for runner pool {pool} to roll out build {build_id}")
}
