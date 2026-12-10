use mesa_core::{
    now_ms, tail_on_char_boundary, ConversationStore, HarnessPrefRow, RunStatus, SessionSummary,
    SqliteStore, Store, StoreError, Transition, SCHEMA_VERSION,
};

fn transition(run_id: u64, to: RunStatus) -> Transition {
    Transition {
        run_id,
        to,
        at_ms: now_ms(),
    }
}

#[test]
fn push_delta_buffers_without_writing() {
    let mut store = SqliteStore::open_in_memory().unwrap();
    store.push_delta(1, "hello ");
    store.push_delta(1, "world");
    assert_eq!(store.pending_len(), 2);
    assert!(store.debug_event_kinds(1).unwrap().is_empty());
}

#[test]
fn flush_deltas_writes_and_clears() {
    let mut store = SqliteStore::open_in_memory().unwrap();
    store
        .commit_transition(&transition(1, RunStatus::Running))
        .unwrap();
    store.push_delta(1, "a");
    store.push_delta(1, "b");
    assert_eq!(store.flush_deltas().unwrap(), 2);
    assert_eq!(store.pending_len(), 0);
    assert_eq!(
        store.debug_event_kinds(1).unwrap(),
        vec!["transition", "delta", "delta"]
    );
}

#[test]
fn commit_transition_preserves_delta_order() {
    let mut store = SqliteStore::open_in_memory().unwrap();
    store
        .commit_transition(&transition(1, RunStatus::Running))
        .unwrap();
    store.push_delta(1, "first");
    store.push_delta(1, "second");
    store
        .commit_transition(&transition(1, RunStatus::Completed))
        .unwrap();
    assert_eq!(store.pending_len(), 0);
    assert_eq!(
        store.debug_event_kinds(1).unwrap(),
        vec!["transition", "delta", "delta", "transition"]
    );
}

#[test]
fn invalid_transition_keeps_pending_and_writes_nothing() {
    let mut store = SqliteStore::open_in_memory().unwrap();
    store
        .commit_transition(&transition(1, RunStatus::Running))
        .unwrap();
    store
        .commit_transition(&transition(1, RunStatus::Completed))
        .unwrap();
    store.push_delta(1, "late");
    let err = store
        .commit_transition(&transition(1, RunStatus::Running))
        .unwrap_err();
    assert!(matches!(err, StoreError::InvalidTransition { .. }));
    assert_eq!(store.pending_len(), 1);
    assert_eq!(
        store.debug_event_kinds(1).unwrap(),
        vec!["transition", "transition"]
    );
}

#[test]
fn foreign_key_failure_rolls_back_and_retains_pending() {
    let mut store = SqliteStore::open_in_memory().unwrap();
    store.push_delta(1, "for run 1");
    store.push_delta(99, "orphan");
    let err = store
        .commit_transition(&transition(1, RunStatus::Running))
        .unwrap_err();
    assert!(matches!(err, StoreError::Sqlite(_)));
    assert_eq!(store.pending_len(), 2);
    assert!(store.debug_event_kinds(1).unwrap().is_empty());
    assert!(store.debug_event_kinds(99).unwrap().is_empty());
}

#[test]
fn crash_recovery_marks_running_interrupted() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mesa.sqlite3");
    {
        let mut store = SqliteStore::open(&path).unwrap();
        store
            .commit_transition(&transition(7, RunStatus::Running))
            .unwrap();
        store.push_delta(7, "flushed ");
        store.flush_deltas().unwrap();
        store.push_delta(7, "lost on crash");
    }
    let mut store = SqliteStore::open(&path).unwrap();
    assert_eq!(store.mark_stale_running_interrupted().unwrap(), 1);
    let snapshot = store.load_snapshot().unwrap();
    assert_eq!(snapshot.runs.len(), 1);
    assert_eq!(snapshot.runs[0].run_id, 7);
    assert_eq!(snapshot.runs[0].status, RunStatus::Interrupted);
    assert_eq!(snapshot.runs[0].text, "flushed ");
}

#[test]
fn snapshot_includes_unflushed_pending_text() {
    let mut store = SqliteStore::open_in_memory().unwrap();
    store
        .commit_transition(&transition(3, RunStatus::Running))
        .unwrap();
    store.push_delta(3, "persisted ");
    store.flush_deltas().unwrap();
    store.push_delta(3, "pending");
    let snapshot = store.load_snapshot().unwrap();
    assert_eq!(snapshot.runs[0].text, "persisted pending");
}

#[test]
fn tail_on_char_boundary_handles_multibyte() {
    assert_eq!(tail_on_char_boundary("héllo", 4), "llo");
    assert_eq!(tail_on_char_boundary("héllo", 5), "éllo");
    assert_eq!(tail_on_char_boundary("héllo", 99), "héllo");
    assert_eq!(tail_on_char_boundary("abc", 3), "abc");
}

fn sample_session() -> SessionSummary {
    let at = now_ms();
    SessionSummary {
        id: "ses-v5".to_owned(),
        title: "V5".to_owned(),
        provider_id: "cli-claude".to_owned(),
        model_id: "default".to_owned(),
        thinking_level: Default::default(),
        created_at_ms: at,
        updated_at_ms: at,
        project_id: None,
    }
}

#[test]
fn fresh_store_reaches_current_version() {
    let store = SqliteStore::open_in_memory().unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    assert_eq!(SCHEMA_VERSION, 11);
}

#[test]
fn v4_upgrade_keeps_existing_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v4.sqlite3");
    {
        let mut store = SqliteStore::open(&path).unwrap();
        store.create_session(&sample_session()).unwrap();
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch("DROP TABLE harness_sessions; PRAGMA user_version=4;")
            .unwrap();
    }
    let mut store = SqliteStore::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    assert!(store.get_session("ses-v5").unwrap().is_some());
    store
        .set_harness_session("ses-v5", "claude", "cli-42", now_ms())
        .unwrap();
    assert_eq!(
        store
            .harness_session("ses-v5", "claude")
            .unwrap()
            .as_deref(),
        Some("cli-42")
    );
}

#[test]
fn deleting_session_cascades_harness_session() {
    let mut store = SqliteStore::open_in_memory().unwrap();
    store.create_session(&sample_session()).unwrap();
    store
        .set_harness_session("ses-v5", "claude", "cli-9", now_ms())
        .unwrap();
    assert!(store.harness_session("ses-v5", "claude").unwrap().is_some());
    assert!(store.delete_session("ses-v5").unwrap());
    assert!(store.harness_session("ses-v5", "claude").unwrap().is_none());
}

fn pref(harness: &str, mode: &str, model: &str) -> HarnessPrefRow {
    HarnessPrefRow {
        harness: harness.to_owned(),
        permission_mode: mode.to_owned(),
        model_override: model.to_owned(),
    }
}

#[test]
fn harness_prefs_round_trip_accept_edits_and_auto() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("prefs.sqlite3");
    {
        let mut store = SqliteStore::open(&path).unwrap();
        assert!(store.harness_prefs().unwrap().is_empty());
        store
            .set_harness_pref(&pref("agy", "accept-edits", ""), now_ms())
            .unwrap();
        store
            .set_harness_pref(&pref("claude", "bypassPermissions", "opus"), now_ms())
            .unwrap();
    }
    {
        let mut store = SqliteStore::open(&path).unwrap();
        assert_eq!(
            store.harness_prefs().unwrap(),
            vec![
                pref("agy", "accept-edits", ""),
                pref("claude", "bypassPermissions", "opus"),
            ]
        );
        store
            .set_harness_pref(&pref("agy", "auto", "gemini-3-pro"), now_ms())
            .unwrap();
    }
    let store = SqliteStore::open(&path).unwrap();
    assert_eq!(
        store.harness_prefs().unwrap(),
        vec![
            pref("agy", "auto", "gemini-3-pro"),
            pref("claude", "bypassPermissions", "opus"),
        ]
    );
}

#[test]
fn sectioned_runs_and_sections_round_trip() {
    use mesa_proto::{SectionStatus, SectionSummary, SectionedRunStatus, SectionedRunSummary};

    let mut store = SqliteStore::open_in_memory().unwrap();
    let run = SectionedRunSummary {
        id: "run-1".to_owned(),
        session_id: "session-1".to_owned(),
        prompt: "Investigate".to_owned(),
        status: SectionedRunStatus::Running,
        sections: Vec::new(),
        merged_output: String::new(),
        created_at_ms: now_ms(),
    };
    store.upsert_sectioned_run(&run, now_ms()).unwrap();
    let section = SectionSummary {
        id: "sec-1".to_owned(),
        run_id: run.id.clone(),
        session_id: run.session_id.clone(),
        title: "Review logs".to_owned(),
        status: SectionStatus::Completed,
        output: "clean".to_owned(),
        error: String::new(),
        provider_id: "cli-claude".to_owned(),
        model_id: "sonnet".to_owned(),
    };
    store.upsert_section(&section).unwrap();
    let rows = store.list_sectioned_runs("session-1").unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].status, SectionedRunStatus::Running);
    assert_eq!(rows[0].sections.len(), 1);
    assert_eq!(rows[0].sections[0].status, SectionStatus::Completed);
    assert_eq!(rows[0].sections[0].output, "clean");
}
