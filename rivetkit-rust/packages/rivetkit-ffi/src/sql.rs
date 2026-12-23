//! SQLite entry points over the actor's database and transactions. Every
//! operation is submitted and completes with an `RK_OP_SQL_RESULT` or
//! `RK_OP_SQL_RESULTS` payload.

use std::sync::Arc;
use std::time::Duration;

use rivetkit_core::sqlite::{BindParam, SqliteBatchStatement, SqliteDb, SqliteTransaction};

use crate::actor_ctx::get_ctx;
use crate::cq::CompletionQueue;
use crate::handles::HandleKind;
use crate::payloads::{
	OpResult, rk_sql_value, rk_sql_value_kind, sql_result_from_execute, sql_result_from_query,
};
use crate::registry::submit;
use crate::runtime::{enter, rk_runtime};
use crate::types::{FfiError, rk_error, rk_status, rk_str};

pub(crate) struct FfiSqlTransaction {
	tx: SqliteTransaction,
	cq: Arc<CompletionQueue>,
}

#[repr(C)]
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug)]
pub struct rk_sql_statement {
	pub sql: rk_str,
	pub params: *const rk_sql_value,
	pub param_count: usize,
}

unsafe fn bind_params(
	params: *const rk_sql_value,
	count: usize,
) -> Result<Option<Vec<BindParam>>, FfiError> {
	if count == 0 {
		return Ok(None);
	}
	if params.is_null() {
		return Err(FfiError::invalid_arg("params is null"));
	}
	let mut bound = Vec::with_capacity(count);
	// SAFETY: the caller promises `count` readable entries.
	for value in unsafe { std::slice::from_raw_parts(params, count) } {
		bound.push(match value.kind {
			rk_sql_value_kind::RK_SQL_NULL => BindParam::Null,
			rk_sql_value_kind::RK_SQL_INTEGER => BindParam::Integer(value.integer),
			rk_sql_value_kind::RK_SQL_FLOAT => BindParam::Float(value.real),
			rk_sql_value_kind::RK_SQL_TEXT => {
				// SAFETY: views are readable for the call.
				let bytes = unsafe { value.bytes.to_vec() };
				BindParam::Text(
					String::from_utf8(bytes)
						.map_err(|_| FfiError::invalid_arg("text parameter is not valid UTF-8"))?,
				)
			}
			// SAFETY: views are readable for the call.
			rk_sql_value_kind::RK_SQL_BLOB => BindParam::Blob(unsafe { value.bytes.to_vec() }),
		});
	}
	Ok(Some(bound))
}

fn db_for(runtime: &rk_runtime, ctx: u64) -> Result<(SqliteDb, Arc<CompletionQueue>), FfiError> {
	let ctx = get_ctx(runtime, ctx)?;
	Ok((ctx.ctx.sql().clone(), Arc::clone(&ctx.cq)))
}

/// Runs a script of one or more statements without parameters; the result
/// carries the last statement's rows.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_sql_exec(
	runtime: *mut rk_runtime,
	ctx: u64,
	sql: rk_str,
	user_data: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let (db, cq) = db_for(runtime, ctx)?;
		// SAFETY: the caller promises the view is readable for the call.
		let sql = unsafe { sql.to_string()? };
		submit(runtime, cq, user_data, async move {
			let result = db.exec(sql).await?;
			Ok(OpResult::Sql(sql_result_from_query(result)))
		});
		Ok(())
	})
}

/// Runs one read statement with parameters.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_sql_query(
	runtime: *mut rk_runtime,
	ctx: u64,
	sql: rk_str,
	params: *const rk_sql_value,
	param_count: usize,
	user_data: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let (db, cq) = db_for(runtime, ctx)?;
		// SAFETY: the caller promises the views are readable for the call.
		let sql = unsafe { sql.to_string()? };
		let params = unsafe { bind_params(params, param_count)? };
		submit(runtime, cq, user_data, async move {
			let result = db.query(sql, params).await?;
			Ok(OpResult::Sql(sql_result_from_query(result)))
		});
		Ok(())
	})
}

/// Runs one statement with parameters and returns its rows, change count
/// and last insert row id.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_sql_execute(
	runtime: *mut rk_runtime,
	ctx: u64,
	sql: rk_str,
	params: *const rk_sql_value,
	param_count: usize,
	user_data: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let (db, cq) = db_for(runtime, ctx)?;
		// SAFETY: the caller promises the views are readable for the call.
		let sql = unsafe { sql.to_string()? };
		let params = unsafe { bind_params(params, param_count)? };
		submit(runtime, cq, user_data, async move {
			let result = db.execute(sql, params).await?;
			Ok(OpResult::Sql(sql_result_from_execute(result)))
		});
		Ok(())
	})
}

/// Runs one write statement; the result carries the change count only.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_sql_run(
	runtime: *mut rk_runtime,
	ctx: u64,
	sql: rk_str,
	params: *const rk_sql_value,
	param_count: usize,
	user_data: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let (db, cq) = db_for(runtime, ctx)?;
		// SAFETY: the caller promises the views are readable for the call.
		let sql = unsafe { sql.to_string()? };
		let params = unsafe { bind_params(params, param_count)? };
		submit(runtime, cq, user_data, async move {
			let result = db.run(sql, params).await?;
			Ok(OpResult::Int(result.changes))
		});
		Ok(())
	})
}

/// Runs several statements atomically; the result carries one SQL result per
/// statement.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_sql_execute_batch(
	runtime: *mut rk_runtime,
	ctx: u64,
	statements: *const rk_sql_statement,
	count: usize,
	user_data: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let (db, cq) = db_for(runtime, ctx)?;
		if count > 0 && statements.is_null() {
			return Err(FfiError::invalid_arg("statements is null"));
		}
		let mut batch = Vec::with_capacity(count);
		if count > 0 {
			// SAFETY: the caller promises `count` readable entries.
			for statement in unsafe { std::slice::from_raw_parts(statements, count) } {
				// SAFETY: views are readable for the call.
				batch.push(SqliteBatchStatement {
					sql: unsafe { statement.sql.to_string()? },
					params: unsafe { bind_params(statement.params, statement.param_count)? },
				});
			}
		}
		submit(runtime, cq, user_data, async move {
			let results = db.execute_batch(batch).await?;
			Ok(OpResult::Sqls(
				results.into_iter().map(sql_result_from_execute).collect(),
			))
		});
		Ok(())
	})
}

/// Opens a manual transaction; completes with an `RK_OP_HANDLE` naming the
/// transaction. `timeout_ms` of zero takes core's default; a non-empty
/// `name` labels it in profiling.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_sql_begin_transaction(
	runtime: *mut rk_runtime,
	ctx: u64,
	timeout_ms: u64,
	name: rk_str,
	user_data: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let (db, cq) = db_for(runtime, ctx)?;
		// SAFETY: the caller promises the view is readable for the call.
		let name = unsafe { name.to_string()? };
		let timeout = (timeout_ms > 0).then(|| Duration::from_millis(timeout_ms));
		let slab = Arc::clone(&runtime.slab);
		let result_cq = Arc::clone(&cq);
		submit(runtime, cq, user_data, async move {
			let tx = if name.is_empty() {
				db.begin_transaction(timeout).await?
			} else {
				db.begin_named_transaction(Some(&name), timeout).await?
			};
			let handle = slab.insert(
				HandleKind::SqlTransaction,
				Arc::new(FfiSqlTransaction { tx, cq: result_cq }),
			);
			Ok(OpResult::Handle(handle))
		});
		Ok(())
	})
}

fn get_tx(runtime: &rk_runtime, tx: u64) -> Result<Arc<FfiSqlTransaction>, FfiError> {
	runtime
		.slab
		.get::<FfiSqlTransaction>(tx, HandleKind::SqlTransaction)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_sql_tx_exec(
	runtime: *mut rk_runtime,
	tx: u64,
	sql: rk_str,
	user_data: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let tx = get_tx(runtime, tx)?;
		// SAFETY: the caller promises the view is readable for the call.
		let sql = unsafe { sql.to_string()? };
		let cq = Arc::clone(&tx.cq);
		submit(runtime, cq, user_data, async move {
			let result = tx.tx.exec(sql).await?;
			Ok(OpResult::Sql(sql_result_from_query(result)))
		});
		Ok(())
	})
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_sql_tx_execute(
	runtime: *mut rk_runtime,
	tx: u64,
	sql: rk_str,
	params: *const rk_sql_value,
	param_count: usize,
	user_data: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let tx = get_tx(runtime, tx)?;
		// SAFETY: the caller promises the views are readable for the call.
		let sql = unsafe { sql.to_string()? };
		let params = unsafe { bind_params(params, param_count)? };
		let cq = Arc::clone(&tx.cq);
		submit(runtime, cq, user_data, async move {
			let result = tx.tx.execute(sql, params).await?;
			Ok(OpResult::Sql(sql_result_from_execute(result)))
		});
		Ok(())
	})
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_sql_tx_commit(
	runtime: *mut rk_runtime,
	tx: u64,
	user_data: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let tx = get_tx(runtime, tx)?;
		let cq = Arc::clone(&tx.cq);
		submit(runtime, cq, user_data, async move {
			tx.tx.commit().await?;
			Ok(OpResult::Unit)
		});
		Ok(())
	})
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_sql_tx_rollback(
	runtime: *mut rk_runtime,
	tx: u64,
	user_data: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let tx = get_tx(runtime, tx)?;
		let cq = Arc::clone(&tx.cq);
		submit(runtime, cq, user_data, async move {
			tx.tx.rollback().await?;
			Ok(OpResult::Unit)
		});
		Ok(())
	})
}

/// Releases the transaction handle. Commit or roll back first; a released
/// transaction that is still open expires on core's timeout.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_sql_tx_release(
	runtime: *mut rk_runtime,
	tx: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		runtime
			.slab
			.remove::<FfiSqlTransaction>(tx, HandleKind::SqlTransaction)?;
		Ok(())
	})
}
