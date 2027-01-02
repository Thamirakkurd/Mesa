//! Files that a model made and names in its answer: pictures, short videos, 3D models, sounds, and others.

use serde::{Deserialize, Serialize};

/// What the page can show by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MadeKind {
    Picture,
    Video,
    /// Something in 3D, with its colours and movements.
    Model,
    Sound,
}

/// The kinds of files that can be shown, by the end of their names.
const SHOWN: [(&str, &str, MadeKind); 19] = [
    ("jpg", "image/jpeg", MadeKind::Picture),
    ("jpeg", "image/jpeg", MadeKind::Picture),
    ("png", "image/png", MadeKind::Picture),
    ("gif", "image/gif", MadeKind::Picture),
    ("webp", "image/webp", MadeKind::Picture),
    ("avif", "image/avif", MadeKind::Picture),
    ("svg", "image/svg+xml", MadeKind::Picture),
    ("bmp", "image/bmp", MadeKind::Picture),
    ("mp4", "video/mp4", MadeKind::Video),
    ("m4v", "video/mp4", MadeKind::Video),
    ("webm", "video/webm", MadeKind::Video),
    ("mov", "video/quicktime", MadeKind::Video),
    ("glb", "model/gltf-binary", MadeKind::Model),
    ("wav", "audio/wav", MadeKind::Sound),
    ("ogg", "audio/ogg", MadeKind::Sound),
    ("opus", "audio/ogg", MadeKind::Sound),
    ("mp3", "audio/mpeg", MadeKind::Sound),
    ("m4a", "audio/mp4", MadeKind::Sound),
    ("flac", "audio/flac", MadeKind::Sound),
];

/// The id of a picture that stands in the files of the phone, and not in a message.
pub const MADE_ID: &str = "made:";

/// The path of a file that went with a message begins with this. Its chat, its id and its name
/// follow.
pub const SENT: &str = "sent:";

/// Where the page asks for a file that went with a message.
pub fn sent_path(session_id: &str, id: &str, name: &str) -> String {
    let name = name.rsplit('/').next().unwrap_or(name);
    format!("{SENT}{session_id}/{id}/{name}")
}

/// One piece of a file. The page asks for the next one until it has `size` bytes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MadePiece {
    /// As it was asked for.
    pub path: String,
    pub mime: String,
    /// `0`: there is no such file.
    pub size: u64,
    /// When it was changed last. A new one means other bytes.
    pub stamp: u64,
    pub at: u64,
    pub bytes: Vec<u8>,
}

/// A picture, a 3D model, a sound or a video of a project. Its path counts from the project.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Asset {
    pub path: String,
    pub size_bytes: u64,
}

/// All of them in one project.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Assets {
    pub project_id: String,
    pub files: Vec<Asset>,
    /// There are more than can be shown.
    pub more: bool,
}

/// How to show the file at `path`: its MIME type and what it is.
pub fn made_kind(path: &str) -> Option<(&'static str, MadeKind)> {
    let end = path.rsplit_once('.')?.1.to_ascii_lowercase();
    let found = SHOWN.iter().find(|(name, ..)| *name == end);
    found.map(|(_, mime, kind)| (*mime, *kind))
}

/// The whole path of a file that an answer names.
pub fn made_guest_path(path: &str, project: Option<&str>) -> String {
    if path.starts_with('/') {
        return path.to_owned();
    }
    if let Some(rest) = path.strip_prefix("~/") {
        return format!("/root/{rest}");
    }
    let path = path.trim_start_matches("./");
    match project {
        Some(project) => format!("/workspace/{project}/{path}"),
        None => format!("/workspace/{path}"),
    }
}

/// The path of a file on the phone that a link in an answer leads to. `None`: it leads
/// elsewhere, or nowhere.
pub fn local_file(link: &str) -> Option<String> {
    let link = link.trim();
    // A sandbox link is a guest path, never an authority or a general URI.
    let path = if let Some(path) = link.strip_prefix("sandbox:") {
        if !path.starts_with("/mnt/data/") && !path.starts_with("/workspace/") {
            return None;
        }
        path
    } else if let Some(path) = link.strip_prefix("file://") {
        path.starts_with('/').then_some(path)?
    } else {
        link
    };
    // `https:`, `mailto:`, `javascript:` and all the others.
    let scheme = path.split(['/', '.', '#', '?']).next().unwrap_or("");
    if path.starts_with("//") || path.starts_with('#') || scheme.contains(':') {
        return None;
    }
    let path = path.split(['#', '?']).next().unwrap_or("");
    let path = decode(path);
    // `src/main.rs:42:7` names a line.
    let mut path = path.as_str();
    while let Some((before, line)) = path.rsplit_once(':') {
        if line.is_empty() || !line.bytes().all(|byte| byte.is_ascii_digit()) {
            break;
        }
        path = before;
    }
    // Recheck after decoding. In particular, a Markdown destination cannot
    // impersonate one of the internal sent:, chat: or project: keys.
    if path.is_empty()
        || path.ends_with('/')
        || path.starts_with("//")
        || path.contains([':', '\\'])
        || path.contains(char::is_control)
        || path.split('/').any(|part| part == "..")
    {
        return None;
    }
    Some(path.to_owned())
}

/// Put back what stands as `%20` in an address.
fn decode(path: &str) -> String {
    let bytes = path.as_bytes();
    let mut all = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let hex = path.get(at + 1..at + 3).filter(|_| bytes[at] == b'%');
        match hex.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
            Some(byte) => {
                all.push(byte);
                at += 3;
            }
            None => {
                all.push(bytes[at]);
                at += 1;
            }
        }
    }
    String::from_utf8(all).unwrap_or_else(|_| path.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_to_files_are_told_from_addresses() {
        let file = |link: &str| local_file(link);
        for (link, path) in [
            ("/root/.gemini/a%20b.jpg", "/root/.gemini/a b.jpg"),
            ("file:///root/a.jpg", "/root/a.jpg"),
            ("out/clip.mp4", "out/clip.mp4"),
            ("sandbox:/mnt/data/MESA-F5-A.wav", "/mnt/data/MESA-F5-A.wav"),
            (
                "sandbox:/workspace/Some%20file.zip?x#y",
                "/workspace/Some file.zip",
            ),
            ("./logo.svg?raw=1", "./logo.svg"),
            ("src/main.rs#L42", "src/main.rs"),
            ("src/main.rs:42:7", "src/main.rs"),
            ("سڵاو.png", "سڵاو.png"),
            ("100%.txt", "100%.txt"),
        ] {
            assert_eq!(file(link).as_deref(), Some(path), "{link}");
        }
        for link in [
            "https://a.example/b.png",
            "mailto:a@b.example",
            "javascript:alert(1)",
            "data:text/html,x",
            "//evil.example/x.png",
            "#part",
            "sandbox://server/mnt/data/out.zip",
            "sandbox:/mnt/database/out.zip",
            "sandbox:/mnt/data/%2e%2e/private",
            "sandbox:/root/.ssh/key",
            "file://server/share",
            "sent%3Aother/id/file",
            "project%3Aother/file",
            "chat%3Aother/file",
            "file%00.mp3",
            "%2f%2fhost",
            "../another/project",
            "x%5c..%5cprivate",
            "",
        ] {
            assert_eq!(file(link), None, "{link}");
        }
    }

    #[test]
    fn what_can_be_shown_is_known_by_its_name() {
        assert_eq!(
            made_kind("/a/B.JPG"),
            Some(("image/jpeg", MadeKind::Picture))
        );
        assert_eq!(
            made_kind("clip.webm"),
            Some(("video/webm", MadeKind::Video))
        );
        assert_eq!(
            made_kind("models/man.glb"),
            Some(("model/gltf-binary", MadeKind::Model))
        );
        assert_eq!(made_kind("notes.md"), None);
        assert_eq!(made_kind("png"), None);
    }
}
