use std::future::Future;
use std::time::Duration;

#[derive(Debug)]
pub(crate) struct TaskError {
	cancelled: bool,
	message: Option<String>,
}

impl TaskError {
	pub(crate) fn cancelled() -> Self {
		Self {
			cancelled: true,
			message: None,
		}
	}

	pub(crate) fn is_cancelled(&self) -> bool {
		self.cancelled
	}
}

impl std::fmt::Display for TaskError {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		if let Some(message) = &self.message {
			f.write_str(message)
		} else if self.cancelled {
			f.write_str("task was cancelled")
		} else {
			f.write_str("task failed")
		}
	}
}

impl std::error::Error for TaskError {}

#[cfg(not(target_arch = "wasm32"))]
mod imp {
	use super::*;
	use std::pin::Pin;
	use std::task::{Context, Poll};
	use tokio::task::{AbortHandle, JoinHandle};

	#[derive(Debug, Clone)]
	pub(crate) struct TaskAbortHandle(AbortHandle);

	impl TaskAbortHandle {
		pub(crate) fn abort(&self) {
			self.0.abort();
		}
	}

	pub(crate) struct TaskHandle<T> {
		inner: JoinHandle<T>,
	}

	impl<T> TaskHandle<T> {
		pub(crate) fn abort_handle(&self) -> TaskAbortHandle {
			TaskAbortHandle(self.inner.abort_handle())
		}
	}

	impl<T> Future for TaskHandle<T> {
		type Output = Result<T, TaskError>;

		fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
			Pin::new(&mut self.inner).poll(cx).map_err(|err| {
				if err.is_cancelled() {
					TaskError::cancelled()
				} else {
					TaskError {
						cancelled: false,
						message: Some(err.to_string()),
					}
				}
			})
		}
	}

	pub(crate) fn spawn<F>(future: F) -> TaskHandle<F::Output>
	where
		F: Future + Send + 'static,
		F::Output: Send + 'static,
	{
		TaskHandle {
			inner: tokio::spawn(future),
		}
	}

	pub(crate) fn spawn_detached<F>(future: F)
	where
		F: Future + Send + 'static,
		F::Output: Send + 'static,
	{
		drop(tokio::spawn(future));
	}

	pub(crate) async fn sleep(duration: Duration) {
		tokio::time::sleep(duration).await;
	}
}

#[cfg(target_arch = "wasm32")]
mod imp {
	use super::*;
	use futures_util::future::{AbortHandle, Abortable, Aborted};
	use std::pin::Pin;
	use std::task::{Context, Poll};
	use tokio::sync::oneshot;
	use wasm_bindgen::JsCast as _;

	#[derive(Debug, Clone)]
	pub(crate) struct TaskAbortHandle(AbortHandle);

	impl TaskAbortHandle {
		pub(crate) fn abort(&self) {
			self.0.abort();
		}
	}

	pub(crate) struct TaskHandle<T> {
		rx: oneshot::Receiver<Result<T, TaskError>>,
		abort: AbortHandle,
	}

	impl<T> TaskHandle<T> {
		pub(crate) fn abort_handle(&self) -> TaskAbortHandle {
			TaskAbortHandle(self.abort.clone())
		}
	}

	impl<T> Future for TaskHandle<T> {
		type Output = Result<T, TaskError>;

		fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
			match Pin::new(&mut self.rx).poll(cx) {
				Poll::Ready(Ok(result)) => Poll::Ready(result),
				Poll::Ready(Err(_)) => Poll::Ready(Err(TaskError::cancelled())),
				Poll::Pending => Poll::Pending,
			}
		}
	}

	pub(crate) fn spawn<F>(future: F) -> TaskHandle<F::Output>
	where
		F: Future + 'static,
		F::Output: 'static,
	{
		let (abort_handle, abort_registration) = AbortHandle::new_pair();
		let (tx, rx) = oneshot::channel();
		let abortable = Abortable::new(future, abort_registration);
		wasm_bindgen_futures::spawn_local(async move {
			let result = match abortable.await {
				Ok(output) => Ok(output),
				Err(Aborted) => Err(TaskError::cancelled()),
			};
			let _ = tx.send(result);
		});
		TaskHandle {
			rx,
			abort: abort_handle,
		}
	}

	pub(crate) fn spawn_detached<F>(future: F)
	where
		F: Future<Output = ()> + 'static,
	{
		wasm_bindgen_futures::spawn_local(future);
	}

	pub(crate) async fn sleep(duration: Duration) {
		let delay_ms = duration.as_millis().min(u32::MAX as u128) as f64;
		let promise = js_sys::Promise::new(&mut |resolve, _reject| {
			let global = js_sys::global();
			let set_timeout =
				js_sys::Reflect::get(&global, &wasm_bindgen::JsValue::from_str("setTimeout"))
					.ok()
					.and_then(|value| value.dyn_into::<js_sys::Function>().ok());
			if let Some(set_timeout) = set_timeout {
				let _ = set_timeout.call2(
					&global,
					&resolve,
					&wasm_bindgen::JsValue::from_f64(delay_ms),
				);
			} else {
				let _ = resolve.call0(&wasm_bindgen::JsValue::UNDEFINED);
			}
		});
		let _ = wasm_bindgen_futures::JsFuture::from(promise).await;
	}
}

pub(crate) use imp::{sleep, spawn, spawn_detached, TaskAbortHandle, TaskHandle};
