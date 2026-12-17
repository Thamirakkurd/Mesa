//! Replay pipeline for interactive Single API chat, end to end.
//!
//! A file-backed store is written through the production writer, closed,
//! reopened and read back. The window then runs through the same steps
//! `stream` runs before a request (`window_turns`, `prepare_outgoing`) and
//! through the real OpenAI-compatible request builder. Nothing touches the
//! network, and the replay never writes a stored row.

use std::path::Path;

use mesa_core::{ConversationStore, MessageFinal, ReplayMessage, SqliteStore};
use mesa_proto::{
    ChatMessage, MessageRole, MessageStatus, QuotaSettings, SessionSummary, ThinkingLevel,
    ToolTraceCall, ToolTraceIteration, ToolTraceResult,
};
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot};

use super::{prepare_outgoing, CompactState, EventSink};
use crate::config::HISTORY_LIMIT;
use crate::conv_writer::{handle_conv, load_generation, ConvCmd, GenerationContext, ReplayMode};
use crate::provider::{resolve_adapter, GenerationRequest};
use crate::session::gen_ops::window_turns;
use crate::skills::import::{expand_invoked_skills, InvokableSkill};

const SESSION: &str = "s1";
const FOREIGN_SESSION: &str = "s2";
const GOAL_ID: &str = "u-goal";
const REPLY_ID: &str = "a-recent";
const LIVE_ID: &str = "a-live";
const GOAL: &str = "GOAL-SENTINEL build the lexer and the parser";
const EARLY_REPLY: &str = "EARLY-REPLY-SENTINEL opened the first file";
const CORRECTION: &str = "CORRECTION-SENTINEL keep tabs, not spaces";
const ACK: &str = "ACK-SENTINEL noted";
const NARRATION: &str = "NARRATION-SENTINEL reading the seven files";
const FINAL: &str = "FINAL-SENTINEL all seven were read";
const PRIVATE_THINKING: &str = "PRIVATE-THINKING-SENTINEL";
const FOREIGN: &str = "FOREIGN-CHAT-SENTINEL";
const STOPPED: &str = "[Turn stopped before final reply]";

/// Quota Saver with the keep-six rule: the newest six tool results stay verbatim.
fn quota() -> QuotaSettings {
    QuotaSettings {
        digest_after_tool_turns: 6,
        ..QuotaSettings::default()
    }
}

fn demo_skill() -> InvokableSkill {
    InvokableSkill {
        slug: "demo".to_owned(),
        name: "Demo".to_owned(),
        body: "Demo skill body.".to_owned(),
    }
}

fn stored_session(id: &str) -> SessionSummary {
    SessionSummary {
        id: id.to_owned(),
        title: id.to_owned(),
        provider_id: "openai".to_owned(),
        model_id: "gpt-test".to_owned(),
        thinking_level: ThinkingLevel::Off,
        created_at_ms: 1,
        updated_at_ms: 1,
        project_id: None,
    }
}

/// Plain chat row; `at` orders it inside the session.
fn chat(id: &str, session: &str, role: MessageRole, content: &str, at: u64) -> ChatMessage {
    ChatMessage {
        id: id.to_owned(),
        session_id: session.to_owned(),
        role,
        content: content.to_owned(),
        thinking: String::new(),
        status: MessageStatus::Complete,
        error_text: None,
        input_tokens: None,
        output_tokens: None,
        created_at_ms: at,
        attachment_names: Vec::new(),
        tool_trace: Vec::new(),
        thinking_steps: Vec::new(),
        cached_input_tokens: 0,
        thinking_tokens: 0,
        vision_images: 0,
        usage_cost_micro_usd: 0,
        usage_billing: String::new(),
    }
}

/// One stored batch: a single read call `call-{index}` with its result.
fn batch(index: usize, text: &str) -> ToolTraceIteration {
    let id = format!("call-{index}");
    ToolTraceIteration {
        text: text.to_owned(),
        thinking: String::new(),
        calls: vec![ToolTraceCall {
            id: id.clone(),
            name: "read_file".to_owned(),
            arguments: json!({ "path": format!("src/{index}.rs") }).to_string(),
        }],
        results: vec![ToolTraceResult {
            id,
            name: "read_file".to_owned(),
            content: format!("body-{index}"),
            is_error: false,
        }],
    }
}

/// The recent reply: seven distinct completed batches. Batch zero carries the
/// narration that the final content also holds.
fn recent_trace() -> Vec<ToolTraceIteration> {
    (0..7)
        .map(|index| batch(index, if index == 0 { NARRATION } else { "" }))
        .collect()
}

/// One finished reply, written the way the live stream writes it: a streaming
/// placeholder first, then the final content, thinking and trace.
fn write_reply(
    store: &mut SqliteStore,
    id: &str,
    content: &str,
    thinking: &str,
    trace: Vec<ToolTraceIteration>,
    at: u64,
) {
    let streaming = ChatMessage {
        status: MessageStatus::Streaming,
        ..chat(id, SESSION, MessageRole::Assistant, "", at)
    };
    handle_conv(store, ConvCmd::InsertMessage(streaming));
    let finished = MessageFinal {
        id: id.to_owned(),
        content: content.to_owned(),
        thinking: thinking.to_owned(),
        status: MessageStatus::Complete,
        error_text: None,
        input_tokens: None,
        output_tokens: None,
        tool_trace: serde_json::to_string(&trace).expect("trace json"),
        cached_input_tokens: 0,
        thinking_tokens: 0,
        vision_images: 0,
        usage_cost_micro_usd: 0,
        usage_billing: String::new(),
        at_ms: at + 1,
    };
    handle_conv(store, ConvCmd::FinalizeMessage(finished));
}

/// The persisted part of the conversation: `total - 2` rows of chat `SESSION`.
/// Head: the goal and an earlier reply with one batch. Then fillers, the
/// recent seven-batch reply, a correction and its acknowledgement. The real
/// Continue and the live placeholder are appended after a reopen.
fn persist_conversation(store: &mut SqliteStore, total: usize) {
    handle_conv(store, ConvCmd::CreateSession(stored_session(SESSION)));
    handle_conv(
        store,
        ConvCmd::CreateSession(stored_session(FOREIGN_SESSION)),
    );
    let foreign = chat("u-foreign", FOREIGN_SESSION, MessageRole::User, FOREIGN, 1);
    handle_conv(store, ConvCmd::InsertMessage(foreign));
    let goal = chat(GOAL_ID, SESSION, MessageRole::User, GOAL, 2);
    handle_conv(store, ConvCmd::InsertMessage(goal));
    write_reply(store, "a-early", EARLY_REPLY, "", vec![batch(100, "")], 3);
    let fillers = total - 7;
    for index in 0..fillers {
        let at = 4 + index as u64;
        let filler = if index % 2 == 0 {
            chat(
                &format!("f-{index}"),
                SESSION,
                MessageRole::User,
                &format!("filler question {index}"),
                at,
            )
        } else {
            chat(
                &format!("f-{index}"),
                SESSION,
                MessageRole::Assistant,
                &format!("filler answer {index}"),
                at,
            )
        };
        handle_conv(store, ConvCmd::InsertMessage(filler));
    }
    let mut at = 4 + fillers as u64;
    let reply = format!("{NARRATION}. {FINAL}.");
    write_reply(
        store,
        REPLY_ID,
        &reply,
        PRIVATE_THINKING,
        recent_trace(),
        at,
    );
    at += 2;
    let correction = chat("u-correction", SESSION, MessageRole::User, CORRECTION, at);
    handle_conv(store, ConvCmd::InsertMessage(correction));
    at += 1;
    let ack = chat("a-ack", SESSION, MessageRole::Assistant, ACK, at);
    handle_conv(store, ConvCmd::InsertMessage(ack));
}

/// The real Continue, then the live assistant placeholder that a generation
/// would fill. Both are stored, so both count toward the row total.
fn append_continue(store: &mut SqliteStore) {
    let continue_turn = chat("u-continue", SESSION, MessageRole::User, "Continue", 10_000);
    handle_conv(store, ConvCmd::InsertMessage(continue_turn));
    let placeholder = ChatMessage {
        status: MessageStatus::Streaming,
        ..chat(LIVE_ID, SESSION, MessageRole::Assistant, "", 10_001)
    };
    handle_conv(store, ConvCmd::InsertMessage(placeholder));
}

/// Every stored row of the chat, read back from disk.
fn stored_rows(path: &Path) -> Vec<ReplayMessage> {
    let store = SqliteStore::open(path).expect("open");
    store
        .latest_replay_messages(SESSION, 1_000)
        .expect("rows")
        .messages
}

/// The window one generation reads, through the production loader.
fn read_window(path: &Path, session: &str, replay: ReplayMode) -> GenerationContext {
    let store = SqliteStore::open(path).expect("open");
    let (reply, mut receiver) = oneshot::channel();
    load_generation(&store, session, "openai", HISTORY_LIMIT, replay, reply);
    receiver
        .try_recv()
        .expect("reply sent")
        .expect("window read")
}

/// Read one window from disk, then run the steps `stream` runs in order and
/// return the body the OpenAI-compatible builder serializes.
fn request_body(path: &Path, session: &str, assistant_id: &str) -> Value {
    let ctx = read_window(path, session, ReplayMode::Stored);
    let turns = window_turns(
        ctx.stored,
        ctx.history,
        assistant_id,
        None,
        |prompt| expand_invoked_skills(prompt, &[demo_skill()]),
        &quota(),
    );
    let mut request = GenerationRequest {
        provider_id: "openai".to_owned(),
        base_url: "https://api.example.test/v1".to_owned(),
        api_key: "test-key".to_owned(),
        model: "gpt-test".to_owned(),
        thinking: ThinkingLevel::Off,
        turns,
        session_id: session.to_owned(),
        extra_headers: Vec::new(),
        attachments: Vec::new(),
        tool_set: None,
        auto_continue_limit: 0,
        quota: quota(),
    };
    let (tx, _rx) = mpsc::unbounded_channel();
    let sink = EventSink {
        message_id: assistant_id,
        generation_id: 1,
        tx: &tx,
    };
    prepare_outgoing(&sink, &mut request, &mut CompactState::default(), false);
    let (adapter, routed) = resolve_adapter(&request).expect("openai adapter");
    adapter.build_request(&routed).expect("request").body
}

/// Text of one serialized message, whether the builder sent a plain string or
/// a list of content parts (cache breakpoints can add parts).
fn content_text(message: &Value) -> String {
    match &message["content"] {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

/// Every OpenAI assistant tool call has exactly one matching tool message.
fn assert_openai_pairs(messages: &[Value]) {
    let mut calls: Vec<&str> = messages
        .iter()
        .filter_map(|message| message["tool_calls"].as_array())
        .flatten()
        .filter_map(|call| call["id"].as_str())
        .collect();
    let mut answers: Vec<&str> = messages
        .iter()
        .filter(|message| message["role"] == "tool")
        .filter_map(|message| message["tool_call_id"].as_str())
        .collect();
    calls.sort_unstable();
    answers.sort_unstable();
    assert_eq!(calls, answers, "every call has one result, none orphaned");
}

/// The last seven tool results are the seven recent batches: the oldest is
/// digested, and the other six stay verbatim and in order.
fn assert_seven_batches(messages: &[Value]) {
    let results: Vec<String> = messages
        .iter()
        .filter(|message| message["role"] == "tool")
        .map(content_text)
        .collect();
    assert!(results.len() >= 7, "tool results: {results:?}");
    let recent = &results[results.len() - 7..];
    assert!(
        recent[0].starts_with("[read_file"),
        "oldest of seven is digested: {}",
        recent[0]
    );
    assert_eq!(
        recent[1..].to_vec(),
        ["body-1", "body-2", "body-3", "body-4", "body-5", "body-6"]
    );
}

/// Checks that hold for the recent window in every case: the correction and
/// the Continue survive, nothing private or foreign is sent, and nothing is
/// orphaned.
fn assert_recent_window(text: &str, messages: &[Value]) {
    assert_eq!(text.matches(CORRECTION).count(), 1, "correction survives");
    assert_eq!(text.matches(NARRATION).count(), 1, "narration sent once");
    assert!(!text.contains(PRIVATE_THINKING), "thinking stays private");
    assert!(!text.contains(FOREIGN), "foreign chat stays out");
    assert!(!text.contains(STOPPED), "placeholder stays out");
    let last = messages.last().expect("last message");
    assert_eq!(last["role"], "user");
    assert_eq!(content_text(last), "Continue");
    assert_openai_pairs(messages);
    assert_seven_batches(messages);
}

/// The whole request for a chat of `total` stored rows (Continue and
/// placeholder included): the goal once, then the recent window.
fn check_request(body: &Value, total: usize) {
    let text = body.to_string();
    let messages: &[Value] = body["messages"].as_array().expect("messages");
    // The goal once: the oldest window row at 64 rows, the recap at 65.
    assert_eq!(text.matches(GOAL).count(), 1, "goal occurs once");
    assert_eq!(text.contains("original goal"), total == 65);
    assert_recent_window(&text, messages);
}

fn check_window(total: usize) {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("chat.sqlite");
    {
        let mut store = SqliteStore::open(&path).expect("open");
        persist_conversation(&mut store, total);
    }
    {
        let mut store = SqliteStore::open(&path).expect("reopen");
        append_continue(&mut store);
    }
    let before = stored_rows(&path);
    assert_eq!(
        before.len(),
        total,
        "row count with Continue and placeholder"
    );
    let body = request_body(&path, SESSION, LIVE_ID);
    check_request(&body, total);
    assert_eq!(stored_rows(&path), before, "stored rows are unchanged");
}

#[test]
fn sixty_four_rows_replay_the_goal_once_and_the_recent_window() {
    check_window(64);
}

#[test]
fn sixty_five_rows_move_the_goal_into_the_recap_and_keep_the_recent_window() {
    check_window(65);
}

#[test]
fn a_fork_at_the_reply_excludes_the_later_correction_and_continue() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("chat.sqlite");
    {
        let mut store = SqliteStore::open(&path).expect("open");
        persist_conversation(&mut store, 64);
    }
    {
        let mut store = SqliteStore::open(&path).expect("reopen");
        append_continue(&mut store);
    }
    let mut store = SqliteStore::open(&path).expect("open");
    let fork_id = store
        .fork_session(REPLY_ID)
        .expect("fork")
        .expect("fork id");
    drop(store);
    let body = request_body(&path, &fork_id, "none");
    let text = body.to_string();
    let messages: &[Value] = body["messages"].as_array().expect("messages");
    assert_eq!(text.matches(CORRECTION).count(), 0, "later parent excluded");
    assert!(!text.contains("Continue\""), "later Continue excluded");
    let last = messages.last().expect("last message");
    assert!(
        content_text(last).contains(FINAL),
        "the fork ends at the reply"
    );
    assert_openai_pairs(messages);
    assert_seven_batches(messages);
}

#[test]
fn an_unreadable_older_excerpt_keeps_the_recent_window() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("chat.sqlite");
    // The window read decodes one row past its limit, so at 65 rows the goal
    // is that row and fails the window itself. At 66 rows the goal lies beyond
    // it and only the older-excerpt read touches it.
    {
        let mut store = SqliteStore::open(&path).expect("open");
        persist_conversation(&mut store, 66);
    }
    {
        let mut store = SqliteStore::open(&path).expect("reopen");
        append_continue(&mut store);
    }
    // The goal row is the older excerpt. Storing it as a blob makes that one
    // read fail while the recent window still reads normally.
    {
        let conn = rusqlite::Connection::open(&path).expect("raw connection");
        conn.execute(
            "UPDATE messages SET content = CAST(X'FF' AS BLOB) WHERE id = ?1",
            rusqlite::params![GOAL_ID],
        )
        .expect("blob the goal row");
    }
    let body = request_body(&path, SESSION, LIVE_ID);
    let text = body.to_string();
    let messages: &[Value] = body["messages"].as_array().expect("messages");
    assert!(
        !text.contains("original goal"),
        "a failed read adds no recap"
    );
    assert!(!text.contains(GOAL), "the unreadable goal is not sent");
    assert_recent_window(&text, messages);
}

#[test]
fn each_mode_fills_exactly_one_window() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("chat.sqlite");
    {
        let mut store = SqliteStore::open(&path).expect("open");
        persist_conversation(&mut store, 65);
    }
    {
        let mut store = SqliteStore::open(&path).expect("reopen");
        append_continue(&mut store);
    }
    let stored = read_window(&path, SESSION, ReplayMode::Stored);
    assert!(stored.history.is_empty());
    assert_eq!(
        stored.history.capacity(),
        0,
        "no second flat message vector"
    );
    let window = stored.stored.expect("stored window");
    assert_eq!(window.rows.len(), HISTORY_LIMIT);
    let flat = read_window(&path, SESSION, ReplayMode::Flat);
    assert!(flat.stored.is_none());
    assert_eq!(flat.history.len(), HISTORY_LIMIT);
}
