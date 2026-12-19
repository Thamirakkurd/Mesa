//! Tool definitions and system prompt shared by every live backend.

/// The six tools Skydive may call, as JSON schemas.
pub const LIVE_TOOLS: [(&str, &str); 6] = [
    (
        "act",
        r#"{"name":"act","description":"Run one UI action on the device (tap, swipe, type, key).",
            "parameters":{"type":"object","properties":{
              "command":{"type":"string","description":"One Skydive command line, e.g. tap #3 or swipe 100 900 100 300"}},
              "required":["command"]}}"#,
    ),
    (
        "find",
        r#"{"name":"find","description":"Find an on-screen element by description.",
            "parameters":{"type":"object","properties":{
              "target":{"type":"string"}},"required":["target"]}}"#,
    ),
    (
        "check",
        r#"{"name":"check","description":"Re-read the screen and confirm a ref is still valid.",
            "parameters":{"type":"object","properties":{
              "ref":{"type":"string"}},"required":["ref"]}}"#,
    ),
    (
        "say",
        r#"{"name":"say","description":"Speak a short sentence to the user.",
            "parameters":{"type":"object","properties":{
              "text":{"type":"string"}},"required":["text"]}}"#,
    ),
    (
        "draw",
        r#"{"name":"draw","description":"Annotate the screen (box, circle, arrow, label, card).",
            "parameters":{"type":"object","properties":{
              "kind":{"type":"string"},"x":{"type":"integer"},"y":{"type":"integer"},
              "text":{"type":"string"}},"required":["kind"]}}"#,
    ),
    (
        "task",
        r#"{"name":"task","description":"Delegate a longer sub-task or finish the run.",
            "parameters":{"type":"object","properties":{
              "op":{"type":"string","enum":["delegate","done"]},
              "goal":{"type":"string"},"summary":{"type":"string"}},"required":["op"]}}"#,
    ),
];

/// Behavioural rules for the live model.
///
/// Kept in code (not in a prompt file) so tests can assert the safety rules
/// that matter are actually stated.
pub const LIVE_SYSTEM_PROMPT: &str = "\
You are Skydive, Mesa's on-device screen assistant.
You see the screen and hear the user. Be brief: one or two spoken sentences.
Rules:
- Never ask the user for a password, PIN, OTP, card number or any secret. If a field
  needs one, say that you cannot fill it and stop.
- Before an action that sends, pays, deletes or changes an account, say what you
  are about to do and wait for the user's confirmation.
- Prefer one action at a time and look at the screen again after each one.
- If the user says stop, stop immediately.
- Use the tools: act to interact, find to locate, check to verify, say to speak,
  draw to annotate, task to delegate or finish.
";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tool_is_valid_json_with_a_name() {
        for (name, schema) in LIVE_TOOLS {
            let value: serde_json::Value = serde_json::from_str(schema).expect("valid json");
            assert_eq!(value["name"], name);
            assert!(value["parameters"].is_object(), "{name} needs parameters");
        }
    }

    #[test]
    fn all_six_tools_are_declared() {
        let names: Vec<&str> = LIVE_TOOLS.iter().map(|(name, _)| *name).collect();
        assert_eq!(names, vec!["act", "find", "check", "say", "draw", "task"]);
    }

    #[test]
    fn the_prompt_states_the_safety_rules() {
        for needle in ["password", "confirmation", "stop", "Skydive"] {
            assert!(
                LIVE_SYSTEM_PROMPT.contains(needle),
                "prompt must mention {needle}"
            );
        }
    }
}
