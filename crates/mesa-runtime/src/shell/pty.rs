//! POSIX PTY creation and window-size control for real shell sessions.

use std::ffi::CStr;
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};

/// Master/slave ends of one PTY, both immediately marked close-on-exec.
pub struct PtyPair {
    pub master: OwnedFd,
    pub slave: OwnedFd,
}

/// Open a PTY pair with the given initial window size.
pub fn open_pty(cols: u16, rows: u16) -> io::Result<PtyPair> {
    let flags = libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC;
    // SAFETY: posix_openpt only reads integer flags; no pointers are involved.
    let master_raw = unsafe { libc::posix_openpt(flags) };
    if master_raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: this fd was just returned and is not owned anywhere else.
    let master = unsafe { OwnedFd::from_raw_fd(master_raw) };
    set_cloexec(master.as_raw_fd())?;

    // SAFETY: grantpt/unlockpt act only on the master fd we own.
    if unsafe { libc::grantpt(master.as_raw_fd()) } < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: unlockpt acts only on the master fd we own.
    if unsafe { libc::unlockpt(master.as_raw_fd()) } < 0 {
        return Err(io::Error::last_os_error());
    }

    let mut name = [0 as libc::c_char; 128];
    // SAFETY: name is a writable buffer of `name.len()` bytes, passed with its length.
    let rc = unsafe { libc::ptsname_r(master.as_raw_fd(), name.as_mut_ptr(), name.len()) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: ptsname_r NUL-terminates the buffer on success.
    let path = unsafe { CStr::from_ptr(name.as_ptr()) };

    // SAFETY: path is a NUL-terminated string from ptsname_r; flags are integers.
    let slave_raw = unsafe { libc::open(path.as_ptr(), flags) };
    if slave_raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: this fd was just returned and is not owned anywhere else.
    let slave = unsafe { OwnedFd::from_raw_fd(slave_raw) };
    set_winsize(slave.as_fd(), cols, rows)?;
    Ok(PtyPair { master, slave })
}

/// Apply a `TIOCSWINSZ` request; the kernel delivers `SIGWINCH` to the
/// foreground process group of the terminal.
pub fn set_winsize(fd: BorrowedFd<'_>, cols: u16, rows: u16) -> io::Result<()> {
    let ws = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: TIOCSWINSZ reads one `winsize` value from the caller; fd is valid.
    if unsafe { libc::ioctl(fd.as_raw_fd(), libc::TIOCSWINSZ, &ws) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn set_cloexec(fd: RawFd) -> io::Result<()> {
    // SAFETY: F_GETFD takes no pointer argument and fd is owned by the caller.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: F_SETFD takes an integer argument only.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
