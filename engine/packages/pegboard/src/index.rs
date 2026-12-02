//! The pegboard index lists actors by name and envoys, both ordered by creation time.
//!
//! Actor entries of one namespace and actor name are spread over
//! `pegboard.actor_index_buckets_per_name` hashed bucket volumes so inserts do not share one
//! volume; a listing merges that name's buckets into one total order. Envoy entries live in one
//! volume per namespace and pool, ordered by creation time.
//!
//! The active envoy index keeps, per envoy and per actor name it serves, one entry keyed by the
//! name, the envoy's version in descending order and the envoy's latest heartbeat, also in one
//! volume per namespace and pool. The entry's value is the envoy's route, so allocating an actor
//! is one listing of its name with no record read. A listing serves only the newest version
//! that has a live envoy, so a rollout moves new actors to the new deployment as soon as one of
//! its envoys is up, and it scans only heartbeats inside [`crate::ENVOY_HEARTBEAT_TIMEOUT_MS`],
//! so envoys that stopped heartbeating drop out without a sweep. A per-envoy state key in the
//! same volume fences the entries by connection epoch and remembers where they sit, so an older
//! connection of the envoy can neither overwrite nor delete a newer connection's route.
//!
//! Once every storage worker reads `pegboard.pool`, envoys move onto the hash-ring index in the
//! same volume ([`crate::envoy_ring`]), which allocation samples by power of two choices. An
//! envoy has rows in exactly one of the two, so the listings here merge both, and the legacy
//! upsert and delete also remove the envoy's ring rows up to their connection epoch.
//!
//! The pool catalog keeps one entry per pool of a namespace, in one volume per namespace, so the
//! configured pools can be enumerated even before any envoy connects.
//!
//! Creation-ordered index entries are keys with empty values. Inserting the same entry twice
//! writes the same key, so inserts are idempotent and need no command receipt.
use crate::commands::EnvoyRead;
use crate::keys::kv::{
	ActiveEnvoyIndexPrefix, ActiveEnvoyNameVersionKey, ActiveEnvoyNameVersionPrefix,
	ActiveEnvoyPoolVersionKey, ActiveEnvoyPoolVersionPrefix, ActiveEnvoyVersionNumberPrefix,
	LegacyActiveEnvoyIndexKey,
};
use crate::keys::{
	kv::ActiveEnvoyIndexKey, kv::ActiveEnvoyIndexNamePrefix, kv::ActiveEnvoyIndexVersionPrefix,
	kv::ActiveEnvoyStateKey, kv::ActiveEnvoyStatePrefix, kv::ActiveEnvoyVersionKey,
	kv::ActiveEnvoyVersionPrefix, kv::ActorIndexKey, kv::ActorIndexPrefix,
	kv::DestroyedActorIndexKey, kv::DestroyedActorIndexPrefix, kv::EnvoyIndexKey,
	kv::EnvoyIndexPrefix, kv::EnvoyPoolKey, kv::EnvoyPoolPrefix, kv::LostActorIndexKey,
	kv::LostActorIndexPrefix, kv::PoolEnvoyVersionKey, kv::at_write_version,
	partition::ActiveEnvoyIndexVolume, partition::ActorIndexVolume, partition::EnvoyIndexVolume,
	partition::EnvoyPoolIndexVolume, partition::EnvoyVolume, partition::LegacyActorIndexVolume,
	partition::LostActorIndexVolume, partition::actor_index_bucket,
};
use crate::wire;
use anyhow::{Context, Result, ensure};
use depot_client::filesystem::MAX_KV_KEY_BYTES;
use depot_protocol::command::{Command, CommandTag};
use depot_worker::command::{CommandRegistry, KvHandle};
use futures_util::StreamExt;
use rivet_data::families::VersionFamily;
use rivet_data::versioned::{ENVOY_VERSION_ACTOR_VERSION, ENVOY_VERSION_BEFORE_VERSIONS};
use rivet_engine_context::EngineContext;
use rivet_env::Clock;
use rivet_keys::keys::{
	KeyAddress,
	codec::{AtVersion, DescendingU64, FormalKey, SubspaceRange},
	tags::depot_command::{
		PEGBOARD_INDEX_DELETE_ACTIVE_ENVOY, PEGBOARD_INDEX_DELETE_ACTOR,
		PEGBOARD_INDEX_DELETE_LOST_ACTOR, PEGBOARD_INDEX_INSERT_ACTOR, PEGBOARD_INDEX_INSERT_ENVOY,
		PEGBOARD_INDEX_INSERT_LOST_ACTOR, PEGBOARD_INDEX_LIST_ACTIVE_ENVOY_STATES,
		PEGBOARD_INDEX_LIST_ACTIVE_ENVOYS, PEGBOARD_INDEX_LIST_ACTORS,
		PEGBOARD_INDEX_LIST_ENVOY_POOLS, PEGBOARD_INDEX_LIST_ENVOYS,
		PEGBOARD_INDEX_LIST_LOST_ACTORS, PEGBOARD_INDEX_READ_DESTROYED_ACTOR,
		PEGBOARD_INDEX_UPSERT_ACTIVE_ENVOY,
	},
};
use rivet_util::Id;
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ops::{Bound, Range};
use std::sync::Arc;

/// Maximum number of entries returned by one list page.
const PAGE_SIZE: usize = 100;
/// Share this time budget across all short attempts after a normal-budget timeout.
const RECONCILIATION_SHORT_BUDGET_MS: u64 = 2_000;
/// Limit subdivision even when a short read reports a timeout immediately.
const MAX_RECONCILIATION_SHORT_SPLITS: usize = 8;
/// Bound the pending ranges that are retained between commands under persistent timeouts.
const MAX_RECONCILIATION_PENDING_RANGES: usize = 64;
/// Allow the handler to record a read timeout before the command deadline drops it.
const RECONCILIATION_SCAN_FINISH_MARGIN_MS: u64 = 250;

fn reconciliation_finish_margin_ms(admitted_budget_ms: u64) -> u64 {
	RECONCILIATION_SCAN_FINISH_MARGIN_MS.min(admitted_budget_ms / 10)
}

fn reconciliation_scan_budget_ms(budget_ms: u64, margin_ms: u64) -> u64 {
	budget_ms.saturating_sub(2 * margin_ms)
}

fn legacy_probe_fits(db: &KvHandle, reconciliation_budget_ms: u64, now_ms: u64) -> bool {
	let margin_ms = reconciliation_finish_margin_ms(db.admitted_budget_ms());
	let probe_budget_ms = db
		.snapshot_read_timeout_ms()
		.min(reconciliation_scan_budget_ms(
			reconciliation_budget_ms,
			margin_ms,
		));
	let cutoff = db.deadline_boot_ms().saturating_sub(margin_ms);
	now_ms.saturating_add(probe_budget_ms) <= cutoff
}

/// Entries the merge first requests from each bucket. Uniform hashing puts about `limit / N`
/// entries of a page in each bucket, so a small first page rarely needs a refill.
const MERGE_FIRST_PAGE: usize = 8;

pub struct IndexInsertActor;

impl Command for IndexInsertActor {
	const TAG: CommandTag = CommandTag(PEGBOARD_INDEX_INSERT_ACTOR);
	const CREATE_IF_MISSING: bool = true;
	type Request = rivet_data::versioned::IndexInsertActorRequest;
	type Response = rivet_data::versioned::IndexInsertActorResponse;
}

pub struct IndexDeleteActor;

impl Command for IndexDeleteActor {
	const TAG: CommandTag = CommandTag(PEGBOARD_INDEX_DELETE_ACTOR);
	const CREATE_IF_MISSING: bool = true;
	type Request = rivet_data::versioned::IndexDeleteActorRequest;
	type Response = rivet_data::versioned::IndexDeleteActorResponse;
}

/// Lists one actor bucket. A listing must not create every bucket volume, so a missing bucket
/// is reported as `VolumeNotFound` and [`list_actors`] treats it as empty.
pub struct IndexListActors;

impl Command for IndexListActors {
	const TAG: CommandTag = CommandTag(PEGBOARD_INDEX_LIST_ACTORS);
	const CREATE_IF_MISSING: bool = false;
	type Request = rivet_data::versioned::IndexListActorsRequest;
	type Response = rivet_data::versioned::IndexListActorsResponse;
}

/// Records an actor in its namespace's lost actor index, at the time its state names.
pub struct IndexInsertLostActor;

impl Command for IndexInsertLostActor {
	const TAG: CommandTag = CommandTag(PEGBOARD_INDEX_INSERT_LOST_ACTOR);
	const CREATE_IF_MISSING: bool = true;
	type Request = rivet_data::versioned::IndexInsertLostActorRequest;
	type Response = rivet_data::versioned::IndexInsertLostActorResponse;
}

/// Removes an actor's entry from its namespace's lost actor index. A namespace whose index
/// volume was never created has no entry to remove, so a missing volume is reported as
/// `VolumeNotFound` and the caller treats it as done.
pub struct IndexDeleteLostActor;

impl Command for IndexDeleteLostActor {
	const TAG: CommandTag = CommandTag(PEGBOARD_INDEX_DELETE_LOST_ACTOR);
	const CREATE_IF_MISSING: bool = false;
	type Request = rivet_data::versioned::IndexDeleteLostActorRequest;
	type Response = rivet_data::versioned::IndexDeleteLostActorResponse;
}

/// Lists a namespace's lost actors, newest first. A listing must not create the index volume,
/// so a missing one is reported as `VolumeNotFound` and [`list_lost_actors`] treats it as
/// empty.
pub struct IndexListLostActors;

impl Command for IndexListLostActors {
	const TAG: CommandTag = CommandTag(PEGBOARD_INDEX_LIST_LOST_ACTORS);
	const READ_ONLY: bool = true;
	const CREATE_IF_MISSING: bool = false;
	type Request = rivet_data::versioned::IndexListLostActorsRequest;
	type Response = rivet_data::versioned::IndexListLostActorsResponse;
}

/// Reads when one destroyed incarnation of an actor left the index. A bucket volume that was
/// never created holds no destroyed entries.
pub struct IndexReadDestroyedActor;

impl Command for IndexReadDestroyedActor {
	const TAG: CommandTag = CommandTag(PEGBOARD_INDEX_READ_DESTROYED_ACTOR);
	const READ_ONLY: bool = true;
	const CREATE_IF_MISSING: bool = false;
	type Request = rivet_data::versioned::IndexReadDestroyedActorRequest;
	type Response = rivet_data::versioned::IndexReadDestroyedActorResponse;
}

pub struct IndexInsertEnvoy;

impl Command for IndexInsertEnvoy {
	const TAG: CommandTag = CommandTag(PEGBOARD_INDEX_INSERT_ENVOY);
	const CREATE_IF_MISSING: bool = true;
	type Request = rivet_data::versioned::IndexInsertEnvoyRequest;
	type Response = rivet_data::versioned::IndexInsertEnvoyResponse;
}

/// Lists one pool's envoy keys. A pool with no index volume has no entries.
pub struct IndexListEnvoys;

impl Command for IndexListEnvoys {
	const TAG: CommandTag = CommandTag(PEGBOARD_INDEX_LIST_ENVOYS);
	const CREATE_IF_MISSING: bool = false;
	type Request = rivet_data::versioned::IndexListEnvoysRequest;
	type Response = rivet_data::versioned::IndexListEnvoysResponse;
}

/// Moves an envoy's active entries to its new heartbeat and route under the names it serves,
/// unless a newer connection of the envoy already wrote its own. The reply says so.
pub struct IndexUpsertActiveEnvoy;

impl Command for IndexUpsertActiveEnvoy {
	const TAG: CommandTag = CommandTag(PEGBOARD_INDEX_UPSERT_ACTIVE_ENVOY);
	const CREATE_IF_MISSING: bool = true;
	type Request = rivet_data::versioned::IndexUpsertActiveEnvoyRequest;
	type Response = rivet_data::versioned::IndexUpsertActiveEnvoyResponse;
}

/// Removes an envoy's active entries and state, unless a newer connection of the envoy owns
/// them. Deleting an envoy that is already gone is a no-op, so retries are safe.
pub struct IndexDeleteActiveEnvoy;

impl Command for IndexDeleteActiveEnvoy {
	const TAG: CommandTag = CommandTag(PEGBOARD_INDEX_DELETE_ACTIVE_ENVOY);
	const CREATE_IF_MISSING: bool = true;
	type Request = rivet_data::versioned::IndexDeleteActiveEnvoyRequest;
	type Response = rivet_data::versioned::IndexDeleteActiveEnvoyResponse;
}

/// Lists a namespace's pools. A namespace with no catalog volume has no pools.
pub struct IndexListEnvoyPools;

impl Command for IndexListEnvoyPools {
	const TAG: CommandTag = CommandTag(PEGBOARD_INDEX_LIST_ENVOY_POOLS);
	const CREATE_IF_MISSING: bool = false;
	type Request = rivet_data::versioned::IndexListEnvoyPoolsRequest;
	type Response = rivet_data::versioned::IndexListEnvoyPoolsResponse;
}

/// Lists one pool's envoys serving one actor name whose latest heartbeat is inside the
/// eligibility window, with their routes. A pool with no active index volume has no entries.
pub struct IndexListActiveEnvoys;

impl Command for IndexListActiveEnvoys {
	const TAG: CommandTag = CommandTag(PEGBOARD_INDEX_LIST_ACTIVE_ENVOYS);
	const CREATE_IF_MISSING: bool = false;
	type Request = rivet_data::versioned::IndexListActiveEnvoysRequest;
	type Response = rivet_data::versioned::IndexListActiveEnvoysResponse;
}

/// Lists the state of every envoy of one pool whose latest heartbeat is inside the eligibility
/// window, whatever names it serves. A pool with no active index volume has no entries.
pub struct IndexListActiveEnvoyStates;

impl Command for IndexListActiveEnvoyStates {
	const TAG: CommandTag = CommandTag(PEGBOARD_INDEX_LIST_ACTIVE_ENVOY_STATES);
	const CREATE_IF_MISSING: bool = false;
	type Request = rivet_data::versioned::IndexListActiveEnvoyStatesRequest;
	type Response = rivet_data::versioned::IndexListActiveEnvoyStatesResponse;
}

pub fn register(registry: &mut CommandRegistry, ctx: &EngineContext) -> Result<()> {
	let buckets = ctx.config().pegboard().actor_index_buckets_per_name();
	crate::catalog::register(registry, ctx)?;
	crate::envoy_ring::register(registry, ctx)?;
	crate::pool_admin::register(registry, ctx)?;
	let concurrency = ctx.config().pegboard().command_concurrency.index();
	registry.register_with_concurrency::<IndexInsertActor>(
		concurrency,
		move |db: KvHandle, request| insert_actor_handler(buckets, db, request),
	)?;
	let clock = ctx.env().clock();
	registry.register_with_concurrency::<IndexDeleteActor>(
		concurrency,
		move |db: KvHandle, request| delete_actor_handler(buckets, clock.clone(), db, request),
	)?;
	registry.register_snapshot_read::<IndexReadDestroyedActor>(
		concurrency,
		None,
		move |db: KvHandle, request| read_destroyed_actor_handler(buckets, db, request),
	)?;
	registry.register_with_concurrency::<IndexListActors>(
		concurrency,
		move |db: KvHandle, request| list_actors_handler(buckets, db, request),
	)?;
	registry.register_with_concurrency::<IndexInsertLostActor>(
		concurrency,
		|db: KvHandle, request| insert_lost_actor_handler(db, request),
	)?;
	registry.register_with_concurrency::<IndexDeleteLostActor>(
		concurrency,
		|db: KvHandle, request| delete_lost_actor_handler(db, request),
	)?;
	registry.register_snapshot_read::<IndexListLostActors>(
		concurrency,
		None,
		|db: KvHandle, request| list_lost_actors_handler(db, request),
	)?;
	registry
		.register_with_concurrency::<IndexInsertEnvoy>(concurrency, |db: KvHandle, request| {
			insert_envoy_handler(db, request)
		})?;
	registry
		.register_with_concurrency::<IndexListEnvoys>(concurrency, |db: KvHandle, request| {
			list_envoys_handler(db, request)
		})?;
	registry.register_with_concurrency::<IndexUpsertActiveEnvoy>(
		concurrency,
		|db: KvHandle, request| upsert_active_envoy_handler(db, request),
	)?;
	registry.register_with_concurrency::<IndexDeleteActiveEnvoy>(
		concurrency,
		|db: KvHandle, request| delete_active_envoy_handler(db, request),
	)?;
	registry.register_with_concurrency::<IndexListEnvoyPools>(
		concurrency,
		|db: KvHandle, request| list_envoy_pools_handler(db, request),
	)?;
	let clock = ctx.env().clock();
	registry.register_with_concurrency::<IndexListActiveEnvoys>(
		concurrency,
		move |db: KvHandle, request| list_active_envoys_handler(clock.clone(), db, request),
	)?;
	let clock = ctx.env().clock();
	registry.register_with_concurrency::<IndexListActiveEnvoyStates>(
		concurrency,
		move |db: KvHandle, request| list_active_envoy_states_handler(clock.clone(), db, request),
	)?;

	Ok(())
}

/// Fails unless `db` is the bucket volume of its namespace and name that holds `actor_id`'s entry.
fn ensure_actor_bucket(db: &KvHandle, actor_id: Id, buckets: u64) -> Result<()> {
	let bucket = ActorIndexVolume::parse_bucket(db.volume_key())?;
	ensure!(
		bucket == actor_index_bucket(actor_id, buckets),
		"wrong actor index bucket volume"
	);
	Ok(())
}

async fn insert_actor_handler(
	buckets: u64,
	db: KvHandle,
	request: wire::IndexInsertActorRequest,
) -> Result<()> {
	let actor_id = Id::from_slice(&request.actor_id).context("invalid index actor id")?;
	ensure_actor_bucket(&db, actor_id, buckets)?;
	let key = ActorIndexKey::new(request.create_unix_ms, actor_id);
	let destroyed_key = DestroyedActorIndexKey::new(request.create_unix_ms, actor_id);

	// An insert that arrives after the incarnation was destroyed must not list it as live again.
	let mut txn = db.begin().await?;
	if txn.get(&destroyed_key.pack()).await?.is_some() {
		return Ok(());
	}
	txn.put(&key.pack(), &[])?;
	db.commit(txn).await?;

	Ok(())
}

/// Moves the actor's creation entry to the destroyed entries, stamped with the current time, so
/// listings that ask for destroyed actors still find it. Deleting an entry that was already
/// moved keeps the first stamp, so retries are safe.
async fn delete_actor_handler(
	buckets: u64,
	clock: Arc<dyn Clock>,
	db: KvHandle,
	request: wire::IndexDeleteActorRequest,
) -> Result<()> {
	let actor_id = Id::from_slice(&request.actor_id).context("invalid index actor id")?;
	ensure_actor_bucket(&db, actor_id, buckets)?;
	let key = ActorIndexKey::new(request.create_unix_ms, actor_id);
	let destroyed_key = DestroyedActorIndexKey::new(request.create_unix_ms, actor_id);
	let now_unix_ms = clock.observe()?.unix_ms;

	let mut txn = db.begin().await?;
	txn.delete(&key.pack())?;
	if txn.get(&destroyed_key.pack()).await?.is_none() {
		let entry = wire::DestroyedActorIndexEntry {
			destroy_unix_ms: now_unix_ms,
		};
		txn.put(
			&destroyed_key.pack(),
			&destroyed_key.serialize(at_write_version(&db, entry)?)?,
		)?;
	}
	db.commit(txn).await?;

	Ok(())
}

async fn read_destroyed_actor_handler(
	buckets: u64,
	db: KvHandle,
	request: wire::IndexReadDestroyedActorRequest,
) -> Result<wire::IndexReadDestroyedActorResponse> {
	let actor_id = Id::from_slice(&request.actor_id).context("invalid index actor id")?;
	ensure_actor_bucket(&db, actor_id, buckets)?;
	let key = DestroyedActorIndexKey::new(request.create_unix_ms, actor_id);

	let destroy_unix_ms = match db.snapshot().await?.get(&key.pack()).await? {
		Some(value) => Some(key.deserialize(value.into())?.destroy_unix_ms),
		None => None,
	};
	Ok(wire::IndexReadDestroyedActorResponse { destroy_unix_ms })
}

/// Lists one bucket's entries, newest first, strictly after `request.after`, with its
/// destroyed entries merged in when the request asks for them. Reads at most
/// `min(limit, 100) + 1` entries of each kind.
async fn list_actors_handler(
	buckets: u64,
	db: KvHandle,
	request: wire::IndexListActorsRequest,
) -> Result<wire::IndexListActorsResponse> {
	let bucket = ActorIndexVolume::parse_bucket(db.volume_key())?;
	ensure!(bucket < buckets, "actor index bucket out of range");
	ensure!(
		request.limit > 0,
		"actor index listing limit must be positive"
	);
	let limit = (request.limit as usize).min(PAGE_SIZE);
	let after = match &request.after {
		Some(after) => Some((
			after.create_unix_ms,
			Id::from_slice(&after.actor_id).context("invalid index cursor actor id")?,
		)),
		None => None,
	};

	let mut snapshot = db.snapshot().await?;

	let live_range = ActorIndexPrefix::new().range();
	let live_upper = match after {
		Some((created_at, actor_id)) => ActorIndexKey::new(created_at, actor_id).pack().to_vec(),
		None => live_range.end.clone(),
	};
	let live_rows = snapshot
		.scan(
			(
				Bound::Included(live_range.start.as_slice()),
				Bound::Excluded(live_upper.as_slice()),
			),
			Some(limit + 1),
			true,
		)
		.await?;
	let mut entries = Vec::with_capacity(live_rows.len());
	for (key, _) in live_rows {
		let key = ActorIndexKey::unpack(&key).context("invalid index actor key")?;
		entries.push((cursor_of(key.created_at, key.actor_id), None));
	}

	if request.include_destroyed {
		let destroyed_range = DestroyedActorIndexPrefix::new().range();
		let destroyed_upper = match after {
			Some((created_at, actor_id)) => DestroyedActorIndexKey::new(created_at, actor_id)
				.pack()
				.to_vec(),
			None => destroyed_range.end.clone(),
		};
		let destroyed_rows = snapshot
			.scan(
				(
					Bound::Included(destroyed_range.start.as_slice()),
					Bound::Excluded(destroyed_upper.as_slice()),
				),
				Some(limit + 1),
				true,
			)
			.await?;
		for (raw_key, value) in destroyed_rows {
			let key = DestroyedActorIndexKey::unpack(&raw_key)
				.context("invalid destroyed actor index key")?;
			let entry = key.deserialize(value.into())?;
			entries.push((
				cursor_of(key.created_at, key.actor_id),
				Some(entry.destroy_unix_ms),
			));
		}

		// Both scans are newest first; merge them into one order.
		entries.sort_by(|(a, _), (b, _)| compare_entries(b, a));
	}

	let has_more = entries.len() > limit;
	entries.truncate(limit);
	let mut actors = Vec::with_capacity(entries.len());
	let mut destroyed = Vec::new();
	for (cursor, destroy_unix_ms) in entries {
		if let Some(destroy_unix_ms) = destroy_unix_ms {
			destroyed.push(wire::IndexDestroyedActor {
				create_unix_ms: cursor.create_unix_ms,
				actor_id: cursor.actor_id.clone(),
				destroy_unix_ms,
			});
		}
		actors.push(cursor);
	}

	Ok(wire::IndexListActorsResponse {
		actors,
		has_more,
		destroyed,
	})
}

async fn insert_lost_actor_handler(
	db: KvHandle,
	request: wire::IndexInsertLostActorRequest,
) -> Result<()> {
	let actor_id = Id::from_slice(&request.actor_id).context("invalid lost index actor id")?;
	let key = LostActorIndexKey::new(request.lost_unix_ms, actor_id);

	let mut txn = db.begin().await?;
	txn.put(&key.pack(), &[])?;
	db.commit(txn).await?;

	Ok(())
}

async fn delete_lost_actor_handler(
	db: KvHandle,
	request: wire::IndexDeleteLostActorRequest,
) -> Result<()> {
	let actor_id = Id::from_slice(&request.actor_id).context("invalid lost index actor id")?;
	let key = LostActorIndexKey::new(request.lost_unix_ms, actor_id);

	let mut txn = db.begin().await?;
	txn.delete(&key.pack())?;
	db.commit(txn).await?;

	Ok(())
}

/// Lists the lost entries newest first, strictly after `request.after`. Reads at most
/// `min(limit, 100) + 1` entries.
async fn list_lost_actors_handler(
	db: KvHandle,
	request: wire::IndexListLostActorsRequest,
) -> Result<wire::IndexListLostActorsResponse> {
	ensure!(
		request.limit > 0,
		"lost actor index listing limit must be positive"
	);
	let limit = (request.limit as usize).min(PAGE_SIZE);
	let range = LostActorIndexPrefix::new().range();
	let upper = match &request.after {
		Some(after) => {
			let actor_id =
				Id::from_slice(&after.actor_id).context("invalid lost index cursor actor id")?;
			LostActorIndexKey::new(after.lost_unix_ms, actor_id)
				.pack()
				.to_vec()
		}
		None => range.end.clone(),
	};

	let mut snapshot = db.snapshot().await?;
	let rows = snapshot
		.scan(
			(
				Bound::Included(range.start.as_slice()),
				Bound::Excluded(upper.as_slice()),
			),
			Some(limit + 1),
			true,
		)
		.await?;
	let has_more = rows.len() > limit;
	let mut actors = Vec::with_capacity(rows.len().min(limit));
	for (raw_key, _) in rows.into_iter().take(limit) {
		let key = LostActorIndexKey::unpack(&raw_key).context("invalid lost actor index key")?;
		actors.push(wire::IndexLostActorCursor {
			lost_unix_ms: key.lost_unix_ms,
			actor_id: key.actor_id.as_bytes().into(),
		});
	}

	Ok(wire::IndexListLostActorsResponse { actors, has_more })
}

/// One page of a namespace's lost actors.
pub struct LostActorPage {
	/// Entries in descending `(lost_unix_ms, actor_id)` order.
	pub actors: Vec<wire::IndexLostActorCursor>,
	/// The position to resume from, present only when more entries may follow.
	pub cursor: Option<wire::IndexLostActorCursor>,
}

/// Lists up to `limit` (at most 100) lost actors of `namespace`, newest first, strictly after
/// `after`. Legacy: an ungrouped namespace has no lost actor index, so it lists none.
pub async fn list_lost_actors(
	ctx: &EngineContext,
	namespace: &crate::NamespaceStanding,
	after: Option<wire::IndexLostActorCursor>,
	limit: usize,
) -> Result<LostActorPage> {
	ensure!(limit > 0, "lost actor listing limit must be positive");
	let limit = limit.min(PAGE_SIZE);
	let Some(group) = namespace.group_id() else {
		return Ok(LostActorPage {
			actors: Vec::new(),
			cursor: None,
		});
	};
	let result = ctx
		.depot()
		.command::<IndexListLostActors>(
			&LostActorIndexVolume::new(group).volume_key(),
			wire::IndexListLostActorsRequest {
				after,
				limit: limit as u32,
			},
		)
		.await;
	let page = match result {
		Ok(page) => page,
		Err(error) if is_volume_not_found(&error) => wire::IndexListLostActorsResponse {
			actors: Vec::new(),
			has_more: false,
		},
		Err(error) => return Err(error),
	};
	let cursor = match page.has_more {
		true => page.actors.last().cloned(),
		false => None,
	};
	Ok(LostActorPage {
		actors: page.actors,
		cursor,
	})
}

fn cursor_of(create_unix_ms: i64, actor_id: Id) -> wire::IndexActorCursor {
	wire::IndexActorCursor {
		create_unix_ms,
		actor_id: actor_id.as_bytes().into(),
	}
}

async fn insert_envoy_handler(db: KvHandle, request: wire::IndexInsertEnvoyRequest) -> Result<()> {
	let volume = EnvoyIndexVolume::from_volume_key(db.volume_key())?;
	let key = EnvoyIndexKey::new(request.create_unix_ms, request.envoy_key.to_string());

	let mut txn = db.begin().await?;
	txn.put(&key.pack(), &[])?;
	db.commit(txn).await?;
	crate::metrics::ENVOY_INDEX_UPSERTS
		.with_label_values(&[&volume.namespace, "connect"])
		.inc();

	Ok(())
}

async fn list_envoys_handler(
	db: KvHandle,
	request: wire::IndexListEnvoysRequest,
) -> Result<wire::IndexListEnvoysResponse> {
	EnvoyIndexVolume::from_volume_key(db.volume_key())?;
	let envoy_range = EnvoyIndexPrefix::new().range();
	let (entries, has_more) = scan_page(&db, envoy_range, request.cursor.as_deref()).await?;
	let cursor = if has_more {
		entries.last().map(|(key, _)| key.clone())
	} else {
		None
	};

	let mut envoy_keys = Vec::with_capacity(entries.len());
	for (raw_key, _) in entries {
		let key = EnvoyIndexKey::unpack(&raw_key).context("invalid index envoy key")?;
		envoy_keys.push(key.envoy_key.into());
	}

	Ok(wire::IndexListEnvoysResponse {
		envoy_keys,
		cursor: cursor.map(Into::into),
	})
}

/// Lists configured pools for internal discovery of their envoy indexes.
async fn list_envoy_pools_handler(
	db: KvHandle,
	_request: (),
) -> Result<wire::IndexListEnvoyPoolsResponse> {
	EnvoyPoolIndexVolume::from_volume_key(db.volume_key())?;
	let range = EnvoyPoolPrefix::new().range();
	let rows = db
		.snapshot()
		.await?
		.scan(
			(
				Bound::Included(range.start.as_slice()),
				Bound::Excluded(range.end.as_slice()),
			),
			None,
			false,
		)
		.await?;
	let pools = rows
		.into_iter()
		.map(|(key, _)| {
			EnvoyPoolKey::unpack(&key)
				.map(|key| key.pool_name.into())
				.context("invalid envoy pool key")
		})
		.collect::<Result<_>>()?;
	Ok(wire::IndexListEnvoyPoolsResponse { pools })
}

/// Reconciliation progress belongs to the exclusive volume opening. A request may time out
/// between pages; another command resumes the last completed page. A new opening starts over
/// because a previous binary may have maintained either historical layout during a handoff.
#[derive(Default)]
struct ActiveEnvoyIndexOpening {
	reconciliation: tokio::sync::Mutex<ActiveEnvoyIndexProgress>,
}

#[derive(Default)]
struct ActiveEnvoyIndexProgress {
	phase: ActiveEnvoyReconciliation,
	window: ReconciliationScanWindow,
}

/// Pending exclusive ends of ranges split after a scan deadline, innermost first when
/// popped. Exhausting one range advances the inclusive start even if it had no live rows.
#[derive(Default)]
struct ReconciliationScanWindow {
	start: Vec<u8>,
	ends: VecDeque<Vec<u8>>,
	short_attempts_remaining: usize,
	short_deadline: Option<u64>,
}

impl ReconciliationScanWindow {
	fn retry_pending(&self) -> bool {
		self.short_attempts_remaining > 0 || !self.ends.is_empty()
	}

	fn bounds(&self, range: &Range<Vec<u8>>, after: Option<&[u8]>) -> (Vec<u8>, Vec<u8>) {
		let mut start = self.start.as_slice().max(&range.start).to_vec();
		if let Some(after) = after.filter(|after| *after >= start.as_slice()) {
			start = after.to_vec();
			start.push(0);
		}
		let end = self.ends.back().unwrap_or(&range.end).clone();
		(start, end)
	}

	fn split(&mut self, start: &[u8], end: &[u8]) -> bool {
		let common = start.iter().zip(end).take_while(|(a, b)| a == b).count();
		let mut boundary = start[..common].to_vec();
		match start.get(common) {
			None if end[common] == 0 && end.len() == common + 1 => return false,
			None => boundary.push(end[common] / 2),
			Some(&low) if end[common] - low > 1 => boundary.push(low + (end[common] - low) / 2),
			Some(_) if end.len() > common + 1 => boundary.push(end[common]),
			Some(_) => {
				boundary.push(start[common]);
				// Both sides are adjacent at their first differing byte. Bisect the suffix
				// under the lower byte, which is entirely below the exclusive end.
				let suffix = &start[common + 1..];
				if let Some(index) = suffix.iter().position(|&byte| byte != u8::MAX) {
					boundary.extend_from_slice(&suffix[..index]);
					let byte = suffix[index];
					boundary.push(byte + (u8::MAX - byte).div_ceil(2));
				} else {
					boundary.extend_from_slice(suffix);
					boundary.push(128);
				}
			}
		}
		if boundary.len() > MAX_KV_KEY_BYTES {
			return false;
		}
		if self.ends.len() == MAX_RECONCILIATION_PENDING_RANGES {
			// The oldest end only separates two unvisited ranges. The phase's original
			// end still bounds their union, so dropping that boundary skips no keys.
			self.ends.pop_front();
		}
		self.ends.push_back(boundary);
		true
	}

	fn advance(&mut self) -> bool {
		let Some(end) = self.ends.pop_back() else {
			return false;
		};
		self.start = end;
		true
	}

	fn coalesce_pending(&mut self) {
		self.ends.clear();
		self.short_attempts_remaining = 0;
		self.short_deadline = None;
	}
}

/// Optional immutable node-state cache for one reconciliation phase. Source state cannot
/// change while the opening gate is held. Reservations share the filesystem process budget;
/// skipped reservations only cost another point read, never correctness or forward progress.
#[derive(Default)]
struct ActiveEnvoyStateCache {
	entries: BTreeMap<String, CachedActiveEnvoyState>,
	bytes: usize,
}
struct CachedActiveEnvoyState {
	value: Option<Arc<wire::ActiveEnvoyState>>,
	_reservation: depot_client::filesystem::CacheReservation,
}
impl ActiveEnvoyStateCache {
	async fn get(
		&mut self,
		db: &KvHandle,
		envoy_key: &str,
	) -> Result<Option<Arc<wire::ActiveEnvoyState>>> {
		if let Some(entry) = self.entries.get(envoy_key) {
			return Ok(entry.value.clone());
		}
		// A view retaining a page of large node states can exceed its operation budget.
		// Give each full-state point read its own view, independent of the route page.
		let key = ActiveEnvoyStateKey::new(envoy_key.to_owned());
		let mut snapshot = db.snapshot().await?;
		let raw = snapshot.get(&key.pack()).await?;
		let encoded_bytes = raw.as_ref().map_or(0, Vec::len);
		let value = raw
			.map(|raw| key.deserialize(raw.into()).map(Arc::new))
			.transpose()?;
		let bytes = encoded_bytes
			.saturating_add(value.as_ref().map_or(0, |state| {
				state
					.names
					.capacity()
					.saturating_mul(std::mem::size_of::<vbare::Str>())
			}))
			.saturating_add(envoy_key.len())
			.saturating_add(256);
		// This is a temporary adapter cache; the shared process reservation is the
		// aggregate bound across openings, and this cap bounds one opening's share.
		if self.bytes.saturating_add(bytes) <= 16 * 1024 * 1024
			&& let Some(reservation) = db.reserve_cache(bytes)
		{
			self.bytes += bytes;
			self.entries.insert(
				envoy_key.to_owned(),
				CachedActiveEnvoyState {
					value: value.clone(),
					_reservation: reservation,
				},
			);
		}
		Ok(value)
	}
}

/// A contradictory pair remains durable until every other route of its node is gone.
/// A new opening can therefore rediscover the same ambiguity after partial cleanup.
#[derive(Clone)]
struct ActiveEnvoyAmbiguity {
	canonical: Vec<u8>,
	legacy: Vec<u8>,
}
impl ActiveEnvoyAmbiguity {
	fn is_witness(&self, key: &[u8]) -> bool {
		key == self.canonical || key == self.legacy
	}
}
type ActiveEnvoyAmbiguities = BTreeMap<String, ActiveEnvoyAmbiguity>;

#[derive(Default)]
struct LegacyProbes {
	// A failed page has not changed its legacy rows. Keep its answers across retries.
	presence: BTreeMap<String, bool>,
	retry: Option<String>,
}

enum ActiveEnvoyReconciliation {
	/// Validate current pointers, import legacy rows, and retain ambiguous witness pairs.
	RepairingRoutes {
		after: Option<Vec<u8>>,
		ambiguous: ActiveEnvoyAmbiguities,
		states: ActiveEnvoyStateCache,
		legacy_probes: Option<LegacyProbes>,
	},
	/// Remove other names of ambiguous nodes, including names preceding their witnesses.
	CleaningAmbiguousRoutes {
		after: Option<Vec<u8>>,
		witnesses: ActiveEnvoyAmbiguities,
	},
	/// Every other route is gone; each contradictory pair can now be removed atomically.
	RemovingAmbiguityWitnesses {
		remaining: ActiveEnvoyAmbiguities,
	},
	/// Rebuild missing version summaries from bounded pages of authoritative state.
	AddingVersions {
		after: Option<Vec<u8>>,
	},
	/// Remove summaries that no longer name a node's current heartbeat and version.
	PruningVersions {
		after: Option<Vec<u8>>,
		states: ActiveEnvoyStateCache,
	},
	/// Populate stable candidate catalogs from validated, bounded source pages. Older
	/// binaries ignore these catalogs, so rebuild them at every exclusive opening.
	AddingNameVersions {
		after: Option<Vec<u8>>,
	},
	AddingPoolVersions {
		after: Option<Vec<u8>>,
	},
	/// Only canonical allocation rows remain; ordinary handlers may serve and mutate them.
	Ready,
}
impl Default for ActiveEnvoyReconciliation {
	fn default() -> Self {
		Self::RepairingRoutes {
			after: None,
			ambiguous: ActiveEnvoyAmbiguities::new(),
			states: ActiveEnvoyStateCache::default(),
			legacy_probes: Some(LegacyProbes::default()),
		}
	}
}

type IndexRepairs = BTreeMap<Vec<u8>, Option<Vec<u8>>>;
async fn apply_index_repairs(db: &KvHandle, repairs: IndexRepairs) -> Result<()> {
	if repairs.is_empty() {
		return Ok(());
	}
	let mut txn = db.begin().await?;
	for (key, value) in repairs {
		match value {
			Some(value) => txn.put(&key, &value)?,
			None => txn.delete(&key)?,
		}
	}
	db.commit(txn).await?;
	Ok(())
}
pub(crate) fn shrink_index_page(error: &anyhow::Error, rows: &mut usize) -> bool {
	if *rows > 1
		&& matches!(
			error.downcast_ref::<depot_client::filesystem::Error>(),
			Some(depot_client::filesystem::Error::TooLarge)
		) {
		*rows = (*rows / 2).max(1);
		true
	} else {
		false
	}
}
fn unpack_active_envoy_row(raw: &[u8]) -> Result<(ActiveEnvoyIndexKey, bool)> {
	match ActiveEnvoyIndexKey::unpack(raw) {
		Ok(key) => Ok((key, false)),
		Err(_) => {
			let key =
				LegacyActiveEnvoyIndexKey::unpack(raw).context("invalid active envoy index key")?;
			Ok((
				ActiveEnvoyIndexKey::new(
					key.name,
					DescendingU64(u64::from(ENVOY_VERSION_BEFORE_VERSIONS)),
					key.heartbeat_unix_ms,
					key.envoy_key,
				),
				true,
			))
		}
	}
}

async fn probe_legacy_routes(
	snapshot: &mut depot_worker::command::Transaction,
	name: &str,
	deadline: u64,
) -> depot_client::filesystem::Result<bool> {
	let lower = LegacyActiveEnvoyIndexKey::new(name.to_owned(), i64::MIN, String::new()).pack();
	let range = ActiveEnvoyIndexNamePrefix::new(name.to_owned()).range();
	let rows = snapshot
		.scan_with_deadline(
			(
				Bound::Included(lower.as_ref()),
				Bound::Excluded(range.end.as_slice()),
			),
			1,
			deadline,
		)
		.await?;
	Ok(!rows.is_empty())
}

async fn reconcile_active_envoy_page(
	db: &KvHandle,
	snapshot: &mut depot_worker::command::Transaction,
	rows: &[(Vec<u8>, Vec<u8>)],
	progress: &mut ActiveEnvoyReconciliation,
	write_version: u16,
	cutoff: u64,
) -> Result<(IndexRepairs, ActiveEnvoyAmbiguities)> {
	let mut repairs = IndexRepairs::new();
	let mut newly_ambiguous = ActiveEnvoyAmbiguities::new();
	match progress {
		ActiveEnvoyReconciliation::RepairingRoutes {
			ambiguous,
			states,
			legacy_probes,
			..
		} => {
			for (raw, value) in rows {
				let (key, legacy) = unpack_active_envoy_row(raw)?;
				if let Some(witness) = ambiguous
					.get(&key.envoy_key)
					.or_else(|| newly_ambiguous.get(&key.envoy_key))
				{
					if !witness.is_witness(raw) {
						repairs.insert(raw.clone(), None);
					}
					continue;
				}
				let stored = states.get(db, &key.envoy_key).await?;
				let Some(stored) = stored.filter(|state| {
					state.heartbeat_unix_ms == key.heartbeat_unix_ms
						&& (legacy || u64::from(state.version) == key.version.0)
						&& state.names.iter().any(|name| &**name == key.name.as_str())
				}) else {
					repairs.insert(raw.clone(), None);
					continue;
				};
				let canonical = ActiveEnvoyIndexKey::new(
					key.name.clone(),
					DescendingU64(u64::from(stored.version)),
					key.heartbeat_unix_ms,
					key.envoy_key.clone(),
				);
				let old = LegacyActiveEnvoyIndexKey::new(
					key.name.clone(),
					key.heartbeat_unix_ms,
					key.envoy_key.clone(),
				);
				let entry = canonical.deserialize(value.clone().into())?;
				let other = if legacy {
					snapshot.get(&canonical.pack()).await?
				} else {
					let may_have_legacy = match legacy_probes {
						None => true,
						Some(probes) => match probes.presence.get(&key.name) {
							Some(&present) => present,
							None => {
								let probe = if db.clock().boot_ms()? >= cutoff {
									Err(depot_client::filesystem::Error::DeadlineExceeded)
								} else {
									probe_legacy_routes(snapshot, &key.name, cutoff).await
								};
								match probe {
									Ok(present) => {
										probes.presence.insert(key.name.clone(), present);
										present
									}
									Err(
										error @ depot_client::filesystem::Error::DeadlineExceeded,
									) => {
										probes.retry = Some(key.name.clone());
										return Err(error.into());
									}
									Err(error) => return Err(error.into()),
								}
							}
						},
					};
					if may_have_legacy {
						snapshot.get(&old.pack()).await?
					} else {
						None
					}
				};
				if let Some(other) = &other {
					let other = canonical.deserialize(other.clone().into())?;
					if entry.worker_id != other.worker_id
						|| entry.connection_id != other.connection_id
					{
						newly_ambiguous.insert(
							key.envoy_key,
							ActiveEnvoyAmbiguity {
								canonical: canonical.pack().to_vec(),
								legacy: old.pack().to_vec(),
							},
						);
						continue;
					}
				}
				// The supported predecessor (v3-20) uses canonical keys even with v1
				// value encoding. Legacy compatibility is import-only, not dual writing.
				if legacy {
					if other.is_none() {
						repairs.insert(
							canonical.pack().to_vec(),
							Some(
								canonical
									.serialize(AtVersion::new(entry, write_version))?
									.to_vec(),
							),
						);
					}
					repairs.insert(old.pack().to_vec(), None);
				} else if other.is_some() {
					repairs.insert(old.pack().to_vec(), None);
				}
			}
		}
		ActiveEnvoyReconciliation::CleaningAmbiguousRoutes { witnesses, .. } => {
			for (raw, _) in rows {
				let (key, _) = unpack_active_envoy_row(raw)?;
				if let Some(witness) = witnesses.get(&key.envoy_key)
					&& !witness.is_witness(raw)
				{
					repairs.insert(raw.clone(), None);
				}
			}
		}
		ActiveEnvoyReconciliation::AddingVersions { .. } => {
			for (raw, value) in rows {
				let key = ActiveEnvoyStateKey::unpack(raw)?;
				let state = key.deserialize(value.clone().into())?;
				let version = ActiveEnvoyVersionKey::new(
					DescendingU64(u64::from(state.version)),
					state.heartbeat_unix_ms,
					key.envoy_key,
				)
				.pack();
				if snapshot.get(&version).await?.is_none() {
					repairs.insert(version.to_vec(), Some(Vec::new()));
				}
			}
		}
		ActiveEnvoyReconciliation::PruningVersions { states, .. } => {
			for (raw, _) in rows {
				let key = ActiveEnvoyVersionKey::unpack(raw)?;
				let state = states.get(db, &key.envoy_key).await?;
				if state.is_none_or(|state| {
					state.heartbeat_unix_ms != key.heartbeat_unix_ms
						|| u64::from(state.version) != key.version.0
				}) {
					repairs.insert(raw.clone(), None);
				}
			}
		}
		ActiveEnvoyReconciliation::AddingNameVersions { .. }
		| ActiveEnvoyReconciliation::AddingPoolVersions { .. } => {
			for (raw, _) in rows {
				let catalog = if matches!(
					progress,
					ActiveEnvoyReconciliation::AddingNameVersions { .. }
				) {
					let key = ActiveEnvoyIndexKey::unpack(raw)?;
					ActiveEnvoyNameVersionKey::new(key.name, key.version)
						.pack()
						.to_vec()
				} else {
					let key = ActiveEnvoyVersionKey::unpack(raw)?;
					ActiveEnvoyPoolVersionKey::new(key.version).pack().to_vec()
				};
				if !repairs.contains_key(&catalog) && snapshot.get(&catalog).await?.is_none() {
					repairs.insert(catalog, Some(Vec::new()));
				}
			}
		}
		ActiveEnvoyReconciliation::Ready
		| ActiveEnvoyReconciliation::RemovingAmbiguityWitnesses { .. } => {
			unreachable!("phase handled before source reads")
		}
	}
	Ok((repairs, newly_ambiguous))
}

/// Reconcile once per exclusive opening. Use the normal read budget until a fresh command's
/// scan times out, then let the next command subdivide that range within a shared short budget.
/// If a normal-budget read of a narrowed range still takes longer than the short budget, merge
/// the unread suffix. Scan windows and committed repair cursors survive command retries.
/// TooLarge shrinks a page without advancing its cursor.
/// An abandoned commit fences and reopens normally.
/// Empty speculative volumes require no creating transaction here.
pub(crate) async fn prepare_active_envoy_index(db: &KvHandle, write_version: u16) -> Result<()> {
	prepare_active_envoy_index_with_budget(db, write_version, db.admitted_budget_ms()).await
}

/// Let a waiting heartbeat release the pool lock before reading the pool record when
/// reconciliation has a retry that needs the time from a fresh command.
pub(crate) async fn defer_queued_heartbeat_for_reconciliation(db: &KvHandle) -> Result<()> {
	let budget_ms = db.admitted_budget_ms();
	let now = db.clock().boot_ms()?;
	let margin_ms = reconciliation_finish_margin_ms(budget_ms);
	let cutoff = db.deadline_boot_ms().saturating_sub(margin_ms);
	// This reservation covers the pool-record read as well as the retry itself.
	if now.saturating_add(reconciliation_scan_budget_ms(budget_ms, margin_ms)) <= cutoff {
		return Ok(());
	}
	let opening = db.opening_state::<ActiveEnvoyIndexOpening>().await?;
	let Ok(progress) = opening.reconciliation.try_lock() else {
		return Ok(());
	};
	let probe_pending = matches!(
		&progress.phase,
		ActiveEnvoyReconciliation::RepairingRoutes { legacy_probes: Some(probes), .. }
			if probes.retry.is_some()
	);
	if probe_pending || progress.window.retry_pending() {
		return Err(depot_client::filesystem::Error::DeadlineExceeded.into());
	}
	Ok(())
}

/// `reconciliation_budget_ms` excludes work the handler must do before reconciliation.
/// Keep lock wait time in the budget so a queued command cannot displace a fresh retry.
pub(crate) async fn prepare_active_envoy_index_with_budget(
	db: &KvHandle,
	write_version: u16,
	reconciliation_budget_ms: u64,
) -> Result<()> {
	let write_version = rivet_data::pegboard_actor::record_write_version(write_version);
	let opening = db.opening_state::<ActiveEnvoyIndexOpening>().await?;
	let (mut opening_progress, queued) = match opening.reconciliation.try_lock() {
		Ok(progress) => (progress, false),
		Err(_) => (opening.reconciliation.lock().await, true),
	};
	if matches!(opening_progress.phase, ActiveEnvoyReconciliation::Ready) {
		return Ok(());
	}
	let ActiveEnvoyIndexProgress {
		phase: progress,
		window,
	} = &mut *opening_progress;
	let clock = db.clock();
	let margin = reconciliation_finish_margin_ms(db.admitted_budget_ms());
	let scan_budget_ms = reconciliation_scan_budget_ms(reconciliation_budget_ms, margin);
	let short_budget_ms = scan_budget_ms.min(RECONCILIATION_SHORT_BUDGET_MS);
	let cutoff = db.deadline_boot_ms().saturating_sub(margin);
	// A queued command can arrive before a timeout has marked a source retry. Both
	// paths can need the normal scan budget, including a fallback after short attempts.
	if (queued || window.retry_pending())
		&& clock.boot_ms()?.saturating_add(scan_budget_ms) > cutoff
	{
		return Err(depot_client::filesystem::Error::DeadlineExceeded.into());
	}
	// Retry the interrupted probe before scanning or repairing the source page again.
	if let ActiveEnvoyReconciliation::RepairingRoutes { legacy_probes, .. } = progress
		&& let Some(probes) = legacy_probes
		&& let Some(name) = probes.retry.as_ref()
	{
		// Expiring waiters must release the opening without taking up the time a fresh
		// command needs to retry this probe.
		if !legacy_probe_fits(db, reconciliation_budget_ms, clock.boot_ms()?) {
			return Err(depot_client::filesystem::Error::DeadlineExceeded.into());
		}
		let mut snapshot = match rivet_env::timeout_at(clock.as_ref(), cutoff, db.snapshot()).await
		{
			Ok(snapshot) => snapshot?,
			Err(rivet_env::TimeoutError::Elapsed) => {
				return Err(depot_client::filesystem::Error::DeadlineExceeded.into());
			}
			Err(rivet_env::TimeoutError::Clock(error)) => return Err(error.into()),
		};
		let now = clock.boot_ms()?;
		if cutoff <= now {
			return Err(depot_client::filesystem::Error::DeadlineExceeded.into());
		}
		match probe_legacy_routes(&mut snapshot, name, cutoff).await {
			Ok(present) => {
				probes.presence.insert(name.clone(), present);
				probes.retry = None;
			}
			Err(error) => {
				// This command had the reserved budget at entry and reached the probe.
				// Only a real probe timeout can enable exact reads.
				if matches!(error, depot_client::filesystem::Error::DeadlineExceeded) {
					*legacy_probes = None;
				}
				return Err(error.into());
			}
		}
	}
	let mut page_rows = PAGE_SIZE;
	let mut first_page = true;
	'source: loop {
		if let ActiveEnvoyReconciliation::RemovingAmbiguityWitnesses { remaining } = &mut *progress
		{
			if remaining.is_empty() {
				*progress = ActiveEnvoyReconciliation::AddingVersions { after: None };
				continue;
			}
			let keys: Vec<_> = remaining.keys().take(page_rows).cloned().collect();
			let mut repairs = IndexRepairs::new();
			for key in &keys {
				let witness = &remaining[key];
				repairs.insert(witness.canonical.clone(), None);
				repairs.insert(witness.legacy.clone(), None);
			}
			if let Err(error) = apply_index_repairs(db, repairs).await {
				if shrink_index_page(&error, &mut page_rows) {
					continue;
				}
				return Err(error);
			}
			for key in keys {
				remaining.remove(&key);
			}
			first_page = false;
			continue;
		}
		let (range, after) = match &*progress {
			ActiveEnvoyReconciliation::RepairingRoutes { after, .. }
			| ActiveEnvoyReconciliation::CleaningAmbiguousRoutes { after, .. }
			| ActiveEnvoyReconciliation::AddingNameVersions { after } => {
				(ActiveEnvoyIndexPrefix::new().range(), after)
			}
			ActiveEnvoyReconciliation::AddingVersions { after } => {
				(ActiveEnvoyStatePrefix::new().range(), after)
			}
			ActiveEnvoyReconciliation::PruningVersions { after, .. }
			| ActiveEnvoyReconciliation::AddingPoolVersions { after } => {
				(ActiveEnvoyVersionPrefix::new().range(), after)
			}
			ActiveEnvoyReconciliation::Ready => return Ok(()),
			ActiveEnvoyReconciliation::RemovingAmbiguityWitnesses { .. } => {
				unreachable!("witness phase handled above")
			}
		};
		let (start, end) = window.bounds(&range, after.as_deref());
		let first_attempt = std::mem::replace(&mut first_page, false);
		let singleton = end.strip_prefix(start.as_slice()) == Some(&[0]);
		let now = clock.boot_ms()?;
		let short_deadline = window
			.short_deadline
			.unwrap_or_else(|| now.saturating_add(short_budget_ms));
		let short_scan = start < end
			&& !singleton
			&& window.short_attempts_remaining > 0
			&& short_deadline > now;
		// Release the opening promptly if a waiting caller lost its scan budget.
		if cutoff <= now || (short_scan && short_deadline > cutoff) {
			return Err(depot_client::filesystem::Error::DeadlineExceeded.into());
		}
		let deadline = if short_scan {
			// Snapshot setup shares the short budget. If setup spends it, retry with the
			// normal allowance without treating that delay as evidence about the range.
			window.short_deadline = Some(short_deadline);
			short_deadline
		} else {
			cutoff
		};
		let mut snapshot =
			match rivet_env::timeout_at(clock.as_ref(), deadline, db.snapshot()).await {
				Ok(snapshot) => snapshot?,
				Err(rivet_env::TimeoutError::Elapsed) if short_scan => continue,
				Err(rivet_env::TimeoutError::Elapsed) => {
					return Err(depot_client::filesystem::Error::DeadlineExceeded.into());
				}
				Err(rivet_env::TimeoutError::Clock(error)) => return Err(error.into()),
			};
		let (page, coalesce_pending) = if start >= end {
			(Ok(Vec::new()), false)
		} else if singleton {
			// There is only one possible key in this window. Use the point-read path
			// and its regular budget since splitting cannot make any further progress.
			let page = snapshot.get(&start).await.map(|value| {
				value
					.into_iter()
					.map(|value| (start.clone(), value))
					.collect()
			});
			(page, false)
		} else {
			let bounds = (
				Bound::Included(start.as_slice()),
				Bound::Excluded(end.as_slice()),
			);
			let page = snapshot
				.scan_with_deadline(bounds, page_rows, deadline)
				.await;
			let coalesce_pending = !short_scan
				&& page.is_ok()
				&& !window.ends.is_empty()
				&& clock.boot_ms()?.saturating_sub(now) >= short_budget_ms;
			(page, coalesce_pending)
		};
		let rows = match page {
			Ok(rows) => rows,
			Err(error @ depot_client::filesystem::Error::DeadlineExceeded) => {
				if short_scan && window.split(&start, &end) {
					window.short_attempts_remaining -= 1;
					continue;
				}
				// A command that already worked through pages or short retries may have
				// little time left. Keep its range for a fresh command's longer read.
				if !short_scan && first_attempt && window.split(&start, &end) {
					window.short_attempts_remaining = MAX_RECONCILIATION_SHORT_SPLITS;
					window.short_deadline = None;
				}
				return Err(error.into());
			}
			Err(error) => {
				let error = anyhow::Error::from(error);
				if shrink_index_page(&error, &mut page_rows) {
					continue;
				}
				return Err(error);
			}
		};
		if rows.is_empty() {
			if window.advance() {
				if coalesce_pending {
					window.coalesce_pending();
				}
				continue;
			}
			*window = ReconciliationScanWindow::default();
			*progress = match &mut *progress {
				ActiveEnvoyReconciliation::RepairingRoutes { ambiguous, .. } => {
					if ambiguous.is_empty() {
						ActiveEnvoyReconciliation::AddingVersions { after: None }
					} else {
						ActiveEnvoyReconciliation::CleaningAmbiguousRoutes {
							after: None,
							witnesses: std::mem::take(ambiguous),
						}
					}
				}
				ActiveEnvoyReconciliation::CleaningAmbiguousRoutes { witnesses, .. } => {
					ActiveEnvoyReconciliation::RemovingAmbiguityWitnesses {
						remaining: std::mem::take(witnesses),
					}
				}
				ActiveEnvoyReconciliation::AddingVersions { .. } => {
					ActiveEnvoyReconciliation::PruningVersions {
						after: None,
						states: ActiveEnvoyStateCache::default(),
					}
				}
				ActiveEnvoyReconciliation::PruningVersions { .. } => {
					ActiveEnvoyReconciliation::AddingNameVersions { after: None }
				}
				ActiveEnvoyReconciliation::AddingNameVersions { .. } => {
					ActiveEnvoyReconciliation::AddingPoolVersions { after: None }
				}
				ActiveEnvoyReconciliation::AddingPoolVersions { .. } => {
					ActiveEnvoyReconciliation::Ready
				}
				_ => unreachable!("non-source phase handled above"),
			};
			continue;
		}
		// Keep the source scan batched. After a probe timeout, checkpoint each exact
		// lookup so a command deadline cannot make retries replay a full page.
		let chunk_size = if matches!(
			progress,
			ActiveEnvoyReconciliation::RepairingRoutes {
				legacy_probes: None,
				..
			}
		) {
			1
		} else {
			rows.len()
		};
		for chunk in rows.chunks(chunk_size) {
			let page = reconcile_active_envoy_page(
				db,
				&mut snapshot,
				chunk,
				progress,
				write_version,
				cutoff,
			)
			.await;
			let (repairs, newly_ambiguous) = match page {
				Ok(page) => page,
				Err(error) => {
					if shrink_index_page(&error, &mut page_rows) {
						continue 'source;
					}
					return Err(error);
				}
			};
			if let Err(error) = apply_index_repairs(db, repairs).await {
				if shrink_index_page(&error, &mut page_rows) {
					continue 'source;
				}
				return Err(error);
			}
			// Publish source checkpoints and ambiguity facts only after successful effects.
			let last = chunk.last().unwrap().0.clone();
			match &mut *progress {
				ActiveEnvoyReconciliation::RepairingRoutes {
					after,
					ambiguous,
					legacy_probes,
					..
				} => {
					ambiguous.extend(newly_ambiguous);
					*after = Some(last);
					if let Some(probes) = legacy_probes {
						probes.presence.clear();
					}
				}
				ActiveEnvoyReconciliation::AddingVersions { after }
				| ActiveEnvoyReconciliation::AddingNameVersions { after }
				| ActiveEnvoyReconciliation::AddingPoolVersions { after }
				| ActiveEnvoyReconciliation::PruningVersions { after, .. }
				| ActiveEnvoyReconciliation::CleaningAmbiguousRoutes { after, .. } => *after = Some(last),
				_ => unreachable!("non-source phase handled above"),
			}
		}
		if coalesce_pending {
			window.coalesce_pending();
		}
	}
}

/// The stored state of an envoy in the active index, if it has one.
pub(crate) async fn read_active_envoy_state(
	txn: &mut depot_worker::command::Transaction,
	state_key: &ActiveEnvoyStateKey,
) -> Result<Option<wire::ActiveEnvoyState>> {
	let Some(stored) = txn.get(&state_key.pack()).await? else {
		return Ok(None);
	};
	Ok(Some(state_key.deserialize(stored.into())?))
}

/// Deletes the index entries the stored state says the envoy sits at.
pub(crate) fn delete_active_envoy_entries(
	txn: &mut depot_worker::command::Transaction,
	envoy_key: &str,
	stored: &wire::ActiveEnvoyState,
) -> Result<()> {
	for name in &stored.names {
		let key = ActiveEnvoyIndexKey::new(
			name.to_string(),
			DescendingU64(u64::from(stored.version)),
			stored.heartbeat_unix_ms,
			envoy_key.to_owned(),
		);
		txn.delete(&key.pack())?;
	}
	let version_key = ActiveEnvoyVersionKey::new(
		DescendingU64(u64::from(stored.version)),
		stored.heartbeat_unix_ms,
		envoy_key.to_owned(),
	);
	txn.delete(&version_key.pack())?;
	Ok(())
}

/// Publish monotonic hints before any route can become visible. Separate bounded batches
/// preserve the existing registration transaction budget, including very wide registrations.
/// A cancelled or superseded request may leave extra hints; live-window validation makes
/// those harmless. Blind concurrent puts of the same empty value cannot lose information.
pub(crate) async fn ensure_active_envoy_versions(
	db: &KvHandle,
	names: &[vbare::Str],
	version: DescendingU64,
) -> Result<()> {
	let pool = ActiveEnvoyPoolVersionKey::new(version).pack();
	let mut offset = 0usize;
	let mut page_rows = PAGE_SIZE;
	loop {
		let end = offset.saturating_add(page_rows).min(names.len());
		let result: Result<()> = async {
			let mut snapshot = db.snapshot().await?;
			let mut repairs = IndexRepairs::new();
			if offset == 0 && snapshot.get(&pool).await?.is_none() {
				repairs.insert(pool.to_vec(), Some(Vec::new()));
			}
			for name in &names[offset..end] {
				let key = ActiveEnvoyNameVersionKey::new(name.to_string(), version).pack();
				if snapshot.get(&key).await?.is_none() {
					repairs.insert(key.to_vec(), Some(Vec::new()));
				}
			}
			drop(snapshot);
			apply_index_repairs(db, repairs).await
		}
		.await;
		if let Err(error) = result {
			if shrink_index_page(&error, &mut page_rows) {
				continue;
			}
			return Err(error);
		}
		if end == names.len() {
			return Ok(());
		}
		offset = end;
	}
}

/// Replaces the envoy's index entries and state with the request's, in one transaction, unless
/// the stored state belongs to a newer connection (`superseded`) or to a newer heartbeat of the
/// same connection, which is a reordered or retried write and changes nothing.
///
/// The entries are keyed at the version the state will read back. While some live storage
/// worker reads only a `pegboard.actor` version without the envoy version, the state is
/// written without it and reads back as [`ENVOY_VERSION_BEFORE_VERSIONS`], so the entries go
/// under that version too; otherwise the next upsert or delete, which finds the entries through
/// the stored state, would leave them behind as ghosts. Allocation then spreads across every
/// version until the fleet is upgraded, when the next heartbeat moves the entries to the
/// envoy's version.
async fn upsert_active_envoy_handler(
	db: KvHandle,
	request: wire::IndexUpsertActiveEnvoyRequest,
) -> Result<wire::IndexUpsertActiveEnvoyResponse> {
	let volume = ActiveEnvoyIndexVolume::from_volume_key(db.volume_key())?;
	let envoy_key = request.envoy_key.to_string();
	let state_key = ActiveEnvoyStateKey::new(envoy_key.clone());
	let write_version = rivet_data::pegboard_actor::record_write_version(
		db.write_version(VersionFamily::PEGBOARD_ACTOR)?,
	);
	prepare_active_envoy_index(&db, write_version).await?;
	let version = if write_version >= ENVOY_VERSION_ACTOR_VERSION {
		request.version
	} else {
		ENVOY_VERSION_BEFORE_VERSIONS
	};

	ensure_active_envoy_versions(&db, &request.names, DescendingU64(u64::from(version))).await?;
	// A ring pick reaches a legacy envoy only through its version's stamp. Until this host can
	// write the pool family, allocation lists the legacy index instead and needs no stamp.
	if db.write_version(VersionFamily::PEGBOARD_POOL).is_ok() {
		let mut stamps = crate::envoy_ring::VersionStamps::default();
		stamps.add(&request.names, version, request.heartbeat_unix_ms);
		let mut snapshot = db.snapshot().await?;
		let stale = stamps.stale(&mut snapshot).await?;
		drop(snapshot);
		if !stale.is_empty() {
			let _lock = crate::envoy_ring::lock_pool(&db).await?;
			crate::envoy_ring::refresh_version_stamps(&db, &stamps).await?;
		}
	}
	let mut txn = db.begin().await?;
	// The pool's newest live version is read before this envoy's rows change, skipping the
	// envoy's own row so a redeploy to a lower version does not see itself as superseded.
	let newest_live_version = newest_live_pool_version(
		&mut txn,
		&envoy_key,
		oldest_eligible_heartbeat(request.heartbeat_unix_ms),
	)
	.await?
	.map_or(version, |newest| {
		u32::try_from(newest.0).unwrap_or(u32::MAX).max(version)
	});
	// An envoy is in one index at a time; a newer connection on the ring supersedes this one.
	if crate::envoy_ring::leave_ring(&mut txn, &envoy_key, request.connection_epoch).await?
		== crate::envoy_ring::RingLeave::Superseded
	{
		return Ok(wire::IndexUpsertActiveEnvoyResponse {
			superseded: true,
			newest_live_version,
		});
	}
	if let Some(stored) = read_active_envoy_state(&mut txn, &state_key).await? {
		if stored.connection_epoch > request.connection_epoch {
			return Ok(wire::IndexUpsertActiveEnvoyResponse {
				superseded: true,
				newest_live_version,
			});
		}
		if stored.connection_epoch == request.connection_epoch
			&& stored.heartbeat_unix_ms > request.heartbeat_unix_ms
		{
			return Ok(wire::IndexUpsertActiveEnvoyResponse {
				superseded: false,
				newest_live_version,
			});
		}
		delete_active_envoy_entries(&mut txn, &envoy_key, &stored)?;
	}

	let entry = wire::ActiveEnvoyIndexEntry {
		worker_id: request.worker_id.clone(),
		connection_id: request.connection_id.clone(),
	};
	for name in &request.names {
		let key = ActiveEnvoyIndexKey::new(
			name.to_string(),
			DescendingU64(u64::from(version)),
			request.heartbeat_unix_ms,
			envoy_key.clone(),
		);
		let encoded = key.serialize(AtVersion::new(entry.clone(), write_version))?;
		txn.put(&key.pack(), &encoded)?;
	}
	let version_key = ActiveEnvoyVersionKey::new(
		DescendingU64(u64::from(version)),
		request.heartbeat_unix_ms,
		envoy_key.clone(),
	);
	txn.put(&version_key.pack(), &[])?;
	let state = wire::ActiveEnvoyState {
		envoy_key: request.envoy_key,
		connection_epoch: request.connection_epoch,
		version,
		heartbeat_unix_ms: request.heartbeat_unix_ms,
		names: request.names,
	};
	txn.put(
		&state_key.pack(),
		&state_key.serialize(AtVersion::new(state, write_version))?,
	)?;
	db.commit(txn).await?;
	crate::metrics::ENVOY_INDEX_UPSERTS
		.with_label_values(&[&volume.namespace, "heartbeat"])
		.inc();

	Ok(wire::IndexUpsertActiveEnvoyResponse {
		superseded: false,
		newest_live_version,
	})
}

/// Removes the envoy's entries and state from both the legacy index and the ring, except those
/// a newer connection wrote. No state means nothing to remove.
async fn delete_active_envoy_handler(
	db: KvHandle,
	request: wire::IndexDeleteActiveEnvoyRequest,
) -> Result<()> {
	let volume = ActiveEnvoyIndexVolume::from_volume_key(db.volume_key())?;
	let envoy_key = request.envoy_key.to_string();
	let state_key = ActiveEnvoyStateKey::new(envoy_key.clone());
	// Reconcile before applying the delete so orphaned historical routes cannot survive it.
	prepare_active_envoy_index(&db, db.write_version(VersionFamily::PEGBOARD_ACTOR)?).await?;

	let mut txn = db.begin().await?;
	let ring =
		crate::envoy_ring::leave_ring(&mut txn, &envoy_key, request.connection_epoch).await?;
	let mut changed = ring == crate::envoy_ring::RingLeave::Removed;
	if let Some(stored) = read_active_envoy_state(&mut txn, &state_key).await?
		&& stored.connection_epoch <= request.connection_epoch
	{
		delete_active_envoy_entries(&mut txn, &envoy_key, &stored)?;
		txn.delete(&state_key.pack())?;
		changed = true;
	}
	if !changed {
		return Ok(());
	}
	db.commit(txn).await?;
	crate::metrics::ENVOY_INDEX_UPSERTS
		.with_label_values(&[&volume.namespace, "disconnect"])
		.inc();

	Ok(())
}

/// The oldest heartbeat still inside [`crate::ENVOY_HEARTBEAT_TIMEOUT_MS`] at `now_unix_ms`.
pub(crate) fn oldest_eligible_heartbeat(now_unix_ms: i64) -> i64 {
	now_unix_ms.saturating_sub(crate::ENVOY_HEARTBEAT_TIMEOUT_MS) + 1
}

/// The first key of `version`'s eligibility window under `name`: the oldest heartbeat still
/// inside [`crate::ENVOY_HEARTBEAT_TIMEOUT_MS`], with the empty envoy key that sorts before every
/// other key at that heartbeat.
pub(crate) fn active_envoy_window_start(
	name: &str,
	version: DescendingU64,
	oldest_eligible: i64,
) -> Vec<u8> {
	ActiveEnvoyIndexKey::new(name.to_owned(), version, oldest_eligible, String::new())
		.pack()
		.to_vec()
}

pub(crate) fn bound_slice(bound: &Bound<Vec<u8>>) -> Bound<&[u8]> {
	match bound {
		Bound::Included(key) => Bound::Included(key.as_slice()),
		Bound::Excluded(key) => Bound::Excluded(key.as_slice()),
		Bound::Unbounded => Bound::Unbounded,
	}
}

/// The highest candidate with a live route in either the legacy index or the ring. Catalog keys
/// contain no heartbeat and are never retired, so discovering a version cannot walk the
/// physical history of moved route keys.
pub(crate) async fn newest_live_active_envoy_version(
	snapshot: &mut depot_worker::command::Transaction,
	name: &str,
	oldest_eligible: i64,
) -> Result<Option<DescendingU64>> {
	let range = ActiveEnvoyNameVersionPrefix::new(name.to_owned()).range();
	let mut lower = Bound::Included(range.start.clone());
	loop {
		let entries = snapshot
			.scan(
				(bound_slice(&lower), Bound::Excluded(range.end.as_slice())),
				Some(1),
				false,
			)
			.await?;
		let Some((raw, _)) = entries.into_iter().next() else {
			return Ok(None);
		};
		let candidate = ActiveEnvoyNameVersionKey::unpack(&raw)?;
		let window = ActiveEnvoyIndexVersionPrefix::new(name.to_owned(), candidate.version).range();
		let start = active_envoy_window_start(name, candidate.version, oldest_eligible);
		if !snapshot
			.scan(
				(
					Bound::Included(start.as_slice()),
					Bound::Excluded(window.end.as_slice()),
				),
				Some(1),
				false,
			)
			.await?
			.is_empty()
			|| crate::envoy_ring::ring_live_at(snapshot, name, candidate.version, oldest_eligible)
				.await?
		{
			return Ok(Some(candidate.version));
		}
		lower = Bound::Excluded(raw);
	}
}

/// Pool-wide version discovery also uses stable candidates and seeks directly into each live
/// window. At most one current row belongs to `own_envoy_key`, so two rows suffice to find a
/// different node. Never treat a candidate alone as evidence of a live deployment.
async fn newest_live_pool_version(
	snapshot: &mut depot_worker::command::Transaction,
	own_envoy_key: &str,
	oldest_eligible: i64,
) -> Result<Option<DescendingU64>> {
	let range = ActiveEnvoyPoolVersionPrefix::new().range();
	let mut lower = Bound::Included(range.start.clone());
	loop {
		let entries = snapshot
			.scan(
				(bound_slice(&lower), Bound::Excluded(range.end.as_slice())),
				Some(1),
				false,
			)
			.await?;
		let Some((raw, _)) = entries.into_iter().next() else {
			return Ok(None);
		};
		let candidate = ActiveEnvoyPoolVersionKey::unpack(&raw)?;
		let window = ActiveEnvoyVersionNumberPrefix::new(candidate.version).range();
		let start =
			ActiveEnvoyVersionKey::new(candidate.version, oldest_eligible, String::new()).pack();
		let entries = snapshot
			.scan(
				(
					Bound::Included(start.as_ref()),
					Bound::Excluded(window.end.as_slice()),
				),
				Some(2),
				false,
			)
			.await?;
		for (key, _) in entries {
			if ActiveEnvoyVersionKey::unpack(&key)?.envoy_key != own_envoy_key {
				return Ok(Some(candidate.version));
			}
		}
		lower = Bound::Excluded(raw);
	}
}

/// Lists one page of the active envoys serving `request.name` at the newest live version, in
/// ascending heartbeat order, as the allocations an actor of that name could be given. The
/// newest live version is the highest version with an entry whose heartbeat is inside
/// [`crate::ENVOY_HEARTBEAT_TIMEOUT_MS`] now, so a rollout stops giving new actors to the
/// previous deployment as soon as one envoy of the new one is live, and a deployment whose
/// envoys all died does not starve allocation. A cursor stays in the version its first page
/// chose and starts after the cursor or at the version's eligibility window, whichever is
/// later, so a listing never mixes versions and never returns expired entries.
async fn list_active_envoys_handler(
	clock: Arc<dyn Clock>,
	db: KvHandle,
	request: wire::IndexListActiveEnvoysRequest,
) -> Result<wire::IndexListActiveEnvoysResponse> {
	ActiveEnvoyIndexVolume::from_volume_key(db.volume_key())?;
	let write_version = rivet_data::pegboard_actor::record_write_version(
		db.write_version(VersionFamily::PEGBOARD_ACTOR)?,
	);
	prepare_active_envoy_index(&db, write_version).await?;
	// Reconciliation may perform cold I/O; eligibility starts after it completes.
	let now_unix_ms = clock.observe()?.unix_ms;
	let name = request.name.to_string();
	let oldest_eligible = oldest_eligible_heartbeat(now_unix_ms);
	let mut snapshot = db.snapshot().await?;

	// A ring cursor resumes the ring half of the version the listing chose.
	if let Some(cursor) = request.cursor.as_deref()
		&& let Ok(cursor_key) = PoolEnvoyVersionKey::unpack(cursor)
	{
		let (states, cursor) = crate::envoy_ring::list_ring_page(
			&mut snapshot,
			&name,
			cursor_key.version,
			Some(cursor),
			PAGE_SIZE,
			oldest_eligible,
		)
		.await?;
		return Ok(wire::IndexListActiveEnvoysResponse {
			envoys: states.into_iter().map(ring_allocation).collect(),
			cursor: cursor.map(Into::into),
		});
	}

	let (version, lower) = match request.cursor.as_deref() {
		Some(cursor) => {
			let range = ActiveEnvoyIndexNamePrefix::new(name.clone()).range();
			ensure!(
				range.start.as_slice() <= cursor && cursor < range.end.as_slice(),
				"cursor outside index range"
			);
			// The cursor must encode an entire entry, not just a version or heartbeat prefix.
			let cursor_key = ActiveEnvoyIndexKey::unpack(cursor)
				.or_else(|_| {
					let legacy = LegacyActiveEnvoyIndexKey::unpack(cursor)?;
					Ok::<_, anyhow::Error>(ActiveEnvoyIndexKey::new(
						legacy.name,
						DescendingU64(u64::from(ENVOY_VERSION_BEFORE_VERSIONS)),
						legacy.heartbeat_unix_ms,
						legacy.envoy_key,
					))
				})
				.context("invalid index cursor")?;
			let canonical_cursor = cursor_key.pack();
			let window_start =
				active_envoy_window_start(&name, cursor_key.version, oldest_eligible);
			let lower = if canonical_cursor.as_ref() < window_start.as_slice() {
				Bound::Included(window_start)
			} else {
				Bound::Excluded(canonical_cursor.to_vec())
			};
			(cursor_key.version, lower)
		}
		None => {
			let Some(version) =
				newest_live_active_envoy_version(&mut snapshot, &name, oldest_eligible).await?
			else {
				return Ok(wire::IndexListActiveEnvoysResponse {
					envoys: Vec::new(),
					cursor: None,
				});
			};
			let window_start = active_envoy_window_start(&name, version, oldest_eligible);
			(version, Bound::Included(window_start))
		}
	};
	let range = ActiveEnvoyIndexVersionPrefix::new(name.clone(), version).range();
	let mut entries = snapshot
		.scan(
			(bound_slice(&lower), Bound::Excluded(range.end.as_slice())),
			Some(PAGE_SIZE + 1),
			false,
		)
		.await?;
	let has_more = entries.len() > PAGE_SIZE;
	entries.truncate(PAGE_SIZE);

	let mut envoys = Vec::with_capacity(entries.len());
	for (raw_key, value) in &entries {
		let key = ActiveEnvoyIndexKey::unpack(raw_key).context("invalid active envoy index key")?;
		let entry = key
			.deserialize(value.clone().into())
			.context("invalid active envoy index entry")?;
		envoys.push(wire::ActorAllocation {
			envoy_key: key.envoy_key.into(),
			worker_id: entry.worker_id,
			connection_id: entry.connection_id,
		});
	}

	// The deployed versioned reader always parses canonical cursors, including when
	// discovery falls back to encoding v1. Accept older incoming cursors above, but
	// never choose an emitted wire format from a temporary encoding decision.
	if has_more {
		return Ok(wire::IndexListActiveEnvoysResponse {
			envoys,
			cursor: entries.last().map(|(key, _)| key.clone().into()),
		});
	}

	// The legacy half is done; the rest of the page comes from the ring at the same version.
	let remaining = PAGE_SIZE.saturating_sub(envoys.len()).max(1);
	let (states, cursor) = crate::envoy_ring::list_ring_page(
		&mut snapshot,
		&name,
		version,
		None,
		remaining,
		oldest_eligible,
	)
	.await?;
	envoys.extend(states.into_iter().map(ring_allocation));
	Ok(wire::IndexListActiveEnvoysResponse {
		envoys,
		cursor: cursor.map(Into::into),
	})
}

/// The allocation a ring envoy's state routes to.
fn ring_allocation(state: crate::pool_wire::PoolEnvoyState) -> wire::ActorAllocation {
	wire::ActorAllocation {
		envoy_key: state.envoy_key,
		worker_id: state.worker_id,
		connection_id: state.connection_id,
	}
}

/// Lists one page of envoy states in envoy key order, skipping envoys whose heartbeat is outside
/// the eligibility window now. The cursor is the last state scanned, skipped or not, so a page
/// of expired states still advances.
async fn list_active_envoy_states_handler(
	clock: Arc<dyn Clock>,
	db: KvHandle,
	request: wire::IndexListActiveEnvoyStatesRequest,
) -> Result<wire::IndexListActiveEnvoyStatesResponse> {
	let volume = ActiveEnvoyIndexVolume::from_volume_key(db.volume_key())?;
	let now_unix_ms = clock.observe()?.unix_ms;
	let range = ActiveEnvoyStatePrefix::new().range();
	let oldest_eligible = oldest_eligible_heartbeat(now_unix_ms);

	let after = match request.cursor.as_deref() {
		Some(cursor) => {
			ensure!(
				range.start.as_slice() <= cursor && cursor < range.end.as_slice(),
				"cursor outside index range"
			);
			Some(
				ActiveEnvoyStateKey::unpack(cursor)
					.context("invalid index cursor")?
					.envoy_key,
			)
		}
		None => None,
	};
	let lower = request
		.cursor
		.as_deref()
		.map_or(Bound::Included(range.start.as_slice()), Bound::Excluded);

	// Each envoy has a state in exactly one of the legacy index and the ring, so one page merges
	// both in envoy key order and its cursor is the legacy state key of the last envoy scanned.
	let mut snapshot = db.snapshot().await?;
	let entries = snapshot
		.scan(
			(lower, Bound::Excluded(range.end.as_slice())),
			Some(PAGE_SIZE + 1),
			false,
		)
		.await?;
	let mut scanned = BTreeMap::new();
	for (raw_key, value) in entries {
		let key =
			ActiveEnvoyStateKey::unpack(&raw_key).context("invalid active envoy state key")?;
		let state = key
			.deserialize(value.into())
			.context("invalid active envoy state")?;
		ensure!(
			state.envoy_key.to_string() == key.envoy_key,
			"active envoy state names another envoy than its key"
		);
		scanned.insert(key.envoy_key, state);
	}
	let ring = crate::envoy_ring::list_states_after(&mut snapshot, after.as_deref(), PAGE_SIZE + 1)
		.await?;
	for state in ring {
		scanned.insert(
			state.envoy_key.to_string(),
			wire::ActiveEnvoyState {
				envoy_key: state.envoy_key,
				connection_epoch: state.connection_epoch,
				version: state.version,
				heartbeat_unix_ms: state.heartbeat_unix_ms,
				names: state.names,
			},
		);
	}
	let has_more = scanned.len() > PAGE_SIZE;
	let cursor = if has_more {
		scanned
			.keys()
			.nth(PAGE_SIZE - 1)
			.map(|envoy_key| ActiveEnvoyStateKey::new(envoy_key.clone()).pack().to_vec())
	} else {
		None
	};

	let mut envoys = Vec::with_capacity(PAGE_SIZE);
	for (_, state) in scanned.into_iter().take(PAGE_SIZE) {
		if state.heartbeat_unix_ms < oldest_eligible {
			crate::metrics::ENVOY_INDEX_STALE_ROWS
				.with_label_values(&[&volume.namespace, "heartbeat_expired", "skipped"])
				.inc();
			continue;
		}
		envoys.push(state);
	}

	Ok(wire::IndexListActiveEnvoyStatesResponse {
		envoys,
		cursor: cursor.map(Into::into),
	})
}

/// Scans one page of envoy index entries in ascending key order and reports whether more remain.
async fn scan_page(
	db: &KvHandle,
	range: Range<Vec<u8>>,
	cursor: Option<&[u8]>,
) -> Result<(Vec<(Vec<u8>, Vec<u8>)>, bool)> {
	if let Some(cursor) = cursor {
		ensure!(
			range.start.as_slice() <= cursor && cursor < range.end.as_slice(),
			"cursor outside index range"
		);
		// The cursor must encode an entire entry, not just a timestamp prefix.
		EnvoyIndexKey::unpack(cursor).context("invalid index cursor")?;
	}
	let mut snapshot = db.snapshot().await?;
	let mut entries = snapshot
		.scan(
			(
				cursor.map_or(Bound::Included(range.start.as_slice()), Bound::Excluded),
				Bound::Excluded(range.end.as_slice()),
			),
			Some(PAGE_SIZE + 1),
			false,
		)
		.await?;

	let has_more = entries.len() > PAGE_SIZE;
	entries.truncate(PAGE_SIZE);

	Ok((entries, has_more))
}

/// Reads the data of every indexed envoy of one namespace and pool, in creation order. Each
/// envoy's data is read from its own envoy volume; an indexed envoy with no envoy volume
/// or no stored data is skipped. A pool with no index volume has no envoys.
pub async fn list_envoys(
	ctx: &EngineContext,
	namespace: &str,
	pool_name: &str,
) -> Result<Vec<wire::EnvoyData>> {
	let index_volume =
		EnvoyIndexVolume::new(namespace.to_owned(), pool_name.to_owned()).volume_key();

	let mut envoy_keys = Vec::new();
	let mut cursor = None;
	loop {
		let page = ctx
			.depot()
			.command::<IndexListEnvoys>(&index_volume, wire::IndexListEnvoysRequest { cursor })
			.await;
		let page = match page {
			Ok(page) => page,
			Err(error) if is_volume_not_found(&error) => break,
			Err(error) => return Err(error),
		};
		envoy_keys.extend(page.envoy_keys);

		match page.cursor {
			Some(next) => cursor = Some(next),
			None => break,
		}
	}

	let mut envoys = Vec::with_capacity(envoy_keys.len());
	for envoy_key in envoy_keys {
		let volume = EnvoyVolume::new(
			namespace.to_owned(),
			pool_name.to_owned(),
			envoy_key.to_string(),
		)
		.volume_key();
		let response = match ctx.depot().command::<EnvoyRead>(&volume, ()).await {
			Ok(response) => response,
			Err(error) if is_volume_not_found(&error) => {
				crate::metrics::ENVOY_INDEX_STALE_ROWS
					.with_label_values(&[namespace, "missing_record", "skipped"])
					.inc();
				continue;
			}
			Err(error) => return Err(error),
		};
		if let Some(data) = response.data {
			envoys.push(data);
		} else {
			crate::metrics::ENVOY_INDEX_STALE_ROWS
				.with_label_values(&[namespace, "missing_record", "skipped"])
				.inc();
		}
	}

	Ok(envoys)
}

/// Lists every envoy of one namespace and pool serving `name` whose latest heartbeat is inside
/// the eligibility window, as the allocations an actor of that name could be given, in
/// heartbeat order. A pool with no active index volume has no envoys.
pub async fn list_active_envoys(
	ctx: &EngineContext,
	namespace: &str,
	pool_name: &str,
	name: &str,
) -> Result<Vec<wire::ActorAllocation>> {
	let index_volume =
		ActiveEnvoyIndexVolume::new(namespace.to_owned(), pool_name.to_owned()).volume_key();

	let mut envoys = Vec::new();
	let mut cursor = None;
	loop {
		let page = ctx
			.depot()
			.command::<IndexListActiveEnvoys>(
				&index_volume,
				wire::IndexListActiveEnvoysRequest {
					name: name.to_owned().into(),
					cursor,
				},
			)
			.await;
		let page = match page {
			Ok(page) => page,
			Err(error) if is_volume_not_found(&error) => break,
			Err(error) => return Err(error),
		};
		envoys.extend(page.envoys);

		match page.cursor {
			Some(next) => cursor = Some(next),
			None => break,
		}
	}

	Ok(envoys)
}

/// Lists the state of every envoy of one namespace and pool whose latest heartbeat is inside the
/// eligibility window, in envoy key order. A pool with no active index volume has no envoys.
pub async fn list_active_envoy_states(
	ctx: &EngineContext,
	namespace: &str,
	pool_name: &str,
) -> Result<Vec<wire::ActiveEnvoyState>> {
	let index_volume =
		ActiveEnvoyIndexVolume::new(namespace.to_owned(), pool_name.to_owned()).volume_key();

	let mut envoys = Vec::new();
	let mut cursor = None;
	loop {
		let page = ctx
			.depot()
			.command::<IndexListActiveEnvoyStates>(
				&index_volume,
				wire::IndexListActiveEnvoyStatesRequest { cursor },
			)
			.await;
		let page = match page {
			Ok(page) => page,
			Err(error) if is_volume_not_found(&error) => break,
			Err(error) => return Err(error),
		};
		envoys.extend(page.envoys);

		match page.cursor {
			Some(next) => cursor = Some(next),
			None => break,
		}
	}

	Ok(envoys)
}

/// One page of [`list_active_envoy_states_page`].
pub struct ActiveEnvoyStatesPage {
	/// Live envoy states in envoy key order.
	pub envoys: Vec<wire::ActiveEnvoyState>,
	/// The envoy key the next page starts after, present while more states may follow.
	pub after: Option<String>,
}

/// Reads one index page of the live envoy states of one namespace and pool, in envoy key order,
/// strictly after the envoy key `after`. A page scans at most 100 states, so it may come back
/// short or empty while `after` is still set. A pool with no active index volume has no envoys.
pub async fn list_active_envoy_states_page(
	ctx: &EngineContext,
	namespace: &str,
	pool_name: &str,
	after: Option<&str>,
) -> Result<ActiveEnvoyStatesPage> {
	let index_volume =
		ActiveEnvoyIndexVolume::new(namespace.to_owned(), pool_name.to_owned()).volume_key();
	let cursor = after.map(|envoy_key| ActiveEnvoyStateKey::new(envoy_key.to_owned()).pack());

	let page = ctx
		.depot()
		.command::<IndexListActiveEnvoyStates>(
			&index_volume,
			wire::IndexListActiveEnvoyStatesRequest {
				cursor: cursor.map(|cursor| cursor.to_vec().into()),
			},
		)
		.await;
	let page = match page {
		Ok(page) => page,
		Err(error) if is_volume_not_found(&error) => {
			return Ok(ActiveEnvoyStatesPage {
				envoys: Vec::new(),
				after: None,
			});
		}
		Err(error) => return Err(error),
	};

	let after = page
		.cursor
		.map(|cursor| {
			ActiveEnvoyStateKey::unpack(&cursor)
				.map(|key| key.envoy_key)
				.context("invalid active envoy state cursor")
		})
		.transpose()?;
	Ok(ActiveEnvoyStatesPage {
		envoys: page.envoys,
		after,
	})
}

/// Reads the stored record of one envoy, or `None` when it has no envoy volume or no record.
pub async fn read_envoy(
	ctx: &EngineContext,
	namespace: &str,
	pool_name: &str,
	envoy_key: &str,
) -> Result<Option<wire::EnvoyData>> {
	let volume = EnvoyVolume::new(
		namespace.to_owned(),
		pool_name.to_owned(),
		envoy_key.to_owned(),
	)
	.volume_key();
	match ctx.depot().command::<EnvoyRead>(&volume, ()).await {
		Ok(response) => Ok(response.data),
		Err(error) if is_volume_not_found(&error) => Ok(None),
		Err(error) => Err(error),
	}
}

/// One page of a merged actor listing.
pub struct ActorPage {
	/// Entries in descending `(create_unix_ms, actor_id)` order.
	pub actors: Vec<wire::IndexActorCursor>,
	/// The position to resume from, present only when more entries may follow.
	pub cursor: Option<wire::IndexActorCursor>,
	/// When each destroyed entry of `actors` left the live index. Empty unless the listing
	/// included destroyed actors.
	pub destroyed: HashMap<wire::IndexActorCursor, i64>,
}

/// Lists up to `limit` (at most 100) actors of `namespace` named `name` across that name's
/// buckets, newest first, strictly after `after`. Destroyed incarnations are listed too when
/// `include_destroyed` is set.
///
/// Each bucket is read at a different moment, so an entry that lands behind the listing's position
/// appears only in a fresh listing.
///
/// Legacy: until the namespace's backfill is done its unprefixed buckets are listed beside the
/// grouped ones, with the group's bucket count, which is the configured count when the
/// namespace moved into its group. Changing `pegboard.actor_index_buckets_per_name` across the
/// upgrade is unsupported until the backfill is done, since the unprefixed entries were bucketed
/// by the count of their own time; this is the same hazard as changing it before groups. The
/// cursor is a position in the merged order (creation time, then actor id), not per source, so it
/// stays valid when the backfill finishes mid-pagination and the unprefixed sources drop out. A
/// page at that moment may repeat or skip an actor once: a moved entry reappears in a grouped
/// bucket, and a keyed actor's moved entry carries its new id, which sorts elsewhere at the same
/// creation time.
pub async fn list_actors(
	ctx: &EngineContext,
	namespace: &crate::NamespaceStanding,
	name: &str,
	after: Option<wire::IndexActorCursor>,
	limit: usize,
	include_destroyed: bool,
) -> Result<ActorPage> {
	ensure!(limit > 0, "actor listing limit must be positive");
	let limit = limit.min(PAGE_SIZE);
	let buckets =
		namespace.index_bucket_count(ctx.config().pegboard().actor_index_buckets_per_name());
	let concurrency =
		(buckets as usize).min(ctx.config().pegboard().actor_index_list_concurrency());
	crate::metrics::ACTOR_INDEX_LIST_BUCKETS.observe(buckets as f64);

	#[allow(clippy::disallowed_methods, reason = "metrics use real time")]
	let started = std::time::Instant::now();

	// Legacy: until the namespace's backfill is done, its unprefixed buckets are listed as more
	// sources beside the grouped ones, numbered after them.
	let sources = match namespace.legacy_fallback().every() {
		true => buckets.saturating_mul(2),
		false => buckets,
	};
	let mut merge = ListMerge::new(sources as usize, after, limit);

	// Read a small first page from every bucket.
	let first_page = limit.min(MERGE_FIRST_PAGE);
	let pages = futures_util::stream::iter(0..sources)
		.map(|bucket| {
			let request = merge.page_request(bucket as usize);
			async move {
				let page = list_bucket(
					ctx,
					namespace,
					name,
					buckets,
					bucket,
					request,
					first_page,
					include_destroyed,
				)
				.await;
				(bucket, page)
			}
		})
		.buffer_unordered(concurrency)
		.collect::<Vec<_>>()
		.await;
	let mut destroyed = HashMap::new();
	for (bucket, page) in pages {
		let page = page?;
		collect_destroyed(&mut destroyed, page.destroyed);
		merge.push_page(bucket as usize, page.actors, page.has_more)?;
	}

	// Emit entries, refilling a bucket only when the merge cannot order its next entry.
	let mut actors = Vec::with_capacity(limit);
	loop {
		match merge.next() {
			MergeStep::Entry(entry) => actors.push(entry),
			MergeStep::NeedPage(bucket) => {
				crate::metrics::ACTOR_INDEX_LIST_REFILLS.inc();
				let request = merge.page_request(bucket);
				let remaining = limit.saturating_sub(actors.len()).max(1);
				let page = list_bucket(
					ctx,
					namespace,
					name,
					buckets,
					bucket as u64,
					request,
					remaining,
					include_destroyed,
				)
				.await?;
				collect_destroyed(&mut destroyed, page.destroyed);
				merge.push_page(bucket, page.actors, page.has_more)?;
			}
			MergeStep::Done => break,
		}
	}

	crate::metrics::ACTOR_INDEX_LIST_DURATION.observe(started.elapsed().as_secs_f64());

	destroyed.retain(|entry, _| actors.contains(entry));
	Ok(ActorPage {
		cursor: merge.resume_cursor(),
		actors,
		destroyed,
	})
}

fn collect_destroyed(
	destroyed: &mut HashMap<wire::IndexActorCursor, i64>,
	entries: Vec<wire::IndexDestroyedActor>,
) {
	for entry in entries {
		let cursor = wire::IndexActorCursor {
			create_unix_ms: entry.create_unix_ms,
			actor_id: entry.actor_id,
		};
		destroyed.insert(cursor, entry.destroy_unix_ms);
	}
}

/// Reads when the incarnation of `actor_id` created at `create_unix_ms` was destroyed, or
/// `None` when the index holds no destroyed entry for it. Until the namespace's backfill is done
/// a miss also reads the legacy unprefixed bucket, where an actor from before groups has its
/// entry; this is a legacy read.
pub async fn read_destroyed_actor(
	ctx: &EngineContext,
	namespace: &crate::NamespaceStanding,
	name: &str,
	actor_id: Id,
	create_unix_ms: i64,
) -> Result<Option<i64>> {
	let buckets =
		namespace.index_bucket_count(ctx.config().pegboard().actor_index_buckets_per_name());
	let volume = ActorIndexVolume::for_actor_in_namespace(
		namespace.group_id(),
		namespace.name.clone(),
		name.to_owned(),
		actor_id,
		buckets,
	);
	let found = read_destroyed_entry(ctx, &volume, actor_id, create_unix_ms).await?;
	if found.is_some()
		|| namespace
			.legacy_fallback()
			.namespace_for(actor_id)
			.is_none()
	{
		return Ok(found);
	}
	let legacy = LegacyActorIndexVolume::new(
		namespace.name.clone(),
		name.to_owned(),
		actor_index_bucket(actor_id, buckets),
	)
	.volume_key();
	// The backfill deletes the unprefixed buckets at its end, after which they hold nothing.
	match read_destroyed_entry(ctx, &legacy, actor_id, create_unix_ms).await {
		Ok(found) => Ok(found),
		Err(error) if crate::commands::is_volume_gone(&error) => Ok(None),
		Err(error) => Err(error),
	}
}

/// Reads one bucket's destroyed entry of an incarnation. A bucket never created holds none.
async fn read_destroyed_entry(
	ctx: &EngineContext,
	volume: &rivet_keys::keys::VolumeKey,
	actor_id: Id,
	create_unix_ms: i64,
) -> Result<Option<i64>> {
	let result = ctx
		.depot()
		.command::<IndexReadDestroyedActor>(
			volume,
			wire::IndexReadDestroyedActorRequest {
				create_unix_ms,
				actor_id: actor_id.as_bytes().into(),
			},
		)
		.await;
	match result {
		Ok(response) => Ok(response.destroy_unix_ms),
		Err(error) if is_volume_not_found(&error) => Ok(None),
		Err(error) => Err(error),
	}
}

/// Reads one page of the listing source `source`. Sources below `buckets` are the namespace's
/// buckets; the ones from `buckets` up are its legacy unprefixed buckets, listed only while its
/// backfill is not done. A bucket volume that was never created is empty. While the backfill
/// moves an actor, a listing shows it twice, at its old entry and its new one (a random-id actor
/// twice under the same id), until the old actor's destroy deletes the old entry; listings do
/// not dedupe across the two shapes.
#[allow(clippy::too_many_arguments, reason = "one bucket read's inputs")]
async fn list_bucket(
	ctx: &EngineContext,
	namespace: &crate::NamespaceStanding,
	name: &str,
	buckets: u64,
	source: u64,
	after: Option<wire::IndexActorCursor>,
	limit: usize,
	include_destroyed: bool,
) -> Result<wire::IndexListActorsResponse> {
	let legacy = source >= buckets;
	let volume = match source.checked_sub(buckets) {
		None => ActorIndexVolume::in_namespace(
			namespace.group_id(),
			namespace.name.clone(),
			name.to_owned(),
			source,
		),
		Some(bucket) => {
			LegacyActorIndexVolume::new(namespace.name.clone(), name.to_owned(), bucket)
				.volume_key()
		}
	};
	let result = ctx
		.depot()
		.command::<IndexListActors>(
			&volume,
			wire::IndexListActorsRequest {
				after,
				limit: limit as u32,
				include_destroyed,
			},
		)
		.await;

	// Legacy: the backfill deletes a namespace's unprefixed buckets once it moved their actors,
	// so a deleted one is empty too.
	let empty = |error: &anyhow::Error| {
		is_volume_not_found(error) || (legacy && crate::commands::is_volume_gone(error))
	};
	match result {
		Ok(page) => Ok(page),
		Err(error) if empty(&error) => Ok(wire::IndexListActorsResponse {
			actors: Vec::new(),
			has_more: false,
			destroyed: Vec::new(),
		}),
		Err(error) => Err(error),
	}
}

/// Lists the configured pools of `namespace`. A namespace with no catalog
/// volume has no pools.
pub async fn list_envoy_pools(ctx: &EngineContext, namespace: &str) -> Result<Vec<String>> {
	let result = ctx
		.depot()
		.command::<IndexListEnvoyPools>(
			&EnvoyPoolIndexVolume::new(namespace.to_owned()).volume_key(),
			(),
		)
		.await;
	match result {
		Ok(response) => Ok(response.pools.into_iter().map(Into::into).collect()),
		Err(error) if is_volume_not_found(&error) => Ok(Vec::new()),
		Err(error) => Err(error),
	}
}

/// Whether `error` is Depot's `volume_not_found`, which a non-creating command returns for a
/// volume that does not exist.
pub fn is_volume_not_found(error: &anyhow::Error) -> bool {
	error
		.downcast_ref::<rivet_error::RivetError>()
		.is_some_and(|error| error.group() == "depot" && error.code() == "volume_not_found")
}

/// Orders listing entries the way the index keys sort, so the merge and the bucket scans agree.
fn compare_entries(a: &wire::IndexActorCursor, b: &wire::IndexActorCursor) -> Ordering {
	a.create_unix_ms
		.cmp(&b.create_unix_ms)
		.then_with(|| a.actor_id.cmp(&b.actor_id))
}

/// The next step of a [`ListMerge`].
#[derive(Debug, PartialEq, Eq)]
pub enum MergeStep {
	/// The next entry in descending order.
	Entry(wire::IndexActorCursor),
	/// The merge cannot order its next entry until this bucket's next page arrives.
	NeedPage(usize),
	/// The page is full or every bucket is exhausted.
	Done,
}

#[derive(Default)]
struct BucketMerge {
	buffer: VecDeque<wire::IndexActorCursor>,
	/// Whether the bucket reported entries past its buffer, or was never read.
	has_more: bool,
	/// The last entry received from this bucket, where its next page starts.
	last_received: Option<wire::IndexActorCursor>,
}

/// A k-way merge of bucket pages into one descending order, with refills.
///
/// Every bucket is read from the same position in one total order, and an entry is emitted only
/// once every bucket's next entry is known (buffered or exhausted), so no entry is skipped or
/// repeated across pages.
pub struct ListMerge {
	buckets: Vec<BucketMerge>,
	after: Option<wire::IndexActorCursor>,
	limit: usize,
	emitted: usize,
	last_emitted: Option<wire::IndexActorCursor>,
}

impl ListMerge {
	pub fn new(buckets: usize, after: Option<wire::IndexActorCursor>, limit: usize) -> Self {
		Self {
			buckets: (0..buckets)
				.map(|_| BucketMerge {
					has_more: true,
					..Default::default()
				})
				.collect(),
			after,
			limit,
			emitted: 0,
			last_emitted: None,
		}
	}

	/// The position the next page of `bucket` starts after.
	pub fn page_request(&self, bucket: usize) -> Option<wire::IndexActorCursor> {
		self.buckets[bucket]
			.last_received
			.clone()
			.or_else(|| self.after.clone())
	}

	/// Adds one page of `bucket`, which must continue from [`Self::page_request`].
	pub fn push_page(
		&mut self,
		bucket: usize,
		entries: Vec<wire::IndexActorCursor>,
		has_more: bool,
	) -> Result<()> {
		ensure!(
			!entries.is_empty() || !has_more,
			"actor index bucket page reported more entries but returned none"
		);
		let state = self
			.buckets
			.get_mut(bucket)
			.context("actor index bucket out of range")?;
		if let Some(last) = entries.last() {
			state.last_received = Some(last.clone());
		}
		state.buffer.extend(entries);
		state.has_more = has_more;
		Ok(())
	}

	pub fn next(&mut self) -> MergeStep {
		if self.emitted >= self.limit {
			return MergeStep::Done;
		}

		// Every bucket's next entry must be known before the largest one can be emitted.
		for (bucket, state) in self.buckets.iter().enumerate() {
			if state.buffer.is_empty() && state.has_more {
				return MergeStep::NeedPage(bucket);
			}
		}

		let best = self
			.buckets
			.iter()
			.enumerate()
			.filter_map(|(bucket, state)| state.buffer.front().map(|head| (bucket, head)))
			.max_by(|(_, a), (_, b)| compare_entries(a, b))
			.map(|(bucket, _)| bucket);
		let Some(entry) = best.and_then(|bucket| self.buckets[bucket].buffer.pop_front()) else {
			return MergeStep::Done;
		};

		self.emitted += 1;
		self.last_emitted = Some(entry.clone());
		MergeStep::Entry(entry)
	}

	/// The cursor for the next page: the last emitted entry, when any bucket may still have
	/// entries.
	pub fn resume_cursor(&self) -> Option<wire::IndexActorCursor> {
		let more = self
			.buckets
			.iter()
			.any(|state| !state.buffer.is_empty() || state.has_more);
		if more {
			self.last_emitted.clone()
		} else {
			None
		}
	}
}
