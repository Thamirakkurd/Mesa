//! Mesa 10D: revision numbers, publication and saved history with the real
//! `Session` and a file-backed SQLite writer. A save the database refuses
//! leaves the selected revision where it was, and reopening a draft recovers
//! the snapshot whose row never saved.
//!
//! Mesa 10D.1: the first watch event after a revert is recognised from the files,
//! never from the clock. A pure echo of the restore records nothing, and a real
//! edit, alone or in the same event as the restore, is recorded once as the next
//! number. Every step is awaited in order on the real session, so no test sleeps.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use mesa_core::ui_draft::DraftAction;
use mesa_core::{ConversationStore, SqliteStore};
use mesa_proto::{
    ClientBody, UiDraftEngine, UiDraftInfo, UiDraftRevision, UiDraftStatus, UiFramework,
};
use rusqlite::Connection;
use tokio::sync::mpsc;

use super::ui_draft_ops::PreviewKind;
use super::{AuxEvent, Session};
use crate::conv_writer::ConvCmd;
use crate::shared::Shared;
use crate::transport::RecordingTransport;
use crate::ui_draft::host::{DraftHostContent, DraftHostHandle};
use crate::ui_draft::workspace::{init_draft_git, revert_draft_revision, REVS_DIR_NAME};
use crate::writer::{spawn_writer, WriterCmd};

/// A session over `draft`, with its history in the SQLite file at `db`.
struct Harness {
    session: Session,
    writer: std::sync::mpsc::Sender<WriterCmd>,
    outbound: mpsc::Receiver<Vec<u8>>,
}

fn open(db: &Path, draft: &Path, current_rev: u32) -> Harness {
    let data_dir = db.parent().expect("parent").to_path_buf();
    let mut store = SqliteStore::open(db).expect("open store");
    // Draft rows reference their project. Later opens find the rows present.
    for id in ["p-a", "p-b"] {
        let _ = store.create_project(&project_row(id));
    }
    let (writer, _handle) = spawn_writer(store, db.to_path_buf()).expect("spawn writer");
    let shared = Arc::new(Shared::new(Arc::new(RecordingTransport::new()), data_dir));
    let (outbound_tx, outbound) = mpsc::channel(4096);
    let mut session = Session::new(shared, writer.clone(), outbound_tx);
    session.ui_draft.active = Some(draft_info(current_rev));
    session.ui_draft.project_root = Some("alpha".to_owned());
    session.ui_draft.draft_dir = Some(draft.to_path_buf());
    Harness {
        session,
        writer,
        outbound,
    }
}

fn project_row(id: &str) -> mesa_proto::ProjectSummary {
    mesa_proto::ProjectSummary {
        id: id.to_owned(),
        name: id.to_owned(),
        root_path: format!("/tmp/{id}"),
        git_remote: String::new(),
        default_branch: "main".to_owned(),
        created_at_ms: 1,
        last_opened_at_ms: 1,
        auto_commit: Some(false),
    }
}

fn draft_info(current_rev: u32) -> UiDraftInfo {
    draft_info_for("p-a", current_rev)
}

fn draft_info_for(project_id: &str, current_rev: u32) -> UiDraftInfo {
    UiDraftInfo {
        project_id: project_id.to_owned(),
        framework: UiFramework::KotlinCompose,
        status: UiDraftStatus::Ready,
        active_engine: UiDraftEngine::Translator,
        current_rev,
        updated_at_ms: 1,
        ..UiDraftInfo::default()
    }
}

fn current_rev(h: &Harness) -> Option<u32> {
    h.session
        .ui_draft
        .active
        .as_ref()
        .map(|info| info.current_rev)
}

/// Revision numbers the database holds for `p-a`, newest first.
fn saved_numbers(db: &Path) -> Vec<u32> {
    saved_numbers_for(db, "p-a")
}

fn saved_numbers_for(db: &Path, project_id: &str) -> Vec<u32> {
    let rows = saved_rows(db, project_id);
    rows.iter().map(|row| row.rev).collect()
}

/// The rows the database holds for `project_id`, newest first.
fn saved_rows(db: &Path, project_id: &str) -> Vec<UiDraftRevision> {
    let store = SqliteStore::open(db).expect("reopen store");
    store.list_ui_draft_revisions(project_id).expect("list")
}

fn app_text(draft: &Path) -> String {
    std::fs::read_to_string(draft.join("App.kt")).expect("read App.kt")
}

fn snapshot_text(draft: &Path, rev: u32) -> String {
    let path = draft
        .join(REVS_DIR_NAME)
        .join(format!("rev-{rev}"))
        .join("App.kt");
    std::fs::read_to_string(path).expect("read snapshot")
}

/// A draft folder with its rev-0 baseline, as a started draft has.
fn baseline(root: &Path) -> PathBuf {
    baseline_named(root, "draft")
}

fn baseline_named(root: &Path, name: &str) -> PathBuf {
    let draft = root.join(name);
    std::fs::create_dir_all(&draft).expect("mkdir");
    std::fs::write(draft.join("App.kt"), "one\n").expect("write");
    init_draft_git(&draft).expect("baseline");
    draft
}

#[tokio::test]
async fn a_refused_save_keeps_the_selected_revision_and_a_retry_recovers() {
    let root = tempfile::tempdir().expect("tempdir");
    let db = root.path().join("mesa.db");
    let draft = baseline(root.path());

    let mut h = open(&db, &draft, 0);
    h.writer
        .send(WriterCmd::Conv(Box::new(ConvCmd::UpsertUiDraft(
            draft_info(0),
        ))))
        .expect("upsert draft");
    let base = UiDraftRevision {
        project_id: "p-a".to_owned(),
        rev: 0,
        summary: "Initial draft copy".to_owned(),
        ..UiDraftRevision::default()
    };
    let history = h
        .session
        .open_revision_history("p-a", &draft, false, base)
        .await;
    assert_eq!(history.len(), 1);

    // The database refuses the next revision row.
    Connection::open(&db)
        .expect("sqlite")
        .execute_batch(
            r#"CREATE TRIGGER refuse_revision BEFORE INSERT ON ui_draft_revisions
               BEGIN SELECT RAISE(ABORT, 'refused'); END;"#,
        )
        .expect("trigger");
    std::fs::write(draft.join("App.kt"), "two\n").expect("edit");
    h.session.record_draft_revision("p-a", "Edit").await;
    // The snapshot is published, but the selected revision and history stay put.
    assert!(draft.join(REVS_DIR_NAME).join("rev-1").is_dir());
    assert_eq!(current_rev(&h), Some(0));
    assert!(h.session.ui_draft.revisions.is_empty());
    assert_eq!(saved_numbers(&db), vec![0]);

    // Once the database accepts rows, the retry numbers above the unsaved snapshot.
    Connection::open(&db)
        .expect("sqlite")
        .execute_batch("DROP TRIGGER refuse_revision;")
        .expect("drop trigger");
    std::fs::write(draft.join("App.kt"), "three\n").expect("edit");
    h.session.record_draft_revision("p-a", "Edit").await;
    assert_eq!(current_rev(&h), Some(2));
    assert_eq!(saved_numbers(&db), vec![2, 0]);

    // Reopening recovers rev-1, which has no row, and keeps the other rows.
    drop(h);
    let mut reopened = open(&db, &draft, 2);
    let history = reopened
        .session
        .open_revision_history("p-a", &draft, true, UiDraftRevision::default())
        .await;
    let numbers: Vec<u32> = history.iter().map(|row| row.rev).collect();
    assert_eq!(numbers, vec![2, 1, 0]);
    let recovered = history
        .iter()
        .find(|row| row.rev == 1)
        .expect("recovered row");
    assert_eq!(recovered.summary, "Recovered revision (rev 1)");
    assert_eq!(recovered.files_changed, 1);
    assert_eq!(saved_numbers(&db), vec![2, 1, 0]);

    // Every revision restores byte for byte from its snapshot.
    for (rev, expected) in [(0, "one\n"), (1, "two\n"), (2, "three\n")] {
        revert_draft_revision(&draft, rev).expect("revert");
        assert_eq!(app_text(&draft), expected, "rev-{rev}");
        assert_eq!(snapshot_text(&draft, rev), expected, "snapshot rev-{rev}");
    }

    // An edit after reopening takes the next free number and keeps rev-2.
    std::fs::write(draft.join("App.kt"), "four\n").expect("edit");
    reopened.session.record_draft_revision("p-a", "Edit").await;
    assert_eq!(current_rev(&reopened), Some(3));
    assert_eq!(snapshot_text(&draft, 2), "three\n");
    assert_eq!(saved_numbers(&db), vec![3, 2, 1, 0]);
}

// ---- Mesa 10D.1: the first watch event after a revert ----

const REV0: &str = "one\n";
const REV1: &str = "two\n";
const REV2: &str = "three\nthree\nthree\n";
/// One line longer than revision 1 and one shorter than revision 2, so statistics
/// against 1 (one insertion) differ from statistics against 2 (one deletion).
const EDIT: &str = "two\nplus\n";

fn write_app(draft: &Path, body: &str) {
    std::fs::write(draft.join("App.kt"), body).expect("write");
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).expect("read")
}

fn upsert_draft(h: &Harness, info: UiDraftInfo) {
    let cmd = WriterCmd::Conv(Box::new(ConvCmd::UpsertUiDraft(info)));
    h.writer.send(cmd).expect("upsert draft");
}

fn base_row(project_id: &str) -> UiDraftRevision {
    UiDraftRevision {
        project_id: project_id.to_owned(),
        rev: 0,
        summary: "Initial draft copy".to_owned(),
        ..UiDraftRevision::default()
    }
}

/// Save the baseline row of a fresh draft, as starting a draft does.
async fn open_history(h: &mut Harness, project_id: &str, draft: &Path) {
    let base = base_row(project_id);
    let session = &h.session;
    let history = session
        .open_revision_history(project_id, draft, false, base)
        .await;
    h.session.ui_draft.revisions = history;
}

fn watch(project_id: &str, instance: u64, action: DraftAction) -> AuxEvent {
    AuxEvent::UiDraftWatch {
        project_id: project_id.to_owned(),
        instance,
        action,
    }
}

async fn deliver(h: &mut Harness, event: AuxEvent) {
    h.session.on_aux_event(event).await;
}

/// Deliver a watch event of `action` from watcher `instance` of `p-a`.
async fn send_watch(h: &mut Harness, instance: u64, action: DraftAction) {
    let event = watch("p-a", instance, action);
    deliver(h, event).await;
}

async fn revert(h: &mut Harness, project_id: &str, rev: u32) {
    let command = ClientBody::RevertUiDraft {
        project_id: project_id.to_owned(),
        rev,
    };
    h.session.on_ui_draft_command(command).await;
}

/// Revisions 0, 1 and 2 recorded through live watch events, then the real revert
/// command back to 1. Returns the harness, the draft and the live watcher's id.
async fn reverted_to_one(root: &Path, framework: UiFramework) -> (Harness, PathBuf, u64) {
    let db = root.join("mesa.db");
    let draft = baseline(root);
    let mut h = open(&db, &draft, 0);
    if let Some(info) = h.session.ui_draft.active.as_mut() {
        info.framework = framework;
    }
    upsert_draft(&h, draft_info(0));
    open_history(&mut h, "p-a", &draft).await;
    let instance = h.session.ui_draft.begin_watch("p-a");

    write_app(&draft, REV1);
    send_watch(&mut h, instance, DraftAction::TranslateAndBuild).await;
    assert_eq!(current_rev(&h), Some(1));
    write_app(&draft, REV2);
    send_watch(&mut h, instance, DraftAction::TranslateAndBuild).await;
    assert_eq!(current_rev(&h), Some(2));

    revert(&mut h, "p-a", 1).await;
    assert_eq!(current_rev(&h), Some(1));
    assert_eq!(app_text(&draft), REV1);
    assert!(h.session.ui_draft.restore_echo.is_some());
    (h, draft, instance)
}

/// A preview host with no listener, so a test can read what reached it.
fn attach_host(h: &mut Harness, draft: &Path) -> Arc<Mutex<DraftHostContent>> {
    let host = DraftHostHandle::detached(draft.to_path_buf());
    let content = Arc::clone(&host.content);
    h.session.ui_draft.host = Some(host);
    content
}

/// How many times the translator has published into the host.
fn translator_runs(content: &Arc<Mutex<DraftHostContent>>) -> u32 {
    let guard = content.lock().expect("host content");
    guard.rev
}

/// The revision the host's page badge shows.
fn shown_rev(content: &Arc<Mutex<DraftHostContent>>) -> u32 {
    let guard = content.lock().expect("host content");
    guard.draft_rev
}

fn mint_dioxus(h: &mut Harness) {
    let _ = h.session.ui_draft.mint_job(PreviewKind::Dioxus, "p-a");
}

fn dioxus_running(h: &Harness) -> bool {
    h.session.ui_draft.dioxus_job.is_some()
}

/// Every frame emitted so far, as text. Notices carry their text unencoded.
fn emitted_text(h: &mut Harness) -> String {
    let mut text = String::new();
    while let Ok(frame) = h.outbound.try_recv() {
        text.push_str(&String::from_utf8_lossy(&frame));
    }
    text
}

/// Files changed, insertions and deletions of one history row.
fn stats(row: &UiDraftRevision) -> (u32, u32, u32) {
    (row.files_changed, row.insertions, row.deletions)
}

/// Exactly one new revision, number 3, exists beside the untouched 0, 1 and 2.
fn assert_revision_three(h: &Harness, db: &Path, draft: &Path, label: &str) {
    assert_eq!(current_rev(h), Some(3));
    assert_eq!(saved_numbers(db), vec![3, 2, 1, 0]);
    let kept = &h.session.ui_draft.revisions;
    let numbers: Vec<u32> = kept.iter().map(|row| row.rev).collect();
    assert_eq!(numbers, vec![3, 2, 1, 0]);
    for (rev, body) in [(0, REV0), (1, REV1), (2, REV2), (3, EDIT)] {
        assert_eq!(snapshot_text(draft, rev), body, "snapshot rev-{rev}");
    }
    assert_eq!(app_text(draft), EDIT);
    assert!(!draft.join(REVS_DIR_NAME).join("rev-4").exists());

    // Statistics compare with revision 1, the selected one, not with 2.
    let rows = saved_rows(db, "p-a");
    let row = rows.iter().find(|row| row.rev == 3).expect("row 3");
    assert_eq!(stats(row), (1, 1, 0));
    assert_eq!(row.summary, format!("{label} (rev 3)"));
}

/// After a reopen the history is unchanged: nothing is recovered or duplicated.
async fn assert_history_after_reopen(h: Harness, db: &Path, draft: &Path) {
    drop(h);
    let mut reopened = open(db, draft, 3);
    let history = reopened
        .session
        .open_revision_history("p-a", draft, true, UiDraftRevision::default())
        .await;
    let numbers: Vec<u32> = history.iter().map(|row| row.rev).collect();
    assert_eq!(numbers, vec![3, 2, 1, 0]);
    let third = history.iter().find(|row| row.rev == 3).expect("row 3");
    assert_eq!(stats(third), (1, 1, 0));
    assert_eq!(saved_numbers(db), vec![3, 2, 1, 0]);
}

/// A real edit after the restore: in the same event as the restore's echo
/// (`separate = false`), or after a first event that was only the echo.
async fn edit_after_restore(
    framework: UiFramework,
    action: DraftAction,
    label: &str,
    separate: bool,
) {
    let root = tempfile::tempdir().expect("tempdir");
    let db = root.path().join("mesa.db");
    let (mut h, draft, instance) = reverted_to_one(root.path(), framework).await;
    let content = attach_host(&mut h, &draft);
    let dioxus = action == DraftAction::RestartDioxus;
    let runs = translator_runs(&content);

    if separate {
        if dioxus {
            mint_dioxus(&mut h);
        }
        send_watch(&mut h, instance, action).await;
        // The echo records nothing, and the Dioxus preview restarts as before.
        assert_eq!(current_rev(&h), Some(1));
        assert_eq!(saved_numbers(&db), vec![2, 1, 0]);
        assert_eq!(translator_runs(&content), runs);
        assert!(!dioxus_running(&h));
    }

    write_app(&draft, EDIT);
    if dioxus {
        mint_dioxus(&mut h);
    }
    send_watch(&mut h, instance, action).await;

    assert_revision_three(&h, &db, &draft, label);
    assert_eq!(shown_rev(&content), 3);
    if dioxus {
        assert!(!dioxus_running(&h), "the Dioxus preview was restarted");
    } else {
        assert_eq!(translator_runs(&content), runs + 1);
    }

    // The same tree again is not a second revision.
    send_watch(&mut h, instance, action).await;
    assert_eq!(saved_numbers(&db), vec![3, 2, 1, 0]);
    assert_history_after_reopen(h, &db, &draft).await;
}

#[tokio::test]
async fn a_pure_restore_echo_records_nothing_and_refreshes_nothing() {
    let root = tempfile::tempdir().expect("tempdir");
    let db = root.path().join("mesa.db");
    let (mut h, draft, instance) = reverted_to_one(root.path(), UiFramework::KotlinCompose).await;
    let content = attach_host(&mut h, &draft);
    let runs = translator_runs(&content);

    // The echo may arrive more than once, and as either Kotlin action.
    send_watch(&mut h, instance, DraftAction::TranslateAndBuild).await;
    send_watch(&mut h, instance, DraftAction::FullRealBuild).await;

    assert_eq!(current_rev(&h), Some(1));
    assert_eq!(saved_numbers(&db), vec![2, 1, 0]);
    assert_eq!(translator_runs(&content), runs);
    assert_eq!(app_text(&draft), REV1);
    assert_eq!(snapshot_text(&draft, 2), REV2);
    assert!(!draft.join(REVS_DIR_NAME).join("rev-3").exists());
}

#[tokio::test]
async fn a_kotlin_edit_in_the_same_event_as_the_restore_is_recorded_once() {
    edit_after_restore(
        UiFramework::KotlinCompose,
        DraftAction::TranslateAndBuild,
        "Kotlin edit",
        false,
    )
    .await;
}

#[tokio::test]
async fn a_kotlin_edit_right_after_the_echo_is_recorded_once() {
    edit_after_restore(
        UiFramework::KotlinCompose,
        DraftAction::TranslateAndBuild,
        "Kotlin edit",
        true,
    )
    .await;
}

#[tokio::test]
async fn a_gradle_edit_right_after_a_restore_is_not_discarded() {
    edit_after_restore(
        UiFramework::KotlinViews,
        DraftAction::FullRealBuild,
        "Gradle edit",
        false,
    )
    .await;
    edit_after_restore(
        UiFramework::KotlinViews,
        DraftAction::FullRealBuild,
        "Gradle edit",
        true,
    )
    .await;
}

#[tokio::test]
async fn a_dioxus_echo_restarts_the_preview_and_records_nothing() {
    let root = tempfile::tempdir().expect("tempdir");
    let db = root.path().join("mesa.db");
    let (mut h, _draft, instance) = reverted_to_one(root.path(), UiFramework::Dioxus).await;
    mint_dioxus(&mut h);

    send_watch(&mut h, instance, DraftAction::RestartDioxus).await;

    assert!(!dioxus_running(&h), "the preview restart is preserved");
    assert_eq!(current_rev(&h), Some(1));
    assert_eq!(saved_numbers(&db), vec![2, 1, 0]);
}

#[tokio::test]
async fn a_dioxus_edit_in_the_same_event_as_the_restore_is_recorded_once() {
    edit_after_restore(
        UiFramework::Dioxus,
        DraftAction::RestartDioxus,
        "Dioxus restart",
        false,
    )
    .await;
}

#[tokio::test]
async fn a_dioxus_edit_right_after_the_echo_is_recorded_once() {
    edit_after_restore(
        UiFramework::Dioxus,
        DraftAction::RestartDioxus,
        "Dioxus restart",
        true,
    )
    .await;
}

#[tokio::test]
async fn a_restore_echo_never_crosses_to_another_project_or_watcher() {
    let root = tempfile::tempdir().expect("tempdir");
    let db = root.path().join("mesa.db");
    let draft_a = baseline(root.path());
    let mut h = open(&db, &draft_a, 0);
    upsert_draft(&h, draft_info(0));
    open_history(&mut h, "p-a", &draft_a).await;
    let watch_a = h.session.ui_draft.begin_watch("p-a");
    write_app(&draft_a, REV1);
    send_watch(&mut h, watch_a, DraftAction::TranslateAndBuild).await;
    revert(&mut h, "p-a", 0).await;
    assert_eq!(current_rev(&h), Some(0));
    assert!(h.session.ui_draft.restore_echo.is_some());

    // Switch to p-b without going through a stop, so only the echo's own scope can
    // keep p-a's marker from applying. p-b is also at revision 0, matching its files.
    let draft_b = baseline_named(root.path(), "draft-b");
    upsert_draft(&h, draft_info_for("p-b", 0));
    let state = &mut h.session.ui_draft;
    state.active = Some(draft_info_for("p-b", 0));
    state.project_root = Some("beta".to_owned());
    state.draft_dir = Some(draft_b.clone());
    let watch_b = state.begin_watch("p-b");
    let content = attach_host(&mut h, &draft_b);
    open_history(&mut h, "p-b", &draft_b).await;
    let runs = translator_runs(&content);

    // The old watcher's event is rejected before any effect.
    send_watch(&mut h, watch_a, DraftAction::TranslateAndBuild).await;
    assert_eq!(translator_runs(&content), runs);
    assert_eq!(saved_numbers_for(&db, "p-b"), vec![0]);

    // p-b's own event is processed as an edit, not swallowed as p-a's echo.
    let own = watch("p-b", watch_b, DraftAction::TranslateAndBuild);
    deliver(&mut h, own).await;
    assert_eq!(translator_runs(&content), runs + 1);
    assert!(h.session.ui_draft.restore_echo.is_none());

    // A real p-b edit is recorded for p-b only.
    write_app(&draft_b, REV1);
    let edit = watch("p-b", watch_b, DraftAction::TranslateAndBuild);
    deliver(&mut h, edit).await;
    assert_eq!(current_rev(&h), Some(1));
    assert_eq!(saved_numbers_for(&db, "p-b"), vec![1, 0]);
    assert_eq!(saved_numbers_for(&db, "p-a"), vec![1, 0]);
    assert_eq!(app_text(&draft_a), REV0);
}

#[tokio::test]
async fn stopping_the_runtime_drops_a_pending_restore_echo() {
    let root = tempfile::tempdir().expect("tempdir");
    let (mut h, _draft, instance) = reverted_to_one(root.path(), UiFramework::KotlinCompose).await;

    h.session.ui_draft.stop_runtime();

    assert!(h.session.ui_draft.restore_echo.is_none());
    // The stopped watcher's queued event is rejected as before.
    send_watch(&mut h, instance, DraftAction::TranslateAndBuild).await;
    assert_eq!(current_rev(&h), Some(1));
}

#[tokio::test]
async fn a_failed_comparison_is_reported_and_never_discards_the_event() {
    let root = tempfile::tempdir().expect("tempdir");
    let (mut h, draft, instance) = reverted_to_one(root.path(), UiFramework::KotlinCompose).await;
    let content = attach_host(&mut h, &draft);
    let runs = translator_runs(&content);
    let _ = emitted_text(&mut h);

    // The selected revision's snapshot is gone, so the files cannot be compared.
    std::fs::remove_dir_all(draft.join(REVS_DIR_NAME).join("rev-1")).expect("remove snapshot");
    send_watch(&mut h, instance, DraftAction::TranslateAndBuild).await;

    let text = emitted_text(&mut h);
    assert!(text.contains("Draft change check failed"), "{text}");
    // The event was handled as an edit: the preview refreshed and recording was tried.
    assert_eq!(translator_runs(&content), runs + 1);
    assert!(text.contains("Draft revision snapshot failed"), "{text}");
    assert!(h.session.ui_draft.restore_echo.is_none());
}

#[tokio::test]
async fn a_failed_revert_changes_nothing_in_the_draft_or_its_history() {
    let root = tempfile::tempdir().expect("tempdir");
    let db = root.path().join("mesa.db");
    let (mut h, draft, instance) = reverted_to_one(root.path(), UiFramework::KotlinCompose).await;
    // Work after the restore: an edit to App.kt and a file only the user has.
    write_app(&draft, EDIT);
    std::fs::write(draft.join("Notes.kt"), "mine\n").expect("write");
    send_watch(&mut h, instance, DraftAction::TranslateAndBuild).await;
    assert_eq!(current_rev(&h), Some(3));
    write_app(&draft, "unrecorded\n");

    // A directory where revision 0 has a file blocks the restore before any change.
    let app = draft.join("App.kt");
    std::fs::remove_file(&app).expect("remove");
    std::fs::create_dir(&app).expect("mkdir");
    std::fs::write(app.join("x.kt"), "inner\n").expect("write");
    let before = saved_rows(&db, "p-a");
    let _ = emitted_text(&mut h);

    revert(&mut h, "p-a", 0).await;

    let text = emitted_text(&mut h);
    assert!(text.contains("Revert failed"), "{text}");
    assert_eq!(current_rev(&h), Some(3));
    assert_eq!(saved_rows(&db, "p-a"), before);
    assert_eq!(snapshot_text(&draft, 2), REV2);
    assert_eq!(snapshot_text(&draft, 3), EDIT);
    assert_eq!(read(&draft.join("Notes.kt")), "mine\n");
    assert_eq!(read(&draft.join("App.kt").join("x.kt")), "inner\n");
}
