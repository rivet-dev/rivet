//! This process's envoy picks that an envoy's indexed actor count does not cover yet, so
//! allocations made before the index catches up see each other.
//!
//! A placed actor reaches its envoy's indexed count only once the envoy's connection learns of it
//! and the next index write lands, so every pick in between would otherwise read the same count.
//! Each pool keeps, per envoy this process picked, its recent picks in short time buckets, and
//! weighs the envoy by its indexed count plus the picks the index does not cover yet.
//!
//! A pick is covered once the candidate's heartbeat time is later than the pick by more than the
//! slack: the indexed count was taken from that heartbeat, and a placement started that long
//! before it has reached the envoy. The slack covers the start's delivery to the envoy and the
//! clock difference between this process and the envoy's connection. A pick also retires after
//! the expiry, for a candidate whose heartbeat never moves past it: a storage worker on a
//! release that does not return heartbeat times, a legacy envoy without an indexed count, or an
//! envoy that stopped heartbeating. Picks made by other processes are not seen.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};

use rivet_data::generated::shared_depot_types_v1::VolumeKey;
use rivet_env::Clocks;
use scc::hash_map::OccupiedEntry;

/// Envoys a pool's picks, or pools the balancer, may hold before a sweep removes the retired ones.
/// A sweep runs once the count doubles since the last one, so its cost is constant per pick on
/// average.
const SWEEP_AFTER: usize = 64;

/// The longest time span one bucket of picks covers. A bucket retires only once its latest pick
/// does, so this bounds how long an earlier pick in it outlives its own coverage. An envoy holds
/// at most its expiry divided by this many buckets.
const BUCKET_SPAN_MS: u64 = 100;

/// How long picks stay counted.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PickRetirement {
	/// Boot time after a pick by which it retires even when no heartbeat covers it.
	pub(crate) expiry_ms: u64,
	/// How much later than a pick a candidate's heartbeat must be to cover it.
	pub(crate) covered_after_ms: i64,
}

/// One pool's picks the index does not cover yet.
#[derive(Default)]
pub(crate) struct PoolEnvoyLoads {
	envoys: BTreeMap<String, VecDeque<PickBucket>>,
	/// The envoy count at which the next sweep runs.
	sweep_at: usize,
	/// The latest boot time any pick in `envoys` expires at. Once it passes, every pick has.
	expires_boot_ms: u64,
}

/// Picks of one envoy made within [`BUCKET_SPAN_MS`] of the bucket's first.
struct PickBucket {
	opened_boot_ms: u64,
	/// Times of the bucket's latest pick: it is covered and expires once that pick is and does.
	last: Clocks,
	picks: u32,
}

impl PickBucket {
	fn retired(&self, heartbeat_unix_ms: i64, now: Clocks, retirement: PickRetirement) -> bool {
		let covered_at = self
			.last
			.unix_ms
			.saturating_add(retirement.covered_after_ms);
		let expires_boot_ms = self.last.boot_ms.saturating_add(retirement.expiry_ms);
		heartbeat_unix_ms > covered_at || expires_boot_ms <= now.boot_ms
	}
}

impl PoolEnvoyLoads {
	/// The load to weigh `envoy_key` by: its indexed count, taken at `heartbeat_unix_ms`, plus
	/// this process's picks of it that heartbeat does not cover yet and that have not expired.
	/// Retired picks are forgotten. A heartbeat time of 0 covers nothing.
	pub(crate) fn load(
		&mut self,
		envoy_key: &str,
		indexed: u32,
		heartbeat_unix_ms: i64,
		now: Clocks,
		retirement: PickRetirement,
	) -> u32 {
		let Some(buckets) = self.envoys.get_mut(envoy_key) else {
			return indexed;
		};

		// Buckets are in pick order, so the covered and expired ones lead.
		while let Some(oldest) = buckets.front() {
			if !oldest.retired(heartbeat_unix_ms, now, retirement) {
				break;
			}
			buckets.pop_front();
		}
		if buckets.is_empty() {
			self.envoys.remove(envoy_key);
			return indexed;
		}

		let uncovered = buckets
			.iter()
			.fold(0u32, |total, bucket| total.saturating_add(bucket.picks));
		indexed.saturating_add(uncovered)
	}

	/// Counts a pick of `envoy_key` made at `now`.
	pub(crate) fn record_pick(&mut self, envoy_key: &str, now: Clocks, retirement: PickRetirement) {
		let expires_boot_ms = now.boot_ms.saturating_add(retirement.expiry_ms);
		self.expires_boot_ms = self.expires_boot_ms.max(expires_boot_ms);

		let buckets = match self.envoys.get_mut(envoy_key) {
			Some(buckets) => buckets,
			None => {
				self.sweep(now, retirement);
				self.envoys.entry(envoy_key.to_owned()).or_default()
			}
		};
		if let Some(newest) = buckets.back_mut() {
			let span_ms = now.boot_ms.saturating_sub(newest.opened_boot_ms);
			if span_ms < BUCKET_SPAN_MS {
				newest.last = now;
				newest.picks = newest.picks.saturating_add(1);
				return;
			}
		}
		buckets.push_back(PickBucket {
			opened_boot_ms: now.boot_ms,
			last: now,
			picks: 1,
		});
	}

	fn expired(&self, now_boot_ms: u64) -> bool {
		self.expires_boot_ms <= now_boot_ms
	}

	/// Removes envoys whose picks all expired, once the pool holds twice as many as after the
	/// last sweep. Covered picks of an envoy that is no longer a candidate wait for their expiry.
	fn sweep(&mut self, now: Clocks, retirement: PickRetirement) {
		if self.envoys.len() < self.sweep_at.max(SWEEP_AFTER) {
			return;
		}
		self.envoys.retain(|_, buckets| {
			buckets.back().is_some_and(|newest| {
				newest.last.boot_ms.saturating_add(retirement.expiry_ms) > now.boot_ms
			})
		});
		self.sweep_at = self.envoys.len().saturating_mul(2);
	}
}

/// Every pool's envoy picks in this process. One balancer serves every allocation the process
/// makes, so [`crate::commands::register`] builds it once and hands it to each actor command.
#[derive(Default)]
pub struct EnvoyLoadBalancer {
	pools: scc::HashMap<VolumeKey, PoolEnvoyLoads>,
	/// The pool count at which the next sweep runs.
	sweep_at: AtomicUsize,
}

impl EnvoyLoadBalancer {
	/// Locks `pool`'s picks at `now_boot_ms` and returns them. Hold the entry only for one
	/// synchronous pick, reading candidates' loads and recording the choice, and never across an
	/// `.await`: it locks the map's bucket, so other pools hashing to the same bucket wait on it. A
	/// pool whose picks all expired starts empty, and adding a pool sweeps out expired ones once the
	/// balancer holds twice as many as after the last sweep.
	pub(crate) async fn pool(
		&self,
		pool: &VolumeKey,
		now_boot_ms: u64,
	) -> OccupiedEntry<'_, VolumeKey, PoolEnvoyLoads> {
		if !self.pools.contains_async(pool).await {
			self.sweep(now_boot_ms).await;
		}
		let mut entry = self.pools.entry_async(pool.clone()).await.or_default();
		if entry.expired(now_boot_ms) {
			*entry = PoolEnvoyLoads::default();
		}
		entry
	}

	async fn sweep(&self, now_boot_ms: u64) {
		if self.pools.len() < self.sweep_at.load(Ordering::Acquire).max(SWEEP_AFTER) {
			return;
		}
		self.pools
			.retain_async(|_, loads| !loads.expired(now_boot_ms))
			.await;
		self.sweep_at
			.store(self.pools.len().saturating_mul(2), Ordering::Release);
	}
}
