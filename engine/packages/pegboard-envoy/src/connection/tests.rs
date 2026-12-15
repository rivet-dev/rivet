use futures_util::FutureExt;

use super::*;
use crate::queue::{self, QueueKind, QueuePressure};

fn message_id(message_index: u16) -> p::MessageId {
	p::MessageId {
		gateway_id: [1; 4],
		request_id: [2; 4],
		message_index,
	}
}

#[test]
fn gateway_disconnect_cannot_pass_queued_websocket_frames() -> Result<()> {
	let pressure = Arc::new(QueuePressure::new(Arc::new(rivet_env::TokioClock::new()?)));
	let (socket, mut outbound) = queue::channel(QueueKind::Socket, 1, pressure.clone());
	let (tx, mut pending) = queue::channel(QueueKind::ActorLane, 2, pressure.clone());
	let actor = ActorHandle {
		_admission: crate::admission::ActorHandleBudget::new(1, pressure.clone()).try_admit(0)?,
		tx,
		inbound_tx: queue::channel(QueueKind::ActorInbound, 1, pressure.clone()).0,
		storage_tx: queue::channel(QueueKind::ActorStorage, 1, pressure).0,
		command_turns: Turns::new(),
		epoch: Arc::new(BoundEpoch::default()),
		start_queued: tokio::sync::watch::Sender::new(None),
		started_elsewhere: AtomicU64::new(0),
	};

	// Leave the actor lane full while the socket is writable. The gateway sends
	// the client close and finishes its stream before the lane runs.
	let data = p::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketMessage(p::ToEnvoyWebSocketMessage {
		data: Bytes::from_static(b"last message"),
		binary: false,
	});
	let close = p::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketClose(p::ToEnvoyWebSocketClose {
		code: Some(4001),
		reason: Some("logout".into()),
	});
	let mut expected = Vec::new();
	for (index, kind) in [(1, data), (2, close)] {
		let frame = p::ToEnvoy::ToEnvoyTunnelMessage(p::ToEnvoyTunnelMessage {
			message_id: message_id(index),
			message_kind: kind,
		});
		let payload =
			p::versioned::ToEnvoy::serialize_with_embedded_version(&frame, p::PROTOCOL_VERSION)?;
		let (_, msg) =
			gateway_tunnel_message(payload.into(), ([1; 4], [2; 4]), p::PROTOCOL_VERSION)?;
		let GatewayTunnelMessage::Encoded(payload) = msg else {
			bail!("expected the encoded path");
		};
		expected.push(payload.clone());
		actor
			.recv_encoded_tunnel_msg(payload)
			.now_or_never()
			.context("frame should fit in the lane")??;
	}

	let disconnect = disconnect_gateway(
		&socket,
		Some(&actor),
		message_id(2),
		true,
		"actor".into(),
		7,
	);
	let mut disconnect = std::pin::pin!(disconnect);
	assert!(disconnect.as_mut().now_or_never().is_none());
	assert!(outbound.try_recv().is_none());
	let Some(ActorMsg::EncodedTunnelMessage(data)) = pending.try_recv() else {
		bail!("expected the last message first");
	};
	assert_eq!(data, expected[0]);
	assert!(disconnect.now_or_never().is_some());
	let Some(ActorMsg::EncodedTunnelMessage(close)) = pending.try_recv() else {
		bail!("expected the client close second");
	};
	assert_eq!(close, expected[1]);
	let Some(ActorMsg::TunnelMessage(msg)) = pending.try_recv() else {
		bail!("expected fallback close after the client close");
	};
	assert_eq!(msg.message_id, message_id(3));
	let p::ToEnvoyTunnelMessageKind::ToEnvoyWebSocketClose(close) = msg.message_kind else {
		bail!("expected WebSocket close");
	};
	assert_eq!(close.code, Some(1001));
	assert_eq!(close.reason.as_deref(), Some("gateway disconnected"));
	assert!(outbound.try_recv().is_none());
	Ok(())
}

#[test]
fn gateway_disconnect_does_not_close_a_websocket_before_admission() -> Result<()> {
	let pressure = Arc::new(QueuePressure::new(Arc::new(rivet_env::TokioClock::new()?)));
	let (socket, mut outbound) = queue::channel(QueueKind::Socket, 1, pressure);
	disconnect_gateway(&socket, None, message_id(0), true, "actor".into(), 7)
		.now_or_never()
		.context("disconnect should not block")?;
	assert!(outbound.try_recv().is_none());
	Ok(())
}

#[test]
fn http_abort_still_bypasses_the_actor_lane() -> Result<()> {
	let pressure = Arc::new(QueuePressure::new(Arc::new(rivet_env::TokioClock::new()?)));
	let (socket, mut outbound) = queue::channel(QueueKind::Socket, 1, pressure);
	disconnect_gateway(&socket, None, message_id(4), false, "actor".into(), 7)
		.now_or_never()
		.context("disconnect should not block")?;
	let Some(ToEnvoyFrame::Message(p::ToEnvoy::ToEnvoyTunnelMessage(msg))) = outbound.try_recv()
	else {
		bail!("expected direct HTTP abort");
	};
	assert_eq!(msg.message_id, message_id(5));
	let p::ToEnvoyTunnelMessageKind::ToEnvoyRequestAbort(abort) = msg.message_kind else {
		bail!("expected HTTP abort");
	};
	assert_eq!(abort.actor_id.as_deref(), Some("actor"));
	assert_eq!(abort.actor_generation, Some(7));
	Ok(())
}
