//! Prepared statements kept per connection, so a repeated statement skips parsing and planning.
//!
//! A statement is taken out of the cache while it runs and goes back only after it is reset
//! with its bindings cleared, so a cached statement never holds a read transaction open or
//! carries values into its next run. A statement whose run failed is finalized instead.
//! SQLite prepares a cached statement again inside `sqlite3_step` when the schema changed.

use std::num::NonZeroUsize;

use libsqlite3_sys::{sqlite3_clear_bindings, sqlite3_finalize, sqlite3_reset, sqlite3_stmt};
use lru::LruCache;

/// Statements cached per connection. Each costs a few KiB of SQLite heap, and every open
/// actor database has its own cache, so the cap stays small.
const STATEMENT_CACHE_CAPACITY: NonZeroUsize = NonZeroUsize::new(16).unwrap();

/// A prepared statement this crate owns. It is finalized on drop.
pub(crate) struct PreparedStatement {
	stmt: *mut sqlite3_stmt,
	/// Whether the statement is an in-place `VACUUM`, which is checked against the commit
	/// page cap on every run.
	pub(crate) in_place_vacuum: bool,
}

impl PreparedStatement {
	/// Takes ownership of `stmt`, a non-null statement prepared on the connection that will
	/// run it.
	pub(crate) fn new(stmt: *mut sqlite3_stmt, in_place_vacuum: bool) -> Self {
		Self {
			stmt,
			in_place_vacuum,
		}
	}

	pub(crate) fn as_ptr(&self) -> *mut sqlite3_stmt {
		self.stmt
	}

	/// Ends the statement's run, releasing any read transaction it holds, and clears its
	/// bindings so the next run starts like a freshly prepared statement.
	fn reset(&self) {
		// SAFETY: the statement is live and owned by this value. Reset reports the run's
		// error again, which the run already reported, so its result is ignored.
		unsafe {
			sqlite3_reset(self.stmt);
			sqlite3_clear_bindings(self.stmt);
		}
	}
}

impl Drop for PreparedStatement {
	fn drop(&mut self) {
		// SAFETY: the statement is live, owned by this value and used by no one else.
		unsafe {
			sqlite3_finalize(self.stmt);
		}
	}
}

/// Prepared statements of one connection, keyed by their SQL text, least recently used first
/// out. Every statement must be dropped before the connection closes.
pub(crate) struct StatementCache {
	statements: LruCache<String, PreparedStatement>,
}

// SAFETY: the statements belong to one connection and only the thread that currently owns that
// connection uses them, the same rule that lets the connection itself move between threads.
unsafe impl Send for StatementCache {}

impl StatementCache {
	pub(crate) fn new() -> Self {
		Self {
			statements: LruCache::new(STATEMENT_CACHE_CAPACITY),
		}
	}

	/// Takes the statement cached for `sql` out of the cache, with its key.
	pub(crate) fn take(&mut self, sql: &str) -> Option<(String, PreparedStatement)> {
		self.statements.pop_entry(sql)
	}

	/// Resets `statement` and caches it for `sql`, finalizing the least recently used one when
	/// the cache is full.
	pub(crate) fn put(&mut self, sql: String, statement: PreparedStatement) {
		statement.reset();
		self.statements.push(sql, statement);
	}

	/// Finalizes every cached statement.
	pub(crate) fn clear(&mut self) {
		self.statements.clear();
	}
}

/// A statement taken out of a cache for one run. Dropping it resets the statement and returns
/// it to the cache when the run succeeded, or finalizes it otherwise, also when the run
/// unwinds.
pub(crate) struct LeasedStatement<'a> {
	cache: &'a mut StatementCache,
	entry: Option<(String, PreparedStatement)>,
	succeeded: bool,
}

impl<'a> LeasedStatement<'a> {
	pub(crate) fn new(
		cache: &'a mut StatementCache,
		sql: String,
		statement: PreparedStatement,
	) -> Self {
		Self {
			cache,
			entry: Some((sql, statement)),
			succeeded: false,
		}
	}

	pub(crate) fn statement(&self) -> &PreparedStatement {
		let (_, statement) = self
			.entry
			.as_ref()
			.expect("a leased statement holds its entry until drop");
		statement
	}

	/// Marks the run successful, so the statement goes back to the cache.
	pub(crate) fn succeeded(&mut self) {
		self.succeeded = true;
	}
}

impl Drop for LeasedStatement<'_> {
	fn drop(&mut self) {
		let Some((sql, statement)) = self.entry.take() else {
			return;
		};
		if self.succeeded {
			self.cache.put(sql, statement);
		}
	}
}
