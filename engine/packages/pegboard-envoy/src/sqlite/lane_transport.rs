//! In-process page transport for remote SQL: the actor VFS reads and commits pages through the
//! same page protocol the Envoy page path uses, on the lane's database and stage.
use super::{DepotPageOperation, IndeterminateResult, Pages, UnconfirmedDepotOperation};
use anyhow::{Result, bail, ensure};
use async_trait::async_trait;
use depot_client::filesystem::Error as FilesystemError;
use depot_volume::volume_client_machine::types::{ErrorDisposition, WriteError};
use rivet_envoy_protocol as p;
use std::sync::{
	Arc, OnceLock, Weak,
	atomic::{AtomicU32, Ordering},
};
use tokio::sync::Mutex;

/// Serves one remote SQL session's page requests. The caller of remote SQL holds the actor lane
/// for the whole statement, so page requests never race the page path. They reach the lane's
/// pages through their own lock, never the lane lock the caller holds.
pub(super) struct LaneTransport {
	env: Arc<dyn rivet_env::Env>,
	pages: Arc<Mutex<Pages>>,
	/// Retain the original filesystem context through cleanup without retaining its exclusive
	/// lease. Dispatch still requires the live lane and matching epoch below.
	_filesystem: Arc<depot_client::filesystem::Filesystem>,
	lane: Weak<super::Lane>,
	/// The epoch the session was opened for. Requests stamped with another epoch are
	/// rejected, so a session that outlived its epoch cannot touch the database.
	epoch: u32,
	next_request_id: AtomicU32,
	/// An unconfirmed Depot operation invalidates the session even if its writer claim is live.
	unconfirmed_operation: Arc<OnceLock<UnconfirmedDepotOperation>>,
}

impl LaneTransport {
	pub(super) fn new(
		env: Arc<dyn rivet_env::Env>,
		pages: Arc<Mutex<Pages>>,
		filesystem: Arc<depot_client::filesystem::Filesystem>,
		lane: Weak<super::Lane>,
		epoch: u32,
		unconfirmed_operation: Arc<OnceLock<UnconfirmedDepotOperation>>,
	) -> Self {
		Self {
			env,
			pages,
			_filesystem: filesystem,
			lane,
			epoch,
			next_request_id: AtomicU32::new(0),
			unconfirmed_operation,
		}
	}

	/// Checks the request's epoch and the lane, then runs one page protocol message.
	async fn execute(
		&self,
		expected_epoch: Option<u64>,
		message: p::ToRivet,
	) -> Result<p::ToEnvoy> {
		ensure!(
			expected_epoch == Some(u64::from(self.epoch)),
			"SQLite request for another epoch"
		);
		let Some(lane) = self.lane.upgrade() else {
			bail!("SQLite session ended");
		};
		lane.check()?;
		if let Some(&unconfirmed) = self.unconfirmed_operation.get() {
			return Err(IndeterminateResult::DepotUnconfirmed {
				unconfirmed,
				filesystem_fenced: false,
			}
			.into());
		}
		let mut pages = self.pages.lock().await;
		ensure!(pages.epoch == self.epoch, "SQLite session ended");
		let Pages {
			database, stage, ..
		} = &mut *pages;
		let Some(database) = database.as_mut() else {
			bail!("SQLite database is not open");
		};
		let guard = lane.guard();
		database.set_server_prefetch((lane.server_prefetch)());
		let operation = if matches!(message, p::ToRivet::ToRivetSqliteGetPagesRequest(_)) {
			DepotPageOperation::Read
		} else {
			DepotPageOperation::Commit
		};
		let reply = super::execute_pages(&self.env, guard.as_ref(), stage, database, message).await;
		let unconfirmed_kind = match reply
			.as_ref()
			.err()
			.and_then(|error| error.downcast_ref::<FilesystemError>())
		{
			Some(FilesystemError::Log(error))
				if error.disposition() == ErrorDisposition::OutcomeUnknown =>
			{
				Some(depot_error_kind(error))
			}
			// A commit's admission can time out after Depot received it, so the write may
			// still land. A read's deadline changes nothing in Depot.
			Some(FilesystemError::DeadlineExceeded) if operation == DepotPageOperation::Commit => {
				Some("DeadlineExceeded")
			}
			_ => None,
		};
		if let Some(error_kind) = unconfirmed_kind {
			// Block further VFS requests, including rollback writes, and retain the
			// first operation and error kind for the remote SQL warning.
			self.unconfirmed_operation
				.get_or_init(|| UnconfirmedDepotOperation {
					operation,
					error_kind,
				});
		}
		lane.check()?;
		reply
	}

	fn request_id(&self) -> u32 {
		self.next_request_id.fetch_add(1, Ordering::Relaxed)
	}
}

/// Names the Depot error without including its payload, which can contain a write token.
pub(super) fn depot_error_kind(error: &WriteError) -> &'static str {
	match error {
		WriteError::DeadlineExceeded { .. } => "DeadlineExceeded",
		WriteError::VolumeNotFound => "VolumeNotFound",
		WriteError::RoutingUnavailable => "RoutingUnavailable",
		WriteError::ColdStoreUnavailable => "ColdStoreUnavailable",
		WriteError::LifecycleRejected(_) => "LifecycleRejected",
		WriteError::RecoveryFailed => "RecoveryFailed",
		WriteError::QuorumUnavailable { .. } => "QuorumUnavailable",
		WriteError::Overloaded { .. } => "Overloaded",
		WriteError::Refused { .. } => "Refused",
		WriteError::Fenced { .. } => "Fenced",
		WriteError::RetryConflict => "RetryConflict",
		WriteError::RetryIndeterminate { .. } => "RetryIndeterminate",
		WriteError::EntryTooLarge { .. } => "EntryTooLarge",
		WriteError::HistoryBlocked { .. } => "HistoryBlocked",
	}
}

#[async_trait]
impl sqlite_embedded::vfs::SqliteTransport for LaneTransport {
	async fn get_pages(
		&self,
		request: p::SqliteGetPagesRequest,
	) -> Result<p::SqliteGetPagesResponse> {
		let epoch = request.expected_generation;
		let message = p::ToRivet::ToRivetSqliteGetPagesRequest(p::ToRivetSqliteGetPagesRequest {
			request_id: self.request_id(),
			data: request,
		});
		let p::ToEnvoy::ToEnvoySqliteGetPagesResponse(response) =
			self.execute(epoch, message).await?
		else {
			bail!("unexpected SQLite page response");
		};
		Ok(response.data)
	}

	async fn commit(&self, request: p::SqliteCommitRequest) -> Result<p::SqliteCommitResponse> {
		let epoch = request.expected_generation;
		let message = p::ToRivet::ToRivetSqliteCommitRequest(p::ToRivetSqliteCommitRequest {
			request_id: self.request_id(),
			data: request,
		});
		let p::ToEnvoy::ToEnvoySqliteCommitResponse(response) =
			self.execute(epoch, message).await?
		else {
			bail!("unexpected SQLite commit response");
		};
		Ok(response.data)
	}

	async fn commit_stage_begin(
		&self,
		request: p::SqliteCommitStageBeginRequest,
	) -> Result<p::SqliteCommitStageBeginResponse> {
		let epoch = request.expected_generation;
		let message = p::ToRivet::ToRivetSqliteCommitStageBeginRequest(
			p::ToRivetSqliteCommitStageBeginRequest {
				request_id: self.request_id(),
				data: request,
			},
		);
		let p::ToEnvoy::ToEnvoySqliteCommitStageBeginResponse(response) =
			self.execute(epoch, message).await?
		else {
			bail!("unexpected SQLite stage response");
		};
		Ok(response.data)
	}

	async fn commit_stage_segment(
		&self,
		request: p::SqliteCommitStageSegmentRequest,
	) -> Result<p::SqliteCommitStageSegmentResponse> {
		let epoch = request.expected_generation;
		let message = p::ToRivet::ToRivetSqliteCommitStageSegmentRequest(
			p::ToRivetSqliteCommitStageSegmentRequest {
				request_id: self.request_id(),
				data: request,
			},
		);
		let p::ToEnvoy::ToEnvoySqliteCommitStageSegmentResponse(response) =
			self.execute(epoch, message).await?
		else {
			bail!("unexpected SQLite stage response");
		};
		Ok(response.data)
	}

	async fn commit_finalize(
		&self,
		request: p::SqliteCommitFinalizeRequest,
	) -> Result<p::SqliteCommitFinalizeResponse> {
		let epoch = request.expected_generation;
		let message =
			p::ToRivet::ToRivetSqliteCommitFinalizeRequest(p::ToRivetSqliteCommitFinalizeRequest {
				request_id: self.request_id(),
				data: request,
			});
		let p::ToEnvoy::ToEnvoySqliteCommitFinalizeResponse(response) =
			self.execute(epoch, message).await?
		else {
			bail!("unexpected SQLite stage response");
		};
		Ok(response.data)
	}
}
