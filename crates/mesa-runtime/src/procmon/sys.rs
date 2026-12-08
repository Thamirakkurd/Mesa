//! Thin `libc::sysconf` wrappers; the only `libc` user in this section.

/// Host page size, falling back to 4 KiB when `sysconf` fails.
pub fn host_page_size() -> u32 {
    let value = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if value <= 0 {
        4096
    } else {
        value as u32
    }
}

/// Clock ticks per second, falling back to 100.
pub fn clk_tck() -> u64 {
    let value = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if value <= 0 {
        100
    } else {
        value as u64
    }
}

/// Online CPU count, falling back to 1.
pub fn online_cpus() -> u64 {
    let value = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) };
    if value <= 0 {
        1
    } else {
        value as u64
    }
}

/// PID of the daemon process, used as the root of the descendant tree.
pub fn daemon_pid() -> u32 {
    std::process::id()
}

#[cfg(test)]
mod tests {
    use super::{clk_tck, daemon_pid, host_page_size, online_cpus};

    #[test]
    fn sysconf_values_are_sane() {
        assert!(host_page_size() >= 4096);
        assert!(clk_tck() > 0);
        assert!(online_cpus() >= 1);
        assert!(daemon_pid() > 0);
    }
}
