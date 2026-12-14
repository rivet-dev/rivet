//! Promise-returning N-API methods that survive their `napi_env` being torn down.
//!
//! napi-rs settles `#[napi] async fn` promises through `JsDeferred`, which is unsafe when a
//! worker thread exits with work in flight. Its threadsafe function has no finalizer, so a
//! Tokio task keeps calling it after the env freed it. It asserts that the call succeeded, so
//! `napi_closing` panics. Its callback resolves the deferred even when the env is NULL, which
//! is how the env drains queued calls on teardown, so that call segfaults. `#[napi] async fn`
//! methods on `&self` also move a `'static` borrow of the JS-owned object into the future, so
//! the env's finalizers free the object while the task still reads it.
//!
//! `spawn_promise` takes a future that owns everything it touches, and settles the promise
//! through an [`OwnedTsfn`].

use std::future::Future;
use std::ptr;

use napi::bindgen_prelude::ToNapiValue;
use napi::{Env, JsError, JsObject, NapiValue, Status, check_status, sys};

use crate::js_callback::OwnedTsfn;

/// Starts `future` on the napi Tokio runtime and returns a Promise that settles with its
/// output.
///
/// Callers must clone every handle the future needs before calling this, because the future
/// can outlive the JS object that created it. Errors returned by `future` reject the Promise;
/// only a failure to create the Promise itself throws synchronously.
pub(crate) fn spawn_promise<T, F>(env: Env, future: F) -> napi::Result<JsObject>
where
	T: ToNapiValue + Send + 'static,
	F: Future<Output = napi::Result<T>> + Send + 'static,
{
	let mut deferred = ptr::null_mut();
	let mut promise = ptr::null_mut();
	check_status!(
		unsafe { sys::napi_create_promise(env.raw(), &mut deferred, &mut promise) },
		"Failed to create Promise"
	)?;

	let settle = OwnedTsfn::new(env, None, move |env, _, result: napi::Result<T>| {
		let env = env.raw();
		// A failed resolve or reject means the env is closing, so nobody can observe the Promise.
		match result.and_then(|value| unsafe { T::to_napi_value(env, value) }) {
			Ok(value) => unsafe { sys::napi_resolve_deferred(env, deferred, value) },
			Err(error) => unsafe {
				sys::napi_reject_deferred(env, deferred, JsError::from(error).into_value(env))
			},
		};
	})?;

	// The settler lives outside the future so a task dropped before its first poll still
	// settles the Promise and lets the env exit.
	let settler = PromiseSettler {
		settle,
		result: None,
	};
	napi::bindgen_prelude::spawn(async move {
		let mut settler = settler;
		settler.result = Some(future.await);
	});

	Ok(unsafe { JsObject::from_raw_unchecked(env.raw(), promise) })
}

/// Settles the Promise with `result` on drop, so also when the future panics or is dropped.
struct PromiseSettler<T: Send + 'static> {
	settle: OwnedTsfn<napi::Result<T>>,
	/// `None` until the future finished.
	result: Option<napi::Result<T>>,
}

impl<T: Send + 'static> Drop for PromiseSettler<T> {
	fn drop(&mut self) {
		let result = self.result.take().unwrap_or_else(|| {
			Err(napi::Error::new(
				Status::GenericFailure,
				"Async function panicked or was cancelled before it settled",
			))
		});
		self.settle.call(result);
	}
}
