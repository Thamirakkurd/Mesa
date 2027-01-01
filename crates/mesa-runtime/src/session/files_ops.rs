//! Files explorer and code viewer commands (Section 8).
//!
//! Directory walks, reads and Quick Edit writes run host-side on
//! `<data_dir>/workspace/<project>` via [`crate::files`] on `spawn_blocking`;
//! the git badges are the one guest touchpoint (`git status --porcelain`
//! through the existing runner, computed once per listing).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use mesa_proto::{
    ClientBody, DaemonBody, FileContent, FileWork, FilesListing, GitOp, Notice, SameName,
};

use super::made_ops::gone;
use super::{AuxEvent, Session};
use crate::files::pack::pack;
use crate::files::work::{self, Picked};
use crate::files::{self, tree};

/// How the work on some files ended.
enum Done {
    Said(String),
    /// Nothing is done yet, for these are already there.
    SameNames(Vec<String>),
    /// This file is ready to be saved on the phone.
    Packed(PathBuf),
}

/// `to` is the project called `to_name` that files go to, and `exports` the folder for those
/// that leave Mesa.
fn do_work(
    picked: &Picked,
    (to_name, to): (&str, &Path),
    exports: &Path,
    work: FileWork,
) -> Result<Done, String> {
    let said = match work {
        FileWork::Bring {
            rel,
            moving,
            same_name,
            ..
        } => {
            if same_name == SameName::Ask {
                let taken = work::taken(picked, to, &rel)?;
                if !taken.is_empty() {
                    return Ok(Done::SameNames(taken));
                }
            }
            let count = work::bring(picked, to, &rel, moving, same_name)?;
            let word = if moving { "moved" } else { "copied" };
            match (count, picked.names.as_slice()) {
                (0, _) => format!("Nothing was {word}"),
                (1, [name]) => format!("“{name}” was {word} to {to_name}"),
                _ => format!("{count} of {} {word} to {to_name}", picked.names.len()),
            }
        }
        FileWork::Rename { to } => {
            work::rename(picked, &to)?;
            format!("Renamed to “{to}”")
        }
        FileWork::Delete => {
            work::delete(picked)?;
            match picked.names.as_slice() {
                [name] => format!("“{name}” is deleted"),
                names => format!("{} deleted", names.len()),
            }
        }
        FileWork::Save => {
            let packed = pack(picked, exports, to_name)?;
            return Ok(Done::Packed(packed));
        }
        FileWork::NewFolder { name } => {
            work::new_folder(&picked.root, &picked.rel, &name)?;
            format!("“{name}” is ready")
        }
    };
    Ok(Done::Said(said))
}

impl Session {
    /// Dispatch the Files control bodies; other commands are ignored.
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
            ClientBody::WorkOnFiles {
                project_id,
                rel,
                names,
                show_hidden,
                work,
            } => {
                self.work_on_files(project_id, (rel, names), show_hidden, work)
                    .await;
            }
            _ => {}
        }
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

    /// Reads the git badges (`M`/`??` rows) of a project. It runs git, so it is called beside
    /// the session.
    fn badge_reader(
        &self,
        root_path: &str,
    ) -> impl FnOnce() -> HashMap<String, String> + Send + 'static {
        let launcher = self.shared.launcher();
        let token = self
            .shared
            .provider_key("git_pat")
            .filter(|value| !value.is_empty());
        let workspace = self.shared.workspace_root();
        let root_path = root_path.to_owned();
        move || {
            let Some(launcher) = launcher else {
                return HashMap::new();
            };
            let status = crate::git::run_git(
                &launcher,
                &workspace,
                Some(&root_path),
                GitOp::Status,
                token.as_deref(),
            );
            match status {
                // Non-repo projects land here with ok=false; their error text
                // must never be parsed as porcelain rows.
                Ok(result) if result.ok => files::parse_porcelain(&result.output),
                _ => HashMap::new(),
            }
        }
    }

    /// Show a folder at once, with the marks that git gave last. It can take its time to say what
    /// has changed since, so new marks follow.
    async fn list_project_dir(&mut self, project_id: String, rel: String, show_hidden: bool) {
        let Some((pid, root_path, root)) = self.project_root(&project_id).await else {
            self.emit_notice("files", false, "Select a project first")
                .await;
            return;
        };
        let known = match &self.git_marks {
            (project, marks) if *project == pid => marks.clone(),
            _ => HashMap::new(),
        };
        let look = move |marks: &HashMap<String, String>| {
            tree::list_dir(&pid, &root, &rel, show_hidden, marks)
        };
        let result = tokio::task::spawn_blocking(move || {
            let listing = look(&known);
            (listing, look, known)
        })
        .await;
        match result {
            Ok((Ok(listing), look, known)) => {
                self.emit(DaemonBody::FilesListing(listing)).await;
                let (read, tx) = (self.badge_reader(&root_path), self.aux_tx.clone());
                tokio::task::spawn_blocking(move || {
                    let marks = read();
                    if let Some(listing) = look(&marks).ok().filter(|_| marks != known) {
                        let _ = tx.send(AuxEvent::GitMarks(marks, Box::new(listing)));
                    }
                });
            }
            Ok((Err(err), ..)) => self.emit_notice("files", false, err).await,
            Err(err) => {
                self.emit_notice("files", false, format!("Listing failed: {err}"))
                    .await;
            }
        }
    }

    pub(super) async fn on_git_marks(
        &mut self,
        marks: HashMap<String, String>,
        folder: FilesListing,
    ) {
        self.git_marks = (folder.project_id.clone(), marks);
        self.emit(DaemonBody::MarkedFolder(folder)).await;
    }

    /// Copy, move, rename or delete files for the user. A large folder takes its time, so it
    /// runs beside the session.
    async fn work_on_files(
        &mut self,
        project_id: String,
        picked: (String, Vec<String>),
        show_hidden: bool,
        work: FileWork,
    ) {
        let from = self.project_root(&project_id).await;
        let to = match &work {
            FileWork::Bring { project_id, .. } => self.project_root(project_id).await,
            _ => from.clone(),
        };
        let (Some((pid, root_path, root)), Some((_, to_name, to_root))) = (from, to) else {
            let gone = "This project is gone";
            return self.emit_notice("files", false, gone).await;
        };
        let badges = self.badge_reader(&root_path);
        let exports = self.shared.data_dir().join("cache").join("exports");
        let shared = Arc::clone(&self.shared);
        let tx = self.aux_tx.clone();
        tokio::task::spawn_blocking(move || {
            let show = |body| drop(tx.send(AuxEvent::Show(Box::new(body))));
            let (rel, names) = picked;
            let picked = Picked { root, rel, names };
            let done = match do_work(&picked, (&to_name, &to_root), &exports, work) {
                Ok(Done::SameNames(names)) => return show(DaemonBody::SameNames(names)),
                Ok(Done::Packed(path)) => {
                    // Android asks where it goes, and tells how that ended.
                    let path = path.to_string_lossy();
                    let _ = shared.transport.host_request("save_file", &path);
                    Ok(None)
                }
                Ok(Done::Said(text)) => Ok(Some(text)),
                Err(err) => Err(err),
            };
            // Also after an error, for a part of it may be done.
            match tree::list_dir(&pid, &picked.root, &picked.rel, show_hidden, &badges()) {
                Ok(listing) => show(DaemonBody::FilesListing(listing)),
                Err(err) => log::warn!("the folder could not be listed again: {err}"),
            }
            let ok = done.is_ok();
            if let Some(text) = done.unwrap_or_else(Some) {
                show(DaemonBody::Notice(Notice {
                    scope: "files".to_owned(),
                    ok,
                    text,
                }));
            }
        });
    }

    /// Open a file that Mesa has just made, and list its folder again.
    pub(super) async fn show_new_file(&mut self, project_id: &str, rel: &str) {
        let folder = rel.rsplit_once('/').map_or("", |(folder, _)| folder);
        self.list_project_dir(project_id.to_owned(), folder.to_owned(), false)
            .await;
        self.read_project_file(project_id.to_owned(), rel.to_owned())
            .await;
    }

    /// Read one project file for the code viewer.
    async fn read_project_file(&mut self, project_id: String, rel: String) {
        if rel.starts_with('/') || rel.starts_with("chat:") {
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
            if self.active_project_id().await.as_deref() != Some(project_id) {
                return self.emit_notice("files", false, gone(path)).await;
            }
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
}
