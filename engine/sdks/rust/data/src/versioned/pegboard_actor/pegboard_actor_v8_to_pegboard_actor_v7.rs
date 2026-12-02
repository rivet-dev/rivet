//! Downgrades from version 8 to version 7 of the actor family. Version 7 has no pending alarm
//! ack, no envoy protocol version, no failed start streak and no lost mark, so a downgraded
//! state drops all five; its alarm timer carries no deadline and its `Running` report no
//! protocol version, so those are dropped too. A version 7 writer during a rolling deploy
//! therefore loses the ack tracking and the retry streak, which only changes how a stranded
//! alarm is retried and never loses data. The alarm ack deadline and failure retry timers and
//! the ack and progress envoy events have no version 7 form and are refused; the state machine
//! only arms or sends them once the fleet writes version 8. A starting or stopping phase drops
//! whether the envoy acknowledged its command; pegboard-envoy sends command acks only once the
//! fleet reads version 8, so below it the phase is always `Sent` and nothing is lost. The command
//! ack event has no version 7 form and is refused. Version 8's `StopResendTimeout` and
//! `StopTimeout` downgrade to version 7's `StopTimeout` and `StopThresholdTimeout`. Types that
//! are the same at both versions downgrade through the generated `From`.
use crate::{
	generated::{pegboard_actor_v7 as v7, pegboard_actor_v8 as v8},
	versioned::{Downgrade, depot_fs_v2::downgrade_into},
};
use anyhow::{Result, bail};

impl Downgrade for v8::ActorState {
	type Older = v7::ActorState;

	fn downgrade(self) -> Result<Self::Older> {
		Ok(v7::ActorState {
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
		})
	}
}

impl From<v8::ActorPhase> for v7::ActorPhase {
	fn from(value: v8::ActorPhase) -> Self {
		match value {
			v8::ActorPhase::Initializing(v) => Self::Initializing(v.into()),
			v8::ActorPhase::Starting(v) => Self::Starting(v7::Starting {
				allocation: v.allocation.into(),
			}),
			v8::ActorPhase::Running(v) => Self::Running(v.into()),
			v8::ActorPhase::Stopping(v) => Self::Stopping(v7::Stopping {
				allocation: v.allocation.into(),
			}),
			v8::ActorPhase::Sleeping(v) => Self::Sleeping(v.into()),
			v8::ActorPhase::Destroying(v) => Self::Destroying(v.into()),
			v8::ActorPhase::Destroyed => Self::Destroyed,
			v8::ActorPhase::MigratingFromV2(v) => Self::MigratingFromV2(v.into()),
			v8::ActorPhase::DelegatedToV2 => Self::DelegatedToV2,
		}
	}
}

impl Downgrade for v8::ActorTimer {
	type Older = v7::ActorTimer;

	fn downgrade(self) -> Result<Self::Older> {
		Ok(match self {
			v8::ActorTimer::ReserveEpoxyTimeout(v) => v7::ActorTimer::ReserveEpoxyTimeout(v.into()),
			v8::ActorTimer::WriteIndexTimeout(v) => v7::ActorTimer::WriteIndexTimeout(v.into()),
			v8::ActorTimer::DestroyTimeout(v) => v7::ActorTimer::DestroyTimeout(v.into()),
			v8::ActorTimer::StartTimeout(v) => v7::ActorTimer::StartTimeout(v.into()),
			v8::ActorTimer::AlarmTimeout(_) => v7::ActorTimer::AlarmTimeout,
			v8::ActorTimer::StopResendTimeout(v) => {
				v7::ActorTimer::StopTimeout(v7::StopTimeout { epoch: v.epoch })
			}
			v8::ActorTimer::EnvoyCheckTimeout(v) => v7::ActorTimer::EnvoyCheckTimeout(v.into()),
			v8::ActorTimer::StopTimeout(v) => {
				v7::ActorTimer::StopThresholdTimeout(v7::StopThresholdTimeout {
					epoch: v.epoch,
					stop_unix_ms: v.stop_unix_ms,
				})
			}
			v8::ActorTimer::AllocationRetry(v) => v7::ActorTimer::AllocationRetry(v.into()),
			v8::ActorTimer::ForkDatabaseTimeout(v) => v7::ActorTimer::ForkDatabaseTimeout(v.into()),
			v8::ActorTimer::ForkDatabaseRetry(v) => v7::ActorTimer::ForkDatabaseRetry(v.into()),
			v8::ActorTimer::LegacyMovingTimeout(v) => v7::ActorTimer::LegacyMovingTimeout(v.into()),
			v8::ActorTimer::AlarmAckTimeout(_) => {
				bail!("version 7 cannot carry an alarm ack timeout timer")
			}
			v8::ActorTimer::FailureRetry => bail!("version 7 cannot carry a failure retry timer"),
		})
	}
}

impl Downgrade for v8::ToEnvoyEventKind {
	type Older = v7::ToEnvoyEventKind;

	fn downgrade(self) -> Result<Self::Older> {
		Ok(match self {
			v8::ToEnvoyEventKind::ToEnvoyEventKindRunning(_) => {
				v7::ToEnvoyEventKind::ToEnvoyEventKindRunning
			}
			v8::ToEnvoyEventKind::ToEnvoyEventKindStopped(v) => {
				v7::ToEnvoyEventKind::ToEnvoyEventKindStopped(v.into())
			}
			v8::ToEnvoyEventKind::ToEnvoyEventKindSleepIntent => {
				v7::ToEnvoyEventKind::ToEnvoyEventKindSleepIntent
			}
			v8::ToEnvoyEventKind::ToEnvoyEventKindStopIntent => {
				v7::ToEnvoyEventKind::ToEnvoyEventKindStopIntent
			}
			v8::ToEnvoyEventKind::ToEnvoyEventKindSetAlarm(v) => {
				v7::ToEnvoyEventKind::ToEnvoyEventKindSetAlarm(v.into())
			}
			v8::ToEnvoyEventKind::ToEnvoyEventKindAckAlarm(_) => {
				bail!("version 7 cannot carry an alarm ack event")
			}
			v8::ToEnvoyEventKind::ToEnvoyEventKindAlarmProgress => {
				bail!("version 7 cannot carry an alarm progress event")
			}
			v8::ToEnvoyEventKind::ToEnvoyEventKindCommandAck(_) => {
				bail!("version 7 cannot carry a command ack event")
			}
		})
	}
}

impl Downgrade for v8::ToEnvoyEvent {
	type Older = v7::ToEnvoyEvent;

	fn downgrade(self) -> Result<Self::Older> {
		Ok(v7::ToEnvoyEvent {
			epoch: self.epoch,
			kind: self.kind.downgrade()?,
		})
	}
}

impl Downgrade for v8::ActorEvent {
	type Older = v7::ActorEvent;

	fn downgrade(self) -> Result<Self::Older> {
		Ok(match self {
			v8::ActorEvent::ReserveEpoxyState(v) => v7::ActorEvent::ReserveEpoxyState(v.into()),
			v8::ActorEvent::WriteIndexState(v) => v7::ActorEvent::WriteIndexState(v.into()),
			v8::ActorEvent::StartFailed(v) => v7::ActorEvent::StartFailed(v.into()),
			v8::ActorEvent::Sleep => v7::ActorEvent::Sleep,
			v8::ActorEvent::TryStart(v) => v7::ActorEvent::TryStart(v.into()),
			v8::ActorEvent::Create(v) => v7::ActorEvent::Create(v.into()),
			v8::ActorEvent::Reallocate(v) => v7::ActorEvent::Reallocate(v.into()),
			v8::ActorEvent::UpdateRoute(v) => v7::ActorEvent::UpdateRoute(v.into()),
			v8::ActorEvent::Destroy => v7::ActorEvent::Destroy,
			v8::ActorEvent::DestroyState(v) => v7::ActorEvent::DestroyState(v.into()),
			v8::ActorEvent::ToEnvoyEvent(v) => v7::ActorEvent::ToEnvoyEvent(v.downgrade()?),
			v8::ActorEvent::EnvoyGone(v) => v7::ActorEvent::EnvoyGone(v.into()),
			v8::ActorEvent::MigrateFromV2(v) => v7::ActorEvent::MigrateFromV2(v.into()),
			v8::ActorEvent::ForkDatabaseState(v) => v7::ActorEvent::ForkDatabaseState(v.into()),
			v8::ActorEvent::ForkDatabaseRefused(v) => v7::ActorEvent::ForkDatabaseRefused(v.into()),
			v8::ActorEvent::LegacyMoveConfirm(v) => v7::ActorEvent::LegacyMoveConfirm(v.into()),
			v8::ActorEvent::LegacyMarkMoving(v) => v7::ActorEvent::LegacyMarkMoving(v.into()),
			v8::ActorEvent::LegacyClearMoving(v) => v7::ActorEvent::LegacyClearMoving(v.into()),
			v8::ActorEvent::LegacyMoveDestroy(v) => v7::ActorEvent::LegacyMoveDestroy(v.into()),
			v8::ActorEvent::LegacyMoveAbandon(v) => v7::ActorEvent::LegacyMoveAbandon(v.into()),
		})
	}
}

impl Downgrade for v8::ActorMigrateFromV2BeginResponse {
	type Older = v7::ActorMigrateFromV2BeginResponse;

	fn downgrade(self) -> Result<Self::Older> {
		Ok(v7::ActorMigrateFromV2BeginResponse {
			phase: self.phase.into(),
			create_unix_ms: self.create_unix_ms,
			legacy_namespace: self.legacy_namespace,
		})
	}
}

impl Downgrade for v8::ActorReadResponse {
	type Older = v7::ActorReadResponse;

	fn downgrade(self) -> Result<Self::Older> {
		Ok(v7::ActorReadResponse {
			data: self.data.map(Into::into),
			phase: self.phase.map(Into::into),
			epoch: self.epoch,
			database_origin: self.database_origin.map(Into::into),
			command_index: self.command_index,
			legacy_move: self.legacy_move.map(Into::into),
			legacy_write_index_phase: self.legacy_write_index_phase.map(Into::into),
		})
	}
}

// Everything else is the same at both versions and downgrades through the generated `From`.
downgrade_into! {
	v8::ActorData => v7::ActorData,
	v8::ActorCreateRequest => v7::ActorCreateRequest,
	v8::ActorCreateResponse => v7::ActorCreateResponse,
	v8::ActorStartNotice => v7::ActorStartNotice,
	v8::ActorEventResponse => v7::ActorEventResponse,
	v8::IndexInsertActorRequest => v7::IndexInsertActorRequest,
	v8::IndexDeleteActorRequest => v7::IndexDeleteActorRequest,
	v8::IndexListActorsRequest => v7::IndexListActorsRequest,
	v8::IndexListActorsResponse => v7::IndexListActorsResponse,
	v8::DestroyedActorIndexEntry => v7::DestroyedActorIndexEntry,
	v8::IndexReadDestroyedActorRequest => v7::IndexReadDestroyedActorRequest,
	v8::IndexReadDestroyedActorResponse => v7::IndexReadDestroyedActorResponse,
	v8::IndexListEnvoysRequest => v7::IndexListEnvoysRequest,
	v8::IndexListEnvoysResponse => v7::IndexListEnvoysResponse,
	v8::EpoxyActorByKeyEntry => v7::EpoxyActorByKeyEntry,
	v8::KvValue => v7::KvValue,
	v8::EnvoyData => v7::EnvoyData,
	v8::EnvoyUpsertRequest => v7::EnvoyUpsertRequest,
	v8::EnvoyUpsertResponse => v7::EnvoyUpsertResponse,
	v8::EnvoyReadResponse => v7::EnvoyReadResponse,
	v8::IndexInsertEnvoyRequest => v7::IndexInsertEnvoyRequest,
	v8::IndexUpsertActiveEnvoyRequest => v7::IndexUpsertActiveEnvoyRequest,
	v8::IndexUpsertActiveEnvoyResponse => v7::IndexUpsertActiveEnvoyResponse,
	v8::IndexDeleteActiveEnvoyRequest => v7::IndexDeleteActiveEnvoyRequest,
	v8::IndexPutEnvoyPoolRequest => v7::IndexPutEnvoyPoolRequest,
	v8::IndexListEnvoyPoolsResponse => v7::IndexListEnvoyPoolsResponse,
	v8::IndexListActiveEnvoysRequest => v7::IndexListActiveEnvoysRequest,
	v8::IndexListActiveEnvoysResponse => v7::IndexListActiveEnvoysResponse,
	v8::IndexListActiveEnvoyStatesRequest => v7::IndexListActiveEnvoyStatesRequest,
	v8::IndexListActiveEnvoyStatesResponse => v7::IndexListActiveEnvoyStatesResponse,
	v8::ActiveEnvoyIndexEntry => v7::ActiveEnvoyIndexEntry,
	v8::ActiveEnvoyState => v7::ActiveEnvoyState,
	v8::NamespaceRecord => v7::NamespaceRecord,
	v8::NamespaceCreateRequest => v7::NamespaceCreateRequest,
	v8::NamespaceCreateResponse => v7::NamespaceCreateResponse,
	v8::NamespaceReadRequest => v7::NamespaceReadRequest,
	v8::NamespaceReadResponse => v7::NamespaceReadResponse,
	v8::NamespaceListRequest => v7::NamespaceListRequest,
	v8::NamespaceListResponse => v7::NamespaceListResponse,
	v8::NodePoolConfig => v7::NodePoolConfig,
	v8::PoolRequest => v7::PoolRequest,
	v8::PoolResponse => v7::PoolResponse,
	v8::PoolLease => v7::PoolLease,
	v8::PoolListRequest => v7::PoolListRequest,
	v8::PoolListResponse => v7::PoolListResponse,
	v8::MigrateFromV2Begin => v7::MigrateFromV2Begin,
	v8::LegacyActorAlarmReadResponse => v7::LegacyActorAlarmReadResponse,
}
