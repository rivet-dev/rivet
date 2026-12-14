//! Bindings that let each Node.js or Bun worker thread reach the actor worker pool owned by
//! the main thread's registry. Every thread loads its own copy of this addon module but shares
//! the process, so a pool is found by id in a process-wide directory.

use std::sync::{Arc, LazyLock, Weak};

use napi::threadsafe_function::{
	ErrorStrategy, ThreadSafeCallContext, ThreadsafeFunction, ThreadsafeFunctionCallMode,
};
use napi::{Env, JsFunction, Status};
use rivetkit_core::registry::worker_pool::{ActorWorkerPool, ActorWorkerPoolCallbacks, WorkerId};
use scc::HashMap as SccHashMap;

use crate::{NapiInvalidArgument, napi_anyhow_error};

type WorkerIdTsfn = ThreadsafeFunction<WorkerId, ErrorStrategy::Fatal>;

/// Process-global, because the isolates of two threads share no JavaScript object through which a
/// worker thread could reach the main thread's pool.
static WORKER_POOLS: LazyLock<SccHashMap<String, Weak<ActorWorkerPool>>> =
	LazyLock::new(SccHashMap::new);

const JAVASCRIPT_MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

/// A pool listed in the process-wide directory. Dropping it removes the listing, so a worker
/// thread booting after the main registry is gone cannot attach.
pub(crate) struct ListedWorkerPool {
	pool_id: String,
	pool: Arc<ActorWorkerPool>,
}

impl ListedWorkerPool {
	pub(crate) fn list(pool: Arc<ActorWorkerPool>) -> Self {
		let pool_id = uuid::Uuid::new_v4().to_string();
		let _ = WORKER_POOLS.insert_sync(pool_id.clone(), Arc::downgrade(&pool));
		Self { pool_id, pool }
	}

	pub(crate) fn pool_id(&self) -> &str {
		&self.pool_id
	}

	pub(crate) fn pool(&self) -> &Arc<ActorWorkerPool> {
		&self.pool
	}
}

impl Drop for ListedWorkerPool {
	fn drop(&mut self) {
		WORKER_POOLS.remove_sync(&self.pool_id);
	}
}

pub(crate) fn lookup_pool(pool_id: &str) -> napi::Result<Arc<ActorWorkerPool>> {
	WORKER_POOLS
		.read_sync(pool_id, |_, pool| pool.upgrade())
		.flatten()
		.ok_or_else(|| {
			invalid_argument(
				"poolId",
				"the worker pool is shut down or belongs to another process",
			)
		})
}

/// Wraps the host's spawn and terminate functions. Both are unreferenced so they never keep
/// the main thread's event loop alive.
pub(crate) fn create_callbacks(
	env: &Env,
	spawn_worker: JsFunction,
	terminate_worker: JsFunction,
) -> napi::Result<ActorWorkerPoolCallbacks> {
	let mut spawn_worker = worker_id_tsfn(spawn_worker)?;
	spawn_worker.unref(env)?;
	let mut terminate_worker = worker_id_tsfn(terminate_worker)?;
	terminate_worker.unref(env)?;
	Ok(ActorWorkerPoolCallbacks::new(
		move |worker_id| {
			check_status(spawn_worker.call(worker_id, ThreadsafeFunctionCallMode::NonBlocking))
		},
		move |worker_id| {
			check_status(terminate_worker.call(worker_id, ThreadsafeFunctionCallMode::NonBlocking))
		},
	))
}

fn worker_id_tsfn(callback: JsFunction) -> napi::Result<WorkerIdTsfn> {
	callback.create_threadsafe_function(0, |ctx: ThreadSafeCallContext<WorkerId>| {
		Ok(vec![ctx.env.create_double(ctx.value as f64)?])
	})
}

fn check_status(status: Status) -> anyhow::Result<()> {
	if status == Status::Ok {
		Ok(())
	} else {
		anyhow::bail!("the worker thread host is unavailable: {status:?}")
	}
}

pub(crate) fn parse_worker_id(value: f64) -> napi::Result<WorkerId> {
	if !value.is_finite()
		|| value < 0.0
		|| value.fract() != 0.0
		|| value > JAVASCRIPT_MAX_SAFE_INTEGER as f64
	{
		return Err(invalid_argument(
			"workerId",
			"must be a non-negative JavaScript safe integer",
		));
	}
	Ok(value as u64)
}

fn invalid_argument(argument: &str, reason: &str) -> napi::Error {
	napi_anyhow_error(
		NapiInvalidArgument {
			argument: argument.to_owned(),
			reason: reason.to_owned(),
		}
		.build(),
	)
}
