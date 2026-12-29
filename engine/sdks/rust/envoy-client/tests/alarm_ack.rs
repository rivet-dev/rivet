#![cfg(all(not(target_arch = "wasm32"), feature = "native-transport"))]

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use rivet_envoy_client::callbacks::{ActorStopHandle, BoxFuture, EnvoyCallbacks};
use rivet_envoy_client::config::{
	DEFAULT_MAX_QUEUED_REQUESTS_PER_ACTOR, DEFAULT_STOPPED_GENERATION_FLOOR_CAPACITY,
	DEFAULT_STOPPED_GENERATION_FLOOR_TTL, EnvoyConfig, EnvoyConnector, EnvoyStream,
};
use rivet_envoy_client::context::StopStatus;
use rivet_envoy_client::envoy::start_envoy;
use rivet_envoy_client::handle::EnvoyHandle;
use rivet_envoy_protocol as protocol;
use tokio::sync::{Notify, mpsc, oneshot};
use tokio_tungstenite::tungstenite;
use vbare::Versioned;

type ServerWs = tokio_tungstenite::WebSocketStream<tokio::io::DuplexStream>;

/// In-memory `EnvoyConnector` backed by `tokio::io::duplex` so tests drive the real
/// `start_envoy` WebSocket transport deterministically without binding local TCP ports.
struct DuplexConnector {
	online: Arc<AtomicBool>,
	incoming_tx: mpsc::UnboundedSender<tokio::io::DuplexStream>,
}

impl EnvoyConnector for DuplexConnector {
	fn connect(&self, _url: &str) -> BoxFuture<anyhow::Result<EnvoyStream>> {
		let online = self.online.clone();
		let incoming_tx = self.incoming_tx.clone();
		Box::pin(async move {
			if !online.load(Ordering::Acquire) {
				anyhow::bail!("mock engine offline");
			}
			let (client, server) = tokio::io::duplex(256 * 1024);
			incoming_tx
				.send(server)
				.map_err(|_| anyhow::anyhow!("mock engine closed"))?;
			Ok(Box::new(client) as EnvoyStream)
		})
	}
}

async fn accept_envoy_ws(stream: tokio::io::DuplexStream) -> anyhow::Result<ServerWs> {
	let ws = tokio_tungstenite::accept_hdr_async(
		stream,
		|_req: &tungstenite::handshake::server::Request,
		 mut resp: tungstenite::handshake::server::Response| {
			resp.headers_mut().insert(
				"Sec-WebSocket-Protocol",
				tungstenite::http::HeaderValue::from_static("rivet"),
			);
			Ok(resp)
		},
	)
	.await?;
	Ok(ws)
}

async fn send_to_envoy(ws: &mut ServerWs, msg: protocol::ToEnvoy) -> anyhow::Result<()> {
	let bytes = protocol::versioned::ToEnvoy::serialize(&msg, protocol::PROTOCOL_VERSION)?;
	ws.send(tungstenite::Message::Binary(bytes.into())).await?;
	Ok(())
}

async fn recv_from_envoy(ws: &mut ServerWs) -> anyhow::Result<Option<protocol::ToRivet>> {
	loop {
		match ws.next().await {
			Some(Ok(tungstenite::Message::Binary(data))) => {
				let msg =
					protocol::versioned::ToRivet::decode_body(data, protocol::PROTOCOL_VERSION)?;
				return Ok(Some(msg));
			}
			Some(Ok(tungstenite::Message::Close(_))) | None => return Ok(None),
			Some(Ok(_)) => continue,
			Some(Err(error)) => return Err(error.into()),
		}
	}
}

/// Accepts connections from `connect_balanced` (which dials two candidate connections in
/// parallel and closes the unchosen one) and returns the chosen WebSocket after completing
/// the `ToEnvoyPreConnect` -> `ToRivetMetadata` -> `ToEnvoyInit` handshake.
async fn accept_chosen_session(
	incoming_rx: &mut mpsc::UnboundedReceiver<tokio::io::DuplexStream>,
	lost_threshold_ms: i64,
) -> anyhow::Result<ServerWs> {
	let (chosen_tx, mut chosen_rx) = mpsc::unbounded_channel();
	let worker_id = [7u8; 16];
	loop {
		tokio::select! {
			biased;
			Some(ws) = chosen_rx.recv() => return Ok(ws),
			Some(stream) = incoming_rx.recv() => {
				let chosen_tx = chosen_tx.clone();
				tokio::spawn(async move {
					let Ok(mut ws) = accept_envoy_ws(stream).await else {
						return;
					};
					let pre_connect = protocol::ToEnvoy::ToEnvoyPreConnect(
						protocol::ToEnvoyPreConnect {
							worker_id,
							envoy_connections: 0,
						},
					);
					if send_to_envoy(&mut ws, pre_connect).await.is_err() {
						return;
					}
					// Only the chosen connection sends `ToRivetMetadata`; unchosen candidates
					// close with `envoy.unchosen`.
					match recv_from_envoy(&mut ws).await {
						Ok(Some(protocol::ToRivet::ToRivetMetadata(_))) => {
							let init = protocol::ToEnvoy::ToEnvoyInit(protocol::ToEnvoyInit {
								metadata: protocol::ProtocolMetadata {
									envoy_lost_threshold: lost_threshold_ms,
									actor_stop_threshold: 5_000,
									max_response_payload_size: 16 * 1024 * 1024,
									envoy_drain_period: 0,
									alarm_ack_timeout: 30_000,
								},
							});
							if send_to_envoy(&mut ws, init).await.is_ok() {
								let _ = chosen_tx.send(ws);
							}
						}
						_ => {}
					}
				});
			}
			else => anyhow::bail!("mock engine incoming stream ended"),
		}
	}
}

fn start_actor_command(actor_id: &str, generation: u32) -> protocol::ToEnvoy {
	protocol::ToEnvoy::ToEnvoyCommands(vec![protocol::CommandWrapper {
		checkpoint: protocol::ActorCheckpoint {
			actor_id: actor_id.to_owned().into(),
			generation,
			index: 1,
		},
		inner: protocol::Command::CommandStartActor(protocol::CommandStartActor {
			config: protocol::ActorConfig {
				name: "job".to_owned().into(),
				key: Some(actor_id.to_owned().into()),
				create_ts: 1,
				input: None,
			},
			hibernating_requests: Vec::new(),
			preloaded_kv: None,
			fork: None,
		}),
		group: None,
	}])
}

fn stop_actor_command(actor_id: &str, generation: u32, index: i64) -> protocol::ToEnvoy {
	protocol::ToEnvoy::ToEnvoyCommands(vec![protocol::CommandWrapper {
		checkpoint: protocol::ActorCheckpoint {
			actor_id: actor_id.to_owned().into(),
			generation,
			index,
		},
		inner: protocol::Command::CommandStopActor(protocol::CommandStopActor {
			reason: protocol::StopActorReason::SleepIntent,
		}),
		group: None,
	}])
}

struct TestCallbacks {
	on_start: Arc<dyn Fn(EnvoyHandle, String, u32) -> BoxFuture<anyhow::Result<()>> + Send + Sync>,
	stops_seen: Arc<AtomicUsize>,
}

impl TestCallbacks {
	fn simple() -> (Arc<Self>, Arc<Notify>) {
		let started = Arc::new(Notify::new());
		let started_clone = started.clone();
		let callbacks = Arc::new(Self {
			on_start: Arc::new(move |_handle, _actor_id, _gen| {
				let started = started_clone.clone();
				Box::pin(async move {
					started.notify_one();
					Ok(())
				})
			}),
			stops_seen: Arc::new(AtomicUsize::new(0)),
		});
		(callbacks, started)
	}
}

impl EnvoyCallbacks for TestCallbacks {
	fn on_actor_start(
		&self,
		handle: EnvoyHandle,
		actor_id: String,
		generation: u32,
		_config: protocol::ActorConfig,
		_preloaded_kv: Option<protocol::PreloadedKv>,
		_fork: Option<protocol::ActorFork>,
	) -> BoxFuture<anyhow::Result<()>> {
		(self.on_start)(handle, actor_id, generation)
	}

	fn on_actor_stop_with_completion(
		&self,
		_handle: EnvoyHandle,
		_actor_id: String,
		_generation: u32,
		_reason: protocol::StopActorReason,
		stop_handle: ActorStopHandle,
	) -> BoxFuture<anyhow::Result<()>> {
		self.stops_seen.fetch_add(1, Ordering::SeqCst);
		Box::pin(async move {
			stop_handle.complete();
			Ok(())
		})
	}

	fn on_shutdown(&self) {}

	fn fetch(
		&self,
		_handle: EnvoyHandle,
		_actor_id: String,
		_gateway_id: protocol::GatewayId,
		_request_id: protocol::RequestId,
		_request: rivet_envoy_client::config::HttpRequest,
	) -> BoxFuture<anyhow::Result<rivet_envoy_client::config::HttpResponse>> {
		Box::pin(async { anyhow::bail!("unused in test") })
	}

	fn websocket(
		&self,
		_handle: EnvoyHandle,
		_actor_id: String,
		_gateway_id: protocol::GatewayId,
		_request_id: protocol::RequestId,
		_request: rivet_envoy_client::config::HttpRequest,
		_path: String,
		_headers: HashMap<String, String>,
		_is_hibernatable: bool,
		_is_restoring_hibernatable: bool,
		_sender: rivet_envoy_client::config::WebSocketSender,
	) -> BoxFuture<anyhow::Result<rivet_envoy_client::config::WebSocketHandler>> {
		Box::pin(async { anyhow::bail!("unused in test") })
	}

	fn can_hibernate<'a>(
		&'a self,
		_actor_id: &'a str,
		_gateway_id: &'a protocol::GatewayId,
		_request_id: &'a protocol::RequestId,
		_request: &'a rivet_envoy_client::config::HttpRequest,
	) -> rivet_envoy_client::callbacks::BorrowedBoxFuture<'a, anyhow::Result<bool>> {
		Box::pin(async { Ok(false) })
	}
}

fn make_envoy_config(
	connector: Arc<DuplexConnector>,
	callbacks: Arc<dyn EnvoyCallbacks>,
) -> EnvoyConfig {
	EnvoyConfig {
		version: 1,
		endpoint: "http://mock-engine.local:6420".to_owned(),
		token: None,
		namespace: "default".to_owned(),
		pool_name: "default".to_owned(),
		prepopulate_actor_names: HashMap::new(),
		metadata: None,
		not_global: true,
		debug_latency_ms: None,
		stopped_generation_floor_ttl: DEFAULT_STOPPED_GENERATION_FLOOR_TTL,
		stopped_generation_floor_capacity: DEFAULT_STOPPED_GENERATION_FLOOR_CAPACITY,
		max_queued_requests_per_actor: DEFAULT_MAX_QUEUED_REQUESTS_PER_ACTOR,
		callbacks,
		connector: Some(connector),
	}
}

async fn recv_next_event(ws: &mut ServerWs) -> anyhow::Result<protocol::EventWrapper> {
	loop {
		let Some(msg) = recv_from_envoy(ws).await? else {
			anyhow::bail!("envoy closed websocket before sending event");
		};
		if let protocol::ToRivet::ToRivetEvents(mut events) = msg {
			if let Some(event) = events.drain(..).next() {
				return Ok(event);
			}
		}
	}
}

#[tokio::test]
async fn set_alarm_and_watch_ack_resolves_only_after_engine_ack_events() {
	let online = Arc::new(AtomicBool::new(true));
	let (incoming_tx, mut incoming_rx) = mpsc::unbounded_channel();
	let connector = Arc::new(DuplexConnector {
		online,
		incoming_tx,
	});
	let (callbacks, started) = TestCallbacks::simple();

	let engine_task = tokio::spawn(async move {
		accept_chosen_session(&mut incoming_rx, 2_000)
			.await
			.expect("handshake")
	});

	let handle = start_envoy(make_envoy_config(connector, callbacks))
		.await
		.expect("start envoy");
	let mut ws = engine_task.await.expect("engine handshake task");

	send_to_envoy(&mut ws, start_actor_command("actor-1", 1))
		.await
		.expect("send start");
	started.notified().await;

	// Consume and acknowledge ActorStateRunning.
	let running_event = recv_next_event(&mut ws).await.expect("running event");
	assert!(matches!(
		running_event.inner,
		protocol::Event::EventActorStateUpdate(protocol::EventActorStateUpdate {
			state: protocol::ActorState::ActorStateRunning
		})
	));
	send_to_envoy(
		&mut ws,
		protocol::ToEnvoy::ToEnvoyAckEvents(protocol::ToEnvoyAckEvents {
			last_event_checkpoints: vec![running_event.checkpoint],
		}),
	)
	.await
	.expect("ack running");

	let (queued_tx, queued_rx) = oneshot::channel();
	let mut delivery_rx = handle.set_alarm_and_watch_ack(
		"actor-1".to_owned(),
		Some(123_456),
		Some(1),
		Some(queued_tx),
	);

	// Local queue ordering fires promptly, and the wire event arrives at the engine.
	tokio::time::timeout(Duration::from_secs(2), queued_rx)
		.await
		.expect("queued ack timeout")
		.expect("queued ack");
	let alarm_event = recv_next_event(&mut ws).await.expect("alarm event");
	assert!(matches!(
		alarm_event.inner,
		protocol::Event::EventActorSetAlarm(protocol::EventActorSetAlarm {
			alarm_ts: Some(123_456)
		})
	));

	// Delivery confirmation MUST stay pending until the engine sends `ToEnvoyAckEvents`.
	assert!(
		tokio::time::timeout(Duration::from_millis(50), &mut delivery_rx)
			.await
			.is_err(),
		"delivery_rx must not resolve before ToEnvoyAckEvents arrives"
	);

	send_to_envoy(
		&mut ws,
		protocol::ToEnvoy::ToEnvoyAckEvents(protocol::ToEnvoyAckEvents {
			last_event_checkpoints: vec![alarm_event.checkpoint],
		}),
	)
	.await
	.expect("ack alarm");

	tokio::time::timeout(Duration::from_secs(2), delivery_rx)
		.await
		.expect("delivery ack timeout")
		.expect("delivery channel open")
		.expect("engine acknowledged alarm");

	handle.shutdown_and_wait(true).await;
}

#[tokio::test]
async fn set_alarm_and_watch_ack_fails_when_engine_outage_exceeds_node_lost_threshold() {
	let online = Arc::new(AtomicBool::new(true));
	let (incoming_tx, mut incoming_rx) = mpsc::unbounded_channel();
	let connector = Arc::new(DuplexConnector {
		online: online.clone(),
		incoming_tx,
	});
	let (callbacks, started) = TestCallbacks::simple();

	let engine_task = tokio::spawn(async move {
		accept_chosen_session(&mut incoming_rx, 150)
			.await
			.expect("handshake")
	});

	let handle = start_envoy(make_envoy_config(connector, callbacks))
		.await
		.expect("start envoy");
	let mut ws = engine_task.await.expect("engine handshake task");

	send_to_envoy(&mut ws, start_actor_command("actor-lost", 1))
		.await
		.expect("send start");
	started.notified().await;
	let running_event = recv_next_event(&mut ws).await.expect("running event");
	send_to_envoy(
		&mut ws,
		protocol::ToEnvoy::ToEnvoyAckEvents(protocol::ToEnvoyAckEvents {
			last_event_checkpoints: vec![running_event.checkpoint],
		}),
	)
	.await
	.expect("ack running");

	let delivery_rx =
		handle.set_alarm_and_watch_ack("actor-lost".to_owned(), Some(999_999), Some(1), None);
	let alarm_event = recv_next_event(&mut ws).await.expect("alarm event");
	assert!(matches!(
		alarm_event.inner,
		protocol::Event::EventActorSetAlarm(protocol::EventActorSetAlarm {
			alarm_ts: Some(999_999)
		})
	));

	// Simulate engine SIGKILL before committing EventActorSetAlarm and outage > node_lost_threshold.
	online.store(false, Ordering::Release);
	drop(ws);

	let result = tokio::time::timeout(Duration::from_secs(3), delivery_rx)
		.await
		.expect("delivery_rx must unblock when envoy loses actors")
		.expect("delivery_tx sends explicit error");
	assert!(
		result.is_err(),
		"unacknowledged alarm must fail when envoy ends as Lost after node_lost_threshold"
	);

	tokio::time::timeout(Duration::from_secs(3), handle.wait_stopped())
		.await
		.expect("envoy must stop");
	assert_eq!(handle.stop_status(), StopStatus::Lost);
}

#[tokio::test]
async fn set_alarm_and_watch_ack_succeeds_after_reconnect_within_node_lost_threshold() {
	let online = Arc::new(AtomicBool::new(true));
	let (incoming_tx, mut incoming_rx) = mpsc::unbounded_channel();
	let connector = Arc::new(DuplexConnector {
		online: online.clone(),
		incoming_tx,
	});
	let (callbacks, started) = TestCallbacks::simple();

	let (first_ws_tx, first_ws_rx) = oneshot::channel();
	let (replayed_tx, replayed_rx) = oneshot::channel();
	let engine_task = tokio::spawn(async move {
		let mut ws1 = accept_chosen_session(&mut incoming_rx, 4_000)
			.await
			.expect("first handshake");
		send_to_envoy(&mut ws1, start_actor_command("actor-reconnect", 1))
			.await
			.expect("send start");
		let running = recv_next_event(&mut ws1).await.expect("running");
		send_to_envoy(
			&mut ws1,
			protocol::ToEnvoy::ToEnvoyAckEvents(protocol::ToEnvoyAckEvents {
				last_event_checkpoints: vec![running.checkpoint],
			}),
		)
		.await
		.expect("ack running");
		let _ = first_ws_tx.send(());

		// Receive the first EventActorSetAlarm and drop the socket WITHOUT acknowledging.
		let first_alarm = recv_next_event(&mut ws1).await.expect("first alarm");
		assert!(matches!(
			first_alarm.inner,
			protocol::Event::EventActorSetAlarm(protocol::EventActorSetAlarm {
				alarm_ts: Some(555_555)
			})
		));
		drop(ws1);

		// Engine comes back well within `envoy_lost_threshold`: envoy reconnects under the
		// same key and replays unacknowledged events.
		let mut ws2 = accept_chosen_session(&mut incoming_rx, 4_000)
			.await
			.expect("reconnect handshake");
		let replayed = recv_next_event(&mut ws2).await.expect("replayed alarm");
		assert!(matches!(
			replayed.inner,
			protocol::Event::EventActorSetAlarm(protocol::EventActorSetAlarm {
				alarm_ts: Some(555_555)
			})
		));
		send_to_envoy(
			&mut ws2,
			protocol::ToEnvoy::ToEnvoyAckEvents(protocol::ToEnvoyAckEvents {
				last_event_checkpoints: vec![replayed.checkpoint],
			}),
		)
		.await
		.expect("ack replayed alarm");
		let _ = replayed_tx.send(());
		ws2
	});

	let handle = start_envoy(make_envoy_config(connector, callbacks))
		.await
		.expect("start envoy");
	started.notified().await;
	first_ws_rx.await.expect("first session ready");

	let delivery_rx =
		handle.set_alarm_and_watch_ack("actor-reconnect".to_owned(), Some(555_555), Some(1), None);

	tokio::time::timeout(Duration::from_secs(5), delivery_rx)
		.await
		.expect("delivery_rx timeout after reconnect")
		.expect("delivery channel open")
		.expect("replayed alarm acknowledged by engine");
	replayed_rx.await.expect("engine replayed and acked");

	handle.shutdown_and_wait(true).await;
	let _ws2 = engine_task.await.expect("engine task");
}

#[tokio::test]
async fn set_alarm_and_watch_ack_during_on_actor_start_does_not_deadlock() {
	let online = Arc::new(AtomicBool::new(true));
	let (incoming_tx, mut incoming_rx) = mpsc::unbounded_channel();
	let connector = Arc::new(DuplexConnector {
		online,
		incoming_tx,
	});
	let startup_alarm_confirmed = Arc::new(AtomicBool::new(false));
	let startup_alarm_confirmed_clone = startup_alarm_confirmed.clone();
	let stops_seen = Arc::new(AtomicUsize::new(0));
	let observed_order: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));

	let callbacks = Arc::new(TestCallbacks {
		on_start: Arc::new(move |handle, actor_id, generation| {
			let confirmed = startup_alarm_confirmed_clone.clone();
			Box::pin(async move {
				let delivery_rx =
					handle.set_alarm_and_watch_ack(actor_id, Some(777_777), Some(generation), None);
				delivery_rx.await??;
				confirmed.store(true, Ordering::Release);
				Ok(())
			})
		}),
		stops_seen: stops_seen.clone(),
	});

	let engine_task = tokio::spawn(async move {
		accept_chosen_session(&mut incoming_rx, 2_000)
			.await
			.expect("handshake")
	});

	let handle = start_envoy(make_envoy_config(connector, callbacks))
		.await
		.expect("start envoy");
	let mut ws = engine_task.await.expect("engine handshake task");

	send_to_envoy(&mut ws, start_actor_command("actor-startup", 1))
		.await
		.expect("send start");

	// EventActorSetAlarm from inside `on_actor_start` MUST arrive BEFORE ActorStateRunning.
	let first_event = tokio::time::timeout(Duration::from_secs(2), recv_next_event(&mut ws))
		.await
		.expect("alarm event during startup must not deadlock")
		.expect("first event");
	assert!(matches!(
		first_event.inner,
		protocol::Event::EventActorSetAlarm(protocol::EventActorSetAlarm {
			alarm_ts: Some(777_777)
		})
	));
	observed_order.lock().unwrap().push("set_alarm");

	// Queue a Stop command while `on_actor_start` is still waiting on the alarm ACK so we
	// verify non-alarm ToActor messages remain FIFO-buffered until startup finishes.
	send_to_envoy(&mut ws, stop_actor_command("actor-startup", 1, 2))
		.await
		.expect("send stop during start");
	tokio::time::sleep(Duration::from_millis(30)).await;
	assert_eq!(
		stops_seen.load(Ordering::SeqCst),
		0,
		"stop command must remain buffered until on_actor_start returns"
	);

	// Acknowledge the startup alarm -> unblocks `on_actor_start` -> sends Running -> then Stop runs.
	send_to_envoy(
		&mut ws,
		protocol::ToEnvoy::ToEnvoyAckEvents(protocol::ToEnvoyAckEvents {
			last_event_checkpoints: vec![first_event.checkpoint],
		}),
	)
	.await
	.expect("ack startup alarm");

	let second_event = tokio::time::timeout(Duration::from_secs(2), recv_next_event(&mut ws))
		.await
		.expect("running event after startup")
		.expect("second event");
	assert!(matches!(
		second_event.inner,
		protocol::Event::EventActorStateUpdate(protocol::EventActorStateUpdate {
			state: protocol::ActorState::ActorStateRunning
		})
	));
	observed_order.lock().unwrap().push("running");

	let third_event = tokio::time::timeout(Duration::from_secs(2), recv_next_event(&mut ws))
		.await
		.expect("stopped event from buffered stop")
		.expect("third event");
	assert!(matches!(
		third_event.inner,
		protocol::Event::EventActorStateUpdate(protocol::EventActorStateUpdate {
			state: protocol::ActorState::ActorStateStopped(_)
		})
	));
	observed_order.lock().unwrap().push("stopped");

	assert!(startup_alarm_confirmed.load(Ordering::Acquire));
	assert_eq!(stops_seen.load(Ordering::SeqCst), 1);
	assert_eq!(
		*observed_order.lock().unwrap(),
		vec!["set_alarm", "running", "stopped"]
	);

	handle.shutdown_and_wait(true).await;
}
