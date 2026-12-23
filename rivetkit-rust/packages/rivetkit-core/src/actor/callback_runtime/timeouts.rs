//! Per-callback budgets and the cancellation token handed to one dispatch.

use std::future::Future;
use std::time::Duration;

use anyhow::Result;
use tokio_util::sync::CancellationToken;

use crate::error::{ActionTimedOut, CallbackTimedOut};

/// Bounds a lifecycle callback by `duration`, failing with
/// `actor.callback_timed_out` carrying the callback name and budget.
pub(super) async fn with_timeout<T, F>(
	callback_name: &str,
	duration: Duration,
	future: F,
) -> Result<T>
where
	F: Future<Output = Result<T>>,
{
	match crate::time::timeout(duration, future).await {
		Ok(result) => result,
		Err(_) => Err(CallbackTimedOut {
			callback_name: callback_name.to_owned(),
			duration_ms: u64::try_from(duration.as_millis()).unwrap_or(u64::MAX),
		}
		.build()),
	}
}

/// Bounds an action, raw request or queue send by `duration`, failing with the
/// public `actor.action_timed_out` error.
pub(super) async fn with_action_timeout<T, F>(duration: Duration, future: F) -> Result<T>
where
	F: Future<Output = Result<T>>,
{
	match crate::time::timeout(duration, future).await {
		Ok(result) => result,
		Err(_) => Err(ActionTimedOut.build()),
	}
}

/// Cancels its token when dropped, so a dispatch that finishes, times out or
/// panics always releases the host work it started.
pub(super) struct DispatchCancelGuard {
	token: CancellationToken,
}

impl DispatchCancelGuard {
	pub(super) fn new() -> Self {
		Self {
			token: CancellationToken::new(),
		}
	}

	pub(super) fn token(&self) -> CancellationToken {
		self.token.clone()
	}
}

impl Drop for DispatchCancelGuard {
	fn drop(&mut self) {
		self.token.cancel();
	}
}

/// Runs `work` with a fresh dispatch cancellation token that is cancelled once
/// the work settles, whichever way it settles.
pub(super) async fn with_dispatch_cancel_token<T, F, Fut>(work: F) -> Result<T>
where
	F: FnOnce(CancellationToken) -> Fut,
	Fut: Future<Output = Result<T>>,
{
	let guard = DispatchCancelGuard::new();
	work(guard.token()).await
}
