//! Files explorer, code viewer and local-preview commands (Section 8).
//!
//! Directory walks, reads and Quick Edit writes run host-side on
//! `<data_dir>/workspace/<project>` via [`crate::files`] on `spawn_blocking`;
//! the git badges are the one guest touchpoint (`git status --porcelain`
//! through the existing runner, computed once per listing). Preview opens are
//! re-validated here before the `open_preview` host request reaches Kotlin.

use std::collections::HashMap;
use std::path::PathBuf;

use mesa_proto::{normalize_preview_url, ClientBody, DaemonBody, FileContent, GitOp};

use super::made_ops::gone;
use super::{AuxEvent, Session};
use crate::files::{self, tree};

/// Bounded preview-console lines kept (and relayed) per page session.
const MAX_PREVIEW_CONSOLE_LINES: usize = 500;

/// Characters kept per preview console line.
const MAX_PREVIEW_CONSOLE_CHARS: usize = 500;

impl Session {
    /// Dispatch Files/preview control bodies; other commands are ignored.
    pub(super) async fn on_files_command(&mut self, body: ClientBody) {
        match body {
            ClientBody::ListDir {
                project_id,
                rel,
                show_hidden,
            } => self.list_project_dir(project_id, rel, show_hidden).await,
            ClientBody::ReadFile { project_id, rel } => {
                self.read_project_file(project_id, rel).await;
            }
            ClientBody::WriteFile {
                project_id,
                rel,
                content,
                expected_mtime_ns,
                expected_content_sha256,
                expected_size_bytes,
            } => {
                self.write_project_file(
                    project_id,
                    rel,
                    content,
                    expected_mtime_ns,
                    expected_content_sha256,
                    expected_size_bytes,
                )
                .await;
            }
            ClientBody::ListLocalPorts => self.spawn_port_discovery(),
            ClientBody::OpenPreview { url, desktop } => self.open_preview(url, desktop).await,
            _ => {}
        }
    }

    /// Run three-tier port discovery off the actor (Tier 2 can take a
    /// `rish` round trip); the result returns as [`AuxEvent::LocalPorts`].
    fn spawn_port_discovery(&self) {
        let aux_tx = self.aux_tx.clone();
        let pilot = self.shared.pilot();
        let hints = self.shared.recent_pty_ports();
        tokio::spawn(async move {
            let found = files::discover_local_ports(Some(&pilot), &hints).await;
            let _ = aux_tx.send(AuxEvent::LocalPorts(found.ports));
        });
    }

    /// Append preview-console lines relayed from the host WebView (plain
    /// strings, no parsing), bounded to the most recent 500 lines.
    pub(super) async fn on_preview_console(&mut self, lines: Vec<String>) {
        let mut fresh: Vec<String> = Vec::new();
        for line in &lines {
            for part in line.lines() {
                let cleaned: String = part
                    .trim_end()
                    .chars()
                    .take(MAX_PREVIEW_CONSOLE_CHARS)
                    .collect();
                if !cleaned.is_empty() {
                    fresh.push(cleaned);
                }
            }
        }
        if fresh.is_empty() {
            return;
        }
        self.preview_console.extend(fresh.iter().cloned());
        if self.preview_console.len() > MAX_PREVIEW_CONSOLE_LINES {
            let excess = self.preview_console.len() - MAX_PREVIEW_CONSOLE_LINES;
            self.preview_console.drain(..excess);
        }
        self.emit(DaemonBody::PreviewConsole { lines: fresh }).await;
    }

    /// Resolve `(project_id, root_path, host_root)` for a files command,
    /// falling back to the active project for an empty id.
    pub(super) async fn project_root(&self, project_id: &str) -> Option<(String, String, PathBuf)> {
        let data = self.load_app_data().await?;
        let wanted = if project_id.trim().is_empty() {
            data.active_project_id.clone()?
        } else {
            project_id.to_owned()
        };
        let project = data.projects.into_iter().find(|p| p.id == wanted)?;
        let workspace = self.shared.workspace_root();
        let root = files::safe_join(&workspace, &project.root_path).ok()?;
        Some((project.id, project.root_path, root))
    }

    /// Git badges for one listing from the guest runner (`M`/`??` rows).
    async fn git_badges(&self, root_path: &str) -> HashMap<String, String> {
        let Some(launcher) = self.shared.launcher() else {
            return HashMap::new();
        };
        let token = self
            .shared
            .provider_key("git_pat")
            .filter(|value| !value.is_empty());
        let workspace = self.shared.workspace_root();
        let root_path = root_path.to_owned();
        let joined = tokio::task::spawn_blocking(move || {
            match crate::git::run_git(
                &launcher,
                &workspace,
                Some(&root_path),
                GitOp::Status,
                token.as_deref(),
            ) {
                // Non-repo projects land here with ok=false; their error text
                // must never be parsed as porcelain rows.
                Ok(result) if result.ok => files::parse_porcelain(&result.output),
                _ => HashMap::new(),
            }
        })
        .await;
        joined.unwrap_or_default()
    }

    /// List one project directory (host walk; badges from the guest runner).
    async fn list_project_dir(&mut self, project_id: String, rel: String, show_hidden: bool) {
        let Some((pid, root_path, root)) = self.project_root(&project_id).await else {
            self.emit_notice("files", false, "Select a project first")
                .await;
            return;
        };
        let badges = self.git_badges(&root_path).await;
        let result = tokio::task::spawn_blocking(move || {
            tree::list_dir(&pid, &root, &rel, show_hidden, &badges)
        })
        .await;
        match result {
            Ok(Ok(listing)) => {
                self.emit(DaemonBody::FilesListing(listing)).await;
            }
            Ok(Err(err)) => self.emit_notice("files", false, err).await,
            Err(err) => {
                self.emit_notice("files", false, format!("Listing failed: {err}"))
                    .await;
            }
        }
    }

    /// Read one project file for the code viewer.
    async fn read_project_file(&mut self, project_id: String, rel: String) {
        if rel.starts_with('/') {
            return self.read_named_file(&project_id, &rel).await;
        }
        let Some((pid, _, root)) = self.project_root(&project_id).await else {
            self.emit_notice("files", false, "Select a project first")
                .await;
            return;
        };
        let result = tokio::task::spawn_blocking(move || tree::read_file(&pid, &root, &rel)).await;
        match result {
            Ok(Ok(content)) => {
                self.emit(DaemonBody::FileContent(content)).await;
            }
            Ok(Err(err)) => self.emit_notice("files", false, err).await,
            Err(err) => {
                self.emit_notice("files", false, format!("Read failed: {err}"))
                    .await;
            }
        }
    }

    /// A file that an answer names by its whole path. In the open project it is one of its
    /// files; elsewhere it can only be read, and keeps its whole path as its name.
    async fn read_named_file(&mut self, project_id: &str, path: &str) {
        let Some(file) = self.made_file(path).await else {
            return self.emit_notice("files", false, gone(path)).await;
        };
        let project = self.active_project_dir().await;
        let inside = project.and_then(|dir| {
            let rest = file.guest.strip_prefix(&format!("/workspace/{dir}/"))?;
            Some(rest.to_owned())
        });
        if let Some(rel) = inside {
            return Box::pin(self.read_project_file(project_id.to_owned(), rel)).await;
        }
        let id = project_id.to_owned();
        let read = move || {
            let folder = file.host.parent().unwrap_or(&file.host).to_owned();
            let content = tree::read_file(&id, &folder, &file.name)?;
            Ok::<_, String>(FileContent {
                rel: file.guest,
                ..content
            })
        };
        match tokio::task::spawn_blocking(read).await {
            Ok(Ok(content)) => self.emit(DaemonBody::FileContent(content)).await,
            Ok(Err(err)) => self.emit_notice("files", false, err).await,
            Err(err) => log::error!("a file could not be read: {err}"),
        }
    }

    /// Quick Edit save. A stale write is refused and the fresh on-disk content
    /// is re-emitted so the viewer updates underneath the editor. The guard
    /// compares the open-time `content_sha256`/size against the current
    /// bytes (plus the legacy mtime fallback), so a same-tick external edit
    /// is refused too; the emitted [`DaemonBody::FileContent`] carries the
    /// new fingerprint the UI stores for the next save.
    async fn write_project_file(
        &mut self,
        project_id: String,
        rel: String,
        content: String,
        expected_mtime_ns: u64,
        expected_content_sha256: String,
        expected_size_bytes: u64,
    ) {
        if rel.starts_with('/') {
            let outside = "Only files of the project can be changed here";
            return self.emit_notice("files", false, outside).await;
        }
        let Some((pid, _, root)) = self.project_root(&project_id).await else {
            self.emit_notice("files", false, "Select a project first")
                .await;
            return;
        };
        let shown_rel = tree::clean_rel(&rel);
        let read_root = root.clone();
        let read_pid = pid.clone();
        let read_rel = rel.clone();
        let result = tokio::task::spawn_blocking(move || {
            tree::write_file(
                &pid,
                &root,
                &rel,
                &content,
                expected_mtime_ns,
                &expected_content_sha256,
                expected_size_bytes,
            )
        })
        .await;
        match result {
            Ok(Ok(saved)) => {
                self.emit(DaemonBody::FileContent(saved)).await;
                self.emit_notice("files", true, format!("Saved {shown_rel}"))
                    .await;
            }
            Ok(Err(err)) => {
                let stale = err.contains("changed on disk");
                self.emit_notice("files", false, err).await;
                if stale {
                    let fresh = tokio::task::spawn_blocking(move || {
                        tree::read_file(&read_pid, &read_root, &read_rel)
                    })
                    .await;
                    if let Ok(Ok(content)) = fresh {
                        self.emit(DaemonBody::FileContent(content)).await;
                    }
                }
            }
            Err(err) => {
                self.emit_notice("files", false, format!("Save failed: {err}"))
                    .await;
            }
        }
    }

    /// Validate a loopback preview URL and hand it to the host WebView shim
    /// as `open_preview` with payload `<url>\t<desktop:0|1>`.
    pub(super) async fn open_preview(&mut self, url: String, desktop: bool) {
        let Some(normalized) = normalize_preview_url(&url) else {
            self.emit_notice(
                "preview",
                false,
                "Enter a loopback URL like http://127.0.0.1:5173/ or just a port",
            )
            .await;
            return;
        };
        // A new page session starts with a clean console buffer.
        self.preview_console.clear();
        let flag = if desktop { "1" } else { "0" };
        if let Err(err) = self
            .shared
            .transport
            .host_request("open_preview", &format!("{normalized}\t{flag}"))
        {
            self.emit_notice("preview", false, format!("Preview failed: {err}"))
                .await;
        }
    }
}
