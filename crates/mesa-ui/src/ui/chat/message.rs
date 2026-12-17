//! One chat turn: a soft user bubble, or unboxed serif assistant prose with
//! step lines, an action row and a checkpoint card.
//!
//! Completed Markdown blocks are rendered to HTML once. A streaming turn's
//! tail and open fence are re-rendered each tick without touching settled
//! HTML, which keeps the 30 Hz coalescing loop cheap.

use std::collections::HashMap;
use std::ops::Deref;
use std::sync::Arc;

use dioxus::prelude::*;
use mesa_proto::{
    auth_required_harness, ChatMessage, ClientBody, HarnessOp, MessageRole, MessageStatus,
    ToolCallDelta, TurnCheckpointSummary, AUTH_REQUIRED_PREFIX,
};

use crate::bridge;
use crate::chat::{Block, TailView};
use crate::model::{ActiveStreamState, AppModel, MessageView};
use crate::ui::chat::copy::{open_source_select, CopyButton, CopySource, SelectTextButton};
use crate::ui::chat::steps::{step_icon, step_summary_of, LiveActivityLine, StepLine};
use crate::ui::kit::icons::{Icon, IconName};
use crate::ui::shell::nav::{Nav, SettingsPage};
use crate::ui::shell::overlay::Overlay;

/// Checkpoint card file count with correct singular/plural (`1 file`).
pub fn files_label(n: u32) -> String {
    if n == 1 {
        "1 file".to_owned()
    } else {
        format!("{n} files")
    }
}

/// Bounded data for the inline checkpoint card; ids are pre-cloned so each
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

/// A single message row, keyed by its persisted id so a turn keeps its
/// identity across snapshots, deltas and renderer reattach. The DOM id
/// (`msg-<id>`) is the search-jump scroll target.
#[component]
pub fn MessageRow(
    mut app: Signal<AppModel>,
    stream: Signal<ActiveStreamState>,
    view: Arc<MessageView>,
    mut overlay: Signal<Overlay>,
    checkpoint: Option<TurnCheckpointSummary>,
    is_last: bool,
) -> Element {
    // This row reads two settings from the app, each through a memo: the
    // row re-renders only when that setting's own value changes, so an
    // unrelated app write leaves a settled row alone. A memo's value is
    // computed from the attachment names this row was first given; a message
    // id keeps its attachments for life, so they are not re-read.
    let footer_on = use_memo(move || app.read().usage_footer_enabled);
    let attachment_names = view.msg.attachment_names.clone();
    let thumbs = use_memo(move || sent_tiles(&app.read().sent_thumbs, &attachment_names));
    let view = live_view(view, stream);
    let key = view.msg.id.clone();
    let is_user = view.msg.role == MessageRole::User;
    let class = if is_user {
        "msg-row user"
    } else {
        "msg-row assistant"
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
    let footer = if footer_on() && !is_user {
        crate::model::usage_footer_text(&view.msg)
    } else {
        None
    };
    let dom_id = format!("msg-{key}");
    rsx! {
        div { key: "{key}", id: "{dom_id}", class: "{class}",
            if is_user {
                UserBubble {
                    app,
                    stream,
                    thumbs: thumbs(),
                    view: view.clone(),
                }
            } else {
                AssistantBody { app, stream, overlay, view: view.clone(), is_last, footer }
            }
            if let Some(pill) = pill {
                CheckpointPill { app, overlay, pill }
            }
        }
    }
}

/// The right-aligned soft bubble, with attachment names above it and the
/// always-visible Copy message / Select text row below.
#[component]
fn UserBubble(
    app: Signal<AppModel>,
    stream: Signal<ActiveStreamState>,
    view: Arc<MessageView>,
    thumbs: Vec<(String, String)>,
) -> Element {
    let count = thumbs.len().min(4);
    let source = CopySource::Message(view.msg.id.clone());
    let has_text = !view.msg.content.trim().is_empty();
    let press_source = source.clone();
    rsx! {
        div { class: "msg-user",
            if !thumbs.is_empty() {
                div { class: "msg-attachments n{count}",
                    for (name, thumb) in thumbs {
                        if thumb.is_empty() {
                            div { class: "sent-file",
                                Icon { name: IconName::File, size: 18 }
                                span { class: "att-ext", "{crate::ui::chat::composer::file_type(&name)}" }
                                span { class: "att-name", "{name}" }
                            }
                        } else {
                            img {
                                class: "sent-img",
                                alt: "{name}",
                                src: "data:image/jpeg;base64,{thumb}",
                            }
                        }
                    }
                }
            }
            div {
                class: "msg-user-bubble",
                oncontextmenu: move |event| {
                    // Long press: isolated selection of this message only.
                    event.prevent_default();
                    open_source_select(app, stream, &press_source, "message");
                },
                "{view.msg.content}"
            }
            if has_text {
                div { class: "msg-actions",
                    CopyButton {
                        app,
                        stream,
                        source: source.clone(),
                        label: "Copy message".to_owned(),
                        what: "message".to_owned(),
                    }
                    SelectTextButton { app, stream, source, what: "message".to_owned() }
                }
            }
        }
    }
}

/// Each attachment name with its thumbnail when it was sent this run.
fn sent_tiles(
    thumbs: &std::collections::HashMap<String, String>,
    names: &[String],
) -> Vec<(String, String)> {
    names
        .iter()
        .map(|name| (name.clone(), thumbs.get(name).cloned().unwrap_or_default()))
        .collect()
}

/// A streaming row renders its live tail from the stream signal; this
/// conditional read is the only subscription, so settled rows never
/// re-render per delta. The entry is seeded from the static view on its
/// first delta, so the prefix is never doubled or lost.
///
/// The live tool trace is shared by `Arc`, so a text delta copies no tool
/// arguments or results. A settled row, or a turn without a stream entry,
/// comes back as the same shared view.
pub(crate) fn live_view(
    view: Arc<MessageView>,
    stream: Signal<ActiveStreamState>,
) -> Arc<MessageView> {
    match live_display_with(&view, || stream.read()) {
        Some(display) => Arc::new(display),
        None => view,
    }
}

/// The Summary sheet's copy of a message: the live display copy for a
/// streaming row, otherwise the stored row copied once, as before. Only a
/// streaming row reads the stream, so a settled Summary subscribes to nothing.
pub(crate) fn summary_view<S>(view: &MessageView, read: impl FnOnce() -> S) -> Arc<MessageView>
where
    S: Deref<Target = ActiveStreamState>,
{
    Arc::new(live_display_with(view, read).unwrap_or_else(|| view.clone()))
}

/// The one production boundary to the stream signal. `read` is called only
/// for a streaming row, and at most once, so a settled row (or a finished
/// turn) never subscribes to stream changes. Returns `None` when there is
/// nothing live to show; the caller keeps its shared row in that case.
pub(crate) fn live_display_with<S>(
    view: &MessageView,
    read: impl FnOnce() -> S,
) -> Option<MessageView>
where
    S: Deref<Target = ActiveStreamState>,
{
    if view.msg.status != MessageStatus::Streaming {
        return None;
    }
    let live = read();
    live_display(view, &*live)
}

/// The display copy of a streaming row: its live text, thinking, steps and
/// tool marks, sharing the stream's live trace. The persisted trace is
/// superseded, so it is never cloned: the copy is built field by field with
/// an empty `tool_trace`. `None` for a settled row, or when the stream holds
/// no entry for this message in the same session.
pub(crate) fn live_display(view: &MessageView, live: &ActiveStreamState) -> Option<MessageView> {
    if view.msg.status != MessageStatus::Streaming {
        return None;
    }
    let entry = live.by_id.get(&view.msg.id)?;
    if entry.session_id != view.msg.session_id {
        return None;
    }
    let stored = &view.msg;
    let msg = ChatMessage {
        id: stored.id.clone(),
        session_id: stored.session_id.clone(),
        role: stored.role,
        content: entry.content.clone(),
        thinking: entry.thinking.clone(),
        status: stored.status,
        error_text: stored.error_text.clone(),
        input_tokens: stored.input_tokens,
        output_tokens: stored.output_tokens,
        created_at_ms: stored.created_at_ms,
        attachment_names: stored.attachment_names.clone(),
        tool_trace: Vec::new(),
        thinking_steps: entry.thinking_steps.clone(),
        cached_input_tokens: stored.cached_input_tokens,
        thinking_tokens: stored.thinking_tokens,
        vision_images: stored.vision_images,
        usage_cost_micro_usd: stored.usage_cost_micro_usd,
        usage_billing: stored.usage_billing.clone(),
    };
    Some(MessageView {
        msg,
        doc: entry.doc.clone(),
        tool_capped: view.tool_capped,
        tool_marks: entry.tool_marks.clone(),
        live_trace: Some(Arc::clone(&entry.tool_trace)),
    })
}

/// Icon row under a reply. Copy message and Select text are always shown
/// for a reply with text; Fork, Export and the usage footer appear with
/// `extras` (last turn, or after a tap on the reply).
#[component]
fn ReplyActions(
    app: Signal<AppModel>,
    stream: Signal<ActiveStreamState>,
    message_id: String,
    session_id: String,
    footer: Option<String>,
    extras: bool,
) -> Element {
    let source = CopySource::Message(message_id.clone());
    rsx! {
        div { class: "reply-actions msg-actions",
            CopyButton {
                app,
                stream,
                source: source.clone(),
                label: "Copy message".to_owned(),
                what: "message".to_owned(),
            }
            SelectTextButton { app, stream, source, what: "message".to_owned() }
            if extras {
                button {
                    class: "icon-btn small",
                    r#type: "button",
                    title: "Fork from here",
                    onclick: move |_| bridge::send_body(ClientBody::ForkSession {
                        message_id: message_id.clone(),
                    }),
                    Icon { name: IconName::GitMerge, size: 18 }
                }
                button {
                    class: "icon-btn small",
                    r#type: "button",
                    title: "Export .md",
                    onclick: move |_| bridge::send_body(ClientBody::ExportSession {
                        session_id: session_id.clone(),
                    }),
                    Icon { name: IconName::Share, size: 18 }
                }
                if let Some(text) = footer {
                    span { class: "msg-usage", "{text}" }
                }
            }
        }
    }
}

/// Turn-checkpoint card below the assistant message: file count, `+74`
/// and `−21` in colour, a Diff button and a two-tap Revert.
#[component]
fn CheckpointPill(
    mut app: Signal<AppModel>,
    mut overlay: Signal<Overlay>,
    pill: PillData,
) -> Element {
    let mut confirming = use_signal(|| false);
    rsx! {
        div { class: "checkpoint-pill",
            span { class: "cp-icon", Icon { name: IconName::File, size: 16 } }
            span { class: "cp-files", "{files_label(pill.files)}" }
            span { class: "cp-add", "+{pill.insertions}" }
            span { class: "cp-del", "−{pill.deletions}" }
            span { class: "cp-gap" }
            button {
                class: "text-btn",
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
                span { class: "cp-note", "Reverted" }
            } else if confirming() {
                button {
                    class: "text-btn danger",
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
                    class: "text-btn",
                    r#type: "button",
                    onclick: move |_| confirming.set(false),
                    "Cancel"
                }
            } else {
                button {
                    class: "text-btn",
                    r#type: "button",
                    onclick: move |_| confirming.set(true),
                    "Revert"
                }
            }
        }
    }
}

/// Thinking shown in the step line: real reasoning only, with every legacy
/// or live `▸` tool-activity line filtered out (step lines render those).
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
fn tool_pill_buckets(view: &MessageView) -> Vec<Vec<&ToolCallDelta>> {
    let end = view.doc.completed_len();
    // First mark per call id wins; a duplicate or missing mark never moves a
    // call. Marks are indexed once, so this is linear in calls plus marks.
    let mut first_mark: HashMap<&str, usize> = HashMap::with_capacity(view.tool_marks.len());
    for (block, id) in &view.tool_marks {
        first_mark.entry(id.as_str()).or_insert(*block);
    }
    let mut buckets: Vec<Vec<&ToolCallDelta>> = vec![Vec::new(); end + 1];
    for call in view.tool_calls() {
        let at = first_mark
            .get(call.id.as_str())
            .map_or(end, |block| (*block).min(end));
        buckets[at].push(call);
    }
    buckets
}

/// Glyph for a group: the shared tool glyph, or the generic one for a mix.
fn group_icon(calls: &[&ToolCallDelta]) -> IconName {
    let Some(first) = calls.first() else {
        return IconName::Code;
    };
    if calls.iter().all(|call| call.name == first.name) {
        step_icon(first)
    } else {
        IconName::Code
    }
}

/// What one finished group of tool calls shows on its step line. Small and
/// comparable, so a completed block re-renders only when its own group does.
#[derive(Debug, Clone, PartialEq)]
struct GroupSummary {
    text: String,
    icon: IconName,
    failed: bool,
}

fn group_summary(calls: &[&ToolCallDelta]) -> GroupSummary {
    GroupSummary {
        text: step_summary_of(calls, false),
        icon: group_icon(calls),
        failed: calls.iter().any(|call| call.failed),
    }
}

/// One summary per completed-block bucket (`None` for an empty bucket),
/// computed once per render from the borrowed calls.
fn group_summaries(view: &MessageView) -> Vec<Option<GroupSummary>> {
    tool_pill_buckets(view)
        .iter()
        .map(|calls| (!calls.is_empty()).then(|| group_summary(calls)))
        .collect()
}

/// One finished group of tool calls as a single step line.
#[component]
fn GroupLine(message_id: String, overlay: Signal<Overlay>, group: GroupSummary) -> Element {
    rsx! {
        StepLine {
            message_id,
            overlay,
            text: group.text,
            icon: group.icon,
            live: false,
            failed: group.failed,
        }
    }
}

/// One completed Markdown block plus the step line anchored to it. The block
/// is shared, so a re-render copies no HTML. A component so the parent loop
/// can key each iteration by the block's stable id (`key` is only allowed on
/// the first node of an rsx block).
#[component]
fn CompletedBlock(
    block: Arc<Block>,
    message_id: String,
    overlay: Signal<Overlay>,
    group: Option<GroupSummary>,
) -> Element {
    rsx! {
        if let Some(group) = group {
            GroupLine { message_id, overlay, group }
        }
        div { dangerous_inner_html: "{block.html}" }
    }
}

/// Whether the one-tap Continue pill shows under this assistant turn: the
/// last turn, finished, and paused mid-task (runaway guard or spent
/// auto-continue budget), stopped by the user, or ended on an error — so
/// any interrupted turn resumes in place without re-prompting.
fn show_continue_chip(tool_capped: bool, is_last: bool, status: MessageStatus) -> bool {
    is_last
        && status != MessageStatus::Streaming
        && (tool_capped || status == MessageStatus::Cancelled || status == MessageStatus::Error)
}

/// The assistant column: thinking and tool step lines, serif prose, then
/// the footer pieces (Continue, stopped note, error card, action row).
#[component]
fn AssistantBody(
    app: Signal<AppModel>,
    stream: Signal<ActiveStreamState>,
    overlay: Signal<Overlay>,
    view: Arc<MessageView>,
    is_last: bool,
    footer: Option<String>,
) -> Element {
    let msg = &view.msg;
    let streaming = msg.status == MessageStatus::Streaming;
    let empty = msg.content.is_empty();
    let thinking =
        !msg.thinking_steps.is_empty() || !visible_thinking_text(&msg.thinking).is_empty();
    let tail = streaming.then(|| view.doc.tail_view());
    // One summary per bucket; a settled block's props stay equal across
    // stream ticks, so its step line and HTML are reused.
    let groups = group_summaries(&view);
    let message_id = msg.id.clone();
    let last_group = if streaming {
        None
    } else {
        groups.last().cloned().flatten()
    };
    let mut pinned = use_signal(|| false);
    let has_text = !msg.content.trim().is_empty();
    let extras = !streaming && !empty && (is_last || pinned());
    let press_source = CopySource::Message(msg.id.clone());
    rsx! {
        div { class: "msg-assistant",
            if thinking {
                StepLine {
                    message_id: message_id.clone(),
                    overlay,
                    // Historical reasoning is never live; the shared
                    // `LiveActivityLine` owns the current phase and warning.
                    text: "Thought".to_owned(),
                    icon: IconName::Sparkle,
                    live: false,
                    failed: false,
                }
            }
            div {
                class: "md",
                onclick: move |_| pinned.set(!pinned()),
                oncontextmenu: move |event| {
                    // Long press: isolated selection of this message only.
                    event.prevent_default();
                    open_source_select(app, stream, &press_source, "message");
                },
                for (index, block) in view.doc.completed.iter().enumerate() {
                    CompletedBlock {
                        key: "{block.id}",
                        block: Arc::clone(block),
                        message_id: message_id.clone(),
                        overlay,
                        group: groups.get(index).cloned().flatten(),
                    }
                }
                if streaming {
                    LiveActivityLine {
                        app,
                        stream,
                        message_id: message_id.clone(),
                        thinking: msg.thinking.clone(),
                        calls: view.shared_calls(),
                        overlay: Some(overlay),
                    }
                }
                if let Some(group) = last_group {
                    GroupLine { message_id: message_id.clone(), overlay, group }
                }
                if let Some(tail) = tail {
                    {render_tail(tail)}
                }
                if streaming && empty {
                    span { class: "caret" }
                }
            }
            ReplyNotes {
                app,
                status: msg.status,
                error_text: msg.error_text.clone(),
                session_id: msg.session_id.clone(),
                tool_capped: view.tool_capped,
                is_last,
            }
            if has_text {
                ReplyActions {
                    app,
                    stream,
                    message_id: view.msg.id.clone(),
                    session_id: view.msg.session_id.clone(),
                    footer,
                    extras,
                }
            }
        }
    }
}

/// Continue pill, stopped note and the error card under a reply.
#[component]
fn ReplyNotes(
    app: Signal<AppModel>,
    status: MessageStatus,
    error_text: Option<String>,
    session_id: String,
    tool_capped: bool,
    is_last: bool,
) -> Element {
    let nav = use_context::<Nav>();
    let stopped = status == MessageStatus::Cancelled;
    let auth = error_text.as_deref().and_then(auth_required_harness);
    let shown = error_text.as_deref().map(|text| {
        text.strip_prefix(AUTH_REQUIRED_PREFIX)
            .unwrap_or(text)
            .trim()
            .to_owned()
    });
    let continue_session = session_id;
    let show_continue = show_continue_chip(tool_capped, is_last, status);
    rsx! {
        if show_continue {
            div { class: "msg-meta",
                button {
                    class: "pill-btn primary",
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
            div { class: "error-card",
                Icon { name: IconName::Alert, size: 18 }
                span { class: "error-text", "{text}" }
                if let Some(harness) = auth {
                    button {
                        class: "pill-btn primary",
                        r#type: "button",
                        onclick: move |_| {
                            bridge::send_body(ClientBody::HarnessCommand {
                                harness,
                                op: HarnessOp::StartLogin,
                            });
                            nav.open_settings(app, SettingsPage::Providers);
                        },
                        "Re-authenticate"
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
    use std::cell::Cell;
    use std::sync::Arc;

    use mesa_proto::{ChatMessage, MessageRole, MessageStatus, ToolCallDelta};

    use super::{
        files_label, group_icon, group_summaries, group_summary, live_display, live_display_with,
        show_continue_chip, summary_view, tool_pill_buckets, visible_thinking_text,
    };
    use crate::chat::StreamingDoc;
    use crate::model::{ActiveStreamState, MessageView, StreamingMessage};
    use crate::ui::kit::icons::IconName;

    #[test]
    fn continue_chip_covers_paused_stopped_and_errored_last_turns() {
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
    fn a_group_uses_the_shared_glyph_or_the_generic_one() {
        let call = |name: &str| ToolCallDelta {
            id: name.to_owned(),
            name: name.to_owned(),
            ..ToolCallDelta::default()
        };
        let read = call("read_file");
        let run = call("run_command");
        assert_eq!(group_icon(&[]), IconName::Code);
        assert_eq!(group_icon(&[&read]), IconName::File);
        assert_eq!(group_icon(&[&read, &run]), IconName::Code);
    }

    fn call(id: &str, failed: bool) -> ToolCallDelta {
        ToolCallDelta {
            id: id.to_owned(),
            name: if id.len() % 2 == 0 {
                "read_file".to_owned()
            } else {
                "run_command".to_owned()
            },
            arguments: "{}".to_owned(),
            result: Some(format!("output of {id}")),
            failed,
        }
    }

    /// A settled assistant row with `blocks` text paragraphs and the given
    /// calls and marks.
    fn row_with(
        calls: Vec<ToolCallDelta>,
        marks: Vec<(usize, String)>,
        blocks: usize,
    ) -> MessageView {
        let mut doc = StreamingDoc::default();
        for _ in 0..blocks {
            doc.push("text\n\n");
        }
        MessageView {
            msg: ChatMessage {
                id: "a1".to_owned(),
                session_id: "s1".to_owned(),
                role: MessageRole::Assistant,
                content: String::new(),
                thinking: String::new(),
                status: MessageStatus::Complete,
                error_text: None,
                input_tokens: None,
                output_tokens: None,
                created_at_ms: 1,
                attachment_names: Vec::new(),
                tool_trace: calls,
                thinking_steps: Vec::new(),
                cached_input_tokens: 0,
                thinking_tokens: 0,
                vision_images: 0,
                usage_cost_micro_usd: 0,
                usage_billing: String::new(),
            },
            doc,
            tool_capped: false,
            tool_marks: marks,
            live_trace: None,
        }
    }

    /// `count` calls with missing, duplicate and past-the-end marks, plus a
    /// mark for a call that does not exist.
    fn traced(count: usize, blocks: usize) -> MessageView {
        let calls = (0..count)
            .map(|i| call(&format!("c{i}"), i % 5 == 0))
            .collect();
        let mut marks: Vec<(usize, String)> = Vec::new();
        for i in 0..count {
            if i % 7 == 0 {
                // No mark: a replayed call lands in the final bucket.
                continue;
            }
            marks.push((i % (blocks + 2), format!("c{i}")));
            if i % 11 == 0 {
                // A duplicate mark: the first one wins.
                marks.push((blocks + 9, format!("c{i}")));
            }
        }
        marks.push((0, "ghost".to_owned()));
        row_with(calls, marks, blocks)
    }

    /// Test-only reference: the original linear search per call.
    fn reference_buckets(view: &MessageView) -> Vec<Vec<String>> {
        let end = view.doc.completed_len();
        let mut buckets: Vec<Vec<String>> = vec![Vec::new(); end + 1];
        for call in view.tool_calls() {
            let at = view
                .tool_marks
                .iter()
                .find(|(_, id)| id == &call.id)
                .map_or(end, |(block, _)| (*block).min(end));
            buckets[at].push(call.id.clone());
        }
        buckets
    }

    fn ids(buckets: &[Vec<&ToolCallDelta>]) -> Vec<Vec<String>> {
        buckets
            .iter()
            .map(|bucket| bucket.iter().map(|call| call.id.clone()).collect())
            .collect()
    }

    #[test]
    fn buckets_match_the_reference_at_every_size() {
        for count in [0, 1, 100, 500] {
            for blocks in [0, 3] {
                let view = traced(count, blocks);
                let buckets = tool_pill_buckets(&view);
                assert_eq!(
                    ids(&buckets),
                    reference_buckets(&view),
                    "{count} tools, {blocks} blocks"
                );
                let total: usize = buckets.iter().map(Vec::len).sum();
                assert_eq!(total, count);
            }
        }
    }

    #[test]
    fn live_trace_buckets_like_the_settled_trace() {
        let settled = traced(100, 3);
        let mut live = settled.clone();
        live.live_trace = Some(Arc::new(settled.msg.tool_trace.clone()));
        live.msg.tool_trace.clear();
        assert_eq!(
            ids(&tool_pill_buckets(&live)),
            ids(&tool_pill_buckets(&settled))
        );
    }

    #[test]
    fn summaries_cover_only_non_empty_buckets_and_count_failures() {
        let view = traced(20, 2);
        let summaries = group_summaries(&view);
        assert_eq!(summaries.len(), view.doc.completed_len() + 1);
        for (bucket, summary) in tool_pill_buckets(&view).iter().zip(&summaries) {
            assert_eq!(bucket.is_empty(), summary.is_none());
        }
        let read = ToolCallDelta {
            id: "r".to_owned(),
            name: "read_file".to_owned(),
            failed: true,
            ..ToolCallDelta::default()
        };
        let run = ToolCallDelta {
            id: "x".to_owned(),
            name: "run_command".to_owned(),
            ..ToolCallDelta::default()
        };
        let mixed = group_summary(&[&read, &run]);
        assert!(mixed.failed);
        assert_eq!(mixed.icon, IconName::Code);
        assert!(mixed.text.contains("1 failed"), "{}", mixed.text);
    }

    /// Deterministic payload source, so every replay is the same on each run.
    struct Seeded(u64);

    impl Seeded {
        fn word(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn text(&mut self, len: usize) -> String {
            (0..len)
                .map(|_| char::from(b'a' + (self.word() % 26) as u8))
                .collect()
        }
    }

    /// A streaming row resumed with `calls` persisted tool calls, each with
    /// `payload` bytes of arguments and of result.
    fn resumed(rng: &mut Seeded, calls: usize, payload: usize) -> MessageView {
        let mut view = row_with(Vec::new(), Vec::new(), 1);
        view.msg.status = MessageStatus::Streaming;
        view.msg.tool_trace = (0..calls)
            .map(|i| ToolCallDelta {
                id: format!("p{i}"),
                name: "read_file".to_owned(),
                arguments: rng.text(payload),
                result: Some(rng.text(payload)),
                failed: false,
            })
            .collect();
        view
    }

    fn live_entry(session: &str, calls: Vec<ToolCallDelta>) -> StreamingMessage {
        StreamingMessage {
            session_id: session.to_owned(),
            content: String::new(),
            thinking: String::new(),
            tool_trace: Arc::new(calls),
            thinking_steps: Vec::new(),
            status: MessageStatus::Streaming,
            doc: StreamingDoc::default(),
            tool_marks: Vec::new(),
        }
    }

    /// Seeded replay through the production display path (`live_display`,
    /// which `live_view` and the Summary sheet both call). A resumed message
    /// with 40 large persisted calls gets 200 text deltas: each display shows
    /// the live text and the three live calls, shares the stream's trace by
    /// pointer, and owns no persisted trace buffer. Counting Arc reuse in the
    /// delta path alone would miss a clone made while building the display.
    #[test]
    fn replayed_deltas_never_copy_the_persisted_payloads() {
        let mut rng = Seeded(0x9E37_79B9_7F4A_7C15);
        let stored = resumed(&mut rng, 40, 4096);
        let live_calls: Vec<ToolCallDelta> = (0..3)
            .map(|i| ToolCallDelta {
                id: format!("l{i}"),
                name: "run_command".to_owned(),
                arguments: rng.text(64),
                result: None,
                failed: false,
            })
            .collect();
        let mut live = ActiveStreamState::default();
        let entry = live_entry("s1", live_calls);
        let trace = Arc::clone(&entry.tool_trace);
        live.by_id.insert("a1".to_owned(), entry);
        let mut expected = String::new();
        for _ in 0..200 {
            let len = 1 + (rng.word() % 16) as usize;
            expected.push_str(&rng.text(len));
            if let Some(entry) = live.by_id.get_mut("a1") {
                entry.content.clone_from(&expected);
            }
            let display = live_display(&stored, &live).expect("the stream holds this turn");
            assert_eq!(display.msg.content, expected);
            assert!(display.msg.tool_trace.is_empty());
            assert_eq!(display.msg.tool_trace.capacity(), 0);
            assert_eq!(display.tool_calls().len(), 3);
            assert!(std::ptr::eq(display.tool_calls().as_ptr(), trace.as_ptr()));
        }
        // The stored row keeps its persisted trace: the copy never took it.
        assert_eq!(stored.msg.tool_trace.len(), 40);
    }

    #[test]
    fn settled_rows_and_other_sessions_get_no_display_copy() {
        let mut rng = Seeded(7);
        let mut stored = resumed(&mut rng, 2, 8);
        let mut live = ActiveStreamState::default();
        live.by_id
            .insert("a1".to_owned(), live_entry("s2", Vec::new()));
        assert!(live_display(&stored, &live).is_none());
        live.by_id
            .insert("a1".to_owned(), live_entry("s1", Vec::new()));
        assert!(live_display(&stored, &live).is_some());
        stored.msg.status = MessageStatus::Complete;
        assert!(live_display(&stored, &live).is_none());
    }

    /// The stream accessor the production boundary receives in place of the
    /// Dioxus signal. It counts each call, which is each subscription-creating
    /// read; it does not count component renders.
    fn counted<'a>(
        reads: &'a Cell<usize>,
        live: &'a Arc<ActiveStreamState>,
    ) -> impl FnOnce() -> Arc<ActiveStreamState> + 'a {
        move || {
            reads.set(reads.get() + 1);
            Arc::clone(live)
        }
    }

    /// A stream holding one live entry for `id` in `session`.
    fn stream_with(id: &str, session: &str, content: &str) -> Arc<ActiveStreamState> {
        let mut entry = live_entry(session, Vec::new());
        entry.content = content.to_owned();
        let mut live = ActiveStreamState::default();
        live.by_id.insert(id.to_owned(), entry);
        Arc::new(live)
    }

    #[test]
    fn settled_rows_never_read_the_stream() {
        let mut rng = Seeded(21);
        let mut stored = resumed(&mut rng, 3, 16);
        stored.msg.status = MessageStatus::Complete;
        let live = stream_with("a1", "s1", "live text");
        let reads = Cell::new(0);
        assert!(live_display_with(&stored, counted(&reads, &live)).is_none());
        assert_eq!(
            reads.get(),
            0,
            "a settled row must not subscribe to the stream"
        );
    }

    #[test]
    fn a_settled_summary_reads_nothing_and_shows_the_stored_row() {
        let mut rng = Seeded(22);
        let mut stored = resumed(&mut rng, 3, 16);
        stored.msg.status = MessageStatus::Complete;
        let live = stream_with("a1", "s1", "live text");
        let reads = Cell::new(0);
        let summary = summary_view(&stored, counted(&reads, &live));
        assert_eq!(
            reads.get(),
            0,
            "a settled Summary must not subscribe to the stream"
        );
        assert_eq!(*summary, stored);
    }

    #[test]
    fn a_streaming_row_reads_the_stream_once_and_shows_its_live_text() {
        let mut rng = Seeded(23);
        let stored = resumed(&mut rng, 3, 16);
        let live = stream_with("a1", "s1", "live text");
        let reads = Cell::new(0);
        let display = live_display_with(&stored, counted(&reads, &live)).expect("live row");
        assert_eq!(reads.get(), 1);
        assert_eq!(display.msg.content, "live text");
    }

    #[test]
    fn a_streaming_summary_reads_once_and_shows_its_live_text() {
        let mut rng = Seeded(24);
        let stored = resumed(&mut rng, 3, 16);
        let live = stream_with("a1", "s1", "live text");
        let reads = Cell::new(0);
        let summary = summary_view(&stored, counted(&reads, &live));
        assert_eq!(reads.get(), 1);
        assert_eq!(summary.msg.content, "live text");
    }

    /// A turn that finishes stops reading the stream, even while its entry
    /// still exists, and its Summary shows the settled row.
    #[test]
    fn finishing_a_turn_stops_the_stream_reads() {
        let mut rng = Seeded(25);
        let mut row = resumed(&mut rng, 3, 16);
        let live = stream_with("a1", "s1", "live text");
        let reads = Cell::new(0);
        assert!(live_display_with(&row, counted(&reads, &live)).is_some());
        row.msg.status = MessageStatus::Complete;
        assert!(live_display_with(&row, counted(&reads, &live)).is_none());
        let summary = summary_view(&row, counted(&reads, &live));
        assert_eq!(summary.msg.status, MessageStatus::Complete);
        assert_eq!(reads.get(), 1, "only the read made while streaming");
    }
}
