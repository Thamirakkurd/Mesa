//! Dedicated SQLite writer thread.
//!
//! All store mutations happen on one `std::thread` so `mesa-core` stays
//! synchronous and no Tokio worker ever blocks on SQLite.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use mesa_core::{ConversationStore, ProcEvent, RunId, SqliteStore, Store, StoreError, Transition};
use mesa_proto::StateSnapshot;
use tokio::sync::oneshot;

use crate::config::FLUSH_INTERVAL;
use crate::conv_writer::{handle_conv, ConvCmd};

/// Commands accepted by the writer thread.
pub enum WriterCmd {
    Delta {
        run_id: RunId,
        text: String,
    },
    Commit(Transition),
    Flush,
    Snapshot(oneshot::Sender<Result<StateSnapshot, StoreError>>),
    /// Persist one PPK observation immediately, without touching run deltas.
    ProcEvent(ProcEvent),
    /// Mutate or load Phase 1 conversation state on this same thread.
    Conv(ConvCmd),
    /// Write a WAL-safe copy of the live database for backup export.
    VacuumTo {
        dest: PathBuf,
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    /// Replace the live database with a validated staging copy, keeping a
    /// safety snapshot of the current data if the swap fails.
    ReplaceDatabase {
        staging_db: PathBuf,
        safety_backup: PathBuf,
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    Shutdown,
}

/// Spawn the named writer thread with an unbounded inbound channel.
pub fn spawn_writer(
    store: SqliteStore,
    db_path: PathBuf,
) -> io::Result<(Sender<WriterCmd>, JoinHandle<()>)> {
    let (tx, rx) = mpsc::channel();
    let handle = thread::Builder::new()
        .name("mesa-sqlite-writer".to_owned())
        .spawn(move || writer_loop(store, db_path, rx))?;
    Ok((tx, handle))
}

fn writer_loop(mut store: SqliteStore, db_path: PathBuf, rx: Receiver<WriterCmd>) {
    let mut next_flush = Instant::now() + FLUSH_INTERVAL;
    loop {
        // Idle (nothing buffered): block on the channel with no timeout so
        // the thread never wakes up just to find an empty delta buffer.
        // The timed wait below exists only while deltas are pending.
        if !store.has_pending_deltas() {
            next_flush = Instant::now() + FLUSH_INTERVAL;
            match rx.recv() {
                Ok(WriterCmd::Shutdown) => break,
                Ok(cmd) => handle_command(&mut store, &db_path, cmd),
                Err(_) => break,
            }
            continue;
        }
        let wait = next_flush.saturating_duration_since(Instant::now());
        match rx.recv_timeout(wait) {
            Ok(WriterCmd::Shutdown) => break,
            Ok(cmd) => handle_command(&mut store, &db_path, cmd),
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
        if Instant::now() >= next_flush {
            flush_store(&mut store);
            next_flush = Instant::now() + FLUSH_INTERVAL;
        }
    }
    flush_store(&mut store);
}

fn handle_command(store: &mut SqliteStore, db_path: &Path, cmd: WriterCmd) {
    match cmd {
        WriterCmd::Delta { run_id, text } => store.push_delta(run_id, &text),
        WriterCmd::Commit(t) => {
            if let Err(err) = store.commit_transition(&t) {
                log::error!("writer commit failed: {err}");
            }
        }
        WriterCmd::Flush => flush_store(store),
        WriterCmd::Snapshot(reply) => {
            let snapshot = store.load_snapshot();
            if reply.send(snapshot).is_err() {
                log::debug!("snapshot receiver was dropped");
            }
        }
        WriterCmd::ProcEvent(ev) => {
            if let Err(err) = store.record_proc_event(&ev) {
                log::error!("writer proc event failed: {err}");
            }
        }
        WriterCmd::Conv(cmd) => handle_conv(store, cmd),
        WriterCmd::VacuumTo { dest, reply } => {
            let result = vacuum_to(store, &dest);
            if reply.send(result).is_err() {
                log::debug!("vacuum receiver was dropped");
            }
        }
        WriterCmd::ReplaceDatabase {
            staging_db,
            safety_backup,
            reply,
        } => {
            let result = replace_database(store, db_path, &staging_db, &safety_backup);
            if reply.send(result).is_err() {
                log::debug!("replace receiver was dropped");
            }
        }
        WriterCmd::Shutdown => {}
    }
}

/// Write a self-contained snapshot, creating the destination's parent folder.
fn vacuum_to(store: &mut SqliteStore, dest: &Path) -> Result<(), StoreError> {
    flush_store(store);
    if let Some(parent) = dest.parent() {
        io_error(std::fs::create_dir_all(parent))?;
    }
    store.vacuum_into(dest)
}

/// Swap in a validated database while keeping a pre-restore safety copy.
fn replace_database(
    store: &mut SqliteStore,
    db_path: &Path,
    staging_db: &Path,
    safety_backup: &Path,
) -> Result<(), StoreError> {
    if let Some(parent) = safety_backup.parent() {
        io_error(std::fs::create_dir_all(parent))?;
    }
    flush_store(store);

    // Take the live connection offline before touching its files. Until
    // `db_path` is reopened, the writer holds only an in-memory placeholder;
    // it is never left connected to the safety snapshot.
    let live = std::mem::replace(store, SqliteStore::open_in_memory()?);
    let backup_result = live.vacuum_into(safety_backup);
    drop(live);
    if let Err(err) = backup_result {
        reopen_database(store, db_path)?;
        return Err(err);
    }

    match replace_offline(db_path, staging_db) {
        Ok(reopened) => {
            *store = reopened;
            Ok(())
        }
        Err((err, needs_rollback)) => {
            let rollback = if needs_rollback {
                Some(rollback_database(db_path, safety_backup))
            } else {
                None
            };
            reopen_database(store, db_path)?;
            match rollback {
                Some(Err(rollback_err)) => Err(StoreError::Corrupt(format!(
                    "{err}; rollback failed: {rollback_err}"
                ))),
                _ => Err(err),
            }
        }
    }
}

/// Perform the file swap while no connection holds `db_path` open. The flag on
/// failure says whether `db_path` was replaced and must be rolled back.
fn replace_offline(
    db_path: &Path,
    staging_db: &Path,
) -> Result<SqliteStore, (StoreError, bool)> {
    remove_sidecars(db_path).map_err(|err| (err, false))?;
    io_error(std::fs::rename(staging_db, db_path)).map_err(|err| (err, false))?;
    SqliteStore::open(db_path).map_err(|err| (err, true))
}

/// Restore the safety snapshot over a replaced `db_path`.
fn rollback_database(db_path: &Path, safety_backup: &Path) -> Result<(), StoreError> {
    remove_sidecars(db_path)?;
    io_error(std::fs::copy(safety_backup, db_path))?;
    Ok(())
}

/// Point the writer back at the live database on every exit path.
fn reopen_database(store: &mut SqliteStore, db_path: &Path) -> Result<(), StoreError> {
    *store = SqliteStore::open(db_path)?;
    Ok(())
}

/// Remove the `-wal` and `-shm` files belonging to a database path.
fn remove_sidecars(db_path: &Path) -> Result<(), StoreError> {
    for suffix in ["-wal", "-shm"] {
        let path = PathBuf::from(format!("{}{}", db_path.display(), suffix));
        if path.exists() {
            io_error(std::fs::remove_file(path))?;
        }
    }
    Ok(())
}

fn io_error<T>(result: io::Result<T>) -> Result<T, StoreError> {
    result.map_err(|err| StoreError::Corrupt(format!("filesystem failure: {err}")))
}

fn flush_store<S: Store>(store: &mut S) {
    if let Err(err) = store.flush_deltas() {
        log::error!("writer flush failed: {err}");
    }
}

#[cfg(test)]
mod tests {
    use mesa_core::{ConversationStore, SessionSummary, ThinkingLevel};

    use super::*;

    fn test_session(id: &str, title: &str) -> SessionSummary {
        SessionSummary {
            id: id.to_owned(),
            title: title.to_owned(),
            provider_id: String::new(),
            model_id: String::new(),
            thinking_level: ThinkingLevel::Off,
            created_at_ms: 1,
            updated_at_ms: 1,
            project_id: None,
        }
    }

    #[test]
    fn failed_replace_reopens_the_live_database() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("mesa.db");
        let mut store = SqliteStore::open(&db_path).expect("live store");
        let missing_staging = dir.path().join("missing-staging.db");
        let safety = dir.path().join("backups/pre-restore.db");
        assert!(replace_database(&mut store, &db_path, &missing_staging, &safety).is_err());
        let session = test_session("after-failure", "After failure");
        store.create_session(&session).expect("write after failure");
        let reader = SqliteStore::open(&db_path).expect("reader");
        let rows = reader.list_sessions(usize::MAX).expect("list sessions");
        assert!(rows.iter().any(|row| row.id == session.id));
    }

    #[test]
    fn successful_replace_retains_restored_rows_across_reopen() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("mesa.db");
        let staging_path = dir.path().join("staging.db");
        let safety = dir.path().join("backups/pre-restore.db");

        let mut store = SqliteStore::open(&db_path).expect("live store");
        store
            .create_session(&test_session("live-only", "Live only"))
            .expect("seed live");

        {
            let mut staging = SqliteStore::open(&staging_path).expect("staging store");
            staging
                .create_session(&test_session("restored-1", "Restored 1"))
                .expect("seed staging 1");
            staging
                .create_session(&test_session("restored-2", "Restored 2"))
                .expect("seed staging 2");
        }

        replace_database(&mut store, &db_path, &staging_path, &safety).expect("replace database");
        store
            .create_session(&test_session("after-restore", "After restore"))
            .expect("write after restore");
        drop(store);

        let reader = SqliteStore::open(&db_path).expect("reopen restored");
        let rows = reader.list_sessions(usize::MAX).expect("list sessions");
        let ids: Vec<&str> = rows.iter().map(|row| row.id.as_str()).collect();
        assert!(ids.contains(&"restored-1"), "{ids:?}");
        assert!(ids.contains(&"restored-2"), "{ids:?}");
        assert!(ids.contains(&"after-restore"), "{ids:?}");
        assert!(!ids.contains(&"live-only"), "{ids:?}");
    }
}
