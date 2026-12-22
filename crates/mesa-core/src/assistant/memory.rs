//! Pure synchronous self-learning action memory (`DeltaReplay` / `MOBIMEM`).
//!
//! Records verified non-secret `(package, screen_sig, goal_template) -> action`
//! transitions so recurring multi-step tasks replay verified steps locally with
//! zero LLM calls while immediately falling back to the model whenever the live
//! UI target is missing or changed.
//!
//! Security & privacy invariants:
//! - Password elements are excluded from screen signatures and never recorded.
//! - Secret-looking text (`asks_for_secret`) is never stored or templated.
//! - Every replayed step still passes through `assess_command` safety &
//!   confirmation gates in the planner.

use serde::{Deserialize, Serialize};

use super::commands::{parse_command_line, AssistantCmd, CoordSpace};
use super::draw::asks_for_secret;
use super::ElementNode;

/// One persisted, non-secret learned navigation edge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionEdge {
    pub id: String,
    pub package: String,
    pub screen_sig: String,
    pub goal_template: String,
    pub action_template: String,
    pub target_sig: String,
    pub param_slots_json: String,
    pub success_count: u32,
    pub last_used_ms: i64,
}

/// Extract the Android package name from a resumed activity string
/// (e.g. `com.android.settings/.Home` -> `com.android.settings`).
pub fn extract_package(activity: &str) -> String {
    let trimmed = activity.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    trimmed
        .split('/')
        .next()
        .unwrap_or(trimmed)
        .trim()
        .to_ascii_lowercase()
}

/// Canonical non-secret target descriptor `role|label` for dynamic element
/// matching across layout shifts. Returns empty string for password nodes.
pub fn target_signature(el: &ElementNode) -> String {
    if el.password {
        return String::new();
    }
    let label = el
        .labels()
        .first()
        .copied()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let role = el.role.trim().to_ascii_lowercase();
    if label.is_empty() && role.is_empty() {
        return String::new();
    }
    let short_label: String = label.chars().take(48).collect();
    format!("{role}|{short_label}")
}

/// Deterministic 64-bit FNV-1a screen signature over `(package, visible non-password controls)`.
pub fn screen_signature(package: &str, elements: &[ElementNode]) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    let feed = |h: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *h ^= u64::from(b);
            *h = h.wrapping_mul(0x100000001b3);
        }
    };
    feed(&mut hash, package.trim().to_ascii_lowercase().as_bytes());
    feed(&mut hash, b"\n");
    let mut included = 0usize;
    for el in elements {
        if el.password {
            continue;
        }
        let sig = target_signature(el);
        if sig.is_empty() {
            continue;
        }
        feed(&mut hash, sig.as_bytes());
        feed(&mut hash, b"\n");
        included += 1;
        if included >= 16 {
            break;
        }
    }
    format!("{hash:016x}")
}

/// Deterministic edge id for `(package, screen_sig, goal_template, action_template, target_sig)`.
pub fn action_edge_id(
    package: &str,
    screen_sig: &str,
    goal_template: &str,
    action_template: &str,
    target_sig: &str,
) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for part in [
        package,
        screen_sig,
        goal_template,
        action_template,
        target_sig,
    ] {
        for &b in part.as_bytes() {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("edge-{hash:016x}")
}

/// Normalize a user goal into `(goal_template, extracted_params)`.
///
/// Extracts double-quoted spans (`"lo-fi beats"`) and trailing query clauses
/// after ` for ` / ` about ` into `{arg0}`, `{arg1}`, ... so one learned edge
/// generalizes cleanly across different search queries or recipients.
pub fn normalize_goal_template(task: &str) -> (String, Vec<String>) {
    let trimmed = task.trim();
    if trimmed.is_empty() {
        return (String::new(), Vec::new());
    }
    let mut params: Vec<String> = Vec::new();
    let mut template = String::with_capacity(trimmed.len());
    let mut chars = trimmed.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '"' {
            let mut quoted = String::new();
            let mut closed = false;
            for next in chars.by_ref() {
                if next == '"' {
                    closed = true;
                    break;
                }
                quoted.push(next);
            }
            if closed && !quoted.trim().is_empty() && params.len() < 4 {
                let slot = params.len();
                params.push(quoted.trim().to_owned());
                template.push_str(&format!("{{arg{slot}}}"));
            } else {
                template.push('"');
                template.push_str(&quoted);
                if closed {
                    template.push('"');
                }
            }
        } else {
            template.push(ch);
        }
    }
    let normalized = collapse_ws_lower(&template);
    if params.is_empty() {
        for marker in [" for ", " about "] {
            if let Some(pos) = normalized.find(marker) {
                let tail_start = pos + marker.len();
                let tail = normalized[tail_start..].trim();
                if !tail.is_empty() && tail.len() <= 80 && !tail.contains('{') {
                    // Recover original-case substring from trimmed input if possible.
                    let orig_tail = find_case_insensitive_tail(trimmed, marker)
                        .unwrap_or(tail)
                        .trim()
                        .to_owned();
                    let head = &normalized[..tail_start];
                    return (format!("{head}{{arg0}}"), vec![orig_tail]);
                }
            }
        }
    }
    (normalized, params)
}

fn collapse_ws_lower(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_space = true;
    for ch in input.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn find_case_insensitive_tail<'a>(raw: &'a str, marker: &str) -> Option<&'a str> {
    let lower = raw.to_ascii_lowercase();
    let idx = lower.find(marker)?;
    raw.get(idx + marker.len()..)
}

fn replace_params_with_slots(text: &str, params: &[String]) -> String {
    let mut out = text.to_owned();
    for (idx, param) in params.iter().enumerate() {
        if param.is_empty() {
            continue;
        }
        if out.eq_ignore_ascii_case(param) {
            return format!("{{arg{idx}}}");
        }
        if let Some(pos) = out.to_ascii_lowercase().find(&param.to_ascii_lowercase()) {
            let mut next = String::with_capacity(out.len());
            next.push_str(&out[..pos]);
            next.push_str(&format!("{{arg{idx}}}"));
            next.push_str(&out[pos + param.len()..]);
            out = next;
        }
    }
    out
}

fn substitute_slots(template: &str, params: &[String]) -> Option<String> {
    let mut out = template.to_owned();
    for (idx, param) in params.iter().enumerate() {
        let placeholder = format!("{{arg{idx}}}");
        if out.contains(&placeholder) {
            out = out.replace(&placeholder, param);
        }
    }
    if out.contains("{arg") {
        return None;
    }
    Some(out)
}

/// Convert a verified executed command into `(action_template, target_sig)` for
/// persistence, returning `None` for non-learnable or sensitive steps.
pub fn templatize_action(
    cmd: &AssistantCmd,
    target: Option<&ElementNode>,
    params: &[String],
) -> Option<(String, String)> {
    if let Some(el) = target {
        if el.password {
            return None;
        }
    }
    match cmd {
        AssistantCmd::TapElement { .. } | AssistantCmd::TapTarget { .. } => {
            let sig = target_signature(target?);
            if sig.is_empty() || asks_for_secret(&sig) {
                return None;
            }
            Some(("tap_target".to_owned(), sig))
        }
        AssistantCmd::TypeElement { text, .. } => {
            if text.trim().is_empty() || asks_for_secret(text) {
                return None;
            }
            let sig = target_signature(target?);
            if sig.is_empty() || asks_for_secret(&sig) {
                return None;
            }
            let templated = replace_params_with_slots(text, params);
            Some((format!("type_target {templated}"), sig))
        }
        AssistantCmd::Open { target: app } => {
            if app.trim().is_empty() || asks_for_secret(app) {
                return None;
            }
            let templated = replace_params_with_slots(app, params);
            Some((format!("open {templated}"), String::new()))
        }
        AssistantCmd::Intent { action, data } => {
            if let Some(uri) = data {
                if asks_for_secret(uri) {
                    return None;
                }
                let templated = replace_params_with_slots(uri, params);
                Some((format!("intent {action} {templated}"), String::new()))
            } else {
                Some((format!("intent {action}"), String::new()))
            }
        }
        AssistantCmd::PressKey { key } => Some((format!("key {key}"), String::new())),
        _ => None,
    }
}

/// Resolve a persisted [`ActionEdge`] against the CURRENT screen elements and
/// extracted parameters. Returns `None` if the target control is absent or
/// disabled so the planner falls back immediately to the LLM with zero mis-taps.
pub fn resolve_edge_command(
    edge: &ActionEdge,
    elements: &[ElementNode],
    params: &[String],
    width: i32,
    height: i32,
) -> Option<AssistantCmd> {
    let filled = substitute_slots(&edge.action_template, params)?;
    if !edge.target_sig.is_empty() {
        let matched = elements
            .iter()
            .find(|el| !el.password && el.enabled && target_signature(el) == edge.target_sig)?;
        if filled == "tap_target" {
            return Some(AssistantCmd::TapElement {
                index: matched.index,
            });
        }
        if let Some(text) = filled.strip_prefix("type_target ") {
            if text.trim().is_empty() || asks_for_secret(text) {
                return None;
            }
            return Some(AssistantCmd::TypeElement {
                index: matched.index,
                text: text.to_owned(),
            });
        }
        return None;
    }
    match parse_command_line(&filled, width, height, CoordSpace::Pixels) {
        Ok(Some(cmd)) => Some(cmd),
        _ => None,
    }
}

/// Pick the highest-confidence verified edge matching `goal_template` on the
/// current screen.
pub fn match_action_edge<'a>(
    edges: &'a [ActionEdge],
    goal_template: &str,
    elements: &[ElementNode],
    params: &[String],
    width: i32,
    height: i32,
) -> Option<(&'a ActionEdge, AssistantCmd)> {
    let mut best: Option<(&'a ActionEdge, AssistantCmd)> = None;
    for edge in edges {
        if edge.goal_template != goal_template {
            continue;
        }
        let Some(cmd) = resolve_edge_command(edge, elements, params, width, height) else {
            continue;
        };
        let better = match &best {
            None => true,
            Some((prev, _)) => {
                (edge.success_count, edge.last_used_ms) > (prev.success_count, prev.last_used_ms)
            }
        };
        if better {
            best = Some((edge, cmd));
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    fn el(index: u32, role: &str, text: &str) -> ElementNode {
        ElementNode {
            ref_id: format!("e{index}"),
            index,
            role: role.to_owned(),
            text: text.to_owned(),
            clickable: true,
            enabled: true,
            cx: 200,
            cy: 100 * index as i32,
            width: 300,
            height: 80,
            ..ElementNode::default()
        }
    }

    #[test]
    fn screen_signature_is_deterministic_and_excludes_password_fields() {
        let normal = vec![el(1, "EditText", "Search"), el(2, "Button", "Go")];
        let mut with_pw = normal.clone();
        let mut pw = el(3, "EditText", "hunter2");
        pw.password = true;
        with_pw.push(pw);
        assert_eq!(
            screen_signature("com.example.app", &normal),
            screen_signature("com.example.app", &with_pw)
        );
        assert_ne!(
            screen_signature("com.example.app", &normal),
            screen_signature("com.other.app", &normal)
        );
    }

    #[test]
    fn goal_template_extracts_quoted_and_for_clause_slots() {
        let (tmpl, params) = normalize_goal_template("Search YouTube for \"lo-fi beats\"");
        assert_eq!(tmpl, "search youtube for {arg0}");
        assert_eq!(params, vec!["lo-fi beats"]);

        let (tmpl2, params2) = normalize_goal_template("Search YouTube for Rust async");
        assert_eq!(tmpl2, "search youtube for {arg0}");
        assert_eq!(params2, vec!["Rust async"]);
    }

    #[test]
    fn parameterized_type_action_replays_on_new_query_and_skips_when_target_missing() {
        let elements = vec![el(4, "EditText", "Search YouTube")];
        let (tmpl, params) = normalize_goal_template("Search YouTube for \"cats\"");
        let (action_template, target_sig) = templatize_action(
            &AssistantCmd::TypeElement {
                index: 4,
                text: "cats".to_owned(),
            },
            Some(&elements[0]),
            &params,
        )
        .expect("learnable");
        assert_eq!(action_template, "type_target {arg0}");
        assert_eq!(target_sig, "edittext|search youtube");

        let edge = ActionEdge {
            id: "e1".to_owned(),
            package: "com.google.android.youtube".to_owned(),
            screen_sig: screen_signature("com.google.android.youtube", &elements),
            goal_template: tmpl,
            action_template,
            target_sig,
            param_slots_json: "[\"arg0\"]".to_owned(),
            success_count: 3,
            last_used_ms: 1000,
        };

        // Later run with a shifted element index (#9) and a different query ("dogs"):
        let shifted = vec![el(9, "EditText", "Search YouTube")];
        let (tmpl_new, params_new) = normalize_goal_template("Search YouTube for \"dogs\"");
        let edges = [edge.clone()];
        let (_, cmd) = match_action_edge(&edges, &tmpl_new, &shifted, &params_new, 1080, 2400)
            .expect("matched");
        assert_eq!(
            cmd,
            AssistantCmd::TypeElement {
                index: 9,
                text: "dogs".to_owned(),
            }
        );

        // If the target vanished on a redesigned screen, replay returns None safely.
        let different = vec![el(1, "Button", "Sign in")];
        let single = [edge];
        let missing = match_action_edge(&single, &tmpl_new, &different, &params_new, 1080, 2400);
        assert!(missing.is_none());
    }

    #[test]
    fn password_and_secret_steps_are_never_learned() {
        let mut pw = el(1, "EditText", "Password");
        pw.password = true;
        assert!(templatize_action(
            &AssistantCmd::TypeElement {
                index: 1,
                text: "abc".to_owned(),
            },
            Some(&pw),
            &[],
        )
        .is_none());
        let normal = el(2, "EditText", "Notes");
        assert!(templatize_action(
            &AssistantCmd::TypeElement {
                index: 2,
                text: "enter your OTP code".to_owned(),
            },
            Some(&normal),
            &[],
        )
        .is_none());
    }
}
