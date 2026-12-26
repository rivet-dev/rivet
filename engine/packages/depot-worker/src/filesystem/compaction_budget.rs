//! The limit on compactions that run at once across every tablet of one storage worker.
//!
//! SlateDB bounds the compactions of one database, so a worker with many tablets needs a bound
//! of its own. Every compaction holds its permits in its filter, which SlateDB creates when a job
//! starts and drops when the job ends. L0 drains and sorted-run merges share one limit, and
//! merges have a lower one of their own: a merge reads whole sorted runs and can run for hours,
//! and a drain that cannot start stalls the tablet's memtable flushes, so the difference between
//! the two limits is always free for drains.
//!
//! A tablet takes a merge permit before it proposes a merge, and the permit is reserved for that
//! merge until its filter takes it. Looking at the free permits without taking one would let
//! several tablets propose a merge for the same permit, and all but one would then hold their
//! sorted runs in a queued job. The one merge that is proposed without a permit is an urgent one,
//! which L0 cannot drain without: it waits in line in its filter instead.
//!
//! Permits are taken in one order: a reclaim rewrite's own permit, then a merge permit, then a
//! permit for the compaction. Nothing waits while it holds the last one, so no two compactions
//! wait for each other. A reservation ends after a fixed time, so a merge permit reserved for a
//! rewrite that waits for its reclaim permit cannot block that order for good.

use parking_lot::Mutex;
use rivet_env::{Clock, TimeoutError};
use rivet_metrics::{GaugeGuardExt, IntGaugeGuard};
use slatedb::compactor::{CompactionSpec, CompactorStateView, SourceId};
use std::{
	collections::{BTreeMap, BTreeSet},
	pin::pin,
	sync::Arc,
	time::{Duration, Instant},
};
use tokio::sync::{AcquireError, OwnedSemaphorePermit, Semaphore};
use uuid::Uuid;

/// How long a compaction that holds up memtable flushes waits for its permits before the worker
/// warns.
const LONG_WAIT: Duration = Duration::from_secs(5);
/// Least time between two warnings of one worker about the same kind of long wait.
const LONG_WAIT_WARN_INTERVAL_MS: u64 = 60_000;
/// How long a merge permit stays reserved for a proposed merge whose job has not reached its
/// filter. A job gets there within one worker poll and the first reads of its input. SlateDB
/// retries a job that fails before that for as long as the tablet is open, so without an end a
/// tablet that cannot read its input would keep the permit from every other tablet.
const MERGE_RESERVATION_MS: u64 = 60_000;

/// Compactions one storage worker runs at once, from `storage.cold_store`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactionLimits {
	/// Compactions of any kind. Capped at the most permits a semaphore holds.
	pub max_compactions: usize,
	/// How many of them may be sorted-run merges, reclaim rewrites included.
	pub max_merges: usize,
}

impl Default for CompactionLimits {
	/// The limits of a worker on the smallest host.
	fn default() -> Self {
		let max_compactions = rivet_config_defaults::cold_store::MIN_PROCESS_COMPACTIONS;
		Self {
			max_compactions,
			max_merges: rivet_config_defaults::cold_store::process_merges(max_compactions),
		}
	}
}

/// What a compaction reads, which decides the permits it needs.
#[derive(Debug)]
pub(super) enum Admission {
	/// Takes at least one L0 SST, so memtable flushes may be waiting for it.
	Drain,
	/// Merges sorted runs only.
	Merge {
		/// The merge permit reserved for it. Without one it waits in line.
		reserved: Option<OwnedSemaphorePermit>,
		/// Whether L0 cannot drain until this merge ends.
		urgent: bool,
	},
}

impl Admission {
	fn label(&self) -> &'static str {
		match self {
			Self::Drain => "drain",
			Self::Merge { .. } => "merge",
		}
	}

	/// The wait that stalls memtable flushes if it goes on, if this is such a compaction.
	fn stalls(&self) -> Option<StallingWait> {
		match self {
			Self::Drain => Some(StallingWait::Drain),
			Self::Merge { urgent: true, .. } => Some(StallingWait::UrgentMerge),
			Self::Merge { urgent: false, .. } => None,
		}
	}
}

/// A wait for permits that holds up a tablet's memtable flushes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StallingWait {
	Drain,
	UrgentMerge,
}

/// Why a merge native compaction wanted was not proposed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Withheld {
	/// Every merge permit of the process is taken.
	ProcessLimit,
	/// It would take the tablet's last compaction slot, which stays free for an L0 drain.
	TabletSlot,
}

impl Withheld {
	pub(super) fn label(self) -> &'static str {
		match self {
			Self::ProcessLimit => "process_limit",
			Self::TabletSlot => "tablet_slot",
		}
	}
}

/// Earliest boot times of the worker's next warnings about long waits.
#[derive(Debug, Default)]
struct NextWarnings {
	drain_boot_ms: u64,
	urgent_merge_boot_ms: u64,
}

/// The compaction permits of one storage worker, shared by every tablet it maintains.
#[derive(Clone, Debug)]
pub struct CompactionBudget {
	limits: CompactionLimits,
	compactions: Arc<Semaphore>,
	merges: Arc<Semaphore>,
	next_warnings: Arc<Mutex<NextWarnings>>,
	/// The tablet whose compactions this handle admits, for the logs. The budget the worker
	/// hands out has none.
	pub(super) tablet_id: Option<Uuid>,
}

impl Default for CompactionBudget {
	fn default() -> Self {
		Self::new(CompactionLimits::default())
	}
}

/// The right to run one compaction, held by its filter until the job ends. The gauges are
/// released before the permits, so they never show more than the limits.
pub(super) struct CompactionPermit {
	_in_flight: IntGaugeGuard,
	_merge_in_flight: Option<IntGaugeGuard>,
	_compaction: OwnedSemaphorePermit,
	_merge: Option<OwnedSemaphorePermit>,
}

impl CompactionBudget {
	pub fn new(limits: CompactionLimits) -> Self {
		let limits = CompactionLimits {
			max_compactions: limits.max_compactions.min(Semaphore::MAX_PERMITS),
			max_merges: limits.max_merges.min(Semaphore::MAX_PERMITS),
		};
		Self {
			limits,
			compactions: Arc::new(Semaphore::new(limits.max_compactions)),
			merges: Arc::new(Semaphore::new(limits.max_merges)),
			next_warnings: Arc::default(),
			tablet_id: None,
		}
	}

	pub fn limits(&self) -> CompactionLimits {
		self.limits
	}

	/// The same permits, with `tablet_id` named in the logs about its compactions.
	pub(crate) fn for_tablet(&self, tablet_id: Uuid) -> Self {
		Self {
			tablet_id: Some(tablet_id),
			..self.clone()
		}
	}

	/// A merge permit, if one is free.
	fn merge_permit(&self) -> Option<OwnedSemaphorePermit> {
		self.merges.clone().try_acquire_owned().ok()
	}

	/// The merge permit of a reclaim rewrite, if taking it leaves another one free. A rewrite
	/// takes every sorted run of a tablet and can run for hours, so rewrites never hold the last
	/// permit, which a merge that some tablet's L0 waits for may need. A worker limited to one
	/// merge has none to leave.
	pub(super) fn rewrite_permit(&self) -> Option<OwnedSemaphorePermit> {
		if self.limits.max_merges < 2 {
			return self.merge_permit();
		}
		// Both are taken at once and one is given back, so two tablets that ask together cannot
		// each count on the permit the other one takes.
		let mut permits = self.merges.clone().try_acquire_many_owned(2).ok()?;
		permits.split(1)
	}

	/// Waits in line for the permits of one compaction.
	async fn admit(
		&self,
		admission: Admission,
		clock: &dyn Clock,
	) -> Result<CompactionPermit, AcquireError> {
		let waiting = crate::metrics::COLD_STORE_COMPACTIONS_WAITING.inc_guard();
		#[allow(
			clippy::disallowed_methods,
			reason = "the wait is only observed in a metric"
		)]
		let started = Instant::now();
		let kind = admission.label();
		let stalls = admission.stalls();
		let mut permits = pin!(self.permits(admission));
		let (merge, compaction) = match stalls {
			None => permits.await?,
			Some(wait) => match rivet_env::timeout(clock, LONG_WAIT, &mut permits).await {
				Ok(permits) => permits?,
				Err(TimeoutError::Elapsed) => {
					self.warn_long_wait(wait, clock);
					permits.await?
				}
				// Without a clock there is no telling how long the compaction waits.
				Err(TimeoutError::Clock(_)) => permits.await?,
			},
		};
		waiting.release();
		crate::metrics::COLD_STORE_COMPACTION_ADMISSION_WAIT_SECONDS
			.with_label_values(&[kind])
			.observe(started.elapsed().as_secs_f64());
		Ok(CompactionPermit {
			_in_flight: crate::metrics::COLD_STORE_COMPACTIONS.inc_guard(),
			_merge_in_flight: merge
				.as_ref()
				.map(|_| crate::metrics::COLD_STORE_MERGES.inc_guard()),
			_compaction: compaction,
			_merge: merge,
		})
	}

	/// The merge permit of a merge, and then the compaction permit.
	async fn permits(
		&self,
		admission: Admission,
	) -> Result<(Option<OwnedSemaphorePermit>, OwnedSemaphorePermit), AcquireError> {
		let merge = match admission {
			Admission::Drain => None,
			Admission::Merge {
				reserved: Some(permit),
				..
			} => Some(permit),
			Admission::Merge { reserved: None, .. } => {
				Some(self.merges.clone().acquire_owned().await?)
			}
		};
		Ok((merge, self.compactions.clone().acquire_owned().await?))
	}

	/// Warns while the compaction is still waiting, since the tablet's writes stall once its L0
	/// is full.
	fn warn_long_wait(&self, wait: StallingWait, clock: &dyn Clock) {
		let Ok(now) = clock.boot_ms() else { return };
		{
			let mut next = self.next_warnings.lock();
			let next = match wait {
				StallingWait::Drain => &mut next.drain_boot_ms,
				StallingWait::UrgentMerge => &mut next.urgent_merge_boot_ms,
			};
			if now < *next {
				return;
			}
			*next = now.saturating_add(LONG_WAIT_WARN_INTERVAL_MS);
		}
		let tablet_id = self.tablet_id.map(tracing::field::display);
		let waited_ms = LONG_WAIT.as_millis() as u64;
		let compactions = self.limits.max_compactions - self.compactions.available_permits();
		let merges = self.limits.max_merges - self.merges.available_permits();
		match wait {
			StallingWait::Drain => tracing::warn!(
				tablet_id,
				waited_ms,
				compactions,
				max_compactions = self.limits.max_compactions,
				merges,
				max_merges = self.limits.max_merges,
				"an l0 drain is waiting for a process compaction permit and memtable flushes stall once l0 is full; raise storage.cold_store.max_process_compactions, or lower storage.cold_store.max_process_merges if merges hold the permits"
			),
			StallingWait::UrgentMerge => tracing::warn!(
				tablet_id,
				waited_ms,
				compactions,
				max_compactions = self.limits.max_compactions,
				merges,
				max_merges = self.limits.max_merges,
				"a sorted-run merge that l0 cannot drain without is waiting for a process permit and memtable flushes stall once l0 is full; raise storage.cold_store.max_process_merges, and storage.cold_store.max_process_compactions with it"
			),
		}
	}
}

/// An active compaction of a tablet, as its scheduler sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ActiveJob {
	destination: u32,
	drains_l0: bool,
	/// The newest sorted run it takes. Newer runs have higher ids.
	newest_run: Option<u32>,
}

/// What the scheduler knows about a tablet when it decides which merges to propose.
#[derive(Clone, Copy, Debug)]
pub(super) struct ProposalLimits {
	/// Whether L0 holds enough SSTs for a drain.
	pub(super) l0_drain_due: bool,
	/// Merges the tablet runs at once.
	pub(super) merge_slots: usize,
	/// The boot time now, if the clock can be read.
	pub(super) now: Option<u64>,
}

struct Reserved {
	permit: OwnedSemaphorePermit,
	/// When the reservation ends for a job that has not reached its filter.
	until_boot_ms: u64,
}

#[derive(Default)]
struct TabletState {
	/// Destinations of the tablet's active compactions that take an L0 SST.
	drains: BTreeSet<u32>,
	/// The active compactions that merge sorted runs only, by destination, with the newest run
	/// each one takes.
	merges: BTreeMap<u32, Option<u32>>,
	/// Merge permits of proposed merges whose filters have not taken them, by destination.
	reserved: BTreeMap<u32, Reserved>,
	/// Destinations of the merges that were proposed as urgent.
	urgent: BTreeSet<u32>,
}

/// One tablet's compactions under the worker's budget. Its scheduler, which sees what each job
/// reads, and its filter, which only learns a job's destination, share it.
#[derive(Default)]
pub(super) struct TabletCompactions {
	pub(super) budget: CompactionBudget,
	state: Mutex<TabletState>,
}

impl TabletCompactions {
	pub(super) fn new(budget: CompactionBudget) -> Self {
		Self {
			budget,
			state: Mutex::default(),
		}
	}

	/// Notes the tablet's active compactions, and releases the merge permits reserved for jobs
	/// that are not among them: SlateDB never accepted the proposal, or the job failed. The
	/// scheduler calls this for every job SlateDB submits, before a worker can start it.
	pub(super) fn record(&self, view: &CompactorStateView) {
		let jobs = view
			.compactions()
			.into_iter()
			.flat_map(|jobs| jobs.recent_compactions())
			.filter(|job| job.active())
			.filter_map(|job| active_job(job.spec()));
		self.record_active(jobs);
	}

	fn record_active(&self, jobs: impl Iterator<Item = ActiveJob>) {
		let mut state = self.state.lock();
		state.drains.clear();
		state.merges.clear();
		for job in jobs {
			if job.drains_l0 {
				state.drains.insert(job.destination);
			} else {
				state.merges.insert(job.destination, job.newest_run);
			}
		}
		let TabletState {
			merges,
			reserved,
			urgent,
			..
		} = &mut *state;
		reserved.retain(|destination, _| merges.contains_key(destination));
		urgent.retain(|destination| merges.contains_key(destination));
	}

	/// Releases the permits reserved for jobs that did not reach their filter in time. An
	/// attempt that gets there later waits in line.
	pub(super) fn release_lapsed(&self, now: u64) {
		self.state.lock().reserved.retain(|destination, reserved| {
			let keep = now < reserved.until_boot_ms;
			if !keep {
				tracing::warn!(
					tablet_id = self.budget.tablet_id.map(tracing::field::display),
					destination,
					"released the merge permit reserved for a sorted-run merge, its compaction job has not started merging and is likely failing to read its input"
				);
			}
			keep
		});
	}

	/// Keeps `permit` for the merge into `destination` until its filter takes it.
	pub(super) fn reserve(&self, destination: u32, permit: OwnedSemaphorePermit, now: Option<u64>) {
		let until_boot_ms = now.map_or(u64::MAX, |now| now.saturating_add(MERGE_RESERVATION_MS));
		self.state.lock().reserved.insert(
			destination,
			Reserved {
				permit,
				until_boot_ms,
			},
		);
	}

	/// The compactions to propose out of the ones native compaction wants. Every L0 drain is,
	/// and a merge is if the tablet has a slot for it and the worker a merge permit, which is
	/// then reserved for it. The scheduler calls this after [`Self::record`].
	pub(super) fn admit_proposals(
		&self,
		mut specs: Vec<CompactionSpec>,
		limits: ProposalLimits,
	) -> Vec<CompactionSpec> {
		let mut unblocks_l0 = limits.l0_drain_due
			&& self.state.lock().drains.is_empty()
			&& !specs.iter().any(CompactionSpec::has_l0_sources);
		let mut merges = self.state.lock().merges.len();
		specs.retain(|spec| {
			if spec.has_l0_sources() {
				return true;
			}
			let Some(job) = active_job(spec) else {
				return true;
			};
			// Native compaction proposes merges of newer runs first, and those are the runs that
			// keep L0 from draining, so only the first one can be urgent.
			let urgent = std::mem::take(&mut unblocks_l0) && self.is_newest_merge(&job);
			let withheld = if merges >= limits.merge_slots && !urgent {
				Some(Withheld::TabletSlot)
			} else if let Some(permit) = self.budget.merge_permit() {
				self.reserve(job.destination, permit, limits.now);
				None
			} else if urgent {
				None
			} else {
				Some(Withheld::ProcessLimit)
			};
			if let Some(reason) = withheld {
				crate::metrics::COLD_STORE_MERGES_WITHHELD
					.with_label_values(&[reason.label()])
					.inc();
				return false;
			}
			if urgent {
				self.state.lock().urgent.insert(job.destination);
			}
			merges += 1;
			true
		});
		specs
	}

	/// Whether no active merge takes a newer run than `job` does. If one does, L0 waits for that
	/// one, and `job` would not let it drain any sooner.
	fn is_newest_merge(&self, job: &ActiveJob) -> bool {
		self.state
			.lock()
			.merges
			.values()
			.all(|newest_run| *newest_run < job.newest_run)
	}

	/// Waits for the permits of the compaction into `destination`. A job the scheduler has not
	/// seen counts as a merge, the kind that leaves room for drains. That is only a job left by
	/// the tablet's last owner that starts before this owner's scheduler first runs.
	///
	/// A merge permit reserved for the job is used once. A later attempt of the job waits in
	/// line for another.
	pub(super) async fn admit(
		&self,
		destination: u32,
		clock: &dyn Clock,
	) -> Result<CompactionPermit, AcquireError> {
		let admission = {
			let mut state = self.state.lock();
			if state.drains.contains(&destination) {
				Admission::Drain
			} else {
				Admission::Merge {
					reserved: state
						.reserved
						.remove(&destination)
						.map(|reserved| reserved.permit),
					urgent: state.urgent.contains(&destination),
				}
			}
		};
		self.budget.admit(admission, clock).await
	}

	/// Gives back every reserved permit once the tablet proposes nothing more. The filter
	/// supplier can outlive the database, so dropping this struct would release them too late.
	pub(super) fn release_after_close(&self) {
		self.state.lock().reserved.clear();
	}
}

/// The compaction `spec` describes, unless it has no destination. Depot submits none like that.
fn active_job(spec: &CompactionSpec) -> Option<ActiveJob> {
	Some(ActiveJob {
		destination: spec.destination()?,
		drains_l0: spec.has_l0_sources(),
		newest_run: spec
			.sources()
			.iter()
			.filter_map(|source| match source {
				SourceId::SortedRun(id) => Some(*id),
				SourceId::SstView(_) => None,
			})
			.max(),
	})
}
