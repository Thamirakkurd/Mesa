//! Effort support per model, shared by the model picker and the wire adapters.
//!
//! The picker must offer only effort an adapter can send, and an adapter must
//! send the effort the picker shows. Both read the functions here, so the two
//! cannot drift apart. Nothing in this module marks a model as verified: an id
//! that is not known to lack an effort setting is `Unverified`.

use crate::{ThinkingLevel, LOCAL_GGUF_PROVIDER_ID};

/// Whether a model's effort setting reaches the wire, as far as the app knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffortSupport {
    /// The model is known to have no effort setting, so nothing is sent. The
    /// picker shows the model with no effort choice.
    NotSent,
    /// The requested effort is sent as asked, but the model's acceptance of it
    /// is not verified. The picker labels it as unverified.
    Unverified,
}

/// The `reasoning_effort` an OpenAI-compatible request carries for a requested
/// level: `None` for `Off`, and `XHigh` clamps to `High`, the highest level
/// those endpoints accept.
pub fn openai_effort_for(requested: ThinkingLevel) -> Option<ThinkingLevel> {
    match requested {
        ThinkingLevel::Off => None,
        ThinkingLevel::XHigh => Some(ThinkingLevel::High),
        level => Some(level),
    }
}

/// Legacy ids with no `reasoning_effort` knob, matched on the bare id (a
/// `vendor/` prefix does not count).
pub fn openai_model_is_non_reasoning(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    let id = lower.rsplit('/').next().unwrap_or(&lower);
    const LEGACY: [&str; 7] = [
        "gpt-4o",
        "gpt-4-turbo",
        "gpt-4-0",
        "gpt-3.5",
        "claude-3-5",
        "llama-3",
        "mistral-7b",
    ];
    LEGACY.iter().any(|prefix| id.starts_with(prefix))
}

/// Leading integer of one `-`/`.`-separated model-id segment, if any.
fn leading_number(segment: &str) -> Option<u32> {
    let digits: String = segment.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse().ok()
    }
}

/// Whether `model` belongs to an Anthropic family that accepts extended
/// thinking: `claude-3-7` and every `claude-*-4*` (sonnet/opus/haiku) family
/// and later. Positively pre-thinking ids (`claude-3-5`, `claude-3-haiku`,
/// `claude-3-opus`, instant-era majors) return false. Unrecognised ids —
/// gateway aliases with no version segment, non-Claude models routed to
/// this dialect — keep the historical behaviour of offering thinking, so
/// custom deployments are not silently downgraded.
pub fn anthropic_model_supports_thinking(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    // Strip a gateway prefix (`anthropic/claude-…`, `models/claude-…`).
    let id = lower.rsplit('/').next().unwrap_or(&lower);
    let Some(rest) = id.split_once("claude-").map(|(_, rest)| rest) else {
        return true;
    };
    let mut found: Vec<u32> = Vec::with_capacity(2);
    for segment in rest.split(['-', '.']) {
        if let Some(number) = leading_number(segment) {
            found.push(number);
            if found.len() == 2 {
                break;
            }
        }
    }
    match found.as_slice() {
        [] => true,
        [major] => *major >= 4,
        [major, minor, ..] => *major >= 4 || (*major == 3 && *minor == 7),
    }
}

/// How a model's effort setting reaches the wire for `provider_id`.
///
/// Known-unsupported choices are `NotSent`, so the picker makes them
/// unavailable. Everything else is `Unverified`, including ids routed by an
/// aggregator (OpenCode), whose route the picker cannot see.
pub fn effort_support(provider_id: &str, model_id: &str) -> EffortSupport {
    let provider = provider_id.trim().to_ascii_lowercase();
    if provider == LOCAL_GGUF_PROVIDER_ID {
        // `llama-server` takes no effort field; the adapter never sends one.
        return EffortSupport::NotSent;
    }
    let model = model_id.trim();
    let no_effort = match provider.as_str() {
        "anthropic" => !anthropic_model_supports_thinking(model),
        "gemini" => false,
        _ => openai_model_is_non_reasoning(model),
    };
    if no_effort {
        EffortSupport::NotSent
    } else {
        EffortSupport::Unverified
    }
}

#[cfg(test)]
mod tests {
    use super::{
        anthropic_model_supports_thinking, effort_support, openai_effort_for,
        openai_model_is_non_reasoning, EffortSupport,
    };
    use crate::{ThinkingLevel, LOCAL_GGUF_PROVIDER_ID};

    #[test]
    fn openai_effort_is_omitted_for_off_and_clamps_xhigh() {
        assert_eq!(openai_effort_for(ThinkingLevel::Off), None);
        assert_eq!(
            openai_effort_for(ThinkingLevel::Low),
            Some(ThinkingLevel::Low)
        );
        assert_eq!(
            openai_effort_for(ThinkingLevel::High),
            Some(ThinkingLevel::High)
        );
        // The requested XHigh is sent as High: the requested and sent levels differ.
        assert_eq!(
            openai_effort_for(ThinkingLevel::XHigh),
            Some(ThinkingLevel::High)
        );
    }

    #[test]
    fn known_legacy_and_pre_thinking_models_send_no_effort() {
        assert!(openai_model_is_non_reasoning("openai/gpt-4o-mini"));
        assert!(openai_model_is_non_reasoning("anthropic/claude-3-5-sonnet"));
        assert!(!openai_model_is_non_reasoning("o3-mini"));
        for (provider, model) in [
            ("openai", "gpt-4o"),
            ("openai", "meta-llama/llama-3-70b"),
            ("anthropic", "claude-3-5-sonnet"),
            ("anthropic", "claude-3-haiku"),
            (LOCAL_GGUF_PROVIDER_ID, "qwen.gguf"),
        ] {
            let support = effort_support(provider, model);
            assert_eq!(support, EffortSupport::NotSent, "{provider}/{model}");
        }
    }

    #[test]
    fn unknown_and_thinking_capable_models_are_unverified_not_verified() {
        for (provider, model) in [
            ("openai", "o3-mini"),
            ("anthropic", "claude-sonnet-5-5"),
            ("anthropic", "claude-3-7-sonnet"),
            ("opencode", "minimax-m3"),
            ("opencode", "not-a-known-id"),
            ("gemini", "gemini-2.5-pro"),
        ] {
            let support = effort_support(provider, model);
            assert_eq!(support, EffortSupport::Unverified, "{provider}/{model}");
        }
    }

    #[test]
    fn unknown_anthropic_ids_keep_the_historical_thinking_offer() {
        assert!(anthropic_model_supports_thinking("gateway-alias"));
        assert!(!anthropic_model_supports_thinking("claude-3-opus"));
        assert!(anthropic_model_supports_thinking(
            "anthropic/claude-4-sonnet"
        ));
    }
}
