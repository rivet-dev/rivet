//! Downgrades from version 11 to version 10 of the actor family. An evicted envoy record is
//! refused, since version 10 has no field for it, so an eviction is written only once the fleet
//! writes version 11. Types that are the same at both versions downgrade through the generated
//! `From`.
use crate::{
	generated::{pegboard_actor_v10 as v10, pegboard_actor_v11 as v11},
	versioned::{Downgrade, depot_fs_v2::downgrade_into},
};
use anyhow::{Result, bail};

impl Downgrade for v11::EnvoyData {
	type Older = v10::EnvoyData;

	fn downgrade(self) -> Result<Self::Older> {
		if self.evicted_unix_ms.is_some() {
			bail!("version 10 cannot carry an evicted envoy record");
		}
		Ok(v10::EnvoyData {
			key: self.key,
			worker_id: self.worker_id,
			connection_id: self.connection_id,
			connection_epoch: self.connection_epoch,
			version: self.version,
			names: self.names,
			create_unix_ms: self.create_unix_ms,
			heartbeat_unix_ms: self.heartbeat_unix_ms,
			stopping_unix_ms: self.stopping_unix_ms,
			drained_unix_ms: self.drained_unix_ms,
			connected: self.connected,
		})
	}
}

impl Downgrade for v11::EnvoyUpsertRequest {
	type Older = v10::EnvoyUpsertRequest;

	fn downgrade(self) -> Result<Self::Older> {
		Ok(v10::EnvoyUpsertRequest {
			data: self.data.downgrade()?,
			expected: self.expected.map(Downgrade::downgrade).transpose()?,
		})
	}
}

impl Downgrade for v11::EnvoyUpsertResponse {
	type Older = v10::EnvoyUpsertResponse;

	fn downgrade(self) -> Result<Self::Older> {
		Ok(v10::EnvoyUpsertResponse {
			data: self.data.downgrade()?,
		})
	}
}

impl Downgrade for v11::EnvoyReadResponse {
	type Older = v10::EnvoyReadResponse;

	fn downgrade(self) -> Result<Self::Older> {
		Ok(v10::EnvoyReadResponse {
			data: self.data.map(Downgrade::downgrade).transpose()?,
		})
	}
}

// Everything else is the same at both versions and downgrades through the generated `From`.
downgrade_into! {
	v11::ActorData => v10::ActorData,
	v11::ActorState => v10::ActorState,
	v11::ActorTimer => v10::ActorTimer,
	v11::ActorCreateRequest => v10::ActorCreateRequest,
	v11::ActorCreateResponse => v10::ActorCreateResponse,
	v11::ActorReadResponse => v10::ActorReadResponse,
	v11::ActorStartNotice => v10::ActorStartNotice,
	v11::ActorEvent => v10::ActorEvent,
	v11::ActorEventResponse => v10::ActorEventResponse,
	v11::IndexInsertActorRequest => v10::IndexInsertActorRequest,
	v11::IndexDeleteActorRequest => v10::IndexDeleteActorRequest,
	v11::IndexListActorsRequest => v10::IndexListActorsRequest,
	v11::IndexListActorsResponse => v10::IndexListActorsResponse,
	v11::DestroyedActorIndexEntry => v10::DestroyedActorIndexEntry,
	v11::IndexReadDestroyedActorRequest => v10::IndexReadDestroyedActorRequest,
	v11::IndexReadDestroyedActorResponse => v10::IndexReadDestroyedActorResponse,
	v11::IndexListEnvoysRequest => v10::IndexListEnvoysRequest,
	v11::IndexListEnvoysResponse => v10::IndexListEnvoysResponse,
	v11::EpoxyActorByKeyEntry => v10::EpoxyActorByKeyEntry,
	v11::KvValue => v10::KvValue,
	v11::IndexInsertEnvoyRequest => v10::IndexInsertEnvoyRequest,
	v11::IndexUpsertActiveEnvoyRequest => v10::IndexUpsertActiveEnvoyRequest,
	v11::IndexUpsertActiveEnvoyResponse => v10::IndexUpsertActiveEnvoyResponse,
	v11::IndexDeleteActiveEnvoyRequest => v10::IndexDeleteActiveEnvoyRequest,
	v11::IndexPutEnvoyPoolRequest => v10::IndexPutEnvoyPoolRequest,
	v11::IndexListEnvoyPoolsResponse => v10::IndexListEnvoyPoolsResponse,
	v11::IndexListActiveEnvoysRequest => v10::IndexListActiveEnvoysRequest,
	v11::IndexListActiveEnvoysResponse => v10::IndexListActiveEnvoysResponse,
	v11::IndexListActiveEnvoyStatesRequest => v10::IndexListActiveEnvoyStatesRequest,
	v11::IndexListActiveEnvoyStatesResponse => v10::IndexListActiveEnvoyStatesResponse,
	v11::ActiveEnvoyIndexEntry => v10::ActiveEnvoyIndexEntry,
	v11::ActiveEnvoyState => v10::ActiveEnvoyState,
	v11::NamespaceRecord => v10::NamespaceRecord,
	v11::NamespaceCreateRequest => v10::NamespaceCreateRequest,
	v11::NamespaceCreateResponse => v10::NamespaceCreateResponse,
	v11::NamespaceReadRequest => v10::NamespaceReadRequest,
	v11::NamespaceReadResponse => v10::NamespaceReadResponse,
	v11::NamespaceListRequest => v10::NamespaceListRequest,
	v11::NamespaceListResponse => v10::NamespaceListResponse,
	v11::NodePoolConfig => v10::NodePoolConfig,
	v11::PoolRequest => v10::PoolRequest,
	v11::PoolResponse => v10::PoolResponse,
	v11::PoolLease => v10::PoolLease,
	v11::PoolListRequest => v10::PoolListRequest,
	v11::PoolListResponse => v10::PoolListResponse,
	v11::MigrateFromV2Begin => v10::MigrateFromV2Begin,
	v11::ActorMigrateFromV2BeginResponse => v10::ActorMigrateFromV2BeginResponse,
	v11::LegacyActorAlarmReadResponse => v10::LegacyActorAlarmReadResponse,
	v11::IndexLostActorCursor => v10::IndexLostActorCursor,
	v11::IndexInsertLostActorRequest => v10::IndexInsertLostActorRequest,
	v11::IndexDeleteLostActorRequest => v10::IndexDeleteLostActorRequest,
	v11::IndexListLostActorsRequest => v10::IndexListLostActorsRequest,
	v11::IndexListLostActorsResponse => v10::IndexListLostActorsResponse,
}
