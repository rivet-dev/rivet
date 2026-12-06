//! The actors this process placed on each envoy that the envoy's indexed actor count does not
//! show yet.
//!
//! Allocation compares envoys by the actor count of their last heartbeat write, which can be a
//! flush interval old. Without this ledger every allocation in that window reads the same counts
//! and picks the same envoy, so a burst of new actors lands on one node at a time. Adding the
//! picks the count does not show yet makes consecutive picks alternate.
//!
//! A pick settles only when the envoy's indexed count rises past the count seen at the pick. A
//! count that falls becomes the new baseline and keeps the picks, so an envoy whose actors stop
//! as soon as they start is not taken for idle and sent the next burst. Unsettled picks expire.
//!
//! The ledger is per process. Each engine dampens its own picks; it does not reserve capacity
//! across engines.
use parking_lot::Mutex;
use std::collections::BTreeMap;

/// Above this many tracked envoys, expired entries are dropped, at most once per expiry period.
const PRUNE_ABOVE: usize = 4096;

#[derive(Debug)]
struct Entry {
	/// The indexed actor count read at the latest pick; a rise past it settles picks.
	observed: u32,
	pending: u32,
	picked_boot_ms: u64,
}

#[derive(Debug, Default)]
struct State {
	entries: BTreeMap<String, Entry>,
	next_prune_boot_ms: u64,
	#[cfg(test)]
	prunes: u32,
}

impl State {
	/// Settles `key`'s picks against its indexed `actor_count` and returns the ones still pending.
	/// Settled and expired entries are removed.
	fn pending(&mut self, key: &str, actor_count: u32, now_boot_ms: u64, expire_ms: u64) -> u32 {
		let Some(entry) = self.entries.get_mut(key) else {
			return 0;
		};
		if now_boot_ms.saturating_sub(entry.picked_boot_ms) <= expire_ms {
			if actor_count > entry.observed {
				entry.pending = entry.pending.saturating_sub(actor_count - entry.observed);
			}
			entry.observed = actor_count;
			if entry.pending > 0 {
				return entry.pending;
			}
		}
		self.entries.remove(key);
		0
	}

	fn record(&mut self, key: &str, actor_count: u32, now_boot_ms: u64) {
		if let Some(entry) = self.entries.get_mut(key) {
			entry.pending = entry.pending.saturating_add(1);
			entry.picked_boot_ms = now_boot_ms;
			return;
		}
		self.entries.insert(
			key.to_owned(),
			Entry {
				observed: actor_count,
				pending: 1,
				picked_boot_ms: now_boot_ms,
			},
		);
	}

	fn prune(&mut self, now_boot_ms: u64, expire_ms: u64) {
		if self.entries.len() < PRUNE_ABOVE || now_boot_ms < self.next_prune_boot_ms {
			return;
		}
		self.entries
			.retain(|_, entry| now_boot_ms.saturating_sub(entry.picked_boot_ms) <= expire_ms);
		self.next_prune_boot_ms = now_boot_ms.saturating_add(expire_ms);
		#[cfg(test)]
		{
			self.prunes += 1;
		}
	}
}

/// Per-process ledger of picks not yet reflected in the envoy index. See the module docs.
#[derive(Debug, Default)]
pub struct EnvoyPickLedger {
	state: Mutex<State>,
}

impl EnvoyPickLedger {
	/// Picks the candidate with the lowest indexed count plus pending picks plus
	/// `below(jitter)`, ties broken by `below(ties)`, and records the pick, all under one lock.
	/// `project` returns a candidate's envoy key and indexed actor count. `below(n)` must return a
	/// value in `0..n`.
	pub fn pick<T>(
		&self,
		candidates: Vec<T>,
		project: impl Fn(&T) -> (&str, u32),
		jitter: u32,
		mut below: impl FnMut(u32) -> u32,
		now_boot_ms: u64,
		expire_ms: u64,
	) -> Option<T> {
		let mut state = self.state.lock();
		state.prune(now_boot_ms, expire_ms);
		let mut scored: Vec<(u64, u32, T)> = candidates
			.into_iter()
			.map(|candidate| {
				let (key, actor_count) = project(&candidate);
				let pending = state.pending(key, actor_count, now_boot_ms, expire_ms);
				let score = u64::from(actor_count) + u64::from(pending) + u64::from(below(jitter));
				(score, actor_count, candidate)
			})
			.collect();
		let lowest = scored.iter().map(|(score, _, _)| *score).min()?;
		scored.retain(|(score, _, _)| *score == lowest);
		let ties = u32::try_from(scored.len()).unwrap_or(u32::MAX);
		let index = usize::try_from(below(ties))
			.unwrap_or(0)
			.min(scored.len() - 1);
		let (_, actor_count, chosen) = scored.swap_remove(index);
		state.record(project(&chosen).0, actor_count, now_boot_ms);
		Some(chosen)
	}

	#[cfg(test)]
	fn pending_of(&self, key: &str) -> u32 {
		let state = self.state.lock();
		state.entries.get(key).map_or(0, |entry| entry.pending)
	}
}

#[cfg(test)]
mod tests {
	use super::{EnvoyPickLedger, PRUNE_ABOVE};
	use std::sync::{Arc, Barrier};

	const EXPIRE: u64 = 3_000;

	fn pick(ledger: &EnvoyPickLedger, counts: &[(&'static str, u32)], now: u64) -> &'static str {
		ledger
			.pick(counts.to_vec(), project, 1, |_| 0, now, EXPIRE)
			.unwrap()
			.0
	}

	fn project<'a>(candidate: &'a (&'static str, u32)) -> (&'a str, u32) {
		(candidate.0, candidate.1)
	}

	fn project_owned(candidate: &(String, u32)) -> (&str, u32) {
		(candidate.0.as_str(), candidate.1)
	}

	fn placed(picks: &[&str], key: &str) -> usize {
		picks.iter().filter(|pick| **pick == key).count()
	}

	#[test]
	fn no_candidates_picks_nothing() {
		let none: Vec<(&str, u32)> = Vec::new();
		let ledger = EnvoyPickLedger::default();
		assert!(ledger.pick(none, project, 1, |_| 0, 0, EXPIRE).is_none());
	}

	#[test]
	fn a_burst_with_frozen_counts_alternates() {
		let ledger = EnvoyPickLedger::default();
		let picks: Vec<_> = (0..400)
			.map(|now| pick(&ledger, &[("a", 100), ("b", 104)], now))
			.collect();
		// b starts 4 ahead, so a takes the first 5 (the 5th on a tie) and the rest alternate.
		assert_eq!((placed(&picks, "a"), placed(&picks, "b")), (202, 198));
	}

	#[test]
	fn picks_settle_when_the_count_shows_them() {
		let ledger = EnvoyPickLedger::default();
		for now in 0..10 {
			pick(&ledger, &[("a", 0)], now);
		}
		assert_eq!(ledger.pending_of("a"), 10);
		// a's count now shows the 10 picks, so a and an equal b alternate.
		let picks: Vec<_> = (100..200)
			.map(|now| pick(&ledger, &[("a", 10), ("b", 10)], now))
			.collect();
		assert_eq!((placed(&picks, "a"), placed(&picks, "b")), (50, 50));
	}

	#[test]
	fn a_count_that_does_not_rise_keeps_the_picks() {
		// a's actors stop as soon as they start, so its count stays at 0 while b holds 5.
		let ledger = EnvoyPickLedger::default();
		let picks: Vec<_> = (0..20)
			.map(|now| pick(&ledger, &[("a", 0), ("b", 5)], now))
			.collect();
		// a takes its 5-actor deficit and the tie, then the picks alternate instead of all going
		// to a.
		assert_eq!((placed(&picks, "a"), placed(&picks, "b")), (13, 7));
	}

	#[test]
	fn a_falling_count_resets_the_baseline() {
		let ledger = EnvoyPickLedger::default();
		for now in 0..3 {
			pick(&ledger, &[("a", 100)], now);
		}
		// Its actors stopped and the index shows 0: the 3 picks stay pending, plus this one.
		pick(&ledger, &[("a", 0)], 10);
		assert_eq!(ledger.pending_of("a"), 4);
		// The 4 new actors settle from the new baseline of 0, not from the old 100.
		pick(&ledger, &[("a", 4)], 20);
		assert_eq!(ledger.pending_of("a"), 1);
	}

	#[test]
	fn rise_and_fall_cycles_settle_each_actor_once() {
		let ledger = EnvoyPickLedger::default();
		pick(&ledger, &[("a", 10)], 0);
		pick(&ledger, &[("a", 10)], 1);
		pick(&ledger, &[("a", 10)], 2);
		// Falls to 5, rises to 6 (one pick shown), falls to 2, rises to 4 (two more shown).
		pick(&ledger, &[("a", 5)], 3);
		assert_eq!(ledger.pending_of("a"), 4);
		pick(&ledger, &[("a", 6)], 4);
		assert_eq!(ledger.pending_of("a"), 4);
		pick(&ledger, &[("a", 2)], 5);
		assert_eq!(ledger.pending_of("a"), 5);
		pick(&ledger, &[("a", 4)], 6);
		assert_eq!(ledger.pending_of("a"), 4);
		// Every pick shown at once settles the entry, which is then dropped.
		let ledger = EnvoyPickLedger::default();
		pick(&ledger, &[("a", 0)], 0);
		pick(&ledger, &[("b", 0)], 1);
		pick(&ledger, &[("a", 1), ("b", 1)], 2);
		assert_eq!(ledger.pending_of("a") + ledger.pending_of("b"), 1);
	}

	#[test]
	fn picks_expire() {
		let ledger = EnvoyPickLedger::default();
		pick(&ledger, &[("a", 0)], 0);
		// Within the expiry a is still 1 ahead of b.
		assert_eq!(pick(&ledger, &[("a", 0), ("b", 0)], EXPIRE), "b");
		let ledger = EnvoyPickLedger::default();
		pick(&ledger, &[("a", 0)], 0);
		// After it the pick is gone, and the tie goes to the first candidate.
		assert_eq!(pick(&ledger, &[("a", 0), ("b", 0)], EXPIRE + 1), "a");
	}

	#[test]
	fn jitter_and_ties_use_below() {
		let ledger = EnvoyPickLedger::default();
		// Equal scores: the tie goes to the index `below(ties)` returns.
		let chosen = ledger.pick(vec![("a", 0), ("b", 0)], project, 1, |n| n - 1, 0, EXPIRE);
		assert_eq!(chosen.unwrap().0, "b");
		// Jitter is drawn once per candidate: 3 for a, 0 for b, so b wins despite a lower count.
		let mut draws = [3, 0].into_iter();
		let ledger = EnvoyPickLedger::default();
		let chosen = ledger.pick(
			vec![("a", 0), ("b", 2)],
			project,
			4,
			|_| draws.next().unwrap_or(0),
			0,
			EXPIRE,
		);
		assert_eq!(chosen.unwrap().0, "b");
	}

	#[test]
	// Real OS threads are the point: the picks must contend for the lock.
	#[allow(clippy::disallowed_methods)]
	fn concurrent_picks_see_each_other() {
		let ledger = Arc::new(EnvoyPickLedger::default());
		let start = Arc::new(Barrier::new(8));
		let threads: Vec<_> = (0..8)
			.map(|_| {
				let ledger = ledger.clone();
				let start = start.clone();
				std::thread::spawn(move || {
					start.wait();
					(0..500)
						.map(|_| pick(&ledger, &[("a", 50), ("b", 50)], 1))
						.collect::<Vec<_>>()
				})
			})
			.collect();
		let picks: Vec<_> = threads
			.into_iter()
			.flat_map(|thread| thread.join().unwrap())
			.collect();
		let (a, b) = (placed(&picks, "a"), placed(&picks, "b"));
		assert_eq!(a + b, 4_000);
		assert!(a.abs_diff(b) <= 1, "a={a} b={b}");
	}

	#[test]
	fn independent_ledgers_each_fill_the_deficit() {
		// Two engines see a trailing at 0 and b at 10. Each fills the 10-actor deficit on its
		// own, so a gets about twice its deficit before the next heartbeat corrects both.
		let ledgers = [EnvoyPickLedger::default(), EnvoyPickLedger::default()];
		let picks: Vec<_> = (0..40)
			.map(|now| pick(&ledgers[now as usize % 2], &[("a", 0), ("b", 10)], now))
			.collect();
		assert_eq!((placed(&picks, "a"), placed(&picks, "b")), (30, 10));
	}

	#[test]
	fn pruning_runs_at_most_once_per_expiry_above_the_threshold() {
		let ledger = EnvoyPickLedger::default();
		for i in 0..PRUNE_ABOVE + 10 {
			ledger.pick(
				vec![(format!("e{i}"), 0)],
				project_owned,
				1,
				|_| 0,
				0,
				EXPIRE,
			);
		}
		for now in 1..100 {
			ledger.pick(
				vec![(format!("e{now}"), 0)],
				project_owned,
				1,
				|_| 0,
				now,
				EXPIRE,
			);
		}
		let state = ledger.state.lock();
		assert_eq!(state.prunes, 1);
		assert_eq!(state.entries.len(), PRUNE_ABOVE + 10);
		drop(state);
		// After the expiry the next pick drops every expired entry.
		ledger.pick(
			vec![("fresh".to_owned(), 0)],
			project_owned,
			1,
			|_| 0,
			200 + EXPIRE,
			EXPIRE,
		);
		let state = ledger.state.lock();
		assert_eq!(state.prunes, 2);
		assert_eq!(state.entries.len(), 1);
	}
}
