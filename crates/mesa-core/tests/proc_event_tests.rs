use mesa_core::{
    proc_kind_as_str, proc_kind_from_str, ProcEvent, ProcEventKind, SqliteStore, Store,
};

fn event(kind: ProcEventKind, pid: u32, code: i64, detail: &str, at_ms: u64) -> ProcEvent {
    ProcEvent {
        kind,
        pid,
        code,
        detail: detail.to_owned(),
        at_ms,
    }
}

#[test]
fn proc_events_round_trip_and_are_newest_first() {
    let mut store = SqliteStore::open_in_memory().unwrap();
    let first = event(ProcEventKind::ShellSpawned, 101, 0, "/bin/sh", 1000);
    let second = event(ProcEventKind::UnexpectedSigkill, 102, 9, "sleep(300)", 2000);
    store.record_proc_event(&first).unwrap();
    store.record_proc_event(&second).unwrap();

    let all = store.recent_proc_events(10).unwrap();
    assert_eq!(all, vec![second.clone(), first]);

    let limited = store.recent_proc_events(1).unwrap();
    assert_eq!(limited, vec![second]);
    assert!(store.recent_proc_events(0).unwrap().is_empty());
}

#[test]
fn every_kind_survives_string_round_trip() {
    let mut store = SqliteStore::open_in_memory().unwrap();
    let cases = [
        (ProcEventKind::ShellSpawned, "shell_spawned"),
        (ProcEventKind::ShellExited, "shell_exited"),
        (ProcEventKind::Teardown, "teardown"),
        (ProcEventKind::UnexpectedSigkill, "unexpected_sigkill"),
        (ProcEventKind::OsExitReason, "os_exit_reason"),
    ];
    for (kind, raw) in cases {
        assert_eq!(proc_kind_as_str(kind), raw);
        assert_eq!(proc_kind_from_str(raw), Some(kind));
        store.record_proc_event(&event(kind, 1, 0, raw, 7)).unwrap();
        let latest = store.latest_proc_event(kind).unwrap().unwrap();
        assert_eq!(latest.kind, kind);
        assert_eq!(latest.detail, raw);
    }
    assert_eq!(proc_kind_from_str("unknown"), None);
}

#[test]
fn latest_proc_event_ignores_other_kinds() {
    let mut store = SqliteStore::open_in_memory().unwrap();
    store
        .record_proc_event(&event(ProcEventKind::OsExitReason, 1, 3, "old", 100))
        .unwrap();
    store
        .record_proc_event(&event(ProcEventKind::ShellExited, 2, 0, "other", 200))
        .unwrap();
    store
        .record_proc_event(&event(ProcEventKind::OsExitReason, 3, 9, "new", 300))
        .unwrap();

    let latest = store
        .latest_proc_event(ProcEventKind::OsExitReason)
        .unwrap()
        .unwrap();
    assert_eq!(latest, event(ProcEventKind::OsExitReason, 3, 9, "new", 300));
    assert_eq!(
        store.latest_proc_event(ProcEventKind::Teardown).unwrap(),
        None
    );
}

#[test]
fn record_proc_event_does_not_touch_pending_deltas() {
    let mut store = SqliteStore::open_in_memory().unwrap();
    store.push_delta(7, "still buffered");
    assert_eq!(store.pending_len(), 1);
    store
        .record_proc_event(&event(ProcEventKind::Teardown, 42, 0, "killpg", 500))
        .unwrap();
    assert_eq!(store.pending_len(), 1);
    assert_eq!(store.recent_proc_events(5).unwrap().len(), 1);
    assert!(store.debug_event_kinds(7).unwrap().is_empty());
}

#[test]
fn proc_events_survive_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mesa.sqlite3");
    {
        let mut store = SqliteStore::open(&path).unwrap();
        store
            .record_proc_event(&event(
                ProcEventKind::UnexpectedSigkill,
                55,
                9,
                "sigkill",
                900,
            ))
            .unwrap();
    }
    let store = SqliteStore::open(&path).unwrap();
    let expected = event(ProcEventKind::UnexpectedSigkill, 55, 9, "sigkill", 900);
    assert_eq!(store.recent_proc_events(5).unwrap(), vec![expected]);
}

#[test]
fn migration_is_idempotent_on_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mesa.sqlite3");
    drop(SqliteStore::open(&path).unwrap());
    drop(SqliteStore::open(&path).unwrap());
    drop(SqliteStore::open(&path).unwrap());
}
