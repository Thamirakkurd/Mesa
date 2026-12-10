//! Versioned schema migrations for the synchronous SQLite store.
//!
//! V1 is byte-for-byte the original Spike schema, so an existing `runs`,
//! `events` or `proc_events` table is never rewritten. V2 adds the Phase 1
//! conversation tables, V7 caches CLI model discovery, V8 seeds the unified
//! MCP server registry, V9 adds the `SKILL.md` skills metadata table and V10
//! adds per-turn Git checkpoints and V11 adds parallel sectioned runs.

use rusqlite::{Connection, OptionalExtension, Transaction};

use crate::error::StoreError;

use super::schema::{
    MIGRATION_V1, MIGRATION_V10, MIGRATION_V11, MIGRATION_V2, MIGRATION_V3, MIGRATION_V4,
    MIGRATION_V5, MIGRATION_V6, MIGRATION_V7, MIGRATION_V8, MIGRATION_V9,
};
use super::SqliteStore;

/// Current on-disk schema version.
pub const SCHEMA_VERSION: i64 = 11;

/// Read the persisted `user_version`, treating a missing value as `0`.
fn user_version(conn: &Connection) -> Result<i64, StoreError> {
    let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    Ok(version)
}

/// Bring `conn` up to [`SCHEMA_VERSION`], replaying each missing step in order.
///
/// Every step from V2 onward runs in its own transaction and stamps its own
/// `user_version`, so an interrupted upgrade resumes at the next step instead
/// of replaying an earlier one.
pub(super) fn migrate(conn: &Connection) -> Result<(), StoreError> {
    if user_version(conn)? < 1 {
        conn.execute_batch(MIGRATION_V1)?;
        conn.pragma_update(None, "user_version", 1)?;
    }
    for (version, sql) in [
        (2_i64, MIGRATION_V2),
        (3_i64, MIGRATION_V3),
        (4_i64, MIGRATION_V4),
        (5_i64, MIGRATION_V5),
        (6_i64, MIGRATION_V6),
        (7_i64, MIGRATION_V7),
        (8_i64, MIGRATION_V8),
        (9_i64, MIGRATION_V9),
        (10_i64, MIGRATION_V10),
        (11_i64, MIGRATION_V11),
    ] {
        if user_version(conn)? < version {
            let tx = conn.unchecked_transaction()?;
            tx.execute_batch(sql)?;
            if version == 10 {
                add_auto_commit_column(&tx)?;
            }
            tx.pragma_update(None, "user_version", version)?;
            tx.commit()?;
        }
    }
    Ok(())
}

/// Add V10's `projects.auto_commit` column only when it is actually missing.
///
/// A replay against a newer file (for example after a test rewinds
/// `user_version`) must not fail on an already-present column.
fn add_auto_commit_column(tx: &Transaction<'_>) -> Result<(), StoreError> {
    let present: Option<i64> = tx
        .query_row(
            "SELECT 1 FROM pragma_table_info('projects') WHERE name='auto_commit'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if present.is_none() {
        tx.execute("ALTER TABLE projects ADD COLUMN auto_commit INTEGER", [])?;
    }
    Ok(())
}

impl SqliteStore {
    /// Persisted `PRAGMA user_version` of the underlying database.
    pub fn schema_version(&self) -> Result<i64, StoreError> {
        user_version(&self.conn)
    }
}
