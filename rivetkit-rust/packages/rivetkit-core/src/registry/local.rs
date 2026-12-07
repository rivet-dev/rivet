//! Same-process action fast-path helpers shared by native and FFI bindings.

use std::collections::HashMap;

pub use rivet_envoy_client::http::HttpRequest;
use rivet_envoy_client::http::{HttpResponse, ResponseChunk};
pub use rivet_envoy_client::local::{LocalFetch, LocalMissReason, fetch_failed_response};

/// Maximum buffered response size when draining a streaming response locally.
/// Matches `envoy-client/src/actor/http.rs`.
const LOCAL_RESPONSE_STREAM_MAX_BYTES: usize = 20 * 1024 * 1024;

/// Buffered HTTP response returned by a same-process local fetch.
pub struct BufferedLocalResponse {
	pub status: u16,
	pub headers: HashMap<String, String>,
	pub body: Vec<u8>,
}

/// Canonical `guard.request_outcome_unknown` HTTP response matching the Engine
/// gateway (`pegboard-gateway/src/http_tunnel.rs` + `guard-core/src/errors.rs`).
pub fn outcome_unknown_response() -> HttpResponse {
	let body = serde_json::to_vec(&serde_json::json!({
		"group": "guard",
		"code": "request_outcome_unknown",
		"message": "The actor received the request but stopped or disconnected before answering, so it may have run; it is not retried.",
	}))
	.unwrap_or_default();
	let headers = HashMap::from([
		("content-type".to_owned(), "application/json".to_owned()),
		("content-length".to_owned(), body.len().to_string()),
		(
			"x-rivet-error".to_owned(),
			"guard.request_outcome_unknown".to_owned(),
		),
	]);
	HttpResponse {
		status: 409,
		headers,
		body: Some(body),
		body_stream: None,
	}
}

/// Converts a `LocalFetch` outcome into an optional buffered response suitable
/// for returning across FFI boundaries. `Miss` maps to `None`; `Response` and
/// `OutcomeUnknown` map to `Some`.
pub async fn buffer_local_fetch(result: LocalFetch) -> Option<BufferedLocalResponse> {
	match result {
		LocalFetch::Miss(_) => None,
		LocalFetch::OutcomeUnknown => Some(into_buffered_non_streaming(outcome_unknown_response())),
		LocalFetch::Response(response) => Some(drain_response(response).await),
	}
}

fn into_buffered_non_streaming(response: HttpResponse) -> BufferedLocalResponse {
	let HttpResponse {
		status,
		mut headers,
		body,
		..
	} = response;
	let body = body.unwrap_or_default();
	if !headers.contains_key("content-length") {
		headers.insert("content-length".to_owned(), body.len().to_string());
	}
	BufferedLocalResponse {
		status,
		headers,
		body,
	}
}

async fn drain_response(response: HttpResponse) -> BufferedLocalResponse {
	let HttpResponse {
		status,
		mut headers,
		body,
		body_stream,
	} = response;
	let Some(mut body_stream) = body_stream else {
		let body = body.unwrap_or_default();
		if !headers.contains_key("content-length") {
			headers.insert("content-length".to_owned(), body.len().to_string());
		}
		return BufferedLocalResponse {
			status,
			headers,
			body,
		};
	};

	let mut buffered = body.unwrap_or_default();
	let mut saw_finish = false;
	while let Some(chunk) = body_stream.recv().await {
		match chunk {
			ResponseChunk::Data { data, finish } => {
				let Some(next_len) = buffered.len().checked_add(data.len()) else {
					return into_buffered_non_streaming(fetch_failed_response());
				};
				if next_len > LOCAL_RESPONSE_STREAM_MAX_BYTES {
					return into_buffered_non_streaming(fetch_failed_response());
				}
				buffered.extend_from_slice(&data);
				if finish {
					saw_finish = true;
					break;
				}
			}
			ResponseChunk::Error(_) => {
				return into_buffered_non_streaming(fetch_failed_response());
			}
		}
	}

	if !saw_finish {
		return into_buffered_non_streaming(fetch_failed_response());
	}
	if !headers.contains_key("content-length") {
		headers.insert("content-length".to_owned(), buffered.len().to_string());
	}
	BufferedLocalResponse {
		status,
		headers,
		body: buffered,
	}
}
