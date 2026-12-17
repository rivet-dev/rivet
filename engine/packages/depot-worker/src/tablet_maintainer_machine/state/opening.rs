//! Cold-store fencing precedes paginated discovery on a member quorum.

use super::{LoadedVolume, MaintainerPhase, MaintainerState, Operation, RecoveryFailure, fence};
use crate::tablet_maintainer_machine::{Effects, effect::MaintainerEffect, types::*};
use depot_types::{VolumeLogKey, listing_order, partition_key_hash};
use rivet_data::generated::{
	depot_storage_worker_protocol_v1::{self as wire, StorageWorkerRequest, StorageWorkerResponse},
	shared_depot_types_v1::VolumeLogReplicaStatus,
};
use rivet_topology::worker::WorkerId;

/// Opening establishes the object-store fence before any shard grant is raised.
pub(crate) fn start(state: &mut MaintainerState, effects: &mut Effects) {
	if state.phase != MaintainerPhase::Opening || !state.operations.is_empty() {
		return;
	}
	let op_id = state.begin(Operation::OpenCold, effects);
	effects.execute(MaintainerEffect::OpenColdRequest {
		op_id,
		tablet: state.tablet.clone(),
		rows_version: state.config.write_versions.fs_rows,
	});
}

/// Only the current store-open completion can begin member discovery.
pub(crate) fn opened(
	state: &mut MaintainerState,
	id: OpId,
	result: Result<
		Option<rivet_data::generated::depot_maintainer_log_v2::MaintainerLogRecord>,
		String,
	>,
	effects: &mut Effects,
) {
	if !matches!(state.operations.get(&id), Some(Operation::OpenCold)) {
		return;
	}
	state.finish(id, effects);
	let record = match result {
		Ok(record) => record,
		Err(error) => {
			tracing::warn!(%error, "tablet cold store open failed; fencing the maintainer");
			fence(state, effects);
			return;
		}
	};
	// The record holds the highest version of each family in the tablet's data. Opening
	// data this binary cannot read would misread it, so refuse before replay.
	if let Some(record) = &record
		&& let Err(error) = rivet_data::families::check_marks(&record.version_marks)
	{
		effects.execute(MaintainerEffect::RecordVersionRefused {
			family: error.family.0,
			mark: error.mark,
			max_read: error.max_read,
		});
		// Tell the coordinator first, so it stops granting the tablet to workers like this
		// one. The report is bounded by its operation timer and fences on any outcome.
		if !super::version_marks::report_refusal(state, &record.version_marks, effects) {
			fence(state, effects);
		}
		return;
	}
	super::maintainer_log::record_read(state, record);
	for worker in state.members() {
		list(state, worker, None, effects);
	}
}

/// Each page carries the same grant, range and retired parent as the admitted assignment.
pub(crate) fn list(
	state: &mut MaintainerState,
	worker: WorkerId,
	after: Option<VolumeLogKey>,
	effects: &mut Effects,
) {
	if matches!(
		state.phase,
		MaintainerPhase::Fenced | MaintainerPhase::Stopped | MaintainerPhase::Draining
	) || state.listed.contains(&worker)
		|| !state.members().contains(&worker)
	{
		return;
	}
	let request =
		StorageWorkerRequest::ListTabletReplicasRequest(wire::ListTabletReplicasRequest {
			tablet_replica_set_version: state.tablet.replica_set.tablet_replica_set_version,
			tablet_grant: state.grant(),
			hash_range: state.tablet.hash_range,
			retired_parent: state.tablet.parent_tablet_id,
			after: after.clone().map(Into::into),
			max_replicas: state.config.tuning().listing_page_size,
		});
	let op_id = state.begin(
		Operation::List {
			worker: worker.clone(),
			after,
		},
		effects,
	);
	effects.execute(MaintainerEffect::ReplicaRequest {
		op_id,
		worker_id: worker,
		request,
	});
}

/// Complete listing pages, rather than individual keys, establish opening quorum evidence.
pub(crate) fn listed(
	state: &mut MaintainerState,
	worker: WorkerId,
	after: Option<VolumeLogKey>,
	result: Result<StorageWorkerResponse, String>,
	effects: &mut Effects,
) {
	// A reply to discovery started before an assignment update cannot restore
	// a removed member or begin another page under the newer configuration.
	if !state.members().contains(&worker) {
		return;
	}
	// A transport error, a refusal and NotServing, which a healthy shard answers while it
	// waits for this phase's manifest, all leave the member's coverage unknown. Retry the
	// page; a member that never answers holds Learning until the coordinator's Learning
	// deadline aborts the change, never until its coverage is waived.
	let Ok(StorageWorkerResponse::ListTabletReplicasResponse(page)) = result else {
		state.listing_cursors.insert(worker.clone(), after);
		effects.arm_timer_after(
			MaintainerTimer::ListRetry(worker),
			state.config.tuning().retry_ms,
		);
		return;
	};
	// A replacement disk is lost evidence, never an authoritative empty listing.
	// Keep retrying until the manifest replaces this member or Learning is aborted.
	if state.disk_incarnation(&worker) != Some(page.disk_incarnation)
		|| page.tablet_replica_set_version != state.tablet.replica_set.tablet_replica_set_version
	{
		state.listing_cursors.insert(worker.clone(), after);
		effects.arm_timer_after(
			MaintainerTimer::ListRetry(worker),
			state.config.tuning().retry_ms,
		);
		return;
	}
	let count = page.replicas.len();
	if count > state.config.tuning().listing_page_size as usize {
		fence(state, effects);
		return;
	}
	let mut cursor = after;
	for frame in page.replicas {
		let observed = frame.state.clone();
		let key = VolumeLogKey::from(frame.volume_log_key);
		let hash = partition_key_hash(&key.0.volume_key);
		if cursor
			.as_ref()
			.is_some_and(|previous| listing_order(&key) <= listing_order(previous))
			|| !state.tablet.hash_range.contains(hash)
			|| key.0.volume_key.byte_len() > state.config.tuning().max_volume_key_bytes as usize
		{
			fence(state, effects);
			return;
		}
		// A maintainer log is recovered by its own module, never loaded as a volume.
		if super::maintainer_log::listed(state, &worker, &key, &frame.state) {
			cursor = Some(key);
			continue;
		}
		if !state.loaded_volumes.contains_key(&key)
			&& state.reserves_at_least(state.config.max_loaded_volumes as usize)
		{
			state.recovery_failure = Some(RecoveryFailure::CapacityExceeded {
				max_loaded_volumes: state.config.max_loaded_volumes,
				required_capacity_at_least: state
					.reserved_volumes()
					.saturating_add(1)
					.try_into()
					.unwrap_or(u32::MAX),
			});
			fence(state, effects);
			return;
		}
		state
			.loaded_volumes
			.entry(key.clone())
			.or_insert_with(|| LoadedVolume {
				members: Default::default(),
				last_activity: state.now_boot_ms,
				creation: None,
				unacknowledged_cold_open: None,
				abandoned_create: false,
				stored_row: super::StoredRow::Unknown,
				status: Default::default(),
			})
			.members
			.get_or_insert(worker.clone(), frame.state);
		// Learning re-lists existing replicas to establish current-phase coverage.
		// Joint has its own post-barrier refresh in promotion::completed.
		if matches!(
			state.tablet.replica_set.phase,
			rivet_data::generated::shared_depot_types_v1::TabletPhase::Learning(_)
		) {
			super::cold::observe(state, &key, worker.clone(), observed);
		}
		super::track_loaded(state, &key);
		super::deletion::observe_loaded(state, &key);
		super::filesystem::member_observed(state, &key);
		cursor = Some(key);
	}
	if count == state.config.tuning().listing_page_size as usize {
		list(state, worker, cursor, effects);
		return;
	}
	let member_replicas = state
		.loaded_volumes
		.values()
		.filter(|volume| volume.members.contains_key(&worker))
		.count();
	tracing::info!(
		tablet_id = %uuid::Uuid::from_bytes(state.tablet.id),
		grant_epoch = state.tablet.tablet_grant_epoch,
		member = %worker,
		member_replicas,
		tablet_loaded_volumes = state.loaded_volumes.len(),
		"tablet maintainer listed a member's replicas"
	);
	let had_voter_quorum =
		super::membership::quorum(&state.tablet.replica_set, |w| state.listed.contains(w));
	state.listed.insert(worker);
	let has_voter_quorum =
		super::membership::quorum(&state.tablet.replica_set, |w| state.listed.contains(w));
	finish(state, effects);
	if state.phase == MaintainerPhase::Serving && !had_voter_quorum && has_voter_quorum {
		let keys = state.loaded_volumes.keys().cloned().collect::<Vec<_>>();
		for key in keys {
			super::member_repair::observe_cold_voter(state, &key);
		}
	}
	collect_orphans(state, "listing", OrphanScan::Every, effects);
}

/// Rechecks the opening barriers after the maintainer log recovers.
pub(crate) fn log_recovered(state: &mut MaintainerState, effects: &mut Effects) {
	finish(state, effects);
	collect_orphans(state, "opened", OrphanScan::Every, effects);
}

/// Whether a minority can be proven orphan now: every member of a stable replica set
/// answered the listing. A missing current quorum during replacement does not prove
/// that an older configuration never acknowledged an incarnation.
pub(crate) fn orphans_provable(state: &MaintainerState) -> bool {
	state.phase == MaintainerPhase::Serving
		&& matches!(
			state.tablet.replica_set.phase,
			rivet_data::generated::shared_depot_types_v1::TabletPhase::Stable
		) && state.listed.len() == state.members().len()
}

/// Whether every current voting member of the replica set has completed its listing.
pub(crate) fn all_voters_listed(state: &MaintainerState) -> bool {
	state
		.tablet
		.replica_set
		.members
		.iter()
		.all(|worker| state.listed.contains(&WorkerId::from_bytes(*worker)))
}

/// Whether a majority of the current voting set has completed its listing.
fn discovered_voters(state: &MaintainerState) -> bool {
	state
		.tablet
		.replica_set
		.members
		.iter()
		.filter(|worker| state.listed.contains(&WorkerId::from_bytes(**worker)))
		.count()
		> state.tablet.replica_set.members.len() / 2
}

/// Common lifecycle exclusions shared by orphan and Learning minority cleanups.
fn free_for_orphan_cleanup(
	state: &MaintainerState,
	key: &VolumeLogKey,
	volume: &LoadedVolume,
	allow_unloading: bool,
) -> bool {
	volume.creation.is_none()
		&& volume.unacknowledged_cold_open.is_none()
		&& !state.pending.contains_key(&key.0.volume_key)
		&& (allow_unloading || !state.unloading.contains_key(key))
		&& !super::filesystem::is_record_missing(state, key)
		&& !super::deletion::holds_key(state, &key.0.volume_key)
		&& !state.deleting.contains_key(key)
		&& !state.deletion_candidates.contains(key)
		&& !super::forks::holds_key(state, &key.0.volume_key)
		&& !super::repair::holds_key(state, &key.0.volume_key)
		&& !super::maintainer_log::replay::pending_for(state, &key.0.volume_key)
		&& !super::operator_repair::claims::holds(state, key)
		&& !state.operations.index().loads.contains_key(key)
		&& !state
			.operations
			.index()
			.read_rows
			.contains_key(&key.0.volume_key)
		&& !state.operations.index().catch_up_holds.contains_key(key)
		&& !super::unload::forgetting(state, key)
		&& !super::unload::store_busy(state, key)
		&& !state
			.loaded_volumes
			.range(super::incarnations(&key.0.volume_key))
			.any(|(other, candidate)| {
				candidate.row(other).is_some_and(|row| {
					row.status == rivet_data::generated::shared_depot_fs_v2::FsVolumeStatus::Deleted
				})
			})
}

/// Whether `key` is a stale replica present ONLY on the non-voting `Learning` learner (from an
/// earlier membership generation) while a majority of current voters answered listing with zero
/// voter replicas. Such replicas arise when a worker was offline during a shrink + unload and
/// later rejoins on the same disk; no voter holds them and no client can commit on the learner.
pub(crate) fn stale_learner_only(
	state: &MaintainerState,
	key: &VolumeLogKey,
	volume: &LoadedVolume,
) -> Option<WorkerId> {
	if state.phase != MaintainerPhase::Serving
		|| !matches!(
			state.tablet.replica_set.phase,
			rivet_data::generated::shared_depot_types_v1::TabletPhase::Learning(_)
		) || !discovered_voters(state)
		|| !free_for_orphan_cleanup(state, key, volume, false)
	{
		return None;
	}
	let learner = super::catch_up::learner(state)?;
	if volume.members.len() != 1 {
		return None;
	}
	let replica = volume.members.get(&learner)?;
	if replica.status == VolumeLogReplicaStatus::Deleted {
		return None;
	}
	let version = state.tablet.replica_set.tablet_replica_set_version;
	if replica.learner_replica_set_version >= version {
		// Current-generation learner-only replica (e.g. a failed open/create that landed only on
		// the non-voting learner): require every voter listed and wait out `match_after_boot_ms`.
		if !all_voters_listed(state) {
			return None;
		}
		let goal = state.membership_goals.get(key)?;
		if state.now_boot_ms < goal.match_after_boot_ms() {
			return None;
		}
	}
	// Verify no current voter holds a replica and no unlisted voter subset could form a quorum.
	if super::membership::quorum(&state.tablet.replica_set, |worker| {
		!state.listed.contains(worker) || volume.members.contains_key(worker)
	}) {
		return None;
	}
	Some(learner)
}

fn old_majority(state: &MaintainerState, key: &VolumeLogKey, volume: &LoadedVolume) -> bool {
	let old = &state.tablet.replica_set.members;
	old.iter()
		.filter(|worker| {
			let worker = WorkerId::from_bytes(**worker);
			volume.members.contains_key(&worker)
				|| super::promotion::old_member_had_replica(state, key, &worker)
		})
		.count()
		> old.len() / 2
}

/// An empty create may have been acknowledged before loss of an old voter, even if the
/// post-fence lists never see that voter hold it. Retain the veto against orphan cleanup.
pub(super) fn remember_create_quorum(state: &mut MaintainerState, key: &VolumeLogKey) {
	if state.loaded_volumes.get(key).is_some_and(|volume| {
		matches!(
			volume.stored_row,
			super::StoredRow::Unknown | super::StoredRow::Absent
		) && old_majority(state, key, volume)
	}) {
		state.observed_create_quorums.insert(key.clone());
	}
}

/// Whether `key` is a proven uncommitted minority create after a cold-store lookup confirmed no
/// stored record exists (`StoredRow::Absent`): every relevant member answered listing on its
/// admitted disk (`all_voters_listed` in `Stable`/`Learning`, post-Joint-fence
/// `promotion::all_members_observed` in `Joint`), no voting set holds a present majority,
/// committed/cold floors are all zero, and no lifecycle work owns it.
///
/// In `Joint`, NEITHER `members` (old) NOR `next` may hold a present majority, ensuring no
/// create could have been acknowledged under either `old` or `Joint`.
pub(crate) fn is_proven_uncommitted_minority(
	state: &MaintainerState,
	key: &VolumeLogKey,
	volume: &LoadedVolume,
) -> bool {
	use rivet_data::generated::shared_depot_types_v1::TabletPhase;

	let confirmed_absent = match &volume.stored_row {
		super::StoredRow::Absent => true,
		super::StoredRow::Unknown | super::StoredRow::Present(_) | super::StoredRow::Lost => false,
	};
	let (discovery_complete, has_any_present_majority) = match &state.tablet.replica_set.phase {
		TabletPhase::Stable | TabletPhase::Learning(_) => (
			all_voters_listed(state),
			super::membership::quorum(&state.tablet.replica_set, |worker| {
				volume.members.contains_key(worker)
			}),
		),
		TabletPhase::Joint(phase) => {
			let old_majority =
				state.observed_create_quorums.contains(key) || old_majority(state, key, volume);
			let next_majority = phase
				.next
				.iter()
				.filter(|worker| volume.members.contains_key(&WorkerId::from_bytes(**worker)))
				.count() > phase.next.len() / 2;
			(
				super::promotion::all_members_observed(state),
				old_majority || next_majority,
			)
		}
	};
	if state.phase != MaintainerPhase::Serving
		|| !discovery_complete
		|| volume.members.is_empty()
		|| !confirmed_absent
		|| state.filesystem.volumes.contains_key(key)
		|| has_any_present_majority
		|| !free_for_orphan_cleanup(state, key, volume, true)
	{
		return false;
	}
	if super::filesystem::known_committed(state, key) != 0
		|| super::filesystem::committed_prefix(state, key).volume_seq != 0
	{
		return false;
	}
	let version = state.tablet.replica_set.tablet_replica_set_version;
	volume.members.iter().all(|(worker, replica)| {
		if replica.status == VolumeLogReplicaStatus::Deleted {
			return false;
		}
		if super::membership::voter(&state.tablet.replica_set, worker) {
			!replica.lost_entries
				&& replica.cold.volume_seq == 0
				&& replica.known_committed_volume_seq == 0
		} else {
			replica.learner_replica_set_version < version
				|| (!replica.lost_entries
					&& replica.cold.volume_seq == 0
					&& replica.known_committed_volume_seq == 0)
		}
	})
}

/// Whether an uncommitted create minority blocking `Joint` is proven safe to forget
/// unconditionally via `ForgetOrphan`: every member of `members ∪ next` completed post-fence
/// `promotion::member_observed`, neither `members` nor `next` holds a present majority,
/// `StoredRow::Absent` is confirmed, `abandoned_create` is set, and `goal.match_after_boot_ms`
/// has elapsed.
pub(crate) fn joint_cleanup_orphan(
	state: &MaintainerState,
	key: &VolumeLogKey,
	volume: &LoadedVolume,
) -> bool {
	if !matches!(
		state.tablet.replica_set.phase,
		rivet_data::generated::shared_depot_types_v1::TabletPhase::Joint(_)
	) || !volume.abandoned_create
		|| !free_for_orphan_cleanup(state, key, volume, false)
	{
		return false;
	}
	let Some(goal) = state.membership_goals.get(key) else {
		return false;
	};
	if state.now_boot_ms < goal.match_after_boot_ms() {
		return false;
	}
	is_proven_uncommitted_minority(state, key, volume)
}

/// Whether a minority volume blocking `Learning` is proven safe to forget via `ForgetOrphan`:
/// either an `abandoned_create` uncommitted minority (with all voters listed) or a cold-only
/// minority whose live `stored_row` covers every observed voter replica and the committed floor.
/// Waits `goal.match_after_boot_ms` so immediate opens and slow leaving-member listings settle
/// first.
pub(crate) fn learning_cleanup_orphan(
	state: &MaintainerState,
	key: &VolumeLogKey,
	volume: &LoadedVolume,
) -> bool {
	let rivet_data::generated::shared_depot_types_v1::TabletPhase::Learning(phase) =
		&state.tablet.replica_set.phase
	else {
		return false;
	};
	if state.phase != MaintainerPhase::Serving
		|| !discovered_voters(state)
		|| !free_for_orphan_cleanup(state, key, volume, false)
		|| super::membership::quorum(&state.tablet.replica_set, |worker| {
			volume.members.contains_key(worker)
		}) {
		return false;
	}
	let Some(goal) = state.membership_goals.get(key) else {
		return false;
	};
	if state.now_boot_ms < goal.match_after_boot_ms() {
		return false;
	}
	if volume.abandoned_create {
		return is_proven_uncommitted_minority(state, key, volume);
	}
	// Every retained voter (`members ∩ next`) must have answered listing. If a leaving voter is
	// still unlisted (e.g. down during a shrink), the retained voters already form a majority of
	// `members` (checked by `discovered_voters`), so an intact cold-only voter plus absent peer(s)
	// still rules out any commit above `row.cold`.
	let retained_listed = state
		.tablet
		.replica_set
		.members
		.iter()
		.filter(|worker| phase.next.contains(worker))
		.all(|worker| state.listed.contains(&WorkerId::from_bytes(*worker)));
	if !retained_listed {
		return false;
	}
	let row = match &volume.stored_row {
		super::StoredRow::Present(row) => row,
		super::StoredRow::Unknown | super::StoredRow::Absent | super::StoredRow::Lost => {
			return false;
		}
	};
	if row.status != rivet_data::generated::shared_depot_fs_v2::FsVolumeStatus::Live
		|| row.volume_incarnation != key.0.volume_incarnation
	{
		return false;
	}
	let committed = super::filesystem::committed_prefix(state, key);
	if row.cold.volume_seq < committed.volume_seq
		|| row.cold.client_epoch < committed.client_epoch
		|| super::filesystem::known_committed(state, key) > row.cold.volume_seq
	{
		return false;
	}
	let version = state.tablet.replica_set.tablet_replica_set_version;
	volume.members.iter().all(|(worker, replica)| {
		if replica.status == VolumeLogReplicaStatus::Deleted {
			return false;
		}
		if state.tablet.replica_set.members.contains(worker.as_bytes()) {
			!replica.lost_entries
				&& replica.appended == replica.cold
				&& replica.cold == row.cold
				&& replica.known_committed_volume_seq <= row.cold.volume_seq
		} else {
			replica.learner_replica_set_version < version
				|| (!replica.lost_entries
					&& replica.appended == replica.cold
					&& replica.cold == row.cold
					&& replica.known_committed_volume_seq <= row.cold.volume_seq)
		}
	})
}

/// Whether any incarnation of `volume_key` has an orphan forget in flight.
pub(crate) fn forgetting_any_orphan(
	state: &MaintainerState,
	volume_key: &depot_types::VolumeKey,
) -> bool {
	state
		.operations
		.index()
		.forget_orphans
		.range(super::incarnations(volume_key))
		.next()
		.is_some()
}

/// Whether an idle loaded volume is an orphaned minority that `collect_orphans` forgets.
/// Deletion and pending opens of its key take precedence. Another incarnation of the
/// key is found through the key's contiguous range, not a scan of every loaded volume.
pub(crate) fn is_orphan(
	state: &MaintainerState,
	key: &VolumeLogKey,
	volume: &LoadedVolume,
) -> bool {
	!super::membership::quorum(&state.tablet.replica_set, |worker| {
		volume.members.contains_key(worker)
	}) && (volume.abandoned_create
		|| volume.idle(state.now_boot_ms, state.config.idle_unload_after_ms))
		&& volume.creation.is_none()
		&& !super::holders::parked(state, key, volume)
		&& !state.pending.contains_key(&key.0.volume_key)
		&& !state.unloading.contains_key(key)
		&& !super::filesystem::is_record_missing(state, key)
		&& !super::deletion::holds_key(state, &key.0.volume_key)
		&& !state.deleting.contains_key(key)
		&& !state.deletion_candidates.contains(key)
		&& !state
			.loaded_volumes
			.range(super::incarnations(&key.0.volume_key))
			.any(|(other, candidate)| {
				candidate.row(other).is_some_and(|row| {
					row.status == rivet_data::generated::shared_depot_fs_v2::FsVolumeStatus::Deleted
				})
			}) && !volume
		.members
		.values()
		.any(|r| r.status == VolumeLogReplicaStatus::Deleted || r.lost_entries)
}

/// Which volumes one orphan collection examines.
pub(crate) enum OrphanScan {
	/// Every loaded volume. Used only when the proof itself became possible: listing
	/// completion and the replica set returning to `Stable`. The `OrphanSweep` retry examines
	/// only `orphan_backlog`, where a partial load, a failed forget or an abandoned create
	/// queues its volume.
	Every,
	/// Only these volumes, for events that change whether one volume is an orphan.
	Volumes(Vec<VolumeLogKey>),
}

/// Forgets minority replicas that can never become a quorum.
///
/// A minority is proven orphan only after every member answered. Deletion and
/// newly admitted creates take precedence over this cleanup. Whether one volume is an
/// orphan depends on that volume and on the tablet-wide proof, so a full scan runs only
/// when the proof becomes possible and on the failure retry. The per-event triggers name
/// their volumes: an expired creation, an idle deadline, an abandoned create and a
/// finished forget. Orphans the in-flight cap defers wait in `orphan_backlog`, which every
/// collection examines too. Nothing runs it periodically.
pub(crate) fn collect_orphans(
	state: &mut MaintainerState,
	trigger: &'static str,
	scan: OrphanScan,
	effects: &mut Effects,
) {
	// TODO: Revisit retained incarnations once assignment updates are wired. They
	// consume loaded-volume slots and can block the key until replacement finishes.
	let stable_provable = orphans_provable(state);
	let learning_cleanup = !stable_provable
		&& state.phase == MaintainerPhase::Serving
		&& matches!(
			state.tablet.replica_set.phase,
			rivet_data::generated::shared_depot_types_v1::TabletPhase::Learning(_)
		) && discovered_voters(state);
	let joint_cleanup = !stable_provable
		&& state.phase == MaintainerPhase::Serving
		&& matches!(
			state.tablet.replica_set.phase,
			rivet_data::generated::shared_depot_types_v1::TabletPhase::Joint(_)
		) && super::promotion::all_members_observed(state);
	if !stable_provable && !learning_cleanup && !joint_cleanup {
		return;
	}
	// Cold-only minorities parked while proofs were unavailable (for example during `Learning`)
	// return to the idle check queue once `Stable` listing completes, so they unwatch their
	// holder and are forgotten on their idle deadline instead of remaining parked forever.
	if stable_provable && matches!(scan, OrphanScan::Every) {
		let unparked: Vec<_> = state
			.held_volumes
			.parked
			.keys()
			.copied()
			.filter_map(|id| {
				let key = state.volume_keys.key(id)?.clone();
				let volume = state.loaded_volumes.get(&key)?;
				super::holders::can_skip_minority_cold_park(state, &key, volume)
					.then_some((id, key))
			})
			.collect();
		for (id, key) in unparked {
			super::holders::unpark(&mut state.held_volumes, id);
			super::unload::track_idle(state, &key);
		}
	}
	crate::metrics::record_recovery_scan("orphan_sweep", trigger);
	let mut candidates = std::mem::take(&mut state.orphan_backlog);
	let scan_every = matches!(scan, OrphanScan::Every);
	match scan {
		OrphanScan::Every => candidates.extend(state.loaded_volumes.keys().cloned()),
		OrphanScan::Volumes(keys) => candidates.extend(keys),
	}
	let orphans: Vec<_> = candidates
		.into_iter()
		.filter_map(|key| {
			let volume = state.loaded_volumes.get(&key)?;
			let eligible = if stable_provable {
				is_orphan(state, &key, volume)
			} else if learning_cleanup {
				!scan_every
					&& (stale_learner_only(state, &key, volume).is_some()
						|| learning_cleanup_orphan(state, &key, volume))
			} else {
				!scan_every && joint_cleanup_orphan(state, &key, volume)
			};
			if !eligible {
				return None;
			}
			let abandoned_create = volume.abandoned_create;
			let members = volume
				.members
				.iter()
				.map(|(worker, replica)| {
					let is_nonvoter = !super::membership::voter(&state.tablet.replica_set, worker);
					let unconditional = abandoned_create
						|| (is_nonvoter
							&& (replica.appended != replica.cold || replica.lost_entries)
							&& (replica.learner_replica_set_version
								< state.tablet.replica_set.tablet_replica_set_version
								|| volume.members.len() == 1));
					(
						worker.clone(),
						replica.cold.clone(),
						replica.claimed_client.clone(),
						unconditional,
					)
				})
				.collect::<Vec<_>>();
			Some((key, members))
		})
		.collect();

	let counts = state.operations.index().counts;
	let mut active = (counts.forget_orphan + counts.forget_volume) as usize;
	let mut orphans = orphans.into_iter();
	while let Some((key, members)) = orphans.next() {
		if members.is_empty() {
			super::try_release_empty_volume(state, &key, "orphan_sweep", effects);
			continue;
		}
		if let Some(id) = state.volume_keys.find(&key) {
			super::holders::unpark(&mut state.held_volumes, id);
		}
		for (worker, cold, claimed_client, unconditional) in members {
			if active >= state.config.tuning().max_forgets_in_flight as usize {
				// A finished forget frees a slot and collects the deferred volumes.
				state.orphan_backlog.insert(key);
				state.orphan_backlog.extend(orphans.map(|(key, _)| key));
				return;
			}
			if forgetting_orphan(state, &key, &worker) {
				continue;
			}
			// Only an abandoned create (or a stale non-voting learner replica with hot/lost
			// entries from an earlier membership generation) forgets unconditionally. Every
			// other orphan forget is conditional on the observed cold floor and claim.
			let (expected_appended, expected_claim) = if unconditional {
				(None, None)
			} else {
				(Some(cold), claimed_client)
			};
			let request = StorageWorkerRequest::ForgetVolumeRequest(wire::ForgetVolumeRequest {
				observation: None,
				header: wire::ReplicaRequestHeader::MaintainerRequestHeader(
					wire::MaintainerRequestHeader {
						volume_log_key: key.0.clone(),
						tablet_grant: state.grant(),
					},
				),
				expected_appended,
				expected_claim,
			});
			active += 1;
			let op_id = state.begin(
				Operation::ForgetOrphan {
					worker: worker.clone(),
					key: key.clone(),
				},
				effects,
			);
			effects.execute(MaintainerEffect::ReplicaRequest {
				op_id,
				worker_id: worker,
				request,
			});
		}
	}
}

/// Whether a forget of `key` on `worker` is already in flight.
fn forgetting_orphan(state: &MaintainerState, key: &VolumeLogKey, worker: &WorkerId) -> bool {
	let Some(ids) = state.operations.index().forget_orphans.get(key) else {
		return false;
	};
	ids.iter().any(|id| {
		matches!(
			state.operations.get(id),
			Some(Operation::ForgetOrphan { worker: w, .. }) if w == worker
		)
	})
}

/// Both the durable imported index and a hot listing quorum precede Ready publication.
pub(crate) fn finish(state: &mut MaintainerState, effects: &mut Effects) {
	if !super::maintainer_log::ready(state) {
		return;
	}
	if super::membership::quorum(&state.tablet.replica_set, |w| state.listed.contains(w))
		&& state.phase == MaintainerPhase::Opening
	{
		if let Some(source) = state.alarms.initialization.clone() {
			if !state.alarms.reporting_ready {
				state.alarms.reporting_ready = true;
				effects.execute(MaintainerEffect::ReportAlarmIndexReady {
					request: rivet_data::generated::depot_tablet_coordinator_protocol_v1::AlarmIndexReady {
						tablet_id: state.tablet.id,
						tablet_grant_epoch: state.tablet.tablet_grant_epoch,
						maintainer: state.tablet.maintainer.expect("assigned alarm child"),
						source,
					}
				});
			}
			return;
		}
		state.phase = if state.tablet.split.is_some() {
			MaintainerPhase::Frozen
		} else {
			MaintainerPhase::Serving
		};
		if state.phase == MaintainerPhase::Serving {
			super::groups::began_serving(state, effects);
			if matches!(
				state.tablet.replica_set.phase,
				rivet_data::generated::shared_depot_types_v1::TabletPhase::Learning(_)
					| rivet_data::generated::shared_depot_types_v1::TabletPhase::Joint(_)
			) {
				effects.arm_timer_after(MaintainerTimer::CatchUp, state.config.tuning().retry_ms);
			}
			if !state.pending_rows.is_empty() {
				effects.arm_timer_after(
					MaintainerTimer::WriteToCold,
					state.config.write_to_cold_after_ms,
				);
			}
			// Volumes listed while opening become eligible for filesystem apply now; empty
			// volumes left behind by an assignment prune during opening can be released.
			let keys = state.loaded_volumes.keys().cloned().collect::<Vec<_>>();
			for key in keys {
				if state
					.loaded_volumes
					.get(&key)
					.is_some_and(|volume| volume.members.is_empty())
				{
					super::try_release_empty_volume(state, &key, "opening_finish", effects);
				} else {
					super::filesystem::offer(state, &key);
					super::member_repair::observe_cold_voter(state, &key);
				}
			}
		}
	}
}
