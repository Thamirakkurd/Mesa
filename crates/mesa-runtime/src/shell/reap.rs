//! Non-blocking `waitpid` reaping of exited and signalled children.

/// Whether to reap every child or only the explicitly tracked session leader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReapMode {
    TrackedOnly,
    All,
}

/// How a reaped child ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitKind {
    Exited(i32),
    Signaled(i32),
}

/// One reaped child and its decoded exit status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExitRecord {
    pub pid: i32,
    pub kind: ExitKind,
}

/// Default policy: reap all children on Android (PRoot orphans), only tracked
/// leaders on host, so tests cannot steal each other's exit statuses.
#[cfg(target_os = "android")]
pub fn default_reap_mode() -> ReapMode {
    ReapMode::All
}

/// Default policy on host: only reap the explicitly tracked session leaders.
#[cfg(not(target_os = "android"))]
pub fn default_reap_mode() -> ReapMode {
    ReapMode::TrackedOnly
}

/// Reap all eligible children, or just `tracked`, without blocking.
pub fn reap(mode: ReapMode, tracked: &[i32]) -> Vec<ExitRecord> {
    match mode {
        ReapMode::All => reap_all(),
        ReapMode::TrackedOnly => tracked.iter().filter_map(|&pid| wait_one(pid)).collect(),
    }
}

fn reap_all() -> Vec<ExitRecord> {
    let mut out = Vec::new();
    loop {
        let mut status = 0;
        // SAFETY: waitpid writes one c_int into a valid local; -1 means any child.
        let pid = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
        if pid <= 0 {
            break;
        }
        if let Some(kind) = exit_kind(status) {
            out.push(ExitRecord { pid, kind });
        }
    }
    out
}

fn wait_one(pid: i32) -> Option<ExitRecord> {
    let mut status = 0;
    // SAFETY: waitpid writes one c_int into a valid local and pid is a scalar.
    let rc = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
    if rc <= 0 {
        return None;
    }
    exit_kind(status).map(|kind| ExitRecord { pid, kind })
}

fn exit_kind(status: libc::c_int) -> Option<ExitKind> {
    if libc::WIFEXITED(status) {
        Some(ExitKind::Exited(libc::WEXITSTATUS(status)))
    } else if libc::WIFSIGNALED(status) {
        Some(ExitKind::Signaled(libc::WTERMSIG(status)))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::{default_reap_mode, exit_kind, ExitKind, ReapMode};

    #[test]
    fn decodes_exit_and_signal_statuses() {
        assert_eq!(exit_kind(3 << 8), Some(ExitKind::Exited(3)));
        assert_eq!(exit_kind(9), Some(ExitKind::Signaled(9)));
        assert_eq!(exit_kind(0x7f), None);
    }

    #[test]
    fn host_defaults_to_tracked_only() {
        #[cfg(target_os = "android")]
        assert_eq!(default_reap_mode(), ReapMode::All);
        #[cfg(not(target_os = "android"))]
        assert_eq!(default_reap_mode(), ReapMode::TrackedOnly);
    }
}
