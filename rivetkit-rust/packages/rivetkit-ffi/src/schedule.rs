//! Schedule and cron entry points over the actor context, mirroring the
//! Rust crate's `Schedule` and `Cron` wrappers. Structured results cross as
//! JSON text with camelCase fields; scheduled action arguments are base64
//! inside that JSON because they are opaque bytes.

use std::sync::Arc;
use std::time::Duration;

use rivetkit_core::actor::schedule::{CronJobInfo, ScheduleKind, ScheduledEventInfo};
use serde::Serialize;

use crate::actor_ctx::get_ctx;
use crate::cq::CompletionQueue;
use crate::payloads::OpResult;
use crate::registry::submit;
use crate::runtime::{enter, rk_runtime};
use crate::types::{FfiError, rk_bytes, rk_error, rk_status, rk_str};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ScheduledEventJson {
	id: String,
	action: String,
	/// Base64 of the scheduled action's argument bytes.
	args: String,
	run_at: i64,
}

impl From<ScheduledEventInfo> for ScheduledEventJson {
	fn from(info: ScheduledEventInfo) -> Self {
		Self {
			id: info.id,
			action: info.action,
			args: base64(&info.args),
			run_at: info.run_at,
		}
	}
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CronJobJson {
	name: String,
	kind: ScheduleKind,
	action: String,
	/// Base64 of the job's argument bytes.
	args: String,
	next_run_at: i64,
	last_run_at: Option<i64>,
	expression: Option<String>,
	timezone: Option<String>,
	interval_ms: Option<i64>,
	max_history: i64,
}

impl From<CronJobInfo> for CronJobJson {
	fn from(info: CronJobInfo) -> Self {
		Self {
			name: info.name,
			kind: info.kind,
			action: info.action,
			args: base64(&info.args),
			next_run_at: info.next_run_at,
			last_run_at: info.last_run_at,
			expression: info.expression,
			timezone: info.timezone,
			interval_ms: info.interval_ms,
			max_history: info.max_history,
		}
	}
}

/// Standard base64 with padding, so every host's standard library decodes
/// it without a dependency here.
fn base64(bytes: &[u8]) -> String {
	const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
	let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
	for chunk in bytes.chunks(3) {
		let first = u32::from(chunk[0]);
		let second = chunk.get(1).copied().map(u32::from).unwrap_or(0);
		let third = chunk.get(2).copied().map(u32::from).unwrap_or(0);
		let triple = (first << 16) | (second << 8) | third;
		out.push(TABLE[((triple >> 18) & 63) as usize] as char);
		out.push(TABLE[((triple >> 12) & 63) as usize] as char);
		if chunk.len() > 1 {
			out.push(TABLE[((triple >> 6) & 63) as usize] as char);
		} else {
			out.push('=');
		}
		if chunk.len() > 2 {
			out.push(TABLE[(triple & 63) as usize] as char);
		} else {
			out.push('=');
		}
	}
	out
}

fn json<T: Serialize>(value: &T) -> anyhow::Result<OpResult> {
	Ok(OpResult::Json(serde_json::to_string(value)?))
}

fn ctx_for(
	runtime: &rk_runtime,
	ctx: u64,
) -> Result<(rivetkit_core::ActorContext, Arc<CompletionQueue>), FfiError> {
	let ctx = get_ctx(runtime, ctx)?;
	Ok((ctx.ctx.clone(), Arc::clone(&ctx.cq)))
}

/// Schedules `action` to run after `delay_ms`; completes with `RK_OP_BYTES`
/// holding the scheduled event id.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_schedule_after(
	runtime: *mut rk_runtime,
	ctx: u64,
	delay_ms: u64,
	action: rk_str,
	args: rk_bytes,
	user_data: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let (ctx, cq) = ctx_for(runtime, ctx)?;
		// SAFETY: the caller promises the views are readable for the call.
		let action = unsafe { action.to_string()? };
		let args = unsafe { args.to_vec() };
		submit(runtime, cq, user_data, async move {
			let id = ctx
				.after(Duration::from_millis(delay_ms), &action, &args)
				.await?;
			Ok(OpResult::Bytes(id.into_bytes()))
		});
		Ok(())
	})
}

/// Schedules `action` at a unix millisecond timestamp; completes with
/// `RK_OP_BYTES` holding the scheduled event id.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_schedule_at(
	runtime: *mut rk_runtime,
	ctx: u64,
	timestamp_ms: i64,
	action: rk_str,
	args: rk_bytes,
	user_data: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let (ctx, cq) = ctx_for(runtime, ctx)?;
		// SAFETY: the caller promises the views are readable for the call.
		let action = unsafe { action.to_string()? };
		let args = unsafe { args.to_vec() };
		submit(runtime, cq, user_data, async move {
			let id = ctx.at(timestamp_ms, &action, &args).await?;
			Ok(OpResult::Bytes(id.into_bytes()))
		});
		Ok(())
	})
}

/// Completes with `RK_OP_BOOL`: whether an event was cancelled.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_schedule_cancel(
	runtime: *mut rk_runtime,
	ctx: u64,
	event_id: rk_str,
	user_data: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let (ctx, cq) = ctx_for(runtime, ctx)?;
		// SAFETY: the caller promises the view is readable for the call.
		let event_id = unsafe { event_id.to_string()? };
		submit(runtime, cq, user_data, async move {
			Ok(OpResult::Bool(ctx.cancel_schedule(&event_id).await?))
		});
		Ok(())
	})
}

/// Completes with `RK_OP_JSON`: the scheduled event object, or `null`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_schedule_get(
	runtime: *mut rk_runtime,
	ctx: u64,
	event_id: rk_str,
	user_data: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let (ctx, cq) = ctx_for(runtime, ctx)?;
		// SAFETY: the caller promises the view is readable for the call.
		let event_id = unsafe { event_id.to_string()? };
		submit(runtime, cq, user_data, async move {
			let info = ctx
				.get_scheduled_event(&event_id)
				.await?
				.map(ScheduledEventJson::from);
			json(&info)
		});
		Ok(())
	})
}

/// Completes with `RK_OP_JSON`: an array of scheduled event objects.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_schedule_list(
	runtime: *mut rk_runtime,
	ctx: u64,
	user_data: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let (ctx, cq) = ctx_for(runtime, ctx)?;
		submit(runtime, cq, user_data, async move {
			let events: Vec<ScheduledEventJson> = ctx
				.list_scheduled_events()
				.await?
				.into_iter()
				.map(ScheduledEventJson::from)
				.collect();
			json(&events)
		});
		Ok(())
	})
}

/// Creates or replaces a cron job; `timezone` defaults to UTC and
/// `max_history` to core's default when their flags are false. Completes
/// with `RK_OP_UNIT`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_cron_set(
	runtime: *mut rk_runtime,
	ctx: u64,
	name: rk_str,
	expression: rk_str,
	has_timezone: bool,
	timezone: rk_str,
	action: rk_str,
	args: rk_bytes,
	has_max_history: bool,
	max_history: i64,
	user_data: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let (ctx, cq) = ctx_for(runtime, ctx)?;
		// SAFETY: the caller promises the views are readable for the call.
		let name = unsafe { name.to_string()? };
		let expression = unsafe { expression.to_string()? };
		let timezone = if has_timezone {
			Some(unsafe { timezone.to_string()? })
		} else {
			None
		};
		let action = unsafe { action.to_string()? };
		let args = unsafe { args.to_vec() };
		let max_history = if has_max_history {
			Some(max_history)
		} else {
			None
		};
		submit(runtime, cq, user_data, async move {
			ctx.cron_set(
				&name,
				&expression,
				timezone.as_deref(),
				&action,
				&args,
				max_history,
			)
			.await?;
			Ok(OpResult::Unit)
		});
		Ok(())
	})
}

/// Creates or replaces an interval job. Completes with `RK_OP_UNIT`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_cron_every(
	runtime: *mut rk_runtime,
	ctx: u64,
	name: rk_str,
	interval_ms: i64,
	action: rk_str,
	args: rk_bytes,
	has_max_history: bool,
	max_history: i64,
	user_data: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let (ctx, cq) = ctx_for(runtime, ctx)?;
		// SAFETY: the caller promises the views are readable for the call.
		let name = unsafe { name.to_string()? };
		let action = unsafe { action.to_string()? };
		let args = unsafe { args.to_vec() };
		let max_history = if has_max_history {
			Some(max_history)
		} else {
			None
		};
		submit(runtime, cq, user_data, async move {
			ctx.cron_every(&name, interval_ms, &action, &args, max_history)
				.await?;
			Ok(OpResult::Unit)
		});
		Ok(())
	})
}

/// Completes with `RK_OP_JSON`: the cron job object, or `null`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_cron_get(
	runtime: *mut rk_runtime,
	ctx: u64,
	name: rk_str,
	user_data: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let (ctx, cq) = ctx_for(runtime, ctx)?;
		// SAFETY: the caller promises the view is readable for the call.
		let name = unsafe { name.to_string()? };
		submit(runtime, cq, user_data, async move {
			let job = ctx.cron_get(&name).await?.map(CronJobJson::from);
			json(&job)
		});
		Ok(())
	})
}

/// Completes with `RK_OP_JSON`: an array of cron job objects.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_cron_list(
	runtime: *mut rk_runtime,
	ctx: u64,
	user_data: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let (ctx, cq) = ctx_for(runtime, ctx)?;
		submit(runtime, cq, user_data, async move {
			let jobs: Vec<CronJobJson> = ctx
				.cron_list()
				.await?
				.into_iter()
				.map(CronJobJson::from)
				.collect();
			json(&jobs)
		});
		Ok(())
	})
}

/// Completes with `RK_OP_BOOL`: whether a job was deleted.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_cron_delete(
	runtime: *mut rk_runtime,
	ctx: u64,
	name: rk_str,
	user_data: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let (ctx, cq) = ctx_for(runtime, ctx)?;
		// SAFETY: the caller promises the view is readable for the call.
		let name = unsafe { name.to_string()? };
		submit(runtime, cq, user_data, async move {
			Ok(OpResult::Bool(ctx.cron_delete(&name).await?))
		});
		Ok(())
	})
}

/// Completes with `RK_OP_JSON`: an array of fire records, newest first,
/// limited to `limit` when its flag is set.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_cron_history(
	runtime: *mut rk_runtime,
	ctx: u64,
	name: rk_str,
	has_limit: bool,
	limit: i64,
	user_data: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let (ctx, cq) = ctx_for(runtime, ctx)?;
		// SAFETY: the caller promises the view is readable for the call.
		let name = unsafe { name.to_string()? };
		let limit = if has_limit { Some(limit) } else { None };
		submit(runtime, cq, user_data, async move {
			let fires = ctx.cron_history(&name, limit).await?;
			json(&fires)
		});
		Ok(())
	})
}
