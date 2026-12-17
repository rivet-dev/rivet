//! Converters between envoy protocol v13 and v14. v14 adds `ToPegboard`, pegboard-envoy's
//! typed answers to the engine-internal commands and SQLite tail proof requests pegboard sends it
//! over UPS, and removes the `ToEnvoyConn`, `ToGateway`, `ToOutbound` and `ActorCommandKeyData`
//! unions, which nothing encoded or decoded. `ToEnvoy` and `ToRivet` are unchanged, so every type
//! here is copied field by field.

use anyhow::Result;

use crate::generated::{v13, v14};

pub fn convert_kv_metadata_v13_to_v14(x: v13::KvMetadata) -> Result<v14::KvMetadata> {
	Ok(v14::KvMetadata {
		version: x.version,
		update_ts: x.update_ts,
	})
}

pub fn convert_kv_list_range_query_v13_to_v14(
	x: v13::KvListRangeQuery,
) -> Result<v14::KvListRangeQuery> {
	Ok(v14::KvListRangeQuery {
		start: x.start,
		end: x.end,
		exclusive: x.exclusive,
	})
}

pub fn convert_kv_list_prefix_query_v13_to_v14(
	x: v13::KvListPrefixQuery,
) -> Result<v14::KvListPrefixQuery> {
	Ok(v14::KvListPrefixQuery { key: x.key })
}

pub fn convert_kv_list_query_v13_to_v14(x: v13::KvListQuery) -> Result<v14::KvListQuery> {
	Ok(match x {
		v13::KvListQuery::KvListAllQuery => v14::KvListQuery::KvListAllQuery,
		v13::KvListQuery::KvListRangeQuery(v) => {
			v14::KvListQuery::KvListRangeQuery(convert_kv_list_range_query_v13_to_v14(v)?)
		}
		v13::KvListQuery::KvListPrefixQuery(v) => {
			v14::KvListQuery::KvListPrefixQuery(convert_kv_list_prefix_query_v13_to_v14(v)?)
		}
	})
}

pub fn convert_kv_get_request_v13_to_v14(x: v13::KvGetRequest) -> Result<v14::KvGetRequest> {
	Ok(v14::KvGetRequest { keys: x.keys })
}

pub fn convert_kv_list_request_v13_to_v14(x: v13::KvListRequest) -> Result<v14::KvListRequest> {
	Ok(v14::KvListRequest {
		query: convert_kv_list_query_v13_to_v14(x.query)?,
		reverse: x.reverse,
		limit: x.limit,
	})
}

pub fn convert_kv_put_request_v13_to_v14(x: v13::KvPutRequest) -> Result<v14::KvPutRequest> {
	Ok(v14::KvPutRequest {
		keys: x.keys,
		values: x.values,
	})
}

pub fn convert_kv_delete_request_v13_to_v14(
	x: v13::KvDeleteRequest,
) -> Result<v14::KvDeleteRequest> {
	Ok(v14::KvDeleteRequest { keys: x.keys })
}

pub fn convert_kv_delete_range_request_v13_to_v14(
	x: v13::KvDeleteRangeRequest,
) -> Result<v14::KvDeleteRangeRequest> {
	Ok(v14::KvDeleteRangeRequest {
		start: x.start,
		end: x.end,
	})
}

pub fn convert_kv_error_response_v13_to_v14(
	x: v13::KvErrorResponse,
) -> Result<v14::KvErrorResponse> {
	Ok(v14::KvErrorResponse { message: x.message })
}

pub fn convert_kv_get_response_v13_to_v14(x: v13::KvGetResponse) -> Result<v14::KvGetResponse> {
	Ok(v14::KvGetResponse {
		keys: x.keys,
		values: x.values,
		metadata: x
			.metadata
			.into_iter()
			.map(|v| convert_kv_metadata_v13_to_v14(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_kv_list_response_v13_to_v14(x: v13::KvListResponse) -> Result<v14::KvListResponse> {
	Ok(v14::KvListResponse {
		keys: x.keys,
		values: x.values,
		metadata: x
			.metadata
			.into_iter()
			.map(|v| convert_kv_metadata_v13_to_v14(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_kv_request_data_v13_to_v14(x: v13::KvRequestData) -> Result<v14::KvRequestData> {
	Ok(match x {
		v13::KvRequestData::KvGetRequest(v) => {
			v14::KvRequestData::KvGetRequest(convert_kv_get_request_v13_to_v14(v)?)
		}
		v13::KvRequestData::KvListRequest(v) => {
			v14::KvRequestData::KvListRequest(convert_kv_list_request_v13_to_v14(v)?)
		}
		v13::KvRequestData::KvPutRequest(v) => {
			v14::KvRequestData::KvPutRequest(convert_kv_put_request_v13_to_v14(v)?)
		}
		v13::KvRequestData::KvDeleteRequest(v) => {
			v14::KvRequestData::KvDeleteRequest(convert_kv_delete_request_v13_to_v14(v)?)
		}
		v13::KvRequestData::KvDeleteRangeRequest(v) => {
			v14::KvRequestData::KvDeleteRangeRequest(convert_kv_delete_range_request_v13_to_v14(v)?)
		}
		v13::KvRequestData::KvDropRequest => v14::KvRequestData::KvDropRequest,
	})
}

pub fn convert_kv_response_data_v13_to_v14(x: v13::KvResponseData) -> Result<v14::KvResponseData> {
	Ok(match x {
		v13::KvResponseData::KvErrorResponse(v) => {
			v14::KvResponseData::KvErrorResponse(convert_kv_error_response_v13_to_v14(v)?)
		}
		v13::KvResponseData::KvGetResponse(v) => {
			v14::KvResponseData::KvGetResponse(convert_kv_get_response_v13_to_v14(v)?)
		}
		v13::KvResponseData::KvListResponse(v) => {
			v14::KvResponseData::KvListResponse(convert_kv_list_response_v13_to_v14(v)?)
		}
		v13::KvResponseData::KvPutResponse => v14::KvResponseData::KvPutResponse,
		v13::KvResponseData::KvDeleteResponse => v14::KvResponseData::KvDeleteResponse,
		v13::KvResponseData::KvDropResponse => v14::KvResponseData::KvDropResponse,
	})
}

pub fn convert_sqlite_dirty_page_v13_to_v14(
	x: v13::SqliteDirtyPage,
) -> Result<v14::SqliteDirtyPage> {
	Ok(v14::SqliteDirtyPage {
		pgno: x.pgno,
		bytes: x.bytes,
	})
}

pub fn convert_sqlite_fetched_page_v13_to_v14(
	x: v13::SqliteFetchedPage,
) -> Result<v14::SqliteFetchedPage> {
	Ok(v14::SqliteFetchedPage {
		pgno: x.pgno,
		bytes: x.bytes,
	})
}

pub fn convert_sqlite_get_pages_request_v13_to_v14(
	x: v13::SqliteGetPagesRequest,
) -> Result<v14::SqliteGetPagesRequest> {
	Ok(v14::SqliteGetPagesRequest {
		actor_id: x.actor_id,
		pgnos: x.pgnos,
		expected_generation: x.expected_generation,
		expected_head_txid: x.expected_head_txid,
	})
}

pub fn convert_sqlite_get_pages_ok_v13_to_v14(
	x: v13::SqliteGetPagesOk,
) -> Result<v14::SqliteGetPagesOk> {
	Ok(v14::SqliteGetPagesOk {
		pages: x
			.pages
			.into_iter()
			.map(|v| convert_sqlite_fetched_page_v13_to_v14(v))
			.collect::<Result<Vec<_>>>()?,
		head_txid: x.head_txid,
	})
}

pub fn convert_sqlite_error_response_v13_to_v14(
	x: v13::SqliteErrorResponse,
) -> Result<v14::SqliteErrorResponse> {
	Ok(v14::SqliteErrorResponse {
		group: x.group,
		code: x.code,
		message: x.message,
	})
}

pub fn convert_sqlite_get_pages_response_v13_to_v14(
	x: v13::SqliteGetPagesResponse,
) -> Result<v14::SqliteGetPagesResponse> {
	Ok(match x {
		v13::SqliteGetPagesResponse::SqliteGetPagesOk(v) => {
			v14::SqliteGetPagesResponse::SqliteGetPagesOk(convert_sqlite_get_pages_ok_v13_to_v14(
				v,
			)?)
		}
		v13::SqliteGetPagesResponse::SqliteErrorResponse(v) => {
			v14::SqliteGetPagesResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v13_to_v14(v)?,
			)
		}
	})
}

pub fn convert_sqlite_commit_request_v13_to_v14(
	x: v13::SqliteCommitRequest,
) -> Result<v14::SqliteCommitRequest> {
	Ok(v14::SqliteCommitRequest {
		actor_id: x.actor_id,
		dirty_pages: x
			.dirty_pages
			.into_iter()
			.map(|v| convert_sqlite_dirty_page_v13_to_v14(v))
			.collect::<Result<Vec<_>>>()?,
		db_size_pages: x.db_size_pages,
		now_ms: x.now_ms,
		expected_generation: x.expected_generation,
		expected_head_txid: x.expected_head_txid,
	})
}

pub fn convert_sqlite_commit_ok_v13_to_v14(x: v13::SqliteCommitOk) -> Result<v14::SqliteCommitOk> {
	Ok(v14::SqliteCommitOk {
		head_txid: x.head_txid,
	})
}

pub fn convert_sqlite_commit_response_v13_to_v14(
	x: v13::SqliteCommitResponse,
) -> Result<v14::SqliteCommitResponse> {
	Ok(match x {
		v13::SqliteCommitResponse::SqliteCommitOk(v) => {
			v14::SqliteCommitResponse::SqliteCommitOk(convert_sqlite_commit_ok_v13_to_v14(v)?)
		}
		v13::SqliteCommitResponse::SqliteErrorResponse(v) => {
			v14::SqliteCommitResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v13_to_v14(v)?,
			)
		}
	})
}

pub fn convert_sqlite_commit_stage_begin_request_v13_to_v14(
	x: v13::SqliteCommitStageBeginRequest,
) -> Result<v14::SqliteCommitStageBeginRequest> {
	Ok(v14::SqliteCommitStageBeginRequest {
		actor_id: x.actor_id,
		expected_generation: x.expected_generation,
		expected_head_txid: x.expected_head_txid,
	})
}

pub fn convert_sqlite_commit_stage_begin_ok_v13_to_v14(
	x: v13::SqliteCommitStageBeginOk,
) -> Result<v14::SqliteCommitStageBeginOk> {
	Ok(v14::SqliteCommitStageBeginOk { txid: x.txid })
}

pub fn convert_sqlite_commit_stage_begin_response_v13_to_v14(
	x: v13::SqliteCommitStageBeginResponse,
) -> Result<v14::SqliteCommitStageBeginResponse> {
	Ok(match x {
		v13::SqliteCommitStageBeginResponse::SqliteCommitStageBeginOk(v) => {
			v14::SqliteCommitStageBeginResponse::SqliteCommitStageBeginOk(
				convert_sqlite_commit_stage_begin_ok_v13_to_v14(v)?,
			)
		}
		v13::SqliteCommitStageBeginResponse::SqliteErrorResponse(v) => {
			v14::SqliteCommitStageBeginResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v13_to_v14(v)?,
			)
		}
	})
}

pub fn convert_sqlite_commit_stage_segment_request_v13_to_v14(
	x: v13::SqliteCommitStageSegmentRequest,
) -> Result<v14::SqliteCommitStageSegmentRequest> {
	Ok(v14::SqliteCommitStageSegmentRequest {
		actor_id: x.actor_id,
		expected_generation: x.expected_generation,
		txid: x.txid,
		first_pgno: x.first_pgno,
		dirty_pages: x
			.dirty_pages
			.into_iter()
			.map(|v| convert_sqlite_dirty_page_v13_to_v14(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_sqlite_commit_stage_segment_ok_v13_to_v14(
	x: v13::SqliteCommitStageSegmentOk,
) -> Result<v14::SqliteCommitStageSegmentOk> {
	Ok(v14::SqliteCommitStageSegmentOk {
		staged_bytes: x.staged_bytes,
	})
}

pub fn convert_sqlite_commit_stage_segment_response_v13_to_v14(
	x: v13::SqliteCommitStageSegmentResponse,
) -> Result<v14::SqliteCommitStageSegmentResponse> {
	Ok(match x {
		v13::SqliteCommitStageSegmentResponse::SqliteCommitStageSegmentOk(v) => {
			v14::SqliteCommitStageSegmentResponse::SqliteCommitStageSegmentOk(
				convert_sqlite_commit_stage_segment_ok_v13_to_v14(v)?,
			)
		}
		v13::SqliteCommitStageSegmentResponse::SqliteErrorResponse(v) => {
			v14::SqliteCommitStageSegmentResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v13_to_v14(v)?,
			)
		}
	})
}

pub fn convert_sqlite_commit_finalize_request_v13_to_v14(
	x: v13::SqliteCommitFinalizeRequest,
) -> Result<v14::SqliteCommitFinalizeRequest> {
	Ok(v14::SqliteCommitFinalizeRequest {
		actor_id: x.actor_id,
		expected_generation: x.expected_generation,
		txid: x.txid,
		new_db_size_pages: x.new_db_size_pages,
		now_ms: x.now_ms,
		segment_first_pgnos: x.segment_first_pgnos,
	})
}

pub fn convert_sqlite_commit_finalize_ok_v13_to_v14(
	x: v13::SqliteCommitFinalizeOk,
) -> Result<v14::SqliteCommitFinalizeOk> {
	Ok(v14::SqliteCommitFinalizeOk {
		head_txid: x.head_txid,
	})
}

pub fn convert_sqlite_commit_finalize_response_v13_to_v14(
	x: v13::SqliteCommitFinalizeResponse,
) -> Result<v14::SqliteCommitFinalizeResponse> {
	Ok(match x {
		v13::SqliteCommitFinalizeResponse::SqliteCommitFinalizeOk(v) => {
			v14::SqliteCommitFinalizeResponse::SqliteCommitFinalizeOk(
				convert_sqlite_commit_finalize_ok_v13_to_v14(v)?,
			)
		}
		v13::SqliteCommitFinalizeResponse::SqliteErrorResponse(v) => {
			v14::SqliteCommitFinalizeResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v13_to_v14(v)?,
			)
		}
	})
}

pub fn convert_sqlite_value_integer_v13_to_v14(
	x: v13::SqliteValueInteger,
) -> Result<v14::SqliteValueInteger> {
	Ok(v14::SqliteValueInteger { value: x.value })
}

pub fn convert_sqlite_value_float_v13_to_v14(
	x: v13::SqliteValueFloat,
) -> Result<v14::SqliteValueFloat> {
	Ok(v14::SqliteValueFloat { value: x.value })
}

pub fn convert_sqlite_value_text_v13_to_v14(
	x: v13::SqliteValueText,
) -> Result<v14::SqliteValueText> {
	Ok(v14::SqliteValueText { value: x.value })
}

pub fn convert_sqlite_value_blob_v13_to_v14(
	x: v13::SqliteValueBlob,
) -> Result<v14::SqliteValueBlob> {
	Ok(v14::SqliteValueBlob { value: x.value })
}

pub fn convert_sqlite_bind_param_v13_to_v14(
	x: v13::SqliteBindParam,
) -> Result<v14::SqliteBindParam> {
	Ok(match x {
		v13::SqliteBindParam::SqliteValueNull => v14::SqliteBindParam::SqliteValueNull,
		v13::SqliteBindParam::SqliteValueInteger(v) => {
			v14::SqliteBindParam::SqliteValueInteger(convert_sqlite_value_integer_v13_to_v14(v)?)
		}
		v13::SqliteBindParam::SqliteValueFloat(v) => {
			v14::SqliteBindParam::SqliteValueFloat(convert_sqlite_value_float_v13_to_v14(v)?)
		}
		v13::SqliteBindParam::SqliteValueText(v) => {
			v14::SqliteBindParam::SqliteValueText(convert_sqlite_value_text_v13_to_v14(v)?)
		}
		v13::SqliteBindParam::SqliteValueBlob(v) => {
			v14::SqliteBindParam::SqliteValueBlob(convert_sqlite_value_blob_v13_to_v14(v)?)
		}
	})
}

pub fn convert_sqlite_column_value_v13_to_v14(
	x: v13::SqliteColumnValue,
) -> Result<v14::SqliteColumnValue> {
	Ok(match x {
		v13::SqliteColumnValue::SqliteValueNull => v14::SqliteColumnValue::SqliteValueNull,
		v13::SqliteColumnValue::SqliteValueInteger(v) => {
			v14::SqliteColumnValue::SqliteValueInteger(convert_sqlite_value_integer_v13_to_v14(v)?)
		}
		v13::SqliteColumnValue::SqliteValueFloat(v) => {
			v14::SqliteColumnValue::SqliteValueFloat(convert_sqlite_value_float_v13_to_v14(v)?)
		}
		v13::SqliteColumnValue::SqliteValueText(v) => {
			v14::SqliteColumnValue::SqliteValueText(convert_sqlite_value_text_v13_to_v14(v)?)
		}
		v13::SqliteColumnValue::SqliteValueBlob(v) => {
			v14::SqliteColumnValue::SqliteValueBlob(convert_sqlite_value_blob_v13_to_v14(v)?)
		}
	})
}

pub fn convert_sqlite_query_result_v13_to_v14(
	x: v13::SqliteQueryResult,
) -> Result<v14::SqliteQueryResult> {
	Ok(v14::SqliteQueryResult {
		columns: x.columns,
		rows: x
			.rows
			.into_iter()
			.map(|v| {
				v.into_iter()
					.map(|v| convert_sqlite_column_value_v13_to_v14(v))
					.collect::<Result<Vec<_>>>()
			})
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_sqlite_execute_result_v13_to_v14(
	x: v13::SqliteExecuteResult,
) -> Result<v14::SqliteExecuteResult> {
	Ok(v14::SqliteExecuteResult {
		columns: x.columns,
		rows: x
			.rows
			.into_iter()
			.map(|v| {
				v.into_iter()
					.map(|v| convert_sqlite_column_value_v13_to_v14(v))
					.collect::<Result<Vec<_>>>()
			})
			.collect::<Result<Vec<_>>>()?,
		changes: x.changes,
		last_insert_row_id: x.last_insert_row_id,
	})
}

pub fn convert_sqlite_exec_request_v13_to_v14(
	x: v13::SqliteExecRequest,
) -> Result<v14::SqliteExecRequest> {
	Ok(v14::SqliteExecRequest {
		namespace_id: x.namespace_id,
		actor_id: x.actor_id,
		generation: x.generation,
		sql: x.sql,
	})
}

pub fn convert_sqlite_execute_request_v13_to_v14(
	x: v13::SqliteExecuteRequest,
) -> Result<v14::SqliteExecuteRequest> {
	Ok(v14::SqliteExecuteRequest {
		namespace_id: x.namespace_id,
		actor_id: x.actor_id,
		generation: x.generation,
		sql: x.sql,
		params: x
			.params
			.map(|v| {
				v.into_iter()
					.map(|v| convert_sqlite_bind_param_v13_to_v14(v))
					.collect::<Result<Vec<_>>>()
			})
			.transpose()?,
	})
}

pub fn convert_sqlite_batch_statement_v13_to_v14(
	x: v13::SqliteBatchStatement,
) -> Result<v14::SqliteBatchStatement> {
	Ok(v14::SqliteBatchStatement {
		sql: x.sql,
		params: x
			.params
			.map(|v| {
				v.into_iter()
					.map(|v| convert_sqlite_bind_param_v13_to_v14(v))
					.collect::<Result<Vec<_>>>()
			})
			.transpose()?,
	})
}

pub fn convert_sqlite_execute_batch_request_v13_to_v14(
	x: v13::SqliteExecuteBatchRequest,
) -> Result<v14::SqliteExecuteBatchRequest> {
	Ok(v14::SqliteExecuteBatchRequest {
		namespace_id: x.namespace_id,
		actor_id: x.actor_id,
		generation: x.generation,
		statements: x
			.statements
			.into_iter()
			.map(|v| convert_sqlite_batch_statement_v13_to_v14(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_sqlite_exec_ok_v13_to_v14(x: v13::SqliteExecOk) -> Result<v14::SqliteExecOk> {
	Ok(v14::SqliteExecOk {
		result: convert_sqlite_query_result_v13_to_v14(x.result)?,
	})
}

pub fn convert_sqlite_execute_ok_v13_to_v14(
	x: v13::SqliteExecuteOk,
) -> Result<v14::SqliteExecuteOk> {
	Ok(v14::SqliteExecuteOk {
		result: convert_sqlite_execute_result_v13_to_v14(x.result)?,
	})
}

pub fn convert_sqlite_execute_batch_ok_v13_to_v14(
	x: v13::SqliteExecuteBatchOk,
) -> Result<v14::SqliteExecuteBatchOk> {
	Ok(v14::SqliteExecuteBatchOk {
		results: x
			.results
			.into_iter()
			.map(|v| convert_sqlite_execute_result_v13_to_v14(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_sqlite_exec_response_v13_to_v14(
	x: v13::SqliteExecResponse,
) -> Result<v14::SqliteExecResponse> {
	Ok(match x {
		v13::SqliteExecResponse::SqliteExecOk(v) => {
			v14::SqliteExecResponse::SqliteExecOk(convert_sqlite_exec_ok_v13_to_v14(v)?)
		}
		v13::SqliteExecResponse::SqliteErrorResponse(v) => {
			v14::SqliteExecResponse::SqliteErrorResponse(convert_sqlite_error_response_v13_to_v14(
				v,
			)?)
		}
	})
}

pub fn convert_sqlite_execute_response_v13_to_v14(
	x: v13::SqliteExecuteResponse,
) -> Result<v14::SqliteExecuteResponse> {
	Ok(match x {
		v13::SqliteExecuteResponse::SqliteExecuteOk(v) => {
			v14::SqliteExecuteResponse::SqliteExecuteOk(convert_sqlite_execute_ok_v13_to_v14(v)?)
		}
		v13::SqliteExecuteResponse::SqliteErrorResponse(v) => {
			v14::SqliteExecuteResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v13_to_v14(v)?,
			)
		}
	})
}

pub fn convert_sqlite_execute_batch_response_v13_to_v14(
	x: v13::SqliteExecuteBatchResponse,
) -> Result<v14::SqliteExecuteBatchResponse> {
	Ok(match x {
		v13::SqliteExecuteBatchResponse::SqliteExecuteBatchOk(v) => {
			v14::SqliteExecuteBatchResponse::SqliteExecuteBatchOk(
				convert_sqlite_execute_batch_ok_v13_to_v14(v)?,
			)
		}
		v13::SqliteExecuteBatchResponse::SqliteErrorResponse(v) => {
			v14::SqliteExecuteBatchResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v13_to_v14(v)?,
			)
		}
	})
}

pub fn convert_stop_code_v13_to_v14(x: v13::StopCode) -> Result<v14::StopCode> {
	Ok(match x {
		v13::StopCode::Ok => v14::StopCode::Ok,
		v13::StopCode::Error => v14::StopCode::Error,
	})
}

pub fn convert_actor_name_v13_to_v14(x: v13::ActorName) -> Result<v14::ActorName> {
	Ok(v14::ActorName {
		metadata: x.metadata,
	})
}

pub fn convert_actor_config_v13_to_v14(x: v13::ActorConfig) -> Result<v14::ActorConfig> {
	Ok(v14::ActorConfig {
		name: x.name,
		key: x.key,
		create_ts: x.create_ts,
		input: x.input,
	})
}

pub fn convert_actor_checkpoint_v13_to_v14(
	x: v13::ActorCheckpoint,
) -> Result<v14::ActorCheckpoint> {
	Ok(v14::ActorCheckpoint {
		actor_id: x.actor_id,
		generation: x.generation,
		index: x.index,
	})
}

pub fn convert_actor_intent_v13_to_v14(x: v13::ActorIntent) -> Result<v14::ActorIntent> {
	Ok(match x {
		v13::ActorIntent::ActorIntentSleep => v14::ActorIntent::ActorIntentSleep,
		v13::ActorIntent::ActorIntentStop => v14::ActorIntent::ActorIntentStop,
	})
}

pub fn convert_actor_state_stopped_v13_to_v14(
	x: v13::ActorStateStopped,
) -> Result<v14::ActorStateStopped> {
	Ok(v14::ActorStateStopped {
		code: convert_stop_code_v13_to_v14(x.code)?,
		message: x.message,
	})
}

pub fn convert_actor_state_v13_to_v14(x: v13::ActorState) -> Result<v14::ActorState> {
	Ok(match x {
		v13::ActorState::ActorStateRunning => v14::ActorState::ActorStateRunning,
		v13::ActorState::ActorStateStopped(v) => {
			v14::ActorState::ActorStateStopped(convert_actor_state_stopped_v13_to_v14(v)?)
		}
	})
}

pub fn convert_event_actor_intent_v13_to_v14(
	x: v13::EventActorIntent,
) -> Result<v14::EventActorIntent> {
	Ok(v14::EventActorIntent {
		intent: convert_actor_intent_v13_to_v14(x.intent)?,
	})
}

pub fn convert_event_actor_state_update_v13_to_v14(
	x: v13::EventActorStateUpdate,
) -> Result<v14::EventActorStateUpdate> {
	Ok(v14::EventActorStateUpdate {
		state: convert_actor_state_v13_to_v14(x.state)?,
	})
}

pub fn convert_event_actor_set_alarm_v13_to_v14(
	x: v13::EventActorSetAlarm,
) -> Result<v14::EventActorSetAlarm> {
	Ok(v14::EventActorSetAlarm {
		alarm_ts: x.alarm_ts,
	})
}

pub fn convert_event_actor_ack_alarm_v13_to_v14(
	x: v13::EventActorAckAlarm,
) -> Result<v14::EventActorAckAlarm> {
	Ok(v14::EventActorAckAlarm {
		through_ts: x.through_ts,
	})
}

pub fn convert_event_v13_to_v14(x: v13::Event) -> Result<v14::Event> {
	Ok(match x {
		v13::Event::EventActorIntent(v) => {
			v14::Event::EventActorIntent(convert_event_actor_intent_v13_to_v14(v)?)
		}
		v13::Event::EventActorStateUpdate(v) => {
			v14::Event::EventActorStateUpdate(convert_event_actor_state_update_v13_to_v14(v)?)
		}
		v13::Event::EventActorSetAlarm(v) => {
			v14::Event::EventActorSetAlarm(convert_event_actor_set_alarm_v13_to_v14(v)?)
		}
		v13::Event::EventActorAckAlarm(v) => {
			v14::Event::EventActorAckAlarm(convert_event_actor_ack_alarm_v13_to_v14(v)?)
		}
		v13::Event::EventActorAlarmProgress => v14::Event::EventActorAlarmProgress,
	})
}

pub fn convert_event_wrapper_v13_to_v14(x: v13::EventWrapper) -> Result<v14::EventWrapper> {
	Ok(v14::EventWrapper {
		checkpoint: convert_actor_checkpoint_v13_to_v14(x.checkpoint)?,
		inner: convert_event_v13_to_v14(x.inner)?,
	})
}

pub fn convert_preloaded_kv_entry_v13_to_v14(
	x: v13::PreloadedKvEntry,
) -> Result<v14::PreloadedKvEntry> {
	Ok(v14::PreloadedKvEntry {
		key: x.key,
		value: x.value,
		metadata: convert_kv_metadata_v13_to_v14(x.metadata)?,
	})
}

pub fn convert_preloaded_kv_v13_to_v14(x: v13::PreloadedKv) -> Result<v14::PreloadedKv> {
	Ok(v14::PreloadedKv {
		entries: x
			.entries
			.into_iter()
			.map(|v| convert_preloaded_kv_entry_v13_to_v14(v))
			.collect::<Result<Vec<_>>>()?,
		requested_get_keys: x.requested_get_keys,
		requested_prefixes: x.requested_prefixes,
	})
}

pub fn convert_hibernating_request_v13_to_v14(
	x: v13::HibernatingRequest,
) -> Result<v14::HibernatingRequest> {
	Ok(v14::HibernatingRequest {
		gateway_id: x.gateway_id,
		request_id: x.request_id,
	})
}

pub fn convert_actor_fork_link_v13_to_v14(x: v13::ActorForkLink) -> Result<v14::ActorForkLink> {
	Ok(v14::ActorForkLink {
		actor_id: x.actor_id,
		key: x.key,
		forked_at: x.forked_at,
	})
}

pub fn convert_actor_fork_v13_to_v14(x: v13::ActorFork) -> Result<v14::ActorFork> {
	Ok(v14::ActorFork {
		fork_id: x.fork_id,
		actor_id: x.actor_id,
		key: x.key,
		forked_at: x.forked_at,
		chain: x
			.chain
			.into_iter()
			.map(|v| convert_actor_fork_link_v13_to_v14(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_command_start_actor_v13_to_v14(
	x: v13::CommandStartActor,
) -> Result<v14::CommandStartActor> {
	Ok(v14::CommandStartActor {
		config: convert_actor_config_v13_to_v14(x.config)?,
		hibernating_requests: x
			.hibernating_requests
			.into_iter()
			.map(|v| convert_hibernating_request_v13_to_v14(v))
			.collect::<Result<Vec<_>>>()?,
		preloaded_kv: x
			.preloaded_kv
			.map(|v| convert_preloaded_kv_v13_to_v14(v))
			.transpose()?,
		fork: x
			.fork
			.map(|v| convert_actor_fork_v13_to_v14(v))
			.transpose()?,
	})
}

pub fn convert_stop_actor_reason_v13_to_v14(
	x: v13::StopActorReason,
) -> Result<v14::StopActorReason> {
	Ok(match x {
		v13::StopActorReason::SleepIntent => v14::StopActorReason::SleepIntent,
		v13::StopActorReason::StopIntent => v14::StopActorReason::StopIntent,
		v13::StopActorReason::Destroy => v14::StopActorReason::Destroy,
		v13::StopActorReason::GoingAway => v14::StopActorReason::GoingAway,
		v13::StopActorReason::Lost => v14::StopActorReason::Lost,
	})
}

pub fn convert_command_stop_actor_v13_to_v14(
	x: v13::CommandStopActor,
) -> Result<v14::CommandStopActor> {
	Ok(v14::CommandStopActor {
		reason: convert_stop_actor_reason_v13_to_v14(x.reason)?,
	})
}

pub fn convert_command_v13_to_v14(x: v13::Command) -> Result<v14::Command> {
	Ok(match x {
		v13::Command::CommandStartActor(v) => {
			v14::Command::CommandStartActor(convert_command_start_actor_v13_to_v14(v)?)
		}
		v13::Command::CommandStopActor(v) => {
			v14::Command::CommandStopActor(convert_command_stop_actor_v13_to_v14(v)?)
		}
	})
}

pub fn convert_command_wrapper_v13_to_v14(x: v13::CommandWrapper) -> Result<v14::CommandWrapper> {
	Ok(v14::CommandWrapper {
		checkpoint: convert_actor_checkpoint_v13_to_v14(x.checkpoint)?,
		inner: convert_command_v13_to_v14(x.inner)?,
		group: x.group,
	})
}

pub fn convert_message_id_v13_to_v14(x: v13::MessageId) -> Result<v14::MessageId> {
	Ok(v14::MessageId {
		gateway_id: x.gateway_id,
		request_id: x.request_id,
		message_index: x.message_index,
	})
}

pub fn convert_to_envoy_request_start_v13_to_v14(
	x: v13::ToEnvoyRequestStart,
) -> Result<v14::ToEnvoyRequestStart> {
	Ok(v14::ToEnvoyRequestStart {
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

pub fn convert_to_envoy_request_chunk_v13_to_v14(
	x: v13::ToEnvoyRequestChunk,
) -> Result<v14::ToEnvoyRequestChunk> {
	Ok(v14::ToEnvoyRequestChunk {
		body: x.body,
		finish: x.finish,
	})
}

pub fn convert_to_rivet_request_body_window_update_v13_to_v14(
	x: v13::ToRivetRequestBodyWindowUpdate,
) -> Result<v14::ToRivetRequestBodyWindowUpdate> {
	Ok(v14::ToRivetRequestBodyWindowUpdate {
		consumed_bytes: x.consumed_bytes,
	})
}

pub fn convert_http_stream_abort_reason_kind_v13_to_v14(
	x: v13::HttpStreamAbortReasonKind,
) -> Result<v14::HttpStreamAbortReasonKind> {
	Ok(match x {
		v13::HttpStreamAbortReasonKind::Unknown => v14::HttpStreamAbortReasonKind::Unknown,
		v13::HttpStreamAbortReasonKind::Cancelled => v14::HttpStreamAbortReasonKind::Cancelled,
		v13::HttpStreamAbortReasonKind::HandlerError => {
			v14::HttpStreamAbortReasonKind::HandlerError
		}
		v13::HttpStreamAbortReasonKind::InternalError => {
			v14::HttpStreamAbortReasonKind::InternalError
		}
	})
}

pub fn convert_http_stream_abort_reason_v13_to_v14(
	x: v13::HttpStreamAbortReason,
) -> Result<v14::HttpStreamAbortReason> {
	Ok(v14::HttpStreamAbortReason {
		kind: convert_http_stream_abort_reason_kind_v13_to_v14(x.kind)?,
		detail: x.detail,
	})
}

pub fn convert_to_envoy_request_abort_v13_to_v14(
	x: v13::ToEnvoyRequestAbort,
) -> Result<v14::ToEnvoyRequestAbort> {
	Ok(v14::ToEnvoyRequestAbort {
		actor_id: x.actor_id,
		actor_generation: x.actor_generation,
		reason: convert_http_stream_abort_reason_v13_to_v14(x.reason)?,
	})
}

pub fn convert_admission_refusal_v13_to_v14(
	x: v13::AdmissionRefusal,
) -> Result<v14::AdmissionRefusal> {
	Ok(match x {
		v13::AdmissionRefusal::ActorNotFound => v14::AdmissionRefusal::ActorNotFound,
		v13::AdmissionRefusal::ActorGenerationMismatch => {
			v14::AdmissionRefusal::ActorGenerationMismatch
		}
	})
}

pub fn convert_to_rivet_response_start_v13_to_v14(
	x: v13::ToRivetResponseStart,
) -> Result<v14::ToRivetResponseStart> {
	Ok(v14::ToRivetResponseStart {
		status: x.status,
		headers: x.headers,
		body: x.body,
		stream: x.stream,
		refusal: x
			.refusal
			.map(|v| convert_admission_refusal_v13_to_v14(v))
			.transpose()?,
	})
}

pub fn convert_to_rivet_response_chunk_v13_to_v14(
	x: v13::ToRivetResponseChunk,
) -> Result<v14::ToRivetResponseChunk> {
	Ok(v14::ToRivetResponseChunk {
		body: x.body,
		finish: x.finish,
	})
}

pub fn convert_to_envoy_response_body_window_update_v13_to_v14(
	x: v13::ToEnvoyResponseBodyWindowUpdate,
) -> Result<v14::ToEnvoyResponseBodyWindowUpdate> {
	Ok(v14::ToEnvoyResponseBodyWindowUpdate {
		consumed_bytes: x.consumed_bytes,
	})
}

pub fn convert_to_rivet_response_abort_v13_to_v14(
	x: v13::ToRivetResponseAbort,
) -> Result<v14::ToRivetResponseAbort> {
	Ok(v14::ToRivetResponseAbort {
		reason: convert_http_stream_abort_reason_v13_to_v14(x.reason)?,
	})
}

pub fn convert_to_envoy_web_socket_open_v13_to_v14(
	x: v13::ToEnvoyWebSocketOpen,
) -> Result<v14::ToEnvoyWebSocketOpen> {
	Ok(v14::ToEnvoyWebSocketOpen {
		actor_id: x.actor_id,
		actor_generation: x.actor_generation,
		path: x.path,
		headers: x.headers,
		group: x.group,
	})
}

pub fn convert_to_envoy_web_socket_message_v13_to_v14(
	x: v13::ToEnvoyWebSocketMessage,
) -> Result<v14::ToEnvoyWebSocketMessage> {
	Ok(v14::ToEnvoyWebSocketMessage {
		data: x.data,
		binary: x.binary,
	})
}

pub fn convert_to_envoy_web_socket_close_v13_to_v14(
	x: v13::ToEnvoyWebSocketClose,
) -> Result<v14::ToEnvoyWebSocketClose> {
	Ok(v14::ToEnvoyWebSocketClose {
		code: x.code,
		reason: x.reason,
	})
}

pub fn convert_to_rivet_web_socket_open_v13_to_v14(
	x: v13::ToRivetWebSocketOpen,
) -> Result<v14::ToRivetWebSocketOpen> {
	Ok(v14::ToRivetWebSocketOpen {
		can_hibernate: x.can_hibernate,
	})
}

pub fn convert_to_rivet_web_socket_message_v13_to_v14(
	x: v13::ToRivetWebSocketMessage,
) -> Result<v14::ToRivetWebSocketMessage> {
	Ok(v14::ToRivetWebSocketMessage {
		data: x.data,
		binary: x.binary,
	})
}

pub fn convert_to_rivet_web_socket_message_ack_v13_to_v14(
	x: v13::ToRivetWebSocketMessageAck,
) -> Result<v14::ToRivetWebSocketMessageAck> {
	Ok(v14::ToRivetWebSocketMessageAck { index: x.index })
}

pub fn convert_to_rivet_web_socket_close_v13_to_v14(
	x: v13::ToRivetWebSocketClose,
) -> Result<v14::ToRivetWebSocketClose> {
	Ok(v14::ToRivetWebSocketClose {
		code: x.code,
		reason: x.reason,
		hibernate: x.hibernate,
		refusal: x
			.refusal
			.map(|v| convert_admission_refusal_v13_to_v14(v))
			.transpose()?,
	})
}

pub fn convert_to_rivet_tunnel_message_kind_v13_to_v14(
	x: v13::ToRivetTunnelMessageKind,
) -> Result<v14::ToRivetTunnelMessageKind> {
	Ok(match x {
		v13::ToRivetTunnelMessageKind::ToRivetResponseStart(v) => {
			v14::ToRivetTunnelMessageKind::ToRivetResponseStart(
				convert_to_rivet_response_start_v13_to_v14(v)?,
			)
		}
		v13::ToRivetTunnelMessageKind::ToRivetResponseChunk(v) => {
			v14::ToRivetTunnelMessageKind::ToRivetResponseChunk(
				convert_to_rivet_response_chunk_v13_to_v14(v)?,
			)
		}
		v13::ToRivetTunnelMessageKind::ToRivetResponseAbort(v) => {
			v14::ToRivetTunnelMessageKind::ToRivetResponseAbort(
				convert_to_rivet_response_abort_v13_to_v14(v)?,
			)
		}
		v13::ToRivetTunnelMessageKind::ToRivetRequestBodyWindowUpdate(v) => {
			v14::ToRivetTunnelMessageKind::ToRivetRequestBodyWindowUpdate(
				convert_to_rivet_request_body_window_update_v13_to_v14(v)?,
			)
		}
		v13::ToRivetTunnelMessageKind::ToRivetRequestBodyCancel => {
			v14::ToRivetTunnelMessageKind::ToRivetRequestBodyCancel
		}
		v13::ToRivetTunnelMessageKind::ToRivetWebSocketOpen(v) => {
			v14::ToRivetTunnelMessageKind::ToRivetWebSocketOpen(
				convert_to_rivet_web_socket_open_v13_to_v14(v)?,
			)
		}
		v13::ToRivetTunnelMessageKind::ToRivetWebSocketMessage(v) => {
			v14::ToRivetTunnelMessageKind::ToRivetWebSocketMessage(
				convert_to_rivet_web_socket_message_v13_to_v14(v)?,
			)
		}
		v13::ToRivetTunnelMessageKind::ToRivetWebSocketMessageAck(v) => {
			v14::ToRivetTunnelMessageKind::ToRivetWebSocketMessageAck(
				convert_to_rivet_web_socket_message_ack_v13_to_v14(v)?,
			)
		}
		v13::ToRivetTunnelMessageKind::ToRivetWebSocketClose(v) => {
			v14::ToRivetTunnelMessageKind::ToRivetWebSocketClose(
				convert_to_rivet_web_socket_close_v13_to_v14(v)?,
			)
		}
	})
}

pub fn convert_to_rivet_tunnel_message_v13_to_v14(
	x: v13::ToRivetTunnelMessage,
) -> Result<v14::ToRivetTunnelMessage> {
	Ok(v14::ToRivetTunnelMessage {
		message_id: convert_message_id_v13_to_v14(x.message_id)?,
		message_kind: convert_to_rivet_tunnel_message_kind_v13_to_v14(x.message_kind)?,
	})
}

pub fn convert_to_envoy_tunnel_message_kind_v13_to_v14(
	x: v13::ToEnvoyTunnelMessageKind,
) -> Result<v14::ToEnvoyTunnelMessageKind> {
	Ok(match x {
		v13::ToEnvoyTunnelMessageKind::ToEnvoyRequestStart(v) => {
			v14::ToEnvoyTunnelMessageKind::ToEnvoyRequestStart(
				convert_to_envoy_request_start_v13_to_v14(v)?,
			)
		}
		v13::ToEnvoyTunnelMessageKind::ToEnvoyRequestChunk(v) => {
			v14::ToEnvoyTunnelMessageKind::ToEnvoyRequestChunk(
				convert_to_envoy_request_chunk_v13_to_v14(v)?,
			)
		}
		v13::ToEnvoyTunnelMessageKind::ToEnvoyRequestAbort(v) => {
			v14::ToEnvoyTunnelMessageKind::ToEnvoyRequestAbort(
				convert_to_envoy_request_abort_v13_to_v14(v)?,
			)
		}
		v13::ToEnvoyTunnelMessageKind::ToEnvoyRequestBodyCancel => {
			v14::ToEnvoyTunnelMessageKind::ToEnvoyRequestBodyCancel
		}
		v13::ToEnvoyTunnelMessageKind::ToEnvoyResponseBodyWindowUpdate(v) => {
			v14::ToEnvoyTunnelMessageKind::ToEnvoyResponseBodyWindowUpdate(
				convert_to_envoy_response_body_window_update_v13_to_v14(v)?,
			)
		}
		v13::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketOpen(v) => {
			v14::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketOpen(
				convert_to_envoy_web_socket_open_v13_to_v14(v)?,
			)
		}
		v13::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketMessage(v) => {
			v14::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketMessage(
				convert_to_envoy_web_socket_message_v13_to_v14(v)?,
			)
		}
		v13::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketClose(v) => {
			v14::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketClose(
				convert_to_envoy_web_socket_close_v13_to_v14(v)?,
			)
		}
	})
}

pub fn convert_to_envoy_tunnel_message_v13_to_v14(
	x: v13::ToEnvoyTunnelMessage,
) -> Result<v14::ToEnvoyTunnelMessage> {
	Ok(v14::ToEnvoyTunnelMessage {
		message_id: convert_message_id_v13_to_v14(x.message_id)?,
		message_kind: convert_to_envoy_tunnel_message_kind_v13_to_v14(x.message_kind)?,
	})
}

pub fn convert_to_envoy_ping_v13_to_v14(x: v13::ToEnvoyPing) -> Result<v14::ToEnvoyPing> {
	Ok(v14::ToEnvoyPing { ts: x.ts })
}

pub fn convert_to_rivet_metadata_v13_to_v14(
	x: v13::ToRivetMetadata,
) -> Result<v14::ToRivetMetadata> {
	Ok(v14::ToRivetMetadata {
		prepopulate_actor_names: x
			.prepopulate_actor_names
			.map(|v| {
				v.into_iter()
					.map(|(k, v)| -> Result<_> { Ok((k, convert_actor_name_v13_to_v14(v)?)) })
					.collect::<Result<_>>()
			})
			.transpose()?,
		metadata: x.metadata,
		actor_count: x.actor_count,
	})
}

pub fn convert_to_rivet_events_v13_to_v14(x: v13::ToRivetEvents) -> Result<v14::ToRivetEvents> {
	Ok(x.into_iter()
		.map(|v| convert_event_wrapper_v13_to_v14(v))
		.collect::<Result<Vec<_>>>()?)
}

pub fn convert_to_rivet_ack_commands_v13_to_v14(
	x: v13::ToRivetAckCommands,
) -> Result<v14::ToRivetAckCommands> {
	Ok(v14::ToRivetAckCommands {
		last_command_checkpoints: x
			.last_command_checkpoints
			.into_iter()
			.map(|v| convert_actor_checkpoint_v13_to_v14(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_to_rivet_pong_v13_to_v14(x: v13::ToRivetPong) -> Result<v14::ToRivetPong> {
	Ok(v14::ToRivetPong {
		ts: x.ts,
		actor_count: x.actor_count,
	})
}

pub fn convert_to_rivet_kv_request_v13_to_v14(
	x: v13::ToRivetKvRequest,
) -> Result<v14::ToRivetKvRequest> {
	Ok(v14::ToRivetKvRequest {
		actor_id: x.actor_id,
		request_id: x.request_id,
		data: convert_kv_request_data_v13_to_v14(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_get_pages_request_v13_to_v14(
	x: v13::ToRivetSqliteGetPagesRequest,
) -> Result<v14::ToRivetSqliteGetPagesRequest> {
	Ok(v14::ToRivetSqliteGetPagesRequest {
		request_id: x.request_id,
		data: convert_sqlite_get_pages_request_v13_to_v14(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_commit_request_v13_to_v14(
	x: v13::ToRivetSqliteCommitRequest,
) -> Result<v14::ToRivetSqliteCommitRequest> {
	Ok(v14::ToRivetSqliteCommitRequest {
		request_id: x.request_id,
		data: convert_sqlite_commit_request_v13_to_v14(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_commit_stage_begin_request_v13_to_v14(
	x: v13::ToRivetSqliteCommitStageBeginRequest,
) -> Result<v14::ToRivetSqliteCommitStageBeginRequest> {
	Ok(v14::ToRivetSqliteCommitStageBeginRequest {
		request_id: x.request_id,
		data: convert_sqlite_commit_stage_begin_request_v13_to_v14(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_commit_stage_segment_request_v13_to_v14(
	x: v13::ToRivetSqliteCommitStageSegmentRequest,
) -> Result<v14::ToRivetSqliteCommitStageSegmentRequest> {
	Ok(v14::ToRivetSqliteCommitStageSegmentRequest {
		request_id: x.request_id,
		data: convert_sqlite_commit_stage_segment_request_v13_to_v14(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_commit_finalize_request_v13_to_v14(
	x: v13::ToRivetSqliteCommitFinalizeRequest,
) -> Result<v14::ToRivetSqliteCommitFinalizeRequest> {
	Ok(v14::ToRivetSqliteCommitFinalizeRequest {
		request_id: x.request_id,
		data: convert_sqlite_commit_finalize_request_v13_to_v14(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_exec_request_v13_to_v14(
	x: v13::ToRivetSqliteExecRequest,
) -> Result<v14::ToRivetSqliteExecRequest> {
	Ok(v14::ToRivetSqliteExecRequest {
		request_id: x.request_id,
		data: convert_sqlite_exec_request_v13_to_v14(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_execute_request_v13_to_v14(
	x: v13::ToRivetSqliteExecuteRequest,
) -> Result<v14::ToRivetSqliteExecuteRequest> {
	Ok(v14::ToRivetSqliteExecuteRequest {
		request_id: x.request_id,
		data: convert_sqlite_execute_request_v13_to_v14(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_execute_batch_request_v13_to_v14(
	x: v13::ToRivetSqliteExecuteBatchRequest,
) -> Result<v14::ToRivetSqliteExecuteBatchRequest> {
	Ok(v14::ToRivetSqliteExecuteBatchRequest {
		request_id: x.request_id,
		data: convert_sqlite_execute_batch_request_v13_to_v14(x.data)?,
	})
}

pub fn convert_to_rivet_v13_to_v14(x: v13::ToRivet) -> Result<v14::ToRivet> {
	Ok(match x {
		v13::ToRivet::ToRivetMetadata(v) => {
			v14::ToRivet::ToRivetMetadata(convert_to_rivet_metadata_v13_to_v14(v)?)
		}
		v13::ToRivet::ToRivetEvents(v) => {
			v14::ToRivet::ToRivetEvents(convert_to_rivet_events_v13_to_v14(v)?)
		}
		v13::ToRivet::ToRivetAckCommands(v) => {
			v14::ToRivet::ToRivetAckCommands(convert_to_rivet_ack_commands_v13_to_v14(v)?)
		}
		v13::ToRivet::ToRivetStopping => v14::ToRivet::ToRivetStopping,
		v13::ToRivet::ToRivetPong(v) => {
			v14::ToRivet::ToRivetPong(convert_to_rivet_pong_v13_to_v14(v)?)
		}
		v13::ToRivet::ToRivetKvRequest(v) => {
			v14::ToRivet::ToRivetKvRequest(convert_to_rivet_kv_request_v13_to_v14(v)?)
		}
		v13::ToRivet::ToRivetTunnelMessage(v) => {
			v14::ToRivet::ToRivetTunnelMessage(convert_to_rivet_tunnel_message_v13_to_v14(v)?)
		}
		v13::ToRivet::ToRivetSqliteGetPagesRequest(v) => {
			v14::ToRivet::ToRivetSqliteGetPagesRequest(
				convert_to_rivet_sqlite_get_pages_request_v13_to_v14(v)?,
			)
		}
		v13::ToRivet::ToRivetSqliteCommitRequest(v) => v14::ToRivet::ToRivetSqliteCommitRequest(
			convert_to_rivet_sqlite_commit_request_v13_to_v14(v)?,
		),
		v13::ToRivet::ToRivetSqliteCommitStageBeginRequest(v) => {
			v14::ToRivet::ToRivetSqliteCommitStageBeginRequest(
				convert_to_rivet_sqlite_commit_stage_begin_request_v13_to_v14(v)?,
			)
		}
		v13::ToRivet::ToRivetSqliteCommitStageSegmentRequest(v) => {
			v14::ToRivet::ToRivetSqliteCommitStageSegmentRequest(
				convert_to_rivet_sqlite_commit_stage_segment_request_v13_to_v14(v)?,
			)
		}
		v13::ToRivet::ToRivetSqliteCommitFinalizeRequest(v) => {
			v14::ToRivet::ToRivetSqliteCommitFinalizeRequest(
				convert_to_rivet_sqlite_commit_finalize_request_v13_to_v14(v)?,
			)
		}
		v13::ToRivet::ToRivetSqliteExecRequest(v) => v14::ToRivet::ToRivetSqliteExecRequest(
			convert_to_rivet_sqlite_exec_request_v13_to_v14(v)?,
		),
		v13::ToRivet::ToRivetSqliteExecuteRequest(v) => v14::ToRivet::ToRivetSqliteExecuteRequest(
			convert_to_rivet_sqlite_execute_request_v13_to_v14(v)?,
		),
		v13::ToRivet::ToRivetSqliteExecuteBatchRequest(v) => {
			v14::ToRivet::ToRivetSqliteExecuteBatchRequest(
				convert_to_rivet_sqlite_execute_batch_request_v13_to_v14(v)?,
			)
		}
		v13::ToRivet::ToRivetRouteClosed => v14::ToRivet::ToRivetRouteClosed,
	})
}

pub fn convert_protocol_metadata_v13_to_v14(
	x: v13::ProtocolMetadata,
) -> Result<v14::ProtocolMetadata> {
	Ok(v14::ProtocolMetadata {
		envoy_lost_threshold: x.envoy_lost_threshold,
		actor_stop_threshold: x.actor_stop_threshold,
		max_response_payload_size: x.max_response_payload_size,
		envoy_drain_period: x.envoy_drain_period,
		alarm_ack_timeout: x.alarm_ack_timeout,
	})
}

pub fn convert_to_envoy_init_v13_to_v14(x: v13::ToEnvoyInit) -> Result<v14::ToEnvoyInit> {
	Ok(v14::ToEnvoyInit {
		metadata: convert_protocol_metadata_v13_to_v14(x.metadata)?,
	})
}

pub fn convert_to_envoy_commands_v13_to_v14(
	x: v13::ToEnvoyCommands,
) -> Result<v14::ToEnvoyCommands> {
	Ok(x.into_iter()
		.map(|v| convert_command_wrapper_v13_to_v14(v))
		.collect::<Result<Vec<_>>>()?)
}

pub fn convert_to_envoy_ack_events_v13_to_v14(
	x: v13::ToEnvoyAckEvents,
) -> Result<v14::ToEnvoyAckEvents> {
	Ok(v14::ToEnvoyAckEvents {
		last_event_checkpoints: x
			.last_event_checkpoints
			.into_iter()
			.map(|v| convert_actor_checkpoint_v13_to_v14(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_to_envoy_kv_response_v13_to_v14(
	x: v13::ToEnvoyKvResponse,
) -> Result<v14::ToEnvoyKvResponse> {
	Ok(v14::ToEnvoyKvResponse {
		request_id: x.request_id,
		data: convert_kv_response_data_v13_to_v14(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_get_pages_response_v13_to_v14(
	x: v13::ToEnvoySqliteGetPagesResponse,
) -> Result<v14::ToEnvoySqliteGetPagesResponse> {
	Ok(v14::ToEnvoySqliteGetPagesResponse {
		request_id: x.request_id,
		data: convert_sqlite_get_pages_response_v13_to_v14(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_commit_response_v13_to_v14(
	x: v13::ToEnvoySqliteCommitResponse,
) -> Result<v14::ToEnvoySqliteCommitResponse> {
	Ok(v14::ToEnvoySqliteCommitResponse {
		request_id: x.request_id,
		data: convert_sqlite_commit_response_v13_to_v14(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_commit_stage_begin_response_v13_to_v14(
	x: v13::ToEnvoySqliteCommitStageBeginResponse,
) -> Result<v14::ToEnvoySqliteCommitStageBeginResponse> {
	Ok(v14::ToEnvoySqliteCommitStageBeginResponse {
		request_id: x.request_id,
		data: convert_sqlite_commit_stage_begin_response_v13_to_v14(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_commit_stage_segment_response_v13_to_v14(
	x: v13::ToEnvoySqliteCommitStageSegmentResponse,
) -> Result<v14::ToEnvoySqliteCommitStageSegmentResponse> {
	Ok(v14::ToEnvoySqliteCommitStageSegmentResponse {
		request_id: x.request_id,
		data: convert_sqlite_commit_stage_segment_response_v13_to_v14(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_commit_finalize_response_v13_to_v14(
	x: v13::ToEnvoySqliteCommitFinalizeResponse,
) -> Result<v14::ToEnvoySqliteCommitFinalizeResponse> {
	Ok(v14::ToEnvoySqliteCommitFinalizeResponse {
		request_id: x.request_id,
		data: convert_sqlite_commit_finalize_response_v13_to_v14(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_exec_response_v13_to_v14(
	x: v13::ToEnvoySqliteExecResponse,
) -> Result<v14::ToEnvoySqliteExecResponse> {
	Ok(v14::ToEnvoySqliteExecResponse {
		request_id: x.request_id,
		data: convert_sqlite_exec_response_v13_to_v14(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_execute_response_v13_to_v14(
	x: v13::ToEnvoySqliteExecuteResponse,
) -> Result<v14::ToEnvoySqliteExecuteResponse> {
	Ok(v14::ToEnvoySqliteExecuteResponse {
		request_id: x.request_id,
		data: convert_sqlite_execute_response_v13_to_v14(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_execute_batch_response_v13_to_v14(
	x: v13::ToEnvoySqliteExecuteBatchResponse,
) -> Result<v14::ToEnvoySqliteExecuteBatchResponse> {
	Ok(v14::ToEnvoySqliteExecuteBatchResponse {
		request_id: x.request_id,
		data: convert_sqlite_execute_batch_response_v13_to_v14(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_prove_tail_v13_to_v14(
	x: v13::ToEnvoySqliteProveTail,
) -> Result<v14::ToEnvoySqliteProveTail> {
	Ok(v14::ToEnvoySqliteProveTail {
		actor_id: x.actor_id,
		generation: x.generation,
	})
}

pub fn convert_to_envoy_pre_connect_v13_to_v14(
	x: v13::ToEnvoyPreConnect,
) -> Result<v14::ToEnvoyPreConnect> {
	Ok(v14::ToEnvoyPreConnect {
		worker_id: x.worker_id,
		envoy_connections: x.envoy_connections,
	})
}

pub fn convert_to_envoy_route_bind_v13_to_v14(
	x: v13::ToEnvoyRouteBind,
) -> Result<v14::ToEnvoyRouteBind> {
	Ok(v14::ToEnvoyRouteBind {
		actor_id: x.actor_id,
		generation: x.generation,
		group: x.group,
	})
}

pub fn convert_to_envoy_v13_to_v14(x: v13::ToEnvoy) -> Result<v14::ToEnvoy> {
	Ok(match x {
		v13::ToEnvoy::ToEnvoyInit(v) => {
			v14::ToEnvoy::ToEnvoyInit(convert_to_envoy_init_v13_to_v14(v)?)
		}
		v13::ToEnvoy::ToEnvoyCommands(v) => {
			v14::ToEnvoy::ToEnvoyCommands(convert_to_envoy_commands_v13_to_v14(v)?)
		}
		v13::ToEnvoy::ToEnvoyAckEvents(v) => {
			v14::ToEnvoy::ToEnvoyAckEvents(convert_to_envoy_ack_events_v13_to_v14(v)?)
		}
		v13::ToEnvoy::ToEnvoyKvResponse(v) => {
			v14::ToEnvoy::ToEnvoyKvResponse(convert_to_envoy_kv_response_v13_to_v14(v)?)
		}
		v13::ToEnvoy::ToEnvoyTunnelMessage(v) => {
			v14::ToEnvoy::ToEnvoyTunnelMessage(convert_to_envoy_tunnel_message_v13_to_v14(v)?)
		}
		v13::ToEnvoy::ToEnvoyPing(v) => {
			v14::ToEnvoy::ToEnvoyPing(convert_to_envoy_ping_v13_to_v14(v)?)
		}
		v13::ToEnvoy::ToEnvoySqliteGetPagesResponse(v) => {
			v14::ToEnvoy::ToEnvoySqliteGetPagesResponse(
				convert_to_envoy_sqlite_get_pages_response_v13_to_v14(v)?,
			)
		}
		v13::ToEnvoy::ToEnvoySqliteCommitResponse(v) => v14::ToEnvoy::ToEnvoySqliteCommitResponse(
			convert_to_envoy_sqlite_commit_response_v13_to_v14(v)?,
		),
		v13::ToEnvoy::ToEnvoySqliteCommitStageBeginResponse(v) => {
			v14::ToEnvoy::ToEnvoySqliteCommitStageBeginResponse(
				convert_to_envoy_sqlite_commit_stage_begin_response_v13_to_v14(v)?,
			)
		}
		v13::ToEnvoy::ToEnvoySqliteCommitStageSegmentResponse(v) => {
			v14::ToEnvoy::ToEnvoySqliteCommitStageSegmentResponse(
				convert_to_envoy_sqlite_commit_stage_segment_response_v13_to_v14(v)?,
			)
		}
		v13::ToEnvoy::ToEnvoySqliteCommitFinalizeResponse(v) => {
			v14::ToEnvoy::ToEnvoySqliteCommitFinalizeResponse(
				convert_to_envoy_sqlite_commit_finalize_response_v13_to_v14(v)?,
			)
		}
		v13::ToEnvoy::ToEnvoySqliteExecResponse(v) => v14::ToEnvoy::ToEnvoySqliteExecResponse(
			convert_to_envoy_sqlite_exec_response_v13_to_v14(v)?,
		),
		v13::ToEnvoy::ToEnvoySqliteExecuteResponse(v) => {
			v14::ToEnvoy::ToEnvoySqliteExecuteResponse(
				convert_to_envoy_sqlite_execute_response_v13_to_v14(v)?,
			)
		}
		v13::ToEnvoy::ToEnvoySqliteExecuteBatchResponse(v) => {
			v14::ToEnvoy::ToEnvoySqliteExecuteBatchResponse(
				convert_to_envoy_sqlite_execute_batch_response_v13_to_v14(v)?,
			)
		}
		v13::ToEnvoy::ToEnvoySqliteProveTail(v) => {
			v14::ToEnvoy::ToEnvoySqliteProveTail(convert_to_envoy_sqlite_prove_tail_v13_to_v14(v)?)
		}
		v13::ToEnvoy::ToEnvoyPreConnect(v) => {
			v14::ToEnvoy::ToEnvoyPreConnect(convert_to_envoy_pre_connect_v13_to_v14(v)?)
		}
		v13::ToEnvoy::ToEnvoyRouteBind(v) => {
			v14::ToEnvoy::ToEnvoyRouteBind(convert_to_envoy_route_bind_v13_to_v14(v)?)
		}
	})
}

pub fn convert_kv_metadata_v14_to_v13(x: v14::KvMetadata) -> Result<v13::KvMetadata> {
	Ok(v13::KvMetadata {
		version: x.version,
		update_ts: x.update_ts,
	})
}

pub fn convert_kv_list_range_query_v14_to_v13(
	x: v14::KvListRangeQuery,
) -> Result<v13::KvListRangeQuery> {
	Ok(v13::KvListRangeQuery {
		start: x.start,
		end: x.end,
		exclusive: x.exclusive,
	})
}

pub fn convert_kv_list_prefix_query_v14_to_v13(
	x: v14::KvListPrefixQuery,
) -> Result<v13::KvListPrefixQuery> {
	Ok(v13::KvListPrefixQuery { key: x.key })
}

pub fn convert_kv_list_query_v14_to_v13(x: v14::KvListQuery) -> Result<v13::KvListQuery> {
	Ok(match x {
		v14::KvListQuery::KvListAllQuery => v13::KvListQuery::KvListAllQuery,
		v14::KvListQuery::KvListRangeQuery(v) => {
			v13::KvListQuery::KvListRangeQuery(convert_kv_list_range_query_v14_to_v13(v)?)
		}
		v14::KvListQuery::KvListPrefixQuery(v) => {
			v13::KvListQuery::KvListPrefixQuery(convert_kv_list_prefix_query_v14_to_v13(v)?)
		}
	})
}

pub fn convert_kv_get_request_v14_to_v13(x: v14::KvGetRequest) -> Result<v13::KvGetRequest> {
	Ok(v13::KvGetRequest { keys: x.keys })
}

pub fn convert_kv_list_request_v14_to_v13(x: v14::KvListRequest) -> Result<v13::KvListRequest> {
	Ok(v13::KvListRequest {
		query: convert_kv_list_query_v14_to_v13(x.query)?,
		reverse: x.reverse,
		limit: x.limit,
	})
}

pub fn convert_kv_put_request_v14_to_v13(x: v14::KvPutRequest) -> Result<v13::KvPutRequest> {
	Ok(v13::KvPutRequest {
		keys: x.keys,
		values: x.values,
	})
}

pub fn convert_kv_delete_request_v14_to_v13(
	x: v14::KvDeleteRequest,
) -> Result<v13::KvDeleteRequest> {
	Ok(v13::KvDeleteRequest { keys: x.keys })
}

pub fn convert_kv_delete_range_request_v14_to_v13(
	x: v14::KvDeleteRangeRequest,
) -> Result<v13::KvDeleteRangeRequest> {
	Ok(v13::KvDeleteRangeRequest {
		start: x.start,
		end: x.end,
	})
}

pub fn convert_kv_error_response_v14_to_v13(
	x: v14::KvErrorResponse,
) -> Result<v13::KvErrorResponse> {
	Ok(v13::KvErrorResponse { message: x.message })
}

pub fn convert_kv_get_response_v14_to_v13(x: v14::KvGetResponse) -> Result<v13::KvGetResponse> {
	Ok(v13::KvGetResponse {
		keys: x.keys,
		values: x.values,
		metadata: x
			.metadata
			.into_iter()
			.map(|v| convert_kv_metadata_v14_to_v13(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_kv_list_response_v14_to_v13(x: v14::KvListResponse) -> Result<v13::KvListResponse> {
	Ok(v13::KvListResponse {
		keys: x.keys,
		values: x.values,
		metadata: x
			.metadata
			.into_iter()
			.map(|v| convert_kv_metadata_v14_to_v13(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_kv_request_data_v14_to_v13(x: v14::KvRequestData) -> Result<v13::KvRequestData> {
	Ok(match x {
		v14::KvRequestData::KvGetRequest(v) => {
			v13::KvRequestData::KvGetRequest(convert_kv_get_request_v14_to_v13(v)?)
		}
		v14::KvRequestData::KvListRequest(v) => {
			v13::KvRequestData::KvListRequest(convert_kv_list_request_v14_to_v13(v)?)
		}
		v14::KvRequestData::KvPutRequest(v) => {
			v13::KvRequestData::KvPutRequest(convert_kv_put_request_v14_to_v13(v)?)
		}
		v14::KvRequestData::KvDeleteRequest(v) => {
			v13::KvRequestData::KvDeleteRequest(convert_kv_delete_request_v14_to_v13(v)?)
		}
		v14::KvRequestData::KvDeleteRangeRequest(v) => {
			v13::KvRequestData::KvDeleteRangeRequest(convert_kv_delete_range_request_v14_to_v13(v)?)
		}
		v14::KvRequestData::KvDropRequest => v13::KvRequestData::KvDropRequest,
	})
}

pub fn convert_kv_response_data_v14_to_v13(x: v14::KvResponseData) -> Result<v13::KvResponseData> {
	Ok(match x {
		v14::KvResponseData::KvErrorResponse(v) => {
			v13::KvResponseData::KvErrorResponse(convert_kv_error_response_v14_to_v13(v)?)
		}
		v14::KvResponseData::KvGetResponse(v) => {
			v13::KvResponseData::KvGetResponse(convert_kv_get_response_v14_to_v13(v)?)
		}
		v14::KvResponseData::KvListResponse(v) => {
			v13::KvResponseData::KvListResponse(convert_kv_list_response_v14_to_v13(v)?)
		}
		v14::KvResponseData::KvPutResponse => v13::KvResponseData::KvPutResponse,
		v14::KvResponseData::KvDeleteResponse => v13::KvResponseData::KvDeleteResponse,
		v14::KvResponseData::KvDropResponse => v13::KvResponseData::KvDropResponse,
	})
}

pub fn convert_sqlite_dirty_page_v14_to_v13(
	x: v14::SqliteDirtyPage,
) -> Result<v13::SqliteDirtyPage> {
	Ok(v13::SqliteDirtyPage {
		pgno: x.pgno,
		bytes: x.bytes,
	})
}

pub fn convert_sqlite_fetched_page_v14_to_v13(
	x: v14::SqliteFetchedPage,
) -> Result<v13::SqliteFetchedPage> {
	Ok(v13::SqliteFetchedPage {
		pgno: x.pgno,
		bytes: x.bytes,
	})
}

pub fn convert_sqlite_get_pages_request_v14_to_v13(
	x: v14::SqliteGetPagesRequest,
) -> Result<v13::SqliteGetPagesRequest> {
	Ok(v13::SqliteGetPagesRequest {
		actor_id: x.actor_id,
		pgnos: x.pgnos,
		expected_generation: x.expected_generation,
		expected_head_txid: x.expected_head_txid,
	})
}

pub fn convert_sqlite_get_pages_ok_v14_to_v13(
	x: v14::SqliteGetPagesOk,
) -> Result<v13::SqliteGetPagesOk> {
	Ok(v13::SqliteGetPagesOk {
		pages: x
			.pages
			.into_iter()
			.map(|v| convert_sqlite_fetched_page_v14_to_v13(v))
			.collect::<Result<Vec<_>>>()?,
		head_txid: x.head_txid,
	})
}

pub fn convert_sqlite_error_response_v14_to_v13(
	x: v14::SqliteErrorResponse,
) -> Result<v13::SqliteErrorResponse> {
	Ok(v13::SqliteErrorResponse {
		group: x.group,
		code: x.code,
		message: x.message,
	})
}

pub fn convert_sqlite_get_pages_response_v14_to_v13(
	x: v14::SqliteGetPagesResponse,
) -> Result<v13::SqliteGetPagesResponse> {
	Ok(match x {
		v14::SqliteGetPagesResponse::SqliteGetPagesOk(v) => {
			v13::SqliteGetPagesResponse::SqliteGetPagesOk(convert_sqlite_get_pages_ok_v14_to_v13(
				v,
			)?)
		}
		v14::SqliteGetPagesResponse::SqliteErrorResponse(v) => {
			v13::SqliteGetPagesResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v14_to_v13(v)?,
			)
		}
	})
}

pub fn convert_sqlite_commit_request_v14_to_v13(
	x: v14::SqliteCommitRequest,
) -> Result<v13::SqliteCommitRequest> {
	Ok(v13::SqliteCommitRequest {
		actor_id: x.actor_id,
		dirty_pages: x
			.dirty_pages
			.into_iter()
			.map(|v| convert_sqlite_dirty_page_v14_to_v13(v))
			.collect::<Result<Vec<_>>>()?,
		db_size_pages: x.db_size_pages,
		now_ms: x.now_ms,
		expected_generation: x.expected_generation,
		expected_head_txid: x.expected_head_txid,
	})
}

pub fn convert_sqlite_commit_ok_v14_to_v13(x: v14::SqliteCommitOk) -> Result<v13::SqliteCommitOk> {
	Ok(v13::SqliteCommitOk {
		head_txid: x.head_txid,
	})
}

pub fn convert_sqlite_commit_response_v14_to_v13(
	x: v14::SqliteCommitResponse,
) -> Result<v13::SqliteCommitResponse> {
	Ok(match x {
		v14::SqliteCommitResponse::SqliteCommitOk(v) => {
			v13::SqliteCommitResponse::SqliteCommitOk(convert_sqlite_commit_ok_v14_to_v13(v)?)
		}
		v14::SqliteCommitResponse::SqliteErrorResponse(v) => {
			v13::SqliteCommitResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v14_to_v13(v)?,
			)
		}
	})
}

pub fn convert_sqlite_commit_stage_begin_request_v14_to_v13(
	x: v14::SqliteCommitStageBeginRequest,
) -> Result<v13::SqliteCommitStageBeginRequest> {
	Ok(v13::SqliteCommitStageBeginRequest {
		actor_id: x.actor_id,
		expected_generation: x.expected_generation,
		expected_head_txid: x.expected_head_txid,
	})
}

pub fn convert_sqlite_commit_stage_begin_ok_v14_to_v13(
	x: v14::SqliteCommitStageBeginOk,
) -> Result<v13::SqliteCommitStageBeginOk> {
	Ok(v13::SqliteCommitStageBeginOk { txid: x.txid })
}

pub fn convert_sqlite_commit_stage_begin_response_v14_to_v13(
	x: v14::SqliteCommitStageBeginResponse,
) -> Result<v13::SqliteCommitStageBeginResponse> {
	Ok(match x {
		v14::SqliteCommitStageBeginResponse::SqliteCommitStageBeginOk(v) => {
			v13::SqliteCommitStageBeginResponse::SqliteCommitStageBeginOk(
				convert_sqlite_commit_stage_begin_ok_v14_to_v13(v)?,
			)
		}
		v14::SqliteCommitStageBeginResponse::SqliteErrorResponse(v) => {
			v13::SqliteCommitStageBeginResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v14_to_v13(v)?,
			)
		}
	})
}

pub fn convert_sqlite_commit_stage_segment_request_v14_to_v13(
	x: v14::SqliteCommitStageSegmentRequest,
) -> Result<v13::SqliteCommitStageSegmentRequest> {
	Ok(v13::SqliteCommitStageSegmentRequest {
		actor_id: x.actor_id,
		expected_generation: x.expected_generation,
		txid: x.txid,
		first_pgno: x.first_pgno,
		dirty_pages: x
			.dirty_pages
			.into_iter()
			.map(|v| convert_sqlite_dirty_page_v14_to_v13(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_sqlite_commit_stage_segment_ok_v14_to_v13(
	x: v14::SqliteCommitStageSegmentOk,
) -> Result<v13::SqliteCommitStageSegmentOk> {
	Ok(v13::SqliteCommitStageSegmentOk {
		staged_bytes: x.staged_bytes,
	})
}

pub fn convert_sqlite_commit_stage_segment_response_v14_to_v13(
	x: v14::SqliteCommitStageSegmentResponse,
) -> Result<v13::SqliteCommitStageSegmentResponse> {
	Ok(match x {
		v14::SqliteCommitStageSegmentResponse::SqliteCommitStageSegmentOk(v) => {
			v13::SqliteCommitStageSegmentResponse::SqliteCommitStageSegmentOk(
				convert_sqlite_commit_stage_segment_ok_v14_to_v13(v)?,
			)
		}
		v14::SqliteCommitStageSegmentResponse::SqliteErrorResponse(v) => {
			v13::SqliteCommitStageSegmentResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v14_to_v13(v)?,
			)
		}
	})
}

pub fn convert_sqlite_commit_finalize_request_v14_to_v13(
	x: v14::SqliteCommitFinalizeRequest,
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

pub fn convert_sqlite_commit_finalize_ok_v14_to_v13(
	x: v14::SqliteCommitFinalizeOk,
) -> Result<v13::SqliteCommitFinalizeOk> {
	Ok(v13::SqliteCommitFinalizeOk {
		head_txid: x.head_txid,
	})
}

pub fn convert_sqlite_commit_finalize_response_v14_to_v13(
	x: v14::SqliteCommitFinalizeResponse,
) -> Result<v13::SqliteCommitFinalizeResponse> {
	Ok(match x {
		v14::SqliteCommitFinalizeResponse::SqliteCommitFinalizeOk(v) => {
			v13::SqliteCommitFinalizeResponse::SqliteCommitFinalizeOk(
				convert_sqlite_commit_finalize_ok_v14_to_v13(v)?,
			)
		}
		v14::SqliteCommitFinalizeResponse::SqliteErrorResponse(v) => {
			v13::SqliteCommitFinalizeResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v14_to_v13(v)?,
			)
		}
	})
}

pub fn convert_sqlite_value_integer_v14_to_v13(
	x: v14::SqliteValueInteger,
) -> Result<v13::SqliteValueInteger> {
	Ok(v13::SqliteValueInteger { value: x.value })
}

pub fn convert_sqlite_value_float_v14_to_v13(
	x: v14::SqliteValueFloat,
) -> Result<v13::SqliteValueFloat> {
	Ok(v13::SqliteValueFloat { value: x.value })
}

pub fn convert_sqlite_value_text_v14_to_v13(
	x: v14::SqliteValueText,
) -> Result<v13::SqliteValueText> {
	Ok(v13::SqliteValueText { value: x.value })
}

pub fn convert_sqlite_value_blob_v14_to_v13(
	x: v14::SqliteValueBlob,
) -> Result<v13::SqliteValueBlob> {
	Ok(v13::SqliteValueBlob { value: x.value })
}

pub fn convert_sqlite_bind_param_v14_to_v13(
	x: v14::SqliteBindParam,
) -> Result<v13::SqliteBindParam> {
	Ok(match x {
		v14::SqliteBindParam::SqliteValueNull => v13::SqliteBindParam::SqliteValueNull,
		v14::SqliteBindParam::SqliteValueInteger(v) => {
			v13::SqliteBindParam::SqliteValueInteger(convert_sqlite_value_integer_v14_to_v13(v)?)
		}
		v14::SqliteBindParam::SqliteValueFloat(v) => {
			v13::SqliteBindParam::SqliteValueFloat(convert_sqlite_value_float_v14_to_v13(v)?)
		}
		v14::SqliteBindParam::SqliteValueText(v) => {
			v13::SqliteBindParam::SqliteValueText(convert_sqlite_value_text_v14_to_v13(v)?)
		}
		v14::SqliteBindParam::SqliteValueBlob(v) => {
			v13::SqliteBindParam::SqliteValueBlob(convert_sqlite_value_blob_v14_to_v13(v)?)
		}
	})
}

pub fn convert_sqlite_column_value_v14_to_v13(
	x: v14::SqliteColumnValue,
) -> Result<v13::SqliteColumnValue> {
	Ok(match x {
		v14::SqliteColumnValue::SqliteValueNull => v13::SqliteColumnValue::SqliteValueNull,
		v14::SqliteColumnValue::SqliteValueInteger(v) => {
			v13::SqliteColumnValue::SqliteValueInteger(convert_sqlite_value_integer_v14_to_v13(v)?)
		}
		v14::SqliteColumnValue::SqliteValueFloat(v) => {
			v13::SqliteColumnValue::SqliteValueFloat(convert_sqlite_value_float_v14_to_v13(v)?)
		}
		v14::SqliteColumnValue::SqliteValueText(v) => {
			v13::SqliteColumnValue::SqliteValueText(convert_sqlite_value_text_v14_to_v13(v)?)
		}
		v14::SqliteColumnValue::SqliteValueBlob(v) => {
			v13::SqliteColumnValue::SqliteValueBlob(convert_sqlite_value_blob_v14_to_v13(v)?)
		}
	})
}

pub fn convert_sqlite_query_result_v14_to_v13(
	x: v14::SqliteQueryResult,
) -> Result<v13::SqliteQueryResult> {
	Ok(v13::SqliteQueryResult {
		columns: x.columns,
		rows: x
			.rows
			.into_iter()
			.map(|v| {
				v.into_iter()
					.map(|v| convert_sqlite_column_value_v14_to_v13(v))
					.collect::<Result<Vec<_>>>()
			})
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_sqlite_execute_result_v14_to_v13(
	x: v14::SqliteExecuteResult,
) -> Result<v13::SqliteExecuteResult> {
	Ok(v13::SqliteExecuteResult {
		columns: x.columns,
		rows: x
			.rows
			.into_iter()
			.map(|v| {
				v.into_iter()
					.map(|v| convert_sqlite_column_value_v14_to_v13(v))
					.collect::<Result<Vec<_>>>()
			})
			.collect::<Result<Vec<_>>>()?,
		changes: x.changes,
		last_insert_row_id: x.last_insert_row_id,
	})
}

pub fn convert_sqlite_exec_request_v14_to_v13(
	x: v14::SqliteExecRequest,
) -> Result<v13::SqliteExecRequest> {
	Ok(v13::SqliteExecRequest {
		namespace_id: x.namespace_id,
		actor_id: x.actor_id,
		generation: x.generation,
		sql: x.sql,
	})
}

pub fn convert_sqlite_execute_request_v14_to_v13(
	x: v14::SqliteExecuteRequest,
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
					.map(|v| convert_sqlite_bind_param_v14_to_v13(v))
					.collect::<Result<Vec<_>>>()
			})
			.transpose()?,
	})
}

pub fn convert_sqlite_batch_statement_v14_to_v13(
	x: v14::SqliteBatchStatement,
) -> Result<v13::SqliteBatchStatement> {
	Ok(v13::SqliteBatchStatement {
		sql: x.sql,
		params: x
			.params
			.map(|v| {
				v.into_iter()
					.map(|v| convert_sqlite_bind_param_v14_to_v13(v))
					.collect::<Result<Vec<_>>>()
			})
			.transpose()?,
	})
}

pub fn convert_sqlite_execute_batch_request_v14_to_v13(
	x: v14::SqliteExecuteBatchRequest,
) -> Result<v13::SqliteExecuteBatchRequest> {
	Ok(v13::SqliteExecuteBatchRequest {
		namespace_id: x.namespace_id,
		actor_id: x.actor_id,
		generation: x.generation,
		statements: x
			.statements
			.into_iter()
			.map(|v| convert_sqlite_batch_statement_v14_to_v13(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_sqlite_exec_ok_v14_to_v13(x: v14::SqliteExecOk) -> Result<v13::SqliteExecOk> {
	Ok(v13::SqliteExecOk {
		result: convert_sqlite_query_result_v14_to_v13(x.result)?,
	})
}

pub fn convert_sqlite_execute_ok_v14_to_v13(
	x: v14::SqliteExecuteOk,
) -> Result<v13::SqliteExecuteOk> {
	Ok(v13::SqliteExecuteOk {
		result: convert_sqlite_execute_result_v14_to_v13(x.result)?,
	})
}

pub fn convert_sqlite_execute_batch_ok_v14_to_v13(
	x: v14::SqliteExecuteBatchOk,
) -> Result<v13::SqliteExecuteBatchOk> {
	Ok(v13::SqliteExecuteBatchOk {
		results: x
			.results
			.into_iter()
			.map(|v| convert_sqlite_execute_result_v14_to_v13(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_sqlite_exec_response_v14_to_v13(
	x: v14::SqliteExecResponse,
) -> Result<v13::SqliteExecResponse> {
	Ok(match x {
		v14::SqliteExecResponse::SqliteExecOk(v) => {
			v13::SqliteExecResponse::SqliteExecOk(convert_sqlite_exec_ok_v14_to_v13(v)?)
		}
		v14::SqliteExecResponse::SqliteErrorResponse(v) => {
			v13::SqliteExecResponse::SqliteErrorResponse(convert_sqlite_error_response_v14_to_v13(
				v,
			)?)
		}
	})
}

pub fn convert_sqlite_execute_response_v14_to_v13(
	x: v14::SqliteExecuteResponse,
) -> Result<v13::SqliteExecuteResponse> {
	Ok(match x {
		v14::SqliteExecuteResponse::SqliteExecuteOk(v) => {
			v13::SqliteExecuteResponse::SqliteExecuteOk(convert_sqlite_execute_ok_v14_to_v13(v)?)
		}
		v14::SqliteExecuteResponse::SqliteErrorResponse(v) => {
			v13::SqliteExecuteResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v14_to_v13(v)?,
			)
		}
	})
}

pub fn convert_sqlite_execute_batch_response_v14_to_v13(
	x: v14::SqliteExecuteBatchResponse,
) -> Result<v13::SqliteExecuteBatchResponse> {
	Ok(match x {
		v14::SqliteExecuteBatchResponse::SqliteExecuteBatchOk(v) => {
			v13::SqliteExecuteBatchResponse::SqliteExecuteBatchOk(
				convert_sqlite_execute_batch_ok_v14_to_v13(v)?,
			)
		}
		v14::SqliteExecuteBatchResponse::SqliteErrorResponse(v) => {
			v13::SqliteExecuteBatchResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v14_to_v13(v)?,
			)
		}
	})
}

pub fn convert_stop_code_v14_to_v13(x: v14::StopCode) -> Result<v13::StopCode> {
	Ok(match x {
		v14::StopCode::Ok => v13::StopCode::Ok,
		v14::StopCode::Error => v13::StopCode::Error,
	})
}

pub fn convert_actor_name_v14_to_v13(x: v14::ActorName) -> Result<v13::ActorName> {
	Ok(v13::ActorName {
		metadata: x.metadata,
	})
}

pub fn convert_actor_config_v14_to_v13(x: v14::ActorConfig) -> Result<v13::ActorConfig> {
	Ok(v13::ActorConfig {
		name: x.name,
		key: x.key,
		create_ts: x.create_ts,
		input: x.input,
	})
}

pub fn convert_actor_checkpoint_v14_to_v13(
	x: v14::ActorCheckpoint,
) -> Result<v13::ActorCheckpoint> {
	Ok(v13::ActorCheckpoint {
		actor_id: x.actor_id,
		generation: x.generation,
		index: x.index,
	})
}

pub fn convert_actor_intent_v14_to_v13(x: v14::ActorIntent) -> Result<v13::ActorIntent> {
	Ok(match x {
		v14::ActorIntent::ActorIntentSleep => v13::ActorIntent::ActorIntentSleep,
		v14::ActorIntent::ActorIntentStop => v13::ActorIntent::ActorIntentStop,
	})
}

pub fn convert_actor_state_stopped_v14_to_v13(
	x: v14::ActorStateStopped,
) -> Result<v13::ActorStateStopped> {
	Ok(v13::ActorStateStopped {
		code: convert_stop_code_v14_to_v13(x.code)?,
		message: x.message,
	})
}

pub fn convert_actor_state_v14_to_v13(x: v14::ActorState) -> Result<v13::ActorState> {
	Ok(match x {
		v14::ActorState::ActorStateRunning => v13::ActorState::ActorStateRunning,
		v14::ActorState::ActorStateStopped(v) => {
			v13::ActorState::ActorStateStopped(convert_actor_state_stopped_v14_to_v13(v)?)
		}
	})
}

pub fn convert_event_actor_intent_v14_to_v13(
	x: v14::EventActorIntent,
) -> Result<v13::EventActorIntent> {
	Ok(v13::EventActorIntent {
		intent: convert_actor_intent_v14_to_v13(x.intent)?,
	})
}

pub fn convert_event_actor_state_update_v14_to_v13(
	x: v14::EventActorStateUpdate,
) -> Result<v13::EventActorStateUpdate> {
	Ok(v13::EventActorStateUpdate {
		state: convert_actor_state_v14_to_v13(x.state)?,
	})
}

pub fn convert_event_actor_set_alarm_v14_to_v13(
	x: v14::EventActorSetAlarm,
) -> Result<v13::EventActorSetAlarm> {
	Ok(v13::EventActorSetAlarm {
		alarm_ts: x.alarm_ts,
	})
}

pub fn convert_event_actor_ack_alarm_v14_to_v13(
	x: v14::EventActorAckAlarm,
) -> Result<v13::EventActorAckAlarm> {
	Ok(v13::EventActorAckAlarm {
		through_ts: x.through_ts,
	})
}

pub fn convert_event_v14_to_v13(x: v14::Event) -> Result<v13::Event> {
	Ok(match x {
		v14::Event::EventActorIntent(v) => {
			v13::Event::EventActorIntent(convert_event_actor_intent_v14_to_v13(v)?)
		}
		v14::Event::EventActorStateUpdate(v) => {
			v13::Event::EventActorStateUpdate(convert_event_actor_state_update_v14_to_v13(v)?)
		}
		v14::Event::EventActorSetAlarm(v) => {
			v13::Event::EventActorSetAlarm(convert_event_actor_set_alarm_v14_to_v13(v)?)
		}
		v14::Event::EventActorAckAlarm(v) => {
			v13::Event::EventActorAckAlarm(convert_event_actor_ack_alarm_v14_to_v13(v)?)
		}
		v14::Event::EventActorAlarmProgress => v13::Event::EventActorAlarmProgress,
	})
}

pub fn convert_event_wrapper_v14_to_v13(x: v14::EventWrapper) -> Result<v13::EventWrapper> {
	Ok(v13::EventWrapper {
		checkpoint: convert_actor_checkpoint_v14_to_v13(x.checkpoint)?,
		inner: convert_event_v14_to_v13(x.inner)?,
	})
}

pub fn convert_preloaded_kv_entry_v14_to_v13(
	x: v14::PreloadedKvEntry,
) -> Result<v13::PreloadedKvEntry> {
	Ok(v13::PreloadedKvEntry {
		key: x.key,
		value: x.value,
		metadata: convert_kv_metadata_v14_to_v13(x.metadata)?,
	})
}

pub fn convert_preloaded_kv_v14_to_v13(x: v14::PreloadedKv) -> Result<v13::PreloadedKv> {
	Ok(v13::PreloadedKv {
		entries: x
			.entries
			.into_iter()
			.map(|v| convert_preloaded_kv_entry_v14_to_v13(v))
			.collect::<Result<Vec<_>>>()?,
		requested_get_keys: x.requested_get_keys,
		requested_prefixes: x.requested_prefixes,
	})
}

pub fn convert_hibernating_request_v14_to_v13(
	x: v14::HibernatingRequest,
) -> Result<v13::HibernatingRequest> {
	Ok(v13::HibernatingRequest {
		gateway_id: x.gateway_id,
		request_id: x.request_id,
	})
}

pub fn convert_actor_fork_link_v14_to_v13(x: v14::ActorForkLink) -> Result<v13::ActorForkLink> {
	Ok(v13::ActorForkLink {
		actor_id: x.actor_id,
		key: x.key,
		forked_at: x.forked_at,
	})
}

pub fn convert_actor_fork_v14_to_v13(x: v14::ActorFork) -> Result<v13::ActorFork> {
	Ok(v13::ActorFork {
		fork_id: x.fork_id,
		actor_id: x.actor_id,
		key: x.key,
		forked_at: x.forked_at,
		chain: x
			.chain
			.into_iter()
			.map(|v| convert_actor_fork_link_v14_to_v13(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_command_start_actor_v14_to_v13(
	x: v14::CommandStartActor,
) -> Result<v13::CommandStartActor> {
	Ok(v13::CommandStartActor {
		config: convert_actor_config_v14_to_v13(x.config)?,
		hibernating_requests: x
			.hibernating_requests
			.into_iter()
			.map(|v| convert_hibernating_request_v14_to_v13(v))
			.collect::<Result<Vec<_>>>()?,
		preloaded_kv: x
			.preloaded_kv
			.map(|v| convert_preloaded_kv_v14_to_v13(v))
			.transpose()?,
		fork: x
			.fork
			.map(|v| convert_actor_fork_v14_to_v13(v))
			.transpose()?,
	})
}

pub fn convert_stop_actor_reason_v14_to_v13(
	x: v14::StopActorReason,
) -> Result<v13::StopActorReason> {
	Ok(match x {
		v14::StopActorReason::SleepIntent => v13::StopActorReason::SleepIntent,
		v14::StopActorReason::StopIntent => v13::StopActorReason::StopIntent,
		v14::StopActorReason::Destroy => v13::StopActorReason::Destroy,
		v14::StopActorReason::GoingAway => v13::StopActorReason::GoingAway,
		v14::StopActorReason::Lost => v13::StopActorReason::Lost,
	})
}

pub fn convert_command_stop_actor_v14_to_v13(
	x: v14::CommandStopActor,
) -> Result<v13::CommandStopActor> {
	Ok(v13::CommandStopActor {
		reason: convert_stop_actor_reason_v14_to_v13(x.reason)?,
	})
}

pub fn convert_command_v14_to_v13(x: v14::Command) -> Result<v13::Command> {
	Ok(match x {
		v14::Command::CommandStartActor(v) => {
			v13::Command::CommandStartActor(convert_command_start_actor_v14_to_v13(v)?)
		}
		v14::Command::CommandStopActor(v) => {
			v13::Command::CommandStopActor(convert_command_stop_actor_v14_to_v13(v)?)
		}
	})
}

pub fn convert_command_wrapper_v14_to_v13(x: v14::CommandWrapper) -> Result<v13::CommandWrapper> {
	Ok(v13::CommandWrapper {
		checkpoint: convert_actor_checkpoint_v14_to_v13(x.checkpoint)?,
		inner: convert_command_v14_to_v13(x.inner)?,
		group: x.group,
	})
}

pub fn convert_message_id_v14_to_v13(x: v14::MessageId) -> Result<v13::MessageId> {
	Ok(v13::MessageId {
		gateway_id: x.gateway_id,
		request_id: x.request_id,
		message_index: x.message_index,
	})
}

pub fn convert_to_envoy_request_start_v14_to_v13(
	x: v14::ToEnvoyRequestStart,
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

pub fn convert_to_envoy_request_chunk_v14_to_v13(
	x: v14::ToEnvoyRequestChunk,
) -> Result<v13::ToEnvoyRequestChunk> {
	Ok(v13::ToEnvoyRequestChunk {
		body: x.body,
		finish: x.finish,
	})
}

pub fn convert_to_rivet_request_body_window_update_v14_to_v13(
	x: v14::ToRivetRequestBodyWindowUpdate,
) -> Result<v13::ToRivetRequestBodyWindowUpdate> {
	Ok(v13::ToRivetRequestBodyWindowUpdate {
		consumed_bytes: x.consumed_bytes,
	})
}

pub fn convert_http_stream_abort_reason_kind_v14_to_v13(
	x: v14::HttpStreamAbortReasonKind,
) -> Result<v13::HttpStreamAbortReasonKind> {
	Ok(match x {
		v14::HttpStreamAbortReasonKind::Unknown => v13::HttpStreamAbortReasonKind::Unknown,
		v14::HttpStreamAbortReasonKind::Cancelled => v13::HttpStreamAbortReasonKind::Cancelled,
		v14::HttpStreamAbortReasonKind::HandlerError => {
			v13::HttpStreamAbortReasonKind::HandlerError
		}
		v14::HttpStreamAbortReasonKind::InternalError => {
			v13::HttpStreamAbortReasonKind::InternalError
		}
	})
}

pub fn convert_http_stream_abort_reason_v14_to_v13(
	x: v14::HttpStreamAbortReason,
) -> Result<v13::HttpStreamAbortReason> {
	Ok(v13::HttpStreamAbortReason {
		kind: convert_http_stream_abort_reason_kind_v14_to_v13(x.kind)?,
		detail: x.detail,
	})
}

pub fn convert_to_envoy_request_abort_v14_to_v13(
	x: v14::ToEnvoyRequestAbort,
) -> Result<v13::ToEnvoyRequestAbort> {
	Ok(v13::ToEnvoyRequestAbort {
		actor_id: x.actor_id,
		actor_generation: x.actor_generation,
		reason: convert_http_stream_abort_reason_v14_to_v13(x.reason)?,
	})
}

pub fn convert_admission_refusal_v14_to_v13(
	x: v14::AdmissionRefusal,
) -> Result<v13::AdmissionRefusal> {
	Ok(match x {
		v14::AdmissionRefusal::ActorNotFound => v13::AdmissionRefusal::ActorNotFound,
		v14::AdmissionRefusal::ActorGenerationMismatch => {
			v13::AdmissionRefusal::ActorGenerationMismatch
		}
	})
}

pub fn convert_to_rivet_response_start_v14_to_v13(
	x: v14::ToRivetResponseStart,
) -> Result<v13::ToRivetResponseStart> {
	Ok(v13::ToRivetResponseStart {
		status: x.status,
		headers: x.headers,
		body: x.body,
		stream: x.stream,
		refusal: x
			.refusal
			.map(|v| convert_admission_refusal_v14_to_v13(v))
			.transpose()?,
	})
}

pub fn convert_to_rivet_response_chunk_v14_to_v13(
	x: v14::ToRivetResponseChunk,
) -> Result<v13::ToRivetResponseChunk> {
	Ok(v13::ToRivetResponseChunk {
		body: x.body,
		finish: x.finish,
	})
}

pub fn convert_to_envoy_response_body_window_update_v14_to_v13(
	x: v14::ToEnvoyResponseBodyWindowUpdate,
) -> Result<v13::ToEnvoyResponseBodyWindowUpdate> {
	Ok(v13::ToEnvoyResponseBodyWindowUpdate {
		consumed_bytes: x.consumed_bytes,
	})
}

pub fn convert_to_rivet_response_abort_v14_to_v13(
	x: v14::ToRivetResponseAbort,
) -> Result<v13::ToRivetResponseAbort> {
	Ok(v13::ToRivetResponseAbort {
		reason: convert_http_stream_abort_reason_v14_to_v13(x.reason)?,
	})
}

pub fn convert_to_envoy_web_socket_open_v14_to_v13(
	x: v14::ToEnvoyWebSocketOpen,
) -> Result<v13::ToEnvoyWebSocketOpen> {
	Ok(v13::ToEnvoyWebSocketOpen {
		actor_id: x.actor_id,
		actor_generation: x.actor_generation,
		path: x.path,
		headers: x.headers,
		group: x.group,
	})
}

pub fn convert_to_envoy_web_socket_message_v14_to_v13(
	x: v14::ToEnvoyWebSocketMessage,
) -> Result<v13::ToEnvoyWebSocketMessage> {
	Ok(v13::ToEnvoyWebSocketMessage {
		data: x.data,
		binary: x.binary,
	})
}

pub fn convert_to_envoy_web_socket_close_v14_to_v13(
	x: v14::ToEnvoyWebSocketClose,
) -> Result<v13::ToEnvoyWebSocketClose> {
	Ok(v13::ToEnvoyWebSocketClose {
		code: x.code,
		reason: x.reason,
	})
}

pub fn convert_to_rivet_web_socket_open_v14_to_v13(
	x: v14::ToRivetWebSocketOpen,
) -> Result<v13::ToRivetWebSocketOpen> {
	Ok(v13::ToRivetWebSocketOpen {
		can_hibernate: x.can_hibernate,
	})
}

pub fn convert_to_rivet_web_socket_message_v14_to_v13(
	x: v14::ToRivetWebSocketMessage,
) -> Result<v13::ToRivetWebSocketMessage> {
	Ok(v13::ToRivetWebSocketMessage {
		data: x.data,
		binary: x.binary,
	})
}

pub fn convert_to_rivet_web_socket_message_ack_v14_to_v13(
	x: v14::ToRivetWebSocketMessageAck,
) -> Result<v13::ToRivetWebSocketMessageAck> {
	Ok(v13::ToRivetWebSocketMessageAck { index: x.index })
}

pub fn convert_to_rivet_web_socket_close_v14_to_v13(
	x: v14::ToRivetWebSocketClose,
) -> Result<v13::ToRivetWebSocketClose> {
	Ok(v13::ToRivetWebSocketClose {
		code: x.code,
		reason: x.reason,
		hibernate: x.hibernate,
		refusal: x
			.refusal
			.map(|v| convert_admission_refusal_v14_to_v13(v))
			.transpose()?,
	})
}

pub fn convert_to_rivet_tunnel_message_kind_v14_to_v13(
	x: v14::ToRivetTunnelMessageKind,
) -> Result<v13::ToRivetTunnelMessageKind> {
	Ok(match x {
		v14::ToRivetTunnelMessageKind::ToRivetResponseStart(v) => {
			v13::ToRivetTunnelMessageKind::ToRivetResponseStart(
				convert_to_rivet_response_start_v14_to_v13(v)?,
			)
		}
		v14::ToRivetTunnelMessageKind::ToRivetResponseChunk(v) => {
			v13::ToRivetTunnelMessageKind::ToRivetResponseChunk(
				convert_to_rivet_response_chunk_v14_to_v13(v)?,
			)
		}
		v14::ToRivetTunnelMessageKind::ToRivetResponseAbort(v) => {
			v13::ToRivetTunnelMessageKind::ToRivetResponseAbort(
				convert_to_rivet_response_abort_v14_to_v13(v)?,
			)
		}
		v14::ToRivetTunnelMessageKind::ToRivetRequestBodyWindowUpdate(v) => {
			v13::ToRivetTunnelMessageKind::ToRivetRequestBodyWindowUpdate(
				convert_to_rivet_request_body_window_update_v14_to_v13(v)?,
			)
		}
		v14::ToRivetTunnelMessageKind::ToRivetRequestBodyCancel => {
			v13::ToRivetTunnelMessageKind::ToRivetRequestBodyCancel
		}
		v14::ToRivetTunnelMessageKind::ToRivetWebSocketOpen(v) => {
			v13::ToRivetTunnelMessageKind::ToRivetWebSocketOpen(
				convert_to_rivet_web_socket_open_v14_to_v13(v)?,
			)
		}
		v14::ToRivetTunnelMessageKind::ToRivetWebSocketMessage(v) => {
			v13::ToRivetTunnelMessageKind::ToRivetWebSocketMessage(
				convert_to_rivet_web_socket_message_v14_to_v13(v)?,
			)
		}
		v14::ToRivetTunnelMessageKind::ToRivetWebSocketMessageAck(v) => {
			v13::ToRivetTunnelMessageKind::ToRivetWebSocketMessageAck(
				convert_to_rivet_web_socket_message_ack_v14_to_v13(v)?,
			)
		}
		v14::ToRivetTunnelMessageKind::ToRivetWebSocketClose(v) => {
			v13::ToRivetTunnelMessageKind::ToRivetWebSocketClose(
				convert_to_rivet_web_socket_close_v14_to_v13(v)?,
			)
		}
	})
}

pub fn convert_to_rivet_tunnel_message_v14_to_v13(
	x: v14::ToRivetTunnelMessage,
) -> Result<v13::ToRivetTunnelMessage> {
	Ok(v13::ToRivetTunnelMessage {
		message_id: convert_message_id_v14_to_v13(x.message_id)?,
		message_kind: convert_to_rivet_tunnel_message_kind_v14_to_v13(x.message_kind)?,
	})
}

pub fn convert_to_envoy_tunnel_message_kind_v14_to_v13(
	x: v14::ToEnvoyTunnelMessageKind,
) -> Result<v13::ToEnvoyTunnelMessageKind> {
	Ok(match x {
		v14::ToEnvoyTunnelMessageKind::ToEnvoyRequestStart(v) => {
			v13::ToEnvoyTunnelMessageKind::ToEnvoyRequestStart(
				convert_to_envoy_request_start_v14_to_v13(v)?,
			)
		}
		v14::ToEnvoyTunnelMessageKind::ToEnvoyRequestChunk(v) => {
			v13::ToEnvoyTunnelMessageKind::ToEnvoyRequestChunk(
				convert_to_envoy_request_chunk_v14_to_v13(v)?,
			)
		}
		v14::ToEnvoyTunnelMessageKind::ToEnvoyRequestAbort(v) => {
			v13::ToEnvoyTunnelMessageKind::ToEnvoyRequestAbort(
				convert_to_envoy_request_abort_v14_to_v13(v)?,
			)
		}
		v14::ToEnvoyTunnelMessageKind::ToEnvoyRequestBodyCancel => {
			v13::ToEnvoyTunnelMessageKind::ToEnvoyRequestBodyCancel
		}
		v14::ToEnvoyTunnelMessageKind::ToEnvoyResponseBodyWindowUpdate(v) => {
			v13::ToEnvoyTunnelMessageKind::ToEnvoyResponseBodyWindowUpdate(
				convert_to_envoy_response_body_window_update_v14_to_v13(v)?,
			)
		}
		v14::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketOpen(v) => {
			v13::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketOpen(
				convert_to_envoy_web_socket_open_v14_to_v13(v)?,
			)
		}
		v14::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketMessage(v) => {
			v13::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketMessage(
				convert_to_envoy_web_socket_message_v14_to_v13(v)?,
			)
		}
		v14::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketClose(v) => {
			v13::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketClose(
				convert_to_envoy_web_socket_close_v14_to_v13(v)?,
			)
		}
	})
}

pub fn convert_to_envoy_tunnel_message_v14_to_v13(
	x: v14::ToEnvoyTunnelMessage,
) -> Result<v13::ToEnvoyTunnelMessage> {
	Ok(v13::ToEnvoyTunnelMessage {
		message_id: convert_message_id_v14_to_v13(x.message_id)?,
		message_kind: convert_to_envoy_tunnel_message_kind_v14_to_v13(x.message_kind)?,
	})
}

pub fn convert_to_envoy_ping_v14_to_v13(x: v14::ToEnvoyPing) -> Result<v13::ToEnvoyPing> {
	Ok(v13::ToEnvoyPing { ts: x.ts })
}

pub fn convert_to_rivet_metadata_v14_to_v13(
	x: v14::ToRivetMetadata,
) -> Result<v13::ToRivetMetadata> {
	Ok(v13::ToRivetMetadata {
		prepopulate_actor_names: x
			.prepopulate_actor_names
			.map(|v| {
				v.into_iter()
					.map(|(k, v)| -> Result<_> { Ok((k, convert_actor_name_v14_to_v13(v)?)) })
					.collect::<Result<_>>()
			})
			.transpose()?,
		metadata: x.metadata,
		actor_count: x.actor_count,
	})
}

pub fn convert_to_rivet_events_v14_to_v13(x: v14::ToRivetEvents) -> Result<v13::ToRivetEvents> {
	Ok(x.into_iter()
		.map(|v| convert_event_wrapper_v14_to_v13(v))
		.collect::<Result<Vec<_>>>()?)
}

pub fn convert_to_rivet_ack_commands_v14_to_v13(
	x: v14::ToRivetAckCommands,
) -> Result<v13::ToRivetAckCommands> {
	Ok(v13::ToRivetAckCommands {
		last_command_checkpoints: x
			.last_command_checkpoints
			.into_iter()
			.map(|v| convert_actor_checkpoint_v14_to_v13(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_to_rivet_pong_v14_to_v13(x: v14::ToRivetPong) -> Result<v13::ToRivetPong> {
	Ok(v13::ToRivetPong {
		ts: x.ts,
		actor_count: x.actor_count,
	})
}

pub fn convert_to_rivet_kv_request_v14_to_v13(
	x: v14::ToRivetKvRequest,
) -> Result<v13::ToRivetKvRequest> {
	Ok(v13::ToRivetKvRequest {
		actor_id: x.actor_id,
		request_id: x.request_id,
		data: convert_kv_request_data_v14_to_v13(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_get_pages_request_v14_to_v13(
	x: v14::ToRivetSqliteGetPagesRequest,
) -> Result<v13::ToRivetSqliteGetPagesRequest> {
	Ok(v13::ToRivetSqliteGetPagesRequest {
		request_id: x.request_id,
		data: convert_sqlite_get_pages_request_v14_to_v13(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_commit_request_v14_to_v13(
	x: v14::ToRivetSqliteCommitRequest,
) -> Result<v13::ToRivetSqliteCommitRequest> {
	Ok(v13::ToRivetSqliteCommitRequest {
		request_id: x.request_id,
		data: convert_sqlite_commit_request_v14_to_v13(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_commit_stage_begin_request_v14_to_v13(
	x: v14::ToRivetSqliteCommitStageBeginRequest,
) -> Result<v13::ToRivetSqliteCommitStageBeginRequest> {
	Ok(v13::ToRivetSqliteCommitStageBeginRequest {
		request_id: x.request_id,
		data: convert_sqlite_commit_stage_begin_request_v14_to_v13(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_commit_stage_segment_request_v14_to_v13(
	x: v14::ToRivetSqliteCommitStageSegmentRequest,
) -> Result<v13::ToRivetSqliteCommitStageSegmentRequest> {
	Ok(v13::ToRivetSqliteCommitStageSegmentRequest {
		request_id: x.request_id,
		data: convert_sqlite_commit_stage_segment_request_v14_to_v13(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_commit_finalize_request_v14_to_v13(
	x: v14::ToRivetSqliteCommitFinalizeRequest,
) -> Result<v13::ToRivetSqliteCommitFinalizeRequest> {
	Ok(v13::ToRivetSqliteCommitFinalizeRequest {
		request_id: x.request_id,
		data: convert_sqlite_commit_finalize_request_v14_to_v13(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_exec_request_v14_to_v13(
	x: v14::ToRivetSqliteExecRequest,
) -> Result<v13::ToRivetSqliteExecRequest> {
	Ok(v13::ToRivetSqliteExecRequest {
		request_id: x.request_id,
		data: convert_sqlite_exec_request_v14_to_v13(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_execute_request_v14_to_v13(
	x: v14::ToRivetSqliteExecuteRequest,
) -> Result<v13::ToRivetSqliteExecuteRequest> {
	Ok(v13::ToRivetSqliteExecuteRequest {
		request_id: x.request_id,
		data: convert_sqlite_execute_request_v14_to_v13(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_execute_batch_request_v14_to_v13(
	x: v14::ToRivetSqliteExecuteBatchRequest,
) -> Result<v13::ToRivetSqliteExecuteBatchRequest> {
	Ok(v13::ToRivetSqliteExecuteBatchRequest {
		request_id: x.request_id,
		data: convert_sqlite_execute_batch_request_v14_to_v13(x.data)?,
	})
}

pub fn convert_to_rivet_v14_to_v13(x: v14::ToRivet) -> Result<v13::ToRivet> {
	Ok(match x {
		v14::ToRivet::ToRivetMetadata(v) => {
			v13::ToRivet::ToRivetMetadata(convert_to_rivet_metadata_v14_to_v13(v)?)
		}
		v14::ToRivet::ToRivetEvents(v) => {
			v13::ToRivet::ToRivetEvents(convert_to_rivet_events_v14_to_v13(v)?)
		}
		v14::ToRivet::ToRivetAckCommands(v) => {
			v13::ToRivet::ToRivetAckCommands(convert_to_rivet_ack_commands_v14_to_v13(v)?)
		}
		v14::ToRivet::ToRivetStopping => v13::ToRivet::ToRivetStopping,
		v14::ToRivet::ToRivetPong(v) => {
			v13::ToRivet::ToRivetPong(convert_to_rivet_pong_v14_to_v13(v)?)
		}
		v14::ToRivet::ToRivetKvRequest(v) => {
			v13::ToRivet::ToRivetKvRequest(convert_to_rivet_kv_request_v14_to_v13(v)?)
		}
		v14::ToRivet::ToRivetTunnelMessage(v) => {
			v13::ToRivet::ToRivetTunnelMessage(convert_to_rivet_tunnel_message_v14_to_v13(v)?)
		}
		v14::ToRivet::ToRivetSqliteGetPagesRequest(v) => {
			v13::ToRivet::ToRivetSqliteGetPagesRequest(
				convert_to_rivet_sqlite_get_pages_request_v14_to_v13(v)?,
			)
		}
		v14::ToRivet::ToRivetSqliteCommitRequest(v) => v13::ToRivet::ToRivetSqliteCommitRequest(
			convert_to_rivet_sqlite_commit_request_v14_to_v13(v)?,
		),
		v14::ToRivet::ToRivetSqliteCommitStageBeginRequest(v) => {
			v13::ToRivet::ToRivetSqliteCommitStageBeginRequest(
				convert_to_rivet_sqlite_commit_stage_begin_request_v14_to_v13(v)?,
			)
		}
		v14::ToRivet::ToRivetSqliteCommitStageSegmentRequest(v) => {
			v13::ToRivet::ToRivetSqliteCommitStageSegmentRequest(
				convert_to_rivet_sqlite_commit_stage_segment_request_v14_to_v13(v)?,
			)
		}
		v14::ToRivet::ToRivetSqliteCommitFinalizeRequest(v) => {
			v13::ToRivet::ToRivetSqliteCommitFinalizeRequest(
				convert_to_rivet_sqlite_commit_finalize_request_v14_to_v13(v)?,
			)
		}
		v14::ToRivet::ToRivetSqliteExecRequest(v) => v13::ToRivet::ToRivetSqliteExecRequest(
			convert_to_rivet_sqlite_exec_request_v14_to_v13(v)?,
		),
		v14::ToRivet::ToRivetSqliteExecuteRequest(v) => v13::ToRivet::ToRivetSqliteExecuteRequest(
			convert_to_rivet_sqlite_execute_request_v14_to_v13(v)?,
		),
		v14::ToRivet::ToRivetSqliteExecuteBatchRequest(v) => {
			v13::ToRivet::ToRivetSqliteExecuteBatchRequest(
				convert_to_rivet_sqlite_execute_batch_request_v14_to_v13(v)?,
			)
		}
		v14::ToRivet::ToRivetRouteClosed => v13::ToRivet::ToRivetRouteClosed,
	})
}

pub fn convert_protocol_metadata_v14_to_v13(
	x: v14::ProtocolMetadata,
) -> Result<v13::ProtocolMetadata> {
	Ok(v13::ProtocolMetadata {
		envoy_lost_threshold: x.envoy_lost_threshold,
		actor_stop_threshold: x.actor_stop_threshold,
		max_response_payload_size: x.max_response_payload_size,
		envoy_drain_period: x.envoy_drain_period,
		alarm_ack_timeout: x.alarm_ack_timeout,
	})
}

pub fn convert_to_envoy_init_v14_to_v13(x: v14::ToEnvoyInit) -> Result<v13::ToEnvoyInit> {
	Ok(v13::ToEnvoyInit {
		metadata: convert_protocol_metadata_v14_to_v13(x.metadata)?,
	})
}

pub fn convert_to_envoy_commands_v14_to_v13(
	x: v14::ToEnvoyCommands,
) -> Result<v13::ToEnvoyCommands> {
	Ok(x.into_iter()
		.map(|v| convert_command_wrapper_v14_to_v13(v))
		.collect::<Result<Vec<_>>>()?)
}

pub fn convert_to_envoy_ack_events_v14_to_v13(
	x: v14::ToEnvoyAckEvents,
) -> Result<v13::ToEnvoyAckEvents> {
	Ok(v13::ToEnvoyAckEvents {
		last_event_checkpoints: x
			.last_event_checkpoints
			.into_iter()
			.map(|v| convert_actor_checkpoint_v14_to_v13(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_to_envoy_kv_response_v14_to_v13(
	x: v14::ToEnvoyKvResponse,
) -> Result<v13::ToEnvoyKvResponse> {
	Ok(v13::ToEnvoyKvResponse {
		request_id: x.request_id,
		data: convert_kv_response_data_v14_to_v13(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_get_pages_response_v14_to_v13(
	x: v14::ToEnvoySqliteGetPagesResponse,
) -> Result<v13::ToEnvoySqliteGetPagesResponse> {
	Ok(v13::ToEnvoySqliteGetPagesResponse {
		request_id: x.request_id,
		data: convert_sqlite_get_pages_response_v14_to_v13(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_commit_response_v14_to_v13(
	x: v14::ToEnvoySqliteCommitResponse,
) -> Result<v13::ToEnvoySqliteCommitResponse> {
	Ok(v13::ToEnvoySqliteCommitResponse {
		request_id: x.request_id,
		data: convert_sqlite_commit_response_v14_to_v13(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_commit_stage_begin_response_v14_to_v13(
	x: v14::ToEnvoySqliteCommitStageBeginResponse,
) -> Result<v13::ToEnvoySqliteCommitStageBeginResponse> {
	Ok(v13::ToEnvoySqliteCommitStageBeginResponse {
		request_id: x.request_id,
		data: convert_sqlite_commit_stage_begin_response_v14_to_v13(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_commit_stage_segment_response_v14_to_v13(
	x: v14::ToEnvoySqliteCommitStageSegmentResponse,
) -> Result<v13::ToEnvoySqliteCommitStageSegmentResponse> {
	Ok(v13::ToEnvoySqliteCommitStageSegmentResponse {
		request_id: x.request_id,
		data: convert_sqlite_commit_stage_segment_response_v14_to_v13(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_commit_finalize_response_v14_to_v13(
	x: v14::ToEnvoySqliteCommitFinalizeResponse,
) -> Result<v13::ToEnvoySqliteCommitFinalizeResponse> {
	Ok(v13::ToEnvoySqliteCommitFinalizeResponse {
		request_id: x.request_id,
		data: convert_sqlite_commit_finalize_response_v14_to_v13(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_exec_response_v14_to_v13(
	x: v14::ToEnvoySqliteExecResponse,
) -> Result<v13::ToEnvoySqliteExecResponse> {
	Ok(v13::ToEnvoySqliteExecResponse {
		request_id: x.request_id,
		data: convert_sqlite_exec_response_v14_to_v13(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_execute_response_v14_to_v13(
	x: v14::ToEnvoySqliteExecuteResponse,
) -> Result<v13::ToEnvoySqliteExecuteResponse> {
	Ok(v13::ToEnvoySqliteExecuteResponse {
		request_id: x.request_id,
		data: convert_sqlite_execute_response_v14_to_v13(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_execute_batch_response_v14_to_v13(
	x: v14::ToEnvoySqliteExecuteBatchResponse,
) -> Result<v13::ToEnvoySqliteExecuteBatchResponse> {
	Ok(v13::ToEnvoySqliteExecuteBatchResponse {
		request_id: x.request_id,
		data: convert_sqlite_execute_batch_response_v14_to_v13(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_prove_tail_v14_to_v13(
	x: v14::ToEnvoySqliteProveTail,
) -> Result<v13::ToEnvoySqliteProveTail> {
	Ok(v13::ToEnvoySqliteProveTail {
		actor_id: x.actor_id,
		generation: x.generation,
	})
}

pub fn convert_to_envoy_pre_connect_v14_to_v13(
	x: v14::ToEnvoyPreConnect,
) -> Result<v13::ToEnvoyPreConnect> {
	Ok(v13::ToEnvoyPreConnect {
		worker_id: x.worker_id,
		envoy_connections: x.envoy_connections,
	})
}

pub fn convert_to_envoy_route_bind_v14_to_v13(
	x: v14::ToEnvoyRouteBind,
) -> Result<v13::ToEnvoyRouteBind> {
	Ok(v13::ToEnvoyRouteBind {
		actor_id: x.actor_id,
		generation: x.generation,
		group: x.group,
	})
}

pub fn convert_to_envoy_v14_to_v13(x: v14::ToEnvoy) -> Result<v13::ToEnvoy> {
	Ok(match x {
		v14::ToEnvoy::ToEnvoyInit(v) => {
			v13::ToEnvoy::ToEnvoyInit(convert_to_envoy_init_v14_to_v13(v)?)
		}
		v14::ToEnvoy::ToEnvoyCommands(v) => {
			v13::ToEnvoy::ToEnvoyCommands(convert_to_envoy_commands_v14_to_v13(v)?)
		}
		v14::ToEnvoy::ToEnvoyAckEvents(v) => {
			v13::ToEnvoy::ToEnvoyAckEvents(convert_to_envoy_ack_events_v14_to_v13(v)?)
		}
		v14::ToEnvoy::ToEnvoyKvResponse(v) => {
			v13::ToEnvoy::ToEnvoyKvResponse(convert_to_envoy_kv_response_v14_to_v13(v)?)
		}
		v14::ToEnvoy::ToEnvoyTunnelMessage(v) => {
			v13::ToEnvoy::ToEnvoyTunnelMessage(convert_to_envoy_tunnel_message_v14_to_v13(v)?)
		}
		v14::ToEnvoy::ToEnvoyPing(v) => {
			v13::ToEnvoy::ToEnvoyPing(convert_to_envoy_ping_v14_to_v13(v)?)
		}
		v14::ToEnvoy::ToEnvoySqliteGetPagesResponse(v) => {
			v13::ToEnvoy::ToEnvoySqliteGetPagesResponse(
				convert_to_envoy_sqlite_get_pages_response_v14_to_v13(v)?,
			)
		}
		v14::ToEnvoy::ToEnvoySqliteCommitResponse(v) => v13::ToEnvoy::ToEnvoySqliteCommitResponse(
			convert_to_envoy_sqlite_commit_response_v14_to_v13(v)?,
		),
		v14::ToEnvoy::ToEnvoySqliteCommitStageBeginResponse(v) => {
			v13::ToEnvoy::ToEnvoySqliteCommitStageBeginResponse(
				convert_to_envoy_sqlite_commit_stage_begin_response_v14_to_v13(v)?,
			)
		}
		v14::ToEnvoy::ToEnvoySqliteCommitStageSegmentResponse(v) => {
			v13::ToEnvoy::ToEnvoySqliteCommitStageSegmentResponse(
				convert_to_envoy_sqlite_commit_stage_segment_response_v14_to_v13(v)?,
			)
		}
		v14::ToEnvoy::ToEnvoySqliteCommitFinalizeResponse(v) => {
			v13::ToEnvoy::ToEnvoySqliteCommitFinalizeResponse(
				convert_to_envoy_sqlite_commit_finalize_response_v14_to_v13(v)?,
			)
		}
		v14::ToEnvoy::ToEnvoySqliteExecResponse(v) => v13::ToEnvoy::ToEnvoySqliteExecResponse(
			convert_to_envoy_sqlite_exec_response_v14_to_v13(v)?,
		),
		v14::ToEnvoy::ToEnvoySqliteExecuteResponse(v) => {
			v13::ToEnvoy::ToEnvoySqliteExecuteResponse(
				convert_to_envoy_sqlite_execute_response_v14_to_v13(v)?,
			)
		}
		v14::ToEnvoy::ToEnvoySqliteExecuteBatchResponse(v) => {
			v13::ToEnvoy::ToEnvoySqliteExecuteBatchResponse(
				convert_to_envoy_sqlite_execute_batch_response_v14_to_v13(v)?,
			)
		}
		v14::ToEnvoy::ToEnvoySqliteProveTail(v) => {
			v13::ToEnvoy::ToEnvoySqliteProveTail(convert_to_envoy_sqlite_prove_tail_v14_to_v13(v)?)
		}
		v14::ToEnvoy::ToEnvoyPreConnect(v) => {
			v13::ToEnvoy::ToEnvoyPreConnect(convert_to_envoy_pre_connect_v14_to_v13(v)?)
		}
		v14::ToEnvoy::ToEnvoyRouteBind(v) => {
			v13::ToEnvoy::ToEnvoyRouteBind(convert_to_envoy_route_bind_v14_to_v13(v)?)
		}
	})
}
