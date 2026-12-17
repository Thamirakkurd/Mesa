//! Phase 5 Draft UI session handlers (at most one active draft at a time).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use mesa_core::now_ms;
use mesa_core::ui_draft::{detect_framework, DraftAction};
use mesa_proto::{
    ClientBody, DaemonBody, UiDraftEngine, UiDraftInfo, UiDraftRevision, UiDraftStage,
    UiDraftStatus, UiDraftViewport, UiFramework,
};
use tokio::sync::{mpsc, oneshot};

use crate::conv_writer::ConvCmd;
use crate::git::checkpoint::GitContext;
use crate::ui_draft::git_apply::{capture_checkout_snapshot, ApplyCommitOutcome};
use crate::ui_draft::host::DraftHostHandle;
use crate::ui_draft::runner::{
    detect_draft_package, spawn_apply_git_commit, spawn_dioxus_serve, spawn_kotlin_real_render,
    spawn_toolchain_probe, spawn_toolchain_setup, spawn_uninstall_draft_apk, PreviewJob,
};
use crate::ui_draft::translator::refresh_translator;
use crate::ui_draft::watcher::{spawn_watcher, ScanGate, WatcherHandle};
use crate::ui_draft::workspace::{
    apply_draft_to_project, discard_draft, draft_matches_revision, draft_root, latest_snapshot_rev,
    prepare_draft, record_next_revision, revert_draft_revision, unrecorded_revisions,
    write_draft_status,
};
use crate::ui_draft::DraftStatusSnapshot;

use super::turn_target::DraftBinding;
use super::{AuxEvent, Session};

const MESA_SELF_ERR: &str =
    "Mesa's own repository builds on GitHub Actions only — Draft UI is for user projects.";

/// The watcher allowed to deliver events for one project. Its id is minted by
/// [`UiDraftSessionState::begin_watch`] and travels with every event it sends.
pub struct LiveWatch {
    pub id: u64,
    pub project_id: String,
}

/// What a revert's own file writes look like to the watcher: one echo, which is not
/// an edit. It applies only to the project, watcher and selected revision it was
/// made for, and only while the live files still equal that revision.
#[derive(Debug, Clone)]
pub(super) struct RestoreEcho {
    pub project_id: String,
    /// The live watcher when the revert ran. A watcher started later took its
    /// baseline after the revert, so it has no echo to report.
    pub watch_id: u64,
    /// The revision the draft was restored to.
    pub rev: u32,
}

/// Which preview engine a job belongs to. Each kind has its own current job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PreviewKind {
    /// `dx serve` for a Dioxus draft.
    Dioxus,
    /// Gradle + `mesa-pilot` for a Kotlin draft.
    RealRender,
}

/// Active Draft UI runtime state owned by [`Session`].
#[derive(Default)]
pub(super) struct UiDraftSessionState {
    pub active: Option<UiDraftInfo>,
    pub detected: HashMap<String, UiDraftInfo>,
    pub project_root: Option<String>,
    pub draft_dir: Option<PathBuf>,
    pub host: Option<DraftHostHandle>,
    /// Owns the running watcher; dropping it cancels the watcher.
    pub watcher: Option<WatcherHandle>,
    pub watcher_forward: Option<tokio::task::JoinHandle<()>>,
    /// Shared by every watcher, so a restart waits for an abandoned walk.
    pub scan_gate: ScanGate,
    /// Last watcher id handed out. Ids are never reused.
    pub watch_seq: u64,
    /// The only watcher whose events may act. Every stop clears it.
    pub watch_live: Option<LiveWatch>,
    /// Last preview job id handed out. Ids are never reused.
    pub job_seq: u64,
    /// The only `dx serve` job whose results may act. Stops and replacements clear it.
    pub dioxus_job: Option<PreviewJob>,
    /// The only Kotlin real-render job whose results may act. It shares the build
    /// slot with toolchain setup, so aborting that slot clears it too.
    pub real_render_job: Option<PreviewJob>,
    pub dioxus_task: Option<tokio::task::JoinHandle<()>>,
    pub build_task: Option<tokio::task::JoinHandle<()>>,
    pub revisions: Vec<UiDraftRevision>,
    /// The last revert's expected watcher echo. It is checked against the files,
    /// never against the clock, and cleared when a real edit is seen.
    pub restore_echo: Option<RestoreEcho>,
    /// Counts draft starts; a queued turn bound to an older value must not
    /// run in a newer draft of the same project.
    pub activation: u64,
}

impl UiDraftSessionState {
    /// The active draft's directory, only when it belongs to `project_id`
    /// (Apply/Discard/Revert must never act on another project's draft).
    pub(super) fn draft_dir_for(&self, project_id: &str) -> Option<PathBuf> {
        let active = self.active.as_ref()?;
        if active.project_id != project_id {
            return None;
        }
        self.draft_dir.clone()
    }

    /// Start a new watcher identity for `project_id`. Earlier identities, and
    /// every event still queued for them, are rejected from now on.
    pub(super) fn begin_watch(&mut self, project_id: &str) -> u64 {
        self.watch_seq = self.watch_seq.wrapping_add(1);
        self.watch_live = Some(LiveWatch {
            id: self.watch_seq,
            project_id: project_id.to_owned(),
        });
        self.watch_seq
    }

    /// The id of the live watcher of `project_id`, if one is running.
    pub(super) fn live_watch_id(&self, project_id: &str) -> Option<u64> {
        let live = self.watch_live.as_ref()?;
        (live.project_id == project_id).then_some(live.id)
    }

    /// Whether an event from watcher `instance` for `project_id` may still act.
    pub(super) fn watch_is_live(&self, project_id: &str, instance: u64) -> bool {
        self.watch_live
            .as_ref()
            .is_some_and(|live| live.id == instance && live.project_id == project_id)
    }

    /// Mint the identity of a new preview job of `kind` for `project_id`. It
    /// replaces the previous job of that kind, whose results are dropped from now on.
    pub(super) fn mint_job(&mut self, kind: PreviewKind, project_id: &str) -> PreviewJob {
        self.job_seq = self.job_seq.wrapping_add(1);
        let job = PreviewJob {
            id: self.job_seq,
            project_id: project_id.to_owned(),
        };
        *self.job_slot(kind) = Some(job.clone());
        job
    }

    /// Whether `job` is still the current preview job of its kind, for its project.
    pub(super) fn job_is_live(&self, job: &PreviewJob) -> bool {
        [self.dioxus_job.as_ref(), self.real_render_job.as_ref()]
            .into_iter()
            .flatten()
            .any(|live| live.id == job.id && live.project_id == job.project_id)
    }

    /// Forget the current job of `kind`. Its queued results are dropped from now on.
    pub(super) fn end_job(&mut self, kind: PreviewKind) {
        *self.job_slot(kind) = None;
    }

    fn job_slot(&mut self, kind: PreviewKind) -> &mut Option<PreviewJob> {
        match kind {
            PreviewKind::Dioxus => &mut self.dioxus_job,
            PreviewKind::RealRender => &mut self.real_render_job,
        }
    }

    /// Stop any running host/watcher/engine tasks cleanly.
    pub(super) fn stop_runtime(&mut self) {
        // Invalidate first: events already queued for this watcher now fail
        // `watch_is_live`, whatever order the actor drains them in.
        self.watch_live = None;
        // The same holds for preview jobs: a result still queued from one is
        // dropped by `job_is_live`.
        self.dioxus_job = None;
        self.real_render_job = None;
        self.restore_echo = None;
        if let Some(mut h) = self.host.take() {
            h.stop();
        }
        // Dropping the handle cancels the watcher. It never waits for a walk that
        // is already running on the blocking pool.
        self.watcher = None;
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
        if info.project_id != project_id || info.status == UiDraftStatus::Idle {
            return None;
        }
        let root = self.project_root.as_deref()?;
        Some(format!(".mesa-drafts/{root}"))
    }

    /// The live draft as a turn-target binding, or `None` when no draft is
    /// running (an idle draft is closed for turn-binding purposes).
    pub(super) fn live_binding(&self) -> Option<DraftBinding> {
        let info = self.active.as_ref()?;
        let guest_root = self.active_guest_root_for(&info.project_id)?;
        Some(DraftBinding {
            project_id: info.project_id.clone(),
            guest_root,
            activation: self.activation,
        })
    }

    /// Return a snapshot list for `AppSnapshot::ui_drafts`.
    pub(super) fn snapshot_list(&self) -> Vec<UiDraftInfo> {
        let mut out: Vec<UiDraftInfo> = self.detected.values().cloned().collect();
        if let Some(active) = &self.active {
            if let Some(slot) = out.iter_mut().find(|d| d.project_id == active.project_id) {
                *slot = active.clone();
            } else {
                out.push(active.clone());
            }
        }
        out
    }
}

impl Session {
    /// Restore persisted Schema V18 Draft UI metadata on cold start.
    pub(super) async fn restore_persisted_ui_draft(&mut self) {
        let (reply, rx) = oneshot::channel();
        self.conv(ConvCmd::LoadUiDrafts { reply });
        let Ok(Ok(rows)) = rx.await else {
            return;
        };
        for mut info in rows {
            // Processes do not survive a daemon restart; mark idle until resumed.
            if info.status != UiDraftStatus::Idle {
                info.status = UiDraftStatus::Idle;
                info.preview_port = None;
            }
            self.ui_draft.detected.insert(info.project_id.clone(), info);
        }
    }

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
            ClientBody::SetUiDraftEngine { project_id, engine } => {
                self.set_ui_draft_engine(&project_id, engine).await;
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
                job,
            } => {
                // Preview progress is delivered only while its job is current.
                // Toolchain setup and probe progress carries no job.
                if job
                    .as_ref()
                    .is_some_and(|job| !self.ui_draft.job_is_live(job))
                {
                    return;
                }
                self.emit_draft_progress(&project_id, stage, pct, &line)
                    .await;
            }
            AuxEvent::UiDraftDioxusReady { job, port } => {
                self.on_dioxus_ready(&job, port).await;
            }
            AuxEvent::UiDraftBuildDone {
                job,
                ok,
                elapsed_ms,
                error,
                screenshot_jpg,
            } => {
                self.on_draft_build_done(&job, ok, elapsed_ms, error, screenshot_jpg)
                    .await;
            }
            AuxEvent::UiDraftWatch {
                project_id,
                instance,
                action,
            } => {
                self.on_draft_watch_event(&project_id, instance, action)
                    .await;
            }
            AuxEvent::UiDraftToolchainProbed {
                project_id,
                installed,
                detail,
            } => {
                self.on_toolchain_probed(&project_id, installed, detail)
                    .await;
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
        let scan_dir = project_dir.clone();
        let scanned = tokio::task::spawn_blocking(move || {
            (
                is_mesa_self_project(&scan_dir),
                collect_detection_files(&scan_dir),
            )
        })
        .await;
        let Ok((is_self, files)) = scanned else {
            return;
        };
        if is_self {
            let info = UiDraftInfo {
                project_id: project_id.to_owned(),
                framework: UiFramework::Unsupported,
                status: UiDraftStatus::Idle,
                last_error: MESA_SELF_ERR.to_owned(),
                updated_at_ms: now_ms() as i64,
                ..UiDraftInfo::default()
            };
            self.ui_draft
                .detected
                .insert(project_id.to_owned(), info.clone());
            self.emit(DaemonBody::UiDraftState(info)).await;
            self.emit_notice("ui_draft", false, MESA_SELF_ERR).await;
            return;
        }

        let refs: Vec<(&str, &str)> = files
            .iter()
            .map(|(p, t)| (p.as_str(), t.as_str()))
            .collect();
        let det = detect_framework(&refs);
        let prev_active = self
            .ui_draft
            .active
            .as_ref()
            .filter(|a| a.project_id == project_id)
            .cloned();
        let mut info = prev_active.unwrap_or(UiDraftInfo {
            project_id: project_id.to_owned(),
            framework: det.framework,
            status: UiDraftStatus::Idle,
            active_engine: default_engine_for(det.framework),
            updated_at_ms: now_ms() as i64,
            ..UiDraftInfo::default()
        });
        info.framework = det.framework;
        info.version_hint = det.version_hint.clone().unwrap_or_default();
        info.last_error.clear();
        info.updated_at_ms = now_ms() as i64;
        self.ui_draft
            .detected
            .insert(project_id.to_owned(), info.clone());
        self.emit(DaemonBody::UiDraftState(info)).await;
        self.emit_notice("ui_draft", true, &det.reason).await;

        self.load_and_emit_revisions(project_id).await;
        if det.framework != UiFramework::Unsupported {
            if let Some(launcher) = self.shared.launcher() {
                let _handle = spawn_toolchain_probe(
                    project_id.to_owned(),
                    det.framework,
                    det.version_hint,
                    launcher,
                    self.shared.workspace_root(),
                    self.aux_tx.clone(),
                );
            }
        }
    }

    async fn start_ui_draft(&mut self, project_id: &str, framework: UiFramework) {
        if framework == UiFramework::Unsupported {
            self.emit_notice(
                "ui_draft",
                false,
                "Unsupported project framework — run Detect on a Dioxus or Kotlin project.",
            )
            .await;
            return;
        }
        let Some((project_root, project_dir)) = self.resolve_project_dir(project_id).await else {
            self.emit_notice("ui_draft", false, "Project not found.")
                .await;
            return;
        };
        if self.is_self_project_off_actor(&project_dir).await {
            self.emit_notice("ui_draft", false, MESA_SELF_ERR).await;
            return;
        }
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
            "Preparing isolated draft workspace",
        )
        .await;

        // Resume reuses an existing draft (edits + revision history intact);
        // only a missing baseline triggers a fresh copy. The directory walk
        // runs off the actor.
        let (src, dst) = (project_dir.clone(), draft_dir.clone());
        let prepared = tokio::task::spawn_blocking(move || {
            prepare_draft(&src, &dst)
                .and_then(|reused| latest_snapshot_rev(&dst).map(|latest| (reused, latest)))
        })
        .await
        .map_err(|err| std::io::Error::other(err.to_string()))
        .and_then(|result| result);
        let (reused, latest_rev) = match prepared {
            Ok(pair) => pair,
            Err(err) => {
                let msg = format!("Draft copy failed: {err}");
                self.emit_draft_progress(project_id, UiDraftStage::Error, 0, &msg)
                    .await;
                self.emit_notice("ui_draft", false, &msg).await;
                return;
            }
        };

        let host = match DraftHostHandle::start(project_root.clone(), framework, draft_dir.clone())
            .await
        {
            Ok(h) => h,
            Err(err) => {
                let msg = format!("Preview server failed to bind: {err}");
                self.emit_draft_progress(project_id, UiDraftStage::Error, 0, &msg)
                    .await;
                self.emit_notice("ui_draft", false, &msg).await;
                return;
            }
        };
        if matches!(
            framework,
            UiFramework::KotlinCompose | UiFramework::KotlinViews
        ) {
            let content = host.content.clone();
            let dir = draft_dir.clone();
            let _ = tokio::task::spawn_blocking(move || refresh_translator(&dir, &content)).await;
        }
        self.start_watcher_for(project_id, draft_dir.clone(), framework);
        if framework == UiFramework::Dioxus {
            self.start_dioxus_for(project_id, &project_root, draft_dir.clone());
        }
        let resume = reused.then_some(latest_rev);
        self.finish_start_ui_draft(project_id, project_root, draft_dir, framework, host, resume)
            .await;
    }

    /// `resume` is `Some(latest snapshot rev)` when an existing draft folder
    /// was reused: its revision history and current revision carry over.
    async fn finish_start_ui_draft(
        &mut self,
        project_id: &str,
        project_root: String,
        draft_dir: PathBuf,
        framework: UiFramework,
        host: DraftHostHandle,
        resume: Option<u32>,
    ) {
        let port = host.port;
        let prev = self.ui_draft.detected.get(project_id).cloned();
        let current_rev = match resume {
            Some(latest) => prev
                .as_ref()
                .map(|p| p.current_rev)
                .filter(|rev| *rev <= latest)
                .unwrap_or(latest),
            None => 0,
        };
        let is_dioxus = framework == UiFramework::Dioxus;
        let info = UiDraftInfo {
            project_id: project_id.to_owned(),
            framework,
            status: if is_dioxus {
                UiDraftStatus::Building
            } else {
                UiDraftStatus::Ready
            },
            active_engine: default_engine_for(framework),
            current_rev,
            last_build_ok: !is_dioxus,
            last_build_ms: 0,
            last_error: String::new(),
            preview_port: Some(port),
            updated_at_ms: now_ms() as i64,
            version_hint: prev
                .as_ref()
                .map(|p| p.version_hint.clone())
                .unwrap_or_default(),
            toolchain_installed: prev.as_ref().and_then(|p| p.toolchain_installed),
            toolchain_detail: prev
                .as_ref()
                .map(|p| p.toolchain_detail.clone())
                .unwrap_or_default(),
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
        self.persist_draft_status_file(&draft_dir, &info);
        self.conv(ConvCmd::UpsertUiDraft(info.clone()));
        let revisions = self
            .open_revision_history(project_id, &draft_dir, resume.is_some(), rev0)
            .await;

        self.ui_draft
            .detected
            .insert(project_id.to_owned(), info.clone());
        self.ui_draft.activation = self.ui_draft.activation.wrapping_add(1);
        self.ui_draft.active = Some(info.clone());
        self.ui_draft.project_root = Some(project_root);
        self.ui_draft.draft_dir = Some(draft_dir);
        self.ui_draft.host = Some(host);
        self.ui_draft.revisions = revisions;

        self.emit(DaemonBody::UiDraftState(info)).await;
        self.emit(DaemonBody::UiDraftRevisions {
            project_id: project_id.to_owned(),
            revisions: self.ui_draft.revisions.clone(),
        })
        .await;
        if is_dioxus {
            self.emit_draft_progress(
                project_id,
                UiDraftStage::Building,
                30,
                "Draft ready — starting dx serve…",
            )
            .await;
        } else {
            self.emit_draft_progress(
                project_id,
                UiDraftStage::Ready,
                100,
                "Draft UI ready (Translator active)",
            )
            .await;
        }
    }

    fn start_watcher_for(&mut self, project_id: &str, draft_dir: PathBuf, framework: UiFramework) {
        let (tx, mut rx) = mpsc::channel(16);
        // The identity is minted before the walk starts. It is what the actor
        // checks on delivery, so no event from an older watcher can act.
        let instance = self.ui_draft.begin_watch(project_id);
        let handle = spawn_watcher(draft_dir, framework, self.ui_draft.scan_gate.clone(), tx);
        let aux_tx = self.aux_tx.clone();
        let pid = project_id.to_owned();
        let forward = tokio::spawn(async move {
            while let Some(ev) = rx.recv().await {
                let _ = aux_tx.send(AuxEvent::UiDraftWatch {
                    project_id: pid.clone(),
                    instance,
                    action: ev.action,
                });
            }
        });
        self.ui_draft.watcher = Some(handle);
        self.ui_draft.watcher_forward = Some(forward);
    }

    /// Abort the running `dx serve` job and end its identity, so its queued
    /// results are dropped.
    fn abort_dioxus_job(&mut self) {
        if let Some(prev) = self.ui_draft.dioxus_task.take() {
            prev.abort();
        }
        self.ui_draft.end_job(PreviewKind::Dioxus);
    }

    /// Abort the single build slot, which holds a Kotlin real-render job or the
    /// toolchain setup. A real render it held is no longer current.
    fn abort_build_job(&mut self) {
        if let Some(prev) = self.ui_draft.build_task.take() {
            prev.abort();
        }
        self.ui_draft.end_job(PreviewKind::RealRender);
    }

    /// Spawn `dx serve`. The caller has already ended any previous job. A fresh
    /// identity is minted before the spawn, so that job's results can never act.
    fn start_dioxus_for(&mut self, project_id: &str, project_root: &str, draft_dir: PathBuf) {
        let Some(launcher) = self.shared.launcher() else {
            return;
        };
        let job = self.ui_draft.mint_job(PreviewKind::Dioxus, project_id);
        let guest_cwd = format!("/workspace/.mesa-drafts/{project_root}");
        let handle = spawn_dioxus_serve(
            job,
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
        self.abort_build_job();
        let job = self.ui_draft.mint_job(PreviewKind::RealRender, project_id);
        let guest_cwd = format!("/workspace/.mesa-drafts/{project_root}");
        let handle = spawn_kotlin_real_render(
            job,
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

    /// Stop the active draft of `project_id`. A stop for any other project leaves
    /// the running watcher, host and engines untouched.
    pub(super) async fn stop_ui_draft(&mut self, project_id: &str) {
        let owns_active = self
            .ui_draft
            .active
            .as_ref()
            .is_some_and(|info| info.project_id == project_id);
        if !owns_active {
            return;
        }
        self.ui_draft.stop_runtime();
        if let Some(info) = self.ui_draft.active.as_mut() {
            info.status = UiDraftStatus::Idle;
            info.preview_port = None;
            info.last_error.clear();
            info.updated_at_ms = now_ms() as i64;
            let clone = info.clone();
            self.conv(ConvCmd::UpsertUiDraft(clone.clone()));
            self.ui_draft
                .detected
                .insert(project_id.to_owned(), clone.clone());
            self.emit(DaemonBody::UiDraftState(clone)).await;
        }
    }

    async fn set_ui_draft_engine(&mut self, project_id: &str, engine: UiDraftEngine) {
        if let Some(info) = self.ui_draft.active.as_mut() {
            if info.project_id == project_id {
                info.active_engine = engine;
                info.updated_at_ms = now_ms() as i64;
                let clone = info.clone();
                self.conv(ConvCmd::UpsertUiDraft(clone.clone()));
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
        if framework == UiFramework::Unsupported {
            self.emit_notice("ui_draft", false, "Unsupported framework for Draft UI.")
                .await;
            return;
        }
        if let Some((_, project_dir)) = self.resolve_project_dir(project_id).await {
            if self.is_self_project_off_actor(&project_dir).await {
                self.emit_notice("ui_draft", false, MESA_SELF_ERR).await;
                return;
            }
        }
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
        let version_hint = self
            .ui_draft
            .detected
            .get(project_id)
            .map(|d| d.version_hint.clone())
            .filter(|s| !s.is_empty());
        self.emit_draft_progress(
            project_id,
            UiDraftStage::InstallingToolchain,
            10,
            "Starting toolchain setup inside Ubuntu PRoot",
        )
        .await;
        self.abort_build_job();
        let handle = spawn_toolchain_setup(
            project_id.to_owned(),
            framework,
            version_hint,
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
        self.set_ui_draft_engine(project_id, engine).await;
        self.open_preview(url, desktop).await;
    }

    async fn rebuild_ui_draft(&mut self, project_id: &str) {
        let Some(draft_dir) = self.ui_draft.draft_dir_for(project_id) else {
            return;
        };
        self.refresh_translator_off_actor(&draft_dir).await;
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

    async fn on_draft_watch_event(&mut self, project_id: &str, instance: u64, action: DraftAction) {
        // Checked before any effect: a stopped, discarded, replaced or deleted
        // watcher's queued events never rebuild, record or restart anything.
        if !self.ui_draft.watch_is_live(project_id, instance) {
            return;
        }
        let Some(draft_dir) = self.ui_draft.draft_dir_for(project_id) else {
            return;
        };
        // A revert rewrites files itself and already refreshed the preview. Whether
        // this event is only that echo is decided from the files, off the actor.
        let echo = self.is_restore_echo(project_id, instance, &draft_dir).await;
        // Nothing else runs on the actor meanwhile, but the check stays explicit.
        if !self.ui_draft.watch_is_live(project_id, instance) {
            return;
        }
        match action {
            DraftAction::TranslateAndBuild | DraftAction::FullRealBuild if echo => {}
            DraftAction::TranslateAndBuild | DraftAction::FullRealBuild => {
                self.refresh_translator_off_actor(&draft_dir).await;
                let label = if action == DraftAction::FullRealBuild {
                    "Gradle edit"
                } else {
                    "Kotlin edit"
                };
                self.record_draft_revision(project_id, label).await;
                if self
                    .ui_draft
                    .active
                    .as_ref()
                    .is_some_and(|i| i.toolchain_installed == Some(true))
                {
                    self.trigger_kotlin_real_render(project_id);
                }
            }
            DraftAction::RestartDioxus => {
                self.abort_dioxus_job();
                if let Some(root) = self.ui_draft.project_root.clone() {
                    self.start_dioxus_for(project_id, &root, draft_dir);
                }
                if !echo {
                    self.record_draft_revision(project_id, "Dioxus restart")
                        .await;
                }
            }
            DraftAction::Noop => {}
        }
    }

    /// Whether a watch event is only the echo of the last revert's own writes.
    ///
    /// The marker must belong to this project, this watcher and the revision that
    /// is selected now, and the live files must still equal that revision. A marker
    /// that belongs to anything else is dropped. Files that differ are a real edit,
    /// even when the revert's writes are in the same event, and also end the marker.
    /// A comparison that cannot be made is reported and counts as an edit, so a
    /// change is never discarded for lack of a check.
    async fn is_restore_echo(&mut self, project_id: &str, instance: u64, dir: &Path) -> bool {
        let Some(echo) = self.ui_draft.restore_echo.clone() else {
            return false;
        };
        let selected = self.ui_draft.active.as_ref().map(|info| info.current_rev);
        let applies = echo.project_id == project_id
            && echo.watch_id == instance
            && selected == Some(echo.rev);
        if !applies {
            self.ui_draft.restore_echo = None;
            return false;
        }
        let (dir, rev) = (dir.to_path_buf(), echo.rev);
        let compared = tokio::task::spawn_blocking(move || draft_matches_revision(&dir, rev))
            .await
            .map_err(|err| std::io::Error::other(err.to_string()))
            .and_then(|result| result);
        match compared {
            Ok(equal) => {
                if !equal {
                    self.ui_draft.restore_echo = None;
                }
                equal
            }
            Err(err) => {
                self.ui_draft.restore_echo = None;
                let msg = format!("Draft change check failed: {err}");
                self.emit_notice("ui_draft", false, &msg).await;
                false
            }
        }
    }

    async fn on_toolchain_probed(&mut self, project_id: &str, installed: bool, detail: String) {
        if let Some(info) = self.ui_draft.active.as_mut() {
            if info.project_id == project_id {
                info.toolchain_installed = Some(installed);
                info.toolchain_detail = detail.clone();
            }
        }
        if let Some(info) = self.ui_draft.detected.get_mut(project_id) {
            info.toolchain_installed = Some(installed);
            info.toolchain_detail = detail;
            let clone = info.clone();
            self.emit(DaemonBody::UiDraftState(clone)).await;
        }
    }

    async fn on_dioxus_ready(&mut self, job: &PreviewJob, port: u16) {
        // Checked before any effect: a replaced, stopped or discarded job never
        // sets the preview port.
        if !self.ui_draft.job_is_live(job) {
            return;
        }
        let project_id = job.project_id.as_str();
        if let Some(host) = self.ui_draft.host.as_ref() {
            if let Ok(mut guard) = host.content.lock() {
                guard.dioxus_port = Some(port);
                guard.rev = guard.rev.saturating_add(1);
            }
        }
        let draft_dir = self.ui_draft.draft_dir.clone();
        if let Some(info) = self.ui_draft.active.as_mut() {
            if info.project_id == project_id {
                info.status = UiDraftStatus::Ready;
                info.last_build_ok = true;
                info.last_error.clear();
                info.updated_at_ms = now_ms() as i64;
                let clone = info.clone();
                if let Some(dir) = draft_dir.as_deref() {
                    self.persist_draft_status_file(dir, &clone);
                }
                self.conv(ConvCmd::UpsertUiDraft(clone.clone()));
                self.emit(DaemonBody::UiDraftState(clone)).await;
            }
        }
        self.sync_preview_host(project_id, Some("Dioxus live preview ready"));
    }

    async fn on_draft_build_done(
        &mut self,
        job: &PreviewJob,
        ok: bool,
        elapsed_ms: u64,
        error: String,
        screenshot_jpg: Option<Vec<u8>>,
    ) {
        // Checked before any effect: a replaced, stopped or discarded job never
        // installs its screenshot or changes the draft's status.
        if !self.ui_draft.job_is_live(job) {
            return;
        }
        let project_id = job.project_id.as_str();
        if let (Some(bytes), Some(host)) = (screenshot_jpg, self.ui_draft.host.as_ref()) {
            if let Ok(mut guard) = host.content.lock() {
                guard.real_latest_jpg = bytes;
                guard.rev = guard.rev.saturating_add(1);
            }
        }
        let draft_dir = self.ui_draft.draft_dir.clone();
        if let Some(info) = self.ui_draft.active.as_mut() {
            if info.project_id == project_id {
                info.status = if ok {
                    UiDraftStatus::Ready
                } else {
                    UiDraftStatus::Error
                };
                info.last_build_ok = ok;
                info.last_build_ms = elapsed_ms;
                info.last_error = error.clone();
                info.updated_at_ms = now_ms() as i64;
                let clone = info.clone();
                if let Some(dir) = draft_dir.as_deref() {
                    self.persist_draft_status_file(dir, &clone);
                }
                self.conv(ConvCmd::UpsertUiDraft(clone.clone()));
                self.emit(DaemonBody::UiDraftState(clone)).await;
            }
        }
        let stage = if ok {
            UiDraftStage::Ready
        } else {
            UiDraftStage::Error
        };
        let line = if ok {
            format!("Build ready ({elapsed_ms} ms)")
        } else if error.is_empty() {
            "Build failed".to_owned()
        } else {
            error
        };
        self.emit_draft_progress(project_id, stage, if ok { 100 } else { 0 }, &line)
            .await;
    }

    pub(super) async fn record_draft_revision(&mut self, project_id: &str, label: &str) {
        let Some(draft_dir) = self.ui_draft.draft_dir_for(project_id) else {
            return;
        };
        let Some(parent) = self
            .ui_draft
            .active
            .as_ref()
            .filter(|i| i.project_id == project_id)
            .map(|i| i.current_rev)
        else {
            return;
        };
        // A failed history read is reported. It is never read as an empty
        // history, which would hand out numbers that are already taken.
        let saved = match self.fetch_revisions(project_id).await {
            Ok(rows) => rows,
            Err(err) => {
                let msg = format!("Draft revision not recorded: history unreadable ({err})");
                self.emit_notice("ui_draft", false, &msg).await;
                return;
            }
        };
        let saved_max = saved.iter().map(|row| row.rev).max().unwrap_or(0);
        let (dir, label_owned) = (draft_dir.clone(), label.to_owned());
        let committed = tokio::task::spawn_blocking(move || {
            record_next_revision(&dir, parent, saved_max, &label_owned)
        })
        .await
        .map_err(|err| std::io::Error::other(err.to_string()))
        .and_then(|result| result);
        let committed = match committed {
            Ok(Some(committed)) => committed,
            // The edits match the selected revision: nothing was numbered or saved.
            Ok(None) => return,
            Err(err) => {
                let msg = format!("Draft revision snapshot failed: {err}");
                self.emit_notice("ui_draft", false, &msg).await;
                return;
            }
        };
        let row = UiDraftRevision {
            project_id: project_id.to_owned(),
            rev: committed.rev,
            summary: format!("{label} (rev {})", committed.rev),
            session_id: String::new(),
            message_id: String::new(),
            files_changed: committed.files_changed,
            insertions: committed.insertions,
            deletions: committed.deletions,
            screenshot_path: String::new(),
            created_at_ms: now_ms() as i64,
        };
        // The selected revision moves only after its row is saved. A failed save
        // leaves the published snapshot on disk, and reopening the draft recovers it.
        if !self.save_revision_row(row.clone()).await {
            return;
        }
        let Some(info) = self.ui_draft.active.as_mut() else {
            return;
        };
        if info.project_id != project_id || info.current_rev != parent {
            return;
        }
        info.current_rev = committed.rev;
        info.updated_at_ms = now_ms() as i64;
        let clone = info.clone();
        self.ui_draft.revisions.retain(|kept| kept.rev != row.rev);
        self.ui_draft.revisions.push(row);
        sort_newest_first(&mut self.ui_draft.revisions);
        self.persist_draft_status_file(&draft_dir, &clone);
        self.conv(ConvCmd::UpsertUiDraft(clone.clone()));
        self.emit(DaemonBody::UiDraftState(clone)).await;
        self.emit(DaemonBody::UiDraftRevisions {
            project_id: project_id.to_owned(),
            revisions: self.ui_draft.revisions.clone(),
        })
        .await;
        self.sync_preview_host(project_id, None);
    }

    /// Save one revision row and wait for the writer's answer. Returns whether
    /// the row is saved. A failure is reported and leaves the history as it was.
    async fn save_revision_row(&self, row: UiDraftRevision) -> bool {
        let rev = row.rev;
        let (reply, rx) = oneshot::channel();
        self.conv(ConvCmd::RecordUiDraftRevision {
            revision: row,
            reply,
        });
        let failure = match rx.await {
            Ok(Ok(())) => return true,
            Ok(Err(err)) => err.to_string(),
            Err(_) => "the database writer did not answer".to_owned(),
        };
        let msg = format!("Draft revision rev-{rev} was not saved to history: {failure}");
        self.emit_notice("ui_draft", false, &msg).await;
        false
    }

    /// The saved history a draft opens with. A fresh draft saves its baseline.
    /// A resumed draft gets a row for each snapshot on disk that has none, so a
    /// revision whose save failed is recovered. A history that cannot be read
    /// records nothing and is reported.
    pub(super) async fn open_revision_history(
        &self,
        project_id: &str,
        draft_dir: &Path,
        resumed: bool,
        baseline: UiDraftRevision,
    ) -> Vec<UiDraftRevision> {
        if !resumed {
            return if self.save_revision_row(baseline.clone()).await {
                vec![baseline]
            } else {
                Vec::new()
            };
        }
        let mut history = match self.fetch_revisions(project_id).await {
            Ok(rows) => rows,
            Err(err) => {
                let msg = format!("Draft history could not be read: {err}");
                self.emit_notice("ui_draft", false, &msg).await;
                return Vec::new();
            }
        };
        let recorded: HashSet<u32> = history.iter().map(|row| row.rev).collect();
        let dir = draft_dir.to_path_buf();
        let missing = tokio::task::spawn_blocking(move || unrecorded_revisions(&dir, &recorded))
            .await
            .map_err(|err| std::io::Error::other(err.to_string()))
            .and_then(|result| result);
        match missing {
            Ok(missing) => {
                for found in missing {
                    let row = UiDraftRevision {
                        project_id: project_id.to_owned(),
                        rev: found.rev,
                        summary: if found.rev == 0 {
                            "Initial draft copy".to_owned()
                        } else {
                            format!("Recovered revision (rev {})", found.rev)
                        },
                        session_id: String::new(),
                        message_id: String::new(),
                        files_changed: found.files_changed,
                        insertions: found.insertions,
                        deletions: found.deletions,
                        screenshot_path: String::new(),
                        created_at_ms: now_ms() as i64,
                    };
                    if self.save_revision_row(row.clone()).await {
                        history.push(row);
                    }
                }
            }
            Err(err) => {
                let msg = format!("Draft revision history could not be checked: {err}");
                self.emit_notice("ui_draft", false, &msg).await;
            }
        }
        sort_newest_first(&mut history);
        history
    }

    /// Mirror the active draft's revision, status line and last error into
    /// the loopback preview server so the page badge matches this sheet and
    /// the Real render / Live waiting views explain failures.
    fn sync_preview_host(&self, project_id: &str, line: Option<&str>) {
        let Some(host) = self.ui_draft.host.as_ref() else {
            return;
        };
        let Some(info) = self.ui_draft.active.as_ref() else {
            return;
        };
        if info.project_id != project_id {
            return;
        }
        if let Ok(mut guard) = host.content.lock() {
            guard.draft_rev = info.current_rev;
            guard.last_error = if info.status == UiDraftStatus::Error {
                info.last_error.clone()
            } else {
                String::new()
            };
            if let Some(l) = line {
                guard.status_line = l.to_owned();
            }
        }
    }

    pub(super) async fn revert_ui_draft(&mut self, project_id: &str, rev: u32) {
        let Some(draft_dir) = self.ui_draft.draft_dir_for(project_id) else {
            return;
        };
        let dir = draft_dir.clone();
        let reverted = tokio::task::spawn_blocking(move || revert_draft_revision(&dir, rev))
            .await
            .map_err(|err| std::io::Error::other(err.to_string()))
            .and_then(|result| result);
        if let Err(err) = reverted {
            self.emit_notice("ui_draft", false, &format!("Revert failed: {err}"))
                .await;
            return;
        }
        // The live watcher will report the files this revert just rewrote. That
        // echo is recognised by comparing files with this revision, not by time.
        self.ui_draft.restore_echo = None;
        if let Some(watch_id) = self.ui_draft.live_watch_id(project_id) {
            self.ui_draft.restore_echo = Some(RestoreEcho {
                project_id: project_id.to_owned(),
                watch_id,
                rev,
            });
        }
        self.refresh_translator_off_actor(&draft_dir).await;
        if let Some(info) = self.ui_draft.active.as_mut() {
            if info.project_id == project_id {
                info.current_rev = rev;
                info.updated_at_ms = now_ms() as i64;
                let clone = info.clone();
                self.persist_draft_status_file(&draft_dir, &clone);
                self.conv(ConvCmd::UpsertUiDraft(clone.clone()));
                self.emit(DaemonBody::UiDraftState(clone)).await;
            }
        }
        self.sync_preview_host(project_id, None);
    }

    async fn apply_ui_draft(&mut self, project_id: &str, message: &str) {
        let Some((_, project_dir)) = self.resolve_project_dir(project_id).await else {
            self.emit_notice("ui_draft", false, "Project not found.")
                .await;
            return;
        };
        // Apply only this project's own draft: never another project's.
        let Some(draft_dir) = self.ui_draft.draft_dir_for(project_id) else {
            self.emit_notice(
                "ui_draft",
                false,
                "No active draft for this project to apply.",
            )
            .await;
            return;
        };
        let git_ctx = self
            .shared
            .launcher()
            .map(|launcher| GitContext::new(launcher, self.shared.workspace_root()));
        let apply_dir = project_dir.clone();
        let snapshot_ctx = git_ctx.clone();
        // Bind the eventual commit to the checkout that receives Apply: the
        // snapshot is taken off the session actor and strictly before the
        // first project write, then travels with the queued job.
        let joined = tokio::task::spawn_blocking(move || {
            let snapshot = snapshot_ctx.map(|ctx| capture_checkout_snapshot(&ctx, &apply_dir));
            (snapshot, apply_draft_to_project(&draft_dir, &apply_dir))
        })
        .await
        .map_err(|err| std::io::Error::other(err.to_string()));
        let (snapshot, applied) = match joined {
            Ok((snapshot, applied)) => (snapshot, applied),
            Err(err) => (None, Err(err)),
        };
        match applied {
            // Conflicts, kept files and I/O failures never auto-commit.
            Ok(report) if !report.is_clean() => {
                let applied = report.applied_files.len();
                let detail = report.problem_summary().unwrap_or_default();
                self.emit_notice(
                    "ui_draft",
                    false,
                    &format!("Draft applied {applied} file(s) with issues: {detail}."),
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
                if !report.applied_changes.is_empty() {
                    if let (Some(ctx), Some(snapshot)) = (git_ctx, snapshot) {
                        spawn_apply_git_commit(
                            project_dir,
                            summary,
                            report.applied_changes,
                            snapshot,
                            ctx,
                            self.shared.guest_jobs(),
                            self.aux_tx.clone(),
                        );
                    } else {
                        let (ok, text) = ApplyCommitOutcome::UnavailableLauncher {
                            reason: "shell launcher is not configured".to_owned(),
                        }
                        .to_notice();
                        self.emit_notice("ui_draft", ok, &text).await;
                    }
                }
            }
            Err(err) => {
                self.emit_notice("ui_draft", false, &format!("Apply failed: {err}"))
                    .await;
            }
        }
    }

    async fn discard_ui_draft(&mut self, project_id: &str) {
        // Discard only this project's draft folder. A different project's
        // active draft keeps running untouched.
        let active_here = self.ui_draft.draft_dir_for(project_id).is_some();
        let target_dir = if active_here {
            self.ui_draft.stop_runtime();
            self.ui_draft.draft_dir.take()
        } else {
            let Some((project_root, _)) = self.resolve_project_dir(project_id).await else {
                self.emit_notice("ui_draft", false, "Project not found.")
                    .await;
                return;
            };
            draft_root(&self.shared.workspace_root(), &project_root).ok()
        };
        let draft_pkg = match target_dir {
            Some(dir) => tokio::task::spawn_blocking(move || {
                let pkg = detect_draft_package(&dir);
                let _ = discard_draft(&dir);
                pkg
            })
            .await
            .ok()
            .flatten(),
            None => None,
        };
        let prev = self.ui_draft.detected.get(project_id).cloned();
        if active_here {
            self.ui_draft.active = None;
            self.ui_draft.project_root = None;
            self.ui_draft.revisions.clear();
        }
        self.conv(ConvCmd::DeleteUiDraft {
            project_id: project_id.to_owned(),
        });
        let reset = UiDraftInfo {
            project_id: project_id.to_owned(),
            framework: prev.as_ref().map(|p| p.framework).unwrap_or_default(),
            status: UiDraftStatus::Idle,
            updated_at_ms: now_ms() as i64,
            version_hint: prev
                .as_ref()
                .map(|p| p.version_hint.clone())
                .unwrap_or_default(),
            toolchain_installed: prev.as_ref().and_then(|p| p.toolchain_installed),
            toolchain_detail: prev
                .as_ref()
                .map(|p| p.toolchain_detail.clone())
                .unwrap_or_default(),
            ..UiDraftInfo::default()
        };
        self.ui_draft
            .detected
            .insert(project_id.to_owned(), reset.clone());
        self.emit(DaemonBody::UiDraftState(reset)).await;
        self.emit(DaemonBody::UiDraftRevisions {
            project_id: project_id.to_owned(),
            revisions: Vec::new(),
        })
        .await;
        if let Some(pkg) = draft_pkg {
            spawn_uninstall_draft_apk(pkg, self.shared.pilot(), self.aux_tx.clone());
        } else {
            self.emit_notice(
                "ui_draft",
                true,
                "Draft UI workspace discarded (no draft APK installed).",
            )
            .await;
        }
    }

    /// Saved revision rows for `project_id`. A failed read is an error, never an
    /// empty history.
    async fn fetch_revisions(&self, project_id: &str) -> Result<Vec<UiDraftRevision>, String> {
        let (reply, rx) = oneshot::channel();
        self.conv(ConvCmd::LoadUiDraftRevisions {
            project_id: project_id.to_owned(),
            reply,
        });
        match rx.await {
            Ok(Ok(revisions)) => Ok(revisions),
            Ok(Err(err)) => Err(err.to_string()),
            Err(_) => Err("the database writer did not answer".to_owned()),
        }
    }

    async fn load_and_emit_revisions(&self, project_id: &str) {
        let revisions = self.fetch_revisions(project_id).await.unwrap_or_default();
        if !revisions.is_empty() {
            self.emit(DaemonBody::UiDraftRevisions {
                project_id: project_id.to_owned(),
                revisions,
            })
            .await;
        }
    }

    /// Re-run the Kotlin translator on a blocking thread (it walks and reads
    /// the draft tree) and publish into the preview host.
    async fn refresh_translator_off_actor(&self, draft_dir: &Path) {
        let Some(host) = self.ui_draft.host.as_ref() else {
            return;
        };
        let content = host.content.clone();
        let dir = draft_dir.to_path_buf();
        let _ = tokio::task::spawn_blocking(move || refresh_translator(&dir, &content)).await;
    }

    /// `is_mesa_self_project` reads manifests: keep it off the actor.
    async fn is_self_project_off_actor(&self, project_dir: &Path) -> bool {
        let dir = project_dir.to_path_buf();
        tokio::task::spawn_blocking(move || is_mesa_self_project(&dir))
            .await
            .unwrap_or(false)
    }

    fn persist_draft_status_file(&self, draft_dir: &Path, info: &UiDraftInfo) {
        let snap = DraftStatusSnapshot {
            project_id: info.project_id.clone(),
            framework: info.framework.as_str().to_owned(),
            status: info.status.as_str().to_owned(),
            current_rev: info.current_rev,
            last_build_ok: info.last_build_ok,
            last_build_ms: info.last_build_ms,
            errors: if info.last_error.is_empty() {
                Vec::new()
            } else {
                vec![info.last_error.clone()]
            },
        };
        let _ = write_draft_status(draft_dir, &snap);
    }

    async fn emit_draft_progress(
        &self,
        project_id: &str,
        stage: UiDraftStage,
        pct: u8,
        line: &str,
    ) {
        self.sync_preview_host(project_id, Some(line));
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
            | ClientBody::SetUiDraftEngine { .. }
            | ClientBody::RebuildUiDraft { .. }
            | ClientBody::RevertUiDraft { .. }
            | ClientBody::ApplyUiDraft { .. }
            | ClientBody::DiscardUiDraft { .. }
    )
}

fn is_mesa_self_project(project_dir: &Path) -> bool {
    if project_dir.join("crates/mesa-ui").is_dir()
        && project_dir.join("crates/mesa-runtime").is_dir()
    {
        return true;
    }
    for rel in ["android/app/build.gradle.kts", "android/app/build.gradle"] {
        if let Ok(text) = fs::read_to_string(project_dir.join(rel)) {
            if text.contains("com.thamir.mesa") {
                return true;
            }
        }
    }
    false
}

/// Keep a draft's revision history newest first, by revision number.
fn sort_newest_first(rows: &mut [UiDraftRevision]) {
    rows.sort_by(|a, b| b.rev.cmp(&a.rev));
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
    for sub in ["crates", "."] {
        let dir = if sub == "." {
            project_dir.to_path_buf()
        } else {
            project_dir.join(sub)
        };
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.flatten().take(16) {
                let p = entry.path();
                if !p.is_dir() {
                    continue;
                }
                let manifest = p.join("Cargo.toml");
                if let Ok(text) = fs::read_to_string(&manifest) {
                    if let Ok(rel) = manifest.strip_prefix(project_dir) {
                        out.push((rel.to_string_lossy().replace('\\', "/"), text));
                    }
                }
            }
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
