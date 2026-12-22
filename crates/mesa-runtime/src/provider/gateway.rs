//! OpenCode Go protocol routing and gateway header attachment.
//!
//! OpenCode exposes both an OpenAI-compatible and an Anthropic-compatible
//! endpoint from one base URL. The model id decides which one is used. Every
//! request to an `opencode.ai` host — preset or Custom — carries a stable
//! session id derived from Mesa's SQLite session id, plus the pinned UA.

use mesa_proto::ProviderConfig;
use sha2::{Digest, Sha256};

use super::{
    adapter_for, current_model, is_openai_host, AnthropicAdapter, Dialect, GenerationRequest,
    HttpRequestSpec, OpenAiCompatibleAdapter, ProviderAdapter, ResponsesAdapter,
    OPENCODE_ANTHROPIC_MODELS,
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
/// Whether `provider_id` names the on-device GGUF runtime.
///
/// `"local-llm"` is accepted as an alias because older Assistant settings and
/// the model picker have used that spelling; the canonical id is
/// [`mesa_proto::LOCAL_GGUF_PROVIDER_ID`].
pub fn is_local_provider(provider_id: &str) -> bool {
    provider_id == mesa_proto::LOCAL_GGUF_PROVIDER_ID || provider_id == "local-llm"
}

/// Canonical provider id for a picker value.
pub fn canonical_provider_id(provider_id: &str) -> &str {
    if is_local_provider(provider_id) {
        mesa_proto::LOCAL_GGUF_PROVIDER_ID
    } else {
        provider_id
    }
}

/// Loopback provider config used when no stored row exists for local GGUF.
pub fn local_provider_config() -> ProviderConfig {
    ProviderConfig {
        base_url: mesa_proto::LOCAL_LLM_BASE_URL.to_owned(),
        ..ProviderConfig::default()
    }
}

pub fn resolve_adapter(
    req: &GenerationRequest,
) -> Option<(Box<dyn ProviderAdapter>, GenerationRequest)> {
    if is_local_provider(&req.provider_id) {
        // The adapter still expects a base URL while constructing its JSON.
        // Only the body reaches the native pipe. Drop stale URL and key data.
        let mut routed = req.clone();
        routed.base_url = mesa_proto::LOCAL_LLM_BASE_URL.to_owned();
        routed.api_key.clear();
        routed.extra_headers.clear();
        return Some((Box::new(OpenAiCompatibleAdapter), routed));
    }
    if req.provider_id != "opencode" {
        let mut routed = req.clone();
        routed.model = current_model(&req.provider_id, &req.model).to_owned();
        if req.provider_id == "openai" && is_openai_host(&req.base_url) {
            return Some((Box::new(ResponsesAdapter), routed));
        }
        return adapter_for(&req.provider_id).map(|adapter| (adapter, routed));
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
    use crate::provider::{apply_gateway_headers, ChatTurn, Dialect, GenerationRequest};
    use mesa_core::{MessageRole, ThinkingLevel};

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

    #[test]
    fn openai_itself_gets_the_newer_request_and_a_model_that_still_exists() {
        let url = |base: &str, model: &str| {
            let (adapter, routed) = resolve_adapter(&request("openai", base, model)).unwrap();
            let spec = adapter.build_request(&routed).unwrap();
            (spec.url, spec.body["model"].clone())
        };
        let (address, model) = url("https://api.openai.com/v1", "gpt-5");
        assert_eq!(address, "https://api.openai.com/v1/responses");
        assert_eq!(model, "gpt-6.2-sol");
        let (address, _) = url("https://proxy.example.com/v1", "gpt-6.2-sol");
        assert_eq!(address, "https://proxy.example.com/v1/chat/completions");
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
}
