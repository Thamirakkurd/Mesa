//! One chat turn: plain user text, or streaming Markdown assistant text.
//!
//! Completed Markdown blocks are rendered to HTML once. A streaming turn's
//! tail and open fence are re-rendered each tick without touching settled
//! HTML, which keeps the 30 Hz coalescing loop cheap.

use dioxus::prelude::*;
use mesa_proto::{
    auth_required_harness, ClientBody, HarnessOp, MessageRole, MessageStatus, ToolCallDelta,
    TurnCheckpointSummary, AUTH_REQUIRED_PREFIX,
};

use crate::app_model::{ActiveStreamState, AppModel, MessageView};
use crate::bridge;
use crate::chat::{Block, TailView};
use crate::components::icons::{Icon, IconName};
use crate::components::overlay::Overlay;

/// Checkpoint pill file count with correct singular/plural (`1 file`).
pub fn files_label(n: u32) -> String {
    if n == 1 {
        "1 file".to_owned()
    } else {
        format!("{n} files")
    }
}

/// Bounded data for the inline checkpoint pill; ids are pre-cloned so each
/// event closure owns its own value.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PillData {
    files: u32,
    insertions: u32,
    deletions: u32,
    reverted: bool,
    diff_id: String,
    revert_id: String,
}

/// Owned ids/text for the per-message `⋯` action menu closures.
#[derive(Debug, Clone, PartialEq, Eq)]
struct MenuData {
    content: String,
    message_id: String,
    session_id: String,
}

/// A single message row, keyed by its persisted id so a turn keeps its
/// identity across snapshots, deltas and renderer reattach. The DOM id
/// (`msg-<id>`) is the search-jump scroll target.
#[component]
pub fn MessageRow(
    mut app: Signal<AppModel>,
    stream: Signal<ActiveStreamState>,
    view: MessageView,
    mut overlay: Signal<Overlay>,
    checkpoint: Option<TurnCheckpointSummary>,
    is_last: bool,
) -> Element {
    let view = live_view(view, stream);
    let key = view.msg.id.clone();
    let is_user = view.msg.role == MessageRole::User;
    let class = if is_user {
        "msg-row user"
    } else {
        "msg-row assistant"
    };
    let inner = if is_user {
        let names = view.msg.attachment_names.clone();
        rsx! {
            div { class: "msg-user",
                if !names.is_empty() {
                    div { class: "msg-attachments",
                        for name in names {
                            span { class: "attachment-chip inert", "📎 {name}" }
                        }
                    }
                }
                "{view.msg.content}"
            }
        }
    } else {
        assistant_content(&view, overlay, is_last)
    };
    let pill = checkpoint
        .filter(|row| row.files_changed > 0)
        .map(|row| PillData {
            files: row.files_changed,
            insertions: row.insertions,
            deletions: row.deletions,
            reverted: row.reverted,
            diff_id: row.message_id.clone(),
            revert_id: row.message_id,
        });
    let menu = MenuData {
        content: view.msg.content.clone(),
        message_id: view.msg.id.clone(),
        session_id: view.msg.session_id.clone(),
    };
    let footer = if app.read().usage_footer_enabled && !is_user {
        crate::app_model::usage_footer_text(&view.msg)
    } else {
        None
    };
    let dom_id = format!("msg-{key}");
    rsx! {
        div { key: "{key}", id: "{dom_id}", class: "{class}",
            {inner}
            if let Some(text) = footer {
                div { class: "msg-usage", "{text}" }
            }
            MessageMenu { menu }
            if let Some(pill) = pill {
                CheckpointPill { app, overlay, pill }
            }
        }
    }
}

/// A streaming row renders its live tail from the stream signal; this
/// conditional read is the only subscription, so settled rows never
/// re-render per delta. The entry is seeded from the static view on its
/// first delta, so the prefix is never doubled or lost.
fn live_view(mut view: MessageView, stream: Signal<ActiveStreamState>) -> MessageView {
    if view.msg.status == MessageStatus::Streaming {
        if let Some(entry) = stream.read().by_id.get(&view.msg.id) {
            view.msg.content.clone_from(&entry.content);
            view.msg.thinking.clone_from(&entry.thinking);
            view.msg.tool_trace.clone_from(&entry.tool_trace);
            view.doc = entry.doc.clone();
            view.tool_marks.clone_from(&entry.tool_marks);
        }
    }
    view
}

/// The `⋯` overflow menu with an outside-tap scrim.
#[component]
fn MessageMenu(menu: MenuData) -> Element {
    let mut menu_open = use_signal(|| false);
    rsx! {
        div { class: "msg-actions",
            button {
                class: "msg-menu-btn",
                r#type: "button",
                "aria-label": "Message actions",
                onclick: move |_| menu_open.set(!menu_open()),
                Icon { name: IconName::More, size: 20 }
            }
            if menu_open() {
                div {
                    class: "menu-scrim",
                    onclick: move |_| menu_open.set(false),
                }
                div { class: "msg-menu",
                    button {
                        class: "msg-menu-item",
                        r#type: "button",
                        onclick: {
                            let content = menu.content.clone();
                            move |_| {
                                bridge::copy_text(&content);
                                menu_open.set(false);
                            }
                        },
                        "Copy"
                    }
                    button {
                        class: "msg-menu-item",
                        r#type: "button",
                        onclick: {
                            let message_id = menu.message_id.clone();
                            move |_| {
                                bridge::send_body(ClientBody::ForkSession {
                                    message_id: message_id.clone(),
                                });
                                menu_open.set(false);
                            }
                        },
                        "Fork from here"
                    }
                    button {
                        class: "msg-menu-item",
                        r#type: "button",
                        onclick: {
                            let session_id = menu.session_id.clone();
                            move |_| {
                                bridge::send_body(ClientBody::ExportSession {
                                    session_id: session_id.clone(),
                                });
                                menu_open.set(false);
                            }
                        },
                        "Export .md"
                    }
                }
            }
        }
    }
}

/// Turn-checkpoint bar below the assistant message: `1 file · +74 / -21`,
/// a Diff button, and a two-tap Revert (hidden once reverted).
#[component]
fn CheckpointPill(
    mut app: Signal<AppModel>,
    mut overlay: Signal<Overlay>,
    pill: PillData,
) -> Element {
    let mut confirming = use_signal(|| false);
    rsx! {
        div { class: "checkpoint-pill",
            span { "{files_label(pill.files)} · +{pill.insertions} / -{pill.deletions}" }
            button {
                class: "btn ghost",
                r#type: "button",
                onclick: move |_| {
                    // Drop the previous turn's diff before requesting the
                    // new one so the sheet can never show stale hunks.
                    app.write().turn_diff = None;
                    bridge::send_body(ClientBody::LoadTurnDiff {
                        message_id: pill.diff_id.clone(),
                    });
                    overlay.set(Overlay::Diff);
                },
                "Diff"
            }
            if pill.reverted {
                span { class: "status-badge", "Reverted" }
            } else if confirming() {
                button {
                    class: "btn danger",
                    r#type: "button",
                    onclick: move |_| {
                        confirming.set(false);
                        bridge::send_body(ClientBody::RevertTurnCheckpoint {
                            message_id: pill.revert_id.clone(),
                        });
                    },
                    "Confirm revert"
                }
                button {
                    class: "btn ghost",
                    r#type: "button",
                    onclick: move |_| confirming.set(false),
                    "Cancel"
                }
            } else {
                button {
                    class: "btn ghost",
                    r#type: "button",
                    onclick: move |_| confirming.set(true),
                    "Revert"
                }
            }
        }
    }
}

/// Thinking shown in the pill: real reasoning only, with every legacy or
/// live `▸` tool-activity line filtered out (pills render those instead).
fn visible_thinking_text(raw: &str) -> String {
    mesa_proto::clean_thinking_text(raw)
        .lines()
        .filter(|line| !line.starts_with('▸'))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Group the view's trace into one bucket per completed-block boundary.
///
/// Bucket `i` renders before block `i`; the final bucket renders after the
/// last block (and before the live tail). Live calls carry a recorded
/// block mark; replayed traces have none and land in the final bucket.
fn tool_pill_buckets(view: &MessageView) -> Vec<Vec<ToolCallDelta>> {
    let end = view.doc.completed_len();
    let mut buckets: Vec<Vec<ToolCallDelta>> = vec![Vec::new(); end + 1];
    for call in &view.msg.tool_trace {
        let at = view
            .tool_marks
            .iter()
            .find(|(_, id)| id == &call.id)
            .map_or(end, |(block, _)| (*block).min(end));
        buckets[at].push(call.clone());
    }
    buckets
}

/// Result lines shown inside an expanded pill before the overflow note.
const TOOL_RESULT_LINES: usize = 40;

/// The first `max` lines of a tool result, with an overflow count.
fn first_lines(text: &str, max: usize) -> String {
    let total = text.lines().count();
    let mut out = text.lines().take(max).collect::<Vec<_>>().join("\n");
    if total > max {
        out.push_str(&format!("\n… {} more lines", total - max));
    }
    out
}

/// Compact pill status for one tool call.
fn tool_status(call: &ToolCallDelta) -> &'static str {
    if call.failed {
        "failed"
    } else if call.result.is_some() {
        "ok"
    } else {
        "running"
    }
}

/// One collapsible tool-call pill, shared by live deltas and replayed
/// traces: `▸ name · ok|failed`, expanding to arguments and result text.
#[component]
fn ToolPill(call: ToolCallDelta) -> Element {
    let status = tool_status(&call);
    let result = call
        .result
        .as_deref()
        .map(|text| first_lines(text, TOOL_RESULT_LINES));
    rsx! {
        details { class: "tool-pill",
            summary { "▸ {call.name} · {status}" }
            div { class: "tool-pill-body",
                if !call.arguments.is_empty() {
                    pre { class: "tool-pill-args", "{call.arguments}" }
                }
                if let Some(text) = result {
                    pre { class: "tool-pill-result", "{text}" }
                } else {
                    div { class: "tool-pill-running", "Running…" }
                }
            }
        }
    }
}

/// One completed Markdown block plus the tool pills anchored to it. A
/// component so the parent loop can key each iteration by the block's
/// stable id (`key` is only allowed on the first node of an rsx block).
#[component]
fn CompletedBlock(block: Block, calls: Vec<ToolCallDelta>) -> Element {
    rsx! {
        for call in &calls {
            ToolPill { key: "{call.id}", call: call.clone() }
        }
        div { dangerous_inner_html: "{block.html}" }
    }
}

/// Whether the one-tap Continue chip shows under this assistant turn: the
/// last turn, finished, and paused mid-task (runaway guard or spent
/// auto-continue budget), stopped by the user, or ended on an error — so
/// any interrupted turn resumes in place without re-prompting.
fn show_continue_chip(tool_capped: bool, is_last: bool, status: MessageStatus) -> bool {
    is_last
        && status != MessageStatus::Streaming
        && (tool_capped || status == MessageStatus::Cancelled || status == MessageStatus::Error)
}

fn assistant_content(view: &MessageView, mut overlay: Signal<Overlay>, is_last: bool) -> Element {
    let msg = &view.msg;
    let streaming = msg.status == MessageStatus::Streaming;
    let empty = msg.content.is_empty();
    // Blank lines, legacy markers and tool-activity lines are not
    // reasoning, so an assistant turn with no real thinking hides the
    // header entirely (tool lines only ever surface as pills now).
    let thinking_text = visible_thinking_text(&msg.thinking);
    let thinking = !thinking_text.is_empty();
    let tail = streaming.then(|| view.doc.tail_view());
    let stopped = msg.status == MessageStatus::Cancelled;
    let error = msg.error_text.clone();
    let auth = error.as_deref().and_then(auth_required_harness);
    let shown = error.as_deref().map(|text| {
        text.strip_prefix(AUTH_REQUIRED_PREFIX)
            .unwrap_or(text)
            .trim()
            .to_owned()
    });
    let continue_session = msg.session_id.clone();
    let show_continue = show_continue_chip(view.tool_capped, is_last, msg.status);
    let buckets = tool_pill_buckets(view);
    rsx! {
        div { class: "msg-assistant",
            if thinking {
                details { class: "thinking",
                    summary {
                        if streaming && empty { "Thinking…" } else { "Thinking" }
                    }
                    div { class: "thinking-body", "{thinking_text}" }
                }
            }
            div { class: "md",
                for (index, block) in view.doc.completed.iter().enumerate() {
                    CompletedBlock {
                        key: "{block.id}",
                        block: block.clone(),
                        calls: buckets[index].clone(),
                    }
                }
                for call in buckets.last().cloned().unwrap_or_default() {
                    ToolPill { key: "{call.id}", call }
                }
                if let Some(tail) = tail {
                    {render_tail(tail)}
                }
                if streaming && empty {
                    span { class: "caret" }
                }
            }
            if show_continue {
                div { class: "msg-meta",
                    button {
                        class: "btn ghost",
                        r#type: "button",
                        onclick: move |_| {
                            bridge::send_body(ClientBody::ContinueTurn {
                                session_id: continue_session.clone(),
                            });
                        },
                        "Continue"
                    }
                }
            }
            if stopped {
                div { class: "msg-meta", "Stopped" }
            }
            if let Some(text) = shown {
                div { class: "msg-error-banner",
                    span { "⚠ {text}" }
                    if let Some(harness) = auth {
                        button {
                            class: "btn primary",
                            r#type: "button",
                            onclick: move |_| {
                                bridge::send_body(ClientBody::HarnessCommand {
                                    harness,
                                    op: HarnessOp::StartLogin,
                                });
                                overlay.set(Overlay::Settings);
                            },
                            "Re-authenticate"
                        }
                    }
                }
            }
        }
    }
}

/// Render the live tail: escaped prose plus a fenced block with a copy button.
pub(crate) fn render_tail(tail: TailView) -> Element {
    let TailView {
        prose_html,
        open_fence,
    } = tail;
    rsx! {
        if !prose_html.is_empty() {
            div { dangerous_inner_html: "{prose_html}" }
        }
        if let Some((language, code)) = open_fence {
            div { class: "code-block",
                div { class: "code-head",
                    span { class: "code-lang", "{language}" }
                    button { class: "code-copy", r#type: "button", "Copy" }
                }
                pre { code { "{code}" } }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use mesa_proto::ToolCallDelta;

    use super::{files_label, first_lines, show_continue_chip, tool_status, visible_thinking_text};

    #[test]
    fn continue_chip_covers_paused_stopped_and_errored_last_turns() {
        use mesa_proto::MessageStatus;
        // Paused, stopped and errored turns resume with one tap.
        assert!(show_continue_chip(true, true, MessageStatus::Complete));
        assert!(show_continue_chip(false, true, MessageStatus::Cancelled));
        assert!(show_continue_chip(false, true, MessageStatus::Error));
        // A clean finish, a non-last turn and a live stream never show it.
        assert!(!show_continue_chip(false, true, MessageStatus::Complete));
        assert!(!show_continue_chip(true, false, MessageStatus::Complete));
        assert!(!show_continue_chip(true, true, MessageStatus::Streaming));
        assert!(!show_continue_chip(false, true, MessageStatus::Streaming));
    }

    #[test]
    fn files_label_is_singular_only_for_one() {
        assert_eq!(files_label(1), "1 file");
        assert_eq!(files_label(0), "0 files");
        assert_eq!(files_label(2), "2 files");
        assert_eq!(files_label(74), "74 files");
    }

    #[test]
    fn thinking_hides_tool_lines_but_keeps_reasoning() {
        let raw = "Weighing options\n▸ read_file {} → hi\nSecond line";
        assert_eq!(visible_thinking_text(raw), "Weighing options\nSecond line");
        assert_eq!(visible_thinking_text("▸ read_file {} → hi"), "");
    }

    #[test]
    fn pill_status_and_result_window_follow_the_call() {
        let running = ToolCallDelta {
            id: "c1".to_owned(),
            name: "read_file".to_owned(),
            arguments: "{}".to_owned(),
            result: None,
            failed: false,
        };
        assert_eq!(tool_status(&running), "running");
        let mut done = running.clone();
        done.result = Some(
            (0..45)
                .map(|n| n.to_string())
                .collect::<Vec<_>>()
                .join("\n"),
        );
        assert_eq!(tool_status(&done), "ok");
        done.failed = true;
        assert_eq!(tool_status(&done), "failed");
        let shown = first_lines(done.result.as_deref().unwrap(), 40);
        assert!(shown.contains("39"));
        assert!(shown.contains("… 5 more lines"), "{shown}");
        assert_eq!(first_lines("a\nb", 40), "a\nb");
    }
}
