//! OpenCode Go protocol routing and gateway header attachment.
//!
//! OpenCode exposes both an OpenAI-compatible and an Anthropic-compatible
//! endpoint from one base URL. The model id decides which one is used. Every
//! request to an `opencode.ai` host — preset or Custom — carries a stable
//! session id derived from Mesa's SQLite session id, plus the pinned UA.

use sha2::{Digest, Sha256};

use super::{
    adapter_for, join_url, AnthropicAdapter, GenerationRequest, HttpRequestSpec,
    OpenAiCompatibleAdapter, ProviderAdapter, OPENCODE_ANTHROPIC_MODELS,
};

/// Protocol chosen for one generation request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    Anthropic,
    OpenAi,
    Gemini,
}

/// Pick OpenCode's protocol from a model id. Unknown models use OpenAI.
pub fn opencode_route(model: &str) -> Route {
    let model = model.trim();
    if OPENCODE_ANTHROPIC_MODELS.contains(&model)
        || model.starts_with("minimax")
        || model.starts_with("qwen")
    {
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
    if req.provider_id != "opencode" {
        return adapter_for(&req.provider_id).map(|adapter| (adapter, req.clone()));
    }
    match opencode_route(&req.model) {
        Route::Anthropic => Some((Box::new(AnthropicAdapter), req.clone())),
        Route::OpenAi | Route::Gemini => {
            let mut routed = req.clone();
            routed.base_url = join_url(&req.base_url, "v1");
            Some((Box::new(OpenAiCompatibleAdapter), routed))
        }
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
    use super::{is_opencode_host, opencode_route, opencode_session_uuid, resolve_adapter, Route};
    use crate::provider::{apply_gateway_headers, ChatTurn, GenerationRequest};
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
    fn routes_models_to_the_matching_protocol() {
        assert_eq!(opencode_route("minimax-m3"), Route::Anthropic);
        assert_eq!(opencode_route("qwen3.7-plus"), Route::Anthropic);
        assert_eq!(opencode_route("deepseek-v4.1-flash"), Route::OpenAi);
        assert_eq!(opencode_route("kimi-k2.7-code"), Route::OpenAi);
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
