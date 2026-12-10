//! Consistent SQLite snapshots and candidate-database validation.
//!
//! `VACUUM INTO` produces a self-contained, WAL-checkpointed copy without ever
//! disturbing the live connection, so backups cannot capture a torn WAL.

use std::path::Path;

use rusqlite::{params, Connection, OpenFlags};

use crate::error::StoreError;
use crate::SCHEMA_VERSION;

use super::SqliteStore;

impl SqliteStore {
    /// Write a consistent, standalone copy of the live database to `dest`.
    pub(crate) fn vacuum_into_impl(&self, dest: &Path) -> Result<(), StoreError> {
        if dest.exists() {
            std::fs::remove_file(dest).map_err(|err| {
                StoreError::Corrupt(format!("cannot replace backup destination: {err}"))
            })?;
        }
        let path = dest.to_string_lossy();
        self.conn
            .execute("VACUUM INTO ?1", params![path.as_ref()])?;
        Ok(())
    }
}

/// Validate a candidate restored database read-only, returning its schema
/// version. An unknown or too-new schema is rejected before any swap happens.
pub fn verify_sqlite_file(path: &Path) -> Result<i64, StoreError> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(path, flags)?;
    let integrity: String = conn.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
    if !integrity.eq_ignore_ascii_case("ok") {
        return Err(StoreError::Corrupt(format!(
            "integrity check failed: {integrity}"
        )));
    }
    let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if !(1..=SCHEMA_VERSION).contains(&version) {
        return Err(StoreError::Corrupt(format!(
            "unsupported schema version: {version}"
        )));
    }
    Ok(version)
}
