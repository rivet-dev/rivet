//! A deployment-wide view of partition membership from the coordinator and storage discovery.

use super::{Snapshot, StorageDiscoverySnapshot, runner::Client};
use rivet_data::generated::{
	depot_tablet_manifest_v1::TabletManifest, shared_depot_types_v1::TabletPhase,
};
use rivet_env::Clock;
use rivet_metrics::{REGISTRY, prometheus::*};
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use tokio::sync::watch;

const SAMPLE_INTERVAL_MS: u64 = 5_000;

lazy_static::lazy_static! {
	static ref OBSERVATION: IntGauge = register_int_gauge_with_registry!(
		"depot_partition_observation", "Partition membership evidence: 0 missing, 1 expired discovery, 2 observed.",
		*REGISTRY
	).unwrap();
	static ref VALID_UNTIL: Gauge = register_gauge_with_registry!(
		"depot_partition_observation_valid_until_timestamp_seconds", "Expiry of this coordinator's last observed partition metrics. Zero without evidence.",
		*REGISTRY
	).unwrap();
	static ref PARTITIONS_BY_LIVE_VOTERS: IntGaugeVec = register_int_gauge_vec_with_registry!(
		Opts::new("depot_partitions_by_live_voters", "Observed partition count by number of live voters in each set. Next counts Joint voter sets only."),
		&["voter_set", "live"],
		*REGISTRY
	).unwrap();
	static ref WITHOUT_MAJORITY: IntGauge = register_int_gauge_with_registry!(
		"depot_partitions_without_majority", "Partitions with too few Active storage workers in a required voter set.",
		*REGISTRY
	).unwrap();
	static ref WITHOUT_MAINTAINER: IntGauge = register_int_gauge_with_registry!(
		"depot_partitions_without_live_maintainer", "Partitions with no assigned maintainer in Active storage discovery.",
		*REGISTRY
	).unwrap();
	static ref MAJORITY_LOSS_AGE: Gauge = register_gauge_with_registry!(
		"depot_partition_oldest_majority_loss_seconds", "Longest continuously observed majority loss of one partition during this coordinator tenure.",
		*REGISTRY
	).unwrap();
	static ref REPLACEMENTS: IntCounter = register_int_counter_with_registry!(
		"depot_partition_replica_replacements_total", "Completed voter replacements observed in Stable assignments during a coordinator tenure.",
		*REGISTRY
	).unwrap();
}

type Id = [u8; 16];

#[derive(Default)]
struct Observation {
	unavailable_since: BTreeMap<Id, Duration>,
	previous_voters: BTreeMap<Id, Vec<(Id, Id)>>,
	last_sample_deadline_ms: u64,
}

impl Observation {
	fn replacements(&mut self, manifest: &TabletManifest) -> u64 {
		let mut current = BTreeMap::new();
		let mut total = 0;
		for tablet in &manifest.tablets {
			let previous = self.previous_voters.remove(&tablet.id);
			let set = &tablet.replica_set;
			let current_voters = || {
				set.disks
					.iter()
					.filter(|disk| set.members.contains(&disk.worker_id))
					.map(|d| (d.worker_id, d.disk_incarnation))
					.collect::<Vec<_>>()
			};
			if !matches!(set.phase, TabletPhase::Stable) {
				current.insert(tablet.id, previous.unwrap_or_else(current_voters));
				continue;
			}
			let disks = current_voters();
			if let Some(previous) = previous {
				let added = disks.iter().filter(|disk| !previous.contains(disk)).count();
				let removed = previous.iter().filter(|disk| !disks.contains(disk)).count();
				let replacements = added.min(removed);
				if replacements > 0 {
					total += replacements as u64;
					tracing::info!(
						tablet_id = %uuid::Uuid::from_bytes(tablet.id),
						manifest_version = manifest.tablet_manifest_version,
						replacements,
						"partition replica replacement observed"
					);
				}
			}
			current.insert(tablet.id, disks);
		}
		self.previous_voters = current;
		total
	}

	fn sample(
		&mut self,
		manifest: Option<&TabletManifest>,
		discovery: Option<&StorageDiscoverySnapshot>,
		boot_ms: u64,
	) {
		let sampled_at_unix_ms = crate::metrics::telemetry_now_ms();
		if let Some(manifest) = manifest {
			REPLACEMENTS.inc_by(self.replacements(manifest));
		}
		let (Some(manifest), Some(discovery)) = (manifest, discovery) else {
			self.invalidate(0);
			return;
		};
		let remaining_ms = discovery.valid_until_boot_ms.saturating_sub(boot_ms);
		if remaining_ms == 0 {
			self.invalidate(1);
			return;
		}
		if boot_ms > self.last_sample_deadline_ms {
			self.unavailable_since.clear();
		}
		let valid_ms = remaining_ms.min(2 * SAMPLE_INTERVAL_MS);
		self.last_sample_deadline_ms = boot_ms.saturating_add(valid_ms);

		let live = |id: &Id| discovery.workers.contains(id);
		let now = crate::metrics::telemetry_elapsed();
		// A validated replica set contains one to three voters.
		let mut current_voters = [0; 4];
		let mut next_voters = [0; 4];
		let mut missing_maintainer = 0;
		let mut oldest = Duration::ZERO;
		let mut unavailable = BTreeMap::new();
		for tablet in &manifest.tablets {
			let set = &tablet.replica_set;
			let (current, next, majority) = voters(&set.members, &set.phase, live);
			current_voters[current] += 1;
			if let Some(next) = next {
				next_voters[next] += 1;
			}
			missing_maintainer += i64::from(!tablet.maintainer.as_ref().is_some_and(live));
			if !majority {
				let started = self.unavailable_since.remove(&tablet.id).unwrap_or(now);
				oldest = oldest.max(now.saturating_sub(started));
				unavailable.insert(tablet.id, started);
			}
		}
		self.unavailable_since = unavailable;
		for (voter_set, counts) in [("current", current_voters), ("next", next_voters)] {
			for (live, count) in ["0", "1", "2", "3"].into_iter().zip(counts) {
				PARTITIONS_BY_LIVE_VOTERS
					.with_label_values(&[voter_set, live])
					.set(count);
			}
		}
		WITHOUT_MAJORITY.set(self.unavailable_since.len() as i64);
		WITHOUT_MAINTAINER.set(missing_maintainer);
		MAJORITY_LOSS_AGE.set(oldest.as_secs_f64());
		VALID_UNTIL.set(sampled_at_unix_ms.saturating_add(valid_ms) as f64 / 1000.0);
		OBSERVATION.set(2);
	}

	fn invalidate(&mut self, status: i64) {
		self.unavailable_since.clear();
		VALID_UNTIL.set(0.0);
		OBSERVATION.set(status);
	}
}

fn voters(
	current: &[Id],
	phase: &TabletPhase,
	live: impl Fn(&Id) -> bool,
) -> (usize, Option<usize>, bool) {
	let count = |members: &[Id]| members.iter().filter(|id| live(id)).count();
	let current_live = count(current);
	let current_majority = current_live > current.len() / 2;
	match phase {
		TabletPhase::Joint(phase) => {
			let next_live = count(&phase.next);
			(
				current_live,
				Some(next_live),
				current_majority && next_live > phase.next.len() / 2,
			)
		}
		TabletPhase::Stable | TabletPhase::Learning(_) => (current_live, None, current_majority),
	}
}

impl Drop for Observation {
	fn drop(&mut self) {
		self.invalidate(0);
	}
}

pub(super) async fn observe(
	clock: Arc<dyn Clock>,
	client: Client,
	snapshot: watch::Receiver<Snapshot>,
) {
	let mut observation = Observation::default();
	lazy_static::initialize(&REPLACEMENTS);
	while let Ok(boot_ms) = clock.boot_ms() {
		if !client.may_serve() || snapshot.has_changed().is_err() {
			break;
		}
		let (manifest, discovery) = {
			let snapshot = snapshot.borrow();
			if snapshot.stopped {
				break;
			}
			(
				snapshot.confirmed_manifest.clone(),
				snapshot.discovery.clone(),
			)
		};
		observation.sample(manifest.as_deref(), discovery.as_ref(), boot_ms);
		if clock
			.sleep_until(boot_ms.saturating_add(SAMPLE_INTERVAL_MS))
			.await
			.is_err()
		{
			break;
		}
	}
}
