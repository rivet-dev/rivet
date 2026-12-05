//! Deterministic tests of opens of a volume whose create reached fewer members than a quorum.
//!
//! Each maintainer runs as the real state machine, one event at a time. Its replica requests
//! are answered by small in-memory shards that apply depot-log's own replica rules
//! (`LoadedVolumeReplica`) the way the log shard admits them. Timers never fire: every step
//! below is driven by an explicit event, so each run is exact.

use crate::tablet_maintainer_machine::{
	Effects, TabletMaintainerMachine,
	effect::MaintainerEffect,
	event::MaintainerEvent,
	state::{MaintainerPhase, MaintainerState},
	types::{MaintainerConfig, MaintainerTimer, OpId, OpenMode, OpenVolume, RequestId},
};
use depot_fs_core::forks::LifecycleLookup;
use depot_log::log_shard_machine::state::loaded_volume_replica::{
	LoadedVolumeReplica, ReplicaChange,
};
use depot_types::VolumeLogKey;
use rivet_data::generated::shared_depot_fs_v2::FsVolumeRecord;
use rivet_data::generated::{
	depot_client_protocol_v2::{ClientResponse, VolumeRejectResponse},
	depot_log_shard_v1::{
		PayloadCodec, PayloadWrite, StateFrame, VolumeLogEntry, VolumeLogEntryBody,
		VolumeLogReplicaState,
	},
	depot_storage_worker_protocol_v1::{
		self as wire, RejectResponse, StorageWorkerRequest, StorageWorkerResponse,
	},
	depot_tablet_manifest_v1::Tablet,
	shared_depot_types_v1::{
		ClientIdentity, PartitionKeyHashRange, StorageWorkerDisk, TabletPhase, TabletReplicaSet,
		VolumeLogPosition, VolumeLogReplicaStatus,
	},
};
use rivet_env::Clocks;
use rivet_state_machine::{Entropy, Event};
use rivet_state_machine_ephemeral::{EphemeralStateMachine, RuntimeEffect, RuntimeEvent};
use rivet_topology::worker::WorkerId;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

const TABLET_ID: [u8; 16] = [7; 16];

fn worker(n: u8) -> WorkerId {
	WorkerId::from_bytes([n; 16])
}

fn disk(n: u8) -> [u8; 16] {
	[0xD0 | n; 16]
}

fn volume_key() -> depot_types::VolumeKey {
	depot_types::VolumeKey {
		partition_key: vec![0xA5; 32].into(),
		name: Some(vec![0x5A; 32].into()),
	}
}

fn tablet(grant: u64) -> Tablet {
	Tablet {
		id: TABLET_ID,
		hash_range: PartitionKeyHashRange {
			start: [0; 16],
			end: None,
		},
		maintainer: Some(*worker(1).as_bytes()),
		tablet_grant_epoch: grant,
		granted_at: 0,
		replica_set: TabletReplicaSet {
			disks: (1..=3)
				.map(|n| StorageWorkerDisk {
					worker_id: *worker(n).as_bytes(),
					disk_incarnation: disk(n),
				})
				.collect(),
			tablet_replica_set_version: 1,
			members: (1..=3).map(|n| *worker(n).as_bytes()).collect(),
			phase: TabletPhase::Stable,
		},
		phase_started_at: 0,
		split: None,
		parent_tablet_id: None,
		parent_range_start: None,
		version_marks: Vec::new(),
	}
}

/// One member's log shard: its replicas, held by depot-log's replica rules. The creation
/// evidence is opaque to those rules and kept beside each replica, as the shard's state frame
/// keeps it.
#[derive(Default)]
struct Shard {
	replicas: BTreeMap<VolumeLogKey, (LoadedVolumeReplica, Option<vbare::Bytes>)>,
	next_incarnation: u8,
	/// Replicas corruption recovery emptied; they report `lost_entries` and refuse forgets.
	lost: BTreeSet<VolumeLogKey>,
	/// Entries a replica gains, under its current claim, right before the next forget of it
	/// arrives.
	gain_before_forget: bool,
}

impl Shard {
	fn state(&self, key: &VolumeLogKey) -> Option<VolumeLogReplicaState> {
		self.replicas.get(key).map(|(replica, creation)| {
			let mut state = replica.state().clone();
			state.creation = creation.clone();
			state.lost_entries = self.lost.contains(key);
			state
		})
	}

	fn answer(
		&mut self,
		worker: &WorkerId,
		request: StorageWorkerRequest,
	) -> Option<StorageWorkerResponse> {
		match request {
			StorageWorkerRequest::ListTabletReplicasRequest(_) => {
				let replicas = self
					.replicas
					.keys()
					.map(|key| StateFrame {
						volume_log_key: key.0.clone(),
						state: self.state(key).expect("listed replica"),
					})
					.collect();
				Some(StorageWorkerResponse::ListTabletReplicasResponse(
					wire::ListTabletReplicasResponse {
						tablet_replica_set_version: 1,
						disk_incarnation: disk(worker.as_bytes()[0]),
						replicas,
					},
				))
			}
			StorageWorkerRequest::LoadVolumeRequest(load) => {
				let wire::ReplicaRequestHeader::MaintainerRequestHeader(header) = &load.header
				else {
					return None;
				};
				let key = VolumeLogKey(header.volume_log_key.clone());
				if key.0.volume_key != volume_key() {
					return None;
				}
				match self.replicas.get_mut(&key) {
					// An open of a loaded replica claims it for the opener; a refused claim
					// leaves it unchanged.
					Some((replica, _)) => {
						if let Some(open) = &load.open_claim {
							let _ = replica.claim_granted(&open.client, open.holder.as_ref());
						}
					}
					None => {
						self.next_incarnation += 1;
						let mut replica = LoadedVolumeReplica::new(
							key.clone(),
							[self.next_incarnation; 16],
							load.cold.clone(),
							load.status.clone(),
						);
						// A copied fence: the shard writes it with the new replica's state.
						if let Some(client) = load.claimed_client.clone() {
							replica
								.trim(load.cold.clone(), Some(client))
								.expect("copied claim");
						}
						let claimed = load.open_claim.as_ref().and_then(|open| {
							replica
								.claim_granted(&open.client, open.holder.as_ref())
								.ok()
								.map(|_| open.client.clone())
						});
						// A create claimed for its opener carries the opener's first entries.
						if let Some(client) = claimed
							&& !load.initial_entries.is_empty()
						{
							let previous = replica.state().appended.clone();
							replica
								.append(&client, previous, load.initial_entries.clone(), 0)
								.expect("initial entries extend the created replica");
						}
						self.replicas
							.insert(key.clone(), (replica, load.creation.clone()));
					}
				}
				Some(StorageWorkerResponse::ReplicaStateResponse(
					wire::ReplicaStateResponse {
						state: self.state(&key).expect("loaded replica"),
					},
				))
			}
			StorageWorkerRequest::ForgetVolumeRequest(forget) => {
				let wire::ReplicaRequestHeader::MaintainerRequestHeader(header) = &forget.header
				else {
					return None;
				};
				let key = VolumeLogKey(header.volume_log_key.clone());
				if key.0.volume_key != volume_key() {
					return None;
				}
				if self.gain_before_forget
					&& let Some((replica, _)) = self.replicas.get_mut(&key)
				{
					let client = replica.state().claimed_client.clone().expect("claimed");
					let previous = replica.state().appended.clone();
					replica
						.append(
							&client,
							previous.clone(),
							vec![entry(previous.volume_seq + 1, client.client_epoch)],
							0,
						)
						.expect("gained entry");
				}
				let state = self.state(&key);
				let Some((replica, _)) = self.replicas.get_mut(&key) else {
					return Some(StorageWorkerResponse::RejectResponse(
						RejectResponse::VolumeNotLoaded,
					));
				};
				let state = state.expect("loaded replica");
				let claim_changed = forget.expected_appended.is_some()
					&& state.status != VolumeLogReplicaStatus::Deleted
					&& state.claimed_client != forget.expected_claim;
				let lost = forget.expected_appended.is_some() && self.lost.contains(&key);
				if claim_changed || lost {
					return Some(StorageWorkerResponse::RejectResponse(
						RejectResponse::AppendedMismatch(wire::AppendedMismatch { state }),
					));
				}
				match replica.forget(forget.expected_appended.clone()) {
					Ok(ReplicaChange::Removed) => {
						self.replicas.remove(&key);
						Some(StorageWorkerResponse::ReplicaStateResponse(
							wire::ReplicaStateResponse { state },
						))
					}
					Ok(_) => unreachable!("forget removes or refuses"),
					Err(reason) => Some(StorageWorkerResponse::RejectResponse(reason)),
				}
			}
			StorageWorkerRequest::TrimRequest(trim) => {
				let wire::ReplicaRequestHeader::MaintainerRequestHeader(header) = &trim.header
				else {
					return None;
				};
				let key = VolumeLogKey(header.volume_log_key.clone());
				let (replica, _) = self.replicas.get_mut(&key)?;
				replica
					.trim(trim.cold.clone(), trim.claimed_client.clone())
					.expect("trim");
				Some(StorageWorkerResponse::ReplicaStateResponse(
					wire::ReplicaStateResponse {
						state: self.state(&key).expect("loaded replica"),
					},
				))
			}
			// The maintainer log, status polls and the rest are not part of these runs; they
			// stay unanswered.
			_ => None,
		}
	}
}

fn entry(volume_seq: u64, client_epoch: u64) -> VolumeLogEntry {
	VolumeLogEntry {
		written_at_unix_ms: 1,
		volume_seq,
		client_epoch,
		body: VolumeLogEntryBody::PayloadWrite(write(volume_seq)),
	}
}

fn write(n: u64) -> PayloadWrite {
	PayloadWrite {
		payload_family: 0,
		payload_version: 0,
		client_seq: n,
		request_id: [n as u8; 16],
		payload_digest: [n as u8; 16],
		codec: PayloadCodec::None,
		payload: vec![n as u8; 64].into(),
	}
}

/// Three members' shards and the one-way links between them and the maintainer's worker.
struct Cluster {
	shards: BTreeMap<WorkerId, Shard>,
	/// Members whose shard does not answer: down, or cut from the maintainer.
	unreachable: BTreeSet<WorkerId>,
}

impl Cluster {
	fn new() -> Self {
		Self {
			shards: (1..=3).map(|n| (worker(n), Shard::default())).collect(),
			unreachable: BTreeSet::new(),
		}
	}

	fn shard(&mut self, n: u8) -> &mut Shard {
		self.shards.get_mut(&worker(n)).expect("member")
	}
}

/// One maintainer lifetime under one tablet grant.
struct Maintainer {
	state: MaintainerState,
	now: u64,
	seed: u8,
	requests: VecDeque<(OpId, WorkerId, StorageWorkerRequest)>,
	row_reads: Vec<OpId>,
	replies: Vec<(RequestId, ClientResponse)>,
	/// Every forget this lifetime sent, by member.
	forgets: Vec<WorkerId>,
	next_request: u64,
}

impl Maintainer {
	/// Opens the tablet under `grant`, lists every reachable member and serves. The maintainer
	/// log's own recovery is outside these runs, so serving starts once the listing completes.
	fn serving(grant: u64, cluster: &mut Cluster) -> Self {
		let mut state = MaintainerState::new(tablet(grant), MaintainerConfig::default())
			.expect("valid assignment");
		let clocks = Clocks {
			boot_ms: 1_000,
			unix_ms: 1_000,
		};
		let mut fx = Effects::new(clocks);
		TabletMaintainerMachine::start(&mut state, clocks, Entropy([grant as u8; 32]), &mut fx);
		let mut maintainer = Self {
			state,
			now: 1_000,
			seed: grant as u8,
			requests: VecDeque::new(),
			row_reads: Vec::new(),
			replies: Vec::new(),
			forgets: Vec::new(),
			next_request: 1,
		};
		let open_cold = fx
			.drain()
			.into_iter()
			.find_map(|effect| match effect {
				RuntimeEffect::Execute(MaintainerEffect::OpenColdRequest { op_id, .. }) => {
					Some(op_id)
				}
				_ => None,
			})
			.expect("store open");
		maintainer.deliver(MaintainerEvent::OpenColdResponse {
			op_id: open_cold,
			result: Ok(None),
		});
		maintainer.run(cluster);
		assert_eq!(
			maintainer.state.listed.len(),
			3,
			"every member answered the listing"
		);
		maintainer.state.phase = MaintainerPhase::Serving;
		maintainer
	}

	fn deliver(&mut self, body: MaintainerEvent) {
		self.deliver_runtime(RuntimeEvent::Input(body));
	}

	/// Fires the open's own deadline timer.
	fn expire(&mut self, request_id: RequestId) {
		self.deliver_runtime(RuntimeEvent::Timer(MaintainerTimer::OpenRequest(
			request_id,
		)));
	}

	fn deliver_runtime(&mut self, body: RuntimeEvent<MaintainerEvent, MaintainerTimer>) {
		self.now += 1;
		self.seed = self.seed.wrapping_add(1);
		let clocks = Clocks {
			boot_ms: self.now,
			unix_ms: self.now as i64,
		};
		let mut fx = Effects::new(clocks);
		TabletMaintainerMachine::on_event(
			&mut self.state,
			Event {
				now: clocks,
				entropy: Entropy([self.seed; 32]),
				body,
			},
			&mut fx,
		);
		for effect in fx.drain() {
			match effect {
				RuntimeEffect::Execute(MaintainerEffect::ReplicaRequest {
					op_id,
					worker_id,
					request,
				}) => {
					if matches!(request, StorageWorkerRequest::ForgetVolumeRequest(_)) {
						self.forgets.push(worker_id.clone());
					}
					self.requests.push_back((op_id, worker_id, request));
				}
				RuntimeEffect::Execute(MaintainerEffect::ReadRowRequest { op_id, .. }) => {
					self.row_reads.push(op_id)
				}
				RuntimeEffect::Execute(MaintainerEffect::Reply {
					request_id,
					response,
				}) => self.replies.push((request_id, response)),
				_ => {}
			}
		}
	}

	/// Delivers requests to reachable shards and their answers back, in order, until none
	/// is left. A request to an unreachable member is lost.
	fn run(&mut self, cluster: &mut Cluster) {
		while let Some((op_id, worker, request)) = self.requests.pop_front() {
			if cluster.unreachable.contains(&worker) {
				continue;
			}
			let shard = cluster.shards.get_mut(&worker).expect("member");
			if let Some(response) = shard.answer(&worker, request) {
				self.deliver(MaintainerEvent::ReplicaResponse {
					op_id,
					result: Ok(response),
				});
			}
		}
	}

	/// Sends an open of the volume and answers its row lookup with no stored row: the create
	/// never reached its first cold pass. Returns the open's request id.
	fn open(
		&mut self,
		cluster: &mut Cluster,
		mode: OpenMode,
		client: u8,
		initial: Vec<PayloadWrite>,
	) -> RequestId {
		let request_id = RequestId(self.next_request);
		self.next_request += 1;
		self.deliver(MaintainerEvent::OpenVolumeRequest(OpenVolume {
			retention: None,
			deadline_boot_ms: self.now + 60_000,
			client_incarnation: Some([client; 16]),
			request_id,
			worker_id: worker(1),
			holder: None,
			volume_key: volume_key(),
			mode,
			initial,
			read: None,
			lazy_fork: false,
		}));
		for op_id in std::mem::take(&mut self.row_reads) {
			self.deliver(MaintainerEvent::ReadRowResponse {
				op_id,
				result: Ok(LifecycleLookup::from(None::<FsVolumeRecord>)),
			});
		}
		self.run(cluster);
		request_id
	}

	fn reply(&self, request_id: RequestId) -> Option<&ClientResponse> {
		self.replies
			.iter()
			.find(|(id, _)| *id == request_id)
			.map(|(_, response)| response)
	}
}

fn refused(response: Option<&ClientResponse>) -> bool {
	matches!(
		response,
		Some(ClientResponse::VolumeRejectResponse(
			VolumeRejectResponse::Overloaded(_)
		))
	)
}

fn status(cluster: &Cluster, n: u8, key: &VolumeLogKey) -> Option<(VolumeLogReplicaStatus, u64)> {
	cluster.shards[&worker(n)]
		.state(key)
		.map(|state| (state.status, state.appended.volume_seq))
}

/// The issue's state: maintainer A on member 1 creates the volume with the opener's first
/// writes. Member 2's shard applies the create; member 1's shard fails the write and its
/// process exits, taking maintainer A and the opener with it; member 3 is cut from member 1
/// and never sees the create. Returns the created incarnation's key.
fn create_on_one_member(cluster: &mut Cluster, initial: Vec<PayloadWrite>) -> VolumeLogKey {
	let mut creator = Maintainer::serving(1, cluster);
	let request_id = RequestId(1);
	creator.next_request = 2;
	creator.deliver(MaintainerEvent::OpenVolumeRequest(OpenVolume {
		retention: None,
		deadline_boot_ms: creator.now + 60_000,
		client_incarnation: Some([0xC1; 16]),
		request_id,
		worker_id: worker(1),
		holder: None,
		volume_key: volume_key(),
		mode: OpenMode::CreateIfAbsent,
		initial,
		read: None,
		lazy_fork: false,
	}));
	for op_id in std::mem::take(&mut creator.row_reads) {
		creator.deliver(MaintainerEvent::ReadRowResponse {
			op_id,
			result: Ok(LifecycleLookup::from(None::<FsVolumeRecord>)),
		});
	}
	// Only member 2's shard admits the create. Its reply never reaches the creator, whose
	// process is gone.
	let mut created = None;
	for (_, worker_id, request) in std::mem::take(&mut creator.requests) {
		if worker_id != worker(2) {
			continue;
		}
		if let StorageWorkerRequest::LoadVolumeRequest(load) = &request
			&& let wire::ReplicaRequestHeader::MaintainerRequestHeader(header) = &load.header
		{
			created = Some(VolumeLogKey(header.volume_log_key.clone()));
		}
		cluster.shard(2).answer(&worker(2), request);
	}
	assert!(
		creator.reply(request_id).is_none(),
		"the create was never answered"
	);
	created.expect("the create reached member 2")
}

/// The issue: the create reached member 2 only, with the opener's first writes. Once every
/// member is back, the volume's next maintainer opens it.
#[test]
fn open_after_create_reached_one_member_with_initial_writes() {
	let mut cluster = Cluster::new();
	let key = create_on_one_member(&mut cluster, vec![write(1), write(2)]);
	assert_eq!(
		status(&cluster, 2, &key),
		Some((VolumeLogReplicaStatus::InSync, 2)),
		"member 2 holds the create and its unacknowledged initial entries"
	);
	assert_eq!(status(&cluster, 1, &key), None);
	assert_eq!(status(&cluster, 3, &key), None);

	// The tablet moves; the cut has healed and member 1 restarted.
	let mut maintainer = Maintainer::serving(2, &mut cluster);
	// The actor's retried first command speculates again and sends its own writes. The volume
	// exists, so they are not written as initial entries and the open reports nothing created.
	let open = maintainer.open(&mut cluster, OpenMode::CreateIfAbsent, 0xC2, vec![write(7)]);
	match maintainer.reply(open) {
		Some(ClientResponse::VolumeOpenResponse(response)) => {
			assert_eq!(response.created, None, "the reopen created nothing");
		}
		other => panic!("the volume opens: {other:?}"),
	}
	assert_eq!(
		maintainer.forgets,
		vec![worker(1), worker(3)],
		"the members at cold were forgotten and reloaded in sync"
	);
	// The open stood on a quorum of in-sync members; the unacknowledged suffix stays on
	// member 2 for the opener's recovery to keep or discard.
	for n in [1, 3] {
		assert_eq!(
			status(&cluster, n, &key),
			Some((VolumeLogReplicaStatus::InSync, 0))
		);
	}
	assert_eq!(
		status(&cluster, 2, &key),
		Some((VolumeLogReplicaStatus::InSync, 2))
	);
}

/// A cluster an earlier open already left stuck: member 2 in sync with the unacknowledged
/// initial entries, members 1 and 3 `Repairing` at cold under that open's claim. A later
/// maintainer opens it.
#[test]
fn open_after_failed_open_left_repairing_members() {
	let mut cluster = Cluster::new();
	let key = create_on_one_member(&mut cluster, vec![write(1), write(2)]);
	// The earlier open's loads: members 1 and 3 created `Repairing` at cold, every member
	// claimed for that open.
	let earlier = ClientIdentity {
		client_epoch: (2 << 32) | 1,
		client_incarnation: [0xC2; 16],
	};
	let creation = cluster.shards[&worker(2)].replicas[&key].1.clone();
	for n in [1, 3] {
		let mut replica = LoadedVolumeReplica::new(
			key.clone(),
			[0xE0 | n; 16],
			VolumeLogPosition {
				client_epoch: 0,
				volume_seq: 0,
			},
			VolumeLogReplicaStatus::Repairing,
		);
		replica.claim_granted(&earlier, None).expect("claim");
		cluster
			.shard(n)
			.replicas
			.insert(key.clone(), (replica, creation.clone()));
	}
	cluster
		.shards
		.get_mut(&worker(2))
		.expect("member")
		.replicas
		.get_mut(&key)
		.expect("created")
		.0
		.claim_granted(&earlier, None)
		.expect("claim");

	let mut maintainer = Maintainer::serving(3, &mut cluster);
	let open = maintainer.open(&mut cluster, OpenMode::CreateIfAbsent, 0xC3, Vec::new());
	assert!(
		matches!(
			maintainer.reply(open),
			Some(ClientResponse::VolumeOpenResponse(_))
		),
		"the volume opens: {:?}",
		maintainer.reply(open),
	);
}

/// A create that reached member 2 without initial entries opens: the members match at cold.
#[test]
fn open_after_create_reached_one_member_without_initial_writes() {
	let mut cluster = Cluster::new();
	let key = create_on_one_member(&mut cluster, Vec::new());
	assert_eq!(
		status(&cluster, 2, &key),
		Some((VolumeLogReplicaStatus::InSync, 0))
	);
	let mut maintainer = Maintainer::serving(2, &mut cluster);
	let open = maintainer.open(&mut cluster, OpenMode::CreateIfAbsent, 0xC2, Vec::new());
	assert!(
		matches!(
			maintainer.reply(open),
			Some(ClientResponse::VolumeOpenResponse(_))
		),
		"the volume opens: {:?}",
		maintainer.reply(open),
	);
}

/// With member 3 still unreachable, only member 1 answers at cold beside member 2's suffix.
/// One answer is no quorum, so nothing is promoted and the open is refused for a retry.
#[test]
fn suffix_with_one_answer_at_cold_is_not_promoted() {
	let mut cluster = Cluster::new();
	let key = create_on_one_member(&mut cluster, vec![write(1), write(2)]);
	let mut maintainer = Maintainer::serving(2, &mut cluster);
	cluster.unreachable.insert(worker(3));
	let open = maintainer.open(&mut cluster, OpenMode::CreateIfAbsent, 0xC2, Vec::new());
	// The load member 3 never answers holds the open until its deadline.
	assert!(maintainer.reply(open).is_none());
	assert!(maintainer.forgets.is_empty(), "nothing was promoted");
	maintainer.expire(open);
	assert!(
		!matches!(
			maintainer.reply(open),
			Some(ClientResponse::VolumeOpenResponse(_))
		),
		"{:?}",
		maintainer.reply(open)
	);
	assert!(maintainer.forgets.is_empty(), "nothing was promoted");
	assert_eq!(
		status(&cluster, 1, &key),
		Some((VolumeLogReplicaStatus::Repairing, 0))
	);
}

/// Member 3's replica was emptied by corruption recovery, so its answer at cold proves
/// nothing: with member 2's suffix, only member 1's answer counts, and nothing is promoted.
#[test]
fn suffix_with_lost_entries_answer_is_not_promoted() {
	let mut cluster = Cluster::new();
	let key = create_on_one_member(&mut cluster, vec![write(1), write(2)]);
	let creation = cluster.shards[&worker(2)].replicas[&key].1.clone();
	let replica = LoadedVolumeReplica::new(
		key.clone(),
		[0xE3; 16],
		VolumeLogPosition {
			client_epoch: 0,
			volume_seq: 0,
		},
		VolumeLogReplicaStatus::Repairing,
	);
	cluster
		.shard(3)
		.replicas
		.insert(key.clone(), (replica, creation));
	cluster.shard(3).lost.insert(key.clone());

	let mut maintainer = Maintainer::serving(2, &mut cluster);
	let open = maintainer.open(&mut cluster, OpenMode::CreateIfAbsent, 0xC2, Vec::new());
	assert!(
		refused(maintainer.reply(open)),
		"{:?}",
		maintainer.reply(open)
	);
	assert!(maintainer.forgets.is_empty(), "nothing was promoted");
}

/// Members 1 and 3 each gain an entry after answering at cold and before their forget
/// arrives. Each conditional forget refuses, nothing is reloaded in sync, and the open is
/// refused; the gained entries stay.
#[test]
fn members_that_gain_entries_before_their_forget_are_not_promoted() {
	let mut cluster = Cluster::new();
	let key = create_on_one_member(&mut cluster, vec![write(1), write(2)]);
	cluster.shard(1).gain_before_forget = true;
	cluster.shard(3).gain_before_forget = true;
	let mut maintainer = Maintainer::serving(2, &mut cluster);
	let open = maintainer.open(&mut cluster, OpenMode::CreateIfAbsent, 0xC2, Vec::new());
	assert!(
		refused(maintainer.reply(open)),
		"{:?}",
		maintainer.reply(open)
	);
	assert_eq!(maintainer.forgets, vec![worker(1), worker(3)]);
	for n in [1, 3] {
		assert!(
			matches!(
				status(&cluster, n, &key),
				Some((VolumeLogReplicaStatus::Repairing, _))
			),
			"member {n} stays repairing"
		);
	}
	assert_eq!(
		status(&cluster, 2, &key),
		Some((VolumeLogReplicaStatus::InSync, 2))
	);
}
