//! Cancel token handles. Core hands the host a token with every action,
//! request and queue send; the host polls it or watches it so a timed out
//! or abandoned dispatch stops its work.

use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use crate::cq::CompletionQueue;
use crate::handles::HandleKind;
use crate::payloads::OpResult;
use crate::registry::submit;
use crate::runtime::{enter, rk_runtime};
use crate::types::{FfiError, rk_error, rk_status};

pub(crate) struct FfiCancelToken {
	pub(crate) token: CancellationToken,
	pub(crate) cq: Arc<CompletionQueue>,
}

pub(crate) fn get_token(runtime: &rk_runtime, token: u64) -> Result<Arc<FfiCancelToken>, FfiError> {
	runtime
		.slab
		.get::<FfiCancelToken>(token, HandleKind::CancelToken)
}

/// Creates a token the host owns, for cancelling queue waits and other
/// operations that accept one. Watches on it complete on `cq`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_cancel_token_new(
	runtime: *mut rk_runtime,
	cq: u64,
	out: *mut u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		if out.is_null() {
			return Err(FfiError::invalid_arg("out is null"));
		}
		let cq = runtime
			.slab
			.get::<CompletionQueue>(cq, HandleKind::CompletionQueue)?;
		let handle = runtime.slab.insert(
			HandleKind::CancelToken,
			Arc::new(FfiCancelToken {
				token: CancellationToken::new(),
				cq,
			}),
		);
		// SAFETY: writable slot supplied by the caller.
		unsafe { *out = handle };
		Ok(())
	})
}

/// Cancels the token. Idempotent.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_cancel_token_cancel(
	runtime: *mut rk_runtime,
	token: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		get_token(runtime, token)?.token.cancel();
		Ok(())
	})
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_cancel_token_is_cancelled(
	runtime: *mut rk_runtime,
	token: u64,
	out: *mut bool,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		if out.is_null() {
			return Err(FfiError::invalid_arg("out is null"));
		}
		let token = get_token(runtime, token)?;
		// SAFETY: writable slot supplied by the caller.
		unsafe { *out = token.token.is_cancelled() };
		Ok(())
	})
}

/// Completes with a unit result once the token is cancelled. The completion
/// never arrives if the token is released first and never cancelled.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_cancel_token_watch(
	runtime: *mut rk_runtime,
	token: u64,
	user_data: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let token = get_token(runtime, token)?;
		let watched = token.token.clone();
		submit(runtime, Arc::clone(&token.cq), user_data, async move {
			watched.cancelled().await;
			Ok(OpResult::Unit)
		});
		Ok(())
	})
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_cancel_token_release(
	runtime: *mut rk_runtime,
	token: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		runtime
			.slab
			.remove::<FfiCancelToken>(token, HandleKind::CancelToken)?;
		Ok(())
	})
}
