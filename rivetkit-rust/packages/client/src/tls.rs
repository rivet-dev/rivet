//! TLS settings for every HTTP and WebSocket connection the client opens.
//!
//! Connections use an explicit aws-lc-rs config, so they prefer X25519MLKEM768
//! on fresh TLS 1.3 handshakes even when the app installed another rustls
//! provider. Servers that do not support it fall back to a classical group.

use std::sync::Arc;

use rustls::{
	crypto::{aws_lc_rs, CryptoProvider},
	ClientConfig, RootCertStore,
};

/// Builds the config for WebSocket upgrades, which need HTTP/1.1 and so carry
/// no ALPN. Trusts the union of the native and bundled Mozilla roots (see
/// build it once per client.
///
/// Also installs aws-lc-rs as the process-wide rustls provider when the app
/// has not installed one. This crate enables the rustls `aws_lc_rs` feature;
/// when another crate enables `ring`, rustls can no longer pick a provider on
/// its own, and the app's next `ClientConfig::builder()` would panic.
pub(crate) fn client_config() -> Arc<ClientConfig> {
	let provider = aws_lc_rs::default_provider();
	if CryptoProvider::get_default().is_none() {
		// The error only means another thread installed a provider first.
		let _ = provider.clone().install_default();
	}

	let mut roots = RootCertStore::empty();
	roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
	let native = rustls_native_certs::load_native_certs();
	if !native.errors.is_empty() {
		tracing::warn!(
			errors = ?native.errors,
			"failed to load some native root certificates, check SSL_CERT_FILE and SSL_CERT_DIR"
		);
	}
	let (_valid, ignored) = roots.add_parsable_certificates(native.certs);
	if ignored > 0 {
		tracing::debug!(ignored, "skipped unparsable native root certificates");
	}

	let config = ClientConfig::builder_with_provider(Arc::new(provider))
		.with_safe_default_protocol_versions()
		.expect("aws-lc-rs supports the default TLS versions")
		.with_root_certificates(roots)
		.with_no_client_auth();
	Arc::new(config)
}

/// Builds the HTTP client on `config`. reqwest uses a preconfigured config as
/// is, so this adds the ALPN protocols reqwest would otherwise set for HTTP/2.
pub(crate) fn http_client(config: &ClientConfig) -> reqwest::Client {
	let mut config = config.clone();
	config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];

	// Mirrors reqwest::Client::new(): fails only if reqwest rejects the
	// preconfigured rustls config.
	reqwest::Client::builder()
		.use_preconfigured_tls(config)
		.build()
		.expect("reqwest accepts a preconfigured rustls config")
}
