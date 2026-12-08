//! Fork/exec path: everything the child touches is built before `fork()`.

use std::ffi::c_char;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::ptr;

use super::launch::ExecPlan;
use super::pty::PtyPair;

/// Session leader pid (also its process group id) plus the PTY master.
pub struct SpawnedChild {
    pub pid: i32,
    pub master: OwnedFd,
}

/// Fork a new session and exec the pre-built plan on the PTY slave.
pub fn spawn(plan: &ExecPlan, pty: PtyPair) -> io::Result<SpawnedChild> {
    let PtyPair { master, slave } = pty;
    let mut argv: Vec<*const c_char> = plan.argv.iter().map(|s| s.as_ptr()).collect();
    argv.push(ptr::null());
    let mut envp: Vec<*const c_char> = plan.envp.iter().map(|s| s.as_ptr()).collect();
    envp.push(ptr::null());

    // SAFETY: sigset_t is a POD bitmask; sigemptyset initialises it below.
    let mut empty: libc::sigset_t = unsafe { std::mem::zeroed() };
    // SAFETY: sigemptyset writes to the owned sigset_t just allocated.
    if unsafe { libc::sigemptyset(&mut empty) } != 0 {
        return Err(io::Error::last_os_error());
    }

    // SAFETY: fork takes no arguments; the child only uses pre-built raw values.
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        return Err(io::Error::last_os_error());
    }
    if pid == 0 {
        exec_child(
            plan.program.as_ptr(),
            argv.as_ptr(),
            envp.as_ptr(),
            slave.as_raw_fd(),
            master.as_raw_fd(),
            &empty,
        );
    }

    drop(slave);
    Ok(SpawnedChild { pid, master })
}

/// Async-signal-safe child path. No allocation, format, locks, logging or
/// Rust I/O may appear below: ART blocks signals such as `SIGQUIT`, so the
/// inherited mask is cleared before exec.
fn exec_child(
    program: *const c_char,
    argv: *const *const c_char,
    envp: *const *const c_char,
    slave: RawFd,
    master: RawFd,
    empty: &libc::sigset_t,
) -> ! {
    // SAFETY: every argument is a raw fd or a pointer built before fork and
    // still alive in the child's copy of memory. Each call below is
    // async-signal-safe (setsid, ioctl, dup2, close, sigprocmask, signal,
    // execve, _exit) and none allocates, locks or panics.
    unsafe {
        libc::setsid();
        libc::ioctl(slave, libc::TIOCSCTTY, 0);
        libc::dup2(slave, 0);
        libc::dup2(slave, 1);
        libc::dup2(slave, 2);
        if slave > 2 {
            libc::close(slave);
        }
        libc::close(master);
        libc::sigprocmask(libc::SIG_SETMASK, empty, ptr::null_mut());
        for sig in [
            libc::SIGPIPE,
            libc::SIGINT,
            libc::SIGQUIT,
            libc::SIGTSTP,
            libc::SIGTTIN,
            libc::SIGTTOU,
            libc::SIGHUP,
            libc::SIGCHLD,
        ] {
            libc::signal(sig, libc::SIG_DFL);
        }
        libc::execve(program, argv, envp);
        libc::_exit(127);
    }
}
