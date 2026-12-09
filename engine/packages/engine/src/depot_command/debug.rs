//! One-shot Depot observations with no worker registration or cluster bootstrap.

use super::{
	CoordinatorCommand, TabletCommand, VolumeAddress, coordinator, health, partition_manifest_view,
};
use anyhow::{Result, bail};
use clap::Subcommand;
use depot_client::volume_requests::VolumeRequests;
use rivet_config::{Config, config::ObjectStoreBackend};
use rivet_data::generated::{
	depot_client_protocol_v2::{
		ClientRequest, ClientResponse, RepairDiagnosticValue, RepairDiagnosticsKind,
		RepairDiagnosticsPage, RepairDiagnosticsRequest, RepairInspectRequest, RepairInspection,
	},
	shared_depot_types_v1::VolumeLogKey,
};
use rivet_engine_context::{EngineContext, object_storage::create_diagnostic_object_stores};
use rivet_env::{Clock, Env, capabilities::shutdown::Shutdown};
use serde_json::{Value, json};
use std::{
	collections::BTreeSet, future::Future, io::SeekFrom, path::PathBuf, sync::Arc, time::Duration,
};
use tokio::{
	io::{AsyncReadExt, AsyncSeekExt},
	sync::watch,
};
use universalpubsub::SubjectCapacities;
use uuid::Uuid;

const SAMPLE_TIMEOUT: Duration = Duration::from_secs(10);
const LOG_BYTES: u64 = 128 * 1024;
const METRICS_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Subcommand)]
pub(crate) enum Command {
	/// Print partition, coordinator, and optional local log and metric evidence as JSON.
	Bundle {
		/// Limit replica probes to one partition.
		#[arg(long)]
		partition: Option<Uuid>,
		/// Include redacted excerpts of known events in the last 128 KiB.
		#[arg(long)]
		log_file: Option<PathBuf>,
		/// Include relevant samples from the first 4 MiB of a Prometheus scrape.
		#[arg(long)]
		metrics_file: Option<PathBuf>,
		/// When the included scrape was collected, in Unix milliseconds.
		#[arg(long, requires = "metrics_file")]
		metrics_captured_at_unix_ms: Option<i64>,
	},
}

pub(crate) async fn storage(
	env: Arc<dyn Env>,
	config: Config,
	shutdown: Shutdown,
	command: super::Command,
) -> Result<Value> {
	let ctx = context(env, config, shutdown).await?;
	match command {
		super::Command::Coordinator(CoordinatorCommand::Show)
		| super::Command::Tablet(TabletCommand::Show { .. }) => super::execute(&ctx, command).await,
		_ => observe(&ctx, super::execute(&ctx, command)).await,
	}
}

pub(crate) async fn bundle(
	env: Arc<dyn Env>,
	config: Config,
	shutdown: Shutdown,
	command: Command,
) -> Result<Value> {
	let Command::Bundle {
		partition,
		log_file,
		metrics_file,
		metrics_captured_at_unix_ms,
	} = command;
	let clock = env.clock();
	let started_at = clock.observe()?.unix_ms;
	let (cluster, logs, metrics) = tokio::join!(
		async {
			let ctx = context(env.clone(), config.clone(), shutdown).await?;
			Ok(cluster(&ctx, partition).await)
		},
		capture_file(env.as_ref(), log_file, LOG_BYTES, true, |text| json!(
			log_excerpts(text, partition)
		)),
		capture_file(env.as_ref(), metrics_file, METRICS_BYTES, false, |text| {
			let age =
				metrics_captured_at_unix_ms.and_then(|captured| scrape_age(started_at, captured));
			json!({"capturedAtUnixMs": metrics_captured_at_unix_ms, "ageAtCaptureMs": age, "samples": metric_samples(text)})
		}),
	);
	let build = config.build_meta();
	Ok(json!({
		"captureStartedAtUnixMs": started_at, "captureFinishedAtUnixMs": clock.observe()?.unix_ms,
		"collector": { "version": build.version, "gitSha": build.git_sha },
		"configuration": config_summary(&config), "requestedPartition": partition,
		"cluster": section(cluster, "could not initialize diagnostics"), "logs": logs, "metrics": metrics,
	}))
}

async fn context(env: Arc<dyn Env>, config: Config, shutdown: Shutdown) -> Result<EngineContext> {
	let stores = create_diagnostic_object_stores(&config)?;
	let adapters = rivet_engine_context::production::adapters(&config, env.clone(), stores).await?;
	EngineContext::new(env, shutdown, config, adapters).await
}

async fn observe<T>(ctx: &EngineContext, work: impl Future<Output = Result<T>>) -> Result<T> {
	let topology = ctx.topology();
	let clock = ctx.env().clock();
	let start = rivet_env::timeout(clock.as_ref(), SAMPLE_TIMEOUT, topology.start(None)).await;
	let result = match start {
		Ok(Ok(())) => work.await,
		Ok(Err(error)) => Err(error),
		Err(error) => Err(error.into()),
	};
	let ups = ctx.ups()?;
	let transport = ups
		.shutdown(rivet_env::deadline_after(clock.as_ref(), SAMPLE_TIMEOUT)?)
		.await;
	let topology = topology.shutdown().await;
	let value = result?;
	transport?;
	topology?;
	Ok(value)
}

async fn cluster(ctx: &EngineContext, partition: Option<Uuid>) -> Value {
	let clock = ctx.env().clock();
	let topology = ctx.topology();
	let (placement, coordinator, manifest) = tokio::join!(
		observe(ctx, async {
			let (health, workers) = tokio::join!(
				health::execute(ctx, partition),
				rivet_env::timeout(clock.as_ref(), SAMPLE_TIMEOUT, topology.storage_workers()),
			);
			let workers = workers
				.map_err(anyhow::Error::from)
				.and_then(|result| result)
				.map(|workers| {
					workers
						.iter()
						.map(
							|worker| json!({"workerId": worker.id, "instanceId": worker.instance_id}),
						)
						.collect::<Vec<_>>()
				});
			Ok(json!({
				"partitionHealth": section(health.map(shareable_health), "partition sample failed"),
				"storageWorkers": section(workers.map(|workers| json!(workers)), "storage discovery unavailable"),
			}))
		}),
		rivet_env::timeout(
			clock.as_ref(),
			SAMPLE_TIMEOUT,
			coordinator(ctx, CoordinatorCommand::Show)
		),
		partition_manifest_view(ctx, partition, None, SAMPLE_TIMEOUT),
	);
	json!({
		"placement": section(placement, "storage discovery unavailable"),
		"coordinator": section(coordinator.map_err(Into::into).and_then(|result| result), "coordinator lease unavailable"),
		"manifest": section(manifest, "partition manifest unavailable"),
	})
}

pub(super) async fn volume_inspect(ctx: &EngineContext, key: VolumeAddress) -> Result<Value> {
	let manifest = super::read_manifest(ctx).await?;
	let (_, placement) = watch::channel(Some(manifest));
	let (refresh, _) = watch::channel(());
	let topology = ctx.topology();
	let observer = topology.clone();
	let config = ctx.config().depot();
	let capacity = config.volume_request_capacity();
	let timeout = Duration::from_millis(config.volume_request_timeout_ms());
	let requests = VolumeRequests::new(
		ctx.ups()?,
		placement,
		refresh,
		SubjectCapacities {
			incoming: capacity,
			outgoing: capacity,
		},
		timeout,
		Arc::new(move || {
			observer
				.snapshot()
				.is_ok_and(|s| s.status == rivet_topology::LeaseStatus::Observer)
		}),
		topology,
	)?;
	let response = requests
		.request(ClientRequest::RepairInspectRequest(RepairInspectRequest {
			volume_key: key.0.clone(),
		}))
		.await?;
	let ClientResponse::RepairInspection(inspection) = response else {
		bail!("volume inspection did not complete: {response:?}");
	};
	let clock = ctx.env().clock();
	let deadline = rivet_env::deadline_after(clock.as_ref(), timeout)?;
	let mut deletes = serde_json::Map::new();
	let unloaded_pointer = inspection.pointer.as_ref().filter(|pointer| {
		!inspection.incarnations.iter().any(|incarnation| {
			incarnation.volume_log_key.volume_incarnation == pointer.volume_incarnation
		})
	});
	let deleting = inspection
		.incarnations
		.iter()
		.filter(|view| view.deleting)
		.map(|view| view.volume_log_key.clone())
		.chain(unloaded_pointer.map(|pointer| VolumeLogKey {
			volume_key: key.0,
			volume_incarnation: pointer.volume_incarnation,
		}));
	for key in deleting {
		let progress =
			delete_activity(&requests, clock.as_ref(), deadline, &inspection, &key).await;
		deletes.insert(
			Uuid::from_bytes(key.volume_incarnation).to_string(),
			progress,
		);
	}
	let pointer = inspection.pointer.as_ref().map(|record| {
		json!({
			"volumeIncarnation": Uuid::from_bytes(record.volume_incarnation),
			"coldPosition": record.cold, "status": record.status,
		})
	});
	let incarnations = inspection
		.incarnations
		.iter()
		.map(|view| {
			let replicas: Vec<_> = view
				.members
				.iter()
				.map(|member| {
					json!({
						"workerId": Uuid::from_bytes(member.worker_id),
						"listed": member.listed, "coldPosition": member.state.cold,
					})
				})
				.collect();
			json!({
				"volumeIncarnation": Uuid::from_bytes(view.volume_log_key.volume_incarnation),
				"storedColdPosition": view.stored.as_ref().map(|record| &record.cold),
				"recordMissing": view.record_missing, "deleting": view.deleting, "replicas": replicas,
			})
		})
		.collect::<Vec<_>>();
	Ok(json!({
		"sampledAtUnixMs": clock.observe()?.unix_ms,
		"partitionId": Uuid::from_bytes(inspection.tablet_id),
		"partitionGrantEpoch": inspection.tablet_grant_epoch,
		"pointer": pointer, "incarnations": incarnations, "deleteProgress": deletes,
		"pendingOpen": inspection.pending_open, "pendingFork": inspection.pending_fork.is_some(),
	}))
}

async fn delete_activity(
	requests: &VolumeRequests,
	clock: &dyn Clock,
	deadline: u64,
	inspection: &RepairInspection,
	key: &VolumeLogKey,
) -> Value {
	let response = rivet_env::timeout_at(
		clock,
		deadline,
		requests.request(ClientRequest::RepairDiagnosticsRequest(
			RepairDiagnosticsRequest {
				volume_log_key: key.clone(),
				kind: RepairDiagnosticsKind::Activity,
				after: None,
				// The delete summary is among the first six direct lifecycle entries.
				limit: 6,
			},
		)),
	)
	.await;
	let result = match response {
		Ok(Ok(ClientResponse::RepairDiagnosticsPage(page))) => {
			delete_activity_view(page, inspection.tablet_id, inspection.tablet_grant_epoch)
		}
		_ => Err(anyhow::anyhow!(
			"maintainer did not return an activity page"
		)),
	};
	section(
		result,
		"delete phase unavailable or grant changed during inspection",
	)
}

fn delete_activity_view(
	page: RepairDiagnosticsPage,
	tablet: [u8; 16],
	epoch: u64,
) -> Result<Value> {
	for row in page.rows {
		let Some(RepairDiagnosticValue::RepairActivity(activity)) = row.decoded else {
			continue;
		};
		if activity.tablet_id != tablet || activity.tablet_grant_epoch != epoch {
			bail!("activity was sampled under a different grant");
		}
		if activity.kind.as_str() == "delete" && !activity.shared {
			return Ok(json!({"phase": activity.phase}));
		}
	}
	Ok(json!({"phase": null}))
}

fn config_summary(config: &Config) -> Value {
	let backend = match &config.object_storage().primary {
		ObjectStoreBackend::InMemory => "in_memory",
		ObjectStoreBackend::FileSystem(_) => "file_system",
		ObjectStoreBackend::S3(_) => "s3",
		ObjectStoreBackend::Azure(_) => "azure",
		ObjectStoreBackend::Gcs(_) => "gcs",
	};
	json!({
		"primaryObjectStore": backend,
		"persistentLogDirectoryConfigured": config.depot().log_directory.is_some(),
		"volumeRequestTimeoutMs": config.depot().volume_request_timeout_ms(),
	})
}

fn section(result: Result<Value>, failure: &'static str) -> Value {
	match result {
		Ok(value) => json!({ "status": "ok", "data": value }),
		Err(_) => json!({ "status": "unavailable", "reason": failure }),
	}
}

fn shareable_health(mut report: Value) -> Value {
	if let Some(partitions) = report["partitions"].as_array_mut() {
		for partition in partitions {
			if let Some(workers) = partition["workers"].as_array_mut() {
				for worker in workers.iter_mut().filter_map(Value::as_object_mut) {
					let failed = worker
						.remove("diskError")
						.is_some_and(|error| !error.is_null());
					worker.insert("diskObservationFailed".into(), json!(failed));
					worker.remove("maintainerLogStatus");
				}
			}
		}
	}
	report
}

async fn capture_file(
	env: &dyn Env,
	path: Option<PathBuf>,
	limit: u64,
	tail: bool,
	extract: impl FnOnce(&str) -> Value,
) -> Value {
	let Some(path) = path else {
		return json!({"status": "omitted"});
	};
	let clock = env.clock();
	let result: Result<_> = async {
		rivet_env::timeout(clock.as_ref(), SAMPLE_TIMEOUT, async {
			let mut file = env.fs().open_regular(path).await?;
			let end = file.seek(SeekFrom::End(0)).await?;
			let start = if tail { end.saturating_sub(limit) } else { 0 };
			file.seek(SeekFrom::Start(start)).await?;
			let mut bytes = Vec::new();
			file.take((end - start).min(limit))
				.read_to_end(&mut bytes)
				.await?;
			Ok((
				String::from_utf8_lossy(&bytes).into_owned(),
				start,
				end > limit,
			))
		})
		.await?
	}
	.await;
	match result {
		Ok((text, start, truncated)) => {
			let lines = if start > 0 {
				text.split_once('\n').map_or("", |(_, lines)| lines)
			} else if truncated {
				text.rsplit_once('\n').map_or("", |(lines, _)| lines)
			} else {
				&text
			};
			json!({"status": "ok", "source": "operator-provided file", "inputTruncated": truncated, "data": extract(lines)})
		}
		Err(_) => json!({"status": "unavailable", "reason": "could not read input file"}),
	}
}

/// Keep the latest safe excerpt per event, partition, or node pool.
fn log_excerpts(text: &str, selected: Option<Uuid>) -> Vec<Value> {
	const EVENTS: &[(&str, &str)] = &[
		(
			"restart_lease_wait",
			"a restart waits out the previous process's lease",
		),
		(
			"maintainer_unavailable",
			"no live member can take the grant",
		),
		(
			"cold_record_missing",
			"a volume has no stored record but a replica reports a cold position above zero",
		),
		("stop_pending", "stop pending"),
		("stop_stalled", "storage stop has made no progress"),
		(
			"stop_permitted",
			"storage worker received durable stop permit",
		),
		(
			"index_reconciliation",
			"node pool commands are waiting on active envoy index reconciliation",
		),
		("actor_selection_failed", "envoy selection failed"),
		(
			"node_registration_timeout",
			"serverful envoy startup timed out",
		),
		("node_connection_unavailable", "connect_unavailable"),
		("storage_unavailable", "depot.unavailable"),
	];
	let mut seen = BTreeSet::new();
	let mut excerpts = Vec::new();
	for line in text.lines().rev() {
		let Some(&(event, message)) = EVENTS.iter().find(|(_, message)| line.contains(message))
		else {
			continue;
		};
		let log = LogFields {
			line,
			json: serde_json::from_str(line).ok(),
		};
		let tablet_field = match event {
			"stop_pending" => Some("tablet"),
			"maintainer_unavailable" => Some("tablet_id"),
			_ => None,
		};
		let tablet = tablet_field.and_then(|key| Uuid::parse_str(log.text(key)?).ok());
		if tablet_field.is_some() && selected.is_some() && selected != tablet {
			continue;
		}
		let scope = (event == "index_reconciliation")
			.then(|| log.pool())
			.flatten();
		if !seen.insert((
			event,
			tablet,
			scope
				.as_ref()
				.map(|(ns, pool)| (ns.to_string(), pool.to_string())),
		)) {
			continue;
		}
		let cause = ["deadline elapsed", "timed_out"]
			.into_iter()
			.find(|cause| line.contains(cause));
		let mut excerpt = json!({
			"event": event, "message": message, "tabletId": tablet,
			"level": log.level(),
			"timestampUnixMs": log.text("ts").or_else(|| log.text("time"))
				.or_else(|| log.text("timestamp")).or_else(|| line.split_ascii_whitespace().next())
				.and_then(|time| rivet_util::timestamp::from_rfc3339(time).ok()),
			"cause": cause,
		});
		if event == "stop_pending" {
			excerpt["stopBlocker"] = json!(log.text("reason").filter(|reason| matches!(
				*reason,
				"GrantNotMoved"
					| "MaintainerOpening"
					| "ReplicaBehind"
					| "PeerDown" | "PeerStopping"
			)));
		}
		if event == "index_reconciliation" {
			if let Some((namespace, pool)) = scope {
				excerpt["namespace"] = json!(namespace);
				excerpt["pool"] = json!(pool);
			}
			excerpt["reconciliationProgress"] = log.reconciliation();
		}
		excerpts.push(excerpt);
		if excerpts.len() == 32 {
			break;
		}
	}
	excerpts.reverse();
	excerpts
}

/// Read selected JSON or logfmt fields without copying untrusted values into the bundle.
struct LogFields<'a> {
	line: &'a str,
	json: Option<Value>,
}

impl LogFields<'_> {
	fn value(&self, key: &str) -> Option<&Value> {
		let entry = self.json.as_ref()?;
		entry.get(key).or_else(|| entry.get("fields")?.get(key))
	}

	fn text(&self, key: &str) -> Option<&str> {
		if self.json.is_some() {
			return self.value(key)?.as_str();
		}
		let (mut quoted, mut escaped) = (false, false);
		self.line
			.split(|c: char| {
				if escaped {
					escaped = false;
				} else if c == '"' {
					quoted = !quoted;
				} else if c == '\\' && quoted {
					escaped = true;
				} else {
					return !quoted && c.is_ascii_whitespace();
				}
				false
			})
			.find_map(|field| {
				let (name, value) = field.split_once('=')?;
				(name == key).then(|| value.trim_matches('"'))
			})
	}

	fn level(&self) -> Option<&'static str> {
		let levels = [
			"TRACE", "DEBUG", "INFO", "WARN", "WARNING", "ERROR", "FATAL", "CRITICAL",
		];
		let level = self.text("level").or_else(|| self.text("severity"));
		levels.into_iter().find(|known| match level {
			Some(level) => level.eq_ignore_ascii_case(known),
			None => self
				.line
				.split_ascii_whitespace()
				.take(3)
				.any(|word| word == *known),
		})
	}

	fn pool(&self) -> Option<(&str, &str)> {
		let namespace = self.text("namespace")?;
		let pool = self.text("pool")?;
		pegboard::validation::namespace_name(namespace).ok()?;
		pegboard::validation::pool_name(pool).ok()?;
		Some((namespace, pool))
	}

	fn reconciliation(&self) -> Value {
		let phase = self.text("phase").filter(|phase| {
			matches!(
				*phase,
				"repairing_routes"
					| "cleaning_ambiguous_routes"
					| "removing_ambiguity_witnesses"
					| "adding_versions"
					| "pruning_versions"
					| "adding_name_versions"
					| "adding_pool_versions"
					| "ready"
			)
		});
		let number = |key| {
			self.value(key)
				.and_then(Value::as_u64)
				.or_else(|| self.text(key)?.parse().ok())
		};
		json!({
			"phase": phase, "pages": number("pages"), "timeSinceProgressMs": number("time_since_progress_ms"),
			"stalled": self.value("stalled").and_then(Value::as_bool).or_else(|| self.text("stalled")?.parse().ok()),
		})
	}
}

fn scrape_age(started_at: i64, captured_at: i64) -> Option<i64> {
	started_at
		.checked_sub(captured_at)
		.filter(|age| captured_at > 0 && *age >= 0)
}

fn metric_samples(text: &str) -> Vec<&str> {
	text.lines()
		.filter(|line| {
			let Some((name, fields)) = line.split_once(['{', ' ', '\t']) else {
				return false;
			};
			let values = fields.rsplit_once('}').map_or(fields, |(_, values)| values);
			let mut values = values.split_ascii_whitespace();
			if !values
				.next()
				.is_some_and(|value| value.parse::<f64>().is_ok())
				|| values
					.next()
					.is_some_and(|timestamp| timestamp.parse::<f64>().is_err())
				|| values.next().is_some()
			{
				return false;
			}
			matches!(
				name,
				"rivet_depot_kv_command_phase_duration_seconds_bucket"
					| "rivet_depot_kv_command_phase_duration_seconds_sum"
					| "rivet_depot_kv_command_phase_duration_seconds_count"
					| "rivet_depot_busiest_tablet_apply_wait_seconds"
					| "rivet_depot_busiest_tablet_apply_lag_seconds"
					| "rivet_depot_cold_store_l0_stalls_total"
					| "rivet_depot_cold_store_l0_ssts_max"
					| "rivet_depot_cold_store_l0_limit_max"
					| "rivet_depot_cold_store_compaction_lag_seconds_max"
					| "rivet_depot_cold_store_l0_backlog_oldest_timestamp_seconds"
					| "rivet_depot_stop_blocking_tablets"
					| "rivet_depot_coordinator_regrants_total"
					| "rivet_pegboard_envoy_index_reconciling"
					| "rivet_pegboard_envoy_index_reconciliation_pages_total"
					| "rivet_pegboard_envoy_index_reconciliation_last_progress_timestamp_seconds"
			)
		})
		.collect()
}
