//! The envoy protocol version engine workers encode the envoy messages they pass to each other over
//! UPS: pegboard's start and stop commands and SQLite tail proof requests and the gateway's tunnel
//! messages to pegboard-envoy, and pegboard-envoy's replies to each. During a rolling
//! deploy an engine worker from before the latest version refuses a message encoded at it, so each
//! sender encodes at the version its receiving worker reads. That worker advertises the
//! `envoy.protocol` version family in its topology heartbeat; a binary from before the family does
//! not advertise it and reads the oldest supported version.
//!
//! The receiver's versions come from topology's in-memory view only: discovery for storage
//! workers and the exact-id endpoint cache for stateless workers, which the UPS request to that
//! worker fills. A message to this worker itself is delivered in process, so its receiver is
//! this binary and gets the latest version. A receiver the view does not know gets the oldest
//! supported version, which every engine worker reads, so a cold cache costs the newest
//! features of one message, never its delivery. The envoy WebSocket is separate: it negotiates
//! its version per connection.
//!
//! A message uses its one receiver's version, not the fleet floor that persisted data uses: the
//! floor counts only storage workers, so it says nothing about a stateless receiver, and it holds
//! two upgraded workers to the oldest version until the last old worker leaves. Only fork
//! admission reads the floor, because the worker that will host the fork is not known yet.
//!
//! A reply goes to the worker that wrote the request, at the higher of topology's view of that
//! worker and the version in the request's header ([`reply_version_for`]). A worker writes only
//! versions it reads, so the header proves its sender reads at least that version even when this
//! worker's view of it is cold or stale. Taking the higher makes the reply rule exact: a request
//! written at [`PEGBOARD_REPLY_PROTOCOL_VERSION`] or later is never answered below it, so its
//! sender can refuse the legacy acknowledgement on that stream instead of taking a stray byte
//! string for success. Depot's command responses use the request's version the other way, as a
//! ceiling (`response_version` in depot-worker), because their baseline is the storage workers'
//! fleet floor, which an older caller may not read. Here the baseline is the receiver's own
//! advertised version, which a cold view can only understate.

use anyhow::{Context, Result, bail};
use bytes::Bytes;
use rivet_engine_context::EngineContext;
use rivet_envoy_protocol::{
	self as p, PROTOCOL_VERSION,
	versioned::{self, MIN_PROTOCOL_VERSION},
};
use rivet_topology::{versions::VersionFamily, worker::WorkerId};
use vbare::Versioned;

/// How long a caller refused while older engine workers run waits before retrying.
pub const FLEET_PENDING_RETRY_AFTER_MS: u64 = 5_000;

/// The version family engine workers advertise for the envoy protocol.
pub const FAMILY: VersionFamily = VersionFamily::ENVOY_PROTOCOL;

/// The first envoy protocol version whose runtime acknowledges fired alarms with
/// `EventActorAckAlarm` and reports long passes with `EventActorAlarmProgress`. An actor whose
/// epoch runs on an older connection has its fire consumed by the running report, as before acks.
pub const ALARM_ACK_PROTOCOL_VERSION: u16 = 11;

/// The first envoy protocol version whose envoy reports the actors it hosts in its metadata and
/// pongs. Allocation weighs an envoy on an older connection by the actor handles the connection
/// holds instead.
pub const ACTOR_COUNT_PROTOCOL_VERSION: u16 = 12;

/// The first envoy protocol version whose pegboard-envoy parks gateway streams bound with
/// `ToEnvoyRouteBind`. The gateway keeps route handles only for envoy connections on engine
/// workers that read it, and routes every request to the others by reading the actor.
pub const ROUTE_BIND_PROTOCOL_VERSION: u16 = 13;

/// The first envoy protocol version whose pegboard-envoy answers pegboard's commands and SQLite
/// tail proof requests with a `ToPegboard` reply. A request written below it, by an engine worker
/// from before it or one whose topology view of the receiver is older, takes the legacy
/// byte-string acknowledgement.
pub const PEGBOARD_REPLY_PROTOCOL_VERSION: u16 = 14;

/// The kind of engine-internal envoy message being encoded, for the downgrade counter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InternalMessage {
	/// A start command to the envoy's host worker.
	Start,
	/// A stop command to the envoy's host worker.
	Stop,
	/// A SQLite tail proof request to the worker holding a running fork source's database.
	ProveTail,
	/// A gateway tunnel to the envoy's host worker, counted once per tunnel.
	Tunnel,
	/// A gateway stream parked on the envoy's host worker, counted once per stream.
	RouteBind,
	/// Pegboard-envoy's replies to the gateway on one tunnel, counted once per tunnel.
	TunnelReply,
	/// Pegboard-envoy's answer to pegboard's commands.
	CommandsReply,
	/// Pegboard-envoy's answer to a SQLite tail proof request.
	TailProofReply,
}

impl InternalMessage {
	fn as_str(self) -> &'static str {
		match self {
			Self::Start => "start",
			Self::Stop => "stop",
			Self::ProveTail => "prove_tail",
			Self::Tunnel => "tunnel",
			Self::RouteBind => "route_bind",
			Self::TunnelReply => "tunnel_reply",
			Self::CommandsReply => "commands_reply",
			Self::TailProofReply => "tail_proof_reply",
		}
	}
}

/// Whether every engine worker this worker can see reads the latest envoy protocol. Gates
/// actor forks at admission, because the envoy that will host the forked actor is not known
/// then and the start carrying the fork always encodes the latest version.
///
/// Topology lists only storage workers, and stateless workers are never listed, so this reads
/// the storage workers' floor of the envoy protocol family. A forked start to a stateless worker
/// that still reads an older version fails, either before sending when topology's view knows
/// that worker is old or by the request failing when it does not; the actor then reports a
/// failed start and sleeps, and its next wake allocates again. So a forked actor never starts
/// without its fork. An unknown view of the fleet reads as not current.
///
/// Reads the topology snapshot in memory; no I/O.
pub fn fleet_current(ctx: &EngineContext) -> bool {
	fleet_current_for(ctx.topology().version_for(FAMILY))
}

/// [`fleet_current`] from a fleet read of the envoy protocol family.
pub fn fleet_current_for(fleet_version: anyhow::Result<u16>) -> bool {
	matches!(fleet_version, Ok(version) if version >= PROTOCOL_VERSION)
}

/// The version an engine-internal envoy message to `worker` is encoded at, recorded as a
/// downgrade when it is older than the latest. Reads memory only; see the module doc.
pub fn version_for_worker(ctx: &EngineContext, worker: &WorkerId, message: InternalMessage) -> u16 {
	let version = peer_version(ctx, worker);
	record(version, message);
	version
}

/// Whether `worker` parks gateway streams: it reads [`ROUTE_BIND_PROTOCOL_VERSION`] by
/// topology's in-memory view, or is this worker. A worker the view does not know does not, so a
/// gateway parks streams only on workers known to take them. Reads memory only.
pub fn parks_routes(ctx: &EngineContext, worker: &WorkerId) -> bool {
	receiver_version(ctx, worker).is_some_and(|version| version >= ROUTE_BIND_PROTOCOL_VERSION)
}

/// The version pegboard-envoy encodes its tunnel replies to `gateway` at: the version the
/// gateway reads by topology's view, or the version of the gateway's own first message when
/// that is newer, since a worker that writes a version reads it.
pub fn reply_version(ctx: &EngineContext, gateway: &WorkerId, request_version: u16) -> u16 {
	let version = reply_version_for(peer_version(ctx, gateway), request_version);
	record(version, InternalMessage::TunnelReply);
	version
}

/// Pegboard-envoy's answer to commands `sender` wrote at `request_version`. A `ToPegboard`
/// reply is encoded at the version [`reply_version_for`] picks, which `sender` reads: the
/// higher of topology's view of it and its request's version. Below
/// [`PEGBOARD_REPLY_PROTOCOL_VERSION`] the answer is the legacy acknowledgement, and `None` for
/// a stopping refusal, which has none: the stream then ends unanswered and the sender reads its
/// send as failed.
pub fn commands_reply(
	ctx: &EngineContext,
	sender: &WorkerId,
	request_version: u16,
	outcome: p::ToPegboardCommandsOutcome,
) -> Result<Option<Bytes>> {
	let version =
		pegboard_reply_version(ctx, sender, request_version, InternalMessage::CommandsReply);
	encode_commands_reply(version, outcome)
}

/// [`commands_reply`] at `version`.
fn encode_commands_reply(
	version: u16,
	outcome: p::ToPegboardCommandsOutcome,
) -> Result<Option<Bytes>> {
	if version < PEGBOARD_REPLY_PROTOCOL_VERSION {
		return Ok(legacy_commands_ack(outcome).map(Bytes::from_static));
	}
	let reply = p::ToPegboard::ToPegboardCommandsReply(p::ToPegboardCommandsReply { outcome });
	let encoded = versioned::ToPegboard::serialize_with_embedded_version(&reply, version)?;
	Ok(Some(Bytes::from(encoded)))
}

/// Pegboard-envoy's answer to a SQLite tail proof request `sender` wrote at
/// `request_version`, sent once the tail is proven. See [`commands_reply`] for its version.
pub fn tail_proven_reply(
	ctx: &EngineContext,
	sender: &WorkerId,
	request_version: u16,
) -> Result<Bytes> {
	let version = pegboard_reply_version(
		ctx,
		sender,
		request_version,
		InternalMessage::TailProofReply,
	);
	encode_tail_proven_reply(version)
}

/// [`tail_proven_reply`] at `version`.
fn encode_tail_proven_reply(version: u16) -> Result<Bytes> {
	if version < PEGBOARD_REPLY_PROTOCOL_VERSION {
		return Ok(Bytes::from_static(LEGACY_TAIL_PROVEN_ACK));
	}
	Ok(Bytes::from(
		versioned::ToPegboard::serialize_with_embedded_version(
			&p::ToPegboard::ToPegboardTailProven,
			version,
		)?,
	))
}

/// The outcome pegboard-envoy answered to commands this worker sent as `request`. A request
/// written at [`PEGBOARD_REPLY_PROTOCOL_VERSION`] or later reached a receiver that reads it, which
/// answers with a `ToPegboard` reply, so a legacy acknowledgement there is refused. Below it the
/// receiver may run either binary, and both answers are taken.
pub fn commands_outcome(request: &[u8], reply: &[u8]) -> Result<p::ToPegboardCommandsOutcome> {
	if request_version(request)? < PEGBOARD_REPLY_PROTOCOL_VERSION {
		if let Some(outcome) = legacy_commands_outcome(reply) {
			return Ok(outcome);
		}
	}
	match decode_pegboard_reply(reply)? {
		p::ToPegboard::ToPegboardCommandsReply(reply) => Ok(reply.outcome),
		p::ToPegboard::ToPegboardTailProven => {
			bail!("pegboard-envoy answered commands with a tail proof")
		}
	}
}

/// Whether pegboard-envoy answered the SQLite tail proof request this worker sent as `request`
/// with a proven tail; see [`commands_outcome`] for which answers are taken.
pub fn tail_proven(request: &[u8], reply: &[u8]) -> Result<()> {
	if request_version(request)? < PEGBOARD_REPLY_PROTOCOL_VERSION
		&& reply == LEGACY_TAIL_PROVEN_ACK
	{
		return Ok(());
	}
	match decode_pegboard_reply(reply)? {
		p::ToPegboard::ToPegboardTailProven => Ok(()),
		p::ToPegboard::ToPegboardCommandsReply(_) => {
			bail!("pegboard-envoy answered a tail proof request with a commands reply")
		}
	}
}

/// The version a `ToPegboard` reply to `sender` is encoded at, recorded as a downgrade when it is
/// older than the latest.
fn pegboard_reply_version(
	ctx: &EngineContext,
	sender: &WorkerId,
	request_version: u16,
	message: InternalMessage,
) -> u16 {
	let version = reply_version_for(peer_version(ctx, sender), request_version);
	record(version, message);
	version
}

/// The version header of an engine-internal envoy request this worker encoded.
fn request_version(request: &[u8]) -> Result<u16> {
	let header = request
		.get(..2)
		.context("envoy message shorter than its version header")?;
	Ok(u16::from_le_bytes([header[0], header[1]]))
}

fn decode_pegboard_reply(reply: &[u8]) -> Result<p::ToPegboard> {
	versioned::ToPegboard::deserialize_with_embedded_version(reply)
		.context("pegboard-envoy answered with an unreadable reply")
}

/// Legacy: pegboard-envoy's answer to commands that reached it, from before `ToPegboard`.
/// Pegboard-envoy queued every command on its envoy's socket. Taken for commands written below
/// [`PEGBOARD_REPLY_PROTOCOL_VERSION`]; later ones are answered with a
/// `ToPegboardCommandsReply` of `DELIVERED`.
const LEGACY_COMMANDS_ACK: &[u8] = b"ok";

/// Legacy: pegboard-envoy's refusal of commands naming another volume group than its
/// connection's namespace, from before `ToPegboard`. Taken for commands written below
/// [`PEGBOARD_REPLY_PROTOCOL_VERSION`]; later ones are answered with a
/// `ToPegboardCommandsReply` of `REFUSED_FOREIGN_GROUP`.
const LEGACY_COMMANDS_REFUSED_FOREIGN_GROUP: &[u8] = b"foreign_group";

/// Legacy: pegboard-envoy's answer to a SQLite tail proof request once the tail is proven, from
/// before `ToPegboard`. Taken for requests written below [`PEGBOARD_REPLY_PROTOCOL_VERSION`];
/// later ones are answered with `ToPegboardTailProven`.
const LEGACY_TAIL_PROVEN_ACK: &[u8] = b"tail proven";

/// Legacy: the byte-string acknowledgement for `outcome`, answered to commands written below
/// [`PEGBOARD_REPLY_PROTOCOL_VERSION`]. A stopping refusal has none, since it is newer than the
/// byte strings.
fn legacy_commands_ack(outcome: p::ToPegboardCommandsOutcome) -> Option<&'static [u8]> {
	match outcome {
		p::ToPegboardCommandsOutcome::Delivered => Some(LEGACY_COMMANDS_ACK),
		p::ToPegboardCommandsOutcome::RefusedForeignGroup => {
			Some(LEGACY_COMMANDS_REFUSED_FOREIGN_GROUP)
		}
		p::ToPegboardCommandsOutcome::RefusedStopping => None,
	}
}

/// Legacy: the outcome a byte-string acknowledgement names, or `None` when `reply` is not one.
/// Read only for commands written below [`PEGBOARD_REPLY_PROTOCOL_VERSION`].
fn legacy_commands_outcome(reply: &[u8]) -> Option<p::ToPegboardCommandsOutcome> {
	if reply == LEGACY_COMMANDS_ACK {
		return Some(p::ToPegboardCommandsOutcome::Delivered);
	}
	if reply == LEGACY_COMMANDS_REFUSED_FOREIGN_GROUP {
		return Some(p::ToPegboardCommandsOutcome::RefusedForeignGroup);
	}
	None
}

/// [`reply_version`] from the gateway's version by topology's view and its request's version.
pub fn reply_version_for(peer_version: u16, request_version: u16) -> u16 {
	peer_version
		.max(request_version)
		.clamp(MIN_PROTOCOL_VERSION, PROTOCOL_VERSION)
}

/// The version `worker` reads by topology's in-memory view, without recording it.
fn peer_version(ctx: &EngineContext, worker: &WorkerId) -> u16 {
	receiver_version(ctx, worker).unwrap_or(MIN_PROTOCOL_VERSION)
}

/// Whether topology's view knows that `worker` reads an envoy protocol older than the latest,
/// so a message only the latest version carries, such as a forked start, cannot reach it. A
/// receiver the view does not know is not known to be old. Reads memory only.
pub(crate) fn known_older(ctx: &EngineContext, worker: &WorkerId) -> bool {
	known_older_for(receiver_version(ctx, worker))
}

/// [`known_older`] from the receiver's version, `None` when the view does not know it.
fn known_older_for(receiver_version: Option<u16>) -> bool {
	receiver_version.is_some_and(|version| version < PROTOCOL_VERSION)
}

/// The version `worker` reads, or `None` when topology's in-memory view does not know it.
///
/// A message to this worker itself never leaves the process: UPS delivers self-addressed
/// requests and streams locally without resolving the receiver, so a stateless worker's own id
/// is never in the endpoint cache. The receiver is then this binary, which reads the latest.
fn receiver_version(ctx: &EngineContext, worker: &WorkerId) -> Option<u16> {
	let own = worker == &ctx.worker_identity().worker_id;
	let lookup = if own {
		None
	} else {
		match ctx.topology().cached_peer_version(FAMILY, worker) {
			Ok(lookup) => lookup,
			Err(error) => {
				tracing::debug!(
					?error,
					"topology view unavailable; encoding the envoy message at the oldest supported version"
				);
				None
			}
		}
	};
	receiver_version_for(own, lookup)
}

/// The version a receiver reads: the latest when it is this worker, `None` when topology's view
/// does not know it, and otherwise its lookup. A lookup error means the receiver advertises no
/// envoy protocol version this binary writes, as a binary from before the family does not, and
/// reads as the oldest supported version, which every engine worker decodes.
fn receiver_version_for(own: bool, lookup: Option<anyhow::Result<u16>>) -> Option<u16> {
	if own {
		return Some(PROTOCOL_VERSION);
	}
	match lookup? {
		Ok(version) => Some(version.clamp(MIN_PROTOCOL_VERSION, PROTOCOL_VERSION)),
		Err(_) => Some(MIN_PROTOCOL_VERSION),
	}
}

/// Counts a message encoded below the latest version and warns at a falling rate: on the 1st,
/// 2nd, 4th, 8th and so on per message kind, and then every 1024th. Downgrades are expected
/// while a deploy rolls; a count that keeps growing after it means an old engine worker or a
/// receiver topology never resolves is still being sent to.
fn record(version: u16, message: InternalMessage) {
	if version >= PROTOCOL_VERSION {
		return;
	}
	let counter = crate::metrics::ENVOY_INTERNAL_DOWNGRADES.with_label_values(&[message.as_str()]);
	counter.inc();
	let count = counter.get();
	if (count.is_power_of_two() && count <= 1024) || count % 1024 == 0 {
		tracing::warn!(
			message_kind = message.as_str(),
			version,
			latest = PROTOCOL_VERSION,
			count,
			"encoded an engine-internal envoy message below the latest version; the receiving engine worker runs an older binary or topology does not know it yet"
		);
	}
}
