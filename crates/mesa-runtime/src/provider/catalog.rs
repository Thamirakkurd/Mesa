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
        "anthropic" => vec![
            "claude-opus-5-6",
            "claude-sonnet-5-6",
            "claude-haiku-5-5",
            "claude-opus-5-5",
            "claude-sonnet-5-5",
        ],
        "openai" => vec![
            "gpt-6.2-sol",
            "gpt-6.3-astra",
            "gpt-6.1-terra",
            "gpt-6-luna",
        ],
        "gemini" => vec![
            "gemini-helium",
            "gemini-4-neon",
            "gemini-4-carbon",
            "gemini-4-hydrogen",
            "gemini-4-argon",
            "gemini-3.5-flash-lite",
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

/// The model to use when the provider has switched this one off, and otherwise the same.
///
/// OpenAI ended GPT-5 on 11 December 2026. Google answers Gemini 2.5 requests with
/// newer models since 1 December 2026, and those want newer settings.
pub fn current_model<'a>(provider_id: &str, model: &'a str) -> &'a str {
    let id = model.trim().trim_start_matches("models/");
    match (provider_id, id) {
        ("openai", "gpt-5" | "gpt-5-2025-08-07") => "gpt-6.2-sol",
        ("openai", "gpt-5-mini" | "gpt-5-mini-2025-08-07") => "gpt-6.1-terra",
        ("openai", "gpt-5-nano" | "gpt-5-nano-2025-08-07") => "gpt-6-luna",
        ("gemini", "gemini-2.5-pro") => "gemini-3.8-flash",
        ("gemini", "gemini-2.5-flash" | "gemini-2.5-flash-lite") => "gemini-3.5-flash-lite",
        _ => model,
    }
}

#[cfg(test)]
mod tests {
    use super::{catalog_models, current_model};

    #[test]
    fn a_model_that_was_switched_off_is_replaced() {
        assert_eq!(current_model("openai", "gpt-5"), "gpt-6.2-sol");
        assert_eq!(
            current_model("gemini", "models/gemini-2.5-pro"),
            "gemini-3.8-flash"
        );
        // Another service may well offer something under the same name.
        assert_eq!(current_model("custom", "gpt-5"), "gpt-5");
        for provider in ["anthropic", "openai", "gemini"] {
            for model in catalog_models(provider) {
                assert_eq!(current_model(provider, &model), model);
            }
        }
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
