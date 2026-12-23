//! Actor context entry points: identity getters, lifecycle requests, work
//! regions, broadcast and connection access.

use std::sync::Arc;

use parking_lot::Mutex;
use rivetkit_core::{ActorContext, ActorWorkRegion, KeepAwakeRegion};
use tokio::sync::oneshot;

use crate::conn::FfiConn;
use crate::cq::CompletionQueue;
use crate::handles::HandleKind;
use crate::payloads::OpResult;
use crate::registry::submit;
use crate::runtime::{enter, rk_runtime};
use crate::types::{FfiError, rk_buffer, rk_bytes, rk_error, rk_status, rk_str, write_buffer};

/// The slab value behind `rk_actor_ctx` handles: the core context plus the
/// queue its operations complete on.
pub(crate) struct FfiActorContext {
	pub(crate) ctx: ActorContext,
	pub(crate) cq: Arc<CompletionQueue>,
}

/// A region the host holds open: a keep-awake region, a registered task or a
/// wait-until task. Ending it releases core's bookkeeping.
pub(crate) struct FfiRegion {
	// Forced-sync: ended from a plain C entry point exactly once.
	kind: Mutex<Option<RegionKind>>,
}

enum RegionKind {
	KeepAwake(KeepAwakeRegion),
	Work(ActorWorkRegion),
	Task(oneshot::Sender<()>),
}

pub(crate) fn get_ctx(runtime: &rk_runtime, ctx: u64) -> Result<Arc<FfiActorContext>, FfiError> {
	runtime
		.slab
		.get::<FfiActorContext>(ctx, HandleKind::ActorContext)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_actor_ctx_actor_id(
	runtime: *mut rk_runtime,
	ctx: u64,
	out: *mut *mut rk_buffer,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let ctx = get_ctx(runtime, ctx)?;
		write_buffer(out, ctx.ctx.actor_id().as_bytes().to_vec())
	})
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_actor_ctx_name(
	runtime: *mut rk_runtime,
	ctx: u64,
	out: *mut *mut rk_buffer,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let ctx = get_ctx(runtime, ctx)?;
		write_buffer(out, ctx.ctx.name().as_bytes().to_vec())
	})
}

/// The actor key as a JSON array of strings and numbers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_actor_ctx_key_json(
	runtime: *mut rk_runtime,
	ctx: u64,
	out: *mut *mut rk_buffer,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let ctx = get_ctx(runtime, ctx)?;
		let json = crate::payloads::key_json(ctx.ctx.key()).into_bytes();
		write_buffer(out, json)
	})
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_actor_ctx_region(
	runtime: *mut rk_runtime,
	ctx: u64,
	out: *mut *mut rk_buffer,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let ctx = get_ctx(runtime, ctx)?;
		write_buffer(out, ctx.ctx.region().as_bytes().to_vec())
	})
}

/// The engine endpoint, namespace, pool and optional token this actor's
/// envoy uses, as JSON: `{"endpoint","namespace","poolName","token"?}`.
/// Fails with `actor.not_configured` before the envoy is wired.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_actor_ctx_client_config_json(
	runtime: *mut rk_runtime,
	ctx: u64,
	out: *mut *mut rk_buffer,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let ctx = get_ctx(runtime, ctx)?;
		let not_configured = |component: &str| {
			rivetkit_core::error::ActorRuntime::NotConfigured {
				component: component.to_owned(),
			}
			.build()
		};
		let json = serde_json::json!({
			"endpoint": ctx.ctx.client_endpoint().ok_or_else(|| not_configured("actor client endpoint"))?,
			"namespace": ctx.ctx.client_namespace().ok_or_else(|| not_configured("actor client namespace"))?,
			"poolName": ctx.ctx.client_pool_name().ok_or_else(|| not_configured("actor client pool name"))?,
			"token": ctx.ctx.client_token(),
		});
		write_buffer(out, serde_json::to_vec(&json).map_err(anyhow::Error::from)?)
	})
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_actor_ctx_sleep(
	runtime: *mut rk_runtime,
	ctx: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let ctx = get_ctx(runtime, ctx)?;
		ctx.ctx.sleep()?;
		Ok(())
	})
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_actor_ctx_destroy(
	runtime: *mut rk_runtime,
	ctx: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let ctx = get_ctx(runtime, ctx)?;
		ctx.ctx.destroy()?;
		Ok(())
	})
}

/// Stops the actor with an error the engine records as a crash.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_actor_ctx_stop_with_error(
	runtime: *mut rk_runtime,
	ctx: u64,
	message: rk_str,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let ctx = get_ctx(runtime, ctx)?;
		// SAFETY: the caller promises the view is readable for the call.
		let message = unsafe { message.to_string()? };
		ctx.ctx.stop_with_error(message)?;
		Ok(())
	})
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_actor_ctx_aborted(
	runtime: *mut rk_runtime,
	ctx: u64,
	out: *mut bool,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		if out.is_null() {
			return Err(FfiError::invalid_arg("out is null"));
		}
		let ctx = get_ctx(runtime, ctx)?;
		let aborted = ctx.ctx.actor_aborted()
			|| ctx
				.ctx
				.callback_state()
				.is_some_and(|state| state.dispatch_aborted());
		// SAFETY: writable slot supplied by the caller.
		unsafe { *out = aborted };
		Ok(())
	})
}

/// Holds the actor awake until `rk_region_end`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_actor_ctx_keep_awake_begin(
	runtime: *mut rk_runtime,
	ctx: u64,
	out: *mut u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		if out.is_null() {
			return Err(FfiError::invalid_arg("out is null"));
		}
		let ctx = get_ctx(runtime, ctx)?;
		let region = ctx.ctx.keep_awake_region();
		let handle = runtime.slab.insert(
			HandleKind::Task,
			Arc::new(FfiRegion {
				kind: Mutex::new(Some(RegionKind::KeepAwake(region))),
			}),
		);
		// SAFETY: writable slot supplied by the caller.
		unsafe { *out = handle };
		Ok(())
	})
}

/// Registers host work that shutdown drains: the actor's sleep or destroy
/// waits (within the grace period) for `rk_region_end`. The region does
/// not keep the actor awake on its own.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_actor_ctx_task_begin(
	runtime: *mut rk_runtime,
	ctx: u64,
	out: *mut u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		if out.is_null() {
			return Err(FfiError::invalid_arg("out is null"));
		}
		let ctx = get_ctx(runtime, ctx)?;
		let (tx, rx) = oneshot::channel::<()>();
		ctx.ctx.register_task(async move {
			let _ = rx.await;
		});
		let handle = runtime.slab.insert(
			HandleKind::Task,
			Arc::new(FfiRegion {
				kind: Mutex::new(Some(RegionKind::Task(tx))),
			}),
		);
		// SAFETY: writable slot supplied by the caller.
		unsafe { *out = handle };
		Ok(())
	})
}

/// Like `rk_actor_ctx_task_begin` but tracked as public `waitUntil` work,
/// which also keeps the actor awake.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_actor_ctx_wait_until_begin(
	runtime: *mut rk_runtime,
	ctx: u64,
	out: *mut u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		if out.is_null() {
			return Err(FfiError::invalid_arg("out is null"));
		}
		let ctx = get_ctx(runtime, ctx)?;
		let (tx, rx) = oneshot::channel::<()>();
		ctx.ctx.wait_until(async move {
			let _ = rx.await;
		});
		let region = ctx
			.ctx
			.begin_work_region(rivetkit_core::ActorWorkKind::KeepAwake);
		let handle = runtime.slab.insert(
			HandleKind::Task,
			Arc::new(FfiRegion {
				kind: Mutex::new(Some(RegionKind::Work(region))),
			}),
		);
		// The wait-until future resolves when the region ends; keep its sender
		// alive until then by parking it beside the region.
		let region_handle = runtime.slab.get::<FfiRegion>(handle, HandleKind::Task)?;
		let mut guard = region_handle.kind.lock();
		if let Some(RegionKind::Work(_)) = guard.as_ref() {
			// Swap in a task-shaped region that releases both on end.
			let work = guard.take();
			*guard = Some(RegionKind::Task(tx));
			drop(work);
		}
		// SAFETY: writable slot supplied by the caller.
		unsafe { *out = handle };
		Ok(())
	})
}

/// Ends a region from `keep_awake_begin`, `task_begin` or `wait_until_begin`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_region_end(
	runtime: *mut rk_runtime,
	region: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let region = runtime.slab.remove::<FfiRegion>(region, HandleKind::Task)?;
		let kind = region.kind.lock().take();
		match kind {
			Some(RegionKind::KeepAwake(region)) => drop(region),
			Some(RegionKind::Work(region)) => drop(region),
			Some(RegionKind::Task(tx)) => {
				let _ = tx.send(());
			}
			None => {}
		}
		Ok(())
	})
}

/// Sends an event to every connection subscribed to `name`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_actor_ctx_broadcast(
	runtime: *mut rk_runtime,
	ctx: u64,
	name: rk_str,
	args: rk_bytes,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let ctx = get_ctx(runtime, ctx)?;
		// SAFETY: the caller promises the views are readable for the call.
		let name = unsafe { name.to_string()? };
		let args = unsafe { args.to_vec() };
		ctx.ctx.broadcast(&name, &args);
		Ok(())
	})
}

/// Sets or clears (`timestamp_ms` below zero) the actor's alarm.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_actor_ctx_set_alarm(
	runtime: *mut rk_runtime,
	ctx: u64,
	timestamp_ms: i64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let ctx = get_ctx(runtime, ctx)?;
		let timestamp = (timestamp_ms >= 0).then_some(timestamp_ms);
		ctx.ctx.set_alarm(timestamp)?;
		Ok(())
	})
}

/// The live connections as JSON: `[{"id","hibernatable"}]`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_actor_ctx_conns_json(
	runtime: *mut rk_runtime,
	ctx: u64,
	out: *mut *mut rk_buffer,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let ctx = get_ctx(runtime, ctx)?;
		let conns: Vec<serde_json::Value> = ctx
			.ctx
			.conns()
			.map(|conn| {
				serde_json::json!({
					"id": conn.id(),
					"hibernatable": conn.is_hibernatable(),
				})
			})
			.collect();
		write_buffer(
			out,
			serde_json::to_vec(&conns).map_err(anyhow::Error::from)?,
		)
	})
}

/// A handle for the live connection with `id`, or `RK_STATUS_NOT_FOUND`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_actor_ctx_conn(
	runtime: *mut rk_runtime,
	ctx: u64,
	id: rk_str,
	out: *mut u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		if out.is_null() {
			return Err(FfiError::invalid_arg("out is null"));
		}
		let ctx = get_ctx(runtime, ctx)?;
		// SAFETY: the caller promises the view is readable for the call.
		let id = unsafe { id.to_string()? };
		let Some(conn) = ctx.ctx.conns().find(|conn| conn.id() == id) else {
			return Err(FfiError::status(rk_status::RK_STATUS_NOT_FOUND));
		};
		let handle = runtime.slab.insert(
			HandleKind::Conn,
			Arc::new(FfiConn {
				conn,
				cq: Arc::clone(&ctx.cq),
			}),
		);
		// SAFETY: writable slot supplied by the caller.
		unsafe { *out = handle };
		Ok(())
	})
}

/// Disconnects the connection with `id`; completes with a unit result.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_actor_ctx_disconnect_conn(
	runtime: *mut rk_runtime,
	ctx: u64,
	id: rk_str,
	user_data: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let ctx = get_ctx(runtime, ctx)?;
		// SAFETY: the caller promises the view is readable for the call.
		let id = unsafe { id.to_string()? };
		let core_ctx = ctx.ctx.clone();
		submit(runtime, Arc::clone(&ctx.cq), user_data, async move {
			core_ctx.disconnect_conn(id).await?;
			Ok(OpResult::Unit)
		});
		Ok(())
	})
}

/// Releases an actor or invocation context handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_actor_ctx_release(
	runtime: *mut rk_runtime,
	ctx: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		runtime
			.slab
			.remove::<FfiActorContext>(ctx, HandleKind::ActorContext)?;
		Ok(())
	})
}
