//! Downgrades from version 9 to version 8 of the actor family. Version 8 has no scale-up, so
//! `PendingScaleUp` downgrades to the `Sleeping` phase it was entered from: the state machine
//! only scales up, answers `TryStartNoNodes` or sends the no-nodes notice once the fleet writes
//! version 9, so only a read response can carry a scale-up. The scale-up timer and response event
//! have no version 8 form and are refused. `TryStartNoNodes` downgrades to `TryStartWaiting`, which is what a version 8 actor
//! answered when it found no node, and the no-nodes notice is refused, so a waiting gateway of the
//! previous release falls back to its poll. A pool configuration with a scale-up endpoint is
//! refused, so a pool put waits until every reader keeps the endpoint instead of dropping it.
//! Types that are the same at both versions downgrade through the generated `From`.
use crate::{
	generated::{pegboard_actor_v8 as v8, pegboard_actor_v9 as v9},
	versioned::{Downgrade, depot_fs_v2::downgrade_into},
};
use anyhow::{Result, bail};

impl Downgrade for v9::ActorState {
	type Older = v8::ActorState;

	fn downgrade(self) -> Result<Self::Older> {
		Ok(v8::ActorState {
			phase: self.phase.into(),
			epoch: self.epoch,
			create_unix_ms: self.create_unix_ms,
			storage_origin: self.storage_origin.into(),
			command_index: self.command_index,
			index_bucket_count: self.index_bucket_count,
			pending_action: self.pending_action.into(),
			write_index: self.write_index.into(),
			start_waiters: self.start_waiters.into_iter().map(Into::into).collect(),
			fork_reset: self.fork_reset,
			database_origin: self.database_origin.into(),
			legacy_move: self.legacy_move.map(Into::into),
			legacy_namespace: self.legacy_namespace,
			pending_ack: self.pending_ack,
			envoy_protocol_version: self.envoy_protocol_version,
			failed_start_count: self.failed_start_count,
			last_failed_start_unix_ms: self.last_failed_start_unix_ms,
			lost_unix_ms: self.lost_unix_ms,
		})
	}
}

impl From<v9::ActorPhase> for v8::ActorPhase {
	fn from(value: v9::ActorPhase) -> Self {
		match value {
			v9::ActorPhase::Initializing(v) => Self::Initializing(v8::Initializing {
				reserve_epoxy: v.reserve_epoxy.into(),
				allocation: v.allocation.map(Into::into),
				fork_database: v.fork_database.map(Into::into),
				legacy_move: v.legacy_move.map(Into::into),
			}),
			v9::ActorPhase::Starting(v) => Self::Starting(v.into()),
			v9::ActorPhase::Running(v) => Self::Running(v.into()),
			v9::ActorPhase::Stopping(v) => Self::Stopping(v.into()),
			v9::ActorPhase::Sleeping(v) => Self::Sleeping(v8::Sleeping {
				wake_retries: v.wake_retries,
				sleep_unix_ms: v.sleep_unix_ms,
			}),
			v9::ActorPhase::Destroying(v) => Self::Destroying(v.into()),
			v9::ActorPhase::Destroyed => Self::Destroyed,
			v9::ActorPhase::MigratingFromV2(v) => Self::MigratingFromV2(v.into()),
			v9::ActorPhase::DelegatedToV2 => Self::DelegatedToV2,
			v9::ActorPhase::PendingScaleUp(v) => Self::Sleeping(v8::Sleeping {
				wake_retries: v.wake_retries,
				sleep_unix_ms: v.sleep_unix_ms,
			}),
		}
	}
}

impl Downgrade for v9::ActorReadResponse {
	type Older = v8::ActorReadResponse;

	fn downgrade(self) -> Result<Self::Older> {
		Ok(v8::ActorReadResponse {
			data: self.data.map(Into::into),
			phase: self.phase.map(Into::into),
			epoch: self.epoch,
			database_origin: self.database_origin.map(Into::into),
			command_index: self.command_index,
			legacy_move: self.legacy_move.map(Into::into),
			legacy_write_index_phase: self.legacy_write_index_phase.map(Into::into),
			lost_unix_ms: self.lost_unix_ms,
		})
	}
}

impl Downgrade for v9::ActorMigrateFromV2BeginResponse {
	type Older = v8::ActorMigrateFromV2BeginResponse;

	fn downgrade(self) -> Result<Self::Older> {
		Ok(v8::ActorMigrateFromV2BeginResponse {
			phase: self.phase.into(),
			create_unix_ms: self.create_unix_ms,
			legacy_namespace: self.legacy_namespace,
		})
	}
}

impl Downgrade for v9::ActorTimer {
	type Older = v8::ActorTimer;

	fn downgrade(self) -> Result<Self::Older> {
		Ok(match self {
			v9::ActorTimer::ReserveEpoxyTimeout(v) => v8::ActorTimer::ReserveEpoxyTimeout(v.into()),
			v9::ActorTimer::WriteIndexTimeout(v) => v8::ActorTimer::WriteIndexTimeout(v.into()),
			v9::ActorTimer::DestroyTimeout(v) => v8::ActorTimer::DestroyTimeout(v.into()),
			v9::ActorTimer::StartTimeout(v) => v8::ActorTimer::StartTimeout(v.into()),
			v9::ActorTimer::AlarmTimeout(v) => v8::ActorTimer::AlarmTimeout(v.into()),
			v9::ActorTimer::StopResendTimeout(v) => v8::ActorTimer::StopResendTimeout(v.into()),
			v9::ActorTimer::EnvoyCheckTimeout(v) => v8::ActorTimer::EnvoyCheckTimeout(v.into()),
			v9::ActorTimer::StopTimeout(v) => v8::ActorTimer::StopTimeout(v.into()),
			v9::ActorTimer::AllocationRetry(v) => v8::ActorTimer::AllocationRetry(v.into()),
			v9::ActorTimer::ForkDatabaseTimeout(v) => v8::ActorTimer::ForkDatabaseTimeout(v.into()),
			v9::ActorTimer::ForkDatabaseRetry(v) => v8::ActorTimer::ForkDatabaseRetry(v.into()),
			v9::ActorTimer::LegacyMovingTimeout(v) => v8::ActorTimer::LegacyMovingTimeout(v.into()),
			v9::ActorTimer::AlarmAckTimeout(v) => v8::ActorTimer::AlarmAckTimeout(v.into()),
			v9::ActorTimer::FailureRetry => v8::ActorTimer::FailureRetry,
			v9::ActorTimer::ScaleUpTimeout(_) => {
				bail!("version 8 cannot carry a scale-up timeout timer")
			}
		})
	}
}

impl Downgrade for v9::ActorEvent {
	type Older = v8::ActorEvent;

	fn downgrade(self) -> Result<Self::Older> {
		Ok(match self {
			v9::ActorEvent::ReserveEpoxyState(v) => v8::ActorEvent::ReserveEpoxyState(v.into()),
			v9::ActorEvent::WriteIndexState(v) => v8::ActorEvent::WriteIndexState(v.into()),
			v9::ActorEvent::StartFailed(v) => v8::ActorEvent::StartFailed(v.into()),
			v9::ActorEvent::Sleep => v8::ActorEvent::Sleep,
			v9::ActorEvent::TryStart(v) => v8::ActorEvent::TryStart(v.into()),
			v9::ActorEvent::Create(v) => v8::ActorEvent::Create(v.into()),
			v9::ActorEvent::Reallocate(v) => v8::ActorEvent::Reallocate(v.into()),
			v9::ActorEvent::UpdateRoute(v) => v8::ActorEvent::UpdateRoute(v.into()),
			v9::ActorEvent::Destroy => v8::ActorEvent::Destroy,
			v9::ActorEvent::DestroyState(v) => v8::ActorEvent::DestroyState(v.into()),
			v9::ActorEvent::ToEnvoyEvent(v) => v8::ActorEvent::ToEnvoyEvent(v.into()),
			v9::ActorEvent::EnvoyGone(v) => v8::ActorEvent::EnvoyGone(v.into()),
			v9::ActorEvent::MigrateFromV2(v) => v8::ActorEvent::MigrateFromV2(v.into()),
			v9::ActorEvent::ForkDatabaseState(v) => v8::ActorEvent::ForkDatabaseState(v.into()),
			v9::ActorEvent::ForkDatabaseRefused(v) => v8::ActorEvent::ForkDatabaseRefused(v.into()),
			v9::ActorEvent::LegacyMoveConfirm(v) => v8::ActorEvent::LegacyMoveConfirm(v.into()),
			v9::ActorEvent::LegacyMarkMoving(v) => v8::ActorEvent::LegacyMarkMoving(v.into()),
			v9::ActorEvent::LegacyClearMoving(v) => v8::ActorEvent::LegacyClearMoving(v.into()),
			v9::ActorEvent::LegacyMoveDestroy(v) => v8::ActorEvent::LegacyMoveDestroy(v.into()),
			v9::ActorEvent::LegacyMoveAbandon(v) => v8::ActorEvent::LegacyMoveAbandon(v.into()),
			v9::ActorEvent::ScaleUpResponse(_) => {
				bail!("version 8 cannot carry a scale-up response event")
			}
		})
	}
}

impl From<v9::TryStartOutcome> for v8::TryStartOutcome {
	fn from(value: v9::TryStartOutcome) -> Self {
		match value {
			v9::TryStartOutcome::TryStartWaiting => Self::TryStartWaiting,
			v9::TryStartOutcome::TryStartStarting(v) => Self::TryStartStarting(v.into()),
			v9::TryStartOutcome::TryStartRunning(v) => Self::TryStartRunning(v.into()),
			v9::TryStartOutcome::TryStartDestroyed => Self::TryStartDestroyed,
			v9::TryStartOutcome::TryStartEpoxyAlreadyReserved(v) => {
				Self::TryStartEpoxyAlreadyReserved(v.into())
			}
			v9::TryStartOutcome::TryStartFull => Self::TryStartFull,
			v9::TryStartOutcome::TryStartMigratingFromV2 => Self::TryStartMigratingFromV2,
			v9::TryStartOutcome::TryStartDelegatedToV2 => Self::TryStartDelegatedToV2,
			v9::TryStartOutcome::TryStartLegacyMoving => Self::TryStartLegacyMoving,
			// A version 8 waiter sleeps until its poll, as it did when a version 8 actor found no
			// node.
			v9::TryStartOutcome::TryStartNoNodes => Self::TryStartWaiting,
		}
	}
}

impl Downgrade for v9::ActorCreateResponse {
	type Older = v8::ActorCreateResponse;

	fn downgrade(self) -> Result<Self::Older> {
		Ok(v8::ActorCreateResponse {
			outcome: self.outcome.into(),
		})
	}
}

impl Downgrade for v9::ActorEventResponse {
	type Older = v8::ActorEventResponse;

	fn downgrade(self) -> Result<Self::Older> {
		Ok(v8::ActorEventResponse {
			outcome: self.outcome.map(Into::into),
		})
	}
}

impl Downgrade for v9::ActorStartNotice {
	type Older = v8::ActorStartNotice;

	fn downgrade(self) -> Result<Self::Older> {
		let kind = match self.kind {
			v9::ActorStartNoticeKind::ActorStartNoticeStarting(v) => {
				v8::ActorStartNoticeKind::ActorStartNoticeStarting(v.into())
			}
			v9::ActorStartNoticeKind::ActorStartNoticeRunning(v) => {
				v8::ActorStartNoticeKind::ActorStartNoticeRunning(v.into())
			}
			v9::ActorStartNoticeKind::ActorStartNoticeEpoxyAlreadyReserved(v) => {
				v8::ActorStartNoticeKind::ActorStartNoticeEpoxyAlreadyReserved(v.into())
			}
			v9::ActorStartNoticeKind::ActorStartNoticeDestroyed => {
				v8::ActorStartNoticeKind::ActorStartNoticeDestroyed
			}
			v9::ActorStartNoticeKind::ActorStartNoticeMigratingFromV2 => {
				v8::ActorStartNoticeKind::ActorStartNoticeMigratingFromV2
			}
			v9::ActorStartNoticeKind::ActorStartNoticeDelegatedToV2 => {
				v8::ActorStartNoticeKind::ActorStartNoticeDelegatedToV2
			}
			v9::ActorStartNoticeKind::ActorStartNoticeForked => {
				v8::ActorStartNoticeKind::ActorStartNoticeForked
			}
			v9::ActorStartNoticeKind::ActorStartNoticeNoNodes => {
				bail!("version 8 cannot carry a no-nodes start notice")
			}
		};
		Ok(v8::ActorStartNotice {
			actor_id: self.actor_id,
			kind,
		})
	}
}

impl Downgrade for v9::NodePoolConfig {
	type Older = v8::NodePoolConfig;

	fn downgrade(self) -> Result<Self::Older> {
		if self.scale_up.is_some() {
			bail!("version 8 cannot carry a pool scale-up endpoint");
		}
		Ok(v8::NodePoolConfig {
			drain_on_version_upgrade: self.drain_on_version_upgrade,
			actor_eviction_delay: self.actor_eviction_delay,
			actor_eviction_period: self.actor_eviction_period,
			actor_eviction_rate: self.actor_eviction_rate,
			metadata: self.metadata,
		})
	}
}

impl Downgrade for v9::PoolRequest {
	type Older = v8::PoolRequest;

	fn downgrade(self) -> Result<Self::Older> {
		let operation = match self.operation {
			v9::PoolOperation::PoolRead => v8::PoolOperation::PoolRead,
			v9::PoolOperation::PoolPut(v) => v8::PoolOperation::PoolPut(v.downgrade()?),
			v9::PoolOperation::PoolDelete => v8::PoolOperation::PoolDelete,
			v9::PoolOperation::PoolConnect(v) => v8::PoolOperation::PoolConnect(v.into()),
			v9::PoolOperation::PoolDisconnect(v) => v8::PoolOperation::PoolDisconnect(v),
			v9::PoolOperation::PoolRenew(v) => v8::PoolOperation::PoolRenew(v.into()),
		};
		Ok(v8::PoolRequest {
			pool_name: self.pool_name,
			operation,
		})
	}
}

impl Downgrade for v9::PoolResponse {
	type Older = v8::PoolResponse;

	fn downgrade(self) -> Result<Self::Older> {
		Ok(v8::PoolResponse {
			status: self.status.into(),
			config: self.config.map(Downgrade::downgrade).transpose()?,
		})
	}
}

impl Downgrade for v9::PoolListResponse {
	type Older = v8::PoolListResponse;

	fn downgrade(self) -> Result<Self::Older> {
		let pools = self
			.pools
			.into_iter()
			.map(|entry| {
				Ok(v8::PoolEntry {
					name: entry.name,
					config: entry.config.downgrade()?,
				})
			})
			.collect::<Result<Vec<_>>>()?;
		Ok(v8::PoolListResponse {
			pools,
			cursor: self.cursor,
		})
	}
}

// Everything else is the same at both versions and downgrades through the generated `From`.
downgrade_into! {
	v9::ActorData => v8::ActorData,
	v9::ActorCreateRequest => v8::ActorCreateRequest,
	v9::IndexInsertActorRequest => v8::IndexInsertActorRequest,
	v9::IndexDeleteActorRequest => v8::IndexDeleteActorRequest,
	v9::IndexListActorsRequest => v8::IndexListActorsRequest,
	v9::IndexListActorsResponse => v8::IndexListActorsResponse,
	v9::DestroyedActorIndexEntry => v8::DestroyedActorIndexEntry,
	v9::IndexReadDestroyedActorRequest => v8::IndexReadDestroyedActorRequest,
	v9::IndexReadDestroyedActorResponse => v8::IndexReadDestroyedActorResponse,
	v9::IndexListEnvoysRequest => v8::IndexListEnvoysRequest,
	v9::IndexListEnvoysResponse => v8::IndexListEnvoysResponse,
	v9::EpoxyActorByKeyEntry => v8::EpoxyActorByKeyEntry,
	v9::KvValue => v8::KvValue,
	v9::EnvoyData => v8::EnvoyData,
	v9::EnvoyUpsertRequest => v8::EnvoyUpsertRequest,
	v9::EnvoyUpsertResponse => v8::EnvoyUpsertResponse,
	v9::EnvoyReadResponse => v8::EnvoyReadResponse,
	v9::IndexInsertEnvoyRequest => v8::IndexInsertEnvoyRequest,
	v9::IndexUpsertActiveEnvoyRequest => v8::IndexUpsertActiveEnvoyRequest,
	v9::IndexUpsertActiveEnvoyResponse => v8::IndexUpsertActiveEnvoyResponse,
	v9::IndexDeleteActiveEnvoyRequest => v8::IndexDeleteActiveEnvoyRequest,
	v9::IndexPutEnvoyPoolRequest => v8::IndexPutEnvoyPoolRequest,
	v9::IndexListEnvoyPoolsResponse => v8::IndexListEnvoyPoolsResponse,
	v9::IndexListActiveEnvoysRequest => v8::IndexListActiveEnvoysRequest,
	v9::IndexListActiveEnvoysResponse => v8::IndexListActiveEnvoysResponse,
	v9::IndexListActiveEnvoyStatesRequest => v8::IndexListActiveEnvoyStatesRequest,
	v9::IndexListActiveEnvoyStatesResponse => v8::IndexListActiveEnvoyStatesResponse,
	v9::ActiveEnvoyIndexEntry => v8::ActiveEnvoyIndexEntry,
	v9::ActiveEnvoyState => v8::ActiveEnvoyState,
	v9::NamespaceRecord => v8::NamespaceRecord,
	v9::NamespaceCreateRequest => v8::NamespaceCreateRequest,
	v9::NamespaceCreateResponse => v8::NamespaceCreateResponse,
	v9::NamespaceReadRequest => v8::NamespaceReadRequest,
	v9::NamespaceReadResponse => v8::NamespaceReadResponse,
	v9::NamespaceListRequest => v8::NamespaceListRequest,
	v9::NamespaceListResponse => v8::NamespaceListResponse,
	v9::PoolLease => v8::PoolLease,
	v9::PoolListRequest => v8::PoolListRequest,
	v9::MigrateFromV2Begin => v8::MigrateFromV2Begin,
	v9::LegacyActorAlarmReadResponse => v8::LegacyActorAlarmReadResponse,
	v9::IndexLostActorCursor => v8::IndexLostActorCursor,
	v9::IndexInsertLostActorRequest => v8::IndexInsertLostActorRequest,
	v9::IndexDeleteLostActorRequest => v8::IndexDeleteLostActorRequest,
	v9::IndexListLostActorsRequest => v8::IndexListLostActorsRequest,
	v9::IndexListLostActorsResponse => v8::IndexListLostActorsResponse,
}
