//! Curated model ids for the model selector, keyed by stable provider id.
//!
//! Users can still enter an arbitrary model id in Settings; this list only
//! supplies the built-in defaults shown before any custom models are added.

/// OpenCode Go models routed through its OpenAI-compatible `/v1` endpoint.
pub const OPENCODE_OPENAI_MODELS: [&str; 8] = [
    "deepseek-v4.1-flash",
    "deepseek-v4-pro",
    "hy4",
    "hy4-flash",
    "glm-5.3",
    "glm-5.4",
    "kimi-k3",
    "qwen4-max",
];

/// OpenCode Go models routed through its Anthropic-compatible endpoint.
pub const OPENCODE_ANTHROPIC_MODELS: [&str; 2] = ["minimax-m3", "qwen3.7-plus"];

/// Non-secret catalog shown in the UI. `custom` has no curated entries.
pub fn catalog_models(provider_id: &str) -> Vec<String> {
    let models: Vec<&str> = match provider_id {
        "anthropic" => vec!["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5"],
        "openai" => vec!["gpt-5", "gpt-5-mini", "gpt-4.1"],
        "gemini" => vec![
            "gemini-2.5-pro",
            "gemini-2.5-flash",
            "gemini-2.5-flash-lite",
        ],
        "opencode" => {
            let mut ids =
                Vec::with_capacity(OPENCODE_OPENAI_MODELS.len() + OPENCODE_ANTHROPIC_MODELS.len());
            ids.extend_from_slice(&OPENCODE_OPENAI_MODELS);
            ids.extend_from_slice(&OPENCODE_ANTHROPIC_MODELS);
            ids
        }
        // Preset file names are only the pre-install defaults; the daemon
        // replaces this catalog with the installed model file names.
        "local-gguf" => mesa_proto::LOCAL_MODEL_PRESETS
            .iter()
            .filter(|preset| preset.extra_for.is_empty())
            .map(|preset| preset.file)
            .collect(),
        _ => vec![],
    };
    models.into_iter().map(str::to_owned).collect()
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
        assert_eq!(models.len(), 10);
        assert_eq!(models[0], "deepseek-v4.1-flash");
        assert_eq!(models[7], "qwen4-max");
        assert_eq!(models[8], "minimax-m3");
        assert_eq!(models[9], "qwen3.7-plus");
        for id in [
            "hy4",
            "hy4-flash",
            "glm-5.3",
            "glm-5.4",
            "kimi-k3",
            "qwen4-max",
        ] {
            assert!(models.contains(&id.to_owned()), "missing {id}");
        }
    }

    #[test]
    fn local_gguf_catalog_lists_preset_model_files() {
        let models = catalog_models("local-gguf");
        assert!(models.len() > 3);
        for model in &models {
            assert!(mesa_proto::is_chat_model(model), "{model}");
            assert!(model.ends_with(".gguf"), "{model}");
        }
    }

    #[test]
    fn custom_and_unknown_providers_have_no_catalog() {
        assert!(catalog_models("custom").is_empty());
        assert!(catalog_models("other").is_empty());
    }
}
