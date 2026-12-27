//! SQL statements used by [`super::SqliteStore`], kept in one place.

/// Idempotent V1 migration creating the run table, append-only event log,
/// `proc_events` telemetry table and their indexes.
pub const MIGRATION_V1: &str = r#"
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

/// Idempotent V2 migration: Phase 1 conversation tables plus seed metadata.
pub const MIGRATION_V2: &str = r#"
CREATE TABLE IF NOT EXISTS sessions(
  id TEXT PRIMARY KEY,
  title TEXT NOT NULL,
  provider_id TEXT NOT NULL,
  model_id TEXT NOT NULL,
  thinking_level TEXT NOT NULL CHECK(thinking_level IN ('off','low','medium','high')),
  created_at_ms INTEGER NOT NULL,
  updated_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS sessions_updated ON sessions(updated_at_ms);
CREATE TABLE IF NOT EXISTS messages(
  id TEXT PRIMARY KEY,
  session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
  role TEXT NOT NULL CHECK(role IN ('user','assistant','system')),
  content TEXT NOT NULL DEFAULT '',
  thinking TEXT NOT NULL DEFAULT '',
  status TEXT NOT NULL CHECK(status IN ('streaming','complete','cancelled','error')),
  error_text TEXT,
  input_tokens INTEGER,
  output_tokens INTEGER,
  created_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS messages_session ON messages(session_id, created_at_ms);
CREATE TABLE IF NOT EXISTS provider_configs(
  provider_id TEXT PRIMARY KEY CHECK(provider_id IN ('anthropic','openai','gemini','custom')),
  display_name TEXT NOT NULL,
  base_url TEXT NOT NULL,
  enabled INTEGER NOT NULL DEFAULT 1,
  default_model TEXT NOT NULL,
  custom_models_json TEXT NOT NULL DEFAULT '[]'
);
CREATE TABLE IF NOT EXISTS app_meta(
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
INSERT OR IGNORE INTO
  provider_configs(provider_id,display_name,base_url,enabled,default_model,custom_models_json)
VALUES
  ('anthropic','Anthropic','https://api.anthropic.com',1,'claude-sonnet-5-5','[]'),
  ('openai','OpenAI','https://api.openai.com/v1',1,'gpt-5','[]'),
  ('gemini','Google Gemini','https://generativelanguage.googleapis.com',1,'gemini-2.5-flash','[]'),
  ('custom','Custom (OpenAI-compatible)','',1,'','[]');
"#;

/// Idempotent V3 migration: widen `provider_configs` to the five built-in ids.
///
/// SQLite cannot alter a CHECK constraint, so the table is rebuilt with a
/// staging name and renamed in one transaction. Existing rows (including a
/// user-customized `custom` row) are copied verbatim before the drop.
pub const MIGRATION_V3: &str = r#"
CREATE TABLE provider_configs_v3(
  provider_id TEXT PRIMARY KEY CHECK(provider_id IN (
    'anthropic','openai','gemini','opencode','custom'
  )),
  display_name TEXT NOT NULL,
  base_url TEXT NOT NULL,
  enabled INTEGER NOT NULL DEFAULT 1,
  default_model TEXT NOT NULL,
  custom_models_json TEXT NOT NULL DEFAULT '[]'
);
INSERT INTO provider_configs_v3
  SELECT provider_id,display_name,base_url,enabled,default_model,custom_models_json
  FROM provider_configs;
DROP TABLE provider_configs;
ALTER TABLE provider_configs_v3 RENAME TO provider_configs;
INSERT OR IGNORE INTO
  provider_configs(provider_id,display_name,base_url,enabled,default_model,custom_models_json)
VALUES('opencode','OpenCode Go','https://opencode.ai/zen/go',1,'deepseek-v4.1-flash','[]');
"#;

/// Idempotent V4 migration: projects and the nullable session→project link.
pub const MIGRATION_V4: &str = r#"
CREATE TABLE IF NOT EXISTS projects(
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  root_path TEXT NOT NULL UNIQUE,
  git_remote TEXT NOT NULL DEFAULT '',
  default_branch TEXT NOT NULL DEFAULT '',
  created_at INTEGER NOT NULL,
  last_opened_at INTEGER NOT NULL
);
ALTER TABLE sessions ADD COLUMN project_id TEXT REFERENCES projects(id) ON DELETE SET NULL;
CREATE INDEX IF NOT EXISTS sessions_project ON sessions(project_id, updated_at_ms);
"#;

/// Idempotent V5 migration: CLI session ids for resumable harness chat turns.
pub const MIGRATION_V5: &str = r#"
CREATE TABLE IF NOT EXISTS harness_sessions(
  session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
  harness TEXT NOT NULL,
  cli_session_id TEXT NOT NULL,
  updated_at_ms INTEGER NOT NULL
);
"#;

/// Idempotent V6 migration: non-secret per-harness CLI preferences.
pub const MIGRATION_V6: &str = r#"
CREATE TABLE IF NOT EXISTS harness_prefs(
  harness TEXT PRIMARY KEY,
  permission_mode TEXT NOT NULL DEFAULT '',
  model_override TEXT NOT NULL DEFAULT '',
  updated_at_ms INTEGER NOT NULL
);
"#;

/// Idempotent V7 migration: cached `agy models` discovery per harness.
///
/// `sort_order` preserves the CLI's own listing order so the picker is stable
/// between runs; an unknown future slug is stored exactly like a known one.
pub const MIGRATION_V7: &str = r#"
CREATE TABLE IF NOT EXISTS harness_models(
  harness TEXT NOT NULL,
  slug TEXT NOT NULL,
  display_name TEXT NOT NULL,
  sort_order INTEGER NOT NULL,
  updated_at_ms INTEGER NOT NULL,
  PRIMARY KEY(harness, slug)
);
"#;

/// Idempotent V8 migration: the unified MCP server registry.
///
/// The built-in `mesa-pilot` row is seeded disabled; Mesa enables it
/// automatically when Shizuku connects unless the user disabled it explicitly.
/// Secret env/header values are never columns: only their vault slot names are
/// persisted, so `env_json`/`headers_json` are safe to back up.
pub const MIGRATION_V8: &str = r#"
CREATE TABLE IF NOT EXISTS mcp_servers(
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL UNIQUE,
  transport TEXT NOT NULL CHECK(transport IN ('stdio','http')),
  command TEXT NOT NULL DEFAULT '',
  args_json TEXT NOT NULL DEFAULT '[]',
  url TEXT NOT NULL DEFAULT '',
  env_json TEXT NOT NULL DEFAULT '[]',
  headers_json TEXT NOT NULL DEFAULT '[]',
  enabled INTEGER NOT NULL DEFAULT 1,
  builtin INTEGER NOT NULL DEFAULT 0,
  project_id TEXT REFERENCES projects(id) ON DELETE CASCADE,
  updated_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS mcp_servers_scope ON mcp_servers(project_id, enabled);
INSERT OR IGNORE INTO mcp_servers(
  id,name,transport,command,args_json,url,env_json,headers_json,
  enabled,builtin,project_id,updated_at_ms
) VALUES(
  'builtin-mesa-pilot','mesa-pilot','stdio','/usr/local/bin/mesa-pilot',
  '[]','','[]','[]',0,1,NULL,0
);
"#;

pub const SELECT_MCP_SERVERS: &str = concat!(
    "SELECT id,name,transport,command,args_json,url,env_json,headers_json,",
    "enabled,builtin,project_id FROM mcp_servers ORDER BY builtin DESC, name COLLATE NOCASE, id",
);

pub const SELECT_MCP_SERVER_BUILTIN: &str = "SELECT builtin FROM mcp_servers WHERE id=?1";

pub const UPSERT_MCP_SERVER: &str = concat!(
    "INSERT INTO mcp_servers(id,name,transport,command,args_json,url,env_json,",
    "headers_json,enabled,builtin,project_id,updated_at_ms) ",
    "VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12) ",
    "ON CONFLICT(id) DO UPDATE SET name=excluded.name, transport=excluded.transport, ",
    "command=excluded.command, args_json=excluded.args_json, url=excluded.url, ",
    "env_json=excluded.env_json, headers_json=excluded.headers_json, ",
    "enabled=excluded.enabled, builtin=excluded.builtin, ",
    "project_id=excluded.project_id, updated_at_ms=excluded.updated_at_ms",
);

pub const TOGGLE_MCP_SERVER: &str =
    "UPDATE mcp_servers SET enabled=?2, updated_at_ms=?3 WHERE id=?1";

/// Built-in rows are protected in SQL as well as in the runtime.
pub const DELETE_MCP_SERVER: &str = "DELETE FROM mcp_servers WHERE id=?1 AND builtin=0";

/// Idempotent V9 migration: the installed `SKILL.md` metadata registry.
///
/// The canonical skill folders (including `scripts/` and `references/`) live on
/// disk under the app-private skills directory; SQLite stores only the small
/// non-secret frontmatter needed to render lists and drive dual-harness sync.
pub const MIGRATION_V9: &str = r#"
CREATE TABLE IF NOT EXISTS skills(
  slug TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  description TEXT NOT NULL,
  category TEXT NOT NULL DEFAULT 'General',
  source_url TEXT NOT NULL DEFAULT '',
  enabled INTEGER NOT NULL DEFAULT 1,
  updated_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS skills_enabled ON skills(enabled, slug);
"#;

pub const SELECT_SKILLS: &str = concat!(
    "SELECT slug,name,description,category,source_url,enabled ",
    "FROM skills ORDER BY slug COLLATE NOCASE",
);

pub const SELECT_SKILL: &str = concat!(
    "SELECT slug,name,description,category,source_url,enabled ",
    "FROM skills WHERE slug=?1",
);

pub const UPSERT_SKILL: &str = concat!(
    "INSERT INTO skills(slug,name,description,category,source_url,enabled,updated_at_ms) ",
    "VALUES(?1,?2,?3,?4,?5,?6,?7) ",
    "ON CONFLICT(slug) DO UPDATE SET name=excluded.name, description=excluded.description, ",
    "category=excluded.category, source_url=excluded.source_url, ",
    "enabled=excluded.enabled, updated_at_ms=excluded.updated_at_ms",
);

pub const TOGGLE_SKILL: &str = "UPDATE skills SET enabled=?2, updated_at_ms=?3 WHERE slug=?1";

pub const DELETE_SKILL: &str = "DELETE FROM skills WHERE slug=?1";

pub const SELECT_HARNESS_MODELS: &str = concat!(
    "SELECT slug,display_name FROM harness_models ",
    "WHERE harness=?1 ORDER BY sort_order, slug",
);

pub const DELETE_HARNESS_MODELS: &str = "DELETE FROM harness_models WHERE harness=?1";

pub const INSERT_HARNESS_MODEL: &str = concat!(
    "INSERT INTO harness_models(harness,slug,display_name,sort_order,updated_at_ms) ",
    "VALUES(?1,?2,?3,?4,?5)",
);

pub const INSERT_SESSION: &str = concat!(
    "INSERT INTO sessions(id,title,provider_id,model_id,thinking_level,",
    "created_at_ms,updated_at_ms,project_id) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
);

pub const SELECT_SESSION: &str = concat!(
    "SELECT id,title,provider_id,model_id,thinking_level,created_at_ms,updated_at_ms,project_id ",
    "FROM sessions WHERE id = ?1",
);

pub const SELECT_SESSIONS: &str = concat!(
    "SELECT id,title,provider_id,model_id,thinking_level,created_at_ms,updated_at_ms,project_id ",
    "FROM sessions ORDER BY updated_at_ms DESC, id DESC LIMIT ?1",
);

pub const RENAME_SESSION: &str = "UPDATE sessions SET title=?2, updated_at_ms=?3 WHERE id=?1";

pub const UPDATE_SESSION_MODEL: &str = concat!(
    "UPDATE sessions SET provider_id=?2, model_id=?3, thinking_level=?4, ",
    "updated_at_ms=?5 WHERE id=?1",
);

pub const DELETE_SESSION: &str = "DELETE FROM sessions WHERE id=?1";

pub const UPSERT_META: &str = concat!(
    "INSERT INTO app_meta(key,value) VALUES(?1,?2) ",
    "ON CONFLICT(key) DO UPDATE SET value=excluded.value",
);

pub const SELECT_META: &str = "SELECT value FROM app_meta WHERE key = ?1";

pub const DELETE_META: &str = "DELETE FROM app_meta WHERE key = ?1";

pub const CLEAR_ACTIVE_SESSION: &str =
    "DELETE FROM app_meta WHERE key='active_session_id' AND value=?1";

pub const CLEAR_ACTIVE_PROJECT: &str =
    "DELETE FROM app_meta WHERE key='active_project_id' AND value=?1";

pub const INSERT_MESSAGE: &str = concat!(
    "INSERT INTO messages(id,session_id,role,content,thinking,status,",
    "error_text,input_tokens,output_tokens,created_at_ms,attachment_names,tool_trace) ",
    "VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
);

pub const SELECT_LATEST_MESSAGES: &str = concat!(
    "SELECT id,session_id,role,content,thinking,status,error_text,",
    "input_tokens,output_tokens,created_at_ms,attachment_names,tool_trace,",
    "cached_input_tokens,thinking_tokens,vision_images,usage_cost_micro_usd,usage_billing ",
    "FROM messages ",
    "WHERE session_id=?1 ORDER BY created_at_ms DESC, rowid DESC LIMIT ?2",
);

pub const SELECT_MESSAGES_BEFORE: &str = concat!(
    "SELECT id,session_id,role,content,thinking,status,error_text,",
    "input_tokens,output_tokens,created_at_ms,attachment_names,tool_trace,",
    "cached_input_tokens,thinking_tokens,vision_images,usage_cost_micro_usd,usage_billing ",
    "FROM messages ",
    "WHERE session_id=?1 AND (created_at_ms < ?2 OR (created_at_ms = ?2 AND rowid < ?3)) ",
    "ORDER BY created_at_ms DESC, rowid DESC LIMIT ?4",
);

pub const SELECT_ALL_MESSAGES: &str = concat!(
    "SELECT id,session_id,role,content,thinking,status,error_text,",
    "input_tokens,output_tokens,created_at_ms,attachment_names,tool_trace,",
    "cached_input_tokens,thinking_tokens,vision_images,usage_cost_micro_usd,usage_billing ",
    "FROM messages WHERE session_id=?1 ORDER BY created_at_ms ASC, rowid ASC",
);

pub const SELECT_MESSAGE_ANCHOR: &str =
    "SELECT created_at_ms,rowid FROM messages WHERE id=?1 AND session_id=?2";

pub const UPDATE_MESSAGE_PROGRESS: &str =
    "UPDATE messages SET content=?2, thinking=?3 WHERE id=?1 AND status='streaming'";

pub const FINALIZE_MESSAGE: &str = concat!(
    "UPDATE messages SET content=?2, thinking=?3, status=?4, ",
    "error_text=?5, input_tokens=?6, output_tokens=?7, tool_trace=?8, ",
    "cached_input_tokens=?9, thinking_tokens=?10, vision_images=?11, ",
    "usage_cost_micro_usd=?12, usage_billing=?13 WHERE id=?1",
);

pub const TOUCH_SESSION_UPDATED: &str =
    "UPDATE sessions SET updated_at_ms = MAX(updated_at_ms, ?2) WHERE id = ?1";

pub const TOUCH_SESSION_FOR_MESSAGE: &str = concat!(
    "UPDATE sessions SET updated_at_ms = MAX(updated_at_ms, ?2) ",
    "WHERE id = (SELECT session_id FROM messages WHERE id = ?1)",
);

pub const MARK_STREAMING_INTERRUPTED: &str =
    "UPDATE messages SET status='error', error_text=?1 WHERE status='streaming'";

pub const SELECT_PROVIDER_CONFIGS: &str = concat!(
    "SELECT provider_id,display_name,base_url,enabled,default_model,",
    "custom_models_json FROM provider_configs",
);

pub const SELECT_PROVIDER_CONFIG: &str = concat!(
    "SELECT provider_id,display_name,base_url,enabled,default_model,",
    "custom_models_json FROM provider_configs WHERE provider_id=?1",
);

pub const UPSERT_PROVIDER_CONFIG: &str = concat!(
    "INSERT INTO provider_configs(provider_id,display_name,base_url,enabled,",
    "default_model,custom_models_json) VALUES(?1,?2,?3,?4,?5,?6) ",
    "ON CONFLICT(provider_id) DO UPDATE SET display_name=excluded.display_name, ",
    "base_url=excluded.base_url, enabled=excluded.enabled, ",
    "default_model=excluded.default_model, custom_models_json=excluded.custom_models_json",
);

pub const INSERT_PROJECT: &str = concat!(
    "INSERT INTO projects(id,name,root_path,git_remote,default_branch,created_at,",
    "last_opened_at,auto_commit) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
);

pub const SELECT_PROJECTS: &str = concat!(
    "SELECT id,name,root_path,git_remote,default_branch,created_at,last_opened_at,auto_commit ",
    "FROM projects ORDER BY last_opened_at DESC",
);

pub const SELECT_PROJECT: &str = concat!(
    "SELECT id,name,root_path,git_remote,default_branch,created_at,last_opened_at,auto_commit ",
    "FROM projects WHERE id=?1",
);

pub const DELETE_PROJECT: &str = "DELETE FROM projects WHERE id=?1";

pub const TOUCH_PROJECT: &str = "UPDATE projects SET last_opened_at=?2 WHERE id=?1";

pub const UPDATE_PROJECT_GIT: &str =
    "UPDATE projects SET git_remote=?2, default_branch=?3 WHERE id=?1";

pub const SELECT_HARNESS_SESSION: &str = concat!(
    "SELECT cli_session_id FROM harness_sessions ",
    "WHERE session_id=?1 AND harness=?2",
);

pub const UPSERT_HARNESS_SESSION: &str = concat!(
    "INSERT INTO harness_sessions(session_id,harness,cli_session_id,updated_at_ms) ",
    "VALUES(?1,?2,?3,?4) ",
    "ON CONFLICT(session_id) DO UPDATE SET harness=excluded.harness, ",
    "cli_session_id=excluded.cli_session_id, updated_at_ms=excluded.updated_at_ms",
);

pub const SELECT_HARNESS_PREFS: &str =
    "SELECT harness,permission_mode,model_override FROM harness_prefs ORDER BY harness";

pub const UPSERT_HARNESS_PREF: &str = concat!(
    "INSERT INTO harness_prefs(harness,permission_mode,model_override,updated_at_ms) ",
    "VALUES(?1,?2,?3,?4) ",
    "ON CONFLICT(harness) DO UPDATE SET permission_mode=excluded.permission_mode, ",
    "model_override=excluded.model_override, updated_at_ms=excluded.updated_at_ms",
);

/// Idempotent V10 migration: per-turn Git checkpoints and auto-commit overrides.
pub const MIGRATION_V10: &str = r#"
CREATE TABLE IF NOT EXISTS turn_checkpoints(
  message_id TEXT PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
  session_id TEXT NOT NULL,
  project_id TEXT NOT NULL,
  pre_ref TEXT NOT NULL,
  post_ref TEXT NOT NULL DEFAULT '',
  auto_commit_sha TEXT NOT NULL DEFAULT '',
  files_changed INTEGER NOT NULL DEFAULT 0,
  insertions INTEGER NOT NULL DEFAULT 0,
  deletions INTEGER NOT NULL DEFAULT 0,
  reverted INTEGER NOT NULL DEFAULT 0,
  created_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS checkpoints_session ON turn_checkpoints(session_id, created_at_ms);
"#;

pub const UPSERT_CHECKPOINT: &str = concat!(
    "INSERT INTO turn_checkpoints(message_id,session_id,project_id,pre_ref,post_ref,",
    "auto_commit_sha,files_changed,insertions,deletions,reverted,created_at_ms) ",
    "VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11) ",
    "ON CONFLICT(message_id) DO UPDATE SET post_ref=excluded.post_ref, ",
    "auto_commit_sha=excluded.auto_commit_sha, files_changed=excluded.files_changed, ",
    "insertions=excluded.insertions, deletions=excluded.deletions, ",
    "reverted=excluded.reverted, created_at_ms=excluded.created_at_ms",
);

pub const SELECT_CHECKPOINT: &str = concat!(
    "SELECT message_id,session_id,project_id,pre_ref,post_ref,auto_commit_sha,",
    "files_changed,insertions,deletions,reverted FROM turn_checkpoints WHERE message_id=?1",
);

pub const SELECT_SESSION_CHECKPOINTS: &str = concat!(
    "SELECT message_id,session_id,project_id,pre_ref,post_ref,auto_commit_sha,",
    "files_changed,insertions,deletions,reverted FROM turn_checkpoints ",
    "WHERE session_id=?1 ORDER BY created_at_ms ASC",
);

pub const MARK_CHECKPOINT_REVERTED: &str =
    "UPDATE turn_checkpoints SET reverted=1 WHERE message_id=?1";

pub const SET_PROJECT_AUTO_COMMIT: &str = "UPDATE projects SET auto_commit=?2 WHERE id=?1";

pub const MIGRATION_V11: &str = concat!(
    "CREATE TABLE IF NOT EXISTS sectioned_runs (",
    "id TEXT PRIMARY KEY, session_id TEXT NOT NULL, prompt TEXT NOT NULL, ",
    "status TEXT NOT NULL DEFAULT 'running', merged_output TEXT NOT NULL DEFAULT '', ",
    "created_at_ms INTEGER NOT NULL); ",
    "CREATE INDEX IF NOT EXISTS sectioned_runs_session ",
    "ON sectioned_runs(session_id, created_at_ms); ",
    "CREATE TABLE IF NOT EXISTS sections (",
    "id TEXT PRIMARY KEY, run_id TEXT NOT NULL REFERENCES sectioned_runs(id) ON DELETE CASCADE, ",
    "session_id TEXT NOT NULL, title TEXT NOT NULL, prompt TEXT NOT NULL DEFAULT '', ",
    "status TEXT NOT NULL DEFAULT 'pending', output TEXT NOT NULL DEFAULT '', ",
    "error TEXT NOT NULL DEFAULT '', provider_id TEXT NOT NULL DEFAULT '', ",
    "model_id TEXT NOT NULL DEFAULT '', created_at_ms INTEGER NOT NULL); ",
    "CREATE INDEX IF NOT EXISTS sections_run ON sections(run_id, created_at_ms); ",
);

pub const UPSERT_SECTIONED_RUN: &str = concat!(
    "INSERT INTO sectioned_runs(id,session_id,prompt,status,merged_output,created_at_ms) ",
    "VALUES(?1,?2,?3,?4,?5,?6) ON CONFLICT(id) DO UPDATE SET status=excluded.status, ",
    "merged_output=excluded.merged_output",
);

pub const UPSERT_SECTION: &str = concat!(
    "INSERT INTO sections(id,run_id,session_id,title,status,output,error,",
    "provider_id,model_id,created_at_ms) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10) ",
    "ON CONFLICT(id) DO UPDATE SET status=excluded.status, output=excluded.output, ",
    "error=excluded.error, title=excluded.title, provider_id=excluded.provider_id, ",
    "model_id=excluded.model_id",
);

pub const SELECT_SECTIONED_RUNS: &str = concat!(
    "SELECT id,session_id,prompt,status,merged_output,created_at_ms ",
    "FROM sectioned_runs WHERE session_id=?1 ORDER BY created_at_ms DESC LIMIT 20",
);

pub const SELECT_RUN_SECTIONS: &str = concat!(
    "SELECT id,run_id,session_id,title,status,output,error,provider_id,model_id ",
    "FROM sections WHERE run_id=?1 ORDER BY created_at_ms ASC, rowid ASC",
);

/// Sections of a mid-flight run can never finish after a daemon restart:
/// fail its pending/running sections before failing the run row itself.
pub const FAIL_INTERRUPTED_RUN_SECTIONS: &str = concat!(
    "UPDATE sections SET status=?1, error=?2 ",
    "WHERE status IN ('pending', 'running') AND run_id IN (",
    "SELECT id FROM sectioned_runs WHERE status IN ",
    "('running', 'awaiting_approval', 'merging'))",
);

pub const FAIL_INTERRUPTED_SECTIONED_RUNS: &str = concat!(
    "UPDATE sectioned_runs SET status=?1 ",
    "WHERE status IN ('running', 'awaiting_approval', 'merging')"
);

/// Idempotent V12 migration: the `xhigh` thinking tier, user-turn attachment
/// names and the singleton sectioned-settings row.
///
/// SQLite cannot alter a CHECK constraint, so `sessions` is rebuilt with
/// staging-table copy (foreign keys are disabled by the migrator around this
/// step so the drop cannot cascade into `messages`). The `messages` column is
/// added by the migrator only when missing, so a replayed file cannot fail.
pub const MIGRATION_V12: &str = r#"
DROP TABLE IF EXISTS sessions_v12;
CREATE TABLE sessions_v12(
  id TEXT PRIMARY KEY,
  title TEXT NOT NULL,
  provider_id TEXT NOT NULL,
  model_id TEXT NOT NULL,
  thinking_level TEXT NOT NULL CHECK(
    thinking_level IN ('off','low','medium','high','xhigh')
  ),
  created_at_ms INTEGER NOT NULL,
  updated_at_ms INTEGER NOT NULL,
  project_id TEXT REFERENCES projects(id) ON DELETE SET NULL
);
INSERT INTO sessions_v12(id,title,provider_id,model_id,thinking_level,
  created_at_ms,updated_at_ms,project_id)
  SELECT id,title,provider_id,model_id,thinking_level,created_at_ms,updated_at_ms,
  project_id FROM sessions;
DROP TABLE sessions;
ALTER TABLE sessions_v12 RENAME TO sessions;
CREATE INDEX IF NOT EXISTS sessions_updated ON sessions(updated_at_ms);
CREATE INDEX IF NOT EXISTS sessions_project ON sessions(project_id, updated_at_ms);
CREATE TABLE IF NOT EXISTS sectioned_settings(
  id INTEGER PRIMARY KEY CHECK(id = 1),
  enabled INTEGER NOT NULL DEFAULT 0,
  concurrency INTEGER NOT NULL DEFAULT 3 CHECK(concurrency BETWEEN 1 AND 6),
  auto_run INTEGER NOT NULL DEFAULT 1,
  role_routing INTEGER NOT NULL DEFAULT 0,
  planner_model TEXT NOT NULL DEFAULT '',
  executor_model TEXT NOT NULL DEFAULT '',
  reviewer_model TEXT NOT NULL DEFAULT '',
  fallback_model TEXT NOT NULL DEFAULT '',
  updated_at_ms INTEGER NOT NULL DEFAULT 0
);
INSERT OR IGNORE INTO sectioned_settings(id) VALUES(1);
"#;

/// Idempotent V13 migration: Orchestrator Mode pipeline controls on the
/// singleton `sectioned_settings` row.
///
/// The columns themselves are added by the migrator only when missing (and
/// backfilled from the legacy `concurrency`/`*_model` columns on a freshly
/// migrated row), so replaying a V12 file can never fail on a duplicate
/// column — the same pattern as V10's `auto_commit` and V12's
/// `attachment_names`.
pub const MIGRATION_V13: &str =
    "-- Orchestrator settings columns are added idempotently by the migrator.\n";

/// Idempotent V14 migration: Table Mode runs and their seats.
pub const MIGRATION_V14: &str = concat!(
    "CREATE TABLE IF NOT EXISTS table_runs (",
    "id TEXT PRIMARY KEY, session_id TEXT NOT NULL, prompt TEXT NOT NULL, ",
    "chair_provider_id TEXT NOT NULL DEFAULT '', chair_model_id TEXT NOT NULL DEFAULT '', ",
    "read_only_ctx INTEGER NOT NULL DEFAULT 1, cross_critique INTEGER NOT NULL DEFAULT 0, ",
    "status TEXT NOT NULL DEFAULT 'running', synthesis TEXT NOT NULL DEFAULT '', ",
    "created_at_ms INTEGER NOT NULL); ",
    "CREATE INDEX IF NOT EXISTS table_runs_session ",
    "ON table_runs(session_id, created_at_ms); ",
    "CREATE TABLE IF NOT EXISTS table_seats (",
    "id TEXT PRIMARY KEY, run_id TEXT NOT NULL ",
    "REFERENCES table_runs(id) ON DELETE CASCADE, session_id TEXT NOT NULL, ",
    "seat_index INTEGER NOT NULL, label TEXT NOT NULL DEFAULT '', ",
    "provider_id TEXT NOT NULL, model_id TEXT NOT NULL DEFAULT '', ",
    "round INTEGER NOT NULL DEFAULT 1, content TEXT NOT NULL DEFAULT '', ",
    "error TEXT NOT NULL DEFAULT '', status TEXT NOT NULL DEFAULT 'pending', ",
    "created_at_ms INTEGER NOT NULL, UNIQUE(run_id, seat_index)); ",
    "CREATE INDEX IF NOT EXISTS table_seats_run ON table_seats(run_id, seat_index); ",
);

/// Idempotent V15 migration: the persisted API tool-call trace on `messages`.
///
/// The column (`tool_trace TEXT NOT NULL DEFAULT ''`, compact JSON list of
/// iterations) is added by the migrator only when missing, so replaying a
/// V14 file can never fail on a duplicate column — the same pattern as
/// V12's `attachment_names` and V13's settings columns.
pub const MIGRATION_V15: &str =
    "-- messages.tool_trace column is added idempotently by the migrator.\n";

/// Idempotent V16 migration: per-turn usage telemetry.
///
/// The five `messages` columns (`cached_input_tokens`, `thinking_tokens`,
/// `vision_images`, `usage_cost_micro_usd`, `usage_billing`) are added by
/// the migrator only when missing; the `usage_events` append-only ledger
/// and its `created_at_ms` index are created here.
pub const MIGRATION_V16: &str = r#"
CREATE TABLE IF NOT EXISTS usage_events(
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  message_id TEXT NOT NULL,
  session_id TEXT NOT NULL,
  provider_id TEXT NOT NULL DEFAULT '',
  model_id TEXT NOT NULL DEFAULT '',
  harness TEXT NOT NULL DEFAULT '',
  input_tokens INTEGER NOT NULL DEFAULT 0,
  cached_input_tokens INTEGER NOT NULL DEFAULT 0,
  output_tokens INTEGER NOT NULL DEFAULT 0,
  thinking_tokens INTEGER NOT NULL DEFAULT 0,
  vision_images INTEGER NOT NULL DEFAULT 0,
  cost_micro_usd INTEGER NOT NULL DEFAULT 0,
  billing TEXT NOT NULL DEFAULT 'metered' CHECK(billing IN (
    'metered','free','local','subscription'
  )),
  created_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS usage_events_created ON usage_events(created_at_ms);
"#;

pub const INSERT_USAGE_EVENT: &str = concat!(
    "INSERT INTO usage_events(message_id,session_id,provider_id,model_id,harness,",
    "input_tokens,cached_input_tokens,output_tokens,thinking_tokens,vision_images,",
    "cost_micro_usd,billing,created_at_ms) ",
    "VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
);

pub const SELECT_USAGE_EVENTS: &str = concat!(
    "SELECT message_id,session_id,provider_id,model_id,harness,",
    "input_tokens,cached_input_tokens,output_tokens,thinking_tokens,vision_images,",
    "cost_micro_usd,billing,created_at_ms FROM usage_events ORDER BY created_at_ms ASC, id ASC",
);

pub const SELECT_MESSAGE_USAGE: &str = concat!(
    "SELECT session_id,input_tokens,cached_input_tokens,output_tokens,",
    "thinking_tokens,vision_images,usage_cost_micro_usd,usage_billing ",
    "FROM messages WHERE id=?1"
);

/// Idempotent V17 migration: FTS5 full-text index over `messages.content`
/// (session/message ids stored unindexed) kept current by insert, update
/// and delete triggers, plus a full backfill rebuild so replaying the
/// migration over an indexed file can never duplicate rows. The migrator
/// probes FTS5 support first and falls back to `LIKE` search (recording
/// `fts_available=false` in `app_meta`) when the module is unavailable.
pub const MIGRATION_V17: &str = r#"
CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
  content,
  session_id UNINDEXED,
  message_id UNINDEXED,
  tokenize='unicode61'
);
DROP TRIGGER IF EXISTS messages_fts_ai;
DROP TRIGGER IF EXISTS messages_fts_au;
DROP TRIGGER IF EXISTS messages_fts_ad;
CREATE TRIGGER messages_fts_ai AFTER INSERT ON messages BEGIN
  INSERT INTO messages_fts(rowid,content,session_id,message_id)
  VALUES(NEW.rowid,NEW.content,NEW.session_id,NEW.id);
END;
CREATE TRIGGER messages_fts_au AFTER UPDATE OF content ON messages BEGIN
  UPDATE messages_fts SET content=NEW.content WHERE rowid=OLD.rowid;
END;
CREATE TRIGGER messages_fts_ad AFTER DELETE ON messages BEGIN
  DELETE FROM messages_fts WHERE rowid=OLD.rowid;
END;
DELETE FROM messages_fts;
INSERT INTO messages_fts(rowid,content,session_id,message_id)
  SELECT rowid,content,session_id,id FROM messages;
"#;

pub const SELECT_FTS_HITS: &str = concat!(
    "SELECT f.session_id,f.message_id,s.title,",
    "snippet(messages_fts,0,'[',']','…',12) ",
    "FROM messages_fts f JOIN sessions s ON s.id=f.session_id ",
    "WHERE messages_fts MATCH ?1 ORDER BY f.rowid DESC LIMIT ?2",
);

pub const SELECT_MESSAGE_FOR_FORK: &str =
    "SELECT session_id,created_at_ms,rowid FROM messages WHERE id=?1";

pub const SELECT_FORK_MESSAGES: &str = concat!(
    "SELECT id,session_id,role,content,thinking,status,error_text,",
    "input_tokens,output_tokens,created_at_ms,attachment_names,tool_trace,",
    "cached_input_tokens,thinking_tokens,vision_images,usage_cost_micro_usd,usage_billing ",
    "FROM messages WHERE session_id=?1 ",
    "AND (created_at_ms < ?2 OR (created_at_ms = ?2 AND rowid <= ?3)) ",
    "ORDER BY created_at_ms ASC, rowid ASC"
);

pub const INSERT_FORK_MESSAGE: &str = concat!(
    "INSERT INTO messages(id,session_id,role,content,thinking,status,error_text,",
    "input_tokens,output_tokens,created_at_ms,attachment_names,tool_trace,",
    "cached_input_tokens,thinking_tokens,vision_images,usage_cost_micro_usd,usage_billing) ",
    "VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)",
);

pub const SELECT_FORK_CHECKPOINTS: &str = concat!(
    "SELECT message_id,session_id,project_id,pre_ref,post_ref,auto_commit_sha,",
    "files_changed,insertions,deletions,reverted,created_at_ms FROM turn_checkpoints ",
    "WHERE message_id=?1"
);

pub const UPSERT_TABLE_RUN: &str = concat!(
    "INSERT INTO table_runs(id,session_id,prompt,chair_provider_id,chair_model_id,",
    "read_only_ctx,cross_critique,status,synthesis,created_at_ms) ",
    "VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10) ",
    "ON CONFLICT(id) DO UPDATE SET status=excluded.status, synthesis=excluded.synthesis",
);

pub const UPSERT_TABLE_SEAT: &str = concat!(
    "INSERT INTO table_seats(id,run_id,session_id,seat_index,label,provider_id,",
    "model_id,round,content,error,status,created_at_ms) ",
    "VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12) ",
    "ON CONFLICT(id) DO UPDATE SET round=excluded.round, content=excluded.content, ",
    "error=excluded.error, status=excluded.status",
);

pub const SELECT_TABLE_RUNS: &str = concat!(
    "SELECT id,session_id,prompt,chair_provider_id,chair_model_id,read_only_ctx,",
    "cross_critique,status,synthesis,created_at_ms ",
    "FROM table_runs WHERE session_id=?1 ORDER BY created_at_ms DESC LIMIT 20",
);

pub const SELECT_RUN_SEATS: &str = concat!(
    "SELECT id,run_id,session_id,seat_index,label,provider_id,model_id,round,",
    "content,error,status FROM table_seats WHERE run_id=?1 ",
    "ORDER BY seat_index ASC",
);

/// Seats of a mid-flight table run can never finish after a daemon
/// restart: fail its pending/running seats before the run row itself.
pub const FAIL_INTERRUPTED_RUN_SEATS: &str = concat!(
    "UPDATE table_seats SET status=?1, error=?2 ",
    "WHERE status IN ('pending', 'running') AND run_id IN (",
    "SELECT id FROM table_runs WHERE status IN ",
    "('running', 'cross_critique', 'synthesizing'))",
);

pub const FAIL_INTERRUPTED_TABLE_RUNS: &str = concat!(
    "UPDATE table_runs SET status=?1 ",
    "WHERE status IN ('running', 'cross_critique', 'synthesizing')"
);

pub const SELECT_SECTIONED_SETTINGS: &str = concat!(
    "SELECT enabled,concurrency,auto_run,role_routing,planner_model,",
    "executor_model,reviewer_model,fallback_model,pipeline,auto_fix,",
    "max_fix_cycles,read_only,parallel_concurrency,role_planner,role_executor,",
    "role_reviewer,role_fixer,role_quota_fallback,research_mode,approval_mode ",
    "FROM sectioned_settings WHERE id=1",
);

pub const UPSERT_SECTIONED_SETTINGS: &str = concat!(
    "INSERT INTO sectioned_settings(id,enabled,concurrency,auto_run,role_routing,",
    "planner_model,executor_model,reviewer_model,fallback_model,pipeline,auto_fix,",
    "max_fix_cycles,read_only,parallel_concurrency,role_planner,role_executor,",
    "role_reviewer,role_fixer,role_quota_fallback,research_mode,approval_mode,updated_at_ms) ",
    "VALUES(1,?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21) ",
    "ON CONFLICT(id) DO UPDATE SET ",
    "enabled=excluded.enabled, concurrency=excluded.concurrency, ",
    "auto_run=excluded.auto_run, role_routing=excluded.role_routing, ",
    "planner_model=excluded.planner_model, executor_model=excluded.executor_model, ",
    "reviewer_model=excluded.reviewer_model, fallback_model=excluded.fallback_model, ",
    "pipeline=excluded.pipeline, auto_fix=excluded.auto_fix, ",
    "max_fix_cycles=excluded.max_fix_cycles, read_only=excluded.read_only, ",
    "parallel_concurrency=excluded.parallel_concurrency, ",
    "role_planner=excluded.role_planner, role_executor=excluded.role_executor, ",
    "role_reviewer=excluded.role_reviewer, role_fixer=excluded.role_fixer, ",
    "role_quota_fallback=excluded.role_quota_fallback, ",
    "research_mode=excluded.research_mode, approval_mode=excluded.approval_mode, ",
    "updated_at_ms=excluded.updated_at_ms",
);

/// Schema V18: Phase 5 Draft UI state and revision history (non-secret only).
pub const MIGRATION_V18: &str = "
CREATE TABLE IF NOT EXISTS ui_drafts (
    project_id TEXT PRIMARY KEY,
    framework TEXT NOT NULL DEFAULT 'unsupported',
    status TEXT NOT NULL DEFAULT 'idle',
    active_engine TEXT NOT NULL DEFAULT 'live',
    current_rev INTEGER NOT NULL DEFAULT 0,
    last_build_ok INTEGER NOT NULL DEFAULT 0,
    last_build_ms INTEGER NOT NULL DEFAULT 0,
    last_error TEXT NOT NULL DEFAULT '',
    updated_at_ms INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS ui_draft_revisions (
    project_id TEXT NOT NULL,
    rev INTEGER NOT NULL,
    summary TEXT NOT NULL DEFAULT '',
    session_id TEXT NOT NULL DEFAULT '',
    message_id TEXT NOT NULL DEFAULT '',
    files_changed INTEGER NOT NULL DEFAULT 0,
    insertions INTEGER NOT NULL DEFAULT 0,
    deletions INTEGER NOT NULL DEFAULT 0,
    screenshot_path TEXT NOT NULL DEFAULT '',
    created_at_ms INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (project_id, rev)
);
CREATE INDEX IF NOT EXISTS idx_ui_draft_revisions_project
    ON ui_draft_revisions(project_id, rev DESC);
";

/// Idempotent V19 migration: session/project cascades for the run tables.
///
/// `sectioned_runs`, `table_runs` and `ui_drafts` were created with a plain
/// `session_id`/`project_id` column and no `ON DELETE CASCADE`, so deleting
/// a session or project orphaned their rows forever. SQLite cannot alter a
/// foreign key, so each table is rebuilt inside the migration transaction
/// (the migrator disables FK enforcement around this step, exactly like
/// V12) with a staging-table copy that preserves every non-orphaned row and
/// prunes pre-existing orphaned rows (plus orphaned `sections`/`table_seats`)
/// so `pragma_foreign_key_check` passes after the rebuild.
pub const MIGRATION_V19: &str = r#"
CREATE TABLE sectioned_runs_v19 (
  id TEXT PRIMARY KEY,
  session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
  prompt TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'running',
  merged_output TEXT NOT NULL DEFAULT '',
  created_at_ms INTEGER NOT NULL
);
INSERT INTO sectioned_runs_v19
  SELECT id,session_id,prompt,status,merged_output,created_at_ms
  FROM sectioned_runs
  WHERE session_id IN (SELECT id FROM sessions);
DROP TABLE sectioned_runs;
ALTER TABLE sectioned_runs_v19 RENAME TO sectioned_runs;
CREATE INDEX IF NOT EXISTS sectioned_runs_session
  ON sectioned_runs(session_id, created_at_ms);
DELETE FROM sections WHERE run_id NOT IN (SELECT id FROM sectioned_runs);
CREATE TABLE table_runs_v19 (
  id TEXT PRIMARY KEY,
  session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
  prompt TEXT NOT NULL,
  chair_provider_id TEXT NOT NULL DEFAULT '',
  chair_model_id TEXT NOT NULL DEFAULT '',
  read_only_ctx INTEGER NOT NULL DEFAULT 1,
  cross_critique INTEGER NOT NULL DEFAULT 0,
  status TEXT NOT NULL DEFAULT 'running',
  synthesis TEXT NOT NULL DEFAULT '',
  created_at_ms INTEGER NOT NULL
);
INSERT INTO table_runs_v19
  SELECT id,session_id,prompt,chair_provider_id,chair_model_id,read_only_ctx,
         cross_critique,status,synthesis,created_at_ms
  FROM table_runs
  WHERE session_id IN (SELECT id FROM sessions);
DROP TABLE table_runs;
ALTER TABLE table_runs_v19 RENAME TO table_runs;
CREATE INDEX IF NOT EXISTS table_runs_session
  ON table_runs(session_id, created_at_ms);
DELETE FROM table_seats WHERE run_id NOT IN (SELECT id FROM table_runs);
CREATE TABLE ui_drafts_v19 (
  project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  framework TEXT NOT NULL DEFAULT 'unsupported',
  status TEXT NOT NULL DEFAULT 'idle',
  active_engine TEXT NOT NULL DEFAULT 'live',
  current_rev INTEGER NOT NULL DEFAULT 0,
  last_build_ok INTEGER NOT NULL DEFAULT 0,
  last_build_ms INTEGER NOT NULL DEFAULT 0,
  last_error TEXT NOT NULL DEFAULT '',
  updated_at_ms INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (project_id)
);
INSERT INTO ui_drafts_v19
  SELECT project_id,framework,status,active_engine,current_rev,last_build_ok,
         last_build_ms,last_error,updated_at_ms
  FROM ui_drafts
  WHERE project_id IN (SELECT id FROM projects);
DROP TABLE ui_drafts;
ALTER TABLE ui_drafts_v19 RENAME TO ui_drafts;
"#;

/// Atomic V20 migration: `ui_draft_revisions` gains `ON DELETE CASCADE`.
///
/// V19 cascaded `ui_drafts` from `projects` but left `ui_draft_revisions`
/// as a plain table, so deleting a project orphaned its revision history
/// forever. The table is rebuilt inside the migration transaction (the
/// migrator disables FK enforcement around the step, re-enables it after
/// commit and runs `foreign_key_check`): create the new table, copy every
/// row whose draft still exists, drop the old one, rename and recreate the
/// index. Revisions already orphaned by the V19 bug have no parent to
/// cascade from and are the only rows not carried over.
pub const MIGRATION_V20: &str = r#"
CREATE TABLE ui_draft_revisions_v20 (
  project_id TEXT NOT NULL REFERENCES ui_drafts(project_id) ON DELETE CASCADE,
  rev INTEGER NOT NULL,
  summary TEXT NOT NULL DEFAULT '',
  session_id TEXT NOT NULL DEFAULT '',
  message_id TEXT NOT NULL DEFAULT '',
  files_changed INTEGER NOT NULL DEFAULT 0,
  insertions INTEGER NOT NULL DEFAULT 0,
  deletions INTEGER NOT NULL DEFAULT 0,
  screenshot_path TEXT NOT NULL DEFAULT '',
  created_at_ms INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (project_id, rev)
);
INSERT INTO ui_draft_revisions_v20
  SELECT project_id,rev,summary,session_id,message_id,files_changed,insertions,
         deletions,screenshot_path,created_at_ms
  FROM ui_draft_revisions
  WHERE project_id IN (SELECT project_id FROM ui_drafts);
DROP TABLE ui_draft_revisions;
ALTER TABLE ui_draft_revisions_v20 RENAME TO ui_draft_revisions;
DROP INDEX IF EXISTS idx_ui_draft_revisions_project;
CREATE INDEX idx_ui_draft_revisions_project
  ON ui_draft_revisions(project_id, rev DESC);
"#;

/// V21 migration: user-saved procedural Assistant workflows for fast replay.
pub const MIGRATION_V21: &str = r#"
CREATE TABLE IF NOT EXISTS assistant_workflows (
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  trigger_text TEXT NOT NULL,
  steps_json TEXT NOT NULL,
  use_count INTEGER NOT NULL DEFAULT 0,
  created_at_ms INTEGER NOT NULL DEFAULT 0,
  updated_at_ms INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_assistant_workflows_updated
  ON assistant_workflows(updated_at_ms DESC);
"#;

/// V22 migration: self-learning DeltaReplay action memory edges (non-secret only).
pub const MIGRATION_V22: &str = r#"
CREATE TABLE IF NOT EXISTS assistant_action_edges (
  id TEXT PRIMARY KEY,
  package TEXT NOT NULL,
  screen_sig TEXT NOT NULL,
  goal_template TEXT NOT NULL,
  action_template TEXT NOT NULL,
  target_sig TEXT NOT NULL DEFAULT '',
  param_slots_json TEXT NOT NULL DEFAULT '[]',
  success_count INTEGER NOT NULL DEFAULT 1,
  last_used_ms INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_assistant_action_edges_lookup
  ON assistant_action_edges(package, screen_sig, success_count DESC);
"#;

/// Idempotent V23 migration: the files that were sent with a message, as JSON.
pub const MIGRATION_V23: &str = r#"
CREATE TABLE IF NOT EXISTS message_files(
  message_id TEXT PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
  files TEXT NOT NULL
);
"#;

pub const UPSERT_MESSAGE_FILES: &str = concat!(
    "INSERT INTO message_files(message_id,files) VALUES(?1,?2) ",
    "ON CONFLICT(message_id) DO UPDATE SET files=excluded.files",
);

/// The copy of a message in a fork has the same files.
pub const COPY_MESSAGE_FILES: &str = concat!(
    "INSERT INTO message_files(message_id,files) ",
    "SELECT ?1, files FROM message_files WHERE message_id=?2",
);

/// The newest messages first.
pub const SELECT_MESSAGE_FILES: &str = concat!(
    "SELECT f.message_id, f.files FROM message_files f ",
    "JOIN messages m ON m.id = f.message_id ",
    "WHERE m.session_id = ?1 ORDER BY m.created_at_ms DESC, m.rowid DESC LIMIT ?2",
);

/// Idempotent V24 migration: Draft UI draws from the code now and keeps nothing here.
pub const MIGRATION_V24: &str = r#"
DROP TABLE IF EXISTS ui_draft_revisions;
DROP TABLE IF EXISTS ui_drafts;
"#;

/// Idempotent V25 migration: the runs of the first stress tests, which were never chats.
pub const MIGRATION_V25: &str = r#"
DROP TABLE IF EXISTS events;
DROP TABLE IF EXISTS runs;
"#;

/// Idempotent V26 migration: seed the built-in `mesa-kling` MCP server row.
///
/// Uses the same loopback guest bridge binary with the `kling` subcommand and
/// stays disabled until the user signs in and turns it on in the MCP menu.
pub const MIGRATION_V26: &str = r#"
INSERT OR IGNORE INTO mcp_servers(
  id,name,transport,command,args_json,url,env_json,headers_json,
  enabled,builtin,project_id,updated_at_ms
) VALUES(
  'builtin-mesa-kling','mesa-kling','stdio','/usr/local/bin/mesa-pilot',
  '["kling"]','','[]','[]',0,1,NULL,0
);
"#;

/// Idempotent V27 migration: seed built-in Reddit, X and YouTube research MCP rows.
///
/// Each uses an isolated WebView profile managed from the MCP menu and stays
/// disabled until toggled on by the user.
pub const MIGRATION_V27: &str = r#"
INSERT OR IGNORE INTO mcp_servers(
  id,name,transport,command,args_json,url,env_json,headers_json,
  enabled,builtin,project_id,updated_at_ms
) VALUES(
  'builtin-mesa-reddit','mesa-reddit','stdio','/usr/local/bin/mesa-pilot',
  '["reddit"]','','[]','[]',0,1,NULL,0
);
INSERT OR IGNORE INTO mcp_servers(
  id,name,transport,command,args_json,url,env_json,headers_json,
  enabled,builtin,project_id,updated_at_ms
) VALUES(
  'builtin-mesa-x','mesa-x','stdio','/usr/local/bin/mesa-pilot',
  '["x"]','','[]','[]',0,1,NULL,0
);
INSERT OR IGNORE INTO mcp_servers(
  id,name,transport,command,args_json,url,env_json,headers_json,
  enabled,builtin,project_id,updated_at_ms
) VALUES(
  'builtin-mesa-youtube','mesa-youtube','stdio','/usr/local/bin/mesa-pilot',
  '["youtube"]','','[]','[]',0,1,NULL,0
);
"#;

/// Idempotent V28 migration: seed the built-in Orchestrator V3 (`mesa-agents`) MCP row.
///
/// The `research_mode` and `approval_mode` columns on `sectioned_settings` are
/// added idempotently in `migrate.rs` so migration replays never hit duplicate
/// columns.
pub const MIGRATION_V28: &str = r#"
INSERT OR IGNORE INTO mcp_servers(
  id,name,transport,command,args_json,url,env_json,headers_json,
  enabled,builtin,project_id,updated_at_ms
) VALUES(
  'builtin-mesa-agents','mesa-agents','stdio','/usr/local/bin/mesa-pilot',
  '["agents"]','','[]','[]',1,1,NULL,0
);
"#;
