//! OpenCode Go protocol routing and gateway header attachment.
//!
//! OpenCode exposes both an OpenAI-compatible and an Anthropic-compatible
//! endpoint from one base URL. The model id decides which one is used. Every
//! request to an `opencode.ai` host — preset or Custom — carries a stable
//! session id derived from Mesa's SQLite session id, plus the pinned UA.

use sha2::{Digest, Sha256};

use super::{
    adapter_for, AnthropicAdapter, Dialect, GenerationRequest, HttpRequestSpec,
    OpenAiCompatibleAdapter, ProviderAdapter, OPENCODE_ANTHROPIC_MODELS,
};

/// Protocol chosen for one generation request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    Anthropic,
    OpenAi,
    Gemini,
}

/// Strip any trailing `/` and `/v1` suffix from an OpenCode Go base URL.
///
/// Users paste one of `https://opencode.ai/zen/go`, `.../zen/go/v1`,
/// `https://opencode.ai/inference/go/openai` or `.../openai/v1`, with or
/// without a trailing slash. Normalising here prevents double `/v1/v1`.
pub fn opencode_base(base_url: &str) -> String {
    let mut base = base_url.trim().to_owned();
    loop {
        if base.ends_with('/') {
            base.pop();
            continue;
        }
        if base.ends_with("/v1") {
            base.truncate(base.len() - 3);
            continue;
        }
        break;
    }
    base
}

/// Pick OpenCode's protocol from a model id. Unknown models use OpenAI.
pub fn opencode_route(model: &str) -> Route {
    let model = model.trim();
    if OPENCODE_ANTHROPIC_MODELS.contains(&model) || model.starts_with("minimax") {
        Route::Anthropic
    } else {
        Route::OpenAi
    }
}

/// Select the adapter and (possibly rewritten) request for one turn.
///
/// All non-OpenCode providers defer to [`adapter_for`]. For OpenCode the
/// Anthropic route keeps the base unchanged (the adapter appends `v1/messages`)
/// while the OpenAI route gains `/v1` (the adapter appends `chat/completions`).
pub fn resolve_adapter(
    req: &GenerationRequest,
) -> Option<(Box<dyn ProviderAdapter>, GenerationRequest)> {
    if req.provider_id == mesa_proto::LOCAL_GGUF_PROVIDER_ID {
        // The managed `llama-server` is loopback-only and keyless: pin the
        // base URL and drop any stray key so a stale provider row can never
        // point a local turn at a remote endpoint.
        let mut routed = req.clone();
        routed.base_url = mesa_proto::LOCAL_LLM_BASE_URL.to_owned();
        routed.api_key.clear();
        routed.extra_headers.clear();
        return Some((Box::new(OpenAiCompatibleAdapter), routed));
    }
    if req.provider_id != "opencode" {
        return adapter_for(&req.provider_id).map(|adapter| (adapter, req.clone()));
    }
    let base = opencode_base(&req.base_url);
    let mut routed = req.clone();
    match opencode_route(&req.model) {
        Route::Anthropic => {
            routed.base_url = base;
            Some((Box::new(AnthropicAdapter), routed))
        }
        Route::OpenAi | Route::Gemini => {
            routed.base_url = format!("{base}/v1");
            Some((Box::new(OpenAiCompatibleAdapter), routed))
        }
    }
}

/// Wire dialect whose tool schema shape `req` must use.
///
/// Mirrors [`resolve_adapter`]: OpenCode models split by [`opencode_route`]
/// (its OpenAI route also covers OpenRouter-style deployments), Anthropic
/// stays Anthropic, Gemini stays Gemini, and every other compatible
/// endpoint (OpenAI, Custom) uses the OpenAI shape.
pub fn dialect_for(req: &GenerationRequest) -> Dialect {
    match req.provider_id.as_str() {
        "anthropic" => Dialect::Anthropic,
        "gemini" => Dialect::Gemini,
        "opencode" => match opencode_route(&req.model) {
            Route::Anthropic => Dialect::Anthropic,
            Route::OpenAi | Route::Gemini => Dialect::OpenAi,
        },
        _ => Dialect::OpenAi,
    }
}

/// True for the gateway host itself or any subdomain of it.
pub fn is_opencode_host(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    matches!(
        parsed.host_str(),
        Some(host) if host == "opencode.ai" || host.ends_with(".opencode.ai")
    )
}

/// Deterministic UUID v4-shaped session id for the OpenCode gateway header.
///
/// The id is derived only from Mesa's session id, so every turn in a
/// conversation shares it, and no random state can break resumed generations.
pub fn opencode_session_uuid(session_id: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"mesa-opencode-session:");
    hasher.update(session_id.as_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x80;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// Append caller headers, then force gateway headers on `opencode.ai` hosts.
pub fn apply_gateway_headers(spec: &mut HttpRequestSpec, req: &GenerationRequest) {
    for (name, value) in &req.extra_headers {
        spec.headers.push((name.clone(), value.clone()));
    }
    if !is_opencode_host(&spec.url) {
        return;
    }
    spec.headers.retain(|(name, _)| {
        !name.eq_ignore_ascii_case("user-agent") && !name.eq_ignore_ascii_case("x-opencode-session")
    });
    spec.headers.push((
        "x-opencode-session".to_owned(),
        opencode_session_uuid(&req.session_id),
    ));
    spec.headers
        .push(("user-agent".to_owned(), "mesa-android/0.1".to_owned()));
    let has_auth = spec
        .headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("authorization"));
    if req.provider_id == "opencode" && !req.api_key.is_empty() && !has_auth {
        spec.headers.push((
            "authorization".to_owned(),
            format!("Bearer {}", req.api_key),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::{
        dialect_for, is_opencode_host, opencode_base, opencode_route, opencode_session_uuid,
        resolve_adapter, Route,
    };
    use crate::provider::tools::ToolSet;
    use crate::provider::{
        apply_gateway_headers, ChatTurn, Dialect, GenerationRequest, HttpRequestSpec,
        ParsedToolCall, ToolResultData,
    };
    use mesa_core::{MessageRole, ThinkingLevel};
    use mesa_proto::{effort_support, EffortSupport};

    /// The full offline sample. It is test input only: it is not a catalog,
    /// and the app offers none of these ids as available or verified.
    const SAMPLE: [&str; 37] = [
        "beam-contributor",
        "claude-haiku-5-5",
        "deepseek-v4-pro",
        "deepseek-v4.1-flash",
        "gemini-4-argon",
        "gemini-decision-1",
        "gemini-embedding-2",
        "glm-5.3",
        "glm-5.3-flash",
        "glm-5.4",
        "gpt-5.6-luna",
        "gpt-6-luna",
        "gpt-6-luna-decision",
        "grok-4.7",
        "hy4",
        "hy4-flash",
        "iceman-contributor-free",
        "jev-1.14",
        "kimi-k3",
        "kimi-k3.1-pro",
        "longcat-2.5",
        "mimo-v2.6-flash",
        "mimo-v2.6-pro",
        "minimax-m3",
        "minimax-m3.1-flash",
        "minimax-m4",
        "muse-ember-1.1-free",
        "muse-spark-1.2-contributor",
        "muse-spark-1.3-contributor",
        "qwen3-embedding-8b",
        "qwen3.7-plus",
        "qwen3.8-flash",
        "qwen3.8-max",
        "qwen4-max",
        "step-5",
        "subq-savant-1.4-free",
        "text-embedding-3-small",
    ];

    /// The second request of a tool loop: the user asked, the model called
    /// `read_file`, and the result is back.
    fn tool_round_trip(mut req: GenerationRequest) -> GenerationRequest {
        req.tool_set = Some(ToolSet::read_only());
        let mut assistant = ChatTurn::new(MessageRole::Assistant, "");
        assistant.tool_calls = vec![ParsedToolCall {
            id: "call_1".to_owned(),
            name: "read_file".to_owned(),
            arguments: serde_json::json!({ "path": "a.txt" }),
            thought_signature: None,
        }];
        let mut results = ChatTurn::new(MessageRole::User, "");
        results.tool_results = vec![ToolResultData {
            id: "call_1".to_owned(),
            name: "read_file".to_owned(),
            content: "file body".to_owned(),
            is_error: false,
            images: Vec::new(),
        }];
        req.turns = vec![
            ChatTurn::new(MessageRole::User, "read it"),
            assistant,
            results,
        ];
        req
    }

    fn build(req: &GenerationRequest) -> HttpRequestSpec {
        let (adapter, routed) = resolve_adapter(req).expect("adapter");
        adapter.build_request(&routed).expect("spec")
    }

    fn request(provider_id: &str, base_url: &str, model: &str) -> GenerationRequest {
        GenerationRequest {
            provider_id: provider_id.to_owned(),
            base_url: base_url.to_owned(),
            api_key: "gateway-key".to_owned(),
            model: model.to_owned(),
            thinking: ThinkingLevel::Off,
            turns: vec![ChatTurn::new(MessageRole::User, "hello")],
            session_id: "ses-123".to_owned(),
            extra_headers: Vec::new(),
            attachments: Vec::new(),
            tool_set: None,
            auto_continue_limit: crate::provider::tool_loop::DEFAULT_AUTO_CONTINUE_LIMIT,
            quota: mesa_proto::QuotaSettings::default(),
        }
    }

    fn header<'a>(spec: &'a crate::provider::HttpRequestSpec, name: &str) -> Option<&'a str> {
        spec.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    #[test]
    fn session_uuid_is_stable_and_well_shaped() {
        let first = opencode_session_uuid("ses-123");
        assert_eq!(first, opencode_session_uuid("ses-123"));
        assert_ne!(first, opencode_session_uuid("ses-456"));
        let parts: Vec<_> = first.split('-').collect();
        assert_eq!(
            parts.iter().copied().map(str::len).collect::<Vec<_>>(),
            vec![8, 4, 4, 4, 12]
        );
        assert!(first.chars().all(|c| c.is_ascii_hexdigit() || c == '-'));
        assert_eq!(&first[14..15], "8");
        assert!(matches!(first.as_bytes()[19], b'8' | b'9' | b'a' | b'b'));
    }

    #[test]
    fn normalizes_every_opencode_base_shape() {
        let bases = [
            "https://opencode.ai/zen/go",
            "https://opencode.ai/zen/go/v1",
            "https://opencode.ai/inference/go/openai",
            "https://opencode.ai/inference/go/openai/v1",
        ];
        for base in bases {
            let normalized = opencode_base(base);
            assert!(normalized.ends_with("/go") || normalized.ends_with("/openai"));
            assert!(!normalized.ends_with("/v1"));
            let with_slash = format!("{base}/");
            assert_eq!(opencode_base(&with_slash), normalized);
        }
        assert_eq!(
            opencode_base(" https://opencode.ai/zen/go/v1/ "),
            "https://opencode.ai/zen/go"
        );
    }

    #[test]
    fn builds_single_v1_urls_from_every_base_shape() {
        let bases = [
            "https://opencode.ai/zen/go",
            "https://opencode.ai/zen/go/v1",
            "https://opencode.ai/zen/go/v1/",
            "https://opencode.ai/inference/go/openai",
            "https://opencode.ai/inference/go/openai/v1",
            "https://opencode.ai/inference/go/openai/v1/",
        ];
        for base in bases {
            let openai = request("opencode", base, "deepseek-v4.1-flash");
            let (adapter, routed) = resolve_adapter(&openai).expect("adapter");
            let spec = adapter.build_request(&routed).expect("spec");
            assert!(!spec.url.contains("/v1/v1"), "{}", spec.url);
            assert!(spec.url.ends_with("/v1/chat/completions"), "{}", spec.url);

            let anthropic = request("opencode", base, "minimax-m3");
            let (adapter, routed) = resolve_adapter(&anthropic).expect("adapter");
            let spec = adapter.build_request(&routed).expect("spec");
            assert!(!spec.url.contains("/v1/v1"), "{}", spec.url);
            assert!(spec.url.ends_with("/v1/messages"), "{}", spec.url);
        }
    }

    #[test]
    fn dialect_follows_provider_and_opencode_route() {
        assert_eq!(
            dialect_for(&request(
                "anthropic",
                "https://api.anthropic.test",
                "claude-test"
            )),
            Dialect::Anthropic
        );
        assert_eq!(
            dialect_for(&request(
                "gemini",
                "https://generativelanguage.googleapis.com",
                "g"
            )),
            Dialect::Gemini
        );
        assert_eq!(
            dialect_for(&request("openai", "https://api.openai.test/v1", "gpt-test")),
            Dialect::OpenAi
        );
        assert_eq!(
            dialect_for(&request(
                "custom",
                "https://openrouter.ai/api/v1",
                "any-model"
            )),
            Dialect::OpenAi
        );
        assert_eq!(
            dialect_for(&request(
                "opencode",
                "https://opencode.ai/zen/go",
                "minimax-m3"
            )),
            Dialect::Anthropic
        );
        assert_eq!(
            dialect_for(&request(
                "opencode",
                "https://opencode.ai/zen/go",
                "deepseek-v4.1-flash"
            )),
            Dialect::OpenAi
        );
    }

    #[test]
    fn routes_models_to_the_matching_protocol() {
        assert_eq!(opencode_route("minimax-m3"), Route::Anthropic);
        assert_eq!(opencode_route("qwen3.7-plus"), Route::Anthropic);
        assert_eq!(opencode_route("deepseek-v4.1-flash"), Route::OpenAi);
        assert_eq!(opencode_route("qwen4-max"), Route::OpenAi);
    }

    #[test]
    fn openai_route_carries_gateway_headers() {
        let req = request(
            "opencode",
            "https://opencode.ai/zen/go",
            "deepseek-v4.1-flash",
        );
        let (adapter, routed) = resolve_adapter(&req).expect("adapter");
        let mut spec = adapter.build_request(&routed).expect("spec");
        apply_gateway_headers(&mut spec, &req);
        assert!(
            spec.url.ends_with("/zen/go/v1/chat/completions"),
            "{}",
            spec.url
        );
        assert_eq!(
            header(&spec, "x-opencode-session"),
            Some(opencode_session_uuid("ses-123").as_str())
        );
        assert_eq!(header(&spec, "user-agent"), Some("mesa-android/0.1"));
    }

    #[test]
    fn anthropic_route_carries_gateway_headers_and_bearer() {
        let req = request("opencode", "https://opencode.ai/zen/go", "minimax-m3");
        let (adapter, routed) = resolve_adapter(&req).expect("adapter");
        let mut spec = adapter.build_request(&routed).expect("spec");
        apply_gateway_headers(&mut spec, &req);
        assert!(spec.url.ends_with("/zen/go/v1/messages"), "{}", spec.url);
        assert_eq!(
            header(&spec, "x-opencode-session"),
            Some(opencode_session_uuid("ses-123").as_str())
        );
        assert_eq!(header(&spec, "user-agent"), Some("mesa-android/0.1"));
        assert_eq!(header(&spec, "authorization"), Some("Bearer gateway-key"));
    }

    #[test]
    fn custom_endpoint_on_the_gateway_gets_headers() {
        let req = request("custom", "https://opencode.ai/zen/go/v1", "any-model");
        let (adapter, routed) = resolve_adapter(&req).expect("adapter");
        let mut spec = adapter.build_request(&routed).expect("spec");
        apply_gateway_headers(&mut spec, &req);
        assert_eq!(header(&spec, "user-agent"), Some("mesa-android/0.1"));
        assert_eq!(
            header(&spec, "x-opencode-session"),
            Some(opencode_session_uuid("ses-123").as_str())
        );
    }

    #[test]
    fn local_gguf_pins_the_loopback_base_url_and_drops_the_key() {
        let mut req = request("local-gguf", "https://remote.example.test/v1", "m.gguf");
        req.extra_headers
            .push(("x-extra".to_owned(), "drop-me".to_owned()));
        let (adapter, routed) = resolve_adapter(&req).expect("local adapter");
        assert_eq!(routed.base_url, "http://127.0.0.1:9931/v1");
        assert!(routed.api_key.is_empty());
        assert!(routed.extra_headers.is_empty());
        let spec = adapter.build_request(&routed).expect("local spec");
        assert_eq!(spec.url, "http://127.0.0.1:9931/v1/chat/completions");
        assert!(!spec
            .headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("authorization")));
        assert_eq!(dialect_for(&req), Dialect::OpenAi);
    }

    /// Every listed id, plus an unknown one, gets one route; the dialect that
    /// shapes its tool schema and the request URL both follow that route.
    /// Unknown ids keep the OpenAI fallback.
    #[test]
    fn every_listed_and_unknown_id_has_one_consistent_route_and_dialect() {
        let base = "https://opencode.ai/zen/go";
        for model in [
            "deepseek-v4.1-flash",
            "deepseek-v4-pro",
            "hy4",
            "glm-5.3",
            "kimi-k3",
            "qwen4-max",
            "qwen3.8-flash",
            "minimax-m3",
            "minimax-m4",
            "qwen3.7-plus",
            "gpt-6-luna",
            "not-a-known-id",
        ] {
            let req = request("opencode", base, model);
            let route = opencode_route(model);
            let (dialect, suffix) = if route == Route::Anthropic {
                (Dialect::Anthropic, "/v1/messages")
            } else {
                assert_eq!(route, Route::OpenAi, "{model}");
                (Dialect::OpenAi, "/v1/chat/completions")
            };
            assert_eq!(dialect_for(&req), dialect, "{model}");
            let (adapter, routed) = resolve_adapter(&req).expect("adapter");
            let spec = adapter.build_request(&routed).expect("spec");
            assert!(spec.url.ends_with(suffix), "{model}: {}", spec.url);
        }
    }

    #[test]
    fn unrelated_hosts_get_no_gateway_headers() {
        let req = request("openai", "https://api.openai.com/v1", "gpt-5");
        let (adapter, routed) = resolve_adapter(&req).expect("adapter");
        let mut spec = adapter.build_request(&routed).expect("spec");
        apply_gateway_headers(&mut spec, &req);
        assert!(header(&spec, "x-opencode-session").is_none());
        assert!(header(&spec, "user-agent").is_none());
        assert!(!is_opencode_host("https://api.openai.com/v1"));
        assert!(is_opencode_host("https://api.opencode.ai/v1"));
    }

    /// Known examples, pinned by hand rather than computed from the route
    /// function, including a prefix rule and the unknown-id fallback.
    #[test]
    fn known_examples_keep_their_pinned_protocol() {
        let pinned = [
            ("deepseek-v4.1-flash", Route::OpenAi),
            ("qwen4-max", Route::OpenAi),
            ("minimax-m3", Route::Anthropic),
            ("qwen3.7-plus", Route::Anthropic),
            ("minimax-m4", Route::Anthropic),
            ("gpt-6-luna", Route::OpenAi),
        ];
        for (model, route) in pinned {
            assert_eq!(opencode_route(model), route, "{model}");
        }
    }

    /// Every sample id through the adapter its route selects: the URL, the
    /// tool dialect, the tool call and its result, all follow that route.
    #[test]
    fn the_offline_sample_round_trips_a_tool_call_through_its_adapter() {
        let base = "https://opencode.ai/zen/go";
        for model in SAMPLE {
            let req = tool_round_trip(request("opencode", base, model));
            let spec = build(&req);
            let body = &spec.body;
            assert!(body.get("tools").is_some(), "{model}");
            match opencode_route(model) {
                Route::Anthropic => {
                    assert!(spec.url.ends_with("/v1/messages"), "{model}: {}", spec.url);
                    assert_eq!(dialect_for(&req), Dialect::Anthropic, "{model}");
                    // Unsigned tool history omits thinking, so no field is sent.
                    assert!(body.get("thinking").is_none(), "{model}");
                    let result = &body["messages"][2]["content"][0];
                    assert_eq!(result["type"], "tool_result", "{model}");
                    assert_eq!(result["tool_use_id"], "call_1", "{model}");
                }
                Route::OpenAi | Route::Gemini => {
                    assert!(spec.url.ends_with("/v1/chat/completions"), "{model}");
                    assert_eq!(dialect_for(&req), Dialect::OpenAi, "{model}");
                    let call = &body["messages"][1]["tool_calls"][0];
                    assert_eq!(call["id"], "call_1", "{model}");
                    assert_eq!(body["messages"][2]["role"], "tool", "{model}");
                    assert_eq!(body["messages"][2]["tool_call_id"], "call_1", "{model}");
                }
            }
        }
    }

    /// What the picker offers is what the wire carries: an id the picker shows
    /// as unverified sends effort at the requested level, and an id it hides
    /// sends none. Checked for every sample id.
    #[test]
    fn effort_on_the_wire_matches_what_the_picker_offers() {
        let base = "https://opencode.ai/zen/go";
        for model in SAMPLE {
            let mut req = request("opencode", base, model);
            req.thinking = ThinkingLevel::High;
            let body = build(&req).body;
            let sent = body.get("reasoning_effort").is_some() || body.get("thinking").is_some();
            let offered = effort_support("opencode", model) == EffortSupport::Unverified;
            assert_eq!(sent, offered, "{model}");
        }
    }

    /// XHigh is sent as High on the OpenAI route, and nothing is sent for Off.
    #[test]
    fn xhigh_clamps_to_high_and_off_sends_no_effort() {
        let base = "https://opencode.ai/zen/go";
        let mut req = request("opencode", base, "deepseek-v4.1-flash");
        req.thinking = ThinkingLevel::XHigh;
        assert_eq!(build(&req).body["reasoning_effort"], "high");
        req.thinking = ThinkingLevel::Off;
        assert!(build(&req).body.get("reasoning_effort").is_none());
    }

    /// The thinking rung of the 400 ladder changes only thinking: the tools and
    /// the endpoint stay as they were, so the retry keeps the tool loop.
    #[test]
    fn dropping_thinking_after_a_rejection_keeps_the_tools() {
        let base = "https://opencode.ai/zen/go";
        for model in ["deepseek-v4.1-flash", "minimax-m3"] {
            let mut req = request("opencode", base, model);
            req.tool_set = Some(ToolSet::read_only());
            req.thinking = ThinkingLevel::High;
            let with_thinking = build(&req);
            req.thinking = ThinkingLevel::Off;
            let without = build(&req);
            assert!(with_thinking.body.get("tools").is_some(), "{model}");
            assert!(without.body.get("tools").is_some(), "{model}");
            assert!(without.body.get("reasoning_effort").is_none(), "{model}");
            assert!(without.body.get("thinking").is_none(), "{model}");
            assert_eq!(with_thinking.url, without.url, "{model}");
        }
    }
}
