//! Version envelopes for the pool family: a pool's record and an active envoy's state in the
//! pool's volume, and the admin, batched heartbeat and envoy pick commands on that volume.
//!
//! Version 2 adds the pool's scale-up endpoint to its configuration, and returns it with an
//! envoy pick that found no candidate. Version 3 adds each candidate's heartbeat time to an envoy
//! pick's response.

mod pegboard_pool_v1_to_pegboard_pool_v2;
mod pegboard_pool_v2_to_pegboard_pool_v1;
mod pegboard_pool_v2_to_pegboard_pool_v3;
mod pegboard_pool_v3_to_pegboard_pool_v2;

use crate::generated::{pegboard_pool_v1 as v1, pegboard_pool_v2 as v2, pegboard_pool_v3 as v3};

macro_rules! pool_v3 {
	($($name:ident),* $(,)?) => {
		$(
			pub enum $name {
				V1(v1::$name),
				V2(v2::$name),
				V3(v3::$name),
			}

			impl_versioned_v3!($name, PEGBOARD_POOL, v1::$name, v2::$name, v3::$name);
		)*
	};
}

pool_v3!(
	PoolRecord,
	PoolAdminRequest,
	PoolAdminResponse,
	PoolEnvoyState,
	PoolHeartbeatsRequest,
	PoolHeartbeatsResponse,
	PoolPickEnvoyRequest,
	PoolPickEnvoyResponse,
	PoolVersionStamp,
);
