//! Curated model ids for the model selector, keyed by stable provider id.
//!
//! Users can still enter an arbitrary model id in Settings; this list only
//! supplies the built-in defaults shown before any custom models are added.

/// OpenCode Go models routed through its OpenAI-compatible `/v1` endpoint.
pub const OPENCODE_OPENAI_MODELS: [&str; 5] = [
    "deepseek-v4.1-flash",
    "deepseek-v4-pro",
    "kimi-k2.7-code",
    "glm-5.2",
    "mimo-v2.5-pro",
];

/// OpenCode Go models routed through its Anthropic-compatible endpoint.
pub const OPENCODE_ANTHROPIC_MODELS: [&str; 3] = ["minimax-m3", "qwen3.7-max", "qwen3.7-plus"];

/// Non-secret catalog shown in the UI. `custom` has no curated entries.
pub fn catalog_models(provider_id: &str) -> Vec<String> {
    let models: &[&str] = match provider_id {
        "anthropic" => &["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5"],
        "openai" => &["gpt-5", "gpt-5-mini", "gpt-4.1"],
        "gemini" => &[
            "gemini-2.5-pro",
            "gemini-2.5-flash",
            "gemini-2.5-flash-lite",
        ],
        "opencode" => &[
            OPENCODE_OPENAI_MODELS[0],
            OPENCODE_OPENAI_MODELS[1],
            OPENCODE_OPENAI_MODELS[2],
            OPENCODE_OPENAI_MODELS[3],
            OPENCODE_OPENAI_MODELS[4],
            OPENCODE_ANTHROPIC_MODELS[0],
            OPENCODE_ANTHROPIC_MODELS[1],
            OPENCODE_ANTHROPIC_MODELS[2],
        ],
        "custom" => &[],
        _ => &[],
    };
    models.iter().map(|model| (*model).to_owned()).collect()
}

#[cfg(test)]
mod tests {
    use super::catalog_models;

    #[test]
    fn lists_curated_models() {
        assert_eq!(
            catalog_models("anthropic"),
            vec!["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5"]
        );
        assert_eq!(
            catalog_models("openai"),
            vec!["gpt-5", "gpt-5-mini", "gpt-4.1"]
        );
        assert_eq!(
            catalog_models("gemini"),
            vec![
                "gemini-2.5-pro",
                "gemini-2.5-flash",
                "gemini-2.5-flash-lite"
            ]
        );
    }

    #[test]
    fn lists_opencode_go_models_from_both_routes() {
        let models = catalog_models("opencode");
        assert_eq!(models.len(), 8);
        assert_eq!(models[0], "deepseek-v4.1-flash");
        assert!(models.contains(&"minimax-m3".to_owned()));
        assert!(models.contains(&"qwen3.7-plus".to_owned()));
    }

    #[test]
    fn custom_and_unknown_providers_have_no_catalog() {
        assert!(catalog_models("custom").is_empty());
        assert!(catalog_models("other").is_empty());
    }
}
