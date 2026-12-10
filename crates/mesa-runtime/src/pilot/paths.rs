//! PRoot guest path -> Android host path translation for `mesa-pilot`.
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
    if path.is_absolute() && path.starts_with(data_dir) {
        return Ok(path.to_path_buf());
    }
    Err(format!(
        "unsupported path {guest}: use /workspace/..., /root/..., /tmp/... \
         or a host path under the Mesa data directory"
    ))
}

/// Remainder after `prefix` when `guest` is exactly `prefix` or `prefix/...`.
///
/// The trailing-slash boundary stops `/workspace2/...` matching `/workspace`.
fn strip_prefix<'a>(guest: &'a str, prefix: &str) -> Option<&'a str> {
    if guest == prefix {
        return Some("");
    }
    guest.strip_prefix(prefix).and_then(|rest| {
        if rest.starts_with('/') {
            Some(&rest[1..])
        } else {
            None
        }
    })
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
    use std::path::PathBuf;

    use super::guest_to_host;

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
    fn host_paths_under_data_dir_pass_through() {
        let data = PathBuf::from("/data/data/com.thamir.mesa/files");
        let host = data.join("workspace/demo/app.apk");
        assert_eq!(
            guest_to_host(&data, &host.display().to_string()).expect("host path"),
            host
        );
        let staged = data.join("ubuntu/tmp/mesa_burst.mp4");
        assert_eq!(
            guest_to_host(&data, &staged.display().to_string()).expect("host tmp"),
            staged
        );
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
