//! The guest and the reader must agree on what /workspace means. A General
//! chat never mounts the host's project collection. Give each chat a private
//! output folder, including for tools that write sandbox:/mnt/data links.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::shell::ExecPlan;

pub(crate) fn chat_dir(data: &Path, id: &str) -> Option<PathBuf> {
    let valid = !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    valid.then(|| data.join("chat-files").join(id))
}

/// Private host directory bind-mounted at `/workspace` for a General chat (or draft).
pub(crate) fn chat_workspace(data: &Path, id: &str) -> Option<PathBuf> {
    chat_dir(data, id).map(|dir| dir.join("workspace"))
}

/// Only bind for chat CLIs. Project CLIs already have their own workspace bind.
pub(crate) fn bind_outputs(
    plan: &mut ExecPlan,
    rootfs: &Path,
    id: &str,
    general: bool,
) -> io::Result<()> {
    let data = rootfs
        .parent()
        .ok_or_else(|| io::Error::other("Missing guest home"))?;
    let home = chat_dir(data, id).ok_or_else(|| io::Error::other("Invalid chat id"))?;
    for folder in ["mnt/data", "workspace"] {
        if folder == "workspace" && !general {
            continue;
        }
        let host = home.join(folder);
        for dir in [&host, &rootfs.join(folder)] {
            // Check existing parents before creating anything in the guest.
            crate::pilot::paths::reject_symlinks(dir, data).map_err(io::Error::other)?;
            fs::create_dir_all(dir)?;
            if !confined(data, dir) {
                return Err(io::Error::other("Invalid output folder"));
            }
        }
        plan.bind(&format!("{}:/{folder}", host.display()))?;
    }
    Ok(())
}

/// Reject symlinks even if the target is in another permitted folder. The
/// Android data directory itself may be reached via /data/data.
pub(crate) fn confined(data: &Path, file: &Path) -> bool {
    let (Ok(base), Ok(rel), Ok(actual)) = (
        data.canonicalize(),
        file.strip_prefix(data),
        file.canonicalize(),
    ) else {
        return false;
    };
    base.join(rel) == actual
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;
    use std::os::unix::fs::symlink;

    #[test]
    fn only_general_gets_a_workspace_and_every_chat_gets_its_own_data() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let root = data.join("ubuntu-26.04");
        let binds = |id, general| {
            let mut plan = ExecPlan {
                program: CString::new("vroot").unwrap(),
                argv: vec![CString::new("-r").unwrap()],
                envp: vec![],
            };
            bind_outputs(&mut plan, &root, id, general).unwrap();
            plan.argv
                .into_iter()
                .map(|s| s.into_string().unwrap())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            binds("first", true),
            [
                "-b".to_owned(),
                format!("{}/chat-files/first/mnt/data:/mnt/data", data.display()),
                "-b".to_owned(),
                format!("{}/chat-files/first/workspace:/workspace", data.display()),
                "-r".to_owned(),
            ]
        );
        assert_eq!(
            binds("next", false),
            [
                "-b".to_owned(),
                format!("{}/chat-files/next/mnt/data:/mnt/data", data.display()),
                "-r".to_owned(),
            ]
        );
        assert!(chat_dir(data, "../workspace").is_none());
        symlink(data.join("chat-files/first"), data.join("chat-files/link")).unwrap();
        assert!(!confined(data, &data.join("chat-files/link/workspace")));
    }
}
