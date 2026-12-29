//! The envoy a serverful registry currently serves through, from before it first connects,
//! including replacements after a lost connection.

use std::sync::Arc;

use tokio::sync::watch;

use super::CoreEnvoyHandle;

#[derive(Clone)]
enum ServingEnvoyState {
	Pending,
	Serving(CoreEnvoyHandle),
	Closed,
}

#[derive(Clone)]
pub struct ServingEnvoy {
	state: Arc<watch::Sender<ServingEnvoyState>>,
}

impl Default for ServingEnvoy {
	fn default() -> Self {
		Self {
			state: Arc::new(watch::Sender::new(ServingEnvoyState::Pending)),
		}
	}
}

impl ServingEnvoy {
	pub fn attach(&self, handle: CoreEnvoyHandle) {
		self.state.send_replace(ServingEnvoyState::Serving(handle));
	}

	/// Mark that the registry will not serve through an envoy again.
	pub fn close(&self) {
		self.state.send_replace(ServingEnvoyState::Closed);
	}

	pub fn current(&self) -> Option<CoreEnvoyHandle> {
		match &*self.state.borrow() {
			ServingEnvoyState::Serving(handle) => Some(handle.clone()),
			ServingEnvoyState::Pending | ServingEnvoyState::Closed => None,
		}
	}

	/// The current node key, known before the envoy connects. It changes when a fresh envoy
	/// replaces a lost one. `None` while no envoy is attached or the attached envoy has stopped.
	pub fn node_key(&self) -> Option<String> {
		self.current()
			.filter(|handle| !handle.is_stopped())
			.map(|handle| handle.node_key().to_owned())
	}

	pub fn node_key_changes(&self) -> NodeKeyChanges {
		NodeKeyChanges {
			state: self.state.subscribe(),
			last: None,
		}
	}

	/// Zero while no envoy is attached or the attached envoy has stopped.
	pub fn active_actor_count(&self) -> usize {
		match self.current() {
			Some(handle) if !handle.is_stopped() => handle.status().active_actor_count,
			Some(_) | None => 0,
		}
	}

	pub fn active_actor_count_changes(&self) -> ActiveActorCountChanges {
		ActiveActorCountChanges {
			state: self.state.subscribe(),
			last: None,
		}
	}
}

/// The node keys a registry serves under, one after another.
pub struct NodeKeyChanges {
	state: watch::Receiver<ServingEnvoyState>,
	last: Option<String>,
}

impl NodeKeyChanges {
	/// Resolve with the next node key, starting with the current one. The gap between losing a
	/// node and its replacement yields nothing, so the last key yielded is always the newest.
	/// Returns `None` once the registry closes.
	pub async fn next(&mut self) -> Option<String> {
		loop {
			let state = self.state.borrow_and_update().clone();
			match state {
				ServingEnvoyState::Pending => {}
				ServingEnvoyState::Closed => return None,
				ServingEnvoyState::Serving(handle) => {
					if self.last.as_deref() != Some(handle.node_key()) {
						let key = handle.node_key().to_owned();
						self.last = Some(key.clone());
						return Some(key);
					}
				}
			}
			self.state.changed().await.ok()?;
		}
	}
}

pub struct ActiveActorCountChanges {
	state: watch::Receiver<ServingEnvoyState>,
	last: Option<usize>,
}

impl ActiveActorCountChanges {
	/// Resolve with the next distinct count, starting with the current one. Counts zero while
	/// no envoy is attached or the attached envoy has stopped. Returns `None` once the
	/// registry closes.
	pub async fn next(&mut self) -> Option<usize> {
		loop {
			let state = self.state.borrow_and_update().clone();
			let handle = match state {
				ServingEnvoyState::Pending => {
					if let Some(zero) = self.zero() {
						return Some(zero);
					}
					if self.state.changed().await.is_err() {
						return self.zero();
					}
					continue;
				}
				ServingEnvoyState::Closed => return self.zero(),
				ServingEnvoyState::Serving(handle) => handle,
			};

			tokio::select! {
				count = handle.wait_active_actor_count_change(self.last) => match count {
					Some(count) => {
						self.last = Some(count);
						return Some(count);
					}
					None => {
						if let Some(zero) = self.zero() {
							return Some(zero);
						}
						if self.state.changed().await.is_err() {
							return self.zero();
						}
					}
				},
				changed = self.state.changed() => {
					if changed.is_err() {
						return self.zero();
					}
				}
			}
		}
	}

	/// Yields zero unless zero was the last count yielded.
	fn zero(&mut self) -> Option<usize> {
		if self.last == Some(0) {
			return None;
		}
		self.last = Some(0);
		Some(0)
	}
}
