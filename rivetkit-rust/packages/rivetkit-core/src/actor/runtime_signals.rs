use std::sync::Arc;

use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

/// Asks a runtime to answer from its event loop. It must not block, and may drop the request only
/// when the runtime is ending.
pub(crate) type AskForTurn = Arc<dyn Fn(oneshot::Sender<()>) + Send + Sync>;

/// What an actor generation knows about the foreign runtime that runs its callbacks, such as a
/// worker thread. A runtime that is asked to stop can still run code, so the two ends differ.
#[derive(Clone)]
pub(crate) struct RuntimeSignals {
	/// Cancelled when the runtime takes no more work. Its code may still run, so the generation
	/// must not start anywhere else yet.
	pub(crate) refuses_work: CancellationToken,
	/// Cancelled once the runtime's code can never run again.
	pub(crate) lost: CancellationToken,
	ask_for_turn: AskForTurn,
}

impl RuntimeSignals {
	#[cfg(feature = "native-runtime")]
	pub(crate) fn new(ask_for_turn: AskForTurn) -> Self {
		Self {
			refuses_work: CancellationToken::new(),
			lost: CancellationToken::new(),
			ask_for_turn,
		}
	}

	#[cfg(feature = "native-runtime")]
	pub(crate) fn mark_lost(&self) {
		self.refuses_work.cancel();
		self.lost.cancel();
	}

	/// Waits until synchronous code that runs now has returned or can never continue.
	pub(crate) async fn wait_for_turn(&self) {
		let (answer, answered) = oneshot::channel();
		(self.ask_for_turn)(answer);
		tokio::select! {
			Ok(()) = answered => {}
			_ = self.lost.cancelled() => {}
		}
	}
}
