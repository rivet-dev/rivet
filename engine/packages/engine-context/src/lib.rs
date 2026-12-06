pub mod db;
mod depot;
mod envoy_picks;
mod error;
mod node_id;
mod services;

mod context;
pub mod ingress;
pub mod prelude;
pub mod production;
mod singleton_scope;
pub use production::{object_storage, reqwest};

pub use crate::{
	context::{
		CachedNamespace, EngineAdapters, EngineBackground, EngineContext, LegacyNameMark,
		LegacyNameWrite, NamespaceRefresh, NamespaceRefreshBegin,
	},
	db::ups::UpsPool,
	envoy_picks::EnvoyPickLedger,
	error::Error,
	node_id::NodeId,
	object_storage::{ObjectStores, create_object_stores},
};
