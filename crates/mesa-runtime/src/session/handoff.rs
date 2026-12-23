//! Bounded chat + Orchestrator-run transcripts handed to a fresh model.
//!
//! Every cross-model / cross-mode turn (a new CLI session, an Orchestrator
//! stage, an API turn after Orchestrator runs) receives one block built
//! here. Messages and runs are interleaved in chronological order, the
//! newest items always win the budget, and long outputs keep their tail,
//! where agents put their final summary and "not done" lists.

use mesa_proto::{
    ChatMessage, MessageRole, MessageStatus, SectionedRunStatus, SectionedRunSummary,
};

const MAX_MESSAGES: usize = 12;
const MAX_RUNS: usize = 4;
const MAX_MESSAGE_CHARS: usize = 1_500;
const MAX_RUN_CHARS: usize = 4_000;
const MAX_TOTAL_CHARS: usize = 16_000;
const HEADER: &str = "[Previous conversation in this chat]\n";
const UNSEEN_HEADER: &str = "[Orchestrator runs in this chat since your last reply]\n";

/// Format recent messages and Orchestrator runs into one handoff block.
///
/// `runs` may arrive in any order (SQLite lists them newest first); they
/// are re-sorted by start time and only the newest [`MAX_RUNS`] are kept.
pub(crate) fn format_chat_handoff(
    messages: &[ChatMessage],
    runs: &[SectionedRunSummary],
    skip_assistant_id: Option<&str>,
    skip_latest_user: Option<&str>,
) -> String {
    let mut items = message_items(messages, skip_assistant_id, skip_latest_user);
    items.extend(newest_runs(runs, MAX_RUNS).into_iter().filter_map(run_item));
    // Stable sort: equal timestamps keep messages before runs.
    items.sort_by_key(|(at, _)| *at);
    assemble(HEADER, items)
}

/// Runs a resumed CLI session has not seen: every run that started after
/// the newest finished assistant reply (other than the turn being built).
pub(crate) fn format_unseen_runs(
    messages: &[ChatMessage],
    runs: &[SectionedRunSummary],
    skip_assistant_id: Option<&str>,
) -> String {
    let last_reply = messages
        .iter()
        .filter(|m| {
            m.role == MessageRole::Assistant
                && skip_assistant_id != Some(m.id.as_str())
                && m.status != MessageStatus::Streaming
        })
        .map(|m| m.created_at_ms)
        .max()
        .unwrap_or(0);
    let unseen: Vec<SectionedRunSummary> = runs
        .iter()
        .filter(|run| run.created_at_ms > last_reply)
        .cloned()
        .collect();
    let items: Vec<(u64, String)> = newest_runs(&unseen, MAX_RUNS)
        .into_iter()
        .filter_map(run_item)
        .collect();
    assemble(UNSEEN_HEADER, items)
}

fn message_items(
    messages: &[ChatMessage],
    skip_assistant_id: Option<&str>,
    skip_latest_user: Option<&str>,
) -> Vec<(u64, String)> {
    let mut filtered: Vec<&ChatMessage> = messages
        .iter()
        .filter(|m| {
            skip_assistant_id != Some(m.id.as_str())
                && m.status != MessageStatus::Streaming
                && !m.content.trim().is_empty()
        })
        .collect();
    // Drop the just-inserted current user message so it isn't duplicated.
    if let Some(current) = skip_latest_user.map(str::trim).filter(|s| !s.is_empty()) {
        if filtered
            .last()
            .is_some_and(|m| m.role == MessageRole::User && m.content.trim() == current)
        {
            filtered.pop();
        }
    }
    let start = filtered.len().saturating_sub(MAX_MESSAGES);
    filtered[start..]
        .iter()
        .map(|msg| {
            let role = match msg.role {
                MessageRole::User => "User",
                MessageRole::Assistant => "Assistant",
                MessageRole::System => "System",
            };
            let body = clip_middle(msg.content.trim(), MAX_MESSAGE_CHARS);
            (msg.created_at_ms, format!("{role}: {body}"))
        })
        .collect()
}

/// The `limit` most recent finished runs, oldest first. A live run is the
/// one being built right now (a session runs one at a time), so it is
/// never handed to its own stages as "previous conversation".
fn newest_runs(runs: &[SectionedRunSummary], limit: usize) -> Vec<&SectionedRunSummary> {
    let mut sorted: Vec<&SectionedRunSummary> = runs
        .iter()
        .filter(|run| {
            !matches!(
                run.status,
                SectionedRunStatus::Running
                    | SectionedRunStatus::Merging
                    | SectionedRunStatus::AwaitingApproval
            )
        })
        .collect();
    sorted.sort_by_key(|run| run.created_at_ms);
    let start = sorted.len().saturating_sub(limit);
    sorted.split_off(start)
}

fn run_item(run: &SectionedRunSummary) -> Option<(u64, String)> {
    let prompt = clip_middle(run.prompt.trim(), 600);
    let output = clip_middle(strip_tool_lines(&run.merged_output).trim(), MAX_RUN_CHARS);
    if prompt.is_empty() && output.is_empty() {
        return None;
    }
    Some((
        run.created_at_ms,
        format!(
            "Orchestrator run ({}):\nUser: {prompt}\nResult: {output}",
            run.status.as_str()
        ),
    ))
}

/// Keep the newest items that fit [`MAX_TOTAL_CHARS`] (counted in chars, not
/// bytes, so Kurdish/Arabic/CJK history is not penalised 2-3x), in
/// chronological order. If even the newest item alone is too big it is cut to
/// its tail on a char boundary rather than dropping the whole block.
fn assemble(header: &str, items: Vec<(u64, String)>) -> String {
    if items.is_empty() {
        return String::new();
    }
    let mut kept: Vec<String> = Vec::new();
    let mut used = header.chars().count();
    for (_, part) in items.into_iter().rev() {
        let len = part.chars().count();
        if used + len + 2 > MAX_TOTAL_CHARS {
            if kept.is_empty() {
                let room = MAX_TOTAL_CHARS.saturating_sub(used + 2);
                if room > 0 {
                    kept.push(part.chars().skip(len - room).collect());
                }
            }
            break;
        }
        used += len + 2;
        kept.push(part);
    }
    if kept.is_empty() {
        return String::new();
    }
    kept.reverse();
    let mut out = String::from(header);
    out.push_str(&kept.join("\n\n"));
    out
}

/// Drop legacy `▸ tool {json} → result` lines persisted in older outputs.
pub(crate) fn strip_tool_lines(text: &str) -> String {
    text.lines()
        .filter(|line| !line.trim_start().starts_with('▸'))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Clip `text` to about `max` chars, keeping the head and the (longer) tail.
pub(crate) fn clip_middle(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_owned();
    }
    let head_len = max / 3;
    let tail_len = max - head_len;
    let head: String = text.chars().take(head_len).collect();
    let tail: String = text.chars().skip(count - tail_len).collect();
    format!("{head}\n…[middle truncated]…\n{tail}")
}

#[cfg(test)]
mod tests {
    use mesa_proto::{
        ChatMessage, MessageRole, MessageStatus, SectionedRunStatus, SectionedRunSummary,
    };

    use super::{clip_middle, format_chat_handoff, format_unseen_runs, strip_tool_lines};

    fn message(id: &str, role: MessageRole, content: &str, at: u64) -> ChatMessage {
        ChatMessage {
            id: id.to_owned(),
            session_id: "s1".to_owned(),
            role,
            content: content.to_owned(),
            thinking: String::new(),
            status: MessageStatus::Complete,
            error_text: None,
            input_tokens: None,
            output_tokens: None,
            created_at_ms: at,
            attachment_names: Vec::new(),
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

    fn run(id: &str, prompt: &str, output: &str, at: u64) -> SectionedRunSummary {
        SectionedRunSummary {
            id: id.to_owned(),
            prompt: prompt.to_owned(),
            status: SectionedRunStatus::Completed,
            merged_output: output.to_owned(),
            created_at_ms: at,
            ..SectionedRunSummary::default()
        }
    }

    #[test]
    fn handoff_interleaves_by_time_without_duplicating_current() {
        let messages = vec![
            message("m1", MessageRole::User, "Check the CSS", 10),
            message("m2", MessageRole::Assistant, "Found the stutter.", 20),
            message("m3", MessageRole::User, "Now fix it", 40),
        ];
        let runs = vec![run("r1", "Plan the fix", "Step 1: edit mesa.css", 30)];
        let handoff = format_chat_handoff(&messages, &runs, Some("m4"), Some("Now fix it"));
        assert!(!handoff.contains("Now fix it"));
        let found = handoff.find("Found the stutter.").unwrap();
        let ran = handoff.find("Step 1: edit mesa.css").unwrap();
        assert!(found < ran, "runs must sit at their place in time");
    }

    #[test]
    fn handoff_keeps_the_newest_runs_when_sqlite_lists_newest_first() {
        // SQLite returns runs `ORDER BY created_at_ms DESC`.
        let runs: Vec<SectionedRunSummary> = (0..6u64)
            .rev()
            .map(|n| {
                run(
                    &format!("r{n}"),
                    &format!("task {n}"),
                    &format!("out {n}"),
                    n,
                )
            })
            .collect();
        let handoff = format_chat_handoff(&[], &runs, None, None);
        for n in 2..6 {
            assert!(handoff.contains(&format!("out {n}")), "run {n} missing");
        }
        assert!(!handoff.contains("out 0") && !handoff.contains("out 1"));
        assert!(handoff.find("out 2").unwrap() < handoff.find("out 5").unwrap());
    }

    #[test]
    fn long_run_output_keeps_its_tail_and_drops_tool_lines() {
        let body = format!(
            "start\n▸ Bash {{\"command\":\"ls\"}} → ok\n{}\nNot done: Skills",
            "x".repeat(9_000)
        );
        let handoff = format_chat_handoff(&[], &[run("r1", "Waves", &body, 1)], None, None);
        assert!(handoff.contains("Not done: Skills"));
        assert!(!handoff.contains("▸ Bash"));
        assert!(handoff.contains("[middle truncated]"));
    }

    #[test]
    fn unseen_runs_are_those_after_the_last_reply() {
        let messages = vec![
            message("m1", MessageRole::Assistant, "old reply", 50),
            message("m2", MessageRole::Assistant, "", 90),
        ];
        let runs = vec![
            run("r1", "before", "seen", 40),
            run("r2", "after", "new", 60),
        ];
        let block = format_unseen_runs(&messages, &runs, Some("m2"));
        assert!(block.contains("new") && !block.contains("seen"));
        assert!(format_unseen_runs(&messages, &runs[..1], Some("m2")).is_empty());
    }

    #[test]
    fn live_runs_are_not_handed_to_their_own_stages() {
        let mut live = run("r2", "current task", "", 20);
        live.status = SectionedRunStatus::Running;
        let handoff = format_chat_handoff(&[], &[live, run("r1", "old", "done", 10)], None, None);
        assert!(handoff.contains("done") && !handoff.contains("current task"));
    }

    #[test]
    fn non_ascii_history_is_budgeted_in_chars_not_bytes() {
        // 3-byte chars: 12 x 1,500 chars is ~54 KB of bytes but only the
        // newest ~10 fit the 16,000-char budget; it must never come back empty.
        let messages: Vec<ChatMessage> = (0..12u64)
            .map(|n| message(&format!("m{n}"), MessageRole::User, &"漢".repeat(1_400), n))
            .collect();
        let handoff = format_chat_handoff(&messages, &[], None, None);
        assert!(!handoff.is_empty());
        assert!(handoff.chars().count() <= 16_000);
        assert!(handoff.matches("User: ").count() >= 8);

        // A single oversized item is cut on a char boundary, not dropped.
        let big = run("r1", "ئەمە", &"ك".repeat(3_900), 1);
        let handoff = format_chat_handoff(&[], &[big], None, None);
        assert!(handoff.starts_with("[Previous conversation"));
        assert!(handoff.contains("Orchestrator run"));
    }

    #[test]
    fn clipping_and_stripping_helpers() {
        assert_eq!(clip_middle("short", 10), "short");
        let clipped = clip_middle(&"a".repeat(30), 9);
        assert!(clipped.starts_with("aaa\n") && clipped.ends_with("\naaaaaa"));
        assert_eq!(strip_tool_lines("a\n  ▸ Edit {}\nb"), "a\nb");
    }
}
