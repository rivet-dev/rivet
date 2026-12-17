//! Reloads a member missing from a loaded volume so the volume returns to its full replica set.
//!
//! An open loads every member but answers once a quorum is in sync, so a member whose load
//! failed or timed out after that, or a member that later reports the volume as not loaded,
//! leaves the volume serving on fewer replicas than its tablet has. Without this state
//! machine only a client reopen would load the member again.
//!
//! Work is event-driven: an absent member is reported by the failed open load, the open's
//! completion or a status observation, and each tracked member always has exactly one of a
//! place in the ready queue, an in-flight load or an armed retry timer. Eligibility is
//! rechecked whenever an entry is revisited, so an entry for a volume that unloaded, began
//! deleting or reopened is dropped lazily rather than by a sweep.
//!
//! The load creates the replica in `Repairing` status at the cold position of an in-sync
//! member, fenced by that member's claimed client. It never votes until the serving client
//! matches its suffix and marks it in sync through the client's own repair.
//! A readiness barrier can reload an absent survivor at the exact durable cold row with
//! the newest observed fence. Startup matches a returning voter only after a later
//! barrier proves both installed voters cover the row.

use super::{
	MaintainerPhase, MaintainerState, Operation, StoredRow, lifecycle::ReplicaOpenStep,
	volume_keys::KeyId,
};
use crate::tablet_maintainer_machine::{Effects, effect::MaintainerEffect as Fx, types::*};
use depot_types::VolumeLogKey;
use rivet_data::generated::{
	depot_log_shard_v1::VolumeLogReplicaState,
	depot_storage_worker_protocol_v1::{
		self as wire, StorageWorkerRequest as Request, StorageWorkerResponse as Response,
	},
	shared_depot_fs_v2::FsVolumeStatus,
	shared_depot_types_v1::{
		ClientIdentity, TabletPhase, VolumeHolder, VolumeLogPosition,
		VolumeLogReplicaStatus as Status,
	},
};
use rivet_state_machine::IndexedDeadlineQueue;
use rivet_topology::worker::WorkerId;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};

/// Maximum due background cold-voter repairs visited on one timer tick.
const COLD_VOTER_BATCH_LIMIT: usize = 64;

/// Members being repaired, with the queue of those waiting for a load slot.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) struct MemberRepairs {
	entries: BTreeMap<(VolumeLogKey, WorkerId), MemberRepair>,
	/// Entries in `Ready`, oldest first. A load completion starts the next one.
	ready: VecDeque<(VolumeLogKey, WorkerId)>,
	/// Entries in `Loading`, bounded by `max_member_repair_loads`.
	loading: u32,
	/// Background promotion of cold-covered `Repairing` voters lacking an `InSync` quorum.
	pub(crate) cold_voters: ColdVoterRepairs,
}

/// Bounded scheduler for promoting cold-covered `Repairing` voters back to `InSync` when a
/// loaded volume holds a voter quorum without an `InSync` quorum.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) struct ColdVoterRepairs {
	entries: BTreeMap<VolumeLogKey, ColdVoterRepair>,
	queue: IndexedDeadlineQueue<KeyId>,
	armed_at: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
struct ColdVoterRepair {
	attempt: u32,
	phase: ColdVoterPhase,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
enum ColdVoterPhase {
	/// Waiting in `queue` for its next check, quiet interval, or backoff deadline.
	Idle,
	/// Waiting for a fresh `poll::refresh_volume` barrier to settle. Not in `queue`.
	Probing {
		barrier: super::poll::VolumeBarrier,
		observations: BTreeMap<WorkerId, VolumeLogReplicaState>,
	},
	/// Fresh barrier observations settled and queued for immediate evaluation.
	Probed {
		observations: BTreeMap<WorkerId, VolumeLogReplicaState>,
	},
	/// Waiting for `ColdMatch` operations on this volume to complete. Not in `queue`.
	Matching {
		needs_second_round: bool,
		any_failed: bool,
	},
}

/// The repair of one member. `attempt` counts failed loads and sets the backoff.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
enum MemberRepair {
	/// Queued in `ready` until a load slot frees.
	Ready { attempt: u32 },
	/// A load or exact-cold match is in flight as operation `op_id`.
	Loading { attempt: u32, op_id: OpId },
	/// The last load failed; `MemberRepairRetry` requeues it.
	Waiting { attempt: u32 },
}

/// Whether lifecycle ownership permits a member repair, independently of its source.
fn may_repair(state: &MaintainerState, key: &VolumeLogKey, worker: &WorkerId) -> bool {
	// Repair runs while the replica set changes too, so a member an open could not reload, or
	// one a cancelled close forgot after the open answered, does not stay missing until the
	// change ends. A Learning-only destination is not a voter yet; catch-up fills it.
	if state.phase != MaintainerPhase::Serving
		|| state.disk_incarnation(worker).is_none()
		|| !state.members().contains(worker)
		|| !super::membership::voter(&state.tablet.replica_set, worker)
	{
		return false;
	}
	let Some(volume) = state.loaded_volumes.get(key) else {
		return false;
	};
	// An open loads every member itself, and unloads, deletions, operator repairs and
	// learner copies own the volume's replicas while they run.
	if volume.unacknowledged_cold_open.is_some()
		|| volume
			.creation
			.as_ref()
			.is_some_and(|creation| !creation.acknowledged)
		|| state.pending.contains_key(&key.0.volume_key)
		|| super::unload::blocks_replica_repair(state, key)
		// A forget of this member still in flight, such as one of a cancelled close, could
		// remove the replica this load creates. Its answer reports the member again.
		|| state
			.operations
			.index()
			.forgets
			.contains_key(&(key.clone(), worker.clone()))
		|| state.operations.index().forget_orphans.contains_key(key)
		|| state.deleting.contains_key(key)
		|| super::repair::holds_key(state, &key.0.volume_key)
		|| super::catch_up::holds_key(state, &key.0.volume_key)
	{
		return false;
	}
	volume
		.row(key)
		.is_some_and(|row| row.status == FsVolumeStatus::Live)
}

/// The in-sync member an ordinary repair copies, when a voting quorum still serves it.
fn eligible<'a>(
	state: &'a MaintainerState,
	key: &VolumeLogKey,
	worker: &WorkerId,
) -> Option<&'a rivet_data::generated::depot_log_shard_v1::VolumeLogReplicaState> {
	if !may_repair(state, key, worker) {
		return None;
	}
	let volume = state.loaded_volumes.get(key)?;
	if volume.members.contains_key(worker) {
		return None;
	}
	// Only a volume a quorum serves is missing a member; a minority is orphan cleanup's.
	let in_sync = |w: &WorkerId| {
		volume
			.members
			.get(w)
			.is_some_and(|replica| replica.status == Status::InSync)
	};
	if !super::membership::quorum(&state.tablet.replica_set, in_sync) {
		return None;
	}
	volume
		.members
		.values()
		.filter(|replica| replica.status == Status::InSync)
		.max_by_key(|replica| {
			(
				replica.claimed_client.as_ref().map(|c| c.client_epoch),
				replica.cold.volume_seq,
			)
		})
}

/// A load's immutable cold floor and client fence. A stop barrier supplies the stored row's
/// position separately from the newest observed claim, whose replica may lag that position.
#[derive(Clone)]
pub(super) struct LoadSource {
	pub cold: rivet_data::generated::shared_depot_types_v1::VolumeLogPosition,
	pub claimed_client: Option<rivet_data::generated::shared_depot_types_v1::ClientIdentity>,
	pub claimed_holder: Option<rivet_data::generated::shared_depot_types_v1::VolumeHolder>,
}

/// Uses a readiness barrier's cold proof immediately. A later barrier retries if slots are full.
pub(super) fn absent_at_cold(
	state: &mut MaintainerState,
	key: VolumeLogKey,
	worker: WorkerId,
	source: LoadSource,
	fx: &mut Effects,
) {
	if !available(state, &key, &worker) || state.loaded_volumes[&key].members.contains_key(&worker)
	{
		return;
	}
	begin_load(state, key, worker, 0, source, fx);
}

/// Matches the exact replica, tail and claim that startup proved. The shard checks them
/// under the maintainer grant, so a newer writer or replacement replica vetoes the match.
pub(super) fn match_at_cold(
	state: &mut MaintainerState,
	key: VolumeLogKey,
	worker: WorkerId,
	replica: VolumeLogReplicaState,
	source: LoadSource,
	fx: &mut Effects,
) {
	let _ = try_match_at_cold(state, key, worker, replica, source, fx);
}

/// Sends a `MarkInSyncRequest` or `ClaimRequest` for `worker` when eligible. Returns
/// `Some(already_claimed)` when an operation started, or `None` if skipped.
fn try_match_at_cold(
	state: &mut MaintainerState,
	key: VolumeLogKey,
	worker: WorkerId,
	replica: VolumeLogReplicaState,
	source: LoadSource,
	fx: &mut Effects,
) -> Option<bool> {
	if !available(state, &key, &worker)
		|| state.loaded_volumes[&key].members.get(&worker) != Some(&replica)
	{
		return None;
	}
	let cold_epoch = replica.cold.client_epoch;
	let (client, holder) = if let Some(client) = source.claimed_client.filter(|client| {
		replica.claimed_client.as_ref() == Some(client) || client.client_epoch > cold_epoch
	}) {
		(client, source.claimed_holder)
	} else {
		// A shard cannot install a different claim at or below its cold epoch.
		let client_epoch = cold_epoch
			.checked_add(1)
			.and_then(|min| super::claim_epochs::issue(state, min))?;
		// The grant-issued epoch uniquely identifies this internal claim for the volume.
		(
			ClientIdentity {
				client_epoch,
				client_incarnation: key.0.volume_incarnation,
			},
			None,
		)
	};
	let already_claimed = replica.claimed_client.as_ref() == Some(&client);
	let header =
		wire::ReplicaRequestHeader::GrantClientRequestHeader(wire::GrantClientRequestHeader {
			volume_log_key: key.0.clone(),
			tablet_grant: state.grant(),
			client,
		});
	let request = if already_claimed {
		Request::MarkInSyncRequest(wire::MarkInSyncRequest {
			header,
			replica_incarnation: replica.replica_incarnation,
			expected_appended: replica.appended,
		})
	} else {
		// Recheck voters in a new round after copying or installing the fence.
		Request::ClaimRequest(wire::ClaimRequest { header, holder })
	};
	begin_repair(state, key, worker, 0, request, fx);
	Some(already_claimed)
}

fn available(state: &MaintainerState, key: &VolumeLogKey, worker: &WorkerId) -> bool {
	state.member_repairs.loading < state.config.tuning().max_member_repair_loads
		&& !state
			.member_repairs
			.entries
			.contains_key(&(key.clone(), worker.clone()))
		&& may_repair(state, key, worker)
}

/// The in-sync member a reload of `worker` for `key` would copy, with its cold position, when
/// the maintainer may reload it now.
pub(crate) fn reload_source(
	state: &MaintainerState,
	key: &VolumeLogKey,
	worker: &WorkerId,
) -> Option<(
	WorkerId,
	rivet_data::generated::shared_depot_types_v1::VolumeLogPosition,
)> {
	let source = eligible(state, key, worker)?;
	let volume = state.loaded_volumes.get(key)?;
	volume
		.members
		.iter()
		.find(|(_, replica)| *replica == source)
		.map(|(member, replica)| (member.clone(), replica.cold.clone()))
}

/// The members of `key` whose reload waits for its retry deadline.
pub(crate) fn waiting_members(state: &MaintainerState, key: &VolumeLogKey) -> Vec<WorkerId> {
	state
		.member_repairs
		.entries
		.iter()
		.filter(|((entry, _), repair)| {
			entry == key && matches!(repair, MemberRepair::Waiting { .. })
		})
		.map(|((_, worker), _)| worker.clone())
		.collect()
}

/// Reports that `worker` holds no replica of the loaded volume `key`. Starts tracking its
/// repair when the volume is eligible and the member is not already tracked.
pub(crate) fn absent(
	state: &mut MaintainerState,
	key: &VolumeLogKey,
	worker: &WorkerId,
	fx: &mut Effects,
) {
	let id = (key.clone(), worker.clone());
	if state.config.tuning().max_member_repair_loads == 0
		|| state.member_repairs.entries.contains_key(&id)
		|| eligible(state, key, worker).is_none()
	{
		return;
	}
	state
		.member_repairs
		.entries
		.insert(id.clone(), MemberRepair::Ready { attempt: 0 });
	state.member_repairs.ready.push_back(id);
	start_ready(state, fx);
}

/// Reports every member absent from `key` after its open answered, except those an open
/// load still reaches.
pub(crate) fn open_completed(state: &mut MaintainerState, key: &VolumeLogKey, fx: &mut Effects) {
	for worker in state.members() {
		if !loading_member(state, key, &worker) {
			absent(state, key, &worker, fx);
		}
	}
}

/// Whether an open load of `worker` for `key` is still in flight.
fn loading_member(state: &MaintainerState, key: &VolumeLogKey, worker: &WorkerId) -> bool {
	state.operations.index().loads.get(key).is_some_and(|ops| {
		ops.iter().any(|op| {
			matches!(
				state.operations.get(op),
				Some(Operation::Load { worker: w, .. }) if w == worker
			)
		})
	})
}

/// Whether a repair mutation of `key` is in flight. An unload waits for it before forgetting.
pub(crate) fn loading(state: &MaintainerState, key: &VolumeLogKey) -> bool {
	state
		.member_repairs
		.entries
		.range(super::operations::workers_of(key))
		.any(|(_, repair)| matches!(repair, MemberRepair::Loading { .. }))
}

/// Starts queued loads while slots are free, dropping entries that are no longer eligible.
fn start_ready(state: &mut MaintainerState, fx: &mut Effects) {
	while state.member_repairs.loading < state.config.tuning().max_member_repair_loads {
		let Some(id) = state.member_repairs.ready.pop_front() else {
			return;
		};
		let Some(MemberRepair::Ready { attempt }) = state.member_repairs.entries.get(&id).cloned()
		else {
			continue;
		};
		let (key, worker) = id.clone();
		let Some(source) = eligible(state, &key, &worker).cloned() else {
			state.member_repairs.entries.remove(&id);
			continue;
		};
		let source = LoadSource {
			cold: source.cold,
			claimed_client: source.claimed_client,
			claimed_holder: source.claimed_holder,
		};
		begin_load(state, key, worker, attempt, source, fx);
	}
	if !state.member_repairs.ready.is_empty() {
		tracing::debug!(
			queued = state.member_repairs.ready.len(),
			limit = state.config.tuning().max_member_repair_loads,
			"missing member reloads wait for a load slot"
		);
	}
}

/// Starts one bounded, correlated load after its caller has checked ownership and capacity.
fn begin_load(
	state: &mut MaintainerState,
	key: VolumeLogKey,
	worker: WorkerId,
	attempt: u32,
	source: LoadSource,
	fx: &mut Effects,
) {
	let Some(disk_incarnation) = state.disk_incarnation(&worker) else {
		return;
	};
	let request = Request::LoadVolumeRequest(wire::LoadVolumeRequest {
		creation: state.loaded_volumes.get(&key).and_then(|volume| {
			volume.creation_evidence(state.config.write_versions.maintainer_log)
		}),
		open_claim: None,
		learner_replica_set_version: None,
		disk_incarnation,
		claimed_client: source.claimed_client.clone(),
		claimed_holder: source.claimed_holder.clone(),
		header: wire::ReplicaRequestHeader::MaintainerRequestHeader(
			wire::MaintainerRequestHeader {
				volume_log_key: key.0.clone(),
				tablet_grant: state.grant(),
			},
		),
		cold: source.cold.clone(),
		status: Status::Repairing,
		initial_entries: Vec::new(),
	});
	begin_repair(state, key, worker, attempt, request, fx);
}

fn begin_repair(
	state: &mut MaintainerState,
	key: VolumeLogKey,
	worker: WorkerId,
	attempt: u32,
	request: Request,
	fx: &mut Effects,
) {
	let step = match request {
		Request::MarkInSyncRequest(_) | Request::ClaimRequest(_) => ReplicaOpenStep::ColdMatch,
		_ => ReplicaOpenStep::MissingMember,
	};
	let op_id = state.begin(
		Operation::Load {
			step,
			worker: worker.clone(),
			key: key.clone(),
		},
		fx,
	);
	state.member_repairs.entries.insert(
		(key.clone(), worker.clone()),
		MemberRepair::Loading { attempt, op_id },
	);
	state.member_repairs.loading += 1;
	crate::metrics::record_member_repair("started");
	fx.execute(Fx::ReplicaRequest {
		op_id,
		worker_id: worker,
		request,
	});
}

/// Applies the reply or timeout of repair operation `op_id`. A synced result becomes a member
/// observation. Failed ordinary loads back off. Cold repairs need another readiness round.
pub(crate) fn loaded(
	state: &mut MaintainerState,
	op_id: OpId,
	key: VolumeLogKey,
	worker: WorkerId,
	step: ReplicaOpenStep,
	result: Result<Response, String>,
	fx: &mut Effects,
) {
	let id = (key.clone(), worker.clone());
	let attempt = match state.member_repairs.entries.get(&id) {
		Some(MemberRepair::Loading {
			attempt,
			op_id: current,
		}) if *current == op_id => *attempt,
		Some(
			MemberRepair::Loading { .. }
			| MemberRepair::Ready { .. }
			| MemberRepair::Waiting { .. },
		)
		| None => return,
	};
	state.member_repairs.loading -= 1;

	let replica = match result {
		Ok(Response::ReplicaStateResponse(response))
			if response.state.status != Status::Deleted =>
		{
			Some(response.state)
		}
		_ => None,
	};
	match replica {
		Some(_) if step == ReplicaOpenStep::ColdMatch => {
			state.member_repairs.entries.remove(&id);
			// A delayed match reply must not replace a newer replica observation. Poll
			// for coverage under the current assignment instead.
			super::poll::request(state, key.clone(), fx);
			cold_voter_match_reply(state, &key, true);
		}
		Some(replica) => {
			state.member_repairs.entries.remove(&id);
			crate::metrics::record_member_repair("loaded");
			if state.members().contains(&worker) {
				if let Some(volume) = state.loaded_volumes.get_mut(&key) {
					volume.members.insert(worker, replica);
				}
				super::deletion::observe_loaded(state, &key);
				super::filesystem::member_observed(state, &key);
			} else {
				super::try_release_empty_volume(state, &key, "member_repair_removed", fx);
			}
		}
		None if step == ReplicaOpenStep::ColdMatch => {
			state.member_repairs.entries.remove(&id);
			cold_voter_match_reply(state, &key, false);
		}
		None if eligible(state, &key, &worker).is_some() => {
			crate::metrics::record_member_repair("failed");
			let attempt = attempt.saturating_add(1);
			let delay = state
				.config
				.tuning()
				.retry_ms
				.saturating_mul(1u64 << attempt.min(16))
				.min(state.config.tuning().member_repair_max_backoff_ms);
			state
				.member_repairs
				.entries
				.insert(id, MemberRepair::Waiting { attempt });
			fx.arm_timer_after(MaintainerTimer::MemberRepairRetry(key, worker), delay);
		}
		None => {
			state.member_repairs.entries.remove(&id);
		}
	}
	start_ready(state, fx);
}

/// Requeues a member whose retry backoff ended.
pub(crate) fn retry(
	state: &mut MaintainerState,
	key: VolumeLogKey,
	worker: WorkerId,
	fx: &mut Effects,
) {
	let id = (key, worker);
	let Some(MemberRepair::Waiting { attempt }) = state.member_repairs.entries.get(&id).cloned()
	else {
		return;
	};
	state
		.member_repairs
		.entries
		.insert(id.clone(), MemberRepair::Ready { attempt });
	state.member_repairs.ready.push_back(id);
	start_ready(state, fx);
}

/// Forgets every repair when the maintainer stops serving. In-flight loads complete into
/// nothing; a replica one of them created is found by orphan cleanup or the next open.
pub(crate) fn clear(state: &mut MaintainerState, fx: &mut Effects) {
	for ((key, worker), repair) in std::mem::take(&mut state.member_repairs.entries) {
		match repair {
			MemberRepair::Waiting { .. } => {
				fx.cancel_timer(MaintainerTimer::MemberRepairRetry(key, worker))
			}
			MemberRepair::Ready { .. } | MemberRepair::Loading { .. } => {}
		}
	}
	fx.cancel_timer(MaintainerTimer::ColdVoterRepair);
	state.member_repairs = MemberRepairs::default();
}

/// Resets tracked background cold-voter repairs when the replica set changes; newly listed
/// volumes are re-observed once a voter quorum finishes listing.
pub(crate) fn assignment_updated(state: &mut MaintainerState, fx: &mut Effects) {
	if state.member_repairs.cold_voters.armed_at.take().is_some() {
		fx.cancel_timer(MaintainerTimer::ColdVoterRepair);
	}
	state.member_repairs.cold_voters.entries.clear();
	state.member_repairs.cold_voters.queue = IndexedDeadlineQueue::default();
}

/// Validates that the background cold-voter repair queue matches its tracked entries.
pub(crate) fn validate(state: &MaintainerState) -> anyhow::Result<()> {
	let cold = &state.member_repairs.cold_voters;
	cold.queue.debug_validate()?;
	for (_, id) in cold.queue.iter() {
		let Some(key) = state.volume_keys.key(*id) else {
			anyhow::bail!("cold voter repair queued for an uninterned key id");
		};
		anyhow::ensure!(
			state.loaded_volumes.contains_key(key),
			"cold voter repair queued for an unloaded volume"
		);
		let Some(entry) = cold.entries.get(key) else {
			anyhow::bail!("cold voter repair queued without a tracking entry");
		};
		anyhow::ensure!(
			matches!(
				entry.phase,
				ColdVoterPhase::Idle | ColdVoterPhase::Probed { .. }
			),
			"cold voter repair queued while probing or matching"
		);
	}
	for (key, entry) in &cold.entries {
		anyhow::ensure!(
			state.loaded_volumes.contains_key(key),
			"cold voter repair tracked for an unloaded volume"
		);
		let queued = state
			.volume_keys
			.find(key)
			.is_some_and(|id| cold.queue.scheduled_at(&id).is_some());
		let should_be_queued = matches!(
			entry.phase,
			ColdVoterPhase::Idle | ColdVoterPhase::Probed { .. }
		);
		anyhow::ensure!(
			queued == should_be_queued,
			"cold voter repair entry queue membership disagrees with phase"
		);
	}
	Ok(())
}

/// Arms `MaintainerTimer::ColdVoterRepair` at the head of the cold-voter queue while serving.
pub(crate) fn arm_cold_voters(state: &mut MaintainerState, fx: &mut Effects) {
	super::arm_queue_head(
		&mut state.member_repairs.cold_voters.armed_at,
		state.member_repairs.cold_voters.queue.next_at(),
		&state.phase,
		state.now_boot_ms,
		MaintainerTimer::ColdVoterRepair,
		fx,
	);
}

/// Removes `key` from background cold-voter repair tracking and cancels any queued deadline.
pub(crate) fn untrack_cold_voter(state: &mut MaintainerState, key: &VolumeLogKey) {
	state.member_repairs.cold_voters.entries.remove(key);
	if let Some(id) = state.volume_keys.find(key) {
		state.member_repairs.cold_voters.queue.cancel(&id);
	}
}

/// Schedules `key` in the cold-voter deadline queue. The caller must keep `entries[key]` in a
/// queued phase (`Idle` or `Probed`).
fn schedule_cold_voter(state: &mut MaintainerState, key: &VolumeLogKey, at: u64) {
	let id = state.volume_keys.intern(key);
	state.member_repairs.cold_voters.queue.schedule(id, at);
}

fn cold_voter_backoff_ms(state: &MaintainerState, attempt: u32) -> u64 {
	state
		.config
		.tuning()
		.retry_ms
		.saturating_mul(1u64 << attempt.min(16))
		.min(state.config.tuning().member_repair_max_backoff_ms)
}

/// Current voting members of the tablet: `members` in `Stable` and `Learning`, and
/// `members ∪ next` in `Joint`.
fn voters(state: &MaintainerState) -> Vec<WorkerId> {
	state
		.members()
		.into_iter()
		.filter(|worker| super::membership::voter(&state.tablet.replica_set, worker))
		.collect()
}

/// Cold-voter repair requires a serving tablet with a listed voter quorum in Stable or Learning,
/// or a post-fence dual quorum in Joint. The volume must have an intact voter quorum and a
/// Repairing voter. A cached InSync quorum skips new candidates; in-progress repair verifies its
/// quorum with fresh replies.
fn structural_cold_voter_candidate(state: &MaintainerState, key: &VolumeLogKey) -> bool {
	let discovery_ready = match &state.tablet.replica_set.phase {
		TabletPhase::Stable | TabletPhase::Learning(_) => {
			super::membership::quorum(&state.tablet.replica_set, |w| state.listed.contains(w))
		}
		TabletPhase::Joint(_) => super::promotion::observed(state),
	};
	if state.phase != MaintainerPhase::Serving
		|| state.config.tuning().max_member_repair_loads == 0
		|| !discovery_ready
	{
		return false;
	}
	let Some(volume) = state.loaded_volumes.get(key) else {
		return false;
	};
	if volume.creation.is_some()
		|| volume.unacknowledged_cold_open.is_some()
		|| volume.abandoned_create
		|| volume.is_deleted()
		|| super::filesystem::is_record_missing(state, key)
	{
		return false;
	}
	let has_voter_quorum = super::membership::quorum(&state.tablet.replica_set, |worker| {
		volume.members.contains_key(worker)
	});
	if !has_voter_quorum {
		return false;
	}
	if !state.member_repairs.cold_voters.entries.contains_key(key)
		&& super::membership::quorum(&state.tablet.replica_set, |worker| {
			volume
				.members
				.get(worker)
				.is_some_and(|replica| replica.status == Status::InSync)
		}) {
		return false;
	}
	let has_intact_quorum = super::membership::quorum(&state.tablet.replica_set, |worker| {
		volume
			.members
			.get(worker)
			.is_some_and(|replica| replica.status != Status::Deleted && !replica.lost_entries)
	});
	if !has_intact_quorum {
		return false;
	}
	voters(state).into_iter().any(|worker| {
		state.disk_incarnation(&worker).is_some()
			&& volume
				.members
				.get(&worker)
				.is_some_and(|replica| replica.status == Status::Repairing && !replica.lost_entries)
	})
}

/// Whether `key` is free of competing lifecycle work so background cold-voter repair may act.
fn cold_voter_free(state: &MaintainerState, key: &VolumeLogKey) -> bool {
	!state.pending.contains_key(&key.0.volume_key)
		&& !super::unload::blocks_replica_repair(state, key)
		&& !super::unload::store_busy(state, key)
		&& !super::deletion::holds_key(state, &key.0.volume_key)
		&& !state.deleting.contains_key(key)
		&& !state.deletion_candidates.contains(key)
		&& !super::forks::holds_key(state, &key.0.volume_key)
		&& !super::repair::holds_key(state, &key.0.volume_key)
		&& !super::catch_up::holds_key(state, &key.0.volume_key)
		&& !super::maintainer_log::replay::pending_for(state, &key.0.volume_key)
		&& !super::operator_repair::claims::holds(state, key)
		&& !state.operations.index().forget_orphans.contains_key(key)
		&& !state.operations.index().loads.contains_key(key)
}

/// Reconciles the highest observed client claim and holder across `replicas`, returning `Err(())`
/// when two distinct clients or two distinct non-empty holders tie at the highest `client_epoch`.
fn reconcile_fence<'a>(
	replicas: impl Iterator<Item = &'a VolumeLogReplicaState>,
) -> Result<Option<(ClientIdentity, Option<VolumeHolder>)>, ()> {
	let mut fence: Option<(&'a ClientIdentity, Option<&'a VolumeHolder>)> = None;
	for replica in replicas {
		let Some(client) = replica.claimed_client.as_ref() else {
			continue;
		};
		let observed_holder = replica.claimed_holder.as_ref();
		if let Some((previous, holder)) = fence {
			if previous.client_epoch == client.client_epoch {
				let holder_conflict =
					holder != observed_holder && holder.is_some() && observed_holder.is_some();
				if previous != client || holder_conflict {
					return Err(());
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
	Ok(fence.map(|(client, holder)| (client.clone(), holder.cloned())))
}

fn cold_covers_commit(
	state: &MaintainerState,
	key: &VolumeLogKey,
	cold: &VolumeLogPosition,
) -> bool {
	if matches!(state.tablet.replica_set.phase, TabletPhase::Joint(_)) {
		super::promotion::cold_covers_retained_prefix(state, key, cold)
	} else {
		super::filesystem::known_committed(state, key) <= cold.volume_seq
	}
}

/// Whether a replica is intact with zero cold, appended, and committed state.
fn intact_zero(replica: &VolumeLogReplicaState) -> bool {
	replica.status != Status::Deleted
		&& !replica.lost_entries
		&& replica.appended.volume_seq == 0
		&& replica.appended.client_epoch == 0
		&& replica.cold.volume_seq == 0
		&& replica.cold.client_epoch == 0
		&& replica.known_committed_volume_seq == 0
}

/// Whether an absent-row volume with a voter quorum and at least one intact `InSync` voter
/// (never all `Repairing`) has zero cold/appended/committed state across all observed members,
/// so flushing its initial `Live(cold=0)` row is safe and unblocks promoting `Repairing` voters.
fn absent_zero_flush_candidate(state: &MaintainerState, key: &VolumeLogKey) -> bool {
	let Some(volume) = state.loaded_volumes.get(key) else {
		return false;
	};
	let zero = VolumeLogPosition {
		client_epoch: 0,
		volume_seq: 0,
	};
	if !matches!(volume.stored_row, StoredRow::Absent)
		|| volume.members.is_empty()
		|| !super::promotion::cold_covers_retained_prefix(state, key, &zero)
	{
		return false;
	}
	let has_intact_in_sync_voter = voters(state).into_iter().any(|worker| {
		state.disk_incarnation(&worker).is_some()
			&& volume
				.members
				.get(&worker)
				.is_some_and(|replica| replica.status == Status::InSync && intact_zero(replica))
	});
	has_intact_in_sync_voter && volume.members.values().all(intact_zero)
}

/// Checks whether currently cached state proves `key` cannot be cold-promoted without a future
/// state change (such as a flush, trim, or deletion). Avoids periodic polling of hot or
/// permanently unpromotable volumes.
fn cached_state_promotable(state: &MaintainerState, key: &VolumeLogKey) -> bool {
	let Some(volume) = state.loaded_volumes.get(key) else {
		return false;
	};
	if reconcile_fence(volume.members.values()).is_err() {
		return false;
	}
	match &volume.stored_row {
		StoredRow::Unknown => true,
		StoredRow::Absent => absent_zero_flush_candidate(state, key),
		StoredRow::Lost => false,
		StoredRow::Present(row) => {
			if row.status != FsVolumeStatus::Live
				|| row.volume_incarnation != key.0.volume_incarnation
			{
				return false;
			}
			// If a member already holds a higher cold floor than our cached row, a StopProof
			// refresh can discover the newer durable cold row.
			let max_member_cold = volume
				.members
				.values()
				.map(|replica| replica.cold.volume_seq)
				.max()
				.unwrap_or(0);
			if max_member_cold > row.cold.volume_seq {
				return true;
			}
			if !cold_covers_commit(state, key, &row.cold) {
				return false;
			}
			!volume.members.values().any(|replica| {
				replica.status == Status::Deleted
					|| replica.appended.volume_seq > row.cold.volume_seq
					|| replica.known_committed_volume_seq > row.cold.volume_seq
			})
		}
	}
}

/// Re-evaluates whether `key` should be tracked for background cold-voter promotion.
/// Enqueues new candidates at `now + retry_ms` without emitting synchronous RPCs.
pub(crate) fn observe_cold_voter(state: &mut MaintainerState, key: &VolumeLogKey) {
	if !structural_cold_voter_candidate(state, key) || !cached_state_promotable(state, key) {
		untrack_cold_voter(state, key);
		return;
	}
	if state.member_repairs.cold_voters.entries.contains_key(key) {
		return;
	}
	state.member_repairs.cold_voters.entries.insert(
		key.clone(),
		ColdVoterRepair {
			attempt: 0,
			phase: ColdVoterPhase::Idle,
		},
	);
	let at = state
		.now_boot_ms
		.saturating_add(state.config.tuning().retry_ms);
	schedule_cold_voter(state, key, at);
}

/// Advances uncovered `Learning` keys eligible for background cold-voter promotion.
pub(crate) fn repair_cold_voters_for_keys(
	state: &mut MaintainerState,
	keys: &[VolumeLogKey],
	fx: &mut Effects,
) {
	let now = state.now_boot_ms;
	for key in keys {
		if !structural_cold_voter_candidate(state, key) || !cached_state_promotable(state, key) {
			untrack_cold_voter(state, key);
			continue;
		}
		match state.member_repairs.cold_voters.entries.get(key) {
			Some(entry) => match &entry.phase {
				ColdVoterPhase::Probing { .. } | ColdVoterPhase::Matching { .. } => continue,
				ColdVoterPhase::Idle | ColdVoterPhase::Probed { .. } => {
					let due = state
						.volume_keys
						.find(key)
						.and_then(|id| state.member_repairs.cold_voters.queue.scheduled_at(&id))
						.is_some_and(|at| at <= now);
					if !due {
						continue;
					}
					if let Some(id) = state.volume_keys.find(key) {
						state.member_repairs.cold_voters.queue.cancel(&id);
					}
				}
			},
			None => {
				state.member_repairs.cold_voters.entries.insert(
					key.clone(),
					ColdVoterRepair {
						attempt: 0,
						phase: ColdVoterPhase::Idle,
					},
				);
			}
		}
		advance_cold_voter(state, key, fx);
	}
}

/// Advances a bounded batch of due background cold-voter repairs when `ColdVoterRepair` fires.
pub(crate) fn cold_voter_timer_due(state: &mut MaintainerState, fx: &mut Effects) {
	state.member_repairs.cold_voters.armed_at = None;
	if state.phase != MaintainerPhase::Serving {
		return;
	}
	let due = state
		.member_repairs
		.cold_voters
		.queue
		.pop_due(state.now_boot_ms, COLD_VOTER_BATCH_LIMIT);
	for (_, id) in due {
		let Some(key) = state.volume_keys.key(id).cloned() else {
			continue;
		};
		advance_cold_voter(state, &key, fx);
	}
}

/// Rechecks cold-voter repair after a cold row lookup or durable write.
pub(crate) fn cold_voter_row_observed(state: &mut MaintainerState, key: &VolumeLogKey) {
	if !structural_cold_voter_candidate(state, key) || !cached_state_promotable(state, key) {
		untrack_cold_voter(state, key);
		return;
	}
	if let Some(entry) = state.member_repairs.cold_voters.entries.get(key) {
		if matches!(entry.phase, ColdVoterPhase::Idle) {
			let now = state.now_boot_ms;
			schedule_cold_voter(state, key, now);
		}
	} else {
		observe_cold_voter(state, key);
	}
}

/// Handles a `StopProof` lookup that found no live record (`transient == false`) or failed
/// transiently (`transient == true`).
pub(crate) fn cold_voter_row_load_failed(
	state: &mut MaintainerState,
	key: &VolumeLogKey,
	transient: bool,
) {
	if !transient {
		let confirmed_absent = state
			.loaded_volumes
			.get(key)
			.is_some_and(|volume| matches!(volume.stored_row, StoredRow::Absent));
		if confirmed_absent {
			cold_voter_row_observed(state, key);
		} else {
			untrack_cold_voter(state, key);
		}
		return;
	}
	let Some(entry) = state.member_repairs.cold_voters.entries.get_mut(key) else {
		return;
	};
	if !matches!(entry.phase, ColdVoterPhase::Idle) {
		return;
	}
	entry.attempt = entry.attempt.saturating_add(1);
	let attempt = entry.attempt;
	let delay = cold_voter_backoff_ms(state, attempt);
	let at = state.now_boot_ms.saturating_add(delay);
	schedule_cold_voter(state, key, at);
}

/// Brings a tracked cold-voter repair forward once lagging trims finish.
pub(crate) fn cold_voter_trimmed(state: &mut MaintainerState, key: &VolumeLogKey) {
	if !structural_cold_voter_candidate(state, key) || !cached_state_promotable(state, key) {
		untrack_cold_voter(state, key);
		return;
	}
	let Some(entry) = state.member_repairs.cold_voters.entries.get(key) else {
		observe_cold_voter(state, key);
		return;
	};
	if !matches!(entry.phase, ColdVoterPhase::Idle) {
		return;
	}
	let Some(volume) = state.loaded_volumes.get(key) else {
		return;
	};
	let Some(row) = volume.stored_row.as_record() else {
		return;
	};
	let still_lagging = voters(state).into_iter().any(|worker| {
		volume.members.get(&worker).is_some_and(|replica| {
			replica.status != Status::Deleted
				&& !replica.lost_entries
				&& replica.cold.volume_seq < row.cold.volume_seq
				&& replica.appended.volume_seq <= row.cold.volume_seq
		})
	});
	if !still_lagging {
		let now = state.now_boot_ms;
		schedule_cold_voter(state, key, now);
	}
}

/// Records one fresh reply from a `PollBarrier::Volumes` status probe for `key`.
pub(crate) fn cold_voter_observed(
	state: &mut MaintainerState,
	generation: u64,
	key: &VolumeLogKey,
	worker: &WorkerId,
	replica: &VolumeLogReplicaState,
) {
	let Some(entry) = state.member_repairs.cold_voters.entries.get_mut(key) else {
		return;
	};
	if let ColdVoterPhase::Probing {
		barrier,
		observations,
	} = &mut entry.phase
		&& generation >= barrier.generation()
	{
		observations.insert(worker.clone(), replica.clone());
	}
}

/// Moves a probing cold-voter repair into `Probed` once its volume barrier completes.
pub(crate) fn cold_voter_barrier_settled(
	state: &mut MaintainerState,
	key: &VolumeLogKey,
	generation: u64,
) {
	let Some(entry) = state.member_repairs.cold_voters.entries.get_mut(key) else {
		return;
	};
	let observations = match &mut entry.phase {
		ColdVoterPhase::Probing {
			barrier,
			observations,
		} if generation >= barrier.generation() => std::mem::take(observations),
		ColdVoterPhase::Idle
		| ColdVoterPhase::Probing { .. }
		| ColdVoterPhase::Probed { .. }
		| ColdVoterPhase::Matching { .. } => return,
	};
	entry.phase = ColdVoterPhase::Probed { observations };
	let now = state.now_boot_ms;
	schedule_cold_voter(state, key, now);
}

/// Tracks completion of one `ColdMatch` reply for a background cold-voter repair.
fn cold_voter_match_reply(state: &mut MaintainerState, key: &VolumeLogKey, succeeded: bool) {
	let Some(entry) = state.member_repairs.cold_voters.entries.get_mut(key) else {
		return;
	};
	let (needs_second_round, any_failed) = match &mut entry.phase {
		ColdVoterPhase::Matching {
			needs_second_round,
			any_failed,
		} => {
			if !succeeded {
				*any_failed = true;
			}
			(*needs_second_round, *any_failed)
		}
		ColdVoterPhase::Idle | ColdVoterPhase::Probing { .. } | ColdVoterPhase::Probed { .. } => {
			return;
		}
	};
	if loading(state, key) {
		return;
	}
	if !structural_cold_voter_candidate(state, key) || !cached_state_promotable(state, key) {
		untrack_cold_voter(state, key);
		return;
	}
	let entry = state
		.member_repairs
		.cold_voters
		.entries
		.get_mut(key)
		.expect("tracked cold voter");
	entry.phase = ColdVoterPhase::Idle;
	let at = if any_failed {
		entry.attempt = entry.attempt.saturating_add(1);
		let attempt = entry.attempt;
		state
			.now_boot_ms
			.saturating_add(cold_voter_backoff_ms(state, attempt))
	} else {
		entry.attempt = 0;
		if needs_second_round {
			state.now_boot_ms
		} else {
			state
				.now_boot_ms
				.saturating_add(state.config.tuning().retry_ms)
		}
	};
	schedule_cold_voter(state, key, at);
}

/// Advances one tracked cold-voter entry that was just dequeued. Always leaves the entry
/// either untracked, in an unqueued active phase (`Probing`/`Matching`), or rescheduled in `Idle`.
fn advance_cold_voter(state: &mut MaintainerState, key: &VolumeLogKey, fx: &mut Effects) {
	if !structural_cold_voter_candidate(state, key) || !cached_state_promotable(state, key) {
		untrack_cold_voter(state, key);
		return;
	}
	let retry_at = state
		.now_boot_ms
		.saturating_add(state.config.tuning().retry_ms);
	let phase = match state.member_repairs.cold_voters.entries.get_mut(key) {
		Some(entry) => std::mem::replace(&mut entry.phase, ColdVoterPhase::Idle),
		None => return,
	};
	if !cold_voter_free(state, key) || state.operations.index().filesystem_loads.contains_key(key) {
		schedule_cold_voter(state, key, retry_at);
		return;
	}

	// Step A: Load or refresh the durable cold record (`StopProof`), or flush `Live(cold=0)`
	// after a fresh barrier when `StoredRow::Absent` holds a voter quorum with >= 1 intact
	// `InSync(0,0,0)` voter and all observed members intact at `(0,0,0)`.
	let row = match &state.loaded_volumes[key].stored_row {
		StoredRow::Unknown => {
			super::filesystem::load_stop_record(state, key.clone());
			schedule_cold_voter(state, key, retry_at);
			return;
		}
		StoredRow::Absent => {
			if state.pending_rows.contains(key) {
				super::store::queue_cold_pass(state);
				schedule_cold_voter(state, key, retry_at);
				return;
			}
			let observations = match phase {
				ColdVoterPhase::Probed { observations } => observations,
				ColdVoterPhase::Idle
				| ColdVoterPhase::Probing { .. }
				| ColdVoterPhase::Matching { .. } => {
					let barrier = super::poll::refresh_volume(state, key.clone(), fx);
					if let Some(entry) = state.member_repairs.cold_voters.entries.get_mut(key) {
						entry.phase = ColdVoterPhase::Probing {
							barrier,
							observations: BTreeMap::new(),
						};
					}
					return;
				}
			};
			let volume = &state.loaded_volumes[key];
			if volume
				.members
				.values()
				.chain(observations.values())
				.any(|replica| !intact_zero(replica))
			{
				untrack_cold_voter(state, key);
				return;
			}
			let answered_zero_quorum =
				super::membership::quorum(&state.tablet.replica_set, |member| {
					observations.get(member).is_some_and(intact_zero)
				});
			if !answered_zero_quorum {
				let delay = {
					let entry = state
						.member_repairs
						.cold_voters
						.entries
						.get_mut(key)
						.expect("tracked cold voter");
					entry.attempt = entry.attempt.saturating_add(1);
					let attempt = entry.attempt;
					cold_voter_backoff_ms(state, attempt)
				};
				schedule_cold_voter(state, key, state.now_boot_ms.saturating_add(delay));
				return;
			}
			let answered_in_sync_voter = voters(state).into_iter().any(|worker| {
				state.disk_incarnation(&worker).is_some()
					&& observations.get(&worker).is_some_and(|observed| {
						observed.status == Status::InSync
							&& intact_zero(observed)
							&& volume.members.get(&worker) == Some(observed)
					})
			});
			if !answered_in_sync_voter
				|| reconcile_fence(volume.members.values().chain(observations.values())).is_err()
			{
				untrack_cold_voter(state, key);
				return;
			}
			if super::filesystem::owns(state, key) {
				super::filesystem::request_due_flush(state, key, fx);
			} else {
				if state.pending_rows.push_back(key.clone()) {
					super::cold_pass::row_queued(state, fx);
				}
				super::store::queue_cold_pass(state);
			}
			schedule_cold_voter(state, key, retry_at);
			return;
		}
		StoredRow::Lost => {
			untrack_cold_voter(state, key);
			return;
		}
		StoredRow::Present(row) => {
			if row.status != FsVolumeStatus::Live
				|| row.volume_incarnation != key.0.volume_incarnation
			{
				untrack_cold_voter(state, key);
				return;
			}
			let max_member_cold = state.loaded_volumes[key]
				.members
				.values()
				.map(|replica| replica.cold.volume_seq)
				.max()
				.unwrap_or(0);
			if max_member_cold > row.cold.volume_seq {
				super::filesystem::load_stop_record(state, key.clone());
				schedule_cold_voter(state, key, retry_at);
				return;
			}
			row.to_record()
		}
	};

	// Queue lagging trims without making the fresh quorum proof wait for every voter.
	// An unavailable member may still have a cached lagging floor.
	let has_lagging_voter = voters(state).into_iter().any(|worker| {
		state.loaded_volumes[key]
			.members
			.get(&worker)
			.is_some_and(|replica| {
				replica.status != Status::Deleted
					&& !replica.lost_entries
					&& replica.cold.volume_seq < row.cold.volume_seq
					&& replica.appended.volume_seq <= row.cold.volume_seq
			})
	});
	if has_lagging_voter {
		super::cold::queue_lagging_trims(state, key);
	}

	// Obtain a fresh `poll::refresh_volume` barrier before promoting.
	let observations = match phase {
		ColdVoterPhase::Probed { observations } => observations,
		ColdVoterPhase::Idle | ColdVoterPhase::Probing { .. } | ColdVoterPhase::Matching { .. } => {
			let barrier = super::poll::refresh_volume(state, key.clone(), fx);
			if let Some(entry) = state.member_repairs.cold_voters.entries.get_mut(key) {
				entry.phase = ColdVoterPhase::Probing {
					barrier,
					observations: BTreeMap::new(),
				};
			}
			return;
		}
	};

	// Verify all safety invariants strictly against the fresh barrier observations and current
	// member state before calling `match_at_cold`.
	if !cold_covers_commit(state, key, &row.cold) {
		untrack_cold_voter(state, key);
		return;
	}
	let within_row = |replica: &VolumeLogReplicaState| {
		replica.status != Status::Deleted
			&& replica.appended.volume_seq <= row.cold.volume_seq
			&& replica.known_committed_volume_seq <= row.cold.volume_seq
	};
	let volume = &state.loaded_volumes[key];
	if volume
		.members
		.values()
		.chain(observations.values())
		.any(|replica| !within_row(replica))
	{
		untrack_cold_voter(state, key);
		return;
	}
	let answered_within_row = super::membership::quorum(&state.tablet.replica_set, |member| {
		observations
			.get(member)
			.is_some_and(|answer| !answer.lost_entries && within_row(answer))
	});
	if !answered_within_row {
		let delay = {
			let entry = state
				.member_repairs
				.cold_voters
				.entries
				.get_mut(key)
				.expect("tracked cold voter");
			entry.attempt = entry.attempt.saturating_add(1);
			let attempt = entry.attempt;
			cold_voter_backoff_ms(state, attempt)
		};
		schedule_cold_voter(state, key, state.now_boot_ms.saturating_add(delay));
		return;
	}
	// A promotion can make the cache look quorate while a previously InSync voter
	// is unavailable. Finish repair only when this barrier confirms enough current votes.
	if super::membership::quorum(&state.tablet.replica_set, |worker| {
		observations.get(worker).is_some_and(|answer| {
			answer.status == Status::InSync
				&& !answer.lost_entries
				&& answer.appended == row.cold
				&& volume.members.get(worker) == Some(answer)
		})
	}) {
		untrack_cold_voter(state, key);
		return;
	}
	let Ok(fence) = reconcile_fence(volume.members.values().chain(observations.values())) else {
		untrack_cold_voter(state, key);
		return;
	};

	let mut non_fencing = Vec::new();
	let mut fencing = Vec::new();
	for worker in voters(state) {
		if state.disk_incarnation(&worker).is_none() {
			continue;
		}
		let Some(observed) = observations.get(&worker) else {
			continue;
		};
		if observed.status != Status::Repairing
			|| observed.lost_entries
			|| observed.appended != row.cold
			|| observed.cold != row.cold
			|| volume.members.get(&worker) != Some(observed)
		{
			continue;
		}
		let preserves_claim = fence.as_ref().is_some_and(|(client, _)| {
			observed.claimed_client.as_ref() == Some(client)
				|| client.client_epoch > observed.cold.client_epoch
		});
		if preserves_claim {
			non_fencing.push((worker, observed.clone()));
		} else {
			fencing.push((worker, observed.clone()));
		}
	}

	if non_fencing.is_empty() && fencing.is_empty() {
		// Another member may still need a lagging trim that just became visible in the probe.
		let probe_lagging = voters(state).into_iter().any(|worker| {
			observations.get(&worker).is_some_and(|replica| {
				replica.status != Status::Deleted
					&& !replica.lost_entries
					&& replica.cold.volume_seq < row.cold.volume_seq
					&& replica.appended.volume_seq <= row.cold.volume_seq
			})
		});
		if probe_lagging {
			super::cold::queue_lagging_trims(state, key);
			schedule_cold_voter(state, key, retry_at);
		} else {
			untrack_cold_voter(state, key);
		}
		return;
	}

	let slots = state
		.config
		.tuning()
		.max_member_repair_loads
		.saturating_sub(state.member_repairs.loading) as usize;
	if slots == 0 {
		schedule_cold_voter(state, key, retry_at);
		return;
	}

	let (targets, source) = if !non_fencing.is_empty() {
		let (claimed_client, claimed_holder) = match fence {
			Some((client, holder)) => (Some(client), holder),
			None => (None, None),
		};
		(
			non_fencing,
			LoadSource {
				cold: row.cold.clone(),
				claimed_client,
				claimed_holder,
			},
		)
	} else {
		// Fencing an existing client waits for quiet/holder grace before claiming over it.
		if fence.is_some() {
			let volume = &state.loaded_volumes[key];
			let quiet_until = volume
				.last_activity
				.saturating_add(super::catch_up::quiet_after(state, volume));
			let wait_until = match state.tablet.replica_set.phase {
				TabletPhase::Learning(_) | TabletPhase::Joint(_) => {
					match state.membership_goals.get(key) {
						Some(goal) => {
							let holder_until = super::catch_up::holder_wait_until(state, goal);
							goal.match_after_boot_ms()
								.max(quiet_until.min(holder_until))
						}
						None => quiet_until,
					}
				}
				TabletPhase::Stable => quiet_until,
			};
			if state.now_boot_ms < wait_until {
				schedule_cold_voter(state, key, wait_until);
				return;
			}
		}
		let epoch_floor = observations
			.values()
			.fold(row.cold.client_epoch, |floor, r| {
				floor
					.max(r.appended.client_epoch)
					.max(r.cold.client_epoch)
					.max(
						r.claimed_client
							.as_ref()
							.map_or(0, |client| client.client_epoch),
					)
			});
		let Some(fenced_client) =
			super::drain::fencing_client(state, key, epoch_floor, key.0.volume_incarnation)
		else {
			schedule_cold_voter(state, key, retry_at);
			return;
		};
		(
			fencing,
			LoadSource {
				cold: row.cold.clone(),
				claimed_client: Some(fenced_client),
				claimed_holder: None,
			},
		)
	};

	let mut started = 0usize;
	let mut needs_second_round = false;
	for (worker, replica) in targets.into_iter().take(slots) {
		if let Some(already_claimed) =
			try_match_at_cold(state, key.clone(), worker, replica, source.clone(), fx)
		{
			started += 1;
			if !already_claimed {
				needs_second_round = true;
			}
		}
	}
	if started == 0 {
		schedule_cold_voter(state, key, retry_at);
		return;
	}
	if let Some(entry) = state.member_repairs.cold_voters.entries.get_mut(key) {
		entry.phase = ColdVoterPhase::Matching {
			needs_second_round,
			any_failed: false,
		};
	}
}
