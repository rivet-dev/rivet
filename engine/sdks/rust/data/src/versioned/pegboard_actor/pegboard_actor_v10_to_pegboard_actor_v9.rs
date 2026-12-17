//! Downgrades from version 10 to version 9 of the actor family. A stopping time downgrades to
//! `stopping`. A drained envoy record is refused, since version 9 has no field for it, so a
//! connection writes it only once the fleet writes version 10. Types that are the same at both
//! versions downgrade through the generated `From`.
use crate::{
	generated::{pegboard_actor_v9 as v9, pegboard_actor_v10 as v10},
	versioned::{Downgrade, depot_fs_v2::downgrade_into},
};
use anyhow::{Result, bail};

impl Downgrade for v10::EnvoyData {
	type Older = v9::EnvoyData;

	fn downgrade(self) -> Result<Self::Older> {
		if self.drained_unix_ms.is_some() {
			bail!("version 9 cannot carry a drained envoy record");
		}
		Ok(v9::EnvoyData {
			key: self.key,
			worker_id: self.worker_id,
			connection_id: self.connection_id,
			connection_epoch: self.connection_epoch,
			version: self.version,
			names: self.names,
			create_unix_ms: self.create_unix_ms,
			heartbeat_unix_ms: self.heartbeat_unix_ms,
			stopping: self.stopping_unix_ms.is_some(),
			connected: self.connected,
		})
	}
}

impl Downgrade for v10::EnvoyUpsertRequest {
	type Older = v9::EnvoyUpsertRequest;

	fn downgrade(self) -> Result<Self::Older> {
		Ok(v9::EnvoyUpsertRequest {
			data: self.data.downgrade()?,
			expected: self.expected.map(Downgrade::downgrade).transpose()?,
		})
	}
}

impl Downgrade for v10::EnvoyUpsertResponse {
	type Older = v9::EnvoyUpsertResponse;

	fn downgrade(self) -> Result<Self::Older> {
		Ok(v9::EnvoyUpsertResponse {
			data: self.data.downgrade()?,
		})
	}
}

impl Downgrade for v10::EnvoyReadResponse {
	type Older = v9::EnvoyReadResponse;

	fn downgrade(self) -> Result<Self::Older> {
		Ok(v9::EnvoyReadResponse {
			data: self.data.map(Downgrade::downgrade).transpose()?,
		})
	}
}

// Everything else is the same at both versions and downgrades through the generated `From`.
downgrade_into! {
	v10::ActorData => v9::ActorData,
	v10::ActorState => v9::ActorState,
	v10::ActorTimer => v9::ActorTimer,
	v10::ActorCreateRequest => v9::ActorCreateRequest,
	v10::ActorCreateResponse => v9::ActorCreateResponse,
	v10::ActorReadResponse => v9::ActorReadResponse,
	v10::ActorStartNotice => v9::ActorStartNotice,
	v10::ActorEvent => v9::ActorEvent,
	v10::ActorEventResponse => v9::ActorEventResponse,
	v10::IndexInsertActorRequest => v9::IndexInsertActorRequest,
	v10::IndexDeleteActorRequest => v9::IndexDeleteActorRequest,
	v10::IndexListActorsRequest => v9::IndexListActorsRequest,
	v10::IndexListActorsResponse => v9::IndexListActorsResponse,
	v10::DestroyedActorIndexEntry => v9::DestroyedActorIndexEntry,
	v10::IndexReadDestroyedActorRequest => v9::IndexReadDestroyedActorRequest,
	v10::IndexReadDestroyedActorResponse => v9::IndexReadDestroyedActorResponse,
	v10::IndexListEnvoysRequest => v9::IndexListEnvoysRequest,
	v10::IndexListEnvoysResponse => v9::IndexListEnvoysResponse,
	v10::EpoxyActorByKeyEntry => v9::EpoxyActorByKeyEntry,
	v10::KvValue => v9::KvValue,
	v10::IndexInsertEnvoyRequest => v9::IndexInsertEnvoyRequest,
	v10::IndexUpsertActiveEnvoyRequest => v9::IndexUpsertActiveEnvoyRequest,
	v10::IndexUpsertActiveEnvoyResponse => v9::IndexUpsertActiveEnvoyResponse,
	v10::IndexDeleteActiveEnvoyRequest => v9::IndexDeleteActiveEnvoyRequest,
	v10::IndexPutEnvoyPoolRequest => v9::IndexPutEnvoyPoolRequest,
	v10::IndexListEnvoyPoolsResponse => v9::IndexListEnvoyPoolsResponse,
	v10::IndexListActiveEnvoysRequest => v9::IndexListActiveEnvoysRequest,
	v10::IndexListActiveEnvoysResponse => v9::IndexListActiveEnvoysResponse,
	v10::IndexListActiveEnvoyStatesRequest => v9::IndexListActiveEnvoyStatesRequest,
	v10::IndexListActiveEnvoyStatesResponse => v9::IndexListActiveEnvoyStatesResponse,
	v10::ActiveEnvoyIndexEntry => v9::ActiveEnvoyIndexEntry,
	v10::ActiveEnvoyState => v9::ActiveEnvoyState,
	v10::NamespaceRecord => v9::NamespaceRecord,
	v10::NamespaceCreateRequest => v9::NamespaceCreateRequest,
	v10::NamespaceCreateResponse => v9::NamespaceCreateResponse,
	v10::NamespaceReadRequest => v9::NamespaceReadRequest,
	v10::NamespaceReadResponse => v9::NamespaceReadResponse,
	v10::NamespaceListRequest => v9::NamespaceListRequest,
	v10::NamespaceListResponse => v9::NamespaceListResponse,
	v10::NodePoolConfig => v9::NodePoolConfig,
	v10::PoolRequest => v9::PoolRequest,
	v10::PoolResponse => v9::PoolResponse,
	v10::PoolLease => v9::PoolLease,
	v10::PoolListRequest => v9::PoolListRequest,
	v10::PoolListResponse => v9::PoolListResponse,
	v10::MigrateFromV2Begin => v9::MigrateFromV2Begin,
	v10::ActorMigrateFromV2BeginResponse => v9::ActorMigrateFromV2BeginResponse,
	v10::LegacyActorAlarmReadResponse => v9::LegacyActorAlarmReadResponse,
	v10::IndexLostActorCursor => v9::IndexLostActorCursor,
	v10::IndexInsertLostActorRequest => v9::IndexInsertLostActorRequest,
	v10::IndexDeleteLostActorRequest => v9::IndexDeleteLostActorRequest,
	v10::IndexListLostActorsRequest => v9::IndexListLostActorsRequest,
	v10::IndexListLostActorsResponse => v9::IndexListLostActorsResponse,
}
