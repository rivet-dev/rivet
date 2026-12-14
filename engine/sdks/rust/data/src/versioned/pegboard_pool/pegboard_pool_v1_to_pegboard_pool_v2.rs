//! Upgrades from version 1 to version 2 of the pool family. Version 2 adds the pool's scale-up
//! endpoint to its configuration and to an envoy pick's response; a version 1 value has none.
//! Types that are the same at both versions upgrade through the generated `From`.
use crate::generated::{pegboard_pool_v1 as v1, pegboard_pool_v2 as v2};

impl From<v1::PoolConfig> for v2::PoolConfig {
	fn from(value: v1::PoolConfig) -> Self {
		Self {
			drain_on_version_upgrade: value.drain_on_version_upgrade,
			actor_eviction_delay: value.actor_eviction_delay,
			actor_eviction_period: value.actor_eviction_period,
			actor_eviction_rate: value.actor_eviction_rate,
			metadata: value.metadata,
			scale_up: None,
		}
	}
}

impl From<v1::PoolRecord> for v2::PoolRecord {
	fn from(value: v1::PoolRecord) -> Self {
		Self {
			config: value.config.map(Into::into),
		}
	}
}

impl From<v1::PoolAdminRequest> for v2::PoolAdminRequest {
	fn from(value: v1::PoolAdminRequest) -> Self {
		let operation = match value.operation {
			v1::PoolAdminOperation::PoolAdminRead => v2::PoolAdminOperation::PoolAdminRead,
			v1::PoolAdminOperation::PoolAdminPut(config) => {
				v2::PoolAdminOperation::PoolAdminPut(config.into())
			}
			v1::PoolAdminOperation::PoolAdminDelete => v2::PoolAdminOperation::PoolAdminDelete,
			v1::PoolAdminOperation::LegacyPoolAdminAdopt(adopt) => {
				v2::PoolAdminOperation::LegacyPoolAdminAdopt(v2::LegacyPoolAdminAdopt {
					config: adopt.config.map(Into::into),
				})
			}
		};
		Self { operation }
	}
}

impl From<v1::PoolAdminResponse> for v2::PoolAdminResponse {
	fn from(value: v1::PoolAdminResponse) -> Self {
		Self {
			status: value.status.into(),
			config: value.config.map(Into::into),
		}
	}
}

impl From<v1::PoolPickEnvoyResponse> for v2::PoolPickEnvoyResponse {
	fn from(value: v1::PoolPickEnvoyResponse) -> Self {
		Self {
			candidates: value.candidates.into_iter().map(Into::into).collect(),
			scale_up: None,
		}
	}
}
