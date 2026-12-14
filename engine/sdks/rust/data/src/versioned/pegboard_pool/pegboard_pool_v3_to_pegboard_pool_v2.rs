//! Downgrades from version 3 to version 2 of the pool family. An envoy pick's candidates drop
//! their heartbeat time: a version 2 caller retires its placements by time alone. Types that are
//! the same at both versions downgrade through the generated `From`.
use crate::{
	generated::{pegboard_pool_v2 as v2, pegboard_pool_v3 as v3},
	versioned::{Downgrade, depot_fs_v2::downgrade_into},
};
use anyhow::Result;

impl From<v3::PoolCandidate> for v2::PoolCandidate {
	fn from(value: v3::PoolCandidate) -> Self {
		Self {
			envoy_key: value.envoy_key,
			worker_id: value.worker_id,
			connection_id: value.connection_id,
			actor_count: value.actor_count,
		}
	}
}

impl Downgrade for v3::PoolPickEnvoyResponse {
	type Older = v2::PoolPickEnvoyResponse;

	fn downgrade(self) -> Result<Self::Older> {
		Ok(v2::PoolPickEnvoyResponse {
			candidates: self.candidates.into_iter().map(Into::into).collect(),
			scale_up: self.scale_up.map(Into::into),
		})
	}
}

// Everything else is the same at both versions and downgrades through the generated `From`.
downgrade_into! {
	v3::PoolRecord => v2::PoolRecord,
	v3::PoolAdminRequest => v2::PoolAdminRequest,
	v3::PoolAdminResponse => v2::PoolAdminResponse,
	v3::PoolEnvoyState => v2::PoolEnvoyState,
	v3::PoolHeartbeatsRequest => v2::PoolHeartbeatsRequest,
	v3::PoolHeartbeatsResponse => v2::PoolHeartbeatsResponse,
	v3::PoolPickEnvoyRequest => v2::PoolPickEnvoyRequest,
	v3::PoolVersionStamp => v2::PoolVersionStamp,
}
