//! Real POSIX PTY shell sessions with deterministic process-group teardown.

pub mod io;
pub mod launch;
pub mod pty;
pub mod reap;
pub mod spawn;
pub mod teardown;

pub use io::{start_io, ShellIo};
pub use launch::{
    build_exec_plan, ExecPlan, GuestExec, LaunchOptions, ShellLauncher, CHIP, SHARE,
};
pub use pty::{open_pty, set_winsize, PtyPair};
pub use reap::{default_reap_mode, ExitKind, ExitRecord, ReapMode};
pub use spawn::{spawn, SpawnedChild};
pub use teardown::{teardown, TeardownReport};

use std::os::fd::{AsFd, OwnedFd};
use std::time::Instant;

use tokio::sync::mpsc::Receiver;

/// One live shell: monotonic generation, leader pid, PTY and both IO pumps.
pub struct ShellSession {
    pub generation: u64,
    pub pid: i32,
    pub no_seccomp: bool,
    pub started: Instant,
    master: OwnedFd,
    io: ShellIo,
    done: bool,
}

impl ShellSession {
    /// Open a PTY, build the exec plan, fork the session leader and start IO.
    pub fn start(l: &ShellLauncher, o: LaunchOptions) -> std::io::Result<Self> {
        let pty = open_pty(o.cols, o.rows)?;
        let plan = build_exec_plan(l, &o)?;
        let child = spawn(&plan, pty)?;
        let io = start_io(child.master.as_fd())?;
        Ok(Self {
            generation: 0,
            pid: child.pid,
            no_seccomp: o.no_seccomp,
            started: Instant::now(),
            master: child.master,
            io,
            done: false,
        })
    }

    /// Stamp this session with its actor-assigned monotonic generation id.
    pub fn with_generation(mut self, generation: u64) -> Self {
        self.generation = generation;
        self
    }

    /// `setsid()` made the child pid its own process group and session id.
    pub fn pgid(&self) -> i32 {
        self.pid
    }

    /// Send keystrokes to the PTY master.
    pub fn write_input(&self, bytes: Vec<u8>) -> bool {
        self.io.send_input(bytes)
    }

    /// Set the terminal window; the kernel sends `SIGWINCH` to the foreground group.
    pub fn resize(&self, cols: u16, rows: u16) -> std::io::Result<()> {
        set_winsize(self.master.as_fd(), cols, rows)
    }

    /// Bounded output queue feeding the PTY lane.
    pub fn output_rx(&mut self) -> &mut Receiver<Vec<u8>> {
        &mut self.io.output_rx
    }

    /// Stop both IO pumps, tear down the whole session and reap it.
    pub fn terminate(mut self, mode: ReapMode) -> TeardownReport {
        self.io.close();
        self.done = true;
        teardown(self.pid, mode)
    }

    /// Close IO and disarm the `Drop` kill once the leader has been reaped.
    pub fn disarm(mut self) {
        self.io.close();
        self.done = true;
    }
}

impl Drop for ShellSession {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        // SAFETY: killpg takes scalar arguments only; best effort on drop.
        let _ = unsafe { libc::killpg(self.pid, libc::SIGKILL) };
    }
}
