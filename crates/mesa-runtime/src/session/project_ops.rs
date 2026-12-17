//! Project CRUD: slugified folders inside the app-private workspace.
//!
//! All filesystem work runs on `spawn_blocking`; every destructive path is
//! guarded by a canonicalized prefix check so a crafted `root_path` can never
//! delete the workspace root or an arbitrary host directory.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use mesa_core::{new_id, now_ms, ProjectSummary};
use mesa_proto::{AppPatch, ClientBody, GitHubRepo, GitOp};
use tokio::sync::oneshot;

use super::{AuxEvent, Session};
use crate::conv_writer::ConvCmd;
use crate::git::repo_name_from_url;
use crate::github;
use crate::writer::WriterCmd;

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

    /// Like [`Self::active_project_id`], but a failed lookup is an `Err`
    /// instead of looking like "General".
    pub(super) async fn active_project_lookup(&self) -> Result<Option<String>, ()> {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::GetActiveProject { reply });
        match receiver.await {
            Ok(Ok(id)) => Ok(id),
            Ok(Err(err)) => {
                log::error!("active project lookup failed: {err}");
                Err(())
            }
            Err(_) => Err(()),
        }
    }

    /// Look up one project row without loading the whole app state.
    pub(super) async fn get_project(&self, id: &str) -> Option<ProjectSummary> {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::GetProject {
            id: id.to_owned(),
            reply,
        });
        match receiver.await {
            Ok(Ok(project)) => project,
            _ => None,
        }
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
        Some(self.register_project_dir(name, directory))
    }

    /// Insert the project row for an existing directory and select it.
    fn register_project_dir(&self, name: String, directory: PathBuf) -> ProjectSummary {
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
        summary
    }

    /// Select a project, or General for an empty id.
    pub(super) async fn select_project(&mut self, project_id: String) {
        if project_id.is_empty() {
            self.conv(ConvCmd::SetActiveProject(None));
        } else {
            if self.get_project(&project_id).await.is_none() {
                return;
            }
            self.conv(ConvCmd::SelectProject {
                id: project_id.clone(),
                at_ms: now_ms(),
            });
        }
        self.emit_project_switched_patch(&project_id).await;
    }

    /// Publish a project switch as one targeted patch: the project row
    /// plus that project's session rows. The active session/messages are
    /// untouched by a switch (same semantics as the old snapshot path);
    /// falls back to a snapshot when a targeted read fails.
    async fn emit_project_switched_patch(&self, project_id: &str) {
        let active_project_id = if project_id.is_empty() {
            None
        } else {
            Some(project_id.to_owned())
        };
        let project = match &active_project_id {
            Some(id) => match self.get_project(id).await {
                Some(row) => Some(row),
                None => {
                    self.send_app_snapshot().await;
                    return;
                }
            },
            None => None,
        };
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::LoadProjectSessions {
            project_id: active_project_id.clone(),
            reply,
        });
        let sessions = match receiver.await {
            Ok(Ok(rows)) => rows,
            _ => {
                self.send_app_snapshot().await;
                return;
            }
        };
        self.emit_patch(AppPatch::ProjectSwitched {
            project,
            active_project_id,
            sessions,
        })
        .await;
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
        // A deleted project's draft must stop watching, rebuilding and recording
        // before any of its folders can be removed underneath the walk.
        self.stop_ui_draft(&project_id).await;
        if delete_files {
            let workspace = self.shared.workspace_root();
            let target = workspace.join(&project.root_path);
            // The project's Draft UI folder lives under the hidden
            // `.mesa-drafts/` tree, outside the project itself, so deleting
            // the project folder would leave an orphaned copy behind.
            let draft_root = project.root_path.clone();
            let draft_workspace = workspace.clone();
            let _ = tokio::task::spawn_blocking(move || {
                if let Ok(dir) =
                    crate::ui_draft::workspace::draft_root(&draft_workspace, &draft_root)
                {
                    let _ = crate::ui_draft::workspace::discard_draft(&dir);
                }
            })
            .await;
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

/// Strip any `userinfo@` from a clone URL so a token can never ride in it.
pub(super) fn sanitize_clone_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return None;
    }
    let with_scheme = if trimmed.contains("://") {
        trimmed.to_owned()
    } else {
        format!("https://{trimmed}")
    };
    let (scheme, rest) = with_scheme.split_once("://")?;
    if scheme != "https" {
        return None;
    }
    // Strip userinfo only from the authority segment, never from the path.
    let authority_end = rest.find('/').unwrap_or(rest.len());
    let (authority, path) = rest.split_at(authority_end);
    let host = authority.rsplit('@').next().unwrap_or(authority);
    let host_and_path = format!("{host}{path}");
    let cleaned = format!("https://{host_and_path}");
    cleaned
        .strip_prefix("https://")?
        .contains('.')
        .then_some(cleaned)
}

/// Starter files for the template flow; each template stays a few plain files.
fn scaffold_template(dir: &Path, template: &str, name: &str) -> io::Result<()> {
    let write = |rel: &str, body: &str| -> io::Result<()> {
        let target = dir.join(rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(target, body)
    };
    match template {
        "rust" => {
            let package = slugify(name).replace('-', "_");
            write(
                "Cargo.toml",
                &format!(
                    "[package]\nname = \"{package}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"
                ),
            )?;
            write(
                "src/main.rs",
                "fn main() { println!(\"Hello from Mesa\"); }\n",
            )?;
        }
        "android" => {
            write(
                "app/build.gradle.kts",
                "// Mesa Android starter placeholder.\n",
            )?;
        }
        "web" => {
            write(
                "index.html",
                "<!doctype html>\n<html><head><title>Mesa project</title></head>\n<body>\n\
                 <h1>Hello from Mesa</h1>\n</body></html>\n",
            )?;
        }
        _ => {}
    }
    write("README.md", &format!("# {name}\n\nCreated in Mesa.\n"))
}

impl Session {
    /// Dispatch the unified `+ New project` sheet commands.
    pub(super) async fn on_project_create_command(&mut self, body: ClientBody) {
        match body {
            ClientBody::CreateQuickProject => {
                if self
                    .create_project_inner("Quick project".to_owned())
                    .await
                    .is_some()
                {
                    self.sync_mcp_configs().await;
                    self.send_app_snapshot().await;
                }
            }
            ClientBody::CreateProjectTemplate { name, template } => {
                self.create_project_template(name, &template).await;
            }
            ClientBody::ImportProjectZip => self.request_zip_import().await,
            ClientBody::CloneProjectUrl { url } => self.clone_project_url(url).await,
            ClientBody::CloneGitHubRepo {
                full_name,
                clone_url,
                default_branch,
            } => {
                let name = full_name
                    .rsplit('/')
                    .next()
                    .filter(|part| !part.is_empty())
                    .unwrap_or("repo")
                    .to_owned();
                self.clone_into_new_project(name, clone_url, default_branch)
                    .await;
            }
            ClientBody::ListGitHubRepos => {
                if self.shared.has_provider_key("git_pat") {
                    self.spawn_github_repos_fetch();
                } else {
                    self.emit(mesa_proto::DaemonBody::GitHubRepos {
                        username: String::new(),
                        repos: Vec::new(),
                        error: "Connect GitHub first".to_owned(),
                    })
                    .await;
                }
            }
            ClientBody::StartGitHubDeviceFlow => self.start_github_device_flow(),
            _ => {}
        }
    }

    /// Named template project: register, scaffold plain files, open Chat.
    async fn create_project_template(&mut self, name: String, template: &str) {
        let template = template.trim().to_ascii_lowercase();
        if !matches!(template.as_str(), "blank" | "rust" | "android" | "web") {
            self.emit_notice("projects", false, "Unknown template")
                .await;
            return;
        }
        let Some(summary) = self.create_project_inner(name).await else {
            return;
        };
        let dir = self.shared.workspace_root().join(&summary.root_path);
        let display = summary.name.clone();
        let scaffolded =
            tokio::task::spawn_blocking(move || scaffold_template(&dir, &template, &display)).await;
        match scaffolded {
            Ok(Ok(())) => {
                self.sync_mcp_configs().await;
                self.send_app_snapshot().await;
            }
            Ok(Err(err)) => {
                self.emit_notice(
                    "projects",
                    false,
                    format!("Template scaffold failed: {err}"),
                )
                .await;
            }
            Err(_) => {
                self.emit_notice("projects", false, "Template scaffold task failed")
                    .await;
            }
        }
    }

    /// Extract a picked ZIP into a fresh project (Rust-only, slip-guarded).
    pub(super) async fn on_project_zip_picked(&mut self, path: &str, name: &str) {
        let stem = Path::new(name)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .filter(|stem| !stem.is_empty())
            .unwrap_or("imported-project")
            .to_owned();
        let workspace = self.shared.workspace_root();
        let source = PathBuf::from(path);
        let slug = slugify(&stem);
        let result = tokio::task::spawn_blocking(move || {
            if let Err(err) = fs::create_dir_all(&workspace) {
                return Err(format!("cannot create {}: {err}", workspace.display()));
            }
            let dest = unique_dir(&workspace, &slug);
            match crate::project_import::extract_zip_safely(&source, &dest) {
                Ok(count) => Ok((dest, count)),
                Err(err) => {
                    let _ = fs::remove_dir_all(&dest);
                    Err(err)
                }
            }
        })
        .await;
        match result {
            Ok(Ok((dest, count))) => {
                self.register_project_dir(stem, dest);
                self.sync_mcp_configs().await;
                self.send_app_snapshot().await;
                self.emit_notice("projects", true, format!("Imported ZIP ({count} files)"))
                    .await;
            }
            Ok(Err(err)) => {
                self.emit_notice("projects", false, format!("ZIP import failed: {err}"))
                    .await;
            }
            Err(_) => {
                self.emit_notice("projects", false, "ZIP import task failed")
                    .await;
            }
        }
    }

    /// Clone a typed HTTPS URL into a new project (full history).
    async fn clone_project_url(&mut self, url: String) {
        let Some(clean) = sanitize_clone_url(&url) else {
            self.emit_notice("projects", false, "Enter a valid HTTPS Git URL")
                .await;
            return;
        };
        let name = repo_name_from_url(&clean);
        self.clone_into_new_project(name, clean, "main".to_owned())
            .await;
    }

    /// Shared tail: create/select the project, remember the remote, clone.
    async fn clone_into_new_project(&mut self, name: String, url: String, branch: String) {
        let Some(clean) = sanitize_clone_url(&url) else {
            self.emit_notice("projects", false, "Invalid clone URL")
                .await;
            return;
        };
        let Some(summary) = self.create_project_inner(name).await else {
            return;
        };
        self.conv(ConvCmd::UpdateProjectGit {
            id: summary.id.clone(),
            remote: clean.clone(),
            branch,
        });
        self.send_app_snapshot().await;
        self.git_command(summary.id, GitOp::Clone { url: clean })
            .await;
    }

    /// Fetch `/user` + `/user/repos` off-actor with the vault token.
    pub(super) fn spawn_github_repos_fetch(&mut self) {
        let token = self.shared.provider_key("git_pat").unwrap_or_default();
        if token.trim().is_empty() {
            return;
        }
        let client = self.http_client();
        let tx = self.aux_tx.clone();
        tokio::spawn(async move {
            let result = github::fetch_repos(&client, &token).await;
            let (username, repos) = match result {
                Ok((login, repos)) => (login, Ok(repos)),
                Err(err) => (String::new(), Err(err)),
            };
            let _ = tx.send(AuxEvent::GitHubReposFetched {
                username,
                result: repos,
            });
        });
    }

    /// Apply one repository fetch and republish the connect state.
    pub(super) async fn on_github_repos_fetched(
        &mut self,
        username: String,
        result: Result<Vec<GitHubRepo>, String>,
    ) {
        match result {
            Ok(repos) => {
                let mut username_json = String::new();
                if !username.is_empty() {
                    self.github_username.clone_from(&username);
                    username_json = serde_json::to_string(&username).unwrap_or_default();
                    self.conv(ConvCmd::SetMeta {
                        key: "github_username".to_owned(),
                        value: Some(username.clone()),
                    });
                }
                self.emit(mesa_proto::DaemonBody::GitHubRepos {
                    username,
                    repos,
                    error: String::new(),
                })
                .await;
                if !username_json.is_empty() {
                    self.emit_setting_patch("github_username", username_json)
                        .await;
                }
            }
            Err(err) => {
                self.emit(mesa_proto::DaemonBody::GitHubRepos {
                    username: self.github_username.clone(),
                    repos: Vec::new(),
                    error: err.clone(),
                })
                .await;
                self.emit_notice("git", false, err).await;
            }
        }
    }

    /// Device flow: prompt frame first, then poll and store the token.
    pub(super) fn start_github_device_flow(&mut self) {
        let client = self.http_client();
        let tx = self.aux_tx.clone();
        let shared = self.shared.clone();
        let writer_tx = self.writer_tx.clone();
        tokio::spawn(async move {
            let (flow, device_code, interval) = match github::request_device_code(&client).await {
                Ok(parts) => parts,
                Err(err) => {
                    let _ = tx.send(AuxEvent::GitHubReposFetched {
                        username: String::new(),
                        result: Err(err),
                    });
                    return;
                }
            };
            let _ = tx.send(AuxEvent::GitHubDeviceFlow(flow));
            match github::poll_device_token(&client, &device_code, interval).await {
                Ok(token) => {
                    shared.set_provider_key("git_pat", &token);
                    if let Err(err) = shared.transport.persist_provider_key("git_pat", &token) {
                        log::error!("GitHub token persistence failed: {err}");
                    }
                    match github::fetch_repos(&client, &token).await {
                        Ok((login, repos)) => {
                            let _ = writer_tx.send(WriterCmd::Conv(Box::new(ConvCmd::SetMeta {
                                key: "github_username".to_owned(),
                                value: Some(login.clone()),
                            })));
                            let _ = tx.send(AuxEvent::GitHubReposFetched {
                                username: login,
                                result: Ok(repos),
                            });
                        }
                        Err(err) => {
                            let _ = tx.send(AuxEvent::GitHubReposFetched {
                                username: String::new(),
                                result: Err(err),
                            });
                        }
                    }
                }
                Err(err) => {
                    let _ = tx.send(AuxEvent::GitHubReposFetched {
                        username: String::new(),
                        result: Err(err),
                    });
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{sanitize_clone_url, scaffold_template, slugify};

    #[test]
    fn clone_urls_drop_embedded_credentials() {
        assert_eq!(
            sanitize_clone_url("https://token:hunter2@github.com/owner/repo.git").as_deref(),
            Some("https://github.com/owner/repo.git")
        );
        assert_eq!(
            sanitize_clone_url("github.com/owner/repo").as_deref(),
            Some("https://github.com/owner/repo")
        );
        assert_eq!(sanitize_clone_url("http://github.com/owner/repo"), None);
        assert_eq!(sanitize_clone_url(""), None);
        assert_eq!(sanitize_clone_url("https://github.com/a b"), None);
    }

    #[test]
    fn templates_scaffold_marker_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        scaffold_template(dir.path(), "rust", "My App").expect("rust template");
        assert!(dir.path().join("Cargo.toml").is_file());
        assert!(dir.path().join("src/main.rs").is_file());
        assert!(dir.path().join("README.md").is_file());
        scaffold_template(dir.path(), "web", "Site").expect("web template");
        assert!(dir.path().join("index.html").is_file());
    }

    #[test]
    fn slugify_is_safe_and_bounded() {
        assert_eq!(slugify("  My App!  "), "my-app");
        assert_eq!(slugify("a///b"), "a-b");
        assert_eq!(slugify("!!!"), "project");
        assert_eq!(slugify("../etc"), "etc");
        assert!(slugify(&"x".repeat(80)).len() <= 48);
    }
}
