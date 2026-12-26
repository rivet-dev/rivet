#![recursion_limit = "256"]

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use rivet_env::Env;

use anyhow::{Context, Result};
use clap::Parser;

#[cfg(target_os = "linux")]
mod allocator;
mod depot_command;
mod depot_peer;
mod epoxy_peer;
mod epoxy_services;
mod host_metrics;
mod object_store_canary;
mod peer;
mod run_config;
mod services;
mod singleton_services;

// static LONG_VERSION: Lazy<String> = Lazy::new(|| rivet_build_meta::pretty_print());

#[derive(Parser)]
// #[command(name = "Rivet", version, long_version = LONG_VERSION.as_str(), about)]
#[command(name = "Rivet", version, about)]
struct Cli {
	/// Print machine-readable runtime identity without loading configuration or starting services.
	#[arg(long)]
	runtime_info: bool,
	#[command(subcommand)]
	command: Option<SubCommand>,
	/// Path to the config file or directory of config files
	#[clap(long, global = true)]
	config: Vec<PathBuf>,
}

#[derive(clap::Subcommand)]
enum SubCommand {
	#[command(subcommand)]
	#[command(name = "storage")]
	Depot(depot_command::Command),
	/// Collect read-only control plane diagnostics.
	#[command(subcommand)]
	Debug(depot_command::debug::Command),
	#[command(subcommand)]
	Auth(AuthCommand),
	/// Probe the configured object storage with heartbeat-sized requests and export their
	/// latency and stall counts on the metrics port, without starting any engine service.
	ObjectStoreCanary(object_store_canary::Args),
	/// Operate the migration of a V2 namespace into this cluster.
	#[command(subcommand)]
	MigrateFromV2(depot_command::migrate_from_v2::Command),
	/// Override the log filter on every process at runtime, or restore each one's `RUST_LOG`.
	#[command(subcommand)]
	LogFilter(depot_command::log_filter::Command),
}

#[derive(clap::Subcommand)]
enum AuthCommand {
	/// Inspect JWT signing keys or request an emergency rotation.
	#[command(subcommand)]
	Jwt(depot_command::jwt::Command),
}

fn main() -> Result<()> {
	let cli = Cli::parse();
	if cli.runtime_info {
		println!(
			"{}",
			serde_json::json!({
				"runtime": rivet_guard::ENGINE_RUNTIME,
				"architecture": rivet_guard::ENGINE_ARCHITECTURE,
				"version": env!("CARGO_PKG_VERSION"),
			})
		);
		return Ok(());
	}
	// The storage directory's lock proves to this worker's next process that this one has
	// exited, so it is released only after the runtime has dropped every task, never while
	// detached cleanup could still touch storage. See `StorageDirectory`.
	let retained_directory = Arc::new(OnceLock::new());
	let diagnostics = match &cli.command {
		Some(SubCommand::Debug(_)) => true,
		Some(SubCommand::Depot(command)) => command.is_diagnostic(),
		_ => false,
	};
	let run = main_inner(cli, retained_directory.clone(), diagnostics);
	let result = if diagnostics {
		rivet_runtime::run_with_stderr_logs(run)
	} else {
		rivet_runtime::run(run)
	};
	drop(retained_directory);
	result
}

/// The whole CPUs this process may use, which sizes the limits on CPU-bound background work, or
/// `None` if neither the injected host nor the standard library can tell.
async fn usable_cpus(env: &dyn Env) -> Option<usize> {
	let detected = env.host().cpu().await;
	match detected {
		Ok(cpu) => {
			// A cgroup quota may allow a fraction of a CPU, which still needs a whole one.
			let limit = cpu
				.limit_millicpus
				.map_or(u64::MAX, |millicpus| millicpus.div_ceil(1000));
			let cpus = limit.min(u64::from(cpu.logical_cpus));
			Some(usize::try_from(cpus).unwrap_or(usize::MAX))
		}
		Err(error) => {
			let fallback_cpus = std::thread::available_parallelism()
				.ok()
				.map(std::num::NonZeroUsize::get);
			tracing::warn!(
				%error,
				?fallback_cpus,
				"cannot detect the cpus this process may use, so the default of storage.cold_store.max_process_compactions may not fit this host; set it if compactions fall behind"
			);
			fallback_cpus
		}
	}
}

async fn main_inner(
	cli: Cli,
	retained_directory: Arc<OnceLock<Arc<depot_worker::bootstrap::StorageDirectory>>>,
	diagnostics: bool,
) -> Result<()> {
	// tracing::info!(
	// 	version=%rivet_build_meta::VERSION,
	// 	git_sha=%rivet_build_meta::GIT_SHA,
	// 	built_at=%rivet_build_meta::BUILD_TIMESTAMP,
	// 	"starting rivet",
	// );
	tracing::info!(version = env!("CARGO_PKG_VERSION"), "starting rivet");

	// Load config
	let config = rivet_config::Config::load(
		&cli.config,
		rivet_build_meta::build_meta(),
		rivet_build_meta::compiled_runtime_protocols(),
	)
	.await?;
	if !diagnostics {
		tracing::info!(config=?*config, "loaded config");
	}

	let clock =
		rivet_env::TokioClock::with_suspend_recheck_ms(config.runtime.clock_suspend_recheck_ms())?;
	let env = Arc::new(rivet_env::ProductionEnv::with_clock(Arc::new(clock)));
	#[cfg(target_os = "linux")]
	allocator::register_metrics()?;
	#[cfg(all(target_os = "linux", feature = "heap-profile"))]
	let heap_dumps = {
		let scope = (env.clone() as Arc<dyn Env>).task_scope();
		allocator::listen_for_heap_dumps(&scope)?;
		scope
	};
	let (shutdown_trigger, shutdown) = rivet_env::capabilities::shutdown::Shutdown::channel();
	let retire_on_sigterm = cli.command.is_none() && config.depot().retire_on_sigterm;
	let (term_signal, mut term_request) = tokio::sync::watch::channel(false);
	let signals = rivet_env::backends::production::signals::listen_with_sigterm(
		env.clone(),
		shutdown_trigger.clone(),
		retire_on_sigterm.then_some(term_signal),
	)?;
	let force_after = config.runtime.force_shutdown_duration();
	let mut operator_cleanup = None;
	let result =
		rivet_service_manager::with_shutdown(env.clone(), shutdown.clone(), force_after, async {
			if let Some(SubCommand::ObjectStoreCanary(args)) = &cli.command {
				let _guard = rivet_telemetry::init(&config);
				return services::object_store_canary::start(
					env.clone(),
					config.clone(),
					args.clone(),
					shutdown.clone(),
				)
				.await;
			}

			let configured_cold_store = config.depot().cold_store.clone();
			let memory = env.host().memory().await.ok();
			let memory_bytes = memory.map(|memory| {
				memory
					.total_bytes
					.min(memory.limit_bytes.unwrap_or(u64::MAX))
			});
			let cpus = usable_cpus(env.as_ref()).await;
			let config = config
				.with_depot_memory_defaults(memory_bytes)
				.with_depot_cpu_defaults(cpus);
			let command = match cli.command {
				Some(SubCommand::Debug(command)) => {
					let output =
						depot_command::debug::bundle(env, config, shutdown, command).await?;
					return print_command_output(&output);
				}
				Some(SubCommand::Depot(command)) if command.is_diagnostic() => {
					let output =
						depot_command::debug::storage(env, config, shutdown, command).await?;
					return print_command_output(&output);
				}
				command => command,
			};

			// Choose identity from the selected role before constructing worker-addressed clients.
			let mut services = run_config::config(config.clone())?.services;
			let operator_command = select_command_services(command.as_ref(), &mut services);
			let storage_role = run_config::depot_role(&services)?
				== Some(rivet_topology::worker::WorkerRole::Storage);
			let force_shutdown_seconds = config.runtime.force_shutdown_duration().as_secs();
			if storage_role
				&& let Ok(grace) = std::env::var("RIVET_PLATFORM_STOP_GRACE_SECONDS")
				&& let Ok(platform_stop_grace_seconds) = grace.trim().parse::<u64>()
				&& platform_stop_grace_seconds < force_shutdown_seconds
			{
				tracing::warn!(
					platform_stop_grace_seconds,
					force_shutdown_seconds,
					storage_stop_timeout_ms = config.depot().stop_timeout_ms(),
					storage_stop_teardown_ms = config.depot().stop_teardown_ms(),
					"platform can kill Engine before storage shuts down. Increase the platform's effective stop grace to cover runtime.force_shutdown_duration"
				);
			}

			let object_stores = rivet_engine_context::create_object_stores(&config)?;
			rivet_cluster_config::load(env.clone(), object_stores.primary.clone(), &config).await?;

			// Initialize telemetry (does nothing if telemetry is disabled)
			let _guard = rivet_telemetry::init(&config);

			// In a container without a memory limit the detected memory is the whole node's, which
			// other pods share. The default caches used to stop at 512 MiB there and no longer do.
			if storage_role
				&& let Some(memory) = memory
				&& memory.limit_bytes.is_none()
				&& let Some((block_cache_bytes, meta_cache_bytes)) = config
					.depot()
					.cold_store
					.defaulted_caches_above_released_cap(&configured_cold_store)
			{
				tracing::warn!(
					host_memory_bytes = memory.total_bytes,
					block_cache_bytes,
					meta_cache_bytes,
					"no cgroup memory limit found, so the default cold-store caches are sized from the memory of the whole host; set a memory limit, or pin storage.cold_store.block_cache_bytes and storage.cold_store.meta_cache_bytes"
				);
			}

			// A storage worker sizes its log and disk cache from free disk before opening either.
			let disk_budget = if storage_role {
				depot_worker::disk_budget::resolve(&env.fs(), config.depot()).await?
			} else {
				None
			};

			// Reuse the stores created before EngineContext for cluster-config and dynamic-config validation.
			let adapters = rivet_engine_context::production::storage_adapters(
				&config,
				env.clone(),
				object_stores,
				disk_budget
					.as_ref()
					.and_then(|budget| budget.cache.as_ref()),
			)
			.await?;
			let command = match command {
				Some(SubCommand::Depot(command)) => {
					Some(depot_command::OperatorCommand::Storage(command))
				}
				Some(SubCommand::Auth(AuthCommand::Jwt(command))) => {
					Some(depot_command::OperatorCommand::Jwt(command))
				}
				Some(SubCommand::MigrateFromV2(command)) => {
					Some(depot_command::OperatorCommand::MigrateFromV2(command))
				}
				Some(SubCommand::LogFilter(command)) => {
					Some(depot_command::OperatorCommand::LogFilter(command))
				}
				Some(SubCommand::ObjectStoreCanary(_)) | None => None,
				Some(SubCommand::Debug(_)) => unreachable!("handled before cluster bootstrap"),
			};
			let command_result = if let Some(command) = command {
				// Operator processes are stateless; they never open a storage directory.
				let (service, result) = depot_command::service(command, shutdown_trigger.clone());
				services.push(service);
				Some(result)
			} else {
				None
			};
			let storage = if storage_role {
				let depot = config.depot();
				let root = depot
					.log_directory
					.as_ref()
					.context("storage services require storage.log_directory")?;
				let mut log_shard = depot.log_shard.clone();
				if let Some(budget) = &disk_budget {
					log_shard.max_disk_bytes = Some(budget.log_disk_bytes);
				}
				let limits = depot_worker::bootstrap::log_shard_config(&log_shard)?;
				let directory = Arc::new(
					depot_worker::bootstrap::StorageDirectory::open(env.clone(), root, &limits)
						.await?,
				);
				// A process opens at most one storage directory.
				let _ = retained_directory.set(directory.clone());
				Some(directory)
			} else {
				None
			};
			let identity = match &storage {
				Some(storage) => storage.identity.clone(),
				None => rivet_topology::worker::WorkerIdentity::new(&mut env.rng("depot.identity")),
			};

			let ctx = rivet_engine_context::EngineContext::new_with_identity(
				env,
				shutdown,
				config.clone(),
				adapters,
				identity,
			)
			.await?;
			if operator_command {
				operator_cleanup = Some((ctx.topology(), ctx.env().clock(), ctx.shutdown()));
			}

			// Peer requests and membership reconciliation share the elected regional owner, and
			// the migrator from V2 runs under the same election.
			let epoxy = Arc::new(epoxy_services::EpoxyServices::new(ctx.clone()));
			let migrator = Arc::new(
				pegboard_v2_migrator::services::migrator::MigratorServices::new(ctx.clone()),
			);
			let singletons: Arc<dyn rivet_singleton_coordinator::runtime::SingletonServices> =
				Arc::new(singleton_services::CompositeSingletons::new(vec![
					("epoxy", epoxy.clone()),
					("v2 migrator", migrator),
				]));
			if let Some(peer) = services
				.iter_mut()
				.find(|service| service.name == "api_peer")
			{
				let host = epoxy.clone();
				peer.run = Arc::new(move |config, ctx| {
					Box::pin(peer::serve(config, ctx, Some(host.clone())))
				});
			}

			// Execute command
			// cli.command
			// 	.execute(config, run_config)
			// 	.await
			// 	.inspect_err(|err| {
			// 		rivet_telemetry::capture_error(err);
			// 	})
			let mut work = std::pin::pin!(run_config::start(
				config.clone(),
				ctx.clone(),
				services,
				storage.clone(),
				Some(singletons),
				!operator_command,
				operator_command,
			));
			let result = if retire_on_sigterm {
				let directory = storage
					.as_ref()
					.context("storage.retire_on_sigterm requires a storage worker")?;
				let retire = async {
					if !directory.retirement_pending {
						term_request.wait_for(|requested| *requested).await?;
					}
					retire_storage_worker(&ctx, directory, shutdown_trigger).await
				};
				rivet_env::select_biased!("retire before starting process shutdown",
					result = &mut work => result,
					result = retire => { result?; work.await },
				)
			} else {
				work.await
			}
			.inspect_err(|err| {
				rivet_telemetry::capture_error(err);
			});
			// The directory cannot be reused until its services have stopped.
			drop(storage);
			result?;
			if let Some(result) = command_result {
				let output = result.await.context("operator command did not finish")??;
				print_command_output(&output)?;
			}
			Ok(())
		})
		.await;
	if let Some((topology, clock, shutdown)) = operator_cleanup {
		// Retirement is best effort once the command result has been printed.
		rivet_env::select_biased!("heartbeat cleanup cannot hold open a shutting-down operator",
			_ = rivet_service_manager::wait_for_force_shutdown(shutdown, clock.as_ref(), force_after) => {},
			result = topology.remove_released_stateless_heartbeat() => {
				if let Err(error) = result {
					tracing::warn!(%error, "could not remove the released operator heartbeat");
				}
			},
		);
	}
	signals.shutdown().await?;
	#[cfg(all(target_os = "linux", feature = "heap-profile"))]
	heap_dumps.shutdown().await;
	result
}

async fn retire_storage_worker(
	ctx: &rivet_engine_context::EngineContext,
	directory: &depot_worker::bootstrap::StorageDirectory,
	shutdown: rivet_env::capabilities::shutdown::ShutdownTrigger,
) -> Result<()> {
	let fs = ctx.env().fs();
	let clock = ctx.env().clock();
	let retry = std::time::Duration::from_millis(ctx.config().depot().stop_poll_ms());
	while let Err(error) = directory.begin_retirement(&fs).await {
		tracing::warn!(?error, "could not record storage retirement");
		rivet_env::sleep(clock.as_ref(), retry).await?;
	}
	// A persisted stop intent blocks renewal of spent grants. After a restart, recover
	// those grants before requesting the stop, so their maintainers can hand them off.
	while !ctx.storage_readiness().is_ready() {
		rivet_env::sleep(clock.as_ref(), retry).await?;
	}
	depot_worker::services::stopping::wait_for_retirement(
		ctx.config(),
		ctx.ups()?,
		ctx.topology(),
		ctx.object_stores().lease.clone(),
	)
	.await?;
	while let Err(error) = directory.finish_retirement(&fs).await {
		tracing::warn!(?error, "could not record storage retirement completion");
		rivet_env::sleep(clock.as_ref(), retry).await?;
	}
	shutdown.request(clock.as_ref());
	Ok(())
}

/// Operator output is a machine-readable result on stdout, separate from diagnostic tracing.
#[allow(
	clippy::disallowed_macros,
	reason = "the CLI result is explicitly requested stdout output"
)]
fn print_command_output(output: &serde_json::Value) -> Result<()> {
	println!("{}", serde_json::to_string_pretty(output)?);
	Ok(())
}

/// Operator CLI processes keep only API-peer transport, select the stateless role and skip
/// storage sizing/directory ownership and host metrics before constructing clients.
fn select_command_services(
	command: Option<&SubCommand>,
	services: &mut Vec<rivet_service_manager::Service>,
) -> bool {
	let operator = matches!(
		command,
		Some(
			SubCommand::Depot(_)
				| SubCommand::Auth(_)
				| SubCommand::MigrateFromV2(_)
				| SubCommand::LogFilter(_)
		)
	);
	if operator {
		services.retain(|service| service.name == "api_peer");
	}
	operator
}
