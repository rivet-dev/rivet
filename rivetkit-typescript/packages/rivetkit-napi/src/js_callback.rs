//! Calls from Tokio threads into JavaScript that survive their `napi_env` being torn down.
//!
//! A worker thread's env goes away while Tokio tasks still hold its callbacks and promises.
//! napi-rs's `ThreadsafeFunction` is unsafe there: its last drop releases the host's function
//! after its finalizer can no longer see the handle, and it leaks every call still queued.
//! Anything a worker thread can own goes through [`OwnedTsfn`] instead.

use std::ffi::c_void;
use std::marker::PhantomData;
use std::sync::Arc;
use std::{mem, ptr};

use napi::bindgen_prelude::FromNapiValue;
use napi::{Env, JsError, JsFunction, JsUnknown, NapiRaw, NapiValue, Status, check_status, sys};
use parking_lot::RwLock;
use tokio::sync::oneshot;

const ASYNC_RESOURCE_NAME: &str = "rivetkit";

/// A host threadsafe function that runs `on_js_thread` with each payload. Dropping it lets the
/// host free the function.
///
/// # Safety argument
///
/// The host may free the function any time after its finalizer returns, even while other
/// threads hold references. Node 22.20.0 and 24.5.0 always do (`EmptyQueueAndDelete`). Node
/// 24.23.0 (`MaybeDelete`) and Bun 1.4.5 (`free_orphaned`) wait for the last reference.
///
/// - **No use after free.** [`TsfnSlot`] holds the only copy of the pointer. Calls use it under
///   the read lock. The finalizer clears it under the write lock before it returns, and it owns
///   an `Arc` of the slot, so it always finds it.
/// - **One release.** The function has one reference. Drop and the finalizer both give it up by
///   taking the pointer out of the slot, so only the first one releases. A call answered with
///   `napi_closing` already took the reference; the release that follows finds a count of zero,
///   which all four hosts reject with `napi_invalid_arg`. Releasing inside the finalizer is safe
///   because the function is closing by then, so the host schedules nothing, and it frees the
///   function only after the finalizer returns.
/// - **No lost payload.** A refused call drops its payload here. Node hands queued payloads back
///   with a null env, and Bun runs them or hands them back the same way. Node 22.20.0 and 24.5.0
///   do that after the finalizer, so a null env must not touch `on_js_thread`.
/// - **No deadlock.** No host runs the finalizer or a payload inside a call or a release, or
///   holds its own lock while it runs the finalizer. Payloads are dropped outside our lock.
pub(crate) struct OwnedTsfn<T: Send + 'static> {
	slot: Arc<TsfnSlot>,
	_payload: PhantomData<fn(T)>,
}

/// The host's function, or null once our reference to it is gone.
struct TsfnSlot(RwLock<sys::napi_threadsafe_function>);

// SAFETY: N-API lets any thread call and release a threadsafe function.
unsafe impl Send for TsfnSlot {}
unsafe impl Sync for TsfnSlot {}

impl TsfnSlot {
	fn release(&self) {
		let mut tsfn = self.0.write();
		let raw = mem::replace(&mut *tsfn, ptr::null_mut());
		if !raw.is_null() {
			// The status only says whether a closing call already took the reference.
			unsafe {
				sys::napi_release_threadsafe_function(
					raw,
					sys::ThreadsafeFunctionReleaseMode::release,
				)
			};
		}
	}
}

impl<T: Send + 'static> OwnedTsfn<T> {
	/// `on_js_thread` gets `function` as its second argument, or null without one.
	pub(crate) fn new<F>(
		env: Env,
		function: Option<&JsFunction>,
		on_js_thread: F,
	) -> napi::Result<Self>
	where
		F: Fn(&Env, sys::napi_value, T) + 'static,
	{
		let name = env.create_string(ASYNC_RESOURCE_NAME)?;
		let slot = Arc::new(TsfnSlot(RwLock::new(ptr::null_mut())));
		let finalizer_slot = Arc::into_raw(Arc::clone(&slot));
		let context = Box::into_raw(Box::new(on_js_thread));
		let mut tsfn = ptr::null_mut();
		let status = unsafe {
			sys::napi_create_threadsafe_function(
				env.raw(),
				function.map_or(ptr::null_mut(), |function| function.raw()),
				ptr::null_mut(),
				name.raw(),
				0,
				1,
				finalizer_slot.cast_mut().cast(),
				Some(finalize::<F>),
				context.cast(),
				Some(run_on_js_thread::<T, F>),
				&mut tsfn,
			)
		};
		if status != sys::Status::napi_ok {
			// The finalizer only runs for a function that was created.
			drop(unsafe { Arc::from_raw(finalizer_slot) });
			drop(unsafe { Box::from_raw(context) });
		}
		check_status!(status, "Failed to create threadsafe function")?;
		*slot.0.write() = tsfn;

		Ok(Self {
			slot,
			_payload: PhantomData,
		})
	}

	/// Queues `payload` for the JavaScript thread, or drops it when the env is gone.
	pub(crate) fn call(&self, payload: T) -> Status {
		let data = Box::into_raw(Box::new(payload));
		let status = {
			let tsfn = self.slot.0.read();
			if tsfn.is_null() {
				sys::Status::napi_closing
			} else {
				unsafe {
					sys::napi_call_threadsafe_function(
						*tsfn,
						data.cast(),
						sys::ThreadsafeFunctionCallMode::nonblocking,
					)
				}
			}
		};
		if status != sys::Status::napi_ok {
			drop(unsafe { Box::from_raw(data) });
		}
		Status::from(status)
	}

	/// Stops the function from keeping its thread's event loop alive. JavaScript thread only.
	pub(crate) fn unref(&self, env: &Env) -> napi::Result<()> {
		let tsfn = self.slot.0.read();
		if tsfn.is_null() {
			return Ok(());
		}
		check_status!(unsafe { sys::napi_unref_threadsafe_function(env.raw(), *tsfn) })
	}
}

impl<T: Send + 'static> Drop for OwnedTsfn<T> {
	fn drop(&mut self) {
		self.slot.release();
	}
}

unsafe extern "C" fn run_on_js_thread<T, F: Fn(&Env, sys::napi_value, T)>(
	env: sys::napi_env,
	function: sys::napi_value,
	context: *mut c_void,
	data: *mut c_void,
) {
	let payload = *unsafe { Box::<T>::from_raw(data.cast()) };
	// A dying env returns its queue this way. `context` may already be freed.
	if env.is_null() {
		return;
	}
	let on_js_thread = unsafe { &*context.cast::<F>() };
	on_js_thread(&unsafe { Env::from_raw(env) }, function, payload);
}

unsafe extern "C" fn finalize<F>(_env: sys::napi_env, slot: *mut c_void, context: *mut c_void) {
	let slot = unsafe { Arc::from_raw(slot.cast_const().cast::<TsfnSlot>()) };
	slot.release();
	drop(unsafe { Box::<F>::from_raw(context.cast()) });
}

/// What a call fails with when its actor generation stopped before JavaScript got to it.
pub(crate) fn skip_call() -> napi::Error {
	napi::Error::new(Status::Cancelled, "its actor stopped before the call ran")
}

type OnReturn = Box<dyn FnOnce(&Env, napi::Result<JsUnknown>) + Send>;

struct Invocation<T> {
	payload: T,
	on_return: Option<OnReturn>,
}

/// A JavaScript function any thread can call. Clones share one [`OwnedTsfn`].
pub(crate) struct JsCallback<T: Send + 'static>(Arc<OwnedTsfn<Invocation<T>>>);

impl<T: Send + 'static> Clone for JsCallback<T> {
	fn clone(&self) -> Self {
		Self(Arc::clone(&self.0))
	}
}

impl<T: Send + 'static> JsCallback<T> {
	/// `build_args` turns a payload into the function's arguments on the JavaScript thread. It
	/// returns [`skip_call`] to leave the function uncalled.
	pub(crate) fn new<A>(env: Env, function: &JsFunction, build_args: A) -> napi::Result<Self>
	where
		A: Fn(&Env, T) -> napi::Result<Vec<JsUnknown>> + 'static,
	{
		let invoke = move |env: &Env, function: sys::napi_value, call: Invocation<T>| {
			let function = unsafe { JsFunction::from_raw_unchecked(env.raw(), function) };
			let result = build_args(env, call.payload).and_then(|args| function.call(None, &args));
			match (call.on_return, result) {
				(Some(on_return), result) => on_return(env, result),
				(None, Ok(_)) => {}
				(None, Err(error)) if error.status == Status::Cancelled => {}
				(None, Err(error)) => {
					unsafe {
						let error = JsError::from(error).into_value(env.raw());
						sys::napi_fatal_exception(env.raw(), error);
					};
				}
			}
		};
		Ok(Self(Arc::new(OwnedTsfn::new(env, Some(function), invoke)?)))
	}

	/// Stops the function from keeping its thread's event loop alive. JavaScript thread only.
	pub(crate) fn unref(&self, env: &Env) -> napi::Result<()> {
		self.0.unref(env)
	}

	/// Calls the function without waiting for it. What it throws is an uncaught exception.
	pub(crate) fn call(&self, payload: T) -> Status {
		self.0.call(Invocation {
			payload,
			on_return: None,
		})
	}

	/// Calls the function and returns its return value. A function that returns a Promise
	/// needs `D = Promise<_>`, which the caller then awaits.
	pub(crate) async fn call_async<D: FromNapiValue + Send + 'static>(
		&self,
		payload: T,
	) -> napi::Result<D> {
		let (sender, receiver) = oneshot::channel();
		let on_return: OnReturn = Box::new(move |env, result| {
			let value =
				result.and_then(|value| unsafe { D::from_napi_value(env.raw(), value.raw()) });
			// A caller that timed out dropped the receiver.
			let _ = sender.send(value);
		});
		// A refused or drained call drops `sender`, so the receiver reports both.
		self.0.call(Invocation {
			payload,
			on_return: Some(on_return),
		});
		receiver.await.unwrap_or_else(|_| {
			Err(napi::Error::new(
				Status::Closing,
				"its JavaScript thread exited before the call ran",
			))
		})
	}
}
