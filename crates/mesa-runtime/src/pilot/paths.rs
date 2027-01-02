//! vroot guest path -> Android host path translation for `mesa-pilot`.
//!
//! Agents inside the guest see `/workspace/<project>`, `/root/...` and
//! `/tmp/...`. The Shizuku host (`rish`, uid 2000) cannot read Mesa's
//! app-private directories through those guest paths, and SELinux denies
//! `pm install` an app-private path outright, so Mesa reads the file on the
//! host (after translating it here) and streams it over `rish` stdin.
//!
//! Only the three guest prefixes below (plus host paths already under
//! `data_dir`) are accepted. Anything else — relative paths, `..` escapes,
//! NUL bytes — is rejected instead of being guessed at.

use std::path::{Component, Path, PathBuf};

/// Guest prefix bind-mounted to `<data_dir>/workspace` (see `Shared`).
pub const WORKSPACE_PREFIX: &str = "/workspace";
/// Guest `$HOME` prefix inside the Ubuntu rootfs.
pub const ROOT_PREFIX: &str = "/root";
/// Guest scratch prefix inside the Ubuntu rootfs.
pub const TMP_PREFIX: &str = "/tmp";

/// Translate a guest (or already-host) path to a host path under `data_dir`.
///
/// - `/workspace/...` -> `<data_dir>/workspace/...`
/// - `/root/...` -> `<ubuntu_rootfs>/root/...`
/// - `/tmp/...` -> `<ubuntu_rootfs>/tmp/...`
/// - an absolute host path already under `data_dir` passes through unchanged
///
/// The Ubuntu root is resolved through [`crate::ubuntu::ubuntu_rootfs_dir`]
/// so this translation can never drift from the real rootfs layout.
pub fn guest_to_host(data_dir: &Path, guest: &str) -> Result<PathBuf, String> {
    let guest = guest.trim();
    if guest.is_empty() {
        return Err("empty path".to_owned());
    }
    if guest.contains('\0') {
        return Err(format!("invalid path with NUL byte: {guest:?}"));
    }
    let path = Path::new(guest);
    for component in path.components() {
        if component == Component::ParentDir {
            return Err(format!("path must not contain '..': {guest}"));
        }
    }
    if let Some(rest) = strip_prefix(guest, WORKSPACE_PREFIX) {
        return join_checked(data_dir.join("workspace"), rest, guest);
    }
    let ubuntu = crate::ubuntu::ubuntu_rootfs_dir(data_dir);
    if let Some(rest) = strip_prefix(guest, ROOT_PREFIX) {
        return join_checked(ubuntu.join("root"), rest, guest);
    }
    if let Some(rest) = strip_prefix(guest, TMP_PREFIX) {
        return join_checked(ubuntu.join("tmp"), rest, guest);
    }
    Err(format!(
        "unsupported path {guest}: use /workspace/..., /root/..., /tmp/..."
    ))
}

/// Reject a translated path that escapes its allowed roots, e.g. through a
/// symlink an agent planted in `/workspace` or the Ubuntu rootfs.
///
/// Checked, in order:
/// - no symlink at the leaf, or at any existing intermediate component;
/// - when the leaf exists, its canonical path stays inside `workspace/` or
///   `ubuntu/{root,tmp}`;
/// - otherwise the canonical parent plus the leaf name stays inside them.
pub fn verify_confined(data_dir: &Path, host: &Path) -> Result<(), String> {
    if !host.is_absolute() {
        return Err(format!("path must be absolute: {}", host.display()));
    }
    let bases = [
        data_dir.join("workspace"),
        crate::ubuntu::ubuntu_rootfs_dir(data_dir).join("root"),
        crate::ubuntu::ubuntu_rootfs_dir(data_dir).join("tmp"),
    ];
    let base = bases
        .iter()
        .find(|base| host.starts_with(base))
        .ok_or_else(|| format!("path outside allowed roots: {}", host.display()))?;
    reject_symlinks(host, base)?;
    let resolved = match host.canonicalize() {
        Ok(path) => path,
        Err(_) => {
            let parent = host
                .parent()
                .ok_or_else(|| "path has no parent".to_owned())?;
            let name = host
                .file_name()
                .ok_or_else(|| "path has no file name".to_owned())?;
            match parent.canonicalize() {
                Ok(dir) => dir.join(name),
                Err(_) => return Ok(()),
            }
        }
    };
    let canonical_bases = bases.iter().filter_map(|base| base.canonicalize().ok());
    for base in canonical_bases {
        if resolved.starts_with(&base) {
            return Ok(());
        }
    }
    Err(format!(
        "path escapes allowed roots: {} -> {}",
        host.display(),
        resolved.display()
    ))
}

/// Walk `host` from `base` down and reject a symlink at any existing level.
pub(crate) fn reject_symlinks(host: &Path, base: &Path) -> Result<(), String> {
    let relative = host.strip_prefix(base).unwrap_or(host);
    let mut current = base.to_path_buf();
    for component in relative.components() {
        current.push(component);
        match std::fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(format!("symlink not allowed: {}", current.display()));
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
    if let Ok(meta) = std::fs::symlink_metadata(base) {
        if meta.file_type().is_symlink() {
            return Err(format!("symlink not allowed: {}", base.display()));
        }
    }
    Ok(())
}

/// Remainder after `prefix` when `guest` is exactly `prefix` or `prefix/...`.
///
/// The trailing-slash boundary stops `/workspace2/...` matching `/workspace`.
fn strip_prefix<'a>(guest: &'a str, prefix: &str) -> Option<&'a str> {
    if guest == prefix {
        return Some("");
    }
    guest
        .strip_prefix(prefix)
        .and_then(|rest| rest.strip_prefix('/'))
}

/// Join a checked relative remainder onto `base`, one normal component at a
/// time, so no `..`, root or prefix component can escape `base`.
fn join_checked(base: PathBuf, rest: &str, original: &str) -> Result<PathBuf, String> {
    let mut joined = base;
    for component in Path::new(rest).components() {
        match component {
            Component::Normal(name) => joined.push(name),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("unsafe path component in {original}"));
            }
        }
    }
    Ok(joined)
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{guest_to_host, verify_confined};

    #[test]
    fn guest_prefixes_map_onto_host_roots() {
        let data = PathBuf::from("/data/data/com.thamir.mesa/files");
        assert_eq!(
            guest_to_host(&data, "/workspace/demo/app.apk").expect("workspace"),
            data.join("workspace/demo/app.apk")
        );
        assert_eq!(
            guest_to_host(&data, "/workspace").expect("workspace root"),
            data.join("workspace")
        );
        let ubuntu = crate::ubuntu::ubuntu_rootfs_dir(&data);
        assert_eq!(
            guest_to_host(&data, "/root/.dsh/settings.yaml").expect("root"),
            ubuntu.join("root/.dsh/settings.yaml")
        );
        assert_eq!(
            guest_to_host(&data, "/tmp/cap.png").expect("tmp"),
            ubuntu.join("tmp/cap.png")
        );
        // Whitespace around an agent-supplied path is harmless.
        assert_eq!(
            guest_to_host(&data, "  /workspace/demo/app.apk  ").expect("trimmed"),
            data.join("workspace/demo/app.apk")
        );
    }

    #[test]
    fn host_paths_under_data_dir_do_not_pass_through() {
        let data = PathBuf::from("/data/data/com.thamir.mesa/files");
        // App-private databases and the provider vault must stay unreachable.
        for host in [
            data.join("mesa.db"),
            data.join("provider_keys.enc"),
            data.join("workspace/demo/app.apk"),
        ] {
            assert!(
                guest_to_host(&data, &host.display().to_string()).is_err(),
                "{} must be rejected",
                host.display()
            );
        }
    }

    #[test]
    fn verify_confined_accepts_paths_inside_workspace_and_ubuntu() {
        let tmp = std::env::temp_dir().join(format!("mesa-confine-ok-{}", std::process::id()));
        let data = tmp.join("files");
        std::fs::create_dir_all(data.join("workspace/demo")).expect("workspace");
        std::fs::create_dir_all(crate::ubuntu::ubuntu_rootfs_dir(&data).join("tmp")).expect("tmp");
        assert!(verify_confined(&data, &data.join("workspace/demo/app.apk")).is_ok());
        assert!(verify_confined(
            &data,
            &crate::ubuntu::ubuntu_rootfs_dir(&data).join("tmp/x.png")
        )
        .is_ok());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn verify_confined_rejects_paths_outside_roots() {
        let data = PathBuf::from("/data/data/com.thamir.mesa/files");
        assert!(verify_confined(&data, &data.join("mesa.db")).is_err());
        assert!(verify_confined(&data, Path::new("/etc/passwd")).is_err());
        assert!(verify_confined(&data, Path::new("workspace/relative")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn verify_confined_rejects_symlink_escape() {
        let tmp = std::env::temp_dir().join(format!("mesa-confine-link-{}", std::process::id()));
        let data = tmp.join("files");
        let outside = tmp.join("outside");
        std::fs::create_dir_all(data.join("workspace/demo")).expect("workspace");
        std::fs::create_dir_all(&outside).expect("outside");
        std::fs::write(outside.join("secret.enc"), b"secret").expect("secret");
        // Leaf symlink: /workspace/demo/evil -> outside/secret.enc
        std::os::unix::fs::symlink(outside.join("secret.enc"), data.join("workspace/demo/evil"))
            .expect("leaf link");
        assert!(verify_confined(&data, &data.join("workspace/demo/evil")).is_err());
        // Intermediate symlink: /workspace/demo/dir -> outside
        std::os::unix::fs::symlink(&outside, data.join("workspace/demo/dir")).expect("dir link");
        assert!(verify_confined(&data, &data.join("workspace/demo/dir/secret.enc")).is_err());
        // A plain file inside the workspace is still fine.
        assert!(verify_confined(&data, &data.join("workspace/demo/plain.apk")).is_ok());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn unsafe_and_unknown_paths_are_rejected() {
        let data = PathBuf::from("/data/data/com.thamir.mesa/files");
        for guest in [
            "../etc/passwd",
            "/workspace/../secret.apk",
            "/workspace/demo/../../etc/passwd",
            "/root/../tmp/x",
            "/etc/passwd",
            "/data/local/tmp/app.apk",
            "/workspace2/app.apk",
            "/rootx/file",
            "relative/app.apk",
            "workspace/app.apk",
            "",
            "   ",
        ] {
            assert!(
                guest_to_host(&data, guest).is_err(),
                "{guest:?} must be rejected"
            );
        }
        assert!(guest_to_host(&data, "/workspace/demo\0app.apk").is_err());
        // A host path outside data_dir must not pass through either.
        assert!(guest_to_host(&data, "/data/data/com.other/files/app.apk").is_err());
    }
}
