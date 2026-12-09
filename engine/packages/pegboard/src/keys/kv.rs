//! Rows inside pegboard volumes. Each row key starts with one singular tag naming the row kind.
//! A value is encoded at the version its writer's handle selects for its family, the highest
//! every live storage worker reads, so no binary of a rolling deploy reads a version it does
//! not know. Every value is in `pegboard.actor` except the namespace index entry, which is in
//! `pegboard.namespace`, and the pool envoy state, which is in `pegboard.pool`.
use anyhow::Result;
use depot_worker::command::KvHandle;
use rivet_data::families::VersionFamily;
use rivet_keys::keys::codec::{AtVersion, DescendingU64};
use rivet_util::Id;

/// Pairs a row value with the version it is written at: the highest version of
/// `pegboard.actor` that every live storage worker reads.
pub(crate) fn at_write_version<T>(db: &KvHandle, value: T) -> Result<AtVersion<T>> {
	let version = rivet_data::pegboard_actor::record_write_version(
		db.write_version(VersionFamily::PEGBOARD_ACTOR)?,
	);
	Ok(AtVersion::new(value, version))
}

#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [DATA], value = vbare_selected(rivet_data::versioned::ActorData))]
pub struct ActorDataKey {}

#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [DATA], value = vbare_selected(rivet_data::versioned::EnvoyData))]
pub struct EnvoyDataKey {}

// Row keys keep one shape in every bucket volume; the volume names the namespace and actor name.
#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [ACTOR, created_at, actor_id])]
pub struct ActorIndexKey {
	pub created_at: i64,
	pub actor_id: Id,
}
#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [ACTOR])]
pub struct ActorIndexPrefix {}

// A destroyed actor's entry moves here when its live entry is removed, so a listing of live
// actors never scans destroyed ones. The value is when the entry moved.
#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [DESTROYED_ACTOR, created_at, actor_id], value = vbare_selected(rivet_data::versioned::DestroyedActorIndexEntry))]
pub struct DestroyedActorIndexKey {
	pub created_at: i64,
	pub actor_id: Id,
}
#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [DESTROYED_ACTOR])]
pub struct DestroyedActorIndexPrefix {}

// A lost actor's entry in its namespace's lost actor index, keyed by when it was recorded lost
// so a listing reads the newest first and a wake deletes exactly the entry its state names.
#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [LOST_ACTOR, lost_unix_ms, actor_id])]
pub struct LostActorIndexKey {
	pub lost_unix_ms: i64,
	pub actor_id: Id,
}
#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [LOST_ACTOR])]
pub struct LostActorIndexPrefix {}

#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [ENVOY, created_at, envoy_key])]
pub struct EnvoyIndexKey {
	pub created_at: i64,
	pub envoy_key: String,
}
#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [ENVOY])]
pub struct EnvoyIndexPrefix {}

// The actor name leads the key so a listing for one name scans only the envoys serving it. The
// envoy version follows, descending, so the newest version's entries come first and a listing
// settles on one version before it reads a page, and the heartbeat follows that so the page
// scans only entries inside the eligibility window. The value is the envoy's route, so an
// allocation needs no second read.
#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [ENVOY, name, version, heartbeat_unix_ms, envoy_key], value = vbare_selected(rivet_data::versioned::ActiveEnvoyIndexEntry))]
pub struct ActiveEnvoyIndexKey {
	pub name: String,
	pub version: DescendingU64,
	pub heartbeat_unix_ms: i64,
	pub envoy_key: String,
}

#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [ENVOY])]
pub struct ActiveEnvoyIndexPrefix {}

#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [ENVOY, name])]
pub struct ActiveEnvoyIndexNamePrefix {
	pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [ENVOY, name, version])]
pub struct ActiveEnvoyIndexVersionPrefix {
	pub name: String,
	pub version: DescendingU64,
}

/// Legacy route layout that 3.0.0 wrote and still lists: the heartbeat follows the actor name
/// directly, with no envoy version between them. The current layout is [`ActiveEnvoyIndexKey`].
/// A route is written here instead while the fleet's `pegboard.actor` write version is below
/// the one that carries envoy versions, so a 3.0.0 worker may still serve the pool. Listings
/// read these routes, and deletes remove them, only for envoy state at
/// `ENVOY_VERSION_BEFORE_VERSIONS`, the version such a state reads back as. The value uses the
/// same versioned codec as the current layout.
#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [ENVOY, name, heartbeat_unix_ms, envoy_key], value = vbare_selected(rivet_data::versioned::ActiveEnvoyIndexEntry))]
pub struct LegacyActiveEnvoyIndexKey {
	pub name: String,
	pub heartbeat_unix_ms: i64,
	pub envoy_key: String,
}

// One entry per envoy, keyed by descending version and heartbeat. Once a version is known,
// a heartbeat can seek directly into its live window, whatever names the envoys serve.
#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [ENVOY_VERSION, version, heartbeat_unix_ms, envoy_key])]
pub struct ActiveEnvoyVersionKey {
	pub version: DescendingU64,
	pub heartbeat_unix_ms: i64,
	pub envoy_key: String,
}

#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [ENVOY_VERSION])]
pub struct ActiveEnvoyVersionPrefix {}

#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [ENVOY_VERSION, version])]
pub struct ActiveEnvoyVersionNumberPrefix {
	pub version: DescendingU64,
}

// Monotonic candidate catalogs: never move or delete these keys on heartbeat/disconnect.
// Discovering versions through timestamped rows walks deleted MVCC history, even with a
// one-row limit. Catalog candidates must always be checked against the live route window.
#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [ENVOY_NAME_VERSION, name, version])]
pub struct ActiveEnvoyNameVersionKey {
	pub name: String,
	pub version: DescendingU64,
}

#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [ENVOY_NAME_VERSION, name])]
pub struct ActiveEnvoyNameVersionPrefix {
	pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [ENVOY_POOL_VERSION, version])]
pub struct ActiveEnvoyPoolVersionKey {
	pub version: DescendingU64,
}

#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [ENVOY_POOL_VERSION])]
pub struct ActiveEnvoyPoolVersionPrefix {}

// One state per envoy fences its index entries: the connection that wrote them, the heartbeat
// they sit at and the names they sit under, so an upsert or delete from an older connection
// changes nothing and a newer one replaces the entries wholesale.
#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [ENVOY_STATE, envoy_key], value = vbare_selected(rivet_data::versioned::ActiveEnvoyState))]
pub struct ActiveEnvoyStateKey {
	pub envoy_key: String,
}
#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [ENVOY_STATE])]
pub struct ActiveEnvoyStatePrefix {}

/// Pairs a pool row value with the version it is written at: the highest version of
/// `pegboard.pool` that every live storage worker reads.
pub(crate) fn at_pool_write_version<T>(db: &KvHandle, value: T) -> Result<AtVersion<T>> {
	let version = db.write_version(VersionFamily::PEGBOARD_POOL)?;
	Ok(AtVersion::new(value, version))
}

// The pool's configuration in its own volume, or a deleted record. A pool volume without one
// belongs to a pool whose configuration is still only in its namespace's catalog.
#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [POOL_RECORD], value = vbare_selected(rivet_data::versioned::PoolRecord))]
pub struct PoolRecordKey {}

// The newest heartbeat an envoy of `name` reported at `version`, written before any entry it
// stamps and refreshed only once it is [`crate::envoy_ring::VERSION_STAMP_REFRESH_MS`] old. A
// pick walks these newest version first and skips a version whose stamp no live envoy could
// have left, so a pool with no live envoy costs one catalog scan rather than a walk of every
// version ever deployed.
#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [POOL_NAME_VERSION, name, version], value = vbare_selected(rivet_data::versioned::PoolVersionStamp))]
pub struct PoolNameVersionKey {
	pub name: String,
	pub version: DescendingU64,
}

#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [POOL_NAME_VERSION, name])]
pub struct PoolNameVersionPrefix {
	pub name: String,
}

// The newest heartbeat any envoy of the pool reported at `version`, written and refreshed like
// [`PoolNameVersionKey`]. A heartbeat batch's walk for the pool's newest live version skips a
// version whose stamp no live envoy could have left.
#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [POOL_VERSION, version], value = vbare_selected(rivet_data::versioned::PoolVersionStamp))]
pub struct PoolVersionKey {
	pub version: DescendingU64,
}

#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [POOL_VERSION])]
pub struct PoolVersionPrefix {}

// One state per envoy connection in its pool's volume. It is the source of an allocation's
// route, heartbeat and actor count, and fences the envoy's ring entries by connection epoch.
// Heartbeats overwrite it in place, so its key never moves.
#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [POOL_ENVOY_STATE, envoy_key], value = vbare_selected(rivet_data::versioned::PoolEnvoyState))]
pub struct PoolEnvoyStateKey {
	pub envoy_key: String,
}
#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [POOL_ENVOY_STATE])]
pub struct PoolEnvoyStatePrefix {}

// One of an envoy's positions on the hash ring of an actor name it serves. The version leads
// the position, descending, so a pick samples only the newest live version. The position is
// `xxh3_128_with_seed(envoy_key, i)` for each virtual node `i`, big-endian so byte order is
// numeric order. Entries are written when a connection joins and deleted when it leaves, never
// on heartbeat.
#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [POOL_ENVOY_RING, name, version, position, envoy_key])]
pub struct PoolEnvoyRingKey {
	pub name: String,
	pub version: DescendingU64,
	pub position: [u8; 16],
	pub envoy_key: String,
}
#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [POOL_ENVOY_RING, name, version])]
pub struct PoolEnvoyRingVersionPrefix {
	pub name: String,
	pub version: DescendingU64,
}

// One entry per envoy under its version, for the pool-wide newest live version a drain on
// version upgrade compares against. Like the ring, it moves only when the connection does.
#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [POOL_ENVOY_VERSION, version, envoy_key])]
pub struct PoolEnvoyVersionKey {
	pub version: DescendingU64,
	pub envoy_key: String,
}
#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [POOL_ENVOY_VERSION, version])]
pub struct PoolEnvoyVersionNumberPrefix {
	pub version: DescendingU64,
}

#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [ENVOY_POOL, pool_name], value = vbare_selected(rivet_data::versioned::NodePoolConfig))]
pub struct EnvoyPoolKey {
	pub pool_name: String,
}
#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [POOL_CONNECTION, pool_name, connection_id], value = vbare_selected(rivet_data::versioned::PoolLease))]
pub struct PoolConnectionKey {
	pub pool_name: String,
	pub connection_id: uuid::Uuid,
}
#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [POOL_CONNECTION, pool_name])]
pub struct PoolConnectionPrefix {
	pub pool_name: String,
}
#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [POOL_HEARTBEAT, pool_name, heartbeat_unix_ms, connection_id])]
pub struct PoolHeartbeatKey {
	pub pool_name: String,
	pub heartbeat_unix_ms: i64,
	pub connection_id: uuid::Uuid,
}
#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [POOL_HEARTBEAT, pool_name])]
pub struct PoolHeartbeatPrefix {
	pub pool_name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [ENVOY_POOL])]
pub struct EnvoyPoolPrefix {}

// Legacy: a namespace's record row in the cluster catalog, written before each namespace had its
// own namespace volume, or by a new binary while the fleet cannot read namespace volumes. New
// namespaces live in `NamespaceVolume`; a legacy row is read only by `legacy_read_namespace`,
// listed until it is moved, and deleted by `legacy_move_namespace` when its namespace moves.
#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [NAMESPACE, name], value = vbare_selected(rivet_data::versioned::LegacyNamespaceRecord))]
pub struct LegacyNamespaceKey {
	pub name: String,
}
// Legacy: the range of every `LegacyNamespaceKey`, which listings merge until none are left.
#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [NAMESPACE])]
pub struct LegacyNamespacePrefix {}

// The catalog's listing index: one entry per namespace with a namespace volume, written by the
// namespace's machine after its create. A listing reads each namespace's state from its volume.
#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [NAMESPACE_INDEX, name], value = vbare_selected(rivet_data::versioned::NamespaceIndexEntry))]
pub struct NamespaceIndexKey {
	pub name: String,
}
#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [NAMESPACE_INDEX])]
pub struct NamespaceIndexPrefix {}

// Legacy: an actor name on a namespace volume that a legacy fallback read found an actor under,
// so the backfill walks that name's legacy buckets even when no envoy record names it. Written
// by `legacy_record_actor_name`, read by the backfill, and never deleted.
#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [LEGACY_BACKFILL_NAME, name])]
pub struct LegacyBackfillNameKey {
	pub name: String,
}
#[derive(Clone, Debug, PartialEq, Eq, rivet_keys::VolumeKvKey)]
#[kv(key = [LEGACY_BACKFILL_NAME])]
pub struct LegacyBackfillNamePrefix {}
