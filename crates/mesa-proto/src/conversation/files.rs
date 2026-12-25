//! GitHub browser rows and the Files tab.

use serde::{Deserialize, Serialize};

/// One repository row in the GitHub browser; never carries a token.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHubRepo {
    pub full_name: String,
    pub private: bool,
    pub default_branch: String,
    pub clone_url: String,
    pub html_url: String,
}

/// Short-lived GitHub device-flow prompt shown to the user (not a token).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHubDeviceFlow {
    pub user_code: String,
    pub verification_url: String,
}

/// One row of a project file listing (Files tab). `path` is project-relative
/// with `/` separators; `badge` is empty for a clean file, `M` for modified
/// and `??` for untracked (from the guest `git status --porcelain`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size_bytes: u64,
    pub badge: String,
}

/// One directory listing of a project; `truncated` when the 2000-entry cap hit.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilesListing {
    pub project_id: String,
    /// Project-relative directory that was listed (`""` for the root).
    pub rel: String,
    pub entries: Vec<FileEntry>,
    pub truncated: bool,
}

/// Content of one project file for the code viewer. Files over 1 MiB or not
/// valid UTF-8 text come back with `binary: true` and empty `content`;
/// `mtime_ns` is the on-disk modification time the Quick Edit stale-write
/// guard compares against. `content_sha256` is the hex SHA-256 of the exact
/// file bytes read (empty for too-large files, which are never editable):
/// Android filesystems can stamp two writes inside one coarse timestamp
/// tick with the same `mtime_ns`, so the Quick Edit guard compares this
/// fingerprint (plus `size_bytes`) as well, never `mtime_ns` alone.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileContent {
    pub project_id: String,
    pub rel: String,
    pub content: String,
    pub size_bytes: u64,
    pub mtime_ns: u64,
    #[serde(default)]
    pub content_sha256: String,
    pub binary: bool,
}

/// What the user does with files in the Files tab. No model can ask for this: a chat sees only
/// its own project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileWork {
    /// Copy or move them into the folder `rel` of this or another project.
    Bring {
        project_id: String,
        rel: String,
        moving: bool,
        same_name: SameName,
    },
    Rename {
        to: String,
    },
    Delete,
    /// Save them on the phone, where the user chooses. Several files become a zip.
    Save,
    NewFolder {
        name: String,
    },
}

/// What happens when a file of that name is already there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SameName {
    /// Do nothing yet, and answer with [`DaemonBody::SameNames`](crate::DaemonBody::SameNames).
    Ask,
    Replace,
    KeepBoth,
    Skip,
}

/// The address of a server on this phone, tidied up. `None` for every other one.
///
/// Only `http://localhost:<port>/...` and `http://127.0.0.1:<port>/...` pass, without a name or
/// password in them. Mesa may load pages without encryption from nowhere else.
pub fn server_url(input: &str) -> Option<String> {
    let raw = input.trim();
    if raw.is_empty() || raw.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
        return None;
    }
    let (scheme, rest) = raw.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") {
        return None;
    }
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(authority_end);
    if authority.contains('@') {
        return None;
    }
    let (host, port_text) = authority.split_once(':')?;
    if !host.eq_ignore_ascii_case("localhost") && host != "127.0.0.1" {
        return None;
    }
    if port_text.is_empty() || !port_text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let port: u32 = port_text.parse().ok()?;
    if port == 0 || port > 65535 {
        return None;
    }
    let host = host.to_ascii_lowercase();
    let path = if tail.is_empty() {
        "/".to_owned()
    } else if tail.starts_with('/') {
        tail.to_owned()
    } else {
        format!("/{tail}")
    };
    Some(format!("http://{host}:{port}{path}"))
}
