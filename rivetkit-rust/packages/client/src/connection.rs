use anyhow::Result;
#[cfg(not(target_arch = "wasm32"))]
use futures_util::future::BoxFuture;
#[cfg(target_arch = "wasm32")]
use futures_util::future::LocalBoxFuture;
use futures_util::FutureExt;
use parking_lot::Mutex as SyncMutex;
use scc::{hash_map::Entry as SccEntry, HashMap as SccHashMap};
use serde_json::Value;
use std::fmt::{Debug, Display};
use std::ops::Deref;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::sync::{broadcast, oneshot, watch, Mutex};

use crate::{
	backoff::Backoff,
	drivers::*,
	protocol::{query::ActorQuery, *},
	remote_manager::RemoteManager,
	runtime, EncodingKind, TransportKind,
};
use tracing::debug;

type RpcResponse = Result<to_client::ActionResponse, to_client::Error>;

/// An action call waiting for its reply.
struct InFlightRpc {
	tx: oneshot::Sender<RpcResponse>,
	/// Whether the action went out on the current socket. A reconnect opens a new connection on
	/// the actor, so a sent action never gets a reply after its socket closes.
	sent: bool,
}
#[cfg(not(target_arch = "wasm32"))]
type EventCallback = dyn Fn(Event) + Send + Sync;
#[cfg(target_arch = "wasm32")]
type EventCallback = dyn Fn(Event);
#[cfg(not(target_arch = "wasm32"))]
type VoidCallback = dyn Fn() + Send + Sync;
#[cfg(target_arch = "wasm32")]
type VoidCallback = dyn Fn();
#[cfg(not(target_arch = "wasm32"))]
type ErrorCallback = dyn Fn(&str) + Send + Sync;
#[cfg(target_arch = "wasm32")]
type ErrorCallback = dyn Fn(&str);
#[cfg(not(target_arch = "wasm32"))]
type StatusCallback = dyn Fn(ConnectionStatus) + Send + Sync;
#[cfg(target_arch = "wasm32")]
type StatusCallback = dyn Fn(ConnectionStatus);
#[cfg(not(target_arch = "wasm32"))]
pub(crate) type ParamsCallback = dyn Fn() -> BoxFuture<'static, Result<Value>> + Send + Sync;
#[cfg(target_arch = "wasm32")]
pub(crate) type ParamsCallback = dyn Fn() -> LocalBoxFuture<'static, Result<Value>>;

/// Where a connection gets the params it sends on each dial.
pub(crate) enum ConnParams {
	/// The same params on every dial.
	Static(Option<Value>),
	/// Params from a callback that runs before every dial, so they can carry a fresh token.
	Callback(Box<ParamsCallback>),
}

#[derive(Debug, Clone)]
pub struct Event {
	pub name: String,
	pub args: Vec<Value>,
	pub raw_args: Vec<u8>,
}

struct EventSubscription {
	id: u64,
	callback: Box<EventCallback>,
}

#[derive(Clone)]
pub struct SubscriptionHandle {
	inner: Arc<SubscriptionHandleInner>,
}

struct SubscriptionHandleInner {
	conn: Weak<ActorConnectionInner>,
	event_name: String,
	id: u64,
	active: AtomicBool,
}

impl SubscriptionHandle {
	fn new(conn: &Arc<ActorConnectionInner>, event_name: String, id: u64) -> Self {
		Self {
			inner: Arc::new(SubscriptionHandleInner {
				conn: Arc::downgrade(conn),
				event_name,
				id,
				active: AtomicBool::new(true),
			}),
		}
	}

	pub async fn unsubscribe(&self) {
		if !self.inner.active.swap(false, Ordering::SeqCst) {
			return;
		}

		let Some(conn) = self.inner.conn.upgrade() else {
			return;
		};

		conn.remove_event_subscription(&self.inner.event_name, self.inner.id)
			.await;
	}
}

struct SendMsgOpts {
	ephemeral: bool,
}

impl Default for SendMsgOpts {
	fn default() -> Self {
		Self { ephemeral: false }
	}
}

type WatchPair = (watch::Sender<bool>, watch::Receiver<bool>);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionStatus {
	Idle,
	Connecting,
	Connected,
	Disconnected,
}

pub type ActorConnection = Arc<ActorConnectionInner>;

struct ConnectionAttempt {
	did_open: bool,
	task_end_reason: DriverStopReason,
}

pub struct ActorConnectionInner {
	remote_manager: RemoteManager,
	transport_kind: TransportKind,
	encoding_kind: EncodingKind,
	query: ActorQuery,
	parameters: ConnParams,

	driver: Mutex<Option<DriverHandle>>,
	msg_queue: Mutex<Vec<Arc<to_server::ToServer>>>,

	rpc_counter: AtomicU64,
	event_subscription_counter: AtomicU64,
	in_flight_rpcs: SccHashMap<u64, InFlightRpc>,

	event_subscriptions: SccHashMap<String, Vec<Arc<EventSubscription>>>,
	on_open_callbacks: Mutex<Vec<Box<VoidCallback>>>,
	on_close_callbacks: Mutex<Vec<Box<VoidCallback>>>,
	on_error_callbacks: Mutex<Vec<Box<ErrorCallback>>>,
	on_status_change_callbacks: Mutex<Vec<Box<StatusCallback>>>,

	// Connection info for reconnection
	actor_id: Mutex<Option<String>>,
	connection_id: Mutex<Option<String>>,
	connection_token: Mutex<Option<String>>,

	dc_watch: WatchPair,
	stop_error: Mutex<Option<StopError>>,
	status_watch: (
		watch::Sender<ConnectionStatus>,
		watch::Receiver<ConnectionStatus>,
	),
	disconnection_rx: Mutex<Option<oneshot::Receiver<()>>>,
}

impl ActorConnectionInner {
	pub(crate) fn new(
		remote_manager: RemoteManager,
		query: ActorQuery,
		transport_kind: TransportKind,
		encoding_kind: EncodingKind,
		parameters: ConnParams,
	) -> ActorConnection {
		Arc::new(Self {
			remote_manager,
			transport_kind,
			encoding_kind,
			query,
			parameters,
			driver: Mutex::new(None),
			msg_queue: Mutex::new(Vec::new()),
			rpc_counter: AtomicU64::new(0),
			event_subscription_counter: AtomicU64::new(0),
			in_flight_rpcs: SccHashMap::new(),
			event_subscriptions: SccHashMap::new(),
			on_open_callbacks: Mutex::new(Vec::new()),
			on_close_callbacks: Mutex::new(Vec::new()),
			on_error_callbacks: Mutex::new(Vec::new()),
			on_status_change_callbacks: Mutex::new(Vec::new()),
			actor_id: Mutex::new(None),
			connection_id: Mutex::new(None),
			connection_token: Mutex::new(None),
			dc_watch: watch::channel(false),
			stop_error: Mutex::new(None),
			status_watch: watch::channel(ConnectionStatus::Idle),
			disconnection_rx: Mutex::new(None),
		})
	}

	fn is_disconnecting(self: &Arc<Self>) -> bool {
		*self.dc_watch.1.borrow() == true
	}

	async fn resolve_params(&self) -> Result<Option<Value>> {
		match &self.parameters {
			ConnParams::Static(params) => Ok(params.clone()),
			// on_error receives only the top-level message, so it carries the cause too.
			ConnParams::Callback(get_params) => get_params().await.map(Some).map_err(|error| {
				anyhow::anyhow!(
					"client.get_params_failed: Failed to resolve connection params: {error:#}"
				)
			}),
		}
	}

	async fn dial(self: &Arc<Self>) -> Result<DriverConnection> {
		let parameters = self.resolve_params().await?;

		// Get connection info for reconnection
		let conn_id = self.connection_id.lock().await.clone();
		let conn_token = self.connection_token.lock().await.clone();

		connect_driver(
			self.transport_kind,
			DriverConnectArgs {
				remote_manager: self.remote_manager.clone(),
				query: self.query.clone(),
				encoding_kind: self.encoding_kind,
				parameters,
				conn_id,
				conn_token,
			},
		)
		.await
	}

	async fn try_connect(self: &Arc<Self>) -> ConnectionAttempt {
		let aborted = ConnectionAttempt {
			did_open: false,
			task_end_reason: DriverStopReason::UserAborted,
		};

		self.set_status(ConnectionStatus::Connecting).await;

		// Race the dial against disconnect(). Dropping the dial future closes its socket, so a
		// dial that disconnect() cancels can never open later.
		let mut dc_rx = self.dc_watch.0.subscribe();
		// Check the stop first, so a stop that is already requested never runs the params
		// callback.
		let dial_result = tokio::select! {
			biased;
			// Drop the watch guard here so it is not held across the await below.
			_ = async { dc_rx.wait_for(|disconnecting| *disconnecting).await.ok(); } => {
				debug!("dial cancelled by disconnect");
				self.set_status(ConnectionStatus::Disconnected).await;
				return aborted;
			}
			result = self.dial() => result,
		};

		let (driver, mut recver, task) = match dial_result {
			Ok(value) => value,
			Err(error) => {
				// A stop that landed while the dial ran discards its result.
				if self.is_disconnecting() {
					self.set_status(ConnectionStatus::Disconnected).await;
					return aborted;
				}
				let message = error.to_string();
				let callbacks = self.on_error_callbacks.lock().await;
				for callback in callbacks.iter() {
					// Check again before each listener: an earlier one may have disconnected.
					if self.is_disconnecting() {
						break;
					}
					callback(&message);
				}
				drop(callbacks);
				self.set_status(ConnectionStatus::Disconnected).await;
				return ConnectionAttempt {
					did_open: false,
					task_end_reason: DriverStopReason::TaskError,
				};
			}
		};

		{
			let mut my_driver = self.driver.lock().await;
			// disconnect() sets the flag before it takes this lock. Either it finds the driver
			// stored here and closes it, or this check sees the flag and closes it, never both.
			if self.is_disconnecting() {
				drop(my_driver);
				// An abort only requests cancellation. Wait for the socket task to exit, so the
				// socket is closed before disconnect() returns.
				driver.disconnect();
				let _ = task.await;
				self.set_status(ConnectionStatus::Disconnected).await;
				return aborted;
			}
			*my_driver = Some(driver);
		}

		let mut task_end_reason = task.map(|res| match res {
			Ok(a) => a,
			Err(task_err) => {
				if task_err.is_cancelled() {
					debug!("Connection task was cancelled");
					DriverStopReason::UserAborted
				} else {
					DriverStopReason::TaskError
				}
			}
		});

		let mut did_connection_open = false;

		// spawn listener for rpcs
		let task_end_reason = loop {
			tokio::select! {
				reason = &mut task_end_reason => {
					debug!("Connection closed: {:?}", reason);

					break reason;
				},
				msg = recver.recv() => {
					// If the sender is dropped, break the loop
					let Some(msg) = msg else {
						// break DriverStopReason::ServerDisconnect;
						continue;
					};

					if let to_client::ToClientBody::Init(_) = &msg.body {
						did_connection_open = true;
					}

					self.on_message(msg).await;
				}
			}
		};

		'destroy_driver: {
			debug!("Destroying driver");
			let mut d_guard = self.driver.lock().await;
			let Some(d) = d_guard.take() else {
				// We destroyed the driver already,
				// e.g. .disconnect() was called
				break 'destroy_driver;
			};

			d.disconnect();

			// Fail the actions sent on this socket, because no reply can reach them now. Queued
			// actions stay queued for the next socket. Holding the driver lock orders this after
			// every send on this socket.
			self.in_flight_rpcs.retain_async(|_, rpc| !rpc.sent).await;
		}

		self.set_status(ConnectionStatus::Disconnected).await;
		self.emit_close().await;

		ConnectionAttempt {
			did_open: did_connection_open,
			task_end_reason,
		}
	}

	async fn handle_open(self: &Arc<Self>, init: &to_client::Init) {
		debug!("Connected to server: {:?}", init);

		// Store connection info for reconnection
		*self.actor_id.lock().await = Some(init.actor_id.clone());
		*self.connection_id.lock().await = Some(init.connection_id.clone());
		*self.connection_token.lock().await = init.connection_token.clone();
		self.set_status(ConnectionStatus::Connected).await;
		self.emit_open().await;

		let mut event_names = Vec::new();
		self.event_subscriptions
			.iter_async(|event_name, _| {
				event_names.push(event_name.clone());
				true
			})
			.await;
		for event_name in event_names {
			self.send_subscription(event_name.clone(), true).await;
		}

		// Flush message queue. Take the messages out first: send_msg() requeues a message that
		// fails to send, which needs the same lock.
		let queued = std::mem::take(&mut *self.msg_queue.lock().await);
		for msg in queued {
			if self.drop_if_abandoned(&msg).await {
				continue;
			}
			// If its in the queue, it isn't ephemeral, so we pass
			// default SendMsgOpts
			self.send_msg(msg, SendMsgOpts::default()).await;
		}
	}

	/// Removes the in-flight entry of a queued action whose caller dropped its `action` future,
	/// and returns whether it did. The actor never sees a queued action, so the flush drops it
	/// instead of running an action nobody waits for.
	async fn drop_if_abandoned(self: &Arc<Self>, msg: &to_server::ToServer) -> bool {
		let action_id = match &msg.body {
			to_server::ToServerBody::ActionRequest(request) => request.id,
			to_server::ToServerBody::SubscriptionRequest(_) => return false,
		};
		let abandoned = self
			.in_flight_rpcs
			.remove_if_async(&action_id, |rpc| rpc.tx.is_closed())
			.await;
		abandoned.is_some()
	}

	async fn on_message(self: &Arc<Self>, msg: Arc<to_client::ToClient>) {
		let body = &msg.body;

		match body {
			to_client::ToClientBody::Init(init) => {
				self.handle_open(init).await;
			}
			to_client::ToClientBody::ActionResponse(ar) => {
				let id = ar.id;
				let Some((_, rpc)) = self.in_flight_rpcs.remove_async(&id).await else {
					debug!("Unexpected response: rpc id not found");
					return;
				};
				if let Err(e) = rpc.tx.send(Ok(ar.clone())) {
					debug!("{:?}", e);
					return;
				}
			}
			to_client::ToClientBody::Event(ev) => {
				let args = decode_event_args(&ev.args);

				let callbacks = {
					self.event_subscriptions
						.read_async(&ev.name, |_, listeners| listeners.clone())
						.await
						.unwrap_or_default()
				};
				let event = Event {
					name: ev.name.clone(),
					args,
					raw_args: ev.args.clone(),
				};
				for subscription in callbacks {
					(subscription.callback)(event.clone());
				}
			}
			to_client::ToClientBody::Error(e) => {
				if let Some(action_id) = e.action_id {
					let Some((_, rpc)) = self.in_flight_rpcs.remove_async(&action_id).await else {
						debug!("Unexpected response: rpc id not found");
						return;
					};
					if let Err(e) = rpc.tx.send(Err(e.clone())) {
						debug!("{:?}", e);
						return;
					}

					return;
				}

				debug!("Connection error: {} - {}", e.code, e.message);
				self.emit_error(&e.message).await;
			}
		}
	}

	async fn set_status(self: &Arc<Self>, status: ConnectionStatus) {
		if *self.status_watch.1.borrow() == status {
			return;
		}
		self.status_watch.0.send(status).ok();
		for callback in self.on_status_change_callbacks.lock().await.iter() {
			callback(status);
		}
	}

	async fn emit_open(self: &Arc<Self>) {
		for callback in self.on_open_callbacks.lock().await.iter() {
			callback();
		}
	}

	async fn emit_close(self: &Arc<Self>) {
		for callback in self.on_close_callbacks.lock().await.iter() {
			callback();
		}
	}

	async fn emit_error(self: &Arc<Self>, message: &str) {
		for callback in self.on_error_callbacks.lock().await.iter() {
			callback(message);
		}
	}

	async fn send_msg(self: &Arc<Self>, msg: Arc<to_server::ToServer>, opts: SendMsgOpts) {
		let guard = self.driver.lock().await;

		'send_immediately: {
			let Some(driver) = guard.deref() else {
				break 'send_immediately;
			};

			let Ok(_) = driver.send(msg.clone()).await else {
				break 'send_immediately;
			};

			match &msg.body {
				to_server::ToServerBody::ActionRequest(request) => {
					self.in_flight_rpcs
						.update_async(&request.id, |_, rpc| rpc.sent = true)
						.await;
				}
				to_server::ToServerBody::SubscriptionRequest(_) => {}
			}

			return;
		}

		// Otherwise queue
		if opts.ephemeral == false {
			self.msg_queue.lock().await.push(msg.clone());
		}

		return;
	}

	/// Calls an action over the connection, queueing it while the connection opens.
	///
	/// To give up on a call, drop the future, for example with `tokio::time::timeout`. An action
	/// still queued when its future is dropped is never sent. An action already sent may still
	/// run on the actor.
	///
	/// If the connection closes after the action is sent, the call fails, because a reconnect
	/// opens a new connection that cannot receive the reply. The action may still have run.
	pub async fn action(self: &Arc<Self>, method: &str, params: Vec<Value>) -> Result<Value> {
		if let Some(stop_error) = self.stop_error.lock().await.as_ref() {
			return Err(stop_error.to_rpc_error());
		}
		let id: u64 = self.rpc_counter.fetch_add(1, Ordering::SeqCst);

		let (tx, rx) = oneshot::channel();
		if self
			.in_flight_rpcs
			.insert_async(id, InFlightRpc { tx, sent: false })
			.await
			.is_err()
		{
			return Err(anyhow::anyhow!("duplicate rpc id"));
		}
		// A stop between the check above and the insert has already cleared the in-flight map, so
		// this call would never be answered.
		if let Some(stop_error) = self.stop_error.lock().await.as_ref() {
			self.in_flight_rpcs.remove_async(&id).await;
			return Err(stop_error.to_rpc_error());
		}

		// Encode params as CBOR
		let args_cbor = serde_cbor::to_vec(&params)?;

		self.send_msg(
			Arc::new(to_server::ToServer {
				body: to_server::ToServerBody::ActionRequest(to_server::ActionRequest {
					id,
					name: method.to_string(),
					args: args_cbor,
				}),
			}),
			SendMsgOpts::default(),
		)
		.await;

		let Ok(res) = rx.await else {
			if let Some(stop_error) = self.stop_error.lock().await.as_ref() {
				return Err(stop_error.to_rpc_error());
			}
			return Err(anyhow::anyhow!("Socket closed during rpc"));
		};

		match res {
			Ok(ok) => {
				// Decode CBOR output
				let output: Value = serde_cbor::from_slice(&ok.output)?;
				Ok(output)
			}
			Err(err) => {
				let metadata = if let Some(md) = &err.metadata {
					match serde_cbor::from_slice::<Value>(md) {
						Ok(v) => v,
						Err(_) => Value::Null,
					}
				} else {
					Value::Null
				};

				Err(anyhow::anyhow!(
					"RPC Error({}/{}): {}, {:#}",
					err.group,
					err.code,
					err.message,
					metadata
				))
			}
		}
	}

	async fn send_subscription(self: &Arc<Self>, event_name: String, subscribe: bool) {
		self.send_msg(
			Arc::new(to_server::ToServer {
				body: to_server::ToServerBody::SubscriptionRequest(
					to_server::SubscriptionRequest {
						event_name,
						subscribe,
					},
				),
			}),
			SendMsgOpts { ephemeral: true },
		)
		.await;
	}

	async fn add_event_subscription(
		self: &Arc<Self>,
		event_name: String,
		callback: Box<EventCallback>,
	) -> SubscriptionHandle {
		let id = self
			.event_subscription_counter
			.fetch_add(1, Ordering::SeqCst);
		let handle = SubscriptionHandle::new(self, event_name.clone(), id);

		self.insert_event_subscription(event_name, id, callback)
			.await;

		handle
	}

	async fn insert_event_subscription(
		self: &Arc<Self>,
		event_name: String,
		id: u64,
		callback: Box<EventCallback>,
	) {
		let is_new_subscription = {
			let mut listeners = self
				.event_subscriptions
				.entry_async(event_name.clone())
				.await
				.or_insert_with(Vec::new);
			let is_new_subscription = listeners.is_empty();

			listeners.push(Arc::new(EventSubscription { id, callback }));

			is_new_subscription
		};

		if is_new_subscription {
			self.send_subscription(event_name, true).await;
		}
	}

	async fn remove_event_subscription(self: &Arc<Self>, event_name: &str, id: u64) {
		let should_unsubscribe = {
			match self
				.event_subscriptions
				.entry_async(event_name.to_string())
				.await
			{
				SccEntry::Occupied(mut entry) => {
					entry.retain(|subscription| subscription.id != id);
					if entry.is_empty() {
						let _ = entry.remove_entry();
						true
					} else {
						false
					}
				}
				SccEntry::Vacant(entry) => {
					drop(entry);
					false
				}
			}
		};

		if should_unsubscribe {
			self.send_subscription(event_name.to_string(), false).await;
		}
	}

	#[cfg(not(target_arch = "wasm32"))]
	pub async fn on_event<F>(self: &Arc<Self>, event_name: &str, callback: F) -> SubscriptionHandle
	where
		F: Fn(&Vec<Value>) + Send + Sync + 'static,
	{
		self.add_event_subscription(
			event_name.to_string(),
			Box::new(move |event| callback(&event.args)),
		)
		.await
	}

	#[cfg(target_arch = "wasm32")]
	pub async fn on_event<F>(self: &Arc<Self>, event_name: &str, callback: F) -> SubscriptionHandle
	where
		F: Fn(&Vec<Value>) + 'static,
	{
		self.add_event_subscription(
			event_name.to_string(),
			Box::new(move |event| callback(&event.args)),
		)
		.await
	}

	#[cfg(not(target_arch = "wasm32"))]
	pub async fn on_event_raw<F>(
		self: &Arc<Self>,
		event_name: &str,
		callback: F,
	) -> SubscriptionHandle
	where
		F: Fn(Event) + Send + Sync + 'static,
	{
		self.add_event_subscription(event_name.to_string(), Box::new(callback))
			.await
	}

	#[cfg(target_arch = "wasm32")]
	pub async fn on_event_raw<F>(
		self: &Arc<Self>,
		event_name: &str,
		callback: F,
	) -> SubscriptionHandle
	where
		F: Fn(Event) + 'static,
	{
		self.add_event_subscription(event_name.to_string(), Box::new(callback))
			.await
	}

	#[cfg(not(target_arch = "wasm32"))]
	pub async fn once_event<F>(
		self: &Arc<Self>,
		event_name: &str,
		callback: F,
	) -> SubscriptionHandle
	where
		F: FnOnce(Event) + Send + 'static,
	{
		self.once_event_inner(event_name, callback).await
	}

	#[cfg(target_arch = "wasm32")]
	pub async fn once_event<F>(
		self: &Arc<Self>,
		event_name: &str,
		callback: F,
	) -> SubscriptionHandle
	where
		F: FnOnce(Event) + 'static,
	{
		self.once_event_inner(event_name, callback).await
	}

	#[cfg(not(target_arch = "wasm32"))]
	async fn once_event_inner<F>(
		self: &Arc<Self>,
		event_name: &str,
		callback: F,
	) -> SubscriptionHandle
	where
		F: FnOnce(Event) + Send + 'static,
	{
		let id = self
			.event_subscription_counter
			.fetch_add(1, Ordering::SeqCst);
		let handle = SubscriptionHandle::new(self, event_name.to_string(), id);
		// Event callbacks are synchronous, so a FnOnce lives behind a short sync lock.
		let callback = Arc::new(SyncMutex::new(Some(callback)));
		let unsubscribe_handle = handle.clone();
		let fired = Arc::new(AtomicBool::new(false));
		self.insert_event_subscription(
			event_name.to_string(),
			id,
			Box::new(move |event| {
				if fired.swap(true, Ordering::SeqCst) {
					return;
				}

				let unsubscribe_handle = unsubscribe_handle.clone();
				runtime::spawn_detached(async move {
					unsubscribe_handle.unsubscribe().await;
				});

				let Some(callback) = callback.lock().take() else {
					return;
				};
				callback(event);
			}),
		)
		.await;

		handle
	}

	#[cfg(target_arch = "wasm32")]
	async fn once_event_inner<F>(
		self: &Arc<Self>,
		event_name: &str,
		callback: F,
	) -> SubscriptionHandle
	where
		F: FnOnce(Event) + 'static,
	{
		let id = self
			.event_subscription_counter
			.fetch_add(1, Ordering::SeqCst);
		let handle = SubscriptionHandle::new(self, event_name.to_string(), id);
		// Event callbacks are synchronous, so a FnOnce lives behind a short sync lock.
		let callback = Arc::new(SyncMutex::new(Some(callback)));
		let unsubscribe_handle = handle.clone();
		let fired = Arc::new(AtomicBool::new(false));
		self.insert_event_subscription(
			event_name.to_string(),
			id,
			Box::new(move |event| {
				if fired.swap(true, Ordering::SeqCst) {
					return;
				}

				let unsubscribe_handle = unsubscribe_handle.clone();
				runtime::spawn_detached(async move {
					unsubscribe_handle.unsubscribe().await;
				});

				let Some(callback) = callback.lock().take() else {
					return;
				};
				callback(event);
			}),
		)
		.await;

		handle
	}

	#[cfg(not(target_arch = "wasm32"))]
	pub async fn on_open<F>(self: &Arc<Self>, callback: F)
	where
		F: Fn() + Send + Sync + 'static,
	{
		self.on_open_callbacks.lock().await.push(Box::new(callback));
	}

	#[cfg(target_arch = "wasm32")]
	pub async fn on_open<F>(self: &Arc<Self>, callback: F)
	where
		F: Fn() + 'static,
	{
		self.on_open_callbacks.lock().await.push(Box::new(callback));
	}

	#[cfg(not(target_arch = "wasm32"))]
	pub async fn on_close<F>(self: &Arc<Self>, callback: F)
	where
		F: Fn() + Send + Sync + 'static,
	{
		self.on_close_callbacks
			.lock()
			.await
			.push(Box::new(callback));
	}

	#[cfg(target_arch = "wasm32")]
	pub async fn on_close<F>(self: &Arc<Self>, callback: F)
	where
		F: Fn() + 'static,
	{
		self.on_close_callbacks
			.lock()
			.await
			.push(Box::new(callback));
	}

	#[cfg(not(target_arch = "wasm32"))]
	pub async fn on_error<F>(self: &Arc<Self>, callback: F)
	where
		F: Fn(&str) + Send + Sync + 'static,
	{
		self.on_error_callbacks
			.lock()
			.await
			.push(Box::new(callback));
	}

	#[cfg(target_arch = "wasm32")]
	pub async fn on_error<F>(self: &Arc<Self>, callback: F)
	where
		F: Fn(&str) + 'static,
	{
		self.on_error_callbacks
			.lock()
			.await
			.push(Box::new(callback));
	}

	#[cfg(not(target_arch = "wasm32"))]
	pub async fn on_status_change<F>(self: &Arc<Self>, callback: F)
	where
		F: Fn(ConnectionStatus) + Send + Sync + 'static,
	{
		self.on_status_change_callbacks
			.lock()
			.await
			.push(Box::new(callback));
	}

	#[cfg(target_arch = "wasm32")]
	pub async fn on_status_change<F>(self: &Arc<Self>, callback: F)
	where
		F: Fn(ConnectionStatus) + 'static,
	{
		self.on_status_change_callbacks
			.lock()
			.await
			.push(Box::new(callback));
	}

	pub fn conn_status(self: &Arc<Self>) -> ConnectionStatus {
		*self.status_watch.1.borrow()
	}

	/// Returns a receiver for the latest status. A watch keeps only the newest value, so a
	/// receiver can skip a short-lived status, such as `Disconnected` between a server close and
	/// the immediate redial. Use [`Self::on_status_change`] to observe every transition.
	pub fn status_receiver(self: &Arc<Self>) -> watch::Receiver<ConnectionStatus> {
		self.status_watch.1.clone()
	}

	pub async fn disconnect(self: &Arc<Self>) {
		if self.is_disconnecting() {
			// We are already disconnecting
			return;
		}

		debug!("Disconnecting from actor conn");

		// Set the flag before taking the driver lock. try_connect checks it under the same lock,
		// so a dial that finishes now is closed by exactly one side.
		self.dc_watch.0.send(true).ok();
		self.set_status(ConnectionStatus::Disconnected).await;

		if let Some(driver) = self.driver.lock().await.take() {
			driver.disconnect();
		}
		self.in_flight_rpcs.clear_async().await;
		self.event_subscriptions.clear_async().await;
		let Some(rx) = self.disconnection_rx.lock().await.take() else {
			return;
		};

		rx.await.ok();
	}

	pub async fn dispose(self: &Arc<Self>) {
		self.disconnect().await
	}

	async fn stop_permanently(self: &Arc<Self>, stop_error: StopError) {
		let message = stop_error.to_string();
		*self.stop_error.lock().await = Some(stop_error);
		self.set_status(ConnectionStatus::Idle).await;
		self.in_flight_rpcs.clear_async().await;
		self.emit_error(&message).await;
	}
}

#[derive(Debug, Clone)]
struct StopError {
	group: String,
	code: String,
	reason: String,
}

impl StopError {
	fn from_close_reason(reason: &str) -> Self {
		let group_code = reason.split('#').next().unwrap_or(reason);
		let (group, code) = group_code.split_once('.').unwrap_or((group_code, ""));
		Self {
			group: group.to_owned(),
			code: code.to_owned(),
			reason: reason.to_owned(),
		}
	}

	fn to_rpc_error(&self) -> anyhow::Error {
		anyhow::anyhow!(
			"RPC Error({}/{}): Connection closed: {}",
			self.group,
			self.code,
			self.reason
		)
	}
}

impl Display for StopError {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(
			f,
			"{}.{}: Connection closed: {}",
			self.group, self.code, self.reason
		)
	}
}

pub fn start_connection(
	conn: &Arc<ActorConnectionInner>,
	mut shutdown_rx: broadcast::Receiver<()>,
) {
	let (tx, rx) = oneshot::channel();

	let conn = conn.clone();

	runtime::spawn_detached(async move {
		{
			let mut stop_rx = conn.disconnection_rx.lock().await;
			if stop_rx.is_some() {
				// Already doing connection_with_retry
				// - this drops the oneshot
				return;
			}

			*stop_rx = Some(rx);
		}

		'keepalive: loop {
			debug!("Attempting to reconnect");
			let mut backoff = Backoff::new(Duration::from_secs(1), Duration::from_secs(30));
			let mut retry_attempt = 0;
			'retry: loop {
				if conn.is_disconnecting() {
					break 'keepalive;
				}

				retry_attempt += 1;
				debug!(
					"Establish conn: attempt={}, timeout={:?}",
					retry_attempt,
					backoff.delay()
				);
				let attempt = conn.try_connect().await;

				if conn.is_disconnecting() {
					break 'keepalive;
				}

				match &attempt.task_end_reason {
					DriverStopReason::ActorDestroyed { reason } => {
						conn.stop_permanently(StopError::from_close_reason(reason))
							.await;
						break 'keepalive;
					}
					// The client cannot refresh its token, so a refused connection would be refused
					// again on every retry.
					DriverStopReason::AuthRefused { reason } => {
						conn.stop_permanently(StopError::from_close_reason(reason))
							.await;
						break 'keepalive;
					}
					DriverStopReason::ActorNotFound { reason } => {
						let stops = match &conn.query {
							ActorQuery::GetForId { .. } => true,
							ActorQuery::GetForKey { .. } => !attempt.did_open,
							ActorQuery::GetOrCreateForKey { .. } | ActorQuery::Create { .. } => {
								false
							}
						};
						if stops {
							conn.stop_permanently(StopError::from_close_reason(reason))
								.await;
							break 'keepalive;
						}
					}
					DriverStopReason::UserAborted
					| DriverStopReason::ServerDisconnect
					| DriverStopReason::ServerError
					| DriverStopReason::TaskError => {}
				}

				if attempt.did_open {
					break 'retry;
				}

				let mut dc_rx = conn.dc_watch.0.subscribe();

				tokio::select! {
					_ = backoff.tick() => {},
					_ = dc_rx.wait_for(|x| *x == true) => {
						break 'keepalive;
					}
					_ = shutdown_rx.recv() => {
						debug!("Received shutdown signal, stopping connection attempts");
						break 'keepalive;
					}
				}
			}
		}

		tx.send(()).ok();
		conn.disconnection_rx.lock().await.take();
	});
}

impl Debug for ActorConnectionInner {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("ActorConnection")
			.field("transport_kind", &self.transport_kind)
			.field("encoding_kind", &self.encoding_kind)
			.finish()
	}
}

fn decode_event_args(raw_args: &[u8]) -> Vec<Value> {
	match serde_cbor::from_slice::<Vec<Value>>(raw_args) {
		Ok(args) => args,
		Err(vector_error) => match serde_cbor::from_slice::<Value>(raw_args) {
			Ok(Value::Array(args)) => args,
			Ok(value) => vec![value],
			Err(value_error) => {
				debug!(?vector_error, ?value_error, "failed to decode event args");
				Vec::new()
			}
		},
	}
}
