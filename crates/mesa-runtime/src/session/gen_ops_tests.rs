use serde_json::json;

use super::{
    accumulate_usage, begin_trace_iteration, cap_trace_result, expand_history_message,
    finish_trace_json, paragraph_break, record_trace_tool_call, section_output, tool_call_line,
    LiveGen,
};
use mesa_proto::{ChatMessage, MessageRole, MessageStatus, ToolCallDelta, ToolTraceIteration};

fn delta(id: &str, result: Option<&str>, failed: bool) -> ToolCallDelta {
    ToolCallDelta {
        id: id.to_owned(),
        name: "read_file".to_owned(),
        arguments: "{\"path\":\"hello.txt\"}".to_owned(),
        result: result.map(str::to_owned),
        failed,
    }
}

fn assistant(content: &str, thinking: &str, trace: Vec<ToolCallDelta>) -> ChatMessage {
    ChatMessage {
        id: "m1".to_owned(),
        session_id: "s1".to_owned(),
        role: MessageRole::Assistant,
        content: content.to_owned(),
        thinking: thinking.to_owned(),
        status: MessageStatus::Complete,
        error_text: None,
        input_tokens: None,
        output_tokens: None,
        created_at_ms: 1,
        attachment_names: Vec::new(),
        tool_trace: trace,
        thinking_steps: Vec::new(),
        cached_input_tokens: 0,
        thinking_tokens: 0,
        vision_images: 0,
        usage_cost_micro_usd: 0,
        usage_billing: String::new(),
    }
}

#[test]
fn text_after_a_tool_call_starts_a_new_paragraph() {
    let br = |content: &str, text: &str| paragraph_break(content, text.to_owned());
    assert_eq!(br("in the plan.", "Step 0"), "\n\nStep 0");
    assert_eq!(br("", "Step 0"), "Step 0");
    assert_eq!(br("done.\n\n", "Next"), "Next");
    assert_eq!(br("done.\n", "Next"), "\nNext");
    assert_eq!(br("done.", "\n\nNext"), "\n\nNext");
    assert_eq!(br("done.\n", "\nNext"), "\nNext");
}

#[test]
fn tool_lines_are_compact_labels_not_raw_json() {
    let mut call = delta("t1", Some("line one\nline two"), false);
    call.name = "Bash".to_owned();
    call.arguments = json!({"command": "ls -la", "description": "List files"}).to_string();
    assert_eq!(tool_call_line(&call), "\n▸ Bash: List files\n");
    call.arguments = "{}".to_owned();
    call.failed = true;
    assert_eq!(tool_call_line(&call), "\n▸ Bash (failed)\n");
    call.arguments = json!({"command": "x".repeat(100)}).to_string();
    assert!(tool_call_line(&call).contains(&format!("{}…", "x".repeat(80))));
}

#[test]
fn section_output_is_the_answer_text_or_a_tool_count() {
    let mut gen = live_gen();
    gen.completed_tool_calls = vec![delta("a", Some("ok"), false), delta("b", Some("ok"), false)];
    assert_eq!(
        section_output(&gen),
        "_No final summary was written. Tools used: read_file ×2._"
    );
    gen.content = "Edited mesa.css.".to_owned();
    assert_eq!(section_output(&gen), "Edited mesa.css.");
    assert_eq!(section_output(&live_gen()), "");
}

fn live_gen() -> LiveGen {
    LiveGen {
        generation_id: 0,
        session_id: "s1".to_owned(),
        provider_id: "anthropic".to_owned(),
        model_id: "claude-test".to_owned(),
        prompt_hint: String::new(),
        checkpoint: None,
        section_run_id: None,
        section_attempt: 0,
        table_run_id: None,
        content: String::new(),
        thinking: String::new(),
        current_iter_thinking: String::new(),
        tool_since_text: false,
        pending_stream: Vec::new(),
        completed_tool_calls: Vec::new(),
        trace_iterations: Vec::new(),
        trace_current: None,
        tool_capped: false,
        pilot_left_mesa: false,
        token: tokio_util::sync::CancellationToken::new(),
        input_tokens: None,
        output_tokens: None,
        cached_input_tokens: 0,
        thinking_tokens: 0,
        vision_images: 0,
        last_checkpoint: tokio::time::Instant::now(),
        dirty: false,
    }
}

#[test]
fn traced_reply_expands_to_alternating_tool_turns_then_final_text() {
    let message = assistant(
        "done",
        "reasoning stays out",
        vec![
            delta("c1", Some("hi"), false),
            delta("c2", Some("boom"), true),
        ],
    );
    let turns = expand_history_message(message);
    assert_eq!(turns.len(), 3);
    assert_eq!(turns[0].role, MessageRole::Assistant);
    assert_eq!(turns[0].tool_calls.len(), 2);
    assert_eq!(
        turns[0].tool_calls[0].arguments,
        json!({ "path": "hello.txt" })
    );
    assert_eq!(turns[1].role, MessageRole::User);
    assert_eq!(turns[1].tool_results.len(), 2);
    assert_eq!(turns[1].tool_results[0].content, "hi");
    assert!(!turns[1].tool_results[0].is_error);
    assert!(turns[1].tool_results[1].is_error);
    assert_eq!(turns[2].role, MessageRole::Assistant);
    assert_eq!(turns[2].content, "done");
}

#[test]
fn cancelled_tool_only_reply_never_leaves_adjacent_user_turns_after_normalize() {
    // Root cause: a cancelled tool turn persists empty final text. The
    // old expansion replayed that as a blank assistant turn, which
    // `normalize_turns` drops (blank + no tool data), leaving the
    // tool-result User turn directly before the next User turn — the
    // alternating-role Anthropic 400. The placeholder must keep an
    // assistant turn between them.
    let message = assistant("", "", vec![delta("c1", Some("hi"), false)]);
    let mut turns = expand_history_message(message);
    turns.push(crate::provider::ChatTurn::new(MessageRole::User, "next"));
    let normalized = crate::provider::normalize_turns(turns);
    // normalize_turns drops leading assistant turns, so the
    // assistant(tool_calls) replay turn goes away; the tool-result User,
    // placeholder Assistant and next User must remain in alternation.
    assert_eq!(normalized.len(), 3);
    assert_eq!(normalized[0].role, MessageRole::User);
    assert!(!normalized[0].tool_results.is_empty());
    assert_eq!(normalized[1].role, MessageRole::Assistant);
    assert_eq!(normalized[1].content, "[Turn stopped before final reply]");
    assert_eq!(normalized[2].role, MessageRole::User);
    assert_eq!(normalized[2].content, "next");
    for pair in normalized.windows(2) {
        assert!(
            !(pair[0].role == MessageRole::User && pair[1].role == MessageRole::User),
            "adjacent user turns: {:?} then {:?}",
            pair[0].content,
            pair[1].content
        );
    }
}

#[test]
fn legacy_thinking_digest_still_expands_without_a_trace() {
    let message = assistant("final", "reason\n▸ read_file {} → hi", Vec::new());
    let turns = expand_history_message(message);
    assert_eq!(turns.len(), 1);
    assert!(turns[0].content.starts_with("final"));
    assert!(turns[0].content.contains("▸ read_file"));
    assert!(turns[0].tool_calls.is_empty());
}

#[test]
fn trace_groups_iterations_and_synthesizes_interrupted_results() {
    let mut gen = live_gen();
    begin_trace_iteration(&mut gen, "checking".to_owned());
    record_trace_tool_call(&mut gen, &delta("c1", None, false));
    record_trace_tool_call(&mut gen, &delta("c1", Some("hi"), false));
    begin_trace_iteration(&mut gen, "again".to_owned());
    // Cancelled mid-tool: a running call with no result.
    record_trace_tool_call(&mut gen, &delta("c2", None, false));
    let parsed: Vec<ToolTraceIteration> =
        serde_json::from_str(&finish_trace_json(&gen, None)).unwrap();
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].text, "checking");
    assert_eq!(parsed[0].results[0].content, "hi");
    assert!(!parsed[0].results[0].is_error);
    assert_eq!(parsed[1].text, "again");
    assert!(parsed[1].results[0].is_error);
    assert!(parsed[1].results[0].content.contains("interrupted"));
}

#[test]
fn finish_trace_json_scrubs_the_vault_token_from_results() {
    // Defense in depth: even if a result echoed the injected token
    // past execution-time redaction, the persisted trace must not
    // contain it (it would replay to the provider verbatim).
    let mut gen = live_gen();
    begin_trace_iteration(&mut gen, "run".to_owned());
    record_trace_tool_call(&mut gen, &delta("c1", Some("env GH_TOKEN=ghp_x"), false));
    let json = finish_trace_json(&gen, Some("ghp_x"));
    assert!(!json.contains("ghp_x"), "{json}");
    assert!(json.contains("***"), "{json}");
}

#[test]
fn usage_accumulates_across_tool_loop_iterations() {
    // Each iteration reports its own request totals; the turn ledger
    // must sum them instead of keeping only the final iteration.
    let mut gen = live_gen();
    accumulate_usage(&mut gen, Some(120), Some(45), 30, 4);
    accumulate_usage(&mut gen, Some(300), Some(60), 200, 9);
    accumulate_usage(&mut gen, None, Some(10), 0, 0);
    assert_eq!(gen.input_tokens, Some(420));
    assert_eq!(gen.output_tokens, Some(115));
    assert_eq!(gen.cached_input_tokens, 230);
    assert_eq!(gen.thinking_tokens, 13);
}

#[test]
fn trace_result_cap_keeps_head_and_tail_within_six_kib() {
    assert_eq!(cap_trace_result("short"), "short");
    let long = format!("{}TAIL", "a".repeat(7_000));
    let capped = cap_trace_result(&long);
    assert!(capped.len() <= 6 * 1024, "len {}", capped.len());
    assert!(capped.starts_with('a'));
    assert!(capped.ends_with("TAIL"));
    assert!(capped.contains("lines total"), "{capped}");
}
