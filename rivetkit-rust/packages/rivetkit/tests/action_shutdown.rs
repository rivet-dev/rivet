use std::{
	collections::BTreeMap,
	sync::Arc,
	time::{Duration, Instant},
};

use async_trait::async_trait;
use parking_lot::Mutex;
use rivetkit::{
	ActorConfig, BindParam, ColumnValue,
	prelude::*,
	test::{self, TestActor, TestHandle},
};
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

const SHORT_GRACE: Duration = Duration::from_secs(1);
const DEADLINE_TOLERANCE: Duration = Duration::from_millis(500);
const WAIT_TIMEOUT: Duration = Duration::from_secs(30);

// Actor and test run in one process, so hooks signal the test directly.
#[derive(Default)]
struct Gate {
	started: Notify,
	abort_waiting: Notify,
	shutdown_started: Notify,
	release: Notify,
	dropped: Notify,
}

static GATES: Mutex<BTreeMap<String, Arc<Gate>>> = Mutex::new(BTreeMap::new());

fn gate(actor_name: &str) -> Arc<Gate> {
	GATES
		.lock()
		.entry(actor_name.to_owned())
		.or_default()
		.clone()
}

async fn wait(notify: &Notify, what: &str) {
	tokio::time::timeout(WAIT_TIMEOUT, notify.notified())
		.await
		.unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}

struct NotifyOnDrop(Arc<Gate>);

impl Drop for NotifyOnDrop {
	fn drop(&mut self) {
		self.0.dropped.notify_one();
	}
}

struct GraceActor;

#[derive(Debug, Serialize, Deserialize)]
struct SlowWrite;

impl Action for SlowWrite {
	type Output = bool;

	const NAME: &'static str = "slowWrite";
}

#[derive(Debug, Serialize, Deserialize)]
struct WaitForAbort;

impl Action for WaitForAbort {
	type Output = bool;

	const NAME: &'static str = "waitForAbort";
}

#[derive(Debug, Serialize, Deserialize)]
struct GoToSleep;

impl Action for GoToSleep {
	type Output = bool;

	const NAME: &'static str = "goToSleep";
}

#[derive(Debug, Serialize, Deserialize)]
struct GoDestroy;

impl Action for GoDestroy {
	type Output = bool;

	const NAME: &'static str = "goDestroy";
}

#[derive(Debug, Serialize, Deserialize)]
struct Keys;

impl Action for Keys {
	type Output = Vec<String>;

	const NAME: &'static str = "keys";
}

#[derive(Debug, Serialize, Deserialize)]
struct Fail;

impl Action for Fail {
	type Output = bool;

	const NAME: &'static str = "fail";
}

#[async_trait]
impl Actor for GraceActor {
	type Input = ();
	type Actions = (SlowWrite, WaitForAbort, GoToSleep, GoDestroy, Keys, Fail);
	type Events = ();
	type ConnParams = ();
	type Action = action::Raw;

	async fn create(ctx: &Ctx<Self>) -> Result<Self> {
		ctx.sql()
			.exec("CREATE TABLE IF NOT EXISTS writes (key TEXT PRIMARY KEY)")
			.await?;
		Ok(Self)
	}

	async fn on_sleep(self: Arc<Self>, ctx: Ctx<Self>) -> Result<()> {
		gate(ctx.name()).shutdown_started.notify_one();
		Ok(())
	}

	async fn on_destroy(self: Arc<Self>, ctx: Ctx<Self>) -> Result<()> {
		gate(ctx.name()).shutdown_started.notify_one();
		Ok(())
	}
}

async fn insert(ctx: &Ctx<GraceActor>, key: &str) -> Result<()> {
	ctx.sql()
		.execute(
			"INSERT INTO writes (key) VALUES (?)",
			Some(vec![BindParam::Text(key.to_owned())]),
		)
		.await?;
	Ok(())
}

impl Handler<SlowWrite> for GraceActor {
	async fn handle(self: Arc<Self>, ctx: Ctx<Self>, _action: SlowWrite) -> Result<bool> {
		let gate = gate(ctx.name());
		let _dropped = NotifyOnDrop(gate.clone());
		insert(&ctx, "a").await?;
		gate.started.notify_one();
		gate.release.notified().await;
		insert(&ctx, "b").await?;
		Ok(ctx.aborted())
	}
}

impl Handler<WaitForAbort> for GraceActor {
	async fn handle(self: Arc<Self>, ctx: Ctx<Self>, _action: WaitForAbort) -> Result<bool> {
		gate(ctx.name()).abort_waiting.notify_one();
		ctx.abort_signal().cancelled().await;
		Ok(true)
	}
}

impl Handler<GoToSleep> for GraceActor {
	async fn handle(self: Arc<Self>, ctx: Ctx<Self>, _action: GoToSleep) -> Result<bool> {
		ctx.sleep()?;
		Ok(true)
	}
}

impl Handler<GoDestroy> for GraceActor {
	async fn handle(self: Arc<Self>, ctx: Ctx<Self>, _action: GoDestroy) -> Result<bool> {
		ctx.destroy()?;
		Ok(true)
	}
}

impl Handler<Keys> for GraceActor {
	async fn handle(self: Arc<Self>, ctx: Ctx<Self>, _action: Keys) -> Result<Vec<String>> {
		let result = ctx
			.sql()
			.query("SELECT key FROM writes ORDER BY key", None)
			.await?;
		result
			.rows
			.iter()
			.map(|row| match row.first() {
				Some(ColumnValue::Text(key)) => Ok(key.clone()),
				other => Err(anyhow!("expected text key, got {other:?}")),
			})
			.collect()
	}
}

impl Handler<Fail> for GraceActor {
	async fn handle(self: Arc<Self>, _ctx: Ctx<Self>, _action: Fail) -> Result<bool> {
		Err(anyhow!("fail action error"))
	}
}

#[derive(Clone, Copy)]
enum Shutdown {
	Sleep,
	Destroy,
}

async fn setup(name: &str, config: ActorConfig) -> Result<(TestHandle, TestActor<GraceActor>)> {
	let mut registry = Registry::new();
	registry.register_actor_with::<GraceActor>(name, config);
	let test = test::setup(registry).await?;
	let actor = test.actor::<GraceActor>(name);
	Ok((test, actor))
}

async fn request_shutdown(actor: &TestActor<GraceActor>, shutdown: Shutdown) -> Result<bool> {
	match shutdown {
		Shutdown::Sleep => actor.send(GoToSleep).await,
		Shutdown::Destroy => actor.send(GoDestroy).await,
	}
}

async fn assert_action_finishes_during_grace(name: &str, shutdown: Shutdown) -> Result<()> {
	let (test, actor) = setup(name, ActorConfig::default()).await?;
	let gate = gate(name);

	let (slow, aborted, requested) =
		tokio::join!(actor.send(SlowWrite), actor.send(WaitForAbort), async {
			wait(&gate.started, "slow action start").await;
			wait(&gate.abort_waiting, "abort waiter start").await;
			let requested = request_shutdown(&actor, shutdown).await;
			wait(&gate.shutdown_started, "shutdown hook").await;
			gate.release.notify_one();
			requested
		});
	assert!(requested?);
	assert!(
		slow?,
		"slow action should finish after the abort signal fired"
	);
	assert!(
		aborted?,
		"abort signal waiters should wake when grace starts"
	);

	if matches!(shutdown, Shutdown::Sleep) {
		assert_eq!(actor.send(Keys).await?, ["a", "b"]);
	}

	test.shutdown().await;
	Ok(())
}

async fn assert_action_dropped_at_deadline(name: &str, shutdown: Shutdown) -> Result<()> {
	let config = ActorConfig {
		sleep_grace_period: SHORT_GRACE,
		..ActorConfig::default()
	};
	let (test, actor) = setup(name, config).await?;
	let gate = gate(name);

	let (slow, (requested_at, grace_seen_at, dropped_at)) =
		tokio::join!(actor.send(SlowWrite), async {
			wait(&gate.started, "slow action start").await;
			let requested_at = Instant::now();
			request_shutdown(&actor, shutdown)
				.await
				.expect("request shutdown");
			wait(&gate.shutdown_started, "shutdown hook").await;
			let grace_seen_at = Instant::now();
			wait(&gate.dropped, "action drop").await;
			(requested_at, grace_seen_at, Instant::now())
		});

	// Grace starts after the request and before the shutdown hook runs.
	let since_request = dropped_at - requested_at;
	let since_hook = dropped_at - grace_seen_at;
	assert!(
		since_request >= SHORT_GRACE,
		"dropped {since_request:?} after the request, before the deadline"
	);
	assert!(
		since_hook <= SHORT_GRACE + DEADLINE_TOLERANCE,
		"dropped {since_hook:?} after the shutdown hook ran"
	);
	let error = slow.expect_err("unfinished action should fail");
	assert!(
		format!("{error:#}").contains("(actor/dropped_reply)"),
		"{error:#}"
	);

	// The dropped future can no longer observe this, so "b" must never be written.
	gate.release.notify_one();
	if matches!(shutdown, Shutdown::Sleep) {
		assert_eq!(actor.send(Keys).await?, ["a"]);
	}

	test.shutdown().await;
	Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn in_flight_action_finishes_during_sleep_grace() -> Result<()> {
	assert_action_finishes_during_grace("sleepGrace", Shutdown::Sleep).await
}

#[tokio::test(flavor = "multi_thread")]
async fn in_flight_action_finishes_during_destroy_grace() -> Result<()> {
	assert_action_finishes_during_grace("destroyGrace", Shutdown::Destroy).await
}

#[tokio::test(flavor = "multi_thread")]
async fn action_is_dropped_at_sleep_grace_deadline() -> Result<()> {
	assert_action_dropped_at_deadline("sleepDeadline", Shutdown::Sleep).await
}

#[tokio::test(flavor = "multi_thread")]
async fn action_is_dropped_at_destroy_grace_deadline() -> Result<()> {
	assert_action_dropped_at_deadline("destroyDeadline", Shutdown::Destroy).await
}

#[tokio::test(flavor = "multi_thread")]
async fn actions_reply_and_actor_idle_sleeps_after() -> Result<()> {
	let config = ActorConfig {
		sleep_timeout: Duration::from_millis(500),
		..ActorConfig::default()
	};
	let (test, actor) = setup("idle", config).await?;

	assert_eq!(actor.send(Keys).await?, Vec::<String>::new());
	let error = actor
		.send(Fail)
		.await
		.expect_err("fail action should error");
	assert!(
		format!("{error:#}").contains("(core/internal_error)"),
		"{error:#}"
	);

	wait(&gate("idle").shutdown_started, "idle sleep").await;

	test.shutdown().await;
	Ok(())
}
