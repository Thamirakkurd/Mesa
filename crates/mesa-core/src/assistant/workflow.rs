//! Pure, synchronous procedural workflow memory for Mesa Assistant.
//!
//! Workflows are **never** saved automatically: the user must explicitly say
//! "remember this workflow" (optionally "as <name>") or tap the Save button.
//! Deterministic steps (`open`, `key`, `tap_label`, `type_var`) execute directly
//! without an LLM call; dynamic steps (`copy_from_screen`, `act_goal`) hand a
//! focused one-step goal to the active model.

use mesa_proto::{AssistantWorkflowInfo, AssistantWorkflowStep};

/// Maximum number of steps retained when distilling a run trace.
pub const MAX_WORKFLOW_STEPS: usize = 16;

/// Maximum number of characters allowed for a workflow name or trigger.
pub const MAX_WORKFLOW_NAME_CHARS: usize = 80;

/// One semantic action captured during an Assistant run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordedStep {
    Open { target: String },
    Key { key: String },
    TapLabel { label: String },
    TypeText { text: String, password: bool },
    Goal { summary: String },
}

/// Detect explicit user requests to save the previous workflow.
///
/// Returns `Some(name)` (where `name` may be empty if the user did not supply
/// one, e.g. plain `"remember this workflow"`), or `None` for normal tasks.
pub fn parse_remember_workflow(text: &str) -> Option<String> {
    let trimmed = text.trim().trim_end_matches(['.', '!', '?']);
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let prefixes = [
        "remember this workflow as ",
        "save this workflow as ",
        "learn this workflow as ",
        "remember that workflow as ",
        "remember this as ",
        "save this as ",
        "remember workflow as ",
        "save workflow as ",
    ];
    for prefix in prefixes {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let offset = trimmed.len() - rest.len();
            let raw_name = trimmed[offset..]
                .trim()
                .trim_matches('"')
                .trim_matches('\'');
            if !raw_name.is_empty() {
                return Some(cap_chars(raw_name, MAX_WORKFLOW_NAME_CHARS));
            }
        }
    }
    const EXACT: [&str; 8] = [
        "remember this workflow",
        "save this workflow",
        "learn this workflow",
        "remember that workflow",
        "remember this routine",
        "save this routine",
        "remember this",
        "save workflow",
    ];
    if EXACT.iter().any(|phrase| lower == *phrase) {
        return Some(String::new());
    }
    None
}

/// Distill a captured run trace into safe, reusable workflow steps.
///
/// Password inputs are always dropped so secrets can never enter SQLite.
pub fn distill_trace(trace: &[RecordedStep]) -> Vec<AssistantWorkflowStep> {
    let mut out = Vec::new();
    for step in trace {
        if out.len() >= MAX_WORKFLOW_STEPS {
            break;
        }
        let converted = match step {
            RecordedStep::Open { target } if !target.trim().is_empty() => AssistantWorkflowStep {
                kind: "open".to_owned(),
                value: target.trim().to_owned(),
                label: format!("Open {}", target.trim()),
            },
            RecordedStep::Key { key } if !key.trim().is_empty() => AssistantWorkflowStep {
                kind: "key".to_owned(),
                value: key.trim().to_ascii_uppercase(),
                label: format!("Press {}", key.trim().to_ascii_uppercase()),
            },
            RecordedStep::TapLabel { label } if !label.trim().is_empty() => AssistantWorkflowStep {
                kind: "tap_label".to_owned(),
                value: label.trim().to_owned(),
                label: format!("Tap \"{}\"", cap_chars(label.trim(), 36)),
            },
            RecordedStep::TypeText { text, password } => {
                if *password || text.trim().is_empty() {
                    continue;
                }
                AssistantWorkflowStep {
                    kind: "act_goal".to_owned(),
                    value: format!(
                        "Type the relevant value (example: {}) into the active field",
                        cap_chars(text.trim(), 48)
                    ),
                    label: "Type value".to_owned(),
                }
            }
            RecordedStep::Goal { summary } if !summary.trim().is_empty() => AssistantWorkflowStep {
                kind: "act_goal".to_owned(),
                value: summary.trim().to_owned(),
                label: cap_chars(summary.trim(), 48),
            },
            _ => continue,
        };
        // Collapse exact consecutive duplicates (e.g. accidental double-open).
        if out.last().is_some_and(|prev: &AssistantWorkflowStep| {
            prev.kind == converted.kind && prev.value == converted.value
        }) {
            continue;
        }
        out.push(converted);
    }
    out
}

/// Derive a clean default workflow name from the original task request.
pub fn default_workflow_name(task: &str, steps: &[AssistantWorkflowStep]) -> String {
    let trimmed = task.trim();
    if !trimmed.is_empty() {
        return cap_chars(trimmed, 48);
    }
    if let Some(first) = steps.first() {
        return cap_chars(&first.label, 48);
    }
    "Saved workflow".to_owned()
}

/// Normalize text into lowercase alphanumeric tokens for cheap local matching.
fn tokens(text: &str) -> Vec<String> {
    const STOP: [&str; 12] = [
        "the", "a", "an", "to", "for", "and", "or", "in", "on", "of", "my", "please",
    ];
    text.to_ascii_lowercase()
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|tok| tok.len() >= 2 && !STOP.contains(tok))
        .map(str::to_owned)
        .collect()
}

/// Match a user task against saved workflows with zero LLM calls.
///
/// Requires exact normalized phrase match or strong token overlap (≥ 0.60)
/// so unrelated requests never trigger a saved workflow by accident.
pub fn match_workflow<'a>(
    query: &str,
    workflows: &'a [AssistantWorkflowInfo],
) -> Option<&'a AssistantWorkflowInfo> {
    let q_norm = query.trim().to_ascii_lowercase();
    if q_norm.is_empty() || workflows.is_empty() {
        return None;
    }
    let q_tokens = tokens(&q_norm);
    let mut best: Option<(&AssistantWorkflowInfo, f32)> = None;
    for wf in workflows {
        if wf.steps.is_empty() {
            continue;
        }
        let name_norm = wf.name.trim().to_ascii_lowercase();
        let trig_norm = wf.trigger_text.trim().to_ascii_lowercase();
        if (!name_norm.is_empty() && q_norm == name_norm)
            || (!trig_norm.is_empty() && q_norm == trig_norm)
        {
            return Some(wf);
        }
        if q_tokens.is_empty() {
            continue;
        }
        let name_score = overlap_score(&q_tokens, &tokens(&name_norm));
        let trig_score = overlap_score(&q_tokens, &tokens(&trig_norm));
        let score = name_score.max(trig_score);
        if score >= 0.60 && best.is_none_or(|(_, prev)| score > prev) {
            best = Some((wf, score));
        }
    }
    best.map(|(wf, _)| wf)
}

fn overlap_score(query: &[String], candidate: &[String]) -> f32 {
    if query.is_empty() || candidate.is_empty() {
        return 0.0;
    }
    let hits = candidate
        .iter()
        .filter(|tok| query.iter().any(|q| q == *tok))
        .count();
    if hits == 0 {
        return 0.0;
    }
    // Symmetric F1-like overlap so a 1-word query does not accidentally match a
    // 6-word workflow, and a verbose query still matches a short trigger name.
    let recall = hits as f32 / candidate.len() as f32;
    let precision = hits as f32 / query.len() as f32;
    (2.0 * precision * recall) / (precision + recall)
}

fn cap_chars(raw: &str, max: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= max {
        return trimmed.to_owned();
    }
    let mut out: String = trimmed.chars().take(max).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remember_phrase_is_strictly_explicit() {
        assert_eq!(
            parse_remember_workflow("remember this workflow as Pula lookup"),
            Some("Pula lookup".to_owned())
        );
        assert_eq!(
            parse_remember_workflow("Save this workflow."),
            Some(String::new())
        );
        assert_eq!(parse_remember_workflow("open settings"), None);
        assert_eq!(
            parse_remember_workflow("look up Pula and send it back"),
            None
        );
    }

    #[test]
    fn distill_drops_passwords_and_deduplicates() {
        let steps = distill_trace(&[
            RecordedStep::Open {
                target: "Firefox".to_owned(),
            },
            RecordedStep::Open {
                target: "Firefox".to_owned(),
            },
            RecordedStep::TypeText {
                text: "super-secret".to_owned(),
                password: true,
            },
            RecordedStep::TapLabel {
                label: "Search".to_owned(),
            },
        ]);
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0].kind, "open");
        assert_eq!(steps[1].kind, "tap_label");
    }

    #[test]
    fn matches_saved_workflow_by_name_or_overlap() {
        let wf = AssistantWorkflowInfo {
            id: "1".to_owned(),
            name: "Pula lookup".to_owned(),
            trigger_text: "copy number open firefox pula search".to_owned(),
            steps: vec![AssistantWorkflowStep {
                kind: "open".to_owned(),
                value: "Firefox".to_owned(),
                label: "Open Firefox".to_owned(),
            }],
            use_count: 0,
            created_at_ms: 0,
            updated_at_ms: 0,
        };
        assert!(match_workflow("Pula lookup", std::slice::from_ref(&wf)).is_some());
        assert!(match_workflow("run pula lookup", std::slice::from_ref(&wf)).is_some());
        assert!(match_workflow("open youtube", &[wf]).is_none());
    }
}
