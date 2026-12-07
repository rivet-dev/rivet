use std::collections::HashSet;
use std::future::Future;
use std::io::Cursor;
use std::sync::{
	Arc,
	atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use anyhow::{Context, Result};
#[cfg(feature = "sqlite-local")]
use parking_lot::Mutex;
use rivet_envoy_client::protocol;
use rivet_envoy_client::{
	handle::EnvoyHandle,
	utils::{RemoteSqliteConnectionSessionLostError, RemoteSqliteIndeterminateResultError},
};
use rivet_error::{ActorSpecifier, RivetError};
use serde::Serialize;
use serde_json::{Map as JsonMap, Value as JsonValue};
pub use sqlite_types::{BindParam, ColumnValue, ExecResult, ExecuteResult, QueryResult};
use sqlite_types::{is_head_fence_mismatch, is_transaction_too_large};
#[cfg(feature = "sqlite-local")]
use tokio::sync::Mutex as AsyncMutex;
use tokio::sync::watch;
#[cfg(feature = "sqlite-local")]
use tokio::task::JoinHandle;
use tracing::Instrument as _;

use crate::telemetry::SqliteOperation;
use deferred_bootstrap::DeferredBootstrap;

mod deferred_bootstrap;
#[cfg(feature = "sqlite-local")]
mod envoy_sqlite_transport;
#[cfg(feature = "sqlite-local")]
pub(crate) mod pool_metrics;
#[cfg(feature = "sqlite-local")]
pub(crate) mod profiling;
mod sync;
mod tx;
#[cfg(any(test, all(target_arch = "wasm32", feature = "wasm-runtime")))]
mod wasm_progress;

pub(crate) use tx::HostThreadLease;
pub use tx::{
	DEFAULT_TRANSACTION_TIMEOUT, ManualTransactionOpenError, SqliteTransaction,
	TRANSACTION_COORDINATOR_QUEUE_CAPACITY, TransactionConnectionLostError,
	TransactionCoordinatorClosedError, TransactionExpiredError, TransactionInvalidArgumentError,
	TransactionQueueFullError, TransactionTerminalError, TransactionUnknownError,
};
use tx::{TransactionCoordinator, run_detached_transaction_task};

#[cfg(feature = "sqlite-local")]
use crate::error::ActorLifecycle;
use crate::error::SqliteRuntimeError;
#[cfg(all(not(target_arch = "wasm32"), feature = "sqlite-local"))]
use crate::runtime::RuntimeSpawner;

#[cfg(feature = "sqlite-local")]
use envoy_sqlite_transport::EnvoySqliteTransport;
#[cfg(feature = "sqlite-local")]
use sqlite_embedded::{
	database::{
		NativeDatabaseHandle, open_database_from_transport_on_pool,
		open_new_database_from_transport_on_pool,
	},
	query::SqliteStatementError,
	vfs::{CommitMode, CorkClose, DatabaseFailure, SqliteVfsMetrics, SqliteVfsMetricsSnapshot},
	worker::{
		SQLITE_WORKER_QUEUE_CAPACITY, SqlitePool, SqliteWorkerBusyError,
		SqliteWorkerCloseTimeoutError, SqliteWorkerClosingError, SqliteWorkerDeadError,
		SqliteWorkerFatalError, SqliteWorkerOverloadedError, SqliteWorkerResult,
	},
};

#[cfg(not(feature = "sqlite-local"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SqliteVfsMetricsSnapshot {
	pub request_build_ns: u64,
	pub serialize_ns: u64,
	pub transport_ns: u64,
	pub state_update_ns: u64,
	pub total_ns: u64,
	pub commit_count: u64,
}

/// Profiling name for the transaction that runs an `execute_batch` call on the local backend.
const EXECUTE_BATCH_TRANSACTION_NAME: &str = "rivetkit-execute-batch";

#[derive(Clone)]
pub struct SqliteRuntimeConfig {
	pub handle: EnvoyHandle,
	pub actor_id: String,
	pub generation: Option<u64>,
}

#[derive(Clone, Debug)]
pub struct SqliteBatchStatement {
	pub sql: String,
	pub params: Option<Vec<BindParam>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SqliteBackend {
	LocalNative,
	RemoteEnvoy,
}

/// How [`SqliteDb::close_backend`] closes a `LocalNative` worker. A remote database has no
/// worker, so it ignores this.
#[derive(Clone, Copy, Debug)]
enum NativeClose {
	/// Waits up to the worker's close timeout. A running command finishes first.
	Bounded,
	/// Waits until the worker relinquished SQLite. A running command finishes first.
	Strict,
	/// Like `Strict`, but first interrupts the running command, for a teardown that has no use
	/// for its outcome, such as a failed start's.
	StrictInterrupting,
}

#[cfg(feature = "sqlite-local")]
struct ProfiledBackendResult<T> {
	result: Result<T>,
	profile: Option<sqlite_embedded::vfs::SqliteOperationProfile>,
}

impl SqliteDb {
	#[cfg(feature = "sqlite-local")]
	async fn exec_backend_profiled(&self, sql: String) -> ProfiledBackendResult<QueryResult> {
		match self.backend {
			SqliteBackend::LocalNative => match self.local_exec_profiled(sql).await {
				Ok(result) => ProfiledBackendResult {
					result: result.result,
					profile: Some(result.profile),
				},
				Err(error) => ProfiledBackendResult {
					result: Err(error),
					profile: None,
				},
			},
			SqliteBackend::RemoteEnvoy => ProfiledBackendResult {
				result: self.remote_exec(sql).await,
				profile: None,
			},
		}
	}

	#[cfg(feature = "sqlite-local")]
	async fn execute_backend_profiled(
		&self,
		sql: String,
		params: Option<Vec<BindParam>>,
	) -> ProfiledBackendResult<ExecuteResult> {
		match self.backend {
			SqliteBackend::LocalNative => match self.local_execute_profiled(sql, params).await {
				Ok(result) => ProfiledBackendResult {
					result: result.result,
					profile: Some(result.profile),
				},
				Err(error) => ProfiledBackendResult {
					result: Err(error),
					profile: None,
				},
			},
			SqliteBackend::RemoteEnvoy => ProfiledBackendResult {
				result: self.remote_execute(sql, params).await,
				profile: None,
			},
		}
	}

	async fn exec_backend(&self, sql: String) -> Result<QueryResult> {
		match self.backend {
			SqliteBackend::LocalNative => self.local_exec(sql).await,
			SqliteBackend::RemoteEnvoy => self.remote_exec(sql).await,
		}
	}

	async fn exec_backend_in_session(
		&self,
		sql: String,
		expected_session: Option<u64>,
	) -> Result<(QueryResult, Option<u64>)> {
		match self.backend {
			SqliteBackend::LocalNative => self.local_exec(sql).await.map(|result| (result, None)),
			SqliteBackend::RemoteEnvoy => self
				.remote_exec_with_session(sql, expected_session)
				.await
				.map(|(result, session)| (result, Some(session))),
		}
	}

	async fn query_backend(
		&self,
		sql: String,
		params: Option<Vec<BindParam>>,
	) -> Result<QueryResult> {
		match self.backend {
			SqliteBackend::LocalNative => self
				.local_execute(sql, params)
				.await
				.map(ExecuteResult::into_query_result),
			SqliteBackend::RemoteEnvoy => self
				.remote_execute(sql, params)
				.await
				.map(ExecuteResult::into_query_result),
		}
	}

	async fn run_backend(&self, sql: String, params: Option<Vec<BindParam>>) -> Result<ExecResult> {
		match self.backend {
			SqliteBackend::LocalNative => self
				.local_execute(sql, params)
				.await
				.map(ExecuteResult::into_exec_result),
			SqliteBackend::RemoteEnvoy => self
				.remote_execute(sql, params)
				.await
				.map(ExecuteResult::into_exec_result),
		}
	}

	async fn execute_backend(
		&self,
		sql: String,
		params: Option<Vec<BindParam>>,
	) -> Result<ExecuteResult> {
		match self.backend {
			SqliteBackend::LocalNative => self.local_execute(sql, params).await,
			SqliteBackend::RemoteEnvoy => self.remote_execute(sql, params).await,
		}
	}

	async fn execute_backend_in_session(
		&self,
		sql: String,
		params: Option<Vec<BindParam>>,
		expected_session: Option<u64>,
	) -> Result<(ExecuteResult, Option<u64>)> {
		match self.backend {
			SqliteBackend::LocalNative => self
				.local_execute(sql, params)
				.await
				.map(|result| (result, None)),
			SqliteBackend::RemoteEnvoy => self
				.remote_execute_with_session(sql, params, expected_session)
				.await
				.map(|(result, session)| (result, Some(session))),
		}
	}
}

#[derive(Clone)]
pub struct SqliteDb {
	handle: Option<EnvoyHandle>,
	actor_id: Option<String>,
	actor_key: Option<String>,
	generation: Option<u64>,
	backend: SqliteBackend,
	/// Mirrors the user's actor-config `db({...})` declaration. The envoy
	/// always sets up sqlite storage under the hood, so handle/actor_id are
	/// not a reliable signal for whether the user opted in; this flag is.
	enabled: bool,
	/// Opens the local database in deferred-commit mode. See
	/// `ActorConfig::sqlite_deferred_commits`.
	deferred_commits: bool,
	/// Set on handles used from a foreign runtime's host thread. See `sync.rs`.
	host_thread: bool,
	/// Set on handles that synchronous calls run on. They fail with `sqlite.writer_busy` instead
	/// of waiting for the writer gate or for another command, and their commits fail with
	/// `sqlite.storage_overloaded` instead of waiting for storage to catch up.
	sync_call: bool,
	invocation_telemetry: Option<crate::ActorInvocationTelemetry>,
	#[cfg(feature = "sqlite-local")]
	// Forced-sync: native SQLite handles are used inside spawn_blocking and
	// synchronous diagnostic accessors.
	db: Arc<Mutex<Option<NativeDatabaseHandle>>>,
	/// How the native database ended, kept after its handle is released so commit tickets
	/// taken before the close still answer. See `sync.rs`.
	#[cfg(feature = "sqlite-local")]
	closed_db: Arc<Mutex<Option<sync::ClosedDatabase>>>,
	#[cfg(feature = "sqlite-local")]
	open_lock: Arc<AsyncMutex<()>>,
	#[cfg(feature = "sqlite-local")]
	worker_failure_task: Arc<Mutex<Option<JoinHandle<()>>>>,
	worker_fatal_reported: Arc<AtomicBool>,
	transaction_coordinator: Arc<TransactionCoordinator>,
	deferred_bootstrap: Arc<DeferredBootstrap>,
	#[cfg(feature = "sqlite-local")]
	vfs_metrics: Option<Arc<dyn SqliteVfsMetrics>>,
	#[cfg(feature = "sqlite-local")]
	profiling: Arc<profiling::SqliteProfilingState>,
	/// The runtime's shared SQLite worker pool. Without one, each database runs on its own
	/// single-thread pool.
	#[cfg(feature = "sqlite-local")]
	worker_pool: Option<SqlitePool>,
}

impl Default for SqliteDb {
	fn default() -> Self {
		Self {
			handle: None,
			actor_id: None,
			actor_key: None,
			generation: None,
			backend: if cfg!(feature = "sqlite-local") {
				SqliteBackend::LocalNative
			} else {
				SqliteBackend::RemoteEnvoy
			},
			enabled: false,
			deferred_commits: false,
			host_thread: false,
			sync_call: false,
			invocation_telemetry: None,
			#[cfg(feature = "sqlite-local")]
			db: Default::default(),
			#[cfg(feature = "sqlite-local")]
			closed_db: Default::default(),
			#[cfg(feature = "sqlite-local")]
			open_lock: Default::default(),
			#[cfg(feature = "sqlite-local")]
			worker_failure_task: Default::default(),
			worker_fatal_reported: Default::default(),
			transaction_coordinator: Default::default(),
			deferred_bootstrap: Default::default(),
			#[cfg(feature = "sqlite-local")]
			vfs_metrics: None,
			#[cfg(feature = "sqlite-local")]
			profiling: Default::default(),
			#[cfg(feature = "sqlite-local")]
			worker_pool: None,
		}
	}
}

impl SqliteDb {
	pub fn new(handle: EnvoyHandle, actor_id: impl Into<String>, enabled: bool) -> Result<Self> {
		Self::new_with_remote_sqlite(handle, actor_id, None, None, enabled, false)
	}

	pub fn new_with_remote_sqlite(
		handle: EnvoyHandle,
		actor_id: impl Into<String>,
		actor_key: Option<String>,
		generation: Option<u64>,
		enabled: bool,
		remote_sqlite: bool,
	) -> Result<Self> {
		Ok(Self {
			handle: Some(handle),
			actor_id: Some(actor_id.into()),
			actor_key,
			generation,
			backend: select_sqlite_backend(remote_sqlite)?,
			enabled,
			deferred_commits: false,
			host_thread: false,
			sync_call: false,
			invocation_telemetry: None,
			#[cfg(feature = "sqlite-local")]
			db: Default::default(),
			#[cfg(feature = "sqlite-local")]
			closed_db: Default::default(),
			#[cfg(feature = "sqlite-local")]
			open_lock: Default::default(),
			#[cfg(feature = "sqlite-local")]
			worker_failure_task: Default::default(),
			worker_fatal_reported: Default::default(),
			transaction_coordinator: Default::default(),
			deferred_bootstrap: Default::default(),
			#[cfg(feature = "sqlite-local")]
			vfs_metrics: None,
			#[cfg(feature = "sqlite-local")]
			profiling: Default::default(),
			#[cfg(feature = "sqlite-local")]
			worker_pool: None,
		})
	}

	/// Opts the database into deferred commits. Only local native SQLite commits locally; a
	/// remote commit is already durable when it returns, so the opt-in changes nothing there.
	pub fn with_deferred_commits(mut self, enabled: bool) -> Self {
		self.deferred_commits = enabled;
		self
	}

	#[cfg(feature = "sqlite-local")]
	pub(crate) fn set_vfs_metrics(&mut self, metrics: Arc<dyn SqliteVfsMetrics>) {
		self.vfs_metrics = Some(metrics);
	}

	/// Runs this actor's database on the runtime's shared worker pool.
	#[cfg(feature = "sqlite-local")]
	pub(crate) fn set_worker_pool(&mut self, pool: SqlitePool) {
		self.worker_pool = Some(pool);
	}

	#[cfg(feature = "sqlite-local")]
	pub(crate) fn set_profiling_config(&mut self, config: crate::SqliteProfilingConfig) {
		self.profiling = Arc::new(profiling::SqliteProfilingState::new(config));
	}

	pub fn is_enabled(&self) -> bool {
		self.enabled
	}

	pub fn backend(&self) -> SqliteBackend {
		self.backend
	}

	#[doc(hidden)]
	pub fn with_invocation_telemetry(
		mut self,
		telemetry: Option<crate::ActorInvocationTelemetry>,
	) -> Self {
		self.invocation_telemetry = telemetry;
		self
	}

	/// Retain only Rust SQL work for inline progress on an opt-in synchronous
	/// WASM transport. Ordinary browser scheduling stays unchanged.
	#[cfg(all(target_arch = "wasm32", feature = "wasm-runtime"))]
	async fn coordinated_sql<T: 'static>(
		&self,
		future: impl Future<Output = Result<T>> + 'static,
	) -> Result<T> {
		if self.handle()?.supports_synchronous_sqlite() {
			let owner = Arc::as_ptr(&self.transaction_coordinator) as usize;
			if wasm_progress::is_synchronous(owner) {
				return tokio::task::unconstrained(future).await;
			}
			let result = wasm_progress::register(owner, future)?;
			let driver = result.attach_driver();
			let coordinator = Arc::clone(&self.transaction_coordinator);
			wasm_bindgen_futures::spawn_local(async move {
				driver.await;
				// Keep the pointer identity alive until registry membership retires.
				drop(coordinator);
			});
			return result.await;
		}
		future.await
	}

	/// Runs one SQLite operation inside a `rivet.sqlite.*` span when the
	/// current invocation is traced.
	pub(super) async fn traced<T>(
		&self,
		operation: SqliteOperation,
		future: impl Future<Output = Result<T>>,
	) -> Result<T> {
		#[cfg(all(target_arch = "wasm32", feature = "wasm-runtime"))]
		let future = async {
			if self.handle()?.supports_synchronous_sqlite() {
				// Keep admission and the atomic remote request in one poll. A real
				// coordinator wait still suspends; no application tasks are pumped.
				tokio::task::unconstrained(future).await
			} else {
				future.await
			}
		};
		let Some(mut span) = self
			.invocation_telemetry
			.as_ref()
			.and_then(|telemetry| telemetry.start_sqlite(operation))
		else {
			return future.await;
		};
		let result = future.instrument(span.span()).await;
		span.finish(result.as_ref().err());
		result
	}

	/// Like [`Self::traced`], for an operation that runs to completion on the calling thread.
	#[cfg(feature = "sqlite-local")]
	fn traced_sync<T>(
		&self,
		operation: SqliteOperation,
		run: impl FnOnce() -> Result<T>,
	) -> Result<T> {
		let Some(mut span) = self
			.invocation_telemetry
			.as_ref()
			.and_then(|telemetry| telemetry.start_sqlite(operation))
		else {
			return run();
		};
		let result = span.span().in_scope(run);
		span.finish(result.as_ref().err());
		result
	}

	pub async fn get_pages(
		&self,
		request: protocol::SqliteGetPagesRequest,
	) -> Result<protocol::SqliteGetPagesResponse> {
		self.handle()?.sqlite_get_pages(request).await
	}

	pub async fn commit(
		&self,
		request: protocol::SqliteCommitRequest,
	) -> Result<protocol::SqliteCommitResponse> {
		self.handle()?.sqlite_commit(request).await
	}

	pub async fn open(&self) -> Result<()> {
		self.open_with(false).await
	}

	/// Opens the database of an actor whose start showed its storage was never written. A new
	/// database has no pages, so the local backend skips reading them; a database that does
	/// hold pages fails its first write on the head fence instead of being overwritten.
	pub async fn open_new(&self) -> Result<()> {
		self.open_with(true).await
	}

	async fn open_with(&self, _new: bool) -> Result<()> {
		match self.backend {
			SqliteBackend::LocalNative => {
				#[cfg(feature = "sqlite-local")]
				{
					let _open_guard = self.open_lock.lock().await;
					if self.db.lock().is_some() {
						return Ok(());
					}

					let config = self.runtime_config()?;
					let vfs_metrics = self.vfs_metrics.clone();
					let rt_handle = tokio::runtime::Handle::try_current()
						.context("open sqlite database requires a tokio runtime")?;
					self.worker_fatal_reported.store(false, Ordering::Release);

					let transport = Arc::new(EnvoySqliteTransport::new(config.handle.clone()));
					let generation = config
						.generation
						.ok_or_else(|| sqlite_not_configured("generation"))?;
					let commit_mode = if self.deferred_commits {
						CommitMode::Deferred
					} else {
						CommitMode::Awaited
					};
					let opened = if _new {
						open_new_database_from_transport_on_pool(
							self.worker_pool.as_ref(),
							transport,
							config.actor_id.clone(),
							generation,
							rt_handle,
							vfs_metrics,
							commit_mode,
						)
						.await
					} else {
						open_database_from_transport_on_pool(
							self.worker_pool.as_ref(),
							transport,
							config.actor_id.clone(),
							generation,
							rt_handle,
							vfs_metrics,
							commit_mode,
						)
						.await
					};
					let native_db = self.map_local_worker_result(opened)?;
					self.start_worker_failure_monitor(native_db.clone(), config);
					*self.closed_db.lock() = None;
					*self.db.lock() = Some(native_db);
					if let Some(metrics) = self.vfs_metrics.as_ref() {
						metrics.set_worker_active(true);
					}
					Ok(())
				}

				#[cfg(not(feature = "sqlite-local"))]
				{
					Err(SqliteRuntimeError::Unavailable.build())
				}
			}
			SqliteBackend::RemoteEnvoy => {
				self.remote_config()?;
				Ok(())
			}
		}
	}

	#[cfg(feature = "sqlite-local")]
	async fn local_exec(&self, sql: String) -> Result<QueryResult> {
		self.open().await?;
		self.map_local_worker_result(self.statement_db_handle()?.exec(sql).await)
	}

	#[cfg(feature = "sqlite-local")]
	async fn local_exec_profiled(&self, sql: String) -> Result<SqliteWorkerResult<QueryResult>> {
		self.open().await?;
		self.map_local_worker_result(self.statement_db_handle()?.exec_profiled(sql).await)
			.map(|reply| self.map_local_worker_reply(reply))
	}

	#[cfg(not(feature = "sqlite-local"))]
	async fn local_exec(&self, _sql: String) -> Result<QueryResult> {
		Err(SqliteRuntimeError::Unavailable.build())
	}

	#[cfg(feature = "sqlite-local")]
	async fn local_execute(
		&self,
		sql: String,
		params: Option<Vec<BindParam>>,
	) -> Result<ExecuteResult> {
		self.open().await?;
		self.map_local_worker_result(self.statement_db_handle()?.execute(sql, params).await)
	}

	#[cfg(feature = "sqlite-local")]
	async fn local_execute_profiled(
		&self,
		sql: String,
		params: Option<Vec<BindParam>>,
	) -> Result<SqliteWorkerResult<ExecuteResult>> {
		self.open().await?;
		self.map_local_worker_profiled(
			self.statement_db_handle()?
				.execute_profiled(sql, params)
				.await,
		)
	}

	/// Maps a profiled worker call's errors: worker failures through
	/// [`Self::map_local_worker_result`] and the statement's own through
	/// [`Self::map_local_worker_reply`].
	#[cfg(feature = "sqlite-local")]
	fn map_local_worker_profiled<T>(
		&self,
		result: Result<SqliteWorkerResult<T>>,
	) -> Result<SqliteWorkerResult<T>> {
		self.map_local_worker_result(result)
			.map(|reply| self.map_local_worker_reply(reply))
	}

	#[cfg(not(feature = "sqlite-local"))]
	async fn local_execute(
		&self,
		_sql: String,
		_params: Option<Vec<BindParam>>,
	) -> Result<ExecuteResult> {
		Err(SqliteRuntimeError::Unavailable.build())
	}

	#[cfg(feature = "sqlite-local")]
	async fn local_execute_batch(&self, statements: Vec<SqliteBatchStatement>) -> Result<()> {
		self.open().await?;
		let statements = statements
			.into_iter()
			.map(|statement| (statement.sql, statement.params))
			.collect();
		self.map_local_worker_result(self.native_db_handle()?.execute_batch(statements).await)?;
		Ok(())
	}

	#[cfg(not(feature = "sqlite-local"))]
	async fn local_execute_batch(&self, _statements: Vec<SqliteBatchStatement>) -> Result<()> {
		Err(SqliteRuntimeError::Unavailable.build())
	}

	#[cfg(feature = "sqlite-local")]
	fn observe_statement_profile(
		&self,
		sql: &str,
		started_at: crate::time::Instant,
		transaction_wait: std::time::Duration,
		profile: Option<sqlite_embedded::vfs::SqliteOperationProfile>,
		outcome: &'static str,
		transaction_mode: &'static str,
	) -> Option<profiling::StatementObservation> {
		if self.backend != SqliteBackend::LocalNative {
			return None;
		}
		// An autocommit statement's profile is only reported through the metrics sink, so
		// without one its fingerprint is not computed. A transaction's statements still shape
		// the transaction fingerprint it logs.
		if transaction_mode == "autocommit" && self.vfs_metrics.is_none() {
			return None;
		}
		let fingerprint = self.profiling.statement_fingerprint(sql)?;
		let observation = profiling::StatementObservation {
			fingerprint,
			total_ns: duration_ns(started_at.elapsed()),
			transaction_wait_ns: duration_ns(transaction_wait),
			profile: profile.unwrap_or_default(),
		};
		if let Some(metrics) = &self.vfs_metrics {
			let metric = sqlite_embedded::vfs::SqliteOperationMetric {
				operation_type: "statement",
				fingerprint: observation.fingerprint.display.clone(),
				fingerprint_source: "query",
				transaction_mode,
				storage_transport: "proxy",
				outcome,
				sql_bytes: sql.len().try_into().unwrap_or(u64::MAX),
				total_ns: observation.total_ns,
				transaction_wait_ns: observation.transaction_wait_ns,
				profile: observation.profile.clone(),
			};
			if metrics.observe_operation_profile(&metric)
				&& self.profiling.mark_cataloged(&metric.fingerprint)
			{
				metrics.record_fingerprint_catalog(
					"statement",
					&metric.fingerprint,
					sql,
					profiling::FINGERPRINT_FORMAT_VERSION,
				);
			}
			if metrics.operation_diagnostic_selected(&metric) {
				let mut diagnostic = metric;
				if let Some(fingerprint) = profiling::statement_fingerprint(sql) {
					diagnostic.fingerprint = fingerprint.display;
					diagnostic.fingerprint_source = "query";
				}
				if self.profiling.mark_cataloged(&diagnostic.fingerprint) {
					metrics.record_fingerprint_catalog(
						"statement",
						&diagnostic.fingerprint,
						sql,
						profiling::FINGERPRINT_FORMAT_VERSION,
					);
				}
				metrics.emit_operation_diagnostic_event(
					self.actor_id.as_deref().unwrap_or("unknown"),
					self.generation,
					&diagnostic,
				);
			}
		}
		Some(observation)
	}

	pub async fn exec(&self, sql: impl Into<String>) -> Result<QueryResult> {
		let sql = sql.into();
		#[cfg(all(target_arch = "wasm32", feature = "wasm-runtime"))]
		let task = {
			let db = self.clone();
			self.coordinated_sql(async move { db.exec_untraced(sql).await })
		};
		#[cfg(not(all(target_arch = "wasm32", feature = "wasm-runtime")))]
		let task = self.exec_untraced(sql);
		self.traced(SqliteOperation::Exec, task).await
	}

	async fn exec_untraced(&self, sql: String) -> Result<QueryResult> {
		let sql_for_log = sql.clone();
		#[cfg(feature = "sqlite-local")]
		let started_at = Some(crate::time::Instant::now());
		#[cfg(feature = "sqlite-local")]
		let transaction_wait_started_at = started_at.map(|_| crate::time::Instant::now());
		let guard = self.begin_regular_operation().await;
		#[cfg(feature = "sqlite-local")]
		let transaction_wait = transaction_wait_started_at.map(|started| started.elapsed());
		#[cfg(feature = "sqlite-local")]
		let (result, profile) = match guard {
			Ok(_guard) if started_at.is_some() => {
				let profiled = self.exec_backend_profiled(sql).await;
				(profiled.result, profiled.profile)
			}
			Ok(_guard) => (self.exec_backend(sql).await, None),
			Err(error) => (Err(error), None),
		};
		#[cfg(not(feature = "sqlite-local"))]
		let result = match guard {
			Ok(_guard) => self.exec_backend(sql).await,
			Err(error) => Err(error),
		};
		#[cfg(feature = "sqlite-local")]
		if let Some(started_at) = started_at {
			self.observe_statement_profile(
				&sql_for_log,
				started_at,
				transaction_wait.unwrap_or_default(),
				profile,
				if result.is_ok() { "success" } else { "error" },
				"autocommit",
			);
		}
		match result {
			Ok(result) => Ok(result),
			Err(error) => {
				let error = self.attach_actor(error);
				self.log_operation_error("exec", &sql_for_log, 0, &error);
				Err(error)
			}
		}
	}

	pub async fn query(
		&self,
		sql: impl Into<String>,
		params: Option<Vec<BindParam>>,
	) -> Result<QueryResult> {
		let sql = sql.into();
		#[cfg(all(target_arch = "wasm32", feature = "wasm-runtime"))]
		let task = {
			let db = self.clone();
			self.coordinated_sql(async move { db.query_untraced(sql, params).await })
		};
		#[cfg(not(all(target_arch = "wasm32", feature = "wasm-runtime")))]
		let task = self.query_untraced(sql, params);
		self.traced(SqliteOperation::Query, task).await
	}

	async fn query_untraced(
		&self,
		sql: String,
		params: Option<Vec<BindParam>>,
	) -> Result<QueryResult> {
		let sql_for_log = sql.clone();
		let binding_count = bind_param_count(&params);
		#[cfg(feature = "sqlite-local")]
		let started_at = Some(crate::time::Instant::now());
		#[cfg(feature = "sqlite-local")]
		let transaction_wait_started_at = started_at.map(|_| crate::time::Instant::now());
		let guard = self.begin_regular_operation().await;
		#[cfg(feature = "sqlite-local")]
		let transaction_wait = transaction_wait_started_at.map(|started| started.elapsed());
		#[cfg(feature = "sqlite-local")]
		let (result, profile) = match guard {
			Ok(_guard) if started_at.is_some() => {
				let profiled = self.execute_backend_profiled(sql, params).await;
				(
					profiled.result.map(|result| QueryResult {
						columns: result
							.columns
							.into_iter()
							.map(|column| column.to_string())
							.collect(),
						rows: result.rows,
					}),
					profiled.profile,
				)
			}
			Ok(_guard) => (self.query_backend(sql, params).await, None),
			Err(error) => (Err(error), None),
		};
		#[cfg(not(feature = "sqlite-local"))]
		let result = match guard {
			Ok(_guard) => self.query_backend(sql, params).await,
			Err(error) => Err(error),
		};
		#[cfg(feature = "sqlite-local")]
		if let Some(started_at) = started_at {
			self.observe_statement_profile(
				&sql_for_log,
				started_at,
				transaction_wait.unwrap_or_default(),
				profile,
				if result.is_ok() { "success" } else { "error" },
				"autocommit",
			);
		}
		match result {
			Ok(result) => Ok(result),
			Err(error) => {
				let error = self.attach_actor(error);
				self.log_operation_error("query", &sql_for_log, binding_count, &error);
				Err(error)
			}
		}
	}

	pub async fn run(
		&self,
		sql: impl Into<String>,
		params: Option<Vec<BindParam>>,
	) -> Result<ExecResult> {
		let sql = sql.into();
		#[cfg(all(target_arch = "wasm32", feature = "wasm-runtime"))]
		let task = {
			let db = self.clone();
			self.coordinated_sql(async move { db.run_untraced(sql, params).await })
		};
		#[cfg(not(all(target_arch = "wasm32", feature = "wasm-runtime")))]
		let task = self.run_untraced(sql, params);
		self.traced(SqliteOperation::Run, task).await
	}

	async fn run_untraced(
		&self,
		sql: String,
		params: Option<Vec<BindParam>>,
	) -> Result<ExecResult> {
		let sql_for_log = sql.clone();
		let binding_count = bind_param_count(&params);
		#[cfg(feature = "sqlite-local")]
		let started_at = Some(crate::time::Instant::now());
		#[cfg(feature = "sqlite-local")]
		let transaction_wait_started_at = started_at.map(|_| crate::time::Instant::now());
		let guard = self.begin_regular_operation().await;
		#[cfg(feature = "sqlite-local")]
		let transaction_wait = transaction_wait_started_at.map(|started| started.elapsed());
		#[cfg(feature = "sqlite-local")]
		let (result, profile) = match guard {
			Ok(_guard) if started_at.is_some() => {
				let profiled = self.execute_backend_profiled(sql, params).await;
				(
					profiled.result.map(|result| ExecResult {
						changes: result.changes,
					}),
					profiled.profile,
				)
			}
			Ok(_guard) => (self.run_backend(sql, params).await, None),
			Err(error) => (Err(error), None),
		};
		#[cfg(not(feature = "sqlite-local"))]
		let result = match guard {
			Ok(_guard) => self.run_backend(sql, params).await,
			Err(error) => Err(error),
		};
		#[cfg(feature = "sqlite-local")]
		if let Some(started_at) = started_at {
			self.observe_statement_profile(
				&sql_for_log,
				started_at,
				transaction_wait.unwrap_or_default(),
				profile,
				if result.is_ok() { "success" } else { "error" },
				"autocommit",
			);
		}
		match result {
			Ok(result) => Ok(result),
			Err(error) => {
				let error = self.attach_actor(error);
				self.log_operation_error("run", &sql_for_log, binding_count, &error);
				Err(error)
			}
		}
	}

	pub async fn execute(
		&self,
		sql: impl Into<String>,
		params: Option<Vec<BindParam>>,
	) -> Result<ExecuteResult> {
		let sql = sql.into();
		#[cfg(all(target_arch = "wasm32", feature = "wasm-runtime"))]
		let task = {
			let db = self.clone();
			self.coordinated_sql(async move { db.execute_untraced(sql, params).await })
		};
		#[cfg(not(all(target_arch = "wasm32", feature = "wasm-runtime")))]
		let task = self.execute_untraced(sql, params);
		self.traced(SqliteOperation::Execute, task).await
	}

	async fn execute_untraced(
		&self,
		sql: String,
		params: Option<Vec<BindParam>>,
	) -> Result<ExecuteResult> {
		let sql_for_log = sql.clone();
		let binding_count = bind_param_count(&params);
		#[cfg(feature = "sqlite-local")]
		let started_at = Some(crate::time::Instant::now());
		#[cfg(feature = "sqlite-local")]
		let transaction_wait_started_at = started_at.map(|_| crate::time::Instant::now());
		let guard = self.begin_regular_operation().await;
		#[cfg(feature = "sqlite-local")]
		let transaction_wait = transaction_wait_started_at.map(|started| started.elapsed());
		#[cfg(feature = "sqlite-local")]
		let (result, profile) = match guard {
			Ok(_guard) if started_at.is_some() => {
				let profiled = self.execute_backend_profiled(sql, params).await;
				(profiled.result, profiled.profile)
			}
			Ok(_guard) => (self.execute_backend(sql, params).await, None),
			Err(error) => (Err(error), None),
		};
		#[cfg(not(feature = "sqlite-local"))]
		let result = match guard {
			Ok(_guard) => self.execute_backend(sql, params).await,
			Err(error) => Err(error),
		};
		#[cfg(feature = "sqlite-local")]
		if let Some(started_at) = started_at {
			self.observe_statement_profile(
				&sql_for_log,
				started_at,
				transaction_wait.unwrap_or_default(),
				profile,
				if result.is_ok() { "success" } else { "error" },
				"autocommit",
			);
		}
		self.finish_operation("execute", &sql_for_log, binding_count, result)
	}

	/// Attaches the actor to a failed operation's error and logs it at its source.
	fn finish_operation<T>(
		&self,
		operation: &'static str,
		sql: &str,
		binding_count: usize,
		result: Result<T>,
	) -> Result<T> {
		result.map_err(|error| {
			let error = self.attach_actor(error);
			self.log_operation_error(operation, sql, binding_count, &error);
			error
		})
	}

	pub async fn execute_batch(
		&self,
		statements: Vec<SqliteBatchStatement>,
	) -> Result<Vec<ExecuteResult>> {
		#[cfg(all(target_arch = "wasm32", feature = "wasm-runtime"))]
		let task = {
			let db = self.clone();
			self.coordinated_sql(async move { db.execute_batch_untraced(statements).await })
		};
		#[cfg(not(all(target_arch = "wasm32", feature = "wasm-runtime")))]
		let task = self.execute_batch_untraced(statements);
		self.traced(SqliteOperation::ExecuteBatch, task).await
	}

	async fn execute_batch_untraced(
		&self,
		statements: Vec<SqliteBatchStatement>,
	) -> Result<Vec<ExecuteResult>> {
		let statement_count = statements.len();
		let binding_count = statements
			.iter()
			.map(|statement| bind_param_count(&statement.params))
			.sum();
		let result = if self.backend == SqliteBackend::RemoteEnvoy {
			self.remote_execute_batch_with_bootstrap(statements).await
		} else {
			// The batch runs as its own task because its transaction holds the
			// coordinator gate. An actor task that stops polling this future to
			// await another statement would otherwise wait on its own gate until
			// the transaction expires.
			let db = self.clone().with_invocation_telemetry(None);
			let batch = async move {
				let transaction = db
					.begin_internal_transaction(EXECUTE_BATCH_TRANSACTION_NAME)
					.await?;
				let mut results = Vec::with_capacity(statements.len());
				for statement in statements {
					match transaction.execute(statement.sql, statement.params).await {
						Ok(result) => results.push(result),
						Err(error) => {
							return match transaction.rollback().await {
								Ok(()) => Err(error.context("execute sqlite batch statement")),
								Err(rollback_error) => {
									Err(error.context("execute sqlite batch statement").context(
										rollback_error.context("rollback sqlite batch transaction"),
									))
								}
							};
						}
					}
				}
				transaction
					.commit()
					.await
					.context("commit sqlite batch transaction")?;
				Ok(results)
			};
			run_detached_transaction_task(self, batch, "sqlite batch transaction task failed").await
		};

		match result {
			Ok(results) => Ok(results),
			Err(error) => {
				let error = self.attach_actor(error);
				self.log_operation_error_with_count(
					"execute_batch",
					"<batch>",
					binding_count,
					statement_count,
					&error,
				);
				Err(error)
			}
		}
	}

	/// Holds the open local database's later commits in memory until `uncork_commits`, which
	/// sends them to depot as one commit. Returns whether it corked: the remote backend and a
	/// closed database do not. `close` decides what closing the database before uncorking does
	/// with the held commits on every path, including a panic on its worker. Under
	/// `CorkClose::Discard` a transaction that would take the cork past one commit fails as too
	/// large instead of sending part of the cork.
	#[cfg(feature = "sqlite-local")]
	pub(crate) async fn cork_commits(&self, close: CorkClose) -> Result<bool> {
		if self.backend != SqliteBackend::LocalNative {
			return Ok(false);
		}

		let Some(native_db) = self.db.lock().clone() else {
			return Ok(false);
		};
		let result = native_db.cork_commits(close).await;
		self.map_local_worker_result(result)?;
		Ok(true)
	}

	/// Moves this database's later work behind foreground work on the shared pool. Called when
	/// the actor starts shutting down, so its teardown never delays other actors' starts.
	pub(crate) fn mark_background(&self) {
		#[cfg(feature = "sqlite-local")]
		if let Some(db) = self.db.lock().as_ref() {
			db.set_background(true);
		}
	}

	/// Asks the shared pool to return freed native memory to the OS; see
	/// `SqlitePool::request_allocator_trim`.
	pub(crate) fn request_allocator_trim(&self) {
		#[cfg(feature = "sqlite-local")]
		if let Some(pool) = &self.worker_pool {
			pool.request_allocator_trim();
		}
	}

	/// Makes the commits held since `cork_commits` durable as one depot commit. An open
	/// explicit transaction delays it until the transaction ends, so the commit includes it.
	pub(crate) async fn uncork_commits(&self) -> Result<()> {
		#[cfg(feature = "sqlite-local")]
		{
			let native_db = self.native_db_handle()?;
			let result = native_db.uncork_commits().await;
			return self.map_local_worker_result(result);
		}

		#[cfg(not(feature = "sqlite-local"))]
		Ok(())
	}

	/// Interrupts the statement a failed start's hooks left running on the local worker, without
	/// closing the database, so the commands the teardown queues before its close, such as
	/// [`Self::discard_corked_commits`], do not wait for that statement. Marking the close
	/// instead would fail the queued discard, and closing the connection then sends the held
	/// commits to depot. The interrupt is sticky, so the database must close afterwards. A
	/// remote database has no local worker, so this does nothing there.
	pub(crate) fn interrupt(&self) {
		#[cfg(feature = "sqlite-local")]
		if let Some(native_db) = self.db.lock().clone() {
			native_db.interrupt();
		}
	}

	/// Drops the commits held since `cork_commits` without sending them, for a start that failed
	/// before they were meant to become durable. The database is unusable afterwards and must
	/// close: every later SQL command fails as `sqlite.closed`, also one already queued behind
	/// the discard, and the close drops the held commits even when the discard itself failed. It
	/// is never refused for a full command queue. A database that never corked has nothing
	/// held, so this does nothing there.
	pub(crate) async fn discard_corked_commits(&self) -> Result<()> {
		#[cfg(feature = "sqlite-local")]
		{
			if self.backend != SqliteBackend::LocalNative {
				return Ok(());
			}
			let native_db = self.native_db_handle()?;
			let result = native_db.discard_corked_commits().await;
			return self.map_local_worker_result(result);
		}

		#[cfg(not(feature = "sqlite-local"))]
		Ok(())
	}

	/// Marks the local native database as closing before draining the coordinator so any commit
	/// parked waiting for deferred backlog room wakes immediately instead of holding shutdown.
	fn begin_native_close(&self) {
		#[cfg(feature = "sqlite-local")]
		if let Some(native_db) = self.db.lock().clone() {
			native_db.begin_close();
		}
	}

	pub async fn close(&self) -> Result<()> {
		let db = self.clone();
		run_detached_transaction_task(
			self,
			async move {
				db.begin_native_close();
				let _gate = db.shutdown_transaction_coordinator().await;
				db.close_backend(NativeClose::Bounded).await
			},
			"sqlite close task failed",
		)
		.await
	}

	/// Closes SQLite without returning before the native worker terminates.
	/// Any returned error is reported only after the worker has relinquished SQLite.
	pub async fn close_and_wait(&self) -> Result<()> {
		// Keep this strict path in the caller task. Wrapping it in a detached task
		// would make a task-level join failure ambiguous: the caller could no longer
		// prove that the worker had relinquished SQLite before replacing the actor.
		self.begin_native_close();
		let _gate = self.shutdown_transaction_coordinator().await;
		self.close_backend(NativeClose::Strict).await
	}

	/// Closes SQLite like [`Self::close_and_wait`] for a teardown that cannot wait on user code,
	/// such as a failed start whose hook left a statement running. Waiting for the coordinator
	/// to drain stops after `limit`, since a running statement holds the coordinator until its
	/// reply comes, which may be never: inside a transaction it holds the transaction's
	/// statement lock, and outside one it holds the coordinator's gate.
	///
	/// The worker close stays strict: this still returns only once the native worker
	/// relinquished SQLite, which a new generation needs as proof. For `LocalNative` a stuck
	/// statement is a command running on the pool thread. The close interrupts it, which is safe
	/// because the connection belongs to this generation and nothing wants the statement's
	/// outcome. The command then stops at its next progress callback, or once the VFS request it
	/// is blocked on returns. The VFS transport's request deadline (the envoy client's
	/// `KV_EXPIRE_MS`, 30 s) bounds that one request, not the statement, so the strict close
	/// waits for roughly one request deadline rather than the whole statement. A transport
	/// without a deadline would hold this close for as long as its request. A remote database
	/// has no local worker to wait for, so `limit` bounds its whole close.
	pub(crate) async fn close_and_wait_within(&self, limit: Duration) -> Result<()> {
		self.begin_native_close();
		let gate = self.shutdown_transaction_coordinator_within(limit).await;
		if let Err(timed_out) = &gate {
			tracing::warn!(
				actor_id = self.actor_id.as_deref().unwrap_or("unknown"),
				limit_ms = limit.as_millis() as u64,
				transaction_active = timed_out.transaction_active,
				"a statement still holds the sqlite coordinator while sqlite closes; closing without waiting for it, and any transaction it holds never commits"
			);
		}
		let result = self.close_backend(NativeClose::StrictInterrupting).await;
		drop(gate);
		result
	}

	async fn close_backend(&self, _close: NativeClose) -> Result<()> {
		match self.backend {
			SqliteBackend::LocalNative => {
				#[cfg(feature = "sqlite-local")]
				{
					let native_db = self.db.lock().clone();
					if let Some(native_db) = native_db {
						let close_result = match _close {
							NativeClose::Bounded => native_db.close().await,
							NativeClose::Strict => native_db.close_and_wait().await,
							NativeClose::StrictInterrupting => {
								native_db.interrupt_and_close_and_wait().await
							}
						};
						let close_timed_out = close_result.as_ref().err().is_some_and(|error| {
							error
								.downcast_ref::<SqliteWorkerCloseTimeoutError>()
								.is_some()
						});
						let strict = match _close {
							NativeClose::Bounded => false,
							NativeClose::Strict | NativeClose::StrictInterrupting => true,
						};
						let release_handle = strict || !close_timed_out;
						let result = self.map_local_worker_result(close_result);
						self.abort_worker_failure_monitor();
						if let Some(metrics) = self.vfs_metrics.as_ref() {
							metrics.set_worker_active(false);
						}
						// Keep the handle after a bounded close timeout. A later strict close
						// must still be able to observe the worker reaching CLOSED/DEAD before
						// another actor generation can take ownership of SQLite.
						if release_handle {
							*self.closed_db.lock() = Some(sync::ClosedDatabase {
								commit_seq: native_db.commit_seq(),
								flush_error: native_db.flush_error(),
							});
							self.db.lock().take();
						}
						result?;
					}
				}
				Ok(())
			}
			SqliteBackend::RemoteEnvoy => Ok(()),
		}
	}

	pub(crate) async fn cleanup_for_shutdown(&self, reusable: bool) -> Result<()> {
		// A remote database has no actor-local resources to release. Keep its
		// coordinator usable across a sleep/wake cycle on the same ActorTask.
		if reusable && self.backend == SqliteBackend::RemoteEnvoy {
			return Ok(());
		}
		self.close().await
	}

	pub fn take_last_kv_error(&self) -> Option<String> {
		if self.backend != SqliteBackend::LocalNative {
			return None;
		}

		#[cfg(feature = "sqlite-local")]
		{
			return self
				.db
				.lock()
				.as_ref()
				.and_then(NativeDatabaseHandle::take_last_kv_error);
		}

		#[cfg(not(feature = "sqlite-local"))]
		None
	}

	/// Subscribes to whether the connection has an open explicit transaction,
	/// which includes a manual `BEGIN` sent through ordinary statements.
	/// Returns `None` when the backend cannot report it: the remote backend,
	/// or a local database that is not open.
	pub(crate) fn subscribe_explicit_transaction(&self) -> Option<watch::Receiver<bool>> {
		if self.backend != SqliteBackend::LocalNative {
			return None;
		}

		#[cfg(feature = "sqlite-local")]
		{
			return self
				.db
				.lock()
				.as_ref()
				.map(NativeDatabaseHandle::subscribe_explicit_transaction);
		}

		#[cfg(not(feature = "sqlite-local"))]
		None
	}

	#[cfg(feature = "sqlite-local")]
	fn native_db_handle(&self) -> Result<NativeDatabaseHandle> {
		self.db
			.lock()
			.as_ref()
			.cloned()
			.ok_or_else(|| SqliteRuntimeError::Closed.build())
	}

	/// The native handle a statement runs on. A synchronous call's commits never wait.
	#[cfg(feature = "sqlite-local")]
	fn statement_db_handle(&self) -> Result<NativeDatabaseHandle> {
		let native_db = self.native_db_handle()?;
		Ok(if self.sync_call {
			native_db.with_commit_admission(sqlite_embedded::vfs::CommitAdmission::Refuse)
		} else {
			native_db
		})
	}

	#[cfg(feature = "sqlite-local")]
	fn map_local_worker_result<T>(&self, result: Result<T>) -> Result<T> {
		match result {
			Ok(value) => Ok(value),
			Err(error) => {
				if is_fatal_worker_error(&error) {
					self.report_worker_fatal(&error);
				}
				Err(map_local_worker_error(error))
			}
		}
	}

	/// Profiled worker calls carry the statement's own result inside a successful reply. Map
	/// worker and storage errors into typed `RivetError`s so async callers get the same
	/// structured errors (`sqlite.storage_overloaded`, `sqlite.closed`, `sqlite.statement_failed`,
	/// etc.) as synchronous callers while keeping `SqliteStatementError` in the chain.
	#[cfg(feature = "sqlite-local")]
	fn map_local_worker_reply<T>(&self, mut reply: SqliteWorkerResult<T>) -> SqliteWorkerResult<T> {
		reply.result = self.map_local_worker_result(reply.result);
		reply
	}

	#[cfg(feature = "sqlite-local")]
	fn report_worker_fatal(&self, error: &anyhow::Error) {
		let Ok(config) = self.runtime_config() else {
			return;
		};
		report_sqlite_worker_fatal(
			&self.worker_fatal_reported,
			config,
			sqlite_worker_fatal_message(error),
		);
	}

	#[cfg(feature = "sqlite-local")]
	fn start_worker_failure_monitor(
		&self,
		native_db: NativeDatabaseHandle,
		config: SqliteRuntimeConfig,
	) {
		self.abort_worker_failure_monitor();
		let reported = Arc::clone(&self.worker_fatal_reported);
		let task = RuntimeSpawner::spawn(async move {
			let message = match native_db.wait_for_failure().await {
				DatabaseFailure::Closed => return,
				DatabaseFailure::WorkerStopped => {
					"sqlite worker thread stopped unexpectedly".to_string()
				}
				// Commits callers already saw can never become durable, and the broken database
				// fails every later write. A crash makes the engine restart the actor from
				// durable state.
				DatabaseFailure::Flush(error) => format!("sqlite durability failed: {error}"),
			};
			report_sqlite_worker_fatal(&reported, config, message);
		});
		*self.worker_failure_task.lock() = Some(task);
	}

	#[cfg(feature = "sqlite-local")]
	fn abort_worker_failure_monitor(&self) {
		if let Some(task) = self.worker_failure_task.lock().take() {
			task.abort();
		}
	}

	pub fn metrics(&self) -> Option<SqliteVfsMetricsSnapshot> {
		#[cfg(feature = "sqlite-local")]
		{
			self.db
				.lock()
				.as_ref()
				.map(NativeDatabaseHandle::sqlite_vfs_metrics)
		}

		#[cfg(not(feature = "sqlite-local"))]
		{
			None
		}
	}

	/// Whether this generation reported a SQLite crash to the engine, which restarts the actor
	/// from durable state. Nothing this generation writes afterwards can become durable.
	pub(crate) fn generation_failed(&self) -> bool {
		self.worker_fatal_reported.load(Ordering::Acquire)
	}

	/// Restarts the owning actor from durable state, as a flush failure does: the engine records
	/// a crash, and the database breaks so every later write fails, including the final state
	/// save. Native database providers use it when their in-memory state can no longer be
	/// trusted. Idempotent.
	pub fn abort_generation(&self, reason: impl Into<String>) {
		let message = format!("actor aborted: {}", reason.into());
		// Report before breaking the database, so the crash carries this reason rather than the
		// flush failure the break raises.
		if let Ok(config) = self.runtime_config() {
			report_sqlite_worker_fatal(&self.worker_fatal_reported, config, message.clone());
		}
		#[cfg(feature = "sqlite-local")]
		if let Ok(db) = self.native_db_handle() {
			db.break_database(message);
		}
	}

	/// Runs the existing coordinator inline only when the guest transport can
	/// complete remote I/O synchronously. No executor or application callbacks
	/// are pumped, and a suspended operation is never credited as completed.
	#[cfg(all(target_arch = "wasm32", feature = "wasm-runtime"))]
	/// `refuse_behind_pending` is false only for `ROLLBACK`, which is never refused: it waits for
	/// the actor's earlier request on the same connection instead.
	pub(super) fn run_synchronous<T>(
		&self,
		future: impl std::future::Future<Output = Result<T>>,
		refuse_behind_pending: bool,
	) -> Result<T> {
		use std::{
			future::Future,
			task::{Context, Poll, Waker},
		};
		if self.backend() != SqliteBackend::RemoteEnvoy {
			anyhow::bail!("WASM synchronous SQL requires the remote backend");
		}
		let config = self.runtime_config()?;
		let scope = config.handle.enter_synchronous_sqlite()?;
		let _owner_scope =
			wasm_progress::enter_synchronous(Arc::as_ptr(&self.transaction_coordinator) as usize);
		let owner = Arc::as_ptr(&self.transaction_coordinator) as usize;

		// Like a native synchronous call, fail fast with the retryable `sqlite.writer_busy`
		// instead of waiting behind work that waits on the network. Earlier work is not driven
		// here: polling it could send it from this blocked stack.
		if refuse_behind_pending && scope.has_pending(self.actor_id.as_deref()) {
			return Err(SqliteRuntimeError::WriterBusy.build());
		}

		// A synchronous stack polls only registered Rust SQL and its protocol
		// ACKs. Application futures remain on the normal guest task queue.
		let mut future = std::pin::pin!(tokio::task::unconstrained(future));
		let mut submitted_current = 0u32;
		let mut attempts = 0usize;
		let result = loop {
			let before = scope.sent();
			let polled = future
				.as_mut()
				.poll(&mut Context::from_waker(Waker::noop()));
			submitted_current =
				submitted_current.saturating_add(scope.sent().saturating_sub(before));
			if let Poll::Ready(result) = polled {
				break result;
			}

			// The coordinator holds this call behind earlier work. Nothing was sent yet, so
			// refuse and let the caller retry.
			if submitted_current == 0 {
				break Err(SqliteRuntimeError::WriterBusy.build());
			}

			// This call already sent work, so it must finish: settle the earlier Rust SQL it
			// waits on and poll again.
			if attempts < TRANSACTION_COORDINATOR_QUEUE_CAPACITY {
				attempts += 1;
				wasm_progress::advance_ready(owner);
				continue;
			}
			tracing::error!(
				actor_id = self.actor_id.as_deref().unwrap_or("<unknown>"),
				sent_requests = submitted_current,
				"synchronous WASM SQLite operation suspended after submitting remote work"
			);
			// Its outcome is unknown, so the generation cannot continue.
			self.abort_generation("synchronous SQL suspended after submitting remote work");
			break Err(SqliteRuntimeError::Closed.build());
		};
		if scope.failed() {
			self.abort_generation("synchronous remote SQL transport failed");
		}
		result
	}

	pub fn runtime_config(&self) -> Result<SqliteRuntimeConfig> {
		#[cfg(all(target_arch = "wasm32", feature = "wasm-runtime"))]
		if self.worker_fatal_reported.load(Ordering::Acquire) {
			return Err(SqliteRuntimeError::Closed.build());
		}

		Ok(SqliteRuntimeConfig {
			handle: self.handle()?,
			actor_id: self
				.actor_id
				.clone()
				.ok_or_else(|| sqlite_not_configured("actor id"))?,
			generation: self.generation,
		})
	}

	fn log_operation_error(
		&self,
		operation: &'static str,
		sql: &str,
		binding_count: usize,
		error: &anyhow::Error,
	) {
		self.log_operation_error_with_count(operation, sql, binding_count, 1, error);
	}

	fn log_operation_error_with_count(
		&self,
		operation: &'static str,
		sql: &str,
		binding_count: usize,
		statement_count: usize,
		error: &anyhow::Error,
	) {
		let typed = typed_worker_error_for_log(error);
		let structured = RivetError::extract(typed.as_ref().unwrap_or(error));
		// A sent mutation's outcome is unknown when its response is lost to a disconnect or the
		// engine cannot confirm it. Envoy-client already logs the cause, so keep this compact.
		if is_expected_refusal(&structured) {
			tracing::debug!(
				actor_id = self.actor_id.as_deref().unwrap_or("<unknown>"),
				generation = ?self.generation,
				backend = ?self.backend,
				operation,
				group = structured.group(),
				code = structured.code(),
				error_message = %structured.message(),
				"sqlite operation refused; the caller may retry it"
			);
		} else if structured.group() == "sqlite"
			&& structured.code() == "remote_indeterminate_result"
		{
			tracing::debug!(
				actor_id = self.actor_id.as_deref().unwrap_or("<unknown>"),
				generation = ?self.generation,
				backend = ?self.backend,
				operation,
				"sqlite operation result indeterminate"
			);
		} else {
			let error_chain = error.chain().map(ToString::to_string).collect::<Vec<_>>();
			tracing::error!(
				actor_id = self.actor_id.as_deref().unwrap_or("<unknown>"),
				generation = ?self.generation,
				backend = ?self.backend,
				operation,
				sql,
				binding_count,
				statement_count,
				group = structured.group(),
				code = structured.code(),
				error_message = %structured.message(),
				metadata = ?structured.metadata(),
				error_chain = ?error_chain,
				"sqlite operation failed"
			);
		}
	}

	fn actor_specifier(&self) -> Option<ActorSpecifier> {
		let mut specifier = ActorSpecifier::new(self.actor_id.as_ref()?.clone(), self.generation?);
		if let Some(key) = self.actor_key.as_ref() {
			specifier = specifier.with_key(key.clone());
		}
		Some(specifier)
	}

	fn attach_actor(&self, error: anyhow::Error) -> anyhow::Error {
		match self.actor_specifier() {
			Some(actor) => error.context(actor),
			None => error,
		}
	}

	/// Preserve the protocol error for normal mapping, while preventing a WASM
	/// generation with an unconfirmed sent request from continuing after reconnect.
	fn retire_on_remote_request_error(&self, error: anyhow::Error) -> anyhow::Error {
		#[cfg(all(target_arch = "wasm32", feature = "wasm-runtime"))]
		if error
			.downcast_ref::<RemoteSqliteIndeterminateResultError>()
			.is_some()
			|| error
				.downcast_ref::<rivet_envoy_client::utils::SqliteRequestTimeoutError>()
				.is_some_and(|timeout| timeout.sent)
		{
			self.abort_generation("remote SQL request failed after submission");
		}
		error
	}

	fn remote_config(&self) -> Result<RemoteSqliteConfig> {
		let config = self.runtime_config()?;
		let generation = config
			.generation
			.ok_or_else(|| sqlite_not_configured("generation"))?;
		Ok(RemoteSqliteConfig {
			namespace_id: config.handle.namespace().to_owned(),
			handle: config.handle,
			actor_id: config.actor_id,
			generation,
		})
	}

	async fn remote_exec(&self, sql: String) -> Result<QueryResult> {
		let config = self.remote_config()?;
		let response = config
			.handle
			.remote_sqlite_exec(protocol::SqliteExecRequest {
				namespace_id: config.namespace_id.into(),
				actor_id: config.actor_id.into(),
				generation: config.generation,
				sql: sql.into(),
			})
			.await
			.map_err(|error| remote_request_error(self.retire_on_remote_request_error(error)))?;

		match response {
			protocol::SqliteExecResponse::SqliteExecOk(ok) => {
				Ok(query_result_from_protocol(ok.result))
			}
			protocol::SqliteExecResponse::SqliteErrorResponse(error) => {
				Err(self.remote_sqlite_error_response(error))
			}
		}
	}

	async fn remote_exec_with_session(
		&self,
		sql: String,
		expected_session: Option<u64>,
	) -> Result<(QueryResult, u64)> {
		let config = self.remote_config()?;
		let (response, session) = config
			.handle
			.remote_sqlite_exec_with_session(
				protocol::SqliteExecRequest {
					namespace_id: config.namespace_id.into(),
					actor_id: config.actor_id.into(),
					generation: config.generation,
					sql: sql.into(),
				},
				expected_session,
			)
			.await
			.map_err(|error| self.retire_on_remote_request_error(error))?;

		match response {
			protocol::SqliteExecResponse::SqliteExecOk(ok) => {
				Ok((query_result_from_protocol(ok.result), session))
			}
			protocol::SqliteExecResponse::SqliteErrorResponse(error) => {
				Err(self.remote_sqlite_error_response(error))
			}
		}
	}

	async fn remote_execute(
		&self,
		sql: String,
		params: Option<Vec<BindParam>>,
	) -> Result<ExecuteResult> {
		let config = self.remote_config()?;
		let response = config
			.handle
			.remote_sqlite_execute(protocol::SqliteExecuteRequest {
				namespace_id: config.namespace_id.into(),
				actor_id: config.actor_id.into(),
				generation: config.generation,
				sql: sql.into(),
				params: params.map(protocol_bind_params),
			})
			.await
			.map_err(|error| remote_request_error(self.retire_on_remote_request_error(error)))?;

		match response {
			protocol::SqliteExecuteResponse::SqliteExecuteOk(ok) => {
				Ok(execute_result_from_protocol(ok.result))
			}
			protocol::SqliteExecuteResponse::SqliteErrorResponse(error) => {
				Err(self.remote_sqlite_error_response(error))
			}
		}
	}

	async fn remote_execute_batch(
		&self,
		statements: Vec<SqliteBatchStatement>,
	) -> Result<Vec<ExecuteResult>> {
		let config = self.remote_config()?;
		let response = config
			.handle
			.remote_sqlite_execute_batch(protocol::SqliteExecuteBatchRequest {
				namespace_id: config.namespace_id.into(),
				actor_id: config.actor_id.into(),
				generation: config.generation,
				statements: statements
					.into_iter()
					.map(|statement| protocol::SqliteBatchStatement {
						sql: statement.sql.into(),
						params: statement.params.map(protocol_bind_params),
					})
					.collect(),
			})
			.await
			.map_err(|error| remote_request_error(self.retire_on_remote_request_error(error)))?;

		match response {
			protocol::SqliteExecuteBatchResponse::SqliteExecuteBatchOk(ok) => Ok(ok
				.results
				.into_iter()
				.map(execute_result_from_protocol)
				.collect()),
			protocol::SqliteExecuteBatchResponse::SqliteErrorResponse(error) => {
				Err(self.remote_sqlite_error_response(error))
			}
		}
	}

	async fn remote_execute_with_session(
		&self,
		sql: String,
		params: Option<Vec<BindParam>>,
		expected_session: Option<u64>,
	) -> Result<(ExecuteResult, u64)> {
		let config = self.remote_config()?;
		let (response, session) = config
			.handle
			.remote_sqlite_execute_with_session(
				protocol::SqliteExecuteRequest {
					namespace_id: config.namespace_id.into(),
					actor_id: config.actor_id.into(),
					generation: config.generation,
					sql: sql.into(),
					params: params.map(protocol_bind_params),
				},
				expected_session,
			)
			.await
			.map_err(|error| self.retire_on_remote_request_error(error))?;

		match response {
			protocol::SqliteExecuteResponse::SqliteExecuteOk(ok) => {
				Ok((execute_result_from_protocol(ok.result), session))
			}
			protocol::SqliteExecuteResponse::SqliteErrorResponse(error) => {
				Err(self.remote_sqlite_error_response(error))
			}
		}
	}

	pub(crate) async fn query_rows_cbor(
		&self,
		sql: &str,
		params: Option<&[u8]>,
	) -> Result<Vec<u8>> {
		let bind_params = bind_params_from_cbor(sql, params)?;
		let result = self.query(sql.to_owned(), bind_params).await?;
		encode_json_as_cbor(&query_result_to_json_rows(&result))
	}

	pub(crate) async fn exec_rows_cbor(&self, sql: &str) -> Result<Vec<u8>> {
		let result = self.exec(sql.to_owned()).await?;
		encode_json_as_cbor(&query_result_to_json_rows(&result))
	}

	pub(crate) async fn run_cbor(&self, sql: &str, params: Option<&[u8]>) -> Result<ExecResult> {
		let bind_params = bind_params_from_cbor(sql, params)?;
		self.run(sql.to_owned(), bind_params).await
	}

	pub(crate) async fn execute_rows_cbor(
		&self,
		sql: &str,
		params: Option<&[u8]>,
	) -> Result<Vec<u8>> {
		let bind_params = bind_params_from_cbor(sql, params)?;
		let result = self.execute(sql.to_owned(), bind_params).await?;
		encode_json_as_cbor(&query_result_to_json_rows(&QueryResult {
			columns: result
				.columns
				.into_iter()
				.map(|column| column.to_string())
				.collect(),
			rows: result.rows,
		}))
	}

	fn handle(&self) -> Result<EnvoyHandle> {
		self.handle
			.clone()
			.ok_or_else(|| sqlite_not_configured("handle"))
	}

	/// Maps an engine error reply for a remote SQL request to the public SQLite error. Replies with
	/// no public equivalent stay `remote_execution_failed`, but keep the engine's group and code in
	/// the message so the cause is not lost. Envoy-client already turned an indeterminate reply
	/// into `RemoteSqliteIndeterminateResultError`, so it never reaches this mapping.
	fn remote_sqlite_error_response(&self, error: protocol::SqliteErrorResponse) -> anyhow::Error {
		if let Some(retry_after_ms) =
			sqlite_types::storage_overload_retry_after_ms(&error.group, &error.code, &error.message)
		{
			return SqliteRuntimeError::StorageOverloaded {
				retry_after_ms,
				message: error.message.to_string(),
			}
			.build();
		}
		if is_head_fence_mismatch_response(&error) {
			if let Ok(config) = self.runtime_config() {
				report_sqlite_worker_fatal(
					&self.worker_fatal_reported,
					config,
					format!("remote sqlite fatal storage error: {}", error.message),
				);
			}
			return SqliteRuntimeError::Closed.build();
		}

		if is_transaction_too_large(&error.group, &error.code) {
			return SqliteRuntimeError::TransactionTooLarge {
				detail: error.message.to_string(),
			}
			.build();
		}

		remote_sqlite_error_response(&error.group, &error.code, &error.message)
	}
}

fn report_sqlite_worker_fatal(reported: &AtomicBool, config: SqliteRuntimeConfig, message: String) {
	if reported.swap(true, Ordering::AcqRel) {
		return;
	}
	// A dead worker means SQLite's sole native connection is no longer a valid
	// actor subsystem. Core reports that through envoy lifecycle instead of
	// letting the actor continue to serve requests with a broken database.
	// This is a crash, not a deliberate destroy, so it goes out as a sleep
	// intent: the next generation opens a fresh worker over the same durable
	// state.
	config.handle.sleep_actor(
		config.actor_id,
		config
			.generation
			.and_then(|generation| generation.try_into().ok()),
		Some(message),
	);
}

struct RemoteSqliteConfig {
	handle: EnvoyHandle,
	namespace_id: String,
	actor_id: String,
	generation: u64,
}

fn select_sqlite_backend(remote_sqlite: bool) -> Result<SqliteBackend> {
	if remote_sqlite {
		return Ok(SqliteBackend::RemoteEnvoy);
	}

	#[cfg(feature = "sqlite-local")]
	{
		Ok(SqliteBackend::LocalNative)
	}

	#[cfg(not(feature = "sqlite-local"))]
	{
		Err(SqliteRuntimeError::Unavailable.build())
	}
}

fn bind_param_count(params: &Option<Vec<BindParam>>) -> usize {
	params.as_ref().map_or(0, Vec::len)
}

#[cfg(feature = "sqlite-local")]
fn duration_ns(duration: std::time::Duration) -> u64 {
	duration.as_nanos().try_into().unwrap_or(u64::MAX)
}

#[cfg(feature = "sqlite-local")]
fn is_fatal_worker_error(error: &anyhow::Error) -> bool {
	error.downcast_ref::<SqliteWorkerFatalError>().is_some()
		|| error
			.downcast_ref::<sqlite_embedded::vfs::SqliteCommitIndeterminateError>()
			.is_some()
		|| error.downcast_ref::<SqliteWorkerDeadError>().is_some()
		|| error
			.downcast_ref::<SqliteWorkerCloseTimeoutError>()
			.is_some()
}

#[cfg(feature = "sqlite-local")]
fn sqlite_worker_fatal_message(error: &anyhow::Error) -> String {
	if let Some(error) = error.downcast_ref::<SqliteWorkerFatalError>() {
		return format!("sqlite fatal storage error: {}", error.message());
	}

	format!("sqlite worker failed: {error}")
}

#[cfg(feature = "sqlite-local")]
fn storage_runtime_error(storage: &sqlite_embedded::vfs::SqliteStorageError) -> anyhow::Error {
	match storage {
		sqlite_embedded::vfs::SqliteStorageError::Overloaded {
			retry_after_ms,
			message,
		} => SqliteRuntimeError::StorageOverloaded {
			retry_after_ms: *retry_after_ms,
			message: message.clone(),
		}
		.build(),
		sqlite_embedded::vfs::SqliteStorageError::Timeout { operation } => {
			SqliteRuntimeError::StorageTimeout {
				operation: operation.clone(),
			}
			.build()
		}
	}
}

/// The typed error a raw local worker error reports to its caller, for a log that runs before
/// the caller maps it: the profiled statement path keeps storage and busy errors raw.
#[cfg(feature = "sqlite-local")]
fn typed_worker_error_for_log(error: &anyhow::Error) -> Option<anyhow::Error> {
	if let Some(storage) = error.downcast_ref::<sqlite_embedded::vfs::SqliteStorageError>() {
		return Some(storage_runtime_error(storage));
	}
	error
		.downcast_ref::<SqliteWorkerBusyError>()
		.map(|_| SqliteRuntimeError::WriterBusy.build())
}

#[cfg(not(feature = "sqlite-local"))]
fn typed_worker_error_for_log(_error: &anyhow::Error) -> Option<anyhow::Error> {
	None
}

/// Whether a failed operation is a refusal the caller is expected to retry, which load makes
/// routine: one log line per refused call at error level would bury real failures.
fn is_expected_refusal(error: &RivetError) -> bool {
	error.group() == "sqlite" && matches!(error.code(), "storage_overloaded" | "writer_busy")
}

#[cfg(feature = "sqlite-local")]
fn map_local_worker_error(error: anyhow::Error) -> anyhow::Error {
	if let Some(too_large) =
		error.downcast_ref::<sqlite_embedded::vfs::SqliteTransactionTooLargeError>()
	{
		return SqliteRuntimeError::TransactionTooLarge {
			detail: too_large.to_string(),
		}
		.build();
	}

	if let Some(storage) = error.downcast_ref::<sqlite_embedded::vfs::SqliteStorageError>() {
		return storage_runtime_error(storage);
	}

	// The statement is the actor's own SQL, so SQLite's message is safe to return. The statement
	// error stays in the chain for the Actor Runtime Socket's wire mapping.
	if let Some(statement) = error.downcast_ref::<SqliteStatementError>() {
		return SqliteRuntimeError::StatementFailed {
			message: statement.detail.clone(),
			code: statement.code,
			offset: statement.offset,
		}
		.build()
		.context(SqliteStatementError {
			code: statement.code,
			statement_index: statement.statement_index,
			message: statement.message.clone(),
			detail: statement.detail.clone(),
			offset: statement.offset,
		});
	}

	if let Some(indeterminate) =
		error.downcast_ref::<sqlite_embedded::vfs::SqliteCommitIndeterminateError>()
	{
		return SqliteRuntimeError::RemoteIndeterminateResult {
			operation: indeterminate.0.clone(),
		}
		.build();
	}

	if error.downcast_ref::<SqliteWorkerBusyError>().is_some() {
		return SqliteRuntimeError::WriterBusy.build();
	}

	if error
		.downcast_ref::<SqliteWorkerOverloadedError>()
		.is_some()
	{
		return ActorLifecycle::Overloaded {
			channel: "sqlite_worker".to_string(),
			capacity: SQLITE_WORKER_QUEUE_CAPACITY,
			operation: "execute sqlite command".to_string(),
		}
		.build();
	}

	if error.downcast_ref::<SqliteWorkerClosingError>().is_some()
		|| error.downcast_ref::<SqliteWorkerDeadError>().is_some()
		|| error.downcast_ref::<SqliteWorkerFatalError>().is_some()
	{
		return SqliteRuntimeError::Closed.build();
	}

	error
}

fn protocol_bind_params(params: Vec<BindParam>) -> Vec<protocol::SqliteBindParam> {
	params.into_iter().map(protocol_bind_param).collect()
}

fn protocol_bind_param(param: BindParam) -> protocol::SqliteBindParam {
	match param {
		BindParam::Null => protocol::SqliteBindParam::SqliteValueNull,
		BindParam::Integer(value) => {
			protocol::SqliteBindParam::SqliteValueInteger(protocol::SqliteValueInteger { value })
		}
		BindParam::Float(value) => {
			protocol::SqliteBindParam::SqliteValueFloat(protocol::SqliteValueFloat {
				value: value.to_bits().to_be_bytes(),
			})
		}
		BindParam::Text(value) => {
			protocol::SqliteBindParam::SqliteValueText(protocol::SqliteValueText {
				value: value.into(),
			})
		}
		BindParam::Blob(value) => {
			protocol::SqliteBindParam::SqliteValueBlob(protocol::SqliteValueBlob {
				value: value.into(),
			})
		}
	}
}

fn query_result_from_protocol(result: protocol::SqliteQueryResult) -> QueryResult {
	QueryResult {
		columns: result
			.columns
			.into_iter()
			.map(|column| column.to_string())
			.collect(),
		rows: result
			.rows
			.into_iter()
			.map(|row| row.into_iter().map(column_value_from_protocol).collect())
			.collect(),
	}
}

fn execute_result_from_protocol(result: protocol::SqliteExecuteResult) -> ExecuteResult {
	ExecuteResult {
		columns: result
			.columns
			.into_iter()
			.map(|column| column.to_string())
			.collect(),
		rows: result
			.rows
			.into_iter()
			.map(|row| row.into_iter().map(column_value_from_protocol).collect())
			.collect(),
		changes: result.changes,
		last_insert_row_id: result.last_insert_row_id,
	}
}

fn column_value_from_protocol(value: protocol::SqliteColumnValue) -> ColumnValue {
	match value {
		protocol::SqliteColumnValue::SqliteValueNull => ColumnValue::Null,
		protocol::SqliteColumnValue::SqliteValueInteger(value) => ColumnValue::Integer(value.value),
		protocol::SqliteColumnValue::SqliteValueFloat(value) => {
			ColumnValue::Float(f64::from_bits(u64::from_be_bytes(value.value)))
		}
		protocol::SqliteColumnValue::SqliteValueText(value) => {
			ColumnValue::Text(value.value.to_string())
		}
		protocol::SqliteColumnValue::SqliteValueBlob(value) => {
			ColumnValue::Blob(value.value.to_vec())
		}
	}
}

fn remote_request_error(error: anyhow::Error) -> anyhow::Error {
	if let Some(indeterminate) = error.downcast_ref::<RemoteSqliteIndeterminateResultError>() {
		return SqliteRuntimeError::RemoteIndeterminateResult {
			operation: indeterminate.operation.to_owned(),
		}
		.build();
	}

	error
}

fn remote_sqlite_error_response(group: &str, code: &str, message: &str) -> anyhow::Error {
	if message.contains("unavailable") || message.contains("unsupported") {
		return SqliteRuntimeError::RemoteUnavailable {
			reason: format!("{group}.{code}: {message}"),
		}
		.build();
	}

	SqliteRuntimeError::RemoteExecutionFailed {
		message: format!("{group}.{code}: {message}"),
	}
	.build()
}

fn is_head_fence_mismatch_response(error: &protocol::SqliteErrorResponse) -> bool {
	is_head_fence_mismatch(&error.group, &error.code)
}
impl std::fmt::Debug for SqliteDb {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("SqliteDb")
			.field("configured", &self.handle.is_some())
			.field("actor_id", &self.actor_id)
			.finish()
	}
}

fn bind_params_from_cbor(sql: &str, params: Option<&[u8]>) -> Result<Option<Vec<BindParam>>> {
	let Some(params) = params else {
		return Ok(None);
	};
	if params.is_empty() {
		return Ok(None);
	}

	let value = ciborium::from_reader::<JsonValue, _>(Cursor::new(params))
		.context("decode sqlite bind params as cbor json")?;
	match value {
		JsonValue::Array(values) => values
			.iter()
			.map(json_to_bind_param)
			.collect::<Result<Vec<_>>>()
			.map(Some),
		JsonValue::Object(properties) => {
			let ordered_names = extract_named_sqlite_parameters(sql);
			if ordered_names.is_empty() {
				return properties
					.values()
					.map(json_to_bind_param)
					.collect::<Result<Vec<_>>>()
					.map(Some);
			}

			ordered_names
				.iter()
				.map(|name| {
					get_named_sqlite_binding(&properties, name)
						.ok_or_else(|| {
							SqliteRuntimeError::InvalidBindParameter {
								name: name.clone(),
								reason: "missing parameter".to_owned(),
							}
							.build()
						})
						.and_then(json_to_bind_param)
				})
				.collect::<Result<Vec<_>>>()
				.map(Some)
		}
		JsonValue::Null => Ok(None),
		other => Err(SqliteRuntimeError::InvalidBindParameter {
			name: "params".to_owned(),
			reason: format!("expected array or object, got {}", json_type_name(&other)),
		}
		.build()),
	}
}

fn json_to_bind_param(value: &JsonValue) -> Result<BindParam> {
	match value {
		JsonValue::Null => Ok(BindParam::Null),
		JsonValue::Bool(value) => Ok(BindParam::Integer(i64::from(*value))),
		JsonValue::Number(value) => {
			if let Some(value) = value.as_i64() {
				return Ok(BindParam::Integer(value));
			}
			if let Some(value) = value.as_u64() {
				let value = i64::try_from(value)
					.context("sqlite integer bind parameter exceeds i64 range")?;
				return Ok(BindParam::Integer(value));
			}
			value.as_f64().map(BindParam::Float).ok_or_else(|| {
				SqliteRuntimeError::InvalidBindParameter {
					name: "number".to_owned(),
					reason: "unsupported numeric value".to_owned(),
				}
				.build()
			})
		}
		JsonValue::String(value) => Ok(BindParam::Text(value.clone())),
		other => Err(SqliteRuntimeError::InvalidBindParameter {
			name: "value".to_owned(),
			reason: format!("unsupported type {}", json_type_name(other)),
		}
		.build()),
	}
}

fn sqlite_not_configured(component: &str) -> anyhow::Error {
	SqliteRuntimeError::NotConfigured {
		component: component.to_owned(),
	}
	.build()
}

fn extract_named_sqlite_parameters(sql: &str) -> Vec<String> {
	let mut ordered_names = Vec::new();
	let mut seen = HashSet::new();
	let bytes = sql.as_bytes();
	let mut idx = 0;

	while idx < bytes.len() {
		let byte = bytes[idx];
		if !matches!(byte, b':' | b'@' | b'$') {
			idx += 1;
			continue;
		}

		let start = idx;
		idx += 1;
		if idx >= bytes.len() || !is_sqlite_param_start(bytes[idx]) {
			continue;
		}
		idx += 1;
		while idx < bytes.len() && is_sqlite_param_continue(bytes[idx]) {
			idx += 1;
		}

		let name = &sql[start..idx];
		if seen.insert(name.to_owned()) {
			ordered_names.push(name.to_owned());
		}
	}

	ordered_names
}

fn is_sqlite_param_start(byte: u8) -> bool {
	byte == b'_' || byte.is_ascii_alphabetic()
}

fn is_sqlite_param_continue(byte: u8) -> bool {
	byte == b'_' || byte.is_ascii_alphanumeric()
}

fn get_named_sqlite_binding<'a>(
	bindings: &'a JsonMap<String, JsonValue>,
	name: &str,
) -> Option<&'a JsonValue> {
	if let Some(value) = bindings.get(name) {
		return Some(value);
	}

	let bare_name = name.get(1..)?;
	if let Some(value) = bindings.get(bare_name) {
		return Some(value);
	}

	for prefix in [":", "@", "$"] {
		let candidate = format!("{prefix}{bare_name}");
		if let Some(value) = bindings.get(&candidate) {
			return Some(value);
		}
	}

	None
}

fn query_result_to_json_rows(result: &QueryResult) -> JsonValue {
	JsonValue::Array(
		result
			.rows
			.iter()
			.map(|row| {
				let mut object = JsonMap::new();
				for (index, column) in result.columns.iter().enumerate() {
					let value = row
						.get(index)
						.map(column_value_to_json)
						.unwrap_or(JsonValue::Null);
					object.insert(column.clone(), value);
				}
				JsonValue::Object(object)
			})
			.collect(),
	)
}

fn column_value_to_json(value: &ColumnValue) -> JsonValue {
	match value {
		ColumnValue::Null => JsonValue::Null,
		ColumnValue::Integer(value) => JsonValue::from(*value),
		ColumnValue::Float(value) => JsonValue::from(*value),
		ColumnValue::Text(value) => JsonValue::String(value.clone()),
		ColumnValue::Blob(value) => {
			JsonValue::Array(value.iter().map(|byte| JsonValue::from(*byte)).collect())
		}
	}
}

fn encode_json_as_cbor(value: &impl Serialize) -> Result<Vec<u8>> {
	let mut encoded = Vec::new();
	ciborium::into_writer(value, &mut encoded).context("encode sqlite rows as cbor")?;
	Ok(encoded)
}

fn json_type_name(value: &JsonValue) -> &'static str {
	match value {
		JsonValue::Null => "null",
		JsonValue::Bool(_) => "boolean",
		JsonValue::Number(_) => "number",
		JsonValue::String(_) => "string",
		JsonValue::Array(_) => "array",
		JsonValue::Object(_) => "object",
	}
}
