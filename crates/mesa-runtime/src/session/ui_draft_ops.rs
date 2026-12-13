//! Phase 5 Draft UI session handlers (at most one active draft at a time).

use std::fs;
use std::path::{Path, PathBuf};

use mesa_core::now_ms;
use mesa_core::ui_draft::{detect_framework, DraftAction};
use mesa_proto::{
    ClientBody, DaemonBody, UiDraftEngine, UiDraftInfo, UiDraftRevision, UiDraftStage,
    UiDraftStatus, UiDraftViewport, UiFramework,
};
use tokio::sync::mpsc;

use crate::ui_draft::host::DraftHostHandle;
use crate::ui_draft::runner::{
    spawn_dioxus_serve, spawn_kotlin_real_render, spawn_toolchain_setup,
};
use crate::ui_draft::translator::refresh_translator;
use crate::ui_draft::watcher::spawn_watcher;
use crate::ui_draft::workspace::{
    apply_draft_to_project, commit_draft_revision, copy_to_draft, discard_draft, draft_root,
    init_draft_git, revert_draft_revision,
};

use super::{AuxEvent, Session};

/// Active Draft UI runtime state owned by [`Session`].
#[derive(Default)]
pub(super) struct UiDraftSessionState {
    pub active: Option<UiDraftInfo>,
    pub project_root: Option<String>,
    pub draft_dir: Option<PathBuf>,
    pub host: Option<DraftHostHandle>,
    pub watcher: Option<tokio::task::JoinHandle<()>>,
    pub watcher_forward: Option<tokio::task::JoinHandle<()>>,
    pub dioxus_task: Option<tokio::task::JoinHandle<()>>,
    pub build_task: Option<tokio::task::JoinHandle<()>>,
    pub revisions: Vec<UiDraftRevision>,
}

impl UiDraftSessionState {
    /// Stop any running host/watcher/engine tasks cleanly.
    pub(super) fn stop_runtime(&mut self) {
        if let Some(mut h) = self.host.take() {
            h.stop();
        }
        if let Some(w) = self.watcher.take() {
            w.abort();
        }
        if let Some(f) = self.watcher_forward.take() {
            f.abort();
        }
        if let Some(d) = self.dioxus_task.take() {
            d.abort();
        }
        if let Some(b) = self.build_task.take() {
            b.abort();
        }
    }

    /// Return the active draft's guest cwd (`/workspace/.mesa-drafts/<root>`)
    /// when `project_id` matches the active draft.
    pub(super) fn active_guest_root_for(&self, project_id: &str) -> Option<String> {
        let info = self.active.as_ref()?;
        if info.project_id != project_id {
            return None;
        }
        let root = self.project_root.as_deref()?;
        Some(format!(".mesa-drafts/{root}"))
    }

    /// Return a snapshot list for `AppSnapshot::ui_drafts`.
    pub(super) fn snapshot_list(&self) -> Vec<UiDraftInfo> {
        self.active.iter().cloned().collect()
    }
}

impl Session {
    /// Dispatch all Phase 5 Draft UI client commands.
    pub(super) async fn on_ui_draft_command(&mut self, command: ClientBody) {
        match command {
            ClientBody::DetectUiDraft { project_id } => self.detect_ui_draft(&project_id).await,
            ClientBody::StartUiDraft {
                project_id,
                framework,
            } => self.start_ui_draft(&project_id, framework).await,
            ClientBody::StopUiDraft { project_id } => self.stop_ui_draft(&project_id).await,
            ClientBody::SetupUiDraftToolchain {
                project_id,
                framework,
                accept_sdk_licenses,
            } => {
                self.setup_ui_draft_toolchain(&project_id, framework, accept_sdk_licenses)
                    .await;
            }
            ClientBody::OpenUiDraftPreview {
                project_id,
                engine,
                viewport,
            } => {
                self.open_ui_draft_preview(&project_id, engine, viewport)
                    .await;
            }
            ClientBody::RebuildUiDraft { project_id } => self.rebuild_ui_draft(&project_id).await,
            ClientBody::RevertUiDraft { project_id, rev } => {
                self.revert_ui_draft(&project_id, rev).await;
            }
            ClientBody::ApplyUiDraft {
                project_id,
                message,
            } => self.apply_ui_draft(&project_id, &message).await,
            ClientBody::DiscardUiDraft { project_id } => self.discard_ui_draft(&project_id).await,
            _ => {}
        }
    }

    /// Handle background Draft UI events delivered via [`AuxEvent`].
    pub(super) async fn on_ui_draft_aux(&mut self, event: AuxEvent) {
        match event {
            AuxEvent::UiDraftProgress {
                project_id,
                stage,
                pct,
                line,
            } => {
                self.emit_draft_progress(&project_id, stage, pct, &line)
                    .await;
            }
            AuxEvent::UiDraftDioxusReady { project_id, port } => {
                self.on_dioxus_ready(&project_id, port).await;
            }
            AuxEvent::UiDraftBuildDone {
                project_id,
                ok,
                elapsed_ms,
                error,
                screenshot_jpg,
            } => {
                self.on_draft_build_done(&project_id, ok, elapsed_ms, error, screenshot_jpg)
                    .await;
            }
            AuxEvent::UiDraftWatch { project_id, action } => {
                self.on_draft_watch_event(&project_id, action).await;
            }
            _ => {}
        }
    }

    async fn detect_ui_draft(&mut self, project_id: &str) {
        let Some((_project_root, project_dir)) = self.resolve_project_dir(project_id).await else {
            self.emit_notice("ui_draft", false, "Project not found for Draft UI.")
                .await;
            return;
        };
        let files = collect_detection_files(&project_dir);
        let refs: Vec<(&str, &str)> = files
            .iter()
            .map(|(p, t)| (p.as_str(), t.as_str()))
            .collect();
        let det = detect_framework(&refs);
        let info = UiDraftInfo {
            project_id: project_id.to_owned(),
            framework: det.framework,
            status: UiDraftStatus::Idle,
            active_engine: default_engine_for(det.framework),
            current_rev: 0,
            last_build_ok: false,
            last_build_ms: 0,
            last_error: String::new(),
            preview_port: None,
            updated_at_ms: now_ms() as i64,
        };
        self.emit(DaemonBody::UiDraftState(info)).await;
        self.emit_notice("ui_draft", true, &det.reason).await;
    }

    async fn start_ui_draft(&mut self, project_id: &str, framework: UiFramework) {
        let Some((project_root, project_dir)) = self.resolve_project_dir(project_id).await else {
            self.emit_notice("ui_draft", false, "Project not found.")
                .await;
            return;
        };
        self.ui_draft.stop_runtime();
        let ws_root = self.shared.workspace_root();
        let Ok(draft_dir) = draft_root(&ws_root, &project_root) else {
            self.emit_notice("ui_draft", false, "Invalid project root for draft.")
                .await;
            return;
        };

        self.emit_draft_progress(
            project_id,
            UiDraftStage::CopyingWorkspace,
            20,
            "Copying project into isolated draft workspace",
        )
        .await;

        if let Err(err) =
            copy_to_draft(&project_dir, &draft_dir).and_then(|_| init_draft_git(&draft_dir))
        {
            self.emit_notice("ui_draft", false, &format!("Draft copy failed: {err}"))
                .await;
            return;
        }

        let host = match DraftHostHandle::start(project_root.clone(), framework).await {
            Ok(h) => h,
            Err(err) => {
                self.emit_notice(
                    "ui_draft",
                    false,
                    &format!("Preview server failed to bind: {err}"),
                )
                .await;
                return;
            }
        };
        let port = host.port;
        if matches!(
            framework,
            UiFramework::KotlinCompose | UiFramework::KotlinViews
        ) {
            let _ = refresh_translator(&draft_dir, &host.content);
        }

        self.start_watcher_for(project_id, draft_dir.clone(), framework);
        if framework == UiFramework::Dioxus {
            self.start_dioxus_for(project_id, &project_root, draft_dir.clone());
        }

        let status = if framework == UiFramework::Dioxus {
            UiDraftStatus::Building
        } else {
            UiDraftStatus::Ready
        };
        let info = UiDraftInfo {
            project_id: project_id.to_owned(),
            framework,
            status,
            active_engine: default_engine_for(framework),
            current_rev: 0,
            last_build_ok: framework != UiFramework::Dioxus,
            last_build_ms: 0,
            last_error: String::new(),
            preview_port: Some(port),
            updated_at_ms: now_ms() as i64,
        };
        let rev0 = UiDraftRevision {
            project_id: project_id.to_owned(),
            rev: 0,
            summary: "Initial draft copy".to_owned(),
            session_id: String::new(),
            message_id: String::new(),
            files_changed: 0,
            insertions: 0,
            deletions: 0,
            screenshot_path: String::new(),
            created_at_ms: now_ms() as i64,
        };
        self.ui_draft.active = Some(info.clone());
        self.ui_draft.project_root = Some(project_root);
        self.ui_draft.draft_dir = Some(draft_dir);
        self.ui_draft.host = Some(host);
        self.ui_draft.revisions = vec![rev0];

        self.emit(DaemonBody::UiDraftState(info)).await;
        self.emit(DaemonBody::UiDraftRevisions {
            project_id: project_id.to_owned(),
            revisions: self.ui_draft.revisions.clone(),
        })
        .await;
        self.emit_draft_progress(project_id, UiDraftStage::Ready, 100, "Draft UI ready")
            .await;
    }

    fn start_watcher_for(&mut self, project_id: &str, draft_dir: PathBuf, framework: UiFramework) {
        let (tx, mut rx) = mpsc::channel(16);
        let handle = spawn_watcher(draft_dir, framework, tx);
        let aux_tx = self.aux_tx.clone();
        let pid = project_id.to_owned();
        let forward = tokio::spawn(async move {
            while let Some(ev) = rx.recv().await {
                let _ = aux_tx.send(AuxEvent::UiDraftWatch {
                    project_id: pid.clone(),
                    action: ev.action,
                });
            }
        });
        self.ui_draft.watcher = Some(handle);
        self.ui_draft.watcher_forward = Some(forward);
    }

    fn start_dioxus_for(&mut self, project_id: &str, project_root: &str, draft_dir: PathBuf) {
        let Some(launcher) = self.shared.launcher() else {
            return;
        };
        let guest_cwd = format!("/workspace/.mesa-drafts/{project_root}");
        let handle = spawn_dioxus_serve(
            project_id.to_owned(),
            draft_dir,
            guest_cwd,
            launcher,
            self.shared.workspace_root(),
            self.aux_tx.clone(),
        );
        self.ui_draft.dioxus_task = Some(handle);
    }

    fn trigger_kotlin_real_render(&mut self, project_id: &str) {
        let (Some(launcher), Some(draft_dir), Some(project_root)) = (
            self.shared.launcher(),
            self.ui_draft.draft_dir.clone(),
            self.ui_draft.project_root.clone(),
        ) else {
            return;
        };
        if let Some(prev) = self.ui_draft.build_task.take() {
            prev.abort();
        }
        let guest_cwd = format!("/workspace/.mesa-drafts/{project_root}");
        let handle = spawn_kotlin_real_render(
            project_id.to_owned(),
            draft_dir,
            guest_cwd,
            launcher,
            self.shared.workspace_root(),
            self.shared.guest_jobs(),
            self.shared.pilot(),
            self.aux_tx.clone(),
        );
        self.ui_draft.build_task = Some(handle);
    }

    async fn stop_ui_draft(&mut self, project_id: &str) {
        self.ui_draft.stop_runtime();
        if let Some(info) = self.ui_draft.active.as_mut() {
            if info.project_id == project_id {
                info.status = UiDraftStatus::Idle;
                info.preview_port = None;
                info.updated_at_ms = now_ms() as i64;
                let clone = info.clone();
                self.emit(DaemonBody::UiDraftState(clone)).await;
            }
        }
    }

    async fn setup_ui_draft_toolchain(
        &mut self,
        project_id: &str,
        framework: UiFramework,
        accept_sdk_licenses: bool,
    ) {
        if matches!(
            framework,
            UiFramework::KotlinCompose | UiFramework::KotlinViews
        ) && !accept_sdk_licenses
        {
            self.emit_notice(
                "ui_draft",
                false,
                "Tap 'Accept Android SDK licenses' before installing the Kotlin real-render toolchain.",
            )
            .await;
            return;
        }
        let Some(launcher) = self.shared.launcher() else {
            self.emit_notice("ui_draft", false, "Shell launcher is not configured.")
                .await;
            return;
        };
        self.emit_draft_progress(
            project_id,
            UiDraftStage::InstallingToolchain,
            10,
            "Installing Draft UI toolchain inside Ubuntu PRoot",
        )
        .await;
        let handle = spawn_toolchain_setup(
            project_id.to_owned(),
            framework,
            accept_sdk_licenses,
            launcher,
            self.shared.workspace_root(),
            self.shared.guest_jobs(),
            self.aux_tx.clone(),
        );
        self.ui_draft.build_task = Some(handle);
    }

    async fn open_ui_draft_preview(
        &mut self,
        project_id: &str,
        engine: UiDraftEngine,
        viewport: UiDraftViewport,
    ) {
        let Some(host) = self.ui_draft.host.as_ref() else {
            self.emit_notice("ui_draft", false, "Start Draft UI before opening preview.")
                .await;
            return;
        };
        let url = host.preview_url(engine, viewport);
        let desktop = matches!(viewport, UiDraftViewport::Desktop | UiDraftViewport::Tablet);
        if let Some(info) = self.ui_draft.active.as_mut() {
            if info.project_id == project_id {
                info.active_engine = engine;
                let clone = info.clone();
                self.emit(DaemonBody::UiDraftState(clone)).await;
            }
        }
        self.open_preview(url, desktop).await;
    }

    async fn rebuild_ui_draft(&mut self, project_id: &str) {
        let Some(draft_dir) = self.ui_draft.draft_dir.clone() else {
            return;
        };
        if let Some(host) = self.ui_draft.host.as_ref() {
            let _ = refresh_translator(&draft_dir, &host.content);
        }
        let run_real = self.ui_draft.active.as_ref().is_some_and(|info| {
            info.project_id == project_id
                && matches!(
                    info.framework,
                    UiFramework::KotlinCompose | UiFramework::KotlinViews
                )
                && info.active_engine == UiDraftEngine::RealRender
        });
        if run_real {
            self.trigger_kotlin_real_render(project_id);
        }
        self.record_draft_revision(project_id, "Rebuild").await;
    }

    async fn on_draft_watch_event(&mut self, project_id: &str, action: DraftAction) {
        let Some(draft_dir) = self.ui_draft.draft_dir.clone() else {
            return;
        };
        match action {
            DraftAction::TranslateAndBuild => {
                if let Some(host) = self.ui_draft.host.as_ref() {
                    let _ = refresh_translator(&draft_dir, &host.content);
                }
                self.record_draft_revision(project_id, "Kotlin edit").await;
                self.trigger_kotlin_real_render(project_id);
            }
            DraftAction::FullRealBuild => {
                if let Some(host) = self.ui_draft.host.as_ref() {
                    let _ = refresh_translator(&draft_dir, &host.content);
                }
                self.record_draft_revision(project_id, "Gradle edit").await;
                self.trigger_kotlin_real_render(project_id);
            }
            DraftAction::RestartDioxus => {
                if let Some(prev) = self.ui_draft.dioxus_task.take() {
                    prev.abort();
                }
                if let Some(root) = self.ui_draft.project_root.clone() {
                    self.start_dioxus_for(project_id, &root, draft_dir);
                }
                self.record_draft_revision(project_id, "Dioxus restart")
                    .await;
            }
            DraftAction::Noop => {}
        }
    }

    async fn on_dioxus_ready(&mut self, project_id: &str, port: u16) {
        if let Some(host) = self.ui_draft.host.as_ref() {
            if let Ok(mut guard) = host.content.lock() {
                guard.dioxus_port = Some(port);
                guard.rev = guard.rev.saturating_add(1);
            }
        }
        if let Some(info) = self.ui_draft.active.as_mut() {
            if info.project_id == project_id {
                info.status = UiDraftStatus::Ready;
                info.last_build_ok = true;
                info.last_error.clear();
                info.updated_at_ms = now_ms() as i64;
                let clone = info.clone();
                self.emit(DaemonBody::UiDraftState(clone)).await;
            }
        }
    }

    async fn on_draft_build_done(
        &mut self,
        project_id: &str,
        ok: bool,
        elapsed_ms: u64,
        error: String,
        screenshot_jpg: Option<Vec<u8>>,
    ) {
        if let (Some(bytes), Some(host)) = (screenshot_jpg, self.ui_draft.host.as_ref()) {
            if let Ok(mut guard) = host.content.lock() {
                guard.real_latest_jpg = bytes;
                guard.rev = guard.rev.saturating_add(1);
            }
        }
        if let Some(info) = self.ui_draft.active.as_mut() {
            if info.project_id == project_id {
                info.status = if ok {
                    UiDraftStatus::Ready
                } else {
                    UiDraftStatus::Error
                };
                info.last_build_ok = ok;
                info.last_build_ms = elapsed_ms;
                info.last_error = error;
                info.updated_at_ms = now_ms() as i64;
                let clone = info.clone();
                self.emit(DaemonBody::UiDraftState(clone)).await;
            }
        }
        let stage = if ok {
            UiDraftStage::Ready
        } else {
            UiDraftStage::Error
        };
        let line = if ok {
            format!("Real render ready ({elapsed_ms} ms)")
        } else {
            "Real render failed".to_owned()
        };
        self.emit_draft_progress(project_id, stage, if ok { 100 } else { 0 }, &line)
            .await;
    }

    async fn record_draft_revision(&mut self, project_id: &str, label: &str) {
        let Some(draft_dir) = self.ui_draft.draft_dir.clone() else {
            return;
        };
        if let Some(info) = self.ui_draft.active.as_mut() {
            if info.project_id == project_id {
                info.current_rev = info.current_rev.saturating_add(1);
                let (files, ins, del) =
                    commit_draft_revision(&draft_dir, info.current_rev, label).unwrap_or((0, 0, 0));
                self.ui_draft.revisions.insert(
                    0,
                    UiDraftRevision {
                        project_id: project_id.to_owned(),
                        rev: info.current_rev,
                        summary: format!("{label} (rev {})", info.current_rev),
                        session_id: String::new(),
                        message_id: String::new(),
                        files_changed: files,
                        insertions: ins,
                        deletions: del,
                        screenshot_path: String::new(),
                        created_at_ms: now_ms() as i64,
                    },
                );
                info.updated_at_ms = now_ms() as i64;
                let clone = info.clone();
                self.emit(DaemonBody::UiDraftState(clone)).await;
                self.emit(DaemonBody::UiDraftRevisions {
                    project_id: project_id.to_owned(),
                    revisions: self.ui_draft.revisions.clone(),
                })
                .await;
            }
        }
    }

    async fn revert_ui_draft(&mut self, project_id: &str, rev: u32) {
        let Some(draft_dir) = self.ui_draft.draft_dir.clone() else {
            return;
        };
        if let Err(err) = revert_draft_revision(&draft_dir, rev) {
            self.emit_notice("ui_draft", false, &format!("Revert failed: {err}"))
                .await;
            return;
        }
        if let Some(host) = self.ui_draft.host.as_ref() {
            let _ = refresh_translator(&draft_dir, &host.content);
        }
        if let Some(info) = self.ui_draft.active.as_mut() {
            if info.project_id == project_id {
                info.current_rev = rev;
                info.updated_at_ms = now_ms() as i64;
                let clone = info.clone();
                self.emit(DaemonBody::UiDraftState(clone)).await;
            }
        }
    }

    async fn apply_ui_draft(&mut self, project_id: &str, message: &str) {
        let Some((_, project_dir)) = self.resolve_project_dir(project_id).await else {
            self.emit_notice("ui_draft", false, "Project not found.")
                .await;
            return;
        };
        let Some(draft_dir) = self.ui_draft.draft_dir.clone() else {
            self.emit_notice("ui_draft", false, "No active draft to apply.")
                .await;
            return;
        };
        match apply_draft_to_project(&draft_dir, &project_dir) {
            Ok(report) if !report.conflict_files.is_empty() => {
                self.emit_notice(
                    "ui_draft",
                    false,
                    &format!(
                        "Draft applied with merge conflicts in: {}",
                        report.conflict_files.join(", ")
                    ),
                )
                .await;
            }
            Ok(report) => {
                let summary = if message.trim().is_empty() {
                    "UI draft: apply changes".to_owned()
                } else {
                    format!("UI draft: {}", message.trim())
                };
                self.emit_notice(
                    "ui_draft",
                    true,
                    &format!(
                        "Applied {} file(s) ({summary}).",
                        report.applied_files.len()
                    ),
                )
                .await;
            }
            Err(err) => {
                self.emit_notice("ui_draft", false, &format!("Apply failed: {err}"))
                    .await;
            }
        }
    }

    async fn discard_ui_draft(&mut self, project_id: &str) {
        self.ui_draft.stop_runtime();
        if let Some(draft_dir) = self.ui_draft.draft_dir.take() {
            let _ = discard_draft(&draft_dir);
        }
        self.ui_draft.active = None;
        self.ui_draft.project_root = None;
        self.ui_draft.revisions.clear();
        self.emit(DaemonBody::UiDraftState(UiDraftInfo {
            project_id: project_id.to_owned(),
            status: UiDraftStatus::Idle,
            updated_at_ms: now_ms() as i64,
            ..UiDraftInfo::default()
        }))
        .await;
        self.emit_notice("ui_draft", true, "Draft UI discarded.")
            .await;
    }

    async fn emit_draft_progress(
        &self,
        project_id: &str,
        stage: UiDraftStage,
        pct: u8,
        line: &str,
    ) {
        self.emit(DaemonBody::UiDraftProgress {
            project_id: project_id.to_owned(),
            stage,
            pct,
            line: line.to_owned(),
        })
        .await;
    }

    async fn resolve_project_dir(&self, project_id: &str) -> Option<(String, PathBuf)> {
        let proj = self.get_project(project_id).await?;
        let ws_root = self.shared.workspace_root();
        let dir = ws_root.join(&proj.root_path);
        Some((proj.root_path, dir))
    }
}

/// Whether `cmd` is a Phase 5 Draft UI command handled by [`Session::on_ui_draft_command`].
pub(super) fn is_ui_draft_command(cmd: &ClientBody) -> bool {
    matches!(
        cmd,
        ClientBody::DetectUiDraft { .. }
            | ClientBody::StartUiDraft { .. }
            | ClientBody::StopUiDraft { .. }
            | ClientBody::SetupUiDraftToolchain { .. }
            | ClientBody::OpenUiDraftPreview { .. }
            | ClientBody::RebuildUiDraft { .. }
            | ClientBody::RevertUiDraft { .. }
            | ClientBody::ApplyUiDraft { .. }
            | ClientBody::DiscardUiDraft { .. }
    )
}

fn default_engine_for(framework: UiFramework) -> UiDraftEngine {
    match framework {
        UiFramework::Dioxus => UiDraftEngine::DioxusLive,
        UiFramework::KotlinCompose | UiFramework::KotlinViews | UiFramework::Unsupported => {
            UiDraftEngine::Translator
        }
    }
}

fn collect_detection_files(project_dir: &Path) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for rel in [
        "Cargo.toml",
        "build.gradle",
        "build.gradle.kts",
        "app/build.gradle",
        "app/build.gradle.kts",
    ] {
        let p = project_dir.join(rel);
        if let Ok(text) = fs::read_to_string(&p) {
            out.push((rel.to_owned(), text));
        }
    }
    let layout_dir = project_dir.join("app/src/main/res/layout");
    if let Ok(entries) = fs::read_dir(&layout_dir) {
        for entry in entries.flatten().take(4) {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.ends_with(".xml") {
                out.push((format!("app/src/main/res/layout/{name}"), String::new()));
            }
        }
    }
    out
}
