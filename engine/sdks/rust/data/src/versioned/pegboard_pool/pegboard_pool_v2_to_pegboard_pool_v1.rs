//! Downgrades from version 2 to version 1 of the pool family. A configuration with a scale-up
//! endpoint is refused, so a pool put waits until every reader keeps the endpoint instead of
//! dropping it. An envoy pick's response drops the endpoint: a version 1 caller never asks it for
//! a node. Types that are the same at both versions downgrade through the generated `From`.
use crate::{
	generated::{pegboard_pool_v1 as v1, pegboard_pool_v2 as v2},
	versioned::{Downgrade, depot_fs_v2::downgrade_into},
};
use anyhow::{Result, bail};

impl Downgrade for v2::PoolConfig {
	type Older = v1::PoolConfig;

	fn downgrade(self) -> Result<Self::Older> {
		if self.scale_up.is_some() {
			bail!("pool version 1 cannot carry a scale-up endpoint");
		}
		Ok(v1::PoolConfig {
			drain_on_version_upgrade: self.drain_on_version_upgrade,
			actor_eviction_delay: self.actor_eviction_delay,
			actor_eviction_period: self.actor_eviction_period,
			actor_eviction_rate: self.actor_eviction_rate,
			metadata: self.metadata,
		})
	}
}

impl Downgrade for v2::PoolRecord {
	type Older = v1::PoolRecord;

	fn downgrade(self) -> Result<Self::Older> {
		Ok(v1::PoolRecord {
			config: self.config.map(Downgrade::downgrade).transpose()?,
		})
	}
}

impl Downgrade for v2::PoolAdminRequest {
	type Older = v1::PoolAdminRequest;

	fn downgrade(self) -> Result<Self::Older> {
		let operation = match self.operation {
			v2::PoolAdminOperation::PoolAdminRead => v1::PoolAdminOperation::PoolAdminRead,
			v2::PoolAdminOperation::PoolAdminPut(config) => {
				v1::PoolAdminOperation::PoolAdminPut(config.downgrade()?)
			}
			v2::PoolAdminOperation::PoolAdminDelete => v1::PoolAdminOperation::PoolAdminDelete,
			v2::PoolAdminOperation::LegacyPoolAdminAdopt(adopt) => {
				v1::PoolAdminOperation::LegacyPoolAdminAdopt(v1::LegacyPoolAdminAdopt {
					config: adopt.config.map(Downgrade::downgrade).transpose()?,
				})
			}
		};
		Ok(v1::PoolAdminRequest { operation })
	}
}

impl Downgrade for v2::PoolAdminResponse {
	type Older = v1::PoolAdminResponse;

	fn downgrade(self) -> Result<Self::Older> {
		Ok(v1::PoolAdminResponse {
			status: self.status.into(),
			config: self.config.map(Downgrade::downgrade).transpose()?,
		})
	}
}

impl Downgrade for v2::PoolPickEnvoyResponse {
	type Older = v1::PoolPickEnvoyResponse;

	fn downgrade(self) -> Result<Self::Older> {
		Ok(v1::PoolPickEnvoyResponse {
			candidates: self.candidates.into_iter().map(Into::into).collect(),
		})
	}
}

// Everything else is the same at both versions and downgrades through the generated `From`.
downgrade_into! {
	v2::PoolEnvoyState => v1::PoolEnvoyState,
	v2::PoolHeartbeatsRequest => v1::PoolHeartbeatsRequest,
	v2::PoolHeartbeatsResponse => v1::PoolHeartbeatsResponse,
	v2::PoolPickEnvoyRequest => v1::PoolPickEnvoyRequest,
	v2::PoolVersionStamp => v1::PoolVersionStamp,
}
