//! Converters between envoy protocol v10 and v11. v11 adds the alarm ack events, which v10
//! cannot carry, and the alarm ack timeout to the protocol metadata; every other type is
//! unchanged and is copied field by field.

use anyhow::{Result, bail};

use crate::generated::{v10, v11};

pub fn convert_kv_metadata_v10_to_v11(x: v10::KvMetadata) -> Result<v11::KvMetadata> {
	Ok(v11::KvMetadata {
		version: x.version,
		update_ts: x.update_ts,
	})
}

pub fn convert_kv_list_range_query_v10_to_v11(
	x: v10::KvListRangeQuery,
) -> Result<v11::KvListRangeQuery> {
	Ok(v11::KvListRangeQuery {
		start: x.start,
		end: x.end,
		exclusive: x.exclusive,
	})
}

pub fn convert_kv_list_prefix_query_v10_to_v11(
	x: v10::KvListPrefixQuery,
) -> Result<v11::KvListPrefixQuery> {
	Ok(v11::KvListPrefixQuery { key: x.key })
}

pub fn convert_kv_list_query_v10_to_v11(x: v10::KvListQuery) -> Result<v11::KvListQuery> {
	Ok(match x {
		v10::KvListQuery::KvListAllQuery => v11::KvListQuery::KvListAllQuery,
		v10::KvListQuery::KvListRangeQuery(v) => {
			v11::KvListQuery::KvListRangeQuery(convert_kv_list_range_query_v10_to_v11(v)?)
		}
		v10::KvListQuery::KvListPrefixQuery(v) => {
			v11::KvListQuery::KvListPrefixQuery(convert_kv_list_prefix_query_v10_to_v11(v)?)
		}
	})
}

pub fn convert_kv_get_request_v10_to_v11(x: v10::KvGetRequest) -> Result<v11::KvGetRequest> {
	Ok(v11::KvGetRequest { keys: x.keys })
}

pub fn convert_kv_list_request_v10_to_v11(x: v10::KvListRequest) -> Result<v11::KvListRequest> {
	Ok(v11::KvListRequest {
		query: convert_kv_list_query_v10_to_v11(x.query)?,
		reverse: x.reverse,
		limit: x.limit,
	})
}

pub fn convert_kv_put_request_v10_to_v11(x: v10::KvPutRequest) -> Result<v11::KvPutRequest> {
	Ok(v11::KvPutRequest {
		keys: x.keys,
		values: x.values,
	})
}

pub fn convert_kv_delete_request_v10_to_v11(
	x: v10::KvDeleteRequest,
) -> Result<v11::KvDeleteRequest> {
	Ok(v11::KvDeleteRequest { keys: x.keys })
}

pub fn convert_kv_delete_range_request_v10_to_v11(
	x: v10::KvDeleteRangeRequest,
) -> Result<v11::KvDeleteRangeRequest> {
	Ok(v11::KvDeleteRangeRequest {
		start: x.start,
		end: x.end,
	})
}

pub fn convert_kv_error_response_v10_to_v11(
	x: v10::KvErrorResponse,
) -> Result<v11::KvErrorResponse> {
	Ok(v11::KvErrorResponse { message: x.message })
}

pub fn convert_kv_get_response_v10_to_v11(x: v10::KvGetResponse) -> Result<v11::KvGetResponse> {
	Ok(v11::KvGetResponse {
		keys: x.keys,
		values: x.values,
		metadata: x
			.metadata
			.into_iter()
			.map(|v| convert_kv_metadata_v10_to_v11(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_kv_list_response_v10_to_v11(x: v10::KvListResponse) -> Result<v11::KvListResponse> {
	Ok(v11::KvListResponse {
		keys: x.keys,
		values: x.values,
		metadata: x
			.metadata
			.into_iter()
			.map(|v| convert_kv_metadata_v10_to_v11(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_kv_request_data_v10_to_v11(x: v10::KvRequestData) -> Result<v11::KvRequestData> {
	Ok(match x {
		v10::KvRequestData::KvGetRequest(v) => {
			v11::KvRequestData::KvGetRequest(convert_kv_get_request_v10_to_v11(v)?)
		}
		v10::KvRequestData::KvListRequest(v) => {
			v11::KvRequestData::KvListRequest(convert_kv_list_request_v10_to_v11(v)?)
		}
		v10::KvRequestData::KvPutRequest(v) => {
			v11::KvRequestData::KvPutRequest(convert_kv_put_request_v10_to_v11(v)?)
		}
		v10::KvRequestData::KvDeleteRequest(v) => {
			v11::KvRequestData::KvDeleteRequest(convert_kv_delete_request_v10_to_v11(v)?)
		}
		v10::KvRequestData::KvDeleteRangeRequest(v) => {
			v11::KvRequestData::KvDeleteRangeRequest(convert_kv_delete_range_request_v10_to_v11(v)?)
		}
		v10::KvRequestData::KvDropRequest => v11::KvRequestData::KvDropRequest,
	})
}

pub fn convert_kv_response_data_v10_to_v11(x: v10::KvResponseData) -> Result<v11::KvResponseData> {
	Ok(match x {
		v10::KvResponseData::KvErrorResponse(v) => {
			v11::KvResponseData::KvErrorResponse(convert_kv_error_response_v10_to_v11(v)?)
		}
		v10::KvResponseData::KvGetResponse(v) => {
			v11::KvResponseData::KvGetResponse(convert_kv_get_response_v10_to_v11(v)?)
		}
		v10::KvResponseData::KvListResponse(v) => {
			v11::KvResponseData::KvListResponse(convert_kv_list_response_v10_to_v11(v)?)
		}
		v10::KvResponseData::KvPutResponse => v11::KvResponseData::KvPutResponse,
		v10::KvResponseData::KvDeleteResponse => v11::KvResponseData::KvDeleteResponse,
		v10::KvResponseData::KvDropResponse => v11::KvResponseData::KvDropResponse,
	})
}

pub fn convert_sqlite_dirty_page_v10_to_v11(
	x: v10::SqliteDirtyPage,
) -> Result<v11::SqliteDirtyPage> {
	Ok(v11::SqliteDirtyPage {
		pgno: x.pgno,
		bytes: x.bytes,
	})
}

pub fn convert_sqlite_fetched_page_v10_to_v11(
	x: v10::SqliteFetchedPage,
) -> Result<v11::SqliteFetchedPage> {
	Ok(v11::SqliteFetchedPage {
		pgno: x.pgno,
		bytes: x.bytes,
	})
}

pub fn convert_sqlite_get_pages_request_v10_to_v11(
	x: v10::SqliteGetPagesRequest,
) -> Result<v11::SqliteGetPagesRequest> {
	Ok(v11::SqliteGetPagesRequest {
		actor_id: x.actor_id,
		pgnos: x.pgnos,
		expected_generation: x.expected_generation,
		expected_head_txid: x.expected_head_txid,
	})
}

pub fn convert_sqlite_get_pages_ok_v10_to_v11(
	x: v10::SqliteGetPagesOk,
) -> Result<v11::SqliteGetPagesOk> {
	Ok(v11::SqliteGetPagesOk {
		pages: x
			.pages
			.into_iter()
			.map(|v| convert_sqlite_fetched_page_v10_to_v11(v))
			.collect::<Result<Vec<_>>>()?,
		head_txid: x.head_txid,
	})
}

pub fn convert_sqlite_error_response_v10_to_v11(
	x: v10::SqliteErrorResponse,
) -> Result<v11::SqliteErrorResponse> {
	Ok(v11::SqliteErrorResponse {
		group: x.group,
		code: x.code,
		message: x.message,
	})
}

pub fn convert_sqlite_get_pages_response_v10_to_v11(
	x: v10::SqliteGetPagesResponse,
) -> Result<v11::SqliteGetPagesResponse> {
	Ok(match x {
		v10::SqliteGetPagesResponse::SqliteGetPagesOk(v) => {
			v11::SqliteGetPagesResponse::SqliteGetPagesOk(convert_sqlite_get_pages_ok_v10_to_v11(
				v,
			)?)
		}
		v10::SqliteGetPagesResponse::SqliteErrorResponse(v) => {
			v11::SqliteGetPagesResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v10_to_v11(v)?,
			)
		}
	})
}

pub fn convert_sqlite_commit_request_v10_to_v11(
	x: v10::SqliteCommitRequest,
) -> Result<v11::SqliteCommitRequest> {
	Ok(v11::SqliteCommitRequest {
		actor_id: x.actor_id,
		dirty_pages: x
			.dirty_pages
			.into_iter()
			.map(|v| convert_sqlite_dirty_page_v10_to_v11(v))
			.collect::<Result<Vec<_>>>()?,
		db_size_pages: x.db_size_pages,
		now_ms: x.now_ms,
		expected_generation: x.expected_generation,
		expected_head_txid: x.expected_head_txid,
	})
}

pub fn convert_sqlite_commit_ok_v10_to_v11(x: v10::SqliteCommitOk) -> Result<v11::SqliteCommitOk> {
	Ok(v11::SqliteCommitOk {
		head_txid: x.head_txid,
	})
}

pub fn convert_sqlite_commit_response_v10_to_v11(
	x: v10::SqliteCommitResponse,
) -> Result<v11::SqliteCommitResponse> {
	Ok(match x {
		v10::SqliteCommitResponse::SqliteCommitOk(v) => {
			v11::SqliteCommitResponse::SqliteCommitOk(convert_sqlite_commit_ok_v10_to_v11(v)?)
		}
		v10::SqliteCommitResponse::SqliteErrorResponse(v) => {
			v11::SqliteCommitResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v10_to_v11(v)?,
			)
		}
	})
}

pub fn convert_sqlite_commit_stage_begin_request_v10_to_v11(
	x: v10::SqliteCommitStageBeginRequest,
) -> Result<v11::SqliteCommitStageBeginRequest> {
	Ok(v11::SqliteCommitStageBeginRequest {
		actor_id: x.actor_id,
		expected_generation: x.expected_generation,
		expected_head_txid: x.expected_head_txid,
	})
}

pub fn convert_sqlite_commit_stage_begin_ok_v10_to_v11(
	x: v10::SqliteCommitStageBeginOk,
) -> Result<v11::SqliteCommitStageBeginOk> {
	Ok(v11::SqliteCommitStageBeginOk { txid: x.txid })
}

pub fn convert_sqlite_commit_stage_begin_response_v10_to_v11(
	x: v10::SqliteCommitStageBeginResponse,
) -> Result<v11::SqliteCommitStageBeginResponse> {
	Ok(match x {
		v10::SqliteCommitStageBeginResponse::SqliteCommitStageBeginOk(v) => {
			v11::SqliteCommitStageBeginResponse::SqliteCommitStageBeginOk(
				convert_sqlite_commit_stage_begin_ok_v10_to_v11(v)?,
			)
		}
		v10::SqliteCommitStageBeginResponse::SqliteErrorResponse(v) => {
			v11::SqliteCommitStageBeginResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v10_to_v11(v)?,
			)
		}
	})
}

pub fn convert_sqlite_commit_stage_segment_request_v10_to_v11(
	x: v10::SqliteCommitStageSegmentRequest,
) -> Result<v11::SqliteCommitStageSegmentRequest> {
	Ok(v11::SqliteCommitStageSegmentRequest {
		actor_id: x.actor_id,
		expected_generation: x.expected_generation,
		txid: x.txid,
		first_pgno: x.first_pgno,
		dirty_pages: x
			.dirty_pages
			.into_iter()
			.map(|v| convert_sqlite_dirty_page_v10_to_v11(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_sqlite_commit_stage_segment_ok_v10_to_v11(
	x: v10::SqliteCommitStageSegmentOk,
) -> Result<v11::SqliteCommitStageSegmentOk> {
	Ok(v11::SqliteCommitStageSegmentOk {
		staged_bytes: x.staged_bytes,
	})
}

pub fn convert_sqlite_commit_stage_segment_response_v10_to_v11(
	x: v10::SqliteCommitStageSegmentResponse,
) -> Result<v11::SqliteCommitStageSegmentResponse> {
	Ok(match x {
		v10::SqliteCommitStageSegmentResponse::SqliteCommitStageSegmentOk(v) => {
			v11::SqliteCommitStageSegmentResponse::SqliteCommitStageSegmentOk(
				convert_sqlite_commit_stage_segment_ok_v10_to_v11(v)?,
			)
		}
		v10::SqliteCommitStageSegmentResponse::SqliteErrorResponse(v) => {
			v11::SqliteCommitStageSegmentResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v10_to_v11(v)?,
			)
		}
	})
}

pub fn convert_sqlite_commit_finalize_request_v10_to_v11(
	x: v10::SqliteCommitFinalizeRequest,
) -> Result<v11::SqliteCommitFinalizeRequest> {
	Ok(v11::SqliteCommitFinalizeRequest {
		actor_id: x.actor_id,
		expected_generation: x.expected_generation,
		txid: x.txid,
		new_db_size_pages: x.new_db_size_pages,
		now_ms: x.now_ms,
		segment_first_pgnos: x.segment_first_pgnos,
	})
}

pub fn convert_sqlite_commit_finalize_ok_v10_to_v11(
	x: v10::SqliteCommitFinalizeOk,
) -> Result<v11::SqliteCommitFinalizeOk> {
	Ok(v11::SqliteCommitFinalizeOk {
		head_txid: x.head_txid,
	})
}

pub fn convert_sqlite_commit_finalize_response_v10_to_v11(
	x: v10::SqliteCommitFinalizeResponse,
) -> Result<v11::SqliteCommitFinalizeResponse> {
	Ok(match x {
		v10::SqliteCommitFinalizeResponse::SqliteCommitFinalizeOk(v) => {
			v11::SqliteCommitFinalizeResponse::SqliteCommitFinalizeOk(
				convert_sqlite_commit_finalize_ok_v10_to_v11(v)?,
			)
		}
		v10::SqliteCommitFinalizeResponse::SqliteErrorResponse(v) => {
			v11::SqliteCommitFinalizeResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v10_to_v11(v)?,
			)
		}
	})
}

pub fn convert_sqlite_value_integer_v10_to_v11(
	x: v10::SqliteValueInteger,
) -> Result<v11::SqliteValueInteger> {
	Ok(v11::SqliteValueInteger { value: x.value })
}

pub fn convert_sqlite_value_float_v10_to_v11(
	x: v10::SqliteValueFloat,
) -> Result<v11::SqliteValueFloat> {
	Ok(v11::SqliteValueFloat { value: x.value })
}

pub fn convert_sqlite_value_text_v10_to_v11(
	x: v10::SqliteValueText,
) -> Result<v11::SqliteValueText> {
	Ok(v11::SqliteValueText { value: x.value })
}

pub fn convert_sqlite_value_blob_v10_to_v11(
	x: v10::SqliteValueBlob,
) -> Result<v11::SqliteValueBlob> {
	Ok(v11::SqliteValueBlob { value: x.value })
}

pub fn convert_sqlite_bind_param_v10_to_v11(
	x: v10::SqliteBindParam,
) -> Result<v11::SqliteBindParam> {
	Ok(match x {
		v10::SqliteBindParam::SqliteValueNull => v11::SqliteBindParam::SqliteValueNull,
		v10::SqliteBindParam::SqliteValueInteger(v) => {
			v11::SqliteBindParam::SqliteValueInteger(convert_sqlite_value_integer_v10_to_v11(v)?)
		}
		v10::SqliteBindParam::SqliteValueFloat(v) => {
			v11::SqliteBindParam::SqliteValueFloat(convert_sqlite_value_float_v10_to_v11(v)?)
		}
		v10::SqliteBindParam::SqliteValueText(v) => {
			v11::SqliteBindParam::SqliteValueText(convert_sqlite_value_text_v10_to_v11(v)?)
		}
		v10::SqliteBindParam::SqliteValueBlob(v) => {
			v11::SqliteBindParam::SqliteValueBlob(convert_sqlite_value_blob_v10_to_v11(v)?)
		}
	})
}

pub fn convert_sqlite_column_value_v10_to_v11(
	x: v10::SqliteColumnValue,
) -> Result<v11::SqliteColumnValue> {
	Ok(match x {
		v10::SqliteColumnValue::SqliteValueNull => v11::SqliteColumnValue::SqliteValueNull,
		v10::SqliteColumnValue::SqliteValueInteger(v) => {
			v11::SqliteColumnValue::SqliteValueInteger(convert_sqlite_value_integer_v10_to_v11(v)?)
		}
		v10::SqliteColumnValue::SqliteValueFloat(v) => {
			v11::SqliteColumnValue::SqliteValueFloat(convert_sqlite_value_float_v10_to_v11(v)?)
		}
		v10::SqliteColumnValue::SqliteValueText(v) => {
			v11::SqliteColumnValue::SqliteValueText(convert_sqlite_value_text_v10_to_v11(v)?)
		}
		v10::SqliteColumnValue::SqliteValueBlob(v) => {
			v11::SqliteColumnValue::SqliteValueBlob(convert_sqlite_value_blob_v10_to_v11(v)?)
		}
	})
}

pub fn convert_sqlite_query_result_v10_to_v11(
	x: v10::SqliteQueryResult,
) -> Result<v11::SqliteQueryResult> {
	Ok(v11::SqliteQueryResult {
		columns: x.columns,
		rows: x
			.rows
			.into_iter()
			.map(|v| {
				v.into_iter()
					.map(|v| convert_sqlite_column_value_v10_to_v11(v))
					.collect::<Result<Vec<_>>>()
			})
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_sqlite_execute_result_v10_to_v11(
	x: v10::SqliteExecuteResult,
) -> Result<v11::SqliteExecuteResult> {
	Ok(v11::SqliteExecuteResult {
		columns: x.columns,
		rows: x
			.rows
			.into_iter()
			.map(|v| {
				v.into_iter()
					.map(|v| convert_sqlite_column_value_v10_to_v11(v))
					.collect::<Result<Vec<_>>>()
			})
			.collect::<Result<Vec<_>>>()?,
		changes: x.changes,
		last_insert_row_id: x.last_insert_row_id,
	})
}

pub fn convert_sqlite_exec_request_v10_to_v11(
	x: v10::SqliteExecRequest,
) -> Result<v11::SqliteExecRequest> {
	Ok(v11::SqliteExecRequest {
		namespace_id: x.namespace_id,
		actor_id: x.actor_id,
		generation: x.generation,
		sql: x.sql,
	})
}

pub fn convert_sqlite_execute_request_v10_to_v11(
	x: v10::SqliteExecuteRequest,
) -> Result<v11::SqliteExecuteRequest> {
	Ok(v11::SqliteExecuteRequest {
		namespace_id: x.namespace_id,
		actor_id: x.actor_id,
		generation: x.generation,
		sql: x.sql,
		params: x
			.params
			.map(|v| {
				v.into_iter()
					.map(|v| convert_sqlite_bind_param_v10_to_v11(v))
					.collect::<Result<Vec<_>>>()
			})
			.transpose()?,
	})
}

pub fn convert_sqlite_batch_statement_v10_to_v11(
	x: v10::SqliteBatchStatement,
) -> Result<v11::SqliteBatchStatement> {
	Ok(v11::SqliteBatchStatement {
		sql: x.sql,
		params: x
			.params
			.map(|v| {
				v.into_iter()
					.map(|v| convert_sqlite_bind_param_v10_to_v11(v))
					.collect::<Result<Vec<_>>>()
			})
			.transpose()?,
	})
}

pub fn convert_sqlite_execute_batch_request_v10_to_v11(
	x: v10::SqliteExecuteBatchRequest,
) -> Result<v11::SqliteExecuteBatchRequest> {
	Ok(v11::SqliteExecuteBatchRequest {
		namespace_id: x.namespace_id,
		actor_id: x.actor_id,
		generation: x.generation,
		statements: x
			.statements
			.into_iter()
			.map(|v| convert_sqlite_batch_statement_v10_to_v11(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_sqlite_exec_ok_v10_to_v11(x: v10::SqliteExecOk) -> Result<v11::SqliteExecOk> {
	Ok(v11::SqliteExecOk {
		result: convert_sqlite_query_result_v10_to_v11(x.result)?,
	})
}

pub fn convert_sqlite_execute_ok_v10_to_v11(
	x: v10::SqliteExecuteOk,
) -> Result<v11::SqliteExecuteOk> {
	Ok(v11::SqliteExecuteOk {
		result: convert_sqlite_execute_result_v10_to_v11(x.result)?,
	})
}

pub fn convert_sqlite_execute_batch_ok_v10_to_v11(
	x: v10::SqliteExecuteBatchOk,
) -> Result<v11::SqliteExecuteBatchOk> {
	Ok(v11::SqliteExecuteBatchOk {
		results: x
			.results
			.into_iter()
			.map(|v| convert_sqlite_execute_result_v10_to_v11(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_sqlite_exec_response_v10_to_v11(
	x: v10::SqliteExecResponse,
) -> Result<v11::SqliteExecResponse> {
	Ok(match x {
		v10::SqliteExecResponse::SqliteExecOk(v) => {
			v11::SqliteExecResponse::SqliteExecOk(convert_sqlite_exec_ok_v10_to_v11(v)?)
		}
		v10::SqliteExecResponse::SqliteErrorResponse(v) => {
			v11::SqliteExecResponse::SqliteErrorResponse(convert_sqlite_error_response_v10_to_v11(
				v,
			)?)
		}
	})
}

pub fn convert_sqlite_execute_response_v10_to_v11(
	x: v10::SqliteExecuteResponse,
) -> Result<v11::SqliteExecuteResponse> {
	Ok(match x {
		v10::SqliteExecuteResponse::SqliteExecuteOk(v) => {
			v11::SqliteExecuteResponse::SqliteExecuteOk(convert_sqlite_execute_ok_v10_to_v11(v)?)
		}
		v10::SqliteExecuteResponse::SqliteErrorResponse(v) => {
			v11::SqliteExecuteResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v10_to_v11(v)?,
			)
		}
	})
}

pub fn convert_sqlite_execute_batch_response_v10_to_v11(
	x: v10::SqliteExecuteBatchResponse,
) -> Result<v11::SqliteExecuteBatchResponse> {
	Ok(match x {
		v10::SqliteExecuteBatchResponse::SqliteExecuteBatchOk(v) => {
			v11::SqliteExecuteBatchResponse::SqliteExecuteBatchOk(
				convert_sqlite_execute_batch_ok_v10_to_v11(v)?,
			)
		}
		v10::SqliteExecuteBatchResponse::SqliteErrorResponse(v) => {
			v11::SqliteExecuteBatchResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v10_to_v11(v)?,
			)
		}
	})
}

pub fn convert_stop_code_v10_to_v11(x: v10::StopCode) -> Result<v11::StopCode> {
	Ok(match x {
		v10::StopCode::Ok => v11::StopCode::Ok,
		v10::StopCode::Error => v11::StopCode::Error,
	})
}

pub fn convert_actor_name_v10_to_v11(x: v10::ActorName) -> Result<v11::ActorName> {
	Ok(v11::ActorName {
		metadata: x.metadata,
	})
}

pub fn convert_actor_config_v10_to_v11(x: v10::ActorConfig) -> Result<v11::ActorConfig> {
	Ok(v11::ActorConfig {
		name: x.name,
		key: x.key,
		create_ts: x.create_ts,
		input: x.input,
	})
}

pub fn convert_actor_checkpoint_v10_to_v11(
	x: v10::ActorCheckpoint,
) -> Result<v11::ActorCheckpoint> {
	Ok(v11::ActorCheckpoint {
		actor_id: x.actor_id,
		generation: x.generation,
		index: x.index,
	})
}

pub fn convert_actor_intent_v10_to_v11(x: v10::ActorIntent) -> Result<v11::ActorIntent> {
	Ok(match x {
		v10::ActorIntent::ActorIntentSleep => v11::ActorIntent::ActorIntentSleep,
		v10::ActorIntent::ActorIntentStop => v11::ActorIntent::ActorIntentStop,
	})
}

pub fn convert_actor_state_stopped_v10_to_v11(
	x: v10::ActorStateStopped,
) -> Result<v11::ActorStateStopped> {
	Ok(v11::ActorStateStopped {
		code: convert_stop_code_v10_to_v11(x.code)?,
		message: x.message,
	})
}

pub fn convert_actor_state_v10_to_v11(x: v10::ActorState) -> Result<v11::ActorState> {
	Ok(match x {
		v10::ActorState::ActorStateRunning => v11::ActorState::ActorStateRunning,
		v10::ActorState::ActorStateStopped(v) => {
			v11::ActorState::ActorStateStopped(convert_actor_state_stopped_v10_to_v11(v)?)
		}
	})
}

pub fn convert_event_actor_intent_v10_to_v11(
	x: v10::EventActorIntent,
) -> Result<v11::EventActorIntent> {
	Ok(v11::EventActorIntent {
		intent: convert_actor_intent_v10_to_v11(x.intent)?,
	})
}

pub fn convert_event_actor_state_update_v10_to_v11(
	x: v10::EventActorStateUpdate,
) -> Result<v11::EventActorStateUpdate> {
	Ok(v11::EventActorStateUpdate {
		state: convert_actor_state_v10_to_v11(x.state)?,
	})
}

pub fn convert_event_actor_set_alarm_v10_to_v11(
	x: v10::EventActorSetAlarm,
) -> Result<v11::EventActorSetAlarm> {
	Ok(v11::EventActorSetAlarm {
		alarm_ts: x.alarm_ts,
	})
}

pub fn convert_event_v10_to_v11(x: v10::Event) -> Result<v11::Event> {
	Ok(match x {
		v10::Event::EventActorIntent(v) => {
			v11::Event::EventActorIntent(convert_event_actor_intent_v10_to_v11(v)?)
		}
		v10::Event::EventActorStateUpdate(v) => {
			v11::Event::EventActorStateUpdate(convert_event_actor_state_update_v10_to_v11(v)?)
		}
		v10::Event::EventActorSetAlarm(v) => {
			v11::Event::EventActorSetAlarm(convert_event_actor_set_alarm_v10_to_v11(v)?)
		}
	})
}

pub fn convert_event_wrapper_v10_to_v11(x: v10::EventWrapper) -> Result<v11::EventWrapper> {
	Ok(v11::EventWrapper {
		checkpoint: convert_actor_checkpoint_v10_to_v11(x.checkpoint)?,
		inner: convert_event_v10_to_v11(x.inner)?,
	})
}

pub fn convert_preloaded_kv_entry_v10_to_v11(
	x: v10::PreloadedKvEntry,
) -> Result<v11::PreloadedKvEntry> {
	Ok(v11::PreloadedKvEntry {
		key: x.key,
		value: x.value,
		metadata: convert_kv_metadata_v10_to_v11(x.metadata)?,
	})
}

pub fn convert_preloaded_kv_v10_to_v11(x: v10::PreloadedKv) -> Result<v11::PreloadedKv> {
	Ok(v11::PreloadedKv {
		entries: x
			.entries
			.into_iter()
			.map(|v| convert_preloaded_kv_entry_v10_to_v11(v))
			.collect::<Result<Vec<_>>>()?,
		requested_get_keys: x.requested_get_keys,
		requested_prefixes: x.requested_prefixes,
	})
}

pub fn convert_hibernating_request_v10_to_v11(
	x: v10::HibernatingRequest,
) -> Result<v11::HibernatingRequest> {
	Ok(v11::HibernatingRequest {
		gateway_id: x.gateway_id,
		request_id: x.request_id,
	})
}

pub fn convert_actor_fork_link_v10_to_v11(x: v10::ActorForkLink) -> Result<v11::ActorForkLink> {
	Ok(v11::ActorForkLink {
		actor_id: x.actor_id,
		key: x.key,
		forked_at: x.forked_at,
	})
}

pub fn convert_actor_fork_v10_to_v11(x: v10::ActorFork) -> Result<v11::ActorFork> {
	Ok(v11::ActorFork {
		fork_id: x.fork_id,
		actor_id: x.actor_id,
		key: x.key,
		forked_at: x.forked_at,
		chain: x
			.chain
			.into_iter()
			.map(|v| convert_actor_fork_link_v10_to_v11(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_command_start_actor_v10_to_v11(
	x: v10::CommandStartActor,
) -> Result<v11::CommandStartActor> {
	Ok(v11::CommandStartActor {
		config: convert_actor_config_v10_to_v11(x.config)?,
		hibernating_requests: x
			.hibernating_requests
			.into_iter()
			.map(|v| convert_hibernating_request_v10_to_v11(v))
			.collect::<Result<Vec<_>>>()?,
		preloaded_kv: x
			.preloaded_kv
			.map(|v| convert_preloaded_kv_v10_to_v11(v))
			.transpose()?,
		fork: x
			.fork
			.map(|v| convert_actor_fork_v10_to_v11(v))
			.transpose()?,
	})
}

pub fn convert_stop_actor_reason_v10_to_v11(
	x: v10::StopActorReason,
) -> Result<v11::StopActorReason> {
	Ok(match x {
		v10::StopActorReason::SleepIntent => v11::StopActorReason::SleepIntent,
		v10::StopActorReason::StopIntent => v11::StopActorReason::StopIntent,
		v10::StopActorReason::Destroy => v11::StopActorReason::Destroy,
		v10::StopActorReason::GoingAway => v11::StopActorReason::GoingAway,
		v10::StopActorReason::Lost => v11::StopActorReason::Lost,
	})
}

pub fn convert_command_stop_actor_v10_to_v11(
	x: v10::CommandStopActor,
) -> Result<v11::CommandStopActor> {
	Ok(v11::CommandStopActor {
		reason: convert_stop_actor_reason_v10_to_v11(x.reason)?,
	})
}

pub fn convert_command_v10_to_v11(x: v10::Command) -> Result<v11::Command> {
	Ok(match x {
		v10::Command::CommandStartActor(v) => {
			v11::Command::CommandStartActor(convert_command_start_actor_v10_to_v11(v)?)
		}
		v10::Command::CommandStopActor(v) => {
			v11::Command::CommandStopActor(convert_command_stop_actor_v10_to_v11(v)?)
		}
	})
}

pub fn convert_command_wrapper_v10_to_v11(x: v10::CommandWrapper) -> Result<v11::CommandWrapper> {
	Ok(v11::CommandWrapper {
		checkpoint: convert_actor_checkpoint_v10_to_v11(x.checkpoint)?,
		inner: convert_command_v10_to_v11(x.inner)?,
		group: x.group,
	})
}

pub fn convert_actor_command_key_data_v10_to_v11(
	x: v10::ActorCommandKeyData,
) -> Result<v11::ActorCommandKeyData> {
	Ok(match x {
		v10::ActorCommandKeyData::CommandStartActor(v) => {
			v11::ActorCommandKeyData::CommandStartActor(convert_command_start_actor_v10_to_v11(v)?)
		}
		v10::ActorCommandKeyData::CommandStopActor(v) => {
			v11::ActorCommandKeyData::CommandStopActor(convert_command_stop_actor_v10_to_v11(v)?)
		}
	})
}

pub fn convert_message_id_v10_to_v11(x: v10::MessageId) -> Result<v11::MessageId> {
	Ok(v11::MessageId {
		gateway_id: x.gateway_id,
		request_id: x.request_id,
		message_index: x.message_index,
	})
}

pub fn convert_to_envoy_request_start_v10_to_v11(
	x: v10::ToEnvoyRequestStart,
) -> Result<v11::ToEnvoyRequestStart> {
	Ok(v11::ToEnvoyRequestStart {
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

pub fn convert_to_envoy_request_chunk_v10_to_v11(
	x: v10::ToEnvoyRequestChunk,
) -> Result<v11::ToEnvoyRequestChunk> {
	Ok(v11::ToEnvoyRequestChunk {
		body: x.body,
		finish: x.finish,
	})
}

pub fn convert_to_rivet_request_body_window_update_v10_to_v11(
	x: v10::ToRivetRequestBodyWindowUpdate,
) -> Result<v11::ToRivetRequestBodyWindowUpdate> {
	Ok(v11::ToRivetRequestBodyWindowUpdate {
		consumed_bytes: x.consumed_bytes,
	})
}

pub fn convert_http_stream_abort_reason_kind_v10_to_v11(
	x: v10::HttpStreamAbortReasonKind,
) -> Result<v11::HttpStreamAbortReasonKind> {
	Ok(match x {
		v10::HttpStreamAbortReasonKind::Unknown => v11::HttpStreamAbortReasonKind::Unknown,
		v10::HttpStreamAbortReasonKind::Cancelled => v11::HttpStreamAbortReasonKind::Cancelled,
		v10::HttpStreamAbortReasonKind::HandlerError => {
			v11::HttpStreamAbortReasonKind::HandlerError
		}
		v10::HttpStreamAbortReasonKind::InternalError => {
			v11::HttpStreamAbortReasonKind::InternalError
		}
	})
}

pub fn convert_http_stream_abort_reason_v10_to_v11(
	x: v10::HttpStreamAbortReason,
) -> Result<v11::HttpStreamAbortReason> {
	Ok(v11::HttpStreamAbortReason {
		kind: convert_http_stream_abort_reason_kind_v10_to_v11(x.kind)?,
		detail: x.detail,
	})
}

pub fn convert_to_envoy_request_abort_v10_to_v11(
	x: v10::ToEnvoyRequestAbort,
) -> Result<v11::ToEnvoyRequestAbort> {
	Ok(v11::ToEnvoyRequestAbort {
		actor_id: x.actor_id,
		actor_generation: x.actor_generation,
		reason: convert_http_stream_abort_reason_v10_to_v11(x.reason)?,
	})
}

pub fn convert_to_rivet_response_start_v10_to_v11(
	x: v10::ToRivetResponseStart,
) -> Result<v11::ToRivetResponseStart> {
	Ok(v11::ToRivetResponseStart {
		status: x.status,
		headers: x.headers,
		body: x.body,
		stream: x.stream,
	})
}

pub fn convert_to_rivet_response_chunk_v10_to_v11(
	x: v10::ToRivetResponseChunk,
) -> Result<v11::ToRivetResponseChunk> {
	Ok(v11::ToRivetResponseChunk {
		body: x.body,
		finish: x.finish,
	})
}

pub fn convert_to_envoy_response_body_window_update_v10_to_v11(
	x: v10::ToEnvoyResponseBodyWindowUpdate,
) -> Result<v11::ToEnvoyResponseBodyWindowUpdate> {
	Ok(v11::ToEnvoyResponseBodyWindowUpdate {
		consumed_bytes: x.consumed_bytes,
	})
}

pub fn convert_to_rivet_response_abort_v10_to_v11(
	x: v10::ToRivetResponseAbort,
) -> Result<v11::ToRivetResponseAbort> {
	Ok(v11::ToRivetResponseAbort {
		reason: convert_http_stream_abort_reason_v10_to_v11(x.reason)?,
	})
}

pub fn convert_to_envoy_web_socket_open_v10_to_v11(
	x: v10::ToEnvoyWebSocketOpen,
) -> Result<v11::ToEnvoyWebSocketOpen> {
	Ok(v11::ToEnvoyWebSocketOpen {
		actor_id: x.actor_id,
		actor_generation: x.actor_generation,
		path: x.path,
		headers: x.headers,
		group: x.group,
	})
}

pub fn convert_to_envoy_web_socket_message_v10_to_v11(
	x: v10::ToEnvoyWebSocketMessage,
) -> Result<v11::ToEnvoyWebSocketMessage> {
	Ok(v11::ToEnvoyWebSocketMessage {
		data: x.data,
		binary: x.binary,
	})
}

pub fn convert_to_envoy_web_socket_close_v10_to_v11(
	x: v10::ToEnvoyWebSocketClose,
) -> Result<v11::ToEnvoyWebSocketClose> {
	Ok(v11::ToEnvoyWebSocketClose {
		code: x.code,
		reason: x.reason,
	})
}

pub fn convert_to_rivet_web_socket_open_v10_to_v11(
	x: v10::ToRivetWebSocketOpen,
) -> Result<v11::ToRivetWebSocketOpen> {
	Ok(v11::ToRivetWebSocketOpen {
		can_hibernate: x.can_hibernate,
	})
}

pub fn convert_to_rivet_web_socket_message_v10_to_v11(
	x: v10::ToRivetWebSocketMessage,
) -> Result<v11::ToRivetWebSocketMessage> {
	Ok(v11::ToRivetWebSocketMessage {
		data: x.data,
		binary: x.binary,
	})
}

pub fn convert_to_rivet_web_socket_message_ack_v10_to_v11(
	x: v10::ToRivetWebSocketMessageAck,
) -> Result<v11::ToRivetWebSocketMessageAck> {
	Ok(v11::ToRivetWebSocketMessageAck { index: x.index })
}

pub fn convert_to_rivet_web_socket_close_v10_to_v11(
	x: v10::ToRivetWebSocketClose,
) -> Result<v11::ToRivetWebSocketClose> {
	Ok(v11::ToRivetWebSocketClose {
		code: x.code,
		reason: x.reason,
		hibernate: x.hibernate,
	})
}

pub fn convert_to_rivet_tunnel_message_kind_v10_to_v11(
	x: v10::ToRivetTunnelMessageKind,
) -> Result<v11::ToRivetTunnelMessageKind> {
	Ok(match x {
		v10::ToRivetTunnelMessageKind::ToRivetResponseStart(v) => {
			v11::ToRivetTunnelMessageKind::ToRivetResponseStart(
				convert_to_rivet_response_start_v10_to_v11(v)?,
			)
		}
		v10::ToRivetTunnelMessageKind::ToRivetResponseChunk(v) => {
			v11::ToRivetTunnelMessageKind::ToRivetResponseChunk(
				convert_to_rivet_response_chunk_v10_to_v11(v)?,
			)
		}
		v10::ToRivetTunnelMessageKind::ToRivetResponseAbort(v) => {
			v11::ToRivetTunnelMessageKind::ToRivetResponseAbort(
				convert_to_rivet_response_abort_v10_to_v11(v)?,
			)
		}
		v10::ToRivetTunnelMessageKind::ToRivetRequestBodyWindowUpdate(v) => {
			v11::ToRivetTunnelMessageKind::ToRivetRequestBodyWindowUpdate(
				convert_to_rivet_request_body_window_update_v10_to_v11(v)?,
			)
		}
		v10::ToRivetTunnelMessageKind::ToRivetRequestBodyCancel => {
			v11::ToRivetTunnelMessageKind::ToRivetRequestBodyCancel
		}
		v10::ToRivetTunnelMessageKind::ToRivetWebSocketOpen(v) => {
			v11::ToRivetTunnelMessageKind::ToRivetWebSocketOpen(
				convert_to_rivet_web_socket_open_v10_to_v11(v)?,
			)
		}
		v10::ToRivetTunnelMessageKind::ToRivetWebSocketMessage(v) => {
			v11::ToRivetTunnelMessageKind::ToRivetWebSocketMessage(
				convert_to_rivet_web_socket_message_v10_to_v11(v)?,
			)
		}
		v10::ToRivetTunnelMessageKind::ToRivetWebSocketMessageAck(v) => {
			v11::ToRivetTunnelMessageKind::ToRivetWebSocketMessageAck(
				convert_to_rivet_web_socket_message_ack_v10_to_v11(v)?,
			)
		}
		v10::ToRivetTunnelMessageKind::ToRivetWebSocketClose(v) => {
			v11::ToRivetTunnelMessageKind::ToRivetWebSocketClose(
				convert_to_rivet_web_socket_close_v10_to_v11(v)?,
			)
		}
	})
}

pub fn convert_to_rivet_tunnel_message_v10_to_v11(
	x: v10::ToRivetTunnelMessage,
) -> Result<v11::ToRivetTunnelMessage> {
	Ok(v11::ToRivetTunnelMessage {
		message_id: convert_message_id_v10_to_v11(x.message_id)?,
		message_kind: convert_to_rivet_tunnel_message_kind_v10_to_v11(x.message_kind)?,
	})
}

pub fn convert_to_envoy_tunnel_message_kind_v10_to_v11(
	x: v10::ToEnvoyTunnelMessageKind,
) -> Result<v11::ToEnvoyTunnelMessageKind> {
	Ok(match x {
		v10::ToEnvoyTunnelMessageKind::ToEnvoyRequestStart(v) => {
			v11::ToEnvoyTunnelMessageKind::ToEnvoyRequestStart(
				convert_to_envoy_request_start_v10_to_v11(v)?,
			)
		}
		v10::ToEnvoyTunnelMessageKind::ToEnvoyRequestChunk(v) => {
			v11::ToEnvoyTunnelMessageKind::ToEnvoyRequestChunk(
				convert_to_envoy_request_chunk_v10_to_v11(v)?,
			)
		}
		v10::ToEnvoyTunnelMessageKind::ToEnvoyRequestAbort(v) => {
			v11::ToEnvoyTunnelMessageKind::ToEnvoyRequestAbort(
				convert_to_envoy_request_abort_v10_to_v11(v)?,
			)
		}
		v10::ToEnvoyTunnelMessageKind::ToEnvoyRequestBodyCancel => {
			v11::ToEnvoyTunnelMessageKind::ToEnvoyRequestBodyCancel
		}
		v10::ToEnvoyTunnelMessageKind::ToEnvoyResponseBodyWindowUpdate(v) => {
			v11::ToEnvoyTunnelMessageKind::ToEnvoyResponseBodyWindowUpdate(
				convert_to_envoy_response_body_window_update_v10_to_v11(v)?,
			)
		}
		v10::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketOpen(v) => {
			v11::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketOpen(
				convert_to_envoy_web_socket_open_v10_to_v11(v)?,
			)
		}
		v10::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketMessage(v) => {
			v11::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketMessage(
				convert_to_envoy_web_socket_message_v10_to_v11(v)?,
			)
		}
		v10::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketClose(v) => {
			v11::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketClose(
				convert_to_envoy_web_socket_close_v10_to_v11(v)?,
			)
		}
	})
}

pub fn convert_to_envoy_tunnel_message_v10_to_v11(
	x: v10::ToEnvoyTunnelMessage,
) -> Result<v11::ToEnvoyTunnelMessage> {
	Ok(v11::ToEnvoyTunnelMessage {
		message_id: convert_message_id_v10_to_v11(x.message_id)?,
		message_kind: convert_to_envoy_tunnel_message_kind_v10_to_v11(x.message_kind)?,
	})
}

pub fn convert_to_envoy_ping_v10_to_v11(x: v10::ToEnvoyPing) -> Result<v11::ToEnvoyPing> {
	Ok(v11::ToEnvoyPing { ts: x.ts })
}

pub fn convert_to_rivet_metadata_v10_to_v11(
	x: v10::ToRivetMetadata,
) -> Result<v11::ToRivetMetadata> {
	Ok(v11::ToRivetMetadata {
		prepopulate_actor_names: x
			.prepopulate_actor_names
			.map(|v| {
				v.into_iter()
					.map(|(k, v)| -> Result<_> { Ok((k, convert_actor_name_v10_to_v11(v)?)) })
					.collect::<Result<_>>()
			})
			.transpose()?,
		metadata: x.metadata,
	})
}

pub fn convert_to_rivet_events_v10_to_v11(x: v10::ToRivetEvents) -> Result<v11::ToRivetEvents> {
	Ok(x.into_iter()
		.map(|v| convert_event_wrapper_v10_to_v11(v))
		.collect::<Result<Vec<_>>>()?)
}

pub fn convert_to_rivet_ack_commands_v10_to_v11(
	x: v10::ToRivetAckCommands,
) -> Result<v11::ToRivetAckCommands> {
	Ok(v11::ToRivetAckCommands {
		last_command_checkpoints: x
			.last_command_checkpoints
			.into_iter()
			.map(|v| convert_actor_checkpoint_v10_to_v11(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_to_rivet_pong_v10_to_v11(x: v10::ToRivetPong) -> Result<v11::ToRivetPong> {
	Ok(v11::ToRivetPong { ts: x.ts })
}

pub fn convert_to_rivet_kv_request_v10_to_v11(
	x: v10::ToRivetKvRequest,
) -> Result<v11::ToRivetKvRequest> {
	Ok(v11::ToRivetKvRequest {
		actor_id: x.actor_id,
		request_id: x.request_id,
		data: convert_kv_request_data_v10_to_v11(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_get_pages_request_v10_to_v11(
	x: v10::ToRivetSqliteGetPagesRequest,
) -> Result<v11::ToRivetSqliteGetPagesRequest> {
	Ok(v11::ToRivetSqliteGetPagesRequest {
		request_id: x.request_id,
		data: convert_sqlite_get_pages_request_v10_to_v11(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_commit_request_v10_to_v11(
	x: v10::ToRivetSqliteCommitRequest,
) -> Result<v11::ToRivetSqliteCommitRequest> {
	Ok(v11::ToRivetSqliteCommitRequest {
		request_id: x.request_id,
		data: convert_sqlite_commit_request_v10_to_v11(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_commit_stage_begin_request_v10_to_v11(
	x: v10::ToRivetSqliteCommitStageBeginRequest,
) -> Result<v11::ToRivetSqliteCommitStageBeginRequest> {
	Ok(v11::ToRivetSqliteCommitStageBeginRequest {
		request_id: x.request_id,
		data: convert_sqlite_commit_stage_begin_request_v10_to_v11(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_commit_stage_segment_request_v10_to_v11(
	x: v10::ToRivetSqliteCommitStageSegmentRequest,
) -> Result<v11::ToRivetSqliteCommitStageSegmentRequest> {
	Ok(v11::ToRivetSqliteCommitStageSegmentRequest {
		request_id: x.request_id,
		data: convert_sqlite_commit_stage_segment_request_v10_to_v11(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_commit_finalize_request_v10_to_v11(
	x: v10::ToRivetSqliteCommitFinalizeRequest,
) -> Result<v11::ToRivetSqliteCommitFinalizeRequest> {
	Ok(v11::ToRivetSqliteCommitFinalizeRequest {
		request_id: x.request_id,
		data: convert_sqlite_commit_finalize_request_v10_to_v11(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_exec_request_v10_to_v11(
	x: v10::ToRivetSqliteExecRequest,
) -> Result<v11::ToRivetSqliteExecRequest> {
	Ok(v11::ToRivetSqliteExecRequest {
		request_id: x.request_id,
		data: convert_sqlite_exec_request_v10_to_v11(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_execute_request_v10_to_v11(
	x: v10::ToRivetSqliteExecuteRequest,
) -> Result<v11::ToRivetSqliteExecuteRequest> {
	Ok(v11::ToRivetSqliteExecuteRequest {
		request_id: x.request_id,
		data: convert_sqlite_execute_request_v10_to_v11(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_execute_batch_request_v10_to_v11(
	x: v10::ToRivetSqliteExecuteBatchRequest,
) -> Result<v11::ToRivetSqliteExecuteBatchRequest> {
	Ok(v11::ToRivetSqliteExecuteBatchRequest {
		request_id: x.request_id,
		data: convert_sqlite_execute_batch_request_v10_to_v11(x.data)?,
	})
}

pub fn convert_to_rivet_v10_to_v11(x: v10::ToRivet) -> Result<v11::ToRivet> {
	Ok(match x {
		v10::ToRivet::ToRivetMetadata(v) => {
			v11::ToRivet::ToRivetMetadata(convert_to_rivet_metadata_v10_to_v11(v)?)
		}
		v10::ToRivet::ToRivetEvents(v) => {
			v11::ToRivet::ToRivetEvents(convert_to_rivet_events_v10_to_v11(v)?)
		}
		v10::ToRivet::ToRivetAckCommands(v) => {
			v11::ToRivet::ToRivetAckCommands(convert_to_rivet_ack_commands_v10_to_v11(v)?)
		}
		v10::ToRivet::ToRivetStopping => v11::ToRivet::ToRivetStopping,
		v10::ToRivet::ToRivetPong(v) => {
			v11::ToRivet::ToRivetPong(convert_to_rivet_pong_v10_to_v11(v)?)
		}
		v10::ToRivet::ToRivetKvRequest(v) => {
			v11::ToRivet::ToRivetKvRequest(convert_to_rivet_kv_request_v10_to_v11(v)?)
		}
		v10::ToRivet::ToRivetTunnelMessage(v) => {
			v11::ToRivet::ToRivetTunnelMessage(convert_to_rivet_tunnel_message_v10_to_v11(v)?)
		}
		v10::ToRivet::ToRivetSqliteGetPagesRequest(v) => {
			v11::ToRivet::ToRivetSqliteGetPagesRequest(
				convert_to_rivet_sqlite_get_pages_request_v10_to_v11(v)?,
			)
		}
		v10::ToRivet::ToRivetSqliteCommitRequest(v) => v11::ToRivet::ToRivetSqliteCommitRequest(
			convert_to_rivet_sqlite_commit_request_v10_to_v11(v)?,
		),
		v10::ToRivet::ToRivetSqliteCommitStageBeginRequest(v) => {
			v11::ToRivet::ToRivetSqliteCommitStageBeginRequest(
				convert_to_rivet_sqlite_commit_stage_begin_request_v10_to_v11(v)?,
			)
		}
		v10::ToRivet::ToRivetSqliteCommitStageSegmentRequest(v) => {
			v11::ToRivet::ToRivetSqliteCommitStageSegmentRequest(
				convert_to_rivet_sqlite_commit_stage_segment_request_v10_to_v11(v)?,
			)
		}
		v10::ToRivet::ToRivetSqliteCommitFinalizeRequest(v) => {
			v11::ToRivet::ToRivetSqliteCommitFinalizeRequest(
				convert_to_rivet_sqlite_commit_finalize_request_v10_to_v11(v)?,
			)
		}
		v10::ToRivet::ToRivetSqliteExecRequest(v) => v11::ToRivet::ToRivetSqliteExecRequest(
			convert_to_rivet_sqlite_exec_request_v10_to_v11(v)?,
		),
		v10::ToRivet::ToRivetSqliteExecuteRequest(v) => v11::ToRivet::ToRivetSqliteExecuteRequest(
			convert_to_rivet_sqlite_execute_request_v10_to_v11(v)?,
		),
		v10::ToRivet::ToRivetSqliteExecuteBatchRequest(v) => {
			v11::ToRivet::ToRivetSqliteExecuteBatchRequest(
				convert_to_rivet_sqlite_execute_batch_request_v10_to_v11(v)?,
			)
		}
	})
}

pub fn convert_protocol_metadata_v10_to_v11(
	x: v10::ProtocolMetadata,
) -> Result<v11::ProtocolMetadata> {
	Ok(v11::ProtocolMetadata {
		envoy_lost_threshold: x.envoy_lost_threshold,
		actor_stop_threshold: x.actor_stop_threshold,
		max_response_payload_size: x.max_response_payload_size,
		envoy_drain_period: x.envoy_drain_period,
		// Nothing upgrades an init: an engine encodes it at the envoy's version, and an engine
		// that speaks only v10 refuses a v11 envoy at connect.
		alarm_ack_timeout: 0,
	})
}

pub fn convert_to_envoy_init_v10_to_v11(x: v10::ToEnvoyInit) -> Result<v11::ToEnvoyInit> {
	Ok(v11::ToEnvoyInit {
		metadata: convert_protocol_metadata_v10_to_v11(x.metadata)?,
	})
}

pub fn convert_to_envoy_commands_v10_to_v11(
	x: v10::ToEnvoyCommands,
) -> Result<v11::ToEnvoyCommands> {
	Ok(x.into_iter()
		.map(|v| convert_command_wrapper_v10_to_v11(v))
		.collect::<Result<Vec<_>>>()?)
}

pub fn convert_to_envoy_ack_events_v10_to_v11(
	x: v10::ToEnvoyAckEvents,
) -> Result<v11::ToEnvoyAckEvents> {
	Ok(v11::ToEnvoyAckEvents {
		last_event_checkpoints: x
			.last_event_checkpoints
			.into_iter()
			.map(|v| convert_actor_checkpoint_v10_to_v11(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_to_envoy_kv_response_v10_to_v11(
	x: v10::ToEnvoyKvResponse,
) -> Result<v11::ToEnvoyKvResponse> {
	Ok(v11::ToEnvoyKvResponse {
		request_id: x.request_id,
		data: convert_kv_response_data_v10_to_v11(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_get_pages_response_v10_to_v11(
	x: v10::ToEnvoySqliteGetPagesResponse,
) -> Result<v11::ToEnvoySqliteGetPagesResponse> {
	Ok(v11::ToEnvoySqliteGetPagesResponse {
		request_id: x.request_id,
		data: convert_sqlite_get_pages_response_v10_to_v11(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_commit_response_v10_to_v11(
	x: v10::ToEnvoySqliteCommitResponse,
) -> Result<v11::ToEnvoySqliteCommitResponse> {
	Ok(v11::ToEnvoySqliteCommitResponse {
		request_id: x.request_id,
		data: convert_sqlite_commit_response_v10_to_v11(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_commit_stage_begin_response_v10_to_v11(
	x: v10::ToEnvoySqliteCommitStageBeginResponse,
) -> Result<v11::ToEnvoySqliteCommitStageBeginResponse> {
	Ok(v11::ToEnvoySqliteCommitStageBeginResponse {
		request_id: x.request_id,
		data: convert_sqlite_commit_stage_begin_response_v10_to_v11(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_commit_stage_segment_response_v10_to_v11(
	x: v10::ToEnvoySqliteCommitStageSegmentResponse,
) -> Result<v11::ToEnvoySqliteCommitStageSegmentResponse> {
	Ok(v11::ToEnvoySqliteCommitStageSegmentResponse {
		request_id: x.request_id,
		data: convert_sqlite_commit_stage_segment_response_v10_to_v11(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_commit_finalize_response_v10_to_v11(
	x: v10::ToEnvoySqliteCommitFinalizeResponse,
) -> Result<v11::ToEnvoySqliteCommitFinalizeResponse> {
	Ok(v11::ToEnvoySqliteCommitFinalizeResponse {
		request_id: x.request_id,
		data: convert_sqlite_commit_finalize_response_v10_to_v11(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_exec_response_v10_to_v11(
	x: v10::ToEnvoySqliteExecResponse,
) -> Result<v11::ToEnvoySqliteExecResponse> {
	Ok(v11::ToEnvoySqliteExecResponse {
		request_id: x.request_id,
		data: convert_sqlite_exec_response_v10_to_v11(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_execute_response_v10_to_v11(
	x: v10::ToEnvoySqliteExecuteResponse,
) -> Result<v11::ToEnvoySqliteExecuteResponse> {
	Ok(v11::ToEnvoySqliteExecuteResponse {
		request_id: x.request_id,
		data: convert_sqlite_execute_response_v10_to_v11(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_execute_batch_response_v10_to_v11(
	x: v10::ToEnvoySqliteExecuteBatchResponse,
) -> Result<v11::ToEnvoySqliteExecuteBatchResponse> {
	Ok(v11::ToEnvoySqliteExecuteBatchResponse {
		request_id: x.request_id,
		data: convert_sqlite_execute_batch_response_v10_to_v11(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_prove_tail_v10_to_v11(
	x: v10::ToEnvoySqliteProveTail,
) -> Result<v11::ToEnvoySqliteProveTail> {
	Ok(v11::ToEnvoySqliteProveTail {
		actor_id: x.actor_id,
		generation: x.generation,
	})
}

pub fn convert_to_envoy_pre_connect_v10_to_v11(
	x: v10::ToEnvoyPreConnect,
) -> Result<v11::ToEnvoyPreConnect> {
	Ok(v11::ToEnvoyPreConnect {
		worker_id: x.worker_id,
		envoy_connections: x.envoy_connections,
	})
}

pub fn convert_to_envoy_v10_to_v11(x: v10::ToEnvoy) -> Result<v11::ToEnvoy> {
	Ok(match x {
		v10::ToEnvoy::ToEnvoyInit(v) => {
			v11::ToEnvoy::ToEnvoyInit(convert_to_envoy_init_v10_to_v11(v)?)
		}
		v10::ToEnvoy::ToEnvoyCommands(v) => {
			v11::ToEnvoy::ToEnvoyCommands(convert_to_envoy_commands_v10_to_v11(v)?)
		}
		v10::ToEnvoy::ToEnvoyAckEvents(v) => {
			v11::ToEnvoy::ToEnvoyAckEvents(convert_to_envoy_ack_events_v10_to_v11(v)?)
		}
		v10::ToEnvoy::ToEnvoyKvResponse(v) => {
			v11::ToEnvoy::ToEnvoyKvResponse(convert_to_envoy_kv_response_v10_to_v11(v)?)
		}
		v10::ToEnvoy::ToEnvoyTunnelMessage(v) => {
			v11::ToEnvoy::ToEnvoyTunnelMessage(convert_to_envoy_tunnel_message_v10_to_v11(v)?)
		}
		v10::ToEnvoy::ToEnvoyPing(v) => {
			v11::ToEnvoy::ToEnvoyPing(convert_to_envoy_ping_v10_to_v11(v)?)
		}
		v10::ToEnvoy::ToEnvoySqliteGetPagesResponse(v) => {
			v11::ToEnvoy::ToEnvoySqliteGetPagesResponse(
				convert_to_envoy_sqlite_get_pages_response_v10_to_v11(v)?,
			)
		}
		v10::ToEnvoy::ToEnvoySqliteCommitResponse(v) => v11::ToEnvoy::ToEnvoySqliteCommitResponse(
			convert_to_envoy_sqlite_commit_response_v10_to_v11(v)?,
		),
		v10::ToEnvoy::ToEnvoySqliteCommitStageBeginResponse(v) => {
			v11::ToEnvoy::ToEnvoySqliteCommitStageBeginResponse(
				convert_to_envoy_sqlite_commit_stage_begin_response_v10_to_v11(v)?,
			)
		}
		v10::ToEnvoy::ToEnvoySqliteCommitStageSegmentResponse(v) => {
			v11::ToEnvoy::ToEnvoySqliteCommitStageSegmentResponse(
				convert_to_envoy_sqlite_commit_stage_segment_response_v10_to_v11(v)?,
			)
		}
		v10::ToEnvoy::ToEnvoySqliteCommitFinalizeResponse(v) => {
			v11::ToEnvoy::ToEnvoySqliteCommitFinalizeResponse(
				convert_to_envoy_sqlite_commit_finalize_response_v10_to_v11(v)?,
			)
		}
		v10::ToEnvoy::ToEnvoySqliteExecResponse(v) => v11::ToEnvoy::ToEnvoySqliteExecResponse(
			convert_to_envoy_sqlite_exec_response_v10_to_v11(v)?,
		),
		v10::ToEnvoy::ToEnvoySqliteExecuteResponse(v) => {
			v11::ToEnvoy::ToEnvoySqliteExecuteResponse(
				convert_to_envoy_sqlite_execute_response_v10_to_v11(v)?,
			)
		}
		v10::ToEnvoy::ToEnvoySqliteExecuteBatchResponse(v) => {
			v11::ToEnvoy::ToEnvoySqliteExecuteBatchResponse(
				convert_to_envoy_sqlite_execute_batch_response_v10_to_v11(v)?,
			)
		}
		v10::ToEnvoy::ToEnvoySqliteProveTail(v) => {
			v11::ToEnvoy::ToEnvoySqliteProveTail(convert_to_envoy_sqlite_prove_tail_v10_to_v11(v)?)
		}
		v10::ToEnvoy::ToEnvoyPreConnect(v) => {
			v11::ToEnvoy::ToEnvoyPreConnect(convert_to_envoy_pre_connect_v10_to_v11(v)?)
		}
	})
}

pub fn convert_to_envoy_conn_ping_v10_to_v11(
	x: v10::ToEnvoyConnPing,
) -> Result<v11::ToEnvoyConnPing> {
	Ok(v11::ToEnvoyConnPing {
		gateway_id: x.gateway_id,
		request_id: x.request_id,
		ts: x.ts,
	})
}

pub fn convert_to_envoy_conn_v10_to_v11(x: v10::ToEnvoyConn) -> Result<v11::ToEnvoyConn> {
	Ok(match x {
		v10::ToEnvoyConn::ToEnvoyConnPing(v) => {
			v11::ToEnvoyConn::ToEnvoyConnPing(convert_to_envoy_conn_ping_v10_to_v11(v)?)
		}
		v10::ToEnvoyConn::ToEnvoyConnClose => v11::ToEnvoyConn::ToEnvoyConnClose,
		v10::ToEnvoyConn::ToEnvoyCommands(v) => {
			v11::ToEnvoyConn::ToEnvoyCommands(convert_to_envoy_commands_v10_to_v11(v)?)
		}
		v10::ToEnvoyConn::ToEnvoyAckEvents(v) => {
			v11::ToEnvoyConn::ToEnvoyAckEvents(convert_to_envoy_ack_events_v10_to_v11(v)?)
		}
		v10::ToEnvoyConn::ToEnvoyTunnelMessage(v) => {
			v11::ToEnvoyConn::ToEnvoyTunnelMessage(convert_to_envoy_tunnel_message_v10_to_v11(v)?)
		}
	})
}

pub fn convert_to_gateway_pong_v10_to_v11(x: v10::ToGatewayPong) -> Result<v11::ToGatewayPong> {
	Ok(v11::ToGatewayPong {
		request_id: x.request_id,
		ts: x.ts,
	})
}

pub fn convert_to_gateway_v10_to_v11(x: v10::ToGateway) -> Result<v11::ToGateway> {
	Ok(match x {
		v10::ToGateway::ToGatewayPong(v) => {
			v11::ToGateway::ToGatewayPong(convert_to_gateway_pong_v10_to_v11(v)?)
		}
		v10::ToGateway::ToRivetTunnelMessage(v) => {
			v11::ToGateway::ToRivetTunnelMessage(convert_to_rivet_tunnel_message_v10_to_v11(v)?)
		}
	})
}

pub fn convert_to_outbound_actor_start_v10_to_v11(
	x: v10::ToOutboundActorStart,
) -> Result<v11::ToOutboundActorStart> {
	Ok(v11::ToOutboundActorStart {
		namespace_id: x.namespace_id,
		pool_name: x.pool_name,
		checkpoint: convert_actor_checkpoint_v10_to_v11(x.checkpoint)?,
		actor_config: convert_actor_config_v10_to_v11(x.actor_config)?,
	})
}

pub fn convert_to_outbound_v10_to_v11(x: v10::ToOutbound) -> Result<v11::ToOutbound> {
	Ok(match x {
		v10::ToOutbound::ToOutboundActorStart(v) => {
			v11::ToOutbound::ToOutboundActorStart(convert_to_outbound_actor_start_v10_to_v11(v)?)
		}
	})
}

pub fn convert_kv_metadata_v11_to_v10(x: v11::KvMetadata) -> Result<v10::KvMetadata> {
	Ok(v10::KvMetadata {
		version: x.version,
		update_ts: x.update_ts,
	})
}

pub fn convert_kv_list_range_query_v11_to_v10(
	x: v11::KvListRangeQuery,
) -> Result<v10::KvListRangeQuery> {
	Ok(v10::KvListRangeQuery {
		start: x.start,
		end: x.end,
		exclusive: x.exclusive,
	})
}

pub fn convert_kv_list_prefix_query_v11_to_v10(
	x: v11::KvListPrefixQuery,
) -> Result<v10::KvListPrefixQuery> {
	Ok(v10::KvListPrefixQuery { key: x.key })
}

pub fn convert_kv_list_query_v11_to_v10(x: v11::KvListQuery) -> Result<v10::KvListQuery> {
	Ok(match x {
		v11::KvListQuery::KvListAllQuery => v10::KvListQuery::KvListAllQuery,
		v11::KvListQuery::KvListRangeQuery(v) => {
			v10::KvListQuery::KvListRangeQuery(convert_kv_list_range_query_v11_to_v10(v)?)
		}
		v11::KvListQuery::KvListPrefixQuery(v) => {
			v10::KvListQuery::KvListPrefixQuery(convert_kv_list_prefix_query_v11_to_v10(v)?)
		}
	})
}

pub fn convert_kv_get_request_v11_to_v10(x: v11::KvGetRequest) -> Result<v10::KvGetRequest> {
	Ok(v10::KvGetRequest { keys: x.keys })
}

pub fn convert_kv_list_request_v11_to_v10(x: v11::KvListRequest) -> Result<v10::KvListRequest> {
	Ok(v10::KvListRequest {
		query: convert_kv_list_query_v11_to_v10(x.query)?,
		reverse: x.reverse,
		limit: x.limit,
	})
}

pub fn convert_kv_put_request_v11_to_v10(x: v11::KvPutRequest) -> Result<v10::KvPutRequest> {
	Ok(v10::KvPutRequest {
		keys: x.keys,
		values: x.values,
	})
}

pub fn convert_kv_delete_request_v11_to_v10(
	x: v11::KvDeleteRequest,
) -> Result<v10::KvDeleteRequest> {
	Ok(v10::KvDeleteRequest { keys: x.keys })
}

pub fn convert_kv_delete_range_request_v11_to_v10(
	x: v11::KvDeleteRangeRequest,
) -> Result<v10::KvDeleteRangeRequest> {
	Ok(v10::KvDeleteRangeRequest {
		start: x.start,
		end: x.end,
	})
}

pub fn convert_kv_error_response_v11_to_v10(
	x: v11::KvErrorResponse,
) -> Result<v10::KvErrorResponse> {
	Ok(v10::KvErrorResponse { message: x.message })
}

pub fn convert_kv_get_response_v11_to_v10(x: v11::KvGetResponse) -> Result<v10::KvGetResponse> {
	Ok(v10::KvGetResponse {
		keys: x.keys,
		values: x.values,
		metadata: x
			.metadata
			.into_iter()
			.map(|v| convert_kv_metadata_v11_to_v10(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_kv_list_response_v11_to_v10(x: v11::KvListResponse) -> Result<v10::KvListResponse> {
	Ok(v10::KvListResponse {
		keys: x.keys,
		values: x.values,
		metadata: x
			.metadata
			.into_iter()
			.map(|v| convert_kv_metadata_v11_to_v10(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_kv_request_data_v11_to_v10(x: v11::KvRequestData) -> Result<v10::KvRequestData> {
	Ok(match x {
		v11::KvRequestData::KvGetRequest(v) => {
			v10::KvRequestData::KvGetRequest(convert_kv_get_request_v11_to_v10(v)?)
		}
		v11::KvRequestData::KvListRequest(v) => {
			v10::KvRequestData::KvListRequest(convert_kv_list_request_v11_to_v10(v)?)
		}
		v11::KvRequestData::KvPutRequest(v) => {
			v10::KvRequestData::KvPutRequest(convert_kv_put_request_v11_to_v10(v)?)
		}
		v11::KvRequestData::KvDeleteRequest(v) => {
			v10::KvRequestData::KvDeleteRequest(convert_kv_delete_request_v11_to_v10(v)?)
		}
		v11::KvRequestData::KvDeleteRangeRequest(v) => {
			v10::KvRequestData::KvDeleteRangeRequest(convert_kv_delete_range_request_v11_to_v10(v)?)
		}
		v11::KvRequestData::KvDropRequest => v10::KvRequestData::KvDropRequest,
	})
}

pub fn convert_kv_response_data_v11_to_v10(x: v11::KvResponseData) -> Result<v10::KvResponseData> {
	Ok(match x {
		v11::KvResponseData::KvErrorResponse(v) => {
			v10::KvResponseData::KvErrorResponse(convert_kv_error_response_v11_to_v10(v)?)
		}
		v11::KvResponseData::KvGetResponse(v) => {
			v10::KvResponseData::KvGetResponse(convert_kv_get_response_v11_to_v10(v)?)
		}
		v11::KvResponseData::KvListResponse(v) => {
			v10::KvResponseData::KvListResponse(convert_kv_list_response_v11_to_v10(v)?)
		}
		v11::KvResponseData::KvPutResponse => v10::KvResponseData::KvPutResponse,
		v11::KvResponseData::KvDeleteResponse => v10::KvResponseData::KvDeleteResponse,
		v11::KvResponseData::KvDropResponse => v10::KvResponseData::KvDropResponse,
	})
}

pub fn convert_sqlite_dirty_page_v11_to_v10(
	x: v11::SqliteDirtyPage,
) -> Result<v10::SqliteDirtyPage> {
	Ok(v10::SqliteDirtyPage {
		pgno: x.pgno,
		bytes: x.bytes,
	})
}

pub fn convert_sqlite_fetched_page_v11_to_v10(
	x: v11::SqliteFetchedPage,
) -> Result<v10::SqliteFetchedPage> {
	Ok(v10::SqliteFetchedPage {
		pgno: x.pgno,
		bytes: x.bytes,
	})
}

pub fn convert_sqlite_get_pages_request_v11_to_v10(
	x: v11::SqliteGetPagesRequest,
) -> Result<v10::SqliteGetPagesRequest> {
	Ok(v10::SqliteGetPagesRequest {
		actor_id: x.actor_id,
		pgnos: x.pgnos,
		expected_generation: x.expected_generation,
		expected_head_txid: x.expected_head_txid,
	})
}

pub fn convert_sqlite_get_pages_ok_v11_to_v10(
	x: v11::SqliteGetPagesOk,
) -> Result<v10::SqliteGetPagesOk> {
	Ok(v10::SqliteGetPagesOk {
		pages: x
			.pages
			.into_iter()
			.map(|v| convert_sqlite_fetched_page_v11_to_v10(v))
			.collect::<Result<Vec<_>>>()?,
		head_txid: x.head_txid,
	})
}

pub fn convert_sqlite_error_response_v11_to_v10(
	x: v11::SqliteErrorResponse,
) -> Result<v10::SqliteErrorResponse> {
	Ok(v10::SqliteErrorResponse {
		group: x.group,
		code: x.code,
		message: x.message,
	})
}

pub fn convert_sqlite_get_pages_response_v11_to_v10(
	x: v11::SqliteGetPagesResponse,
) -> Result<v10::SqliteGetPagesResponse> {
	Ok(match x {
		v11::SqliteGetPagesResponse::SqliteGetPagesOk(v) => {
			v10::SqliteGetPagesResponse::SqliteGetPagesOk(convert_sqlite_get_pages_ok_v11_to_v10(
				v,
			)?)
		}
		v11::SqliteGetPagesResponse::SqliteErrorResponse(v) => {
			v10::SqliteGetPagesResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v11_to_v10(v)?,
			)
		}
	})
}

pub fn convert_sqlite_commit_request_v11_to_v10(
	x: v11::SqliteCommitRequest,
) -> Result<v10::SqliteCommitRequest> {
	Ok(v10::SqliteCommitRequest {
		actor_id: x.actor_id,
		dirty_pages: x
			.dirty_pages
			.into_iter()
			.map(|v| convert_sqlite_dirty_page_v11_to_v10(v))
			.collect::<Result<Vec<_>>>()?,
		db_size_pages: x.db_size_pages,
		now_ms: x.now_ms,
		expected_generation: x.expected_generation,
		expected_head_txid: x.expected_head_txid,
	})
}

pub fn convert_sqlite_commit_ok_v11_to_v10(x: v11::SqliteCommitOk) -> Result<v10::SqliteCommitOk> {
	Ok(v10::SqliteCommitOk {
		head_txid: x.head_txid,
	})
}

pub fn convert_sqlite_commit_response_v11_to_v10(
	x: v11::SqliteCommitResponse,
) -> Result<v10::SqliteCommitResponse> {
	Ok(match x {
		v11::SqliteCommitResponse::SqliteCommitOk(v) => {
			v10::SqliteCommitResponse::SqliteCommitOk(convert_sqlite_commit_ok_v11_to_v10(v)?)
		}
		v11::SqliteCommitResponse::SqliteErrorResponse(v) => {
			v10::SqliteCommitResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v11_to_v10(v)?,
			)
		}
	})
}

pub fn convert_sqlite_commit_stage_begin_request_v11_to_v10(
	x: v11::SqliteCommitStageBeginRequest,
) -> Result<v10::SqliteCommitStageBeginRequest> {
	Ok(v10::SqliteCommitStageBeginRequest {
		actor_id: x.actor_id,
		expected_generation: x.expected_generation,
		expected_head_txid: x.expected_head_txid,
	})
}

pub fn convert_sqlite_commit_stage_begin_ok_v11_to_v10(
	x: v11::SqliteCommitStageBeginOk,
) -> Result<v10::SqliteCommitStageBeginOk> {
	Ok(v10::SqliteCommitStageBeginOk { txid: x.txid })
}

pub fn convert_sqlite_commit_stage_begin_response_v11_to_v10(
	x: v11::SqliteCommitStageBeginResponse,
) -> Result<v10::SqliteCommitStageBeginResponse> {
	Ok(match x {
		v11::SqliteCommitStageBeginResponse::SqliteCommitStageBeginOk(v) => {
			v10::SqliteCommitStageBeginResponse::SqliteCommitStageBeginOk(
				convert_sqlite_commit_stage_begin_ok_v11_to_v10(v)?,
			)
		}
		v11::SqliteCommitStageBeginResponse::SqliteErrorResponse(v) => {
			v10::SqliteCommitStageBeginResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v11_to_v10(v)?,
			)
		}
	})
}

pub fn convert_sqlite_commit_stage_segment_request_v11_to_v10(
	x: v11::SqliteCommitStageSegmentRequest,
) -> Result<v10::SqliteCommitStageSegmentRequest> {
	Ok(v10::SqliteCommitStageSegmentRequest {
		actor_id: x.actor_id,
		expected_generation: x.expected_generation,
		txid: x.txid,
		first_pgno: x.first_pgno,
		dirty_pages: x
			.dirty_pages
			.into_iter()
			.map(|v| convert_sqlite_dirty_page_v11_to_v10(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_sqlite_commit_stage_segment_ok_v11_to_v10(
	x: v11::SqliteCommitStageSegmentOk,
) -> Result<v10::SqliteCommitStageSegmentOk> {
	Ok(v10::SqliteCommitStageSegmentOk {
		staged_bytes: x.staged_bytes,
	})
}

pub fn convert_sqlite_commit_stage_segment_response_v11_to_v10(
	x: v11::SqliteCommitStageSegmentResponse,
) -> Result<v10::SqliteCommitStageSegmentResponse> {
	Ok(match x {
		v11::SqliteCommitStageSegmentResponse::SqliteCommitStageSegmentOk(v) => {
			v10::SqliteCommitStageSegmentResponse::SqliteCommitStageSegmentOk(
				convert_sqlite_commit_stage_segment_ok_v11_to_v10(v)?,
			)
		}
		v11::SqliteCommitStageSegmentResponse::SqliteErrorResponse(v) => {
			v10::SqliteCommitStageSegmentResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v11_to_v10(v)?,
			)
		}
	})
}

pub fn convert_sqlite_commit_finalize_request_v11_to_v10(
	x: v11::SqliteCommitFinalizeRequest,
) -> Result<v10::SqliteCommitFinalizeRequest> {
	Ok(v10::SqliteCommitFinalizeRequest {
		actor_id: x.actor_id,
		expected_generation: x.expected_generation,
		txid: x.txid,
		new_db_size_pages: x.new_db_size_pages,
		now_ms: x.now_ms,
		segment_first_pgnos: x.segment_first_pgnos,
	})
}

pub fn convert_sqlite_commit_finalize_ok_v11_to_v10(
	x: v11::SqliteCommitFinalizeOk,
) -> Result<v10::SqliteCommitFinalizeOk> {
	Ok(v10::SqliteCommitFinalizeOk {
		head_txid: x.head_txid,
	})
}

pub fn convert_sqlite_commit_finalize_response_v11_to_v10(
	x: v11::SqliteCommitFinalizeResponse,
) -> Result<v10::SqliteCommitFinalizeResponse> {
	Ok(match x {
		v11::SqliteCommitFinalizeResponse::SqliteCommitFinalizeOk(v) => {
			v10::SqliteCommitFinalizeResponse::SqliteCommitFinalizeOk(
				convert_sqlite_commit_finalize_ok_v11_to_v10(v)?,
			)
		}
		v11::SqliteCommitFinalizeResponse::SqliteErrorResponse(v) => {
			v10::SqliteCommitFinalizeResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v11_to_v10(v)?,
			)
		}
	})
}

pub fn convert_sqlite_value_integer_v11_to_v10(
	x: v11::SqliteValueInteger,
) -> Result<v10::SqliteValueInteger> {
	Ok(v10::SqliteValueInteger { value: x.value })
}

pub fn convert_sqlite_value_float_v11_to_v10(
	x: v11::SqliteValueFloat,
) -> Result<v10::SqliteValueFloat> {
	Ok(v10::SqliteValueFloat { value: x.value })
}

pub fn convert_sqlite_value_text_v11_to_v10(
	x: v11::SqliteValueText,
) -> Result<v10::SqliteValueText> {
	Ok(v10::SqliteValueText { value: x.value })
}

pub fn convert_sqlite_value_blob_v11_to_v10(
	x: v11::SqliteValueBlob,
) -> Result<v10::SqliteValueBlob> {
	Ok(v10::SqliteValueBlob { value: x.value })
}

pub fn convert_sqlite_bind_param_v11_to_v10(
	x: v11::SqliteBindParam,
) -> Result<v10::SqliteBindParam> {
	Ok(match x {
		v11::SqliteBindParam::SqliteValueNull => v10::SqliteBindParam::SqliteValueNull,
		v11::SqliteBindParam::SqliteValueInteger(v) => {
			v10::SqliteBindParam::SqliteValueInteger(convert_sqlite_value_integer_v11_to_v10(v)?)
		}
		v11::SqliteBindParam::SqliteValueFloat(v) => {
			v10::SqliteBindParam::SqliteValueFloat(convert_sqlite_value_float_v11_to_v10(v)?)
		}
		v11::SqliteBindParam::SqliteValueText(v) => {
			v10::SqliteBindParam::SqliteValueText(convert_sqlite_value_text_v11_to_v10(v)?)
		}
		v11::SqliteBindParam::SqliteValueBlob(v) => {
			v10::SqliteBindParam::SqliteValueBlob(convert_sqlite_value_blob_v11_to_v10(v)?)
		}
	})
}

pub fn convert_sqlite_column_value_v11_to_v10(
	x: v11::SqliteColumnValue,
) -> Result<v10::SqliteColumnValue> {
	Ok(match x {
		v11::SqliteColumnValue::SqliteValueNull => v10::SqliteColumnValue::SqliteValueNull,
		v11::SqliteColumnValue::SqliteValueInteger(v) => {
			v10::SqliteColumnValue::SqliteValueInteger(convert_sqlite_value_integer_v11_to_v10(v)?)
		}
		v11::SqliteColumnValue::SqliteValueFloat(v) => {
			v10::SqliteColumnValue::SqliteValueFloat(convert_sqlite_value_float_v11_to_v10(v)?)
		}
		v11::SqliteColumnValue::SqliteValueText(v) => {
			v10::SqliteColumnValue::SqliteValueText(convert_sqlite_value_text_v11_to_v10(v)?)
		}
		v11::SqliteColumnValue::SqliteValueBlob(v) => {
			v10::SqliteColumnValue::SqliteValueBlob(convert_sqlite_value_blob_v11_to_v10(v)?)
		}
	})
}

pub fn convert_sqlite_query_result_v11_to_v10(
	x: v11::SqliteQueryResult,
) -> Result<v10::SqliteQueryResult> {
	Ok(v10::SqliteQueryResult {
		columns: x.columns,
		rows: x
			.rows
			.into_iter()
			.map(|v| {
				v.into_iter()
					.map(|v| convert_sqlite_column_value_v11_to_v10(v))
					.collect::<Result<Vec<_>>>()
			})
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_sqlite_execute_result_v11_to_v10(
	x: v11::SqliteExecuteResult,
) -> Result<v10::SqliteExecuteResult> {
	Ok(v10::SqliteExecuteResult {
		columns: x.columns,
		rows: x
			.rows
			.into_iter()
			.map(|v| {
				v.into_iter()
					.map(|v| convert_sqlite_column_value_v11_to_v10(v))
					.collect::<Result<Vec<_>>>()
			})
			.collect::<Result<Vec<_>>>()?,
		changes: x.changes,
		last_insert_row_id: x.last_insert_row_id,
	})
}

pub fn convert_sqlite_exec_request_v11_to_v10(
	x: v11::SqliteExecRequest,
) -> Result<v10::SqliteExecRequest> {
	Ok(v10::SqliteExecRequest {
		namespace_id: x.namespace_id,
		actor_id: x.actor_id,
		generation: x.generation,
		sql: x.sql,
	})
}

pub fn convert_sqlite_execute_request_v11_to_v10(
	x: v11::SqliteExecuteRequest,
) -> Result<v10::SqliteExecuteRequest> {
	Ok(v10::SqliteExecuteRequest {
		namespace_id: x.namespace_id,
		actor_id: x.actor_id,
		generation: x.generation,
		sql: x.sql,
		params: x
			.params
			.map(|v| {
				v.into_iter()
					.map(|v| convert_sqlite_bind_param_v11_to_v10(v))
					.collect::<Result<Vec<_>>>()
			})
			.transpose()?,
	})
}

pub fn convert_sqlite_batch_statement_v11_to_v10(
	x: v11::SqliteBatchStatement,
) -> Result<v10::SqliteBatchStatement> {
	Ok(v10::SqliteBatchStatement {
		sql: x.sql,
		params: x
			.params
			.map(|v| {
				v.into_iter()
					.map(|v| convert_sqlite_bind_param_v11_to_v10(v))
					.collect::<Result<Vec<_>>>()
			})
			.transpose()?,
	})
}

pub fn convert_sqlite_execute_batch_request_v11_to_v10(
	x: v11::SqliteExecuteBatchRequest,
) -> Result<v10::SqliteExecuteBatchRequest> {
	Ok(v10::SqliteExecuteBatchRequest {
		namespace_id: x.namespace_id,
		actor_id: x.actor_id,
		generation: x.generation,
		statements: x
			.statements
			.into_iter()
			.map(|v| convert_sqlite_batch_statement_v11_to_v10(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_sqlite_exec_ok_v11_to_v10(x: v11::SqliteExecOk) -> Result<v10::SqliteExecOk> {
	Ok(v10::SqliteExecOk {
		result: convert_sqlite_query_result_v11_to_v10(x.result)?,
	})
}

pub fn convert_sqlite_execute_ok_v11_to_v10(
	x: v11::SqliteExecuteOk,
) -> Result<v10::SqliteExecuteOk> {
	Ok(v10::SqliteExecuteOk {
		result: convert_sqlite_execute_result_v11_to_v10(x.result)?,
	})
}

pub fn convert_sqlite_execute_batch_ok_v11_to_v10(
	x: v11::SqliteExecuteBatchOk,
) -> Result<v10::SqliteExecuteBatchOk> {
	Ok(v10::SqliteExecuteBatchOk {
		results: x
			.results
			.into_iter()
			.map(|v| convert_sqlite_execute_result_v11_to_v10(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_sqlite_exec_response_v11_to_v10(
	x: v11::SqliteExecResponse,
) -> Result<v10::SqliteExecResponse> {
	Ok(match x {
		v11::SqliteExecResponse::SqliteExecOk(v) => {
			v10::SqliteExecResponse::SqliteExecOk(convert_sqlite_exec_ok_v11_to_v10(v)?)
		}
		v11::SqliteExecResponse::SqliteErrorResponse(v) => {
			v10::SqliteExecResponse::SqliteErrorResponse(convert_sqlite_error_response_v11_to_v10(
				v,
			)?)
		}
	})
}

pub fn convert_sqlite_execute_response_v11_to_v10(
	x: v11::SqliteExecuteResponse,
) -> Result<v10::SqliteExecuteResponse> {
	Ok(match x {
		v11::SqliteExecuteResponse::SqliteExecuteOk(v) => {
			v10::SqliteExecuteResponse::SqliteExecuteOk(convert_sqlite_execute_ok_v11_to_v10(v)?)
		}
		v11::SqliteExecuteResponse::SqliteErrorResponse(v) => {
			v10::SqliteExecuteResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v11_to_v10(v)?,
			)
		}
	})
}

pub fn convert_sqlite_execute_batch_response_v11_to_v10(
	x: v11::SqliteExecuteBatchResponse,
) -> Result<v10::SqliteExecuteBatchResponse> {
	Ok(match x {
		v11::SqliteExecuteBatchResponse::SqliteExecuteBatchOk(v) => {
			v10::SqliteExecuteBatchResponse::SqliteExecuteBatchOk(
				convert_sqlite_execute_batch_ok_v11_to_v10(v)?,
			)
		}
		v11::SqliteExecuteBatchResponse::SqliteErrorResponse(v) => {
			v10::SqliteExecuteBatchResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v11_to_v10(v)?,
			)
		}
	})
}

pub fn convert_stop_code_v11_to_v10(x: v11::StopCode) -> Result<v10::StopCode> {
	Ok(match x {
		v11::StopCode::Ok => v10::StopCode::Ok,
		v11::StopCode::Error => v10::StopCode::Error,
	})
}

pub fn convert_actor_name_v11_to_v10(x: v11::ActorName) -> Result<v10::ActorName> {
	Ok(v10::ActorName {
		metadata: x.metadata,
	})
}

pub fn convert_actor_config_v11_to_v10(x: v11::ActorConfig) -> Result<v10::ActorConfig> {
	Ok(v10::ActorConfig {
		name: x.name,
		key: x.key,
		create_ts: x.create_ts,
		input: x.input,
	})
}

pub fn convert_actor_checkpoint_v11_to_v10(
	x: v11::ActorCheckpoint,
) -> Result<v10::ActorCheckpoint> {
	Ok(v10::ActorCheckpoint {
		actor_id: x.actor_id,
		generation: x.generation,
		index: x.index,
	})
}

pub fn convert_actor_intent_v11_to_v10(x: v11::ActorIntent) -> Result<v10::ActorIntent> {
	Ok(match x {
		v11::ActorIntent::ActorIntentSleep => v10::ActorIntent::ActorIntentSleep,
		v11::ActorIntent::ActorIntentStop => v10::ActorIntent::ActorIntentStop,
	})
}

pub fn convert_actor_state_stopped_v11_to_v10(
	x: v11::ActorStateStopped,
) -> Result<v10::ActorStateStopped> {
	Ok(v10::ActorStateStopped {
		code: convert_stop_code_v11_to_v10(x.code)?,
		message: x.message,
	})
}

pub fn convert_actor_state_v11_to_v10(x: v11::ActorState) -> Result<v10::ActorState> {
	Ok(match x {
		v11::ActorState::ActorStateRunning => v10::ActorState::ActorStateRunning,
		v11::ActorState::ActorStateStopped(v) => {
			v10::ActorState::ActorStateStopped(convert_actor_state_stopped_v11_to_v10(v)?)
		}
	})
}

pub fn convert_event_actor_intent_v11_to_v10(
	x: v11::EventActorIntent,
) -> Result<v10::EventActorIntent> {
	Ok(v10::EventActorIntent {
		intent: convert_actor_intent_v11_to_v10(x.intent)?,
	})
}

pub fn convert_event_actor_state_update_v11_to_v10(
	x: v11::EventActorStateUpdate,
) -> Result<v10::EventActorStateUpdate> {
	Ok(v10::EventActorStateUpdate {
		state: convert_actor_state_v11_to_v10(x.state)?,
	})
}

pub fn convert_event_actor_set_alarm_v11_to_v10(
	x: v11::EventActorSetAlarm,
) -> Result<v10::EventActorSetAlarm> {
	Ok(v10::EventActorSetAlarm {
		alarm_ts: x.alarm_ts,
	})
}

pub fn convert_event_v11_to_v10(x: v11::Event) -> Result<v10::Event> {
	Ok(match x {
		v11::Event::EventActorIntent(v) => {
			v10::Event::EventActorIntent(convert_event_actor_intent_v11_to_v10(v)?)
		}
		v11::Event::EventActorStateUpdate(v) => {
			v10::Event::EventActorStateUpdate(convert_event_actor_state_update_v11_to_v10(v)?)
		}
		v11::Event::EventActorSetAlarm(v) => {
			v10::Event::EventActorSetAlarm(convert_event_actor_set_alarm_v11_to_v10(v)?)
		}
		v11::Event::EventActorAckAlarm(_) => {
			bail!("envoy protocol v10 cannot carry an alarm ack")
		}
		v11::Event::EventActorAlarmProgress => {
			bail!("envoy protocol v10 cannot carry alarm progress")
		}
	})
}

pub fn convert_event_wrapper_v11_to_v10(x: v11::EventWrapper) -> Result<v10::EventWrapper> {
	Ok(v10::EventWrapper {
		checkpoint: convert_actor_checkpoint_v11_to_v10(x.checkpoint)?,
		inner: convert_event_v11_to_v10(x.inner)?,
	})
}

pub fn convert_preloaded_kv_entry_v11_to_v10(
	x: v11::PreloadedKvEntry,
) -> Result<v10::PreloadedKvEntry> {
	Ok(v10::PreloadedKvEntry {
		key: x.key,
		value: x.value,
		metadata: convert_kv_metadata_v11_to_v10(x.metadata)?,
	})
}

pub fn convert_preloaded_kv_v11_to_v10(x: v11::PreloadedKv) -> Result<v10::PreloadedKv> {
	Ok(v10::PreloadedKv {
		entries: x
			.entries
			.into_iter()
			.map(|v| convert_preloaded_kv_entry_v11_to_v10(v))
			.collect::<Result<Vec<_>>>()?,
		requested_get_keys: x.requested_get_keys,
		requested_prefixes: x.requested_prefixes,
	})
}

pub fn convert_hibernating_request_v11_to_v10(
	x: v11::HibernatingRequest,
) -> Result<v10::HibernatingRequest> {
	Ok(v10::HibernatingRequest {
		gateway_id: x.gateway_id,
		request_id: x.request_id,
	})
}

pub fn convert_actor_fork_link_v11_to_v10(x: v11::ActorForkLink) -> Result<v10::ActorForkLink> {
	Ok(v10::ActorForkLink {
		actor_id: x.actor_id,
		key: x.key,
		forked_at: x.forked_at,
	})
}

pub fn convert_actor_fork_v11_to_v10(x: v11::ActorFork) -> Result<v10::ActorFork> {
	Ok(v10::ActorFork {
		fork_id: x.fork_id,
		actor_id: x.actor_id,
		key: x.key,
		forked_at: x.forked_at,
		chain: x
			.chain
			.into_iter()
			.map(|v| convert_actor_fork_link_v11_to_v10(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_command_start_actor_v11_to_v10(
	x: v11::CommandStartActor,
) -> Result<v10::CommandStartActor> {
	Ok(v10::CommandStartActor {
		config: convert_actor_config_v11_to_v10(x.config)?,
		hibernating_requests: x
			.hibernating_requests
			.into_iter()
			.map(|v| convert_hibernating_request_v11_to_v10(v))
			.collect::<Result<Vec<_>>>()?,
		preloaded_kv: x
			.preloaded_kv
			.map(|v| convert_preloaded_kv_v11_to_v10(v))
			.transpose()?,
		fork: x
			.fork
			.map(|v| convert_actor_fork_v11_to_v10(v))
			.transpose()?,
	})
}

pub fn convert_stop_actor_reason_v11_to_v10(
	x: v11::StopActorReason,
) -> Result<v10::StopActorReason> {
	Ok(match x {
		v11::StopActorReason::SleepIntent => v10::StopActorReason::SleepIntent,
		v11::StopActorReason::StopIntent => v10::StopActorReason::StopIntent,
		v11::StopActorReason::Destroy => v10::StopActorReason::Destroy,
		v11::StopActorReason::GoingAway => v10::StopActorReason::GoingAway,
		v11::StopActorReason::Lost => v10::StopActorReason::Lost,
	})
}

pub fn convert_command_stop_actor_v11_to_v10(
	x: v11::CommandStopActor,
) -> Result<v10::CommandStopActor> {
	Ok(v10::CommandStopActor {
		reason: convert_stop_actor_reason_v11_to_v10(x.reason)?,
	})
}

pub fn convert_command_v11_to_v10(x: v11::Command) -> Result<v10::Command> {
	Ok(match x {
		v11::Command::CommandStartActor(v) => {
			v10::Command::CommandStartActor(convert_command_start_actor_v11_to_v10(v)?)
		}
		v11::Command::CommandStopActor(v) => {
			v10::Command::CommandStopActor(convert_command_stop_actor_v11_to_v10(v)?)
		}
	})
}

pub fn convert_command_wrapper_v11_to_v10(x: v11::CommandWrapper) -> Result<v10::CommandWrapper> {
	Ok(v10::CommandWrapper {
		checkpoint: convert_actor_checkpoint_v11_to_v10(x.checkpoint)?,
		inner: convert_command_v11_to_v10(x.inner)?,
		group: x.group,
	})
}

pub fn convert_actor_command_key_data_v11_to_v10(
	x: v11::ActorCommandKeyData,
) -> Result<v10::ActorCommandKeyData> {
	Ok(match x {
		v11::ActorCommandKeyData::CommandStartActor(v) => {
			v10::ActorCommandKeyData::CommandStartActor(convert_command_start_actor_v11_to_v10(v)?)
		}
		v11::ActorCommandKeyData::CommandStopActor(v) => {
			v10::ActorCommandKeyData::CommandStopActor(convert_command_stop_actor_v11_to_v10(v)?)
		}
	})
}

pub fn convert_message_id_v11_to_v10(x: v11::MessageId) -> Result<v10::MessageId> {
	Ok(v10::MessageId {
		gateway_id: x.gateway_id,
		request_id: x.request_id,
		message_index: x.message_index,
	})
}

pub fn convert_to_envoy_request_start_v11_to_v10(
	x: v11::ToEnvoyRequestStart,
) -> Result<v10::ToEnvoyRequestStart> {
	Ok(v10::ToEnvoyRequestStart {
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

pub fn convert_to_envoy_request_chunk_v11_to_v10(
	x: v11::ToEnvoyRequestChunk,
) -> Result<v10::ToEnvoyRequestChunk> {
	Ok(v10::ToEnvoyRequestChunk {
		body: x.body,
		finish: x.finish,
	})
}

pub fn convert_to_rivet_request_body_window_update_v11_to_v10(
	x: v11::ToRivetRequestBodyWindowUpdate,
) -> Result<v10::ToRivetRequestBodyWindowUpdate> {
	Ok(v10::ToRivetRequestBodyWindowUpdate {
		consumed_bytes: x.consumed_bytes,
	})
}

pub fn convert_http_stream_abort_reason_kind_v11_to_v10(
	x: v11::HttpStreamAbortReasonKind,
) -> Result<v10::HttpStreamAbortReasonKind> {
	Ok(match x {
		v11::HttpStreamAbortReasonKind::Unknown => v10::HttpStreamAbortReasonKind::Unknown,
		v11::HttpStreamAbortReasonKind::Cancelled => v10::HttpStreamAbortReasonKind::Cancelled,
		v11::HttpStreamAbortReasonKind::HandlerError => {
			v10::HttpStreamAbortReasonKind::HandlerError
		}
		v11::HttpStreamAbortReasonKind::InternalError => {
			v10::HttpStreamAbortReasonKind::InternalError
		}
	})
}

pub fn convert_http_stream_abort_reason_v11_to_v10(
	x: v11::HttpStreamAbortReason,
) -> Result<v10::HttpStreamAbortReason> {
	Ok(v10::HttpStreamAbortReason {
		kind: convert_http_stream_abort_reason_kind_v11_to_v10(x.kind)?,
		detail: x.detail,
	})
}

pub fn convert_to_envoy_request_abort_v11_to_v10(
	x: v11::ToEnvoyRequestAbort,
) -> Result<v10::ToEnvoyRequestAbort> {
	Ok(v10::ToEnvoyRequestAbort {
		actor_id: x.actor_id,
		actor_generation: x.actor_generation,
		reason: convert_http_stream_abort_reason_v11_to_v10(x.reason)?,
	})
}

pub fn convert_to_rivet_response_start_v11_to_v10(
	x: v11::ToRivetResponseStart,
) -> Result<v10::ToRivetResponseStart> {
	Ok(v10::ToRivetResponseStart {
		status: x.status,
		headers: x.headers,
		body: x.body,
		stream: x.stream,
	})
}

pub fn convert_to_rivet_response_chunk_v11_to_v10(
	x: v11::ToRivetResponseChunk,
) -> Result<v10::ToRivetResponseChunk> {
	Ok(v10::ToRivetResponseChunk {
		body: x.body,
		finish: x.finish,
	})
}

pub fn convert_to_envoy_response_body_window_update_v11_to_v10(
	x: v11::ToEnvoyResponseBodyWindowUpdate,
) -> Result<v10::ToEnvoyResponseBodyWindowUpdate> {
	Ok(v10::ToEnvoyResponseBodyWindowUpdate {
		consumed_bytes: x.consumed_bytes,
	})
}

pub fn convert_to_rivet_response_abort_v11_to_v10(
	x: v11::ToRivetResponseAbort,
) -> Result<v10::ToRivetResponseAbort> {
	Ok(v10::ToRivetResponseAbort {
		reason: convert_http_stream_abort_reason_v11_to_v10(x.reason)?,
	})
}

pub fn convert_to_envoy_web_socket_open_v11_to_v10(
	x: v11::ToEnvoyWebSocketOpen,
) -> Result<v10::ToEnvoyWebSocketOpen> {
	Ok(v10::ToEnvoyWebSocketOpen {
		actor_id: x.actor_id,
		actor_generation: x.actor_generation,
		path: x.path,
		headers: x.headers,
		group: x.group,
	})
}

pub fn convert_to_envoy_web_socket_message_v11_to_v10(
	x: v11::ToEnvoyWebSocketMessage,
) -> Result<v10::ToEnvoyWebSocketMessage> {
	Ok(v10::ToEnvoyWebSocketMessage {
		data: x.data,
		binary: x.binary,
	})
}

pub fn convert_to_envoy_web_socket_close_v11_to_v10(
	x: v11::ToEnvoyWebSocketClose,
) -> Result<v10::ToEnvoyWebSocketClose> {
	Ok(v10::ToEnvoyWebSocketClose {
		code: x.code,
		reason: x.reason,
	})
}

pub fn convert_to_rivet_web_socket_open_v11_to_v10(
	x: v11::ToRivetWebSocketOpen,
) -> Result<v10::ToRivetWebSocketOpen> {
	Ok(v10::ToRivetWebSocketOpen {
		can_hibernate: x.can_hibernate,
	})
}

pub fn convert_to_rivet_web_socket_message_v11_to_v10(
	x: v11::ToRivetWebSocketMessage,
) -> Result<v10::ToRivetWebSocketMessage> {
	Ok(v10::ToRivetWebSocketMessage {
		data: x.data,
		binary: x.binary,
	})
}

pub fn convert_to_rivet_web_socket_message_ack_v11_to_v10(
	x: v11::ToRivetWebSocketMessageAck,
) -> Result<v10::ToRivetWebSocketMessageAck> {
	Ok(v10::ToRivetWebSocketMessageAck { index: x.index })
}

pub fn convert_to_rivet_web_socket_close_v11_to_v10(
	x: v11::ToRivetWebSocketClose,
) -> Result<v10::ToRivetWebSocketClose> {
	Ok(v10::ToRivetWebSocketClose {
		code: x.code,
		reason: x.reason,
		hibernate: x.hibernate,
	})
}

pub fn convert_to_rivet_tunnel_message_kind_v11_to_v10(
	x: v11::ToRivetTunnelMessageKind,
) -> Result<v10::ToRivetTunnelMessageKind> {
	Ok(match x {
		v11::ToRivetTunnelMessageKind::ToRivetResponseStart(v) => {
			v10::ToRivetTunnelMessageKind::ToRivetResponseStart(
				convert_to_rivet_response_start_v11_to_v10(v)?,
			)
		}
		v11::ToRivetTunnelMessageKind::ToRivetResponseChunk(v) => {
			v10::ToRivetTunnelMessageKind::ToRivetResponseChunk(
				convert_to_rivet_response_chunk_v11_to_v10(v)?,
			)
		}
		v11::ToRivetTunnelMessageKind::ToRivetResponseAbort(v) => {
			v10::ToRivetTunnelMessageKind::ToRivetResponseAbort(
				convert_to_rivet_response_abort_v11_to_v10(v)?,
			)
		}
		v11::ToRivetTunnelMessageKind::ToRivetRequestBodyWindowUpdate(v) => {
			v10::ToRivetTunnelMessageKind::ToRivetRequestBodyWindowUpdate(
				convert_to_rivet_request_body_window_update_v11_to_v10(v)?,
			)
		}
		v11::ToRivetTunnelMessageKind::ToRivetRequestBodyCancel => {
			v10::ToRivetTunnelMessageKind::ToRivetRequestBodyCancel
		}
		v11::ToRivetTunnelMessageKind::ToRivetWebSocketOpen(v) => {
			v10::ToRivetTunnelMessageKind::ToRivetWebSocketOpen(
				convert_to_rivet_web_socket_open_v11_to_v10(v)?,
			)
		}
		v11::ToRivetTunnelMessageKind::ToRivetWebSocketMessage(v) => {
			v10::ToRivetTunnelMessageKind::ToRivetWebSocketMessage(
				convert_to_rivet_web_socket_message_v11_to_v10(v)?,
			)
		}
		v11::ToRivetTunnelMessageKind::ToRivetWebSocketMessageAck(v) => {
			v10::ToRivetTunnelMessageKind::ToRivetWebSocketMessageAck(
				convert_to_rivet_web_socket_message_ack_v11_to_v10(v)?,
			)
		}
		v11::ToRivetTunnelMessageKind::ToRivetWebSocketClose(v) => {
			v10::ToRivetTunnelMessageKind::ToRivetWebSocketClose(
				convert_to_rivet_web_socket_close_v11_to_v10(v)?,
			)
		}
	})
}

pub fn convert_to_rivet_tunnel_message_v11_to_v10(
	x: v11::ToRivetTunnelMessage,
) -> Result<v10::ToRivetTunnelMessage> {
	Ok(v10::ToRivetTunnelMessage {
		message_id: convert_message_id_v11_to_v10(x.message_id)?,
		message_kind: convert_to_rivet_tunnel_message_kind_v11_to_v10(x.message_kind)?,
	})
}

pub fn convert_to_envoy_tunnel_message_kind_v11_to_v10(
	x: v11::ToEnvoyTunnelMessageKind,
) -> Result<v10::ToEnvoyTunnelMessageKind> {
	Ok(match x {
		v11::ToEnvoyTunnelMessageKind::ToEnvoyRequestStart(v) => {
			v10::ToEnvoyTunnelMessageKind::ToEnvoyRequestStart(
				convert_to_envoy_request_start_v11_to_v10(v)?,
			)
		}
		v11::ToEnvoyTunnelMessageKind::ToEnvoyRequestChunk(v) => {
			v10::ToEnvoyTunnelMessageKind::ToEnvoyRequestChunk(
				convert_to_envoy_request_chunk_v11_to_v10(v)?,
			)
		}
		v11::ToEnvoyTunnelMessageKind::ToEnvoyRequestAbort(v) => {
			v10::ToEnvoyTunnelMessageKind::ToEnvoyRequestAbort(
				convert_to_envoy_request_abort_v11_to_v10(v)?,
			)
		}
		v11::ToEnvoyTunnelMessageKind::ToEnvoyRequestBodyCancel => {
			v10::ToEnvoyTunnelMessageKind::ToEnvoyRequestBodyCancel
		}
		v11::ToEnvoyTunnelMessageKind::ToEnvoyResponseBodyWindowUpdate(v) => {
			v10::ToEnvoyTunnelMessageKind::ToEnvoyResponseBodyWindowUpdate(
				convert_to_envoy_response_body_window_update_v11_to_v10(v)?,
			)
		}
		v11::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketOpen(v) => {
			v10::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketOpen(
				convert_to_envoy_web_socket_open_v11_to_v10(v)?,
			)
		}
		v11::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketMessage(v) => {
			v10::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketMessage(
				convert_to_envoy_web_socket_message_v11_to_v10(v)?,
			)
		}
		v11::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketClose(v) => {
			v10::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketClose(
				convert_to_envoy_web_socket_close_v11_to_v10(v)?,
			)
		}
	})
}

pub fn convert_to_envoy_tunnel_message_v11_to_v10(
	x: v11::ToEnvoyTunnelMessage,
) -> Result<v10::ToEnvoyTunnelMessage> {
	Ok(v10::ToEnvoyTunnelMessage {
		message_id: convert_message_id_v11_to_v10(x.message_id)?,
		message_kind: convert_to_envoy_tunnel_message_kind_v11_to_v10(x.message_kind)?,
	})
}

pub fn convert_to_envoy_ping_v11_to_v10(x: v11::ToEnvoyPing) -> Result<v10::ToEnvoyPing> {
	Ok(v10::ToEnvoyPing { ts: x.ts })
}

pub fn convert_to_rivet_metadata_v11_to_v10(
	x: v11::ToRivetMetadata,
) -> Result<v10::ToRivetMetadata> {
	Ok(v10::ToRivetMetadata {
		prepopulate_actor_names: x
			.prepopulate_actor_names
			.map(|v| {
				v.into_iter()
					.map(|(k, v)| -> Result<_> { Ok((k, convert_actor_name_v11_to_v10(v)?)) })
					.collect::<Result<_>>()
			})
			.transpose()?,
		metadata: x.metadata,
	})
}

pub fn convert_to_rivet_events_v11_to_v10(x: v11::ToRivetEvents) -> Result<v10::ToRivetEvents> {
	Ok(x.into_iter()
		.map(|v| convert_event_wrapper_v11_to_v10(v))
		.collect::<Result<Vec<_>>>()?)
}

pub fn convert_to_rivet_ack_commands_v11_to_v10(
	x: v11::ToRivetAckCommands,
) -> Result<v10::ToRivetAckCommands> {
	Ok(v10::ToRivetAckCommands {
		last_command_checkpoints: x
			.last_command_checkpoints
			.into_iter()
			.map(|v| convert_actor_checkpoint_v11_to_v10(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_to_rivet_pong_v11_to_v10(x: v11::ToRivetPong) -> Result<v10::ToRivetPong> {
	Ok(v10::ToRivetPong { ts: x.ts })
}

pub fn convert_to_rivet_kv_request_v11_to_v10(
	x: v11::ToRivetKvRequest,
) -> Result<v10::ToRivetKvRequest> {
	Ok(v10::ToRivetKvRequest {
		actor_id: x.actor_id,
		request_id: x.request_id,
		data: convert_kv_request_data_v11_to_v10(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_get_pages_request_v11_to_v10(
	x: v11::ToRivetSqliteGetPagesRequest,
) -> Result<v10::ToRivetSqliteGetPagesRequest> {
	Ok(v10::ToRivetSqliteGetPagesRequest {
		request_id: x.request_id,
		data: convert_sqlite_get_pages_request_v11_to_v10(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_commit_request_v11_to_v10(
	x: v11::ToRivetSqliteCommitRequest,
) -> Result<v10::ToRivetSqliteCommitRequest> {
	Ok(v10::ToRivetSqliteCommitRequest {
		request_id: x.request_id,
		data: convert_sqlite_commit_request_v11_to_v10(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_commit_stage_begin_request_v11_to_v10(
	x: v11::ToRivetSqliteCommitStageBeginRequest,
) -> Result<v10::ToRivetSqliteCommitStageBeginRequest> {
	Ok(v10::ToRivetSqliteCommitStageBeginRequest {
		request_id: x.request_id,
		data: convert_sqlite_commit_stage_begin_request_v11_to_v10(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_commit_stage_segment_request_v11_to_v10(
	x: v11::ToRivetSqliteCommitStageSegmentRequest,
) -> Result<v10::ToRivetSqliteCommitStageSegmentRequest> {
	Ok(v10::ToRivetSqliteCommitStageSegmentRequest {
		request_id: x.request_id,
		data: convert_sqlite_commit_stage_segment_request_v11_to_v10(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_commit_finalize_request_v11_to_v10(
	x: v11::ToRivetSqliteCommitFinalizeRequest,
) -> Result<v10::ToRivetSqliteCommitFinalizeRequest> {
	Ok(v10::ToRivetSqliteCommitFinalizeRequest {
		request_id: x.request_id,
		data: convert_sqlite_commit_finalize_request_v11_to_v10(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_exec_request_v11_to_v10(
	x: v11::ToRivetSqliteExecRequest,
) -> Result<v10::ToRivetSqliteExecRequest> {
	Ok(v10::ToRivetSqliteExecRequest {
		request_id: x.request_id,
		data: convert_sqlite_exec_request_v11_to_v10(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_execute_request_v11_to_v10(
	x: v11::ToRivetSqliteExecuteRequest,
) -> Result<v10::ToRivetSqliteExecuteRequest> {
	Ok(v10::ToRivetSqliteExecuteRequest {
		request_id: x.request_id,
		data: convert_sqlite_execute_request_v11_to_v10(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_execute_batch_request_v11_to_v10(
	x: v11::ToRivetSqliteExecuteBatchRequest,
) -> Result<v10::ToRivetSqliteExecuteBatchRequest> {
	Ok(v10::ToRivetSqliteExecuteBatchRequest {
		request_id: x.request_id,
		data: convert_sqlite_execute_batch_request_v11_to_v10(x.data)?,
	})
}

pub fn convert_to_rivet_v11_to_v10(x: v11::ToRivet) -> Result<v10::ToRivet> {
	Ok(match x {
		v11::ToRivet::ToRivetMetadata(v) => {
			v10::ToRivet::ToRivetMetadata(convert_to_rivet_metadata_v11_to_v10(v)?)
		}
		v11::ToRivet::ToRivetEvents(v) => {
			v10::ToRivet::ToRivetEvents(convert_to_rivet_events_v11_to_v10(v)?)
		}
		v11::ToRivet::ToRivetAckCommands(v) => {
			v10::ToRivet::ToRivetAckCommands(convert_to_rivet_ack_commands_v11_to_v10(v)?)
		}
		v11::ToRivet::ToRivetStopping => v10::ToRivet::ToRivetStopping,
		v11::ToRivet::ToRivetPong(v) => {
			v10::ToRivet::ToRivetPong(convert_to_rivet_pong_v11_to_v10(v)?)
		}
		v11::ToRivet::ToRivetKvRequest(v) => {
			v10::ToRivet::ToRivetKvRequest(convert_to_rivet_kv_request_v11_to_v10(v)?)
		}
		v11::ToRivet::ToRivetTunnelMessage(v) => {
			v10::ToRivet::ToRivetTunnelMessage(convert_to_rivet_tunnel_message_v11_to_v10(v)?)
		}
		v11::ToRivet::ToRivetSqliteGetPagesRequest(v) => {
			v10::ToRivet::ToRivetSqliteGetPagesRequest(
				convert_to_rivet_sqlite_get_pages_request_v11_to_v10(v)?,
			)
		}
		v11::ToRivet::ToRivetSqliteCommitRequest(v) => v10::ToRivet::ToRivetSqliteCommitRequest(
			convert_to_rivet_sqlite_commit_request_v11_to_v10(v)?,
		),
		v11::ToRivet::ToRivetSqliteCommitStageBeginRequest(v) => {
			v10::ToRivet::ToRivetSqliteCommitStageBeginRequest(
				convert_to_rivet_sqlite_commit_stage_begin_request_v11_to_v10(v)?,
			)
		}
		v11::ToRivet::ToRivetSqliteCommitStageSegmentRequest(v) => {
			v10::ToRivet::ToRivetSqliteCommitStageSegmentRequest(
				convert_to_rivet_sqlite_commit_stage_segment_request_v11_to_v10(v)?,
			)
		}
		v11::ToRivet::ToRivetSqliteCommitFinalizeRequest(v) => {
			v10::ToRivet::ToRivetSqliteCommitFinalizeRequest(
				convert_to_rivet_sqlite_commit_finalize_request_v11_to_v10(v)?,
			)
		}
		v11::ToRivet::ToRivetSqliteExecRequest(v) => v10::ToRivet::ToRivetSqliteExecRequest(
			convert_to_rivet_sqlite_exec_request_v11_to_v10(v)?,
		),
		v11::ToRivet::ToRivetSqliteExecuteRequest(v) => v10::ToRivet::ToRivetSqliteExecuteRequest(
			convert_to_rivet_sqlite_execute_request_v11_to_v10(v)?,
		),
		v11::ToRivet::ToRivetSqliteExecuteBatchRequest(v) => {
			v10::ToRivet::ToRivetSqliteExecuteBatchRequest(
				convert_to_rivet_sqlite_execute_batch_request_v11_to_v10(v)?,
			)
		}
	})
}

pub fn convert_protocol_metadata_v11_to_v10(
	x: v11::ProtocolMetadata,
) -> Result<v10::ProtocolMetadata> {
	Ok(v10::ProtocolMetadata {
		envoy_lost_threshold: x.envoy_lost_threshold,
		actor_stop_threshold: x.actor_stop_threshold,
		max_response_payload_size: x.max_response_payload_size,
		envoy_drain_period: x.envoy_drain_period,
	})
}

pub fn convert_to_envoy_init_v11_to_v10(x: v11::ToEnvoyInit) -> Result<v10::ToEnvoyInit> {
	Ok(v10::ToEnvoyInit {
		metadata: convert_protocol_metadata_v11_to_v10(x.metadata)?,
	})
}

pub fn convert_to_envoy_commands_v11_to_v10(
	x: v11::ToEnvoyCommands,
) -> Result<v10::ToEnvoyCommands> {
	Ok(x.into_iter()
		.map(|v| convert_command_wrapper_v11_to_v10(v))
		.collect::<Result<Vec<_>>>()?)
}

pub fn convert_to_envoy_ack_events_v11_to_v10(
	x: v11::ToEnvoyAckEvents,
) -> Result<v10::ToEnvoyAckEvents> {
	Ok(v10::ToEnvoyAckEvents {
		last_event_checkpoints: x
			.last_event_checkpoints
			.into_iter()
			.map(|v| convert_actor_checkpoint_v11_to_v10(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_to_envoy_kv_response_v11_to_v10(
	x: v11::ToEnvoyKvResponse,
) -> Result<v10::ToEnvoyKvResponse> {
	Ok(v10::ToEnvoyKvResponse {
		request_id: x.request_id,
		data: convert_kv_response_data_v11_to_v10(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_get_pages_response_v11_to_v10(
	x: v11::ToEnvoySqliteGetPagesResponse,
) -> Result<v10::ToEnvoySqliteGetPagesResponse> {
	Ok(v10::ToEnvoySqliteGetPagesResponse {
		request_id: x.request_id,
		data: convert_sqlite_get_pages_response_v11_to_v10(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_commit_response_v11_to_v10(
	x: v11::ToEnvoySqliteCommitResponse,
) -> Result<v10::ToEnvoySqliteCommitResponse> {
	Ok(v10::ToEnvoySqliteCommitResponse {
		request_id: x.request_id,
		data: convert_sqlite_commit_response_v11_to_v10(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_commit_stage_begin_response_v11_to_v10(
	x: v11::ToEnvoySqliteCommitStageBeginResponse,
) -> Result<v10::ToEnvoySqliteCommitStageBeginResponse> {
	Ok(v10::ToEnvoySqliteCommitStageBeginResponse {
		request_id: x.request_id,
		data: convert_sqlite_commit_stage_begin_response_v11_to_v10(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_commit_stage_segment_response_v11_to_v10(
	x: v11::ToEnvoySqliteCommitStageSegmentResponse,
) -> Result<v10::ToEnvoySqliteCommitStageSegmentResponse> {
	Ok(v10::ToEnvoySqliteCommitStageSegmentResponse {
		request_id: x.request_id,
		data: convert_sqlite_commit_stage_segment_response_v11_to_v10(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_commit_finalize_response_v11_to_v10(
	x: v11::ToEnvoySqliteCommitFinalizeResponse,
) -> Result<v10::ToEnvoySqliteCommitFinalizeResponse> {
	Ok(v10::ToEnvoySqliteCommitFinalizeResponse {
		request_id: x.request_id,
		data: convert_sqlite_commit_finalize_response_v11_to_v10(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_exec_response_v11_to_v10(
	x: v11::ToEnvoySqliteExecResponse,
) -> Result<v10::ToEnvoySqliteExecResponse> {
	Ok(v10::ToEnvoySqliteExecResponse {
		request_id: x.request_id,
		data: convert_sqlite_exec_response_v11_to_v10(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_execute_response_v11_to_v10(
	x: v11::ToEnvoySqliteExecuteResponse,
) -> Result<v10::ToEnvoySqliteExecuteResponse> {
	Ok(v10::ToEnvoySqliteExecuteResponse {
		request_id: x.request_id,
		data: convert_sqlite_execute_response_v11_to_v10(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_execute_batch_response_v11_to_v10(
	x: v11::ToEnvoySqliteExecuteBatchResponse,
) -> Result<v10::ToEnvoySqliteExecuteBatchResponse> {
	Ok(v10::ToEnvoySqliteExecuteBatchResponse {
		request_id: x.request_id,
		data: convert_sqlite_execute_batch_response_v11_to_v10(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_prove_tail_v11_to_v10(
	x: v11::ToEnvoySqliteProveTail,
) -> Result<v10::ToEnvoySqliteProveTail> {
	Ok(v10::ToEnvoySqliteProveTail {
		actor_id: x.actor_id,
		generation: x.generation,
	})
}

pub fn convert_to_envoy_pre_connect_v11_to_v10(
	x: v11::ToEnvoyPreConnect,
) -> Result<v10::ToEnvoyPreConnect> {
	Ok(v10::ToEnvoyPreConnect {
		worker_id: x.worker_id,
		envoy_connections: x.envoy_connections,
	})
}

pub fn convert_to_envoy_v11_to_v10(x: v11::ToEnvoy) -> Result<v10::ToEnvoy> {
	Ok(match x {
		v11::ToEnvoy::ToEnvoyInit(v) => {
			v10::ToEnvoy::ToEnvoyInit(convert_to_envoy_init_v11_to_v10(v)?)
		}
		v11::ToEnvoy::ToEnvoyCommands(v) => {
			v10::ToEnvoy::ToEnvoyCommands(convert_to_envoy_commands_v11_to_v10(v)?)
		}
		v11::ToEnvoy::ToEnvoyAckEvents(v) => {
			v10::ToEnvoy::ToEnvoyAckEvents(convert_to_envoy_ack_events_v11_to_v10(v)?)
		}
		v11::ToEnvoy::ToEnvoyKvResponse(v) => {
			v10::ToEnvoy::ToEnvoyKvResponse(convert_to_envoy_kv_response_v11_to_v10(v)?)
		}
		v11::ToEnvoy::ToEnvoyTunnelMessage(v) => {
			v10::ToEnvoy::ToEnvoyTunnelMessage(convert_to_envoy_tunnel_message_v11_to_v10(v)?)
		}
		v11::ToEnvoy::ToEnvoyPing(v) => {
			v10::ToEnvoy::ToEnvoyPing(convert_to_envoy_ping_v11_to_v10(v)?)
		}
		v11::ToEnvoy::ToEnvoySqliteGetPagesResponse(v) => {
			v10::ToEnvoy::ToEnvoySqliteGetPagesResponse(
				convert_to_envoy_sqlite_get_pages_response_v11_to_v10(v)?,
			)
		}
		v11::ToEnvoy::ToEnvoySqliteCommitResponse(v) => v10::ToEnvoy::ToEnvoySqliteCommitResponse(
			convert_to_envoy_sqlite_commit_response_v11_to_v10(v)?,
		),
		v11::ToEnvoy::ToEnvoySqliteCommitStageBeginResponse(v) => {
			v10::ToEnvoy::ToEnvoySqliteCommitStageBeginResponse(
				convert_to_envoy_sqlite_commit_stage_begin_response_v11_to_v10(v)?,
			)
		}
		v11::ToEnvoy::ToEnvoySqliteCommitStageSegmentResponse(v) => {
			v10::ToEnvoy::ToEnvoySqliteCommitStageSegmentResponse(
				convert_to_envoy_sqlite_commit_stage_segment_response_v11_to_v10(v)?,
			)
		}
		v11::ToEnvoy::ToEnvoySqliteCommitFinalizeResponse(v) => {
			v10::ToEnvoy::ToEnvoySqliteCommitFinalizeResponse(
				convert_to_envoy_sqlite_commit_finalize_response_v11_to_v10(v)?,
			)
		}
		v11::ToEnvoy::ToEnvoySqliteExecResponse(v) => v10::ToEnvoy::ToEnvoySqliteExecResponse(
			convert_to_envoy_sqlite_exec_response_v11_to_v10(v)?,
		),
		v11::ToEnvoy::ToEnvoySqliteExecuteResponse(v) => {
			v10::ToEnvoy::ToEnvoySqliteExecuteResponse(
				convert_to_envoy_sqlite_execute_response_v11_to_v10(v)?,
			)
		}
		v11::ToEnvoy::ToEnvoySqliteExecuteBatchResponse(v) => {
			v10::ToEnvoy::ToEnvoySqliteExecuteBatchResponse(
				convert_to_envoy_sqlite_execute_batch_response_v11_to_v10(v)?,
			)
		}
		v11::ToEnvoy::ToEnvoySqliteProveTail(v) => {
			v10::ToEnvoy::ToEnvoySqliteProveTail(convert_to_envoy_sqlite_prove_tail_v11_to_v10(v)?)
		}
		v11::ToEnvoy::ToEnvoyPreConnect(v) => {
			v10::ToEnvoy::ToEnvoyPreConnect(convert_to_envoy_pre_connect_v11_to_v10(v)?)
		}
	})
}

pub fn convert_to_envoy_conn_ping_v11_to_v10(
	x: v11::ToEnvoyConnPing,
) -> Result<v10::ToEnvoyConnPing> {
	Ok(v10::ToEnvoyConnPing {
		gateway_id: x.gateway_id,
		request_id: x.request_id,
		ts: x.ts,
	})
}

pub fn convert_to_envoy_conn_v11_to_v10(x: v11::ToEnvoyConn) -> Result<v10::ToEnvoyConn> {
	Ok(match x {
		v11::ToEnvoyConn::ToEnvoyConnPing(v) => {
			v10::ToEnvoyConn::ToEnvoyConnPing(convert_to_envoy_conn_ping_v11_to_v10(v)?)
		}
		v11::ToEnvoyConn::ToEnvoyConnClose => v10::ToEnvoyConn::ToEnvoyConnClose,
		v11::ToEnvoyConn::ToEnvoyCommands(v) => {
			v10::ToEnvoyConn::ToEnvoyCommands(convert_to_envoy_commands_v11_to_v10(v)?)
		}
		v11::ToEnvoyConn::ToEnvoyAckEvents(v) => {
			v10::ToEnvoyConn::ToEnvoyAckEvents(convert_to_envoy_ack_events_v11_to_v10(v)?)
		}
		v11::ToEnvoyConn::ToEnvoyTunnelMessage(v) => {
			v10::ToEnvoyConn::ToEnvoyTunnelMessage(convert_to_envoy_tunnel_message_v11_to_v10(v)?)
		}
	})
}

pub fn convert_to_gateway_pong_v11_to_v10(x: v11::ToGatewayPong) -> Result<v10::ToGatewayPong> {
	Ok(v10::ToGatewayPong {
		request_id: x.request_id,
		ts: x.ts,
	})
}

pub fn convert_to_gateway_v11_to_v10(x: v11::ToGateway) -> Result<v10::ToGateway> {
	Ok(match x {
		v11::ToGateway::ToGatewayPong(v) => {
			v10::ToGateway::ToGatewayPong(convert_to_gateway_pong_v11_to_v10(v)?)
		}
		v11::ToGateway::ToRivetTunnelMessage(v) => {
			v10::ToGateway::ToRivetTunnelMessage(convert_to_rivet_tunnel_message_v11_to_v10(v)?)
		}
	})
}

pub fn convert_to_outbound_actor_start_v11_to_v10(
	x: v11::ToOutboundActorStart,
) -> Result<v10::ToOutboundActorStart> {
	Ok(v10::ToOutboundActorStart {
		namespace_id: x.namespace_id,
		pool_name: x.pool_name,
		checkpoint: convert_actor_checkpoint_v11_to_v10(x.checkpoint)?,
		actor_config: convert_actor_config_v11_to_v10(x.actor_config)?,
	})
}

pub fn convert_to_outbound_v11_to_v10(x: v11::ToOutbound) -> Result<v10::ToOutbound> {
	Ok(match x {
		v11::ToOutbound::ToOutboundActorStart(v) => {
			v10::ToOutbound::ToOutboundActorStart(convert_to_outbound_actor_start_v11_to_v10(v)?)
		}
	})
}
