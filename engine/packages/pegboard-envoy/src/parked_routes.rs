//! Gateway route streams parked on one Envoy connection.
//!
//! A gateway worker that routed a request to an actor running on this connection keeps a route
//! handle for the actor and parks one idle stream here for its next request, bound to the
//! actor's epoch by the stream's first message, `ToEnvoyRouteBind`. The stream is how the gateway learns its route went stale: this connection
//! closes every parked stream of an epoch when the epoch begins to stop (the actor's sleep or
//! stop intent, or a stop command) or has stopped, and every parked stream when the connection
//! ends or drains. A stream that a request claimed first is an ordinary gateway tunnel from then
//! on.
//!
//! A close answers `ToRivetRouteClosed`, which the gateway reads as "refused before admission",
//! so this side never forwards anything from a stream it closed: a request that crossed the
//! close is read and dropped.
use tokio::sync::watch;

pub(crate) struct ParkedRoutes {
	/// One watch per actor epoch with streams parked, keyed by actor id and epoch. A watch set
	/// to `true` stays as a tombstone until the epoch's actor handle is gone, so a stream bound
	/// after its epoch began to stop closes at once instead of waiting forever.
	by_epoch: scc::HashMap<(String, u32), watch::Sender<bool>>,
	/// Set when the connection ends or drains, closing every parked stream.
	closed: watch::Sender<bool>,
}

impl ParkedRoutes {
	pub(crate) fn new() -> Self {
		Self {
			by_epoch: scc::HashMap::new(),
			closed: watch::channel(false).0,
		}
	}

	/// Registers one parked stream for `epoch` of `actor_id`. Returns its epoch's close signal and
	/// the connection's. The caller checks that this connection hosts the epoch only after
	/// registering, so a stop between the two is never missed.
	pub(crate) async fn park(
		&self,
		actor_id: &str,
		epoch: u32,
	) -> (watch::Receiver<bool>, watch::Receiver<bool>) {
		let entry = self
			.by_epoch
			.entry_async((actor_id.to_owned(), epoch))
			.await;
		let epoch_closed = entry.or_insert_with(|| watch::channel(false).0).subscribe();
		(epoch_closed, self.closed.subscribe())
	}

	/// Forgets `epoch`'s watch after one of its parked streams left, unless another stream still
	/// waits on it or it is a tombstone.
	pub(crate) async fn unpark(&self, actor_id: &str, epoch: u32) {
		self.by_epoch
			.remove_if_async(&(actor_id.to_owned(), epoch), |sender| {
				!*sender.borrow() && sender.receiver_count() == 0
			})
			.await;
	}

	/// Closes every stream parked for `epoch` of `actor_id`, and every one parked for it later
	/// while the tombstone stays.
	pub(crate) async fn close_epoch(&self, actor_id: &str, epoch: u32) {
		let entry = self
			.by_epoch
			.entry_async((actor_id.to_owned(), epoch))
			.await;
		entry
			.or_insert_with(|| watch::channel(false).0)
			.send_replace(true);
	}

	/// Drops `epoch`'s tombstone once its actor handle is gone from the connection: a stream
	/// bound after that finds no handle hosting the epoch and closes on its own.
	pub(crate) async fn forget_epoch(&self, actor_id: &str, epoch: u32) {
		self.by_epoch
			.remove_async(&(actor_id.to_owned(), epoch))
			.await;
	}

	/// Closes every parked stream on the connection, now and for good.
	pub(crate) fn close_all(&self) {
		self.closed.send_replace(true);
	}
}
