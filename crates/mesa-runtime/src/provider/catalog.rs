//! Curated model ids for the model selector, keyed by stable provider id.
//!
//! Users can still enter an arbitrary model id in Settings; this list only
//! supplies the built-in defaults shown before any custom models are added.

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
    fn custom_and_unknown_providers_have_no_catalog() {
        assert!(catalog_models("custom").is_empty());
        assert!(catalog_models("other").is_empty());
    }
}
