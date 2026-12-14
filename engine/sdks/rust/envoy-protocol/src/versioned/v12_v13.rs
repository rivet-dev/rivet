//! Converters between envoy protocol v12 and v13. v13 adds the engine-internal
//! `ToEnvoyRouteBind`, which parks a gateway stream for an actor generation's next request, and
//! its `ToRivetRouteClosed` reply. Neither exists in v12, so downgrading either fails.
//!
//! v13 also carries an admission refusal in its own `refusal` field of `ToRivetResponseStart` and
//! `ToRivetWebSocketClose`. v12 carried it in band, as a 503 with an `x-rivet-error` header or a
//! close reason, which an actor's own response or close could also set. Converting maps between
//! the two; see [`legacy_response_refusal`] and [`legacy_close_refusal`]. Every other type is
//! unchanged and is copied field by field.

use std::collections::BTreeMap;

use anyhow::{Result, bail};

use crate::generated::{v12, v13};

pub fn convert_kv_metadata_v12_to_v13(x: v12::KvMetadata) -> Result<v13::KvMetadata> {
	Ok(v13::KvMetadata {
		version: x.version,
		update_ts: x.update_ts,
	})
}

pub fn convert_kv_list_range_query_v12_to_v13(
	x: v12::KvListRangeQuery,
) -> Result<v13::KvListRangeQuery> {
	Ok(v13::KvListRangeQuery {
		start: x.start,
		end: x.end,
		exclusive: x.exclusive,
	})
}

pub fn convert_kv_list_prefix_query_v12_to_v13(
	x: v12::KvListPrefixQuery,
) -> Result<v13::KvListPrefixQuery> {
	Ok(v13::KvListPrefixQuery { key: x.key })
}

pub fn convert_kv_list_query_v12_to_v13(x: v12::KvListQuery) -> Result<v13::KvListQuery> {
	Ok(match x {
		v12::KvListQuery::KvListAllQuery => v13::KvListQuery::KvListAllQuery,
		v12::KvListQuery::KvListRangeQuery(v) => {
			v13::KvListQuery::KvListRangeQuery(convert_kv_list_range_query_v12_to_v13(v)?)
		}
		v12::KvListQuery::KvListPrefixQuery(v) => {
			v13::KvListQuery::KvListPrefixQuery(convert_kv_list_prefix_query_v12_to_v13(v)?)
		}
	})
}

pub fn convert_kv_get_request_v12_to_v13(x: v12::KvGetRequest) -> Result<v13::KvGetRequest> {
	Ok(v13::KvGetRequest { keys: x.keys })
}

pub fn convert_kv_list_request_v12_to_v13(x: v12::KvListRequest) -> Result<v13::KvListRequest> {
	Ok(v13::KvListRequest {
		query: convert_kv_list_query_v12_to_v13(x.query)?,
		reverse: x.reverse,
		limit: x.limit,
	})
}

pub fn convert_kv_put_request_v12_to_v13(x: v12::KvPutRequest) -> Result<v13::KvPutRequest> {
	Ok(v13::KvPutRequest {
		keys: x.keys,
		values: x.values,
	})
}

pub fn convert_kv_delete_request_v12_to_v13(
	x: v12::KvDeleteRequest,
) -> Result<v13::KvDeleteRequest> {
	Ok(v13::KvDeleteRequest { keys: x.keys })
}

pub fn convert_kv_delete_range_request_v12_to_v13(
	x: v12::KvDeleteRangeRequest,
) -> Result<v13::KvDeleteRangeRequest> {
	Ok(v13::KvDeleteRangeRequest {
		start: x.start,
		end: x.end,
	})
}

pub fn convert_kv_error_response_v12_to_v13(
	x: v12::KvErrorResponse,
) -> Result<v13::KvErrorResponse> {
	Ok(v13::KvErrorResponse { message: x.message })
}

pub fn convert_kv_get_response_v12_to_v13(x: v12::KvGetResponse) -> Result<v13::KvGetResponse> {
	Ok(v13::KvGetResponse {
		keys: x.keys,
		values: x.values,
		metadata: x
			.metadata
			.into_iter()
			.map(|v| convert_kv_metadata_v12_to_v13(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_kv_list_response_v12_to_v13(x: v12::KvListResponse) -> Result<v13::KvListResponse> {
	Ok(v13::KvListResponse {
		keys: x.keys,
		values: x.values,
		metadata: x
			.metadata
			.into_iter()
			.map(|v| convert_kv_metadata_v12_to_v13(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_kv_request_data_v12_to_v13(x: v12::KvRequestData) -> Result<v13::KvRequestData> {
	Ok(match x {
		v12::KvRequestData::KvGetRequest(v) => {
			v13::KvRequestData::KvGetRequest(convert_kv_get_request_v12_to_v13(v)?)
		}
		v12::KvRequestData::KvListRequest(v) => {
			v13::KvRequestData::KvListRequest(convert_kv_list_request_v12_to_v13(v)?)
		}
		v12::KvRequestData::KvPutRequest(v) => {
			v13::KvRequestData::KvPutRequest(convert_kv_put_request_v12_to_v13(v)?)
		}
		v12::KvRequestData::KvDeleteRequest(v) => {
			v13::KvRequestData::KvDeleteRequest(convert_kv_delete_request_v12_to_v13(v)?)
		}
		v12::KvRequestData::KvDeleteRangeRequest(v) => {
			v13::KvRequestData::KvDeleteRangeRequest(convert_kv_delete_range_request_v12_to_v13(v)?)
		}
		v12::KvRequestData::KvDropRequest => v13::KvRequestData::KvDropRequest,
	})
}

pub fn convert_kv_response_data_v12_to_v13(x: v12::KvResponseData) -> Result<v13::KvResponseData> {
	Ok(match x {
		v12::KvResponseData::KvErrorResponse(v) => {
			v13::KvResponseData::KvErrorResponse(convert_kv_error_response_v12_to_v13(v)?)
		}
		v12::KvResponseData::KvGetResponse(v) => {
			v13::KvResponseData::KvGetResponse(convert_kv_get_response_v12_to_v13(v)?)
		}
		v12::KvResponseData::KvListResponse(v) => {
			v13::KvResponseData::KvListResponse(convert_kv_list_response_v12_to_v13(v)?)
		}
		v12::KvResponseData::KvPutResponse => v13::KvResponseData::KvPutResponse,
		v12::KvResponseData::KvDeleteResponse => v13::KvResponseData::KvDeleteResponse,
		v12::KvResponseData::KvDropResponse => v13::KvResponseData::KvDropResponse,
	})
}

pub fn convert_sqlite_dirty_page_v12_to_v13(
	x: v12::SqliteDirtyPage,
) -> Result<v13::SqliteDirtyPage> {
	Ok(v13::SqliteDirtyPage {
		pgno: x.pgno,
		bytes: x.bytes,
	})
}

pub fn convert_sqlite_fetched_page_v12_to_v13(
	x: v12::SqliteFetchedPage,
) -> Result<v13::SqliteFetchedPage> {
	Ok(v13::SqliteFetchedPage {
		pgno: x.pgno,
		bytes: x.bytes,
	})
}

pub fn convert_sqlite_get_pages_request_v12_to_v13(
	x: v12::SqliteGetPagesRequest,
) -> Result<v13::SqliteGetPagesRequest> {
	Ok(v13::SqliteGetPagesRequest {
		actor_id: x.actor_id,
		pgnos: x.pgnos,
		expected_generation: x.expected_generation,
		expected_head_txid: x.expected_head_txid,
	})
}

pub fn convert_sqlite_get_pages_ok_v12_to_v13(
	x: v12::SqliteGetPagesOk,
) -> Result<v13::SqliteGetPagesOk> {
	Ok(v13::SqliteGetPagesOk {
		pages: x
			.pages
			.into_iter()
			.map(|v| convert_sqlite_fetched_page_v12_to_v13(v))
			.collect::<Result<Vec<_>>>()?,
		head_txid: x.head_txid,
	})
}

pub fn convert_sqlite_error_response_v12_to_v13(
	x: v12::SqliteErrorResponse,
) -> Result<v13::SqliteErrorResponse> {
	Ok(v13::SqliteErrorResponse {
		group: x.group,
		code: x.code,
		message: x.message,
	})
}

pub fn convert_sqlite_get_pages_response_v12_to_v13(
	x: v12::SqliteGetPagesResponse,
) -> Result<v13::SqliteGetPagesResponse> {
	Ok(match x {
		v12::SqliteGetPagesResponse::SqliteGetPagesOk(v) => {
			v13::SqliteGetPagesResponse::SqliteGetPagesOk(convert_sqlite_get_pages_ok_v12_to_v13(
				v,
			)?)
		}
		v12::SqliteGetPagesResponse::SqliteErrorResponse(v) => {
			v13::SqliteGetPagesResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v12_to_v13(v)?,
			)
		}
	})
}

pub fn convert_sqlite_commit_request_v12_to_v13(
	x: v12::SqliteCommitRequest,
) -> Result<v13::SqliteCommitRequest> {
	Ok(v13::SqliteCommitRequest {
		actor_id: x.actor_id,
		dirty_pages: x
			.dirty_pages
			.into_iter()
			.map(|v| convert_sqlite_dirty_page_v12_to_v13(v))
			.collect::<Result<Vec<_>>>()?,
		db_size_pages: x.db_size_pages,
		now_ms: x.now_ms,
		expected_generation: x.expected_generation,
		expected_head_txid: x.expected_head_txid,
	})
}

pub fn convert_sqlite_commit_ok_v12_to_v13(x: v12::SqliteCommitOk) -> Result<v13::SqliteCommitOk> {
	Ok(v13::SqliteCommitOk {
		head_txid: x.head_txid,
	})
}

pub fn convert_sqlite_commit_response_v12_to_v13(
	x: v12::SqliteCommitResponse,
) -> Result<v13::SqliteCommitResponse> {
	Ok(match x {
		v12::SqliteCommitResponse::SqliteCommitOk(v) => {
			v13::SqliteCommitResponse::SqliteCommitOk(convert_sqlite_commit_ok_v12_to_v13(v)?)
		}
		v12::SqliteCommitResponse::SqliteErrorResponse(v) => {
			v13::SqliteCommitResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v12_to_v13(v)?,
			)
		}
	})
}

pub fn convert_sqlite_commit_stage_begin_request_v12_to_v13(
	x: v12::SqliteCommitStageBeginRequest,
) -> Result<v13::SqliteCommitStageBeginRequest> {
	Ok(v13::SqliteCommitStageBeginRequest {
		actor_id: x.actor_id,
		expected_generation: x.expected_generation,
		expected_head_txid: x.expected_head_txid,
	})
}

pub fn convert_sqlite_commit_stage_begin_ok_v12_to_v13(
	x: v12::SqliteCommitStageBeginOk,
) -> Result<v13::SqliteCommitStageBeginOk> {
	Ok(v13::SqliteCommitStageBeginOk { txid: x.txid })
}

pub fn convert_sqlite_commit_stage_begin_response_v12_to_v13(
	x: v12::SqliteCommitStageBeginResponse,
) -> Result<v13::SqliteCommitStageBeginResponse> {
	Ok(match x {
		v12::SqliteCommitStageBeginResponse::SqliteCommitStageBeginOk(v) => {
			v13::SqliteCommitStageBeginResponse::SqliteCommitStageBeginOk(
				convert_sqlite_commit_stage_begin_ok_v12_to_v13(v)?,
			)
		}
		v12::SqliteCommitStageBeginResponse::SqliteErrorResponse(v) => {
			v13::SqliteCommitStageBeginResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v12_to_v13(v)?,
			)
		}
	})
}

pub fn convert_sqlite_commit_stage_segment_request_v12_to_v13(
	x: v12::SqliteCommitStageSegmentRequest,
) -> Result<v13::SqliteCommitStageSegmentRequest> {
	Ok(v13::SqliteCommitStageSegmentRequest {
		actor_id: x.actor_id,
		expected_generation: x.expected_generation,
		txid: x.txid,
		first_pgno: x.first_pgno,
		dirty_pages: x
			.dirty_pages
			.into_iter()
			.map(|v| convert_sqlite_dirty_page_v12_to_v13(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_sqlite_commit_stage_segment_ok_v12_to_v13(
	x: v12::SqliteCommitStageSegmentOk,
) -> Result<v13::SqliteCommitStageSegmentOk> {
	Ok(v13::SqliteCommitStageSegmentOk {
		staged_bytes: x.staged_bytes,
	})
}

pub fn convert_sqlite_commit_stage_segment_response_v12_to_v13(
	x: v12::SqliteCommitStageSegmentResponse,
) -> Result<v13::SqliteCommitStageSegmentResponse> {
	Ok(match x {
		v12::SqliteCommitStageSegmentResponse::SqliteCommitStageSegmentOk(v) => {
			v13::SqliteCommitStageSegmentResponse::SqliteCommitStageSegmentOk(
				convert_sqlite_commit_stage_segment_ok_v12_to_v13(v)?,
			)
		}
		v12::SqliteCommitStageSegmentResponse::SqliteErrorResponse(v) => {
			v13::SqliteCommitStageSegmentResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v12_to_v13(v)?,
			)
		}
	})
}

pub fn convert_sqlite_commit_finalize_request_v12_to_v13(
	x: v12::SqliteCommitFinalizeRequest,
) -> Result<v13::SqliteCommitFinalizeRequest> {
	Ok(v13::SqliteCommitFinalizeRequest {
		actor_id: x.actor_id,
		expected_generation: x.expected_generation,
		txid: x.txid,
		new_db_size_pages: x.new_db_size_pages,
		now_ms: x.now_ms,
		segment_first_pgnos: x.segment_first_pgnos,
	})
}

pub fn convert_sqlite_commit_finalize_ok_v12_to_v13(
	x: v12::SqliteCommitFinalizeOk,
) -> Result<v13::SqliteCommitFinalizeOk> {
	Ok(v13::SqliteCommitFinalizeOk {
		head_txid: x.head_txid,
	})
}

pub fn convert_sqlite_commit_finalize_response_v12_to_v13(
	x: v12::SqliteCommitFinalizeResponse,
) -> Result<v13::SqliteCommitFinalizeResponse> {
	Ok(match x {
		v12::SqliteCommitFinalizeResponse::SqliteCommitFinalizeOk(v) => {
			v13::SqliteCommitFinalizeResponse::SqliteCommitFinalizeOk(
				convert_sqlite_commit_finalize_ok_v12_to_v13(v)?,
			)
		}
		v12::SqliteCommitFinalizeResponse::SqliteErrorResponse(v) => {
			v13::SqliteCommitFinalizeResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v12_to_v13(v)?,
			)
		}
	})
}

pub fn convert_sqlite_value_integer_v12_to_v13(
	x: v12::SqliteValueInteger,
) -> Result<v13::SqliteValueInteger> {
	Ok(v13::SqliteValueInteger { value: x.value })
}

pub fn convert_sqlite_value_float_v12_to_v13(
	x: v12::SqliteValueFloat,
) -> Result<v13::SqliteValueFloat> {
	Ok(v13::SqliteValueFloat { value: x.value })
}

pub fn convert_sqlite_value_text_v12_to_v13(
	x: v12::SqliteValueText,
) -> Result<v13::SqliteValueText> {
	Ok(v13::SqliteValueText { value: x.value })
}

pub fn convert_sqlite_value_blob_v12_to_v13(
	x: v12::SqliteValueBlob,
) -> Result<v13::SqliteValueBlob> {
	Ok(v13::SqliteValueBlob { value: x.value })
}

pub fn convert_sqlite_bind_param_v12_to_v13(
	x: v12::SqliteBindParam,
) -> Result<v13::SqliteBindParam> {
	Ok(match x {
		v12::SqliteBindParam::SqliteValueNull => v13::SqliteBindParam::SqliteValueNull,
		v12::SqliteBindParam::SqliteValueInteger(v) => {
			v13::SqliteBindParam::SqliteValueInteger(convert_sqlite_value_integer_v12_to_v13(v)?)
		}
		v12::SqliteBindParam::SqliteValueFloat(v) => {
			v13::SqliteBindParam::SqliteValueFloat(convert_sqlite_value_float_v12_to_v13(v)?)
		}
		v12::SqliteBindParam::SqliteValueText(v) => {
			v13::SqliteBindParam::SqliteValueText(convert_sqlite_value_text_v12_to_v13(v)?)
		}
		v12::SqliteBindParam::SqliteValueBlob(v) => {
			v13::SqliteBindParam::SqliteValueBlob(convert_sqlite_value_blob_v12_to_v13(v)?)
		}
	})
}

pub fn convert_sqlite_column_value_v12_to_v13(
	x: v12::SqliteColumnValue,
) -> Result<v13::SqliteColumnValue> {
	Ok(match x {
		v12::SqliteColumnValue::SqliteValueNull => v13::SqliteColumnValue::SqliteValueNull,
		v12::SqliteColumnValue::SqliteValueInteger(v) => {
			v13::SqliteColumnValue::SqliteValueInteger(convert_sqlite_value_integer_v12_to_v13(v)?)
		}
		v12::SqliteColumnValue::SqliteValueFloat(v) => {
			v13::SqliteColumnValue::SqliteValueFloat(convert_sqlite_value_float_v12_to_v13(v)?)
		}
		v12::SqliteColumnValue::SqliteValueText(v) => {
			v13::SqliteColumnValue::SqliteValueText(convert_sqlite_value_text_v12_to_v13(v)?)
		}
		v12::SqliteColumnValue::SqliteValueBlob(v) => {
			v13::SqliteColumnValue::SqliteValueBlob(convert_sqlite_value_blob_v12_to_v13(v)?)
		}
	})
}

pub fn convert_sqlite_query_result_v12_to_v13(
	x: v12::SqliteQueryResult,
) -> Result<v13::SqliteQueryResult> {
	Ok(v13::SqliteQueryResult {
		columns: x.columns,
		rows: x
			.rows
			.into_iter()
			.map(|v| {
				v.into_iter()
					.map(|v| convert_sqlite_column_value_v12_to_v13(v))
					.collect::<Result<Vec<_>>>()
			})
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_sqlite_execute_result_v12_to_v13(
	x: v12::SqliteExecuteResult,
) -> Result<v13::SqliteExecuteResult> {
	Ok(v13::SqliteExecuteResult {
		columns: x.columns,
		rows: x
			.rows
			.into_iter()
			.map(|v| {
				v.into_iter()
					.map(|v| convert_sqlite_column_value_v12_to_v13(v))
					.collect::<Result<Vec<_>>>()
			})
			.collect::<Result<Vec<_>>>()?,
		changes: x.changes,
		last_insert_row_id: x.last_insert_row_id,
	})
}

pub fn convert_sqlite_exec_request_v12_to_v13(
	x: v12::SqliteExecRequest,
) -> Result<v13::SqliteExecRequest> {
	Ok(v13::SqliteExecRequest {
		namespace_id: x.namespace_id,
		actor_id: x.actor_id,
		generation: x.generation,
		sql: x.sql,
	})
}

pub fn convert_sqlite_execute_request_v12_to_v13(
	x: v12::SqliteExecuteRequest,
) -> Result<v13::SqliteExecuteRequest> {
	Ok(v13::SqliteExecuteRequest {
		namespace_id: x.namespace_id,
		actor_id: x.actor_id,
		generation: x.generation,
		sql: x.sql,
		params: x
			.params
			.map(|v| {
				v.into_iter()
					.map(|v| convert_sqlite_bind_param_v12_to_v13(v))
					.collect::<Result<Vec<_>>>()
			})
			.transpose()?,
	})
}

pub fn convert_sqlite_batch_statement_v12_to_v13(
	x: v12::SqliteBatchStatement,
) -> Result<v13::SqliteBatchStatement> {
	Ok(v13::SqliteBatchStatement {
		sql: x.sql,
		params: x
			.params
			.map(|v| {
				v.into_iter()
					.map(|v| convert_sqlite_bind_param_v12_to_v13(v))
					.collect::<Result<Vec<_>>>()
			})
			.transpose()?,
	})
}

pub fn convert_sqlite_execute_batch_request_v12_to_v13(
	x: v12::SqliteExecuteBatchRequest,
) -> Result<v13::SqliteExecuteBatchRequest> {
	Ok(v13::SqliteExecuteBatchRequest {
		namespace_id: x.namespace_id,
		actor_id: x.actor_id,
		generation: x.generation,
		statements: x
			.statements
			.into_iter()
			.map(|v| convert_sqlite_batch_statement_v12_to_v13(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_sqlite_exec_ok_v12_to_v13(x: v12::SqliteExecOk) -> Result<v13::SqliteExecOk> {
	Ok(v13::SqliteExecOk {
		result: convert_sqlite_query_result_v12_to_v13(x.result)?,
	})
}

pub fn convert_sqlite_execute_ok_v12_to_v13(
	x: v12::SqliteExecuteOk,
) -> Result<v13::SqliteExecuteOk> {
	Ok(v13::SqliteExecuteOk {
		result: convert_sqlite_execute_result_v12_to_v13(x.result)?,
	})
}

pub fn convert_sqlite_execute_batch_ok_v12_to_v13(
	x: v12::SqliteExecuteBatchOk,
) -> Result<v13::SqliteExecuteBatchOk> {
	Ok(v13::SqliteExecuteBatchOk {
		results: x
			.results
			.into_iter()
			.map(|v| convert_sqlite_execute_result_v12_to_v13(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_sqlite_exec_response_v12_to_v13(
	x: v12::SqliteExecResponse,
) -> Result<v13::SqliteExecResponse> {
	Ok(match x {
		v12::SqliteExecResponse::SqliteExecOk(v) => {
			v13::SqliteExecResponse::SqliteExecOk(convert_sqlite_exec_ok_v12_to_v13(v)?)
		}
		v12::SqliteExecResponse::SqliteErrorResponse(v) => {
			v13::SqliteExecResponse::SqliteErrorResponse(convert_sqlite_error_response_v12_to_v13(
				v,
			)?)
		}
	})
}

pub fn convert_sqlite_execute_response_v12_to_v13(
	x: v12::SqliteExecuteResponse,
) -> Result<v13::SqliteExecuteResponse> {
	Ok(match x {
		v12::SqliteExecuteResponse::SqliteExecuteOk(v) => {
			v13::SqliteExecuteResponse::SqliteExecuteOk(convert_sqlite_execute_ok_v12_to_v13(v)?)
		}
		v12::SqliteExecuteResponse::SqliteErrorResponse(v) => {
			v13::SqliteExecuteResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v12_to_v13(v)?,
			)
		}
	})
}

pub fn convert_sqlite_execute_batch_response_v12_to_v13(
	x: v12::SqliteExecuteBatchResponse,
) -> Result<v13::SqliteExecuteBatchResponse> {
	Ok(match x {
		v12::SqliteExecuteBatchResponse::SqliteExecuteBatchOk(v) => {
			v13::SqliteExecuteBatchResponse::SqliteExecuteBatchOk(
				convert_sqlite_execute_batch_ok_v12_to_v13(v)?,
			)
		}
		v12::SqliteExecuteBatchResponse::SqliteErrorResponse(v) => {
			v13::SqliteExecuteBatchResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v12_to_v13(v)?,
			)
		}
	})
}

pub fn convert_stop_code_v12_to_v13(x: v12::StopCode) -> Result<v13::StopCode> {
	Ok(match x {
		v12::StopCode::Ok => v13::StopCode::Ok,
		v12::StopCode::Error => v13::StopCode::Error,
	})
}

pub fn convert_actor_name_v12_to_v13(x: v12::ActorName) -> Result<v13::ActorName> {
	Ok(v13::ActorName {
		metadata: x.metadata,
	})
}

pub fn convert_actor_config_v12_to_v13(x: v12::ActorConfig) -> Result<v13::ActorConfig> {
	Ok(v13::ActorConfig {
		name: x.name,
		key: x.key,
		create_ts: x.create_ts,
		input: x.input,
	})
}

pub fn convert_actor_checkpoint_v12_to_v13(
	x: v12::ActorCheckpoint,
) -> Result<v13::ActorCheckpoint> {
	Ok(v13::ActorCheckpoint {
		actor_id: x.actor_id,
		generation: x.generation,
		index: x.index,
	})
}

pub fn convert_actor_intent_v12_to_v13(x: v12::ActorIntent) -> Result<v13::ActorIntent> {
	Ok(match x {
		v12::ActorIntent::ActorIntentSleep => v13::ActorIntent::ActorIntentSleep,
		v12::ActorIntent::ActorIntentStop => v13::ActorIntent::ActorIntentStop,
	})
}

pub fn convert_actor_state_stopped_v12_to_v13(
	x: v12::ActorStateStopped,
) -> Result<v13::ActorStateStopped> {
	Ok(v13::ActorStateStopped {
		code: convert_stop_code_v12_to_v13(x.code)?,
		message: x.message,
	})
}

pub fn convert_actor_state_v12_to_v13(x: v12::ActorState) -> Result<v13::ActorState> {
	Ok(match x {
		v12::ActorState::ActorStateRunning => v13::ActorState::ActorStateRunning,
		v12::ActorState::ActorStateStopped(v) => {
			v13::ActorState::ActorStateStopped(convert_actor_state_stopped_v12_to_v13(v)?)
		}
	})
}

pub fn convert_event_actor_intent_v12_to_v13(
	x: v12::EventActorIntent,
) -> Result<v13::EventActorIntent> {
	Ok(v13::EventActorIntent {
		intent: convert_actor_intent_v12_to_v13(x.intent)?,
	})
}

pub fn convert_event_actor_state_update_v12_to_v13(
	x: v12::EventActorStateUpdate,
) -> Result<v13::EventActorStateUpdate> {
	Ok(v13::EventActorStateUpdate {
		state: convert_actor_state_v12_to_v13(x.state)?,
	})
}

pub fn convert_event_actor_set_alarm_v12_to_v13(
	x: v12::EventActorSetAlarm,
) -> Result<v13::EventActorSetAlarm> {
	Ok(v13::EventActorSetAlarm {
		alarm_ts: x.alarm_ts,
	})
}

pub fn convert_event_actor_ack_alarm_v12_to_v13(
	x: v12::EventActorAckAlarm,
) -> Result<v13::EventActorAckAlarm> {
	Ok(v13::EventActorAckAlarm {
		through_ts: x.through_ts,
	})
}

pub fn convert_event_v12_to_v13(x: v12::Event) -> Result<v13::Event> {
	Ok(match x {
		v12::Event::EventActorIntent(v) => {
			v13::Event::EventActorIntent(convert_event_actor_intent_v12_to_v13(v)?)
		}
		v12::Event::EventActorStateUpdate(v) => {
			v13::Event::EventActorStateUpdate(convert_event_actor_state_update_v12_to_v13(v)?)
		}
		v12::Event::EventActorSetAlarm(v) => {
			v13::Event::EventActorSetAlarm(convert_event_actor_set_alarm_v12_to_v13(v)?)
		}
		v12::Event::EventActorAckAlarm(v) => {
			v13::Event::EventActorAckAlarm(convert_event_actor_ack_alarm_v12_to_v13(v)?)
		}
		v12::Event::EventActorAlarmProgress => v13::Event::EventActorAlarmProgress,
	})
}

pub fn convert_event_wrapper_v12_to_v13(x: v12::EventWrapper) -> Result<v13::EventWrapper> {
	Ok(v13::EventWrapper {
		checkpoint: convert_actor_checkpoint_v12_to_v13(x.checkpoint)?,
		inner: convert_event_v12_to_v13(x.inner)?,
	})
}

pub fn convert_preloaded_kv_entry_v12_to_v13(
	x: v12::PreloadedKvEntry,
) -> Result<v13::PreloadedKvEntry> {
	Ok(v13::PreloadedKvEntry {
		key: x.key,
		value: x.value,
		metadata: convert_kv_metadata_v12_to_v13(x.metadata)?,
	})
}

pub fn convert_preloaded_kv_v12_to_v13(x: v12::PreloadedKv) -> Result<v13::PreloadedKv> {
	Ok(v13::PreloadedKv {
		entries: x
			.entries
			.into_iter()
			.map(|v| convert_preloaded_kv_entry_v12_to_v13(v))
			.collect::<Result<Vec<_>>>()?,
		requested_get_keys: x.requested_get_keys,
		requested_prefixes: x.requested_prefixes,
	})
}

pub fn convert_hibernating_request_v12_to_v13(
	x: v12::HibernatingRequest,
) -> Result<v13::HibernatingRequest> {
	Ok(v13::HibernatingRequest {
		gateway_id: x.gateway_id,
		request_id: x.request_id,
	})
}

pub fn convert_actor_fork_link_v12_to_v13(x: v12::ActorForkLink) -> Result<v13::ActorForkLink> {
	Ok(v13::ActorForkLink {
		actor_id: x.actor_id,
		key: x.key,
		forked_at: x.forked_at,
	})
}

pub fn convert_actor_fork_v12_to_v13(x: v12::ActorFork) -> Result<v13::ActorFork> {
	Ok(v13::ActorFork {
		fork_id: x.fork_id,
		actor_id: x.actor_id,
		key: x.key,
		forked_at: x.forked_at,
		chain: x
			.chain
			.into_iter()
			.map(|v| convert_actor_fork_link_v12_to_v13(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_command_start_actor_v12_to_v13(
	x: v12::CommandStartActor,
) -> Result<v13::CommandStartActor> {
	Ok(v13::CommandStartActor {
		config: convert_actor_config_v12_to_v13(x.config)?,
		hibernating_requests: x
			.hibernating_requests
			.into_iter()
			.map(|v| convert_hibernating_request_v12_to_v13(v))
			.collect::<Result<Vec<_>>>()?,
		preloaded_kv: x
			.preloaded_kv
			.map(|v| convert_preloaded_kv_v12_to_v13(v))
			.transpose()?,
		fork: x
			.fork
			.map(|v| convert_actor_fork_v12_to_v13(v))
			.transpose()?,
	})
}

pub fn convert_stop_actor_reason_v12_to_v13(
	x: v12::StopActorReason,
) -> Result<v13::StopActorReason> {
	Ok(match x {
		v12::StopActorReason::SleepIntent => v13::StopActorReason::SleepIntent,
		v12::StopActorReason::StopIntent => v13::StopActorReason::StopIntent,
		v12::StopActorReason::Destroy => v13::StopActorReason::Destroy,
		v12::StopActorReason::GoingAway => v13::StopActorReason::GoingAway,
		v12::StopActorReason::Lost => v13::StopActorReason::Lost,
	})
}

pub fn convert_command_stop_actor_v12_to_v13(
	x: v12::CommandStopActor,
) -> Result<v13::CommandStopActor> {
	Ok(v13::CommandStopActor {
		reason: convert_stop_actor_reason_v12_to_v13(x.reason)?,
	})
}

pub fn convert_command_v12_to_v13(x: v12::Command) -> Result<v13::Command> {
	Ok(match x {
		v12::Command::CommandStartActor(v) => {
			v13::Command::CommandStartActor(convert_command_start_actor_v12_to_v13(v)?)
		}
		v12::Command::CommandStopActor(v) => {
			v13::Command::CommandStopActor(convert_command_stop_actor_v12_to_v13(v)?)
		}
	})
}

pub fn convert_command_wrapper_v12_to_v13(x: v12::CommandWrapper) -> Result<v13::CommandWrapper> {
	Ok(v13::CommandWrapper {
		checkpoint: convert_actor_checkpoint_v12_to_v13(x.checkpoint)?,
		inner: convert_command_v12_to_v13(x.inner)?,
		group: x.group,
	})
}

pub fn convert_actor_command_key_data_v12_to_v13(
	x: v12::ActorCommandKeyData,
) -> Result<v13::ActorCommandKeyData> {
	Ok(match x {
		v12::ActorCommandKeyData::CommandStartActor(v) => {
			v13::ActorCommandKeyData::CommandStartActor(convert_command_start_actor_v12_to_v13(v)?)
		}
		v12::ActorCommandKeyData::CommandStopActor(v) => {
			v13::ActorCommandKeyData::CommandStopActor(convert_command_stop_actor_v12_to_v13(v)?)
		}
	})
}

pub fn convert_message_id_v12_to_v13(x: v12::MessageId) -> Result<v13::MessageId> {
	Ok(v13::MessageId {
		gateway_id: x.gateway_id,
		request_id: x.request_id,
		message_index: x.message_index,
	})
}

pub fn convert_to_envoy_request_start_v12_to_v13(
	x: v12::ToEnvoyRequestStart,
) -> Result<v13::ToEnvoyRequestStart> {
	Ok(v13::ToEnvoyRequestStart {
		actor_id: x.actor_id,
		actor_generation: x.actor_generation,
		method: x.method,
		path: x.path,
		headers: x.headers,
		body: x.body,
		stream: x.stream,
		response_stream: x.response_stream,
		group: x.group,
	})
}

pub fn convert_to_envoy_request_chunk_v12_to_v13(
	x: v12::ToEnvoyRequestChunk,
) -> Result<v13::ToEnvoyRequestChunk> {
	Ok(v13::ToEnvoyRequestChunk {
		body: x.body,
		finish: x.finish,
	})
}

pub fn convert_to_rivet_request_body_window_update_v12_to_v13(
	x: v12::ToRivetRequestBodyWindowUpdate,
) -> Result<v13::ToRivetRequestBodyWindowUpdate> {
	Ok(v13::ToRivetRequestBodyWindowUpdate {
		consumed_bytes: x.consumed_bytes,
	})
}

pub fn convert_http_stream_abort_reason_kind_v12_to_v13(
	x: v12::HttpStreamAbortReasonKind,
) -> Result<v13::HttpStreamAbortReasonKind> {
	Ok(match x {
		v12::HttpStreamAbortReasonKind::Unknown => v13::HttpStreamAbortReasonKind::Unknown,
		v12::HttpStreamAbortReasonKind::Cancelled => v13::HttpStreamAbortReasonKind::Cancelled,
		v12::HttpStreamAbortReasonKind::HandlerError => {
			v13::HttpStreamAbortReasonKind::HandlerError
		}
		v12::HttpStreamAbortReasonKind::InternalError => {
			v13::HttpStreamAbortReasonKind::InternalError
		}
	})
}

pub fn convert_http_stream_abort_reason_v12_to_v13(
	x: v12::HttpStreamAbortReason,
) -> Result<v13::HttpStreamAbortReason> {
	Ok(v13::HttpStreamAbortReason {
		kind: convert_http_stream_abort_reason_kind_v12_to_v13(x.kind)?,
		detail: x.detail,
	})
}

pub fn convert_to_envoy_request_abort_v12_to_v13(
	x: v12::ToEnvoyRequestAbort,
) -> Result<v13::ToEnvoyRequestAbort> {
	Ok(v13::ToEnvoyRequestAbort {
		actor_id: x.actor_id,
		actor_generation: x.actor_generation,
		reason: convert_http_stream_abort_reason_v12_to_v13(x.reason)?,
	})
}

pub fn convert_to_rivet_response_start_v12_to_v13(
	x: v12::ToRivetResponseStart,
) -> Result<v13::ToRivetResponseStart> {
	let refusal = legacy_response_refusal(x.status, &x.headers);
	Ok(v13::ToRivetResponseStart {
		status: x.status,
		headers: x.headers,
		body: x.body,
		stream: x.stream,
		refusal,
	})
}

pub fn convert_to_rivet_response_chunk_v12_to_v13(
	x: v12::ToRivetResponseChunk,
) -> Result<v13::ToRivetResponseChunk> {
	Ok(v13::ToRivetResponseChunk {
		body: x.body,
		finish: x.finish,
	})
}

pub fn convert_to_envoy_response_body_window_update_v12_to_v13(
	x: v12::ToEnvoyResponseBodyWindowUpdate,
) -> Result<v13::ToEnvoyResponseBodyWindowUpdate> {
	Ok(v13::ToEnvoyResponseBodyWindowUpdate {
		consumed_bytes: x.consumed_bytes,
	})
}

pub fn convert_to_rivet_response_abort_v12_to_v13(
	x: v12::ToRivetResponseAbort,
) -> Result<v13::ToRivetResponseAbort> {
	Ok(v13::ToRivetResponseAbort {
		reason: convert_http_stream_abort_reason_v12_to_v13(x.reason)?,
	})
}

pub fn convert_to_envoy_web_socket_open_v12_to_v13(
	x: v12::ToEnvoyWebSocketOpen,
) -> Result<v13::ToEnvoyWebSocketOpen> {
	Ok(v13::ToEnvoyWebSocketOpen {
		actor_id: x.actor_id,
		actor_generation: x.actor_generation,
		path: x.path,
		headers: x.headers,
		group: x.group,
	})
}

pub fn convert_to_envoy_web_socket_message_v12_to_v13(
	x: v12::ToEnvoyWebSocketMessage,
) -> Result<v13::ToEnvoyWebSocketMessage> {
	Ok(v13::ToEnvoyWebSocketMessage {
		data: x.data,
		binary: x.binary,
	})
}

pub fn convert_to_envoy_web_socket_close_v12_to_v13(
	x: v12::ToEnvoyWebSocketClose,
) -> Result<v13::ToEnvoyWebSocketClose> {
	Ok(v13::ToEnvoyWebSocketClose {
		code: x.code,
		reason: x.reason,
	})
}

pub fn convert_to_rivet_web_socket_open_v12_to_v13(
	x: v12::ToRivetWebSocketOpen,
) -> Result<v13::ToRivetWebSocketOpen> {
	Ok(v13::ToRivetWebSocketOpen {
		can_hibernate: x.can_hibernate,
	})
}

pub fn convert_to_rivet_web_socket_message_v12_to_v13(
	x: v12::ToRivetWebSocketMessage,
) -> Result<v13::ToRivetWebSocketMessage> {
	Ok(v13::ToRivetWebSocketMessage {
		data: x.data,
		binary: x.binary,
	})
}

pub fn convert_to_rivet_web_socket_message_ack_v12_to_v13(
	x: v12::ToRivetWebSocketMessageAck,
) -> Result<v13::ToRivetWebSocketMessageAck> {
	Ok(v13::ToRivetWebSocketMessageAck { index: x.index })
}

pub fn convert_to_rivet_web_socket_close_v12_to_v13(
	x: v12::ToRivetWebSocketClose,
) -> Result<v13::ToRivetWebSocketClose> {
	let refusal = legacy_close_refusal(x.reason.as_deref());
	Ok(v13::ToRivetWebSocketClose {
		code: x.code,
		reason: x.reason,
		hibernate: x.hibernate,
		refusal,
	})
}

pub fn convert_to_rivet_tunnel_message_kind_v12_to_v13(
	x: v12::ToRivetTunnelMessageKind,
) -> Result<v13::ToRivetTunnelMessageKind> {
	Ok(match x {
		v12::ToRivetTunnelMessageKind::ToRivetResponseStart(v) => {
			v13::ToRivetTunnelMessageKind::ToRivetResponseStart(
				convert_to_rivet_response_start_v12_to_v13(v)?,
			)
		}
		v12::ToRivetTunnelMessageKind::ToRivetResponseChunk(v) => {
			v13::ToRivetTunnelMessageKind::ToRivetResponseChunk(
				convert_to_rivet_response_chunk_v12_to_v13(v)?,
			)
		}
		v12::ToRivetTunnelMessageKind::ToRivetResponseAbort(v) => {
			v13::ToRivetTunnelMessageKind::ToRivetResponseAbort(
				convert_to_rivet_response_abort_v12_to_v13(v)?,
			)
		}
		v12::ToRivetTunnelMessageKind::ToRivetRequestBodyWindowUpdate(v) => {
			v13::ToRivetTunnelMessageKind::ToRivetRequestBodyWindowUpdate(
				convert_to_rivet_request_body_window_update_v12_to_v13(v)?,
			)
		}
		v12::ToRivetTunnelMessageKind::ToRivetRequestBodyCancel => {
			v13::ToRivetTunnelMessageKind::ToRivetRequestBodyCancel
		}
		v12::ToRivetTunnelMessageKind::ToRivetWebSocketOpen(v) => {
			v13::ToRivetTunnelMessageKind::ToRivetWebSocketOpen(
				convert_to_rivet_web_socket_open_v12_to_v13(v)?,
			)
		}
		v12::ToRivetTunnelMessageKind::ToRivetWebSocketMessage(v) => {
			v13::ToRivetTunnelMessageKind::ToRivetWebSocketMessage(
				convert_to_rivet_web_socket_message_v12_to_v13(v)?,
			)
		}
		v12::ToRivetTunnelMessageKind::ToRivetWebSocketMessageAck(v) => {
			v13::ToRivetTunnelMessageKind::ToRivetWebSocketMessageAck(
				convert_to_rivet_web_socket_message_ack_v12_to_v13(v)?,
			)
		}
		v12::ToRivetTunnelMessageKind::ToRivetWebSocketClose(v) => {
			v13::ToRivetTunnelMessageKind::ToRivetWebSocketClose(
				convert_to_rivet_web_socket_close_v12_to_v13(v)?,
			)
		}
	})
}

pub fn convert_to_rivet_tunnel_message_v12_to_v13(
	x: v12::ToRivetTunnelMessage,
) -> Result<v13::ToRivetTunnelMessage> {
	Ok(v13::ToRivetTunnelMessage {
		message_id: convert_message_id_v12_to_v13(x.message_id)?,
		message_kind: convert_to_rivet_tunnel_message_kind_v12_to_v13(x.message_kind)?,
	})
}

pub fn convert_to_envoy_tunnel_message_kind_v12_to_v13(
	x: v12::ToEnvoyTunnelMessageKind,
) -> Result<v13::ToEnvoyTunnelMessageKind> {
	Ok(match x {
		v12::ToEnvoyTunnelMessageKind::ToEnvoyRequestStart(v) => {
			v13::ToEnvoyTunnelMessageKind::ToEnvoyRequestStart(
				convert_to_envoy_request_start_v12_to_v13(v)?,
			)
		}
		v12::ToEnvoyTunnelMessageKind::ToEnvoyRequestChunk(v) => {
			v13::ToEnvoyTunnelMessageKind::ToEnvoyRequestChunk(
				convert_to_envoy_request_chunk_v12_to_v13(v)?,
			)
		}
		v12::ToEnvoyTunnelMessageKind::ToEnvoyRequestAbort(v) => {
			v13::ToEnvoyTunnelMessageKind::ToEnvoyRequestAbort(
				convert_to_envoy_request_abort_v12_to_v13(v)?,
			)
		}
		v12::ToEnvoyTunnelMessageKind::ToEnvoyRequestBodyCancel => {
			v13::ToEnvoyTunnelMessageKind::ToEnvoyRequestBodyCancel
		}
		v12::ToEnvoyTunnelMessageKind::ToEnvoyResponseBodyWindowUpdate(v) => {
			v13::ToEnvoyTunnelMessageKind::ToEnvoyResponseBodyWindowUpdate(
				convert_to_envoy_response_body_window_update_v12_to_v13(v)?,
			)
		}
		v12::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketOpen(v) => {
			v13::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketOpen(
				convert_to_envoy_web_socket_open_v12_to_v13(v)?,
			)
		}
		v12::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketMessage(v) => {
			v13::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketMessage(
				convert_to_envoy_web_socket_message_v12_to_v13(v)?,
			)
		}
		v12::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketClose(v) => {
			v13::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketClose(
				convert_to_envoy_web_socket_close_v12_to_v13(v)?,
			)
		}
	})
}

pub fn convert_to_envoy_tunnel_message_v12_to_v13(
	x: v12::ToEnvoyTunnelMessage,
) -> Result<v13::ToEnvoyTunnelMessage> {
	Ok(v13::ToEnvoyTunnelMessage {
		message_id: convert_message_id_v12_to_v13(x.message_id)?,
		message_kind: convert_to_envoy_tunnel_message_kind_v12_to_v13(x.message_kind)?,
	})
}

pub fn convert_to_envoy_ping_v12_to_v13(x: v12::ToEnvoyPing) -> Result<v13::ToEnvoyPing> {
	Ok(v13::ToEnvoyPing { ts: x.ts })
}

pub fn convert_to_rivet_metadata_v12_to_v13(
	x: v12::ToRivetMetadata,
) -> Result<v13::ToRivetMetadata> {
	Ok(v13::ToRivetMetadata {
		prepopulate_actor_names: x
			.prepopulate_actor_names
			.map(|v| {
				v.into_iter()
					.map(|(k, v)| -> Result<_> { Ok((k, convert_actor_name_v12_to_v13(v)?)) })
					.collect::<Result<_>>()
			})
			.transpose()?,
		metadata: x.metadata,
		actor_count: x.actor_count,
	})
}

pub fn convert_to_rivet_events_v12_to_v13(x: v12::ToRivetEvents) -> Result<v13::ToRivetEvents> {
	Ok(x.into_iter()
		.map(|v| convert_event_wrapper_v12_to_v13(v))
		.collect::<Result<Vec<_>>>()?)
}

pub fn convert_to_rivet_ack_commands_v12_to_v13(
	x: v12::ToRivetAckCommands,
) -> Result<v13::ToRivetAckCommands> {
	Ok(v13::ToRivetAckCommands {
		last_command_checkpoints: x
			.last_command_checkpoints
			.into_iter()
			.map(|v| convert_actor_checkpoint_v12_to_v13(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_to_rivet_pong_v12_to_v13(x: v12::ToRivetPong) -> Result<v13::ToRivetPong> {
	Ok(v13::ToRivetPong {
		ts: x.ts,
		actor_count: x.actor_count,
	})
}

pub fn convert_to_rivet_kv_request_v12_to_v13(
	x: v12::ToRivetKvRequest,
) -> Result<v13::ToRivetKvRequest> {
	Ok(v13::ToRivetKvRequest {
		actor_id: x.actor_id,
		request_id: x.request_id,
		data: convert_kv_request_data_v12_to_v13(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_get_pages_request_v12_to_v13(
	x: v12::ToRivetSqliteGetPagesRequest,
) -> Result<v13::ToRivetSqliteGetPagesRequest> {
	Ok(v13::ToRivetSqliteGetPagesRequest {
		request_id: x.request_id,
		data: convert_sqlite_get_pages_request_v12_to_v13(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_commit_request_v12_to_v13(
	x: v12::ToRivetSqliteCommitRequest,
) -> Result<v13::ToRivetSqliteCommitRequest> {
	Ok(v13::ToRivetSqliteCommitRequest {
		request_id: x.request_id,
		data: convert_sqlite_commit_request_v12_to_v13(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_commit_stage_begin_request_v12_to_v13(
	x: v12::ToRivetSqliteCommitStageBeginRequest,
) -> Result<v13::ToRivetSqliteCommitStageBeginRequest> {
	Ok(v13::ToRivetSqliteCommitStageBeginRequest {
		request_id: x.request_id,
		data: convert_sqlite_commit_stage_begin_request_v12_to_v13(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_commit_stage_segment_request_v12_to_v13(
	x: v12::ToRivetSqliteCommitStageSegmentRequest,
) -> Result<v13::ToRivetSqliteCommitStageSegmentRequest> {
	Ok(v13::ToRivetSqliteCommitStageSegmentRequest {
		request_id: x.request_id,
		data: convert_sqlite_commit_stage_segment_request_v12_to_v13(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_commit_finalize_request_v12_to_v13(
	x: v12::ToRivetSqliteCommitFinalizeRequest,
) -> Result<v13::ToRivetSqliteCommitFinalizeRequest> {
	Ok(v13::ToRivetSqliteCommitFinalizeRequest {
		request_id: x.request_id,
		data: convert_sqlite_commit_finalize_request_v12_to_v13(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_exec_request_v12_to_v13(
	x: v12::ToRivetSqliteExecRequest,
) -> Result<v13::ToRivetSqliteExecRequest> {
	Ok(v13::ToRivetSqliteExecRequest {
		request_id: x.request_id,
		data: convert_sqlite_exec_request_v12_to_v13(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_execute_request_v12_to_v13(
	x: v12::ToRivetSqliteExecuteRequest,
) -> Result<v13::ToRivetSqliteExecuteRequest> {
	Ok(v13::ToRivetSqliteExecuteRequest {
		request_id: x.request_id,
		data: convert_sqlite_execute_request_v12_to_v13(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_execute_batch_request_v12_to_v13(
	x: v12::ToRivetSqliteExecuteBatchRequest,
) -> Result<v13::ToRivetSqliteExecuteBatchRequest> {
	Ok(v13::ToRivetSqliteExecuteBatchRequest {
		request_id: x.request_id,
		data: convert_sqlite_execute_batch_request_v12_to_v13(x.data)?,
	})
}

pub fn convert_to_rivet_v12_to_v13(x: v12::ToRivet) -> Result<v13::ToRivet> {
	Ok(match x {
		v12::ToRivet::ToRivetMetadata(v) => {
			v13::ToRivet::ToRivetMetadata(convert_to_rivet_metadata_v12_to_v13(v)?)
		}
		v12::ToRivet::ToRivetEvents(v) => {
			v13::ToRivet::ToRivetEvents(convert_to_rivet_events_v12_to_v13(v)?)
		}
		v12::ToRivet::ToRivetAckCommands(v) => {
			v13::ToRivet::ToRivetAckCommands(convert_to_rivet_ack_commands_v12_to_v13(v)?)
		}
		v12::ToRivet::ToRivetStopping => v13::ToRivet::ToRivetStopping,
		v12::ToRivet::ToRivetPong(v) => {
			v13::ToRivet::ToRivetPong(convert_to_rivet_pong_v12_to_v13(v)?)
		}
		v12::ToRivet::ToRivetKvRequest(v) => {
			v13::ToRivet::ToRivetKvRequest(convert_to_rivet_kv_request_v12_to_v13(v)?)
		}
		v12::ToRivet::ToRivetTunnelMessage(v) => {
			v13::ToRivet::ToRivetTunnelMessage(convert_to_rivet_tunnel_message_v12_to_v13(v)?)
		}
		v12::ToRivet::ToRivetSqliteGetPagesRequest(v) => {
			v13::ToRivet::ToRivetSqliteGetPagesRequest(
				convert_to_rivet_sqlite_get_pages_request_v12_to_v13(v)?,
			)
		}
		v12::ToRivet::ToRivetSqliteCommitRequest(v) => v13::ToRivet::ToRivetSqliteCommitRequest(
			convert_to_rivet_sqlite_commit_request_v12_to_v13(v)?,
		),
		v12::ToRivet::ToRivetSqliteCommitStageBeginRequest(v) => {
			v13::ToRivet::ToRivetSqliteCommitStageBeginRequest(
				convert_to_rivet_sqlite_commit_stage_begin_request_v12_to_v13(v)?,
			)
		}
		v12::ToRivet::ToRivetSqliteCommitStageSegmentRequest(v) => {
			v13::ToRivet::ToRivetSqliteCommitStageSegmentRequest(
				convert_to_rivet_sqlite_commit_stage_segment_request_v12_to_v13(v)?,
			)
		}
		v12::ToRivet::ToRivetSqliteCommitFinalizeRequest(v) => {
			v13::ToRivet::ToRivetSqliteCommitFinalizeRequest(
				convert_to_rivet_sqlite_commit_finalize_request_v12_to_v13(v)?,
			)
		}
		v12::ToRivet::ToRivetSqliteExecRequest(v) => v13::ToRivet::ToRivetSqliteExecRequest(
			convert_to_rivet_sqlite_exec_request_v12_to_v13(v)?,
		),
		v12::ToRivet::ToRivetSqliteExecuteRequest(v) => v13::ToRivet::ToRivetSqliteExecuteRequest(
			convert_to_rivet_sqlite_execute_request_v12_to_v13(v)?,
		),
		v12::ToRivet::ToRivetSqliteExecuteBatchRequest(v) => {
			v13::ToRivet::ToRivetSqliteExecuteBatchRequest(
				convert_to_rivet_sqlite_execute_batch_request_v12_to_v13(v)?,
			)
		}
	})
}

pub fn convert_protocol_metadata_v12_to_v13(
	x: v12::ProtocolMetadata,
) -> Result<v13::ProtocolMetadata> {
	Ok(v13::ProtocolMetadata {
		envoy_lost_threshold: x.envoy_lost_threshold,
		actor_stop_threshold: x.actor_stop_threshold,
		max_response_payload_size: x.max_response_payload_size,
		envoy_drain_period: x.envoy_drain_period,
		alarm_ack_timeout: x.alarm_ack_timeout,
	})
}

pub fn convert_to_envoy_init_v12_to_v13(x: v12::ToEnvoyInit) -> Result<v13::ToEnvoyInit> {
	Ok(v13::ToEnvoyInit {
		metadata: convert_protocol_metadata_v12_to_v13(x.metadata)?,
	})
}

pub fn convert_to_envoy_commands_v12_to_v13(
	x: v12::ToEnvoyCommands,
) -> Result<v13::ToEnvoyCommands> {
	Ok(x.into_iter()
		.map(|v| convert_command_wrapper_v12_to_v13(v))
		.collect::<Result<Vec<_>>>()?)
}

pub fn convert_to_envoy_ack_events_v12_to_v13(
	x: v12::ToEnvoyAckEvents,
) -> Result<v13::ToEnvoyAckEvents> {
	Ok(v13::ToEnvoyAckEvents {
		last_event_checkpoints: x
			.last_event_checkpoints
			.into_iter()
			.map(|v| convert_actor_checkpoint_v12_to_v13(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_to_envoy_kv_response_v12_to_v13(
	x: v12::ToEnvoyKvResponse,
) -> Result<v13::ToEnvoyKvResponse> {
	Ok(v13::ToEnvoyKvResponse {
		request_id: x.request_id,
		data: convert_kv_response_data_v12_to_v13(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_get_pages_response_v12_to_v13(
	x: v12::ToEnvoySqliteGetPagesResponse,
) -> Result<v13::ToEnvoySqliteGetPagesResponse> {
	Ok(v13::ToEnvoySqliteGetPagesResponse {
		request_id: x.request_id,
		data: convert_sqlite_get_pages_response_v12_to_v13(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_commit_response_v12_to_v13(
	x: v12::ToEnvoySqliteCommitResponse,
) -> Result<v13::ToEnvoySqliteCommitResponse> {
	Ok(v13::ToEnvoySqliteCommitResponse {
		request_id: x.request_id,
		data: convert_sqlite_commit_response_v12_to_v13(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_commit_stage_begin_response_v12_to_v13(
	x: v12::ToEnvoySqliteCommitStageBeginResponse,
) -> Result<v13::ToEnvoySqliteCommitStageBeginResponse> {
	Ok(v13::ToEnvoySqliteCommitStageBeginResponse {
		request_id: x.request_id,
		data: convert_sqlite_commit_stage_begin_response_v12_to_v13(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_commit_stage_segment_response_v12_to_v13(
	x: v12::ToEnvoySqliteCommitStageSegmentResponse,
) -> Result<v13::ToEnvoySqliteCommitStageSegmentResponse> {
	Ok(v13::ToEnvoySqliteCommitStageSegmentResponse {
		request_id: x.request_id,
		data: convert_sqlite_commit_stage_segment_response_v12_to_v13(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_commit_finalize_response_v12_to_v13(
	x: v12::ToEnvoySqliteCommitFinalizeResponse,
) -> Result<v13::ToEnvoySqliteCommitFinalizeResponse> {
	Ok(v13::ToEnvoySqliteCommitFinalizeResponse {
		request_id: x.request_id,
		data: convert_sqlite_commit_finalize_response_v12_to_v13(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_exec_response_v12_to_v13(
	x: v12::ToEnvoySqliteExecResponse,
) -> Result<v13::ToEnvoySqliteExecResponse> {
	Ok(v13::ToEnvoySqliteExecResponse {
		request_id: x.request_id,
		data: convert_sqlite_exec_response_v12_to_v13(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_execute_response_v12_to_v13(
	x: v12::ToEnvoySqliteExecuteResponse,
) -> Result<v13::ToEnvoySqliteExecuteResponse> {
	Ok(v13::ToEnvoySqliteExecuteResponse {
		request_id: x.request_id,
		data: convert_sqlite_execute_response_v12_to_v13(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_execute_batch_response_v12_to_v13(
	x: v12::ToEnvoySqliteExecuteBatchResponse,
) -> Result<v13::ToEnvoySqliteExecuteBatchResponse> {
	Ok(v13::ToEnvoySqliteExecuteBatchResponse {
		request_id: x.request_id,
		data: convert_sqlite_execute_batch_response_v12_to_v13(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_prove_tail_v12_to_v13(
	x: v12::ToEnvoySqliteProveTail,
) -> Result<v13::ToEnvoySqliteProveTail> {
	Ok(v13::ToEnvoySqliteProveTail {
		actor_id: x.actor_id,
		generation: x.generation,
	})
}

pub fn convert_to_envoy_pre_connect_v12_to_v13(
	x: v12::ToEnvoyPreConnect,
) -> Result<v13::ToEnvoyPreConnect> {
	Ok(v13::ToEnvoyPreConnect {
		worker_id: x.worker_id,
		envoy_connections: x.envoy_connections,
	})
}

pub fn convert_to_envoy_v12_to_v13(x: v12::ToEnvoy) -> Result<v13::ToEnvoy> {
	Ok(match x {
		v12::ToEnvoy::ToEnvoyInit(v) => {
			v13::ToEnvoy::ToEnvoyInit(convert_to_envoy_init_v12_to_v13(v)?)
		}
		v12::ToEnvoy::ToEnvoyCommands(v) => {
			v13::ToEnvoy::ToEnvoyCommands(convert_to_envoy_commands_v12_to_v13(v)?)
		}
		v12::ToEnvoy::ToEnvoyAckEvents(v) => {
			v13::ToEnvoy::ToEnvoyAckEvents(convert_to_envoy_ack_events_v12_to_v13(v)?)
		}
		v12::ToEnvoy::ToEnvoyKvResponse(v) => {
			v13::ToEnvoy::ToEnvoyKvResponse(convert_to_envoy_kv_response_v12_to_v13(v)?)
		}
		v12::ToEnvoy::ToEnvoyTunnelMessage(v) => {
			v13::ToEnvoy::ToEnvoyTunnelMessage(convert_to_envoy_tunnel_message_v12_to_v13(v)?)
		}
		v12::ToEnvoy::ToEnvoyPing(v) => {
			v13::ToEnvoy::ToEnvoyPing(convert_to_envoy_ping_v12_to_v13(v)?)
		}
		v12::ToEnvoy::ToEnvoySqliteGetPagesResponse(v) => {
			v13::ToEnvoy::ToEnvoySqliteGetPagesResponse(
				convert_to_envoy_sqlite_get_pages_response_v12_to_v13(v)?,
			)
		}
		v12::ToEnvoy::ToEnvoySqliteCommitResponse(v) => v13::ToEnvoy::ToEnvoySqliteCommitResponse(
			convert_to_envoy_sqlite_commit_response_v12_to_v13(v)?,
		),
		v12::ToEnvoy::ToEnvoySqliteCommitStageBeginResponse(v) => {
			v13::ToEnvoy::ToEnvoySqliteCommitStageBeginResponse(
				convert_to_envoy_sqlite_commit_stage_begin_response_v12_to_v13(v)?,
			)
		}
		v12::ToEnvoy::ToEnvoySqliteCommitStageSegmentResponse(v) => {
			v13::ToEnvoy::ToEnvoySqliteCommitStageSegmentResponse(
				convert_to_envoy_sqlite_commit_stage_segment_response_v12_to_v13(v)?,
			)
		}
		v12::ToEnvoy::ToEnvoySqliteCommitFinalizeResponse(v) => {
			v13::ToEnvoy::ToEnvoySqliteCommitFinalizeResponse(
				convert_to_envoy_sqlite_commit_finalize_response_v12_to_v13(v)?,
			)
		}
		v12::ToEnvoy::ToEnvoySqliteExecResponse(v) => v13::ToEnvoy::ToEnvoySqliteExecResponse(
			convert_to_envoy_sqlite_exec_response_v12_to_v13(v)?,
		),
		v12::ToEnvoy::ToEnvoySqliteExecuteResponse(v) => {
			v13::ToEnvoy::ToEnvoySqliteExecuteResponse(
				convert_to_envoy_sqlite_execute_response_v12_to_v13(v)?,
			)
		}
		v12::ToEnvoy::ToEnvoySqliteExecuteBatchResponse(v) => {
			v13::ToEnvoy::ToEnvoySqliteExecuteBatchResponse(
				convert_to_envoy_sqlite_execute_batch_response_v12_to_v13(v)?,
			)
		}
		v12::ToEnvoy::ToEnvoySqliteProveTail(v) => {
			v13::ToEnvoy::ToEnvoySqliteProveTail(convert_to_envoy_sqlite_prove_tail_v12_to_v13(v)?)
		}
		v12::ToEnvoy::ToEnvoyPreConnect(v) => {
			v13::ToEnvoy::ToEnvoyPreConnect(convert_to_envoy_pre_connect_v12_to_v13(v)?)
		}
	})
}

pub fn convert_to_envoy_conn_ping_v12_to_v13(
	x: v12::ToEnvoyConnPing,
) -> Result<v13::ToEnvoyConnPing> {
	Ok(v13::ToEnvoyConnPing {
		gateway_id: x.gateway_id,
		request_id: x.request_id,
		ts: x.ts,
	})
}

pub fn convert_to_envoy_conn_v12_to_v13(x: v12::ToEnvoyConn) -> Result<v13::ToEnvoyConn> {
	Ok(match x {
		v12::ToEnvoyConn::ToEnvoyConnPing(v) => {
			v13::ToEnvoyConn::ToEnvoyConnPing(convert_to_envoy_conn_ping_v12_to_v13(v)?)
		}
		v12::ToEnvoyConn::ToEnvoyConnClose => v13::ToEnvoyConn::ToEnvoyConnClose,
		v12::ToEnvoyConn::ToEnvoyCommands(v) => {
			v13::ToEnvoyConn::ToEnvoyCommands(convert_to_envoy_commands_v12_to_v13(v)?)
		}
		v12::ToEnvoyConn::ToEnvoyAckEvents(v) => {
			v13::ToEnvoyConn::ToEnvoyAckEvents(convert_to_envoy_ack_events_v12_to_v13(v)?)
		}
		v12::ToEnvoyConn::ToEnvoyTunnelMessage(v) => {
			v13::ToEnvoyConn::ToEnvoyTunnelMessage(convert_to_envoy_tunnel_message_v12_to_v13(v)?)
		}
	})
}

pub fn convert_to_gateway_pong_v12_to_v13(x: v12::ToGatewayPong) -> Result<v13::ToGatewayPong> {
	Ok(v13::ToGatewayPong {
		request_id: x.request_id,
		ts: x.ts,
	})
}

pub fn convert_to_gateway_v12_to_v13(x: v12::ToGateway) -> Result<v13::ToGateway> {
	Ok(match x {
		v12::ToGateway::ToGatewayPong(v) => {
			v13::ToGateway::ToGatewayPong(convert_to_gateway_pong_v12_to_v13(v)?)
		}
		v12::ToGateway::ToRivetTunnelMessage(v) => {
			v13::ToGateway::ToRivetTunnelMessage(convert_to_rivet_tunnel_message_v12_to_v13(v)?)
		}
	})
}

pub fn convert_to_outbound_actor_start_v12_to_v13(
	x: v12::ToOutboundActorStart,
) -> Result<v13::ToOutboundActorStart> {
	Ok(v13::ToOutboundActorStart {
		namespace_id: x.namespace_id,
		pool_name: x.pool_name,
		checkpoint: convert_actor_checkpoint_v12_to_v13(x.checkpoint)?,
		actor_config: convert_actor_config_v12_to_v13(x.actor_config)?,
	})
}

pub fn convert_to_outbound_v12_to_v13(x: v12::ToOutbound) -> Result<v13::ToOutbound> {
	Ok(match x {
		v12::ToOutbound::ToOutboundActorStart(v) => {
			v13::ToOutbound::ToOutboundActorStart(convert_to_outbound_actor_start_v12_to_v13(v)?)
		}
	})
}

pub fn convert_kv_metadata_v13_to_v12(x: v13::KvMetadata) -> Result<v12::KvMetadata> {
	Ok(v12::KvMetadata {
		version: x.version,
		update_ts: x.update_ts,
	})
}

pub fn convert_kv_list_range_query_v13_to_v12(
	x: v13::KvListRangeQuery,
) -> Result<v12::KvListRangeQuery> {
	Ok(v12::KvListRangeQuery {
		start: x.start,
		end: x.end,
		exclusive: x.exclusive,
	})
}

pub fn convert_kv_list_prefix_query_v13_to_v12(
	x: v13::KvListPrefixQuery,
) -> Result<v12::KvListPrefixQuery> {
	Ok(v12::KvListPrefixQuery { key: x.key })
}

pub fn convert_kv_list_query_v13_to_v12(x: v13::KvListQuery) -> Result<v12::KvListQuery> {
	Ok(match x {
		v13::KvListQuery::KvListAllQuery => v12::KvListQuery::KvListAllQuery,
		v13::KvListQuery::KvListRangeQuery(v) => {
			v12::KvListQuery::KvListRangeQuery(convert_kv_list_range_query_v13_to_v12(v)?)
		}
		v13::KvListQuery::KvListPrefixQuery(v) => {
			v12::KvListQuery::KvListPrefixQuery(convert_kv_list_prefix_query_v13_to_v12(v)?)
		}
	})
}

pub fn convert_kv_get_request_v13_to_v12(x: v13::KvGetRequest) -> Result<v12::KvGetRequest> {
	Ok(v12::KvGetRequest { keys: x.keys })
}

pub fn convert_kv_list_request_v13_to_v12(x: v13::KvListRequest) -> Result<v12::KvListRequest> {
	Ok(v12::KvListRequest {
		query: convert_kv_list_query_v13_to_v12(x.query)?,
		reverse: x.reverse,
		limit: x.limit,
	})
}

pub fn convert_kv_put_request_v13_to_v12(x: v13::KvPutRequest) -> Result<v12::KvPutRequest> {
	Ok(v12::KvPutRequest {
		keys: x.keys,
		values: x.values,
	})
}

pub fn convert_kv_delete_request_v13_to_v12(
	x: v13::KvDeleteRequest,
) -> Result<v12::KvDeleteRequest> {
	Ok(v12::KvDeleteRequest { keys: x.keys })
}

pub fn convert_kv_delete_range_request_v13_to_v12(
	x: v13::KvDeleteRangeRequest,
) -> Result<v12::KvDeleteRangeRequest> {
	Ok(v12::KvDeleteRangeRequest {
		start: x.start,
		end: x.end,
	})
}

pub fn convert_kv_error_response_v13_to_v12(
	x: v13::KvErrorResponse,
) -> Result<v12::KvErrorResponse> {
	Ok(v12::KvErrorResponse { message: x.message })
}

pub fn convert_kv_get_response_v13_to_v12(x: v13::KvGetResponse) -> Result<v12::KvGetResponse> {
	Ok(v12::KvGetResponse {
		keys: x.keys,
		values: x.values,
		metadata: x
			.metadata
			.into_iter()
			.map(|v| convert_kv_metadata_v13_to_v12(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_kv_list_response_v13_to_v12(x: v13::KvListResponse) -> Result<v12::KvListResponse> {
	Ok(v12::KvListResponse {
		keys: x.keys,
		values: x.values,
		metadata: x
			.metadata
			.into_iter()
			.map(|v| convert_kv_metadata_v13_to_v12(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_kv_request_data_v13_to_v12(x: v13::KvRequestData) -> Result<v12::KvRequestData> {
	Ok(match x {
		v13::KvRequestData::KvGetRequest(v) => {
			v12::KvRequestData::KvGetRequest(convert_kv_get_request_v13_to_v12(v)?)
		}
		v13::KvRequestData::KvListRequest(v) => {
			v12::KvRequestData::KvListRequest(convert_kv_list_request_v13_to_v12(v)?)
		}
		v13::KvRequestData::KvPutRequest(v) => {
			v12::KvRequestData::KvPutRequest(convert_kv_put_request_v13_to_v12(v)?)
		}
		v13::KvRequestData::KvDeleteRequest(v) => {
			v12::KvRequestData::KvDeleteRequest(convert_kv_delete_request_v13_to_v12(v)?)
		}
		v13::KvRequestData::KvDeleteRangeRequest(v) => {
			v12::KvRequestData::KvDeleteRangeRequest(convert_kv_delete_range_request_v13_to_v12(v)?)
		}
		v13::KvRequestData::KvDropRequest => v12::KvRequestData::KvDropRequest,
	})
}

pub fn convert_kv_response_data_v13_to_v12(x: v13::KvResponseData) -> Result<v12::KvResponseData> {
	Ok(match x {
		v13::KvResponseData::KvErrorResponse(v) => {
			v12::KvResponseData::KvErrorResponse(convert_kv_error_response_v13_to_v12(v)?)
		}
		v13::KvResponseData::KvGetResponse(v) => {
			v12::KvResponseData::KvGetResponse(convert_kv_get_response_v13_to_v12(v)?)
		}
		v13::KvResponseData::KvListResponse(v) => {
			v12::KvResponseData::KvListResponse(convert_kv_list_response_v13_to_v12(v)?)
		}
		v13::KvResponseData::KvPutResponse => v12::KvResponseData::KvPutResponse,
		v13::KvResponseData::KvDeleteResponse => v12::KvResponseData::KvDeleteResponse,
		v13::KvResponseData::KvDropResponse => v12::KvResponseData::KvDropResponse,
	})
}

pub fn convert_sqlite_dirty_page_v13_to_v12(
	x: v13::SqliteDirtyPage,
) -> Result<v12::SqliteDirtyPage> {
	Ok(v12::SqliteDirtyPage {
		pgno: x.pgno,
		bytes: x.bytes,
	})
}

pub fn convert_sqlite_fetched_page_v13_to_v12(
	x: v13::SqliteFetchedPage,
) -> Result<v12::SqliteFetchedPage> {
	Ok(v12::SqliteFetchedPage {
		pgno: x.pgno,
		bytes: x.bytes,
	})
}

pub fn convert_sqlite_get_pages_request_v13_to_v12(
	x: v13::SqliteGetPagesRequest,
) -> Result<v12::SqliteGetPagesRequest> {
	Ok(v12::SqliteGetPagesRequest {
		actor_id: x.actor_id,
		pgnos: x.pgnos,
		expected_generation: x.expected_generation,
		expected_head_txid: x.expected_head_txid,
	})
}

pub fn convert_sqlite_get_pages_ok_v13_to_v12(
	x: v13::SqliteGetPagesOk,
) -> Result<v12::SqliteGetPagesOk> {
	Ok(v12::SqliteGetPagesOk {
		pages: x
			.pages
			.into_iter()
			.map(|v| convert_sqlite_fetched_page_v13_to_v12(v))
			.collect::<Result<Vec<_>>>()?,
		head_txid: x.head_txid,
	})
}

pub fn convert_sqlite_error_response_v13_to_v12(
	x: v13::SqliteErrorResponse,
) -> Result<v12::SqliteErrorResponse> {
	Ok(v12::SqliteErrorResponse {
		group: x.group,
		code: x.code,
		message: x.message,
	})
}

pub fn convert_sqlite_get_pages_response_v13_to_v12(
	x: v13::SqliteGetPagesResponse,
) -> Result<v12::SqliteGetPagesResponse> {
	Ok(match x {
		v13::SqliteGetPagesResponse::SqliteGetPagesOk(v) => {
			v12::SqliteGetPagesResponse::SqliteGetPagesOk(convert_sqlite_get_pages_ok_v13_to_v12(
				v,
			)?)
		}
		v13::SqliteGetPagesResponse::SqliteErrorResponse(v) => {
			v12::SqliteGetPagesResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v13_to_v12(v)?,
			)
		}
	})
}

pub fn convert_sqlite_commit_request_v13_to_v12(
	x: v13::SqliteCommitRequest,
) -> Result<v12::SqliteCommitRequest> {
	Ok(v12::SqliteCommitRequest {
		actor_id: x.actor_id,
		dirty_pages: x
			.dirty_pages
			.into_iter()
			.map(|v| convert_sqlite_dirty_page_v13_to_v12(v))
			.collect::<Result<Vec<_>>>()?,
		db_size_pages: x.db_size_pages,
		now_ms: x.now_ms,
		expected_generation: x.expected_generation,
		expected_head_txid: x.expected_head_txid,
	})
}

pub fn convert_sqlite_commit_ok_v13_to_v12(x: v13::SqliteCommitOk) -> Result<v12::SqliteCommitOk> {
	Ok(v12::SqliteCommitOk {
		head_txid: x.head_txid,
	})
}

pub fn convert_sqlite_commit_response_v13_to_v12(
	x: v13::SqliteCommitResponse,
) -> Result<v12::SqliteCommitResponse> {
	Ok(match x {
		v13::SqliteCommitResponse::SqliteCommitOk(v) => {
			v12::SqliteCommitResponse::SqliteCommitOk(convert_sqlite_commit_ok_v13_to_v12(v)?)
		}
		v13::SqliteCommitResponse::SqliteErrorResponse(v) => {
			v12::SqliteCommitResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v13_to_v12(v)?,
			)
		}
	})
}

pub fn convert_sqlite_commit_stage_begin_request_v13_to_v12(
	x: v13::SqliteCommitStageBeginRequest,
) -> Result<v12::SqliteCommitStageBeginRequest> {
	Ok(v12::SqliteCommitStageBeginRequest {
		actor_id: x.actor_id,
		expected_generation: x.expected_generation,
		expected_head_txid: x.expected_head_txid,
	})
}

pub fn convert_sqlite_commit_stage_begin_ok_v13_to_v12(
	x: v13::SqliteCommitStageBeginOk,
) -> Result<v12::SqliteCommitStageBeginOk> {
	Ok(v12::SqliteCommitStageBeginOk { txid: x.txid })
}

pub fn convert_sqlite_commit_stage_begin_response_v13_to_v12(
	x: v13::SqliteCommitStageBeginResponse,
) -> Result<v12::SqliteCommitStageBeginResponse> {
	Ok(match x {
		v13::SqliteCommitStageBeginResponse::SqliteCommitStageBeginOk(v) => {
			v12::SqliteCommitStageBeginResponse::SqliteCommitStageBeginOk(
				convert_sqlite_commit_stage_begin_ok_v13_to_v12(v)?,
			)
		}
		v13::SqliteCommitStageBeginResponse::SqliteErrorResponse(v) => {
			v12::SqliteCommitStageBeginResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v13_to_v12(v)?,
			)
		}
	})
}

pub fn convert_sqlite_commit_stage_segment_request_v13_to_v12(
	x: v13::SqliteCommitStageSegmentRequest,
) -> Result<v12::SqliteCommitStageSegmentRequest> {
	Ok(v12::SqliteCommitStageSegmentRequest {
		actor_id: x.actor_id,
		expected_generation: x.expected_generation,
		txid: x.txid,
		first_pgno: x.first_pgno,
		dirty_pages: x
			.dirty_pages
			.into_iter()
			.map(|v| convert_sqlite_dirty_page_v13_to_v12(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_sqlite_commit_stage_segment_ok_v13_to_v12(
	x: v13::SqliteCommitStageSegmentOk,
) -> Result<v12::SqliteCommitStageSegmentOk> {
	Ok(v12::SqliteCommitStageSegmentOk {
		staged_bytes: x.staged_bytes,
	})
}

pub fn convert_sqlite_commit_stage_segment_response_v13_to_v12(
	x: v13::SqliteCommitStageSegmentResponse,
) -> Result<v12::SqliteCommitStageSegmentResponse> {
	Ok(match x {
		v13::SqliteCommitStageSegmentResponse::SqliteCommitStageSegmentOk(v) => {
			v12::SqliteCommitStageSegmentResponse::SqliteCommitStageSegmentOk(
				convert_sqlite_commit_stage_segment_ok_v13_to_v12(v)?,
			)
		}
		v13::SqliteCommitStageSegmentResponse::SqliteErrorResponse(v) => {
			v12::SqliteCommitStageSegmentResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v13_to_v12(v)?,
			)
		}
	})
}

pub fn convert_sqlite_commit_finalize_request_v13_to_v12(
	x: v13::SqliteCommitFinalizeRequest,
) -> Result<v12::SqliteCommitFinalizeRequest> {
	Ok(v12::SqliteCommitFinalizeRequest {
		actor_id: x.actor_id,
		expected_generation: x.expected_generation,
		txid: x.txid,
		new_db_size_pages: x.new_db_size_pages,
		now_ms: x.now_ms,
		segment_first_pgnos: x.segment_first_pgnos,
	})
}

pub fn convert_sqlite_commit_finalize_ok_v13_to_v12(
	x: v13::SqliteCommitFinalizeOk,
) -> Result<v12::SqliteCommitFinalizeOk> {
	Ok(v12::SqliteCommitFinalizeOk {
		head_txid: x.head_txid,
	})
}

pub fn convert_sqlite_commit_finalize_response_v13_to_v12(
	x: v13::SqliteCommitFinalizeResponse,
) -> Result<v12::SqliteCommitFinalizeResponse> {
	Ok(match x {
		v13::SqliteCommitFinalizeResponse::SqliteCommitFinalizeOk(v) => {
			v12::SqliteCommitFinalizeResponse::SqliteCommitFinalizeOk(
				convert_sqlite_commit_finalize_ok_v13_to_v12(v)?,
			)
		}
		v13::SqliteCommitFinalizeResponse::SqliteErrorResponse(v) => {
			v12::SqliteCommitFinalizeResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v13_to_v12(v)?,
			)
		}
	})
}

pub fn convert_sqlite_value_integer_v13_to_v12(
	x: v13::SqliteValueInteger,
) -> Result<v12::SqliteValueInteger> {
	Ok(v12::SqliteValueInteger { value: x.value })
}

pub fn convert_sqlite_value_float_v13_to_v12(
	x: v13::SqliteValueFloat,
) -> Result<v12::SqliteValueFloat> {
	Ok(v12::SqliteValueFloat { value: x.value })
}

pub fn convert_sqlite_value_text_v13_to_v12(
	x: v13::SqliteValueText,
) -> Result<v12::SqliteValueText> {
	Ok(v12::SqliteValueText { value: x.value })
}

pub fn convert_sqlite_value_blob_v13_to_v12(
	x: v13::SqliteValueBlob,
) -> Result<v12::SqliteValueBlob> {
	Ok(v12::SqliteValueBlob { value: x.value })
}

pub fn convert_sqlite_bind_param_v13_to_v12(
	x: v13::SqliteBindParam,
) -> Result<v12::SqliteBindParam> {
	Ok(match x {
		v13::SqliteBindParam::SqliteValueNull => v12::SqliteBindParam::SqliteValueNull,
		v13::SqliteBindParam::SqliteValueInteger(v) => {
			v12::SqliteBindParam::SqliteValueInteger(convert_sqlite_value_integer_v13_to_v12(v)?)
		}
		v13::SqliteBindParam::SqliteValueFloat(v) => {
			v12::SqliteBindParam::SqliteValueFloat(convert_sqlite_value_float_v13_to_v12(v)?)
		}
		v13::SqliteBindParam::SqliteValueText(v) => {
			v12::SqliteBindParam::SqliteValueText(convert_sqlite_value_text_v13_to_v12(v)?)
		}
		v13::SqliteBindParam::SqliteValueBlob(v) => {
			v12::SqliteBindParam::SqliteValueBlob(convert_sqlite_value_blob_v13_to_v12(v)?)
		}
	})
}

pub fn convert_sqlite_column_value_v13_to_v12(
	x: v13::SqliteColumnValue,
) -> Result<v12::SqliteColumnValue> {
	Ok(match x {
		v13::SqliteColumnValue::SqliteValueNull => v12::SqliteColumnValue::SqliteValueNull,
		v13::SqliteColumnValue::SqliteValueInteger(v) => {
			v12::SqliteColumnValue::SqliteValueInteger(convert_sqlite_value_integer_v13_to_v12(v)?)
		}
		v13::SqliteColumnValue::SqliteValueFloat(v) => {
			v12::SqliteColumnValue::SqliteValueFloat(convert_sqlite_value_float_v13_to_v12(v)?)
		}
		v13::SqliteColumnValue::SqliteValueText(v) => {
			v12::SqliteColumnValue::SqliteValueText(convert_sqlite_value_text_v13_to_v12(v)?)
		}
		v13::SqliteColumnValue::SqliteValueBlob(v) => {
			v12::SqliteColumnValue::SqliteValueBlob(convert_sqlite_value_blob_v13_to_v12(v)?)
		}
	})
}

pub fn convert_sqlite_query_result_v13_to_v12(
	x: v13::SqliteQueryResult,
) -> Result<v12::SqliteQueryResult> {
	Ok(v12::SqliteQueryResult {
		columns: x.columns,
		rows: x
			.rows
			.into_iter()
			.map(|v| {
				v.into_iter()
					.map(|v| convert_sqlite_column_value_v13_to_v12(v))
					.collect::<Result<Vec<_>>>()
			})
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_sqlite_execute_result_v13_to_v12(
	x: v13::SqliteExecuteResult,
) -> Result<v12::SqliteExecuteResult> {
	Ok(v12::SqliteExecuteResult {
		columns: x.columns,
		rows: x
			.rows
			.into_iter()
			.map(|v| {
				v.into_iter()
					.map(|v| convert_sqlite_column_value_v13_to_v12(v))
					.collect::<Result<Vec<_>>>()
			})
			.collect::<Result<Vec<_>>>()?,
		changes: x.changes,
		last_insert_row_id: x.last_insert_row_id,
	})
}

pub fn convert_sqlite_exec_request_v13_to_v12(
	x: v13::SqliteExecRequest,
) -> Result<v12::SqliteExecRequest> {
	Ok(v12::SqliteExecRequest {
		namespace_id: x.namespace_id,
		actor_id: x.actor_id,
		generation: x.generation,
		sql: x.sql,
	})
}

pub fn convert_sqlite_execute_request_v13_to_v12(
	x: v13::SqliteExecuteRequest,
) -> Result<v12::SqliteExecuteRequest> {
	Ok(v12::SqliteExecuteRequest {
		namespace_id: x.namespace_id,
		actor_id: x.actor_id,
		generation: x.generation,
		sql: x.sql,
		params: x
			.params
			.map(|v| {
				v.into_iter()
					.map(|v| convert_sqlite_bind_param_v13_to_v12(v))
					.collect::<Result<Vec<_>>>()
			})
			.transpose()?,
	})
}

pub fn convert_sqlite_batch_statement_v13_to_v12(
	x: v13::SqliteBatchStatement,
) -> Result<v12::SqliteBatchStatement> {
	Ok(v12::SqliteBatchStatement {
		sql: x.sql,
		params: x
			.params
			.map(|v| {
				v.into_iter()
					.map(|v| convert_sqlite_bind_param_v13_to_v12(v))
					.collect::<Result<Vec<_>>>()
			})
			.transpose()?,
	})
}

pub fn convert_sqlite_execute_batch_request_v13_to_v12(
	x: v13::SqliteExecuteBatchRequest,
) -> Result<v12::SqliteExecuteBatchRequest> {
	Ok(v12::SqliteExecuteBatchRequest {
		namespace_id: x.namespace_id,
		actor_id: x.actor_id,
		generation: x.generation,
		statements: x
			.statements
			.into_iter()
			.map(|v| convert_sqlite_batch_statement_v13_to_v12(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_sqlite_exec_ok_v13_to_v12(x: v13::SqliteExecOk) -> Result<v12::SqliteExecOk> {
	Ok(v12::SqliteExecOk {
		result: convert_sqlite_query_result_v13_to_v12(x.result)?,
	})
}

pub fn convert_sqlite_execute_ok_v13_to_v12(
	x: v13::SqliteExecuteOk,
) -> Result<v12::SqliteExecuteOk> {
	Ok(v12::SqliteExecuteOk {
		result: convert_sqlite_execute_result_v13_to_v12(x.result)?,
	})
}

pub fn convert_sqlite_execute_batch_ok_v13_to_v12(
	x: v13::SqliteExecuteBatchOk,
) -> Result<v12::SqliteExecuteBatchOk> {
	Ok(v12::SqliteExecuteBatchOk {
		results: x
			.results
			.into_iter()
			.map(|v| convert_sqlite_execute_result_v13_to_v12(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_sqlite_exec_response_v13_to_v12(
	x: v13::SqliteExecResponse,
) -> Result<v12::SqliteExecResponse> {
	Ok(match x {
		v13::SqliteExecResponse::SqliteExecOk(v) => {
			v12::SqliteExecResponse::SqliteExecOk(convert_sqlite_exec_ok_v13_to_v12(v)?)
		}
		v13::SqliteExecResponse::SqliteErrorResponse(v) => {
			v12::SqliteExecResponse::SqliteErrorResponse(convert_sqlite_error_response_v13_to_v12(
				v,
			)?)
		}
	})
}

pub fn convert_sqlite_execute_response_v13_to_v12(
	x: v13::SqliteExecuteResponse,
) -> Result<v12::SqliteExecuteResponse> {
	Ok(match x {
		v13::SqliteExecuteResponse::SqliteExecuteOk(v) => {
			v12::SqliteExecuteResponse::SqliteExecuteOk(convert_sqlite_execute_ok_v13_to_v12(v)?)
		}
		v13::SqliteExecuteResponse::SqliteErrorResponse(v) => {
			v12::SqliteExecuteResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v13_to_v12(v)?,
			)
		}
	})
}

pub fn convert_sqlite_execute_batch_response_v13_to_v12(
	x: v13::SqliteExecuteBatchResponse,
) -> Result<v12::SqliteExecuteBatchResponse> {
	Ok(match x {
		v13::SqliteExecuteBatchResponse::SqliteExecuteBatchOk(v) => {
			v12::SqliteExecuteBatchResponse::SqliteExecuteBatchOk(
				convert_sqlite_execute_batch_ok_v13_to_v12(v)?,
			)
		}
		v13::SqliteExecuteBatchResponse::SqliteErrorResponse(v) => {
			v12::SqliteExecuteBatchResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v13_to_v12(v)?,
			)
		}
	})
}

pub fn convert_stop_code_v13_to_v12(x: v13::StopCode) -> Result<v12::StopCode> {
	Ok(match x {
		v13::StopCode::Ok => v12::StopCode::Ok,
		v13::StopCode::Error => v12::StopCode::Error,
	})
}

pub fn convert_actor_name_v13_to_v12(x: v13::ActorName) -> Result<v12::ActorName> {
	Ok(v12::ActorName {
		metadata: x.metadata,
	})
}

pub fn convert_actor_config_v13_to_v12(x: v13::ActorConfig) -> Result<v12::ActorConfig> {
	Ok(v12::ActorConfig {
		name: x.name,
		key: x.key,
		create_ts: x.create_ts,
		input: x.input,
	})
}

pub fn convert_actor_checkpoint_v13_to_v12(
	x: v13::ActorCheckpoint,
) -> Result<v12::ActorCheckpoint> {
	Ok(v12::ActorCheckpoint {
		actor_id: x.actor_id,
		generation: x.generation,
		index: x.index,
	})
}

pub fn convert_actor_intent_v13_to_v12(x: v13::ActorIntent) -> Result<v12::ActorIntent> {
	Ok(match x {
		v13::ActorIntent::ActorIntentSleep => v12::ActorIntent::ActorIntentSleep,
		v13::ActorIntent::ActorIntentStop => v12::ActorIntent::ActorIntentStop,
	})
}

pub fn convert_actor_state_stopped_v13_to_v12(
	x: v13::ActorStateStopped,
) -> Result<v12::ActorStateStopped> {
	Ok(v12::ActorStateStopped {
		code: convert_stop_code_v13_to_v12(x.code)?,
		message: x.message,
	})
}

pub fn convert_actor_state_v13_to_v12(x: v13::ActorState) -> Result<v12::ActorState> {
	Ok(match x {
		v13::ActorState::ActorStateRunning => v12::ActorState::ActorStateRunning,
		v13::ActorState::ActorStateStopped(v) => {
			v12::ActorState::ActorStateStopped(convert_actor_state_stopped_v13_to_v12(v)?)
		}
	})
}

pub fn convert_event_actor_intent_v13_to_v12(
	x: v13::EventActorIntent,
) -> Result<v12::EventActorIntent> {
	Ok(v12::EventActorIntent {
		intent: convert_actor_intent_v13_to_v12(x.intent)?,
	})
}

pub fn convert_event_actor_state_update_v13_to_v12(
	x: v13::EventActorStateUpdate,
) -> Result<v12::EventActorStateUpdate> {
	Ok(v12::EventActorStateUpdate {
		state: convert_actor_state_v13_to_v12(x.state)?,
	})
}

pub fn convert_event_actor_set_alarm_v13_to_v12(
	x: v13::EventActorSetAlarm,
) -> Result<v12::EventActorSetAlarm> {
	Ok(v12::EventActorSetAlarm {
		alarm_ts: x.alarm_ts,
	})
}

pub fn convert_event_actor_ack_alarm_v13_to_v12(
	x: v13::EventActorAckAlarm,
) -> Result<v12::EventActorAckAlarm> {
	Ok(v12::EventActorAckAlarm {
		through_ts: x.through_ts,
	})
}

pub fn convert_event_v13_to_v12(x: v13::Event) -> Result<v12::Event> {
	Ok(match x {
		v13::Event::EventActorIntent(v) => {
			v12::Event::EventActorIntent(convert_event_actor_intent_v13_to_v12(v)?)
		}
		v13::Event::EventActorStateUpdate(v) => {
			v12::Event::EventActorStateUpdate(convert_event_actor_state_update_v13_to_v12(v)?)
		}
		v13::Event::EventActorSetAlarm(v) => {
			v12::Event::EventActorSetAlarm(convert_event_actor_set_alarm_v13_to_v12(v)?)
		}
		v13::Event::EventActorAckAlarm(v) => {
			v12::Event::EventActorAckAlarm(convert_event_actor_ack_alarm_v13_to_v12(v)?)
		}
		v13::Event::EventActorAlarmProgress => v12::Event::EventActorAlarmProgress,
	})
}

pub fn convert_event_wrapper_v13_to_v12(x: v13::EventWrapper) -> Result<v12::EventWrapper> {
	Ok(v12::EventWrapper {
		checkpoint: convert_actor_checkpoint_v13_to_v12(x.checkpoint)?,
		inner: convert_event_v13_to_v12(x.inner)?,
	})
}

pub fn convert_preloaded_kv_entry_v13_to_v12(
	x: v13::PreloadedKvEntry,
) -> Result<v12::PreloadedKvEntry> {
	Ok(v12::PreloadedKvEntry {
		key: x.key,
		value: x.value,
		metadata: convert_kv_metadata_v13_to_v12(x.metadata)?,
	})
}

pub fn convert_preloaded_kv_v13_to_v12(x: v13::PreloadedKv) -> Result<v12::PreloadedKv> {
	Ok(v12::PreloadedKv {
		entries: x
			.entries
			.into_iter()
			.map(|v| convert_preloaded_kv_entry_v13_to_v12(v))
			.collect::<Result<Vec<_>>>()?,
		requested_get_keys: x.requested_get_keys,
		requested_prefixes: x.requested_prefixes,
	})
}

pub fn convert_hibernating_request_v13_to_v12(
	x: v13::HibernatingRequest,
) -> Result<v12::HibernatingRequest> {
	Ok(v12::HibernatingRequest {
		gateway_id: x.gateway_id,
		request_id: x.request_id,
	})
}

pub fn convert_actor_fork_link_v13_to_v12(x: v13::ActorForkLink) -> Result<v12::ActorForkLink> {
	Ok(v12::ActorForkLink {
		actor_id: x.actor_id,
		key: x.key,
		forked_at: x.forked_at,
	})
}

pub fn convert_actor_fork_v13_to_v12(x: v13::ActorFork) -> Result<v12::ActorFork> {
	Ok(v12::ActorFork {
		fork_id: x.fork_id,
		actor_id: x.actor_id,
		key: x.key,
		forked_at: x.forked_at,
		chain: x
			.chain
			.into_iter()
			.map(|v| convert_actor_fork_link_v13_to_v12(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_command_start_actor_v13_to_v12(
	x: v13::CommandStartActor,
) -> Result<v12::CommandStartActor> {
	Ok(v12::CommandStartActor {
		config: convert_actor_config_v13_to_v12(x.config)?,
		hibernating_requests: x
			.hibernating_requests
			.into_iter()
			.map(|v| convert_hibernating_request_v13_to_v12(v))
			.collect::<Result<Vec<_>>>()?,
		preloaded_kv: x
			.preloaded_kv
			.map(|v| convert_preloaded_kv_v13_to_v12(v))
			.transpose()?,
		fork: x
			.fork
			.map(|v| convert_actor_fork_v13_to_v12(v))
			.transpose()?,
	})
}

pub fn convert_stop_actor_reason_v13_to_v12(
	x: v13::StopActorReason,
) -> Result<v12::StopActorReason> {
	Ok(match x {
		v13::StopActorReason::SleepIntent => v12::StopActorReason::SleepIntent,
		v13::StopActorReason::StopIntent => v12::StopActorReason::StopIntent,
		v13::StopActorReason::Destroy => v12::StopActorReason::Destroy,
		v13::StopActorReason::GoingAway => v12::StopActorReason::GoingAway,
		v13::StopActorReason::Lost => v12::StopActorReason::Lost,
	})
}

pub fn convert_command_stop_actor_v13_to_v12(
	x: v13::CommandStopActor,
) -> Result<v12::CommandStopActor> {
	Ok(v12::CommandStopActor {
		reason: convert_stop_actor_reason_v13_to_v12(x.reason)?,
	})
}

pub fn convert_command_v13_to_v12(x: v13::Command) -> Result<v12::Command> {
	Ok(match x {
		v13::Command::CommandStartActor(v) => {
			v12::Command::CommandStartActor(convert_command_start_actor_v13_to_v12(v)?)
		}
		v13::Command::CommandStopActor(v) => {
			v12::Command::CommandStopActor(convert_command_stop_actor_v13_to_v12(v)?)
		}
	})
}

pub fn convert_command_wrapper_v13_to_v12(x: v13::CommandWrapper) -> Result<v12::CommandWrapper> {
	Ok(v12::CommandWrapper {
		checkpoint: convert_actor_checkpoint_v13_to_v12(x.checkpoint)?,
		inner: convert_command_v13_to_v12(x.inner)?,
		group: x.group,
	})
}

pub fn convert_actor_command_key_data_v13_to_v12(
	x: v13::ActorCommandKeyData,
) -> Result<v12::ActorCommandKeyData> {
	Ok(match x {
		v13::ActorCommandKeyData::CommandStartActor(v) => {
			v12::ActorCommandKeyData::CommandStartActor(convert_command_start_actor_v13_to_v12(v)?)
		}
		v13::ActorCommandKeyData::CommandStopActor(v) => {
			v12::ActorCommandKeyData::CommandStopActor(convert_command_stop_actor_v13_to_v12(v)?)
		}
	})
}

pub fn convert_message_id_v13_to_v12(x: v13::MessageId) -> Result<v12::MessageId> {
	Ok(v12::MessageId {
		gateway_id: x.gateway_id,
		request_id: x.request_id,
		message_index: x.message_index,
	})
}

pub fn convert_to_envoy_request_start_v13_to_v12(
	x: v13::ToEnvoyRequestStart,
) -> Result<v12::ToEnvoyRequestStart> {
	Ok(v12::ToEnvoyRequestStart {
		actor_id: x.actor_id,
		actor_generation: x.actor_generation,
		method: x.method,
		path: x.path,
		headers: x.headers,
		body: x.body,
		stream: x.stream,
		response_stream: x.response_stream,
		group: x.group,
	})
}

pub fn convert_to_envoy_request_chunk_v13_to_v12(
	x: v13::ToEnvoyRequestChunk,
) -> Result<v12::ToEnvoyRequestChunk> {
	Ok(v12::ToEnvoyRequestChunk {
		body: x.body,
		finish: x.finish,
	})
}

pub fn convert_to_rivet_request_body_window_update_v13_to_v12(
	x: v13::ToRivetRequestBodyWindowUpdate,
) -> Result<v12::ToRivetRequestBodyWindowUpdate> {
	Ok(v12::ToRivetRequestBodyWindowUpdate {
		consumed_bytes: x.consumed_bytes,
	})
}

pub fn convert_http_stream_abort_reason_kind_v13_to_v12(
	x: v13::HttpStreamAbortReasonKind,
) -> Result<v12::HttpStreamAbortReasonKind> {
	Ok(match x {
		v13::HttpStreamAbortReasonKind::Unknown => v12::HttpStreamAbortReasonKind::Unknown,
		v13::HttpStreamAbortReasonKind::Cancelled => v12::HttpStreamAbortReasonKind::Cancelled,
		v13::HttpStreamAbortReasonKind::HandlerError => {
			v12::HttpStreamAbortReasonKind::HandlerError
		}
		v13::HttpStreamAbortReasonKind::InternalError => {
			v12::HttpStreamAbortReasonKind::InternalError
		}
	})
}

pub fn convert_http_stream_abort_reason_v13_to_v12(
	x: v13::HttpStreamAbortReason,
) -> Result<v12::HttpStreamAbortReason> {
	Ok(v12::HttpStreamAbortReason {
		kind: convert_http_stream_abort_reason_kind_v13_to_v12(x.kind)?,
		detail: x.detail,
	})
}

pub fn convert_to_envoy_request_abort_v13_to_v12(
	x: v13::ToEnvoyRequestAbort,
) -> Result<v12::ToEnvoyRequestAbort> {
	Ok(v12::ToEnvoyRequestAbort {
		actor_id: x.actor_id,
		actor_generation: x.actor_generation,
		reason: convert_http_stream_abort_reason_v13_to_v12(x.reason)?,
	})
}

pub fn convert_to_rivet_response_start_v13_to_v12(
	x: v13::ToRivetResponseStart,
) -> Result<v12::ToRivetResponseStart> {
	let mut headers = x.headers;
	headers.retain(|name, value| !legacy_is_refusal_header(name, value));
	let status = match x.refusal {
		Some(refusal) => {
			headers.insert(
				LEGACY_ERROR_HEADER.into(),
				legacy_refusal_code(refusal).into(),
			);
			503
		}
		None => x.status,
	};
	Ok(v12::ToRivetResponseStart {
		status,
		headers,
		body: x.body,
		stream: x.stream,
	})
}

pub fn convert_to_rivet_response_chunk_v13_to_v12(
	x: v13::ToRivetResponseChunk,
) -> Result<v12::ToRivetResponseChunk> {
	Ok(v12::ToRivetResponseChunk {
		body: x.body,
		finish: x.finish,
	})
}

pub fn convert_to_envoy_response_body_window_update_v13_to_v12(
	x: v13::ToEnvoyResponseBodyWindowUpdate,
) -> Result<v12::ToEnvoyResponseBodyWindowUpdate> {
	Ok(v12::ToEnvoyResponseBodyWindowUpdate {
		consumed_bytes: x.consumed_bytes,
	})
}

pub fn convert_to_rivet_response_abort_v13_to_v12(
	x: v13::ToRivetResponseAbort,
) -> Result<v12::ToRivetResponseAbort> {
	Ok(v12::ToRivetResponseAbort {
		reason: convert_http_stream_abort_reason_v13_to_v12(x.reason)?,
	})
}

pub fn convert_to_envoy_web_socket_open_v13_to_v12(
	x: v13::ToEnvoyWebSocketOpen,
) -> Result<v12::ToEnvoyWebSocketOpen> {
	Ok(v12::ToEnvoyWebSocketOpen {
		actor_id: x.actor_id,
		actor_generation: x.actor_generation,
		path: x.path,
		headers: x.headers,
		group: x.group,
	})
}

pub fn convert_to_envoy_web_socket_message_v13_to_v12(
	x: v13::ToEnvoyWebSocketMessage,
) -> Result<v12::ToEnvoyWebSocketMessage> {
	Ok(v12::ToEnvoyWebSocketMessage {
		data: x.data,
		binary: x.binary,
	})
}

pub fn convert_to_envoy_web_socket_close_v13_to_v12(
	x: v13::ToEnvoyWebSocketClose,
) -> Result<v12::ToEnvoyWebSocketClose> {
	Ok(v12::ToEnvoyWebSocketClose {
		code: x.code,
		reason: x.reason,
	})
}

pub fn convert_to_rivet_web_socket_open_v13_to_v12(
	x: v13::ToRivetWebSocketOpen,
) -> Result<v12::ToRivetWebSocketOpen> {
	Ok(v12::ToRivetWebSocketOpen {
		can_hibernate: x.can_hibernate,
	})
}

pub fn convert_to_rivet_web_socket_message_v13_to_v12(
	x: v13::ToRivetWebSocketMessage,
) -> Result<v12::ToRivetWebSocketMessage> {
	Ok(v12::ToRivetWebSocketMessage {
		data: x.data,
		binary: x.binary,
	})
}

pub fn convert_to_rivet_web_socket_message_ack_v13_to_v12(
	x: v13::ToRivetWebSocketMessageAck,
) -> Result<v12::ToRivetWebSocketMessageAck> {
	Ok(v12::ToRivetWebSocketMessageAck { index: x.index })
}

pub fn convert_to_rivet_web_socket_close_v13_to_v12(
	x: v13::ToRivetWebSocketClose,
) -> Result<v12::ToRivetWebSocketClose> {
	let reason = match x.refusal {
		Some(refusal) => Some(legacy_refusal_code(refusal).into()),
		None if legacy_close_refusal(x.reason.as_deref()).is_some() => None,
		None => x.reason,
	};
	Ok(v12::ToRivetWebSocketClose {
		code: x.code,
		reason,
		hibernate: x.hibernate,
	})
}

pub fn convert_to_rivet_tunnel_message_kind_v13_to_v12(
	x: v13::ToRivetTunnelMessageKind,
) -> Result<v12::ToRivetTunnelMessageKind> {
	Ok(match x {
		v13::ToRivetTunnelMessageKind::ToRivetResponseStart(v) => {
			v12::ToRivetTunnelMessageKind::ToRivetResponseStart(
				convert_to_rivet_response_start_v13_to_v12(v)?,
			)
		}
		v13::ToRivetTunnelMessageKind::ToRivetResponseChunk(v) => {
			v12::ToRivetTunnelMessageKind::ToRivetResponseChunk(
				convert_to_rivet_response_chunk_v13_to_v12(v)?,
			)
		}
		v13::ToRivetTunnelMessageKind::ToRivetResponseAbort(v) => {
			v12::ToRivetTunnelMessageKind::ToRivetResponseAbort(
				convert_to_rivet_response_abort_v13_to_v12(v)?,
			)
		}
		v13::ToRivetTunnelMessageKind::ToRivetRequestBodyWindowUpdate(v) => {
			v12::ToRivetTunnelMessageKind::ToRivetRequestBodyWindowUpdate(
				convert_to_rivet_request_body_window_update_v13_to_v12(v)?,
			)
		}
		v13::ToRivetTunnelMessageKind::ToRivetRequestBodyCancel => {
			v12::ToRivetTunnelMessageKind::ToRivetRequestBodyCancel
		}
		v13::ToRivetTunnelMessageKind::ToRivetWebSocketOpen(v) => {
			v12::ToRivetTunnelMessageKind::ToRivetWebSocketOpen(
				convert_to_rivet_web_socket_open_v13_to_v12(v)?,
			)
		}
		v13::ToRivetTunnelMessageKind::ToRivetWebSocketMessage(v) => {
			v12::ToRivetTunnelMessageKind::ToRivetWebSocketMessage(
				convert_to_rivet_web_socket_message_v13_to_v12(v)?,
			)
		}
		v13::ToRivetTunnelMessageKind::ToRivetWebSocketMessageAck(v) => {
			v12::ToRivetTunnelMessageKind::ToRivetWebSocketMessageAck(
				convert_to_rivet_web_socket_message_ack_v13_to_v12(v)?,
			)
		}
		v13::ToRivetTunnelMessageKind::ToRivetWebSocketClose(v) => {
			v12::ToRivetTunnelMessageKind::ToRivetWebSocketClose(
				convert_to_rivet_web_socket_close_v13_to_v12(v)?,
			)
		}
	})
}

pub fn convert_to_rivet_tunnel_message_v13_to_v12(
	x: v13::ToRivetTunnelMessage,
) -> Result<v12::ToRivetTunnelMessage> {
	Ok(v12::ToRivetTunnelMessage {
		message_id: convert_message_id_v13_to_v12(x.message_id)?,
		message_kind: convert_to_rivet_tunnel_message_kind_v13_to_v12(x.message_kind)?,
	})
}

pub fn convert_to_envoy_tunnel_message_kind_v13_to_v12(
	x: v13::ToEnvoyTunnelMessageKind,
) -> Result<v12::ToEnvoyTunnelMessageKind> {
	Ok(match x {
		v13::ToEnvoyTunnelMessageKind::ToEnvoyRequestStart(v) => {
			v12::ToEnvoyTunnelMessageKind::ToEnvoyRequestStart(
				convert_to_envoy_request_start_v13_to_v12(v)?,
			)
		}
		v13::ToEnvoyTunnelMessageKind::ToEnvoyRequestChunk(v) => {
			v12::ToEnvoyTunnelMessageKind::ToEnvoyRequestChunk(
				convert_to_envoy_request_chunk_v13_to_v12(v)?,
			)
		}
		v13::ToEnvoyTunnelMessageKind::ToEnvoyRequestAbort(v) => {
			v12::ToEnvoyTunnelMessageKind::ToEnvoyRequestAbort(
				convert_to_envoy_request_abort_v13_to_v12(v)?,
			)
		}
		v13::ToEnvoyTunnelMessageKind::ToEnvoyRequestBodyCancel => {
			v12::ToEnvoyTunnelMessageKind::ToEnvoyRequestBodyCancel
		}
		v13::ToEnvoyTunnelMessageKind::ToEnvoyResponseBodyWindowUpdate(v) => {
			v12::ToEnvoyTunnelMessageKind::ToEnvoyResponseBodyWindowUpdate(
				convert_to_envoy_response_body_window_update_v13_to_v12(v)?,
			)
		}
		v13::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketOpen(v) => {
			v12::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketOpen(
				convert_to_envoy_web_socket_open_v13_to_v12(v)?,
			)
		}
		v13::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketMessage(v) => {
			v12::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketMessage(
				convert_to_envoy_web_socket_message_v13_to_v12(v)?,
			)
		}
		v13::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketClose(v) => {
			v12::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketClose(
				convert_to_envoy_web_socket_close_v13_to_v12(v)?,
			)
		}
	})
}

pub fn convert_to_envoy_tunnel_message_v13_to_v12(
	x: v13::ToEnvoyTunnelMessage,
) -> Result<v12::ToEnvoyTunnelMessage> {
	Ok(v12::ToEnvoyTunnelMessage {
		message_id: convert_message_id_v13_to_v12(x.message_id)?,
		message_kind: convert_to_envoy_tunnel_message_kind_v13_to_v12(x.message_kind)?,
	})
}

pub fn convert_to_envoy_ping_v13_to_v12(x: v13::ToEnvoyPing) -> Result<v12::ToEnvoyPing> {
	Ok(v12::ToEnvoyPing { ts: x.ts })
}

pub fn convert_to_rivet_metadata_v13_to_v12(
	x: v13::ToRivetMetadata,
) -> Result<v12::ToRivetMetadata> {
	Ok(v12::ToRivetMetadata {
		prepopulate_actor_names: x
			.prepopulate_actor_names
			.map(|v| {
				v.into_iter()
					.map(|(k, v)| -> Result<_> { Ok((k, convert_actor_name_v13_to_v12(v)?)) })
					.collect::<Result<_>>()
			})
			.transpose()?,
		metadata: x.metadata,
		actor_count: x.actor_count,
	})
}

pub fn convert_to_rivet_events_v13_to_v12(x: v13::ToRivetEvents) -> Result<v12::ToRivetEvents> {
	Ok(x.into_iter()
		.map(|v| convert_event_wrapper_v13_to_v12(v))
		.collect::<Result<Vec<_>>>()?)
}

pub fn convert_to_rivet_ack_commands_v13_to_v12(
	x: v13::ToRivetAckCommands,
) -> Result<v12::ToRivetAckCommands> {
	Ok(v12::ToRivetAckCommands {
		last_command_checkpoints: x
			.last_command_checkpoints
			.into_iter()
			.map(|v| convert_actor_checkpoint_v13_to_v12(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_to_rivet_pong_v13_to_v12(x: v13::ToRivetPong) -> Result<v12::ToRivetPong> {
	Ok(v12::ToRivetPong {
		ts: x.ts,
		actor_count: x.actor_count,
	})
}

pub fn convert_to_rivet_kv_request_v13_to_v12(
	x: v13::ToRivetKvRequest,
) -> Result<v12::ToRivetKvRequest> {
	Ok(v12::ToRivetKvRequest {
		actor_id: x.actor_id,
		request_id: x.request_id,
		data: convert_kv_request_data_v13_to_v12(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_get_pages_request_v13_to_v12(
	x: v13::ToRivetSqliteGetPagesRequest,
) -> Result<v12::ToRivetSqliteGetPagesRequest> {
	Ok(v12::ToRivetSqliteGetPagesRequest {
		request_id: x.request_id,
		data: convert_sqlite_get_pages_request_v13_to_v12(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_commit_request_v13_to_v12(
	x: v13::ToRivetSqliteCommitRequest,
) -> Result<v12::ToRivetSqliteCommitRequest> {
	Ok(v12::ToRivetSqliteCommitRequest {
		request_id: x.request_id,
		data: convert_sqlite_commit_request_v13_to_v12(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_commit_stage_begin_request_v13_to_v12(
	x: v13::ToRivetSqliteCommitStageBeginRequest,
) -> Result<v12::ToRivetSqliteCommitStageBeginRequest> {
	Ok(v12::ToRivetSqliteCommitStageBeginRequest {
		request_id: x.request_id,
		data: convert_sqlite_commit_stage_begin_request_v13_to_v12(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_commit_stage_segment_request_v13_to_v12(
	x: v13::ToRivetSqliteCommitStageSegmentRequest,
) -> Result<v12::ToRivetSqliteCommitStageSegmentRequest> {
	Ok(v12::ToRivetSqliteCommitStageSegmentRequest {
		request_id: x.request_id,
		data: convert_sqlite_commit_stage_segment_request_v13_to_v12(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_commit_finalize_request_v13_to_v12(
	x: v13::ToRivetSqliteCommitFinalizeRequest,
) -> Result<v12::ToRivetSqliteCommitFinalizeRequest> {
	Ok(v12::ToRivetSqliteCommitFinalizeRequest {
		request_id: x.request_id,
		data: convert_sqlite_commit_finalize_request_v13_to_v12(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_exec_request_v13_to_v12(
	x: v13::ToRivetSqliteExecRequest,
) -> Result<v12::ToRivetSqliteExecRequest> {
	Ok(v12::ToRivetSqliteExecRequest {
		request_id: x.request_id,
		data: convert_sqlite_exec_request_v13_to_v12(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_execute_request_v13_to_v12(
	x: v13::ToRivetSqliteExecuteRequest,
) -> Result<v12::ToRivetSqliteExecuteRequest> {
	Ok(v12::ToRivetSqliteExecuteRequest {
		request_id: x.request_id,
		data: convert_sqlite_execute_request_v13_to_v12(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_execute_batch_request_v13_to_v12(
	x: v13::ToRivetSqliteExecuteBatchRequest,
) -> Result<v12::ToRivetSqliteExecuteBatchRequest> {
	Ok(v12::ToRivetSqliteExecuteBatchRequest {
		request_id: x.request_id,
		data: convert_sqlite_execute_batch_request_v13_to_v12(x.data)?,
	})
}

pub fn convert_to_rivet_v13_to_v12(x: v13::ToRivet) -> Result<v12::ToRivet> {
	Ok(match x {
		v13::ToRivet::ToRivetMetadata(v) => {
			v12::ToRivet::ToRivetMetadata(convert_to_rivet_metadata_v13_to_v12(v)?)
		}
		v13::ToRivet::ToRivetEvents(v) => {
			v12::ToRivet::ToRivetEvents(convert_to_rivet_events_v13_to_v12(v)?)
		}
		v13::ToRivet::ToRivetAckCommands(v) => {
			v12::ToRivet::ToRivetAckCommands(convert_to_rivet_ack_commands_v13_to_v12(v)?)
		}
		v13::ToRivet::ToRivetStopping => v12::ToRivet::ToRivetStopping,
		v13::ToRivet::ToRivetPong(v) => {
			v12::ToRivet::ToRivetPong(convert_to_rivet_pong_v13_to_v12(v)?)
		}
		v13::ToRivet::ToRivetKvRequest(v) => {
			v12::ToRivet::ToRivetKvRequest(convert_to_rivet_kv_request_v13_to_v12(v)?)
		}
		v13::ToRivet::ToRivetTunnelMessage(v) => {
			v12::ToRivet::ToRivetTunnelMessage(convert_to_rivet_tunnel_message_v13_to_v12(v)?)
		}
		v13::ToRivet::ToRivetSqliteGetPagesRequest(v) => {
			v12::ToRivet::ToRivetSqliteGetPagesRequest(
				convert_to_rivet_sqlite_get_pages_request_v13_to_v12(v)?,
			)
		}
		v13::ToRivet::ToRivetSqliteCommitRequest(v) => v12::ToRivet::ToRivetSqliteCommitRequest(
			convert_to_rivet_sqlite_commit_request_v13_to_v12(v)?,
		),
		v13::ToRivet::ToRivetSqliteCommitStageBeginRequest(v) => {
			v12::ToRivet::ToRivetSqliteCommitStageBeginRequest(
				convert_to_rivet_sqlite_commit_stage_begin_request_v13_to_v12(v)?,
			)
		}
		v13::ToRivet::ToRivetSqliteCommitStageSegmentRequest(v) => {
			v12::ToRivet::ToRivetSqliteCommitStageSegmentRequest(
				convert_to_rivet_sqlite_commit_stage_segment_request_v13_to_v12(v)?,
			)
		}
		v13::ToRivet::ToRivetSqliteCommitFinalizeRequest(v) => {
			v12::ToRivet::ToRivetSqliteCommitFinalizeRequest(
				convert_to_rivet_sqlite_commit_finalize_request_v13_to_v12(v)?,
			)
		}
		v13::ToRivet::ToRivetSqliteExecRequest(v) => v12::ToRivet::ToRivetSqliteExecRequest(
			convert_to_rivet_sqlite_exec_request_v13_to_v12(v)?,
		),
		v13::ToRivet::ToRivetSqliteExecuteRequest(v) => v12::ToRivet::ToRivetSqliteExecuteRequest(
			convert_to_rivet_sqlite_execute_request_v13_to_v12(v)?,
		),
		v13::ToRivet::ToRivetSqliteExecuteBatchRequest(v) => {
			v12::ToRivet::ToRivetSqliteExecuteBatchRequest(
				convert_to_rivet_sqlite_execute_batch_request_v13_to_v12(v)?,
			)
		}
		v13::ToRivet::ToRivetRouteClosed => {
			bail!("ToRivetRouteClosed requires envoy protocol v13")
		}
	})
}

pub fn convert_protocol_metadata_v13_to_v12(
	x: v13::ProtocolMetadata,
) -> Result<v12::ProtocolMetadata> {
	Ok(v12::ProtocolMetadata {
		envoy_lost_threshold: x.envoy_lost_threshold,
		actor_stop_threshold: x.actor_stop_threshold,
		max_response_payload_size: x.max_response_payload_size,
		envoy_drain_period: x.envoy_drain_period,
		alarm_ack_timeout: x.alarm_ack_timeout,
	})
}

pub fn convert_to_envoy_init_v13_to_v12(x: v13::ToEnvoyInit) -> Result<v12::ToEnvoyInit> {
	Ok(v12::ToEnvoyInit {
		metadata: convert_protocol_metadata_v13_to_v12(x.metadata)?,
	})
}

pub fn convert_to_envoy_commands_v13_to_v12(
	x: v13::ToEnvoyCommands,
) -> Result<v12::ToEnvoyCommands> {
	Ok(x.into_iter()
		.map(|v| convert_command_wrapper_v13_to_v12(v))
		.collect::<Result<Vec<_>>>()?)
}

pub fn convert_to_envoy_ack_events_v13_to_v12(
	x: v13::ToEnvoyAckEvents,
) -> Result<v12::ToEnvoyAckEvents> {
	Ok(v12::ToEnvoyAckEvents {
		last_event_checkpoints: x
			.last_event_checkpoints
			.into_iter()
			.map(|v| convert_actor_checkpoint_v13_to_v12(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_to_envoy_kv_response_v13_to_v12(
	x: v13::ToEnvoyKvResponse,
) -> Result<v12::ToEnvoyKvResponse> {
	Ok(v12::ToEnvoyKvResponse {
		request_id: x.request_id,
		data: convert_kv_response_data_v13_to_v12(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_get_pages_response_v13_to_v12(
	x: v13::ToEnvoySqliteGetPagesResponse,
) -> Result<v12::ToEnvoySqliteGetPagesResponse> {
	Ok(v12::ToEnvoySqliteGetPagesResponse {
		request_id: x.request_id,
		data: convert_sqlite_get_pages_response_v13_to_v12(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_commit_response_v13_to_v12(
	x: v13::ToEnvoySqliteCommitResponse,
) -> Result<v12::ToEnvoySqliteCommitResponse> {
	Ok(v12::ToEnvoySqliteCommitResponse {
		request_id: x.request_id,
		data: convert_sqlite_commit_response_v13_to_v12(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_commit_stage_begin_response_v13_to_v12(
	x: v13::ToEnvoySqliteCommitStageBeginResponse,
) -> Result<v12::ToEnvoySqliteCommitStageBeginResponse> {
	Ok(v12::ToEnvoySqliteCommitStageBeginResponse {
		request_id: x.request_id,
		data: convert_sqlite_commit_stage_begin_response_v13_to_v12(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_commit_stage_segment_response_v13_to_v12(
	x: v13::ToEnvoySqliteCommitStageSegmentResponse,
) -> Result<v12::ToEnvoySqliteCommitStageSegmentResponse> {
	Ok(v12::ToEnvoySqliteCommitStageSegmentResponse {
		request_id: x.request_id,
		data: convert_sqlite_commit_stage_segment_response_v13_to_v12(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_commit_finalize_response_v13_to_v12(
	x: v13::ToEnvoySqliteCommitFinalizeResponse,
) -> Result<v12::ToEnvoySqliteCommitFinalizeResponse> {
	Ok(v12::ToEnvoySqliteCommitFinalizeResponse {
		request_id: x.request_id,
		data: convert_sqlite_commit_finalize_response_v13_to_v12(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_exec_response_v13_to_v12(
	x: v13::ToEnvoySqliteExecResponse,
) -> Result<v12::ToEnvoySqliteExecResponse> {
	Ok(v12::ToEnvoySqliteExecResponse {
		request_id: x.request_id,
		data: convert_sqlite_exec_response_v13_to_v12(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_execute_response_v13_to_v12(
	x: v13::ToEnvoySqliteExecuteResponse,
) -> Result<v12::ToEnvoySqliteExecuteResponse> {
	Ok(v12::ToEnvoySqliteExecuteResponse {
		request_id: x.request_id,
		data: convert_sqlite_execute_response_v13_to_v12(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_execute_batch_response_v13_to_v12(
	x: v13::ToEnvoySqliteExecuteBatchResponse,
) -> Result<v12::ToEnvoySqliteExecuteBatchResponse> {
	Ok(v12::ToEnvoySqliteExecuteBatchResponse {
		request_id: x.request_id,
		data: convert_sqlite_execute_batch_response_v13_to_v12(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_prove_tail_v13_to_v12(
	x: v13::ToEnvoySqliteProveTail,
) -> Result<v12::ToEnvoySqliteProveTail> {
	Ok(v12::ToEnvoySqliteProveTail {
		actor_id: x.actor_id,
		generation: x.generation,
	})
}

pub fn convert_to_envoy_pre_connect_v13_to_v12(
	x: v13::ToEnvoyPreConnect,
) -> Result<v12::ToEnvoyPreConnect> {
	Ok(v12::ToEnvoyPreConnect {
		worker_id: x.worker_id,
		envoy_connections: x.envoy_connections,
	})
}

pub fn convert_to_envoy_v13_to_v12(x: v13::ToEnvoy) -> Result<v12::ToEnvoy> {
	Ok(match x {
		v13::ToEnvoy::ToEnvoyInit(v) => {
			v12::ToEnvoy::ToEnvoyInit(convert_to_envoy_init_v13_to_v12(v)?)
		}
		v13::ToEnvoy::ToEnvoyCommands(v) => {
			v12::ToEnvoy::ToEnvoyCommands(convert_to_envoy_commands_v13_to_v12(v)?)
		}
		v13::ToEnvoy::ToEnvoyAckEvents(v) => {
			v12::ToEnvoy::ToEnvoyAckEvents(convert_to_envoy_ack_events_v13_to_v12(v)?)
		}
		v13::ToEnvoy::ToEnvoyKvResponse(v) => {
			v12::ToEnvoy::ToEnvoyKvResponse(convert_to_envoy_kv_response_v13_to_v12(v)?)
		}
		v13::ToEnvoy::ToEnvoyTunnelMessage(v) => {
			v12::ToEnvoy::ToEnvoyTunnelMessage(convert_to_envoy_tunnel_message_v13_to_v12(v)?)
		}
		v13::ToEnvoy::ToEnvoyPing(v) => {
			v12::ToEnvoy::ToEnvoyPing(convert_to_envoy_ping_v13_to_v12(v)?)
		}
		v13::ToEnvoy::ToEnvoySqliteGetPagesResponse(v) => {
			v12::ToEnvoy::ToEnvoySqliteGetPagesResponse(
				convert_to_envoy_sqlite_get_pages_response_v13_to_v12(v)?,
			)
		}
		v13::ToEnvoy::ToEnvoySqliteCommitResponse(v) => v12::ToEnvoy::ToEnvoySqliteCommitResponse(
			convert_to_envoy_sqlite_commit_response_v13_to_v12(v)?,
		),
		v13::ToEnvoy::ToEnvoySqliteCommitStageBeginResponse(v) => {
			v12::ToEnvoy::ToEnvoySqliteCommitStageBeginResponse(
				convert_to_envoy_sqlite_commit_stage_begin_response_v13_to_v12(v)?,
			)
		}
		v13::ToEnvoy::ToEnvoySqliteCommitStageSegmentResponse(v) => {
			v12::ToEnvoy::ToEnvoySqliteCommitStageSegmentResponse(
				convert_to_envoy_sqlite_commit_stage_segment_response_v13_to_v12(v)?,
			)
		}
		v13::ToEnvoy::ToEnvoySqliteCommitFinalizeResponse(v) => {
			v12::ToEnvoy::ToEnvoySqliteCommitFinalizeResponse(
				convert_to_envoy_sqlite_commit_finalize_response_v13_to_v12(v)?,
			)
		}
		v13::ToEnvoy::ToEnvoySqliteExecResponse(v) => v12::ToEnvoy::ToEnvoySqliteExecResponse(
			convert_to_envoy_sqlite_exec_response_v13_to_v12(v)?,
		),
		v13::ToEnvoy::ToEnvoySqliteExecuteResponse(v) => {
			v12::ToEnvoy::ToEnvoySqliteExecuteResponse(
				convert_to_envoy_sqlite_execute_response_v13_to_v12(v)?,
			)
		}
		v13::ToEnvoy::ToEnvoySqliteExecuteBatchResponse(v) => {
			v12::ToEnvoy::ToEnvoySqliteExecuteBatchResponse(
				convert_to_envoy_sqlite_execute_batch_response_v13_to_v12(v)?,
			)
		}
		v13::ToEnvoy::ToEnvoySqliteProveTail(v) => {
			v12::ToEnvoy::ToEnvoySqliteProveTail(convert_to_envoy_sqlite_prove_tail_v13_to_v12(v)?)
		}
		v13::ToEnvoy::ToEnvoyPreConnect(v) => {
			v12::ToEnvoy::ToEnvoyPreConnect(convert_to_envoy_pre_connect_v13_to_v12(v)?)
		}
		v13::ToEnvoy::ToEnvoyRouteBind(_) => {
			bail!("ToEnvoyRouteBind requires envoy protocol v13")
		}
	})
}

pub fn convert_to_envoy_conn_ping_v13_to_v12(
	x: v13::ToEnvoyConnPing,
) -> Result<v12::ToEnvoyConnPing> {
	Ok(v12::ToEnvoyConnPing {
		gateway_id: x.gateway_id,
		request_id: x.request_id,
		ts: x.ts,
	})
}

pub fn convert_to_envoy_conn_v13_to_v12(x: v13::ToEnvoyConn) -> Result<v12::ToEnvoyConn> {
	Ok(match x {
		v13::ToEnvoyConn::ToEnvoyConnPing(v) => {
			v12::ToEnvoyConn::ToEnvoyConnPing(convert_to_envoy_conn_ping_v13_to_v12(v)?)
		}
		v13::ToEnvoyConn::ToEnvoyConnClose => v12::ToEnvoyConn::ToEnvoyConnClose,
		v13::ToEnvoyConn::ToEnvoyCommands(v) => {
			v12::ToEnvoyConn::ToEnvoyCommands(convert_to_envoy_commands_v13_to_v12(v)?)
		}
		v13::ToEnvoyConn::ToEnvoyAckEvents(v) => {
			v12::ToEnvoyConn::ToEnvoyAckEvents(convert_to_envoy_ack_events_v13_to_v12(v)?)
		}
		v13::ToEnvoyConn::ToEnvoyTunnelMessage(v) => {
			v12::ToEnvoyConn::ToEnvoyTunnelMessage(convert_to_envoy_tunnel_message_v13_to_v12(v)?)
		}
	})
}

pub fn convert_to_gateway_pong_v13_to_v12(x: v13::ToGatewayPong) -> Result<v12::ToGatewayPong> {
	Ok(v12::ToGatewayPong {
		request_id: x.request_id,
		ts: x.ts,
	})
}

pub fn convert_to_gateway_v13_to_v12(x: v13::ToGateway) -> Result<v12::ToGateway> {
	Ok(match x {
		v13::ToGateway::ToGatewayPong(v) => {
			v12::ToGateway::ToGatewayPong(convert_to_gateway_pong_v13_to_v12(v)?)
		}
		v13::ToGateway::ToRivetTunnelMessage(v) => {
			v12::ToGateway::ToRivetTunnelMessage(convert_to_rivet_tunnel_message_v13_to_v12(v)?)
		}
	})
}

pub fn convert_to_outbound_actor_start_v13_to_v12(
	x: v13::ToOutboundActorStart,
) -> Result<v12::ToOutboundActorStart> {
	Ok(v12::ToOutboundActorStart {
		namespace_id: x.namespace_id,
		pool_name: x.pool_name,
		checkpoint: convert_actor_checkpoint_v13_to_v12(x.checkpoint)?,
		actor_config: convert_actor_config_v13_to_v12(x.actor_config)?,
	})
}

pub fn convert_to_outbound_v13_to_v12(x: v13::ToOutbound) -> Result<v12::ToOutbound> {
	Ok(match x {
		v13::ToOutbound::ToOutboundActorStart(v) => {
			v12::ToOutbound::ToOutboundActorStart(convert_to_outbound_actor_start_v13_to_v12(v)?)
		}
	})
}

/// Legacy: the response header that carried an admission refusal's code before v13.
const LEGACY_ERROR_HEADER: &str = "x-rivet-error";

/// Legacy: the in-band code of `refusal` before v13, as a v12 gateway reads it from a 503's
/// `x-rivet-error` header or a WebSocket close reason.
fn legacy_refusal_code(refusal: v13::AdmissionRefusal) -> &'static str {
	match refusal {
		v13::AdmissionRefusal::ActorNotFound => "envoy.actor_not_found",
		v13::AdmissionRefusal::ActorGenerationMismatch => "envoy.actor_generation_mismatch",
	}
}

/// Legacy: the admission refusal an in-band code names, the way a v12 gateway recognizes one.
fn legacy_refusal_from_code(code: &str) -> Option<v13::AdmissionRefusal> {
	match code {
		"envoy.actor_not_found" => Some(v13::AdmissionRefusal::ActorNotFound),
		"envoy.actor_generation_mismatch" => Some(v13::AdmissionRefusal::ActorGenerationMismatch),
		_ => None,
	}
}

/// Legacy: whether a header is an in-band refusal code, which a v12 gateway would read as a
/// refusal on a 503.
fn legacy_is_refusal_header(name: &str, value: &str) -> bool {
	name.eq_ignore_ascii_case(LEGACY_ERROR_HEADER) && legacy_refusal_from_code(value).is_some()
}

/// Legacy: the refusal a v12 response start carries in band. A v12 node or engine worker marked
/// one as a 503 with a refusal code in `x-rivet-error`, so a message from one keeps reading that
/// way. An actor on a v12 node can still set that header itself; nodes speaking v13 cannot,
/// because their refusals are only read from the field.
fn legacy_response_refusal(
	status: u16,
	headers: &BTreeMap<vbare::Str, vbare::Str>,
) -> Option<v13::AdmissionRefusal> {
	if status != 503 {
		return None;
	}
	headers
		.iter()
		.find(|(name, _)| name.eq_ignore_ascii_case(LEGACY_ERROR_HEADER))
		.and_then(|(_, value)| legacy_refusal_from_code(value))
}

/// Legacy: the refusal a v12 WebSocket close carries in band, as its reason. Read the same way
/// and with the same limit as [`legacy_response_refusal`].
fn legacy_close_refusal(reason: Option<&str>) -> Option<v13::AdmissionRefusal> {
	reason.and_then(legacy_refusal_from_code)
}
