use std::time::Duration;

use anyhow::Result;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::validation::ensure_positive_opt;

/// Policy for outbound HTTP requests to user-configured destinations, such as serverless node
/// URLs.
///
/// These requests originate from inside the trusted engine network, so without restrictions a
/// caller who can configure a node can reach internal-only services. The defaults deny every
/// non-globally-routable destination except loopback.
#[derive(Debug, Serialize, Deserialize, Clone, Default, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Outbound {
	/// Allow destinations that resolve to loopback addresses (127.0.0.0/8, ::1).
	///
	/// Enabled by default so local development against `http://localhost:...` works without
	/// configuration.
	pub allow_loopback: Option<bool>,
	/// Allow destinations that resolve to private, link-local, shared (CGNAT), or otherwise
	/// non-globally-routable addresses.
	///
	/// Self-hosted deployments that point nodes at addresses on their own network, such as a
	/// Docker Compose service name, need this enabled.
	pub allow_private_networks: Option<bool>,
	/// Allow plaintext `http://` destinations. When disabled only `https://` is permitted.
	pub allow_insecure_scheme: Option<bool>,
	/// Additional CIDRs that are always permitted, evaluated after `deny_cidrs`.
	///
	/// Use this to reach a specific internal service without opening up the whole private range.
	pub allow_cidrs: Option<Vec<String>>,
	/// Additional CIDRs that are always denied. Takes precedence over every allow rule.
	pub deny_cidrs: Option<Vec<String>>,
	/// Hostnames that are always permitted, whatever they resolve to.
	///
	/// Matched exactly and case-insensitively, with no wildcards. Use this for a first-party
	/// service whose address is not known ahead of time, such as a Kubernetes service name.
	/// Anything served at a listed host becomes reachable by every node config, so list
	/// individual hosts rather than a shared entry point.
	pub allow_hosts: Option<Vec<String>>,
	/// Maximum time in milliseconds a TCP/TLS connection attempt to a server outside the cluster
	/// may take, for both user-supplied destinations and operator-configured URLs. The caller's
	/// deadline still bounds the whole request. Must be greater than 0. Defaults to 10000.
	pub connect_timeout_ms: Option<u64>,
	/// Deprecated and ignored: the engine follows no redirects on outbound requests.
	///
	/// Legacy: releases up to 3.1 documented this as the number of redirects to follow, but no
	/// client ever followed one. It is still accepted, so a config that sets it keeps loading, and
	/// setting it only logs a warning at startup.
	#[serde(rename = "max_redirects", skip_serializing_if = "Option::is_none")]
	#[deprecated(note = "the engine follows no redirects; remove outbound.max_redirects")]
	pub legacy_max_redirects: Option<usize>,
}

impl Outbound {
	pub fn allow_loopback(&self) -> bool {
		self.allow_loopback.unwrap_or(true)
	}

	pub fn allow_private_networks(&self) -> bool {
		self.allow_private_networks.unwrap_or(false)
	}

	pub fn allow_insecure_scheme(&self) -> bool {
		self.allow_insecure_scheme.unwrap_or(true)
	}

	pub fn allow_cidrs(&self) -> &[String] {
		self.allow_cidrs.as_deref().unwrap_or(&[])
	}

	pub fn deny_cidrs(&self) -> &[String] {
		self.deny_cidrs.as_deref().unwrap_or(&[])
	}

	pub fn allow_hosts(&self) -> &[String] {
		self.allow_hosts.as_deref().unwrap_or(&[])
	}

	/// The configured connect timeout, or `None` to keep the external HTTP client's default (10 s).
	pub fn connect_timeout(&self) -> Option<Duration> {
		self.connect_timeout_ms.map(Duration::from_millis)
	}

	pub fn validate(&self) -> Result<()> {
		ensure_positive_opt(
			"outbound",
			&[("connect_timeout_ms", self.connect_timeout_ms)],
		)
	}

	/// Legacy: whether the config sets the deprecated `outbound.max_redirects`, which the engine
	/// ignores.
	#[allow(
		deprecated,
		reason = "reading the deprecated field is how its warning is raised"
	)]
	pub fn legacy_sets_max_redirects(&self) -> bool {
		self.legacy_max_redirects.is_some()
	}
}
