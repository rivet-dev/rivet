//! Stop checks consume only a complete barrier status round begun after admission.

use super::{MaintainerPhase, MaintainerState, lifecycle::ReplicaOpenStep, poll};
use crate::tablet_maintainer_machine::{
	Effects,
	effect::MaintainerEffect,
	types::{OpId, RequestId},
};
use depot_types::VolumeLogKey;
use rivet_data::generated::{
	depot_log_shard_v1::VolumeLogReplicaState,
	depot_storage_worker_protocol_v1::{
		NotReady, ReadinessPurpose, StaleTabletGrantEpoch, StaleTabletReplicaSet, StopReadiness,
		StopReadinessResponse as Response,
	},
	shared_depot_fs_v2::FsVolumeStatus,
	shared_depot_types_v1::{
		ClientIdentity, TabletPhase, VolumeBlocker, VolumeHolder, VolumeLogPosition,
		VolumeLogReplicaStatus,
	},
};
use rivet_topology::worker::WorkerId;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// A real stop intent cannot resume this process. Keep its create barrier for the
/// grant's lifetime, including after a reply is cancelled or membership changes.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
struct OwnerQuiescence {
	instance: [u8; 16],
	/// None for a real process stop; only ordinary handoffs can resume at a newer version.
	manifest_version: Option<u64>,
	/// Callers admitted before the barrier may still draw their original incarnation.
	initializers: BTreeSet<RequestId>,
	/// Only mutations already admitted by the barrier can delay it. Later existing
	/// opens retain durable incarnation authority and cannot extend this set.
	loads: BTreeSet<OpId>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) struct Checks {
	pub(super) startup: super::startup::Checks,
	owner: Option<OwnerQuiescence>,
	/// Each waiting request with the barrier generation that must finish before it is answered.
	pending: BTreeMap<RequestId, (StopReadiness, u64)>,
	observations: BTreeMap<VolumeLogKey, BTreeMap<WorkerId, VolumeLogReplicaState>>,
	/// Authoritative `VolumeNotLoaded` answers in the current stop-readiness barrier round.
	absent: BTreeMap<VolumeLogKey, BTreeSet<WorkerId>>,
}

/// Existing opens remain available; only drawing a fresh incarnation is quiesced.
pub(crate) fn may_initialize(state: &MaintainerState, id: RequestId) -> bool {
	state
		.stop_checks
		.owner
		.as_ref()
		.is_none_or(|owner| owner.initializers.contains(&id))
}

/// A load descended from an admitted initializer remains a barrier after its caller expires.
pub(crate) fn load_started(state: &mut MaintainerState, id: OpId, key: &VolumeLogKey) {
	let Some(owner) = &mut state.stop_checks.owner else {
		return;
	};
	if state
		.pending
		.get(&key.0.volume_key)
		.is_some_and(|pending| owner.initializers.contains(&pending.caller.request_id))
	{
		owner.loads.insert(id);
	}
}

pub(crate) fn load_finished(state: &mut MaintainerState, id: OpId) {
	if let Some(owner) = &mut state.stop_checks.owner {
		owner.loads.remove(&id);
	}
}

fn initializing(state: &MaintainerState) -> bool {
	let Some(owner) = &state.stop_checks.owner else {
		return false;
	};
	let waiting_caller = state
		.pending
		.values()
		.any(|pending| owner.initializers.contains(&pending.caller.request_id))
		|| state
			.awaiting_deletion
			.values()
			.any(|caller| owner.initializers.contains(&caller.request_id));
	let unacknowledged_creation = state.loaded_volumes.values().any(|volume| {
		volume
			.creation
			.as_ref()
			.is_some_and(|creation| !creation.acknowledged)
	});
	waiting_caller || unacknowledged_creation || !owner.loads.is_empty()
}

fn quiesce_owner(state: &mut MaintainerState, request: &StopReadiness) -> bool {
	if state.tablet.maintainer != Some(request.worker_id) {
		return true;
	}
	if let Some(owner) = &mut state.stop_checks.owner {
		if owner.instance != request.worker_incarnation {
			return false;
		}
		// A real stop upgrades an ordinary barrier without forgetting admitted work.
		owner.manifest_version = None;
		return true;
	}
	let initializers = state
		.pending
		.values()
		.map(|pending| &pending.caller)
		.chain(state.awaiting_deletion.values())
		.filter(|caller| caller.mode != crate::tablet_maintainer_machine::types::OpenMode::Existing)
		.map(|caller| caller.request_id)
		.collect();
	state.stop_checks.owner = Some(OwnerQuiescence {
		instance: request.worker_incarnation,
		manifest_version: None,
		initializers,
		loads: state
			.operations
			.iter()
			.filter_map(|(id, operation)| {
				matches!(
					operation,
					super::Operation::Load { step, .. } if !matches!(step, ReplicaOpenStep::UnloadClaim(_))
				)
				.then_some(*id)
			})
			.collect(),
	});
	true
}

/// One coherent observation carries the grant as well as the global CAS fence.
pub(crate) fn manifest_observed(
	state: &mut MaintainerState,
	version: u64,
	tablet: rivet_data::generated::depot_tablet_manifest_v1::Tablet,
	effects: &mut Effects,
) {
	if version < state.manifest_version {
		return;
	}
	if version == state.manifest_version && tablet != state.tablet {
		super::fence(state, effects);
		return;
	}
	let same_owner = tablet.id == state.tablet.id
		&& tablet.tablet_grant_epoch == state.tablet.tablet_grant_epoch
		&& tablet.maintainer == state.tablet.maintainer;
	let assignment_changed = tablet != state.tablet;
	super::assignment::update(state, tablet, effects);
	if assignment_changed {
		super::unload::mark_scope(state, super::unload::UnloadScope::All);
	}
	state.manifest_version = version;
	if same_owner
		&& !matches!(
			state.phase,
			MaintainerPhase::Fenced | MaintainerPhase::Stopped
		) && state
		.stop_checks
		.owner
		.as_ref()
		.is_some_and(|owner| owner.manifest_version.is_some_and(|fence| version > fence))
	{
		state.stop_checks.owner = None;
		super::lazy_fork_waiters::handoff_ended(state);
	}
}

/// An imported child can finish recovery before its mandatory ready report can be
/// persisted: that report may be queued behind this same prepared handoff. It has
/// admitted no new work while Opening, and the next owner resumes the exact durable
/// bootstrap source. Keep recovery/replay and the initializer barrier independent.
fn recovered_opening_child(state: &MaintainerState) -> bool {
	state.phase == MaintainerPhase::Opening
		&& state.alarms.reporting_ready
		&& state.alarms.initialization.as_ref().is_some_and(|source| {
			state.tablet.parent_tablet_id == Some(source.parent_id)
				&& state.tablet.hash_range == source.hash_range
		}) && super::maintainer_log::ready(state)
		&& !super::maintainer_log::replay::replaying(state)
		&& super::membership::quorum(&state.tablet.replica_set, |worker| {
			state.listed.contains(worker)
		})
}

/// Ordinary handoff never polls for closed clients or unloads their claims. Its only
/// obligation is to complete creates already admitted before changing the grant.
pub(crate) fn handoff(
	state: &mut MaintainerState,
	id: RequestId,
	request: rivet_data::generated::depot_storage_worker_protocol_v1::StopReadiness,
	stop_intent: bool,
	effects: &mut Effects,
) {
	use rivet_data::generated::depot_storage_worker_protocol_v1::ReadinessPurpose;
	let ReadinessPurpose::Handoff(purpose) = &request.purpose else {
		reply(effects, id, Response::NotServing);
		return;
	};
	let version = purpose.tablet_manifest_version;
	if request.tablet_id != state.tablet.id
		|| request.tablet_grant_epoch != state.tablet.tablet_grant_epoch
		|| request.tablet_replica_set_version != state.tablet.replica_set.tablet_replica_set_version
		|| state.tablet.maintainer != Some(request.worker_id)
		|| version < state.manifest_version
	{
		reply(effects, id, Response::NotServing);
		return;
	}
	if version != state.manifest_version
		|| !(state.phase == MaintainerPhase::Serving
			|| (!stop_intent
				&& (state.phase == MaintainerPhase::Frozen || recovered_opening_child(state))))
	{
		reply(
			effects,
			id,
			Response::NotReady(NotReady {
				blocking_volumes: 0,
				sample: vec![],
			}),
		);
		return;
	}
	if state.stop_checks.owner.as_ref().is_some_and(|owner| {
		owner.instance != request.worker_incarnation
			|| owner
				.manifest_version
				.is_some_and(|captured| captured != version)
	}) {
		reply(effects, id, Response::NotServing);
		return;
	}
	if state.stop_checks.owner.is_none() {
		quiesce_owner(state, &request);
		state
			.stop_checks
			.owner
			.as_mut()
			.expect("current owner")
			.manifest_version = (!stop_intent).then_some(version);
	}
	if stop_intent {
		state
			.stop_checks
			.owner
			.as_mut()
			.expect("current owner")
			.manifest_version = None;
	}

	let response = if initializing(state) {
		Response::NotReady(NotReady {
			blocking_volumes: 0,
			sample: vec![],
		})
	} else {
		state
			.stop_checks
			.owner
			.as_mut()
			.expect("current owner")
			.initializers
			.clear();
		Response::Ready
	};
	reply(effects, id, response);
}

pub(super) fn reply(effects: &mut Effects, request_id: RequestId, response: Response) {
	effects.execute(MaintainerEffect::StopReadinessResponse {
		request_id,
		response,
	});
}

/// Retry hint on a stop-readiness check refused because the maintainer's budget is full.
const OVERLOADED_RETRY_AFTER_MS: u64 = 100;

/// A stop-readiness refusal of a full request budget: nothing was checked, retry later.
pub(crate) fn overloaded() -> Response {
	Response::Overloaded(
		rivet_data::generated::depot_storage_worker_protocol_v1::Overloaded {
			retry_after_ms: OVERLOADED_RETRY_AFTER_MS,
		},
	)
}

pub(crate) fn admit(
	state: &mut MaintainerState,
	id: RequestId,
	request: StopReadiness,
	effects: &mut Effects,
) {
	let response = if request.tablet_id != state.tablet.id
		|| request.tablet_grant_epoch != state.tablet.tablet_grant_epoch
	{
		Some(Response::StaleTabletGrantEpoch(StaleTabletGrantEpoch {
			tablet_grant_epoch: state.tablet.tablet_grant_epoch,
		}))
	} else if request.tablet_replica_set_version
		!= state.tablet.replica_set.tablet_replica_set_version
	{
		Some(Response::StaleTabletReplicaSet(StaleTabletReplicaSet {
			replica_set: state.tablet.replica_set.clone(),
		}))
	} else if !quiesce_owner(state, &request) {
		Some(Response::NotServing)
	} else if state.phase != MaintainerPhase::Serving {
		Some(Response::NotReady(NotReady {
			blocking_volumes: 0,
			sample: vec![],
		}))
	} else if state.request_count() >= state.config.max_requests as usize {
		Some(overloaded())
	} else if state.loaded_volumes.is_empty() && !initializing(state) {
		if let Some(owner) = &mut state.stop_checks.owner {
			owner.initializers.clear();
		}
		Some(Response::Ready)
	} else {
		None
	};
	if let Some(response) = response {
		reply(effects, id, response);
		return;
	}
	super::catch_up::stop_requested(state, &request.worker_id);
	let generation = poll::refresh_all(state, effects);
	state.stop_checks.pending.insert(id, (request, generation));
	// The round may already have finished inside `refresh_all` when nothing is loaded
	// for it to visit.
	if poll::refreshed(state, generation) {
		completed(state, effects);
	}
}

/// A barrier round began; observations from earlier rounds no longer count.
pub(crate) fn started(state: &mut MaintainerState) {
	state.stop_checks.observations.clear();
	state.stop_checks.absent.clear();
	state.stop_checks.startup.observations.clear();
	state.stop_checks.startup.absent.clear();
}

pub(crate) fn absent(
	state: &mut MaintainerState,
	generation: u64,
	key: &VolumeLogKey,
	worker: &WorkerId,
) {
	if state
		.stop_checks
		.pending
		.values()
		.any(|(_, requested)| *requested <= generation)
	{
		state
			.stop_checks
			.absent
			.entry(key.clone())
			.or_default()
			.insert(worker.clone());
	}
}

pub(crate) fn observe(
	state: &mut MaintainerState,
	key: &VolumeLogKey,
	worker: &WorkerId,
	observed: &VolumeLogReplicaState,
) {
	if !state.stop_checks.pending.is_empty() {
		state
			.stop_checks
			.observations
			.entry(key.clone())
			.or_default()
			.insert(worker.clone(), observed.clone());
	}
}

/// Called only after all status requests in the round have completed or timed out.
/// Volumes admitted during the round must also have fresh observations or block it.
pub(crate) fn completed(state: &mut MaintainerState, effects: &mut Effects) {
	let mut tiering = BTreeSet::new();
	let mut needs_delete_pass = false;
	let mut reloads = BTreeMap::new();
	let mut records = BTreeSet::new();
	let done: Vec<_> = state
		.stop_checks
		.pending
		.iter()
		.filter(|(_, (_, generation))| poll::refreshed(state, *generation))
		.map(|(id, _)| *id)
		.collect();
	for id in done {
		let (request, _) = state
			.stop_checks
			.pending
			.remove(&id)
			.expect("pending check");
		let required =
			depot_types::stop::required_voters(&state.tablet.replica_set, &request.worker_id);
		let mut blocking_volumes = 0;
		let mut sample = Vec::new();
		let mut released = Vec::new();
		for (key, volume) in &state.loaded_volumes {
			if super::unload::closed_through(state, key).is_some()
				|| super::deletion::ready_for_stop(state, key, volume, &mut needs_delete_pass)
			{
				continue;
			}
			// An incarnation whose stored record is lost serves nobody and is never unloaded
			// or repaired by this maintainer, so a member of it that no client will bring in
			// sync must not hold a worker's stop; the stopping worker's disk keeps its replica.
			if super::filesystem::is_record_missing(state, key) {
				continue;
			}
			let observations = state.stop_checks.observations.get(key);
			let absent = state.stop_checks.absent.get(key);
			let committed_prefix = super::filesystem::committed_prefix(state, key);
			let covers_stop_floor = |cold: &VolumeLogPosition| {
				cold.volume_seq >= committed_prefix.volume_seq
					&& cold.client_epoch >= committed_prefix.client_epoch
			};
			if minority_cold_covered(state, key, volume, observations, absent, &covers_stop_floor) {
				continue;
			}
			let mut blocked = false;
			for worker in &required {
				let observed =
					observations.and_then(|members| members.get(&WorkerId::from_bytes(*worker)));
				if observed.is_some_and(|r| {
					r.status == VolumeLogReplicaStatus::InSync
						|| covered_by_cold(state, key, volume, observations, *worker, r)
				}) {
					continue;
				}
				blocked = true;
				let unknown_stored_row = match &volume.stored_row {
					super::StoredRow::Unknown => true,
					super::StoredRow::Absent
					| super::StoredRow::Present(_)
					| super::StoredRow::Lost => false,
				};
				if matches!(request.purpose, ReadinessPurpose::Stop)
					&& ((unknown_stored_row
						&& observations.is_some_and(|answers| {
							answers.iter().any(|(worker, replica)| {
								state.disk_incarnation(worker).is_some()
									&& super::membership::voter(&state.tablet.replica_set, worker)
									&& !replica.lost_entries && replica.status
									!= VolumeLogReplicaStatus::Deleted
							})
						})) || needs_fresh_stop_record(
						state,
						key,
						volume,
						observations,
						absent,
						&covers_stop_floor,
					)) {
					records.insert(key.clone());
				}
				if observed.is_none()
					&& matches!(request.purpose, ReadinessPurpose::Stop)
					&& let Some(source) =
						cold_reload_source(state, key, volume, observations, false)
				{
					reloads.insert((key.clone(), WorkerId::from_bytes(*worker)), source);
				}
				if sample.len() < 16 {
					sample.push(VolumeBlocker {
						volume_log_key: key.0.clone(),
						member: *worker,
						status: observed.map(|r| r.status.clone()),
						appended_seq: observed.map_or(0, |r| r.appended.volume_seq),
						committed_seq: observed
							.map_or(0, |r| super::filesystem::committed_on(state, key, r)),
					});
				}
			}
			blocking_volumes += u64::from(blocked);
			if blocked
				&& matches!(request.purpose, ReadinessPurpose::Stop)
				&& state.filesystem.volumes.get(key).is_some_and(|volume| {
					volume.applied.volume_seq > volume.record.cold.volume_seq
						|| !volume.record_persisted
				}) {
				tiering.insert(key.clone());
			}
			if !volume
				.creation
				.as_ref()
				.is_some_and(|creation| !creation.acknowledged)
				&& claimed_by(volume, &request.worker_id, &request.worker_incarnation)
				&& super::membership::quorum(&state.tablet.replica_set, |worker| {
					observations
						.and_then(|members| members.get(worker))
						.is_some_and(|replica| {
							replica.claimed_client.is_some()
								&& replica.claimed_holder.as_ref().is_some_and(|holder| {
									holder.worker_id == request.worker_id
										&& holder.worker_incarnation == request.worker_incarnation
								})
						})
				}) && let Some(client) = volume
				.members
				.values()
				.filter_map(|replica| replica.claimed_client.as_ref())
				.max_by_key(|client| client.client_epoch)
			{
				released.push((key.clone(), client.clone()));
			}
		}
		for (key, client) in released {
			unload_released(
				state,
				key,
				client,
				rivet_data::generated::shared_depot_types_v1::VolumeHolder {
					worker_id: request.worker_id,
					worker_incarnation: request.worker_incarnation,
				},
			);
		}
		let ready = blocking_volumes == 0 && !initializing(state);
		if ready && let Some(owner) = &mut state.stop_checks.owner {
			owner.initializers.clear();
		}
		reply(
			effects,
			id,
			if ready {
				Response::Ready
			} else {
				Response::NotReady(NotReady {
					blocking_volumes,
					sample,
				})
			},
		);
	}
	for key in records {
		super::filesystem::load_stop_record(state, key);
	}
	// A closed writer may never reopen to repair a survivor. Move its already-applied
	// data through ordinary throttled tiering so recovery can catch up, instead of
	// holding the stop for the full batching age. Readiness still needs fresh proof.
	for key in tiering {
		super::filesystem::request_due_flush(state, &key, effects);
	}
	// A closed client's cold-only quorum may never reopen to restore an absent survivor.
	// Reload it without making it a voter; a later complete barrier must observe it before
	// issuing permission. Never queue this round's proof beyond its immediate dispatch.
	for ((key, worker), source) in reloads {
		super::member_repair::absent_at_cold(state, key, worker, source, effects);
	}
	super::startup::completed(state, effects, &mut needs_delete_pass);
	if needs_delete_pass {
		super::deletion::request_pass(state, effects);
	}
	state.stop_checks.observations.clear();
	state.stop_checks.absent.clear();
	state.stop_checks.startup.observations.clear();
	state.stop_checks.startup.absent.clear();
}

/// The existing recovery operations are also available to startup checks. They never
/// quiesce creates, replay a close, or grant permission from recovery progress alone.
pub(super) fn recover_replica(
	state: &mut MaintainerState,
	key: &VolumeLogKey,
	worker: &WorkerId,
	fx: &mut Effects,
) {
	let Some(volume) = state.loaded_volumes.get(key) else {
		return;
	};
	let observations = state.stop_checks.startup.observations.get(key);
	let unknown_stored_row = match &volume.stored_row {
		super::StoredRow::Unknown => true,
		super::StoredRow::Absent | super::StoredRow::Present(_) | super::StoredRow::Lost => false,
	};
	let read_record = unknown_stored_row
		&& observations.is_some_and(|answers| {
			answers.iter().any(|(worker, replica)| {
				state.disk_incarnation(worker).is_some()
					&& super::membership::voter(&state.tablet.replica_set, worker)
					&& !replica.lost_entries
					&& replica.status != VolumeLogReplicaStatus::Deleted
			})
		});
	let reload = if observations
		.and_then(|answers| answers.get(worker))
		.is_none()
	{
		cold_reload_source(state, key, volume, observations, false)
	} else {
		None
	};
	let tier = state.filesystem.volumes.get(key).is_some_and(|volume| {
		volume.applied.volume_seq > volume.record.cold.volume_seq || !volume.record_persisted
	});
	if read_record {
		super::filesystem::load_stop_record(state, key.clone());
	}
	if tier {
		super::filesystem::request_due_flush(state, key, fx);
	}
	if let Some(source) = reload {
		super::member_repair::absent_at_cold(state, key.clone(), worker.clone(), source, fx);
	}
}

/// A durable row and a fresh intact replica authorize nonvoting reconstruction only. Existing
/// replicas are returned unchanged by Load, including an unseen suffix. Only the later fresh
/// quorum proof in `covered_by_cold` may count the reconstructed replica for permission.
pub(super) fn cold_reload_source(
	state: &MaintainerState,
	key: &VolumeLogKey,
	volume: &super::LoadedVolume,
	observations: Option<&BTreeMap<WorkerId, VolumeLogReplicaState>>,
	for_voter_repair: bool,
) -> Option<super::member_repair::LoadSource> {
	if !for_voter_repair && state.tablet.replica_set.phase != TabletPhase::Stable {
		return None;
	}
	if state.operations.index().forget_orphans.contains_key(key) {
		return None;
	}
	let observations = observations?;
	let row = match &volume.stored_row {
		super::StoredRow::Present(row) => row,
		super::StoredRow::Unknown | super::StoredRow::Absent | super::StoredRow::Lost => {
			return None;
		}
	};
	let within_row = |replica: &VolumeLogReplicaState| {
		replica.status != VolumeLogReplicaStatus::Deleted
			&& replica.appended.volume_seq <= row.cold.volume_seq
			&& replica.known_committed_volume_seq <= row.cold.volume_seq
	};
	if row.status != FsVolumeStatus::Live
		|| row.volume_incarnation != key.0.volume_incarnation
		|| super::filesystem::known_committed(state, key) > row.cold.volume_seq
		|| volume
			.members
			.values()
			.chain(observations.values())
			.any(|replica| !within_row(replica))
	{
		return None;
	}
	let cold_quorum = observations.iter().any(|(worker, replica)| {
		if for_voter_repair {
			return false;
		}
		covered_by_cold(
			state,
			key,
			volume,
			Some(observations),
			*worker.as_bytes(),
			replica,
		)
	});
	let in_sync_source = observations.iter().any(|(worker, replica)| {
		super::membership::voter(&state.tablet.replica_set, worker)
			&& state.disk_incarnation(worker).is_some()
			&& replica.status == VolumeLogReplicaStatus::InSync
			&& !replica.lost_entries
			&& replica.cold == row.cold
			&& replica.appended == row.cold
	});
	if !cold_quorum && !in_sync_source {
		return None;
	}
	let mut fence: Option<(&ClientIdentity, Option<&VolumeHolder>)> = None;
	for replica in volume.members.values().chain(observations.values()) {
		let Some(client) = replica.claimed_client.as_ref() else {
			continue;
		};
		let observed_holder = replica.claimed_holder.as_ref();
		if let Some((previous, holder)) = fence {
			if previous.client_epoch == client.client_epoch {
				// A trim can copy the seal without its holder. Keep the known holder
				// and reject conflicting client identities or holders.
				let holder_conflict =
					holder != observed_holder && holder.is_some() && observed_holder.is_some();
				if previous != client || holder_conflict {
					return None;
				}
				fence = Some((client, holder.or(observed_holder)));
				continue;
			}
			if previous.client_epoch > client.client_epoch {
				continue;
			}
		}
		fence = Some((client, observed_holder));
	}
	Some(super::member_repair::LoadSource {
		cold: row.cold.clone(),
		claimed_client: fence.map(|(client, _)| client.clone()),
		claimed_holder: fence.and_then(|(_, holder)| holder.cloned()),
	})
}

/// Whether `worker`'s replica of `key`, observed in this round, held every acknowledged
/// entry at the durable cold row. InSync and Repairing targets require the same cold
/// evidence; InSync status alone does not replace a voting read quorum for startup.
///
/// This is the proof an open uses to promote a caught-up member (see
/// `lifecycle::promote_caught_up`): a quorum of this round's answers holds nothing above the
/// stored cold row, no observed member holds or knows a commit above it, and the replica ends
/// exactly at that row without lost entries. An acknowledged entry above the row would be on one
/// of that quorum, so every entry acknowledged by then is in the cold store and on this replica.
/// A Repairing replica still needs an exact-tail match before voting.
///
/// The round fences no client, as for an in-sync survivor: a live client may still commit above
/// the row afterwards on its in-sync members and must bring this member in sync itself before it
/// can commit without the stopping worker.
///
/// Without this, nothing would release the stop when the client that should promote the member is
/// gone: a client that closed before repairing it leaves the close to an unload that waits for
/// tiering, and a new grant does not know about that close. The volume then parks under the
/// client's still-live process and never goes idle.
pub(super) fn covered_by_cold(
	state: &MaintainerState,
	key: &VolumeLogKey,
	volume: &super::LoadedVolume,
	observations: Option<&BTreeMap<WorkerId, VolumeLogReplicaState>>,
	worker: [u8; 16],
	replica: &VolumeLogReplicaState,
) -> bool {
	// Mirror the phases in which an open may promote: Learning keeps the old voting quorum, while
	// a Joint configuration needs the opener's own claim, so a stop during one keeps waiting.
	let replica_set = &state.tablet.replica_set;
	let current_voter = match &replica_set.phase {
		TabletPhase::Stable => true,
		TabletPhase::Learning(_) => replica_set.members.contains(&worker),
		TabletPhase::Joint(_) => false,
	};
	let row = match &volume.stored_row {
		super::StoredRow::Present(row) => row,
		super::StoredRow::Unknown | super::StoredRow::Absent | super::StoredRow::Lost => {
			return false;
		}
	};
	if !current_voter
		|| state
			.disk_incarnation(&WorkerId::from_bytes(worker))
			.is_none()
		|| !matches!(
			replica.status,
			VolumeLogReplicaStatus::InSync | VolumeLogReplicaStatus::Repairing
		) || replica.lost_entries
		|| replica.appended != row.cold
		|| replica.cold != row.cold
		|| row.status != FsVolumeStatus::Live
		|| row.volume_incarnation != key.0.volume_incarnation
		|| super::filesystem::known_committed(state, key) > row.cold.volume_seq
	{
		return false;
	}

	let within_row = |member: &VolumeLogReplicaState| {
		member.status != VolumeLogReplicaStatus::Deleted
			&& member.appended.volume_seq <= row.cold.volume_seq
			&& member.known_committed_volume_seq <= row.cold.volume_seq
	};
	let observed_suffix = volume
		.members
		.values()
		.chain(
			observations
				.into_iter()
				.flat_map(|members| members.values()),
		)
		.any(|member| !within_row(member));
	let answered_within_row = super::membership::quorum(replica_set, |member| {
		observations
			.and_then(|members| members.get(member))
			.is_some_and(|answer| !answer.lost_entries && within_row(answer))
	});
	answered_within_row && !observed_suffix
}

/// Whether the newest claim on `volume` belongs to the stopping process. A later process of
/// the same worker is a different holder that may have the volume open.
fn claimed_by(
	volume: &super::LoadedVolume,
	worker: &[u8; 16],
	worker_incarnation: &[u8; 16],
) -> bool {
	super::holders::holder(volume).is_some_and(|holder| {
		holder.worker_id == *worker && holder.worker_incarnation == *worker_incarnation
	})
}

/// Replays the joined process's close, including volumes on tablets where it stores no replica.
/// Fresh quorum observations identify the released process. The captured claim is checked
/// atomically by conditional forget, so a concurrent replacement writer is never adopted.
/// This hint can finish fully cold history; it never takes over an unpublished suffix.

fn unload_released(
	state: &mut MaintainerState,
	key: VolumeLogKey,
	client: rivet_data::generated::shared_depot_types_v1::ClientIdentity,
	holder: rivet_data::generated::shared_depot_types_v1::VolumeHolder,
) {
	// A frozen tablet refuses closes, so it must not replay one either.
	if state.phase != MaintainerPhase::Serving {
		return;
	}
	let Some(volume) = state.loaded_volumes.get(&key) else {
		return;
	};
	if volume.is_deleted()
		|| state.pending.contains_key(&key.0.volume_key)
		|| state.unloading.contains_key(&key)
		|| state.deleting.contains_key(&key)
	{
		return;
	}
	tracing::info!(
		volume = ?key,
		"unloading a volume the stopping worker released, so its stop is not blocked"
	);
	super::unload::begin(
		state,
		key,
		super::unload::UnloadReason::Released { client, holder },
	);
}

/// Whether a loaded volume is a non-voting cold-covered minority (zero members or fewer than
/// a quorum with no `InSync` member, such as a lone `Repairing` survivor) that does not need to
/// block startup or stop readiness.
///
/// An `InSync` lone survivor still goes through `cold_reload_source` (or `startup::minority_leftover`
/// when only the joiner stores it). Every original voter must have freshly answered or reported the
/// volume absent in this round, fewer than a quorum may store the volume, no lifecycle mutation or
/// load may be in flight, a live stored row of this incarnation must cover `covers_floor_fn`, and
/// every observed replica must stay within that row without `lost_entries`.
///
/// If all voters report the volume absent while the committed floor exceeds the stored cold row,
/// this returns `false` and logs an error so proved committed data loss halts the roll (while
/// `needs_fresh_stop_record` refreshes `stored_row` from the cold store so a stale cache never
/// causes a false-positive stall).
pub(super) fn minority_cold_covered(
	state: &MaintainerState,
	key: &VolumeLogKey,
	volume: &super::LoadedVolume,
	observations: Option<&BTreeMap<WorkerId, VolumeLogReplicaState>>,
	absent: Option<&BTreeSet<WorkerId>>,
	covers_floor_fn: impl Fn(&VolumeLogPosition) -> bool,
) -> bool {
	// Learning keeps the original voting configuration (`replica_set.members`) as the sole
	// committing set, so full voter observation proves no hot commit above cold. Joint uses
	// two overlapping majorities and stays excluded.
	if !matches!(
		state.tablet.replica_set.phase,
		TabletPhase::Stable | TabletPhase::Learning(_)
	) {
		return false;
	}
	if volume.creation.is_some()
		|| volume.unacknowledged_cold_open.is_some()
		|| state.pending.contains_key(&key.0.volume_key)
		|| state.operations.index().loads.contains_key(key)
	{
		return false;
	}
	let cold_observed = state.tablet.replica_set.members.iter().all(|member| {
		let member = WorkerId::from_bytes(*member);
		observations.is_some_and(|answers| answers.contains_key(&member))
			|| absent.is_some_and(|set| set.contains(&member))
	});
	if !cold_observed {
		return false;
	}
	let stores = |worker: &WorkerId| {
		observations
			.and_then(|answers| answers.get(worker))
			.is_some_and(|replica| replica.status != VolumeLogReplicaStatus::Deleted)
	};
	if super::membership::quorum(&state.tablet.replica_set, stores) {
		return false;
	}
	// A lone InSync survivor can reload absent peers via `cold_reload_source` (or pass via
	// `startup::minority_leftover` when held only by the joiner). Only 0-member leftovers and
	// non-voting (`Repairing`) minorities use this predicate.
	if observations
		.into_iter()
		.flat_map(|answers| answers.values())
		.any(|replica| replica.status == VolumeLogReplicaStatus::InSync)
	{
		return false;
	}
	let row = match &volume.stored_row {
		super::StoredRow::Present(row) => row,
		super::StoredRow::Unknown | super::StoredRow::Absent | super::StoredRow::Lost => {
			return false;
		}
	};
	if row.status != FsVolumeStatus::Live || row.volume_incarnation != key.0.volume_incarnation {
		return false;
	}
	if !covers_floor_fn(&row.cold) {
		return false;
	}
	observations
		.into_iter()
		.flat_map(|answers| answers.values())
		.all(|replica| {
			replica.status != VolumeLogReplicaStatus::Deleted
				&& !replica.lost_entries
				&& replica.appended.volume_seq <= row.cold.volume_seq
				&& replica.known_committed_volume_seq <= row.cold.volume_seq
		})
}

/// Whether readiness should refresh `stored_row` from the cold store before keeping a non-voting
/// minority blocked. Prevents a stale cached `stored_row` (for example after an offload advanced
/// cold) from holding readiness forever on a false-positive `committed_prefix > stored_row.cold`.
pub(super) fn needs_fresh_stop_record(
	state: &MaintainerState,
	key: &VolumeLogKey,
	volume: &super::LoadedVolume,
	observations: Option<&BTreeMap<WorkerId, VolumeLogReplicaState>>,
	absent: Option<&BTreeSet<WorkerId>>,
	covers_floor_fn: impl Fn(&VolumeLogPosition) -> bool,
) -> bool {
	if !matches!(
		state.tablet.replica_set.phase,
		TabletPhase::Stable | TabletPhase::Learning(_)
	) || volume.creation.is_some()
		|| volume.unacknowledged_cold_open.is_some()
		|| state.pending.contains_key(&key.0.volume_key)
	{
		return false;
	}
	let cold_observed = state.tablet.replica_set.members.iter().all(|member| {
		let member = WorkerId::from_bytes(*member);
		observations.is_some_and(|answers| answers.contains_key(&member))
			|| absent.is_some_and(|set| set.contains(&member))
	});
	if !cold_observed {
		return false;
	}
	let stores = |worker: &WorkerId| {
		observations
			.and_then(|answers| answers.get(worker))
			.is_some_and(|replica| replica.status != VolumeLogReplicaStatus::Deleted)
	};
	if super::membership::quorum(&state.tablet.replica_set, stores) {
		return false;
	}
	let answers_ok = observations
		.into_iter()
		.flat_map(|answers| answers.values())
		.all(|replica| {
			replica.status == VolumeLogReplicaStatus::Repairing && !replica.lost_entries
		});
	if !answers_ok {
		return false;
	}
	match &volume.stored_row {
		super::StoredRow::Unknown => true,
		super::StoredRow::Absent | super::StoredRow::Lost => false,
		super::StoredRow::Present(row) => {
			row.status == FsVolumeStatus::Live
				&& row.volume_incarnation == key.0.volume_incarnation
				&& (!covers_floor_fn(&row.cold)
					|| observations
						.into_iter()
						.flat_map(|answers| answers.values())
						.any(|replica| {
							replica.appended.volume_seq > row.cold.volume_seq
								|| replica.known_committed_volume_seq > row.cold.volume_seq
						}))
		}
	}
}

/// Assignment changes and fencing invalidate the whole observation round.
pub(crate) fn cancel(state: &mut MaintainerState, effects: &mut Effects) {
	super::startup::cancel(state, effects);
	for (id, _) in std::mem::take(&mut state.stop_checks.pending) {
		reply(effects, id, Response::NotServing);
	}
	state.stop_checks.observations.clear();
	state.stop_checks.absent.clear();
}

pub(crate) fn pending(state: &MaintainerState) -> usize {
	state.stop_checks.pending.len() + super::startup::pending(state)
}
