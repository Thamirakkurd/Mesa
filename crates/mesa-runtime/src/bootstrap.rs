//! Host-testable rootfs bootstrap and PRoot launcher assembly.
//!
//! This module owns every step that used to live in `RootfsInstaller.kt` except
//! the APK-asset copy itself: native-library checks, versioned rootfs staging,
//! the PROOT temp directory and the final [`ShellLauncher`]. It deliberately has
//! no Java bindings so all of it can be exercised in host unit tests; the
//! Android-only bridge lives in a separate, gate-checked module.

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use crate::shell::ShellLauncher;

/// Version marker written by the Rust extractor, replacing Kotlin's constant.
pub const ALPINE_ROOTFS_VERSION: &str = "alpine-3.21.3";

/// Directory roots supplied by the Android host; only Rust interprets them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostDirs {
    pub native_lib_dir: PathBuf,
    pub files_dir: PathBuf,
    pub cache_dir: PathBuf,
}

impl HostDirs {
    pub fn rootfs_dir(&self) -> PathBuf {
        self.files_dir.join("rootfs")
    }

    pub fn staged_archive(&self) -> PathBuf {
        self.cache_dir.join("rootfs.tgz")
    }

    pub fn proot_tmp(&self) -> PathBuf {
        self.cache_dir.join("proot-tmp")
    }

    pub fn proot(&self) -> PathBuf {
        self.native_lib_dir.join("libproot.so")
    }

    pub fn loader(&self) -> PathBuf {
        self.native_lib_dir.join("libproot_loader.so")
    }
}

/// True when the bundled Alpine tree is missing, stale or lacks a runnable
/// BusyBox. Mirrors the old Kotlin `stale || !busybox.canExecute()` check.
pub fn bundled_rootfs_needed(files_dir: &Path) -> bool {
    let rootfs = files_dir.join("rootfs");
    if !crate::rootfs::rootfs_installed(&rootfs, ALPINE_ROOTFS_VERSION) {
        return true;
    }
    !executable(&rootfs.join("bin/busybox"))
}

/// A bundled binary must exist, be a regular file and carry an execute bit.
fn executable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.mode() & 0o111 != 0)
}

/// Check one native library, naming the exact file and directory on failure.
fn require_exec(path: &Path, name: &str, dir: &Path) -> Result<(), String> {
    let meta = fs::metadata(path).map_err(|_| format!("missing {name} in {}", dir.display()))?;
    if !meta.is_file() || meta.mode() & 0o111 == 0 {
        return Err(format!("{name} not executable at {}", path.display()));
    }
    Ok(())
}

/// Stage the rootfs if required, create the temp dir and return the launcher.
///
/// `report` is called before each user-visible step so the HUD advances exactly
/// as it did when Kotlin drove the sequence. Any failure is returned as text for
/// the Android shim to surface; nothing here touches a JVM type.
pub fn bootstrap_shell(
    dirs: &HostDirs,
    report: &mut dyn FnMut(&str),
) -> Result<ShellLauncher, String> {
    report("checking native libs");
    require_exec(&dirs.proot(), "libproot.so", &dirs.native_lib_dir)?;
    require_exec(&dirs.loader(), "libproot_loader.so", &dirs.native_lib_dir)?;

    if bundled_rootfs_needed(&dirs.files_dir) {
        report(&format!("installing rootfs {ALPINE_ROOTFS_VERSION}"));
        let archive = dirs.staged_archive();
        if !archive.is_file() {
            return Err("rootfs asset was not staged".to_owned());
        }
        let rootfs = dirs.rootfs_dir();
        crate::rootfs::extract_rootfs(&archive, &rootfs, ALPINE_ROOTFS_VERSION)
            .map_err(|err| err.to_string())?;
        if let Err(err) = fs::remove_file(&archive) {
            log::warn!("could not remove staged rootfs archive: {err}");
        }
    }

    let tmp_dir = dirs.proot_tmp();
    fs::create_dir_all(&tmp_dir)
        .map_err(|err| format!("cannot create PROOT_TMP_DIR {}: {err}", tmp_dir.display()))?;

    Ok(ShellLauncher::Proot {
        proot: dirs.proot(),
        loader: dirs.loader(),
        vroot: None,
        rootfs: dirs.rootfs_dir(),
        tmp_dir,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    use flate2::write::GzEncoder;
    use flate2::Compression;
    use tar::{Builder, EntryType, Header};

    use super::{
        bootstrap_shell, bundled_rootfs_needed, HostDirs, ShellLauncher, ALPINE_ROOTFS_VERSION,
    };

    fn make_exec(path: &Path) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn dirs() -> (tempfile::TempDir, HostDirs) {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = HostDirs {
            native_lib_dir: tmp.path().join("lib"),
            files_dir: tmp.path().join("files"),
            cache_dir: tmp.path().join("cache"),
        };
        fs::create_dir_all(&dirs.native_lib_dir).unwrap();
        fs::create_dir_all(&dirs.files_dir).unwrap();
        fs::create_dir_all(&dirs.cache_dir).unwrap();
        (tmp, dirs)
    }

    /// Build a minimal gzipped rootfs with an executable BusyBox and `/bin/sh`.
    fn staged_rootfs() -> Vec<u8> {
        let mut tar = Vec::new();
        {
            let mut builder = Builder::new(&mut tar);
            let body = b"#!/bin/sh\n";
            let mut busybox = Header::new_gnu();
            busybox.set_size(body.len() as u64);
            busybox.set_mode(0o755);
            busybox.set_cksum();
            builder
                .append_data(&mut busybox, "bin/busybox", &body[..])
                .unwrap();
            let mut sh = Header::new_gnu();
            sh.set_entry_type(EntryType::Symlink);
            sh.set_size(0);
            sh.set_mode(0o777);
            sh.set_link_name("busybox").unwrap();
            sh.set_cksum();
            builder
                .append_data(&mut sh, "bin/sh", std::io::empty())
                .unwrap();
            builder.finish().unwrap();
        }
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&tar).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn missing_lib_names_the_native_library() {
        let (_tmp, dirs) = dirs();
        let err = bootstrap_shell(&dirs, &mut |_| {}).expect_err("native lib is absent");
        assert!(err.contains("libproot.so"), "{err}");
        assert!(err.contains("missing"), "{err}");
    }

    #[test]
    fn current_marker_and_executable_busybox_mean_no_bootstrap() {
        let (_tmp, dirs) = dirs();
        let rootfs = dirs.rootfs_dir();
        fs::create_dir_all(rootfs.join("bin")).unwrap();
        fs::write(rootfs.join(".mesa-rootfs"), ALPINE_ROOTFS_VERSION).unwrap();
        make_exec(&rootfs.join("bin/busybox"));
        assert!(!bundled_rootfs_needed(&dirs.files_dir));
    }

    #[test]
    fn needed_rootfs_without_staged_archive_is_an_error() {
        let (_tmp, dirs) = dirs();
        make_exec(&dirs.proot());
        make_exec(&dirs.loader());
        assert!(bundled_rootfs_needed(&dirs.files_dir));
        let err = bootstrap_shell(&dirs, &mut |_| {}).expect_err("archive is absent");
        assert_eq!(err, "rootfs asset was not staged");
    }

    #[test]
    fn staged_rootfs_is_extracted_and_launcher_is_proot() {
        let (_tmp, dirs) = dirs();
        make_exec(&dirs.proot());
        make_exec(&dirs.loader());
        fs::write(dirs.staged_archive(), staged_rootfs()).unwrap();

        let mut seen = Vec::new();
        let launcher = bootstrap_shell(&dirs, &mut |msg| seen.push(msg.to_owned()))
            .expect("bootstrap should succeed");
        assert!(matches!(launcher, ShellLauncher::Proot { .. }));
        assert!(seen.iter().any(|msg| msg == "checking native libs"));
        assert!(seen
            .iter()
            .any(|msg| msg.contains("installing rootfs alpine-3.21.3")));
        assert!(!dirs.staged_archive().exists());
        assert!(!bundled_rootfs_needed(&dirs.files_dir));
        assert!(dirs.proot_tmp().is_dir());
    }
}
