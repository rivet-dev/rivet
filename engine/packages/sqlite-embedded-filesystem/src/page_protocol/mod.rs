//! Filesystem-backed actor SQLite page protocol, shared by Envoy and direct transports.
//! The caller serializes requests for one database and owns its filesystem lease.
pub mod database;
mod prefetch;
mod scan_windows;
mod stage;
use anyhow::{Result, ensure};
use depot_client::filesystem::Error as FilesystemError;
use rivet_envoy_protocol as p;
pub use stage::Stage;

/// Runs one request against the database. The request reads the file's head once, here, and
/// every check, read and commit in it uses that head; a commit then carries its own new head,
/// so nothing in a request reads the inode again. The caller serializes requests and owns the
/// volume, so the head cannot move under a request; the next request reads it afresh.
pub async fn execute(
	stage: &mut Option<Stage>,
	pages: &mut database::Database,
	message: p::ToRivet,
) -> Result<p::ToEnvoy> {
	let staged_write = matches!(
		message,
		p::ToRivet::ToRivetSqliteCommitStageSegmentRequest(_)
			| p::ToRivet::ToRivetSqliteCommitFinalizeRequest(_)
	);
	let result = async {
		pages.refresh().await?;
		execute_inner(stage, pages, message).await
	}
	.await;
	// Keep earlier segments while the caller resends the identical refused request.
	if let Err(error) = &result {
		let refused = if staged_write {
			error
				.downcast_ref::<FilesystemError>()
				.is_some_and(|e| e.retry_after_ms().is_some())
		} else {
			refused_without_running(error)
		};
		if !refused {
			abandon_stage(stage, pages).await;
		}
	}
	result
}

/// Discard the stage when the request fails or the caller stops retrying. If Depot refuses
/// the abort before admission, the unfinished transaction's drop schedules cleanup. Depot
/// keeps conflicting writers waiting until the abort settles or the owner is fenced.
pub async fn abandon_stage(stage: &mut Option<Stage>, pages: &mut database::Database) {
	if let Err(error) = stage::abort(stage).await
		&& error.retry_after_ms().is_none()
	{
		pages
			.fs
			.fence_with(depot_client::fences::FenceReason::StagedWriteAbortFailed);
	}
}

/// A refused cold read is retryable for every page request because all cold reads precede
/// write admission. Staged writes can also be refused at admission itself.
pub fn refused_without_running(error: &anyhow::Error) -> bool {
	matches!(
		error.downcast_ref::<FilesystemError>(),
		Some(FilesystemError::ColdReadRefused)
	)
}

async fn execute_inner(
	stage: &mut Option<stage::Stage>,
	pages: &mut database::Database,
	message: p::ToRivet,
) -> Result<p::ToEnvoy> {
	match message {
		p::ToRivet::ToRivetSqliteGetPagesRequest(req) => {
			ensure!(req.data.pgnos.len() <= 4096, "too many SQLite pages");
			check_head(req.data.expected_head_txid, pages.root.txid)?;
			ensure!(
				req.data.pgnos.iter().all(|pgno| *pgno > 0),
				"invalid SQLite page"
			);
			let opening = req.data.expected_head_txid.is_none();
			let fetched = pages
				.planned_pages(u64::from(req.request_id), &req.data.pgnos, opening)
				.await?;
			Ok(p::ToEnvoy::ToEnvoySqliteGetPagesResponse(
				p::ToEnvoySqliteGetPagesResponse {
					request_id: req.request_id,
					data: p::SqliteGetPagesResponse::SqliteGetPagesOk(p::SqliteGetPagesOk {
						pages: fetched,
						head_txid: Some(pages.root.txid),
					}),
				},
			))
		}
		p::ToRivet::ToRivetSqliteCommitRequest(req) => {
			check_write_head(req.data.expected_head_txid, pages)?;
			stage::abort(stage).await?;
			let txid = pages
				.commit(req.data.dirty_pages, req.data.db_size_pages)
				.await?;
			Ok(p::ToEnvoy::ToEnvoySqliteCommitResponse(
				p::ToEnvoySqliteCommitResponse {
					request_id: req.request_id,
					data: p::SqliteCommitResponse::SqliteCommitOk(p::SqliteCommitOk {
						head_txid: Some(txid),
					}),
				},
			))
		}

		message => stage::execute(stage, pages, message).await,
	}
}

fn check_write_head(expected: Option<u64>, pages: &database::Database) -> Result<()> {
	// Clients preload the head before writing. A legacy absent head is only
	// valid for an empty database, never an unconditional overwrite.
	if expected.is_none() {
		ensure!(pages.root.size_pages == 0, HeadFenceMismatch);
	}
	check_head(expected, pages.root.txid)
}

fn check_head(expected: Option<u64>, actual: u64) -> Result<()> {
	ensure!(
		expected.is_none_or(|expected| expected == actual),
		HeadFenceMismatch
	);
	Ok(())
}

#[derive(Debug)]
pub struct HeadFenceMismatch;
impl std::fmt::Display for HeadFenceMismatch {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str("SQLite head fence mismatch")
	}
}
impl std::error::Error for HeadFenceMismatch {}
