//! Process-lifecycle events recorded for the Spike 2 PPK monitor.
//!
//! These events describe shell/PTY sessions and OS-level process deaths. They
//! are stored in their own table so they never interfere with run deltas or
//! recovery snapshots.

/// The lifecycle transition described by a [`ProcEvent`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProcEventKind {
    /// A PTY shell session was started.
    ShellSpawned,
    /// A PTY shell session exited normally.
    ShellExited,
    /// The daemon tore a process group down.
    Teardown,
    /// A child was reaped after an unsolicited `SIGKILL`.
    UnexpectedSigkill,
    /// An OS-reported historical process exit reason on cold start.
    OsExitReason,
}

/// One immutable process-lifecycle observation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcEvent {
    pub kind: ProcEventKind,
    pub pid: u32,
    pub code: i64,
    pub detail: String,
    pub at_ms: u64,
}

/// Stable on-disk spelling of a process event kind.
pub fn proc_kind_as_str(k: ProcEventKind) -> &'static str {
    match k {
        ProcEventKind::ShellSpawned => "shell_spawned",
        ProcEventKind::ShellExited => "shell_exited",
        ProcEventKind::Teardown => "teardown",
        ProcEventKind::UnexpectedSigkill => "unexpected_sigkill",
        ProcEventKind::OsExitReason => "os_exit_reason",
    }
}

/// Parse an on-disk process event kind, returning `None` for unknown values.
pub fn proc_kind_from_str(s: &str) -> Option<ProcEventKind> {
    match s {
        "shell_spawned" => Some(ProcEventKind::ShellSpawned),
        "shell_exited" => Some(ProcEventKind::ShellExited),
        "teardown" => Some(ProcEventKind::Teardown),
        "unexpected_sigkill" => Some(ProcEventKind::UnexpectedSigkill),
        "os_exit_reason" => Some(ProcEventKind::OsExitReason),
        _ => None,
    }
}
