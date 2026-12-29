use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use croner::Cron;
use futures::future::BoxFuture;
#[cfg(feature = "wasm-runtime")]
use futures::future::{AbortHandle, Abortable};
use rivet_envoy_client::handle::EnvoyHandle;
use rivet_error::RivetError;
use serde::{Deserialize, Serialize};
use tokio::runtime::Handle;
use tokio::sync::oneshot;
use tracing::Instrument;
use uuid::Uuid;

use crate::actor::context::ActorContext;
use crate::actor::internal_storage::queries::*;
use crate::actor::internal_storage::{
	optional_owned_text_param, read_trace_context, trace_context_params,
};
use crate::error::{ScheduleRuntimeError, client_error_message, client_error_metadata};
use crate::sqlite::{BindParam, ColumnValue, SqliteBatchStatement};
use crate::telemetry::{ActorInvocationTelemetry, IncomingTraceContext};
use crate::time::{SystemTime, UNIX_EPOCH, sleep};

const CRON_ID_PREFIX: &str = "cron:";
const HISTORY_RUNNING: i64 = 0;
const HISTORY_OK: i64 = 1;
const HISTORY_ERROR: i64 = 2;
const HISTORY_SKIPPED: i64 = 3;
pub const DEFAULT_MAX_HISTORY: i64 = 100;
pub const MAX_HISTORY: i64 = 1_000;
pub const MAX_ACTOR_HISTORY: i64 = 10_000;
pub const MIN_INTERVAL_MS: i64 = 5_000;
const DEFAULT_HISTORY_LIMIT: i64 = 20;
const CLAIM_ONE_SHOT_BATCH_SIZE: usize = 128;
pub(crate) const GLOBAL_HISTORY_PRUNE_INTERVAL: usize = 100;
pub(crate) const GLOBAL_HISTORY_RETAINED_ROWS: i64 =
	MAX_ACTOR_HISTORY - GLOBAL_HISTORY_PRUNE_INTERVAL as i64;

fn min_deadline(left: Option<i64>, right: Option<i64>) -> Option<i64> {
	match (left, right) {
		(Some(left), Some(right)) => Some(left.min(right)),
		(Some(value), None) | (None, Some(value)) => Some(value),
		(None, None) => None,
	}
}

pub(super) type InternalKeepAwakeCallback =
	Arc<dyn Fn(BoxFuture<'static, Result<()>>) -> BoxFuture<'static, Result<()>> + Send + Sync>;
pub(super) type LocalAlarmCallback = Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;

/// Tracks alarm pushes and engine acknowledgements for one actor generation.
///
/// `last_pushed` records the most recent alarm enqueued to the envoy in this generation;
/// `last_acked` records the most recent alarm durably acknowledged by the engine via
/// `ToEnvoyAckEvents`. Confirmed schedule mutations may skip an engine round trip only
/// when the latest push was already acknowledged with the same timestamp (or when
/// clearing with nothing ever pushed in this generation).
#[derive(Debug, Default)]
pub(crate) struct AlarmSyncState {
	next_seq: u64,
	generation_floor: u64,
	last_pushed: Option<(u64, Option<i64>)>,
	last_acked: Option<(u64, Option<i64>)>,
}

impl AlarmSyncState {
	pub(crate) fn last_pushed_alarm(&self) -> Option<i64> {
		self.last_pushed.and_then(|(_, alarm_ts)| alarm_ts)
	}

	pub(crate) fn reset_for_generation(&mut self) {
		self.next_seq = self.next_seq.saturating_add(1);
		self.generation_floor = self.next_seq;
		self.last_pushed = None;
		self.last_acked = None;
	}

	pub(crate) fn matches_last_pushed(&self, next_alarm: Option<i64>) -> bool {
		self.last_pushed_alarm() == next_alarm
	}

	/// Whether the engine is already proven to hold `next_alarm` for this generation
	/// without any intervening unacknowledged push.
	pub(crate) fn is_confirmed(&self, next_alarm: Option<i64>) -> bool {
		match (self.last_pushed, self.last_acked) {
			// Nothing has ever been pushed in this generation. Skipping an unchanged clear
			// is safe (at worst an earlier generation's stale one-shot wakes once with
			// nothing due), whereas any `Some(ts)` must be pushed and acknowledged.
			(None, _) => next_alarm.is_none(),
			(Some((pushed_seq, pushed_ts)), Some((acked_seq, acked_ts))) => {
				pushed_seq == acked_seq && pushed_ts == next_alarm && acked_ts == next_alarm
			}
			(Some(_), None) => false,
		}
	}

	pub(crate) fn record_push(&mut self, alarm_ts: Option<i64>) -> u64 {
		let seq = self.next_seq;
		self.next_seq = self.next_seq.saturating_add(1);
		self.last_pushed = Some((seq, alarm_ts));
		seq
	}

	pub(crate) fn record_ack(&mut self, seq: u64, alarm_ts: Option<i64>) {
		if seq < self.generation_floor {
			return;
		}
		let should_advance = match self.last_acked {
			Some((acked_seq, _)) => seq >= acked_seq,
			None => true,
		};
		if should_advance
			&& self
				.last_pushed
				.is_some_and(|(pushed_seq, _)| seq <= pushed_seq)
		{
			self.last_acked = Some((seq, alarm_ts));
		}
	}
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ScheduleKind {
	At,
	Cron,
	Every,
}

impl ScheduleKind {
	pub fn as_str(self) -> &'static str {
		match self {
			Self::At => "at",
			Self::Cron => "cron",
			Self::Every => "every",
		}
	}

	fn as_i64(self) -> i64 {
		match self {
			Self::At => 0,
			Self::Cron => 1,
			Self::Every => 2,
		}
	}

	fn parse(value: i64, schedule_id: &str) -> Result<Self> {
		match value {
			0 => Ok(Self::At),
			1 => Ok(Self::Cron),
			2 => Ok(Self::Every),
			other => Err(ScheduleRuntimeError::InvalidScheduleRow {
				schedule_id: schedule_id.to_owned(),
				reason: format!("unknown kind {other}"),
			}
			.build()),
		}
	}
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledEventInfo {
	pub id: String,
	pub action: String,
	pub args: Vec<u8>,
	pub run_at: i64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CronJobInfo {
	pub name: String,
	pub kind: ScheduleKind,
	pub action: String,
	pub args: Vec<u8>,
	pub next_run_at: i64,
	pub last_run_at: Option<i64>,
	pub expression: Option<String>,
	pub timezone: Option<String>,
	pub interval_ms: Option<i64>,
	pub max_history: i64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledFireInfo {
	pub kind: ScheduleKind,
	pub id: String,
	pub name: Option<String>,
	pub scheduled_at: i64,
	pub fired_at: i64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ScheduleErrorInfo {
	pub group: String,
	pub code: String,
	pub message: String,
	pub metadata: Option<serde_json::Value>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CronFire {
	pub action: String,
	pub scheduled_at: i64,
	pub fired_at: i64,
	pub finished_at: Option<i64>,
	pub result: String,
	pub error: Option<ScheduleErrorInfo>,
}

pub(crate) struct DueScheduleDispatch {
	pub event_id: String,
	pub action: String,
	pub args: Vec<u8>,
	pub fire: ScheduledFireInfo,
	pub history_id: Option<i64>,
	pub trace_context: IncomingTraceContext,
}

/// One claim of the due schedule entries. Every entry due at or before `now_ms` was claimed
/// in one commit before any of its actions run, so the engine's fired alarm is acknowledged
/// through `now_ms` once every dispatch finished.
pub(crate) struct DueSchedulePass {
	/// The scan time the claim used, or `None` when alarm dispatch is suspended and nothing
	/// was scanned, in which case the pass must not be acknowledged.
	pub now_ms: Option<i64>,
	pub dispatches: Vec<DueScheduleDispatch>,
}

/// Alarm ack deadline assumed while no engine has advertised one: before the envoy's init
/// packet arrives, when no envoy is configured, as in the local runtime, or if an engine ever
/// advertises a deadline that is not positive. It matches the engine's default.
const DEFAULT_ALARM_ACK_TIMEOUT_MS: i64 = 300_000;

/// Smallest margin a scheduled action's timeout keeps below the engine's alarm ack deadline,
/// so a timed-out action is recorded and acknowledged before the engine gives up on the alarm.
const MIN_SCHEDULED_ACTION_TIMEOUT_MARGIN_MS: i64 = 5_000;

#[derive(Clone, Debug)]
struct StoredSchedule {
	event_id: String,
	trigger_at: i64,
	action: String,
	args: Vec<u8>,
	kind: ScheduleKind,
	cron_expression: Option<String>,
	timezone: Option<String>,
	interval_ms: Option<i64>,
	last_started_at: Option<i64>,
	max_history: i64,
}

impl ActorContext {
	pub(crate) fn schedule_now_timestamp_ms(&self) -> i64 {
		system_now_timestamp_ms()
	}

	/// Trace context of the invocation defining this schedule, empty when the
	/// caller is not inside a traced invocation.
	fn schedule_trace_context(&self) -> IncomingTraceContext {
		self.invocation_telemetry()
			.map(ActorInvocationTelemetry::incoming_trace_context)
			.unwrap_or_default()
	}

	pub async fn after(
		&self,
		duration: Duration,
		action_name: &str,
		args: &[u8],
	) -> Result<String> {
		let duration_ms = i64::try_from(duration.as_millis()).unwrap_or(i64::MAX);
		let timestamp_ms = self.schedule_now_timestamp_ms().saturating_add(duration_ms);
		self.at(timestamp_ms, action_name, args).await
	}

	pub async fn at(&self, timestamp_ms: i64, action_name: &str, args: &[u8]) -> Result<String> {
		let trace_context = self.schedule_trace_context();
		let _mutation = self.0.schedule_mutation_lock.lock().await;
		self.ensure_schedule_capacity(false).await?;
		let event_id = Uuid::new_v4().to_string();
		let mut schedule_params = vec![
			BindParam::Text(event_id.clone()),
			BindParam::Integer(timestamp_ms),
			BindParam::Text(action_name.to_owned()),
			args_param(args),
			BindParam::Integer(ScheduleKind::At.as_i64()),
			BindParam::Null,
			BindParam::Null,
			BindParam::Null,
			BindParam::Null,
			BindParam::Integer(0),
		];
		schedule_params.extend(trace_context_params(trace_context));
		self.sql()
			.execute(INSERT_SCHEDULE_EVENT_SQL, Some(schedule_params))
			.await
			.context("insert one-shot schedule")?;
		self.mark_schedule_dirty();
		self.record_schedules_updated();
		self.sync_alarm().await?;
		Ok(event_id)
	}

	pub async fn cancel_schedule(&self, event_id: &str) -> Result<bool> {
		let _mutation = self.0.schedule_mutation_lock.lock().await;
		let result = self
			.sql()
			.execute(
				CANCEL_SCHEDULE_SQL,
				Some(vec![
					BindParam::Text(event_id.to_owned()),
					BindParam::Integer(ScheduleKind::At.as_i64()),
				]),
			)
			.await
			.context("cancel one-shot schedule")?;
		let removed = result.changes > 0;
		if removed {
			self.mark_schedule_dirty();
			self.record_schedules_updated();
			self.sync_alarm().await?;
		}
		Ok(removed)
	}

	pub async fn get_scheduled_event(&self, event_id: &str) -> Result<Option<ScheduledEventInfo>> {
		let result = self
			.sql()
			.query(
				GET_SCHEDULED_EVENT_SQL,
				Some(vec![
					BindParam::Text(event_id.to_owned()),
					BindParam::Integer(ScheduleKind::At.as_i64()),
				]),
			)
			.await
			.context("get one-shot schedule")?;
		result
			.rows
			.first()
			.map(|row| read_stored_schedule(row))
			.transpose()
			.map(|row| {
				row.map(|event| ScheduledEventInfo {
					id: event.event_id,
					action: event.action,
					args: event.args,
					run_at: event.trigger_at,
				})
			})
	}

	pub async fn list_scheduled_events(&self) -> Result<Vec<ScheduledEventInfo>> {
		let result = self
			.sql()
			.query(
				LIST_SCHEDULED_EVENTS_SQL,
				Some(vec![BindParam::Integer(ScheduleKind::At.as_i64())]),
			)
			.await
			.context("list one-shot schedules")?;
		result
			.rows
			.iter()
			.map(|row| read_stored_schedule(row))
			.map(|event| {
				event.map(|event| ScheduledEventInfo {
					id: event.event_id,
					action: event.action,
					args: event.args,
					run_at: event.trigger_at,
				})
			})
			.collect()
	}

	pub async fn cron_set(
		&self,
		name: &str,
		expression: &str,
		timezone: Option<&str>,
		action_name: &str,
		args: &[u8],
		max_history: Option<i64>,
	) -> Result<()> {
		let trace_context = self.schedule_trace_context();
		validate_name(name)?;
		let timezone = timezone.unwrap_or("UTC");
		let timezone_parsed = parse_timezone(timezone)?;
		let cron = parse_cron(expression)?;
		let max_history = validate_max_history(max_history)?;
		let now_ms = self.schedule_now_timestamp_ms();
		let event_id = cron_event_id(name);
		let _mutation = self.0.schedule_mutation_lock.lock().await;
		let existing = self.load_schedule(&event_id).await?;
		self.ensure_schedule_capacity(existing.is_some()).await?;
		let cadence_unchanged = existing.as_ref().is_some_and(|existing| {
			existing.kind == ScheduleKind::Cron
				&& existing.cron_expression.as_deref() == Some(expression)
				&& existing.timezone.as_deref() == Some(timezone)
		});
		let trigger_at = if cadence_unchanged {
			existing.as_ref().expect("checked above").trigger_at
		} else {
			next_cron_timestamp_ms(&cron, timezone_parsed, now_ms)?
		};
		self.upsert_recurring(
			&event_id,
			trigger_at,
			action_name,
			args,
			ScheduleKind::Cron,
			Some(expression),
			Some(timezone),
			None,
			max_history,
			trace_context,
		)
		.await?;
		self.prune_schedule_history(&event_id, max_history).await?;
		self.mark_schedule_dirty();
		self.record_schedules_updated();
		self.sync_alarm().await
	}

	pub async fn cron_every(
		&self,
		name: &str,
		interval_ms: i64,
		action_name: &str,
		args: &[u8],
		max_history: Option<i64>,
	) -> Result<()> {
		let trace_context = self.schedule_trace_context();
		validate_name(name)?;
		if interval_ms < MIN_INTERVAL_MS {
			return Err(ScheduleRuntimeError::InvalidInterval {
				interval_ms,
				minimum_ms: MIN_INTERVAL_MS,
			}
			.build());
		}
		let max_history = validate_max_history(max_history)?;
		let event_id = cron_event_id(name);
		let now_ms = self.schedule_now_timestamp_ms();
		let _mutation = self.0.schedule_mutation_lock.lock().await;
		let existing = self.load_schedule(&event_id).await?;
		self.ensure_schedule_capacity(existing.is_some()).await?;
		let cadence_unchanged = existing.as_ref().is_some_and(|existing| {
			existing.kind == ScheduleKind::Every && existing.interval_ms == Some(interval_ms)
		});
		let trigger_at = if cadence_unchanged {
			existing.as_ref().expect("checked above").trigger_at
		} else {
			now_ms.saturating_add(interval_ms)
		};
		self.upsert_recurring(
			&event_id,
			trigger_at,
			action_name,
			args,
			ScheduleKind::Every,
			None,
			None,
			Some(interval_ms),
			max_history,
			trace_context,
		)
		.await?;
		self.prune_schedule_history(&event_id, max_history).await?;
		self.mark_schedule_dirty();
		self.record_schedules_updated();
		self.sync_alarm().await
	}

	#[allow(clippy::too_many_arguments)]
	async fn upsert_recurring(
		&self,
		event_id: &str,
		trigger_at: i64,
		action_name: &str,
		args: &[u8],
		kind: ScheduleKind,
		cron_expression: Option<&str>,
		timezone: Option<&str>,
		interval_ms: Option<i64>,
		max_history: i64,
		trace_context: IncomingTraceContext,
	) -> Result<()> {
		let mut params = vec![
			BindParam::Text(event_id.to_owned()),
			BindParam::Integer(trigger_at),
			BindParam::Text(action_name.to_owned()),
			args_param(args),
			BindParam::Integer(kind.as_i64()),
			optional_text_param(cron_expression),
			optional_text_param(timezone),
			optional_i64_param(interval_ms),
			BindParam::Null,
			BindParam::Integer(max_history),
		];
		params.extend(trace_context_params(trace_context));
		self.sql()
			.execute(UPSERT_RECURRING_SCHEDULE_SQL, Some(params))
			.await
			.context("upsert recurring schedule")?;
		Ok(())
	}

	pub async fn cron_delete(&self, name: &str) -> Result<bool> {
		validate_name(name)?;
		let _mutation = self.0.schedule_mutation_lock.lock().await;
		let event_id = cron_event_id(name);
		let results = self
			.sql()
			.execute_batch(vec![
				SqliteBatchStatement {
					sql: DELETE_CRON_HISTORY_SQL.to_owned(),
					params: Some(vec![
						BindParam::Text(event_id.clone()),
						BindParam::Text(event_id.clone()),
						BindParam::Integer(ScheduleKind::At.as_i64()),
					]),
				},
				SqliteBatchStatement {
					sql: DELETE_CRON_SQL.to_owned(),
					params: Some(vec![
						BindParam::Text(event_id),
						BindParam::Integer(ScheduleKind::At.as_i64()),
					]),
				},
			])
			.await
			.context("delete recurring schedule and history")?;
		let removed = results
			.get(1)
			.is_some_and(|event_result| event_result.changes > 0);
		if removed {
			self.mark_schedule_dirty();
			self.record_schedules_updated();
			self.sync_alarm().await?;
		}
		Ok(removed)
	}

	pub(crate) async fn cron_delete_if_action(&self, name: &str, action: &str) -> Result<bool> {
		validate_name(name)?;
		let _mutation = self.0.schedule_mutation_lock.lock().await;
		let result = self
			.sql()
			.execute(
				DELETE_CRON_IF_ACTION_SQL,
				Some(vec![
					BindParam::Text(cron_event_id(name)),
					BindParam::Integer(ScheduleKind::At.as_i64()),
					BindParam::Text(action.to_owned()),
				]),
			)
			.await
			.context("delete recurring schedule with matching action")?;
		let removed = result.changes > 0;
		if removed {
			self.mark_schedule_dirty();
			self.record_schedules_updated();
			self.sync_alarm().await?;
		}
		Ok(removed)
	}

	pub async fn cron_get(&self, name: &str) -> Result<Option<CronJobInfo>> {
		validate_name(name)?;
		self.load_schedule(&cron_event_id(name))
			.await?
			.map(stored_to_cron_info)
			.transpose()
	}

	pub async fn cron_list(&self) -> Result<Vec<CronJobInfo>> {
		let result = self
			.sql()
			.query(
				LIST_CRONS_SQL,
				Some(vec![BindParam::Integer(ScheduleKind::At.as_i64())]),
			)
			.await
			.context("list recurring schedules")?;
		result
			.rows
			.iter()
			.map(|row| read_stored_schedule(row))
			.map(|row| row.and_then(stored_to_cron_info))
			.collect()
	}

	pub async fn cron_history(&self, name: &str, limit: Option<i64>) -> Result<Vec<CronFire>> {
		validate_name(name)?;
		let limit = limit.unwrap_or(DEFAULT_HISTORY_LIMIT);
		if !(1..=MAX_HISTORY).contains(&limit) {
			return Err(ScheduleRuntimeError::InvalidMaxHistory {
				max_history: limit,
				maximum: MAX_HISTORY,
			}
			.build());
		}
		let result = self
			.sql()
			.query(
				CRON_HISTORY_SQL,
				Some(vec![
					BindParam::Text(cron_event_id(name)),
					BindParam::Integer(limit),
				]),
			)
			.await
			.context("read recurring schedule history")?;
		result.rows.iter().map(|row| read_cron_fire(row)).collect()
	}

	async fn load_schedule(&self, event_id: &str) -> Result<Option<StoredSchedule>> {
		let result = self
			.sql()
			.query(
				LOAD_SCHEDULE_SQL,
				Some(vec![BindParam::Text(event_id.to_owned())]),
			)
			.await
			.context("load schedule")?;
		result
			.rows
			.first()
			.map(|row| read_stored_schedule(row))
			.transpose()
	}

	async fn ensure_schedule_capacity(&self, replacing_existing: bool) -> Result<()> {
		if replacing_existing {
			return Ok(());
		}
		let result = self
			.sql()
			.query(COUNT_SCHEDULES_SQL, None)
			.await
			.context("count pending schedules")?;
		let count = result
			.rows
			.first()
			.map(|row| read_i64(row, 0, "schedule count"))
			.transpose()?
			.unwrap_or_default();
		if count >= i64::from(self.0.max_schedules) {
			return Err(ScheduleRuntimeError::MaxSchedulesExceeded {
				maximum: self.0.max_schedules,
			}
			.build());
		}
		Ok(())
	}

	pub(crate) async fn take_due_schedule_dispatches(&self) -> Result<DueSchedulePass> {
		if !self
			.0
			.schedule_alarm_dispatch_enabled
			.load(Ordering::SeqCst)
		{
			return Ok(DueSchedulePass {
				now_ms: None,
				dispatches: Vec::new(),
			});
		}
		let now_ms = self.schedule_now_timestamp_ms();
		let _mutation = self.0.schedule_mutation_lock.lock().await;
		let result = self
			.sql()
			.query(
				TAKE_DUE_SCHEDULES_SQL,
				Some(vec![BindParam::Integer(now_ms)]),
			)
			.await
			.context("load due schedules")?;
		let due_schedules = result
			.rows
			.iter()
			.map(|row| read_due_schedule(row))
			.collect::<Result<Vec<_>>>()?;
		let claim_statements = due_schedules
			.iter()
			.filter(|(event, _)| event.kind == ScheduleKind::At)
			.collect::<Vec<_>>()
			.chunks(CLAIM_ONE_SHOT_BATCH_SIZE)
			.map(|events| {
				let mut params = Vec::with_capacity(events.len() * 2 + 1);
				params.push(BindParam::Integer(ScheduleKind::At.as_i64()));
				for (event, _) in events {
					params.push(BindParam::Text(event.event_id.clone()));
					params.push(BindParam::Integer(event.trigger_at));
				}
				SqliteBatchStatement {
					sql: claim_one_shots_sql(events.len()),
					params: Some(params),
				}
			})
			.collect::<Vec<_>>();
		if !claim_statements.is_empty() {
			self.sql()
				.execute_batch(claim_statements)
				.await
				.context("claim due one-shot schedules")?;
		}
		let mut dispatches = Vec::new();
		for (event, trace_context) in due_schedules {
			if event.kind == ScheduleKind::At {
				dispatches.push(DueScheduleDispatch {
					event_id: event.event_id.clone(),
					action: event.action,
					args: event.args,
					fire: ScheduledFireInfo {
						kind: ScheduleKind::At,
						id: event.event_id,
						name: None,
						scheduled_at: event.trigger_at,
						fired_at: now_ms,
					},
					history_id: None,
					trace_context,
				});
				continue;
			}

			let next_trigger_at = next_recurring_trigger(&event, now_ms)?;
			let is_running = self
				.0
				.schedule_running
				.insert_sync(event.event_id.clone())
				.is_err();
			let mut statements = vec![SqliteBatchStatement {
				sql: if is_running {
					ADVANCE_SKIPPED_SCHEDULE_SQL.to_owned()
				} else {
					ADVANCE_SCHEDULE_SQL.to_owned()
				},
				params: Some(if is_running {
					vec![
						BindParam::Integer(next_trigger_at),
						BindParam::Text(event.event_id.clone()),
					]
				} else {
					vec![
						BindParam::Integer(next_trigger_at),
						BindParam::Integer(now_ms),
						BindParam::Text(event.event_id.clone()),
					]
				}),
			}];
			let history_result = if is_running {
				HISTORY_SKIPPED
			} else {
				HISTORY_RUNNING
			};
			let prune_global_history = event.max_history > 0 && self.should_prune_global_history();
			let history_index = append_history_statements(
				&mut statements,
				&event,
				now_ms,
				history_result,
				prune_global_history,
			)?;
			let results = match self.sql().execute_batch(statements).await {
				Ok(results) => results,
				Err(error) => {
					if !is_running {
						self.0.schedule_running.remove_sync(&event.event_id);
					}
					return Err(error).context("advance due recurring schedule");
				}
			};
			if event.max_history > 0 {
				self.record_schedule_history_inserted();
			}
			if is_running {
				continue;
			}
			let history_id = history_index
				.and_then(|index| results.get(index))
				.and_then(|result| result.last_insert_row_id);
			let name = cron_name(&event.event_id)?.to_owned();
			dispatches.push(DueScheduleDispatch {
				event_id: event.event_id.clone(),
				action: event.action,
				args: event.args,
				fire: ScheduledFireInfo {
					kind: event.kind,
					id: name.clone(),
					name: Some(name),
					scheduled_at: event.trigger_at,
					fired_at: now_ms,
				},
				history_id,
				trace_context,
			});
		}
		self.mark_schedule_dirty();
		if !result.rows.is_empty() {
			self.record_schedules_updated();
		}
		// The due rows are already claimed/advanced at this point. Alarm resync is
		// best effort so a transient sync failure cannot discard valid dispatches.
		self.sync_alarm_logged().await;
		Ok(DueSchedulePass {
			now_ms: Some(now_ms),
			dispatches,
		})
	}

	/// Tells the engine every schedule entry due at or before `through_ts` has finished. Goes
	/// through the same envoy path as `set_alarm`, so it follows every alarm the pass pushed in
	/// the actor's event stream.
	pub(crate) fn send_alarm_ack(&self, through_ts: i64) {
		let Some(envoy_handle) = self.0.schedule_envoy_handle.lock().clone() else {
			tracing::debug!(
				actor_id = %self.actor_id(),
				through_ts,
				"schedule alarm ack skipped because envoy handle is not configured"
			);
			return;
		};
		let generation = *self.0.schedule_generation.lock();
		envoy_handle.ack_alarm(self.actor_id().to_owned(), through_ts, generation);
	}

	/// Tells the engine a schedule pass with more than one due action is still running so it
	/// restarts its ack deadline.
	pub(crate) fn send_alarm_progress(&self) {
		let Some(envoy_handle) = self.0.schedule_envoy_handle.lock().clone() else {
			tracing::debug!(
				actor_id = %self.actor_id(),
				"schedule alarm progress skipped because envoy handle is not configured"
			);
			return;
		};
		let generation = *self.0.schedule_generation.lock();
		envoy_handle.alarm_progress(self.actor_id().to_owned(), generation);
	}

	/// How long a schedule pass waits for one scheduled action before recording it as timed
	/// out and moving on. Stays below the engine's alarm ack deadline by a margin of a tenth of
	/// the deadline and at least `MIN_SCHEDULED_ACTION_TIMEOUT_MARGIN_MS`, and never below half
	/// the deadline, so a deadline too short to afford the full margin still leaves the action
	/// some time.
	pub(crate) async fn scheduled_action_timeout(&self) -> Duration {
		let envoy_handle = self.0.schedule_envoy_handle.lock().clone();
		let advertised_ms = match envoy_handle {
			Some(envoy_handle) => envoy_handle
				.get_protocol_metadata()
				.await
				.map(|metadata| metadata.alarm_ack_timeout),
			None => None,
		};
		let alarm_ack_timeout_ms = match advertised_ms {
			Some(advertised_ms) if advertised_ms > 0 => advertised_ms,
			Some(_) | None => DEFAULT_ALARM_ACK_TIMEOUT_MS,
		};
		let margin_ms = (alarm_ack_timeout_ms / 10).max(MIN_SCHEDULED_ACTION_TIMEOUT_MARGIN_MS);
		let timeout_ms = (alarm_ack_timeout_ms - margin_ms).max(alarm_ack_timeout_ms / 2);
		Duration::from_millis(timeout_ms as u64)
	}

	pub(crate) async fn finish_schedule_dispatch(
		&self,
		event_id: &str,
		history_id: Option<i64>,
		error: Option<&anyhow::Error>,
	) {
		self.0.schedule_running.remove_sync(event_id);
		let Some(history_id) = history_id else {
			return;
		};
		let finished_at = self.schedule_now_timestamp_ms();
		let (result, error) = match error {
			Some(error) => (HISTORY_ERROR, Some(sanitize_error(error))),
			None => (HISTORY_OK, None),
		};
		let error_metadata = error
			.as_ref()
			.and_then(|error| error.metadata.as_ref())
			.and_then(|metadata| encode_error_metadata(metadata).ok());
		match self
			.sql()
			.execute(
				FINISH_HISTORY_SQL,
				Some(vec![
					BindParam::Integer(finished_at),
					BindParam::Integer(result),
					optional_owned_text_param(error.as_ref().map(|error| error.group.clone())),
					optional_owned_text_param(error.as_ref().map(|error| error.code.clone())),
					optional_owned_text_param(error.as_ref().map(|error| error.message.clone())),
					error_metadata
						.map(BindParam::Blob)
						.unwrap_or(BindParam::Null),
					BindParam::Integer(history_id),
					BindParam::Integer(HISTORY_RUNNING),
				]),
			)
			.await
		{
			Ok(_) => self.record_schedules_updated(),
			Err(error) => {
				tracing::error!(?error, history_id, "failed to finish schedule history row");
			}
		}
	}

	pub(crate) async fn recover_interrupted_schedule_history(&self) -> Result<()> {
		let error = ScheduleErrorInfo {
			group: "schedule".to_owned(),
			code: "interrupted".to_owned(),
			message: "Scheduled action was interrupted before completion.".to_owned(),
			metadata: None,
		};
		self.sql()
			.execute(
				RECOVER_HISTORY_SQL,
				Some(vec![
					BindParam::Integer(self.schedule_now_timestamp_ms()),
					BindParam::Integer(HISTORY_ERROR),
					BindParam::Text(error.group),
					BindParam::Text(error.code),
					BindParam::Text(error.message),
					BindParam::Null,
				]),
			)
			.await
			.context("recover interrupted schedule history")?;
		self.record_schedules_updated();
		Ok(())
	}

	async fn prune_schedule_history(&self, event_id: &str, max_history: i64) -> Result<()> {
		self.sql()
			.execute_batch(history_prune_statements(event_id, max_history, false))
			.await
			.context("prune schedule history")?;
		Ok(())
	}

	fn should_prune_global_history(&self) -> bool {
		self.0.schedule_history_insert_count.load(Ordering::Relaxed) % GLOBAL_HISTORY_PRUNE_INTERVAL
			== 0
	}

	fn record_schedule_history_inserted(&self) {
		self.0
			.schedule_history_insert_count
			.fetch_add(1, Ordering::Relaxed);
	}

	fn mark_schedule_dirty(&self) {
		self.0
			.schedule_dirty_since_push
			.store(true, Ordering::SeqCst);
	}

	/// Forgets which alarm this generation last pushed, so the next sync pushes the next alarm.
	///
	/// Every start calls this. The engine may hold no alarm or a different one than an earlier
	/// generation pushed: a push is lost with its envoy if the envoy dies or is cut off before
	/// the engine applies it. The last pushed alarm only dedupes repeated pushes within one
	/// generation, which is why it is kept in memory and never persisted.
	pub(crate) fn force_next_alarm_push(&self) {
		self.mark_schedule_dirty();
		self.0.alarm_sync_state.lock().reset_for_generation();
	}

	/// Sets the durable Unix-millisecond deadline that should ensure the foreign
	/// run handler is active, starting it if inactive. This deadline shares one
	/// physical alarm with scheduled actions, but remains independently
	/// addressable and clearable.
	pub async fn set_run_wake_at(&self, wake_at: Option<i64>) -> Result<()> {
		let _mutation = self.0.schedule_mutation_lock.lock().await;
		self.persist_run_wake_at(wake_at).await?;
		self.0.run_wake_revision.fetch_add(1, Ordering::SeqCst);
		self.mark_schedule_dirty();
		self.sync_alarm().await
	}

	pub(crate) async fn consume_due_run_wake(&self) -> Result<Option<(i64, u64)>> {
		let _mutation = self.0.schedule_mutation_lock.lock().await;
		let Some(wake_at) = self.run_wake_at() else {
			return Ok(None);
		};
		if wake_at > self.schedule_now_timestamp_ms() {
			return Ok(None);
		}
		self.persist_run_wake_at(None).await?;
		let revision = self.0.run_wake_revision.fetch_add(1, Ordering::SeqCst) + 1;
		self.mark_schedule_dirty();
		Ok(Some((wake_at, revision)))
	}

	#[doc(hidden)]
	pub async fn restore_run_wake_at_if_unchanged(
		&self,
		wake_at: i64,
		consumed_revision: u64,
	) -> Result<bool> {
		let _mutation = self.0.schedule_mutation_lock.lock().await;
		if self.0.run_wake_revision.load(Ordering::SeqCst) != consumed_revision {
			return Ok(false);
		}
		self.persist_run_wake_at(Some(wake_at)).await?;
		self.0.run_wake_revision.fetch_add(1, Ordering::SeqCst);
		self.mark_schedule_dirty();
		self.sync_alarm().await?;
		Ok(true)
	}

	async fn next_schedule_timestamp(&self, future_only: bool) -> Result<Option<i64>> {
		let (sql, params) = if future_only {
			(
				NEXT_FUTURE_SCHEDULE_SQL,
				Some(vec![BindParam::Integer(self.schedule_now_timestamp_ms())]),
			)
		} else {
			(NEXT_SCHEDULE_SQL, None)
		};
		let result = self.sql().query(sql, params).await?;
		match result.rows.first().and_then(|row| row.first()) {
			None | Some(ColumnValue::Null) => Ok(None),
			Some(ColumnValue::Integer(timestamp)) => Ok(Some(*timestamp)),
			Some(_) => Err(ScheduleRuntimeError::InvalidScheduleRow {
				schedule_id: "<minimum>".to_owned(),
				reason: "MIN(trigger_at) was not an integer".to_owned(),
			}
			.build()),
		}
	}

	/// Synchronizes the engine alarm after a schedule mutation and waits for the engine to
	/// acknowledge the `EventActorSetAlarm` checkpoint via `ToEnvoyAckEvents`.
	///
	/// Returning only after the engine acknowledges the alarm ensures a confirmed schedule
	/// cannot be dropped if the engine crashes and remains unreachable past
	/// `node_lost_threshold` before receiving the alarm event.
	async fn sync_alarm(&self) -> Result<()> {
		let next_alarm = min_deadline(
			self.next_schedule_timestamp(false).await?,
			self.run_wake_at(),
		);
		self.sync_alarm_timestamp_confirmed(next_alarm).await
	}

	async fn sync_alarm_best_effort(&self) -> Result<()> {
		let next_alarm = min_deadline(
			self.next_schedule_timestamp(false).await?,
			self.run_wake_at(),
		);
		self.sync_alarm_timestamp_best_effort(next_alarm)
	}

	async fn sync_future_alarm(&self) -> Result<()> {
		let next_alarm = min_deadline(
			self.next_schedule_timestamp(true).await?,
			self.run_wake_at(),
		);
		self.sync_alarm_timestamp_best_effort(next_alarm)
	}

	/// Pushes `next_alarm` to the engine and awaits its acknowledgement unless this
	/// generation already holds a confirmed push for the exact same deadline.
	async fn sync_alarm_timestamp_confirmed(&self, next_alarm: Option<i64>) -> Result<()> {
		self.arm_local_alarm(next_alarm);
		if self.0.alarm_sync_state.lock().is_confirmed(next_alarm) {
			self.0
				.schedule_dirty_since_push
				.store(false, Ordering::SeqCst);
			return Ok(());
		}
		let Some(envoy_handle) = self.0.schedule_envoy_handle.lock().clone() else {
			self.mark_schedule_dirty();
			tracing::warn!(
				actor_id = self.actor_id(),
				"schedule alarm sync skipped because envoy handle is not configured"
			);
			return Ok(());
		};
		let generation = *self.0.schedule_generation.lock();
		let (seq, delivery_rx) =
			self.set_alarm_tracked_confirmed(envoy_handle, next_alarm, generation);
		match delivery_rx.await {
			Ok(Ok(())) => {
				self.0.alarm_sync_state.lock().record_ack(seq, next_alarm);
				self.0
					.schedule_dirty_since_push
					.store(false, Ordering::SeqCst);
				Ok(())
			}
			Ok(Err(error)) => {
				self.mark_schedule_dirty();
				Err(error).context("engine did not acknowledge actor alarm update")
			}
			Err(_) => {
				self.mark_schedule_dirty();
				Err(anyhow::anyhow!(
					"envoy alarm acknowledgement channel closed before engine confirmed alarm"
				))
			}
		}
	}

	/// Pushes `next_alarm` to the engine without awaiting engine acknowledgement unless it
	/// equals the last alarm this generation pushed. Used on best-effort paths (startup
	/// resync, due-schedule claim pass, and pre-sleep flush). A generation starts with no
	/// last pushed alarm, so its first sync pushes any next alarm; see
	/// `force_next_alarm_push`.
	///
	/// Skipping an unchanged clear is safe. The engine only holds an alarm this actor pushed,
	/// and its alarm timer is one-shot, so the only way it can hold an alarm the last pushed
	/// value does not show is a push of an earlier generation. That stale alarm wakes the actor
	/// once with nothing due; it never drops a pending alarm.
	fn sync_alarm_timestamp_best_effort(&self, next_alarm: Option<i64>) -> Result<()> {
		let should_push = self
			.0
			.schedule_dirty_since_push
			.swap(false, Ordering::SeqCst);
		self.arm_local_alarm(next_alarm);
		if !should_push {
			return Ok(());
		}
		if self
			.0
			.alarm_sync_state
			.lock()
			.matches_last_pushed(next_alarm)
		{
			return Ok(());
		}
		let Some(envoy_handle) = self.0.schedule_envoy_handle.lock().clone() else {
			self.mark_schedule_dirty();
			tracing::warn!(
				actor_id = self.actor_id(),
				"schedule alarm sync skipped because envoy handle is not configured"
			);
			return Ok(());
		};
		let generation = *self.0.schedule_generation.lock();
		self.set_alarm_tracked(envoy_handle, next_alarm, generation);
		Ok(())
	}

	/// Pushes the engine alarm before sleep if the schedule changed since the last push. An
	/// unchanged schedule means the engine already holds the right alarm, and the local timer
	/// the full sync would arm is cancelled by the sleep anyway, so the schedule tables are not
	/// read. Reading them would fetch their pages from storage after an idle release.
	pub(crate) async fn sync_alarm_before_sleep_logged(&self) {
		if !self.0.schedule_dirty_since_push.load(Ordering::SeqCst) {
			return;
		}
		self.sync_alarm_logged().await;
	}

	pub(crate) async fn sync_alarm_logged(&self) {
		if let Err(error) = self.sync_alarm_best_effort().await {
			tracing::error!(actor_id = %self.actor_id(), ?error, "failed to sync scheduled actor alarm");
		}
	}

	/// Does the work of `init_alarms` for an actor whose storage this startup just
	/// bootstrapped. It has no schedule events or history yet, so this reads nothing and the
	/// staged bootstrap still commits with the actor's first transaction.
	///
	/// An actor on its first generation has never had an alarm at the engine, so nothing is
	/// pushed either: the push's acknowledgement would persist the pushed alarm, and that write
	/// would commit the staged bootstrap on its own. The first schedule change pushes instead.
	pub(crate) fn init_alarms_for_bootstrapped_actor(&self, first_generation: bool) {
		let next_alarm = self.run_wake_at();
		if first_generation {
			self.arm_local_alarm(next_alarm);
			// The engine holds no alarm for a new actor, so with no wake deadline there is
			// nothing to push until the schedule changes.
			if next_alarm.is_none() {
				self.0
					.schedule_dirty_since_push
					.store(false, Ordering::SeqCst);
			}
			return;
		}
		if let Err(error) = self.sync_alarm_timestamp_best_effort(next_alarm) {
			tracing::error!(actor_id = %self.actor_id(), ?error, "failed to sync future scheduled actor alarm");
		}
	}

	pub(crate) async fn sync_future_alarm_logged(&self) {
		if let Err(error) = self.sync_future_alarm().await {
			tracing::error!(actor_id = %self.actor_id(), ?error, "failed to sync future scheduled actor alarm");
		}
	}

	pub(crate) fn set_schedule_alarm(&self, timestamp_ms: Option<i64>) -> Result<()> {
		let envoy_handle = self.0.schedule_envoy_handle.lock().clone().ok_or_else(|| {
			crate::error::ActorRuntime::NotConfigured {
				component: "schedule alarm handle".to_owned(),
			}
			.build()
		})?;
		let generation = *self.0.schedule_generation.lock();
		self.set_alarm_tracked(envoy_handle, timestamp_ms, generation);
		Ok(())
	}

	pub(crate) fn configure_schedule_envoy(
		&self,
		envoy_handle: EnvoyHandle,
		generation: Option<u32>,
	) {
		*self.0.schedule_envoy_handle.lock() = Some(envoy_handle);
		*self.0.schedule_generation.lock() = generation;
	}

	pub(crate) fn set_internal_keep_awake(&self, callback: Option<InternalKeepAwakeCallback>) {
		*self.0.schedule_internal_keep_awake.lock() = callback;
	}

	pub(crate) fn set_local_alarm_callback(&self, callback: Option<LocalAlarmCallback>) {
		*self.0.schedule_local_alarm_callback.lock() = callback;
	}

	pub(crate) fn cancel_local_alarm_timeouts(&self) {
		self.0
			.schedule_local_alarm_epoch
			.fetch_add(1, Ordering::SeqCst);
		if let Some(handle) = self.0.schedule_local_alarm_task.lock().take() {
			handle.abort();
		}
	}

	/// Clears the engine alarm when this actor is destroyed.
	///
	/// Nothing is pushed when no alarm was pushed: the engine cancels the incarnation's alarm
	/// timer itself when it destroys the actor, so a stale one cannot outlive the destroy.
	pub(crate) fn cancel_driver_alarm_logged(&self) {
		self.cancel_local_alarm_timeouts();
		if self.last_pushed_alarm().is_none() {
			return;
		}
		let Some(envoy_handle) = self.0.schedule_envoy_handle.lock().clone() else {
			return;
		};
		let generation = *self.0.schedule_generation.lock();
		self.set_alarm_tracked(envoy_handle, None, generation);
	}

	/// Waits until every alarm this actor pushed is ordered ahead of its stop report.
	///
	/// A push reaches the envoy's actor task through the envoy loop, while the stop report
	/// comes from shutdown completion directly, so without this wait the stop report could be
	/// sent first and end the epoch before the alarm. Each push's acknowledgement fires once
	/// the actor task has queued the alarm event. The engine applies an actor's events in
	/// order, so it holds the alarm before it sees the actor stop. The acknowledgement does not
	/// mean the engine received the alarm.
	pub(crate) async fn wait_for_pending_alarm_pushes(&self) {
		let pending = {
			let mut guard = self.0.schedule_pending_alarm_pushes.lock();
			std::mem::take(&mut *guard)
		};
		for ack_rx in pending {
			let _ = ack_rx.await;
		}
	}

	/// Drops the waiters of pushes made during a failed startup. Startup runs inside envoy's
	/// actor-start callback, so their acknowledgements cannot arrive until that callback
	/// returns, and waiting for them during failed-startup cleanup would never finish.
	pub(crate) fn abandon_pending_alarm_pushes(&self) {
		self.0.schedule_pending_alarm_pushes.lock().clear();
	}

	fn set_alarm_tracked(
		&self,
		envoy_handle: EnvoyHandle,
		timestamp_ms: Option<i64>,
		generation: Option<u32>,
	) {
		let (ack_tx, ack_rx) = oneshot::channel();
		self.0.alarm_sync_state.lock().record_push(timestamp_ms);
		envoy_handle.set_alarm_with_ack(
			self.actor_id().to_owned(),
			timestamp_ms,
			generation,
			Some(ack_tx),
		);
		self.0.schedule_pending_alarm_pushes.lock().push(ack_rx);
	}

	fn set_alarm_tracked_confirmed(
		&self,
		envoy_handle: EnvoyHandle,
		timestamp_ms: Option<i64>,
		generation: Option<u32>,
	) -> (u64, oneshot::Receiver<Result<()>>) {
		let (ack_tx, ack_rx) = oneshot::channel();
		let seq = self.0.alarm_sync_state.lock().record_push(timestamp_ms);
		let delivery_rx = envoy_handle.set_alarm_and_watch_ack(
			self.actor_id().to_owned(),
			timestamp_ms,
			generation,
			Some(ack_tx),
		);
		self.0.schedule_pending_alarm_pushes.lock().push(ack_rx);
		(seq, delivery_rx)
	}

	fn arm_local_alarm(&self, next_alarm: Option<i64>) {
		self.cancel_local_alarm_timeouts();
		let Some(next_alarm) = next_alarm else {
			return;
		};
		if self.0.schedule_local_alarm_callback.lock().is_none() {
			return;
		}
		#[cfg(not(feature = "wasm-runtime"))]
		let tokio_handle = match Handle::try_current() {
			Ok(handle) => handle,
			Err(_) => return,
		};
		let delay_ms = next_alarm
			.saturating_sub(self.schedule_now_timestamp_ms())
			.max(0) as u64;
		let local_alarm_epoch = self.0.schedule_local_alarm_epoch.load(Ordering::SeqCst);
		let schedule = self.clone();
		let task = async move {
			sleep(Duration::from_millis(delay_ms)).await;
			if schedule.0.schedule_local_alarm_epoch.load(Ordering::SeqCst) != local_alarm_epoch {
				return;
			}
			let Some(callback) = schedule.0.schedule_local_alarm_callback.lock().clone() else {
				return;
			};
			callback().await;
		}
		.in_current_span();
		#[cfg(not(feature = "wasm-runtime"))]
		let handle = tokio_handle.spawn(task);
		#[cfg(feature = "wasm-runtime")]
		let handle = {
			let (handle, registration) = AbortHandle::new_pair();
			// Public Wasm callbacks run on the wasm-bindgen executor, outside the
			// Tokio LocalSet that owns the actor loop. Keep callback-triggered
			// alarm timers on that same executor so they can be armed safely.
			wasm_bindgen_futures::spawn_local(async move {
				let _ = Abortable::new(task, registration).await;
			});
			handle
		};
		*self.0.schedule_local_alarm_task.lock() = Some(handle);
	}

	pub(crate) fn suspend_alarm_dispatch(&self) {
		self.0
			.schedule_alarm_dispatch_enabled
			.store(false, Ordering::SeqCst);
	}
}

fn validate_name(name: &str) -> Result<()> {
	let reason = if name.is_empty() {
		Some("must not be empty")
	} else if name.len() > 128 {
		Some("must be at most 128 UTF-8 bytes")
	} else {
		None
	};
	match reason {
		Some(reason) => Err(ScheduleRuntimeError::InvalidName {
			reason: reason.to_owned(),
		}
		.build()),
		None => Ok(()),
	}
}

fn validate_max_history(max_history: Option<i64>) -> Result<i64> {
	let max_history = max_history.unwrap_or(DEFAULT_MAX_HISTORY);
	if !(0..=MAX_HISTORY).contains(&max_history) {
		return Err(ScheduleRuntimeError::InvalidMaxHistory {
			max_history,
			maximum: MAX_HISTORY,
		}
		.build());
	}
	Ok(max_history)
}

fn parse_timezone(timezone: &str) -> Result<Tz> {
	timezone.parse().map_err(|_| {
		ScheduleRuntimeError::InvalidTimezone {
			timezone: timezone.to_owned(),
		}
		.build()
	})
}

fn parse_cron(expression: &str) -> Result<Cron> {
	if expression.split_whitespace().count() != 5 {
		return Err(ScheduleRuntimeError::InvalidCronExpression {
			reason: "expected exactly five fields".to_owned(),
		}
		.build());
	}
	Cron::new(expression).parse().map_err(|error| {
		ScheduleRuntimeError::InvalidCronExpression {
			reason: error.to_string(),
		}
		.build()
	})
}

fn next_cron_timestamp_ms(cron: &Cron, timezone: Tz, after_ms: i64) -> Result<i64> {
	let after_utc = DateTime::<Utc>::from_timestamp_millis(after_ms).ok_or_else(|| {
		ScheduleRuntimeError::InvalidCronExpression {
			reason: "start time is outside the supported range".to_owned(),
		}
		.build()
	})?;
	let mut cursor = after_utc.with_timezone(&timezone);
	loop {
		let next = cron.find_next_occurrence(&cursor, false).map_err(|error| {
			ScheduleRuntimeError::InvalidCronExpression {
				reason: error.to_string(),
			}
			.build()
		})?;
		if cron.is_time_matching(&next).unwrap_or(false) {
			return Ok(next.timestamp_millis());
		}
		// Croner advances nonexistent DST wall times to the end of the gap. V1
		// semantics skip that occurrence, so search again from the adjusted time.
		cursor = next;
	}
}

fn next_recurring_trigger(event: &StoredSchedule, now_ms: i64) -> Result<i64> {
	match event.kind {
		ScheduleKind::Cron => {
			let expression = event
				.cron_expression
				.as_deref()
				.ok_or_else(|| invalid_row(&event.event_id, "cron expression is missing"))?;
			let timezone = event
				.timezone
				.as_deref()
				.ok_or_else(|| invalid_row(&event.event_id, "timezone is missing"))?;
			next_cron_timestamp_ms(&parse_cron(expression)?, parse_timezone(timezone)?, now_ms)
		}
		ScheduleKind::Every => {
			let interval_ms = event
				.interval_ms
				.ok_or_else(|| invalid_row(&event.event_id, "interval is missing"))?;
			if interval_ms < MIN_INTERVAL_MS {
				return Err(invalid_row(&event.event_id, "interval is below minimum"));
			}
			let elapsed = now_ms.saturating_sub(event.trigger_at).max(0);
			let steps = elapsed / interval_ms + 1;
			Ok(event
				.trigger_at
				.saturating_add(interval_ms.saturating_mul(steps)))
		}
		ScheduleKind::At => Err(invalid_row(
			&event.event_id,
			"one-shot passed to recurring calculation",
		)),
	}
}

fn append_history_statements(
	statements: &mut Vec<SqliteBatchStatement>,
	event: &StoredSchedule,
	now_ms: i64,
	result: i64,
	prune_global_history: bool,
) -> Result<Option<usize>> {
	if event.max_history == 0 {
		return Ok(None);
	}
	let index = statements.len();
	statements.push(SqliteBatchStatement {
		sql: INSERT_SCHEDULE_HISTORY_SQL.to_owned(),
		params: Some(vec![
			BindParam::Text(event.event_id.clone()),
			BindParam::Text(event.action.clone()),
			BindParam::Integer(event.trigger_at),
			BindParam::Integer(now_ms),
			if result == HISTORY_SKIPPED {
				BindParam::Integer(now_ms)
			} else {
				BindParam::Null
			},
			BindParam::Integer(result),
			BindParam::Null,
			BindParam::Null,
			BindParam::Null,
			BindParam::Null,
		]),
	});
	statements.extend(history_prune_statements(
		&event.event_id,
		event.max_history,
		prune_global_history,
	));
	Ok(Some(index))
}

fn history_prune_statements(
	event_id: &str,
	max_history: i64,
	prune_global_history: bool,
) -> Vec<SqliteBatchStatement> {
	let mut statements = vec![SqliteBatchStatement {
		sql: PRUNE_SCHEDULE_HISTORY_SQL.to_owned(),
		params: Some(vec![
			BindParam::Text(event_id.to_owned()),
			BindParam::Integer(max_history),
		]),
	}];
	if prune_global_history {
		statements.push(SqliteBatchStatement {
			sql: PRUNE_GLOBAL_HISTORY_SQL.to_owned(),
			params: Some(vec![BindParam::Integer(GLOBAL_HISTORY_RETAINED_ROWS)]),
		});
	}
	statements
}

fn stored_to_cron_info(event: StoredSchedule) -> Result<CronJobInfo> {
	if event.kind == ScheduleKind::At {
		return Err(invalid_row(&event.event_id, "expected recurring schedule"));
	}
	Ok(CronJobInfo {
		name: cron_name(&event.event_id)?.to_owned(),
		kind: event.kind,
		action: event.action,
		args: event.args,
		next_run_at: event.trigger_at,
		last_run_at: event.last_started_at,
		expression: event.cron_expression,
		timezone: event.timezone,
		interval_ms: event.interval_ms,
		max_history: event.max_history,
	})
}

fn read_stored_schedule(row: &[ColumnValue]) -> Result<StoredSchedule> {
	let event_id = read_text(row, 0, "event_id")?;
	let kind = ScheduleKind::parse(read_i64(row, 4, "kind")?, &event_id)?;
	let event = StoredSchedule {
		event_id: event_id.clone(),
		trigger_at: read_i64(row, 1, "trigger_at")?,
		action: read_text(row, 2, "action")?,
		args: read_optional_blob(row, 3, "args")?.unwrap_or_default(),
		kind,
		cron_expression: read_optional_text(row, 5, "cron_expression")?,
		timezone: read_optional_text(row, 6, "timezone")?,
		interval_ms: read_optional_i64(row, 7, "interval_ms")?,
		last_started_at: read_optional_i64(row, 8, "last_started_at")?,
		max_history: read_i64(row, 9, "max_history")?,
	};
	match event.kind {
		ScheduleKind::At
			if event.cron_expression.is_some()
				|| event.timezone.is_some()
				|| event.interval_ms.is_some()
				|| event.max_history != 0 =>
		{
			Err(invalid_row(&event_id, "invalid one-shot columns"))
		}
		ScheduleKind::Cron
			if event.cron_expression.is_none()
				|| event.timezone.is_none()
				|| event.interval_ms.is_some() =>
		{
			Err(invalid_row(&event_id, "invalid cron columns"))
		}
		ScheduleKind::Every
			if event.cron_expression.is_some()
				|| event.timezone.is_some()
				|| event
					.interval_ms
					.is_none_or(|value| value < MIN_INTERVAL_MS) =>
		{
			Err(invalid_row(&event_id, "invalid interval columns"))
		}
		_ if !(0..=MAX_HISTORY).contains(&event.max_history) => {
			Err(invalid_row(&event_id, "max_history is out of range"))
		}
		_ => Ok(event),
	}
}

fn read_due_schedule(row: &[ColumnValue]) -> Result<(StoredSchedule, IncomingTraceContext)> {
	let event = read_stored_schedule(row)?;
	let trace_context = read_trace_context(row, 10, "schedule trace context")?;
	Ok((event, trace_context))
}

fn read_cron_fire(row: &[ColumnValue]) -> Result<CronFire> {
	let error_group = read_optional_text(row, 5, "error_group")?;
	let error_code = read_optional_text(row, 6, "error_code")?;
	let error_message = read_optional_text(row, 7, "error_message")?;
	let error_metadata = read_optional_blob(row, 8, "error_metadata")?
		.map(|value| decode_error_metadata(&value))
		.transpose()?;
	let error = match (error_group, error_code, error_message) {
		(None, None, None) => None,
		(Some(group), Some(code), Some(message)) => Some(ScheduleErrorInfo {
			group,
			code,
			message,
			metadata: error_metadata,
		}),
		_ => return Err(invalid_row("<history>", "error columns are incomplete")),
	};
	Ok(CronFire {
		action: read_text(row, 0, "action")?,
		scheduled_at: read_i64(row, 1, "scheduled_at")?,
		fired_at: read_i64(row, 2, "fired_at")?,
		finished_at: read_optional_i64(row, 3, "finished_at")?,
		result: history_result_name(read_i64(row, 4, "result")?)?.to_owned(),
		error,
	})
}

fn sanitize_error(error: &anyhow::Error) -> ScheduleErrorInfo {
	let extracted = RivetError::extract(error);
	let metadata = extracted.metadata();
	ScheduleErrorInfo {
		group: extracted.group().to_owned(),
		code: extracted.code().to_owned(),
		message: client_error_message(extracted.group(), extracted.code(), extracted.message())
			.to_owned(),
		metadata: client_error_metadata(extracted.group(), extracted.code(), metadata.as_ref())
			.cloned(),
	}
}

fn encode_error_metadata(metadata: &serde_json::Value) -> Result<Vec<u8>> {
	let mut output = Vec::new();
	ciborium::into_writer(metadata, &mut output)
		.context("encode schedule history error metadata")?;
	Ok(output)
}

fn decode_error_metadata(value: &[u8]) -> Result<serde_json::Value> {
	ciborium::from_reader(value).context("decode schedule history error metadata")
}

fn history_result_name(value: i64) -> Result<&'static str> {
	match value {
		HISTORY_RUNNING => Ok("running"),
		HISTORY_OK => Ok("ok"),
		HISTORY_ERROR => Ok("error"),
		HISTORY_SKIPPED => Ok("skipped"),
		_ => Err(invalid_row("<history>", "unknown result")),
	}
}

fn cron_event_id(name: &str) -> String {
	format!("{CRON_ID_PREFIX}{name}")
}

fn cron_name(event_id: &str) -> Result<&str> {
	event_id
		.strip_prefix(CRON_ID_PREFIX)
		.ok_or_else(|| invalid_row(event_id, "recurring id is missing cron prefix"))
}

fn invalid_row(schedule_id: &str, reason: &str) -> anyhow::Error {
	ScheduleRuntimeError::InvalidScheduleRow {
		schedule_id: schedule_id.to_owned(),
		reason: reason.to_owned(),
	}
	.build()
}

fn args_param(args: &[u8]) -> BindParam {
	if args.is_empty() {
		BindParam::Null
	} else {
		BindParam::Blob(args.to_vec())
	}
}

fn optional_text_param(value: Option<&str>) -> BindParam {
	value
		.map(|value| BindParam::Text(value.to_owned()))
		.unwrap_or(BindParam::Null)
}

fn optional_i64_param(value: Option<i64>) -> BindParam {
	value.map(BindParam::Integer).unwrap_or(BindParam::Null)
}

fn read_text(row: &[ColumnValue], index: usize, label: &str) -> Result<String> {
	match row.get(index) {
		Some(ColumnValue::Text(value)) => Ok(value.clone()),
		_ => Err(invalid_row("<decode>", &format!("{label} is not text"))),
	}
}

fn read_optional_text(row: &[ColumnValue], index: usize, label: &str) -> Result<Option<String>> {
	match row.get(index) {
		Some(ColumnValue::Null) | None => Ok(None),
		Some(ColumnValue::Text(value)) => Ok(Some(value.clone())),
		_ => Err(invalid_row("<decode>", &format!("{label} is not text"))),
	}
}

fn read_i64(row: &[ColumnValue], index: usize, label: &str) -> Result<i64> {
	match row.get(index) {
		Some(ColumnValue::Integer(value)) => Ok(*value),
		_ => Err(invalid_row(
			"<decode>",
			&format!("{label} is not an integer"),
		)),
	}
}

fn read_optional_i64(row: &[ColumnValue], index: usize, label: &str) -> Result<Option<i64>> {
	match row.get(index) {
		Some(ColumnValue::Null) | None => Ok(None),
		Some(ColumnValue::Integer(value)) => Ok(Some(*value)),
		_ => Err(invalid_row(
			"<decode>",
			&format!("{label} is not an integer"),
		)),
	}
}

fn read_optional_blob(row: &[ColumnValue], index: usize, label: &str) -> Result<Option<Vec<u8>>> {
	match row.get(index) {
		Some(ColumnValue::Null) | None => Ok(None),
		Some(ColumnValue::Blob(value)) => Ok(Some(value.clone())),
		_ => Err(invalid_row("<decode>", &format!("{label} is not a blob"))),
	}
}

fn system_now_timestamp_ms() -> i64 {
	let duration = SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.unwrap_or_default();
	i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
	use std::collections::{BTreeMap, HashMap};
	use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, AtomicUsize, Ordering};
	use std::sync::{Arc, Mutex as StdMutex};
	use std::time::Duration;

	use rivet_envoy_client::callbacks::EnvoyCallbacks;
	use rivet_envoy_client::config::{
		DEFAULT_MAX_QUEUED_REQUESTS_PER_ACTOR, DEFAULT_STOPPED_GENERATION_FLOOR_CAPACITY,
		DEFAULT_STOPPED_GENERATION_FLOOR_TTL, EnvoyConfig,
	};
	use rivet_envoy_client::context::{SharedContext, StopStatus};
	use rivet_envoy_client::envoy::ToEnvoyMessage;
	use rivet_envoy_client::handle::EnvoyHandle;
	use rivet_envoy_client::protocol;
	use rivet_envoy_client::sqlite::{
		RemoteSqliteRequest, RemoteSqliteResponse, RemoteSqliteResponseEnvelope,
	};
	use rivet_envoy_client::utils::EnvoyShutdownError;
	use tokio::sync::{Mutex as TokioMutex, Notify, mpsc, oneshot, watch};

	use super::AlarmSyncState;
	use crate::ActorConfig;
	use crate::actor::context::ActorContext;
	use crate::actor::kv::LegacyActorKv;
	use crate::actor::sqlite::SqliteDb;

	struct NoopCallbacks;
	impl EnvoyCallbacks for NoopCallbacks {
		fn on_actor_start(
			&self,
			_handle: EnvoyHandle,
			_actor_id: String,
			_generation: u32,
			_config: protocol::ActorConfig,
			_preloaded_kv: Option<protocol::PreloadedKv>,
			_fork: Option<protocol::ActorFork>,
		) -> rivet_envoy_client::callbacks::BoxFuture<anyhow::Result<()>> {
			Box::pin(async { Ok(()) })
		}

		fn on_shutdown(&self) {}

		fn fetch(
			&self,
			_handle: EnvoyHandle,
			_actor_id: String,
			_gateway_id: protocol::GatewayId,
			_request_id: protocol::RequestId,
			_request: rivet_envoy_client::config::HttpRequest,
		) -> rivet_envoy_client::callbacks::BoxFuture<
			anyhow::Result<rivet_envoy_client::config::HttpResponse>,
		> {
			Box::pin(async { anyhow::bail!("unused in test") })
		}

		fn websocket(
			&self,
			_handle: EnvoyHandle,
			_actor_id: String,
			_gateway_id: protocol::GatewayId,
			_request_id: protocol::RequestId,
			_request: rivet_envoy_client::config::HttpRequest,
			_path: String,
			_headers: HashMap<String, String>,
			_is_hibernatable: bool,
			_is_restoring_hibernatable: bool,
			_sender: rivet_envoy_client::config::WebSocketSender,
		) -> rivet_envoy_client::callbacks::BoxFuture<
			anyhow::Result<rivet_envoy_client::config::WebSocketHandler>,
		> {
			Box::pin(async { anyhow::bail!("unused in test") })
		}

		fn can_hibernate<'a>(
			&'a self,
			_actor_id: &'a str,
			_gateway_id: &'a protocol::GatewayId,
			_request_id: &'a protocol::RequestId,
			_request: &'a rivet_envoy_client::config::HttpRequest,
		) -> rivet_envoy_client::callbacks::BorrowedBoxFuture<'a, anyhow::Result<bool>> {
			Box::pin(async { Ok(false) })
		}
	}

	fn make_mock_envoy() -> (EnvoyHandle, mpsc::UnboundedReceiver<ToEnvoyMessage>) {
		let (envoy_tx, envoy_rx) = mpsc::unbounded_channel();
		let (stopped_tx, _) = watch::channel(StopStatus::Running);
		let (connection_session_tx, _) = watch::channel(1);
		let shared = Arc::new(SharedContext {
			config: EnvoyConfig {
				version: 1,
				endpoint: "http://127.0.0.1:1".to_owned(),
				token: None,
				namespace: "default".to_owned(),
				pool_name: "default".to_owned(),
				prepopulate_actor_names: HashMap::new(),
				metadata: None,
				not_global: true,
				debug_latency_ms: None,
				stopped_generation_floor_ttl: DEFAULT_STOPPED_GENERATION_FLOOR_TTL,
				stopped_generation_floor_capacity: DEFAULT_STOPPED_GENERATION_FLOOR_CAPACITY,
				max_queued_requests_per_actor: DEFAULT_MAX_QUEUED_REQUESTS_PER_ACTOR,
				callbacks: Arc::new(NoopCallbacks),
				connector: None,
			},
			envoy_key: "test-envoy".to_owned(),
			envoy_tx,
			actors: Arc::new(StdMutex::new(HashMap::new())),
			hosted_actors: AtomicU32::new(1),
			actors_notify: Arc::new(Notify::new()),
			live_tunnel_requests: Arc::new(StdMutex::new(HashMap::new())),
			pending_hibernation_restores: Arc::new(StdMutex::new(HashMap::new())),
			ws_tx: Arc::new(TokioMutex::new(None)),
			http_ws_tx: Arc::new(TokioMutex::new(None)),
			connection_session: AtomicU64::new(1),
			next_connection_session: AtomicU64::new(2),
			connection_session_tx,
			expired_connection_session: AtomicU64::new(0),
			protocol_metadata: Arc::new(TokioMutex::new(None)),
			shutting_down: AtomicBool::new(false),
			last_ping_ts: AtomicI64::new(0),
			contact_before_install_ms: AtomicI64::new(0),
			last_contact_ms: AtomicI64::new(0),
			stopped_tx,
		});
		(EnvoyHandle::from_shared(shared), envoy_rx)
	}

	fn make_actor_ctx(handle: &EnvoyHandle, actor_id: &str) -> ActorContext {
		let sql = SqliteDb::new_with_remote_sqlite(
			handle.clone(),
			actor_id.to_owned(),
			None,
			Some(1),
			true,
			true,
		)
		.expect("remote sqlite");
		let legacy_kv = LegacyActorKv::new(handle.clone(), actor_id.to_owned());
		let ctx = ActorContext::build(
			actor_id.to_owned(),
			"job".to_owned(),
			Vec::new(),
			"local".to_owned(),
			"default".to_owned(),
			Some(1),
			"test-envoy".to_owned(),
			ActorConfig::default(),
			legacy_kv,
			sql,
		);
		ctx.configure_schedule_envoy(handle.clone(), Some(1));
		ctx
	}

	/// Minimal in-memory SQLite table backing schedule statements executed by `ActorContext`.
	#[derive(Default)]
	struct MockScheduleTable {
		rows: BTreeMap<String, i64>,
	}

	impl MockScheduleTable {
		fn handle_execute(
			&mut self,
			req: protocol::SqliteExecuteRequest,
		) -> protocol::SqliteExecuteResponse {
			let sql = req.sql.as_str();
			if sql.starts_with("SELECT COUNT(*)") {
				let count = self.rows.len() as i64;
				return protocol::SqliteExecuteResponse::SqliteExecuteOk(
					protocol::SqliteExecuteOk {
						result: protocol::SqliteExecuteResult {
							columns: vec!["COUNT(*)".to_owned().into()],
							rows: vec![vec![protocol::SqliteColumnValue::SqliteValueInteger(
								protocol::SqliteValueInteger { value: count },
							)]],
							changes: 0,
							last_insert_row_id: None,
						},
					},
				);
			}
			if sql.starts_with("INSERT INTO _rivet_schedule_events") {
				if let Some(params) = &req.params {
					let event_id = match params.first() {
						Some(protocol::SqliteBindParam::SqliteValueText(v)) => v.value.to_string(),
						_ => String::new(),
					};
					let trigger_at = match params.get(1) {
						Some(protocol::SqliteBindParam::SqliteValueInteger(v)) => v.value,
						_ => 0,
					};
					self.rows.insert(event_id, trigger_at);
				}
				return protocol::SqliteExecuteResponse::SqliteExecuteOk(
					protocol::SqliteExecuteOk {
						result: protocol::SqliteExecuteResult {
							columns: Vec::new(),
							rows: Vec::new(),
							changes: 1,
							last_insert_row_id: Some(1),
						},
					},
				);
			}
			if sql.starts_with("DELETE FROM _rivet_schedule_events WHERE event_id = ?") {
				let removed = req
					.params
					.as_ref()
					.and_then(|params| params.first())
					.and_then(|param| match param {
						protocol::SqliteBindParam::SqliteValueText(v) => {
							self.rows.remove(v.value.as_str()).map(|_| 1i64)
						}
						_ => None,
					})
					.unwrap_or(0);
				return protocol::SqliteExecuteResponse::SqliteExecuteOk(
					protocol::SqliteExecuteOk {
						result: protocol::SqliteExecuteResult {
							columns: Vec::new(),
							rows: Vec::new(),
							changes: removed,
							last_insert_row_id: None,
						},
					},
				);
			}
			if sql.starts_with(
				"SELECT MIN(trigger_at) FROM _rivet_schedule_events WHERE trigger_at > ?",
			) {
				let now_ms = req
					.params
					.as_ref()
					.and_then(|params| params.first())
					.and_then(|param| match param {
						protocol::SqliteBindParam::SqliteValueInteger(v) => Some(v.value),
						_ => None,
					})
					.unwrap_or(0);
				let min_ts = self.rows.values().copied().filter(|ts| *ts > now_ms).min();
				let val = match min_ts {
					Some(value) => protocol::SqliteColumnValue::SqliteValueInteger(
						protocol::SqliteValueInteger { value },
					),
					None => protocol::SqliteColumnValue::SqliteValueNull,
				};
				return protocol::SqliteExecuteResponse::SqliteExecuteOk(
					protocol::SqliteExecuteOk {
						result: protocol::SqliteExecuteResult {
							columns: vec!["MIN(trigger_at)".to_owned().into()],
							rows: vec![vec![val]],
							changes: 0,
							last_insert_row_id: None,
						},
					},
				);
			}
			if sql.starts_with("SELECT MIN(trigger_at) FROM _rivet_schedule_events") {
				let min_ts = self.rows.values().copied().min();
				let val = match min_ts {
					Some(value) => protocol::SqliteColumnValue::SqliteValueInteger(
						protocol::SqliteValueInteger { value },
					),
					None => protocol::SqliteColumnValue::SqliteValueNull,
				};
				return protocol::SqliteExecuteResponse::SqliteExecuteOk(
					protocol::SqliteExecuteOk {
						result: protocol::SqliteExecuteResult {
							columns: vec!["MIN(trigger_at)".to_owned().into()],
							rows: vec![vec![val]],
							changes: 0,
							last_insert_row_id: None,
						},
					},
				);
			}
			// Other housekeeping statements (e.g. recover_interrupted_schedule_history)
			protocol::SqliteExecuteResponse::SqliteExecuteOk(protocol::SqliteExecuteOk {
				result: protocol::SqliteExecuteResult {
					columns: Vec::new(),
					rows: Vec::new(),
					changes: 0,
					last_insert_row_id: None,
				},
			})
		}
	}

	#[test]
	fn alarm_sync_state_tracks_confirmation_and_deduplication_invariants() {
		let mut state = AlarmSyncState::default();
		// Fresh generation: skipping an unchanged clear is safe, but a concrete deadline is
		// never confirmed until pushed and acknowledged by the engine.
		assert!(state.is_confirmed(None));
		assert!(!state.is_confirmed(Some(1_000)));

		// A best-effort push records last_pushed without marking it confirmed.
		let seq1 = state.record_push(Some(1_000));
		assert!(state.matches_last_pushed(Some(1_000)));
		assert!(!state.is_confirmed(Some(1_000)));

		// Engine acknowledgement confirms that exact deadline.
		state.record_ack(seq1, Some(1_000));
		assert!(state.is_confirmed(Some(1_000)));
		assert!(!state.is_confirmed(Some(2_000)));
		assert!(!state.is_confirmed(None));

		// A subsequent unacknowledged push invalidates confirmation of the earlier deadline.
		let seq2 = state.record_push(None);
		assert!(!state.is_confirmed(Some(1_000)));
		assert!(!state.is_confirmed(None));
		state.record_ack(seq2, None);
		assert!(state.is_confirmed(None));

		// Resetting for a new generation invalidates prior state and ignores stale ACKs.
		let stale_seq = state.record_push(Some(5_000));
		state.reset_for_generation();
		assert!(state.is_confirmed(None));
		assert!(!state.is_confirmed(Some(5_000)));
		let fresh_seq = state.record_push(Some(6_000));
		state.record_ack(stale_seq, Some(5_000));
		assert!(!state.is_confirmed(Some(5_000)));
		assert!(!state.is_confirmed(Some(6_000)));
		state.record_ack(fresh_seq, Some(6_000));
		assert!(state.is_confirmed(Some(6_000)));
	}

	#[tokio::test]
	async fn confirmed_one_shot_fails_when_engine_dies_before_alarm_ack() {
		let (handle, mut envoy_rx) = make_mock_envoy();
		let ctx = make_actor_ctx(&handle, "actor-repro-6128");
		let table = Arc::new(StdMutex::new(MockScheduleTable::default()));
		let engine_durable_alarm: Arc<StdMutex<Option<i64>>> = Arc::new(StdMutex::new(None));
		let table_clone = table.clone();

		let engine_task = tokio::spawn(async move {
			while let Some(msg) = envoy_rx.recv().await {
				match msg {
					ToEnvoyMessage::RemoteSqliteRequest {
						request: RemoteSqliteRequest::Execute(req),
						response_tx,
						..
					} => {
						let resp = table_clone.lock().unwrap().handle_execute(req);
						let _ = response_tx.send(Ok(RemoteSqliteResponseEnvelope {
							session: 1,
							response: RemoteSqliteResponse::Execute(resp),
						}));
					}
					ToEnvoyMessage::SetAlarm {
						ack_tx,
						delivery_tx,
						..
					} => {
						if let Some(tx) = ack_tx {
							let _ = tx.send(());
						}
						// Engine died before committing EventActorSetAlarm and outage exceeded
						// node_lost_threshold -> envoy stops as Lost and fails delivery_tx.
						if let Some(tx) = delivery_tx {
							let _ = tx.send(Err(anyhow::anyhow!(EnvoyShutdownError)));
						}
						break;
					}
					_ => {}
				}
			}
		});

		let schedule_result = ctx.after(Duration::from_secs(5), "fire", b"payload").await;
		let _ = engine_task.await;

		assert!(
			schedule_result.is_err(),
			"c.schedule.after() must NOT return Ok(id) when the engine never acknowledged EventActorSetAlarm"
		);
		assert_eq!(*engine_durable_alarm.lock().unwrap(), None);
	}

	#[tokio::test]
	async fn confirmed_one_shot_waits_for_engine_ack_and_survives_outage_without_waking_idle_actors()
	 {
		let (handle, mut envoy_rx) = make_mock_envoy();
		let scheduled_ctx = make_actor_ctx(&handle, "actor-scheduled");
		let _idle_ctx = make_actor_ctx(&handle, "actor-idle");

		let table = Arc::new(StdMutex::new(MockScheduleTable::default()));
		let durable_alarms: Arc<StdMutex<BTreeMap<String, Option<i64>>>> =
			Arc::new(StdMutex::new(BTreeMap::new()));
		let (alarm_received_tx, alarm_received_rx) = oneshot::channel();
		let (release_ack_tx, release_ack_rx) = oneshot::channel::<()>();

		let table_clone = table.clone();
		let durable_alarms_clone = durable_alarms.clone();
		let engine_task = tokio::spawn(async move {
			let mut alarm_received_tx = Some(alarm_received_tx);
			let mut release_ack_rx = Some(release_ack_rx);
			while let Some(msg) = envoy_rx.recv().await {
				match msg {
					ToEnvoyMessage::RemoteSqliteRequest {
						request: RemoteSqliteRequest::Execute(req),
						response_tx,
						..
					} => {
						let resp = table_clone.lock().unwrap().handle_execute(req);
						let _ = response_tx.send(Ok(RemoteSqliteResponseEnvelope {
							session: 1,
							response: RemoteSqliteResponse::Execute(resp),
						}));
					}
					ToEnvoyMessage::SetAlarm {
						actor_id,
						alarm_ts,
						ack_tx,
						delivery_tx,
						..
					} => {
						if let Some(tx) = ack_tx {
							let _ = tx.send(());
						}
						if let Some(tx) = alarm_received_tx.take() {
							let _ = tx.send(alarm_ts);
						}
						if let Some(rx) = release_ack_rx.take() {
							let _ = rx.await;
						}
						// Engine durably commits AlarmTimeout before acknowledging the event.
						durable_alarms_clone
							.lock()
							.unwrap()
							.insert(actor_id, alarm_ts);
						if let Some(tx) = delivery_tx {
							let _ = tx.send(Ok(()));
						}
						break;
					}
					_ => {}
				}
			}
		});

		let mut schedule_fut = Box::pin(scheduled_ctx.at(1_700_000_005_000, "fire", b"payload"));

		// Drive the future until the engine receives EventActorSetAlarm, and verify it does NOT
		// confirm before the engine acknowledges the alarm.
		let received_ts = tokio::select! {
			res = &mut schedule_fut => panic!("at() confirmed prematurely before engine ACK: {res:?}"),
			ts = alarm_received_rx => ts.expect("alarm received"),
		};
		assert_eq!(received_ts, Some(1_700_000_005_000));
		assert!(
			tokio::time::timeout(Duration::from_millis(30), &mut schedule_fut)
				.await
				.is_err(),
			"at() must stay pending until engine sends ToEnvoyAckEvents"
		);

		// Engine commits alarm and sends ToEnvoyAckEvents.
		let _ = release_ack_tx.send(());
		let event_id = tokio::time::timeout(Duration::from_secs(2), schedule_fut)
			.await
			.expect("at() should complete after engine ACK")
			.expect("at() should succeed");
		assert!(!event_id.is_empty());
		let _ = engine_task.await;

		// After an engine outage > node_lost_threshold and restart, only the scheduled actor
		// holds a durable alarm; the unrelated idle actor has no alarm and is never woken.
		let alarms = durable_alarms.lock().unwrap();
		assert_eq!(
			alarms.get("actor-scheduled"),
			Some(&Some(1_700_000_005_000))
		);
		assert!(!alarms.contains_key("actor-idle"));
	}

	#[tokio::test]
	async fn confirmed_later_schedule_skips_round_trip_while_earlier_and_cancel_confirm() {
		let (handle, mut envoy_rx) = make_mock_envoy();
		let ctx = make_actor_ctx(&handle, "actor-dedup");
		let table = Arc::new(StdMutex::new(MockScheduleTable::default()));
		let pushed_alarms: Arc<StdMutex<Vec<Option<i64>>>> = Arc::new(StdMutex::new(Vec::new()));

		let table_clone = table.clone();
		let pushed_clone = pushed_alarms.clone();
		let engine_task = tokio::spawn(async move {
			while let Some(msg) = envoy_rx.recv().await {
				match msg {
					ToEnvoyMessage::RemoteSqliteRequest {
						request: RemoteSqliteRequest::Execute(req),
						response_tx,
						..
					} => {
						let resp = table_clone.lock().unwrap().handle_execute(req);
						let _ = response_tx.send(Ok(RemoteSqliteResponseEnvelope {
							session: 1,
							response: RemoteSqliteResponse::Execute(resp),
						}));
					}
					ToEnvoyMessage::SetAlarm {
						alarm_ts,
						ack_tx,
						delivery_tx,
						..
					} => {
						pushed_clone.lock().unwrap().push(alarm_ts);
						if let Some(tx) = ack_tx {
							let _ = tx.send(());
						}
						if let Some(tx) = delivery_tx {
							let _ = tx.send(Ok(()));
						}
					}
					_ => {}
				}
			}
		});

		let id_mid = ctx.at(20_000, "mid", b"").await.expect("mid");
		// Later deadline keeps earliest at 20_000, which is already confirmed -> 0 extra pushes.
		let _id_late = ctx.at(30_000, "late", b"").await.expect("late");
		// Earlier deadline updates earliest to 10_000 -> must push & confirm.
		let id_early = ctx.at(10_000, "early", b"").await.expect("early");
		// Cancelling earliest moves next alarm back to 20_000 -> must push & confirm.
		assert!(ctx.cancel_schedule(&id_early).await.expect("cancel early"));
		// Cancelling mid moves next alarm to 30_000 -> must push & confirm.
		assert!(ctx.cancel_schedule(&id_mid).await.expect("cancel mid"));

		drop(ctx);
		drop(handle);
		let _ = engine_task.await;

		assert_eq!(
			*pushed_alarms.lock().unwrap(),
			vec![Some(20_000), Some(10_000), Some(20_000), Some(30_000)]
		);
	}

	#[tokio::test]
	async fn best_effort_init_alarm_does_not_bypass_confirmed_schedule_ack() {
		let (handle, mut envoy_rx) = make_mock_envoy();
		let ctx = make_actor_ctx(&handle, "actor-init-then-schedule");
		let table = Arc::new(StdMutex::new(MockScheduleTable::default()));
		// Pre-populate an existing future schedule row before startup `init_alarms`.
		let future_ts = super::system_now_timestamp_ms() + 60_000;
		table
			.lock()
			.unwrap()
			.rows
			.insert("existing-row".to_owned(), future_ts);
		let confirmed_pushes = Arc::new(AtomicUsize::new(0));
		let best_effort_pushes = Arc::new(AtomicUsize::new(0));

		let table_clone = table.clone();
		let confirmed_clone = confirmed_pushes.clone();
		let best_effort_clone = best_effort_pushes.clone();
		let engine_task = tokio::spawn(async move {
			while let Some(msg) = envoy_rx.recv().await {
				match msg {
					ToEnvoyMessage::RemoteSqliteRequest {
						request: RemoteSqliteRequest::Execute(req),
						response_tx,
						..
					} => {
						let resp = table_clone.lock().unwrap().handle_execute(req);
						let _ = response_tx.send(Ok(RemoteSqliteResponseEnvelope {
							session: 1,
							response: RemoteSqliteResponse::Execute(resp),
						}));
					}
					ToEnvoyMessage::SetAlarm {
						ack_tx,
						delivery_tx,
						..
					} => {
						if let Some(tx) = ack_tx {
							let _ = tx.send(());
						}
						if let Some(tx) = delivery_tx {
							confirmed_clone.fetch_add(1, Ordering::SeqCst);
							let _ = tx.send(Ok(()));
						} else {
							best_effort_clone.fetch_add(1, Ordering::SeqCst);
						}
					}
					_ => {}
				}
			}
		});

		// Startup best-effort push sets `last_pushed = Some(future_ts)` without awaiting ACK.
		ctx.init_alarms().await;
		// Adding a later schedule keeps `next_alarm == Some(future_ts)`, which was NOT confirmed
		// by the engine yet, so `at()` MUST perform a confirmed push and await engine ACK.
		ctx.at(future_ts + 60_000, "later", b"")
			.await
			.expect("later schedule confirmed");

		drop(ctx);
		drop(handle);
		let _ = engine_task.await;

		assert_eq!(best_effort_pushes.load(Ordering::SeqCst), 1);
		assert_eq!(confirmed_pushes.load(Ordering::SeqCst), 1);
	}
}
