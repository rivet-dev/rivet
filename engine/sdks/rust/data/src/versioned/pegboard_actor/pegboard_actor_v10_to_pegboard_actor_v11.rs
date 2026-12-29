//! Upgrades from version 10 to version 11 of the actor family. Version 11 records when an operator
//! evicted an envoy, which no version 10 record was. Types that are the same at both versions
//! upgrade through the generated `From`.
use crate::generated::{pegboard_actor_v10 as v10, pegboard_actor_v11 as v11};

impl From<v10::EnvoyData> for v11::EnvoyData {
	fn from(value: v10::EnvoyData) -> Self {
		Self {
			key: value.key,
			worker_id: value.worker_id,
			connection_id: value.connection_id,
			connection_epoch: value.connection_epoch,
			version: value.version,
			names: value.names,
			create_unix_ms: value.create_unix_ms,
			heartbeat_unix_ms: value.heartbeat_unix_ms,
			stopping_unix_ms: value.stopping_unix_ms,
			drained_unix_ms: value.drained_unix_ms,
			evicted_unix_ms: None,
			connected: value.connected,
		}
	}
}

impl From<v10::EnvoyUpsertRequest> for v11::EnvoyUpsertRequest {
	fn from(value: v10::EnvoyUpsertRequest) -> Self {
		Self {
			data: value.data.into(),
			expected: value.expected.map(Into::into),
		}
	}
}

impl From<v10::EnvoyUpsertResponse> for v11::EnvoyUpsertResponse {
	fn from(value: v10::EnvoyUpsertResponse) -> Self {
		Self {
			data: value.data.into(),
		}
	}
}

impl From<v10::EnvoyReadResponse> for v11::EnvoyReadResponse {
	fn from(value: v10::EnvoyReadResponse) -> Self {
		Self {
			data: value.data.map(Into::into),
		}
	}
}
