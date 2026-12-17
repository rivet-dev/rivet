//! Converts the `migrate_from_v2` config section into the settings the state machine decides on.
use crate::migrator_machine::types::Settings;

/// The settings of `root`. The target namespace's volume group is left unset: the state machine
/// reads it, so a refused storage read retries there instead of failing the tenure.
pub fn settings_from_config(
	root: &rivet_config::config::Root,
	v3_datacenter_label: u16,
) -> Settings {
	let Some(migration) = root.migrate_from_v2() else {
		return Settings::disabled();
	};

	let mut datacenter_labels = migration
		.api_urls
		.keys()
		.filter_map(|label| label.parse::<u16>().ok())
		.collect::<Vec<_>>();
	datacenter_labels.sort_unstable();

	Settings {
		enabled: !datacenter_labels.is_empty(),
		migrate_ratio_ppm: (migration.migrate_ratio.clamp(0.0, 1.0) * 1_000_000.0).round() as u32,
		migrate_seed: migration.migrate_seed,
		actor_name: migration.actor_name.clone(),
		max_in_flight: migration.max_in_flight(),
		max_actors_per_sec: migration.max_actors_per_sec(),
		pass_interval_ms: migration.pass_interval_ms(),
		min_sleep_ms: migration.min_sleep_ms(),
		wake_horizon_ms: migration.wake_horizon_ms(),
		confirm_delay_ms: migration.confirm_delay_ms(),
		max_copy_bytes: migration.max_copy_bytes(),
		max_copy_bytes_per_sec: migration.max_copy_bytes_per_sec(),
		candidates_page_limit: migration.candidates_page_limit(),
		io_timeout_ms: migration.io_timeout_ms(),
		copy_timeout_ms: migration.copy_timeout_ms(),
		retry_base_ms: migration.retry_base_ms(),
		retry_max_ms: migration.retry_max_ms(),
		max_requested_in_flight: migration.max_requested_in_flight(),
		datacenter_labels,
		target_namespace: migration.target_namespace().to_owned(),
		v3_datacenter_label,
		target_group: None,
	}
}
