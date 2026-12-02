//! Upgrades from version 7 to version 8 of the actor family. Version 8 tracks a fired alarm's
//! pending ack, the hosting envoy's protocol version and the actor's failed start streak, keeps
//! the alarm's deadline on its timer, and adds the timers and envoy events that drive them. A
//! version 7 state recorded none of that, so it upgrades with no pending ack, protocol version
//! zero, an empty streak and no lost mark; a version 7 alarm timer upgrades without a deadline,
//! and a version 7 `Running` report with protocol version zero, which sends no acks. Version 8
//! also tracks whether the envoy acknowledged a starting or stopping epoch's command; a version 7
//! phase upgrades as `Sent`, since version 7 never handled the ack. Version 8 names the stop's
//! resend timer `StopResendTimeout` and its deadline `StopTimeout`, which version 7 named
//! `StopTimeout` and `StopThresholdTimeout`. Types that are the same at both versions upgrade
//! through the generated `From`.
use crate::generated::{pegboard_actor_v7 as v7, pegboard_actor_v8 as v8};

impl From<v7::ActorState> for v8::ActorState {
	fn from(value: v7::ActorState) -> Self {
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
			pending_ack: None,
			envoy_protocol_version: 0,
			failed_start_count: 0,
			last_failed_start_unix_ms: None,
			lost_unix_ms: None,
		}
	}
}

impl From<v7::ActorPhase> for v8::ActorPhase {
	fn from(value: v7::ActorPhase) -> Self {
		match value {
			v7::ActorPhase::Initializing(v) => Self::Initializing(v.into()),
			v7::ActorPhase::Starting(v) => Self::Starting(v8::Starting {
				allocation: v.allocation.into(),
				delivery: v8::CommandDelivery::Sent,
			}),
			v7::ActorPhase::Running(v) => Self::Running(v.into()),
			v7::ActorPhase::Stopping(v) => Self::Stopping(v8::Stopping {
				allocation: v.allocation.into(),
				delivery: v8::CommandDelivery::Sent,
			}),
			v7::ActorPhase::Sleeping(v) => Self::Sleeping(v.into()),
			v7::ActorPhase::Destroying(v) => Self::Destroying(v.into()),
			v7::ActorPhase::Destroyed => Self::Destroyed,
			v7::ActorPhase::MigratingFromV2(v) => Self::MigratingFromV2(v.into()),
			v7::ActorPhase::DelegatedToV2 => Self::DelegatedToV2,
		}
	}
}

impl From<v7::ActorTimer> for v8::ActorTimer {
	fn from(value: v7::ActorTimer) -> Self {
		match value {
			v7::ActorTimer::ReserveEpoxyTimeout(v) => Self::ReserveEpoxyTimeout(v.into()),
			v7::ActorTimer::WriteIndexTimeout(v) => Self::WriteIndexTimeout(v.into()),
			v7::ActorTimer::DestroyTimeout(v) => Self::DestroyTimeout(v.into()),
			v7::ActorTimer::StartTimeout(v) => Self::StartTimeout(v.into()),
			v7::ActorTimer::AlarmTimeout => Self::AlarmTimeout(v8::AlarmTimeout {
				alarm_unix_ms: None,
			}),
			v7::ActorTimer::StopTimeout(v) => {
				Self::StopResendTimeout(v8::StopResendTimeout { epoch: v.epoch })
			}
			v7::ActorTimer::EnvoyCheckTimeout(v) => Self::EnvoyCheckTimeout(v.into()),
			v7::ActorTimer::StopThresholdTimeout(v) => Self::StopTimeout(v8::StopTimeout {
				epoch: v.epoch,
				stop_unix_ms: v.stop_unix_ms,
			}),
			v7::ActorTimer::AllocationRetry(v) => Self::AllocationRetry(v.into()),
			v7::ActorTimer::ForkDatabaseTimeout(v) => Self::ForkDatabaseTimeout(v.into()),
			v7::ActorTimer::ForkDatabaseRetry(v) => Self::ForkDatabaseRetry(v.into()),
			v7::ActorTimer::LegacyMovingTimeout(v) => Self::LegacyMovingTimeout(v.into()),
		}
	}
}

impl From<v7::ToEnvoyEventKind> for v8::ToEnvoyEventKind {
	fn from(value: v7::ToEnvoyEventKind) -> Self {
		match value {
			v7::ToEnvoyEventKind::ToEnvoyEventKindRunning => {
				Self::ToEnvoyEventKindRunning(v8::ToEnvoyEventKindRunning {
					envoy_protocol_version: 0,
				})
			}
			v7::ToEnvoyEventKind::ToEnvoyEventKindStopped(v) => {
				Self::ToEnvoyEventKindStopped(v.into())
			}
			v7::ToEnvoyEventKind::ToEnvoyEventKindSleepIntent => Self::ToEnvoyEventKindSleepIntent,
			v7::ToEnvoyEventKind::ToEnvoyEventKindStopIntent => Self::ToEnvoyEventKindStopIntent,
			v7::ToEnvoyEventKind::ToEnvoyEventKindSetAlarm(v) => {
				Self::ToEnvoyEventKindSetAlarm(v.into())
			}
		}
	}
}

impl From<v7::ToEnvoyEvent> for v8::ToEnvoyEvent {
	fn from(value: v7::ToEnvoyEvent) -> Self {
		Self {
			epoch: value.epoch,
			kind: value.kind.into(),
		}
	}
}

impl From<v7::ActorEvent> for v8::ActorEvent {
	fn from(value: v7::ActorEvent) -> Self {
		match value {
			v7::ActorEvent::ReserveEpoxyState(v) => Self::ReserveEpoxyState(v.into()),
			v7::ActorEvent::WriteIndexState(v) => Self::WriteIndexState(v.into()),
			v7::ActorEvent::StartFailed(v) => Self::StartFailed(v.into()),
			v7::ActorEvent::Sleep => Self::Sleep,
			v7::ActorEvent::TryStart(v) => Self::TryStart(v.into()),
			v7::ActorEvent::Create(v) => Self::Create(v.into()),
			v7::ActorEvent::Reallocate(v) => Self::Reallocate(v.into()),
			v7::ActorEvent::UpdateRoute(v) => Self::UpdateRoute(v.into()),
			v7::ActorEvent::Destroy => Self::Destroy,
			v7::ActorEvent::DestroyState(v) => Self::DestroyState(v.into()),
			v7::ActorEvent::ToEnvoyEvent(v) => Self::ToEnvoyEvent(v.into()),
			v7::ActorEvent::EnvoyGone(v) => Self::EnvoyGone(v.into()),
			v7::ActorEvent::MigrateFromV2(v) => Self::MigrateFromV2(v.into()),
			v7::ActorEvent::ForkDatabaseState(v) => Self::ForkDatabaseState(v.into()),
			v7::ActorEvent::ForkDatabaseRefused(v) => Self::ForkDatabaseRefused(v.into()),
			v7::ActorEvent::LegacyMoveConfirm(v) => Self::LegacyMoveConfirm(v.into()),
			v7::ActorEvent::LegacyMarkMoving(v) => Self::LegacyMarkMoving(v.into()),
			v7::ActorEvent::LegacyClearMoving(v) => Self::LegacyClearMoving(v.into()),
			v7::ActorEvent::LegacyMoveDestroy(v) => Self::LegacyMoveDestroy(v.into()),
			v7::ActorEvent::LegacyMoveAbandon(v) => Self::LegacyMoveAbandon(v.into()),
		}
	}
}

impl From<v7::ActorMigrateFromV2BeginResponse> for v8::ActorMigrateFromV2BeginResponse {
	fn from(value: v7::ActorMigrateFromV2BeginResponse) -> Self {
		Self {
			phase: value.phase.into(),
			create_unix_ms: value.create_unix_ms,
			legacy_namespace: value.legacy_namespace,
		}
	}
}

impl From<v7::ActorReadResponse> for v8::ActorReadResponse {
	fn from(value: v7::ActorReadResponse) -> Self {
		Self {
			data: value.data.map(Into::into),
			phase: value.phase.map(Into::into),
			epoch: value.epoch,
			database_origin: value.database_origin.map(Into::into),
			command_index: value.command_index,
			legacy_move: value.legacy_move.map(Into::into),
			legacy_write_index_phase: value.legacy_write_index_phase.map(Into::into),
			lost_unix_ms: None,
		}
	}
}
