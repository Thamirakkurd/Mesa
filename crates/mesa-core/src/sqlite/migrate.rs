//! Versioned schema migrations for the synchronous SQLite store.
//!
//! V1 is byte-for-byte the original schema. V2 adds the Phase 1
//! conversation tables, V7 caches CLI model discovery, V8 seeds the unified
//! MCP server registry, V9 adds the `SKILL.md` skills metadata table, V10
//! adds per-turn Git checkpoints, V11 adds parallel sectioned runs, V12
//! adds the `xhigh` thinking tier plus persisted sectioned settings, V13
//! adds the Orchestrator Mode pipeline controls to those settings, V14
//! adds Table Mode runs and seats, V15 adds the persisted tool trace, V16
//! adds per-turn usage telemetry, V17 adds the FTS5 message index
//! (with a recorded `LIKE`-search fallback when FTS5 is unavailable) and
//! V19 adds `ON DELETE CASCADE` to the sectioned/table run tables and the
//! Draft UI state table, and V20 rebuilds `ui_draft_revisions` with a
//! cascading foreign key to `ui_drafts`. V23 keeps the files that were sent
//! with a message, V24 removes the two tables of the old Draft UI, and V25 the
//! two of the first stress tests.

use rusqlite::{params, Connection, OptionalExtension, Transaction};

use crate::error::StoreError;

use super::schema::{
    MIGRATION_V1, MIGRATION_V10, MIGRATION_V11, MIGRATION_V12, MIGRATION_V13, MIGRATION_V14,
    MIGRATION_V15, MIGRATION_V16, MIGRATION_V17, MIGRATION_V18, MIGRATION_V19, MIGRATION_V2,
    MIGRATION_V20, MIGRATION_V21, MIGRATION_V22, MIGRATION_V23, MIGRATION_V24, MIGRATION_V25,
    MIGRATION_V26, MIGRATION_V27, MIGRATION_V28, MIGRATION_V3, MIGRATION_V4, MIGRATION_V5,
    MIGRATION_V6, MIGRATION_V7, MIGRATION_V8, MIGRATION_V9, UPSERT_META,
};
use super::SqliteStore;

/// Current on-disk schema version.
pub const SCHEMA_VERSION: i64 = 28;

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
        (19_i64, MIGRATION_V19),
        (20_i64, MIGRATION_V20),
        (21_i64, MIGRATION_V21),
        (22_i64, MIGRATION_V22),
        (23_i64, MIGRATION_V23),
        (24_i64, MIGRATION_V24),
        (25_i64, MIGRATION_V25),
        (26_i64, MIGRATION_V26),
        (27_i64, MIGRATION_V27),
        (28_i64, MIGRATION_V28),
    ] {
        if user_version(conn)? < version {
            // V12 rebuilds `sessions`, which `messages` references: disabling
            // FK enforcement (outside the transaction) stops the drop from
            // cascade-deleting history, and the check verifies the result.
            // V19 rebuilds the run tables the same way, so rows are preserved
            // by the staging-table copy rather than cascade-deleted. V20
            // rebuilds `ui_draft_revisions` and follows the same rule.
            if version == 12 || version == 19 || version == 20 {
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
            if version == 28 {
                add_orchestrator_v3_columns(&tx)?;
            }
            tx.pragma_update(None, "user_version", version)?;
            tx.commit()?;
            if version == 12 || version == 19 || version == 20 {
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

/// Add V28's `research_mode` and `approval_mode` columns to `sectioned_settings`
/// when missing so migration replays stay idempotent.
fn add_orchestrator_v3_columns(tx: &Transaction<'_>) -> Result<(), StoreError> {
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
    let present = sectioned_settings_columns(tx)?;
    let columns: [(&str, &str); 2] = [
        (
            "research_mode",
            "ALTER TABLE sectioned_settings ADD COLUMN research_mode \
             INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "approval_mode",
            "ALTER TABLE sectioned_settings ADD COLUMN approval_mode \
             TEXT NOT NULL DEFAULT 'per_model'",
        ),
    ];
    for (name, ddl) in columns {
        if !present.iter().any(|column| column == name) {
            tx.execute(ddl, [])?;
        }
    }
    Ok(())
}

/// Fail the migration when a table rebuild left any FK violation behind.
fn verify_foreign_keys(conn: &Connection) -> Result<(), StoreError> {
    let violations: i64 =
        conn.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
            row.get(0)
        })?;
    if violations != 0 {
        return Err(StoreError::Corrupt(format!(
            "foreign_key_check reported {violations} violations after rebuild"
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

    /// V19 rebuilds the run tables with `ON DELETE CASCADE` while
    /// preserving every row, and deleting a session/project then removes
    /// its sectioned/table runs instead of orphaning them.
    #[test]
    fn v19_cascades_run_tables_and_preserves_rows() {
        let conn = Connection::open_in_memory().expect("conn");
        conn.pragma_update(None, "foreign_keys", "ON").expect("fk");
        migrate(&conn).expect("migrate to latest");
        assert_eq!(user_version(&conn).expect("version"), SCHEMA_VERSION);
        conn.execute_batch(
            "INSERT INTO sessions(id,title,provider_id,model_id,thinking_level,\
             created_at_ms,updated_at_ms) VALUES('s1','T','anthropic','m','off',1,1); \
             INSERT INTO projects(id,name,root_path,created_at,last_opened_at) \
             VALUES('p1','Proj','/tmp',1,1); \
             INSERT INTO sectioned_runs(id,session_id,prompt,status,merged_output,created_at_ms) \
             VALUES('r1','s1','go','complete','out',2); \
             INSERT INTO sections(id,run_id,session_id,title,status,output,created_at_ms) \
             VALUES('sec1','r1','s1','S','complete','done',3); \
             INSERT INTO table_runs(id,session_id,prompt,chair_provider_id,chair_model_id,\
             read_only_ctx,cross_critique,status,synthesis,created_at_ms) \
             VALUES('t1','s1','ask','','',1,0,'complete','synth',2); \
             INSERT INTO table_seats(id,run_id,session_id,seat_index,provider_id,model_id,round,content,created_at_ms) \
             VALUES('seat1','t1','s1',1,'anthropic','m',1,'answer',3);",
        )
        .expect("seed");

        // Rewind to V18 (which lacks the cascade) and replay: every row
        // must survive the staging-table rebuild byte-for-byte. Dropping
        // the parent tables first cascades into their seats when FKs are
        // on, so rebuild the pre-V19 shapes with enforcement off (the
        // same staging dance the migrator itself performs for V19).
        conn.pragma_update(None, "foreign_keys", "OFF")
            .expect("fk off for rewind");
        conn.execute_batch(
            "CREATE TABLE ui_drafts (project_id TEXT PRIMARY KEY, \
             framework TEXT NOT NULL DEFAULT 'unsupported', \
             status TEXT NOT NULL DEFAULT 'idle', \
             active_engine TEXT NOT NULL DEFAULT 'live', \
             current_rev INTEGER NOT NULL DEFAULT 0, \
             last_build_ok INTEGER NOT NULL DEFAULT 0, \
             last_build_ms INTEGER NOT NULL DEFAULT 0, \
             last_error TEXT NOT NULL DEFAULT '', \
             updated_at_ms INTEGER NOT NULL DEFAULT 0); \
             CREATE TABLE ui_draft_revisions (project_id TEXT NOT NULL, rev INTEGER NOT NULL, \
             summary TEXT, session_id TEXT, message_id TEXT, files_changed INTEGER, \
             insertions INTEGER, deletions INTEGER, screenshot_path TEXT, created_at_ms INTEGER); \
             DROP TABLE sectioned_runs; \
             CREATE TABLE sectioned_runs (id TEXT PRIMARY KEY, \
             session_id TEXT NOT NULL, prompt TEXT NOT NULL, \
             status TEXT NOT NULL DEFAULT 'running', \
             merged_output TEXT NOT NULL DEFAULT '', created_at_ms INTEGER NOT NULL); \
             INSERT INTO sectioned_runs VALUES('r1','s1','go','complete','out',2); \
             DROP TABLE table_runs; \
             CREATE TABLE table_runs (id TEXT PRIMARY KEY, \
             session_id TEXT NOT NULL, prompt TEXT NOT NULL, \
             chair_provider_id TEXT NOT NULL DEFAULT '', \
             chair_model_id TEXT NOT NULL DEFAULT '', \
             read_only_ctx INTEGER NOT NULL DEFAULT 1, \
             cross_critique INTEGER NOT NULL DEFAULT 0, \
             status TEXT NOT NULL DEFAULT 'running', \
             synthesis TEXT NOT NULL DEFAULT '', created_at_ms INTEGER NOT NULL); \
             INSERT INTO table_runs VALUES('t1','s1','ask','','',1,0,'complete','synth',2);",
        )
        .expect("rewind to pre-V19 shapes");
        conn.pragma_update(None, "foreign_keys", "ON")
            .expect("fk on for replay");
        conn.pragma_update(None, "user_version", 18)
            .expect("rewind");
        migrate(&conn).expect("replay v19");
        assert_eq!(user_version(&conn).expect("version"), SCHEMA_VERSION);
        let kept: i64 = conn
            .query_row(
                "SELECT (SELECT count(*) FROM sectioned_runs) \
                 + (SELECT count(*) FROM table_runs) \
                 + (SELECT count(*) FROM sections) \
                 + (SELECT count(*) FROM table_seats)",
                [],
                |row| row.get(0),
            )
            .expect("rows preserved");
        assert_eq!(kept, 4);

        // Delete the session: runs cascade, and their seats cascade with
        // them.
        conn.execute("DELETE FROM sessions WHERE id='s1'", [])
            .expect("delete session");
        let left: i64 = conn
            .query_row(
                "SELECT (SELECT count(*) FROM sectioned_runs) \
                 + (SELECT count(*) FROM table_runs) \
                 + (SELECT count(*) FROM sections) \
                 + (SELECT count(*) FROM table_seats)",
                [],
                |row| row.get(0),
            )
            .expect("session children gone");
        assert_eq!(left, 0);
        // V24 has removed the tables of the old Draft UI.
        let old: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE name LIKE 'ui_draft%'",
                [],
                |row| row.get(0),
            )
            .expect("schema read");
        assert_eq!(old, 0);
    }
}
