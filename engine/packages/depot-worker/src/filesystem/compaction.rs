//! Depot schedules a full merge of a tablet's sorted runs when the tablet is idle and either
//! has grown enough above its oldest sorted run or, if it is small, holds a reclaimable delete.
//!
//! Size-tiered compaction merges runs of similar size, so the oldest run of a large tablet is
//! rarely merged again and keeps every overwritten version and swept row it holds. A full merge
//! is the only compaction that reaches them. It takes every sorted run but no L0 SST, so
//! flushes keep draining beside it, and its cost is bounded three ways: the worker's reclaim
//! permits bound how many run at once, each tablet waits in proportion to the bytes its last
//! merge took, and a tablet rewritten for growth must first grow again by the configured share
//! of its oldest run. A tablet is not rewritten until its database has been open for one
//! interval, and a large one waits a random time of up to four intervals longer, so a restarted
//! worker is not loaded with the rewrites of every tablet it opens.
//!
//! Only a tablet within the pace bytes is probed and rewritten for a delete. A probe reads
//! every row its volume has in the sorted runs, and each first load of a volume queues one. One
//! droppable delete would also rewrite the whole tablet, however large. A larger tablet drops
//! its deletes when it is rewritten for growth.
//!
//! A tablet takes its reclaim permit and its merge permit before it proposes the merge, so the
//! merge never queues for one while it holds the tablet's sorted runs. The reclaim permit is
//! reserved for one interval. Only an attempt SlateDB retries after a failure, or one that
//! reaches its filter after the reservation, waits for a permit there.
//!
//! The scheduler also keeps every tablet within the worker's compaction budget: it notes which
//! jobs drain L0, and it proposes a sorted-run merge only with a merge permit for it and while
//! the tablet keeps a compaction slot free for an L0 drain. A merge that L0 cannot drain without
//! needs neither.

use bytes::Bytes;
use depot_fs_core::keys::slatedb::{
	IncarnationPrefix, Scope, decode_key, row_stamp, versioned_row_prefix_len,
};
use parking_lot::Mutex;
use rivet_env::{Clock, RngStream};
use rivet_keys::keys::PrefixAddress;
use slatedb::{
	compactor::{
		CompactionRequest, CompactionScheduler, CompactionSchedulerSupplier, CompactionSpec,
		CompactionStatus, CompactorStateView, SizeTieredCompactionSchedulerSupplier, SourceId,
	},
	config::{
		CompactorOptions, DurabilityLevel, ScanOptions, SizeTieredCompactionSchedulerOptions,
	},
};
use std::{
	collections::BTreeMap,
	sync::{
		Arc,
		atomic::{AtomicBool, Ordering},
	},
};

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use super::{
	compaction_budget::{ProposalLimits, TabletCompactions},
	filter::{Catalog, Retention},
	scan::{self, UnfilteredScanReason},
	store::FilesystemStore,
};

const PROBE_READ_AHEAD_BYTES: usize = 128 * 1024;

/// Reclaim limits of one storage worker, from `storage.cold_store`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CleanupLimits {
	/// Reclaim probes, and separately reclaim merges, that run at once across the worker's
	/// tablets. A tablet that finds every reclaim permit taken proposes no merge. Zero proposes
	/// none at all; a merge that already started runs to its end. Capped at the most permits a
	/// semaphore holds.
	pub concurrency: usize,
	/// Least time between two full-segment reclaim rewrites of one tablet, which is also the
	/// wait before a failed probe of a volume is tried again, the time a tablet stays open
	/// before its first rewrite, the longest an amplification rewrite waits for an empty L0, and
	/// how long a reclaim permit stays reserved for a rewrite that has not started merging.
	pub min_interval_ms: u64,
	/// Compacted bytes one tablet's reclaim rewrites take per `min_interval_ms`. A rewrite
	/// takes every sorted run, so a tablet that holds more waits proportionally longer before
	/// its next one, and is never probed or rewritten for a delete.
	pub pace_bytes: u64,
	/// Most compacted bytes one reclaim rewrite takes, if an operator set a cap. A tablet with
	/// more is never rewritten. There is no default, because a cap that a growing tablet
	/// outgrows ends its rewrites for good. `pace_bytes` bounds their cost instead.
	pub max_input_bytes: Option<u64>,
	/// Share of the oldest sorted run's bytes, in percent, that the runs above it must hold
	/// before the tablet is rewritten for amplification. Zero never rewrites for it.
	pub amplification_percent: u64,
}

impl Default for CleanupLimits {
	fn default() -> Self {
		Self {
			concurrency: rivet_config_defaults::cold_store::CLEANUP_CONCURRENCY,
			min_interval_ms: rivet_config_defaults::cold_store::RECLAIM_MIN_INTERVAL_MS,
			pace_bytes: rivet_config_defaults::cold_store::RECLAIM_PACE_BYTES,
			max_input_bytes: None,
			amplification_percent: rivet_config_defaults::cold_store::RECLAIM_AMPLIFICATION_PERCENT,
		}
	}
}

/// Independent probe and merge limits shared by every tablet on a storage worker.
#[derive(Clone, Debug)]
pub struct CleanupBudget {
	probes: Arc<Semaphore>,
	merges: Arc<Semaphore>,
	limits: CleanupLimits,
}

impl Default for CleanupBudget {
	fn default() -> Self {
		Self::new(CleanupLimits::default())
	}
}

impl CleanupBudget {
	pub fn new(limits: CleanupLimits) -> Self {
		let limits = CleanupLimits {
			concurrency: limits.concurrency.min(Semaphore::MAX_PERMITS),
			..limits
		};
		Self {
			probes: Arc::new(Semaphore::new(limits.concurrency)),
			merges: Arc::new(Semaphore::new(limits.concurrency)),
			limits,
		}
	}

	/// Whether the operator turned reclamation off.
	pub(crate) fn is_off(&self) -> bool {
		self.limits.concurrency == 0
	}

	/// Whether a database with these compactor `options` reclaims space under this budget.
	pub(crate) fn reclaims(&self, options: &CompactorOptions) -> bool {
		!self.is_off() && supports_reclamation(options)
	}

	/// One of the worker's reclaim permits, if any is free. A rewrite takes its permit before it
	/// is proposed instead of waiting for one, so a tablet without a permit keeps its sorted
	/// runs available to native compaction instead of holding them in a queued job.
	fn reclaim_permit(&self) -> Option<OwnedSemaphorePermit> {
		self.merges.clone().try_acquire_owned().ok()
	}
}

pub(super) struct Supplier {
	pub(super) catalog: Catalog,
	pub(super) clock: Arc<dyn Clock>,
	pub(super) reclamation: Arc<Reclamation>,
	pub(super) compactions: Arc<TabletCompactions>,
}

fn supports_reclamation(options: &CompactorOptions) -> bool {
	// Keep a slot for L0. Trivial moves can complete without filtering any rows.
	if options.enable_trivial_move
		|| options.max_concurrent_compactions < 2
		|| options
			.worker
			.as_ref()
			.is_some_and(|worker| worker.max_concurrent_compactions < 2)
	{
		return false;
	}

	let tiered = SizeTieredCompactionSchedulerOptions::from(&options.scheduler_options);
	let min = tiered.min_compaction_sources;
	// The idle tablet has fewer than min compatible old runs, or the native
	// scheduler would already have work. If L0 backs up at max compatible runs
	// while cleanup holds the old inputs, at least min must be fresh so native
	// compaction can merge them independently.
	tiered
		.max_compaction_sources
		.saturating_sub(min.saturating_sub(1))
		>= min
}

impl CompactionSchedulerSupplier for Supplier {
	fn compaction_scheduler(
		&self,
		options: &CompactorOptions,
	) -> Box<dyn CompactionScheduler + Send + Sync> {
		let tiered = SizeTieredCompactionSchedulerSupplier::new().compaction_scheduler(options);
		let reclaims = self.reclamation.budget.reclaims(options);
		if reclaims {
			self.reclamation.enabled.store(true, Ordering::Relaxed);
			self.reclamation
				.state
				.lock()
				.open(&self.reclamation.budget.limits, self.clock.boot_ms().ok());
		}
		let slots = options
			.worker
			.as_ref()
			.map_or(options.max_concurrent_compactions, |worker| {
				worker
					.max_concurrent_compactions
					.min(options.max_concurrent_compactions)
			});
		Box::new(Scheduler {
			tiered,
			catalog: self.catalog.clone(),
			clock: self.clock.clone(),
			reclamation: self.reclamation.clone(),
			reclaims,
			compactions: self.compactions.clone(),
			// A tablet with one slot runs one compaction whatever its kind. Keeping that slot for
			// drains would end its merges until its L0 cannot drain at all.
			merge_slots: slots.saturating_sub(1).max(1),
			min_compaction_sources: SizeTieredCompactionSchedulerOptions::from(
				&options.scheduler_options,
			)
			.min_compaction_sources,
		})
	}
}

struct Scheduler {
	tiered: Box<dyn CompactionScheduler + Send + Sync>,
	catalog: Catalog,
	clock: Arc<dyn Clock>,
	reclamation: Arc<Reclamation>,
	/// Whether the tablet's settings and the worker's reclaim limits allow rewrites.
	reclaims: bool,
	compactions: Arc<TabletCompactions>,
	/// Merges the tablet runs at once, one less than its compactions so that L0 can always
	/// drain beside them.
	merge_slots: usize,
	/// L0 SSTs that make a drain due.
	min_compaction_sources: usize,
}

impl Drop for Scheduler {
	/// SlateDB drops the scheduler when the tablet's database closes.
	fn drop(&mut self) {
		self.compactions.release_after_close();
	}
}

impl CompactionScheduler for Scheduler {
	fn propose(&self, view: &CompactorStateView) -> Vec<CompactionSpec> {
		let now = self.clock.boot_ms().ok();
		self.compactions.record(view);
		if let Some(now) = now {
			self.compactions.release_lapsed(now);
		}
		{
			let mut state = self.reclamation.state.lock();
			state.observe_manifest(view.manifest());
			state.forget_finished_rewrite(&self.reclamation.budget.limits, view);
		}
		let ordinary = self.tiered.propose(view);
		if self.reclaims
			&& let Some(rewrite) = self.propose_rewrite(view, ordinary.is_empty(), now)
		{
			return vec![rewrite];
		}

		let limits = ProposalLimits {
			l0_drain_due: view.manifest().l0().len() >= self.min_compaction_sources,
			merge_slots: self.merge_slots,
			now,
		};
		self.compactions.admit_proposals(ordinary, limits)
	}

	fn validate(
		&self,
		view: &CompactorStateView,
		spec: &CompactionSpec,
	) -> Result<(), slatedb::Error> {
		self.tiered.validate(view, spec)?;
		self.compactions.record(view);
		let mut state = self.reclamation.state.lock();
		state.observe_manifest(view.manifest());
		state.forget_finished_rewrite(&self.reclamation.budget.limits, view);
		let submitted_job = view.compactions().and_then(|jobs| {
			jobs.recent_compactions()
				.find(|job| job.status() == CompactionStatus::Submitted && job.spec() == spec)
		});
		let proposed = matches!(&state.rewrite, Some(Rewrite::Proposed { spec: proposed, .. }) if proposed == spec);
		if proposed
			&& let Some(job) = submitted_job
			&& let Some(destination) = spec.destination()
			&& let Some(Rewrite::Proposed {
				permit,
				proposed_boot_ms,
				reason,
				bytes,
				complete_input_through,
				..
			}) = state.rewrite.take()
		{
			let min_interval_ms = self.reclamation.budget.limits.min_interval_ms;
			state.rewrite = Some(Rewrite::Active {
				id: job.id().into(),
				destination,
				permit: Some(permit),
				reserved_until_boot_ms: proposed_boot_ms.saturating_add(min_interval_ms),
				complete_input_through,
			});
			// Counted here, not at the proposal: a proposal SlateDB never accepted read nothing.
			crate::metrics::RECLAIM_REWRITES
				.with_label_values(&[reason.label()])
				.inc();
			crate::metrics::RECLAIM_REWRITE_BYTES
				.with_label_values(&[reason.label()])
				.inc_by(bytes);
		} else if let Some(job) = submitted_job
			&& let Some(destination) = spec.destination()
			&& let Some(through) = state.compacted_through
			&& has_sorted_runs(view.manifest())
			&& view
				.manifest()
				.compacted()
				.iter()
				.all(|sr| spec.sources().contains(&SourceId::SortedRun(sr.id)))
		{
			// An ordinary size-tiered merge that takes every sorted run into the oldest run also
			// provably covers every entry through `compacted_through`.
			state
				.full_coverage
				.insert(destination, (job.id().into(), through));
		}
		Ok(())
	}
}

impl Scheduler {
	/// The rewrite of every sorted run the tablet is due, if it can run now. `quiet` is whether
	/// native compaction wants to run nothing.
	fn propose_rewrite(
		&self,
		view: &CompactorStateView,
		quiet: bool,
		now: Option<u64>,
	) -> Option<CompactionSpec> {
		let manifest = view.manifest();
		let limits = self.reclamation.budget.limits;
		let mut state = self.reclamation.state.lock();
		state.forget_finished_rewrite(&limits, view);
		if let Some(now) = now {
			state.release_lapsed_permit(now);
		}

		let runs = run_bytes(manifest);
		let bytes = total_bytes(&runs);
		state.jitter_first_rewrite(&limits, bytes);

		// A rewrite takes every sorted run, so it waits until native compaction wants none of
		// them and until the tablet's last rewrite has been paid for.
		let idle = quiet
			&& has_sorted_runs(manifest)
			&& !view
				.compactions()
				.is_some_and(|jobs| jobs.recent_compactions().any(|job| job.active()));
		let Some(now) = now.filter(|_| idle) else {
			state.pause();
			return None;
		};
		let can_drop_deletes = manifest.l0().is_empty() || state.compacted_through.is_some();
		if limits.max_input_bytes.is_some_and(|cap| bytes > cap) {
			state.pause();
			state.refuse_due_rewrite(&limits, &runs, can_drop_deletes, now);
			return None;
		}
		if now < state.next_compaction_boot_ms {
			state.pause();
			return None;
		}

		if state.amplification_due(&limits, &runs, can_drop_deletes, now)
			&& let Some(permits) = self.rewrite_permits()
			&& let Some(spec) = self.full_rewrite(view)
		{
			// A found delete stays queued: this rewrite drops it up to `complete_input_through`.
			state.pause();
			let reason = RewriteReason::Amplification;
			// Such a rewrite can run for hours and is rare, since its wait grows with its bytes.
			// Smaller tablets are not logged: each can be rewritten every `min_interval_ms`. They
			// are also the only ones rewritten for a delete, so this is the only place that logs.
			if bytes > limits.pace_bytes {
				tracing::info!(
					tablet_id = self
						.compactions
						.budget
						.tablet_id
						.map(tracing::field::display),
					bytes,
					sorted_runs = runs.len(),
					reason = reason.label(),
					next_rewrite_in_ms = rewrite_wait_ms(&limits, bytes),
					"proposed a reclaim rewrite of a large tablet"
				);
			}
			let proposal = Proposal {
				spec: spec.clone(),
				permit: permits.reclaim,
				reason,
				complete_input_through: state.compacted_through,
			};
			state.begin_rewrite(&limits, proposal, &runs, now);
			self.reserve_merge(&spec, permits.merge, now);
			return Some(spec);
		}

		// A delete is dropped only by a rewrite whose sorted-run inputs cover every write through
		// `compacted_through`. A tablet above the pace bytes is not even probed: see the module
		// docs.
		let Some(durable) = state.compacted_through else {
			state.pause();
			return None;
		};
		if bytes > limits.pace_bytes {
			state.pause();
			return None;
		}
		match std::mem::take(&mut state.probe) {
			Probe::Allowed(admission) if admission.durable <= durable => {
				state.probe = Probe::Allowed(admission);
				return None;
			}
			Probe::Found {
				scope,
				claim_log,
				seq,
				durable: scanned_through,
			} => {
				// Recheck this volume's retention. The filter still owns the deletion decision.
				drop(state);
				let ready_at = self
					.catalog
					.lock()
					.get(&scope)
					.and_then(|retention| ready_at(retention, claim_log, seq, durable));
				state = self.reclamation.state.lock();
				let droppable = scanned_through <= durable && ready_at.is_some_and(|at| at <= now);
				if droppable {
					let Some(permits) = self.rewrite_permits() else {
						// The worker has no permit free for a rewrite. The found delete waits
						// here for one, so the volume is not probed again in the meantime.
						state.probe = Probe::Found {
							scope,
							claim_log,
							seq,
							durable: scanned_through,
						};
						return None;
					};
					state.queue_retry(scope, 0);
					// Only add a sorted-run rewrite. Native compaction drains L0.
					if let Some(spec) = self.full_rewrite(view) {
						let proposal = Proposal {
							spec: spec.clone(),
							permit: permits.reclaim,
							reason: RewriteReason::DeleteMarker,
							complete_input_through: Some(durable),
						};
						state.begin_rewrite(&limits, proposal, &runs, now);
						self.reserve_merge(&spec, permits.merge, now);
						return Some(spec);
					}
				} else {
					state.queue_retry(scope, 0);
				}
			}
			Probe::Paused | Probe::Allowed(_) => {}
		}
		// A denied reservation leaves the request due on the next scheduler poll.
		if state.pending.values().any(|at| *at <= now)
			&& let Ok(permit) = self.reclamation.budget.probes.clone().try_acquire_owned()
		{
			state.probe = Probe::Allowed(Admission {
				durable,
				permit: Arc::new(permit),
			});
			self.reclamation.ready.notify_one();
		}
		None
	}

	/// The permits a rewrite of the tablet takes before it is proposed, if both are free.
	fn rewrite_permits(&self) -> Option<RewritePermits> {
		Some(RewritePermits {
			reclaim: self.reclamation.budget.reclaim_permit()?,
			merge: self.compactions.budget.rewrite_permit()?,
		})
	}

	/// Keeps the merge permit of the proposed `rewrite` for its filter.
	fn reserve_merge(&self, rewrite: &CompactionSpec, permit: OwnedSemaphorePermit, now: u64) {
		if let Some(destination) = rewrite.destination() {
			self.compactions.reserve(destination, permit, Some(now));
		}
	}

	/// The merge of every sorted run of the tablet into its oldest, if SlateDB can plan one.
	fn full_rewrite(&self, view: &CompactorStateView) -> Option<CompactionSpec> {
		let request = CompactionRequest::FullSegment {
			segment: Default::default(),
		};
		let mut specs = self.tiered.generate(view, &request).ok()?;
		match specs.len() {
			1 => specs.pop(),
			_ => None,
		}
	}
}

/// Whether the tablet has sorted runs a full rewrite can take. A tablet with named segments
/// is left to native compaction.
fn has_sorted_runs(manifest: &slatedb::VersionedManifest) -> bool {
	manifest.segments().is_empty() && !manifest.compacted().is_empty()
}

/// The size of each sorted run, newest first, so the last is the oldest run.
fn run_bytes(manifest: &slatedb::VersionedManifest) -> Vec<u64> {
	manifest
		.compacted()
		.iter()
		.map(|run| run.estimate_size())
		.collect()
}

fn total_bytes(runs: &[u64]) -> u64 {
	runs.iter()
		.fold(0u64, |total, run| total.saturating_add(*run))
}

/// Whether the runs above the oldest hold at least `percent` percent of its bytes. Everything
/// above the oldest run was written after it, so this is how much the tablet grew or was
/// overwritten since its oldest run was last merged, which bounds the stale versions and swept
/// rows that run can still hold. `runs` is newest first.
fn amplified(runs: &[u64], percent: u64) -> bool {
	let Some((oldest, above)) = runs.split_last() else {
		return false;
	};
	if percent == 0 || above.is_empty() {
		return false;
	}
	let above: u128 = above.iter().map(|bytes| u128::from(*bytes)).sum();
	above * 100 >= u128::from(*oldest) * u128::from(percent)
}

/// The longest random part of the wait before a tablet's first rewrite, in `min_interval_ms`.
///
/// Every open draws the wait again. Without a cap an 8 GiB tablet would wait up to 16 hours with
/// the default limits, so frequent deploys or moves between workers could postpone its rewrite
/// without end. Four intervals keep that to an hour. Zero was rejected: every tablet of a worker
/// would become eligible in the same minute after a deploy.
const MAX_FIRST_REWRITE_JITTER_INTERVALS: u64 = 4;

/// The random part of the wait before the first rewrite of a tablet that holds `bytes` is drawn
/// from zero to this: the wait such a rewrite costs, up to the cap.
fn first_rewrite_jitter_ms(limits: &CleanupLimits, bytes: u64) -> u64 {
	let cap_ms = limits
		.min_interval_ms
		.saturating_mul(MAX_FIRST_REWRITE_JITTER_INTERVALS);
	rewrite_wait_ms(limits, bytes).min(cap_ms)
}

/// How long a tablet waits after a rewrite of `bytes` before its next one: one
/// `min_interval_ms` for each `pace_bytes` the rewrite took, so the bytes a tablet's rewrites
/// read and write stay under `pace_bytes` per `min_interval_ms` however large the tablet is.
fn rewrite_wait_ms(limits: &CleanupLimits, bytes: u64) -> u64 {
	let intervals = bytes.div_ceil(limits.pace_bytes.max(1)).max(1);
	limits.min_interval_ms.saturating_mul(intervals)
}

#[derive(Clone)]
struct Admission {
	durable: u64,
	// An interrupted scan keeps its permit until the reader observes cancellation.
	permit: Arc<OwnedSemaphorePermit>,
}

#[derive(Default)]
enum Probe {
	#[default]
	Paused,
	Allowed(Admission),
	Found {
		scope: Scope,
		claim_log: u16,
		seq: u64,
		durable: u64,
	},
}

/// Why a tablet's sorted runs are merged into one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RewriteReason {
	/// The runs above the oldest outgrew their share of it.
	Amplification,
	/// A probe found a delete that a merge of every SST drops.
	DeleteMarker,
}

impl RewriteReason {
	fn label(self) -> &'static str {
		match self {
			Self::Amplification => "amplification",
			Self::DeleteMarker => "delete_marker",
		}
	}
}

struct RewritePermits {
	reclaim: OwnedSemaphorePermit,
	merge: OwnedSemaphorePermit,
}

/// A rewrite the scheduler is about to propose, with the reclaim permit it runs under.
struct Proposal {
	spec: CompactionSpec,
	permit: OwnedSemaphorePermit,
	reason: RewriteReason,
	/// Highest SlateDB sequence provably covered by this rewrite's sorted-run inputs.
	complete_input_through: Option<u64>,
}

/// The tablet's rewrite and the worker's reclaim permit it holds. The permit is taken when the
/// rewrite is proposed and is reserved for the rewrite's job, whose compaction filter takes it
/// on the first attempt that creates one. It is released here when SlateDB never runs the
/// proposal, when the job ends, or when the reservation ends before an attempt reached its
/// filter.
enum Rewrite {
	Proposed {
		spec: CompactionSpec,
		permit: OwnedSemaphorePermit,
		proposed_boot_ms: u64,
		reason: RewriteReason,
		/// The sorted-run bytes the rewrite takes as input.
		bytes: u64,
		complete_input_through: Option<u64>,
	},
	Active {
		id: u128,
		destination: u32,
		/// Present until the job's filter takes it or the reservation ends.
		permit: Option<OwnedSemaphorePermit>,
		/// When the permit stops being reserved for a job that has not taken it: one
		/// `min_interval_ms` after the proposal.
		reserved_until_boot_ms: u64,
		complete_input_through: Option<u64>,
	},
}

/// How the filter of a compaction gets its reclaim permit.
pub(super) enum MergeAdmission {
	/// Not a rewrite this tablet owner proposed. Native and inherited jobs need no reclaim
	/// permit, but a validated native merge covering every sorted run can still report its
	/// `complete_input_through` watermark.
	Unmetered { complete_input_through: Option<u64> },
	/// The permit the rewrite took when it was proposed, along with the sequence watermark its
	/// sorted-run inputs provably cover.
	Held {
		permit: OwnedSemaphorePermit,
		complete_input_through: Option<u64>,
	},
	/// The permit of the rewrite's proposal went to an earlier attempt's filter or its
	/// reservation ended, so this attempt waits for a permit.
	Wait {
		permits: Arc<Semaphore>,
		complete_input_through: Option<u64>,
	},
}

#[derive(Default)]
struct State {
	pending: BTreeMap<Scope, u64>,
	waiting_for_cold: BTreeMap<Scope, BTreeMap<u16, u64>>,
	probe: Probe,
	rewrite: Option<Rewrite>,
	/// Observed L0 front views `(view_id, last_l0_seq)`. Once a tracked view is no longer in
	/// `manifest.l0()`, every write through its recorded `last_l0_seq` has been compacted into
	/// `manifest.compacted()`.
	observed_l0_fronts: Vec<(u128, u64)>,
	/// Highest SlateDB sequence provably compacted into `manifest.compacted()` with no entries
	/// at or below it remaining in `manifest.l0()`.
	compacted_through: Option<u64>,
	/// Active native compactions whose validated sources cover every sorted run in
	/// `manifest.compacted()`, keyed by destination sorted-run ID: `(job_id, through)`.
	full_coverage: BTreeMap<u32, (u128, u64)>,
	/// Earliest time of the tablet's next rewrite, whatever it is for. Probes wait for it too,
	/// since a probe only finds work for a rewrite.
	next_compaction_boot_ms: u64,
	/// Draws the random part of the wait before the tablet's first rewrite. Taken by the first
	/// proposal, which is the first to see how large the tablet is.
	first_rewrite_rng: Option<RngStream>,
	/// Earliest time the next refused rewrite is counted. The waits of
	/// `next_compaction_boot_ms` do not apply to it: they space out rewrites, and a tablet above
	/// `max_input_bytes` gets none however long it waits.
	next_refusal_boot_ms: u64,
	/// Since when an amplification rewrite has been due but waiting for an empty L0. The wait
	/// keeps running while native compaction is busy, so a tablet that is rarely idle is not
	/// made to start it again each time.
	amplified_boot_ms: Option<u64>,
}

impl State {
	/// Puts the tablet's first rewrite one `min_interval_ms` after its database opened.
	///
	/// A restarted worker opens all its tablets at once, and each would otherwise start the
	/// rewrite its last owner was due. A rewrite also keeps every version of a volume whose
	/// retention this process has not loaded, and volumes load as they are written or read, so
	/// one right after the open would spend the tablet's budget while reclaiming little.
	fn open(&mut self, limits: &CleanupLimits, now: Option<u64>) {
		// A clock that failed once stays failed, so a tablet that cannot read it never proposes
		// a rewrite either.
		self.next_compaction_boot_ms =
			now.map_or(u64::MAX, |now| now.saturating_add(limits.min_interval_ms));
		self.next_refusal_boot_ms = self.next_compaction_boot_ms;
	}

	/// Puts the first rewrite of a tablet that holds `bytes` when it opens off by a random time
	/// below [`first_rewrite_jitter_ms`].
	///
	/// The waits between rewrites are kept in memory, so every tablet of a restarted worker is
	/// eligible again one interval after it opens. Without the random part all of them would
	/// start in that same minute, and a large one before most of its volumes loaded their
	/// retention, which it needs to drop anything. A tablet within `pace_bytes` is cheap to
	/// rewrite and does not wait longer.
	fn jitter_first_rewrite(&mut self, limits: &CleanupLimits, bytes: u64) {
		let Some(mut rng) = self.first_rewrite_rng.take() else {
			return;
		};
		if bytes > limits.pace_bytes {
			let window_ms = first_rewrite_jitter_ms(limits, bytes).max(1);
			self.next_compaction_boot_ms = self
				.next_compaction_boot_ms
				.saturating_add(rng.gen_range(0..window_ms));
		}
	}

	/// Forgets the tablet's rewrite once no job of it is active.
	fn forget_finished_rewrite(&mut self, limits: &CleanupLimits, view: &CompactorStateView) {
		self.full_coverage.retain(|_, (id, _)| {
			view.compactions().is_some_and(|jobs| {
				jobs.recent_compactions()
					.any(|job| job.active() && u128::from(job.id()) == *id)
			})
		});
		let Some(rewrite) = &self.rewrite else { return };
		let active = view.compactions().is_some_and(|jobs| {
			jobs.recent_compactions()
				.filter(|job| job.active())
				.any(|job| match rewrite {
					Rewrite::Proposed { spec, .. } => job.spec() == spec,
					Rewrite::Active { id, .. } => u128::from(job.id()) == *id,
				})
		});
		if !active {
			self.forget_rewrite(limits);
		}
	}

	/// Drops the tablet's rewrite, which releases a reclaim permit its filter never took. A
	/// proposal SlateDB never submitted read nothing, so it is charged one `min_interval_ms`
	/// instead of the wait its bytes would have cost.
	fn forget_rewrite(&mut self, limits: &CleanupLimits) {
		if let Some(Rewrite::Proposed {
			proposed_boot_ms, ..
		}) = &self.rewrite
		{
			self.next_compaction_boot_ms = proposed_boot_ms.saturating_add(limits.min_interval_ms);
		}
		self.rewrite = None;
	}

	/// Releases the reclaim permit a rewrite's job has not taken by the end of its reservation.
	///
	/// An attempt of the job takes the permit when it creates its filter. SlateDB retries an
	/// attempt that fails before that for as long as the tablet is open, so a tablet whose
	/// rewrite cannot read its input would otherwise keep one of the worker's permits. The
	/// default `min_interval_ms` is far longer than an attempt needs to reach its filter, and
	/// an attempt that gets there after the reservation waits for a permit.
	fn release_lapsed_permit(&mut self, now: u64) {
		let Some(Rewrite::Active {
			permit,
			reserved_until_boot_ms,
			..
		}) = &mut self.rewrite
		else {
			return;
		};
		if permit.is_some() && now >= *reserved_until_boot_ms {
			*permit = None;
			tracing::warn!(
				"released the reclaim permit reserved for a reclaim rewrite, its compaction job has not started merging and is likely failing to read its input"
			);
		}
	}

	fn owns(&self, admission: &Admission) -> bool {
		matches!(&self.probe, Probe::Allowed(current) if Arc::ptr_eq(&current.permit, &admission.permit))
	}

	fn pause(&mut self) {
		if let Probe::Found { scope, .. } = std::mem::take(&mut self.probe) {
			self.queue_retry(scope, 0);
		}
	}

	fn queue_retry(&mut self, scope: Scope, at_boot_ms: u64) {
		self.pending.entry(scope).or_insert(at_boot_ms);
	}

	/// Whether an idle tablet whose sorted runs are `runs`, newest first, is rewritten for
	/// amplification at `now`.
	///
	/// The rewrite prefers a poll that finds L0 empty, since only then does it hold every SST
	/// and drop deletes too, but waits no longer than `min_interval_ms` for one, so a tablet
	/// that always has flushed SSTs is still rewritten.
	fn amplification_due(
		&mut self,
		limits: &CleanupLimits,
		runs: &[u64],
		l0_empty: bool,
		now: u64,
	) -> bool {
		if !amplified(runs, limits.amplification_percent) {
			self.amplified_boot_ms = None;
			return false;
		}
		let since = *self.amplified_boot_ms.get_or_insert(now);
		l0_empty || now >= since.saturating_add(limits.min_interval_ms)
	}

	/// Counts the amplification rewrite that a tablet above `max_input_bytes` is due and does
	/// not get, once per `min_interval_ms`, so the count follows how long the tablet goes
	/// without rewrites instead of how often the scheduler runs. Deletes are not counted: the
	/// tablet's volumes are not probed, so none is known to be droppable.
	fn refuse_due_rewrite(
		&mut self,
		limits: &CleanupLimits,
		runs: &[u64],
		l0_empty: bool,
		now: u64,
	) {
		if now < self.next_refusal_boot_ms || !self.amplification_due(limits, runs, l0_empty, now) {
			return;
		}
		crate::metrics::RECLAIM_REWRITES_REFUSED
			.with_label_values(&[RewriteReason::Amplification.label()])
			.inc();
		self.next_refusal_boot_ms = now.saturating_add(limits.min_interval_ms);
	}

	/// Tracks which L0 SSTs have been compacted into `manifest.compacted()` so a full
	/// sorted-run rewrite knows the highest SlateDB sequence its inputs provably cover even
	/// when newer L0 SSTs are still present.
	fn observe_manifest(&mut self, manifest: &slatedb::VersionedManifest) {
		if !manifest.segments().is_empty() {
			return;
		}
		let l0_view_ids: Vec<u128> = manifest
			.l0()
			.iter()
			.map(|view| u128::from(view.id))
			.collect();
		let has_compacted_l0 =
			manifest.last_compacted_l0_sst_view_id().is_some() && !manifest.compacted().is_empty();
		self.observe_l0_state(&l0_view_ids, manifest.last_l0_seq(), has_compacted_l0);
	}

	fn observe_l0_state(&mut self, l0_view_ids: &[u128], last_l0_seq: u64, has_compacted_l0: bool) {
		if l0_view_ids.is_empty() {
			self.observed_l0_fronts.clear();
			self.compacted_through = Some(self.compacted_through.unwrap_or(0).max(last_l0_seq));
			return;
		}
		// SlateDB assigns strictly increasing sequences across L0 SSTs and only removes SSTs
		// from the tail of `l0` when compacting them into `compacted`. Once an observed L0
		// front leaves `l0`, it and every older L0 SST are in `compacted`.
		if has_compacted_l0 {
			let mut compacted = self.compacted_through;
			self.observed_l0_fronts.retain(|&(view_id, seq)| {
				if l0_view_ids.contains(&view_id) {
					true
				} else {
					compacted = Some(compacted.unwrap_or(0).max(seq));
					false
				}
			});
			self.compacted_through = compacted;
		} else {
			self.observed_l0_fronts
				.retain(|&(view_id, _)| l0_view_ids.contains(&view_id));
		}
		if let Some(&front_id) = l0_view_ids.first()
			&& !self
				.observed_l0_fronts
				.iter()
				.any(|&(id, _)| id == front_id)
		{
			self.observed_l0_fronts.push((front_id, last_l0_seq));
		}
	}

	/// Records a proposed rewrite of `runs` and when the tablet may be rewritten next.
	fn begin_rewrite(
		&mut self,
		limits: &CleanupLimits,
		proposal: Proposal,
		runs: &[u64],
		now: u64,
	) {
		let bytes = total_bytes(runs);
		self.rewrite = Some(Rewrite::Proposed {
			spec: proposal.spec,
			permit: proposal.permit,
			proposed_boot_ms: now,
			reason: proposal.reason,
			bytes,
			complete_input_through: proposal.complete_input_through,
		});
		self.next_compaction_boot_ms = now.saturating_add(rewrite_wait_ms(limits, bytes));
		self.amplified_boot_ms = None;
	}
}

/// Coalesces volume requests between the retention catalog, filter and idle compactor.
#[derive(Default)]
pub struct Reclamation {
	enabled: AtomicBool,
	budget: CleanupBudget,
	state: Mutex<State>,
	ready: tokio::sync::Notify,
}

impl Reclamation {
	pub(super) fn with_budget(budget: CleanupBudget) -> Self {
		Self {
			budget,
			..Self::default()
		}
	}

	/// Spreads the first rewrites of large tablets over up to
	/// [`MAX_FIRST_REWRITE_JITTER_INTERVALS`] with draws from `rng`. Call it before the
	/// tablet's database opens, since the first proposal decides the wait. A tablet without it
	/// is eligible one `min_interval_ms` after the open whatever its size.
	pub fn jitter_first_rewrite(&self, rng: RngStream) {
		self.state.lock().first_rewrite_rng = Some(rng);
	}

	/// How the filter of a compaction into `destination` is admitted. Only a rewrite proposed
	/// and validated by this tablet owner runs under a reclaim permit.
	pub(super) fn merge_admission(&self, destination: u32) -> MergeAdmission {
		let mut state = self.state.lock();
		match &mut state.rewrite {
			Some(Rewrite::Active {
				destination: active,
				permit,
				complete_input_through,
				..
			}) if *active == destination => match permit.take() {
				Some(permit) => MergeAdmission::Held {
					permit,
					complete_input_through: *complete_input_through,
				},
				None => MergeAdmission::Wait {
					permits: self.budget.merges.clone(),
					complete_input_through: *complete_input_through,
				},
			},
			Some(Rewrite::Active { .. }) | Some(Rewrite::Proposed { .. }) | None => {
				MergeAdmission::Unmetered {
					complete_input_through: state
						.full_coverage
						.get(&destination)
						.map(|&(_, through)| through),
				}
			}
		}
	}

	pub(super) fn wait_for_cold(&self, catalog: &Catalog, scope: &Scope, claim_log: u16, seq: u64) {
		if !self.enabled.load(Ordering::Relaxed) {
			return;
		}
		// Use the same catalog -> reclamation lock order as publication.
		let catalog = catalog.lock();
		let Some(retention) = catalog.get(scope) else {
			return;
		};
		let mut state = self.state.lock();
		if retention.cold_of(claim_log) >= seq {
			state.pending.insert(scope.clone(), 0);
		} else {
			let waiting = state
				.waiting_for_cold
				.entry(scope.clone())
				.or_default()
				.entry(claim_log)
				.or_insert(seq);
			*waiting = (*waiting).min(seq);
		}
	}

	pub(super) fn wake_for_cold(&self, scope: &Scope, claim_log: u16, cold: u64) {
		let mut state = self.state.lock();
		let Some(waiting) = state.waiting_for_cold.get_mut(scope) else {
			return;
		};
		if waiting.get(&claim_log).is_some_and(|seq| *seq <= cold) {
			waiting.remove(&claim_log);
			if waiting.is_empty() {
				state.waiting_for_cold.remove(scope);
			}
			state.pending.insert(scope.clone(), 0);
		}
	}

	pub(super) fn forget(&self, scope: &Scope) {
		let mut state = self.state.lock();
		state.waiting_for_cold.remove(scope);
		state.pending.remove(scope);
	}

	pub(super) fn queue(&self, scope: &Scope) {
		if self.enabled.load(Ordering::Relaxed) {
			self.state.lock().pending.insert(scope.clone(), 0);
		}
	}

	pub fn start(
		self: &Arc<Self>,
		env: &dyn rivet_env::Env,
		store: Arc<FilesystemStore>,
	) -> ReclamationProbe {
		let reclamation = self.clone();
		ReclamationProbe(Some(env.spawn(Box::pin(async move {
			loop {
				reclamation.ready.notified().await;
				reclamation.inspect_pending(&store).await;
			}
		}))))
	}

	// Called after the coordinator and embedded worker have both joined.
	pub(super) fn release_after_close(&self) {
		let mut state = self.state.lock();
		state.pause();
		state.rewrite = None;
		state.observed_l0_fronts.clear();
		state.compacted_through = None;
		state.full_coverage.clear();
	}

	fn compacted_through(&self) -> Option<u64> {
		self.state.lock().compacted_through
	}

	async fn inspect_pending(&self, store: &FilesystemStore) -> Option<bool> {
		let (admission, now, scopes) = {
			let mut state = self.state.lock();
			let Probe::Allowed(admission) = &state.probe else {
				return None;
			};
			let admission = admission.clone();
			let Ok(now) = store.clock.boot_ms() else {
				state.pause();
				return None;
			};
			let mut scopes = Vec::new();
			state.pending.retain(|scope, at| {
				if *at > now {
					return true;
				}
				scopes.push(scope.clone());
				false
			});
			(admission, now, scopes)
		};

		let mut found = false;
		for scope in scopes {
			let result = if self.still_allowed(store, &admission) {
				match self.inspect_scope(store, &scope, &admission, now).await {
					Ok(result) => result,
					Err(error) => {
						tracing::warn!(%error, "failed to inspect stranded Depot delete markers");
						Inspection::Retry(now.saturating_add(self.budget.limits.min_interval_ms))
					}
				}
			} else {
				Inspection::Retry(0)
			};
			let mut state = self.state.lock();
			if !state.owns(&admission) {
				state.queue_retry(scope, 0);
				continue;
			}
			match result {
				Inspection::Found { claim_log, seq } => {
					state.probe = Probe::Found {
						scope,
						claim_log,
						seq,
						durable: admission.durable,
					};
					found = true;
				}
				Inspection::Retry(at) => state.queue_retry(scope, at),
				Inspection::Clear => {}
			}
		}
		let mut state = self.state.lock();
		if state.owns(&admission) {
			state.pause();
		}
		Some(found)
	}

	fn still_allowed(&self, store: &FilesystemStore, admission: &Admission) -> bool {
		store.guard.may_send() && self.state.lock().owns(admission)
	}

	async fn inspect_scope(
		&self,
		store: &FilesystemStore,
		scope: &Scope,
		admission: &Admission,
		now: u64,
	) -> anyhow::Result<Inspection> {
		let durable = admission.durable;
		let manifest = store.db.manifest();
		if !has_sorted_runs(&manifest)
			|| self
				.compacted_through()
				.is_none_or(|current| current < durable)
		{
			return Ok(Inspection::Retry(0));
		}
		{
			let catalog = store.catalog.lock();
			let Some(retention) = catalog.get(scope) else {
				return Ok(Inspection::Clear);
			};
			if !retention.knows_base() || retention.has_base || !retention.has_cold() {
				return Ok(Inspection::Clear);
			}
			if retention
				.cold_barrier
				.is_none_or(|barrier| barrier > durable)
			{
				return Ok(Inspection::Retry(0));
			}
		}
		let mut rows = scan::scan_unfiltered(
			&store.db,
			IncarnationPrefix::new(scope.hash, scope.name.clone(), scope.incarnation).pack(),
			..,
			&ScanOptions::default()
				.with_durability_filter(DurabilityLevel::Remote)
				.with_read_ahead_bytes(PROBE_READ_AHEAD_BYTES),
			UnfilteredScanReason::Compaction,
		)
		.await?;
		let mut result = Inspection::Clear;
		let mut future_deletes = BTreeMap::<u16, u64>::new();
		let mut previous = Bytes::new();
		let mut checked = 0;
		while let Some(row) = rows.next().await? {
			if checked % 128 == 0 && !self.still_allowed(store, admission) {
				return Ok(Inspection::Retry(0));
			}
			checked += 1;
			let Some(prefix_len) = versioned_row_prefix_len(&row.key) else {
				continue;
			};
			let prefix = row.key.slice(..prefix_len);
			if prefix == previous {
				continue;
			}
			// Ignore a delete superseded by a later write to the same logical key.
			previous = prefix;
			let Ok((_, key, seq)) = decode_key(&row.key) else {
				continue;
			};
			let Ok((claim_log, true)) = row_stamp(&key, row.value) else {
				continue;
			};
			let catalog = store.catalog.lock();
			let Some(retention) = catalog.get(scope) else {
				continue;
			};
			if seq > retention.cold_of(claim_log) && retention.permits_delete(claim_log, seq) {
				let pending = future_deletes.entry(claim_log).or_insert(seq);
				*pending = (*pending).min(seq);
			}
			let Some(at) = ready_at(retention, claim_log, seq, durable) else {
				continue;
			};
			if at <= now {
				result = Inspection::Found { claim_log, seq };
				break;
			}
			// The oldest deadline at which at least one marker can be reclaimed.
			result = Inspection::Retry(match result {
				Inspection::Retry(previous) => at.min(previous),
				_ => at,
			});
		}
		if !has_sorted_runs(&store.db.manifest())
			|| self
				.compacted_through()
				.is_none_or(|current| current < durable)
			|| !self.still_allowed(store, admission)
		{
			return Ok(Inspection::Retry(0));
		}
		for (claim_log, seq) in future_deletes {
			self.wait_for_cold(&store.catalog, scope, claim_log, seq);
		}
		Ok(result)
	}
}

enum Inspection {
	Clear,
	Retry(u64),
	Found { claim_log: u16, seq: u64 },
}

fn ready_at(retention: &Retention, claim_log: u16, seq: u64, durable: u64) -> Option<u64> {
	if seq > retention.cold_of(claim_log)
		|| !retention.permits_delete(claim_log, seq)
		|| retention
			.cold_barrier
			.is_none_or(|barrier| barrier > durable)
	{
		return None;
	}
	Some(
		retention
			.sessions
			.values()
			.filter(|(pin, _)| !pin.contains(claim_log, seq))
			.map(|(_, expires)| *expires)
			.max()
			.unwrap_or(0),
	)
}

/// The cold store stops this reader before it closes the database.
pub struct ReclamationProbe(Option<rivet_env::TaskHandle>);

impl ReclamationProbe {
	pub async fn stop(mut self) {
		if let Some(task) = self.0.take() {
			task.abort();
			if let Err(error) = task.join().await
				&& !error.is_cancelled()
			{
				tracing::error!(%error, "Depot reclamation probe stopped unexpectedly");
			}
		}
	}
}

impl Drop for ReclamationProbe {
	fn drop(&mut self) {
		if let Some(task) = &self.0 {
			task.abort();
		}
	}
}

#[cfg(test)]
impl Reclamation {
	pub(super) fn install_test_active_rewrite(
		&self,
		destination: u32,
		complete_input_through: Option<u64>,
	) {
		let permit = self
			.budget
			.reclaim_permit()
			.expect("test cleanup budget should have a free permit");
		self.state.lock().rewrite = Some(Rewrite::Active {
			id: 1,
			destination,
			permit: Some(permit),
			reserved_until_boot_ms: u64::MAX,
			complete_input_through,
		});
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn observe_l0_advances_compacted_through_when_l0_drains_with_newer_l0_present() {
		let mut state = State::default();

		// Boot with one uncompacted L0 SST.
		state.observe_l0_state(&[1], 100, false);
		assert_eq!(state.compacted_through, None);

		// A second and third L0 SST flush before any drain completes.
		state.observe_l0_state(&[2, 1], 150, false);
		state.observe_l0_state(&[3, 2, 1], 200, false);
		assert_eq!(state.compacted_through, None);

		// L0 SSTs 1 and 2 drain into compacted while L0 SST 3 remains uncompacted.
		state.observe_l0_state(&[3], 200, true);
		assert_eq!(state.compacted_through, Some(150));

		// L0 SST 3 drains while L0 SST 4 arrives; compacted_through advances to 200, not 250.
		state.observe_l0_state(&[4], 250, true);
		assert_eq!(state.compacted_through, Some(200));

		// Empty L0 advances to last_l0_seq directly.
		state.observe_l0_state(&[], 250, true);
		assert_eq!(state.compacted_through, Some(250));
	}

	#[test]
	fn observe_l0_does_not_advance_until_observed_front_leaves_l0() {
		let mut state = State::default();

		// First observation sees [2, 1] together at seq 150 (1 was never observed alone).
		state.observe_l0_state(&[2, 1], 150, true);
		assert_eq!(state.compacted_through, None);

		// Only SST 1 drains; SST 2 is still in L0, so 150 is NOT yet fully compacted.
		state.observe_l0_state(&[3, 2], 200, true);
		assert_eq!(state.compacted_through, None);

		// Once SST 2 also leaves L0, 150 is provably compacted.
		state.observe_l0_state(&[3], 200, true);
		assert_eq!(state.compacted_through, Some(150));
	}

	#[test]
	fn merge_admission_pins_complete_input_through_against_later_l0_drains() {
		let reclamation = Reclamation::with_budget(CleanupBudget::new(CleanupLimits {
			concurrency: 1,
			..CleanupLimits::default()
		}));
		reclamation.install_test_active_rewrite(0, Some(150));

		// A later L0 drain advances state.compacted_through to 250 while the rewrite is active.
		reclamation.state.lock().compacted_through = Some(250);

		// An unrelated destination is unmetered with no coverage.
		assert!(matches!(
			reclamation.merge_admission(7),
			MergeAdmission::Unmetered {
				complete_input_through: None
			}
		));

		// The active rewrite receives the 150 watermark captured at proposal time, not 250.
		match reclamation.merge_admission(0) {
			MergeAdmission::Held {
				complete_input_through,
				..
			} => assert_eq!(complete_input_through, Some(150)),
			_ => panic!("expected Held admission for active rewrite"),
		}

		// A retry of the same active rewrite also stays pinned to 150.
		match reclamation.merge_admission(0) {
			MergeAdmission::Wait {
				complete_input_through,
				..
			} => assert_eq!(complete_input_through, Some(150)),
			_ => panic!("expected Wait admission on retry"),
		}
	}
}
