//! In-process end-to-end test helpers for Rust actors.
//!
//! Mirrors the TypeScript `rivetkit/test` `setupTest` helper: [`setup`] spawns
//! or reuses a local engine, serves the registry, and returns a client so a test
//! can call actions with no engine or HTTP plumbing.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use rivetkit_client::{Client, ClientConfig, GetOrCreateOptions};
use rivetkit_core::{EngineSpawnMode, ServeConfig};
use serde_json::Value as JsonValue;
use tokio::sync::{Mutex, oneshot};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::{
	Action, Actor, Handler, IntoActorKey, TypedActorConnection, TypedActorHandle,
	registry::Registry, typed_client::encode_action_args,
};

const ENDPOINT: &str = "http://127.0.0.1:6420";
const TOKEN: &str = "default";
const NAMESPACE: &str = "default";
const READY_TIMEOUT: Duration = Duration::from_secs(30);

// Serializes engine bring-up so concurrent `setup` calls in one process reuse a
// single engine instead of racing to bind the same port.
static ENGINE_LOCK: Mutex<()> = Mutex::const_new(());
static POOL_SEQ: AtomicU64 = AtomicU64::new(0);

/// Spawns or reuses a local engine, serves `registry`, and returns a handle for
/// calling actions through the Rust client.
///
/// Uses the same engine resolver as [`Registry::start`](crate::Registry::start):
/// explicit path, `RIVET_ENGINE_BINARY_PATH`, existing healthy engine, local
/// workspace build, cached binary, then opt-in verified download.
pub async fn setup(registry: Registry) -> Result<TestHandle> {
	// A unique pool name keeps concurrently-tested registries on the shared
	// engine from cross-routing each other's actors.
	let pool_name = format!("rivetkit-test-{}", POOL_SEQ.fetch_add(1, Ordering::Relaxed));
	let config = ServeConfig {
		endpoint: ENDPOINT.to_owned(),
		token: Some(TOKEN.to_owned()),
		namespace: NAMESPACE.to_owned(),
		pool_name: pool_name.clone(),
		// This helper promises to start or reuse a local Engine. Direct serving
		// treats Auto plus a supplied endpoint as connect-only.
		engine_spawn: EngineSpawnMode::Always,
		..ServeConfig::default()
	};

	let shutdown = CancellationToken::new();
	let serve = {
		// Hold the lock until the engine port accepts connections so a second
		// concurrent `setup` reuses this engine instead of spawning its own.
		let _guard = ENGINE_LOCK.lock().await;
		let (ready_tx, ready_rx) = oneshot::channel();
		let serve = tokio::spawn({
			let shutdown = shutdown.clone();
			// The observer runs again for every envoy the registry starts; only the first
			// one marks readiness.
			let ready_tx = parking_lot::Mutex::new(Some(ready_tx));
			async move {
				registry
					.serve_with_config_and_handle_observer(config, shutdown, move |_| {
						if let Some(ready_tx) = ready_tx.lock().take() {
							let _ = ready_tx.send(());
						}
					})
					.await
			}
		});
		// Cancelling `setup` while this wait is pending drops the guard, which
		// stops the registry. Dropping the `JoinHandle` alone would detach it.
		let pending = PendingRegistry::new(shutdown.clone(), serve);
		if ready_rx.await.is_err() {
			// Preserve the actual startup error instead of reporting a closed channel.
			let serve = pending.release();
			serve.await.context("join registry startup")??;
			anyhow::bail!("registry stopped before envoy startup");
		}
		pending.release()
	};

	let client = Client::new(
		ClientConfig::new(ENDPOINT)
			.token(TOKEN)
			.namespace(NAMESPACE)
			.pool_name(pool_name),
	);

	Ok(TestHandle {
		client,
		shutdown,
		serve: Some(serve),
	})
}

/// A running test registry. Drop or [`shutdown`](TestHandle::shutdown) to stop
/// serving. The local engine is intentionally left running for reuse.
pub struct TestHandle {
	client: Client,
	shutdown: CancellationToken,
	serve: Option<JoinHandle<Result<()>>>,
}

impl TestHandle {
	/// A fresh actor of `name` with a unique key, so each run starts clean.
	pub fn actor<A: Actor>(&self, name: &str) -> TestActor<A> {
		self.actor_with_key(name, vec![format!("{name}-{}", unique_suffix())])
	}

	/// The actor of `name` with an explicit key.
	pub fn actor_with_key<A: Actor>(&self, name: &str, key: impl IntoActorKey) -> TestActor<A> {
		self.actor_with_options(name, key, GetOrCreateOptions::default())
	}

	/// The actor of `name` with an explicit key and creation/connection options.
	pub fn actor_with_options<A: Actor>(
		&self,
		name: &str,
		key: impl IntoActorKey,
		opts: GetOrCreateOptions,
	) -> TestActor<A> {
		TestActor {
			handle: TypedActorHandle::new(
				self.client
					.get_or_create(name, key.into_actor_key(), opts)
					.expect("build actor handle"),
			),
		}
	}

	/// The underlying Rust client.
	pub fn client(&self) -> &Client {
		&self.client
	}

	/// Cancels serving and waits for the registry task to drain.
	pub async fn shutdown(mut self) {
		self.shutdown.cancel();
		if let Some(serve) = self.serve.take() {
			let _ = serve.await;
		}
	}
}

impl Drop for TestHandle {
	fn drop(&mut self) {
		self.shutdown.cancel();
	}
}

/// A handle to an actor under test. Action calls retry while the actor is still
/// starting up, so the first call needs no manual readiness wait.
pub struct TestActor<A: Actor> {
	handle: TypedActorHandle<A>,
}

impl<A: Actor> TestActor<A> {
	pub async fn action(&self, name: &str, args: Vec<JsonValue>) -> Result<JsonValue> {
		let deadline = Instant::now() + READY_TIMEOUT;
		loop {
			match self.handle.inner().action(name, args.clone()).await {
				Ok(value) => return Ok(value),
				Err(error) if is_transient(&error) && Instant::now() < deadline => {
					tokio::time::sleep(Duration::from_millis(250)).await;
				}
				Err(error) => return Err(error),
			}
		}
	}

	pub async fn send<M>(&self, action: M) -> Result<M::Output>
	where
		A: Handler<M>,
		M: Action,
	{
		let args = encode_action_args(&action)?;
		let output = self.action(M::NAME, args).await?;
		serde_json::from_value(output)
			.map_err(anyhow::Error::from)
			.context("decode typed test action output")
	}

	/// The underlying typed client actor handle (for connections, events, etc.).
	pub fn handle(&self) -> &TypedActorHandle<A> {
		&self.handle
	}

	/// Opens a typed connection to this actor.
	pub fn connect(&self) -> TypedActorConnection<A> {
		self.handle.connect()
	}
}

// Transient gateway errors mean the request never reached a ready actor, so
// retrying cannot double-apply a mutation.
fn is_transient(error: &anyhow::Error) -> bool {
	let message = error.to_string();
	message.contains("actor_ready_timeout")
		|| message.contains("no_runner_config_configured")
		|| message.contains("Service Unavailable")
}

fn unique_suffix() -> u128 {
	SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.map(|d| d.as_nanos())
		.unwrap_or_default()
}

/// The registry task spawned by [`setup`], owned until the registry is ready.
///
/// `setup` waits here before it builds a [`TestHandle`]. Dropping that wait
/// (the caller cancelled `setup`) used to drop the task's [`JoinHandle`], which
/// detaches the task, and never cancelled its shutdown token, so the registry
/// kept running with nobody to stop it.
struct PendingRegistry {
	shutdown: CancellationToken,
	serve: Option<JoinHandle<Result<()>>>,
	/// Cleared once [`release`](Self::release) hands the task to the caller.
	armed: bool,
}

impl PendingRegistry {
	fn new(shutdown: CancellationToken, serve: JoinHandle<Result<()>>) -> Self {
		Self {
			shutdown,
			serve: Some(serve),
			armed: true,
		}
	}

	/// The registry is ready, or startup already failed and the caller will
	/// join this task for its error. Further drops must not cancel it.
	fn release(mut self) -> JoinHandle<Result<()>> {
		self.armed = false;
		self.serve.take().expect("registry task is still owned")
	}
}

impl Drop for PendingRegistry {
	fn drop(&mut self) {
		if !self.armed {
			return;
		}
		self.shutdown.cancel();
		if let Some(serve) = &self.serve {
			serve.abort();
		}
	}
}

#[cfg(test)]
mod tests {
	use std::future::pending;
	use std::sync::{
		Arc,
		atomic::{AtomicUsize, Ordering},
	};
	use std::time::{Duration, Instant};

	use super::*;

	/// Counts a task until its future is dropped, including by [`JoinHandle::abort`].
	struct LiveTask(Arc<AtomicUsize>);

	impl Drop for LiveTask {
		fn drop(&mut self) {
			self.0.fetch_sub(1, Ordering::SeqCst);
		}
	}

	fn spawn_blocked_task(live: &Arc<AtomicUsize>) -> JoinHandle<Result<()>> {
		let live = live.clone();
		tokio::spawn(async move {
			live.fetch_add(1, Ordering::SeqCst);
			let _live = LiveTask(live);
			pending().await
		})
	}

	async fn wait_until(live: &AtomicUsize, expected: usize) {
		let deadline = Instant::now() + Duration::from_secs(2);
		while live.load(Ordering::SeqCst) != expected && Instant::now() < deadline {
			tokio::task::yield_now().await;
		}
	}

	#[tokio::test]
	async fn dropping_setup_before_readiness_stops_the_registry_task() {
		let live = Arc::new(AtomicUsize::new(0));
		let shutdown = CancellationToken::new();
		let serve = spawn_blocked_task(&live);
		wait_until(&live, 1).await;
		assert_eq!(
			live.load(Ordering::SeqCst),
			1,
			"registry task did not start"
		);

		// `setup` holds this guard across the readiness wait. Dropping `setup`
		// drops the guard the same way.
		drop(PendingRegistry::new(shutdown.clone(), serve));

		wait_until(&live, 0).await;
		assert!(
			shutdown.is_cancelled(),
			"cancelling setup did not cancel the registry"
		);
		assert_eq!(
			live.load(Ordering::SeqCst),
			0,
			"cancelling setup before readiness left the registry task running"
		);
	}

	#[tokio::test]
	async fn a_ready_setup_does_not_abort_its_registry_task() {
		let live = Arc::new(AtomicUsize::new(0));
		let shutdown = CancellationToken::new();
		let serve = spawn_blocked_task(&live);
		wait_until(&live, 1).await;

		let serve = PendingRegistry::new(shutdown.clone(), serve).release();
		tokio::task::yield_now().await;

		assert!(!shutdown.is_cancelled());
		assert!(!serve.is_finished());
		assert_eq!(live.load(Ordering::SeqCst), 1);
		serve.abort();
	}
}
