//! Finite membership goals and existing-client matching under the admitted grant/version.

use super::*;
use crate::tablet_maintainer_machine::state::{
	LoadedVolume, filesystem, holders, maintainer_log, membership, poll, promotion, repair,
};

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) struct Goal {
	/// Fixed phase prefix; ordinary writes and cold publication do not extend it.
	observed: VolumeLogPosition,
	/// Captured durable/committed floor. Matching can never discard this prefix.
	committed_floor: u64,
	match_after_boot_ms: u64,
	/// When membership recovery may claim a held volume whose writer still looks live.
	holder_wait_until_boot_ms: u64,
	verification: Option<poll::VolumeBarrier>,
}

impl Goal {
	pub(super) fn covers(&self, position: &VolumeLogPosition) -> bool {
		position.volume_seq >= self.observed.volume_seq.max(self.committed_floor)
			&& position.client_epoch >= self.observed.client_epoch
	}

	pub(crate) fn match_after_boot_ms(&self) -> u64 {
		self.match_after_boot_ms
	}
}

fn discovered(state: &MaintainerState) -> bool {
	if matches!(state.tablet.replica_set.phase, TabletPhase::Joint(_)) {
		return promotion::observed(state);
	}
	matches!(state.tablet.replica_set.phase, TabletPhase::Learning(_))
		&& state
			.tablet
			.replica_set
			.members
			.iter()
			.filter(|id| state.listed.contains(&WorkerId::from_bytes(**id)))
			.count() > state.tablet.replica_set.members.len() / 2
}

fn snapshot_goal(state: &MaintainerState, key: &VolumeLogKey, volume: &LoadedVolume) -> Goal {
	let cold = volume.row(key).map_or(
		VolumeLogPosition {
			volume_seq: 0,
			client_epoch: 0,
		},
		|row| row.cold,
	);
	let committed_floor =
		super::super::filesystem::known_committed(state, key).max(cold.volume_seq);
	let observed = if matches!(state.tablet.replica_set.phase, TabletPhase::Joint(_)) {
		promotion::frontier_position(state, key)
	} else {
		VolumeLogPosition {
			volume_seq: committed_floor,
			client_epoch: cold.client_epoch,
		}
	};
	Goal {
		observed,
		committed_floor,
		match_after_boot_ms: state
			.now_boot_ms
			.saturating_add(state.config.tuning().repair_quiet_ms),
		holder_wait_until_boot_ms: state
			.now_boot_ms
			.saturating_add(state.config.tuning().membership_holder_wait_ms),
		verification: None,
	}
}

/// Coverage is indexed by the keys observations changed. Only discovery or a change
/// to complete-member evidence starts a bounded traversal of all loaded keys.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) struct Checks {
	/// A disk member is draining. Uncovered holders get a shorter matching allowance
	/// in this phase; assignment replacement resets it with the coverage index.
	stop_requested: bool,
	/// Complete-listing bitmap; membership is immutable until assignment::update
	/// resets this index.
	evidence: Option<u16>,
	/// Cursor for rebuilding coverage after global discovery evidence changes.
	scan: Scan,
	/// Observation/lifecycle handlers mark only the keys they changed.
	dirty: std::collections::BTreeSet<VolumeLogKey>,
	/// Evaluated keys still missing their finite phase proof.
	uncovered: std::collections::BTreeSet<VolumeLogKey>,
	/// Matching visits at most CHECK_BUDGET uncovered keys per drive.
	matching_after: Option<VolumeLogKey>,
	/// Last key visited by Joint's separate bounded cleanup pass.
	joint_cleanup_after: Option<VolumeLogKey>,
	/// A copy round visited every loaded volume under this assignment. A new learner
	/// needs every volume loaded once; afterwards only keys still missing their phase
	/// proof can need a copy, so later rounds visit `uncovered` alone.
	copy_swept: bool,
	/// When a round blocked by lifecycle work may next ask for a tiering pass. See
	/// [`pass_for_lifecycle`].
	lifecycle_pass_after_boot_ms: u64,
	/// Tracks non-decreasing uncovered volume counts across rounds to emit a throttled stall warning.
	stall_log: StallLog,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
struct StallLog {
	/// Lowest uncovered count observed in the current non-decreasing streak.
	uncovered: usize,
	/// Boot timestamp when the current non-decreasing uncovered streak started.
	stalled_since_boot_ms: Option<u64>,
	/// Boot timestamp when the last stall warning was emitted.
	last_warned_boot_ms: Option<u64>,
}

const LEARNING_STALL_WARN_AFTER_MS: u64 = 60_000;
const LEARNING_STALL_WARN_INTERVAL_MS: u64 = 300_000;
const LEARNING_STALL_SAMPLE_LIMIT: usize = 5;

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
enum Scan {
	#[default]
	Start,
	After(VolumeLogKey),
	Complete,
}

impl Checks {
	/// Evaluated volumes still missing this phase's proof.
	pub(crate) fn uncovered_count(&self) -> usize {
		self.uncovered.len()
	}
}

pub(super) const CHECK_BUDGET: usize = 128;

/// Whether a copy round already visited every loaded volume under this assignment.
pub(super) fn copy_swept(state: &MaintainerState) -> bool {
	state.membership_checks.copy_swept
}

/// Asks for one throttled tiering pass when a round is not ready because lifecycle work
/// waits for one, at most once per `memtable_flush_throttle_ms`.
///
/// This is the only cold write catch-up ever requests, and it exists for liveness, not
/// durability. A report needs every unload in the uncovered set closed and each deletion
/// covered on the incoming disks. Both wait for an ordinary pass: a closed volume's unload
/// for the pass that carries its record, and a deletion for the pass that makes its staged
/// row cold. Left alone, that pass comes only at `write_to_cold_after_ms`, and a volume
/// closed during Learning holds the report for that long; under reopen or delete churn
/// Learning could then run into its deadline and a drain past its grace.
///
/// The request is the one a volume makes when its data comes due: the blocking unloads'
/// volumes ask for the next throttled flush, and deletions, or unloads a maintainer log op
/// still names, ask for the maintainer log's pass behind a cold pass that stages deleted
/// rows. Every request coalesces into the throttled flush, so a replacement under churn
/// adds at most one L0 SST per throttle window, and one with no closes or deletions in
/// flight adds none.
pub(super) fn pass_for_lifecycle(state: &mut MaintainerState, fx: &mut Effects) {
	let now_boot_ms = fx.now_boot_ms();
	if now_boot_ms < state.membership_checks.lifecycle_pass_after_boot_ms {
		return;
	}
	// Walk the smaller of the two sets; this runs at most once per throttle window.
	let uncovered = &state.membership_checks.uncovered;
	let blocking = |key: &&VolumeLogKey| filesystem::owns(state, key);
	let unloads: Vec<VolumeLogKey> = if uncovered.len() <= state.unloading.len() {
		uncovered
			.iter()
			.filter(|key| state.unloading.contains_key(*key))
			.filter(blocking)
			.take(CHECK_BUDGET)
			.cloned()
			.collect()
	} else {
		state
			.unloading
			.keys()
			.filter(|key| uncovered.contains(*key))
			.filter(blocking)
			.take(CHECK_BUDGET)
			.cloned()
			.collect()
	};
	if unloads.is_empty() && state.deleting.is_empty() {
		return;
	}
	state.membership_checks.lifecycle_pass_after_boot_ms =
		now_boot_ms.saturating_add(state.config.memtable_flush_throttle_ms);

	// A closed volume's record rides the next flush that carries the volume.
	for key in &unloads {
		filesystem::request_due_flush(state, key, fx);
	}

	// A deletion's row is staged by a cold pass and made cold by the next pass after it. An
	// unload whose volume a maintainer log op still names waits for the log's pass to trim it,
	// which a volume with nothing left to flush does not bring.
	let log_names_unload = unloads
		.iter()
		.any(|key| maintainer_log::names_volume(state, key));
	if !state.deleting.is_empty() {
		super::super::deletion::request_pass(state, fx);
	} else if log_names_unload {
		maintainer_log::request_pass(state, fx);
	}
}

pub(super) fn mark_copy_swept(state: &mut MaintainerState) {
	state.membership_checks.copy_swept = true;
}

/// The first key after `after` that a copy round visits: every loaded volume in the
/// first round under an assignment, then only evaluated keys still missing their proof.
/// Covered keys need no copy, so their number never adds work to a later round.
pub(super) fn next_copy_key(
	state: &MaintainerState,
	after: Option<&VolumeLogKey>,
) -> Option<VolumeLogKey> {
	let lower = after.map_or(Unbounded, Excluded);
	if copy_swept(state) {
		state
			.membership_checks
			.uncovered
			.range((lower, Unbounded))
			.next()
			.cloned()
	} else {
		state
			.loaded_volumes
			.range((lower, Unbounded))
			.next()
			.map(|(key, _)| key.clone())
	}
}

pub(crate) fn stop_requested(state: &mut MaintainerState, worker: &Id) {
	if state.tablet.replica_set.phase != TabletPhase::Stable
		&& state
			.tablet
			.replica_set
			.disks
			.iter()
			.any(|disk| &disk.worker_id == worker)
	{
		state.membership_checks.stop_requested = true;
	}
}

pub(crate) fn holder_wait_until(state: &MaintainerState, goal: &Goal) -> u64 {
	if state.membership_checks.stop_requested {
		goal.holder_wait_until_boot_ms
			.saturating_sub(state.config.tuning().membership_holder_wait_ms)
			.saturating_add(
				state
					.config
					.tuning()
					.membership_holder_wait_ms
					.min(state.config.tuning().stop_holder_wait_ms),
			)
	} else {
		goal.holder_wait_until_boot_ms
	}
}

fn evidence(state: &MaintainerState) -> u16 {
	let mut bits = 0;
	for (i, worker) in state.members().iter().enumerate() {
		let observed = if matches!(state.tablet.replica_set.phase, TabletPhase::Joint(_)) {
			promotion::member_observed(state, worker.as_bytes())
		} else {
			state.listed.contains(worker)
		};
		if observed {
			bits |= 1 << i;
		}
	}
	bits
}

pub(crate) fn mark(state: &mut MaintainerState, key: &VolumeLogKey) {
	if !matches!(state.tablet.replica_set.phase, TabletPhase::Stable)
		&& state.loaded_volumes.contains_key(key)
	{
		state.membership_checks.dirty.insert(key.clone());
	}
}

pub(crate) fn untrack(state: &mut MaintainerState, key: &VolumeLogKey) {
	state.membership_goals.remove(key);
	state.membership_checks.dirty.remove(key);
	state.membership_checks.uncovered.remove(key);
}

pub(super) fn pending(state: &MaintainerState) -> bool {
	discovered(state)
		&& (!matches!(state.membership_checks.scan, Scan::Complete)
			|| !state.membership_checks.dirty.is_empty())
}

/// Returns the number of keys checked; unchanged events do no volume traversal.
pub(super) fn capture(state: &mut MaintainerState) -> usize {
	if !discovered(state) {
		return 0;
	}
	let evidence = evidence(state);
	if state.membership_checks.evidence != Some(evidence) {
		state.membership_checks.evidence = Some(evidence);
		state.membership_checks.scan = Scan::Start;
	}
	let mut checked = 0;
	while checked < CHECK_BUDGET {
		let next = match &state.membership_checks.scan {
			Scan::Start => state.loaded_volumes.first_key_value(),
			Scan::After(key) => state
				.loaded_volumes
				.range((Excluded(key), Unbounded))
				.next(),
			Scan::Complete => None,
		}
		.map(|(key, _)| key.clone());
		let key = if let Some(key) = next {
			state.membership_checks.scan = Scan::After(key.clone());
			state.membership_checks.dirty.remove(&key);
			key
		} else {
			state.membership_checks.scan = Scan::Complete;
			let Some(key) = state.membership_checks.dirty.pop_first() else {
				break;
			};
			key
		};
		checked += 1;
		let Some(volume) = state.loaded_volumes.get(&key) else {
			untrack(state, &key);
			continue;
		};
		if !state.membership_goals.contains_key(&key) {
			let goal = snapshot_goal(state, &key, volume);
			state.membership_goals.insert(key.clone(), goal);
		}
		if phase_covered(state, &key, &state.membership_goals[&key]) {
			state.membership_checks.uncovered.remove(&key);
		} else {
			state.membership_checks.uncovered.insert(key);
		}
	}
	checked
}

fn covered(state: &MaintainerState, key: &VolumeLogKey, worker: &Id, goal: &Goal) -> bool {
	let Some(volume) = state.loaded_volumes.get(key) else {
		return false;
	};
	let Some(_) = volume
		.row(key)
		.filter(|row| row.status == FsVolumeStatus::Live)
	else {
		return false;
	};
	let observed = if matches!(state.tablet.replica_set.phase, TabletPhase::Joint(_)) {
		promotion::member_observed(state, worker)
	} else {
		state.listed.contains(&WorkerId::from_bytes(*worker))
	};
	observed
		&& volume
			.members
			.get(&WorkerId::from_bytes(*worker))
			.is_some_and(|member| {
				// The member holds the goal's entries; the goal itself was proven committed
				// when it was set, so the member's own commit knowledge is not needed.
				member.status == Status::InSync
					&& goal.covers(&member.appended)
					&& (!matches!(state.tablet.replica_set.phase, TabletPhase::Learning(_))
						|| state.tablet.replica_set.members.contains(worker)
						|| member.learner_replica_set_version
							>= state.tablet.replica_set.tablet_replica_set_version)
			})
}
type Id = [u8; 16];

fn next_covered(state: &MaintainerState, key: &VolumeLogKey, goal: &Goal) -> bool {
	let next = match &state.tablet.replica_set.phase {
		TabletPhase::Learning(p) => &p.next,
		TabletPhase::Joint(p) => &p.next,
		TabletPhase::Stable => return false,
	};
	goal.verification
		.as_ref()
		.is_none_or(|barrier| poll::volume_refreshed(state, barrier))
		&& next
			.iter()
			.filter(|worker| covered(state, key, worker, goal))
			.count() > next.len() / 2
}

// The learner must enter the voting history before promotion, or the replacement
// leaves only the retained replicas holding the volume. A learner that cannot be
// reached is unknown, never covered: Learning waits for it, and the coordinator's
// Learning deadline aborts a change whose learner never catches up.
fn phase_covered(state: &MaintainerState, key: &VolumeLogKey, goal: &Goal) -> bool {
	if let Some(delete) = state.deleting.get(key) {
		return delete.covers_replacement(&state.tablet.replica_set);
	}
	if state.unloading.contains_key(key)
		&& (super::super::unload::closed_through(state, key)
			.is_some_and(|cold| cold.volume_seq >= goal.committed_floor)
			|| super::super::unload::fenced_learning_cold(state, key)
				.is_some_and(|cold| goal.covers(cold)))
	{
		return true;
	}
	// A newer writer may cover this phase while an older close still owns
	// cleanup on a missing member. Its obsolete certificate cannot veto fresh
	// quorum evidence; conditional forgets cannot remove the newer prefix.
	next_covered(state, key, goal)
		&& (!matches!(state.tablet.replica_set.phase, TabletPhase::Learning(_))
			|| learner(state).is_none_or(|worker| covered(state, key, worker.as_bytes(), goal)))
}

/// Failed extra listings and redundant loads cannot veto a complete quorum proof.
/// Pending lifecycle requests still hold their barriers; sent loads retain their
/// uncertain outcomes and are never counted as coverage until observed InSync.
pub(super) fn ready_to_report(state: &MaintainerState) -> bool {
	let counts = state.operations.index().counts;
	discovered(state)
		&& state.pending.is_empty()
		// Uncertified unloads remain in the per-key uncovered index. Certified
		// closes retain their outstanding cleanup without blocking membership.
		&& counts.recover_volume == 0
		// An archive fence is a recovery that claims log replicas too; it is counted apart only
		// for its own budget.
		&& counts.archive_fence == 0
		&& counts.forget_orphan == 0
		&& state.membership_checks.evidence == Some(evidence(state))
		&& matches!(state.membership_checks.scan, Scan::Complete)
		&& state.membership_checks.dirty.is_empty()
		&& state.membership_checks.uncovered.is_empty()
		&& state.membership_goals.len() == state.loaded_volumes.len()
		&& maintainer_log::covers_destinations(state)
		// A pending delete can still be looking up a row outside the loaded volume index.
		&& state.deleting.values().all(|delete| delete.covers_replacement(&state.tablet.replica_set))
}

/// A membership operation selects existing bounded matching, without another recovery service.
pub(super) fn match_members(state: &mut MaintainerState, fx: &mut Effects) {
	match_members_inner(state, fx, false);
}

/// Runs bounded matching while a learner copy is in flight. A listed learner's copy
/// can itself complete the next quorum, so let it finish before recovering the same volume.
pub(super) fn match_members_while_copying(state: &mut MaintainerState, fx: &mut Effects) {
	match_members_inner(state, fx, true);
}

fn match_members_inner(
	state: &mut MaintainerState,
	fx: &mut Effects,
	skip_active_learner_copy: bool,
) {
	if !discovered(state)
		|| repair::active_jobs(state) >= state.config.tuning().max_repairs as usize
	{
		return;
	}
	// A recovery copies only to members a listing proved. While the learner has not
	// answered one, recovering a volume whose only gap is the learner would fence its
	// writer and still leave it uncovered, so such a volume waits for the listing.
	let learner_unlisted = matches!(state.tablet.replica_set.phase, TabletPhase::Learning(_))
		&& learner(state).is_some_and(|worker| !state.listed.contains(&worker));
	let after = state.membership_checks.matching_after.clone();
	let candidates: Vec<_> = state
		.membership_checks
		.uncovered
		.range((after.as_ref().map_or(Unbounded, Excluded), Unbounded))
		.take(CHECK_BUDGET)
		.cloned()
		.collect();
	state.membership_checks.matching_after = if candidates.len() == CHECK_BUDGET {
		candidates.last().cloned()
	} else {
		None
	};
	let active_learner_copy = |key: &VolumeLogKey| {
		skip_active_learner_copy
			&& !learner_unlisted
			&& learner(state).is_some_and(|target| {
				state
					.operations
					.index()
					.catch_up_learners
					.get(&target)
					.into_iter()
					.flatten()
					.any(|id| {
						matches!(
							state.operations.get(id),
							Some(Operation::CatchUp {
								key: copy_key,
								step: CopyStep::Load { .. }
									| CopyStep::Read(_)
									| CopyStep::Append { .. }
									| CopyStep::Match { .. },
								..
							}) if copy_key == key
						)
					})
			})
	};
	let selected = candidates.iter().find_map(|key| {
		let goal = state.membership_goals.get(key)?;
		let volume = state.loaded_volumes.get(key)?;
		if phase_covered(state, key, goal)
			|| (learner_unlisted && next_covered(state, key, goal))
			|| active_learner_copy(key)
			|| !lifecycle_eligible(state, key)
			|| goal.verification.as_ref().is_some_and(|barrier| {
				!poll::volume_refreshed(state, barrier)
			})
			// Give the existing writer one quiet interval to finish matching. This
			// deadline belongs to the membership goal, so continuous writes cannot
			// postpone required matching indefinitely.
			|| state.now_boot_ms < goal.match_after_boot_ms
			// A recovery client claims the volume, which fences its writer for good: a writer
			// never reopens itself. A writer that is still active matches the new members
			// itself, so only a quiet volume is recovered here. A volume whose claim names a
			// holder is quiet only once that holder has sent nothing for a whole holder check
			// interval, so a live writer that is merely idle keeps its claim. A held writer that has still not matched once the
			// goal's holder wait passes is recovered anyway: fencing one writer is bounded,
			// while a tablet left short of members is not.
			|| (state.now_boot_ms < volume.last_activity.saturating_add(quiet_after(state, volume))
				&& state.now_boot_ms < holder_wait_until(state, goal))
			|| !membership::quorum(&state.tablet.replica_set, |worker| {
				volume.members.get(worker).is_some_and(|r| r.status == Status::InSync)
			}) {
			return None;
		}
		volume
			.row(key)
			.filter(|row| row.status == FsVolumeStatus::Live)
			.map(|row| (key.clone(), row))
	});
	if let Some((key, row)) = selected {
		repair::recover(
			state,
			key,
			row,
			repair::RecoveryPurpose::Membership {
				grant_epoch: state.tablet.tablet_grant_epoch,
				replica_set_version: state.tablet.replica_set.tablet_replica_set_version,
			},
			fx,
		);
	}
}

/// Only a correlated, quorum-matched history may replace an uncommitted candidate goal.
pub(super) fn recovered(
	state: &mut MaintainerState,
	key: &VolumeLogKey,
	through: VolumeLogPosition,
	fx: &mut Effects,
) {
	let Some(goal) = state.membership_goals.get(key) else {
		return;
	};
	let target = goal.observed.volume_seq.max(goal.committed_floor);
	let floor = super::super::filesystem::known_committed(state, key)
		.max(
			state
				.loaded_volumes
				.get(key)
				.and_then(|v| v.row(key))
				.map_or(0, |r| r.cold.volume_seq),
		)
		// Preserve newly observed commitment within the candidate being replaced,
		// without chasing later commits beyond this phase's fixed prefix. Joint's
		// fresh old-majority barrier covers commits made after Learning's goal.
		.min(target)
		.max(goal.committed_floor);
	if through.volume_seq < floor {
		return;
	}
	let barrier = poll::refresh_volume(state, key.clone(), fx);
	let goal = state.membership_goals.get_mut(key).unwrap();
	goal.observed = VolumeLogPosition {
		volume_seq: through.volume_seq.min(target),
		client_epoch: through.client_epoch,
	};
	goal.committed_floor = floor;
	goal.verification = Some(barrier);
	mark(state, key);
}

/// How long a volume must go without client activity before membership recovery may claim
/// it. A held volume's activity moves only on opens, and the holder check keeps it loaded
/// while its holder is live, so it waits a holder check interval; a volume with no recorded
/// holder waits one repair interval.
pub(crate) fn quiet_after(state: &MaintainerState, volume: &LoadedVolume) -> u64 {
	match holders::holder(volume) {
		Some(_) => state
			.config
			.tuning()
			.holder_check_after_ms
			.max(state.config.tuning().repair_quiet_ms),
		None => state.config.tuning().repair_quiet_ms,
	}
}

/// A membership recovery of `key` finished, whatever its result. It fenced the writer it
/// found, so a writer the owner opens afterwards gets a fresh holder wait of its own before
/// recovery may claim the volume again; a failed or incomplete recovery must not turn into a
/// loop that fences every reopened writer.
pub(super) fn membership_recovery_finished(state: &mut MaintainerState, key: &VolumeLogKey) {
	let wait_until = state
		.now_boot_ms
		.saturating_add(state.config.tuning().membership_holder_wait_ms);
	if let Some(goal) = state.membership_goals.get_mut(key) {
		goal.holder_wait_until_boot_ms = wait_until;
	}
}

/// Cleans up minority leftovers blocking `Learning` or `Joint` progress without waiting for
/// the phase deadline or permanently wedging `Joint`:
/// 1. Loads missing cold records (`StopProof`) for uncovered voter minorities so their cold
///    coverage or absence can be proved.
/// 2. Queues trims for minorities lagging an already-durable cold row.
/// 3. In `Learning`: hands proven cold-only minorities, uncommitted minorities, and stale
///    learner-only replicas to orphan cleanup (after `goal.match_after_boot_ms`).
/// 4. In `Joint` (once `promotion::all_members_observed` proves every member in `members ∪ next`
///    answered post-fence):
///    - Proven uncommitted creates with NEITHER an `old` (`members`) NOR a `next` present
///      majority (`StoredRow::Absent`, zero cold/committed) are unconditionally forgotten.
///    - Absent-row volumes where `old` (`members`) holds an intact `InSync` majority at
///      `(0, 0, 0)` (create could have been acknowledged before `Joint`) flush their initial
///      `Live(cold=0)` row to cold storage rather than forgetting unconditionally.
///    - Cold-covered missing-dual-quorum volumes (`StoredRow::Present(Live)`) start a fenced
///      `UnloadReason::JointMinority` unload after `goal.match_after_boot_ms` and holder grace.
pub(super) fn cleanup_membership_minorities(state: &mut MaintainerState, fx: &mut Effects) {
	if !discovered(state) {
		return;
	}
	let is_joint = match state.tablet.replica_set.phase {
		TabletPhase::Learning(_) => false,
		TabletPhase::Joint(_) => {
			if !promotion::all_members_observed(state) {
				return;
			}
			true
		}
		TabletPhase::Stable => return,
	};
	let lower = if is_joint {
		state
			.membership_checks
			.joint_cleanup_after
			.as_ref()
			.map_or(Unbounded, Excluded)
	} else {
		Unbounded
	};
	let candidates: Vec<_> = state
		.membership_checks
		.uncovered
		.range((lower, Unbounded))
		.take(CHECK_BUDGET)
		.cloned()
		.collect();
	if is_joint {
		state.membership_checks.joint_cleanup_after = if candidates.len() == CHECK_BUDGET {
			candidates.last().cloned()
		} else {
			None
		};
	}
	let mut load_records = Vec::new();
	let mut trim_keys = Vec::new();
	let mut abandoned_keys = Vec::new();
	let mut forget_keys = Vec::new();
	let mut flush_zero_keys = Vec::new();
	let mut joint_unload_keys = Vec::new();
	for key in candidates {
		let Some(volume) = state.loaded_volumes.get(&key) else {
			continue;
		};
		if state.operations.index().forget_orphans.contains_key(&key) {
			continue;
		}
		if !is_joint
			&& (super::super::opening::stale_learner_only(state, &key, volume).is_some()
				|| super::super::opening::learning_cleanup_orphan(state, &key, volume))
		{
			forget_keys.push(key);
			continue;
		}
		if is_joint && super::super::opening::joint_cleanup_orphan(state, &key, volume) {
			forget_keys.push(key);
			continue;
		}
		if !lifecycle_eligible(state, &key)
			|| volume.creation.is_some()
			|| volume.unacknowledged_cold_open.is_some()
			|| volume.abandoned_create
			|| volume.is_deleted()
			|| state.deleting.contains_key(&key)
			|| state.deletion_candidates.contains(&key)
			|| super::super::unload::store_busy(state, &key)
			|| super::super::unload::forgetting(state, &key)
			|| filesystem::is_record_missing(state, &key)
			|| super::super::maintainer_log::replay::pending_for(state, &key.0.volume_key)
			|| super::super::operator_repair::claims::holds(state, &key)
			|| state.operations.index().loads.contains_key(&key)
			|| membership::quorum(&state.tablet.replica_set, |worker| {
				volume.members.contains_key(worker)
			}) {
			continue;
		}
		if !is_joint {
			let has_intact_voter = state.tablet.replica_set.members.iter().any(|member| {
				let worker = WorkerId::from_bytes(*member);
				volume.members.get(&worker).is_some_and(|replica| {
					replica.status != Status::Deleted && !replica.lost_entries
				})
			});
			let empty_all_listed =
				volume.members.is_empty() && super::super::opening::all_voters_listed(state);
			if !has_intact_voter && !empty_all_listed {
				continue;
			}
			match &volume.stored_row {
				super::super::StoredRow::Unknown => {
					load_records.push(key);
				}
				super::super::StoredRow::Absent => {
					if super::super::opening::is_proven_uncommitted_minority(state, &key, volume) {
						abandoned_keys.push(key);
					}
				}
				super::super::StoredRow::Present(row)
					if row.status == FsVolumeStatus::Live
						&& row.volume_incarnation == key.0.volume_incarnation =>
				{
					let needs_trim = volume.members.values().any(|replica| {
						replica.status != Status::Deleted
							&& !replica.lost_entries
							&& replica.cold.volume_seq < row.cold.volume_seq
							&& replica.appended.volume_seq <= row.cold.volume_seq
					});
					if needs_trim {
						trim_keys.push(key);
					}
				}
				super::super::StoredRow::Present(_) | super::super::StoredRow::Lost => {}
			}
		} else {
			if volume
				.members
				.values()
				.any(|replica| replica.status == Status::Deleted || replica.lost_entries)
			{
				continue;
			}
			match &volume.stored_row {
				super::super::StoredRow::Unknown => {
					load_records.push(key);
				}
				super::super::StoredRow::Absent => {
					let frontier = promotion::frontier_position(state, &key);
					if super::super::opening::is_proven_uncommitted_minority(state, &key, volume) {
						abandoned_keys.push(key);
					} else if state.unloading.get(&key).is_none_or(|unload| {
						!super::super::unload::awaiting_close_notices(state, unload)
					}) && !volume.members.is_empty()
						&& frontier.volume_seq == 0
						&& frontier.client_epoch == 0
						&& filesystem::known_committed(state, &key) == 0
						&& filesystem::committed_prefix(state, &key).volume_seq == 0
						&& state
							.tablet
							.replica_set
							.members
							.iter()
							.filter(|member| {
								volume
									.members
									.get(&WorkerId::from_bytes(**member))
									.is_some_and(|replica| {
										replica.status == Status::InSync && !replica.lost_entries
									})
							})
							.count() > state.tablet.replica_set.members.len() / 2
						&& volume.members.values().all(|replica| {
							replica.status != Status::Deleted
								&& !replica.lost_entries && replica.appended.volume_seq == 0
								&& replica.appended.client_epoch == 0
								&& replica.cold.volume_seq == 0
								&& replica.cold.client_epoch == 0
								&& replica.known_committed_volume_seq == 0
						}) {
						flush_zero_keys.push(key);
					}
				}
				super::super::StoredRow::Present(row)
					if !state.unloading.contains_key(&key)
						&& super::super::unload::joint_cold_row_covers(
							state, &key, volume, row,
						) =>
				{
					let needs_trim = volume
						.members
						.values()
						.any(|replica| replica.cold.volume_seq < row.cold.volume_seq);
					if needs_trim {
						trim_keys.push(key);
					} else if let Some(goal) = state.membership_goals.get(&key) {
						let wait_until = if holders::holder(volume).is_some() {
							goal.match_after_boot_ms()
								.max(holder_wait_until(state, goal))
						} else {
							goal.match_after_boot_ms().max(
								volume
									.last_activity
									.saturating_add(quiet_after(state, volume)),
							)
						};
						if state.now_boot_ms >= wait_until {
							joint_unload_keys.push(key);
						}
					}
				}
				super::super::StoredRow::Present(_) | super::super::StoredRow::Lost => {}
			}
		}
	}
	for key in load_records {
		filesystem::load_stop_record(state, key);
	}
	for key in trim_keys {
		super::super::cold::queue_lagging_trims(state, &key);
	}
	for key in flush_zero_keys {
		if filesystem::owns(state, &key) {
			filesystem::request_due_flush(state, &key, fx);
		} else {
			if state.pending_rows.push_back(key) {
				super::super::cold_pass::row_queued(state, fx);
			}
			super::super::store::queue_cold_pass(state);
		}
	}
	for key in joint_unload_keys {
		if let Some(id) = state.volume_keys.find(&key) {
			holders::unpark(&mut state.held_volumes, id);
		}
		super::super::unload::begin(
			state,
			key,
			super::super::unload::UnloadReason::JointMinority,
		);
	}
	if !abandoned_keys.is_empty() {
		for key in &abandoned_keys {
			if state.unloading.contains_key(key) {
				super::super::unload::cancel(state, key, fx);
			}
			if let Some(id) = state.volume_keys.find(key) {
				holders::unpark(&mut state.held_volumes, id);
			}
			state.release_initial_entries(key);
			if let Some(volume) = state.loaded_volumes.get_mut(key) {
				volume.abandoned_create = true;
			}
			state.orphan_backlog.insert(key.clone());
		}
		super::super::opening::collect_orphans(
			state,
			"uncommitted_minority",
			super::super::opening::OrphanScan::Volumes(abandoned_keys),
			fx,
		);
		fx.arm_timer_after(
			crate::tablet_maintainer_machine::types::MaintainerTimer::OrphanSweep,
			state.config.tuning().retry_ms,
		);
	}
	if !forget_keys.is_empty() {
		for key in &forget_keys {
			if let Some(id) = state.volume_keys.find(key) {
				holders::unpark(&mut state.held_volumes, id);
			}
		}
		super::super::opening::collect_orphans(
			state,
			if is_joint {
				"joint_minority"
			} else {
				"learning_minority"
			},
			super::super::opening::OrphanScan::Volumes(forget_keys),
			fx,
		);
	}
}

/// Promotes cold-covered `Repairing` voters on uncovered `Learning` or `Joint` volumes when a
/// voting quorum is present without an `InSync` quorum.
pub(super) fn repair_cold_voters(state: &mut MaintainerState, fx: &mut Effects) {
	if !discovered(state)
		|| !matches!(
			state.tablet.replica_set.phase,
			TabletPhase::Learning(_) | TabletPhase::Joint(_)
		) {
		return;
	}
	let candidates: Vec<_> = state
		.membership_checks
		.uncovered
		.iter()
		.take(CHECK_BUDGET)
		.cloned()
		.collect();
	if candidates.is_empty() {
		return;
	}
	super::super::member_repair::repair_cold_voters_for_keys(state, &candidates, fx);
}

/// Resets membership catch-up stall tracking once the phase becomes ready to report.
pub(super) fn reset_stall_progress(state: &mut MaintainerState) {
	state.membership_checks.stall_log = StallLog::default();
}

/// Emits a throttled warning with sample diagnostics when uncovered volumes remain non-empty
/// and non-decreasing for at least `LEARNING_STALL_WARN_AFTER_MS`.
pub(super) fn record_stall_progress(state: &mut MaintainerState, emit_logs: bool) {
	let count = state.membership_checks.uncovered.len();
	if count == 0 {
		reset_stall_progress(state);
		return;
	}
	let now = state.now_boot_ms;
	let stall = &mut state.membership_checks.stall_log;
	if stall.stalled_since_boot_ms.is_none() || count < stall.uncovered {
		stall.uncovered = count;
		stall.stalled_since_boot_ms = Some(now);
		stall.last_warned_boot_ms = None;
		return;
	}
	let stalled_since = stall.stalled_since_boot_ms.expect("stalled timestamp");
	let stalled_ms = now.saturating_sub(stalled_since);
	if stalled_ms < LEARNING_STALL_WARN_AFTER_MS
		|| stall
			.last_warned_boot_ms
			.is_some_and(|last| now.saturating_sub(last) < LEARNING_STALL_WARN_INTERVAL_MS)
	{
		return;
	}
	stall.last_warned_boot_ms = Some(now);
	if !emit_logs {
		return;
	}

	let learner_worker = super::learner(state);
	let samples: Vec<String> = state
		.membership_checks
		.uncovered
		.iter()
		.take(LEARNING_STALL_SAMPLE_LIMIT)
		.map(|key| format_stall_sample(state, key, learner_worker.as_ref()))
		.collect();
	tracing::warn!(
		tablet_id = %uuid::Uuid::from_bytes(state.tablet.id),
		tablet_replica_set_version = state.tablet.replica_set.tablet_replica_set_version,
		phase = ?state.tablet.replica_set.phase,
		uncovered = count,
		stalled_ms,
		samples = ?samples,
		"tablet maintainer membership catch-up stalled with uncovered volumes"
	);
}

fn format_stall_sample(
	state: &MaintainerState,
	key: &VolumeLogKey,
	learner_worker: Option<&WorkerId>,
) -> String {
	let skip_reason = stall_skip_reason(state, key);
	let hash = uuid::Uuid::from_bytes(depot_types::partition_key_hash(&key.0.volume_key));
	let inc = uuid::Uuid::from_bytes(key.0.volume_incarnation);
	let Some(volume) = state.loaded_volumes.get(key) else {
		return format!("hash={hash} inc={inc} reason={skip_reason}");
	};
	let stored_row = match &volume.stored_row {
		super::super::StoredRow::Unknown => "unknown".to_owned(),
		super::super::StoredRow::Absent => "absent".to_owned(),
		super::super::StoredRow::Lost => "lost".to_owned(),
		super::super::StoredRow::Present(row) => match row.status {
			FsVolumeStatus::Live => format!("live(cold={})", row.cold.volume_seq),
			FsVolumeStatus::Deleted => format!("deleted(cold={})", row.cold.volume_seq),
		},
	};
	let fmt_member = |worker: &WorkerId| match volume.members.get(worker) {
		Some(r) => format!(
			"{}:{:?}(app={},cold={},lost_entries={})",
			worker, r.status, r.appended.volume_seq, r.cold.volume_seq, r.lost_entries
		),
		None => format!("{worker}:absent"),
	};
	let voters: Vec<String> = state
		.tablet
		.replica_set
		.members
		.iter()
		.map(|id| fmt_member(&WorkerId::from_bytes(*id)))
		.collect();
	let learner_desc = learner_worker
		.map(fmt_member)
		.unwrap_or_else(|| "none".to_owned());
	format!(
		"hash={hash} inc={inc} reason={skip_reason} stored_row={stored_row} voters=[{}] learner={learner_desc}",
		voters.join(", ")
	)
}

fn stall_skip_reason(state: &MaintainerState, key: &VolumeLogKey) -> &'static str {
	let Some(volume) = state.loaded_volumes.get(key) else {
		return "missing_loaded_volume";
	};
	if state.blocked_copies.contains_key(key) {
		return "blocked_copy";
	}
	if super::holds_key(state, &key.0.volume_key) {
		return "copy_in_flight";
	}
	if state.pending_trims.contains_key(key) {
		return "pending_trim";
	}
	if state.pending.contains_key(&key.0.volume_key) {
		return "pending_open";
	}
	if super::super::unload::blocks_replica_repair(state, key) {
		return "unloading";
	}
	if super::super::deletion::holds_key(state, &key.0.volume_key) {
		return "deleting";
	}
	if super::super::forks::holds_key(state, &key.0.volume_key) {
		return "fork_held";
	}
	if super::super::repair::holds_key(state, &key.0.volume_key) {
		return "repair_in_flight";
	}
	if state.operations.index().forget_orphans.contains_key(key) {
		return "forget_orphan_in_flight";
	}
	if !super::eligible(state, key) {
		return "lifecycle_held";
	}
	if !membership::quorum(&state.tablet.replica_set, |w| {
		volume
			.members
			.get(w)
			.is_some_and(|r| r.status == Status::InSync)
	}) {
		return "not_in_sync_quorum";
	}
	if volume
		.row(key)
		.is_none_or(|row| row.status != FsVolumeStatus::Live)
	{
		return "no_live_row";
	}
	if matches!(state.tablet.replica_set.phase, TabletPhase::Learning(_))
		&& super::learner(state).is_some_and(|worker| !state.listed.contains(&worker))
	{
		return "learner_unlisted";
	}
	if state.membership_goals.get(key).is_some_and(|goal| {
		goal.verification
			.as_ref()
			.is_some_and(|b| !poll::volume_refreshed(state, b))
	}) {
		return "awaiting_verification";
	}
	"awaiting_match_or_copy"
}
