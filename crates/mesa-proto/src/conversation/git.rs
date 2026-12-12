//! Git results and rootfs progress.

use serde::{Deserialize, Serialize};

/// Non-secret result of one restore operation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreReport {
    pub sessions: u32,
    pub skills: u32,
    pub safety_backup: String,
}

/// Guest git operation requested from the Git sheet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum GitOp {
    Status,
    Log,
    Fetch,
    Pull,
    Push,
    Commit { message: String },
    Clone { url: String },
}

impl GitOp {
    /// Stable, non-secret name used in results and notices.
    pub fn name(&self) -> &'static str {
        match self {
            GitOp::Status => "status",
            GitOp::Log => "log",
            GitOp::Fetch => "fetch",
            GitOp::Pull => "pull",
            GitOp::Push => "push",
            GitOp::Commit { .. } => "commit",
            GitOp::Clone { .. } => "clone",
        }
    }
}

/// Non-secret git result; `has_pat` is the only credential signal.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitResult {
    pub op: String,
    pub ok: bool,
    pub output: String,
    pub has_pat: bool,
}

/// Lifecycle of the on-device Ubuntu rootfs bootstrap.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RootfsStage {
    #[default]
    Missing,
    Downloading,
    Verifying,
    Extracting,
    Ready,
    Error,
}

/// Non-secret progress replayed to the Terminal view and Diagnostics.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootfsProgress {
    pub stage: RootfsStage,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub percent: u8,
    pub message: String,
    pub version: String,
}
