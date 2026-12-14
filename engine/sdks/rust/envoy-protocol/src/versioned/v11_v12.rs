//! Converters between envoy protocol v11 and v12. v12 adds the envoy's hosted actor count to
//! `ToRivetMetadata` and `ToRivetPong`, which a v11 message upgrades with zero and a downgrade
//! drops; every other type is unchanged and is copied field by field.

use anyhow::Result;

use crate::generated::{v11, v12};

pub fn convert_kv_metadata_v11_to_v12(x: v11::KvMetadata) -> Result<v12::KvMetadata> {
	Ok(v12::KvMetadata {
		version: x.version,
		update_ts: x.update_ts,
	})
}

pub fn convert_kv_list_range_query_v11_to_v12(
	x: v11::KvListRangeQuery,
) -> Result<v12::KvListRangeQuery> {
	Ok(v12::KvListRangeQuery {
		start: x.start,
		end: x.end,
		exclusive: x.exclusive,
	})
}

pub fn convert_kv_list_prefix_query_v11_to_v12(
	x: v11::KvListPrefixQuery,
) -> Result<v12::KvListPrefixQuery> {
	Ok(v12::KvListPrefixQuery { key: x.key })
}

pub fn convert_kv_list_query_v11_to_v12(x: v11::KvListQuery) -> Result<v12::KvListQuery> {
	Ok(match x {
		v11::KvListQuery::KvListAllQuery => v12::KvListQuery::KvListAllQuery,
		v11::KvListQuery::KvListRangeQuery(v) => {
			v12::KvListQuery::KvListRangeQuery(convert_kv_list_range_query_v11_to_v12(v)?)
		}
		v11::KvListQuery::KvListPrefixQuery(v) => {
			v12::KvListQuery::KvListPrefixQuery(convert_kv_list_prefix_query_v11_to_v12(v)?)
		}
	})
}

pub fn convert_kv_get_request_v11_to_v12(x: v11::KvGetRequest) -> Result<v12::KvGetRequest> {
	Ok(v12::KvGetRequest { keys: x.keys })
}

pub fn convert_kv_list_request_v11_to_v12(x: v11::KvListRequest) -> Result<v12::KvListRequest> {
	Ok(v12::KvListRequest {
		query: convert_kv_list_query_v11_to_v12(x.query)?,
		reverse: x.reverse,
		limit: x.limit,
	})
}

pub fn convert_kv_put_request_v11_to_v12(x: v11::KvPutRequest) -> Result<v12::KvPutRequest> {
	Ok(v12::KvPutRequest {
		keys: x.keys,
		values: x.values,
	})
}

pub fn convert_kv_delete_request_v11_to_v12(
	x: v11::KvDeleteRequest,
) -> Result<v12::KvDeleteRequest> {
	Ok(v12::KvDeleteRequest { keys: x.keys })
}

pub fn convert_kv_delete_range_request_v11_to_v12(
	x: v11::KvDeleteRangeRequest,
) -> Result<v12::KvDeleteRangeRequest> {
	Ok(v12::KvDeleteRangeRequest {
		start: x.start,
		end: x.end,
	})
}

pub fn convert_kv_error_response_v11_to_v12(
	x: v11::KvErrorResponse,
) -> Result<v12::KvErrorResponse> {
	Ok(v12::KvErrorResponse { message: x.message })
}

pub fn convert_kv_get_response_v11_to_v12(x: v11::KvGetResponse) -> Result<v12::KvGetResponse> {
	Ok(v12::KvGetResponse {
		keys: x.keys,
		values: x.values,
		metadata: x
			.metadata
			.into_iter()
			.map(|v| convert_kv_metadata_v11_to_v12(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_kv_list_response_v11_to_v12(x: v11::KvListResponse) -> Result<v12::KvListResponse> {
	Ok(v12::KvListResponse {
		keys: x.keys,
		values: x.values,
		metadata: x
			.metadata
			.into_iter()
			.map(|v| convert_kv_metadata_v11_to_v12(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_kv_request_data_v11_to_v12(x: v11::KvRequestData) -> Result<v12::KvRequestData> {
	Ok(match x {
		v11::KvRequestData::KvGetRequest(v) => {
			v12::KvRequestData::KvGetRequest(convert_kv_get_request_v11_to_v12(v)?)
		}
		v11::KvRequestData::KvListRequest(v) => {
			v12::KvRequestData::KvListRequest(convert_kv_list_request_v11_to_v12(v)?)
		}
		v11::KvRequestData::KvPutRequest(v) => {
			v12::KvRequestData::KvPutRequest(convert_kv_put_request_v11_to_v12(v)?)
		}
		v11::KvRequestData::KvDeleteRequest(v) => {
			v12::KvRequestData::KvDeleteRequest(convert_kv_delete_request_v11_to_v12(v)?)
		}
		v11::KvRequestData::KvDeleteRangeRequest(v) => {
			v12::KvRequestData::KvDeleteRangeRequest(convert_kv_delete_range_request_v11_to_v12(v)?)
		}
		v11::KvRequestData::KvDropRequest => v12::KvRequestData::KvDropRequest,
	})
}

pub fn convert_kv_response_data_v11_to_v12(x: v11::KvResponseData) -> Result<v12::KvResponseData> {
	Ok(match x {
		v11::KvResponseData::KvErrorResponse(v) => {
			v12::KvResponseData::KvErrorResponse(convert_kv_error_response_v11_to_v12(v)?)
		}
		v11::KvResponseData::KvGetResponse(v) => {
			v12::KvResponseData::KvGetResponse(convert_kv_get_response_v11_to_v12(v)?)
		}
		v11::KvResponseData::KvListResponse(v) => {
			v12::KvResponseData::KvListResponse(convert_kv_list_response_v11_to_v12(v)?)
		}
		v11::KvResponseData::KvPutResponse => v12::KvResponseData::KvPutResponse,
		v11::KvResponseData::KvDeleteResponse => v12::KvResponseData::KvDeleteResponse,
		v11::KvResponseData::KvDropResponse => v12::KvResponseData::KvDropResponse,
	})
}

pub fn convert_sqlite_dirty_page_v11_to_v12(
	x: v11::SqliteDirtyPage,
) -> Result<v12::SqliteDirtyPage> {
	Ok(v12::SqliteDirtyPage {
		pgno: x.pgno,
		bytes: x.bytes,
	})
}

pub fn convert_sqlite_fetched_page_v11_to_v12(
	x: v11::SqliteFetchedPage,
) -> Result<v12::SqliteFetchedPage> {
	Ok(v12::SqliteFetchedPage {
		pgno: x.pgno,
		bytes: x.bytes,
	})
}

pub fn convert_sqlite_get_pages_request_v11_to_v12(
	x: v11::SqliteGetPagesRequest,
) -> Result<v12::SqliteGetPagesRequest> {
	Ok(v12::SqliteGetPagesRequest {
		actor_id: x.actor_id,
		pgnos: x.pgnos,
		expected_generation: x.expected_generation,
		expected_head_txid: x.expected_head_txid,
	})
}

pub fn convert_sqlite_get_pages_ok_v11_to_v12(
	x: v11::SqliteGetPagesOk,
) -> Result<v12::SqliteGetPagesOk> {
	Ok(v12::SqliteGetPagesOk {
		pages: x
			.pages
			.into_iter()
			.map(|v| convert_sqlite_fetched_page_v11_to_v12(v))
			.collect::<Result<Vec<_>>>()?,
		head_txid: x.head_txid,
	})
}

pub fn convert_sqlite_error_response_v11_to_v12(
	x: v11::SqliteErrorResponse,
) -> Result<v12::SqliteErrorResponse> {
	Ok(v12::SqliteErrorResponse {
		group: x.group,
		code: x.code,
		message: x.message,
	})
}

pub fn convert_sqlite_get_pages_response_v11_to_v12(
	x: v11::SqliteGetPagesResponse,
) -> Result<v12::SqliteGetPagesResponse> {
	Ok(match x {
		v11::SqliteGetPagesResponse::SqliteGetPagesOk(v) => {
			v12::SqliteGetPagesResponse::SqliteGetPagesOk(convert_sqlite_get_pages_ok_v11_to_v12(
				v,
			)?)
		}
		v11::SqliteGetPagesResponse::SqliteErrorResponse(v) => {
			v12::SqliteGetPagesResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v11_to_v12(v)?,
			)
		}
	})
}

pub fn convert_sqlite_commit_request_v11_to_v12(
	x: v11::SqliteCommitRequest,
) -> Result<v12::SqliteCommitRequest> {
	Ok(v12::SqliteCommitRequest {
		actor_id: x.actor_id,
		dirty_pages: x
			.dirty_pages
			.into_iter()
			.map(|v| convert_sqlite_dirty_page_v11_to_v12(v))
			.collect::<Result<Vec<_>>>()?,
		db_size_pages: x.db_size_pages,
		now_ms: x.now_ms,
		expected_generation: x.expected_generation,
		expected_head_txid: x.expected_head_txid,
	})
}

pub fn convert_sqlite_commit_ok_v11_to_v12(x: v11::SqliteCommitOk) -> Result<v12::SqliteCommitOk> {
	Ok(v12::SqliteCommitOk {
		head_txid: x.head_txid,
	})
}

pub fn convert_sqlite_commit_response_v11_to_v12(
	x: v11::SqliteCommitResponse,
) -> Result<v12::SqliteCommitResponse> {
	Ok(match x {
		v11::SqliteCommitResponse::SqliteCommitOk(v) => {
			v12::SqliteCommitResponse::SqliteCommitOk(convert_sqlite_commit_ok_v11_to_v12(v)?)
		}
		v11::SqliteCommitResponse::SqliteErrorResponse(v) => {
			v12::SqliteCommitResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v11_to_v12(v)?,
			)
		}
	})
}

pub fn convert_sqlite_commit_stage_begin_request_v11_to_v12(
	x: v11::SqliteCommitStageBeginRequest,
) -> Result<v12::SqliteCommitStageBeginRequest> {
	Ok(v12::SqliteCommitStageBeginRequest {
		actor_id: x.actor_id,
		expected_generation: x.expected_generation,
		expected_head_txid: x.expected_head_txid,
	})
}

pub fn convert_sqlite_commit_stage_begin_ok_v11_to_v12(
	x: v11::SqliteCommitStageBeginOk,
) -> Result<v12::SqliteCommitStageBeginOk> {
	Ok(v12::SqliteCommitStageBeginOk { txid: x.txid })
}

pub fn convert_sqlite_commit_stage_begin_response_v11_to_v12(
	x: v11::SqliteCommitStageBeginResponse,
) -> Result<v12::SqliteCommitStageBeginResponse> {
	Ok(match x {
		v11::SqliteCommitStageBeginResponse::SqliteCommitStageBeginOk(v) => {
			v12::SqliteCommitStageBeginResponse::SqliteCommitStageBeginOk(
				convert_sqlite_commit_stage_begin_ok_v11_to_v12(v)?,
			)
		}
		v11::SqliteCommitStageBeginResponse::SqliteErrorResponse(v) => {
			v12::SqliteCommitStageBeginResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v11_to_v12(v)?,
			)
		}
	})
}

pub fn convert_sqlite_commit_stage_segment_request_v11_to_v12(
	x: v11::SqliteCommitStageSegmentRequest,
) -> Result<v12::SqliteCommitStageSegmentRequest> {
	Ok(v12::SqliteCommitStageSegmentRequest {
		actor_id: x.actor_id,
		expected_generation: x.expected_generation,
		txid: x.txid,
		first_pgno: x.first_pgno,
		dirty_pages: x
			.dirty_pages
			.into_iter()
			.map(|v| convert_sqlite_dirty_page_v11_to_v12(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_sqlite_commit_stage_segment_ok_v11_to_v12(
	x: v11::SqliteCommitStageSegmentOk,
) -> Result<v12::SqliteCommitStageSegmentOk> {
	Ok(v12::SqliteCommitStageSegmentOk {
		staged_bytes: x.staged_bytes,
	})
}

pub fn convert_sqlite_commit_stage_segment_response_v11_to_v12(
	x: v11::SqliteCommitStageSegmentResponse,
) -> Result<v12::SqliteCommitStageSegmentResponse> {
	Ok(match x {
		v11::SqliteCommitStageSegmentResponse::SqliteCommitStageSegmentOk(v) => {
			v12::SqliteCommitStageSegmentResponse::SqliteCommitStageSegmentOk(
				convert_sqlite_commit_stage_segment_ok_v11_to_v12(v)?,
			)
		}
		v11::SqliteCommitStageSegmentResponse::SqliteErrorResponse(v) => {
			v12::SqliteCommitStageSegmentResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v11_to_v12(v)?,
			)
		}
	})
}

pub fn convert_sqlite_commit_finalize_request_v11_to_v12(
	x: v11::SqliteCommitFinalizeRequest,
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

pub fn convert_sqlite_commit_finalize_ok_v11_to_v12(
	x: v11::SqliteCommitFinalizeOk,
) -> Result<v12::SqliteCommitFinalizeOk> {
	Ok(v12::SqliteCommitFinalizeOk {
		head_txid: x.head_txid,
	})
}

pub fn convert_sqlite_commit_finalize_response_v11_to_v12(
	x: v11::SqliteCommitFinalizeResponse,
) -> Result<v12::SqliteCommitFinalizeResponse> {
	Ok(match x {
		v11::SqliteCommitFinalizeResponse::SqliteCommitFinalizeOk(v) => {
			v12::SqliteCommitFinalizeResponse::SqliteCommitFinalizeOk(
				convert_sqlite_commit_finalize_ok_v11_to_v12(v)?,
			)
		}
		v11::SqliteCommitFinalizeResponse::SqliteErrorResponse(v) => {
			v12::SqliteCommitFinalizeResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v11_to_v12(v)?,
			)
		}
	})
}

pub fn convert_sqlite_value_integer_v11_to_v12(
	x: v11::SqliteValueInteger,
) -> Result<v12::SqliteValueInteger> {
	Ok(v12::SqliteValueInteger { value: x.value })
}

pub fn convert_sqlite_value_float_v11_to_v12(
	x: v11::SqliteValueFloat,
) -> Result<v12::SqliteValueFloat> {
	Ok(v12::SqliteValueFloat { value: x.value })
}

pub fn convert_sqlite_value_text_v11_to_v12(
	x: v11::SqliteValueText,
) -> Result<v12::SqliteValueText> {
	Ok(v12::SqliteValueText { value: x.value })
}

pub fn convert_sqlite_value_blob_v11_to_v12(
	x: v11::SqliteValueBlob,
) -> Result<v12::SqliteValueBlob> {
	Ok(v12::SqliteValueBlob { value: x.value })
}

pub fn convert_sqlite_bind_param_v11_to_v12(
	x: v11::SqliteBindParam,
) -> Result<v12::SqliteBindParam> {
	Ok(match x {
		v11::SqliteBindParam::SqliteValueNull => v12::SqliteBindParam::SqliteValueNull,
		v11::SqliteBindParam::SqliteValueInteger(v) => {
			v12::SqliteBindParam::SqliteValueInteger(convert_sqlite_value_integer_v11_to_v12(v)?)
		}
		v11::SqliteBindParam::SqliteValueFloat(v) => {
			v12::SqliteBindParam::SqliteValueFloat(convert_sqlite_value_float_v11_to_v12(v)?)
		}
		v11::SqliteBindParam::SqliteValueText(v) => {
			v12::SqliteBindParam::SqliteValueText(convert_sqlite_value_text_v11_to_v12(v)?)
		}
		v11::SqliteBindParam::SqliteValueBlob(v) => {
			v12::SqliteBindParam::SqliteValueBlob(convert_sqlite_value_blob_v11_to_v12(v)?)
		}
	})
}

pub fn convert_sqlite_column_value_v11_to_v12(
	x: v11::SqliteColumnValue,
) -> Result<v12::SqliteColumnValue> {
	Ok(match x {
		v11::SqliteColumnValue::SqliteValueNull => v12::SqliteColumnValue::SqliteValueNull,
		v11::SqliteColumnValue::SqliteValueInteger(v) => {
			v12::SqliteColumnValue::SqliteValueInteger(convert_sqlite_value_integer_v11_to_v12(v)?)
		}
		v11::SqliteColumnValue::SqliteValueFloat(v) => {
			v12::SqliteColumnValue::SqliteValueFloat(convert_sqlite_value_float_v11_to_v12(v)?)
		}
		v11::SqliteColumnValue::SqliteValueText(v) => {
			v12::SqliteColumnValue::SqliteValueText(convert_sqlite_value_text_v11_to_v12(v)?)
		}
		v11::SqliteColumnValue::SqliteValueBlob(v) => {
			v12::SqliteColumnValue::SqliteValueBlob(convert_sqlite_value_blob_v11_to_v12(v)?)
		}
	})
}

pub fn convert_sqlite_query_result_v11_to_v12(
	x: v11::SqliteQueryResult,
) -> Result<v12::SqliteQueryResult> {
	Ok(v12::SqliteQueryResult {
		columns: x.columns,
		rows: x
			.rows
			.into_iter()
			.map(|v| {
				v.into_iter()
					.map(|v| convert_sqlite_column_value_v11_to_v12(v))
					.collect::<Result<Vec<_>>>()
			})
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_sqlite_execute_result_v11_to_v12(
	x: v11::SqliteExecuteResult,
) -> Result<v12::SqliteExecuteResult> {
	Ok(v12::SqliteExecuteResult {
		columns: x.columns,
		rows: x
			.rows
			.into_iter()
			.map(|v| {
				v.into_iter()
					.map(|v| convert_sqlite_column_value_v11_to_v12(v))
					.collect::<Result<Vec<_>>>()
			})
			.collect::<Result<Vec<_>>>()?,
		changes: x.changes,
		last_insert_row_id: x.last_insert_row_id,
	})
}

pub fn convert_sqlite_exec_request_v11_to_v12(
	x: v11::SqliteExecRequest,
) -> Result<v12::SqliteExecRequest> {
	Ok(v12::SqliteExecRequest {
		namespace_id: x.namespace_id,
		actor_id: x.actor_id,
		generation: x.generation,
		sql: x.sql,
	})
}

pub fn convert_sqlite_execute_request_v11_to_v12(
	x: v11::SqliteExecuteRequest,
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
					.map(|v| convert_sqlite_bind_param_v11_to_v12(v))
					.collect::<Result<Vec<_>>>()
			})
			.transpose()?,
	})
}

pub fn convert_sqlite_batch_statement_v11_to_v12(
	x: v11::SqliteBatchStatement,
) -> Result<v12::SqliteBatchStatement> {
	Ok(v12::SqliteBatchStatement {
		sql: x.sql,
		params: x
			.params
			.map(|v| {
				v.into_iter()
					.map(|v| convert_sqlite_bind_param_v11_to_v12(v))
					.collect::<Result<Vec<_>>>()
			})
			.transpose()?,
	})
}

pub fn convert_sqlite_execute_batch_request_v11_to_v12(
	x: v11::SqliteExecuteBatchRequest,
) -> Result<v12::SqliteExecuteBatchRequest> {
	Ok(v12::SqliteExecuteBatchRequest {
		namespace_id: x.namespace_id,
		actor_id: x.actor_id,
		generation: x.generation,
		statements: x
			.statements
			.into_iter()
			.map(|v| convert_sqlite_batch_statement_v11_to_v12(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_sqlite_exec_ok_v11_to_v12(x: v11::SqliteExecOk) -> Result<v12::SqliteExecOk> {
	Ok(v12::SqliteExecOk {
		result: convert_sqlite_query_result_v11_to_v12(x.result)?,
	})
}

pub fn convert_sqlite_execute_ok_v11_to_v12(
	x: v11::SqliteExecuteOk,
) -> Result<v12::SqliteExecuteOk> {
	Ok(v12::SqliteExecuteOk {
		result: convert_sqlite_execute_result_v11_to_v12(x.result)?,
	})
}

pub fn convert_sqlite_execute_batch_ok_v11_to_v12(
	x: v11::SqliteExecuteBatchOk,
) -> Result<v12::SqliteExecuteBatchOk> {
	Ok(v12::SqliteExecuteBatchOk {
		results: x
			.results
			.into_iter()
			.map(|v| convert_sqlite_execute_result_v11_to_v12(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_sqlite_exec_response_v11_to_v12(
	x: v11::SqliteExecResponse,
) -> Result<v12::SqliteExecResponse> {
	Ok(match x {
		v11::SqliteExecResponse::SqliteExecOk(v) => {
			v12::SqliteExecResponse::SqliteExecOk(convert_sqlite_exec_ok_v11_to_v12(v)?)
		}
		v11::SqliteExecResponse::SqliteErrorResponse(v) => {
			v12::SqliteExecResponse::SqliteErrorResponse(convert_sqlite_error_response_v11_to_v12(
				v,
			)?)
		}
	})
}

pub fn convert_sqlite_execute_response_v11_to_v12(
	x: v11::SqliteExecuteResponse,
) -> Result<v12::SqliteExecuteResponse> {
	Ok(match x {
		v11::SqliteExecuteResponse::SqliteExecuteOk(v) => {
			v12::SqliteExecuteResponse::SqliteExecuteOk(convert_sqlite_execute_ok_v11_to_v12(v)?)
		}
		v11::SqliteExecuteResponse::SqliteErrorResponse(v) => {
			v12::SqliteExecuteResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v11_to_v12(v)?,
			)
		}
	})
}

pub fn convert_sqlite_execute_batch_response_v11_to_v12(
	x: v11::SqliteExecuteBatchResponse,
) -> Result<v12::SqliteExecuteBatchResponse> {
	Ok(match x {
		v11::SqliteExecuteBatchResponse::SqliteExecuteBatchOk(v) => {
			v12::SqliteExecuteBatchResponse::SqliteExecuteBatchOk(
				convert_sqlite_execute_batch_ok_v11_to_v12(v)?,
			)
		}
		v11::SqliteExecuteBatchResponse::SqliteErrorResponse(v) => {
			v12::SqliteExecuteBatchResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v11_to_v12(v)?,
			)
		}
	})
}

pub fn convert_stop_code_v11_to_v12(x: v11::StopCode) -> Result<v12::StopCode> {
	Ok(match x {
		v11::StopCode::Ok => v12::StopCode::Ok,
		v11::StopCode::Error => v12::StopCode::Error,
	})
}

pub fn convert_actor_name_v11_to_v12(x: v11::ActorName) -> Result<v12::ActorName> {
	Ok(v12::ActorName {
		metadata: x.metadata,
	})
}

pub fn convert_actor_config_v11_to_v12(x: v11::ActorConfig) -> Result<v12::ActorConfig> {
	Ok(v12::ActorConfig {
		name: x.name,
		key: x.key,
		create_ts: x.create_ts,
		input: x.input,
	})
}

pub fn convert_actor_checkpoint_v11_to_v12(
	x: v11::ActorCheckpoint,
) -> Result<v12::ActorCheckpoint> {
	Ok(v12::ActorCheckpoint {
		actor_id: x.actor_id,
		generation: x.generation,
		index: x.index,
	})
}

pub fn convert_actor_intent_v11_to_v12(x: v11::ActorIntent) -> Result<v12::ActorIntent> {
	Ok(match x {
		v11::ActorIntent::ActorIntentSleep => v12::ActorIntent::ActorIntentSleep,
		v11::ActorIntent::ActorIntentStop => v12::ActorIntent::ActorIntentStop,
	})
}

pub fn convert_actor_state_stopped_v11_to_v12(
	x: v11::ActorStateStopped,
) -> Result<v12::ActorStateStopped> {
	Ok(v12::ActorStateStopped {
		code: convert_stop_code_v11_to_v12(x.code)?,
		message: x.message,
	})
}

pub fn convert_actor_state_v11_to_v12(x: v11::ActorState) -> Result<v12::ActorState> {
	Ok(match x {
		v11::ActorState::ActorStateRunning => v12::ActorState::ActorStateRunning,
		v11::ActorState::ActorStateStopped(v) => {
			v12::ActorState::ActorStateStopped(convert_actor_state_stopped_v11_to_v12(v)?)
		}
	})
}

pub fn convert_event_actor_intent_v11_to_v12(
	x: v11::EventActorIntent,
) -> Result<v12::EventActorIntent> {
	Ok(v12::EventActorIntent {
		intent: convert_actor_intent_v11_to_v12(x.intent)?,
	})
}

pub fn convert_event_actor_state_update_v11_to_v12(
	x: v11::EventActorStateUpdate,
) -> Result<v12::EventActorStateUpdate> {
	Ok(v12::EventActorStateUpdate {
		state: convert_actor_state_v11_to_v12(x.state)?,
	})
}

pub fn convert_event_actor_set_alarm_v11_to_v12(
	x: v11::EventActorSetAlarm,
) -> Result<v12::EventActorSetAlarm> {
	Ok(v12::EventActorSetAlarm {
		alarm_ts: x.alarm_ts,
	})
}

pub fn convert_event_actor_ack_alarm_v11_to_v12(
	x: v11::EventActorAckAlarm,
) -> Result<v12::EventActorAckAlarm> {
	Ok(v12::EventActorAckAlarm {
		through_ts: x.through_ts,
	})
}

pub fn convert_event_v11_to_v12(x: v11::Event) -> Result<v12::Event> {
	Ok(match x {
		v11::Event::EventActorIntent(v) => {
			v12::Event::EventActorIntent(convert_event_actor_intent_v11_to_v12(v)?)
		}
		v11::Event::EventActorStateUpdate(v) => {
			v12::Event::EventActorStateUpdate(convert_event_actor_state_update_v11_to_v12(v)?)
		}
		v11::Event::EventActorSetAlarm(v) => {
			v12::Event::EventActorSetAlarm(convert_event_actor_set_alarm_v11_to_v12(v)?)
		}
		v11::Event::EventActorAckAlarm(v) => {
			v12::Event::EventActorAckAlarm(convert_event_actor_ack_alarm_v11_to_v12(v)?)
		}
		v11::Event::EventActorAlarmProgress => v12::Event::EventActorAlarmProgress,
	})
}

pub fn convert_event_wrapper_v11_to_v12(x: v11::EventWrapper) -> Result<v12::EventWrapper> {
	Ok(v12::EventWrapper {
		checkpoint: convert_actor_checkpoint_v11_to_v12(x.checkpoint)?,
		inner: convert_event_v11_to_v12(x.inner)?,
	})
}

pub fn convert_preloaded_kv_entry_v11_to_v12(
	x: v11::PreloadedKvEntry,
) -> Result<v12::PreloadedKvEntry> {
	Ok(v12::PreloadedKvEntry {
		key: x.key,
		value: x.value,
		metadata: convert_kv_metadata_v11_to_v12(x.metadata)?,
	})
}

pub fn convert_preloaded_kv_v11_to_v12(x: v11::PreloadedKv) -> Result<v12::PreloadedKv> {
	Ok(v12::PreloadedKv {
		entries: x
			.entries
			.into_iter()
			.map(|v| convert_preloaded_kv_entry_v11_to_v12(v))
			.collect::<Result<Vec<_>>>()?,
		requested_get_keys: x.requested_get_keys,
		requested_prefixes: x.requested_prefixes,
	})
}

pub fn convert_hibernating_request_v11_to_v12(
	x: v11::HibernatingRequest,
) -> Result<v12::HibernatingRequest> {
	Ok(v12::HibernatingRequest {
		gateway_id: x.gateway_id,
		request_id: x.request_id,
	})
}

pub fn convert_actor_fork_link_v11_to_v12(x: v11::ActorForkLink) -> Result<v12::ActorForkLink> {
	Ok(v12::ActorForkLink {
		actor_id: x.actor_id,
		key: x.key,
		forked_at: x.forked_at,
	})
}

pub fn convert_actor_fork_v11_to_v12(x: v11::ActorFork) -> Result<v12::ActorFork> {
	Ok(v12::ActorFork {
		fork_id: x.fork_id,
		actor_id: x.actor_id,
		key: x.key,
		forked_at: x.forked_at,
		chain: x
			.chain
			.into_iter()
			.map(|v| convert_actor_fork_link_v11_to_v12(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_command_start_actor_v11_to_v12(
	x: v11::CommandStartActor,
) -> Result<v12::CommandStartActor> {
	Ok(v12::CommandStartActor {
		config: convert_actor_config_v11_to_v12(x.config)?,
		hibernating_requests: x
			.hibernating_requests
			.into_iter()
			.map(|v| convert_hibernating_request_v11_to_v12(v))
			.collect::<Result<Vec<_>>>()?,
		preloaded_kv: x
			.preloaded_kv
			.map(|v| convert_preloaded_kv_v11_to_v12(v))
			.transpose()?,
		fork: x
			.fork
			.map(|v| convert_actor_fork_v11_to_v12(v))
			.transpose()?,
	})
}

pub fn convert_stop_actor_reason_v11_to_v12(
	x: v11::StopActorReason,
) -> Result<v12::StopActorReason> {
	Ok(match x {
		v11::StopActorReason::SleepIntent => v12::StopActorReason::SleepIntent,
		v11::StopActorReason::StopIntent => v12::StopActorReason::StopIntent,
		v11::StopActorReason::Destroy => v12::StopActorReason::Destroy,
		v11::StopActorReason::GoingAway => v12::StopActorReason::GoingAway,
		v11::StopActorReason::Lost => v12::StopActorReason::Lost,
	})
}

pub fn convert_command_stop_actor_v11_to_v12(
	x: v11::CommandStopActor,
) -> Result<v12::CommandStopActor> {
	Ok(v12::CommandStopActor {
		reason: convert_stop_actor_reason_v11_to_v12(x.reason)?,
	})
}

pub fn convert_command_v11_to_v12(x: v11::Command) -> Result<v12::Command> {
	Ok(match x {
		v11::Command::CommandStartActor(v) => {
			v12::Command::CommandStartActor(convert_command_start_actor_v11_to_v12(v)?)
		}
		v11::Command::CommandStopActor(v) => {
			v12::Command::CommandStopActor(convert_command_stop_actor_v11_to_v12(v)?)
		}
	})
}

pub fn convert_command_wrapper_v11_to_v12(x: v11::CommandWrapper) -> Result<v12::CommandWrapper> {
	Ok(v12::CommandWrapper {
		checkpoint: convert_actor_checkpoint_v11_to_v12(x.checkpoint)?,
		inner: convert_command_v11_to_v12(x.inner)?,
		group: x.group,
	})
}

pub fn convert_actor_command_key_data_v11_to_v12(
	x: v11::ActorCommandKeyData,
) -> Result<v12::ActorCommandKeyData> {
	Ok(match x {
		v11::ActorCommandKeyData::CommandStartActor(v) => {
			v12::ActorCommandKeyData::CommandStartActor(convert_command_start_actor_v11_to_v12(v)?)
		}
		v11::ActorCommandKeyData::CommandStopActor(v) => {
			v12::ActorCommandKeyData::CommandStopActor(convert_command_stop_actor_v11_to_v12(v)?)
		}
	})
}

pub fn convert_message_id_v11_to_v12(x: v11::MessageId) -> Result<v12::MessageId> {
	Ok(v12::MessageId {
		gateway_id: x.gateway_id,
		request_id: x.request_id,
		message_index: x.message_index,
	})
}

pub fn convert_to_envoy_request_start_v11_to_v12(
	x: v11::ToEnvoyRequestStart,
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

pub fn convert_to_envoy_request_chunk_v11_to_v12(
	x: v11::ToEnvoyRequestChunk,
) -> Result<v12::ToEnvoyRequestChunk> {
	Ok(v12::ToEnvoyRequestChunk {
		body: x.body,
		finish: x.finish,
	})
}

pub fn convert_to_rivet_request_body_window_update_v11_to_v12(
	x: v11::ToRivetRequestBodyWindowUpdate,
) -> Result<v12::ToRivetRequestBodyWindowUpdate> {
	Ok(v12::ToRivetRequestBodyWindowUpdate {
		consumed_bytes: x.consumed_bytes,
	})
}

pub fn convert_http_stream_abort_reason_kind_v11_to_v12(
	x: v11::HttpStreamAbortReasonKind,
) -> Result<v12::HttpStreamAbortReasonKind> {
	Ok(match x {
		v11::HttpStreamAbortReasonKind::Unknown => v12::HttpStreamAbortReasonKind::Unknown,
		v11::HttpStreamAbortReasonKind::Cancelled => v12::HttpStreamAbortReasonKind::Cancelled,
		v11::HttpStreamAbortReasonKind::HandlerError => {
			v12::HttpStreamAbortReasonKind::HandlerError
		}
		v11::HttpStreamAbortReasonKind::InternalError => {
			v12::HttpStreamAbortReasonKind::InternalError
		}
	})
}

pub fn convert_http_stream_abort_reason_v11_to_v12(
	x: v11::HttpStreamAbortReason,
) -> Result<v12::HttpStreamAbortReason> {
	Ok(v12::HttpStreamAbortReason {
		kind: convert_http_stream_abort_reason_kind_v11_to_v12(x.kind)?,
		detail: x.detail,
	})
}

pub fn convert_to_envoy_request_abort_v11_to_v12(
	x: v11::ToEnvoyRequestAbort,
) -> Result<v12::ToEnvoyRequestAbort> {
	Ok(v12::ToEnvoyRequestAbort {
		actor_id: x.actor_id,
		actor_generation: x.actor_generation,
		reason: convert_http_stream_abort_reason_v11_to_v12(x.reason)?,
	})
}

pub fn convert_to_rivet_response_start_v11_to_v12(
	x: v11::ToRivetResponseStart,
) -> Result<v12::ToRivetResponseStart> {
	Ok(v12::ToRivetResponseStart {
		status: x.status,
		headers: x.headers,
		body: x.body,
		stream: x.stream,
	})
}

pub fn convert_to_rivet_response_chunk_v11_to_v12(
	x: v11::ToRivetResponseChunk,
) -> Result<v12::ToRivetResponseChunk> {
	Ok(v12::ToRivetResponseChunk {
		body: x.body,
		finish: x.finish,
	})
}

pub fn convert_to_envoy_response_body_window_update_v11_to_v12(
	x: v11::ToEnvoyResponseBodyWindowUpdate,
) -> Result<v12::ToEnvoyResponseBodyWindowUpdate> {
	Ok(v12::ToEnvoyResponseBodyWindowUpdate {
		consumed_bytes: x.consumed_bytes,
	})
}

pub fn convert_to_rivet_response_abort_v11_to_v12(
	x: v11::ToRivetResponseAbort,
) -> Result<v12::ToRivetResponseAbort> {
	Ok(v12::ToRivetResponseAbort {
		reason: convert_http_stream_abort_reason_v11_to_v12(x.reason)?,
	})
}

pub fn convert_to_envoy_web_socket_open_v11_to_v12(
	x: v11::ToEnvoyWebSocketOpen,
) -> Result<v12::ToEnvoyWebSocketOpen> {
	Ok(v12::ToEnvoyWebSocketOpen {
		actor_id: x.actor_id,
		actor_generation: x.actor_generation,
		path: x.path,
		headers: x.headers,
		group: x.group,
	})
}

pub fn convert_to_envoy_web_socket_message_v11_to_v12(
	x: v11::ToEnvoyWebSocketMessage,
) -> Result<v12::ToEnvoyWebSocketMessage> {
	Ok(v12::ToEnvoyWebSocketMessage {
		data: x.data,
		binary: x.binary,
	})
}

pub fn convert_to_envoy_web_socket_close_v11_to_v12(
	x: v11::ToEnvoyWebSocketClose,
) -> Result<v12::ToEnvoyWebSocketClose> {
	Ok(v12::ToEnvoyWebSocketClose {
		code: x.code,
		reason: x.reason,
	})
}

pub fn convert_to_rivet_web_socket_open_v11_to_v12(
	x: v11::ToRivetWebSocketOpen,
) -> Result<v12::ToRivetWebSocketOpen> {
	Ok(v12::ToRivetWebSocketOpen {
		can_hibernate: x.can_hibernate,
	})
}

pub fn convert_to_rivet_web_socket_message_v11_to_v12(
	x: v11::ToRivetWebSocketMessage,
) -> Result<v12::ToRivetWebSocketMessage> {
	Ok(v12::ToRivetWebSocketMessage {
		data: x.data,
		binary: x.binary,
	})
}

pub fn convert_to_rivet_web_socket_message_ack_v11_to_v12(
	x: v11::ToRivetWebSocketMessageAck,
) -> Result<v12::ToRivetWebSocketMessageAck> {
	Ok(v12::ToRivetWebSocketMessageAck { index: x.index })
}

pub fn convert_to_rivet_web_socket_close_v11_to_v12(
	x: v11::ToRivetWebSocketClose,
) -> Result<v12::ToRivetWebSocketClose> {
	Ok(v12::ToRivetWebSocketClose {
		code: x.code,
		reason: x.reason,
		hibernate: x.hibernate,
	})
}

pub fn convert_to_rivet_tunnel_message_kind_v11_to_v12(
	x: v11::ToRivetTunnelMessageKind,
) -> Result<v12::ToRivetTunnelMessageKind> {
	Ok(match x {
		v11::ToRivetTunnelMessageKind::ToRivetResponseStart(v) => {
			v12::ToRivetTunnelMessageKind::ToRivetResponseStart(
				convert_to_rivet_response_start_v11_to_v12(v)?,
			)
		}
		v11::ToRivetTunnelMessageKind::ToRivetResponseChunk(v) => {
			v12::ToRivetTunnelMessageKind::ToRivetResponseChunk(
				convert_to_rivet_response_chunk_v11_to_v12(v)?,
			)
		}
		v11::ToRivetTunnelMessageKind::ToRivetResponseAbort(v) => {
			v12::ToRivetTunnelMessageKind::ToRivetResponseAbort(
				convert_to_rivet_response_abort_v11_to_v12(v)?,
			)
		}
		v11::ToRivetTunnelMessageKind::ToRivetRequestBodyWindowUpdate(v) => {
			v12::ToRivetTunnelMessageKind::ToRivetRequestBodyWindowUpdate(
				convert_to_rivet_request_body_window_update_v11_to_v12(v)?,
			)
		}
		v11::ToRivetTunnelMessageKind::ToRivetRequestBodyCancel => {
			v12::ToRivetTunnelMessageKind::ToRivetRequestBodyCancel
		}
		v11::ToRivetTunnelMessageKind::ToRivetWebSocketOpen(v) => {
			v12::ToRivetTunnelMessageKind::ToRivetWebSocketOpen(
				convert_to_rivet_web_socket_open_v11_to_v12(v)?,
			)
		}
		v11::ToRivetTunnelMessageKind::ToRivetWebSocketMessage(v) => {
			v12::ToRivetTunnelMessageKind::ToRivetWebSocketMessage(
				convert_to_rivet_web_socket_message_v11_to_v12(v)?,
			)
		}
		v11::ToRivetTunnelMessageKind::ToRivetWebSocketMessageAck(v) => {
			v12::ToRivetTunnelMessageKind::ToRivetWebSocketMessageAck(
				convert_to_rivet_web_socket_message_ack_v11_to_v12(v)?,
			)
		}
		v11::ToRivetTunnelMessageKind::ToRivetWebSocketClose(v) => {
			v12::ToRivetTunnelMessageKind::ToRivetWebSocketClose(
				convert_to_rivet_web_socket_close_v11_to_v12(v)?,
			)
		}
	})
}

pub fn convert_to_rivet_tunnel_message_v11_to_v12(
	x: v11::ToRivetTunnelMessage,
) -> Result<v12::ToRivetTunnelMessage> {
	Ok(v12::ToRivetTunnelMessage {
		message_id: convert_message_id_v11_to_v12(x.message_id)?,
		message_kind: convert_to_rivet_tunnel_message_kind_v11_to_v12(x.message_kind)?,
	})
}

pub fn convert_to_envoy_tunnel_message_kind_v11_to_v12(
	x: v11::ToEnvoyTunnelMessageKind,
) -> Result<v12::ToEnvoyTunnelMessageKind> {
	Ok(match x {
		v11::ToEnvoyTunnelMessageKind::ToEnvoyRequestStart(v) => {
			v12::ToEnvoyTunnelMessageKind::ToEnvoyRequestStart(
				convert_to_envoy_request_start_v11_to_v12(v)?,
			)
		}
		v11::ToEnvoyTunnelMessageKind::ToEnvoyRequestChunk(v) => {
			v12::ToEnvoyTunnelMessageKind::ToEnvoyRequestChunk(
				convert_to_envoy_request_chunk_v11_to_v12(v)?,
			)
		}
		v11::ToEnvoyTunnelMessageKind::ToEnvoyRequestAbort(v) => {
			v12::ToEnvoyTunnelMessageKind::ToEnvoyRequestAbort(
				convert_to_envoy_request_abort_v11_to_v12(v)?,
			)
		}
		v11::ToEnvoyTunnelMessageKind::ToEnvoyRequestBodyCancel => {
			v12::ToEnvoyTunnelMessageKind::ToEnvoyRequestBodyCancel
		}
		v11::ToEnvoyTunnelMessageKind::ToEnvoyResponseBodyWindowUpdate(v) => {
			v12::ToEnvoyTunnelMessageKind::ToEnvoyResponseBodyWindowUpdate(
				convert_to_envoy_response_body_window_update_v11_to_v12(v)?,
			)
		}
		v11::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketOpen(v) => {
			v12::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketOpen(
				convert_to_envoy_web_socket_open_v11_to_v12(v)?,
			)
		}
		v11::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketMessage(v) => {
			v12::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketMessage(
				convert_to_envoy_web_socket_message_v11_to_v12(v)?,
			)
		}
		v11::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketClose(v) => {
			v12::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketClose(
				convert_to_envoy_web_socket_close_v11_to_v12(v)?,
			)
		}
	})
}

pub fn convert_to_envoy_tunnel_message_v11_to_v12(
	x: v11::ToEnvoyTunnelMessage,
) -> Result<v12::ToEnvoyTunnelMessage> {
	Ok(v12::ToEnvoyTunnelMessage {
		message_id: convert_message_id_v11_to_v12(x.message_id)?,
		message_kind: convert_to_envoy_tunnel_message_kind_v11_to_v12(x.message_kind)?,
	})
}

pub fn convert_to_envoy_ping_v11_to_v12(x: v11::ToEnvoyPing) -> Result<v12::ToEnvoyPing> {
	Ok(v12::ToEnvoyPing { ts: x.ts })
}

pub fn convert_to_rivet_metadata_v11_to_v12(
	x: v11::ToRivetMetadata,
) -> Result<v12::ToRivetMetadata> {
	Ok(v12::ToRivetMetadata {
		prepopulate_actor_names: x
			.prepopulate_actor_names
			.map(|v| {
				v.into_iter()
					.map(|(k, v)| -> Result<_> { Ok((k, convert_actor_name_v11_to_v12(v)?)) })
					.collect::<Result<_>>()
			})
			.transpose()?,
		metadata: x.metadata,
		// A v11 envoy reports no count. pegboard-envoy weighs a v11 connection by its actor
		// handles and never reads this zero.
		actor_count: 0,
	})
}

pub fn convert_to_rivet_events_v11_to_v12(x: v11::ToRivetEvents) -> Result<v12::ToRivetEvents> {
	Ok(x.into_iter()
		.map(|v| convert_event_wrapper_v11_to_v12(v))
		.collect::<Result<Vec<_>>>()?)
}

pub fn convert_to_rivet_ack_commands_v11_to_v12(
	x: v11::ToRivetAckCommands,
) -> Result<v12::ToRivetAckCommands> {
	Ok(v12::ToRivetAckCommands {
		last_command_checkpoints: x
			.last_command_checkpoints
			.into_iter()
			.map(|v| convert_actor_checkpoint_v11_to_v12(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_to_rivet_pong_v11_to_v12(x: v11::ToRivetPong) -> Result<v12::ToRivetPong> {
	Ok(v12::ToRivetPong {
		ts: x.ts,
		// A v11 envoy reports no count. pegboard-envoy weighs a v11 connection by its actor
		// handles and never reads this zero.
		actor_count: 0,
	})
}

pub fn convert_to_rivet_kv_request_v11_to_v12(
	x: v11::ToRivetKvRequest,
) -> Result<v12::ToRivetKvRequest> {
	Ok(v12::ToRivetKvRequest {
		actor_id: x.actor_id,
		request_id: x.request_id,
		data: convert_kv_request_data_v11_to_v12(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_get_pages_request_v11_to_v12(
	x: v11::ToRivetSqliteGetPagesRequest,
) -> Result<v12::ToRivetSqliteGetPagesRequest> {
	Ok(v12::ToRivetSqliteGetPagesRequest {
		request_id: x.request_id,
		data: convert_sqlite_get_pages_request_v11_to_v12(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_commit_request_v11_to_v12(
	x: v11::ToRivetSqliteCommitRequest,
) -> Result<v12::ToRivetSqliteCommitRequest> {
	Ok(v12::ToRivetSqliteCommitRequest {
		request_id: x.request_id,
		data: convert_sqlite_commit_request_v11_to_v12(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_commit_stage_begin_request_v11_to_v12(
	x: v11::ToRivetSqliteCommitStageBeginRequest,
) -> Result<v12::ToRivetSqliteCommitStageBeginRequest> {
	Ok(v12::ToRivetSqliteCommitStageBeginRequest {
		request_id: x.request_id,
		data: convert_sqlite_commit_stage_begin_request_v11_to_v12(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_commit_stage_segment_request_v11_to_v12(
	x: v11::ToRivetSqliteCommitStageSegmentRequest,
) -> Result<v12::ToRivetSqliteCommitStageSegmentRequest> {
	Ok(v12::ToRivetSqliteCommitStageSegmentRequest {
		request_id: x.request_id,
		data: convert_sqlite_commit_stage_segment_request_v11_to_v12(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_commit_finalize_request_v11_to_v12(
	x: v11::ToRivetSqliteCommitFinalizeRequest,
) -> Result<v12::ToRivetSqliteCommitFinalizeRequest> {
	Ok(v12::ToRivetSqliteCommitFinalizeRequest {
		request_id: x.request_id,
		data: convert_sqlite_commit_finalize_request_v11_to_v12(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_exec_request_v11_to_v12(
	x: v11::ToRivetSqliteExecRequest,
) -> Result<v12::ToRivetSqliteExecRequest> {
	Ok(v12::ToRivetSqliteExecRequest {
		request_id: x.request_id,
		data: convert_sqlite_exec_request_v11_to_v12(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_execute_request_v11_to_v12(
	x: v11::ToRivetSqliteExecuteRequest,
) -> Result<v12::ToRivetSqliteExecuteRequest> {
	Ok(v12::ToRivetSqliteExecuteRequest {
		request_id: x.request_id,
		data: convert_sqlite_execute_request_v11_to_v12(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_execute_batch_request_v11_to_v12(
	x: v11::ToRivetSqliteExecuteBatchRequest,
) -> Result<v12::ToRivetSqliteExecuteBatchRequest> {
	Ok(v12::ToRivetSqliteExecuteBatchRequest {
		request_id: x.request_id,
		data: convert_sqlite_execute_batch_request_v11_to_v12(x.data)?,
	})
}

pub fn convert_to_rivet_v11_to_v12(x: v11::ToRivet) -> Result<v12::ToRivet> {
	Ok(match x {
		v11::ToRivet::ToRivetMetadata(v) => {
			v12::ToRivet::ToRivetMetadata(convert_to_rivet_metadata_v11_to_v12(v)?)
		}
		v11::ToRivet::ToRivetEvents(v) => {
			v12::ToRivet::ToRivetEvents(convert_to_rivet_events_v11_to_v12(v)?)
		}
		v11::ToRivet::ToRivetAckCommands(v) => {
			v12::ToRivet::ToRivetAckCommands(convert_to_rivet_ack_commands_v11_to_v12(v)?)
		}
		v11::ToRivet::ToRivetStopping => v12::ToRivet::ToRivetStopping,
		v11::ToRivet::ToRivetPong(v) => {
			v12::ToRivet::ToRivetPong(convert_to_rivet_pong_v11_to_v12(v)?)
		}
		v11::ToRivet::ToRivetKvRequest(v) => {
			v12::ToRivet::ToRivetKvRequest(convert_to_rivet_kv_request_v11_to_v12(v)?)
		}
		v11::ToRivet::ToRivetTunnelMessage(v) => {
			v12::ToRivet::ToRivetTunnelMessage(convert_to_rivet_tunnel_message_v11_to_v12(v)?)
		}
		v11::ToRivet::ToRivetSqliteGetPagesRequest(v) => {
			v12::ToRivet::ToRivetSqliteGetPagesRequest(
				convert_to_rivet_sqlite_get_pages_request_v11_to_v12(v)?,
			)
		}
		v11::ToRivet::ToRivetSqliteCommitRequest(v) => v12::ToRivet::ToRivetSqliteCommitRequest(
			convert_to_rivet_sqlite_commit_request_v11_to_v12(v)?,
		),
		v11::ToRivet::ToRivetSqliteCommitStageBeginRequest(v) => {
			v12::ToRivet::ToRivetSqliteCommitStageBeginRequest(
				convert_to_rivet_sqlite_commit_stage_begin_request_v11_to_v12(v)?,
			)
		}
		v11::ToRivet::ToRivetSqliteCommitStageSegmentRequest(v) => {
			v12::ToRivet::ToRivetSqliteCommitStageSegmentRequest(
				convert_to_rivet_sqlite_commit_stage_segment_request_v11_to_v12(v)?,
			)
		}
		v11::ToRivet::ToRivetSqliteCommitFinalizeRequest(v) => {
			v12::ToRivet::ToRivetSqliteCommitFinalizeRequest(
				convert_to_rivet_sqlite_commit_finalize_request_v11_to_v12(v)?,
			)
		}
		v11::ToRivet::ToRivetSqliteExecRequest(v) => v12::ToRivet::ToRivetSqliteExecRequest(
			convert_to_rivet_sqlite_exec_request_v11_to_v12(v)?,
		),
		v11::ToRivet::ToRivetSqliteExecuteRequest(v) => v12::ToRivet::ToRivetSqliteExecuteRequest(
			convert_to_rivet_sqlite_execute_request_v11_to_v12(v)?,
		),
		v11::ToRivet::ToRivetSqliteExecuteBatchRequest(v) => {
			v12::ToRivet::ToRivetSqliteExecuteBatchRequest(
				convert_to_rivet_sqlite_execute_batch_request_v11_to_v12(v)?,
			)
		}
	})
}

pub fn convert_protocol_metadata_v11_to_v12(
	x: v11::ProtocolMetadata,
) -> Result<v12::ProtocolMetadata> {
	Ok(v12::ProtocolMetadata {
		envoy_lost_threshold: x.envoy_lost_threshold,
		actor_stop_threshold: x.actor_stop_threshold,
		max_response_payload_size: x.max_response_payload_size,
		envoy_drain_period: x.envoy_drain_period,
		alarm_ack_timeout: x.alarm_ack_timeout,
	})
}

pub fn convert_to_envoy_init_v11_to_v12(x: v11::ToEnvoyInit) -> Result<v12::ToEnvoyInit> {
	Ok(v12::ToEnvoyInit {
		metadata: convert_protocol_metadata_v11_to_v12(x.metadata)?,
	})
}

pub fn convert_to_envoy_commands_v11_to_v12(
	x: v11::ToEnvoyCommands,
) -> Result<v12::ToEnvoyCommands> {
	Ok(x.into_iter()
		.map(|v| convert_command_wrapper_v11_to_v12(v))
		.collect::<Result<Vec<_>>>()?)
}

pub fn convert_to_envoy_ack_events_v11_to_v12(
	x: v11::ToEnvoyAckEvents,
) -> Result<v12::ToEnvoyAckEvents> {
	Ok(v12::ToEnvoyAckEvents {
		last_event_checkpoints: x
			.last_event_checkpoints
			.into_iter()
			.map(|v| convert_actor_checkpoint_v11_to_v12(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_to_envoy_kv_response_v11_to_v12(
	x: v11::ToEnvoyKvResponse,
) -> Result<v12::ToEnvoyKvResponse> {
	Ok(v12::ToEnvoyKvResponse {
		request_id: x.request_id,
		data: convert_kv_response_data_v11_to_v12(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_get_pages_response_v11_to_v12(
	x: v11::ToEnvoySqliteGetPagesResponse,
) -> Result<v12::ToEnvoySqliteGetPagesResponse> {
	Ok(v12::ToEnvoySqliteGetPagesResponse {
		request_id: x.request_id,
		data: convert_sqlite_get_pages_response_v11_to_v12(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_commit_response_v11_to_v12(
	x: v11::ToEnvoySqliteCommitResponse,
) -> Result<v12::ToEnvoySqliteCommitResponse> {
	Ok(v12::ToEnvoySqliteCommitResponse {
		request_id: x.request_id,
		data: convert_sqlite_commit_response_v11_to_v12(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_commit_stage_begin_response_v11_to_v12(
	x: v11::ToEnvoySqliteCommitStageBeginResponse,
) -> Result<v12::ToEnvoySqliteCommitStageBeginResponse> {
	Ok(v12::ToEnvoySqliteCommitStageBeginResponse {
		request_id: x.request_id,
		data: convert_sqlite_commit_stage_begin_response_v11_to_v12(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_commit_stage_segment_response_v11_to_v12(
	x: v11::ToEnvoySqliteCommitStageSegmentResponse,
) -> Result<v12::ToEnvoySqliteCommitStageSegmentResponse> {
	Ok(v12::ToEnvoySqliteCommitStageSegmentResponse {
		request_id: x.request_id,
		data: convert_sqlite_commit_stage_segment_response_v11_to_v12(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_commit_finalize_response_v11_to_v12(
	x: v11::ToEnvoySqliteCommitFinalizeResponse,
) -> Result<v12::ToEnvoySqliteCommitFinalizeResponse> {
	Ok(v12::ToEnvoySqliteCommitFinalizeResponse {
		request_id: x.request_id,
		data: convert_sqlite_commit_finalize_response_v11_to_v12(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_exec_response_v11_to_v12(
	x: v11::ToEnvoySqliteExecResponse,
) -> Result<v12::ToEnvoySqliteExecResponse> {
	Ok(v12::ToEnvoySqliteExecResponse {
		request_id: x.request_id,
		data: convert_sqlite_exec_response_v11_to_v12(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_execute_response_v11_to_v12(
	x: v11::ToEnvoySqliteExecuteResponse,
) -> Result<v12::ToEnvoySqliteExecuteResponse> {
	Ok(v12::ToEnvoySqliteExecuteResponse {
		request_id: x.request_id,
		data: convert_sqlite_execute_response_v11_to_v12(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_execute_batch_response_v11_to_v12(
	x: v11::ToEnvoySqliteExecuteBatchResponse,
) -> Result<v12::ToEnvoySqliteExecuteBatchResponse> {
	Ok(v12::ToEnvoySqliteExecuteBatchResponse {
		request_id: x.request_id,
		data: convert_sqlite_execute_batch_response_v11_to_v12(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_prove_tail_v11_to_v12(
	x: v11::ToEnvoySqliteProveTail,
) -> Result<v12::ToEnvoySqliteProveTail> {
	Ok(v12::ToEnvoySqliteProveTail {
		actor_id: x.actor_id,
		generation: x.generation,
	})
}

pub fn convert_to_envoy_pre_connect_v11_to_v12(
	x: v11::ToEnvoyPreConnect,
) -> Result<v12::ToEnvoyPreConnect> {
	Ok(v12::ToEnvoyPreConnect {
		worker_id: x.worker_id,
		envoy_connections: x.envoy_connections,
	})
}

pub fn convert_to_envoy_v11_to_v12(x: v11::ToEnvoy) -> Result<v12::ToEnvoy> {
	Ok(match x {
		v11::ToEnvoy::ToEnvoyInit(v) => {
			v12::ToEnvoy::ToEnvoyInit(convert_to_envoy_init_v11_to_v12(v)?)
		}
		v11::ToEnvoy::ToEnvoyCommands(v) => {
			v12::ToEnvoy::ToEnvoyCommands(convert_to_envoy_commands_v11_to_v12(v)?)
		}
		v11::ToEnvoy::ToEnvoyAckEvents(v) => {
			v12::ToEnvoy::ToEnvoyAckEvents(convert_to_envoy_ack_events_v11_to_v12(v)?)
		}
		v11::ToEnvoy::ToEnvoyKvResponse(v) => {
			v12::ToEnvoy::ToEnvoyKvResponse(convert_to_envoy_kv_response_v11_to_v12(v)?)
		}
		v11::ToEnvoy::ToEnvoyTunnelMessage(v) => {
			v12::ToEnvoy::ToEnvoyTunnelMessage(convert_to_envoy_tunnel_message_v11_to_v12(v)?)
		}
		v11::ToEnvoy::ToEnvoyPing(v) => {
			v12::ToEnvoy::ToEnvoyPing(convert_to_envoy_ping_v11_to_v12(v)?)
		}
		v11::ToEnvoy::ToEnvoySqliteGetPagesResponse(v) => {
			v12::ToEnvoy::ToEnvoySqliteGetPagesResponse(
				convert_to_envoy_sqlite_get_pages_response_v11_to_v12(v)?,
			)
		}
		v11::ToEnvoy::ToEnvoySqliteCommitResponse(v) => v12::ToEnvoy::ToEnvoySqliteCommitResponse(
			convert_to_envoy_sqlite_commit_response_v11_to_v12(v)?,
		),
		v11::ToEnvoy::ToEnvoySqliteCommitStageBeginResponse(v) => {
			v12::ToEnvoy::ToEnvoySqliteCommitStageBeginResponse(
				convert_to_envoy_sqlite_commit_stage_begin_response_v11_to_v12(v)?,
			)
		}
		v11::ToEnvoy::ToEnvoySqliteCommitStageSegmentResponse(v) => {
			v12::ToEnvoy::ToEnvoySqliteCommitStageSegmentResponse(
				convert_to_envoy_sqlite_commit_stage_segment_response_v11_to_v12(v)?,
			)
		}
		v11::ToEnvoy::ToEnvoySqliteCommitFinalizeResponse(v) => {
			v12::ToEnvoy::ToEnvoySqliteCommitFinalizeResponse(
				convert_to_envoy_sqlite_commit_finalize_response_v11_to_v12(v)?,
			)
		}
		v11::ToEnvoy::ToEnvoySqliteExecResponse(v) => v12::ToEnvoy::ToEnvoySqliteExecResponse(
			convert_to_envoy_sqlite_exec_response_v11_to_v12(v)?,
		),
		v11::ToEnvoy::ToEnvoySqliteExecuteResponse(v) => {
			v12::ToEnvoy::ToEnvoySqliteExecuteResponse(
				convert_to_envoy_sqlite_execute_response_v11_to_v12(v)?,
			)
		}
		v11::ToEnvoy::ToEnvoySqliteExecuteBatchResponse(v) => {
			v12::ToEnvoy::ToEnvoySqliteExecuteBatchResponse(
				convert_to_envoy_sqlite_execute_batch_response_v11_to_v12(v)?,
			)
		}
		v11::ToEnvoy::ToEnvoySqliteProveTail(v) => {
			v12::ToEnvoy::ToEnvoySqliteProveTail(convert_to_envoy_sqlite_prove_tail_v11_to_v12(v)?)
		}
		v11::ToEnvoy::ToEnvoyPreConnect(v) => {
			v12::ToEnvoy::ToEnvoyPreConnect(convert_to_envoy_pre_connect_v11_to_v12(v)?)
		}
	})
}

pub fn convert_to_envoy_conn_ping_v11_to_v12(
	x: v11::ToEnvoyConnPing,
) -> Result<v12::ToEnvoyConnPing> {
	Ok(v12::ToEnvoyConnPing {
		gateway_id: x.gateway_id,
		request_id: x.request_id,
		ts: x.ts,
	})
}

pub fn convert_to_envoy_conn_v11_to_v12(x: v11::ToEnvoyConn) -> Result<v12::ToEnvoyConn> {
	Ok(match x {
		v11::ToEnvoyConn::ToEnvoyConnPing(v) => {
			v12::ToEnvoyConn::ToEnvoyConnPing(convert_to_envoy_conn_ping_v11_to_v12(v)?)
		}
		v11::ToEnvoyConn::ToEnvoyConnClose => v12::ToEnvoyConn::ToEnvoyConnClose,
		v11::ToEnvoyConn::ToEnvoyCommands(v) => {
			v12::ToEnvoyConn::ToEnvoyCommands(convert_to_envoy_commands_v11_to_v12(v)?)
		}
		v11::ToEnvoyConn::ToEnvoyAckEvents(v) => {
			v12::ToEnvoyConn::ToEnvoyAckEvents(convert_to_envoy_ack_events_v11_to_v12(v)?)
		}
		v11::ToEnvoyConn::ToEnvoyTunnelMessage(v) => {
			v12::ToEnvoyConn::ToEnvoyTunnelMessage(convert_to_envoy_tunnel_message_v11_to_v12(v)?)
		}
	})
}

pub fn convert_to_gateway_pong_v11_to_v12(x: v11::ToGatewayPong) -> Result<v12::ToGatewayPong> {
	Ok(v12::ToGatewayPong {
		request_id: x.request_id,
		ts: x.ts,
	})
}

pub fn convert_to_gateway_v11_to_v12(x: v11::ToGateway) -> Result<v12::ToGateway> {
	Ok(match x {
		v11::ToGateway::ToGatewayPong(v) => {
			v12::ToGateway::ToGatewayPong(convert_to_gateway_pong_v11_to_v12(v)?)
		}
		v11::ToGateway::ToRivetTunnelMessage(v) => {
			v12::ToGateway::ToRivetTunnelMessage(convert_to_rivet_tunnel_message_v11_to_v12(v)?)
		}
	})
}

pub fn convert_to_outbound_actor_start_v11_to_v12(
	x: v11::ToOutboundActorStart,
) -> Result<v12::ToOutboundActorStart> {
	Ok(v12::ToOutboundActorStart {
		namespace_id: x.namespace_id,
		pool_name: x.pool_name,
		checkpoint: convert_actor_checkpoint_v11_to_v12(x.checkpoint)?,
		actor_config: convert_actor_config_v11_to_v12(x.actor_config)?,
	})
}

pub fn convert_to_outbound_v11_to_v12(x: v11::ToOutbound) -> Result<v12::ToOutbound> {
	Ok(match x {
		v11::ToOutbound::ToOutboundActorStart(v) => {
			v12::ToOutbound::ToOutboundActorStart(convert_to_outbound_actor_start_v11_to_v12(v)?)
		}
	})
}

pub fn convert_kv_metadata_v12_to_v11(x: v12::KvMetadata) -> Result<v11::KvMetadata> {
	Ok(v11::KvMetadata {
		version: x.version,
		update_ts: x.update_ts,
	})
}

pub fn convert_kv_list_range_query_v12_to_v11(
	x: v12::KvListRangeQuery,
) -> Result<v11::KvListRangeQuery> {
	Ok(v11::KvListRangeQuery {
		start: x.start,
		end: x.end,
		exclusive: x.exclusive,
	})
}

pub fn convert_kv_list_prefix_query_v12_to_v11(
	x: v12::KvListPrefixQuery,
) -> Result<v11::KvListPrefixQuery> {
	Ok(v11::KvListPrefixQuery { key: x.key })
}

pub fn convert_kv_list_query_v12_to_v11(x: v12::KvListQuery) -> Result<v11::KvListQuery> {
	Ok(match x {
		v12::KvListQuery::KvListAllQuery => v11::KvListQuery::KvListAllQuery,
		v12::KvListQuery::KvListRangeQuery(v) => {
			v11::KvListQuery::KvListRangeQuery(convert_kv_list_range_query_v12_to_v11(v)?)
		}
		v12::KvListQuery::KvListPrefixQuery(v) => {
			v11::KvListQuery::KvListPrefixQuery(convert_kv_list_prefix_query_v12_to_v11(v)?)
		}
	})
}

pub fn convert_kv_get_request_v12_to_v11(x: v12::KvGetRequest) -> Result<v11::KvGetRequest> {
	Ok(v11::KvGetRequest { keys: x.keys })
}

pub fn convert_kv_list_request_v12_to_v11(x: v12::KvListRequest) -> Result<v11::KvListRequest> {
	Ok(v11::KvListRequest {
		query: convert_kv_list_query_v12_to_v11(x.query)?,
		reverse: x.reverse,
		limit: x.limit,
	})
}

pub fn convert_kv_put_request_v12_to_v11(x: v12::KvPutRequest) -> Result<v11::KvPutRequest> {
	Ok(v11::KvPutRequest {
		keys: x.keys,
		values: x.values,
	})
}

pub fn convert_kv_delete_request_v12_to_v11(
	x: v12::KvDeleteRequest,
) -> Result<v11::KvDeleteRequest> {
	Ok(v11::KvDeleteRequest { keys: x.keys })
}

pub fn convert_kv_delete_range_request_v12_to_v11(
	x: v12::KvDeleteRangeRequest,
) -> Result<v11::KvDeleteRangeRequest> {
	Ok(v11::KvDeleteRangeRequest {
		start: x.start,
		end: x.end,
	})
}

pub fn convert_kv_error_response_v12_to_v11(
	x: v12::KvErrorResponse,
) -> Result<v11::KvErrorResponse> {
	Ok(v11::KvErrorResponse { message: x.message })
}

pub fn convert_kv_get_response_v12_to_v11(x: v12::KvGetResponse) -> Result<v11::KvGetResponse> {
	Ok(v11::KvGetResponse {
		keys: x.keys,
		values: x.values,
		metadata: x
			.metadata
			.into_iter()
			.map(|v| convert_kv_metadata_v12_to_v11(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_kv_list_response_v12_to_v11(x: v12::KvListResponse) -> Result<v11::KvListResponse> {
	Ok(v11::KvListResponse {
		keys: x.keys,
		values: x.values,
		metadata: x
			.metadata
			.into_iter()
			.map(|v| convert_kv_metadata_v12_to_v11(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_kv_request_data_v12_to_v11(x: v12::KvRequestData) -> Result<v11::KvRequestData> {
	Ok(match x {
		v12::KvRequestData::KvGetRequest(v) => {
			v11::KvRequestData::KvGetRequest(convert_kv_get_request_v12_to_v11(v)?)
		}
		v12::KvRequestData::KvListRequest(v) => {
			v11::KvRequestData::KvListRequest(convert_kv_list_request_v12_to_v11(v)?)
		}
		v12::KvRequestData::KvPutRequest(v) => {
			v11::KvRequestData::KvPutRequest(convert_kv_put_request_v12_to_v11(v)?)
		}
		v12::KvRequestData::KvDeleteRequest(v) => {
			v11::KvRequestData::KvDeleteRequest(convert_kv_delete_request_v12_to_v11(v)?)
		}
		v12::KvRequestData::KvDeleteRangeRequest(v) => {
			v11::KvRequestData::KvDeleteRangeRequest(convert_kv_delete_range_request_v12_to_v11(v)?)
		}
		v12::KvRequestData::KvDropRequest => v11::KvRequestData::KvDropRequest,
	})
}

pub fn convert_kv_response_data_v12_to_v11(x: v12::KvResponseData) -> Result<v11::KvResponseData> {
	Ok(match x {
		v12::KvResponseData::KvErrorResponse(v) => {
			v11::KvResponseData::KvErrorResponse(convert_kv_error_response_v12_to_v11(v)?)
		}
		v12::KvResponseData::KvGetResponse(v) => {
			v11::KvResponseData::KvGetResponse(convert_kv_get_response_v12_to_v11(v)?)
		}
		v12::KvResponseData::KvListResponse(v) => {
			v11::KvResponseData::KvListResponse(convert_kv_list_response_v12_to_v11(v)?)
		}
		v12::KvResponseData::KvPutResponse => v11::KvResponseData::KvPutResponse,
		v12::KvResponseData::KvDeleteResponse => v11::KvResponseData::KvDeleteResponse,
		v12::KvResponseData::KvDropResponse => v11::KvResponseData::KvDropResponse,
	})
}

pub fn convert_sqlite_dirty_page_v12_to_v11(
	x: v12::SqliteDirtyPage,
) -> Result<v11::SqliteDirtyPage> {
	Ok(v11::SqliteDirtyPage {
		pgno: x.pgno,
		bytes: x.bytes,
	})
}

pub fn convert_sqlite_fetched_page_v12_to_v11(
	x: v12::SqliteFetchedPage,
) -> Result<v11::SqliteFetchedPage> {
	Ok(v11::SqliteFetchedPage {
		pgno: x.pgno,
		bytes: x.bytes,
	})
}

pub fn convert_sqlite_get_pages_request_v12_to_v11(
	x: v12::SqliteGetPagesRequest,
) -> Result<v11::SqliteGetPagesRequest> {
	Ok(v11::SqliteGetPagesRequest {
		actor_id: x.actor_id,
		pgnos: x.pgnos,
		expected_generation: x.expected_generation,
		expected_head_txid: x.expected_head_txid,
	})
}

pub fn convert_sqlite_get_pages_ok_v12_to_v11(
	x: v12::SqliteGetPagesOk,
) -> Result<v11::SqliteGetPagesOk> {
	Ok(v11::SqliteGetPagesOk {
		pages: x
			.pages
			.into_iter()
			.map(|v| convert_sqlite_fetched_page_v12_to_v11(v))
			.collect::<Result<Vec<_>>>()?,
		head_txid: x.head_txid,
	})
}

pub fn convert_sqlite_error_response_v12_to_v11(
	x: v12::SqliteErrorResponse,
) -> Result<v11::SqliteErrorResponse> {
	Ok(v11::SqliteErrorResponse {
		group: x.group,
		code: x.code,
		message: x.message,
	})
}

pub fn convert_sqlite_get_pages_response_v12_to_v11(
	x: v12::SqliteGetPagesResponse,
) -> Result<v11::SqliteGetPagesResponse> {
	Ok(match x {
		v12::SqliteGetPagesResponse::SqliteGetPagesOk(v) => {
			v11::SqliteGetPagesResponse::SqliteGetPagesOk(convert_sqlite_get_pages_ok_v12_to_v11(
				v,
			)?)
		}
		v12::SqliteGetPagesResponse::SqliteErrorResponse(v) => {
			v11::SqliteGetPagesResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v12_to_v11(v)?,
			)
		}
	})
}

pub fn convert_sqlite_commit_request_v12_to_v11(
	x: v12::SqliteCommitRequest,
) -> Result<v11::SqliteCommitRequest> {
	Ok(v11::SqliteCommitRequest {
		actor_id: x.actor_id,
		dirty_pages: x
			.dirty_pages
			.into_iter()
			.map(|v| convert_sqlite_dirty_page_v12_to_v11(v))
			.collect::<Result<Vec<_>>>()?,
		db_size_pages: x.db_size_pages,
		now_ms: x.now_ms,
		expected_generation: x.expected_generation,
		expected_head_txid: x.expected_head_txid,
	})
}

pub fn convert_sqlite_commit_ok_v12_to_v11(x: v12::SqliteCommitOk) -> Result<v11::SqliteCommitOk> {
	Ok(v11::SqliteCommitOk {
		head_txid: x.head_txid,
	})
}

pub fn convert_sqlite_commit_response_v12_to_v11(
	x: v12::SqliteCommitResponse,
) -> Result<v11::SqliteCommitResponse> {
	Ok(match x {
		v12::SqliteCommitResponse::SqliteCommitOk(v) => {
			v11::SqliteCommitResponse::SqliteCommitOk(convert_sqlite_commit_ok_v12_to_v11(v)?)
		}
		v12::SqliteCommitResponse::SqliteErrorResponse(v) => {
			v11::SqliteCommitResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v12_to_v11(v)?,
			)
		}
	})
}

pub fn convert_sqlite_commit_stage_begin_request_v12_to_v11(
	x: v12::SqliteCommitStageBeginRequest,
) -> Result<v11::SqliteCommitStageBeginRequest> {
	Ok(v11::SqliteCommitStageBeginRequest {
		actor_id: x.actor_id,
		expected_generation: x.expected_generation,
		expected_head_txid: x.expected_head_txid,
	})
}

pub fn convert_sqlite_commit_stage_begin_ok_v12_to_v11(
	x: v12::SqliteCommitStageBeginOk,
) -> Result<v11::SqliteCommitStageBeginOk> {
	Ok(v11::SqliteCommitStageBeginOk { txid: x.txid })
}

pub fn convert_sqlite_commit_stage_begin_response_v12_to_v11(
	x: v12::SqliteCommitStageBeginResponse,
) -> Result<v11::SqliteCommitStageBeginResponse> {
	Ok(match x {
		v12::SqliteCommitStageBeginResponse::SqliteCommitStageBeginOk(v) => {
			v11::SqliteCommitStageBeginResponse::SqliteCommitStageBeginOk(
				convert_sqlite_commit_stage_begin_ok_v12_to_v11(v)?,
			)
		}
		v12::SqliteCommitStageBeginResponse::SqliteErrorResponse(v) => {
			v11::SqliteCommitStageBeginResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v12_to_v11(v)?,
			)
		}
	})
}

pub fn convert_sqlite_commit_stage_segment_request_v12_to_v11(
	x: v12::SqliteCommitStageSegmentRequest,
) -> Result<v11::SqliteCommitStageSegmentRequest> {
	Ok(v11::SqliteCommitStageSegmentRequest {
		actor_id: x.actor_id,
		expected_generation: x.expected_generation,
		txid: x.txid,
		first_pgno: x.first_pgno,
		dirty_pages: x
			.dirty_pages
			.into_iter()
			.map(|v| convert_sqlite_dirty_page_v12_to_v11(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_sqlite_commit_stage_segment_ok_v12_to_v11(
	x: v12::SqliteCommitStageSegmentOk,
) -> Result<v11::SqliteCommitStageSegmentOk> {
	Ok(v11::SqliteCommitStageSegmentOk {
		staged_bytes: x.staged_bytes,
	})
}

pub fn convert_sqlite_commit_stage_segment_response_v12_to_v11(
	x: v12::SqliteCommitStageSegmentResponse,
) -> Result<v11::SqliteCommitStageSegmentResponse> {
	Ok(match x {
		v12::SqliteCommitStageSegmentResponse::SqliteCommitStageSegmentOk(v) => {
			v11::SqliteCommitStageSegmentResponse::SqliteCommitStageSegmentOk(
				convert_sqlite_commit_stage_segment_ok_v12_to_v11(v)?,
			)
		}
		v12::SqliteCommitStageSegmentResponse::SqliteErrorResponse(v) => {
			v11::SqliteCommitStageSegmentResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v12_to_v11(v)?,
			)
		}
	})
}

pub fn convert_sqlite_commit_finalize_request_v12_to_v11(
	x: v12::SqliteCommitFinalizeRequest,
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

pub fn convert_sqlite_commit_finalize_ok_v12_to_v11(
	x: v12::SqliteCommitFinalizeOk,
) -> Result<v11::SqliteCommitFinalizeOk> {
	Ok(v11::SqliteCommitFinalizeOk {
		head_txid: x.head_txid,
	})
}

pub fn convert_sqlite_commit_finalize_response_v12_to_v11(
	x: v12::SqliteCommitFinalizeResponse,
) -> Result<v11::SqliteCommitFinalizeResponse> {
	Ok(match x {
		v12::SqliteCommitFinalizeResponse::SqliteCommitFinalizeOk(v) => {
			v11::SqliteCommitFinalizeResponse::SqliteCommitFinalizeOk(
				convert_sqlite_commit_finalize_ok_v12_to_v11(v)?,
			)
		}
		v12::SqliteCommitFinalizeResponse::SqliteErrorResponse(v) => {
			v11::SqliteCommitFinalizeResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v12_to_v11(v)?,
			)
		}
	})
}

pub fn convert_sqlite_value_integer_v12_to_v11(
	x: v12::SqliteValueInteger,
) -> Result<v11::SqliteValueInteger> {
	Ok(v11::SqliteValueInteger { value: x.value })
}

pub fn convert_sqlite_value_float_v12_to_v11(
	x: v12::SqliteValueFloat,
) -> Result<v11::SqliteValueFloat> {
	Ok(v11::SqliteValueFloat { value: x.value })
}

pub fn convert_sqlite_value_text_v12_to_v11(
	x: v12::SqliteValueText,
) -> Result<v11::SqliteValueText> {
	Ok(v11::SqliteValueText { value: x.value })
}

pub fn convert_sqlite_value_blob_v12_to_v11(
	x: v12::SqliteValueBlob,
) -> Result<v11::SqliteValueBlob> {
	Ok(v11::SqliteValueBlob { value: x.value })
}

pub fn convert_sqlite_bind_param_v12_to_v11(
	x: v12::SqliteBindParam,
) -> Result<v11::SqliteBindParam> {
	Ok(match x {
		v12::SqliteBindParam::SqliteValueNull => v11::SqliteBindParam::SqliteValueNull,
		v12::SqliteBindParam::SqliteValueInteger(v) => {
			v11::SqliteBindParam::SqliteValueInteger(convert_sqlite_value_integer_v12_to_v11(v)?)
		}
		v12::SqliteBindParam::SqliteValueFloat(v) => {
			v11::SqliteBindParam::SqliteValueFloat(convert_sqlite_value_float_v12_to_v11(v)?)
		}
		v12::SqliteBindParam::SqliteValueText(v) => {
			v11::SqliteBindParam::SqliteValueText(convert_sqlite_value_text_v12_to_v11(v)?)
		}
		v12::SqliteBindParam::SqliteValueBlob(v) => {
			v11::SqliteBindParam::SqliteValueBlob(convert_sqlite_value_blob_v12_to_v11(v)?)
		}
	})
}

pub fn convert_sqlite_column_value_v12_to_v11(
	x: v12::SqliteColumnValue,
) -> Result<v11::SqliteColumnValue> {
	Ok(match x {
		v12::SqliteColumnValue::SqliteValueNull => v11::SqliteColumnValue::SqliteValueNull,
		v12::SqliteColumnValue::SqliteValueInteger(v) => {
			v11::SqliteColumnValue::SqliteValueInteger(convert_sqlite_value_integer_v12_to_v11(v)?)
		}
		v12::SqliteColumnValue::SqliteValueFloat(v) => {
			v11::SqliteColumnValue::SqliteValueFloat(convert_sqlite_value_float_v12_to_v11(v)?)
		}
		v12::SqliteColumnValue::SqliteValueText(v) => {
			v11::SqliteColumnValue::SqliteValueText(convert_sqlite_value_text_v12_to_v11(v)?)
		}
		v12::SqliteColumnValue::SqliteValueBlob(v) => {
			v11::SqliteColumnValue::SqliteValueBlob(convert_sqlite_value_blob_v12_to_v11(v)?)
		}
	})
}

pub fn convert_sqlite_query_result_v12_to_v11(
	x: v12::SqliteQueryResult,
) -> Result<v11::SqliteQueryResult> {
	Ok(v11::SqliteQueryResult {
		columns: x.columns,
		rows: x
			.rows
			.into_iter()
			.map(|v| {
				v.into_iter()
					.map(|v| convert_sqlite_column_value_v12_to_v11(v))
					.collect::<Result<Vec<_>>>()
			})
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_sqlite_execute_result_v12_to_v11(
	x: v12::SqliteExecuteResult,
) -> Result<v11::SqliteExecuteResult> {
	Ok(v11::SqliteExecuteResult {
		columns: x.columns,
		rows: x
			.rows
			.into_iter()
			.map(|v| {
				v.into_iter()
					.map(|v| convert_sqlite_column_value_v12_to_v11(v))
					.collect::<Result<Vec<_>>>()
			})
			.collect::<Result<Vec<_>>>()?,
		changes: x.changes,
		last_insert_row_id: x.last_insert_row_id,
	})
}

pub fn convert_sqlite_exec_request_v12_to_v11(
	x: v12::SqliteExecRequest,
) -> Result<v11::SqliteExecRequest> {
	Ok(v11::SqliteExecRequest {
		namespace_id: x.namespace_id,
		actor_id: x.actor_id,
		generation: x.generation,
		sql: x.sql,
	})
}

pub fn convert_sqlite_execute_request_v12_to_v11(
	x: v12::SqliteExecuteRequest,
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
					.map(|v| convert_sqlite_bind_param_v12_to_v11(v))
					.collect::<Result<Vec<_>>>()
			})
			.transpose()?,
	})
}

pub fn convert_sqlite_batch_statement_v12_to_v11(
	x: v12::SqliteBatchStatement,
) -> Result<v11::SqliteBatchStatement> {
	Ok(v11::SqliteBatchStatement {
		sql: x.sql,
		params: x
			.params
			.map(|v| {
				v.into_iter()
					.map(|v| convert_sqlite_bind_param_v12_to_v11(v))
					.collect::<Result<Vec<_>>>()
			})
			.transpose()?,
	})
}

pub fn convert_sqlite_execute_batch_request_v12_to_v11(
	x: v12::SqliteExecuteBatchRequest,
) -> Result<v11::SqliteExecuteBatchRequest> {
	Ok(v11::SqliteExecuteBatchRequest {
		namespace_id: x.namespace_id,
		actor_id: x.actor_id,
		generation: x.generation,
		statements: x
			.statements
			.into_iter()
			.map(|v| convert_sqlite_batch_statement_v12_to_v11(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_sqlite_exec_ok_v12_to_v11(x: v12::SqliteExecOk) -> Result<v11::SqliteExecOk> {
	Ok(v11::SqliteExecOk {
		result: convert_sqlite_query_result_v12_to_v11(x.result)?,
	})
}

pub fn convert_sqlite_execute_ok_v12_to_v11(
	x: v12::SqliteExecuteOk,
) -> Result<v11::SqliteExecuteOk> {
	Ok(v11::SqliteExecuteOk {
		result: convert_sqlite_execute_result_v12_to_v11(x.result)?,
	})
}

pub fn convert_sqlite_execute_batch_ok_v12_to_v11(
	x: v12::SqliteExecuteBatchOk,
) -> Result<v11::SqliteExecuteBatchOk> {
	Ok(v11::SqliteExecuteBatchOk {
		results: x
			.results
			.into_iter()
			.map(|v| convert_sqlite_execute_result_v12_to_v11(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_sqlite_exec_response_v12_to_v11(
	x: v12::SqliteExecResponse,
) -> Result<v11::SqliteExecResponse> {
	Ok(match x {
		v12::SqliteExecResponse::SqliteExecOk(v) => {
			v11::SqliteExecResponse::SqliteExecOk(convert_sqlite_exec_ok_v12_to_v11(v)?)
		}
		v12::SqliteExecResponse::SqliteErrorResponse(v) => {
			v11::SqliteExecResponse::SqliteErrorResponse(convert_sqlite_error_response_v12_to_v11(
				v,
			)?)
		}
	})
}

pub fn convert_sqlite_execute_response_v12_to_v11(
	x: v12::SqliteExecuteResponse,
) -> Result<v11::SqliteExecuteResponse> {
	Ok(match x {
		v12::SqliteExecuteResponse::SqliteExecuteOk(v) => {
			v11::SqliteExecuteResponse::SqliteExecuteOk(convert_sqlite_execute_ok_v12_to_v11(v)?)
		}
		v12::SqliteExecuteResponse::SqliteErrorResponse(v) => {
			v11::SqliteExecuteResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v12_to_v11(v)?,
			)
		}
	})
}

pub fn convert_sqlite_execute_batch_response_v12_to_v11(
	x: v12::SqliteExecuteBatchResponse,
) -> Result<v11::SqliteExecuteBatchResponse> {
	Ok(match x {
		v12::SqliteExecuteBatchResponse::SqliteExecuteBatchOk(v) => {
			v11::SqliteExecuteBatchResponse::SqliteExecuteBatchOk(
				convert_sqlite_execute_batch_ok_v12_to_v11(v)?,
			)
		}
		v12::SqliteExecuteBatchResponse::SqliteErrorResponse(v) => {
			v11::SqliteExecuteBatchResponse::SqliteErrorResponse(
				convert_sqlite_error_response_v12_to_v11(v)?,
			)
		}
	})
}

pub fn convert_stop_code_v12_to_v11(x: v12::StopCode) -> Result<v11::StopCode> {
	Ok(match x {
		v12::StopCode::Ok => v11::StopCode::Ok,
		v12::StopCode::Error => v11::StopCode::Error,
	})
}

pub fn convert_actor_name_v12_to_v11(x: v12::ActorName) -> Result<v11::ActorName> {
	Ok(v11::ActorName {
		metadata: x.metadata,
	})
}

pub fn convert_actor_config_v12_to_v11(x: v12::ActorConfig) -> Result<v11::ActorConfig> {
	Ok(v11::ActorConfig {
		name: x.name,
		key: x.key,
		create_ts: x.create_ts,
		input: x.input,
	})
}

pub fn convert_actor_checkpoint_v12_to_v11(
	x: v12::ActorCheckpoint,
) -> Result<v11::ActorCheckpoint> {
	Ok(v11::ActorCheckpoint {
		actor_id: x.actor_id,
		generation: x.generation,
		index: x.index,
	})
}

pub fn convert_actor_intent_v12_to_v11(x: v12::ActorIntent) -> Result<v11::ActorIntent> {
	Ok(match x {
		v12::ActorIntent::ActorIntentSleep => v11::ActorIntent::ActorIntentSleep,
		v12::ActorIntent::ActorIntentStop => v11::ActorIntent::ActorIntentStop,
	})
}

pub fn convert_actor_state_stopped_v12_to_v11(
	x: v12::ActorStateStopped,
) -> Result<v11::ActorStateStopped> {
	Ok(v11::ActorStateStopped {
		code: convert_stop_code_v12_to_v11(x.code)?,
		message: x.message,
	})
}

pub fn convert_actor_state_v12_to_v11(x: v12::ActorState) -> Result<v11::ActorState> {
	Ok(match x {
		v12::ActorState::ActorStateRunning => v11::ActorState::ActorStateRunning,
		v12::ActorState::ActorStateStopped(v) => {
			v11::ActorState::ActorStateStopped(convert_actor_state_stopped_v12_to_v11(v)?)
		}
	})
}

pub fn convert_event_actor_intent_v12_to_v11(
	x: v12::EventActorIntent,
) -> Result<v11::EventActorIntent> {
	Ok(v11::EventActorIntent {
		intent: convert_actor_intent_v12_to_v11(x.intent)?,
	})
}

pub fn convert_event_actor_state_update_v12_to_v11(
	x: v12::EventActorStateUpdate,
) -> Result<v11::EventActorStateUpdate> {
	Ok(v11::EventActorStateUpdate {
		state: convert_actor_state_v12_to_v11(x.state)?,
	})
}

pub fn convert_event_actor_set_alarm_v12_to_v11(
	x: v12::EventActorSetAlarm,
) -> Result<v11::EventActorSetAlarm> {
	Ok(v11::EventActorSetAlarm {
		alarm_ts: x.alarm_ts,
	})
}

pub fn convert_event_actor_ack_alarm_v12_to_v11(
	x: v12::EventActorAckAlarm,
) -> Result<v11::EventActorAckAlarm> {
	Ok(v11::EventActorAckAlarm {
		through_ts: x.through_ts,
	})
}

pub fn convert_event_v12_to_v11(x: v12::Event) -> Result<v11::Event> {
	Ok(match x {
		v12::Event::EventActorIntent(v) => {
			v11::Event::EventActorIntent(convert_event_actor_intent_v12_to_v11(v)?)
		}
		v12::Event::EventActorStateUpdate(v) => {
			v11::Event::EventActorStateUpdate(convert_event_actor_state_update_v12_to_v11(v)?)
		}
		v12::Event::EventActorSetAlarm(v) => {
			v11::Event::EventActorSetAlarm(convert_event_actor_set_alarm_v12_to_v11(v)?)
		}
		v12::Event::EventActorAckAlarm(v) => {
			v11::Event::EventActorAckAlarm(convert_event_actor_ack_alarm_v12_to_v11(v)?)
		}
		v12::Event::EventActorAlarmProgress => v11::Event::EventActorAlarmProgress,
	})
}

pub fn convert_event_wrapper_v12_to_v11(x: v12::EventWrapper) -> Result<v11::EventWrapper> {
	Ok(v11::EventWrapper {
		checkpoint: convert_actor_checkpoint_v12_to_v11(x.checkpoint)?,
		inner: convert_event_v12_to_v11(x.inner)?,
	})
}

pub fn convert_preloaded_kv_entry_v12_to_v11(
	x: v12::PreloadedKvEntry,
) -> Result<v11::PreloadedKvEntry> {
	Ok(v11::PreloadedKvEntry {
		key: x.key,
		value: x.value,
		metadata: convert_kv_metadata_v12_to_v11(x.metadata)?,
	})
}

pub fn convert_preloaded_kv_v12_to_v11(x: v12::PreloadedKv) -> Result<v11::PreloadedKv> {
	Ok(v11::PreloadedKv {
		entries: x
			.entries
			.into_iter()
			.map(|v| convert_preloaded_kv_entry_v12_to_v11(v))
			.collect::<Result<Vec<_>>>()?,
		requested_get_keys: x.requested_get_keys,
		requested_prefixes: x.requested_prefixes,
	})
}

pub fn convert_hibernating_request_v12_to_v11(
	x: v12::HibernatingRequest,
) -> Result<v11::HibernatingRequest> {
	Ok(v11::HibernatingRequest {
		gateway_id: x.gateway_id,
		request_id: x.request_id,
	})
}

pub fn convert_actor_fork_link_v12_to_v11(x: v12::ActorForkLink) -> Result<v11::ActorForkLink> {
	Ok(v11::ActorForkLink {
		actor_id: x.actor_id,
		key: x.key,
		forked_at: x.forked_at,
	})
}

pub fn convert_actor_fork_v12_to_v11(x: v12::ActorFork) -> Result<v11::ActorFork> {
	Ok(v11::ActorFork {
		fork_id: x.fork_id,
		actor_id: x.actor_id,
		key: x.key,
		forked_at: x.forked_at,
		chain: x
			.chain
			.into_iter()
			.map(|v| convert_actor_fork_link_v12_to_v11(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_command_start_actor_v12_to_v11(
	x: v12::CommandStartActor,
) -> Result<v11::CommandStartActor> {
	Ok(v11::CommandStartActor {
		config: convert_actor_config_v12_to_v11(x.config)?,
		hibernating_requests: x
			.hibernating_requests
			.into_iter()
			.map(|v| convert_hibernating_request_v12_to_v11(v))
			.collect::<Result<Vec<_>>>()?,
		preloaded_kv: x
			.preloaded_kv
			.map(|v| convert_preloaded_kv_v12_to_v11(v))
			.transpose()?,
		fork: x
			.fork
			.map(|v| convert_actor_fork_v12_to_v11(v))
			.transpose()?,
	})
}

pub fn convert_stop_actor_reason_v12_to_v11(
	x: v12::StopActorReason,
) -> Result<v11::StopActorReason> {
	Ok(match x {
		v12::StopActorReason::SleepIntent => v11::StopActorReason::SleepIntent,
		v12::StopActorReason::StopIntent => v11::StopActorReason::StopIntent,
		v12::StopActorReason::Destroy => v11::StopActorReason::Destroy,
		v12::StopActorReason::GoingAway => v11::StopActorReason::GoingAway,
		v12::StopActorReason::Lost => v11::StopActorReason::Lost,
	})
}

pub fn convert_command_stop_actor_v12_to_v11(
	x: v12::CommandStopActor,
) -> Result<v11::CommandStopActor> {
	Ok(v11::CommandStopActor {
		reason: convert_stop_actor_reason_v12_to_v11(x.reason)?,
	})
}

pub fn convert_command_v12_to_v11(x: v12::Command) -> Result<v11::Command> {
	Ok(match x {
		v12::Command::CommandStartActor(v) => {
			v11::Command::CommandStartActor(convert_command_start_actor_v12_to_v11(v)?)
		}
		v12::Command::CommandStopActor(v) => {
			v11::Command::CommandStopActor(convert_command_stop_actor_v12_to_v11(v)?)
		}
	})
}

pub fn convert_command_wrapper_v12_to_v11(x: v12::CommandWrapper) -> Result<v11::CommandWrapper> {
	Ok(v11::CommandWrapper {
		checkpoint: convert_actor_checkpoint_v12_to_v11(x.checkpoint)?,
		inner: convert_command_v12_to_v11(x.inner)?,
		group: x.group,
	})
}

pub fn convert_actor_command_key_data_v12_to_v11(
	x: v12::ActorCommandKeyData,
) -> Result<v11::ActorCommandKeyData> {
	Ok(match x {
		v12::ActorCommandKeyData::CommandStartActor(v) => {
			v11::ActorCommandKeyData::CommandStartActor(convert_command_start_actor_v12_to_v11(v)?)
		}
		v12::ActorCommandKeyData::CommandStopActor(v) => {
			v11::ActorCommandKeyData::CommandStopActor(convert_command_stop_actor_v12_to_v11(v)?)
		}
	})
}

pub fn convert_message_id_v12_to_v11(x: v12::MessageId) -> Result<v11::MessageId> {
	Ok(v11::MessageId {
		gateway_id: x.gateway_id,
		request_id: x.request_id,
		message_index: x.message_index,
	})
}

pub fn convert_to_envoy_request_start_v12_to_v11(
	x: v12::ToEnvoyRequestStart,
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

pub fn convert_to_envoy_request_chunk_v12_to_v11(
	x: v12::ToEnvoyRequestChunk,
) -> Result<v11::ToEnvoyRequestChunk> {
	Ok(v11::ToEnvoyRequestChunk {
		body: x.body,
		finish: x.finish,
	})
}

pub fn convert_to_rivet_request_body_window_update_v12_to_v11(
	x: v12::ToRivetRequestBodyWindowUpdate,
) -> Result<v11::ToRivetRequestBodyWindowUpdate> {
	Ok(v11::ToRivetRequestBodyWindowUpdate {
		consumed_bytes: x.consumed_bytes,
	})
}

pub fn convert_http_stream_abort_reason_kind_v12_to_v11(
	x: v12::HttpStreamAbortReasonKind,
) -> Result<v11::HttpStreamAbortReasonKind> {
	Ok(match x {
		v12::HttpStreamAbortReasonKind::Unknown => v11::HttpStreamAbortReasonKind::Unknown,
		v12::HttpStreamAbortReasonKind::Cancelled => v11::HttpStreamAbortReasonKind::Cancelled,
		v12::HttpStreamAbortReasonKind::HandlerError => {
			v11::HttpStreamAbortReasonKind::HandlerError
		}
		v12::HttpStreamAbortReasonKind::InternalError => {
			v11::HttpStreamAbortReasonKind::InternalError
		}
	})
}

pub fn convert_http_stream_abort_reason_v12_to_v11(
	x: v12::HttpStreamAbortReason,
) -> Result<v11::HttpStreamAbortReason> {
	Ok(v11::HttpStreamAbortReason {
		kind: convert_http_stream_abort_reason_kind_v12_to_v11(x.kind)?,
		detail: x.detail,
	})
}

pub fn convert_to_envoy_request_abort_v12_to_v11(
	x: v12::ToEnvoyRequestAbort,
) -> Result<v11::ToEnvoyRequestAbort> {
	Ok(v11::ToEnvoyRequestAbort {
		actor_id: x.actor_id,
		actor_generation: x.actor_generation,
		reason: convert_http_stream_abort_reason_v12_to_v11(x.reason)?,
	})
}

pub fn convert_to_rivet_response_start_v12_to_v11(
	x: v12::ToRivetResponseStart,
) -> Result<v11::ToRivetResponseStart> {
	Ok(v11::ToRivetResponseStart {
		status: x.status,
		headers: x.headers,
		body: x.body,
		stream: x.stream,
	})
}

pub fn convert_to_rivet_response_chunk_v12_to_v11(
	x: v12::ToRivetResponseChunk,
) -> Result<v11::ToRivetResponseChunk> {
	Ok(v11::ToRivetResponseChunk {
		body: x.body,
		finish: x.finish,
	})
}

pub fn convert_to_envoy_response_body_window_update_v12_to_v11(
	x: v12::ToEnvoyResponseBodyWindowUpdate,
) -> Result<v11::ToEnvoyResponseBodyWindowUpdate> {
	Ok(v11::ToEnvoyResponseBodyWindowUpdate {
		consumed_bytes: x.consumed_bytes,
	})
}

pub fn convert_to_rivet_response_abort_v12_to_v11(
	x: v12::ToRivetResponseAbort,
) -> Result<v11::ToRivetResponseAbort> {
	Ok(v11::ToRivetResponseAbort {
		reason: convert_http_stream_abort_reason_v12_to_v11(x.reason)?,
	})
}

pub fn convert_to_envoy_web_socket_open_v12_to_v11(
	x: v12::ToEnvoyWebSocketOpen,
) -> Result<v11::ToEnvoyWebSocketOpen> {
	Ok(v11::ToEnvoyWebSocketOpen {
		actor_id: x.actor_id,
		actor_generation: x.actor_generation,
		path: x.path,
		headers: x.headers,
		group: x.group,
	})
}

pub fn convert_to_envoy_web_socket_message_v12_to_v11(
	x: v12::ToEnvoyWebSocketMessage,
) -> Result<v11::ToEnvoyWebSocketMessage> {
	Ok(v11::ToEnvoyWebSocketMessage {
		data: x.data,
		binary: x.binary,
	})
}

pub fn convert_to_envoy_web_socket_close_v12_to_v11(
	x: v12::ToEnvoyWebSocketClose,
) -> Result<v11::ToEnvoyWebSocketClose> {
	Ok(v11::ToEnvoyWebSocketClose {
		code: x.code,
		reason: x.reason,
	})
}

pub fn convert_to_rivet_web_socket_open_v12_to_v11(
	x: v12::ToRivetWebSocketOpen,
) -> Result<v11::ToRivetWebSocketOpen> {
	Ok(v11::ToRivetWebSocketOpen {
		can_hibernate: x.can_hibernate,
	})
}

pub fn convert_to_rivet_web_socket_message_v12_to_v11(
	x: v12::ToRivetWebSocketMessage,
) -> Result<v11::ToRivetWebSocketMessage> {
	Ok(v11::ToRivetWebSocketMessage {
		data: x.data,
		binary: x.binary,
	})
}

pub fn convert_to_rivet_web_socket_message_ack_v12_to_v11(
	x: v12::ToRivetWebSocketMessageAck,
) -> Result<v11::ToRivetWebSocketMessageAck> {
	Ok(v11::ToRivetWebSocketMessageAck { index: x.index })
}

pub fn convert_to_rivet_web_socket_close_v12_to_v11(
	x: v12::ToRivetWebSocketClose,
) -> Result<v11::ToRivetWebSocketClose> {
	Ok(v11::ToRivetWebSocketClose {
		code: x.code,
		reason: x.reason,
		hibernate: x.hibernate,
	})
}

pub fn convert_to_rivet_tunnel_message_kind_v12_to_v11(
	x: v12::ToRivetTunnelMessageKind,
) -> Result<v11::ToRivetTunnelMessageKind> {
	Ok(match x {
		v12::ToRivetTunnelMessageKind::ToRivetResponseStart(v) => {
			v11::ToRivetTunnelMessageKind::ToRivetResponseStart(
				convert_to_rivet_response_start_v12_to_v11(v)?,
			)
		}
		v12::ToRivetTunnelMessageKind::ToRivetResponseChunk(v) => {
			v11::ToRivetTunnelMessageKind::ToRivetResponseChunk(
				convert_to_rivet_response_chunk_v12_to_v11(v)?,
			)
		}
		v12::ToRivetTunnelMessageKind::ToRivetResponseAbort(v) => {
			v11::ToRivetTunnelMessageKind::ToRivetResponseAbort(
				convert_to_rivet_response_abort_v12_to_v11(v)?,
			)
		}
		v12::ToRivetTunnelMessageKind::ToRivetRequestBodyWindowUpdate(v) => {
			v11::ToRivetTunnelMessageKind::ToRivetRequestBodyWindowUpdate(
				convert_to_rivet_request_body_window_update_v12_to_v11(v)?,
			)
		}
		v12::ToRivetTunnelMessageKind::ToRivetRequestBodyCancel => {
			v11::ToRivetTunnelMessageKind::ToRivetRequestBodyCancel
		}
		v12::ToRivetTunnelMessageKind::ToRivetWebSocketOpen(v) => {
			v11::ToRivetTunnelMessageKind::ToRivetWebSocketOpen(
				convert_to_rivet_web_socket_open_v12_to_v11(v)?,
			)
		}
		v12::ToRivetTunnelMessageKind::ToRivetWebSocketMessage(v) => {
			v11::ToRivetTunnelMessageKind::ToRivetWebSocketMessage(
				convert_to_rivet_web_socket_message_v12_to_v11(v)?,
			)
		}
		v12::ToRivetTunnelMessageKind::ToRivetWebSocketMessageAck(v) => {
			v11::ToRivetTunnelMessageKind::ToRivetWebSocketMessageAck(
				convert_to_rivet_web_socket_message_ack_v12_to_v11(v)?,
			)
		}
		v12::ToRivetTunnelMessageKind::ToRivetWebSocketClose(v) => {
			v11::ToRivetTunnelMessageKind::ToRivetWebSocketClose(
				convert_to_rivet_web_socket_close_v12_to_v11(v)?,
			)
		}
	})
}

pub fn convert_to_rivet_tunnel_message_v12_to_v11(
	x: v12::ToRivetTunnelMessage,
) -> Result<v11::ToRivetTunnelMessage> {
	Ok(v11::ToRivetTunnelMessage {
		message_id: convert_message_id_v12_to_v11(x.message_id)?,
		message_kind: convert_to_rivet_tunnel_message_kind_v12_to_v11(x.message_kind)?,
	})
}

pub fn convert_to_envoy_tunnel_message_kind_v12_to_v11(
	x: v12::ToEnvoyTunnelMessageKind,
) -> Result<v11::ToEnvoyTunnelMessageKind> {
	Ok(match x {
		v12::ToEnvoyTunnelMessageKind::ToEnvoyRequestStart(v) => {
			v11::ToEnvoyTunnelMessageKind::ToEnvoyRequestStart(
				convert_to_envoy_request_start_v12_to_v11(v)?,
			)
		}
		v12::ToEnvoyTunnelMessageKind::ToEnvoyRequestChunk(v) => {
			v11::ToEnvoyTunnelMessageKind::ToEnvoyRequestChunk(
				convert_to_envoy_request_chunk_v12_to_v11(v)?,
			)
		}
		v12::ToEnvoyTunnelMessageKind::ToEnvoyRequestAbort(v) => {
			v11::ToEnvoyTunnelMessageKind::ToEnvoyRequestAbort(
				convert_to_envoy_request_abort_v12_to_v11(v)?,
			)
		}
		v12::ToEnvoyTunnelMessageKind::ToEnvoyRequestBodyCancel => {
			v11::ToEnvoyTunnelMessageKind::ToEnvoyRequestBodyCancel
		}
		v12::ToEnvoyTunnelMessageKind::ToEnvoyResponseBodyWindowUpdate(v) => {
			v11::ToEnvoyTunnelMessageKind::ToEnvoyResponseBodyWindowUpdate(
				convert_to_envoy_response_body_window_update_v12_to_v11(v)?,
			)
		}
		v12::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketOpen(v) => {
			v11::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketOpen(
				convert_to_envoy_web_socket_open_v12_to_v11(v)?,
			)
		}
		v12::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketMessage(v) => {
			v11::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketMessage(
				convert_to_envoy_web_socket_message_v12_to_v11(v)?,
			)
		}
		v12::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketClose(v) => {
			v11::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketClose(
				convert_to_envoy_web_socket_close_v12_to_v11(v)?,
			)
		}
	})
}

pub fn convert_to_envoy_tunnel_message_v12_to_v11(
	x: v12::ToEnvoyTunnelMessage,
) -> Result<v11::ToEnvoyTunnelMessage> {
	Ok(v11::ToEnvoyTunnelMessage {
		message_id: convert_message_id_v12_to_v11(x.message_id)?,
		message_kind: convert_to_envoy_tunnel_message_kind_v12_to_v11(x.message_kind)?,
	})
}

pub fn convert_to_envoy_ping_v12_to_v11(x: v12::ToEnvoyPing) -> Result<v11::ToEnvoyPing> {
	Ok(v11::ToEnvoyPing { ts: x.ts })
}

pub fn convert_to_rivet_metadata_v12_to_v11(
	x: v12::ToRivetMetadata,
) -> Result<v11::ToRivetMetadata> {
	Ok(v11::ToRivetMetadata {
		prepopulate_actor_names: x
			.prepopulate_actor_names
			.map(|v| {
				v.into_iter()
					.map(|(k, v)| -> Result<_> { Ok((k, convert_actor_name_v12_to_v11(v)?)) })
					.collect::<Result<_>>()
			})
			.transpose()?,
		metadata: x.metadata,
	})
}

pub fn convert_to_rivet_events_v12_to_v11(x: v12::ToRivetEvents) -> Result<v11::ToRivetEvents> {
	Ok(x.into_iter()
		.map(|v| convert_event_wrapper_v12_to_v11(v))
		.collect::<Result<Vec<_>>>()?)
}

pub fn convert_to_rivet_ack_commands_v12_to_v11(
	x: v12::ToRivetAckCommands,
) -> Result<v11::ToRivetAckCommands> {
	Ok(v11::ToRivetAckCommands {
		last_command_checkpoints: x
			.last_command_checkpoints
			.into_iter()
			.map(|v| convert_actor_checkpoint_v12_to_v11(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_to_rivet_pong_v12_to_v11(x: v12::ToRivetPong) -> Result<v11::ToRivetPong> {
	Ok(v11::ToRivetPong { ts: x.ts })
}

pub fn convert_to_rivet_kv_request_v12_to_v11(
	x: v12::ToRivetKvRequest,
) -> Result<v11::ToRivetKvRequest> {
	Ok(v11::ToRivetKvRequest {
		actor_id: x.actor_id,
		request_id: x.request_id,
		data: convert_kv_request_data_v12_to_v11(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_get_pages_request_v12_to_v11(
	x: v12::ToRivetSqliteGetPagesRequest,
) -> Result<v11::ToRivetSqliteGetPagesRequest> {
	Ok(v11::ToRivetSqliteGetPagesRequest {
		request_id: x.request_id,
		data: convert_sqlite_get_pages_request_v12_to_v11(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_commit_request_v12_to_v11(
	x: v12::ToRivetSqliteCommitRequest,
) -> Result<v11::ToRivetSqliteCommitRequest> {
	Ok(v11::ToRivetSqliteCommitRequest {
		request_id: x.request_id,
		data: convert_sqlite_commit_request_v12_to_v11(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_commit_stage_begin_request_v12_to_v11(
	x: v12::ToRivetSqliteCommitStageBeginRequest,
) -> Result<v11::ToRivetSqliteCommitStageBeginRequest> {
	Ok(v11::ToRivetSqliteCommitStageBeginRequest {
		request_id: x.request_id,
		data: convert_sqlite_commit_stage_begin_request_v12_to_v11(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_commit_stage_segment_request_v12_to_v11(
	x: v12::ToRivetSqliteCommitStageSegmentRequest,
) -> Result<v11::ToRivetSqliteCommitStageSegmentRequest> {
	Ok(v11::ToRivetSqliteCommitStageSegmentRequest {
		request_id: x.request_id,
		data: convert_sqlite_commit_stage_segment_request_v12_to_v11(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_commit_finalize_request_v12_to_v11(
	x: v12::ToRivetSqliteCommitFinalizeRequest,
) -> Result<v11::ToRivetSqliteCommitFinalizeRequest> {
	Ok(v11::ToRivetSqliteCommitFinalizeRequest {
		request_id: x.request_id,
		data: convert_sqlite_commit_finalize_request_v12_to_v11(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_exec_request_v12_to_v11(
	x: v12::ToRivetSqliteExecRequest,
) -> Result<v11::ToRivetSqliteExecRequest> {
	Ok(v11::ToRivetSqliteExecRequest {
		request_id: x.request_id,
		data: convert_sqlite_exec_request_v12_to_v11(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_execute_request_v12_to_v11(
	x: v12::ToRivetSqliteExecuteRequest,
) -> Result<v11::ToRivetSqliteExecuteRequest> {
	Ok(v11::ToRivetSqliteExecuteRequest {
		request_id: x.request_id,
		data: convert_sqlite_execute_request_v12_to_v11(x.data)?,
	})
}

pub fn convert_to_rivet_sqlite_execute_batch_request_v12_to_v11(
	x: v12::ToRivetSqliteExecuteBatchRequest,
) -> Result<v11::ToRivetSqliteExecuteBatchRequest> {
	Ok(v11::ToRivetSqliteExecuteBatchRequest {
		request_id: x.request_id,
		data: convert_sqlite_execute_batch_request_v12_to_v11(x.data)?,
	})
}

pub fn convert_to_rivet_v12_to_v11(x: v12::ToRivet) -> Result<v11::ToRivet> {
	Ok(match x {
		v12::ToRivet::ToRivetMetadata(v) => {
			v11::ToRivet::ToRivetMetadata(convert_to_rivet_metadata_v12_to_v11(v)?)
		}
		v12::ToRivet::ToRivetEvents(v) => {
			v11::ToRivet::ToRivetEvents(convert_to_rivet_events_v12_to_v11(v)?)
		}
		v12::ToRivet::ToRivetAckCommands(v) => {
			v11::ToRivet::ToRivetAckCommands(convert_to_rivet_ack_commands_v12_to_v11(v)?)
		}
		v12::ToRivet::ToRivetStopping => v11::ToRivet::ToRivetStopping,
		v12::ToRivet::ToRivetPong(v) => {
			v11::ToRivet::ToRivetPong(convert_to_rivet_pong_v12_to_v11(v)?)
		}
		v12::ToRivet::ToRivetKvRequest(v) => {
			v11::ToRivet::ToRivetKvRequest(convert_to_rivet_kv_request_v12_to_v11(v)?)
		}
		v12::ToRivet::ToRivetTunnelMessage(v) => {
			v11::ToRivet::ToRivetTunnelMessage(convert_to_rivet_tunnel_message_v12_to_v11(v)?)
		}
		v12::ToRivet::ToRivetSqliteGetPagesRequest(v) => {
			v11::ToRivet::ToRivetSqliteGetPagesRequest(
				convert_to_rivet_sqlite_get_pages_request_v12_to_v11(v)?,
			)
		}
		v12::ToRivet::ToRivetSqliteCommitRequest(v) => v11::ToRivet::ToRivetSqliteCommitRequest(
			convert_to_rivet_sqlite_commit_request_v12_to_v11(v)?,
		),
		v12::ToRivet::ToRivetSqliteCommitStageBeginRequest(v) => {
			v11::ToRivet::ToRivetSqliteCommitStageBeginRequest(
				convert_to_rivet_sqlite_commit_stage_begin_request_v12_to_v11(v)?,
			)
		}
		v12::ToRivet::ToRivetSqliteCommitStageSegmentRequest(v) => {
			v11::ToRivet::ToRivetSqliteCommitStageSegmentRequest(
				convert_to_rivet_sqlite_commit_stage_segment_request_v12_to_v11(v)?,
			)
		}
		v12::ToRivet::ToRivetSqliteCommitFinalizeRequest(v) => {
			v11::ToRivet::ToRivetSqliteCommitFinalizeRequest(
				convert_to_rivet_sqlite_commit_finalize_request_v12_to_v11(v)?,
			)
		}
		v12::ToRivet::ToRivetSqliteExecRequest(v) => v11::ToRivet::ToRivetSqliteExecRequest(
			convert_to_rivet_sqlite_exec_request_v12_to_v11(v)?,
		),
		v12::ToRivet::ToRivetSqliteExecuteRequest(v) => v11::ToRivet::ToRivetSqliteExecuteRequest(
			convert_to_rivet_sqlite_execute_request_v12_to_v11(v)?,
		),
		v12::ToRivet::ToRivetSqliteExecuteBatchRequest(v) => {
			v11::ToRivet::ToRivetSqliteExecuteBatchRequest(
				convert_to_rivet_sqlite_execute_batch_request_v12_to_v11(v)?,
			)
		}
	})
}

pub fn convert_protocol_metadata_v12_to_v11(
	x: v12::ProtocolMetadata,
) -> Result<v11::ProtocolMetadata> {
	Ok(v11::ProtocolMetadata {
		envoy_lost_threshold: x.envoy_lost_threshold,
		actor_stop_threshold: x.actor_stop_threshold,
		max_response_payload_size: x.max_response_payload_size,
		envoy_drain_period: x.envoy_drain_period,
		alarm_ack_timeout: x.alarm_ack_timeout,
	})
}

pub fn convert_to_envoy_init_v12_to_v11(x: v12::ToEnvoyInit) -> Result<v11::ToEnvoyInit> {
	Ok(v11::ToEnvoyInit {
		metadata: convert_protocol_metadata_v12_to_v11(x.metadata)?,
	})
}

pub fn convert_to_envoy_commands_v12_to_v11(
	x: v12::ToEnvoyCommands,
) -> Result<v11::ToEnvoyCommands> {
	Ok(x.into_iter()
		.map(|v| convert_command_wrapper_v12_to_v11(v))
		.collect::<Result<Vec<_>>>()?)
}

pub fn convert_to_envoy_ack_events_v12_to_v11(
	x: v12::ToEnvoyAckEvents,
) -> Result<v11::ToEnvoyAckEvents> {
	Ok(v11::ToEnvoyAckEvents {
		last_event_checkpoints: x
			.last_event_checkpoints
			.into_iter()
			.map(|v| convert_actor_checkpoint_v12_to_v11(v))
			.collect::<Result<Vec<_>>>()?,
	})
}

pub fn convert_to_envoy_kv_response_v12_to_v11(
	x: v12::ToEnvoyKvResponse,
) -> Result<v11::ToEnvoyKvResponse> {
	Ok(v11::ToEnvoyKvResponse {
		request_id: x.request_id,
		data: convert_kv_response_data_v12_to_v11(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_get_pages_response_v12_to_v11(
	x: v12::ToEnvoySqliteGetPagesResponse,
) -> Result<v11::ToEnvoySqliteGetPagesResponse> {
	Ok(v11::ToEnvoySqliteGetPagesResponse {
		request_id: x.request_id,
		data: convert_sqlite_get_pages_response_v12_to_v11(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_commit_response_v12_to_v11(
	x: v12::ToEnvoySqliteCommitResponse,
) -> Result<v11::ToEnvoySqliteCommitResponse> {
	Ok(v11::ToEnvoySqliteCommitResponse {
		request_id: x.request_id,
		data: convert_sqlite_commit_response_v12_to_v11(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_commit_stage_begin_response_v12_to_v11(
	x: v12::ToEnvoySqliteCommitStageBeginResponse,
) -> Result<v11::ToEnvoySqliteCommitStageBeginResponse> {
	Ok(v11::ToEnvoySqliteCommitStageBeginResponse {
		request_id: x.request_id,
		data: convert_sqlite_commit_stage_begin_response_v12_to_v11(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_commit_stage_segment_response_v12_to_v11(
	x: v12::ToEnvoySqliteCommitStageSegmentResponse,
) -> Result<v11::ToEnvoySqliteCommitStageSegmentResponse> {
	Ok(v11::ToEnvoySqliteCommitStageSegmentResponse {
		request_id: x.request_id,
		data: convert_sqlite_commit_stage_segment_response_v12_to_v11(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_commit_finalize_response_v12_to_v11(
	x: v12::ToEnvoySqliteCommitFinalizeResponse,
) -> Result<v11::ToEnvoySqliteCommitFinalizeResponse> {
	Ok(v11::ToEnvoySqliteCommitFinalizeResponse {
		request_id: x.request_id,
		data: convert_sqlite_commit_finalize_response_v12_to_v11(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_exec_response_v12_to_v11(
	x: v12::ToEnvoySqliteExecResponse,
) -> Result<v11::ToEnvoySqliteExecResponse> {
	Ok(v11::ToEnvoySqliteExecResponse {
		request_id: x.request_id,
		data: convert_sqlite_exec_response_v12_to_v11(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_execute_response_v12_to_v11(
	x: v12::ToEnvoySqliteExecuteResponse,
) -> Result<v11::ToEnvoySqliteExecuteResponse> {
	Ok(v11::ToEnvoySqliteExecuteResponse {
		request_id: x.request_id,
		data: convert_sqlite_execute_response_v12_to_v11(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_execute_batch_response_v12_to_v11(
	x: v12::ToEnvoySqliteExecuteBatchResponse,
) -> Result<v11::ToEnvoySqliteExecuteBatchResponse> {
	Ok(v11::ToEnvoySqliteExecuteBatchResponse {
		request_id: x.request_id,
		data: convert_sqlite_execute_batch_response_v12_to_v11(x.data)?,
	})
}

pub fn convert_to_envoy_sqlite_prove_tail_v12_to_v11(
	x: v12::ToEnvoySqliteProveTail,
) -> Result<v11::ToEnvoySqliteProveTail> {
	Ok(v11::ToEnvoySqliteProveTail {
		actor_id: x.actor_id,
		generation: x.generation,
	})
}

pub fn convert_to_envoy_pre_connect_v12_to_v11(
	x: v12::ToEnvoyPreConnect,
) -> Result<v11::ToEnvoyPreConnect> {
	Ok(v11::ToEnvoyPreConnect {
		worker_id: x.worker_id,
		envoy_connections: x.envoy_connections,
	})
}

pub fn convert_to_envoy_v12_to_v11(x: v12::ToEnvoy) -> Result<v11::ToEnvoy> {
	Ok(match x {
		v12::ToEnvoy::ToEnvoyInit(v) => {
			v11::ToEnvoy::ToEnvoyInit(convert_to_envoy_init_v12_to_v11(v)?)
		}
		v12::ToEnvoy::ToEnvoyCommands(v) => {
			v11::ToEnvoy::ToEnvoyCommands(convert_to_envoy_commands_v12_to_v11(v)?)
		}
		v12::ToEnvoy::ToEnvoyAckEvents(v) => {
			v11::ToEnvoy::ToEnvoyAckEvents(convert_to_envoy_ack_events_v12_to_v11(v)?)
		}
		v12::ToEnvoy::ToEnvoyKvResponse(v) => {
			v11::ToEnvoy::ToEnvoyKvResponse(convert_to_envoy_kv_response_v12_to_v11(v)?)
		}
		v12::ToEnvoy::ToEnvoyTunnelMessage(v) => {
			v11::ToEnvoy::ToEnvoyTunnelMessage(convert_to_envoy_tunnel_message_v12_to_v11(v)?)
		}
		v12::ToEnvoy::ToEnvoyPing(v) => {
			v11::ToEnvoy::ToEnvoyPing(convert_to_envoy_ping_v12_to_v11(v)?)
		}
		v12::ToEnvoy::ToEnvoySqliteGetPagesResponse(v) => {
			v11::ToEnvoy::ToEnvoySqliteGetPagesResponse(
				convert_to_envoy_sqlite_get_pages_response_v12_to_v11(v)?,
			)
		}
		v12::ToEnvoy::ToEnvoySqliteCommitResponse(v) => v11::ToEnvoy::ToEnvoySqliteCommitResponse(
			convert_to_envoy_sqlite_commit_response_v12_to_v11(v)?,
		),
		v12::ToEnvoy::ToEnvoySqliteCommitStageBeginResponse(v) => {
			v11::ToEnvoy::ToEnvoySqliteCommitStageBeginResponse(
				convert_to_envoy_sqlite_commit_stage_begin_response_v12_to_v11(v)?,
			)
		}
		v12::ToEnvoy::ToEnvoySqliteCommitStageSegmentResponse(v) => {
			v11::ToEnvoy::ToEnvoySqliteCommitStageSegmentResponse(
				convert_to_envoy_sqlite_commit_stage_segment_response_v12_to_v11(v)?,
			)
		}
		v12::ToEnvoy::ToEnvoySqliteCommitFinalizeResponse(v) => {
			v11::ToEnvoy::ToEnvoySqliteCommitFinalizeResponse(
				convert_to_envoy_sqlite_commit_finalize_response_v12_to_v11(v)?,
			)
		}
		v12::ToEnvoy::ToEnvoySqliteExecResponse(v) => v11::ToEnvoy::ToEnvoySqliteExecResponse(
			convert_to_envoy_sqlite_exec_response_v12_to_v11(v)?,
		),
		v12::ToEnvoy::ToEnvoySqliteExecuteResponse(v) => {
			v11::ToEnvoy::ToEnvoySqliteExecuteResponse(
				convert_to_envoy_sqlite_execute_response_v12_to_v11(v)?,
			)
		}
		v12::ToEnvoy::ToEnvoySqliteExecuteBatchResponse(v) => {
			v11::ToEnvoy::ToEnvoySqliteExecuteBatchResponse(
				convert_to_envoy_sqlite_execute_batch_response_v12_to_v11(v)?,
			)
		}
		v12::ToEnvoy::ToEnvoySqliteProveTail(v) => {
			v11::ToEnvoy::ToEnvoySqliteProveTail(convert_to_envoy_sqlite_prove_tail_v12_to_v11(v)?)
		}
		v12::ToEnvoy::ToEnvoyPreConnect(v) => {
			v11::ToEnvoy::ToEnvoyPreConnect(convert_to_envoy_pre_connect_v12_to_v11(v)?)
		}
	})
}

pub fn convert_to_envoy_conn_ping_v12_to_v11(
	x: v12::ToEnvoyConnPing,
) -> Result<v11::ToEnvoyConnPing> {
	Ok(v11::ToEnvoyConnPing {
		gateway_id: x.gateway_id,
		request_id: x.request_id,
		ts: x.ts,
	})
}

pub fn convert_to_envoy_conn_v12_to_v11(x: v12::ToEnvoyConn) -> Result<v11::ToEnvoyConn> {
	Ok(match x {
		v12::ToEnvoyConn::ToEnvoyConnPing(v) => {
			v11::ToEnvoyConn::ToEnvoyConnPing(convert_to_envoy_conn_ping_v12_to_v11(v)?)
		}
		v12::ToEnvoyConn::ToEnvoyConnClose => v11::ToEnvoyConn::ToEnvoyConnClose,
		v12::ToEnvoyConn::ToEnvoyCommands(v) => {
			v11::ToEnvoyConn::ToEnvoyCommands(convert_to_envoy_commands_v12_to_v11(v)?)
		}
		v12::ToEnvoyConn::ToEnvoyAckEvents(v) => {
			v11::ToEnvoyConn::ToEnvoyAckEvents(convert_to_envoy_ack_events_v12_to_v11(v)?)
		}
		v12::ToEnvoyConn::ToEnvoyTunnelMessage(v) => {
			v11::ToEnvoyConn::ToEnvoyTunnelMessage(convert_to_envoy_tunnel_message_v12_to_v11(v)?)
		}
	})
}

pub fn convert_to_gateway_pong_v12_to_v11(x: v12::ToGatewayPong) -> Result<v11::ToGatewayPong> {
	Ok(v11::ToGatewayPong {
		request_id: x.request_id,
		ts: x.ts,
	})
}

pub fn convert_to_gateway_v12_to_v11(x: v12::ToGateway) -> Result<v11::ToGateway> {
	Ok(match x {
		v12::ToGateway::ToGatewayPong(v) => {
			v11::ToGateway::ToGatewayPong(convert_to_gateway_pong_v12_to_v11(v)?)
		}
		v12::ToGateway::ToRivetTunnelMessage(v) => {
			v11::ToGateway::ToRivetTunnelMessage(convert_to_rivet_tunnel_message_v12_to_v11(v)?)
		}
	})
}

pub fn convert_to_outbound_actor_start_v12_to_v11(
	x: v12::ToOutboundActorStart,
) -> Result<v11::ToOutboundActorStart> {
	Ok(v11::ToOutboundActorStart {
		namespace_id: x.namespace_id,
		pool_name: x.pool_name,
		checkpoint: convert_actor_checkpoint_v12_to_v11(x.checkpoint)?,
		actor_config: convert_actor_config_v12_to_v11(x.actor_config)?,
	})
}

pub fn convert_to_outbound_v12_to_v11(x: v12::ToOutbound) -> Result<v11::ToOutbound> {
	Ok(match x {
		v12::ToOutbound::ToOutboundActorStart(v) => {
			v11::ToOutbound::ToOutboundActorStart(convert_to_outbound_actor_start_v12_to_v11(v)?)
		}
	})
}
