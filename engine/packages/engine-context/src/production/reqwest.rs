//! Production reqwest builders with explicit redirect and destination policies.

use anyhow::Result;
use rivet_env::backends::production::{
	dns::DnsCacheConfig,
	external_http::{ExternalReqwestClient, ScreenedReqwestClient},
};
use rivet_env::capabilities::http::ExternalHttpClient;
use rivet_outbound_guard::Policy;
use std::{sync::Arc, time::Duration};

const CLIENT_USER_AGENT: &str = concat!("RivetEngine/", env!("CARGO_PKG_VERSION"));

/// Trusted worker/peer destinations. Env owns the application's request deadline.
/// Redirects cannot change the selected worker identity.
pub fn peer_client() -> Result<Arc<dyn rivet_env::capabilities::http::HttpClient>> {
	peer_client_with(&Default::default())
}

/// [`peer_client`] with the configured peer connection sets.
pub fn peer_client_with(
	config: &rivet_config::config::pubsub::PeerTransport,
) -> Result<Arc<dyn rivet_env::capabilities::http::HttpClient>> {
	let transport = peer_transport(config);
	Ok(Arc::new(
		rivet_env::backends::production::http::PeerHttpClient::for_peers_with(
			CLIENT_USER_AGENT,
			&transport,
		)?,
	))
}

/// The peer client settings `config` resolves to. Unset values take the client's defaults.
pub fn peer_transport(
	config: &rivet_config::config::pubsub::PeerTransport,
) -> rivet_env::backends::production::http::PeerTransport {
	let defaults = rivet_env::backends::production::http::PeerTransport::default();
	rivet_env::backends::production::http::PeerTransport {
		request_connections: config
			.request_connections
			.unwrap_or(defaults.request_connections),
		stream_connections: config
			.stream_connections
			.unwrap_or(defaults.stream_connections),
		request_connection_window_bytes: config
			.request_connection_window_bytes
			.unwrap_or(defaults.request_connection_window_bytes),
		request_stream_window_bytes: config
			.request_stream_window_bytes
			.unwrap_or(defaults.request_stream_window_bytes),
		stream_connection_window_bytes: config
			.stream_connection_window_bytes
			.unwrap_or(defaults.stream_connection_window_bytes),
		stream_stream_window_bytes: config
			.stream_stream_window_bytes
			.unwrap_or(defaults.stream_stream_window_bytes),
		connect_timeout: config.connect_timeout().unwrap_or(defaults.connect_timeout),
		keep_alive_interval: config
			.keep_alive_interval()
			.unwrap_or(defaults.keep_alive_interval),
		keep_alive_timeout: config
			.keep_alive_timeout()
			.unwrap_or(defaults.keep_alive_timeout),
		max_concurrent_reset_streams: config
			.max_concurrent_reset_streams()
			.unwrap_or(defaults.max_concurrent_reset_streams),
		max_local_error_reset_streams: config
			.max_local_error_reset_streams()
			.unwrap_or(defaults.max_local_error_reset_streams),
	}
}

/// The peer server settings `config` resolves to. Unset values take the server's defaults.
pub fn peer_server(
	config: &rivet_config::config::pubsub::PeerTransport,
) -> rivet_env::backends::production::http::PeerServer {
	let defaults = rivet_env::backends::production::http::PeerServer::default();
	rivet_env::backends::production::http::PeerServer {
		connection_capacity: config
			.server_connection_capacity()
			.unwrap_or(defaults.connection_capacity),
		keep_alive_interval: config
			.keep_alive_interval()
			.unwrap_or(defaults.keep_alive_interval),
		keep_alive_timeout: config
			.keep_alive_timeout()
			.unwrap_or(defaults.keep_alive_timeout),
		max_pending_accept_reset_streams: config
			.max_pending_accept_reset_streams()
			.unwrap_or(defaults.max_pending_accept_reset_streams),
		max_local_error_reset_streams: config
			.max_local_error_reset_streams()
			.unwrap_or(defaults.max_local_error_reset_streams),
		connection_window_bytes: config
			.server_connection_window_bytes()
			.unwrap_or(defaults.connection_window_bytes),
		stream_window_bytes: config
			.server_stream_window_bytes()
			.unwrap_or(defaults.stream_window_bytes),
	}
}

fn dns_cache_config(dns: &rivet_config::config::runtime::DnsConfig) -> DnsCacheConfig {
	DnsCacheConfig {
		ttl: dns.cache_ttl(),
		negative_ttl: dns.negative_cache_ttl(),
		capacity: dns.cache_capacity(),
		max_concurrent_lookups: dns.max_concurrent_lookups(),
	}
}

/// Servers outside the cluster at URLs from the operator's engine config, such as the V2
/// deployment a migration from V2 proxies to. No destination policy applies, since those URLs
/// are as trusted as the config and often private. Never use it for a URL a user supplied; see
/// [`external_client`]. Env owns the request deadline; `connect_timeout` overrides the client's
/// default connection attempt limit when set.
pub fn operator_client(connect_timeout: Option<Duration>) -> Result<Arc<dyn ExternalHttpClient>> {
	operator_client_with(connect_timeout, &Default::default())
}

/// [`operator_client`] with configured connection timeout and runtime DNS caching bounds.
pub fn operator_client_with(
	connect_timeout: Option<Duration>,
	dns: &rivet_config::config::runtime::DnsConfig,
) -> Result<Arc<dyn ExternalHttpClient>> {
	let dns_config = dns_cache_config(dns);
	let client = match connect_timeout {
		Some(timeout) => {
			ExternalReqwestClient::with_options(CLIENT_USER_AGENT, timeout, dns_config)?
		}
		None => ExternalReqwestClient::with_dns_config(CLIENT_USER_AGENT, dns_config)?,
	};
	Ok(Arc::new(client))
}

/// Servers at URLs users supply, such as a node pool's scale-up endpoint. Every request and
/// every resolved address is checked against `policy`, so a user cannot point the engine at its
/// own internal network. It follows no redirects, uses no proxy and opens no WebSockets, and Env
/// owns the request deadline; `connect_timeout` overrides the client's default connection attempt
/// limit when set.
pub fn external_client(
	policy: Arc<Policy>,
	connect_timeout: Option<Duration>,
) -> Result<Arc<dyn ExternalHttpClient>> {
	external_client_with(policy, connect_timeout, &Default::default())
}

/// [`external_client`] with configured connection timeout and runtime DNS caching bounds.
pub fn external_client_with(
	policy: Arc<Policy>,
	connect_timeout: Option<Duration>,
	dns: &rivet_config::config::runtime::DnsConfig,
) -> Result<Arc<dyn ExternalHttpClient>> {
	let dns_config = dns_cache_config(dns);
	let client = match connect_timeout {
		Some(timeout) => {
			ScreenedReqwestClient::with_options(CLIENT_USER_AGENT, policy, timeout, dns_config)?
		}
		None => ScreenedReqwestClient::with_dns_config(CLIENT_USER_AGENT, policy, dns_config)?,
	};
	Ok(Arc::new(client))
}

/// Build policy from this instance's configuration, without a process-global cache.
pub async fn outbound_policy(config: &rivet_config::Config) -> Result<Arc<Policy>> {
	Ok(Arc::new(Policy::from_config(config)?))
}
