//! Mesa 10C: preview results (progress, Dioxus readiness, build success and
//! failure) from a job that was replaced, stopped, discarded or switched away
//! never touch the host, the screenshot, the status or the emitted events. The
//! current job's results still do.
//!
//! The real `Session` runs with a sink writer and a `RecordingTransport`. The
//! preview host is detached (no listener), and job results are dummy bytes
//! delivered as `AuxEvent`s. No device, guest process or network is involved.

use std::path::Path;
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex};

use mesa_proto::{ClientBody, UiDraftInfo, UiDraftStage, UiDraftStatus, UiFramework};
use tempfile::TempDir;
use tokio::sync::mpsc;

use super::ui_draft_ops::PreviewKind;
use super::{AuxEvent, Session};
use crate::shared::Shared;
use crate::transport::RecordingTransport;
use crate::ui_draft::host::{DraftHostContent, DraftHostHandle};
use crate::ui_draft::runner::PreviewJob;
use crate::writer::WriterCmd;

struct Fixture {
    session: Session,
    _data: TempDir,
    outbound: mpsc::Receiver<Vec<u8>>,
}

fn fixture() -> Fixture {
    let data = tempfile::tempdir().expect("tempdir");
    let transport = Arc::new(RecordingTransport::new());
    let shared = Arc::new(Shared::new(transport.clone(), data.path().to_path_buf()));
    let (writer_tx, writer_rx) = std_mpsc::channel::<WriterCmd>();
    std::thread::spawn(move || {
        while let Ok(cmd) = writer_rx.recv() {
            super::ui_draft_watch_tests::answer_draft_write(cmd);
        }
    });
    let (outbound_tx, outbound) = mpsc::channel(4096);
    Fixture {
        session: Session::new(shared, writer_tx, outbound_tx),
        _data: data,
        outbound,
    }
}

/// Make `project_id` the active draft over `dir`, with a detached preview host.
/// Returns the host's shared content, so a test can read what reached it.
fn active_draft(
    fx: &mut Fixture,
    project_id: &str,
    framework: UiFramework,
    status: UiDraftStatus,
    dir: &Path,
) -> Arc<Mutex<DraftHostContent>> {
    let host = DraftHostHandle::detached(dir.to_path_buf());
    let content = Arc::clone(&host.content);
    let state = &mut fx.session.ui_draft;
    state.active = Some(UiDraftInfo {
        project_id: project_id.to_owned(),
        framework,
        status,
        ..UiDraftInfo::default()
    });
    state.project_root = Some("alpha".to_owned());
    state.draft_dir = Some(dir.to_path_buf());
    state.host = Some(host);
    content
}

/// Mint a preview job of `kind` for `project_id`, as a spawn does.
fn mint(fx: &mut Fixture, kind: PreviewKind, project_id: &str) -> PreviewJob {
    fx.session.ui_draft.mint_job(kind, project_id)
}

/// What a preview host shows: the port, the screenshot, the content revision and
/// the status line.
#[derive(Debug, PartialEq, Eq)]
struct Shown {
    port: Option<u16>,
    jpg: Vec<u8>,
    rev: u32,
    status_line: String,
}

fn shown(content: &Arc<Mutex<DraftHostContent>>) -> Shown {
    let guard = content.lock().expect("host content");
    Shown {
        port: guard.dioxus_port,
        jpg: guard.real_latest_jpg.clone(),
        rev: guard.rev,
        status_line: guard.status_line.clone(),
    }
}

fn status_is(fx: &Fixture, status: UiDraftStatus) -> bool {
    fx.session
        .ui_draft
        .active
        .as_ref()
        .is_some_and(|info| info.status == status)
}

/// Daemon frames emitted since the last call.
fn emitted(fx: &mut Fixture) -> usize {
    let mut count = 0;
    while fx.outbound.try_recv().is_ok() {
        count += 1;
    }
    count
}

fn ready(job: &PreviewJob, port: u16) -> AuxEvent {
    AuxEvent::UiDraftDioxusReady {
        job: job.clone(),
        port,
    }
}

fn built(job: &PreviewJob, jpg: &[u8]) -> AuxEvent {
    AuxEvent::UiDraftBuildDone {
        job: job.clone(),
        ok: true,
        elapsed_ms: 5,
        error: String::new(),
        screenshot_jpg: Some(jpg.to_vec()),
    }
}

fn failed(job: &PreviewJob) -> AuxEvent {
    AuxEvent::UiDraftBuildDone {
        job: job.clone(),
        ok: false,
        elapsed_ms: 5,
        error: "dx serve failed: stale".to_owned(),
        screenshot_jpg: None,
    }
}

fn progress(job: &PreviewJob, line: &str) -> AuxEvent {
    AuxEvent::UiDraftProgress {
        project_id: job.project_id.clone(),
        stage: UiDraftStage::Building,
        pct: 50,
        line: line.to_owned(),
        job: Some(job.clone()),
    }
}

#[tokio::test]
async fn a_ready_from_the_previous_project_never_sets_the_new_drafts_port() {
    let mut fx = fixture();
    let dir_a = tempfile::tempdir().expect("tempdir");
    let dir_b = tempfile::tempdir().expect("tempdir");
    let content_a = active_draft(
        &mut fx,
        "p-a",
        UiFramework::Dioxus,
        UiDraftStatus::Building,
        dir_a.path(),
    );
    let job_a = mint(&mut fx, PreviewKind::Dioxus, "p-a");

    // Switching to project B stops A's runtime first, then starts B's job.
    fx.session.ui_draft.stop_runtime();
    let content_b = active_draft(
        &mut fx,
        "p-b",
        UiFramework::Dioxus,
        UiDraftStatus::Building,
        dir_b.path(),
    );
    let job_b = mint(&mut fx, PreviewKind::Dioxus, "p-b");
    let before = shown(&content_b);

    // A's readiness arrives late, after the switch.
    fx.session.on_aux_event(ready(&job_a, 4001)).await;
    assert_eq!(shown(&content_b), before);
    assert!(status_is(&fx, UiDraftStatus::Building));
    assert_eq!(emitted(&mut fx), 0);

    // Positive control: B's own readiness is applied.
    fx.session.on_aux_event(ready(&job_b, 4002)).await;
    assert_eq!(shown(&content_b).port, Some(4002));
    assert!(status_is(&fx, UiDraftStatus::Ready));
    assert!(emitted(&mut fx) > 0);
    assert_eq!(shown(&content_a).port, None);
}

#[tokio::test]
async fn a_real_render_result_from_the_previous_project_never_installs_its_screenshot() {
    let mut fx = fixture();
    let dir_a = tempfile::tempdir().expect("tempdir");
    let dir_b = tempfile::tempdir().expect("tempdir");
    let _content_a = active_draft(
        &mut fx,
        "p-a",
        UiFramework::KotlinCompose,
        UiDraftStatus::Building,
        dir_a.path(),
    );
    let job_a = mint(&mut fx, PreviewKind::RealRender, "p-a");

    fx.session.ui_draft.stop_runtime();
    let content_b = active_draft(
        &mut fx,
        "p-b",
        UiFramework::KotlinCompose,
        UiDraftStatus::Ready,
        dir_b.path(),
    );
    let job_b = mint(&mut fx, PreviewKind::RealRender, "p-b");
    let before = shown(&content_b);

    fx.session.on_aux_event(built(&job_a, b"a-jpg")).await;
    fx.session.on_aux_event(failed(&job_a)).await;
    assert_eq!(shown(&content_b), before);
    assert!(status_is(&fx, UiDraftStatus::Ready));
    assert_eq!(emitted(&mut fx), 0);

    // Positive control: B's own build result is installed.
    fx.session.on_aux_event(built(&job_b, b"b-jpg")).await;
    assert_eq!(shown(&content_b).jpg, b"b-jpg".to_vec());
    assert!(shown(&content_b).rev > before.rev);
    assert!(emitted(&mut fx) > 0);
}

#[tokio::test]
async fn a_rebuild_in_one_activation_drops_the_replaced_builds_results() {
    let mut fx = fixture();
    let dir = tempfile::tempdir().expect("tempdir");
    let content = active_draft(
        &mut fx,
        "p-k",
        UiFramework::KotlinCompose,
        UiDraftStatus::Ready,
        dir.path(),
    );
    // The first real render starts, then an edit rebuilds it in the same activation.
    let first = mint(&mut fx, PreviewKind::RealRender, "p-k");
    let second = mint(&mut fx, PreviewKind::RealRender, "p-k");
    emitted(&mut fx);
    let before = shown(&content);

    // The replaced build finishes late, with a screenshot and then a failure.
    fx.session.on_aux_event(built(&first, b"stale-jpg")).await;
    fx.session.on_aux_event(failed(&first)).await;
    fx.session
        .on_aux_event(progress(&first, "stale progress"))
        .await;
    assert_eq!(shown(&content), before);
    assert!(status_is(&fx, UiDraftStatus::Ready));
    assert_eq!(emitted(&mut fx), 0);

    // Positive control: the current build's screenshot is installed.
    fx.session.on_aux_event(built(&second, b"fresh-jpg")).await;
    let after = shown(&content);
    assert_eq!(after.jpg, b"fresh-jpg".to_vec());
    assert!(after.rev > before.rev);
    assert!(emitted(&mut fx) > 0);
}

#[tokio::test]
async fn a_stop_drops_progress_ready_and_build_results_still_queued_for_the_job() {
    let mut fx = fixture();
    let dir = tempfile::tempdir().expect("tempdir");
    let content = active_draft(
        &mut fx,
        "p-a",
        UiFramework::Dioxus,
        UiDraftStatus::Building,
        dir.path(),
    );
    let job = mint(&mut fx, PreviewKind::Dioxus, "p-a");
    let before = shown(&content);

    // The user stops the draft while results from its job are still queued.
    fx.session
        .on_ui_draft_command(ClientBody::StopUiDraft {
            project_id: "p-a".to_owned(),
        })
        .await;
    assert!(status_is(&fx, UiDraftStatus::Idle));
    emitted(&mut fx);
    assert_eq!(shown(&content), before);

    fx.session.on_aux_event(progress(&job, "late line")).await;
    fx.session.on_aux_event(ready(&job, 4001)).await;
    fx.session.on_aux_event(failed(&job)).await;
    assert_eq!(shown(&content), before);
    assert!(status_is(&fx, UiDraftStatus::Idle));
    assert_eq!(emitted(&mut fx), 0);

    // Positive control: a new draft of the same project, with its own job, applies.
    let fresh_dir = tempfile::tempdir().expect("tempdir");
    let fresh_content = active_draft(
        &mut fx,
        "p-a",
        UiFramework::Dioxus,
        UiDraftStatus::Building,
        fresh_dir.path(),
    );
    let fresh = mint(&mut fx, PreviewKind::Dioxus, "p-a");
    fx.session.on_aux_event(ready(&fresh, 4100)).await;
    assert_eq!(shown(&fresh_content).port, Some(4100));
    assert!(status_is(&fx, UiDraftStatus::Ready));
}

#[tokio::test]
async fn a_same_project_restart_drops_the_previous_jobs_results() {
    let mut fx = fixture();
    let dir_old = tempfile::tempdir().expect("tempdir");
    let dir_new = tempfile::tempdir().expect("tempdir");
    let old_content = active_draft(
        &mut fx,
        "p-a",
        UiFramework::Dioxus,
        UiDraftStatus::Building,
        dir_old.path(),
    );
    let old = mint(&mut fx, PreviewKind::Dioxus, "p-a");

    // Restarting the same project stops the runtime, then starts a new host and job.
    fx.session.ui_draft.stop_runtime();
    let content = active_draft(
        &mut fx,
        "p-a",
        UiFramework::Dioxus,
        UiDraftStatus::Building,
        dir_new.path(),
    );
    let new = mint(&mut fx, PreviewKind::Dioxus, "p-a");
    emitted(&mut fx);
    let before = shown(&content);

    fx.session.on_aux_event(ready(&old, 4001)).await;
    fx.session.on_aux_event(failed(&old)).await;
    assert_eq!(shown(&content), before);
    assert!(status_is(&fx, UiDraftStatus::Building));
    assert_eq!(emitted(&mut fx), 0);

    // Positive control: the restarted job's readiness is applied.
    fx.session.on_aux_event(ready(&new, 4002)).await;
    assert_eq!(shown(&content).port, Some(4002));
    assert!(status_is(&fx, UiDraftStatus::Ready));
    assert_eq!(shown(&old_content).port, None);
}

#[tokio::test]
async fn a_discard_drops_the_discarded_jobs_results() {
    let mut fx = fixture();
    let root = tempfile::tempdir().expect("tempdir");
    let draft_dir = root.path().join("draft");
    std::fs::create_dir_all(&draft_dir).expect("mkdir");
    let content = active_draft(
        &mut fx,
        "p-a",
        UiFramework::Dioxus,
        UiDraftStatus::Building,
        &draft_dir,
    );
    let job = mint(&mut fx, PreviewKind::Dioxus, "p-a");

    fx.session
        .on_ui_draft_command(ClientBody::DiscardUiDraft {
            project_id: "p-a".to_owned(),
        })
        .await;
    assert!(fx.session.ui_draft.active.is_none());
    emitted(&mut fx);
    let before = shown(&content);

    fx.session.on_aux_event(ready(&job, 4001)).await;
    fx.session.on_aux_event(failed(&job)).await;
    assert_eq!(shown(&content), before);
    assert_eq!(emitted(&mut fx), 0);
    assert!(fx.session.ui_draft.dioxus_job.is_none());
}

#[tokio::test]
async fn toolchain_progress_is_not_bound_to_a_preview_job() {
    let mut fx = fixture();
    let dir = tempfile::tempdir().expect("tempdir");
    let content = active_draft(
        &mut fx,
        "p-a",
        UiFramework::Dioxus,
        UiDraftStatus::Building,
        dir.path(),
    );
    let dioxus = mint(&mut fx, PreviewKind::Dioxus, "p-a");
    // Toolchain setup aborts the build slot. That ends a real-render job only.
    fx.session.ui_draft.end_job(PreviewKind::RealRender);
    emitted(&mut fx);

    // Setup progress carries no job, so it is delivered. It is not preview progress.
    fx.session
        .on_aux_event(AuxEvent::UiDraftProgress {
            project_id: "p-a".to_owned(),
            stage: UiDraftStage::InstallingToolchain,
            pct: 10,
            line: "setup".to_owned(),
            job: None,
        })
        .await;
    assert!(emitted(&mut fx) > 0);

    // The live Dioxus job is untouched by the setup abort.
    fx.session.on_aux_event(ready(&dioxus, 4001)).await;
    assert_eq!(shown(&content).port, Some(4001));
}

#[tokio::test]
async fn a_job_identity_is_fresh_for_every_spawn_and_never_reused() {
    let mut fx = fixture();
    let dir = tempfile::tempdir().expect("tempdir");
    let _content = active_draft(
        &mut fx,
        "p-a",
        UiFramework::KotlinCompose,
        UiDraftStatus::Ready,
        dir.path(),
    );
    let first = mint(&mut fx, PreviewKind::RealRender, "p-a");
    let second = mint(&mut fx, PreviewKind::RealRender, "p-a");
    assert_ne!(first.id, second.id);
    assert!(!fx.session.ui_draft.job_is_live(&first));
    assert!(fx.session.ui_draft.job_is_live(&second));
}
