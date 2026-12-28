//! Files that a model made and names in its answer. The page shows pictures and short videos
//! by itself; the rest opens as text, or in another app.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use mesa_proto::{made_kind, Assets, ClientBody, DaemonBody, MadePiece, SENT};

use super::Session;
use crate::pilot::paths::{guest_to_host, verify_confined};

/// So much goes to the page at once. It asks for the next piece itself, so a video never
/// holds up the words of an answer.
const PIECE: u64 = 512 * 1024;
/// Larger files are for another app.
const MOST: u64 = 80 * 1024 * 1024;

/// A file that an answer names.
pub(super) struct MadeFile {
    /// Where the phone has it.
    pub host: PathBuf,
    /// Where Ubuntu has it.
    pub guest: String,
    pub name: String,
}

impl Session {
    pub(super) async fn on_made_command(&mut self, body: ClientBody) {
        match body {
            ClientBody::ReadMade { path, at, known } => {
                let cached = self
                    .sent_read
                    .as_ref()
                    .filter(|(key, _)| at > 0 && key == &path);
                let file = if let Some((_, host)) = cached {
                    Some(host.clone())
                } else {
                    let host = self.made_file(&path).await.map(|file| file.host);
                    if path.starts_with(SENT) {
                        self.sent_read = host.clone().map(|host| (path.clone(), host));
                    }
                    host
                };
                let read = move || {
                    let piece = file.and_then(|file| read_piece(&file, at, known).ok());
                    MadePiece {
                        path,
                        ..piece.unwrap_or_default()
                    }
                };
                if let Ok(piece) = tokio::task::spawn_blocking(read).await {
                    self.emit(DaemonBody::Made(piece)).await;
                }
            }
            ClientBody::OpenMade { path } => {
                let Some(file) = self.made_file(&path).await else {
                    return self.emit_notice("chat", false, gone(&path)).await;
                };
                let asked = serde_json::json!({
                    "path": file.host.to_string_lossy(),
                    "name": file.name,
                });
                let host = &self.shared.transport;
                let _ = host.host_request("open_file", &asked.to_string());
            }
            ClientBody::ListAssets => self.emit_assets().await,
            _ => {}
        }
    }

    async fn emit_assets(&self) {
        let project_id = self.active_project_id().await.unwrap_or_default();
        let Some(project) = self.active_project_dir().await else {
            return;
        };
        let Ok(root) = guest_to_host(self.shared.data_dir(), &format!("/workspace/{project}"))
        else {
            return;
        };
        let look = move || crate::files::assets::find(&root);
        if let Ok((files, more)) = tokio::task::spawn_blocking(look).await {
            let assets = Assets {
                project_id,
                files,
                more,
            };
            self.emit(DaemonBody::Assets(assets)).await;
        }
    }

    /// The file at `path`, which counts from the open project unless it begins with `/`. Only
    /// the workspace and Ubuntu's own folders are looked at, never what Mesa keeps for itself.
    pub(super) async fn made_file(&self, path: &str) -> Option<MadeFile> {
        if let Some(sent) = path.strip_prefix(SENT) {
            return self.sent_file(sent).await;
        }
        let project = self.active_project_dir().await;
        let guest = guest_path(path, project.as_deref());
        let host = guest_to_host(self.shared.data_dir(), &guest).ok()?;
        verify_confined(self.shared.data_dir(), &host).ok()?;
        let name = host.file_name()?.to_string_lossy().into_owned();
        host.is_file().then_some(MadeFile { host, guest, name })
    }

    /// The file that went with a message, from `chat/id/name`.
    async fn sent_file(&self, sent: &str) -> Option<MadeFile> {
        let mut parts = sent.splitn(3, '/');
        let (session_id, id) = (parts.next()?, parts.next()?);
        let file = self.find_file(session_id, id).await?;
        let host = PathBuf::from(file.local_path);
        host.is_file().then_some(MadeFile {
            host,
            guest: file.guest_path,
            name: file.name,
        })
    }
}

pub(super) fn gone(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    format!("{name} is not on the phone any more")
}

/// The whole path of a file that an answer names.
fn guest_path(path: &str, project: Option<&str>) -> String {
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

/// `size` bytes are there in all. `known` is the state that the page has already.
fn read_piece(path: &Path, at: u64, known: u64) -> io::Result<MadePiece> {
    let about = path.metadata()?;
    let since = about.modified()?.duration_since(UNIX_EPOCH);
    // Never 0: that means "nothing is known".
    let stamp = since.map_or(1, |since| (since.as_millis() as u64).max(1));
    let size = about.len();
    let mime = made_kind(&path.to_string_lossy()).map_or("", |(mime, _)| mime);
    if size > MOST || mime.is_empty() {
        return Ok(MadePiece::default());
    }
    let mut bytes = Vec::new();
    if known != stamp {
        let mut file = File::open(path)?;
        file.seek(SeekFrom::Start(at))?;
        file.take(PIECE).read_to_end(&mut bytes)?;
    }
    Ok(MadePiece {
        path: String::new(),
        mime: mime.to_owned(),
        size,
        stamp,
        at,
        bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_counts_from_the_project() {
        let project = Some("shop");
        assert_eq!(guest_path("/root/a.jpg", project), "/root/a.jpg");
        assert_eq!(guest_path("~/a.jpg", project), "/root/a.jpg");
        assert_eq!(
            guest_path("./out/a.jpg", project),
            "/workspace/shop/out/a.jpg"
        );
        assert_eq!(guest_path("a.jpg", None), "/workspace/a.jpg");
    }

    #[test]
    fn a_file_comes_in_pieces_and_only_when_it_is_new() {
        let dir = tempfile::tempdir().expect("folder");
        let path = dir.path().join("clip.mp4");
        let whole: Vec<u8> = (0..PIECE + 10).map(|at| at as u8).collect();
        std::fs::write(&path, &whole).expect("file");
        let first = read_piece(&path, 0, 0).expect("first");
        assert_eq!((first.mime.as_str(), first.size), ("video/mp4", PIECE + 10));
        let next = read_piece(&path, PIECE, 0).expect("next");
        assert_eq!([first.bytes, next.bytes].concat(), whole);
        let same = read_piece(&path, 0, first.stamp).expect("same");
        assert_eq!((same.size, same.bytes.len()), (PIECE + 10, 0));

        std::fs::write(dir.path().join("notes.txt"), "x").expect("file");
        let text = read_piece(&dir.path().join("notes.txt"), 0, 0).expect("text");
        assert_eq!(text, MadePiece::default());
        assert!(read_piece(&dir.path().join("no.png"), 0, 0).is_err());
    }
}
