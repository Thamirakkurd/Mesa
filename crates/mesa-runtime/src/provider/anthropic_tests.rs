use super::{
    anthropic_model_supports_thinking, AnthropicAdapter, AnthropicParser, BUDGET_HIGH, HEADROOM,
};
use crate::provider::{
    ChatTurn, GenerationRequest, ParsedToolCall, ProviderAdapter, SseEvent, StreamEvent,
    StreamParser, ThinkingBlock,
};
use mesa_core::{MessageRole, ThinkingLevel};

fn request(thinking: ThinkingLevel) -> GenerationRequest {
    GenerationRequest {
        provider_id: "anthropic".to_owned(),
        base_url: "https://api.anthropic.test".to_owned(),
        api_key: "sk-test".to_owned(),
        model: "claude-test".to_owned(),
        thinking,
        turns: vec![
            ChatTurn::new(MessageRole::User, "hello"),
            ChatTurn::new(MessageRole::Assistant, "hi"),
        ],
        session_id: "session-1".to_owned(),
        extra_headers: Vec::new(),
        attachments: Vec::new(),
        tool_set: None,
        auto_continue_limit: crate::provider::tool_loop::DEFAULT_AUTO_CONTINUE_LIMIT,
        quota: mesa_proto::QuotaSettings::default(),
    }
}

fn ev(name: &str, data: &str) -> SseEvent {
    SseEvent {
        event: name.to_owned(),
        data: data.to_owned(),
    }
}

#[test]
fn builds_a_messages_request() {
    let req = request(ThinkingLevel::Off);
    let spec = AnthropicAdapter
        .build_request(&req)
        .expect("request builds");
    assert_eq!(spec.url, "https://api.anthropic.test/v1/messages");
    assert_eq!(spec.headers[0], ("x-api-key".to_owned(), req.api_key));
    assert_eq!(
        spec.headers[1],
        ("anthropic-version".to_owned(), "2023-06-01".to_owned())
    );
    assert_eq!(spec.body["model"], "claude-test");
    assert_eq!(spec.body["max_tokens"], HEADROOM);
    assert_eq!(spec.body["stream"], true);
    assert!(spec.body.get("thinking").is_none());
    assert!(spec.body.get("temperature").is_none());
    assert_eq!(spec.body["messages"][0]["role"], "user");
    assert_eq!(spec.body["messages"][1]["role"], "assistant");
}

#[test]
fn folds_system_turns_and_avoids_double_v1() {
    let mut req = request(ThinkingLevel::High);
    req.base_url = "https://api.anthropic.test/v1/".to_owned();
    req.turns = vec![
        ChatTurn::new(MessageRole::System, "one"),
        ChatTurn::new(MessageRole::System, "two"),
        ChatTurn::new(MessageRole::User, "hi"),
    ];
    let spec = AnthropicAdapter
        .build_request(&req)
        .expect("request builds");
    assert_eq!(spec.url, "https://api.anthropic.test/v1/messages");
    // The folded system text rides one cacheable text block.
    assert_eq!(spec.body["system"][0]["text"], "one\n\ntwo");
    assert_eq!(spec.body["system"][0]["cache_control"]["type"], "ephemeral");
    assert_eq!(spec.body["thinking"]["type"], "enabled");
    assert_eq!(spec.body["thinking"]["budget_tokens"], BUDGET_HIGH);
    assert_eq!(spec.body["max_tokens"], BUDGET_HIGH + HEADROOM);
    assert_eq!(spec.body["messages"].as_array().map(Vec::len), Some(1));
}

#[test]
fn max_tokens_uses_the_gated_budget_and_the_model_ceiling() {
    // Thinking requested on a model that cannot think: plain headroom.
    let mut req = request(ThinkingLevel::XHigh);
    req.model = "claude-3-5-sonnet-20241022".to_owned();
    let spec = AnthropicAdapter
        .build_request(&req)
        .expect("request builds");
    assert!(spec.body.get("thinking").is_none());
    assert_eq!(spec.body["max_tokens"], HEADROOM);
    assert!(spec.body["max_tokens"].as_u64() <= Some(8192));

    // Thinking enabled on a 32K-output model clamps budget and max.
    let mut req = request(ThinkingLevel::XHigh);
    req.model = "claude-opus-4-20250514".to_owned();
    let spec = AnthropicAdapter
        .build_request(&req)
        .expect("request builds");
    let max = spec.body["max_tokens"].as_u64().expect("max_tokens");
    let budget = spec.body["thinking"]["budget_tokens"]
        .as_u64()
        .expect("budget");
    assert!(max <= 32_000, "{max}");
    assert!(budget < max, "{budget} < {max}");
}

#[test]
fn maps_every_thinking_budget() {
    for (level, budget, max) in [
        (ThinkingLevel::Low, 2048, 10240),
        (ThinkingLevel::Medium, 8192, 16384),
        (ThinkingLevel::High, 24576, 32768),
        (ThinkingLevel::XHigh, 49152, 57344),
    ] {
        let spec = AnthropicAdapter
            .build_request(&request(level))
            .expect("request builds");
        assert_eq!(spec.body["thinking"]["budget_tokens"], budget);
        assert_eq!(spec.body["max_tokens"], max);
    }
}

#[test]
fn parses_text_thinking_usage_and_done() {
    let mut parser = AnthropicParser::default();
    let mut out = Vec::new();
    for (name, data) in [
        (
            "message_start",
            r#"{"type":"message_start","message":{"usage":{"input_tokens":12,"output_tokens":1}}}"#,
        ),
        (
            "content_block_delta",
            r#"{"type":"content_block_delta","delta":{"type":"text_delta","text":"Hello"}}"#,
        ),
        (
            "content_block_delta",
            r#"{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"Plan"}}"#,
        ),
        (
            "content_block_delta",
            r#"{"type":"content_block_delta","delta":{"type":"signature_delta","signature":"x"}}"#,
        ),
        (
            "content_block_delta",
            r#"{"delta":{"type":"text_delta","text":"!"}}"#,
        ),
        (
            "message_delta",
            r#"{"type":"message_delta","usage":{"output_tokens":9}}"#,
        ),
        ("message_stop", r#"{"type":"message_stop"}"#),
    ] {
        out.extend(parser.on_event(&ev(name, data)));
    }
    assert_eq!(
        out,
        vec![
            StreamEvent::Usage {
                input_tokens: Some(12),
                output_tokens: Some(1),
                cached_input_tokens: 0,
                thinking_tokens: 0,
            },
            StreamEvent::Text("Hello".to_owned()),
            StreamEvent::Thinking("Plan".to_owned()),
            StreamEvent::Text("!".to_owned()),
            StreamEvent::Usage {
                input_tokens: None,
                output_tokens: Some(9),
                cached_input_tokens: 0,
                thinking_tokens: 0,
            },
            StreamEvent::Done,
        ]
    );
}

#[test]
fn parses_tool_use_blocks_from_fragments() {
    let mut parser = AnthropicParser::default();
    let events = [
        (
            "content_block_start",
            r#"{"type":"content_block_start","content_block":{"type":"tool_use","id":"toolu_1","name":"list_dir","input":{}}}"#,
        ),
        (
            "content_block_delta",
            r#"{"type":"content_block_delta","delta":{"type":"input_json_delta","partial_json":"{\"path\":"}}"#,
        ),
        (
            "content_block_delta",
            r#"{"type":"content_block_delta","delta":{"type":"input_json_delta","partial_json":"\"src\"}"}}"#,
        ),
        ("content_block_stop", r#"{"type":"content_block_stop"}"#),
        ("content_block_stop", r#"{"type":"content_block_stop"}"#),
    ];
    let mut out = Vec::new();
    for (name, data) in events {
        out.extend(parser.on_event(&ev(name, data)));
    }
    assert_eq!(out.len(), 1);
    match &out[0] {
        StreamEvent::ToolCalls(calls) => {
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].id, "toolu_1");
            assert_eq!(calls[0].name, "list_dir");
            assert_eq!(calls[0].arguments["path"], "src");
        }
        other => panic!("expected ToolCalls, got {other:?}"),
    }
}

#[test]
fn builds_tool_request_and_renders_tool_results() {
    use crate::provider::{tools::ToolSet, ParsedToolCall, ToolResultData};
    let mut req = request(ThinkingLevel::High);
    req.tool_set = Some(ToolSet::read_only());

    let mut assistant = ChatTurn::new(MessageRole::Assistant, "checking");
    assistant.tool_calls = vec![ParsedToolCall {
        id: "toolu_1".to_owned(),
        name: "list_dir".to_owned(),
        arguments: serde_json::json!({ "path": "src" }),
        thought_signature: None,
    }];
    let mut results = ChatTurn::new(MessageRole::User, "");
    results.tool_results = vec![ToolResultData {
        id: "toolu_1".to_owned(),
        name: "list_dir".to_owned(),
        content: "main.rs".to_owned(),
        is_error: false,
        images: vec![("image/jpeg".to_owned(), "QUJD".to_owned())],
    }];
    req.turns = vec![ChatTurn::new(MessageRole::User, "look"), assistant, results];
    let spec = AnthropicAdapter
        .build_request(&req)
        .expect("request builds");
    let tools = spec.body["tools"].as_array().expect("tools");
    assert_eq!(tools.len(), 6);
    assert_eq!(tools[0]["name"], "list_dir");
    assert_eq!(spec.body["tool_choice"]["type"], "auto");
    // The historical tool-use turn carries no signed thinking blocks
    // (SQLite replay), so extended thinking is omitted for this
    // request instead of breaking the round-trip contract.
    assert!(
        spec.body.get("thinking").is_none(),
        "unsigned tool history must omit thinking: {}",
        spec.body
    );
    assert_eq!(spec.body["messages"][1]["content"][1]["type"], "tool_use");
    assert_eq!(
        spec.body["messages"][1]["content"][1]["input"]["path"],
        "src"
    );
    assert_eq!(
        spec.body["messages"][2]["content"][0]["type"],
        "tool_result"
    );
    // Image-bearing results carry text + base64 image blocks inside the
    // tool_result content; text-only results keep the plain string form.
    let tool_result = &spec.body["messages"][2]["content"][0]["content"];
    assert_eq!(tool_result[0]["type"], "text");
    assert_eq!(tool_result[0]["text"], "main.rs");
    assert_eq!(tool_result[1]["type"], "image");
    assert_eq!(tool_result[1]["source"]["type"], "base64");
    assert_eq!(tool_result[1]["source"]["media_type"], "image/jpeg");
    assert_eq!(tool_result[1]["source"]["data"], "QUJD");
    // No tool set, no tools key (the bannered 400 fallback path).
    let plain = request(ThinkingLevel::Off);
    let spec = AnthropicAdapter
        .build_request(&plain)
        .expect("request builds");
    assert!(spec.body.get("tools").is_none());
}

#[test]
fn thinking_and_tools_round_trip_signed_blocks_first() {
    use crate::provider::{tools::ToolSet, ParsedToolCall, ToolResultData};
    let mut req = request(ThinkingLevel::High);
    req.model = "claude-sonnet-4-5".to_owned();
    req.tool_set = Some(ToolSet::read_only());

    let mut assistant = ChatTurn::new(MessageRole::Assistant, "checking");
    assistant.thinking_blocks = vec![ThinkingBlock {
        thinking: "plan the listing".to_owned(),
        signature: "sig-1".to_owned(),
    }];
    assistant.tool_calls = vec![ParsedToolCall {
        id: "toolu_1".to_owned(),
        name: "list_dir".to_owned(),
        arguments: serde_json::json!({ "path": "src" }),
        thought_signature: None,
    }];
    let mut results = ChatTurn::new(MessageRole::User, "");
    results.tool_results = vec![ToolResultData {
        id: "toolu_1".to_owned(),
        name: "list_dir".to_owned(),
        content: "main.rs".to_owned(),
        is_error: false,
        images: Vec::new(),
    }];
    req.turns = vec![ChatTurn::new(MessageRole::User, "look"), assistant, results];
    let spec = AnthropicAdapter
        .build_request(&req)
        .expect("request builds");
    // Thinking stays enabled alongside tools when the signed blocks
    // the next iteration needs are present.
    assert_eq!(spec.body["thinking"]["type"], "enabled");
    assert_eq!(spec.body["thinking"]["budget_tokens"], BUDGET_HIGH);
    let content = spec.body["messages"][1]["content"]
        .as_array()
        .expect("content");
    let types: Vec<&str> = content
        .iter()
        .map(|block| block["type"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(types, ["thinking", "text", "tool_use"]);
    assert_eq!(content[0]["thinking"], "plan the listing");
    assert_eq!(content[0]["signature"], "sig-1");
    assert_eq!(content[2]["id"], "toolu_1");
}

#[test]
fn parses_signed_thinking_blocks_before_tool_calls() {
    let mut parser = AnthropicParser::default();
    let events = [
        (
            "content_block_start",
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}"#,
        ),
        (
            "content_block_delta",
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Plan"}}"#,
        ),
        (
            "content_block_delta",
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig-9"}}"#,
        ),
        (
            "content_block_stop",
            r#"{"type":"content_block_stop","index":0}"#,
        ),
        (
            "content_block_start",
            r#"{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_1","name":"list_dir","input":{}}}"#,
        ),
        (
            "content_block_delta",
            r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"path\":\"src\"}"}}"#,
        ),
        (
            "content_block_stop",
            r#"{"type":"content_block_stop","index":1}"#,
        ),
    ];
    let mut out = Vec::new();
    for (name, data) in events {
        out.extend(parser.on_event(&ev(name, data)));
    }
    assert_eq!(
        out,
        vec![
            StreamEvent::Thinking("Plan".to_owned()),
            StreamEvent::ThinkingBlocks(vec![ThinkingBlock {
                thinking: "Plan".to_owned(),
                signature: "sig-9".to_owned(),
            }]),
            StreamEvent::ToolCalls(vec![ParsedToolCall {
                id: "toolu_1".to_owned(),
                name: "list_dir".to_owned(),
                arguments: serde_json::json!({ "path": "src" }),
                thought_signature: None,
            }]),
        ]
    );
}

#[test]
fn thinking_model_gate_matches_anthropic_families() {
    for model in [
        "claude-3-7-sonnet-latest",
        "claude-sonnet-4-5",
        "claude-opus-4-1-20250805",
        "claude-haiku-4-5",
        "claude-opus-5-5",
        "anthropic/claude-sonnet-4.5",
    ] {
        assert!(
            anthropic_model_supports_thinking(model),
            "{model} should support thinking"
        );
    }
    for model in [
        "claude-3-5-sonnet-20241022",
        "claude-3-5-haiku-20241022",
        "claude-3-opus-20240229",
        "claude-3-haiku-20240307",
        "claude-haiku-3-5",
    ] {
        assert!(
            !anthropic_model_supports_thinking(model),
            "{model} must not be offered thinking"
        );
    }
    // A known-unsupported model never receives the parameter, even
    // with no tools in play.
    let mut req = request(ThinkingLevel::High);
    req.model = "claude-3-5-sonnet-20241022".to_owned();
    let spec = AnthropicAdapter
        .build_request(&req)
        .expect("request builds");
    assert!(spec.body.get("thinking").is_none());
}

#[test]
fn cache_breakpoints_follow_the_quota_toggle() {
    use crate::provider::tools::ToolSet;
    let mut req = request(ThinkingLevel::Off);
    req.turns = vec![
        ChatTurn::new(MessageRole::System, "sys"),
        ChatTurn::new(MessageRole::User, "hi"),
    ];
    req.tool_set = Some(ToolSet::read_only());

    let spec = AnthropicAdapter
        .build_request(&req)
        .expect("request builds");
    let marks = spec.body.to_string().matches("cache_control").count();
    assert_eq!(marks, 3, "{}", spec.body);
    assert!(marks <= 4);
    req.quota.cache_breakpoints = false;
    let spec = AnthropicAdapter
        .build_request(&req)
        .expect("request builds");
    assert_eq!(spec.body.to_string().matches("cache_control").count(), 0);
    assert_eq!(spec.body["system"], "sys");
}

#[test]
fn parses_error_and_ignores_ping_and_junk() {
    let mut parser = AnthropicParser::default();
    let ping = r#"{"type":"ping"}"#;
    assert!(parser.on_event(&ev("ping", ping)).is_empty());
    assert!(parser.on_event(&ev("message", "not json")).is_empty());
    assert_eq!(
        parser.on_event(&ev(
            "error",
            r#"{"type":"error","error":{"message":"rate limited"}}"#
        )),
        vec![StreamEvent::Error("rate limited".to_owned())]
    );
}

#[test]
fn message_delta_stop_reason_surfaces_as_finish_reason() {
    let mut parser = AnthropicParser::default();
    let data = r#"{"type":"message_delta","delta":{"stop_reason":"max_tokens"},"usage":{"output_tokens":42}}"#;
    assert_eq!(
        parser.on_event(&ev("message_delta", data)),
        vec![
            StreamEvent::Usage {
                input_tokens: None,
                output_tokens: Some(42),
                cached_input_tokens: 0,
                thinking_tokens: 0,
            },
            StreamEvent::FinishReason("max_tokens".to_owned()),
        ]
    );
}

#[test]
fn anthropic_usage_totals_cache_reads_and_creations() {
    let mut parser = AnthropicParser::default();
    let data = r#"{"type":"message_start","message":{"usage":{"input_tokens":10,"cache_read_input_tokens":5,"cache_creation_input_tokens":2,"output_tokens":1}}}"#;
    assert_eq!(
        parser.on_event(&ev("message_start", data)),
        vec![StreamEvent::Usage {
            input_tokens: Some(17),
            output_tokens: Some(1),
            cached_input_tokens: 5,
            thinking_tokens: 0,
        }]
    );
}

#[test]
fn unsigned_historical_tool_turns_flatten_and_keep_thinking_enabled() {
    use crate::provider::{tools::ToolSet, ToolResultData};
    let mut req = request(ThinkingLevel::High);
    req.model = "claude-sonnet-4-5".to_owned();
    req.tool_set = Some(ToolSet::read_only());

    let mut old_assistant = ChatTurn::new(MessageRole::Assistant, "checking");
    old_assistant.tool_calls = vec![ParsedToolCall {
        id: "toolu_old".to_owned(),
        name: "list_dir".to_owned(),
        arguments: serde_json::json!({ "path": "src" }),
        thought_signature: None,
    }];
    let mut old_results = ChatTurn::new(MessageRole::User, "");
    old_results.tool_results = vec![ToolResultData {
        id: "toolu_old".to_owned(),
        name: "list_dir".to_owned(),
        content: "main.rs".to_owned(),
        is_error: false,
        images: Vec::new(),
    }];
    req.turns = vec![
        ChatTurn::new(MessageRole::User, "first question"),
        old_assistant,
        old_results,
        ChatTurn::new(MessageRole::User, "follow-up question"),
    ];
    let spec = AnthropicAdapter
        .build_request(&req)
        .expect("request builds");
    assert_eq!(spec.body["thinking"]["type"], "enabled");
    assert_eq!(spec.body["thinking"]["budget_tokens"], BUDGET_HIGH);
    let messages = spec.body["messages"].as_array().expect("messages");
    // Flattened tool_result (user) + follow-up (user) merge cleanly,
    // keeping strictly alternating user / assistant / user roles.
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[0]["role"], "user");
    assert_eq!(messages[1]["role"], "assistant");
    assert!(messages[1]["content"]
        .as_str()
        .is_some_and(|s| s.contains("[tool_call: list_dir")));
    assert_eq!(messages[2]["role"], "user");
    let merged = messages[2]["content"]
        .as_str()
        .or_else(|| messages[2]["content"][0]["text"].as_str())
        .expect("merged user text");
    assert!(merged.contains("[tool_result list_dir (ok): main.rs]"));
    assert!(merged.contains("follow-up question"));
}

#[test]
fn unsigned_live_tool_turn_after_latest_user_still_omits_thinking() {
    use crate::provider::{tools::ToolSet, ToolResultData};
    let mut req = request(ThinkingLevel::High);
    req.model = "claude-sonnet-4-5".to_owned();
    req.tool_set = Some(ToolSet::read_only());

    let mut live_assistant = ChatTurn::new(MessageRole::Assistant, "");
    live_assistant.tool_calls = vec![ParsedToolCall {
        id: "toolu_live".to_owned(),
        name: "list_dir".to_owned(),
        arguments: serde_json::json!({ "path": "." }),
        thought_signature: None,
    }];
    let mut live_results = ChatTurn::new(MessageRole::User, "");
    live_results.tool_results = vec![ToolResultData {
        id: "toolu_live".to_owned(),
        name: "list_dir".to_owned(),
        content: "Cargo.toml".to_owned(),
        is_error: false,
        images: Vec::new(),
    }];
    req.turns = vec![
        ChatTurn::new(MessageRole::User, "check root"),
        live_assistant,
        live_results,
    ];
    let spec = AnthropicAdapter
        .build_request(&req)
        .expect("request builds");
    assert!(spec.body.get("thinking").is_none());
}
