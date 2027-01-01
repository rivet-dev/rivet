//! Judging the envoy an actor was allocated to, after a request to it failed.
//!
//! An actor learns that its envoy no longer hosts its epoch only from whoever next needs the
//! actor: a gateway request, or the alarm probe the actor state machine runs. Both open a UPS
//! stream to the allocation's route; a failed open is the liveness check, and one read of the
//! envoy's record decides whether the envoy reconnected elsewhere, is stopping, or is gone.
use crate::commands::{EnvoyRead, is_volume_gone};
use crate::keys::partition::{ActorVolume, EnvoyVolume};
use crate::wire;
use anyhow::{Context, Result};
use rivet_engine_context::EngineContext;
use rivet_keys::keys::codec::GroupId;
use rivet_util::Id;
use uuid::Uuid;

/// One envoy connection's address on a UPS worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Route {
	pub worker: universalpubsub::WorkerId,
	pub connection_id: Uuid,
}

impl Route {
	/// The route an allocation records. It is a hint: the envoy may have reconnected since, in
	/// which case an open fails and the envoy record names the current route.
	pub fn of_allocation(allocation: &wire::ActorAllocation) -> Result<Self> {
		Self::parse(&allocation.worker_id, &allocation.connection_id)
	}

	/// The route of an envoy record's current connection.
	pub fn of_envoy(envoy: &wire::EnvoyData) -> Result<Self> {
		Self::parse(&envoy.worker_id, &envoy.connection_id)
	}

	/// `allocation` with this route in place of its recorded one, for an `UpdateRoute`.
	pub fn into_allocation(self, allocation: &wire::ActorAllocation) -> wire::ActorAllocation {
		wire::ActorAllocation {
			envoy_key: allocation.envoy_key.clone(),
			worker_id: self.worker.as_bytes().to_vec().into(),
			connection_id: self.connection_id.as_bytes().to_vec().into(),
		}
	}

	pub fn subject(&self) -> crate::keys::ups::EnvoySubject {
		crate::keys::ups::EnvoySubject::new(self.connection_id)
	}

	fn parse(worker_id: &[u8], connection_id: &[u8]) -> Result<Self> {
		Ok(Self {
			worker: universalpubsub::WorkerId::from_bytes(
				worker_id.try_into().context("invalid envoy worker id")?,
			),
			connection_id: Uuid::from_slice(connection_id)
				.context("invalid envoy connection id")?,
		})
	}
}

/// What one fresh read of an envoy's record, and its worker's lease, says about the envoy an
/// actor was allocated to.
#[derive(Debug, PartialEq, Eq)]
pub enum EnvoyCheck {
	/// The envoy serves on the allocation's connection, or is disconnected for now; wait.
	Serving,
	/// The same envoy process reconnected and kept its actors; open its newer connection.
	Newer(Route),
	/// The envoy or its connection is gone. Reallocation stops the old epoch before replacing it.
	Lost,
	/// The envoy is stopping and drains the actors it holds, so the epoch ends with its stopped
	/// report.
	Stopping,
}

/// Reads the envoy's record once and judges it against `allocation`. Nothing is cached: each
/// check is one durable read, so callers run it only after the allocation's route refused them
/// or on a fallback poll. `namespace` is the namespace the actor is served in, whose envoys
/// host it: for an actor inherited through a namespace fork it is not the origin namespace its
/// data names. `route_refused` says the route's worker answered that it holds no
/// subscriber for the connection, as a `no_responders` open failure does.
pub async fn envoy_check(
	ctx: &EngineContext,
	namespace: &str,
	actor: &wire::ActorData,
	allocation: &wire::ActorAllocation,
	route_refused: bool,
) -> Result<EnvoyCheck> {
	let route = Route::of_allocation(allocation)?;
	let volume = EnvoyVolume::new(
		namespace.to_string(),
		actor.pool_name.to_string(),
		allocation.envoy_key.to_string(),
	)
	.volume_key();
	let envoy = match ctx.depot().command::<EnvoyRead>(&volume, ()).await {
		Ok(response) => response.data,
		Err(error) if is_volume_gone(&error) => None,
		Err(error) => return Err(error),
	};
	let now_unix_ms = ctx.env().clock().observe()?.unix_ms;
	let lost_threshold_ms = ctx.config().pegboard().node_lost_threshold();
	classify_envoy(
		envoy.as_ref(),
		&route,
		route_refused,
		now_unix_ms,
		lost_threshold_ms,
		|| async {
			match ctx.topology().worker_lease(&route.worker).await {
				rivet_topology::WorkerLease::Expired | rivet_topology::WorkerLease::Released => {
					true
				}
				rivet_topology::WorkerLease::Live | rivet_topology::WorkerLease::Unknown => false,
			}
		},
	)
	.await
}

async fn classify_envoy<F, Fut>(
	envoy: Option<&wire::EnvoyData>,
	route: &Route,
	route_refused: bool,
	now_unix_ms: i64,
	lost_threshold_ms: u64,
	lease_ended: F,
) -> Result<EnvoyCheck>
where
	F: FnOnce() -> Fut,
	Fut: std::future::Future<Output = bool>,
{
	let Some(envoy) = envoy else {
		return Ok(EnvoyCheck::Lost);
	};
	// An operator said the envoy's process is gone, which nothing the record says about its
	// connection or heartbeat can contradict.
	if envoy.evicted_unix_ms.is_some() {
		return Ok(EnvoyCheck::Lost);
	}
	// A drained envoy was stopping too, but it holds no epoch any more, so nothing will report
	// this one stopped.
	if envoy.drained_unix_ms.is_some() {
		return Ok(EnvoyCheck::Lost);
	}

	// A threshold past the timestamp range never expires.
	let lost_threshold_ms = i64::try_from(lost_threshold_ms).unwrap_or(i64::MAX);
	let heartbeat_expired = envoy.heartbeat_unix_ms.saturating_add(lost_threshold_ms) < now_unix_ms;
	if !envoy.connected && heartbeat_expired {
		return Ok(EnvoyCheck::Lost);
	}

	let current = Route::of_envoy(envoy)?;
	// A restarted engine keeps its worker ID, so its live lease cannot prove that an
	// old connection ended. A no-responders reply can. Prefer a newer connection
	// when the record has one; otherwise enter the existing stop protocol, which records
	// the disconnect and waits out the node's lost threshold before ending the epoch.
	if envoy.connected && current == *route && route_refused {
		return Ok(EnvoyCheck::Lost);
	}
	// An ended worker lease only closes the envoy's connection, and the dead worker may have
	// left the record marked connected. The envoy keeps its actors until its own lost threshold,
	// which it learned from this config, so it may still reconnect with them.
	if heartbeat_expired && current.connection_id == route.connection_id && lease_ended().await {
		return Ok(EnvoyCheck::Lost);
	}
	// A stopping envoy still drains the actors it holds only while it remains live; a stopping
	// envoy that exited without reporting drained (disconnected past its lost threshold, lost its
	// route, or sat on an ended worker lease) is already classified Lost above.
	if envoy.stopping_unix_ms.is_some() {
		return Ok(EnvoyCheck::Stopping);
	}
	if envoy.connected && current.connection_id != route.connection_id {
		return Ok(EnvoyCheck::Newer(current));
	}
	Ok(EnvoyCheck::Serving)
}

/// Records the envoy's newer route on the actor's allocation, so later requests of the epoch
/// open it first. `group` is the group of the namespace the request was resolved in, which holds
/// the actor's state volume (absent for a pre-group namespace). Best effort and off the caller's path: the state machine applies it only if
/// the allocation still equals `from`, and a failure costs the next request one more fallback.
pub fn repair_route(
	ctx: &EngineContext,
	group: Option<GroupId>,
	actor_id: Id,
	epoch: u32,
	from: &wire::ActorAllocation,
	newer: Route,
) {
	let event = wire::ActorEvent::UpdateRoute(wire::UpdateRoute {
		epoch,
		from: from.clone(),
		to: newer.into_allocation(from),
	});
	let ctx2 = ctx.clone();
	let _detached = ctx.env().spawn(Box::pin(async move {
		let sent = ctx2
			.depot()
			.command::<crate::commands::ActorEvent>(&ActorVolume::in_namespace(group, actor_id), event)
			.await;
		if let Err(error) = sent {
			tracing::debug!(%actor_id, ?error, "actor route repair failed; the next request falls back again");
		}
	}));
}

/// Reports `epoch` for reallocation: lost when its envoy no longer hosts it, otherwise stopping.
/// `group` is the group of the envoy's namespace, which holds the actor's state volume.
/// The state machine stops a lost epoch and waits for the envoy's stopped report, or its proven
/// absence, before starting the next, so a wrong report costs a restart, never a second writer.
pub async fn report_reallocate(
	ctx: &EngineContext,
	group: Option<GroupId>,
	actor_id: Id,
	epoch: u32,
	lost: bool,
) -> Result<()> {
	let event = wire::ActorEvent::Reallocate(wire::Reallocate {
		epoch,
		lost,
		waiter: None,
	});
	ctx.depot()
		.command::<crate::commands::ActorEvent>(&ActorVolume::in_namespace(group, actor_id), event)
		.await?;
	Ok(())
}

/// The HTTP abort detail and WebSocket close reason pegboard-envoy sends on a gateway tunnel
/// whose actor epoch stopped after the request was sent to it. The actor may have run the
/// request, so the gateway answers an HTTP abort carrying it before response headers as of
/// unknown outcome, never with the retryable refusal of an envoy admission refusal.
pub const ACTOR_STOPPED_DETAIL: &str = "actor.stopped";

/// The HTTP abort detail pegboard-envoy sends on a gateway tunnel whose envoy connection ended
/// after the request was sent to the actor and before its response finished. The actor may still
/// run the request, so the gateway answers that its outcome is unknown.
pub const CONNECTION_ENDED_DETAIL: &str = "envoy.connection_ended";

/// The WebSocket close reason pegboard-envoy sends on a gateway tunnel whose envoy connection
/// ended. The actor keeps running, so the client reconnects to it.
pub const CONNECTION_ENDED_CLOSE_REASON: &str = "ws.going_away";

/// Whether the peer has no registration for this connection. A live connection
/// draining accepted work retains its registration and returns consumer_closed.
pub fn no_responders(error: &anyhow::Error) -> bool {
	let structured = rivet_error::RivetError::extract(error);
	structured.group() == "ups" && structured.code() == "no_responders"
}

/// Whether a UPS request failed without the worker answering: its route is unknown, its endpoint
/// refused the connection before the request was sent, the transport failed, or the request
/// timed out.
pub fn unreachable_worker(error: &anyhow::Error) -> bool {
	let structured = rivet_error::RivetError::extract(error);
	structured.group() == "ups"
		&& matches!(
			structured.code(),
			"unknown_worker" | "endpoint_unresolved" | "transport" | "timeout"
		)
}

/// Whether a failed UPS request to an envoy connection may succeed on another route: a stale
/// route, a missing or unreachable worker, such as a killed engine that refuses connections, or
/// a transport failure, as opposed to a refused or malformed request.
pub fn retryable_ups_error(error: &anyhow::Error) -> bool {
	let structured = rivet_error::RivetError::extract(error);
	structured.group() == "ups"
		&& matches!(
			structured.code(),
			"no_responders"
				| "unknown_worker"
				| "endpoint_unresolved"
				| "wrong_worker"
				| "timeout"
				| "consumer_closed"
				| "transport"
		)
}

#[cfg(test)]
mod tests {
	use super::*;

	fn sample_route(worker_byte: u8, conn_byte: u8) -> Route {
		Route {
			worker: universalpubsub::WorkerId::from_bytes([worker_byte; 16]),
			connection_id: Uuid::from_bytes([conn_byte; 16]),
		}
	}

	fn sample_envoy(route: &Route, heartbeat_unix_ms: i64) -> wire::EnvoyData {
		wire::EnvoyData {
			key: "envoy-1".into(),
			worker_id: route.worker.as_bytes().to_vec().into(),
			connection_id: route.connection_id.as_bytes().to_vec().into(),
			connection_epoch: 1,
			version: 10,
			names: Vec::new(),
			create_unix_ms: 1_000,
			heartbeat_unix_ms,
			stopping_unix_ms: None,
			drained_unix_ms: None,
			evicted_unix_ms: None,
			connected: true,
		}
	}

	#[tokio::test]
	async fn stopping_connected_envoy_returns_stopping() -> Result<()> {
		let route = sample_route(1, 10);
		let mut envoy = sample_envoy(&route, 10_000);
		envoy.stopping_unix_ms = Some(10_000);
		// Still connected, route not refused, and worker lease live: even past the lost
		// threshold a live draining envoy stays Stopping.
		let result = classify_envoy(Some(&envoy), &route, false, 100_000, 30_000, || async {
			false
		})
		.await?;
		assert_eq!(result, EnvoyCheck::Stopping);
		Ok(())
	}

	#[tokio::test]
	async fn stopping_disconnected_before_threshold_returns_stopping() -> Result<()> {
		let route = sample_route(1, 10);
		let mut envoy = sample_envoy(&route, 10_000);
		envoy.stopping_unix_ms = Some(10_000);
		envoy.connected = false;
		// Within lost_threshold_ms (10_000 + 30_000 >= 40_000), not yet expired.
		let result = classify_envoy(Some(&envoy), &route, true, 40_000, 30_000, || async {
			false
		})
		.await?;
		assert_eq!(result, EnvoyCheck::Stopping);
		Ok(())
	}

	#[tokio::test]
	async fn stopping_disconnected_after_threshold_returns_lost() -> Result<()> {
		let route = sample_route(1, 10);
		let mut envoy = sample_envoy(&route, 10_000);
		envoy.stopping_unix_ms = Some(10_000);
		envoy.connected = false;
		// Past lost_threshold_ms (10_000 + 30_000 < 40_001) without drained_unix_ms.
		let result = classify_envoy(Some(&envoy), &route, false, 40_001, 30_000, || async {
			false
		})
		.await?;
		assert_eq!(result, EnvoyCheck::Lost);
		Ok(())
	}

	#[tokio::test]
	async fn stopping_connected_with_route_refused_returns_lost() -> Result<()> {
		let route = sample_route(1, 10);
		let mut envoy = sample_envoy(&route, 10_000);
		envoy.stopping_unix_ms = Some(10_000);
		envoy.connected = true;
		let result = classify_envoy(Some(&envoy), &route, true, 15_000, 30_000, || async {
			false
		})
		.await?;
		assert_eq!(result, EnvoyCheck::Lost);
		Ok(())
	}

	#[tokio::test]
	async fn stopping_with_ended_lease_and_expired_heartbeat_returns_lost() -> Result<()> {
		let route = sample_route(1, 10);
		let mut envoy = sample_envoy(&route, 10_000);
		envoy.stopping_unix_ms = Some(10_000);
		envoy.connected = true;
		let result = classify_envoy(Some(&envoy), &route, false, 40_001, 30_000, || async {
			true
		})
		.await?;
		assert_eq!(result, EnvoyCheck::Lost);
		Ok(())
	}

	#[tokio::test]
	async fn stopping_reconnected_on_newer_connection_returns_stopping() -> Result<()> {
		let old_route = sample_route(1, 10);
		let new_route = sample_route(2, 20);
		let mut envoy = sample_envoy(&new_route, 10_000);
		envoy.stopping_unix_ms = Some(10_000);
		envoy.connected = true;
		// Even if the old route was refused, the envoy reconnected and is actively stopping on
		// its newer connection, so callers should treat it as Stopping rather than opening new
		// streams to the draining connection.
		let result = classify_envoy(Some(&envoy), &old_route, true, 40_001, 30_000, || async {
			true
		})
		.await?;
		assert_eq!(result, EnvoyCheck::Stopping);
		Ok(())
	}

	#[tokio::test]
	async fn non_stopping_reconnected_returns_newer() -> Result<()> {
		let old_route = sample_route(1, 10);
		let new_route = sample_route(2, 20);
		let envoy = sample_envoy(&new_route, 10_000);
		let result = classify_envoy(Some(&envoy), &old_route, true, 15_000, 30_000, || async {
			false
		})
		.await?;
		assert_eq!(result, EnvoyCheck::Newer(new_route));
		Ok(())
	}
}
