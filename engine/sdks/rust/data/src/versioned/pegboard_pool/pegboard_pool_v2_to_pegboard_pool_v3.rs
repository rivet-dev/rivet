//! Upgrades from version 2 to version 3 of the pool family. Version 3 adds the heartbeat time to
//! an envoy pick's candidates; a version 2 candidate reads 0, which an allocator treats as no
//! heartbeat to retire its placements by. Types that are the same at both versions upgrade
//! through the generated `From`.
use crate::generated::{pegboard_pool_v2 as v2, pegboard_pool_v3 as v3};

impl From<v2::PoolCandidate> for v3::PoolCandidate {
	fn from(value: v2::PoolCandidate) -> Self {
		Self {
			envoy_key: value.envoy_key,
			worker_id: value.worker_id,
			connection_id: value.connection_id,
			actor_count: value.actor_count,
			heartbeat_unix_ms: 0,
		}
	}
}

impl From<v2::PoolPickEnvoyResponse> for v3::PoolPickEnvoyResponse {
	fn from(value: v2::PoolPickEnvoyResponse) -> Self {
		Self {
			candidates: value.candidates.into_iter().map(Into::into).collect(),
			scale_up: value.scale_up.map(Into::into),
		}
	}
}
