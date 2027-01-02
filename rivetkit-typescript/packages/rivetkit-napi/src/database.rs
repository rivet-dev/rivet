use std::time::Duration;

use crate::actor_context::{StateDeltaPayload, state_deltas_from_payload};
use crate::async_promise::spawn_promise;
use crate::buffer::Buffer;
use napi::bindgen_prelude::{BigInt, Either, Null, ToNapiValue, Uint8Array, i64n};
use napi::{Env, JsObject, sys};
use napi_derive::napi;
use rivetkit_core::ActorStateTransaction as CoreActorStateTransaction;
use rivetkit_core::sqlite::{
	BindParam, ColumnValue, ExecuteResult as CoreExecuteResult, QueryResult as CoreQueryResult,
	SqliteBatchStatement as CoreSqliteBatchStatement, SqliteDb as CoreSqliteDb,
	SqliteTransaction as CoreSqliteTransaction,
};

use crate::{NapiInvalidArgument, napi_anyhow_error};

const JS_MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

#[napi]
#[derive(Clone)]
pub struct JsNativeDatabase {
	db: CoreSqliteDb,
	actor_id: Option<String>,
}

#[napi]
#[derive(Clone)]
pub struct JsSqliteTransaction {
	transaction: CoreSqliteTransaction,
}
#[napi]
#[derive(Clone)]
pub struct JsActorStateTransaction {
	transaction: CoreActorStateTransaction,
}

impl JsActorStateTransaction {
	pub(crate) fn new(transaction: CoreActorStateTransaction) -> Self {
		Self { transaction }
	}
}

impl JsNativeDatabase {
	pub(crate) fn new(db: CoreSqliteDb, actor_id: Option<String>) -> Self {
		tracing::debug!(
			class = "JsNativeDatabase",
			actor_id = actor_id.as_deref().unwrap_or("<unknown>"),
			"constructed napi class"
		);
		Self { db, actor_id }
	}
}

impl Drop for JsNativeDatabase {
	fn drop(&mut self) {
		tracing::debug!(
			class = "JsNativeDatabase",
			actor_id = self.actor_id.as_deref().unwrap_or("<unknown>"),
			"dropped napi class"
		);
	}
}

#[napi(object)]
pub struct JsBindParam {
	pub kind: String,
	pub int_value: Option<Either<f64, BigInt>>,
	pub float_value: Option<f64>,
	pub text_value: Option<String>,
	pub blob_value: Option<Buffer>,
}

#[napi(object)]
pub struct ExecuteResult {
	pub changes: i64,
}

#[napi(object, object_from_js = false)]
pub struct QueryResult {
	pub columns: Vec<String>,
	#[napi(ts_type = "Array<Array<number | bigint | string | Uint8Array | null>>")]
	pub rows: Vec<Vec<JsSqliteValue>>,
}

#[napi(object, object_from_js = false)]
pub struct NativeExecuteResult {
	pub columns: Vec<String>,
	#[napi(ts_type = "Array<Array<number | bigint | string | Uint8Array | null>>")]
	pub rows: Vec<Vec<JsSqliteValue>>,
	pub changes: i64,
	pub last_insert_row_id: Option<Either<i64, i64n>>,
}

#[napi(object)]
pub struct JsSqliteBatchStatement {
	pub sql: String,
	pub params: Option<Vec<JsBindParam>>,
}

#[napi(object)]
pub struct JsSqliteVfsMetrics {
	pub request_build_ns: f64,
	pub serialize_ns: f64,
	pub transport_ns: f64,
	pub state_update_ns: f64,
	pub total_ns: f64,
	pub commit_count: f64,
	pub page_cache_entries: f64,
	pub page_cache_weighted_size: f64,
	pub page_cache_capacity_pages: f64,
	pub write_buffer_dirty_pages: f64,
	pub db_size_pages: f64,
}

#[napi]
impl JsNativeDatabase {
	#[napi]
	pub fn take_last_kv_error(&self) -> Option<String> {
		self.db.take_last_kv_error()
	}

	#[napi]
	pub fn metrics(&self) -> Option<JsSqliteVfsMetrics> {
		self.db.metrics().map(|metrics| JsSqliteVfsMetrics {
			request_build_ns: metrics.request_build_ns as f64,
			serialize_ns: metrics.serialize_ns as f64,
			transport_ns: metrics.transport_ns as f64,
			state_update_ns: metrics.state_update_ns as f64,
			total_ns: metrics.total_ns as f64,
			commit_count: metrics.commit_count as f64,
			page_cache_entries: metrics.page_cache_entries as f64,
			page_cache_weighted_size: metrics.page_cache_weighted_size as f64,
			page_cache_capacity_pages: metrics.page_cache_capacity_pages as f64,
			write_buffer_dirty_pages: metrics.write_buffer_dirty_pages as f64,
			db_size_pages: metrics.db_size_pages as f64,
		})
	}

	#[napi(ts_return_type = "Promise<ExecuteResult>")]
	pub fn run(
		&self,
		env: Env,
		sql: String,
		params: Option<Vec<JsBindParam>>,
	) -> napi::Result<JsObject> {
		let db = self.db.clone();
		spawn_promise(env, async move {
			let params = params.map(js_bind_params_to_core).transpose()?;
			let result = db
				.run(sql, params)
				.await
				.map_err(crate::napi_anyhow_error)?;
			Ok(ExecuteResult {
				changes: result.changes,
			})
		})
	}

	#[napi(ts_return_type = "Promise<QueryResult>")]
	pub fn query(
		&self,
		env: Env,
		sql: String,
		params: Option<Vec<JsBindParam>>,
	) -> napi::Result<JsObject> {
		let db = self.db.clone();
		spawn_promise(env, async move {
			let params = params.map(js_bind_params_to_core).transpose()?;
			let result = db
				.query(sql, params)
				.await
				.map_err(crate::napi_anyhow_error)?;
			Ok(core_query_result_to_js(result))
		})
	}

	#[napi(ts_return_type = "Promise<NativeExecuteResult>")]
	pub fn execute(
		&self,
		env: Env,
		sql: String,
		params: Option<Vec<JsBindParam>>,
	) -> napi::Result<JsObject> {
		let db = self.db.clone();
		spawn_promise(env, async move {
			let params = params.map(js_bind_params_to_core).transpose()?;
			let result = db
				.execute(sql, params)
				.await
				.map_err(crate::napi_anyhow_error)?;
			Ok(core_execute_result_to_js(result))
		})
	}

	#[napi(ts_return_type = "Promise<Array<NativeExecuteResult>>")]
	pub fn execute_batch(
		&self,
		env: Env,
		statements: Vec<JsSqliteBatchStatement>,
	) -> napi::Result<JsObject> {
		let db = self.db.clone();
		spawn_promise(env, async move {
			let statements = js_batch_statements_to_core(statements)?;
			let results = db
				.execute_batch(statements)
				.await
				.map_err(crate::napi_anyhow_error)?;
			Ok(results
				.into_iter()
				.map(core_execute_result_to_js)
				.collect::<Vec<_>>())
		})
	}

	#[napi(ts_return_type = "Promise<QueryResult>")]
	pub fn exec(&self, env: Env, sql: String) -> napi::Result<JsObject> {
		let db = self.db.clone();
		spawn_promise(env, async move {
			let result = db.exec(sql).await.map_err(crate::napi_anyhow_error)?;
			Ok(core_query_result_to_js(result))
		})
	}

	#[napi(ts_return_type = "Promise<void>")]
	pub fn close(&self, env: Env) -> napi::Result<JsObject> {
		let db = self.db.clone();
		spawn_promise(env, async move {
			db.close().await.map_err(crate::napi_anyhow_error)
		})
	}

	#[napi(ts_return_type = "Promise<JsSqliteTransaction>")]
	pub fn begin_transaction(
		&self,
		env: Env,
		timeout_ms: Option<f64>,
		name: Option<String>,
	) -> napi::Result<JsObject> {
		let db = self.db.clone();
		spawn_promise(env, async move {
			let timeout = timeout_ms.map(transaction_timeout).transpose()?;
			let transaction = db
				.begin_named_transaction(name.as_deref(), timeout)
				.await
				.map_err(crate::napi_anyhow_error)?;
			Ok(JsSqliteTransaction { transaction })
		})
	}
}

#[napi]
impl JsSqliteTransaction {
	#[napi(ts_return_type = "Promise<NativeExecuteResult>")]
	pub fn execute(
		&self,
		env: Env,
		sql: String,
		params: Option<Vec<JsBindParam>>,
	) -> napi::Result<JsObject> {
		let transaction = self.transaction.clone();
		spawn_promise(env, async move {
			let params = params.map(js_bind_params_to_core).transpose()?;
			transaction
				.execute(sql, params)
				.await
				.map(core_execute_result_to_js)
				.map_err(crate::napi_anyhow_error)
		})
	}

	#[napi(ts_return_type = "Promise<QueryResult>")]
	pub fn exec(&self, env: Env, sql: String) -> napi::Result<JsObject> {
		let transaction = self.transaction.clone();
		spawn_promise(env, async move {
			transaction
				.exec(sql)
				.await
				.map(core_query_result_to_js)
				.map_err(crate::napi_anyhow_error)
		})
	}

	#[napi(ts_return_type = "Promise<void>")]
	pub fn commit(&self, env: Env) -> napi::Result<JsObject> {
		let transaction = self.transaction.clone();
		spawn_promise(env, async move {
			transaction.commit().await.map_err(crate::napi_anyhow_error)
		})
	}

	#[napi(ts_return_type = "Promise<void>")]
	pub fn rollback(&self, env: Env) -> napi::Result<JsObject> {
		let transaction = self.transaction.clone();
		spawn_promise(env, async move {
			transaction
				.rollback()
				.await
				.map_err(crate::napi_anyhow_error)
		})
	}
}

#[napi]
impl JsActorStateTransaction {
	#[napi(ts_return_type = "Promise<NativeExecuteResult>")]
	pub fn execute(
		&self,
		env: Env,
		sql: String,
		params: Option<Vec<JsBindParam>>,
	) -> napi::Result<JsObject> {
		let transaction = self.transaction.clone();
		spawn_promise(env, async move {
			let params = params.map(js_bind_params_to_core).transpose()?;
			transaction
				.execute(sql, params)
				.await
				.map(core_execute_result_to_js)
				.map_err(crate::napi_anyhow_error)
		})
	}

	#[napi(ts_return_type = "Promise<void>")]
	pub fn commit(&self, env: Env, payload: StateDeltaPayload) -> napi::Result<JsObject> {
		let transaction = self.transaction.clone();
		spawn_promise(env, async move {
			transaction
				.commit(state_deltas_from_payload(payload))
				.await
				.map_err(crate::napi_anyhow_error)
		})
	}

	#[napi(ts_return_type = "Promise<void>")]
	pub fn rollback(&self, env: Env) -> napi::Result<JsObject> {
		let transaction = self.transaction.clone();
		spawn_promise(env, async move {
			transaction
				.rollback()
				.await
				.map_err(crate::napi_anyhow_error)
		})
	}
}

pub(crate) fn transaction_timeout(timeout_ms: f64) -> napi::Result<Duration> {
	if !timeout_ms.is_finite() || timeout_ms <= 0.0 {
		return Err(napi_anyhow_error(
			NapiInvalidArgument {
				argument: "timeout".to_owned(),
				reason: "must be a positive finite number of milliseconds".to_owned(),
			}
			.build(),
		));
	}
	Duration::try_from_secs_f64(timeout_ms / 1_000.0).map_err(|_| {
		napi_anyhow_error(
			NapiInvalidArgument {
				argument: "timeout".to_owned(),
				reason: "is too large to represent".to_owned(),
			}
			.build(),
		)
	})
}

fn sqlite_integer_binding(value: Option<Either<f64, BigInt>>) -> napi::Result<BindParam> {
	match value {
		Some(Either::A(number))
			if number.fract() == 0.0 && number.abs() <= JS_MAX_SAFE_INTEGER as f64 =>
		{
			return Ok(BindParam::Integer(number as i64));
		}
		Some(Either::B(bigint)) => {
			let (integer, lossless) = bigint.get_i64();
			if lossless {
				return Ok(BindParam::Integer(integer));
			}
		}
		Some(Either::A(_)) | None => {}
	}
	Err(napi_anyhow_error(
		NapiInvalidArgument {
			argument: "intValue".to_owned(),
			reason: "expected a safe number or a signed 64-bit bigint".to_owned(),
		}
		.build(),
	))
}

fn js_bind_params_to_core(params: Vec<JsBindParam>) -> napi::Result<Vec<BindParam>> {
	params
		.into_iter()
		.map(|param| match param.kind.as_str() {
			"null" => Ok(BindParam::Null),
			"int" => sqlite_integer_binding(param.int_value),
			"float" => Ok(BindParam::Float(param.float_value.unwrap_or_default())),
			"text" => Ok(BindParam::Text(param.text_value.unwrap_or_default())),
			"blob" => Ok(BindParam::Blob(
				param.blob_value.map(Buffer::into_vec).unwrap_or_default(),
			)),
			other => Err(napi_anyhow_error(
				NapiInvalidArgument {
					argument: "kind".to_owned(),
					reason: format!("unsupported bind param kind `{other}`"),
				}
				.build(),
			)),
		})
		.collect()
}

fn js_batch_statements_to_core(
	statements: Vec<JsSqliteBatchStatement>,
) -> napi::Result<Vec<CoreSqliteBatchStatement>> {
	statements
		.into_iter()
		.map(|statement| {
			let params = statement.params.map(js_bind_params_to_core).transpose()?;
			Ok(CoreSqliteBatchStatement {
				sql: statement.sql,
				params,
			})
		})
		.collect()
}

fn core_query_result_to_js(result: CoreQueryResult) -> QueryResult {
	QueryResult {
		columns: result.columns,
		rows: result
			.rows
			.into_iter()
			.map(|row| row.into_iter().map(JsSqliteValue).collect())
			.collect(),
	}
}

fn core_execute_result_to_js(result: CoreExecuteResult) -> NativeExecuteResult {
	NativeExecuteResult {
		columns: result.columns,
		rows: result
			.rows
			.into_iter()
			.map(|row| row.into_iter().map(JsSqliteValue).collect())
			.collect(),
		changes: result.changes,
		last_insert_row_id: result.last_insert_row_id.map(sqlite_integer_to_js),
	}
}

fn sqlite_integer_to_js(value: i64) -> Either<i64, i64n> {
	if value.unsigned_abs() <= JS_MAX_SAFE_INTEGER {
		Either::A(value)
	} else {
		Either::B(i64n(value))
	}
}

/// Keep each cell in its original storage until Node materializes the result on the JS thread.
pub struct JsSqliteValue(ColumnValue);

impl ToNapiValue for JsSqliteValue {
	unsafe fn to_napi_value(env: sys::napi_env, value: Self) -> napi::Result<sys::napi_value> {
		// SAFETY: napi-rs provides the active environment. Each conversion uses that same
		// environment and consumes an owned Rust value.
		unsafe {
			match value.0 {
				ColumnValue::Null => Null::to_napi_value(env, Null),
				ColumnValue::Integer(integer) => {
					ToNapiValue::to_napi_value(env, sqlite_integer_to_js(integer))
				}
				ColumnValue::Float(real) => f64::to_napi_value(env, real),
				ColumnValue::Text(text) => String::to_napi_value(env, text),
				ColumnValue::Blob(bytes) => Uint8Array::to_napi_value(env, bytes.into()),
			}
		}
	}
}
