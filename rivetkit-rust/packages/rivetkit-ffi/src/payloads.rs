//! Completion records: the Rust-side events the queue carries and the flat C
//! structs the host reads after `rk_cq_wait`. Every C struct here is plain
//! data with borrowed views into memory the batch owns until it is released.

use std::any::Any;
use std::ffi::c_void;

use rivetkit_core::sqlite::ColumnValue;

use crate::types::{rk_bytes, rk_error, rk_header, rk_status, rk_str};

/// What a completion is. Callback kinds carry a reply handle the host must
/// answer; the others are notifications or results.
#[repr(C)]
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum rk_event_kind {
	RK_EV_ACTOR_STARTING = 1,
	RK_EV_ON_MIGRATE = 2,
	RK_EV_CREATE_STATE = 3,
	RK_EV_ON_CREATE = 4,
	RK_EV_CREATE_VARS = 5,
	RK_EV_ON_WAKE = 6,
	RK_EV_ON_BEFORE_ACTOR_START = 7,
	RK_EV_RUN = 8,
	RK_EV_ACTION = 9,
	RK_EV_ON_BEFORE_ACTION_RESPONSE = 10,
	RK_EV_ON_REQUEST = 11,
	RK_EV_ON_QUEUE_SEND = 12,
	RK_EV_ON_WEBSOCKET = 13,
	RK_EV_ON_BEFORE_CONNECT = 14,
	RK_EV_CREATE_CONN_STATE = 15,
	RK_EV_ON_CONNECT = 16,
	RK_EV_ON_DISCONNECT_FINAL = 17,
	RK_EV_ON_BEFORE_SUBSCRIBE = 18,
	RK_EV_SERIALIZE_STATE = 19,
	RK_EV_WORKFLOW_HISTORY = 20,
	RK_EV_WORKFLOW_REPLAY = 21,
	RK_EV_ON_SLEEP = 22,
	RK_EV_ON_DESTROY = 23,
	RK_EV_ACTOR_ABORTED = 24,
	RK_EV_ACTOR_ENDED = 25,
	RK_EV_OP_COMPLETE = 26,
	RK_EV_CANCELLED = 27,
	RK_EV_REGISTRY = 28,
	RK_EV_APPLICATION_REQUEST = 29,
}

#[repr(C)]
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum rk_serialize_reason {
	RK_SERIALIZE_SAVE = 0,
	RK_SERIALIZE_INSPECTOR = 1,
}

#[repr(C)]
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum rk_actor_end_reason {
	RK_ACTOR_END_SLEEP = 0,
	RK_ACTOR_END_DESTROY = 1,
	RK_ACTOR_END_ERROR = 2,
	RK_ACTOR_END_PANIC = 3,
}

#[repr(C)]
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum rk_registry_event {
	RK_REGISTRY_SERVE_ENDED = 0,
	RK_REGISTRY_LISTENER_ENDED = 1,
	RK_REGISTRY_READY = 2,
	RK_REGISTRY_SHUTDOWN_DONE = 3,
	RK_REGISTRY_HEALTH = 4,
	RK_REGISTRY_SHUTDOWN_BUDGET = 5,
}

/// Shape of the result carried by `RK_EV_OP_COMPLETE`.
#[repr(C)]
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum rk_op_kind {
	RK_OP_UNIT = 0,
	RK_OP_BOOL = 1,
	RK_OP_INT = 2,
	RK_OP_BYTES = 3,
	RK_OP_OPTIONAL_BYTES = 4,
	RK_OP_SQL_RESULT = 6,
	RK_OP_SQL_RESULTS = 7,
	/// Structured but cold results (schedule entries, cron jobs, host log
	/// records) cross as JSON text in `json`.
	RK_OP_JSON = 8,
	RK_OP_HANDLE = 9,
	RK_OP_WS_MESSAGE = 11,
	/// A serverless response head in `response` (its `body` is empty) plus
	/// an owned `rk_body` handle in `handle` to read the body from.
	RK_OP_SERVERLESS_RESPONSE = 13,
}

#[repr(C)]
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum rk_sql_value_kind {
	RK_SQL_NULL = 0,
	RK_SQL_INTEGER = 1,
	RK_SQL_FLOAT = 2,
	RK_SQL_TEXT = 3,
	RK_SQL_BLOB = 4,
}

/// One completion as the host reads it. `actor` is the handle issued at
/// `RK_EV_ACTOR_STARTING` and repeated on every event of that generation;
/// `invocation` is an owned handle present only on action, request and queue
/// send events (release it after replying); `reply` is consumed by the reply
/// call; `cancel` is an owned cancel token handle when present.
#[repr(C)]
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug)]
pub struct rk_completion {
	pub kind: rk_event_kind,
	pub status: rk_status,
	pub user_data: u64,
	pub actor: u64,
	pub invocation: u64,
	pub reply: u64,
	pub cancel: u64,
	pub error: *const rk_error,
	pub payload: *const c_void,
}

#[repr(C)]
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug)]
pub struct rk_http_request {
	pub method: rk_str,
	pub uri: rk_str,
	pub headers: *const rk_header,
	pub header_count: usize,
	pub body: rk_bytes,
}

#[repr(C)]
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug)]
pub struct rk_http_response {
	pub status: u16,
	pub headers: *const rk_header,
	pub header_count: usize,
	pub body: rk_bytes,
}

#[repr(C)]
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug)]
pub struct rk_ev_actor_starting {
	pub is_new: bool,
	pub has_input: bool,
	pub input: rk_bytes,
	pub actor_id: rk_str,
	pub name: rk_str,
	/// The actor key as a JSON array of strings and numbers.
	pub key_json: rk_str,
	pub region: rk_str,
}

#[repr(C)]
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug)]
pub struct rk_ev_migrate {
	pub is_new: bool,
}

#[repr(C)]
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug)]
pub struct rk_ev_create {
	pub has_input: bool,
	pub input: rk_bytes,
}

#[repr(C)]
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug)]
pub struct rk_ev_run {
	pub has_wake: bool,
	pub wake_at: i64,
	pub wake_revision: u64,
}

#[repr(C)]
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug)]
pub struct rk_ev_action {
	pub name: rk_str,
	pub args: rk_bytes,
	/// Connection handle, or zero for an action with no connection (alarms).
	pub conn: u64,
	pub has_scheduled_fire: bool,
	pub scheduled_fire_json: rk_str,
}

#[repr(C)]
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug)]
pub struct rk_ev_action_response {
	pub name: rk_str,
	pub args: rk_bytes,
	pub output: rk_bytes,
}

#[repr(C)]
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug)]
pub struct rk_ev_request {
	pub request: rk_http_request,
}

#[repr(C)]
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug)]
pub struct rk_ev_queue_send {
	pub name: rk_str,
	pub body: rk_bytes,
	pub conn: u64,
	pub wait: bool,
	pub has_timeout: bool,
	pub timeout_ms: u64,
	pub request: rk_http_request,
}

#[repr(C)]
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug)]
pub struct rk_ev_websocket {
	pub conn: u64,
	pub ws: u64,
	pub has_request: bool,
	pub request: rk_http_request,
}

#[repr(C)]
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug)]
pub struct rk_ev_conn {
	/// Zero for `RK_EV_ON_BEFORE_CONNECT`, where no connection exists yet.
	pub conn: u64,
	pub params: rk_bytes,
	pub has_request: bool,
	pub request: rk_http_request,
}

#[repr(C)]
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug)]
pub struct rk_ev_subscribe {
	pub conn: u64,
	pub event_name: rk_str,
}

#[repr(C)]
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug)]
pub struct rk_ev_serialize_state {
	pub reason: rk_serialize_reason,
}

#[repr(C)]
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug)]
pub struct rk_ev_workflow_replay {
	pub has_entry_id: bool,
	pub entry_id: rk_str,
}

#[repr(C)]
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug)]
pub struct rk_ev_actor_ended {
	pub reason: rk_actor_end_reason,
}

#[repr(C)]
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug)]
pub struct rk_ev_registry {
	pub event: rk_registry_event,
	pub has_int: bool,
	pub int_value: i64,
	pub has_response: bool,
	pub response: rk_http_response,
}

#[repr(C)]
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug)]
pub struct rk_sql_value {
	pub kind: rk_sql_value_kind,
	pub integer: i64,
	pub real: f64,
	/// Text (UTF-8) or blob bytes, by `kind`.
	pub bytes: rk_bytes,
}

#[repr(C)]
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug)]
pub struct rk_sql_result {
	pub columns: *const rk_str,
	pub column_count: usize,
	/// Row-major cells, `row_count * column_count` entries.
	pub cells: *const rk_sql_value,
	pub row_count: usize,
	pub changes: i64,
	pub has_last_insert_row_id: bool,
	pub last_insert_row_id: i64,
}

#[repr(C)]
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug)]
pub struct rk_ws_message {
	pub data: rk_bytes,
	pub binary: bool,
	/// Set when the socket closed instead of delivering a message.
	pub closed: bool,
	pub close_code: u16,
	pub close_reason: rk_str,
	/// Set on hibernatable sockets: `message_index` is the gateway's index
	/// for this message, which a host persisting its own replay state uses to
	/// know how far it has caught up.
	pub has_message_index: bool,
	pub message_index: u16,
}

/// Result of a submitted operation. Read the field `kind` names.
#[repr(C)]
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug)]
pub struct rk_op_result {
	pub kind: rk_op_kind,
	pub flag: bool,
	pub integer: i64,
	pub has_bytes: bool,
	pub bytes: rk_bytes,
	pub json: rk_str,
	pub handle: u64,
	pub sql: *const rk_sql_result,
	pub sql_count: usize,
	pub response: rk_http_response,
	pub ws_message: rk_ws_message,
}

/// An HTTP request as Rust owns it before it is flattened for the host.
pub(crate) struct HttpReq {
	pub(crate) method: String,
	pub(crate) uri: String,
	pub(crate) headers: Vec<(String, String)>,
	pub(crate) body: Vec<u8>,
}

pub(crate) struct HttpResp {
	pub(crate) status: u16,
	pub(crate) headers: Vec<(String, String)>,
	pub(crate) body: Vec<u8>,
}

pub(crate) struct SqlResultOwned {
	pub(crate) columns: Vec<String>,
	pub(crate) rows: Vec<Vec<ColumnValue>>,
	pub(crate) changes: i64,
	pub(crate) last_insert_row_id: Option<i64>,
}

pub(crate) struct WsMessageOwned {
	pub(crate) data: Vec<u8>,
	pub(crate) binary: bool,
	pub(crate) closed: bool,
	pub(crate) close_code: u16,
	pub(crate) close_reason: String,
	pub(crate) message_index: Option<u16>,
}

pub(crate) enum OpResult {
	Unit,
	Bool(bool),
	Int(i64),
	Bytes(Vec<u8>),
	OptionalBytes(Option<Vec<u8>>),
	Sql(SqlResultOwned),
	Sqls(Vec<SqlResultOwned>),
	Json(String),
	Handle(u64),
	WsMessage(WsMessageOwned),
	/// Head of a serverless response and the handle of its body stream.
	ServerlessResponse(HttpResp, u64),
}

pub(crate) enum Payload {
	None,
	ActorStarting {
		is_new: bool,
		input: Option<Vec<u8>>,
		actor_id: String,
		name: String,
		key_json: String,
		region: String,
	},
	Migrate {
		is_new: bool,
	},
	Create {
		input: Option<Vec<u8>>,
	},
	Run {
		wake: Option<(i64, u64)>,
	},
	Action {
		name: String,
		args: Vec<u8>,
		conn: u64,
		scheduled_fire_json: Option<String>,
	},
	ActionResponse {
		name: String,
		args: Vec<u8>,
		output: Vec<u8>,
	},
	Request(HttpReq),
	QueueSend {
		name: String,
		body: Vec<u8>,
		conn: u64,
		wait: bool,
		timeout_ms: Option<u64>,
		request: HttpReq,
	},
	WebSocket {
		conn: u64,
		ws: u64,
		request: Option<HttpReq>,
	},
	Conn {
		conn: u64,
		params: Vec<u8>,
		request: Option<HttpReq>,
	},
	Subscribe {
		conn: u64,
		event_name: String,
	},
	SerializeState {
		reason: rk_serialize_reason,
	},
	WorkflowReplay {
		entry_id: Option<String>,
	},
	ActorEnded {
		reason: rk_actor_end_reason,
	},
	Op(OpResult),
	Registry {
		event: rk_registry_event,
		int_value: Option<i64>,
		response: Option<HttpResp>,
	},
}

pub(crate) struct Completion {
	pub(crate) kind: rk_event_kind,
	pub(crate) status: rk_status,
	pub(crate) user_data: u64,
	pub(crate) actor: u64,
	pub(crate) invocation: u64,
	pub(crate) reply: u64,
	pub(crate) cancel: u64,
	pub(crate) error: Option<anyhow::Error>,
	pub(crate) payload: Payload,
}

impl Completion {
	pub(crate) fn new(kind: rk_event_kind, payload: Payload) -> Self {
		Self {
			kind,
			status: rk_status::RK_STATUS_OK,
			user_data: 0,
			actor: 0,
			invocation: 0,
			reply: 0,
			cancel: 0,
			error: None,
			payload,
		}
	}

	/// An operation result for `user_data`, success or failure.
	pub(crate) fn op(user_data: u64, result: Result<OpResult, anyhow::Error>) -> Self {
		let mut completion = Self::new(rk_event_kind::RK_EV_OP_COMPLETE, Payload::None);
		completion.user_data = user_data;
		match result {
			Ok(result) => completion.payload = Payload::Op(result),
			Err(error) => {
				completion.status = rk_status::RK_STATUS_ERROR;
				completion.error = Some(error);
			}
		}
		completion
	}

	pub(crate) fn registry(
		user_data: u64,
		event: rk_registry_event,
		result: Result<(Option<i64>, Option<HttpResp>), anyhow::Error>,
	) -> Self {
		let mut completion = Self::new(rk_event_kind::RK_EV_REGISTRY, Payload::None);
		completion.user_data = user_data;
		match result {
			Ok((int_value, response)) => {
				completion.payload = Payload::Registry {
					event,
					int_value,
					response,
				}
			}
			Err(error) => {
				completion.payload = Payload::Registry {
					event,
					int_value: None,
					response: None,
				};
				completion.status = rk_status::RK_STATUS_ERROR;
				completion.error = Some(error);
			}
		}
		completion
	}

	/// Flattens into C memory owned by the returned record.
	pub(crate) fn into_record(self) -> Record {
		let mut arena = Arena::default();
		let error = match &self.error {
			Some(error) => arena.keep(rk_error::from_anyhow(error)),
			None => std::ptr::null(),
		};
		let payload = flatten_payload(self.payload, &mut arena);
		Record {
			flat: rk_completion {
				kind: self.kind,
				status: self.status,
				user_data: self.user_data,
				actor: self.actor,
				invocation: self.invocation,
				reply: self.reply,
				cancel: self.cancel,
				error,
				payload,
			},
			_arena: arena,
		}
	}
}

/// One flattened completion plus the heap memory its views point into.
pub(crate) struct Record {
	pub(crate) flat: rk_completion,
	_arena: Arena,
}

// SAFETY: every raw pointer in `flat` and in the arena's boxed structs
// points into a heap allocation the arena owns, so the addresses stay valid
// when the record moves between threads. The host is the only reader, from
// `rk_cq_wait` until `rk_cq_release`, and the runtime only moves and drops
// records, so there is no concurrent mutation to race with.
unsafe impl Send for Record {}
unsafe impl Sync for Record {}

/// Boxes that stay put for the life of a batch so the flat structs can hold
/// raw views into them.
#[derive(Default)]
struct Arena {
	boxes: Vec<Box<dyn Any>>,
}

impl Arena {
	fn keep<T: Any>(&mut self, value: T) -> *const T {
		let boxed = Box::new(value);
		let ptr: *const T = &*boxed;
		self.boxes.push(boxed);
		ptr
	}

	fn str(&mut self, text: String) -> rk_str {
		if text.is_empty() {
			return rk_str::EMPTY;
		}
		let view = rk_str::view(&text);
		self.boxes.push(Box::new(text));
		view
	}

	fn bytes(&mut self, bytes: Vec<u8>) -> rk_bytes {
		if bytes.is_empty() {
			return rk_bytes::EMPTY;
		}
		let view = rk_bytes::view(&bytes);
		self.boxes.push(Box::new(bytes));
		view
	}

	fn headers(&mut self, headers: Vec<(String, String)>) -> (*const rk_header, usize) {
		if headers.is_empty() {
			return (std::ptr::null(), 0);
		}
		let count = headers.len();
		let views: Vec<rk_header> = headers
			.into_iter()
			.map(|(name, value)| rk_header {
				name: self.str(name),
				value: self.str(value),
			})
			.collect();
		let ptr = views.as_ptr();
		self.boxes.push(Box::new(views));
		(ptr, count)
	}

	fn http_request(&mut self, request: HttpReq) -> rk_http_request {
		let (headers, header_count) = self.headers(request.headers);
		rk_http_request {
			method: self.str(request.method),
			uri: self.str(request.uri),
			headers,
			header_count,
			body: self.bytes(request.body),
		}
	}

	fn http_response(&mut self, response: HttpResp) -> rk_http_response {
		let (headers, header_count) = self.headers(response.headers);
		rk_http_response {
			status: response.status,
			headers,
			header_count,
			body: self.bytes(response.body),
		}
	}

	fn empty_request() -> rk_http_request {
		rk_http_request {
			method: rk_str::EMPTY,
			uri: rk_str::EMPTY,
			headers: std::ptr::null(),
			header_count: 0,
			body: rk_bytes::EMPTY,
		}
	}

	fn empty_response() -> rk_http_response {
		rk_http_response {
			status: 0,
			headers: std::ptr::null(),
			header_count: 0,
			body: rk_bytes::EMPTY,
		}
	}

	fn sql_result(&mut self, result: SqlResultOwned) -> *const rk_sql_result {
		let column_count = result.columns.len();
		let columns: Vec<rk_str> = result
			.columns
			.into_iter()
			.map(|column| self.str(column))
			.collect();
		let row_count = result.rows.len();
		let mut cells = Vec::with_capacity(row_count * column_count);
		for row in result.rows {
			for value in row {
				cells.push(self.sql_value(value));
			}
		}
		let columns_ptr = columns.as_ptr();
		let cells_ptr = cells.as_ptr();
		self.boxes.push(Box::new(columns));
		self.boxes.push(Box::new(cells));
		self.keep(rk_sql_result {
			columns: columns_ptr,
			column_count,
			cells: cells_ptr,
			row_count,
			changes: result.changes,
			has_last_insert_row_id: result.last_insert_row_id.is_some(),
			last_insert_row_id: result.last_insert_row_id.unwrap_or(0),
		})
	}

	fn sql_value(&mut self, value: ColumnValue) -> rk_sql_value {
		let mut cell = rk_sql_value {
			kind: rk_sql_value_kind::RK_SQL_NULL,
			integer: 0,
			real: 0.0,
			bytes: rk_bytes::EMPTY,
		};
		match value {
			ColumnValue::Null => {}
			ColumnValue::Integer(integer) => {
				cell.kind = rk_sql_value_kind::RK_SQL_INTEGER;
				cell.integer = integer;
			}
			ColumnValue::Float(real) => {
				cell.kind = rk_sql_value_kind::RK_SQL_FLOAT;
				cell.real = real;
			}
			ColumnValue::Text(text) => {
				cell.kind = rk_sql_value_kind::RK_SQL_TEXT;
				cell.bytes = self.bytes(text.into_bytes());
			}
			ColumnValue::Blob(blob) => {
				cell.kind = rk_sql_value_kind::RK_SQL_BLOB;
				cell.bytes = self.bytes(blob);
			}
		}
		cell
	}

	fn ws_message(&mut self, message: WsMessageOwned) -> rk_ws_message {
		rk_ws_message {
			data: self.bytes(message.data),
			binary: message.binary,
			closed: message.closed,
			close_code: message.close_code,
			close_reason: self.str(message.close_reason),
			has_message_index: message.message_index.is_some(),
			message_index: message.message_index.unwrap_or(0),
		}
	}

	fn empty_ws_message() -> rk_ws_message {
		rk_ws_message {
			data: rk_bytes::EMPTY,
			binary: false,
			closed: false,
			close_code: 0,
			close_reason: rk_str::EMPTY,
			has_message_index: false,
			message_index: 0,
		}
	}

	fn op_result(&mut self, result: OpResult) -> *const c_void {
		let mut flat = rk_op_result {
			kind: rk_op_kind::RK_OP_UNIT,
			flag: false,
			integer: 0,
			has_bytes: false,
			bytes: rk_bytes::EMPTY,
			json: rk_str::EMPTY,
			handle: 0,
			sql: std::ptr::null(),
			sql_count: 0,
			response: Self::empty_response(),
			ws_message: Self::empty_ws_message(),
		};
		match result {
			OpResult::Unit => {}
			OpResult::Bool(flag) => {
				flat.kind = rk_op_kind::RK_OP_BOOL;
				flat.flag = flag;
			}
			OpResult::Int(integer) => {
				flat.kind = rk_op_kind::RK_OP_INT;
				flat.integer = integer;
			}
			OpResult::Bytes(bytes) => {
				flat.kind = rk_op_kind::RK_OP_BYTES;
				flat.has_bytes = true;
				flat.bytes = self.bytes(bytes);
			}
			OpResult::Json(json) => {
				flat.kind = rk_op_kind::RK_OP_JSON;
				flat.json = self.str(json);
			}
			OpResult::OptionalBytes(bytes) => {
				flat.kind = rk_op_kind::RK_OP_OPTIONAL_BYTES;
				if let Some(bytes) = bytes {
					flat.has_bytes = true;
					flat.bytes = self.bytes(bytes);
				}
			}
			OpResult::Sql(result) => {
				flat.kind = rk_op_kind::RK_OP_SQL_RESULT;
				flat.sql = self.sql_result(result);
				flat.sql_count = 1;
			}
			OpResult::Sqls(results) => {
				flat.kind = rk_op_kind::RK_OP_SQL_RESULTS;
				flat.sql_count = results.len();
				let flats: Vec<rk_sql_result> = results
					.into_iter()
					.map(|result| {
						let ptr = self.sql_result(result);
						// SAFETY: `ptr` was just produced by `keep` and lives in the arena.
						unsafe { *ptr }
					})
					.collect();
				flat.sql = flats.as_ptr();
				self.boxes.push(Box::new(flats));
			}
			OpResult::Handle(handle) => {
				flat.kind = rk_op_kind::RK_OP_HANDLE;
				flat.handle = handle;
			}
			OpResult::WsMessage(message) => {
				flat.kind = rk_op_kind::RK_OP_WS_MESSAGE;
				flat.ws_message = self.ws_message(message);
			}
			OpResult::ServerlessResponse(head, body) => {
				flat.kind = rk_op_kind::RK_OP_SERVERLESS_RESPONSE;
				flat.response = self.http_response(head);
				flat.handle = body;
			}
		}
		self.keep(flat).cast()
	}
}

fn flatten_payload(payload: Payload, arena: &mut Arena) -> *const c_void {
	// Each arm builds the flat struct in a local first: the struct's fields
	// borrow the arena, and so does the `keep` that stores it.
	match payload {
		Payload::None => std::ptr::null(),
		Payload::ActorStarting {
			is_new,
			input,
			actor_id,
			name,
			key_json,
			region,
		} => {
			let event = rk_ev_actor_starting {
				is_new,
				has_input: input.is_some(),
				input: arena_bytes_opt(arena, input),
				actor_id: arena.str(actor_id),
				name: arena.str(name),
				key_json: arena.str(key_json),
				region: arena.str(region),
			};
			arena.keep(event).cast()
		}
		Payload::Migrate { is_new } => arena.keep(rk_ev_migrate { is_new }).cast(),
		Payload::Create { input } => {
			let event = rk_ev_create {
				has_input: input.is_some(),
				input: arena_bytes_opt(arena, input),
			};
			arena.keep(event).cast()
		}
		Payload::Run { wake } => {
			let event = rk_ev_run {
				has_wake: wake.is_some(),
				wake_at: wake.map(|wake| wake.0).unwrap_or(0),
				wake_revision: wake.map(|wake| wake.1).unwrap_or(0),
			};
			arena.keep(event).cast()
		}
		Payload::Action {
			name,
			args,
			conn,
			scheduled_fire_json,
		} => {
			let event = rk_ev_action {
				name: arena.str(name),
				args: arena.bytes(args),
				conn,
				has_scheduled_fire: scheduled_fire_json.is_some(),
				scheduled_fire_json: arena.str(scheduled_fire_json.unwrap_or_default()),
			};
			arena.keep(event).cast()
		}
		Payload::ActionResponse { name, args, output } => {
			let event = rk_ev_action_response {
				name: arena.str(name),
				args: arena.bytes(args),
				output: arena.bytes(output),
			};
			arena.keep(event).cast()
		}
		Payload::Request(request) => {
			let request = arena.http_request(request);
			arena.keep(rk_ev_request { request }).cast()
		}
		Payload::QueueSend {
			name,
			body,
			conn,
			wait,
			timeout_ms,
			request,
		} => {
			let request = arena.http_request(request);
			let event = rk_ev_queue_send {
				name: arena.str(name),
				body: arena.bytes(body),
				conn,
				wait,
				has_timeout: timeout_ms.is_some(),
				timeout_ms: timeout_ms.unwrap_or(0),
				request,
			};
			arena.keep(event).cast()
		}
		Payload::WebSocket { conn, ws, request } => {
			let has_request = request.is_some();
			let request = match request {
				Some(request) => arena.http_request(request),
				None => Arena::empty_request(),
			};
			let event = rk_ev_websocket {
				conn,
				ws,
				has_request,
				request,
			};
			arena.keep(event).cast()
		}
		Payload::Conn {
			conn,
			params,
			request,
		} => {
			let has_request = request.is_some();
			let request = match request {
				Some(request) => arena.http_request(request),
				None => Arena::empty_request(),
			};
			let event = rk_ev_conn {
				conn,
				params: arena.bytes(params),
				has_request,
				request,
			};
			arena.keep(event).cast()
		}
		Payload::Subscribe { conn, event_name } => {
			let event = rk_ev_subscribe {
				conn,
				event_name: arena.str(event_name),
			};
			arena.keep(event).cast()
		}
		Payload::SerializeState { reason } => arena.keep(rk_ev_serialize_state { reason }).cast(),
		Payload::WorkflowReplay { entry_id } => {
			let event = rk_ev_workflow_replay {
				has_entry_id: entry_id.is_some(),
				entry_id: arena.str(entry_id.unwrap_or_default()),
			};
			arena.keep(event).cast()
		}
		Payload::ActorEnded { reason } => arena.keep(rk_ev_actor_ended { reason }).cast(),
		Payload::Op(result) => arena.op_result(result),
		Payload::Registry {
			event,
			int_value,
			response,
		} => {
			let has_response = response.is_some();
			let response = match response {
				Some(response) => arena.http_response(response),
				None => Arena::empty_response(),
			};
			let event = rk_ev_registry {
				event,
				has_int: int_value.is_some(),
				int_value: int_value.unwrap_or(0),
				has_response,
				response,
			};
			arena.keep(event).cast()
		}
	}
}

fn arena_bytes_opt(arena: &mut Arena, bytes: Option<Vec<u8>>) -> rk_bytes {
	match bytes {
		Some(bytes) => arena.bytes(bytes),
		None => rk_bytes::EMPTY,
	}
}

/// The actor key as a JSON array whose string segments are strings and
/// whose number segments are numbers, the shape clients send keys in.
pub(crate) fn key_json(key: &rivetkit_core::ActorKey) -> String {
	let segments: Vec<serde_json::Value> = key
		.iter()
		.map(|segment| match segment {
			rivetkit_core::ActorKeySegment::String(text) => serde_json::Value::String(text.clone()),
			rivetkit_core::ActorKeySegment::Number(number) => serde_json::Number::from_f64(*number)
				.map(serde_json::Value::Number)
				.unwrap_or_else(|| serde_json::Value::String(number.to_string())),
		})
		.collect();
	serde_json::to_string(&segments).unwrap_or_else(|_| "[]".to_owned())
}

pub(crate) fn http_req_from_core(request: &rivetkit_core::Request) -> HttpReq {
	let (method, uri, headers, body) = request.to_parts();
	HttpReq {
		method,
		uri,
		headers: headers.into_iter().collect(),
		body,
	}
}

pub(crate) fn http_resp_from_route(response: rivetkit_core::RouteResponse) -> HttpResp {
	HttpResp {
		status: response.status,
		headers: response.headers.into_iter().collect(),
		body: response.body,
	}
}

pub(crate) fn sql_result_from_query(result: rivetkit_core::QueryResult) -> SqlResultOwned {
	SqlResultOwned {
		columns: result.columns,
		rows: result.rows,
		changes: 0,
		last_insert_row_id: None,
	}
}

pub(crate) fn sql_result_from_execute(result: rivetkit_core::ExecuteResult) -> SqlResultOwned {
	SqlResultOwned {
		columns: result.columns,
		rows: result.rows,
		changes: result.changes,
		last_insert_row_id: result.last_insert_row_id,
	}
}
