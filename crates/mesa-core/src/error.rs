//! Errors surfaced by the synchronous store.

use mesa_proto::RunStatus;
use thiserror::Error;

/// Failures produced by a [`crate::Store`] implementation.
#[derive(Debug, Error)]
pub enum StoreError {
    #[error("sqlite failure: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("invalid transition for run {run_id}: {from:?} -> {to:?}")]
    InvalidTransition {
        run_id: u64,
        from: Option<RunStatus>,
        to: RunStatus,
    },
    #[error("corrupt run status: {0}")]
    CorruptStatus(String),
}
