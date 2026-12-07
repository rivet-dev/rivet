//! Synchronous SQLite calls for foreign runtimes whose host thread runs user code.
//!
//! A synchronous call blocks its caller, so it only runs where writes never wait on the network:
//! - The actor must opt into deferred commits. A write then commits locally and returns. A write
//!   while storage is too far behind fails with `sqlite.storage_overloaded` instead of waiting.
//!   A cold page read can still wait on depot.
//! - A synchronous call never waits behind other work. It fails fast with the retryable
//!   `sqlite.writer_busy` while a transaction is open or waiting for the writer, including an
//!   internal one such as a state save, or while a statement on the database is queued or
//!   running. Either may wait on storage for as long as storage is behind. When that statement
//!   is itself waiting for earlier commits to flush, the call fails with
//!   `sqlite.storage_overloaded` instead. A host-thread transaction also could only finish on
//!   the blocked thread. A `ROLLBACK` is never refused, because it cannot wait on storage.
//! - A synchronous statement on an idle database runs SQLite on the calling thread. Otherwise it
//!   queues for a pool thread like an asynchronous one and the caller blocks until it finishes.
//!
//! On wasm the database is remote. A synchronous call there sends its request on the guest's
//! synchronous socket and polls only Rust SQL until the reply arrives. A remote commit is durable
//! when its reply arrives, so its commit ticket is always 0. A call refused with
//! `sqlite.writer_busy` there succeeds only after the caller yields to the event loop, because
//! only the event loop delivers the earlier reply it waited behind.

use std::future::Future;
use std::time::Duration;

use anyhow::Result;

use super::{BindParam, ExecuteResult, QueryResult, SqliteDb, SqliteTransaction};
use crate::error::SqliteRuntimeError;
#[cfg(feature = "sqlite-local")]
use crate::telemetry::SqliteOperation;
#[cfg(feature = "sqlite-local")]
use sqlite_embedded::{database::InlineExecution, vfs::SqliteOperationProfile};

/// What [`SqliteDb::try_execute_inline`] did with a synchronous statement.
#[cfg(feature = "sqlite-local")]
enum InlineExecute {
	/// It ran on the calling thread, or was refused as the queued path refuses it.
	Done(Result<ExecuteResult>),
	/// It must queue for a pool thread.
	Queue(String, Option<Vec<BindParam>>),
}

/// How a native database ended. A ticket at or below `commit_seq` was durable when it closed,
/// unless the close left `flush_error`.
#[cfg(feature = "sqlite-local")]
#[derive(Clone)]
pub(super) struct ClosedDatabase {
	pub(super) commit_seq: u64,
	pub(super) flush_error: Option<sqlite_embedded::vfs::FlushError>,
}

impl SqliteDb {
	/// Returns a handle for code that runs on a foreign runtime's host thread. Transactions
	/// begun through it count as host-thread transactions, which synchronous calls never wait
	/// for.
	pub fn for_host_thread(&self) -> Self {
		let mut db = self.clone();
		db.host_thread = true;
		db
	}

	pub(super) fn for_sync_call(&self) -> Self {
		let mut db = self.clone();
		db.sync_call = true;
		db
	}

	pub fn execute_sync(
		&self,
		sql: impl Into<String>,
		params: Option<Vec<BindParam>>,
	) -> Result<ExecuteResult> {
		self.ensure_sync_supported()?;
		self.ensure_no_host_thread_transaction()?;
		let db = self.for_sync_call();
		let sql = sql.into();
		#[cfg(feature = "sqlite-local")]
		{
			// The queued path's caller checks run first, so a statement runs here only where it
			// could also queue.
			sync_caller_runtime()?;
			// One span covers the statement wherever it runs.
			return db.traced_sync(SqliteOperation::Execute, || {
				match db.try_execute_inline(sql, params) {
					InlineExecute::Done(result) => result.map_err(super::map_local_worker_error),
					InlineExecute::Queue(sql, params) => {
						self.wait_sync(async { db.execute_untraced(sql, params).await })
					}
				}
			});
		}
		#[cfg(not(feature = "sqlite-local"))]
		self.wait_sync(async move { db.execute(sql, params).await })
	}

	/// Runs a synchronous statement on the calling thread when nothing it would wait for is in
	/// the way: no staged bootstrap to commit, no transaction holding the writer gate, and an idle
	/// connection. The statement then skips the handoff to a pool thread and back, which the
	/// blocked caller would only wait on. It is admitted, refused, profiled and logged as on the
	/// queued path, inside the span the caller opened. Otherwise the statement comes back to
	/// queue as before.
	#[cfg(feature = "sqlite-local")]
	fn try_execute_inline(&self, sql: String, params: Option<Vec<BindParam>>) -> InlineExecute {
		// The bootstrap commits in a transaction of its own first, which may wait on storage.
		if self.has_deferred_bootstrap() {
			return InlineExecute::Queue(sql, params);
		}
		let Ok(native_db) = self.statement_db_handle() else {
			return InlineExecute::Queue(sql, params);
		};

		let started_at = crate::time::Instant::now();
		let binding_count = super::bind_param_count(&params);
		let guard = match self.try_begin_admitted_operation_now() {
			Ok(Some(guard)) => guard,
			Ok(None) => return InlineExecute::Queue(sql, params),
			// Refused without waiting, as the queued path refuses it.
			Err(error) => {
				let result = self.finish_inline(&sql, binding_count, started_at, Err(error), None);
				return InlineExecute::Done(result);
			}
		};

		let sql_for_log = sql.clone();
		let executed = native_db.try_execute_inline(sql, params);
		drop(guard);
		match executed {
			InlineExecution::Done(executed) => {
				let (result, profile) = match self.map_local_worker_profiled(executed) {
					Ok(reply) => (reply.result, Some(reply.profile)),
					Err(error) => (Err(error), None),
				};
				let result =
					self.finish_inline(&sql_for_log, binding_count, started_at, result, profile);
				InlineExecute::Done(result)
			}
			InlineExecution::Queue(sql, params) => InlineExecute::Queue(sql, params),
		}
	}

	/// Profiles and logs a statement that ran or was refused on the calling thread, as
	/// `execute_untraced` does for a queued one.
	#[cfg(feature = "sqlite-local")]
	fn finish_inline(
		&self,
		sql: &str,
		binding_count: usize,
		started_at: crate::time::Instant,
		result: Result<ExecuteResult>,
		profile: Option<SqliteOperationProfile>,
	) -> Result<ExecuteResult> {
		// Admission never waits here, so the statement's whole time is its own.
		self.observe_statement_profile(
			sql,
			started_at,
			Duration::ZERO,
			profile,
			if result.is_ok() { "success" } else { "error" },
			"autocommit",
		);
		self.finish_operation("execute", sql, binding_count, result)
	}

	pub fn exec_sync(&self, sql: impl Into<String>) -> Result<QueryResult> {
		self.ensure_sync_supported()?;
		self.ensure_no_host_thread_transaction()?;
		let db = self.for_sync_call();
		let sql = sql.into();
		self.wait_sync(async move { db.exec(sql).await })
	}

	/// Begins a host-thread transaction. Its synchronous methods (`execute_sync`, `exec_sync`,
	/// `commit_sync`, `rollback_sync`) never wait on storage; its asynchronous `commit()` waits
	/// on the worker for deferred backlog room without blocking the host thread. If left open, it
	/// rolls back at its timeout.
	pub fn begin_transaction_sync(
		&self,
		name: Option<String>,
		timeout: Option<Duration>,
	) -> Result<SqliteTransaction> {
		self.ensure_sync_supported()?;
		self.ensure_no_host_thread_transaction()?;
		let db = self.for_host_thread().for_sync_call();
		self.wait_sync(async move { db.begin_named_transaction(name.as_deref(), timeout).await })
	}

	/// Returns the ticket of the latest local commit in this generation. Pass it to
	/// `when_durable` to wait until that commit and every earlier one reach depot.
	pub fn commit_ticket(&self) -> u64 {
		#[cfg(feature = "sqlite-local")]
		{
			if let Some(native_db) = self.db.lock().as_ref() {
				return native_db.commit_seq();
			}
			self.closed_db
				.lock()
				.as_ref()
				.map_or(0, |closed| closed.commit_seq)
		}
		#[cfg(not(feature = "sqlite-local"))]
		{
			0
		}
	}

	/// Resolves once the commit `ticket` names is durable. Rejects with
	/// `sqlite.durability_failed` once the generation's database broke, even for a ticket that
	/// was already durable, because the generation is stopping.
	pub async fn when_durable(&self, ticket: u64) -> Result<()> {
		if self.backend() == super::SqliteBackend::RemoteEnvoy {
			return self.remote_when_durable(ticket);
		}
		#[cfg(feature = "sqlite-local")]
		{
			use sqlite_embedded::vfs::FlushError;

			let Some(native_db) = self.db.lock().as_ref().cloned() else {
				return self.closed_outcome(ticket);
			};
			native_db
				.wait_for_flush(ticket)
				.await
				.map_err(|error| match error {
					FlushError::InvalidSequence { requested, current } => {
						SqliteRuntimeError::InvalidCommitTicket {
							ticket: requested,
							current,
						}
						.build()
					}
					FlushError::RetryDeadlineExceeded { .. }
					| FlushError::HeadDiverged { .. }
					| FlushError::Aborted(_)
					| FlushError::Fenced(_) => SqliteRuntimeError::DurabilityFailed {
						message: error.to_string(),
					}
					.build(),
				})
		}
		#[cfg(not(feature = "sqlite-local"))]
		{
			let _ = ticket;
			Err(sync_unsupported("this build has no local SQLite"))
		}
	}

	/// Every remote commit was durable when its reply arrived, so the only ticket is 0. It still
	/// rejects once the generation was aborted, because the actor is restarting.
	fn remote_when_durable(&self, ticket: u64) -> Result<()> {
		if ticket != 0 {
			return Err(SqliteRuntimeError::InvalidCommitTicket { ticket, current: 0 }.build());
		}
		if self.generation_failed() {
			return Err(SqliteRuntimeError::DurabilityFailed {
				message: "the actor's generation was aborted".to_owned(),
			}
			.build());
		}
		Ok(())
	}

	/// Answers for a ticket once the database closed, from how the close ended.
	#[cfg(feature = "sqlite-local")]
	fn closed_outcome(&self, ticket: u64) -> Result<()> {
		let closed = self.closed_db.lock().clone();
		match closed {
			Some(ClosedDatabase {
				flush_error: Some(error),
				..
			}) => Err(SqliteRuntimeError::DurabilityFailed {
				message: error.to_string(),
			}
			.build()),
			Some(ClosedDatabase { commit_seq, .. }) if ticket <= commit_seq => Ok(()),
			None if ticket == 0 => Ok(()),
			closed => Err(SqliteRuntimeError::InvalidCommitTicket {
				ticket,
				current: closed.map_or(0, |closed| closed.commit_seq),
			}
			.build()),
		}
	}

	pub(super) fn ensure_sync_supported(&self) -> Result<()> {
		#[cfg(feature = "sqlite-local")]
		{
			if self.backend() != super::SqliteBackend::LocalNative {
				return Err(sync_unsupported("the actor uses remote SQLite"));
			}
			let Some(native_db) = self.db.lock().as_ref().cloned() else {
				return Err(sync_unsupported("the database is not open"));
			};
			if native_db.commit_mode() != sqlite_embedded::vfs::CommitMode::Deferred {
				return Err(sync_unsupported(
					"the actor did not opt into deferred commits, so a write would wait on the network",
				));
			}
			// A runtime task that blocks on another runtime task can starve the runtime.
			if tokio::task::try_id().is_some() {
				return Err(sync_unsupported(
					"the caller is an asynchronous runtime task",
				));
			}
			Ok(())
		}
		#[cfg(all(target_arch = "wasm32", feature = "wasm-runtime"))]
		{
			// As natively, only an embedder that holds output on `when_durable` gets
			// synchronous calls.
			if !self.deferred_commits {
				return Err(sync_unsupported(
					"the actor did not opt into deferred commits",
				));
			}
			if !self.handle()?.supports_synchronous_sqlite() {
				return Err(sync_unsupported(
					"the wasm socket to the engine cannot send synchronously",
				));
			}
			Ok(())
		}
		#[cfg(not(any(
			feature = "sqlite-local",
			all(target_arch = "wasm32", feature = "wasm-runtime")
		)))]
		{
			Err(sync_unsupported("this build has no local SQLite"))
		}
	}

	fn ensure_no_host_thread_transaction(&self) -> Result<()> {
		if self.transaction_coordinator.host_thread_lease_count() > 0 {
			return Err(SqliteRuntimeError::WriterBusy.build());
		}
		Ok(())
	}
}

impl SqliteTransaction {
	pub fn execute_sync(
		&self,
		sql: impl Into<String>,
		params: Option<Vec<BindParam>>,
	) -> Result<ExecuteResult> {
		self.db.ensure_sync_supported()?;
		let transaction = self.for_sync_call();
		let sql = sql.into();
		self.db
			.wait_sync(async move { transaction.execute(sql, params).await })
	}

	pub fn exec_sync(&self, sql: impl Into<String>) -> Result<QueryResult> {
		self.db.ensure_sync_supported()?;
		let transaction = self.for_sync_call();
		let sql = sql.into();
		self.db
			.wait_sync(async move { transaction.exec(sql).await })
	}

	pub fn commit_sync(&self) -> Result<()> {
		self.db.ensure_sync_supported()?;
		let transaction = self.for_sync_call();
		self.db.wait_sync(async move { transaction.commit().await })
	}

	pub fn rollback_sync(&self) -> Result<()> {
		self.db.ensure_sync_supported()?;
		let transaction = self.for_sync_call();
		self.db
			.wait_sync_rollback(async move { transaction.rollback().await })
	}
}

impl SqliteDb {
	/// Drives `future` to completion on the calling thread. Natively the caller must be a thread
	/// that entered the runtime, not one of its tasks, because blocking a runtime task could stall
	/// the work the future waits on.
	#[cfg(feature = "sqlite-local")]
	fn wait_sync<T, F>(&self, future: F) -> Result<T>
	where
		F: Future<Output = Result<T>>,
	{
		let runtime = sync_caller_runtime()?;
		// The profiled statement path leaves worker errors raw; a synchronous caller gets the
		// typed error, such as the retryable `sqlite.storage_overloaded`.
		runtime
			.block_on(future)
			.map_err(super::map_local_worker_error)
	}

	#[cfg(all(target_arch = "wasm32", feature = "wasm-runtime"))]
	fn wait_sync<T, F>(&self, future: F) -> Result<T>
	where
		F: Future<Output = Result<T>>,
	{
		self.run_synchronous(future, true)
	}

	/// Like `wait_sync`, but never refused for work ahead, because a `ROLLBACK` cannot wait on
	/// storage.
	#[cfg(all(target_arch = "wasm32", feature = "wasm-runtime"))]
	fn wait_sync_rollback<T, F>(&self, future: F) -> Result<T>
	where
		F: Future<Output = Result<T>>,
	{
		self.run_synchronous(future, false)
	}

	#[cfg(not(all(target_arch = "wasm32", feature = "wasm-runtime")))]
	fn wait_sync_rollback<T, F>(&self, future: F) -> Result<T>
	where
		F: Future<Output = Result<T>>,
	{
		self.wait_sync(future)
	}

	#[cfg(not(any(
		feature = "sqlite-local",
		all(target_arch = "wasm32", feature = "wasm-runtime")
	)))]
	fn wait_sync<T, F>(&self, _future: F) -> Result<T>
	where
		F: Future<Output = Result<T>>,
	{
		Err(sync_unsupported("this build has no local SQLite"))
	}
}

/// Checks that the calling thread may block on a synchronous call and returns the runtime it
/// entered. Tokio's public API cannot tell a thread that only entered the runtime from one inside
/// a root `block_on`; a synchronous call there is unsupported and fails on either path.
#[cfg(feature = "sqlite-local")]
fn sync_caller_runtime() -> Result<tokio::runtime::Handle> {
	if tokio::task::try_id().is_some() {
		return Err(sync_unsupported(
			"the caller is an asynchronous runtime task",
		));
	}
	tokio::runtime::Handle::try_current()
		.map_err(|_| sync_unsupported("the calling thread has no runtime"))
}

fn sync_unsupported(reason: &str) -> anyhow::Error {
	SqliteRuntimeError::SyncUnsupported {
		reason: reason.to_owned(),
	}
	.build()
}
