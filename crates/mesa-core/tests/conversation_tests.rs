//! Behaviour tests for the Phase 1 conversation store.

use std::collections::HashSet;

use mesa_core::{
    new_id, AppearanceMode, ChatMessage, ConversationStore, HarnessModelEntry, McpEnvEntry,
    McpServerConfig, McpTransport, MessageFinal, MessageRole, MessageStatus, ProjectSummary,
    ProviderConfig, SectionedSettings, SessionSummary, SkillRow, SqliteStore, TableRunStatus,
    TableRunSummary, TableSeatRef, TableSeatStatus, TableSeatSummary, ThinkingLevel,
    INTERRUPTED_TEXT, SCHEMA_VERSION,
};
use mesa_proto::PROVIDER_IDS;

fn session(id: &str, at_ms: u64) -> SessionSummary {
    SessionSummary {
        id: id.to_owned(),
        title: format!("Chat {id}"),
        provider_id: "anthropic".to_owned(),
        model_id: "claude-sonnet-5-5".to_owned(),
        thinking_level: ThinkingLevel::Low,
        created_at_ms: at_ms,
        updated_at_ms: at_ms,
        project_id: None,
    }
}

fn message(id: &str, session_id: &str, role: MessageRole, at_ms: u64) -> ChatMessage {
    ChatMessage {
        id: id.to_owned(),
        session_id: session_id.to_owned(),
        role,
        content: format!("text {id}"),
        thinking: String::new(),
        status: MessageStatus::Complete,
        error_text: None,
        input_tokens: Some(10),
        output_tokens: Some(20),
        created_at_ms: at_ms,
        attachment_names: Vec::new(),
        tool_trace: Vec::new(),
        thinking_steps: Vec::new(),
        tool_places: Vec::new(),
        cached_input_tokens: 0,
        thinking_tokens: 0,
        vision_images: 0,
        usage_cost_micro_usd: 0,
        usage_billing: String::new(),
    }
}

const LEGACY_SCHEMA: &str = r#"
CREATE TABLE runs(
  id INTEGER PRIMARY KEY,
  status TEXT NOT NULL,
  created_ms INTEGER NOT NULL,
  updated_ms INTEGER NOT NULL
);
CREATE TABLE events(
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  run_id INTEGER NOT NULL REFERENCES runs(id),
  kind TEXT NOT NULL CHECK(kind IN ('delta','transition')),
  payload TEXT NOT NULL,
  at_ms INTEGER NOT NULL
);
PRAGMA user_version = 0;
"#;

const LEGACY_RUN_INSERT: &str = "INSERT INTO runs VALUES(1,'completed',100,200);";

/// Authentic V2 on-disk schema: Phase 1 tables, no projects column, and the
/// original four-provider `provider_configs` with a customized `custom` row.
const V2_SCHEMA: &str = r#"
CREATE TABLE sessions(
  id TEXT PRIMARY KEY,
  title TEXT NOT NULL,
  provider_id TEXT NOT NULL,
  model_id TEXT NOT NULL,
  thinking_level TEXT NOT NULL CHECK(thinking_level IN ('off','low','medium','high')),
  created_at_ms INTEGER NOT NULL,
  updated_at_ms INTEGER NOT NULL
);
CREATE INDEX sessions_updated ON sessions(updated_at_ms);
CREATE TABLE messages(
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
CREATE INDEX messages_session ON messages(session_id, created_at_ms);
CREATE TABLE provider_configs(
  provider_id TEXT PRIMARY KEY CHECK(provider_id IN ('anthropic','openai','gemini','custom')),
  display_name TEXT NOT NULL,
  base_url TEXT NOT NULL,
  enabled INTEGER NOT NULL DEFAULT 1,
  default_model TEXT NOT NULL,
  custom_models_json TEXT NOT NULL DEFAULT '[]'
);
CREATE TABLE app_meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
INSERT INTO provider_configs
  (provider_id,display_name,base_url,enabled,default_model,custom_models_json)
VALUES
  ('anthropic','Anthropic','https://api.anthropic.com',1,'claude-sonnet-5-5','[]'),
  ('openai','OpenAI','https://api.openai.com/v1',1,'gpt-5','[]'),
  ('gemini','Google Gemini','https://generativelanguage.googleapis.com',1,'gemini-2.5-flash','[]'),
  ('custom','Local','http://localhost:11434/v1',0,'local','["local-x"]');
INSERT INTO sessions VALUES('s','t','anthropic','m','off',1,2);
PRAGMA user_version = 2;
"#;

fn custom_provider(models: &[&str]) -> ProviderConfig {
    ProviderConfig {
        provider_id: "custom".to_owned(),
        display_name: "Local".to_owned(),
        base_url: "http://localhost:11434/v1".to_owned(),
        enabled: false,
        default_model: "local".to_owned(),
        custom_models: models.iter().map(|model| (*model).to_owned()).collect(),
    }
}

fn project(id: &str, at_ms: u64) -> ProjectSummary {
    ProjectSummary {
        id: id.to_owned(),
        name: format!("Project {id}"),
        root_path: id.to_owned(),
        git_remote: String::new(),
        default_branch: "main".to_owned(),
        created_at_ms: at_ms,
        last_opened_at_ms: at_ms,
        auto_commit: None,
    }
}

#[test]
fn project_crud_and_active_pointer_round_trip() {
    let mut store = SqliteStore::open_in_memory().unwrap();
    store.create_project(&project("a", 100)).unwrap();
    let mut newer = project("b", 200);
    newer.git_remote = "https://example.test/repo.git".to_owned();
    store.create_project(&newer).unwrap();

    let listed = store.list_projects().unwrap();
    assert_eq!(
        listed.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
        ["b", "a"]
    );
    assert_eq!(
        store.get_project("b").unwrap().unwrap().git_remote,
        newer.git_remote
    );

    store.set_active_project(Some("a")).unwrap();
    assert_eq!(store.active_project_id().unwrap().as_deref(), Some("a"));
    store.touch_project("a", 300).unwrap();
    assert_eq!(store.list_projects().unwrap()[0].id, "a");
    store
        .update_project_git("a", "https://example.test/a.git", "dev")
        .unwrap();
    assert_eq!(
        store.get_project("a").unwrap().unwrap().default_branch,
        "dev"
    );

    assert!(store.delete_project("a").unwrap());
    assert_eq!(store.active_project_id().unwrap(), None);
    assert_eq!(store.list_projects().unwrap().len(), 1);
}

#[test]
fn v3_database_gains_projects_and_nullable_session_links() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v3.sqlite3");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions(id TEXT PRIMARY KEY, title TEXT NOT NULL, \
             provider_id TEXT NOT NULL, model_id TEXT NOT NULL, \
             thinking_level TEXT NOT NULL, created_at_ms INTEGER NOT NULL, \
             updated_at_ms INTEGER NOT NULL); \
             INSERT INTO sessions VALUES('s','t','anthropic','m','off',1,2); \
             CREATE TABLE messages(id TEXT PRIMARY KEY, \
             session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE, \
             role TEXT NOT NULL CHECK(role IN ('user','assistant','system')), \
             content TEXT NOT NULL DEFAULT '', thinking TEXT NOT NULL DEFAULT '', \
             status TEXT NOT NULL CHECK(status IN ('streaming','complete','cancelled','error')), \
             error_text TEXT, input_tokens INTEGER, output_tokens INTEGER, \
             created_at_ms INTEGER NOT NULL); \
             CREATE INDEX messages_session ON messages(session_id, created_at_ms); \
             PRAGMA user_version = 3;",
        )
        .unwrap();
    }
    let store = SqliteStore::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    assert!(store.list_projects().unwrap().is_empty());
    let session = store.get_session("s").unwrap().unwrap();
    assert_eq!(session.project_id, None);
}

#[test]
fn deleting_a_project_nulls_its_session_links() {
    let mut store = SqliteStore::open_in_memory().unwrap();
    store.create_project(&project("p", 100)).unwrap();
    let mut session = session("s", 200);
    session.project_id = Some("p".to_owned());
    store.create_session(&session).unwrap();
    assert_eq!(
        store
            .get_session("s")
            .unwrap()
            .unwrap()
            .project_id
            .as_deref(),
        Some("p")
    );

    store.delete_project("p").unwrap();
    assert!(store
        .get_session("s")
        .unwrap()
        .unwrap()
        .project_id
        .is_none());
    let app = store.load_app_data(10, 10).unwrap();
    assert!(app.projects.is_empty());
    assert_eq!(app.active_project_id, None);
}

#[test]
fn fresh_store_has_current_version_and_seeded_providers() {
    let store = SqliteStore::open_in_memory().unwrap();
    assert_eq!(SCHEMA_VERSION, 28);
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    let configs = store.list_provider_configs().unwrap();
    let ids: Vec<_> = configs.iter().map(|c| c.provider_id.as_str()).collect();
    // `local-gguf` is in PROVIDER_IDS but deliberately never seeded: the
    // runtime synthesizes its provider row in snapshots from installed
    // models (it is keyless and has no stored config).
    assert_eq!(ids, ["anthropic", "openai", "gemini", "opencode", "custom"]);
    assert!(PROVIDER_IDS.contains(&"local-gguf"));
    assert_eq!(configs[0].display_name, "Anthropic");
    assert_eq!(configs[0].default_model, "claude-sonnet-5-5");
    assert_eq!(configs[1].base_url, "https://api.openai.com/v1");
    assert_eq!(configs[2].default_model, "gemini-2.5-flash");
    assert_eq!(configs[3].display_name, "OpenCode Go");
    assert_eq!(configs[3].base_url, "https://opencode.ai/zen/go");
    assert_eq!(configs[3].default_model, "deepseek-v4.1-flash");
    assert_eq!(configs[4].display_name, "Custom (OpenAI-compatible)");
    for config in &configs {
        assert!(config.enabled);
        assert!(config.custom_models.is_empty());
    }
}

#[test]
fn reopening_a_file_database_is_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mesa.sqlite3");
    for _ in 0..3 {
        let store = SqliteStore::open(&path).unwrap();
        assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
        assert_eq!(store.list_provider_configs().unwrap().len(), 5);
    }
}

#[test]
fn legacy_v0_database_upgrades() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("legacy.sqlite3");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(LEGACY_SCHEMA).unwrap();
        conn.execute_batch(LEGACY_RUN_INSERT).unwrap();
    }
    let store = SqliteStore::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    assert_eq!(store.list_provider_configs().unwrap().len(), 5);
}

#[test]
fn v2_database_upgrades_to_v4_and_keeps_a_customized_row() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v2.sqlite3");
    {
        // Seed a genuine V2 database so V3 rebuilds `provider_configs` and V4
        // actually adds the projects table and `sessions.project_id`.
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(V2_SCHEMA).unwrap();
    }
    let store = SqliteStore::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    let configs = store.list_provider_configs().unwrap();
    assert_eq!(configs.len(), 5);
    assert_eq!(configs[3].display_name, "OpenCode Go");
    assert_eq!(configs[4].display_name, "Local");
    assert_eq!(configs[4].custom_models, vec!["local-x"]);
    assert_eq!(store.get_session("s").unwrap().unwrap().project_id, None);
    assert!(store.list_projects().unwrap().is_empty());
}

#[test]
fn session_crud_and_ordering() {
    let mut store = SqliteStore::open_in_memory().unwrap();
    store.create_session(&session("a", 100)).unwrap();
    store.create_session(&session("b", 300)).unwrap();
    assert_eq!(store.get_session("a").unwrap().unwrap(), session("a", 100));
    assert_eq!(store.get_session("missing").unwrap(), None);
    let listed = store.list_sessions(10).unwrap();
    let ids: Vec<_> = listed.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, vec!["b", "a"]);
    assert_eq!(store.list_sessions(1).unwrap().len(), 1);
    assert!(store.rename_session("a", "Renamed", 400).unwrap());
    assert!(!store.rename_session("missing", "No", 400).unwrap());
    assert_eq!(store.get_session("a").unwrap().unwrap().title, "Renamed");
    assert_eq!(store.get_session("a").unwrap().unwrap().updated_at_ms, 400);
    assert!(store
        .update_session_model("a", "gemini", "gemini-2.5-pro", ThinkingLevel::High, 500)
        .unwrap());
    let after = store.get_session("a").unwrap().unwrap();
    assert_eq!(after.provider_id, "gemini");
    assert_eq!(after.model_id, "gemini-2.5-pro");
    assert_eq!(after.thinking_level, ThinkingLevel::High);
    assert_eq!(after.updated_at_ms, 500);
}

#[test]
fn insert_message_bumps_session_update_time() {
    let mut store = SqliteStore::open_in_memory().unwrap();
    store.create_session(&session("s", 100)).unwrap();
    let first = store.insert_message(&message("m1", "s", MessageRole::User, 250));
    first.unwrap();
    let second = store.insert_message(&message("m2", "s", MessageRole::Assistant, 200));
    second.unwrap();
    assert_eq!(store.get_session("s").unwrap().unwrap().updated_at_ms, 250);
}

#[test]
fn progress_then_cancel_finalizes_partial_turn() {
    let mut store = SqliteStore::open_in_memory().unwrap();
    store.create_session(&session("s", 100)).unwrap();
    let mut streaming = message("m1", "s", MessageRole::Assistant, 200);
    streaming.content.clear();
    streaming.status = MessageStatus::Streaming;
    store.insert_message(&streaming).unwrap();
    let progress = store.update_message_progress("m1", "half ", "thinking ");
    progress.unwrap();
    let partial = store.latest_messages("s", 10).unwrap().messages.remove(0);
    assert_eq!(partial.content, "half ");
    assert_eq!(partial.thinking, "thinking ");
    assert_eq!(partial.status, MessageStatus::Streaming);
    let final_state = MessageFinal {
        id: "m1".to_owned(),
        content: "half done".to_owned(),
        thinking: "thought".to_owned(),
        status: MessageStatus::Cancelled,
        error_text: Some("stopped".to_owned()),
        input_tokens: Some(11),
        output_tokens: Some(7),
        tool_trace: String::new(),
        cached_input_tokens: 0,
        thinking_tokens: 0,
        vision_images: 0,
        usage_cost_micro_usd: 0,
        usage_billing: String::new(),
        at_ms: 900,
    };
    store.finalize_message(&final_state).unwrap();
    let ignored = store.update_message_progress("m1", "ignored", "ignored");
    ignored.unwrap();
    let done = store.latest_messages("s", 10).unwrap().messages.remove(0);
    assert_eq!(done.content, "half done");
    assert_eq!(done.thinking, "thought");
    assert_eq!(done.status, MessageStatus::Cancelled);
    assert_eq!(done.error_text.as_deref(), Some("stopped"));
    assert_eq!(done.input_tokens, Some(11));
    assert_eq!(done.output_tokens, Some(7));
    assert_eq!(store.get_session("s").unwrap().unwrap().updated_at_ms, 900);
}

#[test]
fn files_go_with_their_message_into_a_fork_and_leave_with_the_chat() {
    let mut store = SqliteStore::open_in_memory().unwrap();
    store.create_session(&session("s", 100)).unwrap();
    for (id, at_ms) in [("m1", 200), ("m2", 300)] {
        let sent = store.insert_message(&message(id, "s", MessageRole::User, at_ms));
        sent.unwrap();
        store.set_message_files(id, &format!("[{at_ms}]")).unwrap();
    }
    let files = store.message_files("s", 10).unwrap();
    let newest_first = [("m2", "[300]"), ("m1", "[200]")];
    assert_eq!(
        files,
        newest_first.map(|(id, json)| (id.to_owned(), json.to_owned()))
    );
    assert_eq!(store.message_files("s", 1).unwrap().len(), 1);

    let fork = store.fork_session("m1").unwrap().expect("a fork");
    let files = store.message_files(&fork, 10).unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].1, "[200]");

    assert!(store.delete_session("s").unwrap());
    assert!(store.message_files("s", 10).unwrap().is_empty());
}

#[test]
fn delete_session_cascades_and_clears_active_pointer() {
    let mut store = SqliteStore::open_in_memory().unwrap();
    store.create_session(&session("s", 100)).unwrap();
    let inserted = store.insert_message(&message("m1", "s", MessageRole::User, 200));
    inserted.unwrap();
    store.set_active_session(Some("s")).unwrap();
    assert_eq!(store.active_session_id().unwrap().as_deref(), Some("s"));
    assert!(store.delete_session("s").unwrap());
    assert!(!store.delete_session("s").unwrap());
    assert_eq!(store.active_session_id().unwrap(), None);
    assert!(store.get_session("s").unwrap().is_none());
    store.create_session(&session("s", 300)).unwrap();
    assert!(store.latest_messages("s", 10).unwrap().messages.is_empty());
}

#[test]
fn latest_and_before_pages_report_has_more() {
    let mut store = SqliteStore::open_in_memory().unwrap();
    store.create_session(&session("s", 100)).unwrap();
    for index in 0..5 {
        let id = format!("m{index}");
        let inserted = store.insert_message(&message(&id, "s", MessageRole::User, 100 + index));
        inserted.unwrap();
    }
    let newest = store.latest_messages("s", 2).unwrap();
    let ids: Vec<_> = newest.messages.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, vec!["m3", "m4"]);
    assert!(newest.has_more);
    let older = store.messages_before("s", "m3", 2).unwrap();
    let ids: Vec<_> = older.messages.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, vec!["m1", "m2"]);
    assert!(older.has_more);
    let oldest = store.messages_before("s", "m2", 2).unwrap();
    let ids: Vec<_> = oldest.messages.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, vec!["m0", "m1"]);
    assert!(!oldest.has_more);
    let missing = store.messages_before("s", "nope", 2).unwrap();
    assert!(missing.messages.is_empty());
    assert!(!missing.has_more);
}

#[test]
fn restart_marks_only_streaming_turns_interrupted() {
    let mut store = SqliteStore::open_in_memory().unwrap();
    store.create_session(&session("s", 100)).unwrap();
    for id in ["a", "b"] {
        let mut turn = message(id, "s", MessageRole::Assistant, 200);
        turn.status = MessageStatus::Streaming;
        store.insert_message(&turn).unwrap();
    }
    let final_turn = message("c", "s", MessageRole::Assistant, 202);
    store.insert_message(&final_turn).unwrap();
    assert_eq!(store.mark_streaming_messages_interrupted().unwrap(), 2);
    let all = store.latest_messages("s", 10).unwrap().messages;
    let first = all.iter().find(|m| m.id == "a").unwrap();
    assert_eq!(first.status, MessageStatus::Error);
    assert_eq!(first.error_text.as_deref(), Some(INTERRUPTED_TEXT));
    let complete = all.iter().find(|m| m.id == "c").unwrap();
    assert_eq!(complete.status, MessageStatus::Complete);
    assert_eq!(store.mark_streaming_messages_interrupted().unwrap(), 0);
}

#[test]
fn provider_upsert_round_trips_custom_models() {
    let mut store = SqliteStore::open_in_memory().unwrap();
    let original = store.get_provider_config("custom").unwrap().unwrap();
    assert!(original.custom_models.is_empty());
    let updated = custom_provider(&["llama3", "qwen2"]);
    store.save_provider_config(&updated).unwrap();
    assert_eq!(
        store.get_provider_config("custom").unwrap().unwrap(),
        updated
    );
    let all = store.list_provider_configs().unwrap();
    assert_eq!(all[4].custom_models, vec!["llama3", "qwen2"]);
    assert_eq!(all[4].display_name, "Local");
    assert!(!all[4].enabled);
}

#[test]
fn load_app_data_ignores_dangling_active_id() {
    let mut store = SqliteStore::open_in_memory().unwrap();
    store.create_session(&session("s", 100)).unwrap();
    let inserted = store.insert_message(&message("m1", "s", MessageRole::User, 200));
    inserted.unwrap();
    store.set_active_session(Some("missing")).unwrap();
    let app = store.load_app_data(10, 10).unwrap();
    assert_eq!(app.active_session_id, None);
    assert!(app.messages.is_empty());
    assert!(!app.has_more_messages);
    assert_eq!(app.sessions.len(), 1);
    assert_eq!(app.providers.len(), 5);
}

#[test]
fn new_ids_are_unique_over_one_thousand_calls() {
    let mut ids = Vec::with_capacity(1000);
    for _ in 0..1000 {
        ids.push(new_id("sess"));
    }
    let unique: HashSet<_> = ids.iter().collect();
    assert_eq!(unique.len(), ids.len());
    assert!(ids.iter().all(|id| id.starts_with("sess_")));
}

#[test]
fn harness_models_cache_round_trips_in_cli_order() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("models.sqlite3");
    let models = vec![
        HarnessModelEntry {
            slug: "gemini-4-neon-low".to_owned(),
            display_name: "Gemini 4 Neon (Low)".to_owned(),
        },
        HarnessModelEntry {
            slug: "gemini-4-neon-xhigh".to_owned(),
            display_name: "Gemini 4 Neon (XHigh)".to_owned(),
        },
        HarnessModelEntry {
            slug: "gemini-pro-orchestrator-neon".to_owned(),
            display_name: "Orchestrator".to_owned(),
        },
    ];
    {
        let mut store = SqliteStore::open(&path).unwrap();
        assert!(store.harness_models("agy").unwrap().is_empty());
        store
            .replace_harness_models("agy", &models, 1_700_000_000_000)
            .unwrap();
    }
    let mut store = SqliteStore::open(&path).unwrap();
    assert_eq!(store.harness_models("agy").unwrap(), models);
    assert!(store.harness_models("claude").unwrap().is_empty());

    // A refresh replaces the cache instead of appending to it.
    store
        .replace_harness_models("agy", &models[..1], 1_700_000_100_000)
        .unwrap();
    assert_eq!(store.harness_models("agy").unwrap(), models[..1].to_vec());

    // Blank slugs are dropped so a malformed line can never become a row.
    let blank = [HarnessModelEntry {
        slug: "   ".to_owned(),
        display_name: "junk".to_owned(),
    }];
    store.replace_harness_models("agy", &blank, 2_000).unwrap();
    assert!(store.harness_models("agy").unwrap().is_empty());
}

#[test]
fn appearance_persists_and_defaults_to_light() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("appearance.sqlite3");
    {
        let mut store = SqliteStore::open(&path).unwrap();
        assert_eq!(store.appearance().unwrap(), AppearanceMode::Light);
        store.set_appearance(AppearanceMode::System).unwrap();
    }
    let mut store = SqliteStore::open(&path).unwrap();
    assert_eq!(store.appearance().unwrap(), AppearanceMode::System);
    store.set_appearance(AppearanceMode::Dark).unwrap();
    assert_eq!(
        store.get_meta("appearance").unwrap().as_deref(),
        Some("dark")
    );
    store.set_meta("appearance", None).unwrap();
    assert_eq!(store.appearance().unwrap(), AppearanceMode::Light);
}

fn mcp_server(id: &str, name: &str) -> McpServerConfig {
    McpServerConfig {
        id: id.to_owned(),
        name: name.to_owned(),
        transport: McpTransport::Stdio,
        command: "/usr/bin/npx".to_owned(),
        args: vec![
            "-y".to_owned(),
            "@modelcontextprotocol/server-filesystem".to_owned(),
        ],
        url: String::new(),
        env: vec![
            McpEnvEntry {
                key: "LOG_LEVEL".to_owned(),
                value: "debug".to_owned(),
                secret_slot: None,
                has_secret: false,
            },
            McpEnvEntry {
                key: "API_TOKEN".to_owned(),
                // A leaked plaintext value is stripped by the store itself.
                value: "raw-secret-value".to_owned(),
                secret_slot: Some("mcp_secret:filesystem_token".to_owned()),
                has_secret: true,
            },
            McpEnvEntry {
                key: "ODD_SECRET".to_owned(),
                value: "also-secret".to_owned(),
                secret_slot: None,
                has_secret: true,
            },
        ],
        headers: Vec::new(),
        enabled: true,
        builtin: false,
        project_id: None,
    }
}

#[test]
fn builtin_mesa_pilot_is_seeded_and_cannot_be_deleted() {
    let mut store = SqliteStore::open_in_memory().unwrap();
    let servers = store.list_mcp_servers().unwrap();
    assert_eq!(servers.len(), 6);
    let pilot = servers
        .iter()
        .find(|row| row.id == "builtin-mesa-pilot")
        .expect("builtin-mesa-pilot row");
    assert_eq!(pilot.name, "mesa-pilot");
    assert_eq!(pilot.transport, McpTransport::Stdio);
    assert_eq!(pilot.command, "/usr/local/bin/mesa-pilot");
    assert!(pilot.args.is_empty());
    assert!(pilot.builtin);
    assert!(!pilot.enabled);
    assert_eq!(pilot.project_id, None);

    let kling = servers
        .iter()
        .find(|row| row.id == "builtin-mesa-kling")
        .expect("builtin-mesa-kling row");
    assert_eq!(kling.name, "mesa-kling");
    assert_eq!(kling.transport, McpTransport::Stdio);
    assert_eq!(kling.command, "/usr/local/bin/mesa-pilot");
    assert_eq!(kling.args, vec!["kling".to_owned()]);
    assert!(kling.builtin);
    assert!(!kling.enabled);
    assert_eq!(kling.project_id, None);

    for (id, name, arg) in [
        ("builtin-mesa-reddit", "mesa-reddit", "reddit"),
        ("builtin-mesa-x", "mesa-x", "x"),
        ("builtin-mesa-youtube", "mesa-youtube", "youtube"),
    ] {
        let row = servers.iter().find(|item| item.id == id).expect(id);
        assert_eq!(row.name, name);
        assert_eq!(row.args, vec![arg.to_owned()]);
        assert!(row.builtin);
        assert!(!row.enabled);
        assert!(!store.delete_mcp_server(id).unwrap());
    }

    let agents = servers
        .iter()
        .find(|row| row.id == "builtin-mesa-agents")
        .expect("builtin-mesa-agents row");
    assert_eq!(agents.name, "mesa-agents");
    assert_eq!(agents.args, vec!["agents".to_owned()]);
    assert!(agents.builtin);
    assert!(agents.enabled);
    assert!(!store.delete_mcp_server("builtin-mesa-agents").unwrap());

    assert!(store
        .toggle_mcp_server("builtin-mesa-pilot", true, 100)
        .unwrap());
    assert!(
        store
            .list_mcp_servers()
            .unwrap()
            .iter()
            .find(|row| row.id == "builtin-mesa-pilot")
            .unwrap()
            .enabled
    );
    assert!(!store.delete_mcp_server("builtin-mesa-pilot").unwrap());
    assert!(!store.delete_mcp_server("builtin-mesa-kling").unwrap());
    assert_eq!(store.list_mcp_servers().unwrap().len(), 6);
    assert!(!store.delete_mcp_server("missing").unwrap());
    assert!(!store.toggle_mcp_server("missing", false, 200).unwrap());
}

#[test]
fn mcp_server_crud_never_persists_a_secret_value() {
    let mut store = SqliteStore::open_in_memory().unwrap();
    let mut server = mcp_server("mcp-a", "filesystem");
    store.save_mcp_server(&server, 100).unwrap();

    let listed = store.list_mcp_servers().unwrap();
    assert_eq!(listed.len(), 7);
    let saved = listed.iter().find(|row| row.id == "mcp-a").unwrap();
    assert_eq!(saved.args, server.args);
    assert_eq!(saved.env[0].value, "debug");
    assert!(saved.env[1].value.is_empty());
    assert_eq!(
        saved.env[1].secret_slot.as_deref(),
        Some("mcp_secret:filesystem_token")
    );
    assert!(saved.env[1].has_secret);
    assert!(saved.env[2].value.is_empty());

    // The raw value never reached SQLite, even though it was supplied.
    let app = store.load_app_data(10, 10).unwrap();
    let from_snapshot = app
        .mcp_servers
        .iter()
        .find(|row| row.id == "mcp-a")
        .unwrap();
    assert!(from_snapshot.env[1].value.is_empty());

    // Updating by id replaces the row instead of appending a duplicate.
    server.name = "filesystem-2".to_owned();
    server.enabled = false;
    store.save_mcp_server(&server, 200).unwrap();
    let listed = store.list_mcp_servers().unwrap();
    assert_eq!(listed.len(), 7);
    let updated = listed.iter().find(|row| row.id == "mcp-a").unwrap();
    assert_eq!(updated.name, "filesystem-2");
    assert!(!updated.enabled);

    assert!(store.toggle_mcp_server("mcp-a", true, 300).unwrap());
    assert!(
        store
            .list_mcp_servers()
            .unwrap()
            .iter()
            .find(|row| row.id == "mcp-a")
            .unwrap()
            .enabled
    );
    assert!(store.delete_mcp_server("mcp-a").unwrap());
    assert!(!store.delete_mcp_server("mcp-a").unwrap());
    assert_eq!(store.list_mcp_servers().unwrap().len(), 6);
}

#[test]
fn project_scoped_mcp_rows_cascade_and_reload() {
    let mut store = SqliteStore::open_in_memory().unwrap();
    store.create_project(&project("p", 100)).unwrap();
    let mut server = mcp_server("mcp-p", "repo-tools");
    server.project_id = Some("p".to_owned());
    server.transport = McpTransport::Http;
    server.command.clear();
    server.args.clear();
    server.url = "https://mcp.example.test/rpc".to_owned();
    server.headers = vec![McpEnvEntry {
        key: "Authorization".to_owned(),
        value: String::new(),
        secret_slot: Some("mcp_secret:repo_auth".to_owned()),
        has_secret: true,
    }];
    store.save_mcp_server(&server, 100).unwrap();

    let loaded = store.list_mcp_servers().unwrap();
    let scoped = loaded.iter().find(|row| row.id == "mcp-p").unwrap();
    assert_eq!(scoped.project_id.as_deref(), Some("p"));
    assert_eq!(scoped.transport, McpTransport::Http);
    assert_eq!(scoped.url, "https://mcp.example.test/rpc");
    assert!(scoped.headers[0].value.is_empty());

    // Deleting the project cascades its project-scoped server rows.
    assert!(store.delete_project("p").unwrap());
    assert!(store
        .list_mcp_servers()
        .unwrap()
        .iter()
        .all(|row| row.id != "mcp-p"));
}

#[test]
fn skills_crud_round_trips_metadata_without_a_body() {
    let mut store = SqliteStore::open_in_memory().unwrap();
    let skill = SkillRow {
        slug: "systematic-debugging".to_owned(),
        name: "Systematic Debugging".to_owned(),
        description: "Isolate before editing.".to_owned(),
        category: "Debugging".to_owned(),
        source_url: "https://github.com/example/skill".to_owned(),
        enabled: true,
    };
    store.save_skill(&skill, 100).unwrap();
    let rows = store.list_skills().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0], skill);

    // AppData carries the same metadata so a cold snapshot can build summaries.
    let data = store.load_app_data(10, 10).unwrap();
    assert_eq!(data.skills, vec![skill.clone()]);

    assert!(store.toggle_skill(&skill.slug, false, 200).unwrap());
    assert!(!store.list_skills().unwrap()[0].enabled);
    assert!(!store.toggle_skill("unknown", true, 300).unwrap());
    assert!(store.delete_skill(&skill.slug).unwrap());
    assert!(store.list_skills().unwrap().is_empty());
}

#[test]
fn sectioned_settings_persist_and_clamp_concurrency() {
    let mut store = SqliteStore::open_in_memory().unwrap();
    assert_eq!(
        store.sectioned_settings().unwrap(),
        SectionedSettings::default()
    );
    let settings = SectionedSettings {
        enabled: true,
        concurrency: 99,
        parallel_concurrency: 99,
        auto_run: false,
        role_routing: true,
        planner_model: "planner-x".to_owned(),
        executor_model: "executor-x".to_owned(),
        reviewer_model: "reviewer-x".to_owned(),
        fallback_model: "fallback-x".to_owned(),
        research_mode: true,
        approval_mode: "auto".to_owned(),
        ..SectionedSettings::default()
    };
    store.set_sectioned_settings(&settings).unwrap();
    let loaded = store.sectioned_settings().unwrap();
    assert_eq!(loaded.concurrency, 6);
    assert!(!loaded.auto_run);
    assert!(loaded.role_routing);
    assert!(loaded.research_mode);
    assert_eq!(loaded.approval_mode, "auto");
    assert_eq!(loaded.planner_model, "planner-x");
    assert_eq!(loaded.executor_model, "executor-x");
    assert_eq!(loaded.reviewer_model, "reviewer-x");
    assert_eq!(loaded.fallback_model, "fallback-x");
}

#[test]
fn xhigh_thinking_and_attachment_names_round_trip() {
    let mut store = SqliteStore::open_in_memory().unwrap();
    let mut session = session("a", 100);
    session.thinking_level = ThinkingLevel::XHigh;
    store.create_session(&session).unwrap();
    assert_eq!(
        store.get_session("a").unwrap().unwrap().thinking_level,
        ThinkingLevel::XHigh
    );
    let mut user = message("m1", "a", MessageRole::User, 200);
    user.attachment_names = vec!["photo.jpg".to_owned(), "notes.md".to_owned()];
    store.insert_message(&user).unwrap();
    let page = store.latest_messages("a", 10).unwrap();
    assert_eq!(page.messages[0].attachment_names, user.attachment_names);
}

#[test]
fn table_runs_and_seats_round_trip() {
    let mut store = SqliteStore::open_in_memory().unwrap();
    store.create_session(&session("a", 100)).unwrap();
    let seat = |index: u32, model: &str| TableSeatSummary {
        id: format!("seat-{index}"),
        run_id: "tbl-1".to_owned(),
        session_id: "a".to_owned(),
        seat_index: index,
        label: format!("Seat {}", char::from(b'A' + u8::try_from(index).unwrap())),
        provider_id: "cli-agy".to_owned(),
        model_id: model.to_owned(),
        round: 1,
        content: format!("answer {index}"),
        error: String::new(),
        status: TableSeatStatus::Completed,
    };
    let run = TableRunSummary {
        id: "tbl-1".to_owned(),
        session_id: "a".to_owned(),
        prompt: "Pick a parser strategy".to_owned(),
        chair: TableSeatRef {
            provider_id: "cli-claude".to_owned(),
            model_id: "sonnet".to_owned(),
        },
        read_only_ctx: true,
        cross_critique: true,
        status: TableRunStatus::Completed,
        seats: vec![seat(0, "model-a"), seat(1, "model-b")],
        synthesis: "Consensus: tolerate and log".to_owned(),
        created_at_ms: 500,
    };
    store.upsert_table_run(&run, 500).unwrap();
    for row in &run.seats {
        store.upsert_table_seat(row).unwrap();
    }
    let loaded = store.list_table_runs("a").unwrap();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].seats.len(), 2);
    assert_eq!(loaded[0].seats[1].label, "Seat B");
    assert_eq!(loaded[0].seats[0].content, "answer 0");
    assert_eq!(loaded[0].synthesis, "Consensus: tolerate and log");
    assert_eq!(loaded[0].chair.model_id, "sonnet");
    assert!(loaded[0].read_only_ctx && loaded[0].cross_critique);
    assert!(store.list_table_runs("missing").unwrap().is_empty());
}

#[test]
fn shared_guest_output_requires_one_chat_and_a_named_file() {
    let mut db = SqliteStore::open_in_memory().unwrap();
    for (id, start, end) in [("a", 100, 200), ("b", 180, 300)] {
        db.create_session(&session(id, start)).unwrap();
        let mut reply = message(id, id, MessageRole::Assistant, start);
        reply.content =
            "[Play](MESA.mp3) [Voice](sandbox:/mnt/data/My%20Voice.wav) other.zip".into();
        db.insert_message(&reply).unwrap();
        db.record_usage(&mesa_core::UsageEvent {
            message_id: id.into(),
            session_id: id.into(),
            created_at_ms: end,
            ..Default::default()
        })
        .unwrap();
    }
    assert!(db
        .owns_guest_output("a", "/workspace/MESA.mp3", 150)
        .unwrap());
    assert!(!db
        .owns_guest_output("b", "/workspace/MESA.mp3", 150)
        .unwrap());
    assert!(!db
        .owns_guest_output("a", "/workspace/MESA.mp3", 185)
        .unwrap());
    assert!(!db
        .owns_guest_output("a", "/workspace/MESA.mp3", 350)
        .unwrap());
    assert!(!db
        .owns_guest_output("a", "/workspace/other.zip", 150)
        .unwrap());
    assert!(db
        .owns_guest_output("a", "/mnt/data/My Voice.wav", 150)
        .unwrap());
    assert!(!db.owns_guest_output("a", "/root/MESA.mp3", 150).unwrap());
    assert!(!db
        .owns_guest_output("a", "/workspace/different/MESA.mp3", 150)
        .unwrap());
}
