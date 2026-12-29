use rivet_envoy_protocol as protocol;
use tokio::sync::oneshot;

use crate::connection::ws_send;
use crate::deadlines::DeadlineKey;
use crate::envoy::EnvoyContext;
use crate::stringify::stringify_event_wrapper;

pub(crate) const TERMINAL_EVENT_RETENTION: std::time::Duration =
	std::time::Duration::from_secs(60 * 60);

/// Waits for the engine to acknowledge an actor event checkpoint via `ToEnvoyAckEvents`.
pub struct EventAckWaiter {
	pub checkpoint_index: i64,
	pub tx: oneshot::Sender<anyhow::Result<()>>,
}

/// An actor event paired with an optional waiter for engine acknowledgement of its checkpoint.
pub struct OutgoingEvent {
	pub event: protocol::EventWrapper,
	pub delivery_tx: Option<oneshot::Sender<anyhow::Result<()>>>,
}

impl OutgoingEvent {
	pub fn new(event: protocol::EventWrapper) -> Self {
		Self {
			event,
			delivery_tx: None,
		}
	}

	pub fn with_delivery_ack(
		event: protocol::EventWrapper,
		delivery_tx: Option<oneshot::Sender<anyhow::Result<()>>>,
	) -> Self {
		Self { event, delivery_tx }
	}
}

pub async fn handle_send_events(ctx: &mut EnvoyContext, outgoing: Vec<OutgoingEvent>) {
	tracing::info!(event_count = outgoing.len(), "sending events");
	let mut events = Vec::with_capacity(outgoing.len());

	for OutgoingEvent { event, delivery_tx } in outgoing {
		tracing::info!(event = %stringify_event_wrapper(&event), "sending event");
		let actor_id = event.checkpoint.actor_id.to_string();
		let generation = event.checkpoint.generation;
		let checkpoint_index = event.checkpoint.index;
		let pending = ctx
			.pending_events
			.entry((actor_id.clone(), generation))
			.or_default();
		pending.events.push(event.clone());
		if let Some(tx) = delivery_tx {
			pending.ack_waiters.push(EventAckWaiter {
				checkpoint_index,
				tx,
			});
		}
		if let protocol::Event::EventActorStateUpdate(update) = &event.inner {
			match &update.state {
				protocol::ActorState::ActorStateRunning => {
					if let Some(actor) = ctx.get_actor_entry_mut(&actor_id, generation) {
						actor.mark_running();
					}
				}
				protocol::ActorState::ActorStateStopped(_) => {
					retire(ctx, &actor_id, generation);
					// A failed start stops without a stop command from the engine. Removing
					// the hosted generation also keeps a floor that drops a resent start.
					if ctx.get_actor_entry_mut(&actor_id, generation).is_some() {
						ctx.remove_actor(&actor_id, generation);
					}
				}
			}
		}
		events.push(event);
	}

	// Send if connected
	ws_send(&ctx.shared, protocol::ToRivet::ToRivetEvents(events)).await;
}

pub fn handle_ack_events(ctx: &mut EnvoyContext, ack: protocol::ToEnvoyAckEvents) {
	for checkpoint in &ack.last_event_checkpoints {
		let key = (checkpoint.actor_id.to_string(), checkpoint.generation);
		if let Some(pending) = ctx.pending_events.get_mut(&key) {
			pending
				.events
				.retain(|event| event.checkpoint.index > checkpoint.index);
			resolve_acked_waiters(&mut pending.ack_waiters, checkpoint.index);
			if pending.events.is_empty() {
				ctx.pending_events.remove(&key);
				ctx.deadlines
					.cancel(&DeadlineKey::TerminalEvents(key.0, key.1));
			}
		}
	}
	if ctx.pending_events.is_empty() {
		for waiter in ctx.pending_events_ack_waiters.drain(..) {
			let _ = waiter.send(());
		}
	}
}

fn resolve_acked_waiters(waiters: &mut Vec<EventAckWaiter>, acked_index: i64) {
	let mut remaining = Vec::with_capacity(waiters.len());
	for waiter in waiters.drain(..) {
		if waiter.checkpoint_index <= acked_index {
			let _ = waiter.tx.send(Ok(()));
		} else {
			remaining.push(waiter);
		}
	}
	*waiters = remaining;
}

/// Fails every pending per-event acknowledgement waiter when the envoy loses its actors or
/// shuts down before the engine acknowledges those events.
pub(crate) fn fail_all_event_ack_waiters(
	ctx: &mut EnvoyContext,
	make_error: impl Fn() -> anyhow::Error,
) {
	for pending in ctx.pending_events.values_mut() {
		for waiter in pending.ack_waiters.drain(..) {
			let _ = waiter.tx.send(Err(make_error()));
		}
	}
}

/// Marks a generation's unacknowledged events retired, keeping them for replay until
/// `TERMINAL_EVENT_RETENTION` passes. Called when the generation stops or leaves this
/// Envoy; the first call fixes the retirement time.
pub(crate) fn retire(ctx: &mut EnvoyContext, actor_id: &str, generation: u32) {
	let key = (actor_id.to_owned(), generation);
	let Some(pending) = ctx.pending_events.get_mut(&key) else {
		return;
	};
	if pending.retired_at.is_some() {
		return;
	}
	let now = crate::time::Instant::now();
	pending.retired_at = Some(now);
	ctx.deadlines.schedule(
		DeadlineKey::TerminalEvents(key.0, key.1),
		now + TERMINAL_EVENT_RETENTION,
	);
}

/// Discards a retired generation's events once their retention passed without an ack.
pub(crate) fn expire_terminal_events(
	ctx: &mut EnvoyContext,
	actor_id: String,
	generation: u32,
	now: crate::time::Instant,
) {
	// A drain must finish by acknowledgement or its own deadline, never by silently
	// discarding a report whose normal replay retention happens to expire meanwhile.
	if ctx.shutdown.is_draining() {
		return;
	}
	let key = (actor_id, generation);
	let Some(retired_at) = ctx
		.pending_events
		.get(&key)
		.and_then(|pending| pending.retired_at)
	else {
		return;
	};
	if now.saturating_duration_since(retired_at) < TERMINAL_EVENT_RETENTION {
		ctx.deadlines.schedule(
			DeadlineKey::TerminalEvents(key.0, key.1),
			retired_at + TERMINAL_EVENT_RETENTION,
		);
		return;
	}
	if let Some(mut pending) = ctx.pending_events.remove(&key) {
		for waiter in pending.ack_waiters.drain(..) {
			let _ = waiter.tx.send(Err(anyhow::anyhow!(
				"actor events expired before engine acknowledgement"
			)));
		}
	}
	tracing::warn!(
		actor_id = %key.0,
		generation = key.1,
		"discarded expired terminal actor events"
	);
}

pub async fn resend_unacknowledged_events(ctx: &mut EnvoyContext) {
	crate::deadlines::expire_due(ctx);
	let mut events: Vec<protocol::EventWrapper> = Vec::new();

	for pending in ctx.pending_events.values() {
		events.extend(pending.events.iter().cloned());
	}

	if events.is_empty() {
		return;
	}

	tracing::info!(count = events.len(), "resending unacknowledged events");
	for event in &events {
		tracing::info!(event = %stringify_event_wrapper(event), "resending event");
	}

	ws_send(&ctx.shared, protocol::ToRivet::ToRivetEvents(events)).await;
}
