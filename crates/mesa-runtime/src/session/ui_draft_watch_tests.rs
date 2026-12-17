//! Mesa 10C: a Draft UI watcher event acts only while its watcher is the live
//! one for its project, and a stop reaches only its own project's draft.
//!
//! The real `Session` runs with a sink writer and a `RecordingTransport`. No
//! preview host, guest process or network is started: the draft has no host and
//! no toolchain, so a live event only records a revision.

use std::path::Path;
use std::sync::mpsc as std_mpsc;
use std::sync::Arc;

use mesa_core::ui_draft::DraftAction;
use mesa_proto::{ClientBody, UiDraftInfo, UiDraftStatus, UiFramework};
use tempfile::TempDir;
use tokio::sync::mpsc;

use super::{AuxEvent, Session};
use crate::shared::Shared;
use crate::transport::RecordingTransport;
use crate::writer::WriterCmd;

struct Fixture {
    session: Session,
    _data: TempDir,
    _outbound: mpsc::Receiver<Vec<u8>>,
}

fn fixture() -> Fixture {
    let data = tempfile::tempdir().expect("tempdir");
    let transport = Arc::new(RecordingTransport::new());
    let shared = Arc::new(Shared::new(transport.clone(), data.path().to_path_buf()));
    let (writer_tx, writer_rx) = std_mpsc::channel::<WriterCmd>();
    // Revision and status writes are fire-and-forget; drain them.
    std::thread::spawn(move || {
        while writer_rx.recv().is_ok() {}
    });
    let (outbound_tx, outbound) = mpsc::channel(4096);
    Fixture {
        session: Session::new(shared, writer_tx, outbound_tx),
        _data: data,
        _outbound: outbound,
    }
}

/// A Kotlin project folder with one source file, as a draft directory.
fn draft_with_app() -> TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let src_dir = dir.path().join("src");
    std::fs::create_dir_all(&src_dir).expect("mkdir");
    let app = src_dir.join("App.kt");
    std::fs::write(app, "fun main() {}").expect("write");
    dir
}

/// Make `project_id` the active draft over `dir`, with a live watcher. Returns
/// the instance id that watcher's events must carry.
fn live_draft(fx: &mut Fixture, project_id: &str, dir: &Path) -> u64 {
    let state = &mut fx.session.ui_draft;
    state.active = Some(UiDraftInfo {
        project_id: project_id.to_owned(),
        framework: UiFramework::KotlinCompose,
        status: UiDraftStatus::Ready,
        ..UiDraftInfo::default()
    });
    state.project_root = Some("alpha".to_owned());
    state.draft_dir = Some(dir.to_path_buf());
    state.begin_watch(project_id)
}

fn edit(project_id: &str, instance: u64) -> AuxEvent {
    AuxEvent::UiDraftWatch {
        project_id: project_id.to_owned(),
        instance,
        action: DraftAction::TranslateAndBuild,
    }
}

fn stop(project_id: &str) -> ClientBody {
    ClientBody::StopUiDraft {
        project_id: project_id.to_owned(),
    }
}

fn current_rev(fx: &Fixture) -> u32 {
    let active = fx.session.ui_draft.active.as_ref();
    active.map_or(0, |info| info.current_rev)
}

fn status_is(fx: &Fixture, status: UiDraftStatus) -> bool {
    let active = fx.session.ui_draft.active.as_ref();
    active.is_some_and(|info| info.status == status)
}

#[tokio::test]
async fn a_stale_watch_event_records_nothing_and_the_live_one_records_a_revision() {
    let mut fx = fixture();
    let dir = draft_with_app();
    let live = live_draft(&mut fx, "p-a", dir.path());

    fx.session.on_aux_event(edit("p-a", live - 1)).await;
    assert_eq!(current_rev(&fx), 0);
    assert!(fx.session.ui_draft.revisions.is_empty());

    // Positive control: the live watcher's event does record revision 1.
    fx.session.on_aux_event(edit("p-a", live)).await;
    assert_eq!(current_rev(&fx), 1);
    assert_eq!(fx.session.ui_draft.revisions.len(), 1);
}

#[tokio::test]
async fn a_stop_for_another_project_leaves_the_live_watch_running() {
    let mut fx = fixture();
    let dir = draft_with_app();
    let live = live_draft(&mut fx, "p-a", dir.path());

    fx.session.on_ui_draft_command(stop("p-b")).await;

    let watch = fx.session.ui_draft.watch_live.as_ref();
    assert_eq!(watch.map(|w| w.id), Some(live));
    assert!(status_is(&fx, UiDraftStatus::Ready));
    fx.session.on_aux_event(edit("p-a", live)).await;
    assert_eq!(current_rev(&fx), 1);
}

#[tokio::test]
async fn a_stop_invalidates_events_already_queued_for_its_watcher() {
    let mut fx = fixture();
    let dir = draft_with_app();
    let live = live_draft(&mut fx, "p-a", dir.path());

    fx.session.on_ui_draft_command(stop("p-a")).await;

    assert!(fx.session.ui_draft.watch_live.is_none());
    assert!(status_is(&fx, UiDraftStatus::Idle));
    // The event was queued before the stop; the actor now drains it.
    fx.session.on_aux_event(edit("p-a", live)).await;
    assert_eq!(current_rev(&fx), 0);
    assert!(fx.session.ui_draft.revisions.is_empty());
}

#[tokio::test]
async fn a_restarted_watcher_rejects_the_old_watchers_events() {
    let mut fx = fixture();
    let dir = draft_with_app();
    let live = live_draft(&mut fx, "p-a", dir.path());

    let restarted = fx.session.ui_draft.begin_watch("p-a");
    assert_ne!(live, restarted);

    fx.session.on_aux_event(edit("p-a", live)).await;
    assert_eq!(current_rev(&fx), 0);

    // An event is bound to its project as well as to its watcher.
    fx.session.on_aux_event(edit("p-b", restarted)).await;
    assert_eq!(current_rev(&fx), 0);

    fx.session.on_aux_event(edit("p-a", restarted)).await;
    assert_eq!(current_rev(&fx), 1);
}
