//! Automatic re-grant of tablets whose maintainer left storage discovery.
//!
//! This existing failover path is distinct from a voluntary owner handoff. Storage
//! discovery lists Active workers; Engine keeps a graceful owner Active until its
//! durable stop permit, joins its storage services, then publishes topology Draining.
//! This path retains its existing missing-from-Active policy; the hint is not itself
//! new proof of an expired lease. Voluntary commands cannot borrow that failover
//! authority just because their source is absent from a hint.
//! Replicas are never moved here.

use super::{GrantAuthority, grant_authorized, reconfiguration};
use crate::tablet_coordinator_machine::types::StopTopology;
use rivet_data::generated::depot_tablet_manifest_v1::{Tablet, TabletManifest};
use std::collections::{BTreeMap, BTreeSet};

/// Re-grants applied to one manifest copy.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Regrants {
	pub granted: u64,
	/// Tablets whose maintainer is gone and that have no eligible live member.
	pub no_member: BTreeSet<[u8; 16]>,
}

/// A live member of `tablet` that may maintain it, other than `leaving`. Prefer non-stopping
/// workers, then the fewest grants in `manifest`, then the lowest worker ID. Ordinary placement excludes
/// stopping workers; all targets must advertise readable tablet versions.
/// A readiness-authorized stop may temporarily use a later pending stop; strictly
/// increasing intent order prevents cycles when every worker drains together.
pub(super) fn least_loaded_target(
	manifest: &TabletManifest,
	tablet: &Tablet,
	leaving: &[u8; 16],
	discovery: &StopTopology,
	available: Option<&BTreeMap<[u8; 16], crate::tablet_coordinator_machine::placement::Worker>>,
	stop_handoff: bool,
) -> Option<[u8; 16]> {
	tablet
		.replica_set
		.members
		.iter()
		.filter(|worker| {
			*worker != leaving
				&& reconfiguration::may_maintain(tablet, worker)
				&& discovery.workers.contains_key(*worker)
				&& super::versions::readable(tablet, worker, Some(discovery))
				&& available.is_none_or(|available| {
					available.get(*worker).is_some_and(|observed| {
						tablet.replica_set.disks.iter().any(|disk| {
							disk.worker_id == **worker
								&& disk.disk_incarnation == observed.disk_incarnation
						})
					})
				}) && !manifest.stopping.iter().any(|entry| {
				&entry.worker_id == *worker
					&& !(stop_handoff && pending_stop_successor(manifest, leaving, worker))
			})
		})
		.min_by_key(|worker| {
			let grants = manifest
				.tablets
				.iter()
				.filter(|tablet| tablet.maintainer == Some(**worker))
				.count();
			(
				manifest
					.stopping
					.iter()
					.any(|entry| entry.worker_id == **worker),
				grants,
				**worker,
			)
		})
		.copied()
}

/// Pending workers remain Active until a durable permit. A stopped-owner-ready
/// handoff may use one later in the durable drain order; it must never point back
/// to an earlier drain or to a process already permitted to exit.
pub(super) fn pending_stop_successor(
	manifest: &TabletManifest,
	source: &[u8; 16],
	target: &[u8; 16],
) -> bool {
	let stop = |worker: &[u8; 16]| {
		manifest
			.stopping
			.iter()
			.find(|entry| &entry.worker_id == worker && entry.permitted_at.is_none())
	};
	match (stop(source), stop(target)) {
		(Some(source), Some(target)) => {
			(source.requested_at, source.worker_id) < (target.requested_at, target.worker_id)
		}
		_ => false,
	}
}

/// Moves every grant held by a worker missing from `discovery`, or by a listed worker that
/// cannot read the tablet's version marks, to its least-loaded live member that can. An
/// owner that cannot read its tablet refuses to open it, so leaving the grant would keep the
/// tablet down. Frozen parents retain their split identities across regrant. A retained stop
/// intent excludes destinations; it must not suppress failover away from an absent owner.
pub(super) fn regrant(
	manifest: &mut TabletManifest,
	discovery: &StopTopology,
	available: Option<&BTreeMap<[u8; 16], crate::tablet_coordinator_machine::placement::Worker>>,
	requested_at: i64,
) -> Regrants {
	let mut regrants = Regrants::default();
	let orphaned: Vec<([u8; 16], [u8; 16])> = manifest
		.tablets
		.iter()
		.filter_map(|tablet| {
			let maintainer = tablet.maintainer?;
			let orphaned = !discovery.workers.contains_key(&maintainer)
				|| !super::versions::readable(tablet, &maintainer, Some(discovery));
			match orphaned {
				true => Some((tablet.id, maintainer)),
				false => None,
			}
		})
		.collect();
	for (tablet_id, maintainer) in orphaned {
		let Some(tablet) = manifest
			.tablets
			.iter()
			.find(|tablet| tablet.id == tablet_id)
		else {
			continue;
		};
		let Some(target) =
			least_loaded_target(manifest, tablet, &maintainer, discovery, available, false)
		else {
			regrants.no_member.insert(tablet_id);
			continue;
		};
		match grant_authorized(
			manifest,
			tablet_id,
			target,
			requested_at,
			GrantAuthority::OwnerMissing,
		) {
			Ok(true) => regrants.granted += 1,
			Ok(false) | Err(_) => {
				regrants.no_member.insert(tablet_id);
			}
		}
	}
	regrants
}

fn disk_matches(
	tablet: &Tablet,
	worker: &[u8; 16],
	available: &BTreeMap<[u8; 16], crate::tablet_coordinator_machine::placement::Worker>,
) -> bool {
	available.get(worker).is_some_and(|observed| {
		tablet.replica_set.disks.iter().any(|disk| {
			disk.worker_id == *worker && disk.disk_incarnation == observed.disk_incarnation
		})
	})
}

fn has_live_quorum(
	tablet: &Tablet,
	available: &BTreeMap<[u8; 16], crate::tablet_coordinator_machine::placement::Worker>,
) -> bool {
	let majority = |members: &[[u8; 16]]| {
		members
			.iter()
			.filter(|worker| disk_matches(tablet, worker, available))
			.count() * 2
			> members.len()
	};
	majority(&tablet.replica_set.members)
		&& match &tablet.replica_set.phase {
			rivet_data::generated::shared_depot_types_v1::TabletPhase::Joint(joint) => {
				majority(&joint.next)
			}
			rivet_data::generated::shared_depot_types_v1::TabletPhase::Stable
			| rivet_data::generated::shared_depot_types_v1::TabletPhase::Learning(_) => true,
		}
}

/// Moves one stale-disk owner's grant to a surviving member with an assigned-disk
/// quorum. The caller retains the full V2 handoff barrier for the live owner. Trying
/// one grant at a time lets ready tablets proceed independently of an unready one.
pub(super) fn regrant_replaced_disk_owner(
	manifest: &mut TabletManifest,
	discovery: &StopTopology,
	input: &crate::tablet_coordinator_machine::placement::Input,
	retry_priority: impl Fn(&Tablet) -> Option<u64>,
	requested_at: i64,
) -> Option<([u8; 16], u64)> {
	let mut mismatched: Vec<_> = manifest
		.tablets
		.iter()
		.filter_map(|tablet| {
			let maintainer = tablet.maintainer?;
			if !discovery.workers.contains_key(&maintainer)
				|| !input.disk_replaced(tablet, &maintainer)
				|| manifest
					.stopping
					.iter()
					.any(|entry| entry.worker_id == maintainer)
				|| !has_live_quorum(tablet, &input.available)
			{
				return None;
			}
			let priority = retry_priority(tablet)?;
			Some((priority, tablet.id, tablet.tablet_grant_epoch, maintainer))
		})
		.collect();
	mismatched.sort_unstable();
	for (_, tablet_id, grant_epoch, maintainer) in mismatched {
		let Some(tablet) = manifest
			.tablets
			.iter()
			.find(|tablet| tablet.id == tablet_id)
		else {
			continue;
		};
		let Some(target) = least_loaded_target(
			manifest,
			tablet,
			&maintainer,
			discovery,
			Some(&input.available),
			false,
		) else {
			continue;
		};
		if grant_authorized(
			manifest,
			tablet_id,
			target,
			requested_at,
			GrantAuthority::Ordinary,
		) == Ok(true)
		{
			return Some((tablet_id, grant_epoch));
		}
	}
	None
}
