//! The root object every entry point hangs off: the Tokio runtime core runs
//! on, the handle slab, the poison flag, and the panic-catching entry guard.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once, OnceLock};

use serde_json::{Map as JsonMap, Value as JsonValue};
use tokio::sync::mpsc;

use crate::cq::CompletionQueue;
use crate::handles::{HandleKind, Slab};
use crate::payloads::OpResult;
use crate::registry::submit;
use crate::types::{FfiError, rk_error, rk_status, rk_str, write_error};

/// Bound on log records waiting for `rk_log_recv`. Newer records are
/// dropped and counted once it is full, so a host that stops pulling never
/// blocks core.
pub(crate) const LOG_QUEUE_CAPACITY: usize = 4096;

// The prometheus registration macros build their label maps as HashMap.
#[allow(clippy::disallowed_types, reason = "macro-internal label maps")]
mod metrics {
	lazy_static::lazy_static! {
		pub(super) static ref LOG_SHED_TOTAL: prometheus::IntCounter = prometheus::register_int_counter_with_registry!(
			"rivetkit_ffi_log_shed_total",
			"Log records dropped because the host had not pulled them with rk_log_recv.",
			*rivet_metrics::REGISTRY,
		)
		.unwrap();
	}
}

use self::metrics::LOG_SHED_TOTAL;

/// The runtime a host creates once per process (or once per isolated
/// embedding). Opaque; all other handles are slab indices inside it.
#[allow(non_camel_case_types)]
pub struct rk_runtime {
	tokio: tokio::runtime::Runtime,
	pub(crate) slab: Arc<Slab>,
	poisoned: AtomicBool,
	pub(crate) cqs: parking_lot::Mutex<Vec<std::sync::Weak<crate::cq::CompletionQueue>>>,
}

impl rk_runtime {
	pub(crate) fn handle(&self) -> tokio::runtime::Handle {
		self.tokio.handle().clone()
	}

	pub(crate) fn is_poisoned(&self) -> bool {
		self.poisoned.load(Ordering::Acquire)
	}

	/// Marks the runtime unusable after a caught panic and closes every
	/// queue so blocked pumps wake with `RK_STATUS_CLOSED`.
	fn poison(&self) {
		self.poisoned.store(true, Ordering::Release);
		for cq in self.cqs.lock().iter() {
			if let Some(cq) = cq.upgrade() {
				cq.close();
			}
		}
	}
}

/// Runs an entry point body inside the runtime with a panic guard, mapping
/// its outcome onto `rk_status` and the optional structured error.
pub(crate) fn enter<F>(
	runtime: *mut rk_runtime,
	out_error: *mut *mut rk_error,
	body: F,
) -> rk_status
where
	F: FnOnce(&rk_runtime) -> Result<(), FfiError>,
{
	// SAFETY: the caller owns the runtime pointer returned by `rk_runtime_new`
	// and has not freed it.
	let Some(runtime) = (unsafe { runtime.as_ref() }) else {
		return rk_status::RK_STATUS_INVALID_ARG;
	};
	if runtime.is_poisoned() {
		return rk_status::RK_STATUS_POISONED;
	}
	let outcome = catch_unwind(AssertUnwindSafe(|| {
		let _guard = runtime.tokio.enter();
		body(runtime)
	}));
	match outcome {
		Ok(Ok(())) => rk_status::RK_STATUS_OK,
		Ok(Err(error)) => {
			if let Some(source) = error.error {
				// SAFETY: forwarded from the entry point's caller.
				unsafe { write_error(out_error, rk_error::from_anyhow(&source)) };
			}
			error.status
		}
		Err(payload) => {
			runtime.poison();
			let message = payload
				.downcast_ref::<&str>()
				.map(|message| (*message).to_owned())
				.or_else(|| payload.downcast_ref::<String>().cloned())
				.unwrap_or_else(|| "panic".to_owned());
			tracing::error!(%message, "ffi entry point panicked; runtime poisoned");
			// SAFETY: forwarded from the entry point's caller.
			unsafe { write_error(out_error, rk_error::new("ffi", "panic", &message, "")) };
			rk_status::RK_STATUS_PANIC
		}
	}
}

/// Creates the runtime. `worker_threads` and `max_blocking_threads` of zero
/// take Tokio's defaults. Writes the runtime to `out`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_runtime_new(
	worker_threads: usize,
	max_blocking_threads: usize,
	out: *mut *mut rk_runtime,
	out_error: *mut *mut rk_error,
) -> rk_status {
	if out.is_null() {
		return rk_status::RK_STATUS_INVALID_ARG;
	}
	let outcome = catch_unwind(|| {
		#[allow(
			clippy::disallowed_methods,
			reason = "host process bootstrap owns the runtime; rivetkit crates sit outside the rivet-env boundary"
		)]
		let mut builder = tokio::runtime::Builder::new_multi_thread();
		builder.enable_all();
		if worker_threads > 0 {
			builder.worker_threads(worker_threads);
		}
		if max_blocking_threads > 0 {
			builder.max_blocking_threads(max_blocking_threads);
		}
		builder.thread_name("rivetkit-ffi");
		builder.build()
	});
	match outcome {
		Ok(Ok(tokio)) => {
			let runtime = Box::new(rk_runtime {
				tokio,
				slab: Arc::new(Slab::new()),
				poisoned: AtomicBool::new(false),
				cqs: parking_lot::Mutex::new(Vec::new()),
			});
			// SAFETY: `out` is a writable slot supplied by the caller.
			unsafe { *out = Box::into_raw(runtime) };
			rk_status::RK_STATUS_OK
		}
		Ok(Err(error)) => {
			// SAFETY: forwarded from the caller.
			unsafe { write_error(out_error, rk_error::from_anyhow(&anyhow::Error::new(error))) };
			rk_status::RK_STATUS_ERROR
		}
		Err(_) => rk_status::RK_STATUS_PANIC,
	}
}

/// Frees the runtime. Fails with `RK_STATUS_INVALID_STATE` while any handle
/// is still live, so a leak is reported instead of becoming a dangling slab.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_runtime_free(runtime: *mut rk_runtime) -> rk_status {
	if runtime.is_null() {
		return rk_status::RK_STATUS_INVALID_ARG;
	}
	// SAFETY: the caller owns the pointer from `rk_runtime_new`.
	let live = unsafe { (*runtime).slab.live_total() };
	if live > 0 {
		tracing::warn!(live, "rk_runtime_free refused: handles are still live");
		return rk_status::RK_STATUS_INVALID_STATE;
	}
	// SAFETY: ownership transfers back and the pointer is freed exactly once.
	let runtime = unsafe { Box::from_raw(runtime) };
	runtime.tokio.shutdown_background();
	rk_status::RK_STATUS_OK
}

/// Number of live handles of every kind, for leak checks.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_runtime_live_handles(runtime: *const rk_runtime) -> usize {
	// SAFETY: the caller owns the pointer from `rk_runtime_new`.
	match unsafe { runtime.as_ref() } {
		Some(runtime) => runtime.slab.live_total(),
		None => 0,
	}
}

#[repr(C)]
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum rk_tracing_format {
	RK_TRACING_FORMAT_TEXT = 0,
	RK_TRACING_FORMAT_JSON = 1,
	/// Records are queued for the host to pull with `rk_log_recv` instead of
	/// being written to stderr, so the host's own logger can carry them.
	RK_TRACING_FORMAT_HOST = 2,
}

static TRACING_INIT: Once = Once::new();

/// The host log queue installed by `RK_TRACING_FORMAT_HOST`.
struct LogQueue {
	rx: tokio::sync::Mutex<mpsc::Receiver<String>>,
}

static LOG_QUEUE: OnceLock<LogQueue> = OnceLock::new();

/// A `tracing` layer that turns each event into one JSON record on the host
/// log queue: `{"level", "target", "message", "fields": {...}}`.
struct HostLogLayer {
	tx: mpsc::Sender<String>,
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for HostLogLayer {
	fn on_event(
		&self,
		event: &tracing::Event<'_>,
		_ctx: tracing_subscriber::layer::Context<'_, S>,
	) {
		let mut visitor = JsonVisitor {
			fields: JsonMap::new(),
			message: None,
		};
		event.record(&mut visitor);
		let metadata = event.metadata();
		let record = serde_json::json!({
			"level": metadata.level().as_str(),
			"target": metadata.target(),
			"message": visitor.message.unwrap_or_default(),
			"fields": JsonValue::Object(visitor.fields),
		});
		if self.tx.try_send(record.to_string()).is_err() {
			LOG_SHED_TOTAL.inc();
		}
	}
}

struct JsonVisitor {
	fields: JsonMap<String, JsonValue>,
	message: Option<String>,
}

impl JsonVisitor {
	fn set(&mut self, field: &tracing::field::Field, value: JsonValue) {
		if field.name() == "message" {
			self.message = Some(match value {
				JsonValue::String(text) => text,
				other => other.to_string(),
			});
		} else {
			self.fields.insert(field.name().to_owned(), value);
		}
	}
}

impl tracing::field::Visit for JsonVisitor {
	fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
		self.set(field, JsonValue::String(format!("{value:?}")));
	}

	fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
		self.set(field, JsonValue::String(value.to_owned()));
	}

	fn record_i64(&mut self, field: &tracing::field::Field, value: i64) {
		self.set(field, JsonValue::from(value));
	}

	fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
		self.set(field, JsonValue::from(value));
	}

	fn record_f64(&mut self, field: &tracing::field::Field, value: f64) {
		self.set(field, JsonValue::from(value));
	}

	fn record_bool(&mut self, field: &tracing::field::Field, value: bool) {
		self.set(field, JsonValue::from(value));
	}

	fn record_error(
		&mut self,
		field: &tracing::field::Field,
		value: &(dyn std::error::Error + 'static),
	) {
		self.set(field, JsonValue::String(value.to_string()));
	}
}

/// Installs the process-wide tracing subscriber writing to stderr. `filter`
/// uses `RUST_LOG` directive syntax; empty means `info`. Idempotent: only the
/// first call installs anything.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_tracing_init(filter: rk_str, format: rk_tracing_format) -> rk_status {
	// SAFETY: the caller promises the view is readable for the call.
	let filter = match unsafe { filter.to_string() } {
		Ok(filter) => filter,
		Err(error) => return error.status,
	};
	TRACING_INIT.call_once(|| {
		use tracing_subscriber::layer::SubscriberExt;
		use tracing_subscriber::util::SubscriberInitExt;

		let directives = if filter.is_empty() {
			"info".to_owned()
		} else {
			filter
		};
		let env_filter = tracing_subscriber::EnvFilter::try_new(&directives)
			.unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
		match format {
			rk_tracing_format::RK_TRACING_FORMAT_TEXT => {
				let layer = tracing_subscriber::fmt::layer().with_writer(std::io::stderr);
				let _ = tracing_subscriber::registry()
					.with(env_filter)
					.with(layer)
					.try_init();
			}
			rk_tracing_format::RK_TRACING_FORMAT_JSON => {
				let layer = tracing_subscriber::fmt::layer()
					.json()
					.with_writer(std::io::stderr);
				let _ = tracing_subscriber::registry()
					.with(env_filter)
					.with(layer)
					.try_init();
			}
			rk_tracing_format::RK_TRACING_FORMAT_HOST => {
				let (tx, rx) = mpsc::channel(LOG_QUEUE_CAPACITY);
				let _ = LOG_QUEUE.set(LogQueue {
					rx: tokio::sync::Mutex::new(rx),
				});
				let _ = tracing_subscriber::registry()
					.with(env_filter)
					.with(HostLogLayer { tx })
					.try_init();
			}
		}
	});
	rk_status::RK_STATUS_OK
}

/// Pulls the next log record queued by `RK_TRACING_FORMAT_HOST`; completes
/// on `cq` with `RK_OP_JSON` holding `{"level", "target", "message",
/// "fields"}`. Fails with `RK_STATUS_INVALID_STATE` unless tracing was
/// initialised in host mode. Only one pull may be in flight at a time.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_log_recv(
	runtime: *mut rk_runtime,
	cq: u64,
	user_data: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let queue = LOG_QUEUE.get().ok_or_else(|| {
			FfiError::invalid_state("rk_tracing_init was not called with RK_TRACING_FORMAT_HOST")
		})?;
		let cq = runtime
			.slab
			.get::<CompletionQueue>(cq, HandleKind::CompletionQueue)?;
		submit(runtime, cq, user_data, async move {
			let mut rx = queue.rx.lock().await;
			match rx.recv().await {
				Some(record) => Ok(OpResult::Json(record)),
				None => Ok(OpResult::Unit),
			}
		});
		Ok(())
	})
}
