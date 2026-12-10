//! Versioned schema migrations for the synchronous SQLite store.
//!
//! V1 is byte-for-byte the original Spike schema, so an existing `runs`,
//! `events` or `proc_events` table is never rewritten. V2 adds the Phase 1
//! conversation tables, V7 caches CLI model discovery, V8 seeds the unified
//! MCP server registry, V9 adds the `SKILL.md` skills metadata table, V10
//! adds per-turn Git checkpoints, V11 adds parallel sectioned runs and V12
//! adds the `xhigh` thinking tier plus persisted sectioned settings.

use rusqlite::{Connection, OptionalExtension, Transaction};

use crate::error::StoreError;

use super::schema::{
    MIGRATION_V1, MIGRATION_V10, MIGRATION_V11, MIGRATION_V12, MIGRATION_V2, MIGRATION_V3,
    MIGRATION_V4, MIGRATION_V5, MIGRATION_V6, MIGRATION_V7, MIGRATION_V8, MIGRATION_V9,
};
use super::SqliteStore;

/// Current on-disk schema version.
pub const SCHEMA_VERSION: i64 = 12;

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
        (12_i64, MIGRATION_V12),
    ] {
        if user_version(conn)? < version {
            // V12 rebuilds `sessions`, which `messages` references: disabling
            // FK enforcement (outside the transaction) stops the drop from
            // cascade-deleting history, and the check verifies the result.
            if version == 12 {
                conn.pragma_update(None, "foreign_keys", "OFF")?;
            }
            let tx = conn.unchecked_transaction()?;
            tx.execute_batch(sql)?;
            if version == 10 {
                add_auto_commit_column(&tx)?;
            }
            if version == 12 {
                add_attachment_names_column(&tx)?;
            }
            tx.pragma_update(None, "user_version", version)?;
            tx.commit()?;
            if version == 12 {
                conn.pragma_update(None, "foreign_keys", "ON")?;
                verify_foreign_keys(conn)?;
            }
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

/// Add V12's `messages.attachment_names` column only when it is missing.
///
/// A minimal database without a `messages` table (for example a bare
/// pre-V2 fixture) has nothing to add the column to, so it is left alone.
fn add_attachment_names_column(tx: &Transaction<'_>) -> Result<(), StoreError> {
    let table_present: Option<i64> = tx
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name='messages'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if table_present.is_none() {
        return Ok(());
    }
    let present: Option<i64> = tx
        .query_row(
            "SELECT 1 FROM pragma_table_info('messages') WHERE name='attachment_names'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if present.is_none() {
        tx.execute(
            "ALTER TABLE messages ADD COLUMN attachment_names TEXT NOT NULL DEFAULT ''",
            [],
        )?;
    }
    Ok(())
}

/// Fail the migration when the V12 rebuild left any FK violation behind.
fn verify_foreign_keys(conn: &Connection) -> Result<(), StoreError> {
    let violations: i64 =
        conn.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
            row.get(0)
        })?;
    if violations != 0 {
        return Err(StoreError::Corrupt(format!(
            "foreign_key_check reported {violations} violations after V12"
        )));
    }
    Ok(())
}

impl SqliteStore {
    /// Persisted `PRAGMA user_version` of the underlying database.
    pub fn schema_version(&self) -> Result<i64, StoreError> {
        user_version(&self.conn)
    }
}
