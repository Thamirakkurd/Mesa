//! SQL statements used by [`super::SqliteStore`], kept in one place.

/// Idempotent migration creating the run table, append-only event log and index.
pub const MIGRATION: &str = r#"
CREATE TABLE IF NOT EXISTS runs(
  id INTEGER PRIMARY KEY,
  status TEXT NOT NULL,
  created_ms INTEGER NOT NULL,
  updated_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS events(
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  run_id INTEGER NOT NULL REFERENCES runs(id),
  kind TEXT NOT NULL CHECK(kind IN ('delta','transition')),
  payload TEXT NOT NULL,
  at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS events_run ON events(run_id, id);
CREATE TABLE IF NOT EXISTS proc_events(
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  kind TEXT NOT NULL CHECK(kind IN (
    'shell_spawned','shell_exited','teardown','unexpected_sigkill','os_exit_reason'
  )),
  pid INTEGER NOT NULL,
  code INTEGER NOT NULL,
  detail TEXT NOT NULL,
  at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS proc_events_kind ON proc_events(kind, id);
"#;

pub const INSERT_DELTA: &str =
    "INSERT INTO events(run_id,kind,payload,at_ms) VALUES(?1,'delta',?2,?3)";

pub const INSERT_TRANSITION: &str =
    "INSERT INTO events(run_id,kind,payload,at_ms) VALUES(?1,'transition',?2,?3)";

pub const UPSERT_RUN: &str = concat!(
    "INSERT INTO runs(id,status,created_ms,updated_ms) VALUES(?1,?2,?3,?3) ",
    "ON CONFLICT(id) DO UPDATE SET status=excluded.status, updated_ms=excluded.updated_ms",
);

pub const SELECT_STATUS: &str = "SELECT status FROM runs WHERE id = ?1";

pub const SELECT_RECENT_RUNS: &str = "SELECT id, status FROM runs ORDER BY id DESC LIMIT ?1";

pub const SELECT_DELTAS: &str =
    "SELECT payload FROM events WHERE run_id = ?1 AND kind = 'delta' ORDER BY id";

pub const SELECT_EVENT_KINDS: &str = "SELECT kind FROM events WHERE run_id = ?1 ORDER BY id";

pub const SELECT_STALE_RUNS: &str = "SELECT id FROM runs WHERE status = 'running' ORDER BY id";

pub const INTERRUPT_RUN: &str =
    "UPDATE runs SET status = 'interrupted', updated_ms = ?1 WHERE id = ?2";

pub const INSERT_INTERRUPT_EVENT: &str = concat!(
    "INSERT INTO events(run_id,kind,payload,at_ms) ",
    "VALUES(?1,'transition','interrupted',?2)",
);

pub const INSERT_PROC_EVENT: &str =
    "INSERT INTO proc_events(kind,pid,code,detail,at_ms) VALUES(?1,?2,?3,?4,?5)";

pub const SELECT_RECENT_PROC_EVENTS: &str = concat!(
    "SELECT kind,pid,code,detail,at_ms FROM proc_events ",
    "ORDER BY id DESC LIMIT ?1",
);

pub const SELECT_LATEST_PROC_EVENT: &str = concat!(
    "SELECT kind,pid,code,detail,at_ms FROM proc_events ",
    "WHERE kind = ?1 ORDER BY id DESC LIMIT 1",
);
