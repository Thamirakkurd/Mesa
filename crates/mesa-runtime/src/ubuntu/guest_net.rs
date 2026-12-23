//! Best-effort guest DNS and apt fixups for the Ubuntu PRoot tree.
//!
//! Ubuntu Base ships an `etc/resolv.conf` symlink into systemd-resolved, which
//! does not exist inside PRoot. Without a real file apt cannot resolve the
//! archive mirror. Ubuntu Base also ships no usable `/etc/hosts`, so `localhost`
//! (used by CLI OAuth loopback callbacks) would otherwise fall through to
//! public DNS. These helpers run on the host side (plain `std::fs`) before any
//! guest process is spawned, so no Android API is involved.

use std::fs;
use std::io::{self, ErrorKind};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use tokio::sync::{Mutex, OwnedMutexGuard};

/// Public resolvers that work from an Android network without a stub listener.
pub const RESOLV_CONF: &str =
    "options timeout:2 attempts:3\nnameserver 8.8.8.8\nnameserver 1.1.1.1\n";

/// Minimal loopback map so guest CLI OAuth callbacks resolve locally.
const HOSTS: &str = "127.0.0.1 localhost\n::1 localhost ip6-localhost ip6-loopback\n";

/// Keep apt from trying to drop privileges inside PRoot and retry flaky mirrors.
pub const APT_PROOT_CONF: &str = "APT::Sandbox::User \"root\";\nAcquire::Retries \"3\";\n";

const GIT_CONF: &str = "[core]\n\tcreateObject = rename\n";

/// Appended to every guest `apt-get update` / `apt-get install` invocation so
/// overlapping CLI jobs wait for the dpkg lock instead of colliding on it.
pub const APT_LOCK_OPT: &str = "-o DPkg::Lock::Timeout=60";

/// True when `etc/resolv.conf` must be replaced with a real file.
pub fn resolv_conf_needs_repair(rootfs: &Path) -> bool {
    let path = rootfs.join("etc").join("resolv.conf");
    let meta = match fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(_) => return true,
    };
    if !meta.is_file() {
        return true;
    }
    match fs::read_to_string(&path) {
        Ok(text) => !text.lines().any(|line| line.starts_with("nameserver")),
        Err(_) => true,
    }
}

/// Replace a missing, symlinked, empty or unreadable `etc/resolv.conf`.
///
/// Returns true only when the file was actually rewritten. The replacement is
/// staged and renamed so a concurrent shell never observes a partial file.
pub fn ensure_guest_dns(rootfs: &Path) -> io::Result<bool> {
    if !resolv_conf_needs_repair(rootfs) {
        return Ok(false);
    }
    let etc = rootfs.join("etc");
    fs::create_dir_all(&etc)?;
    let path = etc.join("resolv.conf");
    let is_dir = fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_dir());
    let removed = if is_dir {
        fs::remove_dir_all(&path)
    } else {
        fs::remove_file(&path)
    };
    match removed {
        Ok(()) => {}
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    let staged = etc.join(".resolv.conf.mesa");
    fs::write(&staged, RESOLV_CONF)?;
    fs::rename(&staged, &path)?;
    Ok(true)
}

/// True when `etc/hosts` must be replaced with a real loopback map.
fn hosts_needs_repair(rootfs: &Path) -> bool {
    let path = rootfs.join("etc").join("hosts");
    let meta = match fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(_) => return true,
    };
    if !meta.is_file() {
        return true;
    }
    match fs::read_to_string(&path) {
        Ok(text) => !text.lines().any(|line| {
            let entry = line.split('#').next().unwrap_or("");
            entry
                .split_whitespace()
                .skip(1)
                .any(|field| field == "localhost")
        }),
        Err(_) => true,
    }
}

/// Replace a missing, symlinked, unreadable or `localhost`-less `etc/hosts`.
///
/// Returns true only when the file was actually rewritten. A valid,
/// user-edited file is never clobbered. The replacement is staged and renamed
/// so a concurrent shell never observes a partial file.
pub fn ensure_guest_hosts(rootfs: &Path) -> io::Result<bool> {
    if !hosts_needs_repair(rootfs) {
        return Ok(false);
    }
    let etc = rootfs.join("etc");
    fs::create_dir_all(&etc)?;
    let path = etc.join("hosts");
    let is_dir = fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_dir());
    let removed = if is_dir {
        fs::remove_dir_all(&path)
    } else {
        fs::remove_file(&path)
    };
    match removed {
        Ok(()) => {}
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    let staged = etc.join(".hosts.mesa");
    fs::write(&staged, HOSTS)?;
    fs::rename(&staged, &path)?;
    Ok(true)
}

/// Write the apt sandbox/retry config, but only when its content changed.
pub fn ensure_apt_proot_conf(rootfs: &Path) -> io::Result<bool> {
    let dir = rootfs.join("etc").join("apt").join("apt.conf.d");
    let path = dir.join("99mesa-proot");
    if fs::read_to_string(&path).is_ok_and(|text| text == APT_PROOT_CONF) {
        return Ok(false);
    }
    fs::create_dir_all(&dir)?;
    fs::write(&path, APT_PROOT_CONF)?;
    Ok(true)
}

/// Git gives each new object a second name and removes the first. Android forbids that to
/// apps, so the layer below Ubuntu has to imitate it, at some cost. Git can also just rename
/// the file. A configuration that is there already stays as it is.
pub fn ensure_git_renames(rootfs: &Path) -> io::Result<bool> {
    let path = rootfs.join("etc/gitconfig");
    if fs::symlink_metadata(&path).is_ok() {
        return Ok(false);
    }
    fs::create_dir_all(rootfs.join("etc"))?;
    fs::write(&path, GIT_CONF)?;
    Ok(true)
}

/// Apply all guest network fixups. A failure never blocks a shell launch.
pub fn ensure_guest_network(rootfs: &Path) {
    if let Err(err) = ensure_guest_dns(rootfs) {
        log::warn!("could not repair guest DNS: {err}");
    }
    if let Err(err) = ensure_guest_hosts(rootfs) {
        log::warn!("could not repair guest hosts: {err}");
    }
    if let Err(err) = ensure_apt_proot_conf(rootfs) {
        log::warn!("could not write guest apt config: {err}");
    }
    if let Err(err) = ensure_git_renames(rootfs) {
        log::warn!("could not write guest git config: {err}");
    }
}

/// Single serialized queue for guest install/toolchain jobs (apt + dpkg).
#[derive(Clone, Default)]
pub struct GuestJobs {
    queue: Arc<Mutex<()>>,
    installs: Arc<AtomicU64>,
}

impl GuestJobs {
    /// Hold the queue until the returned guard is dropped.
    pub async fn lock(&self) -> OwnedMutexGuard<()> {
        self.queue.clone().lock_owned().await
    }

    /// The same for a job that installs something, which leaves files behind.
    pub async fn lock_for_install(&self) -> OwnedMutexGuard<()> {
        let guard = self.lock().await;
        self.installs.fetch_add(1, Ordering::Relaxed);
        guard
    }

    /// How many installs there have been.
    pub fn installs(&self) -> u64 {
        self.installs.load(Ordering::Relaxed)
    }

    /// True when another guest job currently holds the queue.
    pub fn is_busy(&self) -> bool {
        self.queue.try_lock().is_err()
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::{Arc, Mutex as StdMutex};
    use std::time::Duration;

    use super::{
        ensure_apt_proot_conf, ensure_git_renames, ensure_guest_dns, ensure_guest_hosts,
        hosts_needs_repair, resolv_conf_needs_repair, GuestJobs, APT_LOCK_OPT, APT_PROOT_CONF,
        HOSTS, RESOLV_CONF,
    };

    #[test]
    fn git_renames_its_objects_unless_the_user_says_otherwise() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("etc/gitconfig");
        assert!(ensure_git_renames(dir.path()).unwrap());
        assert!(fs::read_to_string(&path)
            .unwrap()
            .contains("createObject = rename"));
        fs::write(&path, "[core]\n").unwrap();
        assert!(!ensure_git_renames(dir.path()).unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), "[core]\n");
    }

    #[test]
    fn symlinked_resolv_conf_is_replaced_by_a_regular_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let etc = root.join("etc");
        fs::create_dir_all(&etc).unwrap();
        std::os::unix::fs::symlink(
            "../run/systemd/resolve/stub-resolv.conf",
            etc.join("resolv.conf"),
        )
        .unwrap();

        assert!(resolv_conf_needs_repair(root));
        assert!(ensure_guest_dns(root).unwrap());
        let meta = fs::symlink_metadata(etc.join("resolv.conf")).unwrap();
        assert!(meta.is_file());
        assert!(!meta.file_type().is_symlink());
        assert_eq!(
            fs::read_to_string(etc.join("resolv.conf")).unwrap(),
            RESOLV_CONF
        );
        assert!(!resolv_conf_needs_repair(root));
        assert!(!ensure_guest_dns(root).unwrap());
    }

    #[test]
    fn empty_resolv_conf_is_repaired_and_valid_file_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let etc = root.join("etc");
        fs::create_dir_all(&etc).unwrap();
        let path = etc.join("resolv.conf");
        fs::write(&path, b"").unwrap();

        assert!(resolv_conf_needs_repair(root));
        assert!(ensure_guest_dns(root).unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), RESOLV_CONF);

        fs::write(&path, b"nameserver 1.2.3.4\n").unwrap();
        assert!(!resolv_conf_needs_repair(root));
        assert!(!ensure_guest_dns(root).unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), "nameserver 1.2.3.4\n");
    }

    #[test]
    fn missing_hosts_is_written_with_localhost() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = root.join("etc/hosts");

        assert!(hosts_needs_repair(root));
        assert!(ensure_guest_hosts(root).unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), HOSTS);
        assert!(!hosts_needs_repair(root));
        assert!(!ensure_guest_hosts(root).unwrap());
    }

    #[test]
    fn valid_hosts_file_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let etc = root.join("etc");
        fs::create_dir_all(&etc).unwrap();
        let path = etc.join("hosts");
        let original = "10.0.0.5 myhost\n127.0.0.1 localhost\n";
        fs::write(&path, original).unwrap();

        assert!(!hosts_needs_repair(root));
        assert!(!ensure_guest_hosts(root).unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
    }

    #[test]
    fn inline_comment_cannot_spoof_localhost() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let etc = root.join("etc");
        fs::create_dir_all(&etc).unwrap();
        let path = etc.join("hosts");
        fs::write(&path, "10.0.0.5 myhost # localhost\n").unwrap();

        assert!(hosts_needs_repair(root));
        assert!(ensure_guest_hosts(root).unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), HOSTS);
    }

    #[test]
    fn symlinked_hosts_is_replaced_by_a_regular_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let etc = root.join("etc");
        fs::create_dir_all(&etc).unwrap();
        std::os::unix::fs::symlink("../etc/hostname", etc.join("hosts")).unwrap();

        assert!(hosts_needs_repair(root));
        assert!(ensure_guest_hosts(root).unwrap());
        let meta = fs::symlink_metadata(etc.join("hosts")).unwrap();
        assert!(meta.is_file());
        assert!(!meta.file_type().is_symlink());
        assert_eq!(fs::read_to_string(etc.join("hosts")).unwrap(), HOSTS);
        assert!(!ensure_guest_hosts(root).unwrap());
    }

    #[test]
    fn apt_conf_is_written_once() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = root.join("etc/apt/apt.conf.d/99mesa-proot");

        assert!(ensure_apt_proot_conf(root).unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), APT_PROOT_CONF);
        assert!(!ensure_apt_proot_conf(root).unwrap());
        assert!(APT_LOCK_OPT.contains("DPkg::Lock::Timeout=60"));
    }

    #[tokio::test]
    async fn guest_jobs_serialize_installs() {
        let jobs = GuestJobs::default();
        assert!(!jobs.is_busy());
        let events = Arc::new(StdMutex::new(Vec::<String>::new()));
        let mut handles = Vec::new();
        for n in 0..2 {
            let jobs = jobs.clone();
            let events = events.clone();
            handles.push(tokio::spawn(async move {
                let _guard = jobs.lock().await;
                events.lock().unwrap().push(format!("{n}-start"));
                tokio::time::sleep(Duration::from_millis(20)).await;
                events.lock().unwrap().push(format!("{n}-end"));
            }));
        }
        for handle in handles {
            handle.await.unwrap();
        }
        let events = events.lock().unwrap();
        assert_eq!(events.len(), 4);
        for pair in events.chunks_exact(2) {
            assert!(pair[0].ends_with("-start"), "unexpected event: {}", pair[0]);
            assert_eq!(
                pair[1],
                pair[0].replace("-start", "-end"),
                "jobs interleaved"
            );
        }
        assert!(!jobs.is_busy());
    }
}
