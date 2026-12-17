//! Upgrades from version 9 to version 10 of the actor family. Version 10 records when an envoy
//! began stopping instead of only whether it did, and adds when its connection drained. A version
//! 9 record of a stopping envoy reads its last write's heartbeat as the stopping time: a later
//! time than the stop itself, which nothing judges time against. A version 9 record never
//! drained. Types that are the same at both versions upgrade through the generated `From`.
use crate::generated::{pegboard_actor_v9 as v9, pegboard_actor_v10 as v10};

impl From<v9::EnvoyData> for v10::EnvoyData {
	fn from(value: v9::EnvoyData) -> Self {
		let stopping_unix_ms = if value.stopping {
			Some(value.heartbeat_unix_ms)
		} else {
			None
		};
		Self {
			key: value.key,
			worker_id: value.worker_id,
			connection_id: value.connection_id,
			connection_epoch: value.connection_epoch,
			version: value.version,
			names: value.names,
			create_unix_ms: value.create_unix_ms,
			heartbeat_unix_ms: value.heartbeat_unix_ms,
			stopping_unix_ms,
			drained_unix_ms: None,
			connected: value.connected,
		}
	}
}

impl From<v9::EnvoyUpsertRequest> for v10::EnvoyUpsertRequest {
	fn from(value: v9::EnvoyUpsertRequest) -> Self {
		Self {
			data: value.data.into(),
			expected: value.expected.map(Into::into),
		}
	}
}

impl From<v9::EnvoyUpsertResponse> for v10::EnvoyUpsertResponse {
	fn from(value: v9::EnvoyUpsertResponse) -> Self {
		Self {
			data: value.data.into(),
		}
	}
}

impl From<v9::EnvoyReadResponse> for v10::EnvoyReadResponse {
	fn from(value: v9::EnvoyReadResponse) -> Self {
		Self {
			data: value.data.map(Into::into),
		}
	}
}
