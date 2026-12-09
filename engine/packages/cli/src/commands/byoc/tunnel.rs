//! `rivet byoc tunnel`: reach a BYOC cluster's Engine from this machine. A port-forward to the
//! Engine with a local proxy in front, on 127.0.0.1 only, that adds the cluster's admin token to
//! every request that carries no token of its own (HTTP and WebSocket upgrades alike). The token
//! is read from the cluster into memory and never shown.
//!
//! RivetKit clients pointed at a localhost endpoint send the local-dev placeholder token
//! `default` (as `Authorization: Bearer default`, `x-rivet-token: default`, the gateway's
//! `rvt-token=default` query parameter or the `rivet_token.default` WebSocket protocol). The proxy only listens on localhost, so it treats
//! that placeholder as no token and puts the admin token in its place.
//!
//! The proxy reads each connection's request head, adds the header, and then passes bytes through
//! unchanged. Plain requests are sent with `Connection: close`, so every request arrives on a
//! connection of its own and gets the header; an upgrade keeps its connection for the WebSocket.

use std::{net::SocketAddr, sync::Arc};

use anyhow::{Context, Result, bail};
use clap::Parser;
use tokio::{
	io::{AsyncReadExt, AsyncWriteExt},
	net::{TcpListener, TcpStream},
};

use super::{
	ClusterArgs, EngineForward, NODE_TOKEN_SECRET, reach_cluster, read_deploy_info_with,
	tool_output,
};

/// The largest request head the proxy reads before giving up on a connection.
const MAX_HEAD: usize = 64 * 1024;

#[derive(Parser)]
pub struct TunnelOpts {
	#[command(flatten)]
	target: ClusterArgs,
	/// Local port to listen on, on 127.0.0.1.
	#[arg(long, default_value_t = 6420)]
	port: u16,
	/// Pass requests through as they are, without adding the cluster's admin token. Use it when
	/// your client sends its own token.
	#[arg(long)]
	no_auth: bool,
}

impl TunnelOpts {
	pub async fn execute(self) -> Result<()> {
		let target = self.target.resolve(true).await?;
		let flag = target.flag.clone();
		let (kube, node_ns, found) = reach_cluster(&target).await?;
		// The tunnel stays open until Ctrl+C; the cluster's checkout is not needed past here, so
		// its lock goes now and other rivet byoc commands can run meanwhile.
		drop(target);
		let info = read_deploy_info_with(&kube, &node_ns).await?;
		if let Some(found) = &found {
			if info.cluster != found.identity.cluster {
				bail!(
					"the Kubernetes cluster {} holds Rivet cluster {}, not {}; check which cluster you meant",
					found.kubernetes_cluster,
					info.cluster,
					found.display_name()
				);
			}
		}

		let token = if self.no_auth {
			None
		} else {
			// The token apply put in the actor node namespace. It never leaves kubectl's stdout.
			let token = tool_output(
				"kubectl",
				&kube.kubectl(&[
					"get",
					"secret",
					NODE_TOKEN_SECRET,
					"--namespace",
					&node_ns,
					"--ignore-not-found",
					"-o",
					r#"go-template={{if .data.token}}{{.data.token | base64decode}}{{end}}"#,
				]),
				None,
			)
			.await?;
			let token = token.trim().to_owned();
			if token.is_empty() {
				bail!(
					"the cluster has no admin token for the tunnel; run rivet byoc setup{flag}, which creates it, or pass --no-auth"
				);
			}
			Some(Arc::new(token))
		};

		// Bind first, so a port in use fails before anything else starts.
		let listener = TcpListener::bind(("127.0.0.1", self.port))
			.await
			.with_context(|| {
				format!(
					"listen on 127.0.0.1:{}; is it in use? Pick another with --port",
					self.port
				)
			})?;

		let unreachable = || {
			format!(
				"the control plane is not reachable. Rivet installs it within a few minutes of the cluster being created; check it with: rivet byoc doctor{flag}"
			)
		};
		let mut forward = EngineForward::open(&kube, &info.engine_namespace)
			.await
			.with_context(unreachable)?;
		let upstream = SocketAddr::from(([127, 0, 0, 1], forward.port));
		engine_health(upstream).await.with_context(unreachable)?;

		let cluster = found
			.as_ref()
			.map(|found| found.display_name())
			.unwrap_or_else(|| info.cluster.clone());
		let auth = if token.is_some() {
			"with the cluster's admin token added"
		} else {
			"without adding a token"
		};
		eprintln!(
			"Control plane of {cluster} at http://127.0.0.1:{} ({auth}). Open until Ctrl+C.",
			self.port
		);

		tokio::select! {
			result = serve(listener, upstream, token) => result,
			_ = forward.exited() => bail!("lost the connection to the cluster; run rivet byoc tunnel{flag} again"),
			_ = stop_signal() => Ok(()),
		}
	}
}

/// Waits for Ctrl+C, or on Unix for SIGTERM or SIGHUP (a `kill` or a closed terminal), so the
/// tunnel stops its port-forward and removes its kubeconfig on each.
async fn stop_signal() {
	#[cfg(unix)]
	{
		use tokio::signal::unix::{SignalKind, signal};
		let (Ok(mut term), Ok(mut hangup)) = (
			signal(SignalKind::terminate()),
			signal(SignalKind::hangup()),
		) else {
			tokio::signal::ctrl_c().await.ok();
			return;
		};
		tokio::select! {
			_ = tokio::signal::ctrl_c() => {}
			_ = term.recv() => {}
			_ = hangup.recv() => {}
		}
	}
	#[cfg(not(unix))]
	tokio::signal::ctrl_c().await.ok();
}

/// Checks that the Engine answers its health check at `upstream`.
async fn engine_health(upstream: SocketAddr) -> Result<()> {
	let response = reqwest::Client::new()
		.get(format!("http://{upstream}/health"))
		.timeout(std::time::Duration::from_secs(10))
		.send()
		.await
		.context("ask the control plane for its health")?;
	if !response.status().is_success() {
		bail!(
			"the control plane's health check answered HTTP {}",
			response.status()
		);
	}
	Ok(())
}

/// Accepts connections on `listener` and proxies each to `upstream`, adding `token` when given.
pub async fn serve(
	listener: TcpListener,
	upstream: SocketAddr,
	token: Option<Arc<String>>,
) -> Result<()> {
	let port = listener
		.local_addr()
		.context("read the tunnel's address")?
		.port();
	loop {
		let (client, _) = listener.accept().await.context("accept a connection")?;
		let token = token.clone();
		tokio::spawn(async move {
			if let Err(error) =
				proxy(client, upstream, port, token.as_deref().map(String::as_str)).await
			{
				tracing::debug!(?error, "tunnel connection ended");
			}
		});
	}
}

/// Proxies one connection: reads the request head, refuses it unless it is addressed to this
/// tunnel on localhost, rewrites it, then copies bytes both ways.
async fn proxy(
	mut client: TcpStream,
	upstream: SocketAddr,
	port: u16,
	token: Option<&str>,
) -> Result<()> {
	let mut buffer = Vec::with_capacity(4096);
	let head_end = loop {
		if let Some(end) = find_head_end(&buffer) {
			break end;
		}
		if buffer.len() >= MAX_HEAD {
			client
				.write_all(b"HTTP/1.1 431 Request Header Fields Too Large\r\nconnection: close\r\ncontent-length: 0\r\n\r\n")
				.await
				.ok();
			bail!("request head too large");
		}
		let mut chunk = [0u8; 4096];
		let read = client.read(&mut chunk).await?;
		if read == 0 {
			return Ok(());
		}
		buffer.extend_from_slice(&chunk[..read]);
	};
	let head = std::str::from_utf8(&buffer[..head_end]).context("request head is not UTF-8")?;
	if !is_local_request(head, port) {
		client
			.write_all(b"HTTP/1.1 403 Forbidden\r\nconnection: close\r\ncontent-length: 0\r\n\r\n")
			.await
			.ok();
		bail!("refused a request not addressed to the tunnel on localhost");
	}
	let rewritten = rewrite_head(head, token);

	let mut server =
		match TcpStream::connect(upstream).await {
			Ok(server) => server,
			Err(error) => {
				client
				.write_all(b"HTTP/1.1 502 Bad Gateway\r\nconnection: close\r\ncontent-length: 0\r\n\r\n")
				.await
				.ok();
				return Err(error).context("connect to the control plane");
			}
		};
	server.write_all(rewritten.as_bytes()).await?;
	server.write_all(&buffer[head_end..]).await?;
	tokio::io::copy_bidirectional(&mut client, &mut server).await?;
	Ok(())
}

/// Whether a request head is addressed to this tunnel from this machine: its `Host` is localhost
/// on the tunnel's port, and any `Origin` is a localhost page. The tunnel adds the Engine's admin
/// token, so a page on another site must not reach it, whether by a cross-site request (its
/// `Origin` names that site) or by DNS rebinding (its `Host` names that site).
pub fn is_local_request(head: &str, port: u16) -> bool {
	let mut host = None;
	let mut origin = None;
	for line in head.split("\r\n").skip(1) {
		let Some((name, value)) = line.split_once(':') else {
			continue;
		};
		let name = name.trim();
		if name.eq_ignore_ascii_case("host") {
			host = Some(value.trim());
		} else if name.eq_ignore_ascii_case("origin") {
			origin = Some(value.trim());
		}
	}

	let host_is_local = host.is_some_and(|host| {
		LOCAL_HOSTS
			.iter()
			.any(|name| host.eq_ignore_ascii_case(&format!("{name}:{port}")))
	});
	let origin_is_local = origin.is_none_or(|origin| {
		let authority = origin
			.strip_prefix("http://")
			.or_else(|| origin.strip_prefix("https://"))
			.unwrap_or("");
		LOCAL_HOSTS.iter().any(|name| {
			authority.eq_ignore_ascii_case(name)
				|| authority
					.to_ascii_lowercase()
					.strip_prefix(&format!("{name}:"))
					.is_some_and(|port| {
						!port.is_empty() && port.bytes().all(|b| b.is_ascii_digit())
					})
		})
	});
	host_is_local && origin_is_local
}

/// The names this machine answers to, as they appear in `Host` and `Origin`.
const LOCAL_HOSTS: [&str; 3] = ["127.0.0.1", "localhost", "[::1]"];

/// The offset just past the `\r\n\r\n` ending a request head in `buffer`.
pub fn find_head_end(buffer: &[u8]) -> Option<usize> {
	buffer
		.windows(4)
		.position(|window| window == b"\r\n\r\n")
		.map(|at| at + 4)
}

/// A header line's value, trimmed; empty when the line has no `:`.
fn value_of(line: &str) -> &str {
	line.split_once(':')
		.map(|(_, value)| value.trim())
		.unwrap_or("")
}

/// The token RivetKit clients send to a localhost endpoint when given none.
const PLACEHOLDER_TOKEN: &str = "default";

/// Replaces the gateway's `rvt-token=default` query parameter in a request line with `token`.
fn swap_placeholder_query(request_line: &str, token: &str) -> String {
	let mut parts = request_line.splitn(3, ' ');
	let (Some(method), Some(target), Some(version)) = (parts.next(), parts.next(), parts.next())
	else {
		return request_line.to_owned();
	};
	let Some((path, query)) = target.split_once('?') else {
		return request_line.to_owned();
	};
	let placeholder = format!("rvt-token={PLACEHOLDER_TOKEN}");
	let replacement = format!("rvt-token={}", crate::util::encode(token));
	let query: Vec<&str> = query
		.split('&')
		.map(|param| {
			if param == placeholder {
				replacement.as_str()
			} else {
				param
			}
		})
		.collect();
	format!("{method} {path}?{} {version}", query.join("&"))
}

/// Rewrites a request head (ending in `\r\n\r\n`): when `token` is given, swaps RivetKit's
/// placeholder token for it and adds `Authorization: Bearer <token>` when the request has no
/// `Authorization` header; unless the request asks for an upgrade, replaces its `Connection`
/// header with `close`.
pub fn rewrite_head(head: &str, token: Option<&str>) -> String {
	let mut lines = head.trim_end_matches("\r\n").split("\r\n");
	let request_line = lines.next().unwrap_or_default();
	let headers: Vec<&str> = lines.filter(|line| !line.is_empty()).collect();
	let name_is = |line: &str, name: &str| {
		line.split_once(':')
			.is_some_and(|(found, _)| found.trim().eq_ignore_ascii_case(name))
	};
	let is_placeholder_auth = |line: &str| {
		name_is(line, "authorization") && value_of(line) == format!("Bearer {PLACEHOLDER_TOKEN}")
	};
	let has_auth = headers.iter().any(|line| {
		name_is(line, "authorization") && !(token.is_some() && is_placeholder_auth(line))
	});
	let upgrade = headers.iter().any(|line| name_is(line, "upgrade"));

	let mut out = String::with_capacity(head.len() + 128);
	match token {
		Some(token) => out.push_str(&swap_placeholder_query(request_line, token)),
		None => out.push_str(request_line),
	}
	out.push_str("\r\n");
	for line in &headers {
		if !upgrade && (name_is(line, "connection") || name_is(line, "keep-alive")) {
			continue;
		}
		if let Some(token) = token {
			if is_placeholder_auth(line) {
				continue;
			}
			if name_is(line, "x-rivet-token") && value_of(line) == PLACEHOLDER_TOKEN {
				out.push_str("x-rivet-token: ");
				out.push_str(token);
				out.push_str("\r\n");
				continue;
			}
			if name_is(line, "sec-websocket-protocol") {
				let placeholder = format!("rivet_token.{PLACEHOLDER_TOKEN}");
				let protocols: Vec<String> = value_of(line)
					.split(',')
					.map(|protocol| {
						let protocol = protocol.trim();
						if protocol == placeholder {
							format!("rivet_token.{token}")
						} else {
							protocol.to_owned()
						}
					})
					.collect();
				out.push_str("Sec-WebSocket-Protocol: ");
				out.push_str(&protocols.join(", "));
				out.push_str("\r\n");
				continue;
			}
		}
		out.push_str(line);
		out.push_str("\r\n");
	}
	if let (Some(token), false) = (token, has_auth) {
		out.push_str("Authorization: Bearer ");
		out.push_str(token);
		out.push_str("\r\n");
	}
	if !upgrade {
		out.push_str("Connection: close\r\n");
	}
	out.push_str("\r\n");
	out
}
