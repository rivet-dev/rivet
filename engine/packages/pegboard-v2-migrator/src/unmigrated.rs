//! Lists the V2 actors that have not migrated, with the reason the migrator would give for each,
//! behind `rivet-engine migrate-from-v2 list-unmigrated`.
//!
//! The migrator persists only counts of the actors it passes over, so this walks V2's candidate
//! listing itself and runs the migrator's own selection against the current `migrate_from_v2`
//! settings. It only reads: nothing is admitted, and V2 and the migration state are unchanged.
//! Each matching actor goes to the caller as its page is checked, so memory holds one page
//! whatever the namespace's size.
//! Reasons that depend on time, such as `recently_awake` and `wake_soon`, describe the moment of
//! the run; a later pass may select those actors.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, bail};
use rivet_engine_context::EngineContext;
use rivet_util::Id;
use serde::Serialize;

use crate::{
	migrator_machine::{self, executor::candidate_facts, types::CandidateFacts},
	operator,
	settings::settings_from_config,
	v2_client::V2Client,
};

/// The reason reported for a candidate that every selection rule admits but that has not migrated
/// yet. The migrator takes it on a later page or pass.
const ELIGIBLE: &str = "eligible";

/// Every reason a listed candidate can carry. Selection returns no other reason for a listing.
const REASONS: &[&str] = &[
	ELIGIBLE,
	"in_flight",
	"not_selected",
	"already_migrated",
	"destroyed",
	"key_untranslatable",
	"actor_v1",
	"sqlite_v1",
	"too_large",
	"hibernating",
	"recently_awake",
	"wake_soon",
];

/// Reasons left out of the actor list unless asked for by name: those actors need no migration.
const UNLISTED_BY_DEFAULT: &[&str] = &["already_migrated", "destroyed"];

pub struct ListOptions {
	/// The V2 datacenters to list, or every configured one.
	pub datacenter_labels: Option<Vec<u16>>,
	/// Only actors with one of these reasons, or every reason but [`UNLISTED_BY_DEFAULT`].
	pub reasons: Vec<String>,
}

/// The totals of a finished listing.
#[derive(Debug, Serialize)]
pub struct UnmigratedSummary {
	/// The time selection was judged at.
	pub now_unix_ms: i64,
	/// Actors V2 listed, by reason, across every listed datacenter, including reasons the
	/// listing left out.
	pub counts: BTreeMap<&'static str, u64>,
	/// Actors handed to the caller.
	pub listed: u64,
}

#[derive(Debug, Serialize)]
pub struct UnmigratedActor {
	pub v2_actor_id: String,
	pub datacenter_label: u16,
	pub reason: &'static str,
	pub name: String,
	pub key: Option<String>,
	pub copy_bytes: u64,
	pub sleep_ts: Option<i64>,
	pub wake_deadline_ts: Option<i64>,
}

/// Walks V2's listing and hands every actor whose reason is listed to `emit`, in listing order,
/// before the next page is fetched. An error from `emit` ends the listing.
pub async fn list_unmigrated(
	ctx: &EngineContext,
	options: ListOptions,
	mut emit: impl FnMut(&UnmigratedActor) -> Result<()>,
) -> Result<UnmigratedSummary> {
	let dynamic = ctx.config().dynamic();
	let migration = dynamic
		.migrate_from_v2()
		.cloned()
		.context("migrate_from_v2 is not configured")?;
	let settings = settings_from_config(&dynamic, ctx.config().dc_label());
	let v2 = V2Client::new(ctx.operator_http(), &migration)?;
	let datacenter_labels = match options.datacenter_labels {
		Some(labels) => labels,
		None => v2.datacenter_labels(),
	};
	let page_limit = usize::try_from(migration.candidates_page_limit())
		.context("migrate_from_v2.candidates_page_limit does not fit in usize")?;
	let listed_reasons = listed_reasons(&options.reasons)?;

	// Read once before listing. An actor admitted during the run shows as eligible, which a
	// second run settles.
	let in_flight = operator::in_flight_ids(ctx).await?;
	let now_unix_ms = ctx.env().clock().observe()?.unix_ms;

	let mut summary = UnmigratedSummary {
		now_unix_ms,
		counts: BTreeMap::new(),
		listed: 0,
	};
	for datacenter_label in datacenter_labels {
		let mut after: Option<Vec<u8>> = None;
		loop {
			// Every name is listed, so actors outside `actor_name` show as `not_selected`.
			let page = v2
				.candidates(datacenter_label, after.as_deref(), page_limit, None)
				.await?;
			for candidate in page.candidates {
				let facts = candidate_facts(candidate)?;
				let reason = reason(&facts, &settings, &in_flight, now_unix_ms);
				*summary.counts.entry(reason).or_default() += 1;

				if !listed_reasons.contains(reason) {
					continue;
				}
				emit(&UnmigratedActor {
					v2_actor_id: facts.actor_id.to_string(),
					datacenter_label,
					reason,
					copy_bytes: migrator_machine::copy_bytes(&facts),
					name: facts.name,
					key: facts.key,
					sleep_ts: facts.sleep_ts,
					wake_deadline_ts: facts.wake_deadline_ts,
				})?;
				summary.listed += 1;
			}
			tracing::debug!(
				datacenter_label,
				listed = summary.listed,
				"listed a page of V2 candidates"
			);

			match page.next {
				Some(next) => after = Some(next.to_vec()),
				None => break,
			}
		}
	}
	Ok(summary)
}

/// Why the migrator would not move `facts` now, judged as a pass judges a listed candidate.
fn reason(
	facts: &CandidateFacts,
	settings: &migrator_machine::types::Settings,
	in_flight: &BTreeSet<Id>,
	now_unix_ms: i64,
) -> &'static str {
	match migrator_machine::select(facts, settings, now_unix_ms) {
		Ok(()) if in_flight.contains(&facts.actor_id) => "in_flight",
		Ok(()) => ELIGIBLE,
		Err(reason) => reason.as_str(),
	}
}

/// The reasons whose actors the result lists, after checking each requested one is known.
fn listed_reasons(requested: &[String]) -> Result<BTreeSet<&'static str>> {
	if requested.is_empty() {
		return Ok(REASONS
			.iter()
			.copied()
			.filter(|reason| !UNLISTED_BY_DEFAULT.contains(reason))
			.collect());
	}

	let mut listed = BTreeSet::new();
	for reason in requested {
		let Some(known) = REASONS.iter().copied().find(|known| known == reason) else {
			bail!(
				"unknown reason {reason:?}; expected one of {}",
				REASONS.join(", ")
			);
		};
		listed.insert(known);
	}
	Ok(listed)
}
