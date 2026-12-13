//! Versioned schema migrations for the synchronous SQLite store.
//!
//! V1 is byte-for-byte the original Spike schema, so an existing `runs`,
//! `events` or `proc_events` table is never rewritten. V2 adds the Phase 1
//! conversation tables, V7 caches CLI model discovery, V8 seeds the unified
//! MCP server registry, V9 adds the `SKILL.md` skills metadata table, V10
//! adds per-turn Git checkpoints, V11 adds parallel sectioned runs, V12
//! adds the `xhigh` thinking tier plus persisted sectioned settings, V13
//! adds the Orchestrator Mode pipeline controls to those settings, V14
//! adds Table Mode runs and seats, V15 adds the persisted tool trace, V16
//! adds per-turn usage telemetry and V17 adds the FTS5 message index
//! (with a recorded `LIKE`-search fallback when FTS5 is unavailable).

use rusqlite::{params, Connection, OptionalExtension, Transaction};

use crate::error::StoreError;

use super::schema::{
    MIGRATION_V1, MIGRATION_V10, MIGRATION_V11, MIGRATION_V12, MIGRATION_V13, MIGRATION_V14,
    MIGRATION_V15, MIGRATION_V16, MIGRATION_V17, MIGRATION_V18, MIGRATION_V2, MIGRATION_V3,
    MIGRATION_V4, MIGRATION_V5, MIGRATION_V6, MIGRATION_V7, MIGRATION_V8, MIGRATION_V9,
    UPSERT_META,
};
use super::SqliteStore;

/// Current on-disk schema version.
pub const SCHEMA_VERSION: i64 = 18;

/// `app_meta` key recording whether the V17 FTS5 index was created.
const FTS_AVAILABLE_KEY: &str = "fts_available";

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
        (13_i64, MIGRATION_V13),
        (14_i64, MIGRATION_V14),
        (15_i64, MIGRATION_V15),
        (16_i64, MIGRATION_V16),
        (17_i64, MIGRATION_V17),
        (18_i64, MIGRATION_V18),
    ] {
        if user_version(conn)? < version {
            // V12 rebuilds `sessions`, which `messages` references: disabling
            // FK enforcement (outside the transaction) stops the drop from
            // cascade-deleting history, and the check verifies the result.
            if version == 12 {
                conn.pragma_update(None, "foreign_keys", "OFF")?;
            }
            // V17 needs FTS5 from the bundled SQLite; probe once so a build
            // without the module records the fallback instead of failing
            // every open on the CREATE VIRTUAL TABLE.
            let fts_ready = version != 17 || fts5_available(conn);
            // V17's triggers and backfill read `messages`; a minimal
            // database without the table has nothing to index.
            let mut messages_present = true;
            if version == 17 {
                messages_present = conn
                    .query_row(
                        "SELECT 1 FROM sqlite_master WHERE type='table' AND name='messages'",
                        [],
                        |row| row.get::<_, i64>(0),
                    )
                    .optional()?
                    .is_some();
            }
            let tx = conn.unchecked_transaction()?;
            if fts_ready && messages_present {
                tx.execute_batch(sql)?;
            }
            if version == 10 {
                add_auto_commit_column(&tx)?;
            }
            if version == 12 {
                add_attachment_names_column(&tx)?;
            }
            if version == 13 {
                add_orchestrator_settings_columns(&tx)?;
            }
            if version == 15 {
                add_tool_trace_column(&tx)?;
            }
            if version == 16 {
                add_usage_columns(&tx)?;
            }
            if version == 17 {
                record_fts_availability(&tx, fts_ready && messages_present)?;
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

/// Whether this SQLite build can create an FTS5 virtual table (probed on a
/// throwaway temp table so the real schema is never touched by the check).
fn fts5_available(conn: &Connection) -> bool {
    let created = conn
        .execute("CREATE VIRTUAL TABLE temp.mesa_fts_probe USING fts5(x)", [])
        .is_ok();
    if created {
        let _ = conn.execute("DROP TABLE IF EXISTS temp.mesa_fts_probe", []);
    }
    created
}

/// Record the V17 outcome in `app_meta` (`fts_available` = `1`/`0`) when the
/// meta table exists, so search can fall back to `LIKE` without re-probing.
fn record_fts_availability(tx: &Transaction<'_>, available: bool) -> Result<(), StoreError> {
    let meta_present: Option<i64> = tx
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name='app_meta'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if meta_present.is_some() {
        tx.execute(
            UPSERT_META,
            params![FTS_AVAILABLE_KEY, if available { "1" } else { "0" }],
        )?;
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

/// Add V15's `messages.tool_trace` column only when it is missing.
///
/// A minimal database without a `messages` table (for example a bare
/// pre-V2 fixture) has nothing to add the column to, so it is left alone.
fn add_tool_trace_column(tx: &Transaction<'_>) -> Result<(), StoreError> {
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
            "SELECT 1 FROM pragma_table_info('messages') WHERE name='tool_trace'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if present.is_none() {
        tx.execute(
            "ALTER TABLE messages ADD COLUMN tool_trace TEXT NOT NULL DEFAULT ''",
            [],
        )?;
    }
    Ok(())
}

/// Add V16's `messages` usage columns, each only when actually missing, so
/// replaying a newer file (for example after a test rewinds `user_version`)
/// cannot fail on a duplicate column. A minimal database without a
/// `messages` table has nothing to add the columns to.
fn add_usage_columns(tx: &Transaction<'_>) -> Result<(), StoreError> {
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
    let columns: [(&str, &str); 5] = [
        (
            "cached_input_tokens",
            "ALTER TABLE messages ADD COLUMN cached_input_tokens INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "thinking_tokens",
            "ALTER TABLE messages ADD COLUMN thinking_tokens INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "vision_images",
            "ALTER TABLE messages ADD COLUMN vision_images INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "usage_cost_micro_usd",
            "ALTER TABLE messages ADD COLUMN usage_cost_micro_usd INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "usage_billing",
            "ALTER TABLE messages ADD COLUMN usage_billing TEXT NOT NULL DEFAULT ''",
        ),
    ];
    let mut statement = tx.prepare("SELECT name FROM pragma_table_info('messages')")?;
    let names = statement.query_map([], |row| row.get::<_, String>(0))?;
    let mut present: Vec<String> = Vec::new();
    for name in names {
        present.push(name?);
    }
    drop(statement);
    for (name, ddl) in columns {
        if !present.iter().any(|column| column == name) {
            tx.execute(ddl, [])?;
        }
    }
    Ok(())
}

/// Column names currently present on `sectioned_settings` (literal table
/// name, like the V10/V12 helpers above).
fn sectioned_settings_columns(tx: &Transaction<'_>) -> Result<Vec<String>, StoreError> {
    let mut statement = tx.prepare("SELECT name FROM pragma_table_info('sectioned_settings')")?;
    let names = statement.query_map([], |row| row.get::<_, String>(0))?;
    let mut columns = Vec::new();
    for name in names {
        columns.push(name?);
    }
    Ok(columns)
}

/// Add V13's Orchestrator Mode columns to `sectioned_settings`, each only
/// when actually missing, so a replay against a newer file (for example
/// after a test rewinds `user_version` to 12) cannot fail on a duplicate
/// column. A minimal database without the table has nothing to add to.
///
/// Freshly added columns are backfilled from the legacy V12 columns
/// (`concurrency` and the `*_model` strings) in the same transaction, so a
/// migrated row keeps the user's previous wave size and role routing.
fn add_orchestrator_settings_columns(tx: &Transaction<'_>) -> Result<(), StoreError> {
    let table_present: Option<i64> = tx
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name='sectioned_settings'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if table_present.is_none() {
        return Ok(());
    }
    let columns: [(&str, &str); 10] = [
        (
            "pipeline",
            "ALTER TABLE sectioned_settings ADD COLUMN pipeline \
             TEXT NOT NULL DEFAULT 'sectioned'",
        ),
        (
            "auto_fix",
            "ALTER TABLE sectioned_settings ADD COLUMN auto_fix INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "max_fix_cycles",
            "ALTER TABLE sectioned_settings ADD COLUMN max_fix_cycles \
             INTEGER NOT NULL DEFAULT 2",
        ),
        (
            "read_only",
            "ALTER TABLE sectioned_settings ADD COLUMN read_only INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "parallel_concurrency",
            "ALTER TABLE sectioned_settings ADD COLUMN parallel_concurrency \
             INTEGER NOT NULL DEFAULT 3",
        ),
        (
            "role_planner",
            "ALTER TABLE sectioned_settings ADD COLUMN role_planner TEXT",
        ),
        (
            "role_executor",
            "ALTER TABLE sectioned_settings ADD COLUMN role_executor TEXT",
        ),
        (
            "role_reviewer",
            "ALTER TABLE sectioned_settings ADD COLUMN role_reviewer TEXT",
        ),
        (
            "role_fixer",
            "ALTER TABLE sectioned_settings ADD COLUMN role_fixer TEXT",
        ),
        (
            "role_quota_fallback",
            "ALTER TABLE sectioned_settings ADD COLUMN role_quota_fallback TEXT",
        ),
    ];
    let present = sectioned_settings_columns(tx)?;
    let mut added_any = false;
    for (name, ddl) in columns {
        if !present.iter().any(|column| column == name) {
            tx.execute(ddl, [])?;
            added_any = true;
        }
    }
    if added_any {
        backfill_orchestrator_settings(tx, &present)?;
    }
    Ok(())
}

/// Seed the freshly added V13 columns from their legacy V12 counterparts.
fn backfill_orchestrator_settings(
    tx: &Transaction<'_>,
    present: &[String],
) -> Result<(), StoreError> {
    let has = |name: &str| present.iter().any(|column| column == name);
    if has("concurrency") {
        tx.execute(
            "UPDATE sectioned_settings SET parallel_concurrency = concurrency WHERE id = 1",
            [],
        )?;
    }
    if has("planner_model") {
        tx.execute(
            "UPDATE sectioned_settings SET \
             role_planner = NULLIF(planner_model, ''), \
             role_executor = NULLIF(executor_model, ''), \
             role_reviewer = NULLIF(reviewer_model, ''), \
             role_quota_fallback = NULLIF(fallback_model, '') WHERE id = 1",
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Simulate a genuine V14 file (no V16 columns/ledger, no V17 index),
    /// then prove the V15→V17 replay lands intact with search working.
    #[test]
    fn v14_file_replays_through_v17() {
        let conn = Connection::open_in_memory().expect("conn");
        conn.pragma_update(None, "foreign_keys", "ON").expect("fk");
        migrate(&conn).expect("migrate to v17");
        assert_eq!(user_version(&conn).expect("version"), SCHEMA_VERSION);
        conn.execute_batch(
            "INSERT INTO sessions(id,title,provider_id,model_id,thinking_level,\
             created_at_ms,updated_at_ms) VALUES('s1','T','anthropic','m','off',1,1); \
             INSERT INTO messages(id,session_id,role,content,thinking,status,created_at_ms) \
             VALUES('m1','s1','user','hello parser world','',  'complete',2);",
        )
        .expect("seed");
        conn.execute_batch(
            "DROP TRIGGER IF EXISTS messages_fts_ai; \
             DROP TRIGGER IF EXISTS messages_fts_au; \
             DROP TRIGGER IF EXISTS messages_fts_ad; \
             DROP TABLE IF EXISTS messages_fts; \
             DROP TABLE IF EXISTS usage_events; \
             ALTER TABLE messages DROP COLUMN cached_input_tokens; \
             ALTER TABLE messages DROP COLUMN thinking_tokens; \
             ALTER TABLE messages DROP COLUMN vision_images; \
             ALTER TABLE messages DROP COLUMN usage_cost_micro_usd; \
             ALTER TABLE messages DROP COLUMN usage_billing;",
        )
        .expect("downgrade to v14 shape");
        conn.pragma_update(None, "user_version", 14)
            .expect("rewind");
        migrate(&conn).expect("replay v15-v18");
        assert_eq!(user_version(&conn).expect("version"), SCHEMA_VERSION);
        let hits: i64 = conn
            .query_row(
                "SELECT count(*) FROM messages_fts WHERE messages_fts MATCH '\"parser\"*'",
                [],
                |row| row.get(0),
            )
            .expect("fts survives replay");
        assert_eq!(hits, 1);
        let cached: i64 = conn
            .query_row(
                "SELECT cached_input_tokens FROM messages WHERE id='m1'",
                [],
                |row| row.get(0),
            )
            .expect("v16 column backfilled");
        assert_eq!(cached, 0);
        // A second replay over the finished file stays a no-op.
        conn.pragma_update(None, "user_version", 14)
            .expect("rewind again");
        migrate(&conn).expect("idempotent replay");
        assert_eq!(user_version(&conn).expect("version"), SCHEMA_VERSION);
    }
}
