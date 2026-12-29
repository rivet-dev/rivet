use std::time::Duration;

use crate::actor_context::{StateDeltaPayload, state_deltas_from_payload};
use crate::async_promise::spawn_promise;
use crate::buffer::Buffer;
use napi::bindgen_prelude::{BigInt, FromNapiValue, Null, ToNapiValue};
use napi::{Env, JsObject};
use napi_derive::napi;
use rivetkit_core::ActorStateTransaction as CoreActorStateTransaction;
use rivetkit_core::sqlite::{
	BindParam, ColumnValue, ExecuteResult as CoreExecuteResult, QueryResult as CoreQueryResult,
	SqliteBatchStatement as CoreSqliteBatchStatement, SqliteDb as CoreSqliteDb,
	SqliteTransaction as CoreSqliteTransaction,
};

use crate::{NapiInvalidArgument, napi_anyhow_error};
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
	pub int_value: Option<i64>,
	/// Decimal string for a 64-bit integer that does not fit exactly in a JS number.
	pub int_string_value: Option<String>,
	pub float_value: Option<f64>,
	pub text_value: Option<String>,
	pub blob_value: Option<Buffer>,
}

#[napi(object)]
pub struct ExecuteResult {
	pub changes: i64,
}

/// A SQLite value converted for JavaScript. Integers outside the JS safe range are returned as
/// BigInt so 64-bit values round-trip exactly, and blobs are returned as buffers.
#[derive(Debug, Clone, PartialEq)]
pub enum JsSqliteValue {
	Null,
	Integer(i64),
	Float(f64),
	Text(String),
	Blob(Vec<u8>),
}

impl From<ColumnValue> for JsSqliteValue {
	fn from(value: ColumnValue) -> Self {
		match value {
			ColumnValue::Null => Self::Null,
			ColumnValue::Integer(value) => Self::Integer(value),
			ColumnValue::Float(value) => Self::Float(value),
			ColumnValue::Text(value) => Self::Text(value),
			ColumnValue::Blob(value) => Self::Blob(value),
		}
	}
}

impl FromNapiValue for JsSqliteValue {
	unsafe fn from_napi_value(
		_env: napi::sys::napi_env,
		_value: napi::sys::napi_value,
	) -> napi::Result<Self> {
		Err(napi::Error::from_reason(
			"JsSqliteValue is an output-only SQLite value",
		))
	}
}

impl ToNapiValue for JsSqliteValue {
	unsafe fn to_napi_value(
		env: napi::sys::napi_env,
		val: Self,
	) -> napi::Result<napi::sys::napi_value> {
		const JS_MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;
		match val {
			Self::Null => unsafe { <Null as ToNapiValue>::to_napi_value(env, Null) },
			Self::Integer(value)
				if (-JS_MAX_SAFE_INTEGER..=JS_MAX_SAFE_INTEGER).contains(&value) =>
			unsafe { <i64 as ToNapiValue>::to_napi_value(env, value) },
			Self::Integer(value) => unsafe {
				<BigInt as ToNapiValue>::to_napi_value(env, BigInt::from(value))
			},
			Self::Float(value) => unsafe { <f64 as ToNapiValue>::to_napi_value(env, value) },
			Self::Text(value) => unsafe { <String as ToNapiValue>::to_napi_value(env, value) },
			Self::Blob(value) => unsafe {
				<Buffer as ToNapiValue>::to_napi_value(env, Buffer::from(value))
			},
		}
	}
}

#[napi(object)]
pub struct QueryResult {
	pub columns: Vec<String>,
	#[napi(ts_type = "Array<Array<number | bigint | string | Buffer | null>>")]
	pub rows: Vec<Vec<JsSqliteValue>>,
}

#[napi(object)]
pub struct NativeExecuteResult {
	pub columns: Vec<String>,
	#[napi(ts_type = "Array<Array<number | bigint | string | Buffer | null>>")]
	pub rows: Vec<Vec<JsSqliteValue>>,
	pub changes: i64,
	#[napi(ts_type = "number | bigint")]
	pub last_insert_row_id: Option<JsSqliteValue>,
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

fn js_bind_params_to_core(params: Vec<JsBindParam>) -> napi::Result<Vec<BindParam>> {
	params
		.into_iter()
		.map(|param| match param.kind.as_str() {
			"null" => Ok(BindParam::Null),
			"int" => match param.int_string_value {
				Some(value) => value.parse::<i64>().map(BindParam::Integer).map_err(|_| {
					napi_anyhow_error(
						NapiInvalidArgument {
							argument: "intStringValue".to_owned(),
							reason: format!("invalid 64-bit integer: {value}"),
						}
						.build(),
					)
				}),
				None => Ok(BindParam::Integer(param.int_value.unwrap_or_default())),
			},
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
			.map(|row| row.into_iter().map(JsSqliteValue::from).collect())
			.collect(),
	}
}

fn core_execute_result_to_js(result: CoreExecuteResult) -> NativeExecuteResult {
	NativeExecuteResult {
		columns: result.columns,
		rows: result
			.rows
			.into_iter()
			.map(|row| row.into_iter().map(JsSqliteValue::from).collect())
			.collect(),
		changes: result.changes,
		last_insert_row_id: result
			.last_insert_row_id
			.map(|value| JsSqliteValue::Integer(value)),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn int_param(fields: (Option<i64>, Option<&str>)) -> JsBindParam {
		JsBindParam {
			kind: "int".to_owned(),
			int_value: fields.0,
			int_string_value: fields.1.map(str::to_owned),
			float_value: None,
			text_value: None,
			blob_value: None,
		}
	}

	#[test]
	fn int_string_bindings_keep_all_i64_values() {
		let params = js_bind_params_to_core(vec![
			int_param((None, Some("9007199254740993"))),
			int_param((None, Some("-9223372036854775808"))),
			int_param((None, Some("9223372036854775807"))),
		])
		.unwrap();
		assert_eq!(
			params,
			vec![
				BindParam::Integer(9_007_199_254_740_993),
				BindParam::Integer(i64::MIN),
				BindParam::Integer(i64::MAX),
			]
		);
	}

	#[test]
	fn malformed_int_string_bindings_are_rejected() {
		assert!(js_bind_params_to_core(vec![int_param((None, Some("abc")))]).is_err());
		assert!(
			js_bind_params_to_core(vec![int_param((None, Some("9223372036854775808")))]).is_err()
		);
	}

	#[test]
	fn numeric_int_bindings_still_work() {
		let params = js_bind_params_to_core(vec![int_param((Some(42), None))]).unwrap();
		assert_eq!(params, vec![BindParam::Integer(42)]);
	}

	#[test]
	fn sqlite_integers_keep_their_i64_variant_for_js_conversion() {
		assert_eq!(
			JsSqliteValue::from(ColumnValue::Integer(9_007_199_254_740_993)),
			JsSqliteValue::Integer(9_007_199_254_740_993)
		);
		assert_eq!(
			JsSqliteValue::from(ColumnValue::Blob(vec![1, 2, 3])),
			JsSqliteValue::Blob(vec![1, 2, 3])
		);
	}

	#[test]
	fn execute_results_keep_large_rowids() {
		let result = core_execute_result_to_js(CoreExecuteResult {
			columns: Vec::new(),
			rows: Vec::new(),
			changes: 1,
			last_insert_row_id: Some(9_007_199_254_740_993),
		});
		assert_eq!(
			result.last_insert_row_id,
			Some(JsSqliteValue::Integer(9_007_199_254_740_993))
		);
	}
}
