//! Errors surfaced by the synchronous store.

use thiserror::Error;

/// Failures produced by a [`crate::Store`] implementation.
#[derive(Debug, Error)]
pub enum StoreError {
    #[error("sqlite failure: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("corrupt status: {0}")]
    CorruptStatus(String),
    #[error("corrupt value: {0}")]
    Corrupt(String),
    #[error("json failure: {0}")]
    Json(#[from] serde_json::Error),
    #[error("not found: {0}")]
    NotFound(String),
}
