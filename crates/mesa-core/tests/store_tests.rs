use mesa_core::{
    now_ms, tail_on_char_boundary, RunStatus, SqliteStore, Store, StoreError, Transition,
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
