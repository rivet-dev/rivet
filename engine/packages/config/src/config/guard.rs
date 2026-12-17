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
	/// Maximum time in milliseconds Guard waits for in-flight HTTP connections to drain on
	/// shutdown after closing its listener. Prevents a single slow or idle HTTP connection from
	/// stalling shutdown until the process termination grace expires. Must be in 1..=600000.
	/// Defaults to 30000 ms.
	pub http_drain_timeout_ms: Option<u64>,
	/// Target rate in WebSockets per second at which Guard staggers closing proxied client
	/// WebSockets on shutdown so clients reconnect smoothly instead of creating a thundering
	/// herd. Combined with `websocket_drain_max_duration_ms`, the effective stagger window is
	/// `min(ceil(active_websockets * 1000 / websocket_drain_rate), websocket_drain_max_duration_ms)`.
	/// Must be in 1..=1000000. Defaults to 500 WebSockets/sec.
	pub websocket_drain_rate: Option<u64>,
	/// Maximum duration in milliseconds over which Guard staggers closing proxied client
	/// WebSockets on shutdown. Caps how long large pods spend closing sockets even when
	/// `active_websockets / websocket_drain_rate` exceeds this bound. Set to 0 to close
	/// immediately. Must be in 0..=300000. Defaults to 60000 ms.
	pub websocket_drain_max_duration_ms: Option<u64>,
	/// Maximum time in milliseconds spent flushing a shutdown close frame on each client or
	/// upstream WebSocket so a wedged TCP peer cannot stall draining. Must be in 1..=60000.
	/// Defaults to 2000 ms.
	pub websocket_drain_close_timeout_ms: Option<u64>,
	/// Extra grace in milliseconds beyond the staggered WebSocket drain window for close-frame
	/// flushes and task exit before shutdown proceeds. Must be in 0..=60000. Defaults to 5000 ms.
	pub websocket_drain_flush_grace_ms: Option<u64>,
	/// Interval in milliseconds between progress logs while Guard is draining WebSockets on
	/// shutdown. Must be in 1..=60000. Defaults to 5000 ms.
	pub websocket_drain_progress_log_interval_ms: Option<u64>,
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
		if !(1..=600_000).contains(&self.http_drain_timeout_ms()) {
			bail!("guard.http_drain_timeout_ms must be in 1..=600000");
		}
		if !(1..=1_000_000).contains(&self.websocket_drain_rate()) {
			bail!("guard.websocket_drain_rate must be in 1..=1000000");
		}
		if self.websocket_drain_max_duration_ms() > 300_000 {
			bail!("guard.websocket_drain_max_duration_ms must be in 0..=300000");
		}
		if !(1..=60_000).contains(&self.websocket_drain_close_timeout_ms()) {
			bail!("guard.websocket_drain_close_timeout_ms must be in 1..=60000");
		}
		if self.websocket_drain_flush_grace_ms() > 60_000 {
			bail!("guard.websocket_drain_flush_grace_ms must be in 0..=60000");
		}
		if !(1..=60_000).contains(&self.websocket_drain_progress_log_interval_ms()) {
			bail!("guard.websocket_drain_progress_log_interval_ms must be in 1..=60000");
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

	pub fn http_drain_timeout_ms(&self) -> u64 {
		self.http_drain_timeout_ms.unwrap_or(30_000)
	}

	pub fn websocket_drain_rate(&self) -> u64 {
		self.websocket_drain_rate.unwrap_or(500)
	}

	pub fn websocket_drain_max_duration_ms(&self) -> u64 {
		self.websocket_drain_max_duration_ms.unwrap_or(60_000)
	}

	pub fn websocket_drain_close_timeout_ms(&self) -> u64 {
		self.websocket_drain_close_timeout_ms.unwrap_or(2_000)
	}

	pub fn websocket_drain_flush_grace_ms(&self) -> u64 {
		self.websocket_drain_flush_grace_ms.unwrap_or(5_000)
	}

	pub fn websocket_drain_progress_log_interval_ms(&self) -> u64 {
		self.websocket_drain_progress_log_interval_ms
			.unwrap_or(5_000)
	}
}
