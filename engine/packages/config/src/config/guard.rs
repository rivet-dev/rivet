use anyhow::{Result, bail};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::net::IpAddr;

#[derive(Debug, Serialize, Deserialize, Clone, Default, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Guard {
	/// Host for HTTP traffic
	pub host: Option<IpAddr>,
	/// Port for HTTP traffic
	pub port: Option<u16>,
	/// Enables TCP_NODELAY on accepted Guard sockets. Defaults to true.
	///
	/// Guard carries actor nodes' WebSockets and client WebSocket and HTTP traffic,
	/// where most writes are small frames. With Nagle's algorithm on, a small frame waits for
	/// the peer to acknowledge the previous one, and a peer that delays its ACK holds it for
	/// about 40 ms. That delay landed on every actor's first response.
	pub tcp_nodelay: Option<bool>,
	/// Timeout for resolving compute routes in milliseconds.
	pub route_compute_timeout_ms: Option<u64>,
	/// Timeout for guard-owned route authorization checks in milliseconds.
	pub route_auth_check_timeout_ms: Option<u64>,
	/// Timeout for pegboard actor route authorization checks in milliseconds.
	pub route_pegboard_auth_check_timeout_ms: Option<u64>,
	/// Interval in milliseconds at which Guard sends a ping frame on every client WebSocket.
	/// Keeps idle connections alive through proxies that close quiet WebSockets, such as
	/// Cloudflare's roughly 100 second idle timeout. Must be greater than 0. Defaults to
	/// 30000 ms.
	pub websocket_keepalive_interval_ms: Option<u64>,
	/// Longest time Guard keeps reading and discarding a request body that its handler stopped
	/// reading, such as an upload the actor answered early. Without this read an HTTP/1.1 client
	/// can stall on a full TCP window and have its connection reset, which can discard a
	/// response it has not read yet, and an HTTP/2 stream is reset, whose late frames can make
	/// h2 close the whole connection. Must be in 1..=60000. Defaults to 10000 ms.
	pub upload_drain_timeout_ms: Option<u64>,
	/// Most bytes Guard discards from one unread request body before it drops the body
	/// instead. Must be in 1..=1073741824. Defaults to 16 MiB.
	pub upload_drain_max_bytes: Option<u64>,
	/// Most unread request bodies one Guard process drains at once. A body past this cap is
	/// dropped unread as soon as its response ends. Must be in
	/// 1..=1048576. Defaults to 4096.
	pub upload_drains_capacity: Option<usize>,
}

impl Guard {
	pub fn validate(&self) -> Result<()> {
		if self.websocket_keepalive_interval_ms == Some(0) {
			bail!("guard.websocket_keepalive_interval_ms must be greater than 0");
		}
		if !(1..=60_000).contains(&self.upload_drain_timeout_ms()) {
			bail!("guard.upload_drain_timeout_ms must be in 1..=60000");
		}
		if !(1..=1_073_741_824).contains(&self.upload_drain_max_bytes()) {
			bail!("guard.upload_drain_max_bytes must be in 1..=1073741824");
		}
		if !(1..=1_048_576).contains(&self.upload_drains_capacity()) {
			bail!("guard.upload_drains_capacity must be in 1..=1048576");
		}

		Ok(())
	}

	pub fn host(&self) -> IpAddr {
		self.host.unwrap_or(crate::defaults::hosts::GUARD)
	}

	pub fn port(&self) -> u16 {
		self.port.unwrap_or(crate::defaults::ports::GUARD)
	}

	pub fn tcp_nodelay(&self) -> bool {
		self.tcp_nodelay.unwrap_or(true)
	}

	pub fn route_compute_timeout(&self) -> std::time::Duration {
		std::time::Duration::from_millis(self.route_compute_timeout_ms.unwrap_or(10_000))
	}

	pub fn route_auth_check_timeout(&self) -> std::time::Duration {
		std::time::Duration::from_millis(self.route_auth_check_timeout_ms.unwrap_or(5_000))
	}

	pub fn route_pegboard_auth_check_timeout(&self) -> std::time::Duration {
		std::time::Duration::from_millis(self.route_pegboard_auth_check_timeout_ms.unwrap_or(5_000))
	}

	pub fn websocket_keepalive_interval_ms(&self) -> u64 {
		self.websocket_keepalive_interval_ms.unwrap_or(30_000)
	}

	pub fn upload_drain_timeout_ms(&self) -> u64 {
		self.upload_drain_timeout_ms.unwrap_or(10_000)
	}

	pub fn upload_drain_max_bytes(&self) -> u64 {
		self.upload_drain_max_bytes.unwrap_or(16 * 1024 * 1024)
	}

	pub fn upload_drains_capacity(&self) -> usize {
		self.upload_drains_capacity.unwrap_or(4_096)
	}
}
