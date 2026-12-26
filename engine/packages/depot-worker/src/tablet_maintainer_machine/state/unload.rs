//! Closing is background work: establish the cold row, then forget only replicas still at that position.

use super::{
	LoadedVolume, MaintainerPhase, MaintainerState, Operation, cold, lifecycle::ReplicaOpenStep,
	store::StoreWork, volume_keys::KeyId,
};
use crate::tablet_maintainer_machine::{Effects, effect::MaintainerEffect, types::*};
use depot_types::{VolumeLogKey, partition_key_hash};
use rivet_data::generated::{
	depot_client_protocol_v2::{ClientResponse, VolumeRejectResponse},
	depot_log_shard_v1::VolumeLogReplicaState,
	depot_storage_worker_protocol_v1::{
		self as wire, RejectResponse, StorageWorkerRequest, StorageWorkerResponse,
	},
	shared_depot_fs_v2::{FsVolumeRecord, FsVolumeStatus},
	shared_depot_types_v1::{
		ClientIdentity, TabletPhase, VolumeLogPosition, VolumeLogReplicaStatus,
	},
};
use rivet_state_machine::IndexedDeadlineQueue;
use rivet_topology::worker::WorkerId;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// One close tracks its row lookup and the members still awaiting a conditional forget.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) struct Unloading {
	pub row_check: RowCheck,
	/// Why the volume unloads, which decides what is rechecked when it reaches the store.
	pub reason: UnloadReason,
	/// The exact claim explicitly closed by a client, when the unload came from such a close.
	pub requested_client: Option<rivet_data::generated::shared_depot_types_v1::ClientIdentity>,
	/// This unload may return a newly drawn, unacknowledged incarnation to creation cleanup.
	pub abandoned_create: bool,
	pub remaining: BTreeSet<WorkerId>,
	/// Voting replicas that confirmed a conditional forget at the covering row.
	/// Absence alone may mean disk loss and is not evidence for a safe cold reopen.
	pub confirmed: BTreeSet<WorkerId>,
	/// A quorum conditionally forgot this incarnation at a durable cold floor. The
	/// closure fact survives assignment changes; a reopen removes its whole unload.
	pub closed: Option<ColdClose>,
	/// Members whose last forget was refused or failed and waits for `UnloadRetry`.
	pub waiting: BTreeSet<WorkerId>,
	/// A completed recovery must wait before another attempt can claim a newer client epoch.
	pub recovery_backoff: bool,
	/// A joined recovery may have replaced the old writer's claim.
	pub(crate) recovery_attempted: bool,
	/// When this unload began, for the unload duration metric only.
	pub began_boot_ms: u64,
	/// How far a requested close has learned its writer's last appends; see `CloseNotices`.
	pub notices: CloseNotices,
	/// The durable claims that a background unload is collecting before it forgets.
	pub(crate) fence: Option<UnloadFence>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) struct UnloadFence {
	client: ClientIdentity,
	replica_set_version: u64,
	/// An intact old-quorum fence at the durable row, usable in Learning.
	learning_cold: Option<LearningColdFence>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
struct LearningColdFence {
	/// The Learning version this fence covers. A Stable fence anticipates its next version.
	replica_set_version: u64,
	cold: VolumeLogPosition,
	replica_incarnations: BTreeMap<WorkerId, [u8; 16]>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) struct FenceAttempt {
	epoch: u64,
	replica_set_version: u64,
	step: FenceStep,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
enum FenceStep {
	/// Install the claim and observe the tail using the shard's maintenance budget.
	Trim,
	/// The trim found no replica. Check the disk and assignment before accepting absence.
	CheckAbsent,
}

/// How far a requested close has learned its writer's last appends. The writer announces
/// nothing at close, and the shards notice the maintainer of those appends within their notice
/// delay, but a notice can be lost. Until the members have been observed after the close, their
/// tails may be below the writer's last commit, so a point read reports the commit unknown.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) enum CloseNotices {
	/// Nothing is awaited: the unload did not come from a requested close.
	None,
	/// The `CloseNotices` timer is armed for one notice window. The unload forgets nothing,
	/// and the shards' notices that arrive meanwhile mark it.
	Awaiting,
	/// The notice window passed, and `barrier` reads the volume from every member in case a
	/// notice was lost; each read has its operation timer. The unload waits until the barrier
	/// finishes, and point reads report the commit unknown until it finished with a quorum of
	/// members observed.
	Observing { barrier: super::poll::VolumeBarrier },
}

/// Positive quorum evidence that every acknowledged entry of this closed incarnation
/// is durable in the tablet store. The containing unload supplies the exact key.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) struct ColdClose {
	pub cold: VolumeLogPosition,
}

/// Why an unload began.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) enum UnloadReason {
	/// The holder closed the volume, or a finished repair left it idle. Nothing is rechecked.
	Requested,
	/// A joined process released its clients. Only its captured claims may be forgotten;
	/// this opportunistic cleanup never takes over an unpublished tail or another writer.
	Released {
		client: rivet_data::generated::shared_depot_types_v1::ClientIdentity,
		holder: rivet_data::generated::shared_depot_types_v1::VolumeHolder,
	},
	/// The volume was idle for `idle_unload_after_ms`. Activity before the row read cancels it.
	Idle,
	/// An operator asked to unload volumes quiet for `quiet_ms`. Activity before the row
	/// read cancels it, as for `Idle`.
	Quiet { quiet_ms: u64 },
	/// The process named by the volume's claim is gone, as its topology watch reported. The
	/// row read requires the volume to still name it and to have stayed quiet since
	/// `quiet_since`, when it parked; see `holders`.
	HolderGone {
		holder: rivet_data::generated::shared_depot_types_v1::VolumeHolder,
		quiet_since: u64,
	},
	/// Cold-covered missing-dual-quorum volume unloaded during `Joint` after every member in
	/// `members ∪ next` completed post-fence `promotion::member_observed` and quiet/holder grace
	/// elapsed, so it cannot permanently wedge `Joint`. Always fences every listed member before
	/// issuing conditional `ForgetVolumesRequest(expected_appended = row.cold)`.
	JointMinority,
}

/// The row lookup belongs to this close attempt; a reopened and reclosed volume cannot adopt an older result.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) enum RowCheck {
	Queued,
	Reading(OpId),
	Checked,
}

/// Reply independently of object storage latency, retaining one unload per loaded incarnation.
pub(crate) fn admit(
	state: &mut MaintainerState,
	id: RequestId,
	key: VolumeLogKey,
	client: Option<rivet_data::generated::shared_depot_types_v1::ClientIdentity>,
	fx: &mut Effects,
) {
	let hash = partition_key_hash(&key.0.volume_key);
	let rejected = if !matches!(
		state.phase,
		MaintainerPhase::Serving | MaintainerPhase::Frozen
	) || !state.tablet.hash_range.contains(hash)
	{
		Some(depot_types::client::not_maintainer())
	} else if state.phase == MaintainerPhase::Frozen {
		Some(VolumeRejectResponse::TabletSplitting)
	} else if key.0.volume_key.byte_len() > state.config.tuning().max_volume_key_bytes as usize {
		Some(depot_types::client::overloaded())
	} else if !state.unloading.contains_key(&key)
		// An exact claim already superseded by an observed claim can only be acknowledged
		// below. Its close must not wait for work owned by the newer lifecycle.
		&& !client.as_ref().is_some_and(|client| {
			state
				.loaded_volumes
				.get(&key)
				.is_some_and(|volume| matches!(close_match(volume, Some(client)), CloseMatch::Mismatch))
		})
		&& (super::deletion::ambiguous(state, &key.0.volume_key)
				|| super::forks::holds_key(state, &key.0.volume_key)
				|| state.pending.contains_key(&key.0.volume_key)
				|| super::repair::holds_key(state, &key.0.volume_key)
				|| super::catch_up::holds_key(state, &key.0.volume_key))
	{
		Some(depot_types::client::overloaded())
	} else {
		None
	};
	if let Some(reason) = rejected {
		super::lifecycle::reject(id, reason, fx);
		return;
	}
	// A duplicate close acknowledges the existing unload, even while its
	// recovery client holds this key. It must not turn success into Overloaded.
	if state.deleting.contains_key(&key) && !super::deletion::is_replaced(state, &key) {
		fx.execute(MaintainerEffect::Reply {
			request_id: id,
			response: ClientResponse::VolumeCloseResponse,
		});
		return;
	}
	if let Some(volume) = state.loaded_volumes.get(&key) {
		let deleted = volume
			.row(&key)
			.is_some_and(|row| row.status == FsVolumeStatus::Deleted);
		match close_match(volume, client.as_ref()) {
			CloseMatch::Matches if !deleted && !state.unloading.contains_key(&key) => {
				state.pending_closes.remove(&key);
				begin_requested(state, key.clone(), client);
				// The client announces nothing at close, so the notices of its last appends
				// may still be on their way. The unload waits one notice window for them
				// before it decides what it may forget; see `notices_due`.
				if let Some(unloading) = state.unloading.get_mut(&key) {
					unloading.notices = CloseNotices::Awaiting;
					fx.arm_timer_after(
						MaintainerTimer::CloseNotices(key),
						state.config.tuning().close_notice_wait_ms,
					);
				}
			}
			CloseMatch::Unobserved(client) if !deleted && !state.unloading.contains_key(&key) => {
				// The client claimed an epoch newer than any claim observed yet. Probe the
				// members before deciding; never unload on an epoch nobody reported.
				state.pending_closes.insert(key.clone(), client);
				super::poll::request(state, key, fx);
			}
			CloseMatch::Matches | CloseMatch::Unobserved(_) | CloseMatch::Mismatch => {}
		}
	}
	fx.execute(MaintainerEffect::Reply {
		request_id: id,
		response: ClientResponse::VolumeCloseResponse,
	});
}

/// Whether a requested close of `key` may still have appends of its writer that no member has
/// reported, so the members' tails may be below the writer's last commit. That holds while the
/// close named a claim newer than any observed and waits for a status probe, while its unload
/// waits out the `CloseNotices` window, and after the window until the unload's barrier has
/// observed a quorum of members. A member whose last read failed counts as unobserved; a later
/// notice or poll of it observes it.
pub(crate) fn close_notices_pending(state: &MaintainerState, key: &VolumeLogKey) -> bool {
	if state.pending_closes.contains_key(key) {
		return true;
	}
	let Some(unloading) = state.unloading.get(key) else {
		return false;
	};
	match &unloading.notices {
		CloseNotices::None => false,
		CloseNotices::Awaiting => true,
		CloseNotices::Observing { barrier } => {
			if !super::poll::volume_refreshed(state, barrier) {
				return true;
			}
			let Some(volume) = state.loaded_volumes.get(key) else {
				return false;
			};
			let unavailable = state
				.filesystem
				.volumes
				.get(key)
				.map(|volume| &volume.unavailable_sources);
			!super::membership::quorum(&state.tablet.replica_set, |worker| {
				volume.members.contains_key(worker)
					&& !unavailable.is_some_and(|unavailable| unavailable.contains(worker))
			})
		}
	}
}

/// Whether a requested close still waits to learn its writer's last appends before its unload
/// decides what it may forget: the notice window is open, or the barrier after it is unfinished.
pub(crate) fn awaiting_close_notices(state: &MaintainerState, unloading: &Unloading) -> bool {
	match &unloading.notices {
		CloseNotices::None => false,
		CloseNotices::Awaiting => true,
		CloseNotices::Observing { barrier } => !super::poll::volume_refreshed(state, barrier),
	}
}

/// The `CloseNotices` timer of a requested close fired: the shards have had their notice
/// window to report the writer's last appends. A notice may have been lost, and a lost one
/// leaves the members' tails below the writer's last commit with nothing to show it, so one
/// volume barrier observes every member before the unload decides and before a point read may
/// report a known commit. The barrier's completion marks the volume.
pub(crate) fn notices_due(state: &mut MaintainerState, key: VolumeLogKey, fx: &mut Effects) {
	if !state
		.unloading
		.get(&key)
		.is_some_and(|unloading| unloading.notices == CloseNotices::Awaiting)
	{
		return;
	}
	let barrier = super::poll::refresh_volume(state, key.clone(), fx);
	if let Some(unloading) = state.unloading.get_mut(&key) {
		unloading.notices = CloseNotices::Observing { barrier };
	}
	mark(state, &key);
}

/// How a closing client relates to the claims observed on a volume's members.
enum CloseMatch {
	/// The client is the newest observed claim holder, or there is no claim and no client.
	Matches,
	/// The client's epoch is newer than every observed claim. A probe may reveal its claim.
	Unobserved(rivet_data::generated::shared_depot_types_v1::ClientIdentity),
	/// An observed claim is at least as new and differs, so this close is stale.
	Mismatch,
}

fn close_match(
	volume: &super::LoadedVolume,
	client: Option<&rivet_data::generated::shared_depot_types_v1::ClientIdentity>,
) -> CloseMatch {
	let claims = volume
		.members
		.values()
		.filter_map(|v| v.claimed_client.as_ref());
	match client {
		Some(client) => {
			let mut found = false;
			let compatible = claims.clone().all(|claim| {
				found |= claim == client;
				claim.client_epoch < client.client_epoch || claim == client
			});
			if found && compatible {
				CloseMatch::Matches
			} else if compatible {
				CloseMatch::Unobserved(client.clone())
			} else {
				CloseMatch::Mismatch
			}
		}
		None if claims.count() == 0 => CloseMatch::Matches,
		None => CloseMatch::Mismatch,
	}
}

/// A status probe of `key` answered. A close waiting on an unobserved claim begins its
/// unload once the claim is observed. It is dropped once observations rule it out or
/// the probe has nothing left in flight for the volume.
pub(crate) fn status_observed(state: &mut MaintainerState, key: &VolumeLogKey) {
	let Some(client) = state.pending_closes.get(key).cloned() else {
		return;
	};
	let Some(volume) = state.loaded_volumes.get(key) else {
		state.pending_closes.remove(key);
		return;
	};
	let deleted = volume
		.row(key)
		.is_some_and(|row| row.status == FsVolumeStatus::Deleted);
	match close_match(volume, Some(&client)) {
		CloseMatch::Matches => {
			state.pending_closes.remove(key);
			if !deleted && !state.unloading.contains_key(key) {
				begin_requested(state, key.clone(), Some(client));
			}
		}
		CloseMatch::Mismatch => {
			state.pending_closes.remove(key);
		}
		CloseMatch::Unobserved(_) => {
			if !super::poll::probing(state, key) {
				state.pending_closes.remove(key);
			}
		}
	}
}

fn begin_requested(
	state: &mut MaintainerState,
	key: VolumeLogKey,
	client: Option<rivet_data::generated::shared_depot_types_v1::ClientIdentity>,
) {
	begin(state, key.clone(), UnloadReason::Requested);
	if let Some(unload) = state.unloading.get_mut(&key) {
		unload.requested_client = client;
	}
}

/// Explicitly released volumes can publish their pending writes early.
pub(crate) fn released(state: &MaintainerState, key: &VolumeLogKey) -> bool {
	state.unloading.get(key).is_some_and(|unload| {
		matches!(
			unload.reason,
			UnloadReason::Requested | UnloadReason::Released { .. }
		)
	})
}

/// Schedule one closed incarnation without synthesizing a client request or reply.
pub(crate) fn begin(state: &mut MaintainerState, key: VolumeLogKey, reason: UnloadReason) {
	// An incarnation whose stored record is lost is never unloaded, whatever the reason: the
	// unload's row would be fabricated from the replicas' creation evidence and the forgets
	// would drop the only copy of the data it covered. Its delete is the way out.
	// A repair claim's client holds the volume until the claim ends, which resumes it.
	if state.unloading.contains_key(&key)
		|| super::filesystem::is_record_missing(state, &key)
		|| super::operator_repair::claims::holds(state, &key)
	{
		return;
	}
	// A replica emptied by corruption recovery carries `lost_entries` until a client repairs
	// it via `mark_in_sync`. The shard refuses conditional forgets on it, so starting a
	// background unload would leave an inert `unloading` entry that blocks repair and parking.
	if matches!(
		reason,
		UnloadReason::Idle
			| UnloadReason::HolderGone { .. }
			| UnloadReason::Quiet { .. }
			| UnloadReason::JointMinority
	) && state
		.loaded_volumes
		.get(&key)
		.is_some_and(|volume| volume.members.values().any(|replica| replica.lost_entries))
	{
		crate::metrics::TABLET_LEFTOVER_KEPT
			.with_label_values(&["lost_entries"])
			.inc();
		tracing::warn!(
			tablet_id = %uuid::Uuid::from_bytes(state.tablet.id),
			volume = ?key,
			"skipping background unload for volume with lost_entries replica; awaiting client repair"
		);
		return;
	}
	// A holder-gone or Joint-minority unload always reads its row through the store, where its
	// verdict and fork admission are rechecked, so it never takes the stored-row shortcut below.
	let recheck = matches!(
		reason,
		UnloadReason::HolderGone { .. } | UnloadReason::JointMinority
	);
	state.unloading.insert(
		key.clone(),
		Unloading {
			row_check: RowCheck::Queued,
			reason,
			requested_client: None,
			abandoned_create: state.loaded_volumes.get(&key).is_some_and(|v| {
				v.abandoned_create || v.creation.as_ref().is_some_and(|c| !c.acknowledged)
			}),
			remaining: state.members().into_iter().collect(),
			confirmed: BTreeSet::new(),
			closed: None,
			waiting: BTreeSet::new(),
			recovery_backoff: false,
			recovery_attempted: false,
			began_boot_ms: state.now_boot_ms,
			notices: CloseNotices::None,
			fence: None,
		},
	);
	state.unload_drive.dirty.insert(key.clone());
	super::catch_up::mark(state, &key);
	super::filesystem::offer_release_flush(state, &key);
	if !recheck && wrote_stored_row(state, &key) {
		state
			.unloading
			.get_mut(&key)
			.expect("current unload")
			.row_check = RowCheck::Checked;
		return;
	}
	state
		.store_queue
		.push_back(StoreWork::ReadUnloadRow { key });
}

/// Whether the volume's stored row is the last row this grant wrote, so the store holds it
/// and the unload's row read would only return it again.
fn wrote_stored_row(state: &MaintainerState, key: &VolumeLogKey) -> bool {
	let Some(written) = state.rows_written.get(key) else {
		return false;
	};
	state
		.loaded_volumes
		.get(key)
		.and_then(|volume| volume.stored_row.as_record())
		.is_some_and(|row| (&row.cold, &row.status) == (&written.0, &written.1))
}

/// Waits a full idle period before `key`'s next idle check, after an idle unload was cancelled
/// for a reason the volume's activity does not change. The cancel queued the check from that
/// activity, which for an idle volume is already due, so the same row read would cancel it
/// again without time passing.
pub(crate) fn postpone_idle(state: &mut MaintainerState, key: &VolumeLogKey) {
	if state.loaded_volumes.contains_key(key) {
		let at = state
			.now_boot_ms
			.saturating_add(state.config.idle_unload_after_ms);
		let id = state.volume_keys.intern(key);
		state.idle_checks.queue.schedule(id, at);
	}
}

/// A reopened key cancels decisions from the previous close. A forget already sent may still
/// land, but it is conditional on the row's position, so it removes only a replica that holds
/// nothing above the row.
pub(crate) fn cancel_key(
	state: &mut MaintainerState,
	key: &depot_types::VolumeKey,
	fx: &mut Effects,
) {
	cancel_incarnations(state, key, fx, |_, _| true);
}

/// Keep a certified Learning unload through the opener's metadata lookup. A
/// read-only attempt can expire before it issues a claim or changes any replicas.
pub(super) fn prepare_for_open(
	state: &mut MaintainerState,
	key: &depot_types::VolumeKey,
	fx: &mut Effects,
) {
	cancel_incarnations(state, key, fx, |state, unload| {
		learning_fence_for_assignment(state, unload).is_none()
	});
}

fn cancel_incarnations(
	state: &mut MaintainerState,
	key: &depot_types::VolumeKey,
	fx: &mut Effects,
	should_cancel: impl Fn(&MaintainerState, &Unloading) -> bool,
) {
	let keys = state
		.unloading
		.range(super::incarnations(key))
		.filter(|(_, unload)| should_cancel(state, unload))
		.map(|(key, _)| key.clone())
		.collect::<Vec<_>>();
	for key in keys {
		cancel(state, &key, fx);
	}
}

/// Retire one incarnation's close without cancelling another incarnation that shares its volume key.
///
/// The forgets this close has in flight keep running, detached from it: cancelling a sent
/// forget would not stop it from applying, only hide its answer. Their replies go to
/// [`late_forget`], which reports a member they removed as lost, so a reopen never counts a
/// replica that a forget removed after it answered.
pub(crate) fn cancel(state: &mut MaintainerState, key: &VolumeLogKey, fx: &mut Effects) {
	state.unloading.remove(key);
	super::catch_up::mark(state, key);
	// The volume stays loaded, so its idle check resumes from its activity.
	track_idle(state, key);
	state
		.store_queue
		.remove_all(&[StoreWork::ReadUnloadRow { key: key.clone() }]);
	fx.cancel_timer(MaintainerTimer::UnloadRetry(key.clone()));
	fx.cancel_timer(MaintainerTimer::UnloadRecoveryRetry(key.clone()));
	detach_forgets(state, key);
	super::member_repair::observe_cold_voter(state, key);
	// An active store read keeps its reservation until completion; its result is ignored.
}

fn detach_forgets(state: &mut MaintainerState, key: &VolumeLogKey) {
	let pending = state
		.operations
		.index()
		.forgets
		.range(super::operations::workers_of(key))
		.flat_map(|(_, ids)| ids.iter().copied())
		.collect::<Vec<_>>();
	for id in pending {
		state.operations.update(&id, |operation| {
			if let Operation::ForgetVolumes { detached, .. } = operation {
				detached.insert(key.clone());
			}
		});
	}
}

/// A forget sent by a close that was cancelled before it answered. When it removed the
/// replica, the member is lost: its observation is dropped, an open loading the volume stops
/// counting it, and member repair reloads it once the volume serves again. A refusal, an
/// absent replica or an unknown outcome removed nothing this reply can prove; a forget that
/// applies later is found by the next observation of the member.
pub(crate) fn late_forget(
	state: &mut MaintainerState,
	key: VolumeLogKey,
	worker: WorkerId,
	expected: VolumeLogPosition,
	result: Result<StorageWorkerResponse, String>,
	fx: &mut Effects,
) {
	let response = match result {
		Ok(StorageWorkerResponse::ReplicaStateResponse(response)) => response,
		Ok(StorageWorkerResponse::RejectResponse(RejectResponse::AppendedMismatch(refusal))) => {
			crate::metrics::TABLET_UNLOAD_FORGETS
				.with_label_values(&[refusal_label(&refusal.state, &expected)])
				.inc();
			// Member repair waits for this forget to end; a member missing for another
			// reason may be reloaded now.
			super::member_repair::absent(state, &key, &worker, fx);
			return;
		}
		Ok(_) | Err(_) => {
			super::member_repair::absent(state, &key, &worker, fx);
			return;
		}
	};
	let removed = response.state.status != VolumeLogReplicaStatus::Deleted
		&& response.state.appended == expected
		&& response.state.cold == expected;
	if !removed {
		super::member_repair::absent(state, &key, &worker, fx);
		return;
	}
	crate::metrics::TABLET_UNLOAD_FORGETS
		.with_label_values(&["late"])
		.inc();
	let incarnation = response.state.replica_incarnation;
	let matches = state
		.loaded_volumes
		.get(&key)
		.and_then(|volume| volume.members.get(&worker))
		.is_some_and(|member| member.replica_incarnation == incarnation);
	if matches {
		super::member_removed(state, &key, &worker, Some("late_forget"), fx);
	} else {
		super::try_release_empty_volume(state, &key, "late_forget", fx);
	}
	super::lifecycle::member_lost(state, &key, &worker, incarnation, fx);
	super::member_repair::absent(state, &key, &worker, fx);
}

/// The metric label of a conditional forget the replica refused: `claim_changed` when the
/// replica still sat at the expected position, so only a newer claim kept it, otherwise
/// `mismatch` for a replica that moved past that position.
fn refusal_label(replica: &VolumeLogReplicaState, expected: &VolumeLogPosition) -> &'static str {
	if replica.appended == *expected && replica.cold == *expected {
		"claim_changed"
	} else {
		"mismatch"
	}
}

/// The incarnation's own live record raises the known cold floor; a Deleted one ends this close.
pub(crate) fn row(
	state: &mut MaintainerState,
	key: VolumeLogKey,
	op_id: OpId,
	result: Result<Option<FsVolumeRecord>, String>,
	fx: &mut Effects,
) {
	if !state
		.unloading
		.get(&key)
		.is_some_and(|unload| unload.row_check == RowCheck::Reading(op_id))
	{
		return;
	}
	let Ok(row) = result else {
		super::fence(state, fx);
		return;
	};
	// The lookup reads this incarnation's own record.
	if row
		.as_ref()
		.is_some_and(|row| row.volume_incarnation != key.0.volume_incarnation)
	{
		super::fence(state, fx);
		return;
	}
	// No record for a volume whose replicas start above zero: the record is lost, and this
	// unload must not write one from memory. The mark cancels the unload.
	if row.is_none() && super::filesystem::record_lost(state, &key) {
		super::filesystem::mark_record_missing(state, &key, fx);
		return;
	}
	match row {
		Some(row) => {
			if let Some(volume) = state.loaded_volumes.get_mut(&key) {
				state.filesystem.record_missing.remove(&key);
				volume.stored_row = super::StoredRow::Present(row.clone().into());
			}
			// The stored row can make an unregistered volume eligible for filesystem apply.
			super::filesystem::offer(state, &key);
			if row.status == FsVolumeStatus::Deleted {
				super::deletion::observe_loaded(state, &key);
				cancel_key(state, &key.0.volume_key, fx);
				return;
			}
			super::filesystem::stored(state, &key, &row, fx);
		}
		None => {
			if !super::maintainer_log::replay::pending_for(state, &key.0.volume_key)
				&& let Some(volume) = state.loaded_volumes.get_mut(&key)
			{
				match &volume.stored_row {
					super::StoredRow::Unknown => volume.stored_row = super::StoredRow::Absent,
					super::StoredRow::Absent
					| super::StoredRow::Present(_)
					| super::StoredRow::Lost => {}
				}
			}
		}
	}
	state
		.unloading
		.get_mut(&key)
		.expect("current unload")
		.row_check = RowCheck::Checked;
	mark(state, &key);
}

/// Retry only after backoff; intervening events cannot busy-loop an unavailable member.
pub(crate) fn retry(state: &mut MaintainerState, key: VolumeLogKey, _fx: &mut Effects) {
	if let Some(unload) = state.unloading.get_mut(&key) {
		unload.waiting.clear();
	}
}

/// Back off after joined cleanup, including success, while status observations catch up with the new claim.
pub(crate) fn recovery_finished(state: &mut MaintainerState, key: &VolumeLogKey, fx: &mut Effects) {
	if let Some(unload) = state.unloading.get_mut(key) {
		// Recovery issues its own client epoch, so earlier claim replies no longer fence it.
		unload.fence = None;
		unload.recovery_attempted = true;
		unload.recovery_backoff = true;
		fx.arm_timer_after(
			MaintainerTimer::UnloadRecoveryRetry(key.clone()),
			state.config.tuning().retry_ms,
		);
	}
}

/// Only the recovery retry alarm releases its backoff; ordinary forget retries cannot busy-loop recovery.
pub(crate) fn retry_recovery(state: &mut MaintainerState, key: VolumeLogKey) {
	if let Some(unload) = state.unloading.get_mut(&key) {
		unload.recovery_backoff = false;
	}
}

/// Idle checks visited per timer delivery. Due checks past it stay queued and the
/// timer fires again at once, so one delivery's work stays bounded.
const IDLE_CHECKS_PER_TIMER: usize = 512;

/// When each loaded volume is next checked for idle unload. Entries are check times, not
/// authority: a due check rederives the deadline from the volume's `last_activity`, which
/// only moves later, so writers of that field need no hook. Volumes are named by their
/// interned key id; an id whose volume unloaded resolves to nothing and is dropped.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) struct IdleChecks {
	pub(crate) queue: IndexedDeadlineQueue<KeyId>,
	/// The time `MaintainerTimer::IdleUnload` is armed for.
	pub(crate) armed_at: Option<u64>,
}

/// Schedules a newly loaded volume's idle check at its next due time.
pub(crate) fn track_idle(state: &mut MaintainerState, key: &VolumeLogKey) {
	let Some(volume) = state.loaded_volumes.get(key) else {
		return;
	};
	// A quarantined incarnation never unloads, so it owns no idle check.
	if super::filesystem::is_record_missing(state, key) {
		return;
	}
	let at = next_check_at(state, volume.last_activity, state.now_boot_ms);
	let id = state.volume_keys.intern(key);
	if state.idle_checks.queue.scheduled_at(&id).is_some() {
		return;
	}
	state.idle_checks.queue.schedule(id, at);
}

/// When a volume last active at `last_activity` is next checked: at its holder check while
/// that is still ahead of `now` and earlier than its idle deadline, else at the idle deadline.
/// A volume whose claim names no holder skips the holder check when it falls due.
fn next_check_at(state: &MaintainerState, last_activity: u64, now: u64) -> u64 {
	let idle_at = last_activity.saturating_add(state.config.idle_unload_after_ms);
	let holder_at = last_activity.saturating_add(state.config.tuning().holder_check_after_ms);
	if holder_at < idle_at && holder_at > now {
		holder_at
	} else {
		idle_at
	}
}

/// Runs the due idle checks. Delivery time is the clock, so a late timer cannot extend
/// activity, and each volume's current `last_activity` decides whether it is idle.
pub(crate) fn idle_due(state: &mut MaintainerState, fx: &mut Effects) {
	state.idle_checks.armed_at = None;
	if state.phase != MaintainerPhase::Serving {
		return;
	}
	let now = state.now_boot_ms;
	let due = state.idle_checks.queue.pop_due(now, IDLE_CHECKS_PER_TIMER);
	crate::metrics::record_idle_visits("idle_unload", due.len());
	// An idle minority that orphan cleanup can prove is forgotten instead of unloaded.
	let orphans_provable = super::opening::orphans_provable(state);
	let mut orphans_due = Vec::new();
	for (_, id) in due {
		let Some(key) = state.volume_keys.key(id).cloned() else {
			continue;
		};
		let Some(volume) = state.loaded_volumes.get(&key) else {
			continue;
		};
		// A quarantined incarnation neither parks nor unloads, and no check is queued again.
		if super::filesystem::is_record_missing(state, &key) {
			continue;
		}
		// A volume parked under the live process its claim names stays loaded; its holder's
		// check, not the idle rule, decides when it unloads.
		if super::holders::parked(state, &key, volume) {
			continue;
		}
		let last_activity = volume.last_activity;
		let deadline = last_activity.saturating_add(state.config.idle_unload_after_ms);
		if deadline > now {
			// A quiet volume past its holder check parks under the process its claim names,
			// which keeps it loaded while that process is live. A volume whose claim names no
			// holder waits for its idle deadline. New activity moves both checks later.
			let holder_due =
				last_activity.saturating_add(state.config.tuning().holder_check_after_ms);
			let held_by = super::holders::holder(volume);
			if holder_due <= now
				&& holder_due < deadline
				&& !state.pending.contains_key(&key.0.volume_key)
				&& !state.unloading.contains_key(&key)
			{
				match held_by {
					Some(holder) => {
						if super::holders::can_skip_minority_cold_park(state, &key, volume) {
							state.idle_checks.queue.schedule(id, deadline);
						} else {
							if super::holders::is_post_handoff_cold_minority_without_row(
								state, volume,
							) {
								crate::metrics::TABLET_LEFTOVER_KEPT
									.with_label_values(&["post_handoff_no_row"])
									.inc();
							}
							super::holders::park(state, id, &holder);
						}
					}
					None => state.idle_checks.queue.schedule(id, deadline),
				}
			} else {
				let at = next_check_at(state, last_activity, now);
				state.idle_checks.queue.schedule(id, at);
			}
			continue;
		}
		if orphans_provable && super::opening::is_orphan(state, &key, volume) {
			orphans_due.push(key);
		} else if !volume.is_deleted()
			&& !state.pending.contains_key(&key.0.volume_key)
			&& !state.unloading.contains_key(&key)
		{
			let holder_due =
				last_activity.saturating_add(state.config.tuning().holder_check_after_ms);
			if holder_due < deadline
				&& let Some(holder) = super::holders::holder(volume)
				&& !super::holders::can_skip_minority_cold_park(state, &key, volume)
				&& !volume.members.values().any(|replica| replica.lost_entries)
			{
				if super::holders::is_post_handoff_cold_minority_without_row(state, volume) {
					crate::metrics::TABLET_LEFTOVER_KEPT
						.with_label_values(&["post_handoff_no_row"])
						.inc();
				}
				super::holders::park(state, id, &holder);
			} else {
				begin(state, key.clone(), UnloadReason::Idle);
			}
		}
		// No recheck is queued. An unload removes the volume, and a cancelled unload or a
		// finished open schedules the next check from the volume's activity.
	}
	if !orphans_due.is_empty() {
		super::opening::collect_orphans(
			state,
			"idle",
			super::opening::OrphanScan::Volumes(orphans_due),
			fx,
		);
	}
}

/// Keeps `MaintainerTimer::IdleUnload` armed at the head of the idle check queue.
pub(crate) fn arm_idle(state: &mut MaintainerState, fx: &mut Effects) {
	let next_at = state.idle_checks.queue.next_at();
	super::arm_queue_head(
		&mut state.idle_checks.armed_at,
		next_at,
		&state.phase,
		state.now_boot_ms,
		MaintainerTimer::IdleUnload,
		fx,
	);
}

/// Every queued idle check belongs to a loaded volume.
pub(crate) fn validate(state: &MaintainerState) -> anyhow::Result<()> {
	state.idle_checks.queue.debug_validate()?;
	for (_, id) in state.idle_checks.queue.iter() {
		anyhow::ensure!(
			state
				.volume_keys
				.key(*id)
				.is_some_and(|key| state.loaded_volumes.contains_key(key)),
			"idle check queued for a volume that is not loaded"
		);
	}
	Ok(())
}

/// Recheck an idle or holder-gone decision at dispatch, after any queued open or read.
pub(crate) fn ready(state: &mut MaintainerState, key: &VolumeLogKey, fx: &mut Effects) -> bool {
	let reason = state.unloading.get(key).map(|unload| unload.reason.clone());
	match reason {
		Some(UnloadReason::Idle) => {
			if state
				.loaded_volumes
				.get(key)
				.is_none_or(|v| !v.idle(state.now_boot_ms, state.config.idle_unload_after_ms))
			{
				cancel(state, key, fx);
				return false;
			}
			true
		}
		Some(UnloadReason::Quiet { quiet_ms }) => {
			if state
				.loaded_volumes
				.get(key)
				.is_none_or(|v| !v.idle(state.now_boot_ms, quiet_ms))
			{
				cancel(state, key, fx);
				return false;
			}
			true
		}
		Some(UnloadReason::HolderGone {
			holder,
			quiet_since,
		}) => super::holders::ready(state, key, &holder, quiet_since, fx),
		Some(UnloadReason::JointMinority) => {
			if !matches!(state.tablet.replica_set.phase, TabletPhase::Joint(_)) {
				cancel(state, key, fx);
				return false;
			}
			true
		}
		Some(UnloadReason::Requested | UnloadReason::Released { .. }) | None => true,
	}
}

/// Which unloading volumes the next `drive` evaluates. The drive runs after every event
/// but visits only these, so its cost per event does not grow with the number of
/// unloading volumes. Every change that can let an unload advance marks its volume: an
/// operation of that volume key finishing, an event naming the key, a new unload, and the
/// end of a shared limit for the volumes waiting on it. The debug oracle checks that no
/// change is missed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub(crate) struct UnloadDrive {
	pub dirty: BTreeSet<VolumeLogKey>,
	/// Volumes that stopped at the full forget window; a finished forget marks them.
	pub window_waiting: BTreeSet<VolumeLogKey>,
	/// Volumes whose recovery waited for a repair slot; a finished recovery marks them.
	pub repair_waiting: BTreeSet<VolumeLogKey>,
}

/// What an event or a finished operation may have changed for unloading volumes.
pub(crate) enum UnloadScope {
	None,
	/// Every incarnation of these volume keys.
	Keys(Vec<depot_types::VolumeKey>),
	/// Membership or discovery changed for every volume.
	All,
}

/// Marks an unloading volume for the next `drive`.
pub(crate) fn mark(state: &mut MaintainerState, key: &VolumeLogKey) {
	if state.unloading.contains_key(key) {
		state.unload_drive.dirty.insert(key.clone());
	}
}

/// Marks the unloading volumes `scope` covers, and offers again the lazy fork waiters parked
/// for work on its keys.
pub(crate) fn mark_scope(state: &mut MaintainerState, scope: UnloadScope) {
	match scope {
		UnloadScope::None => {}
		UnloadScope::Keys(volume_keys) => {
			// Work on these keys may have ended, so opens parked behind it are offered again.
			super::lazy_fork_waiters::keys_marked(state, &volume_keys);
			for volume_key in volume_keys {
				super::deletion::mark_volume_key(state, &volume_key);
				mark_incarnations(state, &volume_key);
			}
		}
		UnloadScope::All => {
			super::lazy_fork_waiters::all_marked(state);
			mark_all(state);
			super::deletion::mark_all(state);
		}
	}
}

pub(super) fn mark_incarnations(state: &mut MaintainerState, volume_key: &depot_types::VolumeKey) {
	state.unload_drive.dirty.extend(
		state
			.unloading
			.range(super::incarnations(volume_key))
			.map(|(key, _)| key.clone()),
	);
}

/// Marks every unloading volume, for rare changes that affect all of them and for the
/// debug oracle's full pass.
pub(crate) fn mark_all(state: &mut MaintainerState) {
	let keys = state.unloading.keys().cloned().collect::<Vec<_>>();
	state.unload_drive.dirty.extend(keys);
}

/// A finished operation may free the forget window, a repair slot, or anything its own
/// volume keys wait on.
pub(crate) fn operation_finished(state: &mut MaintainerState, operation: &Operation) {
	match operation {
		Operation::ForgetVolumes { .. }
		| Operation::ForgetOrphan { .. }
		| Operation::Load {
			step: ReplicaOpenStep::UnloadClaim(_),
			..
		} => {
			let waiting = std::mem::take(&mut state.unload_drive.window_waiting);
			state.unload_drive.dirty.extend(waiting);
		}
		Operation::RecoverVolume { .. } => {
			let waiting = std::mem::take(&mut state.unload_drive.repair_waiting);
			state.unload_drive.dirty.extend(waiting);
		}
		// Drain claims share the replica delete window.
		Operation::DeleteReplica { .. } | Operation::DrainClaim { .. } => {
			super::deletion::replica_delete_finished(state)
		}
		// A removed record waits for the next ordinary pass, so a finished pass may let
		// every deletion advance.
		Operation::WriteToCold { .. }
		| Operation::FilesystemFlush { .. }
		| Operation::PendingWork { .. }
		| Operation::SweepPending { .. } => {
			super::deletion::mark_all(state);
		}
		Operation::MaterializeStore { .. }
		| Operation::MaterializePeer { .. }
		| Operation::ForkCleanupStore { .. }
		| Operation::ForkCleanupPeer { .. }
		| Operation::ForkStore { .. }
		| Operation::ForkPeer { .. }
		| Operation::GroupRead { .. }
		| Operation::ForkPinPass { .. }
		| Operation::ForkReference { .. }
		| Operation::Checkpoint { .. }
		| Operation::FilesystemQuery { .. }
		| Operation::FilesystemLoad { .. }
		| Operation::FilesystemRead { .. }
		| Operation::FilesystemApply { .. }
		| Operation::PromotionList { .. }
		| Operation::CatchUp { .. }
		| Operation::ReadDeleteRow { .. }
		| Operation::SweepDeleted { .. }
		| Operation::PrepareSplit { .. }
		| Operation::ReportCatchUp { .. }
		| Operation::ReportSplit
		| Operation::DeleteRetired { .. }
		| Operation::ReportRetired { .. }
		| Operation::ForgetRetiredLog { .. }
		| Operation::ReportParentLogImported
		| Operation::ReportVersionMarks { .. }
		| Operation::ReadUnloadRow { .. }
		| Operation::Trim { .. }
		| Operation::TrimBatch { .. }
		| Operation::Poll { .. }
		| Operation::OpenCold
		| Operation::List { .. }
		| Operation::ReadRow { .. }
		| Operation::ReadOpenKeys { .. }
		| Operation::Repair(_)
		| Operation::Load { .. }
		| Operation::MaintainerLog { .. }
		| Operation::ReplayOp { .. }
		| Operation::Alarm(_) => {}
	}
	let scope = operation_scope(operation);
	mark_scope(state, scope);
}

/// The volume keys an event names directly. Operation responses are covered when the
/// operation finishes, and a new unload marks itself.
pub(crate) fn event_scope(
	body: &rivet_state_machine_ephemeral::RuntimeEvent<
		crate::tablet_maintainer_machine::event::MaintainerEvent,
		MaintainerTimer,
	>,
) -> UnloadScope {
	use crate::tablet_maintainer_machine::event::MaintainerEvent as Input;
	use rivet_state_machine_ephemeral::RuntimeEvent;
	match body {
		RuntimeEvent::Input(Input::DeleteVolumeRequest { volume_log_key, .. }) => {
			log_key(volume_log_key)
		}
		RuntimeEvent::Input(Input::ReplicaStatusNotices { notices, .. }) => UnloadScope::Keys(
			notices
				.iter()
				.map(|notice| notice.volume_log_key.0.volume_key.clone())
				.collect(),
		),
		RuntimeEvent::Input(Input::FilesystemLoadRequest { key })
		| RuntimeEvent::Input(Input::FilesystemCommittedRequest { key, .. }) => log_key(key),
		RuntimeEvent::Input(Input::OpenVolumeRequest(_)) => UnloadScope::None,
		RuntimeEvent::Input(Input::AssignmentUpdated { .. }) => UnloadScope::All,
		RuntimeEvent::Input(Input::SampleDeletions)
		| RuntimeEvent::Input(Input::StopReadinessRequest { .. })
		| RuntimeEvent::Input(Input::ReplicaReadinessRequest { .. })
		| RuntimeEvent::Input(Input::ManifestObserved { .. })
		| RuntimeEvent::Input(Input::HandoffReadinessRequest { .. })
		| RuntimeEvent::Input(Input::MaterializeResponse { .. })
		| RuntimeEvent::Input(Input::ForkCleanupResponse { .. })
		| RuntimeEvent::Input(Input::ForkRequest { .. })
		| RuntimeEvent::Input(Input::ForkStoreResponse { .. })
		| RuntimeEvent::Input(Input::ForkPeerResponse { .. })
		| RuntimeEvent::Input(Input::GroupReadResponse { .. })
		| RuntimeEvent::Input(Input::GroupEvents { .. })
		| RuntimeEvent::Input(Input::ForkReferenceRequest { .. })
		| RuntimeEvent::Input(Input::ForkReferenceResponse { .. })
		| RuntimeEvent::Input(Input::PendingWorkResponse { .. })
		| RuntimeEvent::Input(Input::SweepPendingResponse { .. })
		| RuntimeEvent::Input(Input::ForkPinPassResponse { .. })
		| RuntimeEvent::Input(Input::CheckpointRequest { .. })
		| RuntimeEvent::Input(Input::CheckpointResponse { .. })
		| RuntimeEvent::Input(Input::FilesystemQueryRequest { .. })
		| RuntimeEvent::Input(Input::FilesystemQueryResponse { .. })
		| RuntimeEvent::Input(Input::FilesystemLoadResponse { .. })
		| RuntimeEvent::Input(Input::FilesystemApplyResponse { .. })
		| RuntimeEvent::Input(Input::FilesystemFlushStaged { .. })
		| RuntimeEvent::Input(Input::FilesystemFlushResponse { .. })
		| RuntimeEvent::Input(Input::MemtableBudget { .. })
		| RuntimeEvent::Input(Input::KvCommandRequest { .. })
		| RuntimeEvent::Input(Input::ReportCatchUpResponse { .. })
		| RuntimeEvent::Input(Input::RetiredTabletsUpdated { .. })
		| RuntimeEvent::Input(Input::DeleteRetiredResponse { .. })
		| RuntimeEvent::Input(Input::ReportRetiredResponse { .. })
		| RuntimeEvent::Input(Input::ReportParentLogImportedResponse { .. })
		| RuntimeEvent::Timer(MaintainerTimer::ParentLogReportRetry)
		| RuntimeEvent::Input(Input::ReportVersionMarksResponse { .. })
		| RuntimeEvent::Input(Input::VersionMarkWanted { .. })
		| RuntimeEvent::Input(Input::OperatorTierRequest { .. })
		| RuntimeEvent::Input(Input::OperatorUnloadRequest { .. })
		| RuntimeEvent::Input(Input::SweepDeletedResponse { .. })
		| RuntimeEvent::Input(Input::PrepareSplitResponse { .. })
		| RuntimeEvent::Input(Input::ReportSplitResponse { .. })
		| RuntimeEvent::Input(Input::HolderGone { .. })
		| RuntimeEvent::Input(Input::HolderWatchRefused { .. })
		| RuntimeEvent::Input(Input::RecoverVolumeResponse { .. })
		| RuntimeEvent::Input(Input::CloseVolumeRequest { .. })
		| RuntimeEvent::Input(Input::ColdClosed { .. })
		| RuntimeEvent::Input(Input::WriteToColdResponse { .. })
		| RuntimeEvent::Input(Input::AlarmResponse { .. })
		| RuntimeEvent::Input(Input::AlarmIndexReadyResponse { .. })
		| RuntimeEvent::Input(Input::AlarmBootstrapProgress { .. })
		| RuntimeEvent::Input(Input::FilesystemAlarmApplyResponse { .. })
		| RuntimeEvent::Input(Input::OpenColdResponse { .. })
		| RuntimeEvent::Input(Input::ReplicaResponse { .. })
		| RuntimeEvent::Input(Input::ReadRowResponse { .. })
		| RuntimeEvent::Input(Input::ReadOpenKeysResponse { .. })
		| RuntimeEvent::Input(Input::Repair(_))
		| RuntimeEvent::Input(Input::Drain)
		| RuntimeEvent::Input(Input::Fence)
		| RuntimeEvent::Input(Input::MaintainerOpResponse { .. }) => UnloadScope::None,
		RuntimeEvent::Timer(MaintainerTimer::CreationExpired(key))
		| RuntimeEvent::Timer(MaintainerTimer::UnloadRetry(key))
		| RuntimeEvent::Timer(MaintainerTimer::CloseNotices(key))
		| RuntimeEvent::Timer(MaintainerTimer::UnloadRecoveryRetry(key))
		| RuntimeEvent::Timer(MaintainerTimer::TrimRetry(key, _))
		| RuntimeEvent::Timer(MaintainerTimer::FilesystemDue(key))
		| RuntimeEvent::Timer(MaintainerTimer::FilesystemRetry(key))
		| RuntimeEvent::Timer(MaintainerTimer::DeleteRequest(key))
		| RuntimeEvent::Timer(MaintainerTimer::DeleteRetry(key)) => log_key(key),
		RuntimeEvent::Timer(MaintainerTimer::ForkRetry(volume_key)) => {
			UnloadScope::Keys(vec![volume_key.clone()])
		}
		RuntimeEvent::Timer(MaintainerTimer::Alarms)
		| RuntimeEvent::Timer(MaintainerTimer::IdleUnload)
		| RuntimeEvent::Timer(MaintainerTimer::HolderWatchRetry)
		| RuntimeEvent::Timer(MaintainerTimer::OpenRead(_))
		| RuntimeEvent::Timer(MaintainerTimer::PendingWorkTick)
		| RuntimeEvent::Timer(MaintainerTimer::HeldSweepRetry)
		| RuntimeEvent::Timer(MaintainerTimer::ForkCleanupDue)
		| RuntimeEvent::Timer(MaintainerTimer::MaterializeRetry(_))
		| RuntimeEvent::Timer(MaintainerTimer::RetentionDue)
		| RuntimeEvent::Timer(MaintainerTimer::FilesystemFlushBatch)
		| RuntimeEvent::Timer(MaintainerTimer::CatchUp)
		| RuntimeEvent::Timer(MaintainerTimer::SplitRetry)
		| RuntimeEvent::Timer(MaintainerTimer::OrphanSweep)
		| RuntimeEvent::Timer(MaintainerTimer::WriteToCold)
		| RuntimeEvent::Timer(MaintainerTimer::ColdBatch)
		| RuntimeEvent::Timer(MaintainerTimer::Poll)
		| RuntimeEvent::Timer(MaintainerTimer::ForkRequest(_))
		| RuntimeEvent::Timer(MaintainerTimer::GroupReadRetry(_))
		| RuntimeEvent::Timer(MaintainerTimer::CheckpointRequest(_))
		| RuntimeEvent::Timer(MaintainerTimer::ForkReferenceRequest(_))
		| RuntimeEvent::Timer(MaintainerTimer::OpenRequest(_))
		| RuntimeEvent::Timer(MaintainerTimer::RepairWait(_))
		| RuntimeEvent::Timer(MaintainerTimer::RetiredRetry(_))
		| RuntimeEvent::Timer(MaintainerTimer::VersionMarksRetry)
		| RuntimeEvent::Timer(MaintainerTimer::ReadRequest(_))
		| RuntimeEvent::Timer(MaintainerTimer::Operation(_))
		| RuntimeEvent::Timer(MaintainerTimer::ListRetry(_))
		| RuntimeEvent::Timer(MaintainerTimer::MemberRepairRetry(..))
		| RuntimeEvent::Timer(MaintainerTimer::ColdVoterRepair)
		| RuntimeEvent::Timer(MaintainerTimer::PromotionRetry(_))
		| RuntimeEvent::Timer(MaintainerTimer::MaintainerLogDue)
		| RuntimeEvent::Timer(MaintainerTimer::MemtableBudgetShed)
		| RuntimeEvent::Timer(MaintainerTimer::InexpressibleHoldDeadline)
		| RuntimeEvent::Timer(MaintainerTimer::MaintainerLogRetry(_)) => UnloadScope::None,
	}
}

fn log_key(key: &VolumeLogKey) -> UnloadScope {
	UnloadScope::Keys(vec![key.0.volume_key.clone()])
}

/// The volume keys whose unload an operation's completion may affect.
fn operation_scope(operation: &Operation) -> UnloadScope {
	match operation {
		Operation::Trim { key, .. }
		| Operation::RecoverVolume { key, .. }
		| Operation::CatchUp { key, .. }
		| Operation::DeleteReplica { key, .. }
		| Operation::DrainClaim { key, .. }
		| Operation::SweepDeleted { key, .. }
		| Operation::ReadUnloadRow { key }
		| Operation::ReadDeleteRow { key }
		| Operation::FilesystemRead { key, .. }
		| Operation::FilesystemApply { key, .. }
		| Operation::FilesystemLoad { key, .. }
		| Operation::Load { key, .. }
		| Operation::ForgetOrphan { key, .. } => log_key(key),
		Operation::ReadRow { volume_key } | Operation::ReadOpenKeys { volume_key, .. } => {
			UnloadScope::Keys(vec![volume_key.clone()])
		}
		Operation::Repair(_) => UnloadScope::None,
		Operation::FilesystemQuery { volume_key, .. } => match volume_key {
			Some(volume_key) => UnloadScope::Keys(vec![volume_key.clone()]),
			None => UnloadScope::None,
		},
		Operation::Poll { keys, .. } => {
			UnloadScope::Keys(keys.iter().map(|key| key.0.volume_key.clone()).collect())
		}
		Operation::TrimBatch { trims, .. } => UnloadScope::Keys(
			trims
				.iter()
				.map(|(key, _)| key.0.volume_key.clone())
				.collect(),
		),
		Operation::ForgetVolumes { volumes, .. } => UnloadScope::Keys(
			volumes
				.iter()
				.map(|(key, _)| key.0.volume_key.clone())
				.collect(),
		),
		Operation::WriteToCold { rows, .. } => {
			UnloadScope::Keys(rows.keys().map(|key| key.0.volume_key.clone()).collect())
		}
		Operation::FilesystemFlush { records, .. } => {
			UnloadScope::Keys(records.iter().map(|record| record.volume_key()).collect())
		}
		Operation::List { .. }
		| Operation::PromotionList { .. }
		| Operation::OpenCold
		| Operation::PrepareSplit { .. } => UnloadScope::All,
		Operation::MaterializeStore { .. }
		| Operation::MaterializePeer { .. }
		| Operation::ForkCleanupStore { .. }
		| Operation::ForkCleanupPeer { .. }
		| Operation::ForkStore { .. }
		| Operation::ForkPeer { .. }
		| Operation::GroupRead { .. }
		| Operation::ForkReference { .. }
		| Operation::PendingWork { .. }
		| Operation::SweepPending { .. }
		| Operation::ForkPinPass { .. }
		| Operation::Checkpoint { .. }
		| Operation::ReportCatchUp { .. }
		| Operation::ReportSplit
		| Operation::DeleteRetired { .. }
		| Operation::ReportRetired { .. }
		| Operation::ForgetRetiredLog { .. }
		| Operation::ReportParentLogImported
		| Operation::Alarm(_)
		| Operation::ReportVersionMarks { .. }
		| Operation::MaintainerLog { .. } => UnloadScope::None,
		Operation::ReplayOp { volume_key, .. } => match volume_key {
			Some(volume_key) => UnloadScope::Keys(vec![volume_key.clone()]),
			None => UnloadScope::None,
		},
	}
}

fn member_listed(state: &MaintainerState, worker: &WorkerId) -> bool {
	if matches!(state.tablet.replica_set.phase, TabletPhase::Joint(_)) {
		super::promotion::member_observed(state, worker.as_bytes())
	} else {
		state.listed.contains(worker)
	}
}

fn needs_fence(state: &MaintainerState, key: &VolumeLogKey) -> bool {
	let unload = &state.unloading[key];
	// The assignment lists one disk per current or incoming member, so this also
	// counts a joiner during expansion from a single voter.
	unload.fence.is_some()
		|| (state.tablet.replica_set.disks.len() > 1
			&& (unload.requested_client.is_some()
				|| unload.recovery_attempted
				|| matches!(
					unload.reason,
					UnloadReason::Released { .. } | UnloadReason::JointMinority
				) || (matches!(state.tablet.replica_set.phase, TabletPhase::Joint(_))
				&& joint_cold_unload_allowed(state, key))
				|| state.loaded_volumes[key]
					.members
					.values()
					.any(|member| member.claimed_client.is_some())))
}

/// During `Learning`, only current voters can commit writes; the non-voting learner cannot
/// commit on its own. When every member (current voters and learner) is listed, no catch-up
/// copy is in flight, and the volume is already durable at cold with no hot suffix or lost
/// entries, fencing every listed member and conditionally forgetting it is safe and avoids
/// starving idle unloads across a long `Learning` phase. An intact old quorum must be available
/// to certify the fence before any forget starts, so partial cleanup can yield to Joint.
fn learning_cold_unload_eligible(state: &MaintainerState, key: &VolumeLogKey) -> bool {
	if !matches!(state.tablet.replica_set.phase, TabletPhase::Learning(_)) {
		return false;
	}
	let Some(unload) = state.unloading.get(key) else {
		return false;
	};
	let Some(volume) = state.loaded_volumes.get(key) else {
		return false;
	};
	let certified = learning_fence_for_assignment(state, unload).is_some();
	if (!certified
		&& !super::membership::quorum(&state.tablet.replica_set, |worker| {
			unload.remaining.contains(worker)
				&& volume.members.get(worker).is_some_and(|member| {
					member.status == VolumeLogReplicaStatus::InSync && !member.lost_entries
				})
		})) || super::catch_up::holds_key(state, &key.0.volume_key)
		|| (!certified && !all_members_listed(state))
		|| volume.is_deleted()
		|| volume.creation.is_some()
		|| volume.unacknowledged_cold_open.is_some()
		|| volume.abandoned_create
		|| volume
			.members
			.values()
			.any(|r| r.lost_entries || r.status == VolumeLogReplicaStatus::Deleted)
	{
		return false;
	}
	match &volume.stored_row {
		super::StoredRow::Present(row) => {
			row.status == FsVolumeStatus::Live
				&& row.volume_incarnation == key.0.volume_incarnation
				&& super::filesystem::known_committed(state, key) <= row.cold.volume_seq
				&& volume.members.values().all(|r| {
					r.appended == row.cold
						&& r.cold == row.cold
						&& r.known_committed_volume_seq <= row.cold.volume_seq
				})
		}
		// Allow the initial `ReadUnloadRow` lookup to establish the durable cold floor before
		// deciding whether a cold-looking volume can fence and forget during `Learning`.
		super::StoredRow::Unknown => {
			unload.row_check != RowCheck::Checked
				&& !volume.members.is_empty()
				&& volume.members.values().all(|r| r.appended == r.cold)
		}
		super::StoredRow::Absent | super::StoredRow::Lost => false,
	}
}

/// A delayed observation with an older claim cannot describe the current state of
/// a replica whose exact incarnation acknowledged this Learning unload fence.
pub(super) fn superseded_by_learning_fence(
	state: &MaintainerState,
	key: &VolumeLogKey,
	worker: &WorkerId,
	observed: &VolumeLogReplicaState,
) -> bool {
	let Some(unload) = state.unloading.get(key) else {
		return false;
	};
	let Some(fence) = unload.fence.as_ref() else {
		return false;
	};
	observed.status != VolumeLogReplicaStatus::Deleted
		&& !observed.lost_entries
		&& fence.learning_cold.as_ref().is_some_and(|proof| {
			(proof.replica_set_version <= fence.replica_set_version
				|| learning_fence_for_assignment(state, unload).is_some())
				&& proof.replica_incarnations.get(worker) == Some(&observed.replica_incarnation)
		}) && observed
		.claimed_client
		.as_ref()
		.is_none_or(|claim| claim.client_epoch < fence.client.client_epoch)
}

fn learning_fence_for_assignment<'a>(
	state: &MaintainerState,
	unload: &'a Unloading,
) -> Option<&'a LearningColdFence> {
	let fence = unload.fence.as_ref()?;
	let proof = fence.learning_cold.as_ref()?;
	let set = &state.tablet.replica_set;
	let (next, version) = match &set.phase {
		TabletPhase::Stable => return None,
		TabletPhase::Learning(phase) => (&phase.next, proof.replica_set_version),
		TabletPhase::Joint(phase) => (&phase.next, proof.replica_set_version.checked_add(1)?),
	};
	// A Stable proof can resume cleanup during expansion. A shrink or replacement
	// can need minority cleanup while a leaving voter is unavailable.
	(version == set.tablet_replica_set_version
		&& (proof.replica_set_version <= fence.replica_set_version
			|| next.len() > set.members.len()))
	.then_some(proof)
}

/// A Learning unload can cover the next Joint membership proof once it has fenced an
/// intact old quorum at the durable row. The same voters bound old-only commits and
/// still participate in every Joint commit. The remaining cleanup resumes in Stable.
pub(super) fn fenced_learning_cold<'a>(
	state: &'a MaintainerState,
	key: &VolumeLogKey,
) -> Option<&'a VolumeLogPosition> {
	if !matches!(state.tablet.replica_set.phase, TabletPhase::Joint(_)) {
		return None;
	}
	let unload = state.unloading.get(key)?;
	let fence = unload.fence.as_ref()?;
	let proof = learning_fence_for_assignment(state, unload)?;
	let cold = &proof.cold;
	let volume = state.loaded_volumes.get(key)?;
	let row = volume.stored_row.as_record()?;
	let frontier = super::promotion::frontier_position(state, key);
	let committed = super::filesystem::committed_prefix(state, key);
	(row.status == FsVolumeStatus::Live
		&& row.volume_incarnation == key.0.volume_incarnation
		&& row.cold == *cold
		&& frontier.volume_seq <= cold.volume_seq
		&& frontier.client_epoch <= cold.client_epoch
		&& !volume.is_deleted()
		&& super::claim_epochs::get(state, key)
			.open
			.is_none_or(|epoch| epoch <= fence.client.client_epoch)
		&& committed.volume_seq <= cold.volume_seq
		&& committed.client_epoch <= cold.client_epoch
		&& volume.members.values().all(|member| {
			member.claimed_client.as_ref() == Some(&fence.client)
				&& member.status != VolumeLogReplicaStatus::Deleted
				&& !member.lost_entries
				&& member.appended == *cold
				&& member.cold == *cold
				&& member.known_committed_volume_seq <= cold.volume_seq
		}))
	.then_some(cold)
}

fn all_members_listed(state: &MaintainerState) -> bool {
	state
		.members()
		.iter()
		.all(|worker| state.listed.contains(worker))
}

/// Only a durable row covering every remembered commit and observed replica can replace
/// a Joint minority's replicas. The commit proof survives loss of its last observation.
pub(super) fn joint_cold_row_covers(
	state: &MaintainerState,
	key: &VolumeLogKey,
	volume: &LoadedVolume,
	row: &FsVolumeRecord,
) -> bool {
	row.status == FsVolumeStatus::Live
		&& row.volume_incarnation == key.0.volume_incarnation
		&& super::promotion::cold_covers_retained_prefix(state, key, &row.cold)
		&& volume.members.values().all(|replica| {
			replica.status != VolumeLogReplicaStatus::Deleted
				&& !replica.lost_entries
				&& replica.appended.volume_seq <= row.cold.volume_seq
				&& replica.appended.client_epoch <= row.cold.client_epoch
				&& replica.known_committed_volume_seq <= row.cold.volume_seq
				&& replica.cold.volume_seq <= row.cold.volume_seq
				&& (replica.cold.volume_seq < row.cold.volume_seq || replica.cold == row.cold)
		})
}

/// During `Joint`, once `promotion::all_members_observed` proves every member in `members ∪ next`
/// answered a post-Joint-fence listing on its admitted disk, a volume that lacks a dual voter
/// presence quorum (`!membership::quorum`) and is completely covered by a durable `Live` cold row
/// cannot be repaired or matched without unloading. Fencing every listed member and issuing
/// conditional `ForgetVolumesRequest(expected_appended = row.cold)` unblocks `Joint` without
/// racing healthy dual-quorum serving volumes.
fn joint_cold_unload_allowed(state: &MaintainerState, key: &VolumeLogKey) -> bool {
	if !matches!(state.tablet.replica_set.phase, TabletPhase::Joint(_))
		|| !super::promotion::all_members_observed(state)
	{
		return false;
	}
	let Some(unload) = state.unloading.get(key) else {
		return false;
	};
	let Some(volume) = state.loaded_volumes.get(key) else {
		return false;
	};
	if super::membership::quorum(&state.tablet.replica_set, |w| {
		volume.members.contains_key(w)
	}) || super::catch_up::holds_key(state, &key.0.volume_key)
		|| volume.is_deleted()
		|| volume.creation.is_some()
		|| volume.unacknowledged_cold_open.is_some()
		|| volume.abandoned_create
		|| state.deleting.contains_key(key)
		|| state.deletion_candidates.contains(key)
		|| super::filesystem::is_record_missing(state, key)
		|| volume
			.members
			.values()
			.any(|r| r.lost_entries || r.status == VolumeLogReplicaStatus::Deleted)
	{
		return false;
	}
	match &volume.stored_row {
		super::StoredRow::Present(row) => joint_cold_row_covers(state, key, volume, row),
		super::StoredRow::Unknown => {
			unload.row_check != RowCheck::Checked
				&& !volume.members.is_empty()
				&& volume.members.values().all(|r| r.appended == r.cold)
		}
		super::StoredRow::Absent | super::StoredRow::Lost => false,
	}
}

fn waits_for_membership(state: &MaintainerState, key: &VolumeLogKey) -> bool {
	state.tablet.replica_set.phase != TabletPhase::Stable
		&& needs_fence(state, key)
		&& closed_through(state, key).is_none()
		&& fenced_learning_cold(state, key).is_none()
		&& !learning_cold_unload_eligible(state, key)
		&& !joint_cold_unload_allowed(state, key)
}

// Learning keeps Stable's voting set, so its in-flight conditional forgets can
// still supply the close quorum. Keep new replica work off the key until they answer.
fn finishing_stable_forgets(
	state: &MaintainerState,
	key: &VolumeLogKey,
	unload: &Unloading,
) -> bool {
	matches!(state.tablet.replica_set.phase, TabletPhase::Learning(_))
		&& unload.fence.as_ref().is_some_and(|fence| {
			fence.replica_set_version.checked_add(1)
				== Some(state.tablet.replica_set.tablet_replica_set_version)
		}) && forgetting(state, key)
}

/// A deferred close retains its intent but lets membership copy and repair its replicas
/// once the previous Stable phase's forgets have answered.
pub(super) fn blocks_replica_repair(state: &MaintainerState, key: &VolumeLogKey) -> bool {
	state.unloading.get(key).is_some_and(|unload| {
		finishing_stable_forgets(state, key, unload)
			|| !released(state, key)
			|| !waits_for_membership(state, key)
	})
}

/// Any close can leave writes in flight, including an explicit close after a failed drain.
/// Keep the voting replicas until each member installs a newer claim or confirms absence.
fn fence_before_forget(
	state: &mut MaintainerState,
	key: &VolumeLogKey,
	cold: &VolumeLogPosition,
	queued_forgets: usize,
	fx: &mut Effects,
) -> bool {
	if !needs_fence(state, key) {
		return true;
	}
	// Learner rediscovery pauses new forgets but leaves an already-certified
	// Learning unload intact so its fence can still cover the Joint transition.
	let may_forget = match state.tablet.replica_set.phase {
		TabletPhase::Stable => true,
		TabletPhase::Learning(_) => {
			learning_cold_unload_eligible(state, key) && all_members_listed(state)
		}
		TabletPhase::Joint(_) => {
			// A certified Learning close yields its proof to Joint and resumes in Stable.
			fenced_learning_cold(state, key).is_none() && joint_cold_unload_allowed(state, key)
		}
	};
	if !may_forget {
		return false;
	}
	let unload = &state.unloading[key];
	let volume = &state.loaded_volumes[key];
	let version = state.tablet.replica_set.tablet_replica_set_version;
	let counts = state.operations.index().counts;
	let used = (counts.forget_volume + counts.forget_orphan) as usize + queued_forgets;
	let slots = (state.config.tuning().max_forgets_in_flight as usize).saturating_sub(used);
	if unload
		.fence
		.as_ref()
		.is_none_or(|fence| fence.replica_set_version != version)
	{
		if slots == 0 {
			state.unload_drive.window_waiting.insert(key.clone());
			return false;
		}
		if unload.fence.is_none() && !unload.recovery_attempted {
			if !ready(state, key, fx) {
				return false;
			}
		} else if let UnloadReason::HolderGone { holder, .. } = &unload.reason
			&& super::holders::holder(volume).is_some_and(|current| current != *holder)
		{
			// A previous fencing claim may have cleared the old holder.
			cancel(state, key, fx);
			return false;
		}
		let keep_cold_fence = matches!(state.tablet.replica_set.phase, TabletPhase::Learning(_))
			&& learning_fence_for_assignment(state, &state.unloading[key]).is_some();
		let members = state.members();
		let unload = state.unloading.get_mut(key).unwrap();
		if let Some(fence) = &mut unload.fence {
			// The new assignment may have loaded a member we previously found absent.
			fence.replica_set_version = version;
			if !keep_cold_fence {
				fence.learning_cold = None;
			}
			unload.remaining.extend(
				members
					.into_iter()
					.filter(|worker| !unload.confirmed.contains(worker)),
			);
		} else {
			let Some(client) = super::drain::fencing_client(
				state,
				key,
				cold.client_epoch,
				key.0.volume_incarnation,
			) else {
				return false;
			};
			state.unloading.get_mut(key).unwrap().fence = Some(UnloadFence {
				client,
				replica_set_version: version,
				learning_cold: None,
			});
		}
	}

	let unload = &state.unloading[key];
	let fence = unload.fence.as_ref().unwrap();
	let client = fence.client.clone();
	let volume = &state.loaded_volumes[key];
	let mut workers = unload
		.remaining
		.iter()
		.filter(|worker| {
			volume
				.members
				.get(worker)
				.and_then(|replica| replica.claimed_client.as_ref())
				!= Some(&client)
		})
		.cloned()
		.collect::<Vec<_>>();
	if workers.is_empty() {
		if fence.learning_cold.is_none() {
			// Positive fence observations survive relisting on unchanged disks.
			// In Learning, new forgets still wait for the current member lists.
			let learning_version = match state.tablet.replica_set.phase {
				TabletPhase::Learning(_) => Some(version),
				TabletPhase::Stable
					if super::membership::quorum(&state.tablet.replica_set, |worker| {
						volume.members.get(worker).is_some_and(|member| {
							member.status == VolumeLogReplicaStatus::InSync
								&& !member.lost_entries && member.claimed_client.as_ref()
								== Some(&client) && member.appended == *cold
								&& member.cold == *cold && member.known_committed_volume_seq
								<= cold.volume_seq
						})
					}) =>
				{
					version.checked_add(1)
				}
				_ => None,
			};
			if let Some(replica_set_version) = learning_version {
				let replica_incarnations = volume
					.members
					.iter()
					.filter(|(_, member)| member.claimed_client.as_ref() == Some(&client))
					.map(|(worker, member)| (worker.clone(), member.replica_incarnation))
					.collect();
				state
					.unloading
					.get_mut(key)
					.unwrap()
					.fence
					.as_mut()
					.unwrap()
					.learning_cold = Some(LearningColdFence {
					replica_set_version,
					cold: cold.clone(),
					replica_incarnations,
				});
			}
		}
		return true;
	}
	// An empty reply is authoritative only after this assignment has listed the
	// member and raised its tablet grant. A prior-grant load cannot land after it.
	workers.retain(|worker| member_listed(state, worker) && !unload.waiting.contains(worker));
	if workers.len() > slots {
		state.unload_drive.window_waiting.insert(key.clone());
	}
	for worker in workers.into_iter().take(slots) {
		send_fence(state, key, worker, &client, FenceStep::Trim, fx);
	}
	false
}

fn send_fence(
	state: &mut MaintainerState,
	key: &VolumeLogKey,
	worker: WorkerId,
	client: &ClientIdentity,
	step: FenceStep,
	fx: &mut Effects,
) {
	let replica_set_version = state.tablet.replica_set.tablet_replica_set_version;
	let request = match step {
		FenceStep::CheckAbsent => StorageWorkerRequest::ClaimRequest(wire::ClaimRequest {
			header: wire::ReplicaRequestHeader::ClientRequestHeader(wire::ClientRequestHeader {
				volume_log_key: key.0.clone(),
				client: client.clone(),
				tablet_replica_set_version: replica_set_version,
			}),
			holder: None,
		}),
		FenceStep::Trim => StorageWorkerRequest::TrimRequest(wire::TrimRequest {
			header: wire::ReplicaRequestHeader::MaintainerRequestHeader(
				wire::MaintainerRequestHeader {
					volume_log_key: key.0.clone(),
					tablet_grant: state.grant(),
				},
			),
			cold: state.loaded_volumes[key]
				.stored_row
				.as_record()
				.expect("fencing requires a durable row")
				.cold
				.clone(),
			claimed_client: Some(client.clone()),
		}),
	};
	let op_id = state.begin(
		Operation::Load {
			step: ReplicaOpenStep::UnloadClaim(FenceAttempt {
				epoch: client.client_epoch,
				replica_set_version,
				step,
			}),
			worker: worker.clone(),
			key: key.clone(),
		},
		fx,
	);
	fx.execute(MaintainerEffect::ReplicaRequest {
		op_id,
		worker_id: worker,
		request,
	});
}

/// A claim response also supplies its durable tail. A timeout is never proof of absence.
pub(crate) fn claimed(
	state: &mut MaintainerState,
	key: VolumeLogKey,
	worker: WorkerId,
	attempt: FenceAttempt,
	result: Result<StorageWorkerResponse, String>,
	fx: &mut Effects,
) {
	let is_listed = member_listed(state, &worker);
	let Some(unload) = state.unloading.get_mut(&key) else {
		return;
	};
	let Some(fence) = &mut unload.fence else {
		return;
	};
	if fence.client.client_epoch != attempt.epoch
		|| fence.replica_set_version != attempt.replica_set_version
		|| state.tablet.replica_set.tablet_replica_set_version != attempt.replica_set_version
	{
		return;
	}
	match result {
		Ok(
			StorageWorkerResponse::ReplicaStateResponse(wire::ReplicaStateResponse {
				state: replica,
			})
			| StorageWorkerResponse::RejectResponse(RejectResponse::VolumeLogReplicaDeleted(
				wire::VolumeLogReplicaDeleted { state: replica },
			)),
		) => match replica.status {
			VolumeLogReplicaStatus::Deleted => {
				cold::observe(state, &key, worker, replica);
				cancel_key(state, &key.0.volume_key, fx);
			}
			_ if replica.claimed_client.as_ref() == Some(&fence.client) => {
				cold::observe(state, &key, worker, replica);
			}
			_ => cancel(state, &key, fx),
		},
		Ok(StorageWorkerResponse::RejectResponse(RejectResponse::VolumeNotLoaded))
			if attempt.step == FenceStep::Trim =>
		{
			let client = fence.client.clone();
			send_fence(state, &key, worker, &client, FenceStep::CheckAbsent, fx);
		}
		Ok(StorageWorkerResponse::RejectResponse(RejectResponse::VolumeNotLoaded)) if is_listed => {
			super::filesystem::raise_committed_floor(state, &key);
			remove_member(state, key, worker, fx);
		}
		Ok(StorageWorkerResponse::RejectResponse(
			RejectResponse::StaleClientEpoch(_) | RejectResponse::ClientConflict(_),
		)) => cancel(state, &key, fx),
		_ => {
			unload.waiting.insert(worker);
			fx.arm_timer_after(
				MaintainerTimer::UnloadRetry(key),
				state.config.tuning().retry_ms,
			);
		}
	}
}

/// Drive row durability before forget, sharing the cleanup RPC budget with orphan cleanup.
pub(crate) fn drive(state: &mut MaintainerState, fx: &mut Effects) {
	if state.phase != MaintainerPhase::Serving {
		return;
	}
	if state.unloading.is_empty() {
		return;
	}
	// This runs after every maintainer event over the marked volumes, so each check of
	// in-flight work is an index lookup rather than a scan of the operations.

	// Forgets ready this pass, grouped by member into batches that are sent as one
	// request each. `max_forgets_in_flight` bounds requests, so a member has at most one
	// batch building here.
	let mut batches: BTreeMap<WorkerId, Vec<(VolumeLogKey, VolumeLogPosition)>> = BTreeMap::new();
	let batch_limit = state.config.max_forget_batch_volumes as usize;

	let keys = std::mem::take(&mut state.unload_drive.dirty)
		.into_iter()
		.collect::<Vec<_>>();
	for key in keys.iter().cloned() {
		// A mark can outlive its unload.
		if !state.unloading.contains_key(&key) {
			continue;
		}
		// Forgetting replicas waits for the volume's recovered maintainer log ops; the end of
		// its replay marks it again.
		if super::maintainer_log::replay::pending_for(state, &key.0.volume_key) {
			continue;
		}
		if super::deletion::ambiguous(state, &key.0.volume_key) {
			continue;
		}
		let Some(volume) = state.loaded_volumes.get(&key) else {
			cancel(state, &key, fx);
			continue;
		};
		let unload = &state.unloading[&key];
		let closing_client = match &unload.reason {
			UnloadReason::Released { client, .. } => Some(client),
			_ => unload.requested_client.as_ref(),
		};
		// The successor may have received its open before any replica reports that claim.
		if closing_client.is_some_and(|client| {
			super::claim_epochs::get(state, &key)
				.open
				.is_some_and(|open| open > client.client_epoch)
		}) {
			cancel(state, &key, fx);
			continue;
		}
		if let UnloadReason::Released { client, holder } = &unload.reason
			&& volume.members.values().any(|replica| {
				replica.claimed_client.as_ref().is_some_and(|claim| {
					!unload
						.fence
						.as_ref()
						.is_some_and(|fence| &fence.client == claim)
						&& (claim.client_epoch > client.client_epoch
							|| (claim != client && replica.claimed_holder.as_ref() != Some(holder)))
				})
			}) {
			cancel(state, &key, fx);
			continue;
		}
		if finishing_stable_forgets(state, &key, unload) {
			continue;
		}
		if waits_for_membership(state, &key) {
			// A replacement must copy this history before the assignment can become stable.
			// A client already told us it closed, so keep that intent for the next assignment.
			if released(state, &key) {
				// Membership can restore a forgotten replica. Its old reply and any late
				// forget replies cannot count toward closing the repaired history.
				let remaining = state.members().into_iter().collect();
				let unload = state.unloading.get_mut(&key).unwrap();
				unload.remaining = remaining;
				unload.confirmed.clear();
				unload.closed = None;
				detach_forgets(state, &key);
			} else {
				cancel(state, &key, fx);
				postpone_idle(state, &key);
			}
			continue;
		}
		// An abandoned create (or a minority whose cold lookup confirmed no stored record
		// exists while every voter answered with zero cold/committed state) cannot publish a
		// row and must return to unconditional orphan cleanup instead of wedging in `unloading`.
		let stored_absent = match &volume.stored_row {
			super::StoredRow::Absent => true,
			super::StoredRow::Unknown => {
				state.unloading[&key].abandoned_create || volume.abandoned_create
			}
			super::StoredRow::Present(_) | super::StoredRow::Lost => false,
		};
		if (state.unloading[&key].abandoned_create
			|| volume.abandoned_create
			|| super::opening::is_proven_uncommitted_minority(state, &key, volume))
			&& state.unloading[&key].row_check == RowCheck::Checked
			&& stored_absent
			&& !super::membership::quorum(&state.tablet.replica_set, |w| {
				volume.members.contains_key(w)
			}) && !state.pending.contains_key(&key.0.volume_key)
			&& !state.operations.index().loads.contains_key(&key)
		{
			cancel(state, &key, fx);
			if let Some(id) = state.volume_keys.find(&key) {
				super::holders::unpark(&mut state.held_volumes, id);
			}
			state.release_initial_entries(&key);
			let volume = state.loaded_volumes.get_mut(&key).unwrap();
			volume.creation = None;
			volume.abandoned_create = true;
			super::opening::collect_orphans(
				state,
				"abandoned_create",
				super::opening::OrphanScan::Volumes(vec![key.clone()]),
				fx,
			);
			state.orphan_backlog.insert(key.clone());
			fx.arm_timer_after(MaintainerTimer::OrphanSweep, state.config.tuning().retry_ms);
			continue;
		}
		let Some(row) = volume.row(&key) else {
			continue;
		};
		if row.status == FsVolumeStatus::Deleted {
			super::deletion::observe_loaded(state, &key);
			cancel_key(state, &key.0.volume_key, fx);
			continue;
		}
		// Finish the current lifecycle and cold-store work before deciding what may leave memory.
		if state.unloading[&key].row_check != RowCheck::Checked
			|| state.pending.contains_key(&key.0.volume_key)
			|| super::repair::holds_key(state, &key.0.volume_key)
			|| super::catch_up::holds_key(state, &key.0.volume_key)
			|| super::member_repair::loading(state, &key)
			|| store_busy(state, &key)
		{
			continue;
		}
		// An expired, unacknowledged create is not permission to publish a new row.
		// TODO: Resolve retention or cleanup of uncertain minority creates before releasing this unload.
		let has_stored_row = match &volume.stored_row {
			super::StoredRow::Present(_) => true,
			super::StoredRow::Unknown | super::StoredRow::Absent | super::StoredRow::Lost => false,
		};
		if !has_stored_row
			&& !super::membership::quorum(&state.tablet.replica_set, |w| {
				volume.members.contains_key(w)
			}) {
			continue;
		}
		// A closing client announces nothing, so the members' notices of its last appends,
		// or the backstop barrier after them, decide what the unload may forget. Both mark
		// this volume.
		if matches!(state.unloading[&key].reason, UnloadReason::Requested)
			&& (awaiting_close_notices(state, &state.unloading[&key])
				|| super::poll::probing(state, &key))
		{
			continue;
		}
		if super::filesystem::known_committed(state, &key) > row.cold.volume_seq {
			// The covering batch, its trims and the following status observations
			// mark the unload again.
			continue;
		}

		// Recover an unpublished suffix before any member leaves the voting set. A member
		// emptied by corruption recovery may have lost one that no observed member shows, so
		// it needs the same recovery, which repairs it from an in-sync quorum.
		if volume
			.members
			.values()
			.any(|r| r.appended.volume_seq > row.cold.volume_seq || r.lost_entries)
		{
			if matches!(
				state.unloading[&key].reason,
				UnloadReason::Released { .. } | UnloadReason::JointMinority
			) {
				// A new claim could fence a client whose claim is still in flight. Leave
				// unpublished history to the existing membership/idle recovery policy.
				cancel(state, &key, fx);
				continue;
			}
			if !volume
				.creation
				.as_ref()
				.is_some_and(|creation| !creation.acknowledged)
				&& !state.unloading[&key].recovery_backoff
				&& super::repair::active_jobs(state) < state.config.tuning().max_repairs as usize
				&& super::membership::quorum(&state.tablet.replica_set, |w| {
					volume
						.members
						.get(w)
						.is_some_and(|r| r.status == VolumeLogReplicaStatus::InSync)
				}) && !forgetting(state, &key)
			{
				super::repair::recover(state, key, row, super::repair::RecoveryPurpose::Unload, fx);
			} else if super::repair::active_jobs(state)
				>= state.config.tuning().max_repairs as usize
			{
				state.unload_drive.repair_waiting.insert(key);
			}
			continue;
		}

		// The row written by this exact pass must cover every replica that may be forgotten.
		// A filesystem volume's row rides its next tiering pass, since the cold pass skips
		// rows the filesystem owns; that pass's completion marks this volume.
		let stored_matches = match &volume.stored_row {
			super::StoredRow::Present(stored) => **stored == row,
			super::StoredRow::Unknown | super::StoredRow::Absent | super::StoredRow::Lost => false,
		};
		if !stored_matches && super::filesystem::owns(state, &key) {
			continue;
		}
		if !stored_matches {
			// A queued row stays queued until a pass writes it: a pass that leaves it out
			// queues the next one, and the pass that writes it marks this volume. This pass
			// uploads, unlike a deletion's: the replicas may be forgotten only once the row
			// is cold, and no filesystem tiering carries the record of a volume the
			// filesystem does not own. Such a volume is rare (a load that never registered),
			// so the upload is too.
			if state.pending_rows.push_back(key.clone()) {
				super::cold_pass::row_queued(state, fx);
			}
			super::store::queue_cold_pass(state);
			continue;
		}
		// A maintainer log op of the volume that no pass has trimmed keeps its replicas.
		if super::maintainer_log::names_volume(state, &key) {
			continue;
		}
		if !fence_before_forget(state, &key, &row.cold, batches.len(), fx) {
			continue;
		}
		// Each member's step ends in an operation that names this volume: its trim, or the
		// forget batch carrying it. A full forget window parks it in `window_waiting`, and
		// `UnloadRetry` names it after a refused forget, so it is not evaluated again until
		// one of those finishes.
		let remaining = state.unloading[&key]
			.remaining
			.iter()
			.cloned()
			.collect::<Vec<_>>();
		for worker in remaining {
			let counts = state.operations.index().counts;
			let requests = (counts.forget_volume + counts.forget_orphan) as usize + batches.len();
			if !batches.contains_key(&worker)
				&& requests >= state.config.tuning().max_forgets_in_flight as usize
			{
				// Other members' open batches may still fill; without any, nothing can.
				state.unload_drive.window_waiting.insert(key.clone());
				// Stop enqueueing forgets for this volume. Do not break the outer key
				// loop: later volumes may still need recovery or other unload steps.
				if batches.is_empty() {
					break;
				}
				continue;
			}
			if state.unloading[&key].waiting.contains(&worker)
				|| state
					.operations
					.index()
					.forgets
					.contains_key(&(key.clone(), worker.clone()))
			{
				continue;
			}

			if state.loaded_volumes[&key]
				.members
				.get(&worker)
				.is_some_and(|r| r.cold.volume_seq < row.cold.volume_seq)
			{
				// An in-flight trim of this member already carries the request, and its
				// completion marks this volume again.
				let trimming = state
					.operations
					.index()
					.trims
					.contains_key(&(key.clone(), worker.clone()));
				if !trimming {
					cold::trim(state, key.clone(), worker, fx);
				}
				continue;
			}
			let batch = batches.entry(worker.clone()).or_default();
			batch.push((key.clone(), row.cold.clone()));
			if batch.len() >= batch_limit {
				let volumes = batches.remove(&worker).expect("full batch");
				send_forgets(state, worker, volumes, fx);
			}
		}
	}
	for (worker, volumes) in batches {
		send_forgets(state, worker, volumes, fx);
	}
}

/// Sends one batch of conditional forgets to a member; `forgotten_batch` handles its reply.
///
/// Each forget expects the claim this maintainer last observed on the member. A claim
/// installed after that makes the shard keep the replica and answer with its state, so a
/// forget that arrives late cannot drop a member whose load installed a claim, even when its
/// answer never reaches this maintainer. A load installs its open's claim only while the
/// shard sees a stable replica set. Otherwise a late forget can still drop the member before
/// the opener claims it, and member repair reloads it once enough members are in sync.
fn send_forgets(
	state: &mut MaintainerState,
	worker: WorkerId,
	volumes: Vec<(VolumeLogKey, VolumeLogPosition)>,
	fx: &mut Effects,
) {
	let request = wire::ForgetVolumesRequest {
		tablet_grant: state.grant(),
		volumes: volumes
			.iter()
			.map(|(key, cold)| {
				let expected_claim = state.unloading[key]
					.fence
					.as_ref()
					.map(|fence| fence.client.clone())
					.or_else(|| {
						state
							.loaded_volumes
							.get(key)
							.and_then(|volume| volume.members.get(&worker))
							.and_then(|replica| replica.claimed_client.clone())
					});
				wire::ForgetVolume {
					volume_log_key: key.0.clone(),
					expected_appended: cold.clone(),
					expected_claim,
				}
			})
			.collect(),
	};
	let op_id = state.begin(
		Operation::ForgetVolumes {
			worker: worker.clone(),
			volumes,
			detached: BTreeSet::new(),
		},
		fx,
	);
	fx.execute(MaintainerEffect::ReplicaRequest {
		op_id,
		worker_id: worker,
		request: StorageWorkerRequest::ForgetVolumesRequest(request),
	});
}

/// Splits a batched forget reply into one result per volume, in request order. A failed
/// request, a whole-batch rejection or a reply that does not answer every volume gives each
/// volume that same failure, which takes the ordinary retry path. A volume whose close was
/// cancelled while the batch was in flight takes [`late_forget`] instead.
pub(crate) fn forgotten_batch(
	state: &mut MaintainerState,
	worker: WorkerId,
	volumes: Vec<(VolumeLogKey, VolumeLogPosition)>,
	detached: BTreeSet<VolumeLogKey>,
	result: Result<StorageWorkerResponse, String>,
	fx: &mut Effects,
) {
	let results: Vec<Result<StorageWorkerResponse, String>> = match result {
		Ok(response @ StorageWorkerResponse::ReplicaStateResponse(_)) if volumes.len() == 1 => {
			vec![Ok(response)]
		}
		Ok(StorageWorkerResponse::ForgetVolumesResponse(reply))
			if reply.results.len() == volumes.len() =>
		{
			reply
				.results
				.into_iter()
				.map(|result| match result {
					wire::ForgetVolumeResult::ReplicaStateResponse(response) => {
						Ok(StorageWorkerResponse::ReplicaStateResponse(response))
					}
					wire::ForgetVolumeResult::RejectResponse(reason) => {
						Ok(StorageWorkerResponse::RejectResponse(reason))
					}
				})
				.collect()
		}
		Ok(StorageWorkerResponse::RejectResponse(reason)) => volumes
			.iter()
			.map(|_| Ok(StorageWorkerResponse::RejectResponse(reason.clone())))
			.collect(),
		Ok(_) => volumes
			.iter()
			.map(|_| Err("unexpected batched forget reply".to_string()))
			.collect(),
		Err(error) => volumes.iter().map(|_| Err(error.clone())).collect(),
	};
	for ((key, cold), result) in volumes.into_iter().zip(results) {
		if detached.contains(&key) {
			late_forget(state, key, worker.clone(), cold, result, fx);
		} else {
			forgotten(state, key, worker.clone(), cold, result, fx);
		}
	}
}

/// Whether in-flight lifecycle or store work of this incarnation must finish before it may
/// leave memory: a replica load, a filesystem load or apply, or a flush or cold write pass
/// carrying its record.
pub(super) fn store_busy(state: &MaintainerState, key: &VolumeLogKey) -> bool {
	let index = state.operations.index();
	index.loads.contains_key(key)
		|| index.filesystem_loads.contains_key(key)
		|| index.filesystem_applies.contains_key(key)
		|| index.flush_records.contains_key(key)
		|| index.pass_rows.contains_key(key)
}

/// Whether a forget of any member of this incarnation is in flight.
pub(super) fn forgetting(state: &MaintainerState, key: &VolumeLogKey) -> bool {
	state
		.operations
		.index()
		.forgets
		.range(super::operations::workers_of(key))
		.next()
		.is_some()
}

/// A closed incarnation needs no voting replicas while its remaining cleanup runs.
/// Only positive quorum forgets establish this fact; absence and lost disks do not.
/// Reopening removes the unload and therefore invalidates this certificate.
pub(crate) fn closed_through<'a>(
	state: &'a MaintainerState,
	key: &VolumeLogKey,
) -> Option<&'a VolumeLogPosition> {
	let proof = state.unloading.get(key)?.closed.as_ref()?;
	let volume = state.loaded_volumes.get(key)?;
	let row = match &volume.stored_row {
		super::StoredRow::Present(row) => row,
		super::StoredRow::Unknown | super::StoredRow::Absent | super::StoredRow::Lost => {
			return None;
		}
	};
	(row.status == FsVolumeStatus::Live
		&& row.volume_incarnation == key.0.volume_incarnation
		&& (row.cold == proof.cold || row.cold.volume_seq > proof.cold.volume_seq)
		&& super::filesystem::known_committed(state, key) <= row.cold.volume_seq
		// A member that learned of a commit past cold from a reopened writer disproves the
		// close even before a quorum of claimed tails proves that commit here.
		&& volume
			.members
			.values()
			.all(|replica| replica.known_committed_volume_seq <= row.cold.volume_seq))
	.then_some(&row.cold)
}

/// Conditional failure preserves newer entries; only confirmed forgotten members leave the loaded map.
pub(crate) fn forgotten(
	state: &mut MaintainerState,
	key: VolumeLogKey,
	worker: WorkerId,
	expected: VolumeLogPosition,
	result: Result<StorageWorkerResponse, String>,
	fx: &mut Effects,
) {
	if !state.members().contains(&worker) {
		super::try_release_empty_volume(state, &key, "unload_removed", fx);
		return;
	}
	if !state.unloading.contains_key(&key) {
		return;
	}
	let removed = match result {
		Ok(StorageWorkerResponse::ReplicaStateResponse(response)) => {
			let removed = response.state.status != VolumeLogReplicaStatus::Deleted
				&& response.state.appended == expected
				&& response.state.cold == expected;
			crate::metrics::TABLET_UNLOAD_FORGETS
				.with_label_values(&[match removed {
					true => "forgotten",
					false => "mismatch",
				}])
				.inc();
			if removed
				&& response.state.status == VolumeLogReplicaStatus::InSync
				&& !response.state.lost_entries
			{
				state
					.unloading
					.get_mut(&key)
					.expect("current unload")
					.confirmed
					.insert(worker.clone());
			}
			removed
		}
		Ok(StorageWorkerResponse::RejectResponse(RejectResponse::VolumeNotLoaded)) => {
			crate::metrics::TABLET_UNLOAD_FORGETS
				.with_label_values(&["not_loaded"])
				.inc();
			true
		}
		Ok(StorageWorkerResponse::RejectResponse(RejectResponse::AppendedMismatch(response))) => {
			crate::metrics::TABLET_UNLOAD_FORGETS
				.with_label_values(&[refusal_label(&response.state, &expected)])
				.inc();
			cold::observe(state, &key, worker.clone(), response.state);
			false
		}
		Ok(StorageWorkerResponse::RejectResponse(RejectResponse::VolumeLogReplicaDeleted(
			response,
		))) => {
			crate::metrics::TABLET_UNLOAD_FORGETS
				.with_label_values(&["deleted"])
				.inc();
			cold::observe(state, &key, worker.clone(), response.state);
			cancel_key(state, &key.0.volume_key, fx);
			return;
		}
		// The member answered and refused, so the forget did not apply.
		Ok(StorageWorkerResponse::RejectResponse(_)) => {
			crate::metrics::TABLET_UNLOAD_FORGETS
				.with_label_values(&["refused"])
				.inc();
			false
		}
		// No answer, or one that does not say what happened: the forget may still apply. The
		// retry sends the same conditional forget, and an open that cancels this close meanwhile
		// counts the member only from its own fresh answer.
		Ok(_) | Err(_) => {
			crate::metrics::TABLET_UNLOAD_FORGETS
				.with_label_values(&["failed"])
				.inc();
			false
		}
	};
	if !removed {
		state
			.unloading
			.get_mut(&key)
			.expect("current unload")
			.waiting
			.insert(worker);
		fx.arm_timer_after(
			MaintainerTimer::UnloadRetry(key),
			state.config.tuning().retry_ms,
		);
		return;
	}
	// Capture the quorum while it still names the assignment that established
	// the close. Later Learning/Joint transitions do not undo a closed history.
	let unload = &state.unloading[&key];
	if unload.closed.is_none()
		&& super::membership::quorum(&state.tablet.replica_set, |w| unload.confirmed.contains(w))
		&& let Some(row) = state
			.loaded_volumes
			.get(&key)
			.and_then(|v| v.stored_row.as_record())
		&& row.status == FsVolumeStatus::Live
		&& row.volume_incarnation == key.0.volume_incarnation
		&& (row.cold == expected || row.cold.volume_seq > expected.volume_seq)
	{
		state.unloading.get_mut(&key).unwrap().closed = Some(ColdClose {
			cold: row.cold.clone(),
		});
	}
	remove_member(state, key, worker, fx);
}

fn remove_member(
	state: &mut MaintainerState,
	key: VolumeLogKey,
	worker: WorkerId,
	fx: &mut Effects,
) {
	super::filesystem::raise_committed_floor(state, &key);
	if let Some(volume) = state.loaded_volumes.get_mut(&key) {
		volume.members.remove(&worker);
	}
	super::catch_up::mark(state, &key);
	let unload = state.unloading.get_mut(&key).expect("current unload");
	unload.remaining.remove(&worker);
	if !unload.remaining.is_empty() {
		return;
	}
	finish(state, key, fx);
}

/// Keeps every unload waiting for exactly the current members after a membership change.
/// A joining member may receive a copy of the volume, so it must forget the volume too. A
/// retired member's replica holds nothing the new set needs, since promotion proved the new
/// set covers every acknowledged write, and a worker that left for good never answers its
/// forget, so waiting for it would keep the volume loaded and its forget retrying forever.
/// An unload left with no member to wait for had every current member forget the volume at
/// its covering row, so it finishes as `forgotten` would.
pub(crate) fn members_changed(
	state: &mut MaintainerState,
	previous: &[WorkerId],
	fx: &mut Effects,
) {
	let members = state.members();
	let joined: Vec<WorkerId> = members
		.iter()
		.filter(|worker| !previous.contains(worker))
		.cloned()
		.collect();
	let changed: Vec<VolumeLogKey> = state
		.unloading
		.iter()
		.filter(|(_, unload)| {
			!joined.is_empty() || unload.remaining.iter().any(|w| !members.contains(w))
		})
		.map(|(key, _)| key.clone())
		.collect();
	for key in changed {
		let unload = state.unloading.get_mut(&key).expect("current unload");
		unload.remaining.extend(joined.iter().cloned());
		unload.remaining.retain(|worker| members.contains(worker));
		unload.waiting.retain(|worker| members.contains(worker));
		let finished = unload.remaining.is_empty();
		super::filesystem::raise_committed_floor(state, &key);
		if let Some(volume) = state.loaded_volumes.get_mut(&key) {
			volume.members.retain(|worker, _| members.contains(worker));
		}
		super::catch_up::mark(state, &key);
		state.unload_drive.dirty.insert(key.clone());
		if finished {
			finish(state, key, fx);
		}
	}
}

/// Ends the unload of `key` once no member it waits for still holds the volume.
fn finish(state: &mut MaintainerState, key: VolumeLogKey, fx: &mut Effects) {
	// The durable row is now the only source for a later open; stale observations cannot revive this map entry.
	if let Some(unload) = state.unloading.remove(&key) {
		fx.execute(MaintainerEffect::RecordUnloadDuration {
			duration_ms: state.now_boot_ms.saturating_sub(unload.began_boot_ms),
		});
	}
	super::filesystem::forget(state, &key, fx);
	state.remove_loaded_volume(&key);
	fx.cancel_timer(MaintainerTimer::UnloadRetry(key.clone()));
	fx.cancel_timer(MaintainerTimer::UnloadRecoveryRetry(key));
}

/// Regression for rivet #6038: a saturated forget window must not stop `drive` from
/// running recovery and other non-forget steps on later unloading volumes.
#[cfg(all(test, debug_assertions))]
mod issue_6038_forget_window {
	use super::*;
	use crate::tablet_maintainer_machine::{
		Effects, check_incremental_drives,
		state::{
			LoadedVolume, MaintainerPhase, MaintainerState, Operation, claims, filesystem,
			members::Members, record::SharedRecord,
		},
		types::{MaintainerConfig, OpId},
	};
	use bytes::Bytes;
	use depot_types::VolumeLogKey;
	use rivet_data::generated::{
		depot_log_shard_v1::VolumeLogReplicaState,
		depot_tablet_manifest_v1::Tablet,
		shared_depot_types_v1::{
			PartitionKeyHashRange, StorageWorkerDisk, TabletPhase, TabletReplicaSet, VolumeKey,
			VolumeLogKey as WireVolumeLogKey, VolumeLogPosition, VolumeLogReplicaStatus,
		},
	};
	use rivet_env::Clocks;
	use rivet_state_machine::Entropy;
	use rivet_topology::worker::WorkerId;
	use std::collections::BTreeSet;

	fn worker(byte: u8) -> WorkerId {
		let mut id = [0u8; 16];
		id[0] = byte;
		WorkerId::from_bytes(id)
	}

	fn volume_log_key(name: u8) -> VolumeLogKey {
		VolumeLogKey(WireVolumeLogKey {
			volume_key: VolumeKey {
				partition_key: Bytes::from_static(b"pk"),
				name: Some(Bytes::from(vec![name])),
			},
			volume_incarnation: {
				let mut incarnation = [0u8; 16];
				incarnation[0] = 1;
				incarnation
			},
		})
	}

	fn replica_at(cold_seq: u64, appended_seq: u64) -> VolumeLogReplicaState {
		let cold = VolumeLogPosition {
			volume_seq: cold_seq,
			client_epoch: 0,
		};
		VolumeLogReplicaState {
			creation: None,
			learner_replica_set_version: 0,
			status: VolumeLogReplicaStatus::InSync,
			replica_incarnation: [1; 16],
			claimed_client: None,
			claimed_holder: None,
			cold: cold.clone(),
			appended: VolumeLogPosition {
				volume_seq: appended_seq,
				client_epoch: 0,
			},
			known_committed_volume_seq: cold_seq,
			lost_entries: false,
		}
	}

	fn volume_row(key: &VolumeLogKey, cold_seq: u64) -> FsVolumeRecord {
		FsVolumeRecord {
			partition_key: key.0.volume_key.partition_key.clone(),
			name: key.0.volume_key.name.clone(),
			volume_incarnation: key.0.volume_incarnation,
			status: FsVolumeStatus::Live,
			cold: VolumeLogPosition {
				volume_seq: cold_seq,
				client_epoch: 0,
			},
			recent_writes: Vec::new(),
			base_chain: Vec::new(),
			retention: None,
			incarnation_epoch: 0,
			fork_pinned_through: None,
			created_at_fork: None,
			deleted_at_fork: None,
			lazy_fork: None,
			metadata_local: false,
		}
	}

	fn loaded_volume(workers: &[WorkerId], cold_seq: u64, appended_seq: u64) -> LoadedVolume {
		let mut members = Members::new();
		for worker in workers {
			members.insert(worker.clone(), replica_at(cold_seq, appended_seq));
		}
		LoadedVolume {
			members,
			last_activity: 0,
			creation: None,
			unacknowledged_cold_open: None,
			stored_row: None,
			status: Default::default(),
		}
	}

	fn unloading_at_row(workers: &[WorkerId]) -> Unloading {
		Unloading {
			row_check: RowCheck::Checked,
			reason: UnloadReason::Requested,
			requested_client: None,
			abandoned_create: false,
			remaining: workers.iter().cloned().collect(),
			confirmed: BTreeSet::new(),
			closed: None,
			waiting: BTreeSet::new(),
			recovery_backoff: false,
			began_boot_ms: 0,
			notices: CloseNotices::None,
		}
	}

	fn tablet(workers: &[WorkerId]) -> Tablet {
		let disks = workers
			.iter()
			.map(|worker| {
				let bytes = *worker.as_bytes();
				StorageWorkerDisk {
					worker_id: bytes,
					disk_incarnation: [1; 16],
				}
			})
			.collect::<Vec<_>>();
		let members = disks.iter().map(|disk| disk.worker_id).collect();
		Tablet {
			id: [9; 16],
			hash_range: PartitionKeyHashRange::full(),
			maintainer: Some(workers[0].as_bytes().to_owned()),
			tablet_grant_epoch: 1,
			granted_at: 0,
			replica_set: TabletReplicaSet {
				disks,
				tablet_replica_set_version: 1,
				members,
				phase: TabletPhase::Stable,
			},
			phase_started_at: 0,
			split: None,
			parent_tablet_id: None,
			parent_range_start: None,
			version_marks: Vec::new(),
		}
	}

	fn saturate_forget_window(state: &mut MaintainerState) {
		let worker = worker(1);
		let dummy = volume_log_key(b'z');
		let cold = VolumeLogPosition {
			volume_seq: 0,
			client_epoch: 0,
		};
		let max = state.config.tuning().max_forgets_in_flight as usize;
		for id in 1..=max {
			state.operations.insert(
				OpId(id as u64),
				Operation::ForgetVolumes {
					worker: worker.clone(),
					volumes: vec![(dummy.clone(), cold.clone())],
					detached: BTreeSet::new(),
				},
			);
		}
		state.next_op_id = max as u64;
	}

	fn register_for_filesystem(
		state: &mut MaintainerState,
		key: &VolumeLogKey,
		record: FsVolumeRecord,
	) {
		if state.filesystem.volumes.contains_key(key) {
			return;
		}
		let cold = record.cold.clone();
		state.filesystem.volumes.insert(
			key.clone(),
			filesystem::Volume {
				applied: cold.clone(),
				settled: cold.clone(),
				resolver: depot_fs_core::txn::Resolver::new(claims::base_of(key).1, cold.clone()),
				epochs: Default::default(),
				record: SharedRecord::new(record),
				record_persisted: true,
				unflushed_bytes: 0,
				due_boot_ms: None,
				flush_requested: false,
				retention_checked_boot_ms: state.now_boot_ms,
				retention_checkpoint_seq: None,
				retry_wait: false,
				unavailable_sources: BTreeSet::new(),
				entry_bytes: 0,
			},
		);
		filesystem::mark_candidate(state, key);
	}

	fn forgetting_state() -> MaintainerState {
		let workers = [worker(1), worker(2), worker(3)];
		let mut state =
			MaintainerState::new(tablet(&workers), MaintainerConfig::default()).expect("tablet");
		state.phase = MaintainerPhase::Serving;

		let cold_seq = 10;
		for name in [b'a', b'b'] {
			let key = volume_log_key(name);
			let row = volume_row(&key, cold_seq);
			let mut volume = loaded_volume(&workers, cold_seq, cold_seq);
			volume.stored_row = Some(SharedRecord::new(row));
			state.loaded_volumes.insert(key.clone(), volume);
			state
				.unloading
				.insert(key.clone(), unloading_at_row(&workers));
			register_for_filesystem(&mut state, &key, volume_row(&key, cold_seq));
		}

		let recovery_key = volume_log_key(b'c');
		let recovery_row = volume_row(&recovery_key, cold_seq);
		let mut recovery_volume = loaded_volume(&workers, cold_seq, cold_seq + 5);
		recovery_volume.stored_row = Some(SharedRecord::new(recovery_row.clone()));
		register_for_filesystem(&mut state, &recovery_key, recovery_row);
		state
			.loaded_volumes
			.insert(recovery_key.clone(), recovery_volume);
		state
			.unloading
			.insert(recovery_key.clone(), unloading_at_row(&workers));

		saturate_forget_window(&mut state);
		// Incremental pass: only the volume whose row read just finished is marked.
		state.unload_drive.dirty.insert(recovery_key);
		state
	}

	fn recover_volume_started(state: &MaintainerState, key: &VolumeLogKey) -> bool {
		state.operations.values().any(|operation| {
			matches!(
				operation,
				Operation::RecoverVolume { key: volume, .. } if volume == key
			)
		})
	}

	#[test]
	fn full_unload_pass_starts_recovery_behind_saturated_forget_window() {
		let recovery_key = volume_log_key(b'c');
		let clocks = Clocks {
			boot_ms: 0,
			unix_ms: 0,
		};

		let mut full = forgetting_state();
		mark_all(&mut full);
		let mut effects = Effects::new(clocks);
		drive(&mut full, &mut effects);
		assert!(
			recover_volume_started(&full, &recovery_key),
			"full pass must start unload recovery for a later volume"
		);
		assert!(
			full.unload_drive
				.window_waiting
				.contains(&volume_log_key(b'a')),
			"earlier volumes park in the forget window wait set"
		);

		let mut incremental = forgetting_state();
		let mut effects = Effects::new(clocks);
		drive(&mut incremental, &mut effects);
		assert!(
			recover_volume_started(&incremental, &recovery_key),
			"incremental pass must start the same recovery"
		);
	}

	#[test]
	fn incremental_drive_oracle_matches_full_pass_at_saturated_forget_window() {
		let mut state = forgetting_state();
		let mut effects = Effects::new(Clocks {
			boot_ms: 0,
			unix_ms: 0,
		});
		check_incremental_drives(&mut state, Entropy([0u8; 32]), &mut effects)
			.expect("incremental and full maintainer drives must agree");
	}
}
