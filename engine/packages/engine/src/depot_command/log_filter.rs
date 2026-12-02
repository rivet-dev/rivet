//! The cluster's dynamic log filter override. Every process applies it at its next cluster
//! config refresh, without a restart, and `clear` returns each process to its `RUST_LOG`.

use anyhow::{Context, Result};
use clap::Subcommand;
use rivet_config::DynamicConfigUpdate;
use rivet_engine_context::EngineContext;
use serde_json::{Value, json};

#[derive(Debug, Subcommand)]
pub enum Command {
	/// Print the stored override, if any.
	Show,
	/// Override the log filter on every process, for example
	/// `info,depot_worker::services::readiness=debug`.
	Set {
		#[arg(value_name = "filter")]
		filter: String,
	},
	/// Remove the override so each process uses the `RUST_LOG` it started with.
	Clear,
}

/// The dynamic config change `command` makes, or none for `show`.
fn patch(command: &Command) -> Result<Option<DynamicConfigUpdate>> {
	let value = match command {
		Command::Show => return Ok(None),
		Command::Set { filter } => {
			// Every process applies the stored value, so refuse a filter none of them can parse.
			rivet_runtime::validate_log_filter(filter).context("invalid log filter")?;
			Some(filter.clone())
		}
		Command::Clear => None,
	};
	Ok(Some(DynamicConfigUpdate {
		tracing_filter: Some(value),
		..Default::default()
	}))
}

pub(crate) async fn execute(ctx: &EngineContext, command: Command) -> Result<Value> {
	let store = ctx.object_stores().primary.clone();
	if let Some(update) = patch(&command)? {
		rivet_cluster_config::update_dynamic_config(
			ctx.env().clone(),
			store.clone(),
			ctx.config(),
			&update,
		)
		.await?;
	}

	let snapshot = rivet_cluster_config::fetch_config(store.as_ref())
		.await?
		.context("cluster config is absent")?;
	let dynamic = snapshot
		.dynamic
		.as_ref()
		.map(|bytes| serde_json::from_slice::<DynamicConfigUpdate>(bytes))
		.transpose()?
		.unwrap_or_default();
	Ok(json!({
		"override": dynamic.tracing_filter.flatten(),
		"appliesAtNextRefresh": true,
	}))
}
