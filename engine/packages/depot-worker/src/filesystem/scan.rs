//! Starts every SlateDB scan of a tablet's cold store.
//!
//! A scan under a prefix that an SST filter hashes skips each SST that holds no entry of the
//! prefix. Any other scan reads an index and a data block of every SST whose key range covers
//! it, a cost that grows with the tablet's sorted runs. So each scan starts here, where it
//! either names a prefix a filter hashes or gives the reason it runs without one, and the root
//! Clippy configuration refuses SlateDB's own scan methods everywhere else.
//!
//! SlateDB's scan by recency is not offered. It reads the live database instead of a snapshot,
//! takes no bounds, and yields a key's versions in the order their SSTs were written, which is
//! not sequence order once several claim logs have written one volume.

use bytes::Bytes;
use depot_fs_core::{keys::slatedb as keys, store::RowKey};
use object_store::path::Path;
use rivet_env::capabilities::slatedb::SlateDbFactory;
use rivet_keys::keys::PrefixAddress;
use slatedb::{ByteRangeBounds, DbIterator, DbReadOps, config::ScanOptions};
use std::{cell::Cell, future::Future, ops::Bound};
use uuid::Uuid;

use super::filter;
use crate::metrics;

mod sealed {
	pub(crate) trait Sealed {}
}

tokio::task_local! {
	/// SSTs opened so far by the scan that is starting on this task. SlateDB prepares every
	/// source of a scan inline in the task that starts it, and reads each SST's index once
	/// after the SST's filters did not rule it out, so the index lookups of one start are the
	/// SSTs it opened.
	static OPENED_SSTS: Cell<usize>;
}

/// Counts SST index lookups, which a database's metrics recorder saw on this task, towards the
/// scan starting on it, if one is. Lookups of point reads and compactions run outside any start
/// and are not counted.
pub(crate) fn record_index_lookups(lookups: u64) {
	let _ = OPENED_SSTS.try_with(|opened| {
		opened.set(opened.get().saturating_add(lookups as usize));
	});
}

/// Runs `start`, which starts one scan, and returns the scan with the SSTs it opened. They are
/// zero when every row in range was still in memory, and for a database opened without the
/// metrics recorder that calls [`record_index_lookups`].
async fn count_opened_ssts<F>(start: F) -> Result<(DbIterator, usize), slatedb::Error>
where
	F: Future<Output = Result<DbIterator, slatedb::Error>>,
{
	OPENED_SSTS
		.scope(Cell::new(0), async {
			let rows = start.await?;
			Ok((rows, OPENED_SSTS.with(Cell::get)))
		})
		.await
}

/// Runs `start`, which starts one scan, and records the SSTs it opened under `reason`.
async fn observe_opened_ssts<F>(reason: &str, start: F) -> Result<DbIterator, slatedb::Error>
where
	F: Future<Output = Result<DbIterator, slatedb::Error>>,
{
	let (rows, opened) = count_opened_ssts(start).await?;
	metrics::COLD_STORE_SCAN_OPENED_SSTS
		.with_label_values(&[reason])
		.observe(opened as f64);
	Ok(rows)
}

/// A scan prefix that a policy of [`filter::sst_filters`] hashes.
///
/// Only this module implements it, for the formal prefixes those policies hash, and a test
/// checks every implementation against the policies. A prefix joins by being hashed first,
/// under a new policy name: a released policy never changes what it hashes, since the SSTs
/// already written under its name answer only for the prefixes it hashed then.
pub(crate) trait FilteredPrefix: sealed::Sealed {
	/// The packed prefix the scan runs under.
	fn packed(&self) -> Bytes;
}

/// Hands `$apply` the formal prefixes an SST filter policy hashes. The implementations below
/// and the test that checks every prefix against the policies both read this one list, so a
/// prefix cannot join one without the other. Each caller builds what it needs from the list,
/// which keeps test-only items out of this module.
macro_rules! filtered_formal_prefixes {
	($apply:ident) => {
		$apply! {
			// The scope prefixes of the row policy.
			CheckpointRowsPrefix,
			ForkHoldRowsPrefix,
			CheckpointForkHoldsPrefix,
			// The prefixes of the fork policy.
			ForkPinRowsPrefix,
			DeletedIncarnationPrefix,
			// The range prefixes that the range policy hashes under any inode.
			DataPrefix,
			DirectoryRowsPrefix,
			XattrRowsPrefix,
			KvRowsPrefix,
		}
	};
}

/// Marks formal prefixes as hashed by an SST filter policy.
macro_rules! impl_filtered_formal_prefixes {
	($($prefix:ident),+ $(,)?) => {
		$(
			impl sealed::Sealed for keys::$prefix {}

			impl FilteredPrefix for keys::$prefix {
				fn packed(&self) -> Bytes {
					PrefixAddress::pack(self)
				}
			}
		)+
	};
}

filtered_formal_prefixes!(impl_filtered_formal_prefixes);

/// Marks types that hold a packed prefix an SST filter policy hashes.
macro_rules! packed_filtered_prefixes {
	($($prefix:ident),+ $(,)?) => {
		$(
			impl sealed::Sealed for $prefix {}

			impl FilteredPrefix for $prefix {
				fn packed(&self) -> Bytes {
					self.0.clone()
				}
			}
		)+
	};
}

packed_filtered_prefixes!(
	RowVersionsPrefix,
	VolumeOrphansPrefix,
	KvRangeWhiteoutsPrefix,
	VolumeKvRangeWhiteoutsPrefix,
	AnyFilteredPrefix,
);

/// The prefix of the stored versions of one row, which the row policy hashes.
pub(crate) struct RowVersionsPrefix(Bytes);

impl RowVersionsPrefix {
	pub(crate) fn new(scope: &keys::Scope, key: &RowKey) -> Self {
		Self(keys::row_prefix(scope, key))
	}
}

/// The object a volume stores its orphan and KV range whiteout rows under. The range policy
/// hashes the prefixes of those rows under this object only, so the three prefixes below are
/// built here instead of from their formal prefixes, which take any object.
const VOLUME_OBJECT: u64 = 0;

/// The prefix of a volume's orphan rows, which the range policy hashes.
pub(crate) struct VolumeOrphansPrefix(Bytes);

impl VolumeOrphansPrefix {
	pub(crate) fn new(scope: &keys::Scope) -> Self {
		let prefix = keys::OrphanRowsPrefix::new(
			scope.hash,
			scope.name.clone(),
			scope.incarnation,
			VOLUME_OBJECT,
		);
		Self(prefix.pack())
	}
}

/// The prefix of the KV range whiteout rows of one KV file, which the range policy hashes.
pub(crate) struct KvRangeWhiteoutsPrefix(Bytes);

impl KvRangeWhiteoutsPrefix {
	pub(crate) fn new(scope: &keys::Scope, ino: u64) -> Self {
		let prefix = keys::KvRangeWhiteoutRowsPrefix::new(
			scope.hash,
			scope.name.clone(),
			scope.incarnation,
			VOLUME_OBJECT,
			ino,
		);
		Self(prefix.pack())
	}
}

/// The prefix of a volume's KV range whiteout rows of every KV file, which the range policy
/// hashes.
pub(crate) struct VolumeKvRangeWhiteoutsPrefix(Bytes);

impl VolumeKvRangeWhiteoutsPrefix {
	pub(crate) fn new(scope: &keys::Scope) -> Self {
		let prefix = keys::KvRangeWhiteoutSpacePrefix::new(
			scope.hash,
			scope.name.clone(),
			scope.incarnation,
			VOLUME_OBJECT,
		);
		Self(prefix.pack())
	}
}

/// A filtered prefix of any kind, for a caller that picks its prefix at run time.
#[derive(Clone)]
pub(crate) struct AnyFilteredPrefix(Bytes);

impl AnyFilteredPrefix {
	pub(crate) fn new<P: FilteredPrefix>(prefix: &P) -> Self {
		Self(prefix.packed())
	}

	pub(crate) fn bytes(&self) -> &Bytes {
		&self.0
	}
}

/// A scan prefix picked at run time: one an SST filter hashes, or one none does with the
/// reason its scan runs without a filter.
pub(crate) enum ScanPrefix {
	Filtered(AnyFilteredPrefix),
	Unfiltered(Bytes, UnfilteredScanReason),
}

impl ScanPrefix {
	pub(crate) fn filtered<P: FilteredPrefix>(prefix: &P) -> Self {
		Self::Filtered(AnyFilteredPrefix::new(prefix))
	}

	pub(crate) fn bytes(&self) -> &Bytes {
		match self {
			Self::Filtered(prefix) => prefix.bytes(),
			Self::Unfiltered(prefix, _) => prefix,
		}
	}

	/// Starts a scan of `source` under this prefix within `subrange`, which is relative to it.
	pub(crate) async fn scan<S, T>(
		&self,
		source: &S,
		subrange: T,
		options: &ScanOptions,
	) -> Result<DbIterator, slatedb::Error>
	where
		S: DbReadOps + Sync,
		T: ByteRangeBounds + Send,
	{
		match self {
			Self::Filtered(prefix) => scan_filtered(source, prefix, subrange, options).await,
			Self::Unfiltered(prefix, reason) => {
				scan_unfiltered(source, prefix.clone(), subrange, options, *reason).await
			}
		}
	}
}

/// Why a scan runs under a prefix or range that no SST filter hashes. Every such scan is one
/// of these, so a new kind of unfiltered scan is a reviewed variant here and never a default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UnfilteredScanReason {
	/// An operator's repair read: a page of repair audits or of repair diagnostics.
	Repair,
	/// The compaction scheduler's probe of a volume incarnation for deletes a merge can drop.
	Compaction,
	/// A page of a tablet-wide work index, which the maintainer reads to find its durable work
	/// when it starts or takes over: due alarms, pending sweeps and pending fork checks.
	StartupCatalog,
	/// A page of one volume key's pending rows, which the maintainer reads again after a store
	/// write that touched them.
	PendingWork,
	/// A read of every row of a volume layer or of its chunks, as fork materialization and
	/// rollback planning do.
	BulkExport,
	/// A page of every metadata row of a volume layer, which a fork's child reads through its
	/// base and a group acquire reads inline.
	LayerMetadata,
	/// A page of the alarms or pending work that the child of an older split imports from the
	/// checkpoint its parent retained.
	SplitImport,
	/// A read of every metadata row of one inode, as removing the inode does.
	InodeRows,
	/// A page of a volume key's checkpoints across its incarnations.
	CheckpointList,
	/// The sweep of a deleted volume incarnation's rows.
	Sweep,
}

impl UnfilteredScanReason {
	fn label(self) -> &'static str {
		match self {
			Self::Repair => "repair",
			Self::Compaction => "compaction",
			Self::StartupCatalog => "startup_catalog",
			Self::PendingWork => "pending_work",
			Self::BulkExport => "bulk_export",
			Self::LayerMetadata => "layer_metadata",
			Self::SplitImport => "split_import",
			Self::InodeRows => "inode_rows",
			Self::CheckpointList => "checkpoint_list",
			Self::Sweep => "sweep",
		}
	}
}

/// The reason label of a scan that an SST filter answers, beside the labels of
/// [`UnfilteredScanReason`].
const FILTERED_SCAN: &str = "filtered";

/// Scans the entries of `prefix` within `subrange`, which is relative to the prefix. An SST
/// filter answers the scan, so it reads only SSTs that may hold an entry of the prefix.
#[allow(
	clippy::disallowed_methods,
	reason = "this module is where cold-store scans start"
)]
pub(crate) async fn scan_filtered<S, P, T>(
	source: &S,
	prefix: &P,
	subrange: T,
	options: &ScanOptions,
) -> Result<DbIterator, slatedb::Error>
where
	S: DbReadOps + Sync,
	P: FilteredPrefix + Sync,
	T: ByteRangeBounds + Send,
{
	let prefix = prefix.packed();
	debug_assert!(
		filter::answers_scan_prefix(&prefix),
		"no SST filter policy hashes this scan prefix; start the scan with scan_unfiltered and a reason"
	);
	observe_opened_ssts(
		FILTERED_SCAN,
		source.scan_prefix_with_options(prefix, subrange, options),
	)
	.await
}

/// Scans the entries of `prefix` within `subrange`, which is relative to the prefix, under a
/// prefix no SST filter hashes. The scan reads every SST whose key range covers it, so it is
/// counted under `reason`.
#[allow(
	clippy::disallowed_methods,
	reason = "this module is where cold-store scans start"
)]
pub(crate) async fn scan_unfiltered<S, T>(
	source: &S,
	prefix: Bytes,
	subrange: T,
	options: &ScanOptions,
	reason: UnfilteredScanReason,
) -> Result<DbIterator, slatedb::Error>
where
	S: DbReadOps + Sync,
	T: ByteRangeBounds + Send,
{
	metrics::COLD_STORE_UNFILTERED_SCANS
		.with_label_values(&[reason.label()])
		.inc();
	observe_opened_ssts(
		reason.label(),
		source.scan_prefix_with_options(prefix, subrange, options),
	)
	.await
}

/// Scans the entries of the key range `range`, which is not one prefix, so no SST filter can
/// answer it. The scan reads every SST whose key range covers it, so it is counted under
/// `reason`.
#[allow(
	clippy::disallowed_methods,
	reason = "this module is where cold-store scans start"
)]
pub(crate) async fn scan_range_unfiltered<S, T>(
	source: &S,
	range: T,
	options: &ScanOptions,
	reason: UnfilteredScanReason,
) -> Result<DbIterator, slatedb::Error>
where
	S: DbReadOps + Sync,
	T: ByteRangeBounds + Send,
{
	metrics::COLD_STORE_UNFILTERED_SCANS
		.with_label_values(&[reason.label()])
		.inc();
	observe_opened_ssts(reason.label(), source.scan_with_options(range, options)).await
}

/// Reads a page of at most `limit` entries of the key range `range` from a retained checkpoint
/// of the tablet database at `path`, with the SST filter policies its writer used. A range is
/// not one prefix, so no SST filter answers it, and the read is counted under `reason`.
#[allow(
	clippy::disallowed_methods,
	reason = "this module is where cold-store scans start"
)]
pub(crate) async fn checkpoint_page_unfiltered(
	factory: &dyn SlateDbFactory,
	path: Path,
	checkpoint: Uuid,
	manifest: u64,
	range: (Bound<Bytes>, Bound<Bytes>),
	limit: usize,
	reason: UnfilteredScanReason,
) -> anyhow::Result<Vec<(Bytes, Bytes)>> {
	metrics::COLD_STORE_UNFILTERED_SCANS
		.with_label_values(&[reason.label()])
		.inc();
	factory
		.checkpoint_page(
			path,
			checkpoint,
			manifest,
			range,
			limit,
			filter::sst_filters(),
		)
		.await
}

/// Reads the entry at `key` from a retained checkpoint of the tablet database at `path`, with
/// the SST filter policies its writer used. A read of one key is answered by the whole-key SST
/// filter, so it reads only SSTs that may hold the key.
#[allow(
	clippy::disallowed_methods,
	reason = "this module is where cold-store scans start"
)]
pub(crate) async fn checkpoint_entry(
	factory: &dyn SlateDbFactory,
	path: Path,
	checkpoint: Uuid,
	manifest: u64,
	key: Bytes,
) -> anyhow::Result<Option<Bytes>> {
	let only_key = (Bound::Included(key.clone()), Bound::Included(key.clone()));
	let entries = factory
		.checkpoint_page(
			path,
			checkpoint,
			manifest,
			only_key,
			1,
			filter::sst_filters(),
		)
		.await?;
	Ok(entries
		.into_iter()
		.find(|(found, _)| *found == key)
		.map(|(_, value)| value))
}
