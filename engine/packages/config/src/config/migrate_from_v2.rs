use std::collections::HashMap;

use anyhow::{Context, Result, bail, ensure};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::ObjectStoreBackend;

/// Shortest confirm delay accepted. It must outlast V2's guard lookup, auth check and wake send,
/// which take up to 5 s each, so a wake that read the actor before the cutover has landed.
pub const MIN_CONFIRM_DELAY_MS: u64 = 15_000;
/// Shortest wake horizon accepted. V2 workers pull deadlines up to their poll interval (16 s by
/// default) ahead, and V2's confirm refuses deadlines inside that window plus 5 s.
pub const MIN_WAKE_HORIZON_MS: u64 = 21_000;
const MAX_IN_FLIGHT: u32 = 10_000;
const MAX_ACTORS_PER_SEC: u32 = 100_000;
/// Default of `confirm_delay_ms`.
pub const DEFAULT_CONFIRM_DELAY_MS: u64 = 20_000;
/// Default of `candidates_page_limit`.
pub const DEFAULT_CANDIDATES_PAGE_LIMIT: u32 = 200;
/// Default of `parked_page_limit`.
pub const DEFAULT_PARKED_PAGE_LIMIT: u32 = 100;
/// Default of `io_timeout_ms`.
pub const DEFAULT_IO_TIMEOUT_MS: u64 = 60_000;
/// Default of `copy_timeout_ms`.
pub const DEFAULT_COPY_TIMEOUT_MS: u64 = 60 * 60 * 1000;
/// Default of `retry_base_ms`.
pub const DEFAULT_RETRY_BASE_MS: u64 = 1_000;
/// Default of `retry_max_ms`.
pub const DEFAULT_RETRY_MAX_MS: u64 = 30_000;
/// Default of `max_requested_in_flight`.
pub const DEFAULT_MAX_REQUESTED_IN_FLIGHT: u32 = 4;
/// Default of `export_response_timeout_ms`.
pub const DEFAULT_EXPORT_RESPONSE_TIMEOUT_MS: u64 = 30_000;
/// Default of `export_idle_timeout_ms`.
pub const DEFAULT_EXPORT_IDLE_TIMEOUT_MS: u64 = 60_000;
/// Default of `delete_poll_ms`.
pub const DEFAULT_DELETE_POLL_MS: u64 = 2_000;
/// Default of `delete_timeout_ms`.
pub const DEFAULT_DELETE_TIMEOUT_MS: u64 = 10 * 60 * 1000;
/// Default of `api_timeout_ms`.
pub const DEFAULT_API_TIMEOUT_MS: u64 = 15_000;
/// Default of `proxy_response_timeout_ms`, for a proxied request whose section a dynamic update
/// removed while it was in flight.
pub const DEFAULT_PROXY_RESPONSE_TIMEOUT_MS: u64 = 60_000;
const MAX_INTERVAL_MS: u64 = 7 * 24 * 60 * 60 * 1000;
const MAX_NAMESPACE_NAME_BYTES: usize = 63;
/// Largest page V2's candidates and parked listings accept.
const MAX_PAGE_LIMIT: u32 = 500;

/// Settings for moving one V2 namespace's actors into this cluster.
///
/// The section is read through `config.dynamic()`. A dynamic config update overrides it field by
/// field with [`MigrateFromV2Overrides`], except for the two fields fixed at startup:
/// `migrate_seed`, because a new seed reshuffles which actors fall under `migrate_ratio`, so
/// raising the ratio would no longer only add actors, and `backup`, whose store is built once at
/// startup.
#[derive(Clone, Serialize, Deserialize, PartialEq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MigrateFromV2 {
	/// V2's gateway, where requests for actors this cluster does not hold are proxied. It does not
	/// have to be public.
	pub endpoint: String,
	/// Whether a request proxied to `endpoint` keeps the client's `Host` header, as it would
	/// reaching V2 directly, so actor code that reads the host sees the same value. Turn it on when
	/// actors check the host. Leave it off when `endpoint` is behind a proxy or load balancer that
	/// routes by host name or checks that TLS SNI matches the host; the request then carries
	/// `endpoint`'s host. Defaults to false.
	pub forward_host: Option<bool>,
	/// V2's public API per datacenter label, which the migrator lists and moves actors through.
	#[serde(default)]
	pub api_urls: HashMap<String, String>,
	/// The namespace-wide V2 token for V2's migration API, the public API calls routing makes and
	/// gateway requests proxied to V2. Clients authenticate here with this cluster's tokens, which
	/// V2 cannot verify, so the gateway authorizes them here and reaches V2 with this token
	/// instead. Never logged.
	#[serde(default)]
	pub token: Option<String>,
	/// The V2 namespace being migrated.
	pub namespace: String,
	/// The namespace here that the actors land in. Defaults to the V2 namespace's name.
	#[serde(default)]
	pub target_namespace: Option<String>,
	/// Share of new creates that land in this cluster. Keyless creates draw against it; keyed
	/// creates move here only at 1.0.
	#[serde(default)]
	pub create_ratio: f64,
	/// Share of existing V2 actors the migrator moves, picked by a stable hash of the actor id.
	#[serde(default)]
	pub migrate_ratio: f64,
	/// Seed of the hash behind `migrate_ratio`.
	#[serde(default)]
	pub migrate_seed: u64,
	/// Moves only the V2 actors with this name when set. V2 lists one name's actors oldest first,
	/// so a name moves in creation order. Actors an operator requests by id move whatever their
	/// name. Needs a V2 whose candidates route takes the `name` filter; an older one refuses it.
	#[serde(default)]
	pub actor_name: Option<String>,
	pub max_in_flight: Option<u32>,
	pub max_actors_per_sec: Option<u32>,
	pub pass_interval_ms: Option<u64>,
	pub min_sleep_ms: Option<u64>,
	pub wake_horizon_ms: Option<u64>,
	pub confirm_delay_ms: Option<u64>,
	/// Where the migrator backs up every actor it copies from V2: its metadata, KV and SQLite
	/// pages as V2 exported them, outside live data, so the actor can be restored once its V2 data
	/// is deleted. While it is set, a copy whose backup cannot be written fails and is retried, so
	/// no actor is cut over from V2 without one. Unset by default, which writes no backup. Fixed at
	/// startup.
	#[serde(default)]
	pub backup: Option<ObjectStoreBackend>,
	/// Largest actor the migrator copies, by V2's reported SQLite size plus its KV estimate.
	/// Larger actors are skipped as `too_large` on every pass, so they never hold a slot; raise
	/// it once the rest of the namespace has moved to migrate them. Defaults to 10 GiB.
	pub max_copy_bytes: Option<u64>,
	/// Bytes per second the migrator may admit for copying, by the same size `max_copy_bytes`
	/// reads. Each admitted actor is charged its whole size when it is admitted; a new candidate
	/// waits while the bytes already admitted are more than one second of this rate ahead. It bounds
	/// the copy load on the storage nodes, which the actor count alone does not when actors are
	/// large. The migrator is a singleton, so the budget is per datacenter. Defaults to 32 MiB/s.
	pub max_copy_bytes_per_sec: Option<u64>,
	/// Candidates the migrator asks V2 for in one listing request. V2 accepts 1 to 500; a smaller
	/// page keeps each V2 listing request shorter. Defaults to 200.
	pub candidates_page_limit: Option<u32>,
	/// Parked actors `rivet-engine migrate-from-v2 delete-parked` asks V2 for in one listing
	/// request. V2 accepts 1 to 500; a smaller page keeps each V2 listing request shorter.
	/// Defaults to 100.
	pub parked_page_limit: Option<u32>,
	/// Deadline in milliseconds for one migrator step other than a copy, such as a state read or
	/// write, a V2 listing, a cutover, a confirm, an activation, or a discard, before retrying.
	/// Must be in 1..=604800000 (7 days). Defaults to 60000.
	pub io_timeout_ms: Option<u64>,
	/// Deadline in milliseconds for one actor's copy before retrying. Must leave room for the
	/// largest actor `max_copy_bytes` admits at the copy rate the storage workers sustain. Must
	/// be in 1..=604800000 (7 days). Defaults to 3600000 (1 hour).
	pub copy_timeout_ms: Option<u64>,
	/// Initial wait in milliseconds after the first failure of a state write or of one actor's
	/// step; each further failure doubles it up to `retry_max_ms`. A failed state load, target
	/// group read, or V2 listing is retried after five times this. Must be in 1..=604800000 and
	/// at most `retry_max_ms`. Defaults to 1000.
	pub retry_base_ms: Option<u64>,
	/// Maximum wait in milliseconds for the migrator failure backoff, and the longest storage
	/// refusal retry hint the migrator honors. Must be in 1..=604800000 and at least
	/// `retry_base_ms`. Defaults to 30000.
	pub retry_max_ms: Option<u64>,
	/// Maximum operator-requested actor migrations in flight at once, beyond `max_in_flight`.
	/// Requests past this cap are refused as at capacity. Must be in 1..=10000. Defaults to 4.
	pub max_requested_in_flight: Option<u32>,
	/// Maximum time in milliseconds V2 may take to answer an export request with response
	/// headers. Must be in 1..=604800000 (7 days). Defaults to 30000.
	pub export_response_timeout_ms: Option<u64>,
	/// Maximum time in milliseconds a V2 export stream may stay silent before the copy treats it
	/// as broken and resumes from the last exported transaction boundary. V2 sends a boundary
	/// marker after every transaction, each bounded to about a second. Must be in 1..=604800000
	/// (7 days). Defaults to 60000.
	pub export_idle_timeout_ms: Option<u64>,
	/// Poll interval in milliseconds at which `rivet-engine migrate-from-v2 delete-parked` asks
	/// V2 about a delete whose workflow is still destroying the actor. Must be in 1..=604800000
	/// (7 days). Defaults to 2000.
	pub delete_poll_ms: Option<u64>,
	/// Maximum time in milliseconds `rivet-engine migrate-from-v2 delete-parked` waits for one
	/// actor's destroy before reporting it as still deleting and moving on; a later run asks
	/// about it again. Must be in 1..=604800000 (7 days). Defaults to 600000 (10 minutes).
	pub delete_timeout_ms: Option<u64>,
	/// Deadline in milliseconds for one V2 public API call that routing or a keyed create makes,
	/// including reading the response. Must be in 1..=604800000 (7 days). Defaults to 15000.
	pub api_timeout_ms: Option<u64>,
	/// Maximum time in milliseconds a gateway request proxied to V2 waits for V2's response
	/// headers or WebSocket accept. V2's gateway may wake the actor first, so this must outlast
	/// V2's wake wait. Must be in 1..=604800000 (7 days). Defaults to 60000.
	pub proxy_response_timeout_ms: Option<u64>,
}

impl std::fmt::Debug for MigrateFromV2 {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("MigrateFromV2")
			.field("endpoint", &self.endpoint)
			.field("forward_host", &self.forward_host)
			.field("api_urls", &self.api_urls)
			.field("token", &self.token.as_ref().map(|_| "<redacted>"))
			.field("namespace", &self.namespace)
			.field("target_namespace", &self.target_namespace)
			.field("create_ratio", &self.create_ratio)
			.field("migrate_ratio", &self.migrate_ratio)
			.field("migrate_seed", &self.migrate_seed)
			.field("actor_name", &self.actor_name)
			.field("max_in_flight", &self.max_in_flight)
			.field("max_actors_per_sec", &self.max_actors_per_sec)
			.field("pass_interval_ms", &self.pass_interval_ms)
			.field("min_sleep_ms", &self.min_sleep_ms)
			.field("wake_horizon_ms", &self.wake_horizon_ms)
			.field("confirm_delay_ms", &self.confirm_delay_ms)
			.field("max_copy_bytes", &self.max_copy_bytes)
			.field("max_copy_bytes_per_sec", &self.max_copy_bytes_per_sec)
			.field("candidates_page_limit", &self.candidates_page_limit)
			.field("parked_page_limit", &self.parked_page_limit)
			.field("io_timeout_ms", &self.io_timeout_ms)
			.field("copy_timeout_ms", &self.copy_timeout_ms)
			.field("retry_base_ms", &self.retry_base_ms)
			.field("retry_max_ms", &self.retry_max_ms)
			.field("max_requested_in_flight", &self.max_requested_in_flight)
			.field(
				"export_response_timeout_ms",
				&self.export_response_timeout_ms,
			)
			.field("export_idle_timeout_ms", &self.export_idle_timeout_ms)
			.field("delete_poll_ms", &self.delete_poll_ms)
			.field("delete_timeout_ms", &self.delete_timeout_ms)
			.field("api_timeout_ms", &self.api_timeout_ms)
			.field("proxy_response_timeout_ms", &self.proxy_response_timeout_ms)
			.field("backup", &self.backup)
			.finish()
	}
}

/// A runtime override of `migrate_from_v2`, field by field, through dynamic config. Each field it
/// sets replaces that field of the section loaded at startup, and a field it leaves unset or sets
/// to `null` keeps the startup value. A field is doubly optional, as in `DynamicConfigUpdate`, so
/// a patch's `null` survives the merge into the stored overrides and clears that one field. `migrate_seed` and `backup` are fixed at startup, so it has no such fields. With
/// no section at startup, the override must set `endpoint` and `namespace`, which starts a
/// migration without a restart.
#[derive(Clone, Default, Serialize, Deserialize, PartialEq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MigrateFromV2Overrides {
	#[serde(
		default,
		deserialize_with = "crate::dynamic::double_option",
		skip_serializing_if = "Option::is_none"
	)]
	pub endpoint: Option<Option<String>>,
	#[serde(
		default,
		deserialize_with = "crate::dynamic::double_option",
		skip_serializing_if = "Option::is_none"
	)]
	pub forward_host: Option<Option<bool>>,
	#[serde(
		default,
		deserialize_with = "crate::dynamic::double_option",
		skip_serializing_if = "Option::is_none"
	)]
	pub api_urls: Option<Option<HashMap<String, String>>>,
	/// Never logged.
	#[serde(
		default,
		deserialize_with = "crate::dynamic::double_option",
		skip_serializing_if = "Option::is_none"
	)]
	pub token: Option<Option<String>>,
	#[serde(
		default,
		deserialize_with = "crate::dynamic::double_option",
		skip_serializing_if = "Option::is_none"
	)]
	pub namespace: Option<Option<String>>,
	#[serde(
		default,
		deserialize_with = "crate::dynamic::double_option",
		skip_serializing_if = "Option::is_none"
	)]
	pub target_namespace: Option<Option<String>>,
	#[serde(
		default,
		deserialize_with = "crate::dynamic::double_option",
		skip_serializing_if = "Option::is_none"
	)]
	pub create_ratio: Option<Option<f64>>,
	#[serde(
		default,
		deserialize_with = "crate::dynamic::double_option",
		skip_serializing_if = "Option::is_none"
	)]
	pub migrate_ratio: Option<Option<f64>>,
	#[serde(
		default,
		deserialize_with = "crate::dynamic::double_option",
		skip_serializing_if = "Option::is_none"
	)]
	pub actor_name: Option<Option<String>>,
	#[serde(
		default,
		deserialize_with = "crate::dynamic::double_option",
		skip_serializing_if = "Option::is_none"
	)]
	pub max_in_flight: Option<Option<u32>>,
	#[serde(
		default,
		deserialize_with = "crate::dynamic::double_option",
		skip_serializing_if = "Option::is_none"
	)]
	pub max_actors_per_sec: Option<Option<u32>>,
	#[serde(
		default,
		deserialize_with = "crate::dynamic::double_option",
		skip_serializing_if = "Option::is_none"
	)]
	pub pass_interval_ms: Option<Option<u64>>,
	#[serde(
		default,
		deserialize_with = "crate::dynamic::double_option",
		skip_serializing_if = "Option::is_none"
	)]
	pub min_sleep_ms: Option<Option<u64>>,
	#[serde(
		default,
		deserialize_with = "crate::dynamic::double_option",
		skip_serializing_if = "Option::is_none"
	)]
	pub wake_horizon_ms: Option<Option<u64>>,
	#[serde(
		default,
		deserialize_with = "crate::dynamic::double_option",
		skip_serializing_if = "Option::is_none"
	)]
	pub confirm_delay_ms: Option<Option<u64>>,
	#[serde(
		default,
		deserialize_with = "crate::dynamic::double_option",
		skip_serializing_if = "Option::is_none"
	)]
	pub max_copy_bytes: Option<Option<u64>>,
	#[serde(
		default,
		deserialize_with = "crate::dynamic::double_option",
		skip_serializing_if = "Option::is_none"
	)]
	pub max_copy_bytes_per_sec: Option<Option<u64>>,
	#[serde(
		default,
		deserialize_with = "crate::dynamic::double_option",
		skip_serializing_if = "Option::is_none"
	)]
	pub candidates_page_limit: Option<Option<u32>>,
	#[serde(
		default,
		deserialize_with = "crate::dynamic::double_option",
		skip_serializing_if = "Option::is_none"
	)]
	pub parked_page_limit: Option<Option<u32>>,
	#[serde(
		default,
		deserialize_with = "crate::dynamic::double_option",
		skip_serializing_if = "Option::is_none"
	)]
	pub io_timeout_ms: Option<Option<u64>>,
	#[serde(
		default,
		deserialize_with = "crate::dynamic::double_option",
		skip_serializing_if = "Option::is_none"
	)]
	pub copy_timeout_ms: Option<Option<u64>>,
	#[serde(
		default,
		deserialize_with = "crate::dynamic::double_option",
		skip_serializing_if = "Option::is_none"
	)]
	pub retry_base_ms: Option<Option<u64>>,
	#[serde(
		default,
		deserialize_with = "crate::dynamic::double_option",
		skip_serializing_if = "Option::is_none"
	)]
	pub retry_max_ms: Option<Option<u64>>,
	#[serde(
		default,
		deserialize_with = "crate::dynamic::double_option",
		skip_serializing_if = "Option::is_none"
	)]
	pub max_requested_in_flight: Option<Option<u32>>,
	#[serde(
		default,
		deserialize_with = "crate::dynamic::double_option",
		skip_serializing_if = "Option::is_none"
	)]
	pub export_response_timeout_ms: Option<Option<u64>>,
	#[serde(
		default,
		deserialize_with = "crate::dynamic::double_option",
		skip_serializing_if = "Option::is_none"
	)]
	pub export_idle_timeout_ms: Option<Option<u64>>,
	#[serde(
		default,
		deserialize_with = "crate::dynamic::double_option",
		skip_serializing_if = "Option::is_none"
	)]
	pub delete_poll_ms: Option<Option<u64>>,
	#[serde(
		default,
		deserialize_with = "crate::dynamic::double_option",
		skip_serializing_if = "Option::is_none"
	)]
	pub delete_timeout_ms: Option<Option<u64>>,
	#[serde(
		default,
		deserialize_with = "crate::dynamic::double_option",
		skip_serializing_if = "Option::is_none"
	)]
	pub api_timeout_ms: Option<Option<u64>>,
	#[serde(
		default,
		deserialize_with = "crate::dynamic::double_option",
		skip_serializing_if = "Option::is_none"
	)]
	pub proxy_response_timeout_ms: Option<Option<u64>>,
}

impl std::fmt::Debug for MigrateFromV2Overrides {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("MigrateFromV2Overrides")
			.field("endpoint", &self.endpoint)
			.field("forward_host", &self.forward_host)
			.field("api_urls", &self.api_urls)
			.field("token", &self.token.as_ref().map(|_| "<redacted>"))
			.field("namespace", &self.namespace)
			.field("target_namespace", &self.target_namespace)
			.field("create_ratio", &self.create_ratio)
			.field("migrate_ratio", &self.migrate_ratio)
			.field("actor_name", &self.actor_name)
			.field("max_in_flight", &self.max_in_flight)
			.field("max_actors_per_sec", &self.max_actors_per_sec)
			.field("pass_interval_ms", &self.pass_interval_ms)
			.field("min_sleep_ms", &self.min_sleep_ms)
			.field("wake_horizon_ms", &self.wake_horizon_ms)
			.field("confirm_delay_ms", &self.confirm_delay_ms)
			.field("max_copy_bytes", &self.max_copy_bytes)
			.field("max_copy_bytes_per_sec", &self.max_copy_bytes_per_sec)
			.field("candidates_page_limit", &self.candidates_page_limit)
			.field("parked_page_limit", &self.parked_page_limit)
			.field("io_timeout_ms", &self.io_timeout_ms)
			.field("copy_timeout_ms", &self.copy_timeout_ms)
			.field("retry_base_ms", &self.retry_base_ms)
			.field("retry_max_ms", &self.retry_max_ms)
			.field("max_requested_in_flight", &self.max_requested_in_flight)
			.field(
				"export_response_timeout_ms",
				&self.export_response_timeout_ms,
			)
			.field("export_idle_timeout_ms", &self.export_idle_timeout_ms)
			.field("delete_poll_ms", &self.delete_poll_ms)
			.field("delete_timeout_ms", &self.delete_timeout_ms)
			.field("api_timeout_ms", &self.api_timeout_ms)
			.field("proxy_response_timeout_ms", &self.proxy_response_timeout_ms)
			.finish()
	}
}

impl MigrateFromV2Overrides {
	/// The section `startup` with these overrides applied. With no startup section, the overrides
	/// must name the endpoint and namespace, and every other field starts at its default.
	pub fn apply(&self, startup: Option<&MigrateFromV2>) -> Result<MigrateFromV2> {
		let mut section = match startup {
			Some(startup) => startup.clone(),
			None => MigrateFromV2 {
				endpoint: self.endpoint.clone().flatten().context(
					"migrate_from_v2 is not configured at startup, so an override must set endpoint",
				)?,
				forward_host: None,
				api_urls: HashMap::new(),
				token: None,
				namespace: self.namespace.clone().flatten().context(
					"migrate_from_v2 is not configured at startup, so an override must set namespace",
				)?,
				target_namespace: None,
				create_ratio: 0.0,
				migrate_ratio: 0.0,
				migrate_seed: 0,
				actor_name: None,
				max_in_flight: None,
				max_actors_per_sec: None,
				pass_interval_ms: None,
				min_sleep_ms: None,
				wake_horizon_ms: None,
				confirm_delay_ms: None,
				backup: None,
				max_copy_bytes: None,
				max_copy_bytes_per_sec: None,
				candidates_page_limit: None,
				parked_page_limit: None,
				io_timeout_ms: None,
				copy_timeout_ms: None,
				retry_base_ms: None,
				retry_max_ms: None,
				max_requested_in_flight: None,
				export_response_timeout_ms: None,
				export_idle_timeout_ms: None,
				delete_poll_ms: None,
				delete_timeout_ms: None,
				api_timeout_ms: None,
				proxy_response_timeout_ms: None,
			},
		};

		if let Some(Some(endpoint)) = &self.endpoint {
			section.endpoint = endpoint.clone();
		}
		if let Some(Some(forward_host)) = self.forward_host {
			section.forward_host = Some(forward_host);
		}
		if let Some(Some(api_urls)) = &self.api_urls {
			section.api_urls = api_urls.clone();
		}
		if let Some(Some(token)) = &self.token {
			section.token = Some(token.clone());
		}
		if let Some(Some(namespace)) = &self.namespace {
			section.namespace = namespace.clone();
		}
		if let Some(Some(target_namespace)) = &self.target_namespace {
			section.target_namespace = Some(target_namespace.clone());
		}
		if let Some(Some(create_ratio)) = self.create_ratio {
			section.create_ratio = create_ratio;
		}
		if let Some(Some(migrate_ratio)) = self.migrate_ratio {
			section.migrate_ratio = migrate_ratio;
		}
		if let Some(Some(actor_name)) = &self.actor_name {
			section.actor_name = Some(actor_name.clone());
		}
		if let Some(Some(value)) = self.max_in_flight {
			section.max_in_flight = Some(value);
		}
		if let Some(Some(value)) = self.max_actors_per_sec {
			section.max_actors_per_sec = Some(value);
		}
		if let Some(Some(value)) = self.pass_interval_ms {
			section.pass_interval_ms = Some(value);
		}
		if let Some(Some(value)) = self.min_sleep_ms {
			section.min_sleep_ms = Some(value);
		}
		if let Some(Some(value)) = self.wake_horizon_ms {
			section.wake_horizon_ms = Some(value);
		}
		if let Some(Some(value)) = self.confirm_delay_ms {
			section.confirm_delay_ms = Some(value);
		}
		if let Some(Some(value)) = self.max_copy_bytes {
			section.max_copy_bytes = Some(value);
		}
		if let Some(Some(value)) = self.max_copy_bytes_per_sec {
			section.max_copy_bytes_per_sec = Some(value);
		}
		if let Some(Some(value)) = self.candidates_page_limit {
			section.candidates_page_limit = Some(value);
		}
		if let Some(Some(value)) = self.parked_page_limit {
			section.parked_page_limit = Some(value);
		}
		if let Some(Some(value)) = self.io_timeout_ms {
			section.io_timeout_ms = Some(value);
		}
		if let Some(Some(value)) = self.copy_timeout_ms {
			section.copy_timeout_ms = Some(value);
		}
		if let Some(Some(value)) = self.retry_base_ms {
			section.retry_base_ms = Some(value);
		}
		if let Some(Some(value)) = self.retry_max_ms {
			section.retry_max_ms = Some(value);
		}
		if let Some(Some(value)) = self.max_requested_in_flight {
			section.max_requested_in_flight = Some(value);
		}
		if let Some(Some(value)) = self.export_response_timeout_ms {
			section.export_response_timeout_ms = Some(value);
		}
		if let Some(Some(value)) = self.export_idle_timeout_ms {
			section.export_idle_timeout_ms = Some(value);
		}
		if let Some(Some(value)) = self.delete_poll_ms {
			section.delete_poll_ms = Some(value);
		}
		if let Some(Some(value)) = self.delete_timeout_ms {
			section.delete_timeout_ms = Some(value);
		}
		if let Some(Some(value)) = self.api_timeout_ms {
			section.api_timeout_ms = Some(value);
		}
		if let Some(Some(value)) = self.proxy_response_timeout_ms {
			section.proxy_response_timeout_ms = Some(value);
		}
		Ok(section)
	}
}

impl MigrateFromV2 {
	pub fn target_namespace(&self) -> &str {
		self.target_namespace.as_deref().unwrap_or(&self.namespace)
	}

	pub fn forward_host(&self) -> bool {
		self.forward_host.unwrap_or(false)
	}

	pub fn max_in_flight(&self) -> u32 {
		self.max_in_flight.unwrap_or(16)
	}

	pub fn max_actors_per_sec(&self) -> u32 {
		self.max_actors_per_sec.unwrap_or(50)
	}

	pub fn pass_interval_ms(&self) -> u64 {
		self.pass_interval_ms.unwrap_or(5 * 60 * 1000)
	}

	pub fn min_sleep_ms(&self) -> u64 {
		self.min_sleep_ms.unwrap_or(10 * 60 * 1000)
	}

	/// Must exceed V2 gasoline's pull-ahead window (`worker_poll_interval`, 16 s by default),
	/// inside which a worker holds a sleeping workflow in memory.
	pub fn wake_horizon_ms(&self) -> u64 {
		self.wake_horizon_ms.unwrap_or(5 * 60 * 1000)
	}

	pub fn confirm_delay_ms(&self) -> u64 {
		self.confirm_delay_ms.unwrap_or(DEFAULT_CONFIRM_DELAY_MS)
	}

	pub fn max_copy_bytes(&self) -> u64 {
		self.max_copy_bytes.unwrap_or(10 * 1024 * 1024 * 1024)
	}

	pub fn max_copy_bytes_per_sec(&self) -> u64 {
		self.max_copy_bytes_per_sec.unwrap_or(32 * 1024 * 1024)
	}

	pub fn candidates_page_limit(&self) -> u32 {
		self.candidates_page_limit
			.unwrap_or(DEFAULT_CANDIDATES_PAGE_LIMIT)
	}

	pub fn parked_page_limit(&self) -> u32 {
		self.parked_page_limit.unwrap_or(DEFAULT_PARKED_PAGE_LIMIT)
	}

	pub fn io_timeout_ms(&self) -> u64 {
		self.io_timeout_ms.unwrap_or(DEFAULT_IO_TIMEOUT_MS)
	}

	pub fn copy_timeout_ms(&self) -> u64 {
		self.copy_timeout_ms.unwrap_or(DEFAULT_COPY_TIMEOUT_MS)
	}

	pub fn retry_base_ms(&self) -> u64 {
		self.retry_base_ms.unwrap_or(DEFAULT_RETRY_BASE_MS)
	}

	pub fn retry_max_ms(&self) -> u64 {
		self.retry_max_ms.unwrap_or(DEFAULT_RETRY_MAX_MS)
	}

	pub fn max_requested_in_flight(&self) -> u32 {
		self.max_requested_in_flight
			.unwrap_or(DEFAULT_MAX_REQUESTED_IN_FLIGHT)
	}

	pub fn export_response_timeout_ms(&self) -> u64 {
		self.export_response_timeout_ms
			.unwrap_or(DEFAULT_EXPORT_RESPONSE_TIMEOUT_MS)
	}

	pub fn export_idle_timeout_ms(&self) -> u64 {
		self.export_idle_timeout_ms
			.unwrap_or(DEFAULT_EXPORT_IDLE_TIMEOUT_MS)
	}

	pub fn delete_poll_ms(&self) -> u64 {
		self.delete_poll_ms.unwrap_or(DEFAULT_DELETE_POLL_MS)
	}

	pub fn delete_timeout_ms(&self) -> u64 {
		self.delete_timeout_ms.unwrap_or(DEFAULT_DELETE_TIMEOUT_MS)
	}

	pub fn api_timeout_ms(&self) -> u64 {
		self.api_timeout_ms.unwrap_or(DEFAULT_API_TIMEOUT_MS)
	}

	pub fn proxy_response_timeout_ms(&self) -> u64 {
		self.proxy_response_timeout_ms
			.unwrap_or(DEFAULT_PROXY_RESPONSE_TIMEOUT_MS)
	}

	pub fn validate(&self) -> Result<()> {
		url::Url::parse(&self.endpoint).context("migrate_from_v2.endpoint is not a url")?;
		for (label, api_url) in &self.api_urls {
			label.parse::<u16>().with_context(|| {
				format!("migrate_from_v2.api_urls key {label} is not a datacenter label")
			})?;
			url::Url::parse(api_url)
				.with_context(|| format!("migrate_from_v2.api_urls.{label} is not a url"))?;
		}
		ensure!(
			!self.namespace.is_empty(),
			"migrate_from_v2.namespace is empty"
		);
		ensure!(
			valid_namespace_name(self.target_namespace()),
			"migrate_from_v2.target_namespace {} is not a valid namespace name: use 1 to {MAX_NAMESPACE_NAME_BYTES} lowercase letters, digits and inner hyphens, or set it explicitly",
			self.target_namespace()
		);
		for (name, ratio) in [
			("create_ratio", self.create_ratio),
			("migrate_ratio", self.migrate_ratio),
		] {
			if !(0.0..=1.0).contains(&ratio) {
				bail!("migrate_from_v2.{name} must be between 0.0 and 1.0, got {ratio}");
			}
		}
		ensure!(
			(1..=MAX_IN_FLIGHT).contains(&self.max_in_flight()),
			"migrate_from_v2.max_in_flight must be between 1 and {MAX_IN_FLIGHT}"
		);
		ensure!(
			(1..=MAX_ACTORS_PER_SEC).contains(&self.max_actors_per_sec()),
			"migrate_from_v2.max_actors_per_sec must be between 1 and {MAX_ACTORS_PER_SEC}"
		);
		ensure!(
			(1..=MAX_IN_FLIGHT).contains(&self.max_requested_in_flight()),
			"migrate_from_v2.max_requested_in_flight must be between 1 and {MAX_IN_FLIGHT}"
		);
		for (name, value) in [
			("pass_interval_ms", self.pass_interval_ms()),
			("min_sleep_ms", self.min_sleep_ms()),
			("wake_horizon_ms", self.wake_horizon_ms()),
			("confirm_delay_ms", self.confirm_delay_ms()),
			("io_timeout_ms", self.io_timeout_ms()),
			("copy_timeout_ms", self.copy_timeout_ms()),
			("retry_base_ms", self.retry_base_ms()),
			("retry_max_ms", self.retry_max_ms()),
			(
				"export_response_timeout_ms",
				self.export_response_timeout_ms(),
			),
			("export_idle_timeout_ms", self.export_idle_timeout_ms()),
			("delete_poll_ms", self.delete_poll_ms()),
			("delete_timeout_ms", self.delete_timeout_ms()),
			("api_timeout_ms", self.api_timeout_ms()),
			(
				"proxy_response_timeout_ms",
				self.proxy_response_timeout_ms(),
			),
		] {
			ensure!(
				(1..=MAX_INTERVAL_MS).contains(&value),
				"migrate_from_v2.{name} must be between 1 and {MAX_INTERVAL_MS}"
			);
		}
		ensure!(
			self.max_copy_bytes() > 0,
			"migrate_from_v2.max_copy_bytes must be positive"
		);
		ensure!(
			self.max_copy_bytes_per_sec() > 0,
			"migrate_from_v2.max_copy_bytes_per_sec must be positive"
		);
		for (name, value) in [
			("candidates_page_limit", self.candidates_page_limit()),
			("parked_page_limit", self.parked_page_limit()),
		] {
			ensure!(
				(1..=MAX_PAGE_LIMIT).contains(&value),
				"migrate_from_v2.{name} must be between 1 and {MAX_PAGE_LIMIT}, the page sizes V2 accepts"
			);
		}
		ensure!(
			self.wake_horizon_ms() >= MIN_WAKE_HORIZON_MS,
			"migrate_from_v2.wake_horizon_ms must be at least {MIN_WAKE_HORIZON_MS}, past V2's deadline pull-ahead"
		);
		ensure!(
			self.confirm_delay_ms() >= MIN_CONFIRM_DELAY_MS,
			"migrate_from_v2.confirm_delay_ms must be at least {MIN_CONFIRM_DELAY_MS}"
		);
		ensure!(
			self.retry_max_ms() >= self.retry_base_ms(),
			"migrate_from_v2.retry_max_ms must be at least retry_base_ms"
		);
		Ok(())
	}
}

/// The namespace name rule pegboard applies to every request, checked here so a misconfigured
/// target is refused when the config loads instead of failing every routed request.
fn valid_namespace_name(namespace: &str) -> bool {
	!namespace.is_empty()
		&& namespace.len() <= MAX_NAMESPACE_NAME_BYTES
		&& namespace
			.bytes()
			.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
		&& !namespace.starts_with('-')
		&& !namespace.ends_with('-')
}
