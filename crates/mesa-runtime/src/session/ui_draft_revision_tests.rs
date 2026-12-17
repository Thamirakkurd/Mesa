//! Mesa 10D: revision numbers, publication and saved history with the real
//! `Session` and a file-backed SQLite writer. A save the database refuses
//! leaves the selected revision where it was, and reopening a draft recovers
//! the snapshot whose row never saved.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use mesa_core::{ConversationStore, SqliteStore};
use mesa_proto::{UiDraftEngine, UiDraftInfo, UiDraftRevision, UiDraftStatus, UiFramework};
use rusqlite::Connection;
use tokio::sync::mpsc;

use super::Session;
use crate::conv_writer::ConvCmd;
use crate::shared::Shared;
use crate::transport::RecordingTransport;
use crate::ui_draft::workspace::{init_draft_git, revert_draft_revision, REVS_DIR_NAME};
use crate::writer::{spawn_writer, WriterCmd};

/// A session over `draft`, with its history in the SQLite file at `db`.
struct Harness {
    session: Session,
    writer: std::sync::mpsc::Sender<WriterCmd>,
    _outbound: mpsc::Receiver<Vec<u8>>,
}

fn open(db: &Path, draft: &Path, current_rev: u32) -> Harness {
    let data_dir = db.parent().expect("parent").to_path_buf();
    let mut store = SqliteStore::open(db).expect("open store");
    // Draft rows reference their project. Later opens find the row present.
    let _ = store.create_project(&mesa_proto::ProjectSummary {
        id: "p-a".to_owned(),
        name: "Alpha".to_owned(),
        root_path: "/tmp/p-a".to_owned(),
        git_remote: String::new(),
        default_branch: "main".to_owned(),
        created_at_ms: 1,
        last_opened_at_ms: 1,
        auto_commit: Some(false),
    });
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
        _outbound: outbound,
    }
}

fn draft_info(current_rev: u32) -> UiDraftInfo {
    UiDraftInfo {
        project_id: "p-a".to_owned(),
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
    let store = SqliteStore::open(db).expect("reopen store");
    store
        .list_ui_draft_revisions("p-a")
        .expect("list")
        .iter()
        .map(|row| row.rev)
        .collect()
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
    let draft = root.join("draft");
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
