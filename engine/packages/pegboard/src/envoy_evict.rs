//! Evicting an envoy on an operator's word that its process is gone, such as after its VM was
//! destroyed, instead of waiting for its heartbeat and lost threshold to run out.
//!
//! The eviction is a time in the envoy's record, and that record is its only authority. Every
//! judgement of the envoy reads it: a gateway request or alarm that finds the envoy's route dead
//! ends the epoch at once ([`crate::envoy_check`]), and pegboard-envoy refuses every later
//! connection under the key. Actors are not visited here. Each one moves when a request or its
//! alarm next needs it, as after any lost envoy, only without the wait.
use crate::actor_machine::executor::{connection_ended, mark_disconnected};
use crate::commands::{EnvoyRead, EnvoyUpsert, is_volume_gone};
use crate::envoy_check::{Route, no_responders};
use crate::index::IndexDeleteActiveEnvoy;
use crate::keys::partition::{ActiveEnvoyIndexVolume, EnvoyVolume};
use crate::keys::ups::EnvoyEvictSubject;
use crate::validation::{NodeEvictionFailed, NodeEvictionPending, NodeNotFound};
use crate::wire;
use anyhow::Result;
use rivet_data::{families::VersionFamily, versioned::ENVOY_EVICTED_ACTOR_VERSION};
use rivet_engine_context::EngineContext;
use rivet_keys::keys::VolumeKey;

/// How long a caller waits before confirming the close of a connection whose worker did not
/// answer. A dead worker's lease ends within a few of these.
const EVICTION_PENDING_RETRY_AFTER_MS: u64 = 2_000;

/// How long a caller waits before repeating an eviction that lost every record write.
const EVICTION_CONTENDED_RETRY_AFTER_MS: u64 = 1_000;

/// Record writes one eviction tries. A connection rewrites its envoy's record only when it
/// connects, stops, renames its actors or disconnects, so a write seldom loses even once.
const MARK_ATTEMPTS: usize = 5;

/// Evicts the envoy `envoy_key` of `pool_name`: records the eviction, asks the envoy's connection
/// to close, and takes the envoy out of allocation.
///
/// Idempotent: repeating it keeps the first eviction time and redoes whatever an earlier call
/// did not finish. Fails with [`NodeNotFound`] when the envoy has no record.
pub async fn evict_envoy(
	ctx: &EngineContext,
	namespace: &str,
	pool_name: &str,
	envoy_key: &str,
) -> Result<()> {
	ensure_storable(ctx)?;

	let volume = EnvoyVolume::new(
		namespace.to_owned(),
		pool_name.to_owned(),
		envoy_key.to_owned(),
	)
	.volume_key();
	let evicted = mark_evicted(ctx, &volume).await?;

	// The record is still marked connected until the close is confirmed, so a repeated eviction
	// asks again.
	let closed = if evicted.connected {
		close_connection(ctx, &evicted).await?
	} else {
		true
	};

	// The connection leaves the index itself as it closes. This covers one whose worker is gone.
	ctx.depot()
		.command::<IndexDeleteActiveEnvoy>(
			&ActiveEnvoyIndexVolume::new(namespace.to_owned(), pool_name.to_owned()).volume_key(),
			wire::IndexDeleteActiveEnvoyRequest {
				envoy_key: evicted.key.clone(),
				connection_epoch: evicted.connection_epoch,
			},
		)
		.await?;

	if !closed {
		return Err(NodeEvictionPending {
			retry_after_ms: EVICTION_PENDING_RETRY_AFTER_MS,
		}
		.build());
	}
	if evicted.connected {
		mark_disconnected(ctx, &volume, &evicted).await;
	}

	tracing::info!(%namespace, %pool_name, %envoy_key, "evicted an envoy");
	Ok(())
}

/// Refuses the eviction while some storage worker cannot store one, or while that is unknown.
fn ensure_storable(ctx: &EngineContext) -> Result<()> {
	let storable = match ctx
		.depot()
		.topology()
		.write_version(VersionFamily::PEGBOARD_ACTOR)
	{
		Ok(write_version) => {
			let storable = write_version >= ENVOY_EVICTED_ACTOR_VERSION;
			if !storable {
				tracing::debug!(
					write_version,
					"refusing a node eviction until every storage worker can store one"
				);
			}
			storable
		}
		Err(error) => {
			tracing::warn!(
				?error,
				"actor write version unavailable; refusing a node eviction"
			);
			false
		}
	};
	if !storable {
		return Err(NodeEvictionFailed {
			retry_after_ms: crate::envoy_protocol::FLEET_PENDING_RETRY_AFTER_MS,
		}
		.build());
	}
	Ok(())
}

/// Writes the eviction time to the envoy's record and returns the record as stored. Every write
/// compares the whole record, so a connection's concurrent write is kept and written over with
/// the eviction, never lost. A connection that loses to this write closes.
async fn mark_evicted(ctx: &EngineContext, volume: &VolumeKey) -> Result<wire::EnvoyData> {
	let stored = match ctx.depot().command::<EnvoyRead>(volume, ()).await {
		Ok(response) => response.data,
		Err(error) if is_volume_gone(&error) => None,
		Err(error) => return Err(error),
	};
	let Some(mut stored) = stored else {
		return Err(NodeNotFound.build());
	};

	for _ in 0..MARK_ATTEMPTS {
		if stored.evicted_unix_ms.is_some() {
			return Ok(stored);
		}
		let mut evicted = stored.clone();
		evicted.evicted_unix_ms = Some(ctx.env().clock().observe()?.unix_ms);
		// The reply is this write when it landed, and otherwise the record it lost to.
		stored = ctx
			.depot()
			.command::<EnvoyUpsert>(
				volume,
				wire::EnvoyUpsertRequest {
					data: evicted,
					expected: Some(stored),
				},
			)
			.await?
			.data;
	}
	if stored.evicted_unix_ms.is_some() {
		return Ok(stored);
	}
	tracing::warn!(
		envoy_key = %stored.key,
		attempts = MARK_ATTEMPTS,
		"an envoy's record kept changing during its eviction; its node may be reconnecting in a loop"
	);
	Err(NodeEvictionFailed {
		retry_after_ms: EVICTION_CONTENDED_RETRY_AFTER_MS,
	}
	.build())
}

/// Asks the connection the record names to close, and returns whether it is certain to: it
/// accepted, it is gone, or the worker that held it is.
async fn close_connection(ctx: &EngineContext, envoy: &wire::EnvoyData) -> Result<bool> {
	let route = Route::of_envoy(envoy)?;
	let error = match ctx
		.ups()?
		.request(
			universalpubsub::RequestClass::EnvoyCommand,
			&route.worker,
			EnvoyEvictSubject::new(route.connection_id),
			&[],
		)
		.await
	{
		Ok(_) => return Ok(true),
		Err(error) => error,
	};
	if no_responders(&error) || connection_ended(ctx, envoy, &error).await? {
		return Ok(true);
	}
	tracing::warn!(
		?error,
		envoy_key = %envoy.key,
		"an evicted envoy's connection did not confirm its close; its engine worker may be unreachable"
	);
	Ok(false)
}
