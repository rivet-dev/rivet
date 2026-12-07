//! Same-process action fetch admission and reply types.

use std::sync::atomic::Ordering;

use tokio::sync::oneshot;

use crate::actor::ToActor;
pub use crate::actor::fetch_failed_response;
use crate::envoy::EnvoyContext;
use crate::http::{HttpRequest, HttpResponse};
use crate::metrics;

/// Maximum ping age permitted for local admission, in milliseconds.
///
/// The Engine closes a WebSocket after 15 s without a pong and reallocates actors
/// only after `envoy_lost_threshold` plus a grace window, so bounding local
/// admission by `min(15_000, envoy_lost_threshold / 2)` stops serving locally
/// well before a partitioned process can be reallocated.
pub const MAX_LOCAL_PING_AGE_MS: i64 = 15_000;

/// Bounded reason a same-process action fetch fell back to the gateway.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalMissReason {
	Disconnected,
	StalePing,
	Draining,
	NamespaceMismatch,
	NotHosted,
	Stopping,
	Overloaded,
	InboxClosed,
	UnsupportedRoute,
}

impl LocalMissReason {
	pub const fn as_label(self) -> &'static str {
		match self {
			Self::Disconnected => "disconnected",
			Self::StalePing => "stale_ping",
			Self::Draining => "draining",
			Self::NamespaceMismatch => "namespace_mismatch",
			Self::NotHosted => "not_hosted",
			Self::Stopping => "stopping",
			Self::Overloaded => "overloaded",
			Self::InboxClosed => "inbox_closed",
			Self::UnsupportedRoute => "unsupported_route",
		}
	}
}

/// Outcome of a same-process action fetch attempt.
pub enum LocalFetch {
	/// Admission did not accept the request; the actor did not run it, so the
	/// caller may safely fall back to the gateway.
	Miss(LocalMissReason),
	/// The actor handled the request and produced a response.
	Response(HttpResponse),
	/// The actor accepted the request but stopped or aborted before returning a
	/// response. The action may have run, so the caller must not retry it.
	OutcomeUnknown,
}

pub(crate) fn is_local_action_request(request: &HttpRequest) -> bool {
	request.method == "POST" && request.path.starts_with("/action/")
}

pub(crate) fn record_miss(reason: LocalMissReason) {
	metrics::LOCAL_FETCH
		.with_label_values(&[reason.as_label()])
		.inc();
}

pub(crate) fn record_admitted() {
	metrics::LOCAL_FETCH.with_label_values(&["admitted"]).inc();
}

/// Evaluates all local admission rules on the envoy loop and either replies
/// `Miss` or delivers `ToActor::LocalReqStart` into the hosted actor's inbox.
pub async fn admit(
	ctx: &mut EnvoyContext,
	namespace: &str,
	actor_id: &str,
	request: HttpRequest,
	reply: oneshot::Sender<LocalFetch>,
) {
	if !is_local_action_request(&request) {
		reply_miss(reply, LocalMissReason::UnsupportedRoute);
		return;
	}

	if ctx.shutdown.is_draining() || ctx.shared.shutting_down.load(Ordering::Acquire) {
		reply_miss(reply, LocalMissReason::Draining);
		return;
	}

	if ctx.shared.config.namespace != namespace {
		reply_miss(reply, LocalMissReason::NamespaceMismatch);
		return;
	}

	if ctx.shared.connection_session.load(Ordering::Acquire) == 0 {
		reply_miss(reply, LocalMissReason::Disconnected);
		return;
	}

	let envoy_lost_threshold = ctx
		.shared
		.protocol_metadata
		.lock()
		.await
		.as_ref()
		.map(|metadata| metadata.envoy_lost_threshold);
	let max_ping_age_ms = match envoy_lost_threshold {
		Some(lost_ms) if lost_ms > 0 => MAX_LOCAL_PING_AGE_MS.min(lost_ms / 2),
		_ => {
			reply_miss(reply, LocalMissReason::StalePing);
			return;
		}
	};
	let last_ping_ts = ctx.shared.last_ping_ts.load(Ordering::Acquire);
	if last_ping_ts <= 0
		|| max_ping_age_ms <= 0
		|| crate::time::now_millis().saturating_sub(last_ping_ts) >= max_ping_age_ms
	{
		reply_miss(reply, LocalMissReason::StalePing);
		return;
	}

	// `get_actor_for_admission` skips `received_stop` when `generation` is `None`,
	// so look up the entry directly and check `received_stop` explicitly.
	let Some(entry) = ctx.get_actor(actor_id, None) else {
		reply_miss(reply, LocalMissReason::NotHosted);
		return;
	};
	if entry.received_stop {
		reply_miss(reply, LocalMissReason::Stopping);
		return;
	}

	let cap = ctx.shared.config.max_queued_requests_per_actor;
	let Some(queued) = entry.queued_requests.admit(cap) else {
		reply_miss(reply, LocalMissReason::Overloaded);
		return;
	};

	if let Err(err) = entry.handle.send(ToActor::LocalReqStart {
		request,
		queued: Some(queued),
		reply,
	}) {
		if let ToActor::LocalReqStart { reply, .. } = err.0 {
			reply_miss(reply, LocalMissReason::InboxClosed);
		}
		return;
	}

	record_admitted();
}

fn reply_miss(reply: oneshot::Sender<LocalFetch>, reason: LocalMissReason) {
	record_miss(reason);
	let _ = reply.send(LocalFetch::Miss(reason));
}
