use std::sync::Arc;

use crate::{
	protocol::{query, to_client, to_server},
	remote_manager::RemoteManager,
	runtime::{TaskAbortHandle, TaskHandle},
	EncodingKind, TransportKind,
};
use anyhow::Result;
use serde_json::Value;
use tokio::sync::mpsc;
use tracing::debug;

pub mod sse;
#[cfg(not(target_arch = "wasm32"))]
pub mod ws;
#[cfg(target_arch = "wasm32")]
#[path = "ws_wasm.rs"]
pub mod ws;

pub(crate) fn close_stop_reason(reason: &str) -> DriverStopReason {
	match reason.split('#').next() {
		Some("actor.destroyed") => DriverStopReason::ActorDestroyed {
			reason: reason.to_owned(),
		},
		Some("actor.not_found") => DriverStopReason::ActorNotFound {
			reason: reason.to_owned(),
		},
		Some("auth.invalid_token" | "auth.token_expired" | "auth.insufficient_permissions") => {
			DriverStopReason::AuthRefused {
				reason: reason.to_owned(),
			}
		}
		_ => DriverStopReason::ServerDisconnect,
	}
}

pub type MessageToClient = Arc<to_client::ToClient>;
pub type MessageToServer = Arc<to_server::ToServer>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriverStopReason {
	UserAborted,
	ServerDisconnect,
	ServerError,
	TaskError,
	ActorDestroyed { reason: String },
	ActorNotFound { reason: String },
	AuthRefused { reason: String },
}

#[derive(Debug)]
pub struct DriverHandle {
	abort_handle: TaskAbortHandle,
	sender: mpsc::UnboundedSender<MessageToServer>,
}

impl DriverHandle {
	pub fn new(
		sender: mpsc::UnboundedSender<MessageToServer>,
		abort_handle: TaskAbortHandle,
	) -> Self {
		Self {
			sender,
			abort_handle,
		}
	}

	pub async fn send(&self, msg: Arc<to_server::ToServer>) -> Result<()> {
		self.sender.send(msg)?;

		Ok(())
	}

	pub fn disconnect(&self) {
		self.abort_handle.abort();
	}
}

impl Drop for DriverHandle {
	fn drop(&mut self) {
		debug!("DriverHandle dropped, aborting task");
		self.disconnect()
	}
}

pub type DriverConnection = (
	DriverHandle,
	mpsc::UnboundedReceiver<MessageToClient>,
	TaskHandle<DriverStopReason>,
);

pub struct DriverConnectArgs {
	pub remote_manager: RemoteManager,
	pub encoding_kind: EncodingKind,
	pub query: query::ActorQuery,
	pub parameters: Option<Value>,
	pub conn_id: Option<String>,
	pub conn_token: Option<String>,
}

pub async fn connect_driver(
	transport_kind: TransportKind,
	args: DriverConnectArgs,
) -> Result<DriverConnection> {
	let res = match transport_kind {
		TransportKind::WebSocket => ws::connect(args).await?,
		TransportKind::Sse => sse::connect(args).await?,
	};

	Ok(res)
}
