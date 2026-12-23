//! Text of exactly one chat item, for the Copy and Select text actions.
//!
//! Every function here returns the source of **one** message, one
//! Orchestrator report or one Table item. None of them can see a neighbour,
//! an attachment, hidden reasoning, a tool trace or the full session, so a
//! copy can never sweep up adjacent chat content.

use crate::{ChatMessage, MessageStatus, SectionedRunStatus, SectionedRunSummary};

/// Source text of the message with exactly this id.
///
/// `live` is the text a streaming reply currently shows; it is used only
/// for a message that is still streaming, so a settled message always
/// copies its persisted source. The text is returned untouched (Markdown,
/// code fences, indentation, blank lines, URLs, emoji, right-to-left
/// scripts). `None` when the id is unknown or the body is empty.
pub fn message_copy_text<'a>(
    messages: impl IntoIterator<Item = &'a ChatMessage>,
    id: &str,
    live: Option<&str>,
) -> Option<String> {
    let message = messages.into_iter().find(|message| message.id == id)?;
    let text = match live {
        Some(live) if message.status == MessageStatus::Streaming => live,
        _ => message.content.as_str(),
    };
    non_blank(text)
}

/// `text` when it has any visible character, else `None`.
pub fn non_blank(text: &str) -> Option<String> {
    (!text.trim().is_empty()).then(|| text.to_owned())
}

/// Remove persisted legacy `▸` tool-activity lines outside Markdown code
/// fences while keeping clean text, line endings, whitespace and code
/// examples intact. Shared by the UI renderer, Copy and Select text so
/// legacy runs never leak hidden tool arguments onto the clipboard.
pub fn visible_run_text(text: &str) -> String {
    if !text.contains('▸') {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut fence: Option<(char, usize)> = None;
    let mut dropped_any = false;
    for segment in text.split_inclusive('\n') {
        let body = segment.strip_suffix('\n').unwrap_or(segment);
        let body = body.strip_suffix('\r').unwrap_or(body);
        if let Some((fc, flen)) = fence {
            out.push_str(segment);
            if is_closing_fence(body, fc, flen) {
                fence = None;
            }
            continue;
        }
        if let Some(opened) = opening_fence(body) {
            fence = Some(opened);
            out.push_str(segment);
            continue;
        }
        if body.trim_start().starts_with('▸') {
            dropped_any = true;
            continue;
        }
        out.push_str(segment);
    }
    if !dropped_any {
        return text.to_owned();
    }
    if !text.ends_with('\n') && out.ends_with('\n') {
        out.pop();
        if out.ends_with('\r') && !text.ends_with("\r\n") {
            out.pop();
        }
    }
    out
}

/// Opening Markdown code fence (` ``` ` or `~~~`, up to 3 leading spaces).
fn opening_fence(line: &str) -> Option<(char, usize)> {
    let trimmed = strip_up_to_three_spaces(line);
    let ch = trimmed.chars().next()?;
    if ch != '`' && ch != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == ch).count();
    if count < 3 {
        return None;
    }
    let rest = &trimmed[count..];
    if ch == '`' && rest.contains('`') {
        return None;
    }
    Some((ch, count))
}

/// Whether `line` closes an open fence of `(fence_char, fence_len)`.
fn is_closing_fence(line: &str, fence_char: char, fence_len: usize) -> bool {
    let trimmed = strip_up_to_three_spaces(line);
    let count = trimmed.chars().take_while(|&c| c == fence_char).count();
    count >= fence_len && trimmed[count..].trim().is_empty()
}

fn strip_up_to_three_spaces(line: &str) -> &str {
    let spaces = line.bytes().take(3).take_while(|&b| b == b' ').count();
    &line[spaces..]
}

/// Whether a run has stopped, so its report is complete.
pub fn run_is_settled(status: SectionedRunStatus) -> bool {
    matches!(
        status,
        SectionedRunStatus::Completed | SectionedRunStatus::Failed | SectionedRunStatus::Cancelled
    )
}

/// Complete report of one settled Orchestrator run, for **Copy report**.
///
/// The run's `merged_output` already holds the Executor and Fix outputs and
/// the verdict, so it is copied once and never repeated. Without it (a
/// failed or incomplete run) a readable report is built from the visible
/// step titles, outputs, errors and verdict, in order. The original prompt
/// is not part of the report. `None` while the run is still working or when
/// there is nothing to report.
pub fn run_report_text(run: &SectionedRunSummary) -> Option<String> {
    if !run_is_settled(run.status) {
        return None;
    }
    if !run.merged_output.trim().is_empty() {
        let visible = visible_run_text(&run.merged_output);
        if !visible.trim().is_empty() {
            return Some(visible);
        }
    }
    let mut parts: Vec<String> = Vec::new();
    for step in &run.sections {
        let mut part = format!("## {}", step.title);
        let body = step_report_body(&step.title, &step.output);
        if !body.is_empty() {
            part.push_str("\n\n");
            part.push_str(&body);
        }
        if !step.error.trim().is_empty() {
            part.push_str("\n\nError: ");
            part.push_str(step.error.trim());
        }
        if !body.is_empty() || !step.error.trim().is_empty() {
            parts.push(part);
        }
    }
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

/// Report body of one step: a Review step reads as its normalised verdict
/// when it has one, every other step as its visible output.
fn step_report_body(title: &str, output: &str) -> String {
    if title.starts_with("Review") {
        let outcome = crate::parse_review(output);
        if outcome.incomplete_reason().is_none() {
            return outcome.summary();
        }
    }
    visible_run_text(output).trim().to_owned()
}

/// Message shown when the clipboard refused a copy. It points at the
/// isolated Select text control and never offers the full chat instead.
pub fn copy_failure_note(what: &str) -> String {
    format!("Couldn't copy the {what} automatically. Select the text below and copy it by hand.")
}

#[cfg(test)]
mod tests {
    use super::{
        copy_failure_note, message_copy_text, non_blank, run_is_settled, run_report_text,
        visible_run_text,
    };
    use crate::{
        ChatMessage, MessageRole, MessageStatus, SectionStatus, SectionSummary, SectionedRunStatus,
        SectionedRunSummary,
    };

    fn message(id: &str, content: &str, status: MessageStatus) -> ChatMessage {
        ChatMessage {
            id: id.to_owned(),
            session_id: "s1".to_owned(),
            role: MessageRole::Assistant,
            content: content.to_owned(),
            thinking: "hidden reasoning".to_owned(),
            status,
            error_text: None,
            input_tokens: None,
            output_tokens: None,
            created_at_ms: 0,
            attachment_names: vec!["secret.png".to_owned()],
            tool_trace: Vec::new(),
            thinking_steps: Vec::new(),
            tool_places: Vec::new(),
            cached_input_tokens: 0,
            thinking_tokens: 0,
            vision_images: 0,
            usage_cost_micro_usd: 0,
            usage_billing: String::new(),
        }
    }

    fn step(title: &str, output: &str, error: &str) -> SectionSummary {
        SectionSummary {
            id: format!("id-{title}"),
            run_id: "run".to_owned(),
            session_id: "s1".to_owned(),
            title: title.to_owned(),
            status: SectionStatus::Completed,
            output: output.to_owned(),
            error: error.to_owned(),
            provider_id: String::new(),
            model_id: String::new(),
        }
    }

    #[test]
    fn copy_selects_exactly_the_message_with_that_id() {
        let list = [
            message("a", "FIRST-A middle LAST-A", MessageStatus::Complete),
            message("b", "FIRST-B middle LAST-B", MessageStatus::Complete),
            message("c", "FIRST-C middle LAST-C", MessageStatus::Complete),
        ];
        let copied = message_copy_text(&list, "b", None);
        assert_eq!(copied.as_deref(), Some("FIRST-B middle LAST-B"));
        let text = copied.unwrap_or_default();
        for neighbour in ["FIRST-A", "LAST-A", "FIRST-C", "LAST-C"] {
            assert!(!text.contains(neighbour), "{neighbour}");
        }
        // The hidden reasoning, attachment names and usage never leak in.
        assert!(!text.contains("hidden reasoning"));
        assert!(!text.contains("secret.png"));
        assert_eq!(message_copy_text(&list, "missing", None), None);
    }

    #[test]
    fn copy_preserves_source_text_exactly() {
        let source = "# عنوان\n\n    indented\n\n```rust\nfn main() {}\n```\n\
                      https://example.com/a?b=1 🙂 کوردی\n";
        let list = [message("m", source, MessageStatus::Complete)];
        assert_eq!(message_copy_text(&list, "m", None).as_deref(), Some(source));
    }

    #[test]
    fn a_streaming_reply_copies_the_visible_snapshot_only() {
        let list = [message("m", "persisted prefix", MessageStatus::Streaming)];
        let live = Some("persisted prefix and live tail");
        let copied = message_copy_text(&list, "m", live);
        assert_eq!(copied.as_deref(), live);
        // A settled message ignores any stale live text.
        let done = [message("m", "final", MessageStatus::Complete)];
        let settled = message_copy_text(&done, "m", live);
        assert_eq!(settled.as_deref(), Some("final"));
    }

    #[test]
    fn blank_bodies_cannot_be_copied() {
        let list = [message("m", " \n\t", MessageStatus::Complete)];
        assert_eq!(message_copy_text(&list, "m", None), None);
        assert_eq!(non_blank(""), None);
        assert_eq!(non_blank("x").as_deref(), Some("x"));
    }

    #[test]
    fn report_copies_merged_output_once() {
        let merged = "## Execute\n\nDone\n\n## Fix 3\n\nFixed\n\nReview: PASS";
        let run = SectionedRunSummary {
            status: SectionedRunStatus::Completed,
            merged_output: merged.to_owned(),
            sections: vec![step("Execute", "Done", ""), step("Fix 3", "Fixed", "")],
            ..SectionedRunSummary::default()
        };
        let report = run_report_text(&run).unwrap_or_default();
        assert_eq!(report, merged);
        assert_eq!(report.matches("## Execute").count(), 1);
        assert_eq!(report.matches("Review: PASS").count(), 1);
    }

    #[test]
    fn failed_run_without_merged_output_gets_a_readable_report() {
        let raw = r#"{"pass":false,"issues":[{"file":"a.rs","detail":"bug"}]}"#;
        let run = SectionedRunSummary {
            status: SectionedRunStatus::Failed,
            sections: vec![
                step("Execute", "Changed a.rs", ""),
                step("Review", raw, ""),
                step("Fix 1", "", "provider error"),
                step("Review 2", "", ""),
            ],
            ..SectionedRunSummary::default()
        };
        let report = run_report_text(&run).unwrap_or_default();
        let titles: Vec<usize> = ["## Execute", "## Review", "## Fix 1"]
            .iter()
            .filter_map(|title| report.find(title))
            .collect();
        assert_eq!(titles.len(), 3);
        assert!(titles.windows(2).all(|pair| pair[0] < pair[1]), "in order");
        assert!(report.contains("Changed a.rs"));
        assert!(report.contains("Review: FAIL (1 issue(s))\n- a.rs: bug"));
        assert!(!report.contains(r#""pass""#), "raw JSON is not reported");
        assert!(report.contains("Error: provider error"));
        assert!(!report.contains("## Review 2"), "empty steps are skipped");
    }

    #[test]
    fn unfinished_or_empty_runs_have_no_report() {
        let mut run = SectionedRunSummary {
            status: SectionedRunStatus::Running,
            merged_output: "partial".to_owned(),
            ..SectionedRunSummary::default()
        };
        assert_eq!(run_report_text(&run), None);
        assert!(!run_is_settled(SectionedRunStatus::AwaitingApproval));
        run.status = SectionedRunStatus::Failed;
        run.merged_output.clear();
        assert_eq!(run_report_text(&run), None);
    }

    #[test]
    fn failure_note_offers_selection_never_the_whole_chat() {
        let note = copy_failure_note("message");
        assert!(note.contains("Select the text"));
        assert!(!note.to_lowercase().contains("export"));
        assert!(!note.to_lowercase().contains("chat"));
    }

    #[test]
    fn visible_run_text_strips_legacy_tool_lines_and_keeps_clean_reports_intact() {
        // Clean report with CRLF, trailing newline, fenced code `▸`, and inline `▸`
        // must remain byte-for-byte identical.
        let clean = "## Execute\r\n\r\n```text\r\n▸ prompt in user code\r\n```\r\n\
                     Inline arrow a ▸ b\r\n";
        assert_eq!(visible_run_text(clean), clean);

        // Legacy output with hidden synthetic tool argument drops only tool lines.
        let arg = "SYNTHETIC_TOOL_ARG_42";
        let legacy = format!(
            "Done.\n▸ Bash {{\"command\":\"echo {arg}\"}} → ok\n  \
             ▸ Edit {{\"arg\":\"{arg}\"}}\nNext."
        );
        let cleaned = visible_run_text(&legacy);
        assert_eq!(cleaned, "Done.\nNext.");
        assert!(!cleaned.contains(arg));

        // Trailing legacy tool line does not introduce an extra newline.
        let trailing = format!("Done.\n▸ read_file {{\"path\":\"{arg}\"}} → data");
        assert_eq!(visible_run_text(&trailing), "Done.");

        // Normal user messages with `▸` are never touched by message_copy_text.
        let user_msg = format!("User literal\n▸ Bash {arg}");
        let list = [ChatMessage {
            role: MessageRole::User,
            ..message("u1", &user_msg, MessageStatus::Complete)
        }];
        assert_eq!(
            message_copy_text(&list, "u1", None).as_deref(),
            Some(user_msg.as_str())
        );
    }

    #[test]
    fn report_strips_legacy_tool_lines_in_both_merged_and_fallback_paths() {
        let arg = "SYNTHETIC_LEGACY_ARG_9001";
        let merged = format!(
            "## Execute\n\nImplemented.\n▸ Bash {{\"cmd\":\"{arg}\"}} → ok\n\nReview: PASS"
        );
        let merged_run = SectionedRunSummary {
            status: SectionedRunStatus::Completed,
            merged_output: merged,
            sections: vec![step("Execute", "Implemented.", "")],
            ..SectionedRunSummary::default()
        };
        let report = run_report_text(&merged_run).unwrap_or_default();
        assert!(!report.contains(arg), "{report}");
        assert!(report.contains("Implemented."));
        assert_eq!(report.matches("## Execute").count(), 1);

        // Fallback path (failed run with no merged_output).
        let fallback_run = SectionedRunSummary {
            status: SectionedRunStatus::Failed,
            sections: vec![
                step(
                    "Execute",
                    &format!("Partial.\n▸ grep_search {{\"q\":\"{arg}\"}} → hit"),
                    "",
                ),
                step(
                    "Review",
                    &format!("No verdict yet.\n▸ read_file {{\"p\":\"{arg}\"}} → src"),
                    "Review incomplete",
                ),
            ],
            ..SectionedRunSummary::default()
        };
        let fallback_report = run_report_text(&fallback_run).unwrap_or_default();
        assert!(!fallback_report.contains(arg), "{fallback_report}");
        assert!(fallback_report.contains("Partial."));
        assert!(fallback_report.contains("No verdict yet."));
        assert!(fallback_report.contains("Error: Review incomplete"));
    }
}
