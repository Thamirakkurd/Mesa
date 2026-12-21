//! Assistant-only inference settings. A custom endpoint keeps its own defaults.
use serde_json::{json, Value};

/// Do not send guessed vendor fields to a compatible endpoint. In particular,
/// omitting reasoning_effort is not the same as asking for no reasoning.
pub(super) fn tune(body: &mut Value, url: &str, name: &str, local: bool) {
    let name = name.trim_start_matches("models/").to_ascii_lowercase();
    if local {
        body["max_tokens"] = json!(160);
        // llama.cpp passes this to the GGUF's embedded Jinja template.
        body["chat_template_kwargs"] = json!({"enable_thinking": false});
        return;
    }
    let Ok(endpoint) = reqwest::Url::parse(url) else {
        return;
    };
    let host = endpoint.host_str().unwrap_or_default();
    match host {
        "api.openai.com" => {
            let effort = if name.contains("pro") || name.contains("chat") {
                return;
            } else if name.starts_with("gpt-6")
                || name.contains("codex")
                || name.starts_with("o3")
                || name.starts_with("o4-mini")
            {
                "low"
            } else if name.starts_with("gpt-5.") {
                "none"
            } else if name.starts_with("gpt-5") {
                "minimal"
            } else {
                return;
            };
            body["reasoning_effort"] = json!(effort);
        }
        "generativelanguage.googleapis.com" => {
            let config = if name.starts_with("gemini-2.5-flash") {
                json!({"thinkingBudget": 0})
            } else if name.starts_with("gemini-2.5-pro") {
                json!({"thinkingBudget": 128})
            } else if name.starts_with("gemini-3-flash")
                || name.starts_with("gemini-3.1-flash-lite")
                || name.starts_with("gemini-3.5-flash-lite")
                || name.starts_with("gemini-3.6-flash")
                || name.starts_with("gemini-helium")
            {
                json!({"thinkingLevel": "minimal"})
            } else if name.starts_with("gemini-3") || name.starts_with("gemini-4") {
                json!({"thinkingLevel": "low"})
            } else {
                return;
            };
            body["generationConfig"]["thinkingConfig"] = config;
        }
        "api.anthropic.com" => {
            if name.starts_with("claude-opus-4-7")
                || name.starts_with("claude-opus-5")
                || name.starts_with("claude-sonnet-5")
            {
                body["output_config"] = json!({"effort":"low"});
            } else if name.starts_with("claude-sonnet-4")
                || name.starts_with("claude-opus-4")
                || name.starts_with("claude-haiku-4")
                || name.starts_with("claude-3-7")
            {
                body["thinking"] = json!({"type":"disabled"});
            }
        }
        "api.deepseek.com" if name.starts_with("deepseek-v4") => {
            body["thinking"] = json!({"type":"disabled"});
        }
        "openrouter.ai" if name.starts_with("openai/gpt-5.") && !name.contains("pro") => {
            body["reasoning"] = json!({"effort":"none"});
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn planner_controls_are_model_and_host_specific() {
        for (model, effort) in [
            ("gpt-5.4", "none"),
            ("gpt-5-mini", "minimal"),
            ("gpt-6.3-astra", "low"),
        ] {
            let mut body = json!({});
            tune(&mut body, "https://api.openai.com/v1", model, false);
            assert_eq!(body["reasoning_effort"], effort);
        }
        let mut body = json!({"stream": true});
        tune(&mut body, "https://custom.test", "gpt-5.4", false);
        assert_eq!(body, json!({"stream":true}));
        tune(&mut body, "", "my.gguf", true);
        assert_eq!(body["chat_template_kwargs"]["enable_thinking"], false);
    }

    #[test]
    fn gemini_minimum_preserves_other_generation_options() {
        let mut body = json!({"generationConfig":{"temperature":0,"thinkingConfig":{"includeThoughts":true}}});
        let url = "https://generativelanguage.googleapis.com";
        tune(&mut body, url, "gemini-3-flash-preview", false);
        let config = &body["generationConfig"];
        assert_eq!(config["temperature"], 0);
        assert_eq!(config["thinkingConfig"], json!({"thinkingLevel":"minimal"}));
        tune(&mut body, url, "gemini-2.5-flash", false);
        assert_eq!(body["generationConfig"]["thinkingConfig"]["thinkingBudget"], 0);
    }
}
