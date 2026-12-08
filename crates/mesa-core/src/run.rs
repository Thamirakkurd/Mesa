//! Identifiers, lifecycle states and the transition rules for a single run.

pub use mesa_proto::RunStatus;

/// Identifier of one agent run.
pub type RunId = u64;

/// A lifecycle transition committed together with its buffered token deltas.
pub struct Transition {
    pub run_id: RunId,
    pub to: RunStatus,
    pub at_ms: u64,
}

/// Whether a run in state `from` may legally move to `to`.
///
/// Only a fresh run may start, and a started run may only finish. Any
/// re-start (including `Completed -> Running`) is rejected so replay order
/// stays unambiguous.
pub fn can_transition(from: Option<RunStatus>, to: RunStatus) -> bool {
    match from {
        None => to == RunStatus::Running,
        Some(RunStatus::Running) => matches!(
            to,
            RunStatus::Completed | RunStatus::Interrupted | RunStatus::Failed
        ),
        Some(_) => false,
    }
}

/// Stable on-disk spelling of a status.
pub fn status_as_str(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Running => "running",
        RunStatus::Completed => "completed",
        RunStatus::Interrupted => "interrupted",
        RunStatus::Failed => "failed",
    }
}

/// Parse an on-disk status spelling, returning `None` for unknown values.
pub fn status_from_str(raw: &str) -> Option<RunStatus> {
    match raw {
        "running" => Some(RunStatus::Running),
        "completed" => Some(RunStatus::Completed),
        "interrupted" => Some(RunStatus::Interrupted),
        "failed" => Some(RunStatus::Failed),
        _ => None,
    }
}
