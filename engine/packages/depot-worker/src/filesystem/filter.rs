//! Per-compaction version retention, including checkpoint and active-session pins.
//!
//! Every pin is a cut over the volume's claim logs, and the cold position is one per log. A
//! row's versions are keyed by sequence alone and reach the filter newest first, so the filter
//! evaluates each pinned cut against the row's versions as they pass: a pin keeps the first
//! version inside it, and nothing older of that row for that pin. With one claim log this is
//! the scalar rule, and it stays right when a row's versions come from several logs, where a
//! per-log rule would drop the version a pin still returns.

pub use super::compaction::{CleanupBudget, CleanupLimits, Reclamation, ReclamationProbe};
use super::{
	compaction::MergeAdmission,
	compaction_budget::{CompactionBudget, CompactionPermit, TabletCompactions},
};
use async_trait::async_trait;
use depot_fs_core::keys::slatedb::{
	Scope, decode_key, deleted_incarnation_prefix_len, fork_pin_prefix_len, range_prefix_len,
	row_stamp, scope_hold_prefix_len, versioned_row_prefix_len,
};
use parking_lot::Mutex;
use rivet_data::{
	ROOT_CLAIM_LOG,
	generated::{shared_depot_fs_v2::FsCut, shared_depot_types_v1::VolumeLogPosition},
};
use rivet_env::{Clock, capabilities::slatedb::StoragePolicy};
use rivet_keys::keys::{KeyAddress, PrefixAddress};
use slatedb::{
	CompactionFilter, CompactionFilterDecision as Decision, CompactionFilterError,
	CompactionFilterSupplier, CompactionJobContext, RowEntry, ValueDeletable,
};
use std::{
	collections::{BTreeMap, BTreeSet},
	sync::Arc,
};

/// A pinned cut: the sequence each claim log is read at. A version is inside the pin when
/// the pin names its log and the version is at or below that log's sequence; a version of a
/// log the pin does not name is invisible at it.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct PinnedCut(pub BTreeMap<u16, u64>);

impl PinnedCut {
	/// A pin over claim log 0 alone: every pin of a volume with one claim.
	pub fn single(seq: u64) -> Self {
		Self(BTreeMap::from([(ROOT_CLAIM_LOG, seq)]))
	}

	/// The pin of a stored cut.
	pub fn from_cut(cut: &FsCut) -> Self {
		Self(
			cut.logs
				.iter()
				.map(|log| (log.claim_log, log.position.volume_seq))
				.collect(),
		)
	}

	/// Whether the version at `seq` written by `claim_log` is inside the pin.
	pub fn contains(&self, claim_log: u16, seq: u64) -> bool {
		self.0.get(&claim_log).is_some_and(|at| seq <= *at)
	}

	/// The sequence the pin reads claim log 0 at, if it names it.
	pub fn root_seq(&self) -> Option<u64> {
		self.0.get(&ROOT_CLAIM_LOG).copied()
	}
}

/// Unknown incarnations are retained in full until their record and holds have
/// been loaded. Catalog updates occur only after the corresponding store work.
#[derive(Clone, Debug, Default)]
pub struct Retention {
	/// Per claim log, the sequence through which its entries are cold. A log absent here has
	/// nothing cold, so every version it wrote is kept.
	pub cold: PerLog<u64>,
	/// Per claim log, the completed resolver boundary; open transactions prevent publishing a
	/// later cold record of that log.
	pub apply_cold: PerLog<VolumeLogPosition>,
	/// Internal SlateDB sequence covering the cold record and preceding writes.
	/// None conservatively prevents newest-tombstone removal.
	///
	/// The ordinary pass publishes the manifest's sequence after flushing.
	/// An on-demand load uses its snapshot sequence, which also covers staged
	/// writes that may still be waiting for a flush.
	pub cold_barrier: Option<u64>,
	/// The cuts checkpoints and fork holds pin.
	pub pins: BTreeSet<PinnedCut>,
	/// A missing child chunk falls through to these bases. Its Deleted row must
	/// continue masking them even when compaction reaches the oldest sorted run.
	pub has_base: bool,
	/// Session ID to the cut it reads at and its expiry in boot milliseconds.
	pub sessions: BTreeMap<uuid::Uuid, (PinnedCut, u64)>,
	/// Bumped each time the scope's checkpoints are loaded into the catalog. A flush
	/// that computed retention from an older snapshot recomputes it when this moved.
	pub loads: u64,
}

impl Retention {
	/// The sequence through which `claim_log`'s entries are cold, or nothing for a log the
	/// catalog does not know.
	pub fn cold_of(&self, claim_log: u16) -> u64 {
		self.cold.get(claim_log).copied().unwrap_or(0)
	}

	pub(super) fn has_cold(&self) -> bool {
		match &self.cold {
			PerLog::Empty => false,
			PerLog::Root(seq) => *seq > 0,
			PerLog::Logs(logs) => logs.values().any(|seq| *seq > 0),
		}
	}

	/// Only the root record describes the base shared by the claim logs.
	pub(super) fn knows_base(&self) -> bool {
		self.cold.get(ROOT_CLAIM_LOG).is_some()
	}

	pub(super) fn permits_delete(&self, claim_log: u16, seq: u64) -> bool {
		self.knows_base()
			&& !self.has_base
			&& self.pins.iter().all(|pin| pin.contains(claim_log, seq))
	}

	/// The lowest position shared by every durable pin, if there are any.
	fn durable_pin(&self) -> Option<PerLog<u64>> {
		let first = self.pins.first()?;
		let mut common = PerLog::Empty;
		for (&log, &seq) in &first.0 {
			if let Some(seq) = self
				.pins
				.iter()
				.skip(1)
				.try_fold(seq, |seq, pin| pin.0.get(&log).map(|&at| seq.min(at)))
			{
				common.insert(log, seq);
			}
		}
		Some(common)
	}

	/// Whether a checkpoint or fork hold pins claim log 0 exactly at `seq`.
	pub fn pins_root_at(&self, seq: u64) -> bool {
		self.pins.iter().any(|pin| pin.root_seq() == Some(seq))
	}
}

pub type Catalog = Arc<Mutex<BTreeMap<Scope, Retention>>>;

/// One value per claim log. Nearly every volume has one claim and only ever writes claim log
/// 0, so that log's value is held inline and a map is built only once a second log appears.
/// The catalog holds one of these per loaded or applied scope, so the inline form keeps a
/// scope's entry small.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PerLog<T> {
	Empty,
	Root(T),
	Logs(BTreeMap<u16, T>),
}

impl<T> Default for PerLog<T> {
	fn default() -> Self {
		PerLog::Empty
	}
}

impl<T> PerLog<T> {
	pub fn get(&self, claim_log: u16) -> Option<&T> {
		match self {
			PerLog::Empty => None,
			PerLog::Root(value) => match claim_log == ROOT_CLAIM_LOG {
				true => Some(value),
				false => None,
			},
			PerLog::Logs(values) => values.get(&claim_log),
		}
	}

	pub fn insert(&mut self, claim_log: u16, value: T) {
		match (std::mem::take(self), claim_log == ROOT_CLAIM_LOG) {
			(PerLog::Empty | PerLog::Root(_), true) => *self = PerLog::Root(value),
			(PerLog::Empty, false) => *self = PerLog::Logs(BTreeMap::from([(claim_log, value)])),
			(PerLog::Root(root), false) => {
				*self = PerLog::Logs(BTreeMap::from([(ROOT_CLAIM_LOG, root), (claim_log, value)]))
			}
			(PerLog::Logs(mut values), true | false) => {
				values.insert(claim_log, value);
				*self = PerLog::Logs(values);
			}
		}
	}
}

pub struct VersionFilterSupplier {
	pub catalog: Catalog,
	pub clock: Arc<dyn Clock>,
	pub hash_range: Option<depot_types::PartitionKeyHashRange>,
	reclamation: Arc<Reclamation>,
	compactions: Arc<TabletCompactions>,
}

impl VersionFilterSupplier {
	pub fn new(
		catalog: Catalog,
		clock: Arc<dyn Clock>,
		hash_range: Option<depot_types::PartitionKeyHashRange>,
	) -> Self {
		Self {
			catalog,
			clock,
			hash_range,
			reclamation: Arc::new(Reclamation::default()),
			compactions: Arc::new(TabletCompactions::default()),
		}
	}
}

#[async_trait]
impl CompactionFilterSupplier for VersionFilterSupplier {
	fn requires_full_input(&self) -> bool {
		true
	}
	/// Admits the compaction and builds its filter, which holds the permits until the job ends.
	///
	/// A job may wait here for as long as it takes. SlateDB's worker refreshes the claim of a
	/// job from its own heartbeat whatever the job is doing, and puts no timeout on creating a
	/// filter, so a waiting job is neither failed nor started a second time.
	async fn create_compaction_filter(
		&self,
		context: &CompactionJobContext,
	) -> Result<Box<dyn CompactionFilter>, CompactionFilterError> {
		let (reclaim_permit, reclaim_complete_input_through) =
			match self.reclamation.merge_admission(context.destination) {
				MergeAdmission::Unmetered {
					complete_input_through,
				} => (None, complete_input_through),
				MergeAdmission::Held {
					permit,
					complete_input_through,
				} => (Some(permit), complete_input_through),
				MergeAdmission::Wait {
					permits,
					complete_input_through,
				} => {
					(
						Some(permits.acquire_owned().await.map_err(|error| {
							CompactionFilterError::CreationError(Box::new(error))
						})?),
						complete_input_through,
					)
				}
			};
		let complete_input_through = match (
			context.complete_input_through,
			reclaim_complete_input_through,
		) {
			(Some(a), Some(b)) => Some(a.max(b)),
			(Some(a), None) => Some(a),
			(None, Some(b)) if context.is_dest_last_run => Some(b),
			_ => None,
		};
		let compaction_permit = self
			.compactions
			.admit(context.destination, self.clock.as_ref())
			.await
			.map_err(|error| CompactionFilterError::CreationError(Box::new(error)))?;
		let now = self
			.clock
			.observe()
			.map_err(|e| CompactionFilterError::CreationError(Box::new(e)))?
			.boot_ms;

		Ok(Box::new(VersionFilter {
			_compaction_permit: compaction_permit,
			_reclaim_permit: reclaim_permit,
			catalog: self.catalog.clone(),
			captured_at_boot_ms: now,
			retention: None,
			ownership: self.hash_range.clone().map(OwnedRange::new),
			bottom: context.is_dest_last_run,
			complete_input_through,
			previous: None,
			satisfied: Satisfied::From(0),
			generation: 0,
			reclamation: self.reclamation.clone(),
			queued_scope: false,
			waiting_for_cold: PerLog::Empty,
			unloaded_versions: 0,
		}))
	}
}

/// A scope's retention as one compaction sees it: the live sessions folded into the pins.
struct Loaded {
	cold: PerLog<u64>,
	cold_barrier: Option<u64>,
	has_base: bool,
	pins: LoadedPins,
	durable_pin: Option<PerLog<u64>>,
}

impl Loaded {
	fn cold_of(&self, claim_log: u16) -> u64 {
		self.cold.get(claim_log).copied().unwrap_or(0)
	}

	/// Whether every pin reads the version at `seq` of `claim_log`.
	fn every_pin_contains(&self, claim_log: u16, seq: u64) -> bool {
		match &self.pins {
			LoadedPins::Root(seqs) => {
				seqs.is_empty() || (claim_log == ROOT_CLAIM_LOG && seqs[0] >= seq)
			}
			LoadedPins::Cuts(cuts) => cuts.iter().all(|pin| pin.contains(claim_log, seq)),
		}
	}
}

/// The pins of a scope as one compaction holds them.
enum LoadedPins {
	/// Every pin reads claim log 0 alone, as every pin of a volume with one claim does: their
	/// sequences, ascending and distinct, so a version finds the pins it satisfies by binary
	/// search and a scope switch copies one integer per pin.
	Root(Vec<u64>),
	/// Pins over several claim logs, checked one by one.
	Cuts(Vec<PinnedCut>),
}

impl LoadedPins {
	/// The pins of `retention` with its sessions live at `now_boot_ms`.
	fn of(retention: &Retention, now_boot_ms: u64) -> Self {
		let live_sessions = || {
			retention
				.sessions
				.values()
				.filter(|(_, expires)| now_boot_ms < *expires)
				.map(|(pin, _)| pin)
		};
		let all_root = retention
			.pins
			.iter()
			.chain(live_sessions())
			.all(|pin| pin.0.len() == 1 && pin.root_seq().is_some());
		match all_root {
			true => {
				let mut seqs = retention
					.pins
					.iter()
					.chain(live_sessions())
					.filter_map(PinnedCut::root_seq)
					.collect::<Vec<_>>();
				seqs.sort_unstable();
				seqs.dedup();
				LoadedPins::Root(seqs)
			}
			false => LoadedPins::Cuts(
				retention
					.pins
					.iter()
					.chain(live_sessions())
					.cloned()
					.collect(),
			),
		}
	}

	fn len(&self) -> usize {
		match self {
			LoadedPins::Root(seqs) => seqs.len(),
			LoadedPins::Cuts(cuts) => cuts.len(),
		}
	}
}

/// Which pins of the captured scope the current physical row already satisfied: a pin is
/// satisfied once a version inside it passed, since a read at it returns that version.
enum Satisfied {
	/// For [`LoadedPins::Root`]: versions pass newest first, so the satisfied pins are always
	/// those at or above some index, and this is that index.
	From(usize),
	/// For [`LoadedPins::Cuts`]: per pin, the generation of the physical row in which a
	/// version inside it was last seen.
	Generations(Vec<u64>),
}

/// The version of the current physical row that passed just before this one.
struct Previous {
	scope: Scope,
	row: depot_fs_core::store::RowKey,
	seq: u64,
	claim_log: u16,
	dropped: bool,
	protect: bool,
}

struct VersionFilter {
	_compaction_permit: CompactionPermit,
	_reclaim_permit: Option<tokio::sync::OwnedSemaphorePermit>,
	catalog: Catalog,
	captured_at_boot_ms: u64,
	/// Sorted input keeps each scope contiguous. Capture only scopes that input visits.
	retention: Option<(Scope, Option<Loaded>)>,
	ownership: Option<OwnedRange>,
	bottom: bool,
	complete_input_through: Option<u64>,
	previous: Option<Previous>,
	/// The pins of the captured scope the current physical row already satisfied.
	satisfied: Satisfied,
	/// Counts physical rows, so `Satisfied::Generations` resets by comparison instead of by
	/// clearing.
	generation: u64,
	reclamation: Arc<Reclamation>,
	queued_scope: bool,
	waiting_for_cold: PerLog<u64>,
	/// Older versions kept only because their scope's retention was not loaded.
	unloaded_versions: u64,
}

impl VersionFilter {
	/// Starts a new physical row: no pin is satisfied yet.
	fn start_row(&mut self) {
		self.generation = self.generation.wrapping_add(1);
		if let (Satisfied::From(from), Some((_, Some(loaded)))) =
			(&mut self.satisfied, &self.retention)
		{
			*from = loaded.pins.len();
		}
	}

	/// Marks every pin the version at `seq` of `claim_log` is the first inside of, and says
	/// whether there was one: a read at such a pin returns this version.
	fn satisfy(&mut self, claim_log: u16, seq: u64) -> bool {
		let Some((_, Some(loaded))) = &self.retention else {
			return false;
		};
		match (&loaded.pins, &mut self.satisfied) {
			(LoadedPins::Root(seqs), Satisfied::From(from)) => {
				if claim_log != ROOT_CLAIM_LOG {
					return false;
				}
				// The pins at or above `seq` contain this version; those from `from` up were
				// satisfied by a newer version of the row.
				let first = seqs.partition_point(|pin| *pin < seq);
				let needed = first < *from;
				*from = (*from).min(first);
				needed
			}
			(LoadedPins::Cuts(cuts), Satisfied::Generations(generations)) => {
				let mut needed = false;
				for (index, pin) in cuts.iter().enumerate() {
					if generations[index] != self.generation && pin.contains(claim_log, seq) {
						generations[index] = self.generation;
						needed = true;
					}
				}
				needed
			}
			(LoadedPins::Root(_), Satisfied::Generations(_))
			| (LoadedPins::Cuts(_), Satisfied::From(_)) => {
				unreachable!("the satisfied pins are reset with the scope's pins")
			}
		}
	}
}

/// Physical files remain shared at split. Ordinary compaction discards foreign data
/// and indexes as it rewrites those files, without a separate sweep or split-time copy.
struct OwnedRange {
	hashes: depot_types::PartitionKeyHashRange,
	volumes: (std::ops::Bound<bytes::Bytes>, std::ops::Bound<bytes::Bytes>),
	pending: (std::ops::Bound<bytes::Bytes>, std::ops::Bound<bytes::Bytes>),
	volume_prefix: bytes::Bytes,
	pending_prefix: bytes::Bytes,
	alarm_prefix: bytes::Bytes,
}
impl OwnedRange {
	fn new(hashes: depot_types::PartitionKeyHashRange) -> Self {
		Self {
			volumes: depot_types::keys::slatedb::tablet_range(hashes.clone()),
			pending: depot_types::keys::slatedb::tablet_pending_range(hashes.clone()),
			hashes,
			volume_prefix: depot_types::keys::slatedb::VolumeDataPrefix::new().pack(),
			pending_prefix: depot_fs_core::keys::slatedb::PendingWorkPrefix::new().pack(),
			alarm_prefix: depot_types::keys::slatedb::AlarmTimePrefix::new().pack(),
		}
	}
	fn contains(&self, key: &bytes::Bytes) -> bool {
		use std::ops::RangeBounds;
		if key.starts_with(&self.volume_prefix) && !self.volumes.contains(key) {
			// Preserve ancestor split proofs until bootstrap, even for a right child.
			// Their number is bounded by split depth; each proof is a single small row.
			return depot_types::keys::slatedb::SplitSnapshotKey::unpack(key).is_ok();
		}
		if key.starts_with(&self.pending_prefix) {
			return self.pending.contains(key);
		}
		if key.starts_with(&self.alarm_prefix) {
			return depot_types::keys::slatedb::AlarmTimeKey::unpack(key)
				.map_or(true, |alarm| self.hashes.contains(alarm.hash));
		}
		true
	}
}
#[async_trait]
impl CompactionFilter for VersionFilter {
	async fn filter(&mut self, entry: &RowEntry) -> Result<Decision, CompactionFilterError> {
		if self
			.ownership
			.as_ref()
			.is_some_and(|range| !range.contains(&entry.key))
		{
			self.previous = None;
			return Ok(Decision::Drop);
		}
		let Ok((scope, row, seq)) = decode_key(&entry.key) else {
			self.previous = None;
			return Ok(Decision::Keep);
		};
		if self
			.retention
			.as_ref()
			.is_none_or(|(current, _)| current != &scope)
		{
			let loaded = self.catalog.lock().get(&scope).map(|retention| Loaded {
				cold: retention.cold.clone(),
				cold_barrier: retention.cold_barrier,
				has_base: retention.has_base || !retention.knows_base(),
				pins: LoadedPins::of(retention, self.captured_at_boot_ms),
				durable_pin: retention.durable_pin(),
			});
			self.satisfied = match loaded.as_ref().map(|loaded| &loaded.pins) {
				Some(LoadedPins::Cuts(cuts)) => Satisfied::Generations(vec![0; cuts.len()]),
				Some(LoadedPins::Root(_)) | None => Satisfied::From(0),
			};
			self.retention = Some((scope.clone(), loaded));
			self.queued_scope = false;
			self.waiting_for_cold = PerLog::Empty;
		}
		let newer = self
			.previous
			.as_ref()
			.filter(|previous| previous.scope == scope && previous.row == row)
			.map(|previous| {
				(
					previous.seq,
					previous.claim_log,
					previous.dropped,
					previous.protect,
				)
			});
		if newer.is_none() {
			self.start_row();
		}
		// The stamp and tombstone tag are read in place; the row itself is never decoded.
		let (claim_log, deleted) = match &entry.value {
			ValueDeletable::Value(bytes) => {
				row_stamp(&row, bytes.clone()).unwrap_or((ROOT_CLAIM_LOG, false))
			}
			_ => (ROOT_CLAIM_LOG, false),
		};
		let protect = newer.map_or(!self.bottom && deleted, |(_, _, _, protect)| protect);
		let mut drop = false;
		let loaded = self
			.retention
			.as_ref()
			.is_some_and(|(_, loaded)| loaded.is_some());
		if !loaded && newer.is_some() {
			self.unloaded_versions += 1;
		}
		if loaded {
			// Pins this version is the first inside of are satisfied by it whether it is kept
			// or dropped: a dropped bottom tombstone reads as absent there, which no older
			// version may replace.
			let needed = self.satisfy(claim_log, seq);
			let Some((_, Some(loaded))) = &self.retention else {
				unreachable!("checked above");
			};
			if let Some((newer_seq, newer_log, was_dropped, _)) = newer {
				// A physical key can have internal versions from a partially
				// staged range op. If its newest copy was dropped, all its older
				// copies must follow it or a live copy could be resurrected.
				drop = !protect
					&& ((newer_seq == seq && was_dropped)
						|| (newer_seq > seq && newer_seq <= loaded.cold_of(newer_log) && !needed));
			} else if deleted && !loaded.has_base {
				let cold = loaded.cold_of(claim_log);
				// Every pin reads this tombstone, so every pin reads the row as absent, which
				// is what removing the tombstone leaves.
				drop = self.bottom
					&& loaded
						.cold_barrier
						.zip(self.complete_input_through)
						.is_some_and(|(cold, input)| cold <= input && entry.seq <= input)
					&& seq <= cold
					&& loaded.every_pin_contains(claim_log, seq);
				if !drop
					&& loaded
						.durable_pin
						.as_ref()
						.is_none_or(|pin| pin.get(claim_log).is_some_and(|at| seq <= *at))
				{
					if seq > cold {
						if self
							.waiting_for_cold
							.get(claim_log)
							.is_none_or(|pending| seq < *pending)
						{
							self.waiting_for_cold.insert(claim_log, seq);
							self.reclamation
								.wait_for_cold(&self.catalog, &scope, claim_log, seq);
						}
					} else if !self.queued_scope {
						// The probe can wait out a temporary read pin or retry once a merge
						// can cover the necessary inputs.
						self.reclamation.queue(&scope);
						self.queued_scope = true;
					}
				}
			}
		}
		self.previous = Some(Previous {
			scope,
			row,
			seq,
			claim_log,
			dropped: drop,
			protect,
		});
		Ok(if drop { Decision::Drop } else { Decision::Keep })
	}
	async fn on_compaction_end(&mut self) -> Result<(), CompactionFilterError> {
		crate::metrics::COMPACTION_UNLOADED_VERSIONS
			.inc_by(std::mem::take(&mut self.unloaded_versions));
		Ok(())
	}
}

/// Hashes each versioned row's address and each scope's checkpoint and fork-hold prefixes into
/// the SST bloom filters, beside every whole key. Point reads and row scans test row addresses,
/// and flush staging and retention scan those scope prefixes for every flushed record; most
/// have no such rows, so the filter lets a miss skip every SST without reading a data block.
///
/// This is the rule and name that 3.0.7 wrote into every SST, and both must stay as they are:
/// a reader drops each SST filter whose name no configured policy has, and a filter is only
/// right for the prefixes it hashed. A prefix this rule does not hash goes in its own policy,
/// such as [`ForkPrefixExtractor`], so SSTs written under this rule keep their filters.
pub struct RowPrefixExtractor;
impl slatedb::PrefixExtractor for RowPrefixExtractor {
	fn name(&self) -> &str {
		"depot-fs-formal-row-v2"
	}
	fn prefix_len(&self, target: &slatedb::PrefixTarget) -> Option<usize> {
		match target {
			slatedb::PrefixTarget::Point(bytes) | slatedb::PrefixTarget::Prefix(bytes) => {
				versioned_row_prefix_len(bytes).or_else(|| scope_hold_prefix_len(bytes))
			}
		}
	}
}

/// Hashes each scope's fork pin prefix and each logical volume key's fork index prefix into a
/// second SST bloom filter, without whole keys. Pin maintenance scans a scope's pins, and every
/// lazy fork that finds no current incarnation of its key scans the key's fork index; most have
/// no such rows, so the filter lets those scans skip every SST without reading a data block.
/// It answers nothing about any other key, which [`RowPrefixExtractor`]'s filter covers. SSTs
/// written before this policy have no such filter and are read without one for these scans.
/// The name changes whenever the extracted prefixes change, so filters built under an older
/// rule are never asked about prefixes they did not hash.
pub struct ForkPrefixExtractor;
impl slatedb::PrefixExtractor for ForkPrefixExtractor {
	fn name(&self) -> &str {
		"depot-fs-fork-v1"
	}
	fn prefix_len(&self, target: &slatedb::PrefixTarget) -> Option<usize> {
		match target {
			slatedb::PrefixTarget::Point(bytes) | slatedb::PrefixTarget::Prefix(bytes) => {
				fork_pin_prefix_len(bytes).or_else(|| deleted_incarnation_prefix_len(bytes))
			}
		}
	}
}

/// Hashes each row's range prefix into a third SST bloom filter, without whole keys: the
/// directory entry, extended attribute and KV rows of one inode, a volume's orphan and KV range
/// whiteout rows, and one inode's chunk rows. A listing, a KV range read or a run of chunks
/// scans one of those prefixes, which [`RowPrefixExtractor`] hashes nothing of, so without this
/// filter the scan reads an index and a data block of every SST whose key range covers the
/// prefix. Rows written again and again spread over many SSTs, and the filter holds such a scan
/// to the SSTs that carry a row of its range.
///
/// It answers nothing about any other key or shorter prefix. SSTs written before this policy
/// have no such filter and are read without one for these scans, and a release without the
/// policy drops the filter and reads the same rows. The name changes whenever the extracted
/// prefixes change, so a filter built under an older rule is never asked about a prefix it did
/// not hash.
pub struct RangePrefixExtractor;
impl slatedb::PrefixExtractor for RangePrefixExtractor {
	fn name(&self) -> &str {
		"depot-fs-range-v1"
	}
	fn prefix_len(&self, target: &slatedb::PrefixTarget) -> Option<usize> {
		match target {
			slatedb::PrefixTarget::Point(bytes) | slatedb::PrefixTarget::Prefix(bytes) => {
				range_prefix_len(bytes)
			}
		}
	}
}

/// The prefix rule of each SST filter policy. [`sst_filters`] builds one policy from each, and
/// [`answers_scan_prefix`] asks each whether it hashes a scan prefix, so the two cannot differ.
fn prefix_extractors() -> [Arc<dyn slatedb::PrefixExtractor>; 3] {
	[
		Arc::new(RowPrefixExtractor),
		Arc::new(ForkPrefixExtractor),
		Arc::new(RangePrefixExtractor),
	]
}

/// Policies shared by filesystem SST writers and retained-checkpoint readers. A read is
/// skipped when any filter of the SST rules its key or prefix out.
pub(crate) fn sst_filters() -> Vec<Arc<dyn slatedb::FilterPolicy>> {
	let [row, fork, range] = prefix_extractors();
	vec![
		Arc::new(slatedb::BloomFilterPolicy::new(10).with_prefix_extractor(row)),
		Arc::new(
			slatedb::BloomFilterPolicy::new(10)
				.with_whole_key_filtering(false)
				.with_prefix_extractor(fork),
		),
		Arc::new(
			slatedb::BloomFilterPolicy::new(10)
				.with_whole_key_filtering(false)
				.with_prefix_extractor(range),
		),
	]
}

/// Whether a scan under `prefix` is answered by an SST filter: a policy of [`sst_filters`]
/// hashes a prefix of it, so the scan skips each SST that holds no entry of the prefix. A scan
/// under any other prefix reads every SST whose key range covers it.
pub(crate) fn answers_scan_prefix(prefix: &bytes::Bytes) -> bool {
	let target = slatedb::PrefixTarget::Prefix(prefix.clone());
	prefix_extractors()
		.iter()
		.any(|extractor| extractor.prefix_len(&target).is_some())
}

/// The tablet database's storage policy: 4 KiB SST blocks, so each page keeps its own block
/// and index entry, the bloom filters of [`sst_filters`], and a block cache that also takes
/// each memtable flush's data blocks.
pub fn storage_policy(catalog: Catalog, clock: Arc<dyn Clock>) -> StoragePolicy {
	storage_policy_with_reclamation(
		catalog,
		clock,
		None,
		CleanupBudget::default(),
		CompactionBudget::default(),
	)
	.0
}

pub fn storage_policy_with_reclamation(
	catalog: Catalog,
	clock: Arc<dyn Clock>,
	hash_range: Option<depot_types::PartitionKeyHashRange>,
	budget: CleanupBudget,
	compactions: CompactionBudget,
) -> (StoragePolicy, Arc<Reclamation>) {
	let reclamation = Arc::new(Reclamation::with_budget(budget));
	let compactions = Arc::new(TabletCompactions::new(compactions));
	let version_filter = VersionFilterSupplier {
		catalog: catalog.clone(),
		clock: clock.clone(),
		hash_range,
		reclamation: reclamation.clone(),
		compactions: compactions.clone(),
	};
	let policy = StoragePolicy {
		sst_block_size: Some(slatedb::SstBlockSize::Block4Kib),
		block_cache: slatedb::BlockCachePolicy::default(),
		filters: Some(sst_filters()),
		compaction_scheduler: Some(Arc::new(super::compaction::Supplier {
			catalog,
			clock,
			reclamation: reclamation.clone(),
			compactions,
		})),
		compaction_filter: Some(Arc::new(version_filter)),
		scan: slatedb::config::ScanOptions::default()
			.with_cache_blocks(true)
			.with_read_ahead_bytes(4096),
	};
	(policy, reclamation)
}

#[cfg(test)]
mod tests {
	use super::*;
	use bytes::Bytes;
	use depot_fs_core::{
		keys::slatedb as keys,
		store::{Row, RowKey},
	};
	use depot_types::VolumeKey;
	use rivet_env::{Clocks, capabilities::clock::ClockError};
	use slatedb::{
		Db,
		config::{
			CompactorOptions, DurabilityLevel, FlushOptions, FlushType, PutOptions, ScanOptions,
			Settings, SizeTieredCompactionSchedulerOptions, WriteOptions,
		},
	};
	use std::{
		future::Future,
		pin::Pin,
		sync::atomic::{AtomicU64, Ordering},
		time::Duration,
	};

	struct TestClock {
		boot_ms: AtomicU64,
	}

	impl TestClock {
		fn new(boot_ms: u64) -> Arc<Self> {
			Arc::new(Self {
				boot_ms: AtomicU64::new(boot_ms),
			})
		}

		fn advance(&self, delta_ms: u64) {
			self.boot_ms.fetch_add(delta_ms, Ordering::Relaxed);
		}
	}

	impl Clock for TestClock {
		fn observe(&self) -> Result<Clocks, ClockError> {
			let ms = self.boot_ms.load(Ordering::Relaxed);
			Ok(Clocks {
				boot_ms: ms,
				unix_ms: ms as i64,
			})
		}

		fn sleep_until(
			&self,
			_boot_ms: u64,
		) -> Pin<Box<dyn Future<Output = Result<(), ClockError>> + Send>> {
			Box::pin(async { Ok(()) })
		}
	}

	fn kv_entry(
		scope: &Scope,
		key: &[u8],
		volume_seq: u64,
		value: Option<&[u8]>,
		entry_seq: u64,
	) -> RowEntry {
		let row = value.map(|v| Row::Bytes(Bytes::copy_from_slice(v)));
		let (encoded_key, encoded_val) = keys::encode_row(
			scope,
			&RowKey::Kv(1, key.to_vec()),
			ROOT_CLAIM_LOG,
			volume_seq,
			row,
			2,
		)
		.expect("encode kv row");
		RowEntry {
			key: encoded_key,
			value: ValueDeletable::Value(encoded_val),
			seq: entry_seq,
			create_ts: None,
			expire_ts: None,
		}
	}

	#[tokio::test]
	async fn bottom_rewrite_drops_kv_tombstones_when_reclaim_supplies_complete_input_through() {
		let scope = Scope::new(
			&VolumeKey::named(b"partition-a".to_vec(), b"kv-index".to_vec()),
			uuid::Uuid::from_u128(1),
		);
		let blocked_scope = Scope::new(
			&VolumeKey::named(b"partition-b".to_vec(), b"detached-fork".to_vec()),
			uuid::Uuid::from_u128(2),
		);

		let catalog: Catalog = Arc::new(Mutex::new(BTreeMap::from([
			(
				scope.clone(),
				Retention {
					cold: PerLog::Root(20),
					cold_barrier: Some(100),
					pins: BTreeSet::new(),
					has_base: false,
					..Retention::default()
				},
			),
			(
				blocked_scope.clone(),
				Retention {
					cold: PerLog::Root(20),
					// Barrier 180 is above complete_input_through (150), e.g. recent fork detach.
					cold_barrier: Some(180),
					pins: BTreeSet::new(),
					has_base: false,
					..Retention::default()
				},
			),
		])));

		let clock = TestClock::new(10_000);
		let (_, reclamation) = storage_policy_with_reclamation(
			catalog.clone(),
			clock.clone(),
			None,
			CleanupBudget::new(CleanupLimits {
				concurrency: 2,
				..CleanupLimits::default()
			}),
			CompactionBudget::default(),
		);
		reclamation.install_test_active_rewrite(0, Some(150));

		let supplier = VersionFilterSupplier {
			catalog: catalog.clone(),
			clock: clock.clone(),
			hash_range: None,
			reclamation: reclamation.clone(),
			compactions: Arc::new(TabletCompactions::default()),
		};

		// Simulate SlateDB passing complete_input_through = None because tree.l0 is non-empty.
		let bottom_ctx = CompactionJobContext {
			destination: 0,
			is_dest_last_run: true,
			complete_input_through: None,
			compaction_clock_tick: 0,
			retention_min_seq: None,
		};
		let mut filter = supplier
			.create_compaction_filter(&bottom_ctx)
			.await
			.expect("create filter");

		// 1. Deleted KV row (seq 10, entry.seq 120 <= 150) + older live version (seq 5) both drop.
		let del = kv_entry(&scope, b"k-deleted", 10, None, 120);
		let old_live = kv_entry(&scope, b"k-deleted", 5, Some(b"old"), 80);
		assert_eq!(filter.filter(&del).await.unwrap(), Decision::Drop);
		assert_eq!(filter.filter(&old_live).await.unwrap(), Decision::Drop);

		// 2. Live KV row is kept.
		let live = kv_entry(&scope, b"k-live", 12, Some(b"alive"), 130);
		assert_eq!(filter.filter(&live).await.unwrap(), Decision::Keep);

		// 3. Tombstone with entry.seq > complete_input_through (160 > 150) is kept.
		let beyond = kv_entry(&scope, b"k-beyond", 14, None, 160);
		assert_eq!(filter.filter(&beyond).await.unwrap(), Decision::Keep);

		// 4. Scope whose cold_barrier (180) > complete_input_through (150) keeps its tombstones.
		let blocked = kv_entry(&blocked_scope, b"k-blocked", 10, None, 120);
		assert_eq!(filter.filter(&blocked).await.unwrap(), Decision::Keep);

		drop(filter);

		// 5. Pinned checkpoint at cut 12 keeps tombstone at seq 15 and its older live row at seq 11.
		catalog
			.lock()
			.get_mut(&scope)
			.unwrap()
			.pins
			.insert(PinnedCut::single(12));
		reclamation.install_test_active_rewrite(0, Some(150));
		let mut pinned_filter = supplier
			.create_compaction_filter(&bottom_ctx)
			.await
			.expect("create pinned filter");
		let pinned_del = kv_entry(&scope, b"k-pinned", 15, None, 140);
		let pinned_old = kv_entry(&scope, b"k-pinned", 11, Some(b"v11"), 90);
		assert_eq!(
			pinned_filter.filter(&pinned_del).await.unwrap(),
			Decision::Keep
		);
		assert_eq!(
			pinned_filter.filter(&pinned_old).await.unwrap(),
			Decision::Keep
		);
		drop(pinned_filter);

		// 6. Non-bottom compaction never drops newest tombstones even with active rewrite.
		catalog.lock().get_mut(&scope).unwrap().pins.clear();
		reclamation.install_test_active_rewrite(0, Some(150));
		let non_bottom_ctx = CompactionJobContext {
			is_dest_last_run: false,
			..bottom_ctx
		};
		let mut non_bottom_filter = supplier
			.create_compaction_filter(&non_bottom_ctx)
			.await
			.expect("create non-bottom filter");
		assert_eq!(
			non_bottom_filter.filter(&del).await.unwrap(),
			Decision::Keep
		);
	}

	#[tokio::test]
	async fn end_to_end_slatedb_reclaim_drops_kv_tombstones_with_non_empty_l0_and_concurrent_flush()
	{
		let store = Arc::new(object_store::memory::InMemory::new());
		let catalog: Catalog = Arc::new(Mutex::new(BTreeMap::new()));
		let clock = TestClock::new(1_000);

		let limits = CleanupLimits {
			concurrency: 2,
			min_interval_ms: 50,
			pace_bytes: 1024,
			max_input_bytes: None,
			amplification_percent: 1,
		};
		let (policy, reclamation) = storage_policy_with_reclamation(
			catalog.clone(),
			clock.clone(),
			None,
			CleanupBudget::new(limits),
			CompactionBudget::default(),
		);

		let mut compactor_options = CompactorOptions {
			poll_interval: Duration::from_millis(20),
			manifest_update_timeout: Duration::from_secs(5),
			max_concurrent_compactions: 4,
			enable_trivial_move: false,
			..CompactorOptions::default()
		};
		compactor_options.scheduler_options = SizeTieredCompactionSchedulerOptions {
			min_compaction_sources: 2,
			max_compaction_sources: 8,
			include_size_threshold: 4.0,
			..SizeTieredCompactionSchedulerOptions::default()
		}
		.into();

		let mut compactor_builder = slatedb::CompactorBuilder::new("reclaim-test", store.clone())
			.with_options(compactor_options.clone());
		if let Some(filter) = policy.compaction_filter {
			compactor_builder = compactor_builder.with_compaction_filter_supplier(filter);
		}
		if let Some(scheduler) = policy.compaction_scheduler {
			compactor_builder = compactor_builder.with_scheduler_supplier(scheduler);
		}
		if let Some(filters) = policy.filters {
			compactor_builder = compactor_builder.with_filter_policies(filters);
		}

		let settings = Settings {
			compactor_options: Some(compactor_options),
			..Settings::default()
		};

		let db = Db::builder("reclaim-test", store)
			.with_settings(settings)
			.with_compactor_builder(compactor_builder)
			.build()
			.await
			.expect("open slatedb");

		let scope = Scope::new(
			&VolumeKey::named(b"partition-kv".to_vec(), b"hot-index".to_vec()),
			uuid::Uuid::from_u128(42),
		);
		let put_row = |key: &[u8], volume_seq: u64, value: Option<&[u8]>| {
			let row = value.map(|v| Row::Bytes(Bytes::copy_from_slice(v)));
			keys::encode_row(
				&scope,
				&RowKey::Kv(1, key.to_vec()),
				ROOT_CLAIM_LOG,
				volume_seq,
				row,
				2,
			)
			.expect("encode row")
		};
		let write_opts = WriteOptions::default();
		let flush_l0 = || async {
			db.flush_with_options(FlushOptions {
				flush_type: FlushType::MemTable,
			})
			.await
			.expect("flush memtable");
		};

		// L0 #1: initial live values (including one key we will keep live, one we will delete,
		// and one we will delete after a pinned cut).
		for (k, v) in [
			(b"k-live".as_slice(), b"live-v1".as_slice()),
			(b"k-tomb".as_slice(), b"old-v1".as_slice()),
			(b"k-pinned".as_slice(), b"pinned-v1".as_slice()),
		] {
			let (ek, ev) = put_row(k, 1, Some(v));
			db.put_with_options(&ek, &ev, &PutOptions::default(), &write_opts)
				.await
				.unwrap();
		}
		flush_l0().await;

		// L0 #2: delete k-tomb at seq 2 and add a large oldest run (~256 KiB) so the later small
		// sorted run (~8 KiB) cannot be merged by SizeTieredCompactionScheduler (ratio > 4x),
		// proving that Reclamation's Amplification FullSegment rewrite drops the tombstones while
		// L0 remains non-empty.
		let (tomb_key, tomb_val) = put_row(b"k-tomb", 2, None);
		db.put_with_options(&tomb_key, &tomb_val, &PutOptions::default(), &write_opts)
			.await
			.unwrap();
		for i in 0u32..256 {
			let (ek, ev) = put_row(format!("pad-a-{i:04}").as_bytes(), 2, Some(&[b'a'; 1024]));
			db.put_with_options(&ek, &ev, &PutOptions::default(), &write_opts)
				.await
				.unwrap();
		}
		flush_l0().await;

		// Wait until L0 #1 and L0 #2 drain into the oldest sorted run.
		for _ in 0..100 {
			if !db.manifest().compacted().is_empty() {
				break;
			}
			tokio::time::sleep(Duration::from_millis(25)).await;
		}
		assert!(
			!db.manifest().compacted().is_empty(),
			"expected initial L0 drain into sorted runs"
		);

		// Register initial retention with cold_barrier at the already-flushed seq and a
		// checkpoint pin at cut 5 so tombstones at seq 2 drop, while tombstones at seq 6 stay.
		let initial_barrier = db.manifest().last_l0_seq();
		catalog.lock().insert(
			scope.clone(),
			Retention {
				cold: PerLog::Root(10),
				cold_barrier: Some(initial_barrier),
				pins: BTreeSet::from([PinnedCut::single(5)]),
				has_base: false,
				..Retention::default()
			},
		);

		// L0 #3 + L0 #4: delete k-pinned at seq 6 (above pin 5 -> MUST stay!) + write another
		// unpinned tombstone at seq 3 + padding so a second sorted run forms above the oldest run
		// (triggering Amplification >= 1%).
		let (pin_tomb_key, pin_tomb_val) = put_row(b"k-pinned", 6, None);
		db.put_with_options(
			&pin_tomb_key,
			&pin_tomb_val,
			&PutOptions::default(),
			&write_opts,
		)
		.await
		.unwrap();
		let (tomb2_key, tomb2_val) = put_row(b"k-tomb-2", 3, None);
		db.put_with_options(&tomb2_key, &tomb2_val, &PutOptions::default(), &write_opts)
			.await
			.unwrap();
		flush_l0().await;

		for i in 0u32..32 {
			let (ek, ev) = put_row(format!("pad-b-{i}").as_bytes(), 4, Some(&[b'b'; 256]));
			db.put_with_options(&ek, &ev, &PutOptions::default(), &write_opts)
				.await
				.unwrap();
		}
		flush_l0().await;

		// Wait until L0 #3 and L0 #4 drain into a second sorted run.
		for _ in 0..100 {
			if db.manifest().compacted().len() >= 2 {
				break;
			}
			tokio::time::sleep(Duration::from_millis(25)).await;
		}
		assert!(
			db.manifest().compacted().len() >= 2,
			"expected at least 2 sorted runs before reclaim rewrite"
		);

		// L0 #5: flush ONE newer L0 SST (< min_compaction_sources = 2) so manifest.l0() stays
		// NON-EMPTY throughout the bottom reclaim rewrite, AND advance retention.cold (simulating
		// an ordinary durable flush of the hot volume that preserves cold_barrier).
		let (newer_key, newer_val) = put_row(b"k-newer-l0", 11, Some(b"in-l0"));
		db.put_with_options(&newer_key, &newer_val, &PutOptions::default(), &write_opts)
			.await
			.unwrap();
		flush_l0().await;
		assert_eq!(
			db.manifest().l0().len(),
			1,
			"expected 1 uncompacted L0 SST to remain in tree.l0"
		);
		// Ordinary durable flush advances cold to 11 while preserving cold_barrier.
		catalog.lock().get_mut(&scope).unwrap().cold = PerLog::Root(11);

		// Advance clock past min_interval_ms + jitter so the Amplification full rewrite fires
		// while L0 is NON-EMPTY.
		clock.advance(60_000);

		let mut dropped = false;
		for _ in 0..150 {
			let mut iter = db
				.scan_with_options(
					..,
					&ScanOptions::default().with_durability_filter(DurabilityLevel::Remote),
				)
				.await
				.unwrap();
			let mut found_tomb = false;
			let mut found_tomb2 = false;
			while let Some(kv) = iter.next().await.unwrap() {
				if kv.key == tomb_key {
					found_tomb = true;
				}
				if kv.key == tomb2_key {
					found_tomb2 = true;
				}
			}
			if !found_tomb && !found_tomb2 {
				dropped = true;
				break;
			}
			tokio::time::sleep(Duration::from_millis(30)).await;
		}

		// Confirm L0 was still non-empty and unpinned tombstones were dropped.
		assert!(
			!db.manifest().l0().is_empty(),
			"L0 should remain non-empty (min_compaction_sources = 2)"
		);
		assert!(
			dropped,
			"expected bottom reclaim rewrite to drop unpinned KV tombstones even with non-empty L0"
		);

		// Verify live keys, newer L0 write, and pinned tombstone + older live version are intact.
		let (live_key, _) = put_row(b"k-live", 1, Some(b"live-v1"));
		let (pinned_old_key, _) = put_row(b"k-pinned", 1, Some(b"pinned-v1"));
		let (tomb_old_key, _) = put_row(b"k-tomb", 1, Some(b"old-v1"));

		let mut remaining = BTreeSet::new();
		let mut iter = db
			.scan_with_options(
				..,
				&ScanOptions::default().with_durability_filter(DurabilityLevel::Remote),
			)
			.await
			.unwrap();
		while let Some(kv) = iter.next().await.unwrap() {
			remaining.insert(kv.key);
		}

		assert!(
			!remaining.contains(&tomb_key),
			"unpinned tombstone must be dropped"
		);
		assert!(
			!remaining.contains(&tomb_old_key),
			"older version behind dropped tombstone must be dropped"
		);
		assert!(
			!remaining.contains(&tomb2_key),
			"second unpinned tombstone must be dropped"
		);
		assert!(
			remaining.contains(&live_key),
			"live KV key must be preserved"
		);
		assert!(
			remaining.contains(&newer_key),
			"newer L0 KV key must be preserved"
		);
		assert!(
			remaining.contains(&pin_tomb_key),
			"tombstone above checkpoint pin must be preserved"
		);
		assert!(
			remaining.contains(&pinned_old_key),
			"older version needed by checkpoint pin must be preserved"
		);

		let _ = reclamation;
		db.close().await.unwrap();
	}
}
