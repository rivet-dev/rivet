//! Placement observations and deadlines live in the existing coordinator core.

use super::{State, grant, reconfiguration};
use crate::balancing_config::TabletBalancingConfig;
use crate::tablet_coordinator_machine::{
	Effects,
	effect::Effect,
	placement::{self, Id},
	types::Timer,
};
use rivet_data::generated::{
	depot_tablet_coordinator_protocol_v1::{
		CreateTablet, ReplaceReplica, SplitTablet, TabletCoordinatorRequest,
	},
	depot_tablet_manifest_v1::{TabletManifest, TabletSplit, WorkerStop},
	shared_depot_types_v1::{StorageWorkerDisk, TabletPhase},
};
use rivet_state_machine::Entropy;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BlockReason {
	WaitingForWorkers,
	ReplacementGrace,
	NoDestinationOrQuorum,
	SplitBlocked,
	ManifestHeadroom,
	/// Automatic placement is switched off by configuration.
	Disabled,
}
impl BlockReason {
	pub fn as_str(&self) -> &'static str {
		match self {
			Self::WaitingForWorkers => "workers",
			Self::ReplacementGrace => "grace",
			Self::NoDestinationOrQuorum => "destination_or_quorum",
			Self::SplitBlocked => "split",
			Self::ManifestHeadroom => "manifest_headroom",
			Self::Disabled => "disabled",
		}
	}
}
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Status {
	/// Tablets whose current or next persisted configuration lacks three known zones.
	pub zone_degraded_tablets: u64,
	/// Tablets with an unknown zone in either configuration, including absent workers.
	pub unknown_zone_tablets: u64,
	pub desired_tablets: u64,
	pub projected_tablets: u64,
	pub admitted_workers: u64,
	pub pending_splits: u64,
	pub pending_replacements: u64,
	/// Tablets an operator paused. Safety repairs still run; discretionary placement does not.
	pub paused_tablets: u64,
	pub search_complete: bool,
	pub replica_imbalance_ppm: u64,
	pub maintainer_imbalance_ppm: u64,
	pub blocked: Option<BlockReason>,
	pub disk_probes_in_flight: u32,
	pub waiting_disk_probes: usize,
	pub disk_probe_capacity: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Settings {
	/// Local storage configuration establishes zone policy before discovery or disk probes.
	pub require_zone_labels: bool,
	pub tablets_per_core: u32,
	pub destination_stability_ms: u64,
	pub missing_worker_ms: u64,
	/// Grace period for workers that departed under a durable stop permit before shrinking or
	/// treating them as gone. Defaults to 600000 ms (10 minutes).
	pub planned_stop_missing_worker_ms: u64,
	pub max_disk_probes: u32,
}
impl Default for Settings {
	fn default() -> Self {
		Self {
			require_zone_labels: false,
			tablets_per_core: 2,
			destination_stability_ms: 60_000,
			missing_worker_ms: 120_000,
			planned_stop_missing_worker_ms: 600_000,
			max_disk_probes: 4,
		}
	}
}
/// One continuous absence episode for an assigned `(worker_id, disk_incarnation)` pair.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
struct Absence {
	since_boot_ms: u64,
	/// Sticky while this absence episode observed a durable stop permit (`permitted_at.is_some()`),
	/// so a returning worker does not lose planned-stop grace during the brief window after
	/// `cleanup_stops` clears `manifest.stopping` and before its disk probe completes. Cleared
	/// immediately if the worker verifies on a different disk incarnation.
	planned_stop: bool,
	/// Set once the coordinator logs that this planned-stop worker stayed absent past
	/// `missing_worker_ms` and is waiting on the extended `planned_stop_missing_worker_ms` grace.
	#[serde(default)]
	warned_extended_grace: bool,
	/// Set once the worker verified on a different disk incarnation than this assigned disk,
	/// proving this disk did not return; prevents later stop permits on the replacement disk
	/// from restoring planned-stop grace to the stale disk.
	#[serde(default)]
	disk_replaced: bool,
}
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
enum Probe {
	Waiting { at_boot_ms: u64 },
	Running { operation: u64 },
	Verified { disk: Id },
}
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
struct Observation {
	zone: Option<String>,
	instance: Id,
	capacity: u32,
	/// Advertised version ranges, fixed for the observed process.
	versions: Option<std::sync::Arc<[rivet_topology::versions::FamilyVersions]>>,
	first_seen_boot_ms: u64,
	probe: Probe,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Balancing {
	/// Once configured or observed, zone policy survives loss of every labelled worker.
	require_zone_labels: bool,
	/// Whether the balancer may choose discretionary actions: bootstrapping tablets,
	/// splits, rebalancing replacements and grant moves. Off, it still observes workers and
	/// repairs, replacing dead or stopping replicas, restoring replica counts and repairing
	/// zone spread, since durability must not depend on the switch.
	enabled: bool,
	last_rejection: Option<BlockReason>,
	reported: Option<Status>,
	pub settings: Settings,
	workers: BTreeMap<Id, Observation>,
	absent_since_boot_ms: BTreeMap<(Id, Id), Absence>,
	/// Departures observed before the worker verified a disk incarnation; materialized into
	/// per-disk `absent_since_boot_ms` entries on the next `input()` call.
	#[serde(default)]
	pending_absence: BTreeMap<Id, Absence>,
	/// Deadline for retrying the same stale-disk owner's grant. Expired entries keep
	/// their order until the grant changes, so other tablets get a turn first.
	#[serde(default)]
	pub(super) replaced_owner_retry_at: BTreeMap<(Id, u64), u64>,
	pub search: Option<placement::Search>,
	armed_at: Option<u64>,
}
impl Balancing {
	pub fn new(settings: Settings) -> Self {
		Self {
			require_zone_labels: settings.require_zone_labels,
			enabled: true,
			last_rejection: None,
			reported: None,
			settings,
			workers: BTreeMap::new(),
			absent_since_boot_ms: BTreeMap::new(),
			pending_absence: BTreeMap::new(),
			replaced_owner_retry_at: BTreeMap::new(),
			search: None,
			armed_at: None,
		}
	}
	/// Sets the initial switch position before the balancer has observed anything.
	pub fn with_enabled(mut self, enabled: bool) -> Self {
		self.enabled = enabled;
		self
	}
	pub fn enabled(&self) -> bool {
		self.enabled
	}
	/// Applies a change of the switch. The next drive restarts the search with the new
	/// position, which is part of its input. Returns whether the position changed.
	pub(in crate::tablet_coordinator_machine) fn set_enabled(
		&mut self,
		enabled: bool,
		effects: &mut Effects,
	) -> bool {
		if self.enabled == enabled {
			return false;
		}
		self.enabled = enabled;
		self.search = None;
		self.last_rejection = None;
		effects.cancel_timer(Timer::Balance);
		self.armed_at = None;
		true
	}
	pub fn status(&self, manifest: &TabletManifest) -> Option<Status> {
		let pending_splits = manifest
			.tablets
			.iter()
			.filter(|t| t.split.is_some())
			.count() as u64;
		let pending_replacements = manifest
			.tablets
			.iter()
			.filter(|t| t.replica_set.phase != TabletPhase::Stable)
			.count() as u64;
		let paused_tablets = manifest.paused.len() as u64;
		let search = self.search.as_ref()?;
		let unavailable: Vec<_> = manifest
			.tablets
			.iter()
			.flat_map(|t| &t.replica_set.disks)
			.filter(|disk| {
				search
					.input
					.available
					.get(&disk.worker_id)
					.is_none_or(|worker| worker.disk_incarnation != disk.disk_incarnation)
			})
			.collect();
		let blocked = self.last_rejection.clone().or_else(|| {
			if search.input.destinations.is_empty()
				|| (self.enabled
					&& manifest.tablets.is_empty()
					&& search.input.destinations.len() < placement::TARGET_REPLICA_COUNT)
			{
				Some(BlockReason::WaitingForWorkers)
			} else if !unavailable.is_empty() {
				Some(
					if unavailable
						.iter()
						.any(|disk| search.input.may_replace(disk))
					{
						BlockReason::NoDestinationOrQuorum
					} else {
						BlockReason::ReplacementGrace
					},
				)
			} else if !self.enabled {
				// Repair still runs; only the discretionary actions below are held.
				Some(BlockReason::Disabled)
			} else if search.complete && search.projected_tablets < search.desired_tablets {
				Some(BlockReason::SplitBlocked)
			} else {
				None
			}
		});
		let (replica_imbalance_ppm, maintainer_imbalance_ppm) = search.imbalance_ppm();
		let mut zone_degraded_tablets = 0;
		let mut unknown_zone_tablets = 0;
		for tablet in &manifest.tablets {
			let next = match &tablet.replica_set.phase {
				TabletPhase::Stable => None,
				TabletPhase::Learning(phase) => Some(&phase.next),
				TabletPhase::Joint(phase) => Some(&phase.next),
			};
			let (degraded, unknown) = std::iter::once(&tablet.replica_set.members)
				.chain(next)
				.map(|members| {
					let spread = placement::zone_spread(
						members
							.iter()
							.map(|id| self.workers.get(id).and_then(|w| w.zone.as_deref())),
					);
					(spread.distinct != 3, spread.known != members.len())
				})
				.fold((false, false), |(degraded, unknown), (d, u)| {
					(degraded || d, unknown || u)
				});
			zone_degraded_tablets += u64::from(degraded);
			unknown_zone_tablets += u64::from(unknown);
		}
		Some(Status {
			zone_degraded_tablets,
			unknown_zone_tablets,
			desired_tablets: search.desired_tablets,
			projected_tablets: search.projected_tablets,
			admitted_workers: search.input.destinations.len() as u64,
			pending_splits,
			pending_replacements,
			paused_tablets,
			search_complete: search.complete,
			replica_imbalance_ppm,
			maintainer_imbalance_ppm,
			blocked,
			disk_probes_in_flight: self
				.workers
				.values()
				.filter(|w| matches!(w.probe, Probe::Running { .. }))
				.count() as u32,
			waiting_disk_probes: self
				.workers
				.values()
				.filter(|w| matches!(w.probe, Probe::Waiting { .. }))
				.count(),
			disk_probe_capacity: self.settings.max_disk_probes,
		})
	}
	pub(in crate::tablet_coordinator_machine) fn stop(&mut self, effects: &mut Effects) {
		self.clear(effects);
		if let Some(mut status) = self.reported.take() {
			status.disk_probes_in_flight = 0;
			status.waiting_disk_probes = 0;
			effects.execute(Effect::ObservePlacement {
				status,
				probe_limit_reached: false,
			});
		}
	}
	/// Drops worker observations and cancels their probes and deadlines, retaining zone policy.
	fn clear(&mut self, effects: &mut Effects) {
		for (worker, observation) in &self.workers {
			if let Probe::Running { operation } = observation.probe {
				effects.cancel_timer(Timer::DiskProbe(*worker, operation));
			}
		}
		effects.cancel_timer(Timer::Balance);
		self.workers.clear();
		self.absent_since_boot_ms.clear();
		self.pending_absence.clear();
		self.replaced_owner_retry_at.clear();
		self.search = None;
		self.last_rejection = None;
		self.armed_at = None;
	}
	pub(in crate::tablet_coordinator_machine) fn observed(
		&mut self,
		topology: &super::StopTopology,
		effects: &mut Effects,
	) {
		let now = effects.now_boot_ms();
		if now >= topology.valid_until_boot_ms {
			return;
		}
		// Policy depends on the whole discovery snapshot, never disk eligibility. A
		// failed probe, disappearance or new process cannot turn a labelled cluster
		// into an unlabelled development cluster for the rest of this coordinator's life.
		self.require_zone_labels |= !topology.zones.is_empty();
		self.workers.retain(|id, observation| {
			let same = topology.workers.get(id) == Some(&observation.instance)
				&& topology
					.capacities
					.get(id)
					.copied()
					.unwrap_or(TabletBalancingConfig::MILLICORES_PER_CORE)
					== observation.capacity;
			if !same {
				let absence = Absence {
					since_boot_ms: now,
					planned_stop: false,
					warned_extended_grace: false,
					disk_replaced: false,
				};
				match observation.probe {
					Probe::Verified { disk } => {
						self.absent_since_boot_ms
							.entry((*id, disk))
							.or_insert(absence);
					}
					Probe::Waiting { .. } | Probe::Running { .. } => {
						self.pending_absence.entry(*id).or_insert(absence);
					}
				}
				if let Probe::Running { operation } = observation.probe {
					effects.cancel_timer(Timer::DiskProbe(*id, operation));
				}
			}
			same
		});
		for (id, instance) in &topology.workers {
			let capacity = topology
				.capacities
				.get(id)
				.copied()
				.unwrap_or(TabletBalancingConfig::MILLICORES_PER_CORE);
			if capacity == 0 {
				continue;
			}
			let worker = self.workers.entry(*id).or_insert(Observation {
				zone: topology.zones.get(id).cloned(),
				instance: *instance,
				capacity,
				versions: topology.versions.get(id).cloned(),
				first_seen_boot_ms: now,
				probe: Probe::Waiting { at_boot_ms: now },
			});
			// The label is fixed for this process. A v1 renewal can hide it again when
			// an older reader lowers the write floor; absence cannot erase prior evidence.
			// The retain pass above discards it on an incarnation change.
			if let Some(zone) = topology.zones.get(id) {
				worker.zone = Some(zone.clone());
			}
		}
	}
	pub(in crate::tablet_coordinator_machine) fn probe_response(
		&mut self,
		worker: Id,
		operation: u64,
		result: Result<Id, String>,
		effects: &mut Effects,
	) {
		let Some(observation) = self.workers.get_mut(&worker) else {
			return;
		};
		if observation.probe != (Probe::Running { operation }) {
			return;
		}
		effects.cancel_timer(Timer::DiskProbe(worker, operation));
		observation.probe = match result {
			Ok(disk) if disk != [0; 16] => Probe::Verified { disk },
			_ => Probe::Waiting {
				at_boot_ms: effects.now_boot_ms().saturating_add(1000),
			},
		};
	}
	fn grace_ms(&self, absence: Absence) -> u64 {
		if absence.planned_stop {
			self.settings
				.planned_stop_missing_worker_ms
				.max(self.settings.missing_worker_ms)
		} else {
			self.settings.missing_worker_ms
		}
	}

	/// Assigned `(worker_id, disk_incarnation)` pairs that storage discovery has not shown on
	/// their assigned disk for at least the replacement grace, the same evidence that lets the
	/// balancer replace them. Keying by disk incarnation prevents a stale wiped disk on one
	/// tablet from flagging the same worker's freshly verified replacement disk on another
	/// tablet as missing.
	pub(in crate::tablet_coordinator_machine) fn missing_disks(
		&self,
		now: u64,
	) -> BTreeSet<(Id, Id)> {
		self.absent_since_boot_ms
			.iter()
			.filter(|(_, absence)| {
				now.saturating_sub(absence.since_boot_ms) >= self.grace_ms(**absence)
			})
			.map(|(disk, _)| *disk)
			.collect()
	}

	pub(in crate::tablet_coordinator_machine) fn record_planned_stop(&mut self, worker: Id) {
		for ((id, _), absence) in &mut self.absent_since_boot_ms {
			if *id == worker && !absence.disk_replaced {
				absence.planned_stop = true;
			}
		}
		if let Some(absence) = self.pending_absence.get_mut(&worker) {
			absence.planned_stop = true;
		}
	}

	pub(in crate::tablet_coordinator_machine) fn timer(&mut self) {
		self.armed_at = None;
	}
	fn input(&mut self, manifest: &TabletManifest, now: u64) -> placement::Input {
		let assigned: BTreeMap<Id, BTreeSet<Id>> = manifest
			.tablets
			.iter()
			.flat_map(|t| &t.replica_set.disks)
			.fold(BTreeMap::new(), |mut assigned, d| {
				assigned
					.entry(d.worker_id)
					.or_default()
					.insert(d.disk_incarnation);
				assigned
			});
		let assigned_disks: BTreeSet<(Id, Id)> = assigned
			.iter()
			.flat_map(|(id, disks)| disks.iter().map(|disk| (*id, *disk)))
			.collect();
		self.absent_since_boot_ms
			.retain(|key, _| assigned_disks.contains(key));
		self.pending_absence
			.retain(|id, _| assigned.contains_key(id));
		for &(id, disk_incarnation) in &assigned_disks {
			let has_stop_permit = manifest
				.stopping
				.iter()
				.any(|s| s.worker_id == id && s.permitted_at.is_some());
			let seed = self.pending_absence.get(&id).copied();
			match self.workers.get(&id).map(|w| &w.probe) {
				Some(Probe::Verified { disk }) if *disk == disk_incarnation => {
					self.absent_since_boot_ms.remove(&(id, disk_incarnation));
				}
				Some(Probe::Verified { .. }) => {
					// Verified on a different disk incarnation: this assigned disk did not come
					// back, so planned-stop restart grace no longer applies to it.
					let absence = self
						.absent_since_boot_ms
						.entry((id, disk_incarnation))
						.or_insert_with(|| {
							seed.unwrap_or(Absence {
								since_boot_ms: now,
								planned_stop: false,
								warned_extended_grace: false,
								disk_replaced: true,
							})
						});
					absence.planned_stop = false;
					absence.warned_extended_grace = false;
					absence.disk_replaced = true;
				}
				None => {
					let absence = self
						.absent_since_boot_ms
						.entry((id, disk_incarnation))
						.or_insert_with(|| {
							seed.unwrap_or(Absence {
								since_boot_ms: now,
								planned_stop: has_stop_permit,
								warned_extended_grace: false,
								disk_replaced: false,
							})
						});
					if !absence.disk_replaced {
						absence.planned_stop |= has_stop_permit;
					}
				}
				Some(Probe::Waiting { .. } | Probe::Running { .. }) => {
					// Apply any unverified-worker departure recorded by `observed`, and preserve
					// planned-stop absence while a returning worker's disk probe is in flight
					// after `cleanup_stops` removed its stopping entry.
					if let Some(seed) = seed {
						let absence = self
							.absent_since_boot_ms
							.entry((id, disk_incarnation))
							.or_insert(seed);
						if !absence.disk_replaced {
							absence.planned_stop |= seed.planned_stop;
						}
					}
					if let Some(absence) =
						self.absent_since_boot_ms.get_mut(&(id, disk_incarnation))
						&& !absence.disk_replaced
					{
						absence.planned_stop |= has_stop_permit;
					}
				}
			}
		}
		self.pending_absence.clear();
		if self.settings.planned_stop_missing_worker_ms > self.settings.missing_worker_ms {
			let missing_worker_ms = self.settings.missing_worker_ms;
			let planned_stop_missing_worker_ms = self.settings.planned_stop_missing_worker_ms;
			for ((id, disk_incarnation), absence) in &mut self.absent_since_boot_ms {
				if !absence.planned_stop || absence.warned_extended_grace {
					continue;
				}
				let absent_ms = now.saturating_sub(absence.since_boot_ms);
				let grace_ms = planned_stop_missing_worker_ms.max(missing_worker_ms);
				if absent_ms >= missing_worker_ms && absent_ms < grace_ms {
					absence.warned_extended_grace = true;
					tracing::warn!(
						worker_id = %uuid::Uuid::from_bytes(*id),
						disk_incarnation = %uuid::Uuid::from_bytes(*disk_incarnation),
						absent_ms,
						missing_worker_ms,
						planned_stop_missing_worker_ms,
						"holding replica placement for planned-stop worker past missing_worker_ms until planned_stop_missing_worker_ms"
					);
				}
			}
		}
		let available: BTreeMap<Id, placement::Worker> = self
			.workers
			.iter()
			.filter(|(id, _)| {
				!manifest
					.stopping
					.iter()
					.any(|s| s.worker_id == **id && s.permitted_at.is_some())
			})
			.filter_map(|(id, w)| {
				if let Probe::Verified { disk } = w.probe {
					Some((
						*id,
						placement::Worker {
							zone: w.zone.clone(),
							capacity_millicores: w.capacity,
							disk_incarnation: disk,
							versions: w.versions.clone(),
						},
					))
				} else {
					None
				}
			})
			.collect();
		let destinations = available
			.keys()
			.copied()
			.filter(|id| {
				!manifest.stopping.iter().any(|s| s.worker_id == *id)
					&& self.workers.get(id).is_some_and(|worker| {
						// A coordinator takeover loses its local observation age, not the
						// disk's durable assignments. The available map still requires a
						// fresh probe of this exact process; every assigned incarnation
						// must agree before using that disk without a new admission delay.
						assigned.get(id).is_some_and(|disks| {
							disks
								.iter()
								.all(|disk| *disk == available[id].disk_incarnation)
						}) || now.saturating_sub(worker.first_seen_boot_ms)
							>= self.settings.destination_stability_ms
					})
			})
			.collect();
		let permitted_stops = manifest
			.stopping
			.iter()
			.filter_map(|entry| entry.permitted_at.map(|_| entry.worker_id))
			.collect();
		placement::Input {
			require_zone_labels: self.require_zone_labels,
			available,
			destinations,
			permitted_stops,
			missing_disks: self.missing_disks(now),
			tablets_per_core: self.settings.tablets_per_core,
			discretionary: self.enabled,
		}
	}
	fn arm(&mut self, now: u64, effects: &mut Effects) {
		let warn_extended_grace =
			self.settings.planned_stop_missing_worker_ms > self.settings.missing_worker_ms;
		let next = self
			.workers
			.values()
			.flat_map(|w| {
				let admission = w
					.first_seen_boot_ms
					.saturating_add(self.settings.destination_stability_ms);
				let probe = if let Probe::Waiting { at_boot_ms } = w.probe {
					Some(at_boot_ms)
				} else {
					None
				};
				[Some(admission), probe]
			})
			.flatten()
			.chain(
				self.absent_since_boot_ms
					.values()
					.flat_map(|absence| {
						let grace = absence
							.since_boot_ms
							.saturating_add(self.grace_ms(*absence));
						let extended_grace_warn = if warn_extended_grace
							&& absence.planned_stop
							&& !absence.warned_extended_grace
						{
							Some(
								absence
									.since_boot_ms
									.saturating_add(self.settings.missing_worker_ms),
							)
						} else {
							None
						};
						[Some(grace), extended_grace_warn]
					})
					.flatten(),
			)
			.chain(self.replaced_owner_retry_at.values().copied())
			.filter(|deadline| *deadline > now)
			.min();
		let next = if self.search.as_ref().is_some_and(|s| !s.complete) {
			Some(next.map_or(now.saturating_add(1), |at| at.min(now.saturating_add(1))))
		} else {
			next
		};
		if next != self.armed_at {
			effects.cancel_timer(Timer::Balance);
			if let Some(at) = next {
				effects.arm_timer_at(Timer::Balance, at);
			}
			self.armed_at = next;
		}
	}
}

/// Only a freshly observed replacement process can supersede a durable stop intent.
pub(super) fn stop_applies(entry: &WorkerStop, fresh: Option<&super::StopTopology>) -> bool {
	fresh
		.and_then(|topology| topology.workers.get(&entry.worker_id))
		.is_none_or(|instance| instance == &entry.instance_id)
}

/// Drops stopping entries whose worker has already appeared under a different `instance_id`.
/// Before discarding a permitted stop entry, promotes any active absence record for that worker to
/// `planned_stop = true` so planned-stop grace survives when `cleanup_stops` or `request_stop`
/// clears `manifest.stopping` before `prepare_balancing` runs.
pub(in crate::tablet_coordinator_machine) fn prune_replaced_stops(
	manifest: &mut TabletManifest,
	topology: &super::StopTopology,
	mut balancing: Option<&mut Balancing>,
) -> bool {
	let before = manifest.stopping.len();
	manifest.stopping.retain(|entry| {
		let keep = stop_applies(entry, Some(topology));
		if !keep
			&& entry.permitted_at.is_some()
			&& let Some(balance) = balancing.as_deref_mut()
		{
			balance.record_planned_stop(entry.worker_id);
		}
		keep
	});
	before != manifest.stopping.len()
}

impl State {
	pub(in crate::tablet_coordinator_machine) fn cleanup_stops(
		&mut self,
		manifest: &mut TabletManifest,
		effects: &mut Effects,
	) -> bool {
		let Some(topology) = &self.discovery else {
			return false;
		};
		if effects.now_boot_ms() >= topology.valid_until_boot_ms {
			return false;
		}
		let removed = prune_replaced_stops(manifest, topology, self.balancing.as_mut());
		self.stop_rounds.retain(|worker, round| {
			let keep = manifest.stopping.iter().any(|s| {
				s.worker_id == *worker && s.instance_id == round.check.request.instance_id
			});
			if !keep {
				effects.execute(Effect::CancelStopReadinessRequest { worker: *worker });
			}
			keep
		});
		removed
	}
	/// A verified disk is valid only for the process that answered the balancer's probe.
	pub(super) fn verified_disk(&self, worker: &Id, topology: &super::StopTopology) -> Option<Id> {
		let observed = self.balancing.as_ref()?.workers.get(worker)?;
		if topology.workers.get(worker) != Some(&observed.instance) {
			return None;
		}
		match observed.probe {
			Probe::Verified { disk } => Some(disk),
			_ => None,
		}
	}

	pub(in crate::tablet_coordinator_machine) fn prepare_balancing(
		&mut self,
		manifest: &TabletManifest,
		effects: &mut Effects,
	) {
		let (Some(balance), Some(topology)) = (self.balancing.as_mut(), &self.discovery) else {
			return;
		};
		if effects.now_boot_ms() >= topology.valid_until_boot_ms {
			return;
		}
		balance.observed(topology, effects);
		let mut slots = (balance.settings.max_disk_probes as usize).saturating_sub(
			balance
				.workers
				.values()
				.filter(|w| matches!(w.probe, Probe::Running { .. }))
				.count(),
		);
		for (worker, observation) in &mut balance.workers {
			if slots == 0 {
				break;
			}
			if manifest
				.stopping
				.iter()
				.any(|s| s.worker_id == *worker && s.permitted_at.is_some())
			{
				continue;
			}
			if let Probe::Waiting { at_boot_ms } = observation.probe
				&& at_boot_ms <= effects.now_boot_ms()
			{
				// Operation ids live only in memory, start at zero for each coordinator
				// lifetime and grow by one per issued request, so u64 cannot overflow.
				self.next_operation = self
					.next_operation
					.checked_add(1)
					.expect("operation id exhausted");
				let operation = self.next_operation;
				observation.probe = Probe::Running { operation };
				slots -= 1;
				effects.arm_timer_after(
					Timer::DiskProbe(*worker, operation),
					self.operation_timeout_ms,
				);
				effects.execute(Effect::DiskProbeRequest {
					worker: *worker,
					instance: observation.instance,
					capacity: observation.capacity,
					operation,
				});
			}
		}
		if !balance.replaced_owner_retry_at.is_empty() {
			let current_grants: BTreeSet<_> = manifest
				.tablets
				.iter()
				.map(|tablet| (tablet.id, tablet.tablet_grant_epoch))
				.collect();
			balance
				.replaced_owner_retry_at
				.retain(|grant, _| current_grants.contains(grant));
		}
		// This also arms grace/admission deadlines while a manual write takes precedence.
		let input = balance.input(manifest, effects.now_boot_ms());
		if balance.search.as_ref().is_none_or(|search| {
			search.manifest_version != manifest.tablet_manifest_version || search.input != input
		}) {
			balance.last_rejection = None;
			balance.search = Some(placement::Search::new(manifest, input));
		}
		balance.arm(effects.now_boot_ms(), effects);
	}
	pub(in crate::tablet_coordinator_machine) fn balance(
		&mut self,
		manifest: &mut TabletManifest,
		effects: &mut Effects,
		entropy: &Entropy,
	) -> Option<placement::PlacementKind> {
		let balance = self.balancing.as_mut()?;
		let topology = self.discovery.as_ref()?;
		if effects.now_boot_ms() >= topology.valid_until_boot_ms {
			return None;
		}
		let action = balance
			.search
			.as_mut()
			.and_then(|search| search.step_with_kind(manifest, 1024));
		balance.arm(effects.now_boot_ms(), effects);
		let (action, kind) = action?;
		let search = balance.search.as_ref()?;

		// Actions name workers and tablets from the search's observations. Check each
		// reference against them and reject the action instead of trusting it.
		let available = &search.input.available;
		let disk_incarnation = |id: &Id| {
			available
				.get(id)
				.map(|worker| worker.disk_incarnation)
				.ok_or(super::Reject::InvalidCommand)
		};
		let mut candidate = manifest.clone();
		let mut alarm_candidate = self.alarms.clone();
		let now = effects.clocks().unix_ms;
		let changed = (|| match action {
			placement::Action::Bootstrap { members, tablets } => {
				// A fresh manifest has no database to checkpoint. Provision the initial
				// ranges directly, as the operator's provision command does, rather than
				// freezing a parent whose first cold open has not happened yet.
				// Bound work in this transition; oversized startup targets require the
				// operator's bounded provisioning command instead.
				if tablets > 1024 || members.is_empty() {
					return Err(super::Reject::InvalidCommand);
				}
				let disks = members
					.iter()
					.map(|id| {
						Ok(StorageWorkerDisk {
							worker_id: *id,
							disk_incarnation: disk_incarnation(id)?,
						})
					})
					.collect::<Result<Vec<_>, super::Reject>>()?;
				let mut rng = entropy.clone().rng();
				let step = u128::MAX / u128::from(tablets);
				for index in 0..tablets {
					let id = *rng.uuid_v4().as_bytes();
					let command = super::Command {
						request_id: 0,
						topology: None,
						tablet_id: id,
						split: None,
						requested_at: now,
						request: TabletCoordinatorRequest::CreateTablet(CreateTablet {
							hash_range: depot_types::PartitionKeyHashRange {
								start: (step * u128::from(index)).to_be_bytes(),
								end: (index + 1 < tablets)
									.then(|| (step * u128::from(index + 1)).to_be_bytes()),
							},
							members: disks.clone(),
						}),
					};
					if alarm_candidate.enabled {
						alarm_candidate.apply(&mut candidate, &command, None, None)?;
					} else {
						super::apply(&mut candidate, &command, None)?;
					}
					grant(
						&mut candidate,
						id,
						members[index as usize % members.len()],
						now,
					)?;
				}
				Ok(true)
			}
			placement::Action::Grow { tablet, joining } => {
				let mut next = candidate
					.tablets
					.iter()
					.find(|t| t.id == tablet)
					.ok_or(super::Reject::UnknownTablet)?
					.replica_set
					.members
					.clone();
				next.push(joining);
				let disk = StorageWorkerDisk {
					worker_id: joining,
					disk_incarnation: disk_incarnation(&joining)?,
				};
				reconfiguration::resize(&mut candidate, &tablet, next, Some(disk), now)
			}
			placement::Action::Grant { tablet, maintainer } => {
				grant(&mut candidate, tablet, maintainer, now)
			}
			placement::Action::Shrink { tablet, leaving } => {
				let next = candidate
					.tablets
					.iter()
					.find(|t| t.id == tablet)
					.ok_or(super::Reject::UnknownTablet)?
					.replica_set
					.members
					.iter()
					.copied()
					.filter(|id| *id != leaving)
					.collect();
				reconfiguration::resize(&mut candidate, &tablet, next, None, now)
			}
			placement::Action::Replace {
				tablet,
				leaving,
				joining,
				maintainer,
			} => {
				let disk = disk_incarnation(&joining)?;
				// A draining owner may retain its current grant to bring in a survivor.
				// Only an actual grant change goes through the new-allocation check.
				if candidate
					.tablets
					.iter()
					.find(|t| t.id == tablet)
					.and_then(|t| t.maintainer)
					!= Some(maintainer)
				{
					grant(&mut candidate, tablet, maintainer, now)?;
				}
				reconfiguration::replace(
					&mut candidate,
					&ReplaceReplica {
						tablet_id: tablet,
						leaving,
						joining: StorageWorkerDisk {
							worker_id: joining,
							disk_incarnation: disk,
						},
					},
					now,
				)
			}
			placement::Action::Split { tablet, midpoint } => {
				let mut rng = entropy.clone().rng();
				let proposal = TabletSplit {
					split_key_hash: midpoint,
					left_tablet_id: *rng.uuid_v4().as_bytes(),
					right_tablet_id: *rng.uuid_v4().as_bytes(),
					checkpoint_id: *rng.uuid_v4().as_bytes(),
				};
				let command = super::Command {
					request_id: 0,
					topology: None,
					tablet_id: tablet,
					split: Some(proposal),
					requested_at: now,
					request: TabletCoordinatorRequest::SplitTablet(SplitTablet {
						tablet_id: tablet,
						split_key_hash: midpoint,
					}),
				};
				if alarm_candidate.enabled {
					alarm_candidate.apply(&mut candidate, &command, None, Some(topology))
				} else {
					super::apply(&mut candidate, &command, Some(topology))
				}
			}
		})();
		if changed != Ok(true)
			|| super::validate(&candidate).is_err()
			|| (alarm_candidate.enabled
				&& super::alarms::validate(&alarm_candidate.envelope(candidate.clone())).is_err())
		{
			balance.last_rejection = Some(BlockReason::NoDestinationOrQuorum);
			return None;
		}
		if !crate::tablet_coordinator_machine::store::has_completion_headroom(
			&candidate,
			&alarm_candidate,
		) {
			balance.last_rejection = Some(BlockReason::ManifestHeadroom);
			return None;
		}
		self.alarms = alarm_candidate;
		*manifest = candidate;
		Some(kind)
	}
	pub(in crate::tablet_coordinator_machine) fn publish_balancing(
		&mut self,
		manifest: &TabletManifest,
		effects: &mut Effects,
	) {
		if let Some(balance) = self.balancing.as_mut()
			&& let Some(status) = balance.status(manifest)
			&& balance.reported.as_ref() != Some(&status)
		{
			let probe_limit_reached = status.waiting_disk_probes > 0
				&& status.disk_probes_in_flight >= status.disk_probe_capacity
				&& balance.reported.as_ref().is_none_or(|previous| {
					previous.waiting_disk_probes == 0
						|| previous.disk_probes_in_flight < previous.disk_probe_capacity
				});
			balance.reported = Some(status.clone());
			effects.execute(Effect::ObservePlacement {
				status,
				probe_limit_reached,
			});
		}
	}
}
