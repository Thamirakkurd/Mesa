//! Pure Markdown export for one chat session (chat + Orchestrator/Table runs).
//!
//! Deterministic by construction — no timestamps or host paths — so exports
//! are golden-testable and byte-identical for the same rows.

use mesa_proto::{
    ChatMessage, MessageRole, MessageStatus, SectionSummary, SectionedRunSummary, SessionSummary,
    TableRunSummary,
};

fn status_word(status: MessageStatus) -> &'static str {
    match status {
        MessageStatus::Streaming => "streaming",
        MessageStatus::Complete => "complete",
        MessageStatus::Cancelled => "cancelled",
        MessageStatus::Error => "error",
    }
}

/// Append one fenced tool trace for a message with finished tool calls.
fn push_tool_trace(out: &mut String, message: &ChatMessage) {
    for call in &message.tool_trace {
        out.push_str("```tool ");
        out.push_str(&call.name);
        out.push('\n');
        if !call.arguments.is_empty() {
            out.push_str(&call.arguments);
            out.push('\n');
        }
        if let Some(result) = &call.result {
            out.push_str(result);
            out.push('\n');
        }
        if call.failed {
            out.push_str("(failed)\n");
        }
        out.push_str("```\n\n");
    }
}

/// Append one chat message block (`**User**` / `**Assistant (model)**`).
fn push_message(out: &mut String, session: &SessionSummary, message: &ChatMessage) {
    match message.role {
        MessageRole::User => {
            out.push_str("**User**\n\n");
            out.push_str(&message.content);
            out.push_str("\n\n");
            if !message.attachment_names.is_empty() {
                out.push_str("_Attachments: ");
                out.push_str(&message.attachment_names.join(", "));
                out.push_str("_\n\n");
            }
        }
        MessageRole::Assistant => {
            out.push_str(&format!("**Assistant ({})**\n\n", session.model_id));
            if !message.thinking.trim().is_empty() {
                out.push_str("<details><summary>Thinking</summary>\n\n");
                out.push_str(&message.thinking);
                out.push_str("\n\n</details>\n\n");
            }
            out.push_str(&message.content);
            out.push_str("\n\n");
        }
        MessageRole::System => {
            out.push_str("**System**\n\n");
            out.push_str(&message.content);
            out.push_str("\n\n");
        }
    }
    push_tool_trace(out, message);
    if let Some(error) = &message.error_text {
        if !error.is_empty() {
            out.push_str("**Error:** ");
            out.push_str(error);
            out.push_str("\n\n");
        }
    }
    if message.status != MessageStatus::Complete {
        out.push_str(&format!("_Status: {}_\n\n", status_word(message.status)));
    }
}

/// Append one parallel section of an Orchestrator run.
fn push_section(out: &mut String, section: &SectionSummary) {
    out.push_str(&format!(
        "#### {} ({})\n\n",
        section.title,
        section.status.as_str()
    ));
    if !section.provider_id.is_empty() || !section.model_id.is_empty() {
        out.push_str(&format!(
            "- Model: `{}` / `{}`\n",
            section.provider_id, section.model_id
        ));
    }
    if !section.output.is_empty() {
        out.push('\n');
        out.push_str(&section.output);
        out.push_str("\n\n");
    }
    if !section.error.is_empty() {
        out.push_str(&format!("**Error:** {}\n\n", section.error));
    }
}

/// Append one Orchestrator Mode run and its sections.
fn push_sectioned_run(out: &mut String, run: &SectionedRunSummary) {
    out.push_str(&format!(
        "### Orchestrator run ({})\n\n**Prompt:** {}\n\n",
        run.status.as_str(),
        run.prompt
    ));
    for section in &run.sections {
        push_section(out, section);
    }
    if !run.merged_output.is_empty() {
        out.push_str("#### Merged output\n\n");
        out.push_str(&run.merged_output);
        out.push_str("\n\n");
    }
}

/// Append one Table Mode run: prompt, seats, chair and synthesis.
fn push_table_run(out: &mut String, run: &TableRunSummary) {
    out.push_str(&format!(
        "### Table run ({})\n\n**Prompt:** {}\n\n**Chair:** `{}` / `{}`\n\n",
        run.status.as_str(),
        run.prompt,
        run.chair.provider_id,
        run.chair.model_id
    ));
    for seat in &run.seats {
        let label = if seat.label.is_empty() {
            mesa_proto::seat_label(seat.seat_index)
        } else {
            seat.label.clone()
        };
        out.push_str(&format!(
            "#### {} (`{}` / `{}`) — {}\n\n",
            label,
            seat.provider_id,
            seat.model_id,
            seat.status.as_str()
        ));
        if !seat.content.is_empty() {
            out.push_str(&seat.content);
            out.push_str("\n\n");
        }
        if !seat.error.is_empty() {
            out.push_str(&format!("**Error:** {}\n\n", seat.error));
        }
    }
    if !run.synthesis.is_empty() {
        out.push_str("#### Chair synthesis\n\n");
        out.push_str(&run.synthesis);
        out.push_str("\n\n");
    }
}

/// Render one session as a Markdown transcript: `# title`, one
/// `**User**` / `**Assistant (model)**` block per message with fenced tool
/// traces, then every Orchestrator and Table run recorded for the session.
pub fn export_markdown(
    session: &SessionSummary,
    messages: &[ChatMessage],
    sectioned_runs: &[SectionedRunSummary],
    table_runs: &[TableRunSummary],
) -> String {
    let mut out = format!("# {}\n\n", session.title);
    out.push_str(&format!(
        "Provider: `{}` · Model: `{}`\n\n---\n\n",
        session.provider_id, session.model_id
    ));
    for message in messages {
        push_message(&mut out, session, message);
    }
    if !sectioned_runs.is_empty() {
        out.push_str("## Orchestrator runs\n\n");
        for run in sectioned_runs {
            push_sectioned_run(&mut out, run);
        }
    }
    if !table_runs.is_empty() {
        out.push_str("## Table Mode\n\n");
        for run in table_runs {
            push_table_run(&mut out, run);
        }
    }
    out
}

/// Filesystem-safe export slug for a session title: lowercase ASCII words
/// joined by `-`, at most 48 chars, `session` when nothing usable remains.
pub fn export_slug(title: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = true;
    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash {
            slug.push('-');
            last_dash = true;
        }
    }
    let slug = slug.trim_end_matches('-');
    let slug: String = slug.chars().take(48).collect();
    let slug = slug.trim_end_matches('-');
    if slug.is_empty() {
        "session".to_owned()
    } else {
        slug.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use mesa_proto::{
        ChatMessage, MessageRole, MessageStatus, SessionSummary, TableRunSummary, TableSeatRef,
        TableSeatSummary, ThinkingLevel, ToolCallDelta,
    };

    use super::{export_markdown, export_slug};

    fn session() -> SessionSummary {
        SessionSummary {
            id: "s1".to_owned(),
            title: "Fix parser".to_owned(),
            provider_id: "anthropic".to_owned(),
            model_id: "claude-sonnet-5-5".to_owned(),
            thinking_level: ThinkingLevel::Off,
            created_at_ms: 1,
            updated_at_ms: 2,
            project_id: None,
        }
    }

    fn message(role: MessageRole, content: &str) -> ChatMessage {
        ChatMessage {
            id: "m".to_owned(),
            session_id: "s1".to_owned(),
            role,
            content: content.to_owned(),
            thinking: String::new(),
            status: MessageStatus::Complete,
            error_text: None,
            input_tokens: None,
            output_tokens: None,
            created_at_ms: 1,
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

    #[test]
    fn export_slug_normalizes_titles() {
        assert_eq!(export_slug("Hello, World!  Again"), "hello-world-again");
        assert_eq!(export_slug("  --Fix (parser)-- "), "fix-parser");
        assert_eq!(export_slug(""), "session");
        assert_eq!(export_slug("مێزە"), "session");
        assert_eq!(export_slug(&"a".repeat(60)).len(), 48);
    }

    #[test]
    fn export_markdown_golden_shape() {
        let mut assistant = message(MessageRole::Assistant, "Done.");
        assistant.thinking = "reasoned".to_owned();
        assistant.tool_trace = vec![ToolCallDelta {
            id: "c1".to_owned(),
            name: "read_file".to_owned(),
            arguments: "{\"path\":\"a.rs\"}".to_owned(),
            result: Some("fn main() {}".to_owned()),
            failed: false,
        }];
        let table = TableRunSummary {
            id: "t1".to_owned(),
            session_id: "s1".to_owned(),
            prompt: "Pick a color".to_owned(),
            chair: TableSeatRef {
                provider_id: "anthropic".to_owned(),
                model_id: "claude-sonnet-5-5".to_owned(),
            },
            read_only_ctx: true,
            cross_critique: false,
            status: mesa_proto::TableRunStatus::Completed,
            seats: vec![TableSeatSummary {
                id: "seat1".to_owned(),
                run_id: "t1".to_owned(),
                session_id: "s1".to_owned(),
                seat_index: 0,
                label: "Seat A".to_owned(),
                provider_id: "openai".to_owned(),
                model_id: "gpt-5".to_owned(),
                round: 1,
                content: "Blue".to_owned(),
                error: String::new(),
                status: mesa_proto::TableSeatStatus::Completed,
            }],
            synthesis: "Blue wins".to_owned(),
            created_at_ms: 3,
        };
        let markdown = export_markdown(
            &session(),
            &[message(MessageRole::User, "Please fix it"), assistant],
            &[],
            &[table],
        );
        let expected = concat!(
            "# Fix parser\n\n",
            "Provider: `anthropic` · Model: `claude-sonnet-5-5`\n\n---\n\n",
            "**User**\n\nPlease fix it\n\n",
            "**Assistant (claude-sonnet-5-5)**\n\n",
            "<details><summary>Thinking</summary>\n\nreasoned\n\n</details>\n\n",
            "Done.\n\n",
            "```tool read_file\n{\"path\":\"a.rs\"}\nfn main() {}\n```\n\n",
            "## Table Mode\n\n",
            "### Table run (completed)\n\n**Prompt:** Pick a color\n\n",
            "**Chair:** `anthropic` / `claude-sonnet-5-5`\n\n",
            "#### Seat A (`openai` / `gpt-5`) — completed\n\nBlue\n\n",
            "#### Chair synthesis\n\nBlue wins\n\n",
        );
        assert_eq!(markdown, expected);
    }
}
