//! Project CRUD: slugified folders inside the app-private workspace.
//!
//! All filesystem work runs on `spawn_blocking`; every destructive path is
//! guarded by a canonicalized prefix check so a crafted `root_path` can never
//! delete the workspace root or an arbitrary host directory.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use mesa_core::{new_id, now_ms, ProjectSummary};
use tokio::sync::oneshot;

use super::Session;
use crate::conv_writer::ConvCmd;

/// Normalize a user-entered project name into a safe directory component.
pub(super) fn slugify(name: &str) -> String {
    let mut out = String::new();
    let mut dashed = false;
    for ch in name.to_lowercase().chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
            out.push(ch);
            dashed = false;
        } else if !dashed && !out.is_empty() {
            out.push('-');
            dashed = true;
        }
    }
    let trimmed = out.trim_matches(|ch| ch == '-' || ch == '.' || ch == '_');
    let short: String = trimmed.chars().take(48).collect();
    let final_name = short.trim_matches('-');
    if final_name.is_empty() {
        "project".to_owned()
    } else {
        final_name.to_owned()
    }
}

/// Pick `slug`, `slug-2`, `slug-3`, ... until a path does not exist.
fn unique_dir(root: &Path, slug: &str) -> PathBuf {
    let mut candidate = root.join(slug);
    let mut suffix = 2;
    while candidate.exists() {
        candidate = root.join(format!("{slug}-{suffix}"));
        suffix += 1;
    }
    candidate
}

/// Only remove a directory strictly inside `workspace`.
fn remove_project_dir(workspace: &Path, target: &Path) -> io::Result<()> {
    if !target.exists() {
        return Ok(());
    }
    let root = workspace.canonicalize()?;
    let dir = target.canonicalize()?;
    if dir == root || !dir.starts_with(&root) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "project directory is outside the workspace",
        ));
    }
    fs::remove_dir_all(dir)
}

impl Session {
    /// Read the active project id from the writer thread.
    pub(super) async fn active_project_id(&self) -> Option<String> {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::GetActiveProject { reply });
        receiver.await.ok().and_then(|result| result.ok()).flatten()
    }

    /// Root directory name of the active project, if one is selected.
    pub(super) async fn active_project_dir(&self) -> Option<String> {
        let id = self.active_project_id().await?;
        let data = self.load_app_data().await?;
        data.projects
            .into_iter()
            .find(|project| project.id == id)
            .map(|project| project.root_path)
    }

    /// Create an empty folder and make it the active project.
    pub(super) async fn create_project(&mut self, name: String) {
        if self.create_project_inner(name).await.is_some() {
            self.send_app_snapshot().await;
        }
    }

    /// Create a project and return its summary so callers can select it.
    pub(super) async fn create_project_inner(&mut self, name: String) -> Option<ProjectSummary> {
        let name = name.trim().chars().take(120).collect::<String>();
        let name = if name.is_empty() {
            "New project".to_owned()
        } else {
            name
        };
        let workspace = self.shared.workspace_root();
        let slug = slugify(&name);
        let directory = match tokio::task::spawn_blocking(move || {
            fs::create_dir_all(&workspace)?;
            let target = unique_dir(&workspace, &slug);
            fs::create_dir_all(&target)?;
            Ok::<PathBuf, io::Error>(target)
        })
        .await
        {
            Ok(Ok(path)) => path,
            Ok(Err(err)) => {
                self.emit_notice("projects", false, format!("Cannot create folder: {err}"))
                    .await;
                return None;
            }
            Err(err) => {
                self.emit_notice("projects", false, format!("Cannot create folder: {err}"))
                    .await;
                return None;
            }
        };
        let root_path = directory
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("project")
            .to_owned();
        let at = now_ms();
        let id = new_id("proj");
        let summary = ProjectSummary {
            id: id.clone(),
            name,
            root_path,
            git_remote: String::new(),
            default_branch: "main".to_owned(),
            created_at_ms: at,
            last_opened_at_ms: at,
            auto_commit: None,
        };
        self.conv(ConvCmd::CreateProject(summary.clone()));
        self.conv(ConvCmd::SetActiveProject(Some(id)));
        Some(summary)
    }

    /// Select a project, or General for an empty id.
    pub(super) async fn select_project(&mut self, project_id: String) {
        if project_id.is_empty() {
            self.conv(ConvCmd::SetActiveProject(None));
        } else {
            let known = self
                .load_app_data()
                .await
                .is_some_and(|data| data.projects.iter().any(|p| p.id == project_id));
            if !known {
                return;
            }
            self.conv(ConvCmd::SelectProject {
                id: project_id,
                at_ms: now_ms(),
            });
        }
        self.send_app_snapshot().await;
    }

    /// Delete a project row and, optionally, its guarded workspace folder.
    pub(super) async fn delete_project(&mut self, project_id: String, delete_files: bool) {
        let Some(data) = self.load_app_data().await else {
            return;
        };
        let Some(project) = data
            .projects
            .into_iter()
            .find(|project| project.id == project_id)
        else {
            return;
        };
        if delete_files {
            let workspace = self.shared.workspace_root();
            let target = workspace.join(&project.root_path);
            match tokio::task::spawn_blocking(move || remove_project_dir(&workspace, &target)).await
            {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    self.emit_notice("projects", false, format!("Cannot delete folder: {err}"))
                        .await;
                    return;
                }
                Err(err) => {
                    self.emit_notice("projects", false, format!("Cannot delete folder: {err}"))
                        .await;
                    return;
                }
            }
        }
        self.conv(ConvCmd::DeleteProject { id: project_id });
        self.send_app_snapshot().await;
    }
}

#[cfg(test)]
mod tests {
    use super::slugify;

    #[test]
    fn slugify_is_safe_and_bounded() {
        assert_eq!(slugify("  My App!  "), "my-app");
        assert_eq!(slugify("a///b"), "a-b");
        assert_eq!(slugify("!!!"), "project");
        assert_eq!(slugify("../etc"), "etc");
        assert!(slugify(&"x".repeat(80)).len() <= 48);
    }
}
