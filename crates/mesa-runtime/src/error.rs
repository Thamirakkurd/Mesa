//! Errors surfaced by daemon startup.

use thiserror::Error;

/// Everything that can stop the daemon from starting.
#[derive(Debug, Error)]
pub enum DaemonError {
    #[error("store failure: {0}")]
    Store(#[from] mesa_core::StoreError),
    #[error("io failure: {0}")]
    Io(#[from] std::io::Error),
    #[error("protocol failure: {0}")]
    Proto(#[from] mesa_proto::ProtoError),
}
