//! Upgrades from version 8 to version 9 of the actor family. Version 9 adds the `PendingScaleUp`
//! phase, the scale-up timer and response event, the `TryStartNoNodes` outcome, the no-nodes
//! start notice, and the pool's scale-up endpoint. A version 8 pool configuration has no scale-up
//! endpoint. Types that are the same at both versions upgrade through the generated `From`.
use crate::generated::{pegboard_actor_v8 as v8, pegboard_actor_v9 as v9};

impl From<v8::ActorState> for v9::ActorState {
	fn from(value: v8::ActorState) -> Self {
		Self {
			phase: value.phase.into(),
			epoch: value.epoch,
			create_unix_ms: value.create_unix_ms,
			storage_origin: value.storage_origin.into(),
			command_index: value.command_index,
			index_bucket_count: value.index_bucket_count,
			pending_action: value.pending_action.into(),
			write_index: value.write_index.into(),
			start_waiters: value.start_waiters.into_iter().map(Into::into).collect(),
			fork_reset: value.fork_reset,
			database_origin: value.database_origin.into(),
			legacy_move: value.legacy_move.map(Into::into),
			legacy_namespace: value.legacy_namespace,
			pending_ack: value.pending_ack,
			envoy_protocol_version: value.envoy_protocol_version,
			failed_start_count: value.failed_start_count,
			last_failed_start_unix_ms: value.last_failed_start_unix_ms,
			lost_unix_ms: value.lost_unix_ms,
		}
	}
}

impl From<v8::ActorPhase> for v9::ActorPhase {
	fn from(value: v8::ActorPhase) -> Self {
		match value {
			v8::ActorPhase::Initializing(v) => Self::Initializing(v9::Initializing {
				reserve_epoxy: v.reserve_epoxy.into(),
				allocation: v.allocation.map(Into::into),
				fork_database: v.fork_database.map(Into::into),
				legacy_move: v.legacy_move.map(Into::into),
			}),
			v8::ActorPhase::Starting(v) => Self::Starting(v.into()),
			v8::ActorPhase::Running(v) => Self::Running(v.into()),
			v8::ActorPhase::Stopping(v) => Self::Stopping(v.into()),
			v8::ActorPhase::Sleeping(v) => Self::Sleeping(v9::Sleeping {
				wake_retries: v.wake_retries,
				sleep_unix_ms: v.sleep_unix_ms,
			}),
			v8::ActorPhase::Destroying(v) => Self::Destroying(v.into()),
			v8::ActorPhase::Destroyed => Self::Destroyed,
			v8::ActorPhase::MigratingFromV2(v) => Self::MigratingFromV2(v.into()),
			v8::ActorPhase::DelegatedToV2 => Self::DelegatedToV2,
		}
	}
}

impl From<v8::ActorReadResponse> for v9::ActorReadResponse {
	fn from(value: v8::ActorReadResponse) -> Self {
		Self {
			data: value.data.map(Into::into),
			phase: value.phase.map(Into::into),
			epoch: value.epoch,
			database_origin: value.database_origin.map(Into::into),
			command_index: value.command_index,
			legacy_move: value.legacy_move.map(Into::into),
			legacy_write_index_phase: value.legacy_write_index_phase.map(Into::into),
			lost_unix_ms: value.lost_unix_ms,
		}
	}
}

impl From<v8::ActorMigrateFromV2BeginResponse> for v9::ActorMigrateFromV2BeginResponse {
	fn from(value: v8::ActorMigrateFromV2BeginResponse) -> Self {
		Self {
			phase: value.phase.into(),
			create_unix_ms: value.create_unix_ms,
			legacy_namespace: value.legacy_namespace,
		}
	}
}

impl From<v8::ActorTimer> for v9::ActorTimer {
	fn from(value: v8::ActorTimer) -> Self {
		match value {
			v8::ActorTimer::ReserveEpoxyTimeout(v) => Self::ReserveEpoxyTimeout(v.into()),
			v8::ActorTimer::WriteIndexTimeout(v) => Self::WriteIndexTimeout(v.into()),
			v8::ActorTimer::DestroyTimeout(v) => Self::DestroyTimeout(v.into()),
			v8::ActorTimer::StartTimeout(v) => Self::StartTimeout(v.into()),
			v8::ActorTimer::AlarmTimeout(v) => Self::AlarmTimeout(v.into()),
			v8::ActorTimer::StopResendTimeout(v) => Self::StopResendTimeout(v.into()),
			v8::ActorTimer::EnvoyCheckTimeout(v) => Self::EnvoyCheckTimeout(v.into()),
			v8::ActorTimer::StopTimeout(v) => Self::StopTimeout(v.into()),
			v8::ActorTimer::AllocationRetry(v) => Self::AllocationRetry(v.into()),
			v8::ActorTimer::ForkDatabaseTimeout(v) => Self::ForkDatabaseTimeout(v.into()),
			v8::ActorTimer::ForkDatabaseRetry(v) => Self::ForkDatabaseRetry(v.into()),
			v8::ActorTimer::LegacyMovingTimeout(v) => Self::LegacyMovingTimeout(v.into()),
			v8::ActorTimer::AlarmAckTimeout(v) => Self::AlarmAckTimeout(v.into()),
			v8::ActorTimer::FailureRetry => Self::FailureRetry,
		}
	}
}

impl From<v8::ActorEvent> for v9::ActorEvent {
	fn from(value: v8::ActorEvent) -> Self {
		match value {
			v8::ActorEvent::ReserveEpoxyState(v) => Self::ReserveEpoxyState(v.into()),
			v8::ActorEvent::WriteIndexState(v) => Self::WriteIndexState(v.into()),
			v8::ActorEvent::StartFailed(v) => Self::StartFailed(v.into()),
			v8::ActorEvent::Sleep => Self::Sleep,
			v8::ActorEvent::TryStart(v) => Self::TryStart(v.into()),
			v8::ActorEvent::Create(v) => Self::Create(v.into()),
			v8::ActorEvent::Reallocate(v) => Self::Reallocate(v.into()),
			v8::ActorEvent::UpdateRoute(v) => Self::UpdateRoute(v.into()),
			v8::ActorEvent::Destroy => Self::Destroy,
			v8::ActorEvent::DestroyState(v) => Self::DestroyState(v.into()),
			v8::ActorEvent::ToEnvoyEvent(v) => Self::ToEnvoyEvent(v.into()),
			v8::ActorEvent::EnvoyGone(v) => Self::EnvoyGone(v.into()),
			v8::ActorEvent::MigrateFromV2(v) => Self::MigrateFromV2(v.into()),
			v8::ActorEvent::ForkDatabaseState(v) => Self::ForkDatabaseState(v.into()),
			v8::ActorEvent::ForkDatabaseRefused(v) => Self::ForkDatabaseRefused(v.into()),
			v8::ActorEvent::LegacyMoveConfirm(v) => Self::LegacyMoveConfirm(v.into()),
			v8::ActorEvent::LegacyMarkMoving(v) => Self::LegacyMarkMoving(v.into()),
			v8::ActorEvent::LegacyClearMoving(v) => Self::LegacyClearMoving(v.into()),
			v8::ActorEvent::LegacyMoveDestroy(v) => Self::LegacyMoveDestroy(v.into()),
			v8::ActorEvent::LegacyMoveAbandon(v) => Self::LegacyMoveAbandon(v.into()),
		}
	}
}

impl From<v8::TryStartOutcome> for v9::TryStartOutcome {
	fn from(value: v8::TryStartOutcome) -> Self {
		match value {
			v8::TryStartOutcome::TryStartWaiting => Self::TryStartWaiting,
			v8::TryStartOutcome::TryStartStarting(v) => Self::TryStartStarting(v.into()),
			v8::TryStartOutcome::TryStartRunning(v) => Self::TryStartRunning(v.into()),
			v8::TryStartOutcome::TryStartDestroyed => Self::TryStartDestroyed,
			v8::TryStartOutcome::TryStartEpoxyAlreadyReserved(v) => {
				Self::TryStartEpoxyAlreadyReserved(v.into())
			}
			v8::TryStartOutcome::TryStartFull => Self::TryStartFull,
			v8::TryStartOutcome::TryStartMigratingFromV2 => Self::TryStartMigratingFromV2,
			v8::TryStartOutcome::TryStartDelegatedToV2 => Self::TryStartDelegatedToV2,
			v8::TryStartOutcome::TryStartLegacyMoving => Self::TryStartLegacyMoving,
		}
	}
}

impl From<v8::ActorCreateResponse> for v9::ActorCreateResponse {
	fn from(value: v8::ActorCreateResponse) -> Self {
		Self {
			outcome: value.outcome.into(),
		}
	}
}

impl From<v8::ActorEventResponse> for v9::ActorEventResponse {
	fn from(value: v8::ActorEventResponse) -> Self {
		Self {
			outcome: value.outcome.map(Into::into),
		}
	}
}

impl From<v8::ActorStartNoticeKind> for v9::ActorStartNoticeKind {
	fn from(value: v8::ActorStartNoticeKind) -> Self {
		match value {
			v8::ActorStartNoticeKind::ActorStartNoticeStarting(v) => {
				Self::ActorStartNoticeStarting(v.into())
			}
			v8::ActorStartNoticeKind::ActorStartNoticeRunning(v) => {
				Self::ActorStartNoticeRunning(v.into())
			}
			v8::ActorStartNoticeKind::ActorStartNoticeEpoxyAlreadyReserved(v) => {
				Self::ActorStartNoticeEpoxyAlreadyReserved(v.into())
			}
			v8::ActorStartNoticeKind::ActorStartNoticeDestroyed => Self::ActorStartNoticeDestroyed,
			v8::ActorStartNoticeKind::ActorStartNoticeMigratingFromV2 => {
				Self::ActorStartNoticeMigratingFromV2
			}
			v8::ActorStartNoticeKind::ActorStartNoticeDelegatedToV2 => {
				Self::ActorStartNoticeDelegatedToV2
			}
			v8::ActorStartNoticeKind::ActorStartNoticeForked => Self::ActorStartNoticeForked,
		}
	}
}

impl From<v8::ActorStartNotice> for v9::ActorStartNotice {
	fn from(value: v8::ActorStartNotice) -> Self {
		Self {
			actor_id: value.actor_id,
			kind: value.kind.into(),
		}
	}
}

impl From<v8::NodePoolConfig> for v9::NodePoolConfig {
	fn from(value: v8::NodePoolConfig) -> Self {
		Self {
			drain_on_version_upgrade: value.drain_on_version_upgrade,
			actor_eviction_delay: value.actor_eviction_delay,
			actor_eviction_period: value.actor_eviction_period,
			actor_eviction_rate: value.actor_eviction_rate,
			metadata: value.metadata,
			scale_up: None,
		}
	}
}

impl From<v8::PoolOperation> for v9::PoolOperation {
	fn from(value: v8::PoolOperation) -> Self {
		match value {
			v8::PoolOperation::PoolRead => Self::PoolRead,
			v8::PoolOperation::PoolPut(v) => Self::PoolPut(v.into()),
			v8::PoolOperation::PoolDelete => Self::PoolDelete,
			v8::PoolOperation::PoolConnect(v) => Self::PoolConnect(v.into()),
			v8::PoolOperation::PoolDisconnect(v) => Self::PoolDisconnect(v),
			v8::PoolOperation::PoolRenew(v) => Self::PoolRenew(v.into()),
		}
	}
}

impl From<v8::PoolRequest> for v9::PoolRequest {
	fn from(value: v8::PoolRequest) -> Self {
		Self {
			pool_name: value.pool_name,
			operation: value.operation.into(),
		}
	}
}

impl From<v8::PoolResponse> for v9::PoolResponse {
	fn from(value: v8::PoolResponse) -> Self {
		Self {
			status: value.status.into(),
			config: value.config.map(Into::into),
		}
	}
}

impl From<v8::PoolEntry> for v9::PoolEntry {
	fn from(value: v8::PoolEntry) -> Self {
		Self {
			name: value.name,
			config: value.config.into(),
		}
	}
}

impl From<v8::PoolListResponse> for v9::PoolListResponse {
	fn from(value: v8::PoolListResponse) -> Self {
		Self {
			pools: value.pools.into_iter().map(Into::into).collect(),
			cursor: value.cursor,
		}
	}
}
