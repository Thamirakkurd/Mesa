//! Assistant-only inference settings. A custom endpoint keeps its own defaults.
use serde_json::{json, Value};

/// Do not send guessed vendor fields to a compatible endpoint. In particular,
/// omitting reasoning_effort is not the same as asking for no reasoning.
///
/// A `careful` reply keeps the provider's own way of thinking.
pub(super) fn tune(body: &mut Value, url: &str, name: &str, local: bool, careful: bool) -> bool {
    let name = name.trim_start_matches("models/").to_ascii_lowercase();
    if local {
        // Native GUI-VLM tool calls (`careful = true`) include an Action sentence +
        // JSON block or a multi-sentence answer, so give them extra headroom.
        body["max_tokens"] = json!(if careful { 256 } else { 160 });
        // Commands have one right answer, so sampling only adds mistakes.
        body["temperature"] = json!(0);
        body["cache_prompt"] = json!(true);
        // llama.cpp passes this to the GGUF's embedded Jinja template.
        body["chat_template_kwargs"] = json!({"enable_thinking": false});
        return true;
    }
    let Some(endpoint) = reqwest::Url::parse(url).ok().filter(|_| !careful) else {
        return false;
    };
    let host = endpoint.host_str().unwrap_or_default();
    match host {
        "api.openai.com" => {
            let effort = if name.contains("pro") || name.contains("chat") {
                return false;
            } else if name.starts_with("gpt-6-luna") || name.starts_with("gpt-6.1-terra") {
                "none"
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
                return false;
            };
            body["reasoning"] = json!({"effort": effort});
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
                || name.contains("helium")
            {
                json!({"thinkingLevel": "minimal"})
            } else if name.starts_with("gemini-3")
                || name.starts_with("gemini-4")
                || name.starts_with("gemini-flash")
                || name.starts_with("gemini-pro")
            {
                // The last two are names for the newest: "gemini-flash-latest".
                json!({"thinkingLevel": "low"})
            } else {
                return false;
            };
            body["generationConfig"]["thinkingConfig"] = config;
        }
        "api.anthropic.com" => {
            if name.starts_with("claude-opus-4-7")
                || name.starts_with("claude-opus-5")
                || name.starts_with("claude-sonnet-5")
                || name.starts_with("claude-haiku-5")
            {
                body["output_config"] = json!({"effort":"low"});
            } else if name.starts_with("claude-sonnet-4")
                || name.starts_with("claude-opus-4")
                || name.starts_with("claude-haiku-4")
                || name.starts_with("claude-3-7")
            {
                body["thinking"] = json!({"type":"disabled"});
            } else {
                return false;
            }
        }
        "api.deepseek.com" if name.starts_with("deepseek-v4") => {
            body["thinking"] = json!({"type":"disabled"});
        }
        "openrouter.ai" if name.starts_with("openai/gpt-5.") && !name.contains("pro") => {
            body["reasoning"] = json!({"effort":"none"});
        }
        _ => return false,
    }
    true
}

/// The engine could not combine this model's chat template with a grammar, or
/// could not re-read a finished reply in the template's own format.
pub(super) fn is_format_error(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    ["expected peg", "grammar", "does not match the expected"]
        .iter()
        .any(|sign| message.contains(sign))
}

/// Only retry a rejected optional parameter, before a stream has started.
/// No retries for authentication, rate limits, network loss or model actions.
pub(super) fn remove_rejected(body: &mut Value, status: u16, message: &str) -> bool {
    if !matches!(status, 400 | 422) {
        return false;
    }
    let message = message.to_ascii_lowercase();
    if !["reasoning", "thinking", "effort", "output_config"]
        .iter()
        .any(|name| message.contains(name))
    {
        return false;
    }
    let Some(fields) = body.as_object_mut() else {
        return false;
    };
    for key in ["thinking", "reasoning", "reasoning_effort", "output_config"] {
        if fields.remove(key).is_some() {
            return true;
        }
    }
    fields
        .get_mut("generationConfig")
        .and_then(Value::as_object_mut)
        .and_then(|config| config.remove("thinkingConfig"))
        .is_some()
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
            ("gpt-6-luna", "none"),
        ] {
            let mut body = json!({});
            tune(&mut body, "https://api.openai.com/v1", model, false, false);
            assert_eq!(body["reasoning"]["effort"], effort);
        }
        let mut body = json!({});
        let url = "https://api.openai.com/v1";
        assert!(!tune(&mut body, url, "gpt-5.4", false, true));
        assert_eq!(body, json!({}), "a careful reply may think");
        let mut body = json!({"stream": true});
        tune(&mut body, "https://custom.test", "gpt-5.4", false, false);
        assert_eq!(body, json!({"stream":true}));
        tune(&mut body, "", "my.gguf", true, false);
        assert_eq!(body["max_tokens"], 160);
        assert_eq!(body["chat_template_kwargs"]["enable_thinking"], false);
        tune(&mut body, "", "GUI-Owl-1.5.gguf", true, true);
        assert_eq!(body["max_tokens"], 256);
    }

    #[test]
    fn rejected_effort_falls_back_once_and_preserves_the_request() {
        let mut body = json!({"messages":[],"stream":true});
        assert!(tune(
            &mut body,
            "https://api.openai.com",
            "gpt-5.4",
            false,
            false
        ));
        let err = "Unsupported reasoning effort";
        assert!(!remove_rejected(&mut body, 429, err));
        assert!(!remove_rejected(&mut body, 400, "Invalid image"));
        assert!(remove_rejected(&mut body, 400, err));
        assert!(!remove_rejected(&mut body, 400, err));
        assert_eq!(body, json!({"messages":[],"stream":true}));
    }

    #[test]
    fn the_newest_claude_models_think_little() {
        for name in ["claude-haiku-5-5", "claude-sonnet-5-6", "claude-opus-5-6"] {
            let mut body = json!({});
            let url = "https://api.anthropic.com/v1/messages";
            assert!(tune(&mut body, url, name, false, false), "{name}");
            assert_eq!(body, json!({"output_config": {"effort": "low"}}));
        }
    }

    #[test]
    fn a_name_for_the_newest_gemini_is_quick_too() {
        let url = "https://generativelanguage.googleapis.com";
        for name in ["gemini-flash-latest", "gemini-3.8-flash"] {
            let mut body = json!({});
            assert!(tune(&mut body, url, name, false, false), "{name}");
            let thinking = &body["generationConfig"]["thinkingConfig"];
            assert_eq!(thinking["thinkingLevel"], "low");
        }
    }

    #[test]
    fn gemini_minimum_preserves_other_generation_options() {
        let mut body =
            json!({"generationConfig":{"temperature":0,"thinkingConfig":{"includeThoughts":true}}});
        let url = "https://generativelanguage.googleapis.com";
        tune(&mut body, url, "gemini-3-flash-preview", false, false);
        let config = &body["generationConfig"];
        assert_eq!(config["temperature"], 0);
        assert_eq!(config["thinkingConfig"], json!({"thinkingLevel":"minimal"}));
        for name in ["gemini-helium", "gemini-4-helium"] {
            tune(&mut body, url, name, false, false);
            let thinking = &body["generationConfig"]["thinkingConfig"];
            assert_eq!(thinking["thinkingLevel"], "minimal", "{name}");
        }
        tune(&mut body, url, "gemini-2.5-flash", false, false);
        assert_eq!(
            body["generationConfig"]["thinkingConfig"]["thinkingBudget"],
            0
        );
    }
}
