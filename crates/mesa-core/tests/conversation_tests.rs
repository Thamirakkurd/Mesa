//! Behaviour tests for the Phase 1 conversation store.

use std::collections::HashSet;

use mesa_core::{
    new_id, ChatMessage, ConversationStore, MessageFinal, MessageRole, MessageStatus,
    ProviderConfig, SessionSummary, SqliteStore, Store, ThinkingLevel, INTERRUPTED_TEXT,
    SCHEMA_VERSION,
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

#[test]
fn fresh_store_has_version_two_and_seeded_providers() {
    let store = SqliteStore::open_in_memory().unwrap();
    assert_eq!(SCHEMA_VERSION, 2);
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    let configs = store.list_provider_configs().unwrap();
    let ids: Vec<_> = configs.iter().map(|c| c.provider_id.as_str()).collect();
    assert_eq!(ids, PROVIDER_IDS);
    assert_eq!(configs[0].display_name, "Anthropic");
    assert_eq!(configs[0].default_model, "claude-sonnet-5-5");
    assert_eq!(configs[1].base_url, "https://api.openai.com/v1");
    assert_eq!(configs[2].default_model, "gemini-2.5-flash");
    assert_eq!(configs[3].display_name, "Custom (OpenAI-compatible)");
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
        assert_eq!(store.schema_version().unwrap(), 2);
        assert_eq!(store.list_provider_configs().unwrap().len(), 4);
    }
}

#[test]
fn legacy_v0_database_upgrades_without_losing_runs() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("legacy.sqlite3");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(LEGACY_SCHEMA).unwrap();
        conn.execute_batch(LEGACY_RUN_INSERT).unwrap();
    }
    let store = SqliteStore::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    assert_eq!(store.load_snapshot().unwrap().runs.len(), 1);
    assert_eq!(store.list_provider_configs().unwrap().len(), 4);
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
    assert_eq!(all[3].custom_models, vec!["llama3", "qwen2"]);
    assert_eq!(all[3].display_name, "Local");
    assert!(!all[3].enabled);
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
    assert_eq!(app.providers.len(), 4);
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
