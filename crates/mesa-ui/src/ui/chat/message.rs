//! One chat turn: a soft user bubble, or unboxed serif assistant prose with
//! step lines, an action row and a checkpoint card.
//!
//! Completed Markdown blocks are rendered to HTML once. A streaming turn's
//! tail and open fence are re-rendered each tick without touching settled
//! HTML, which keeps the 30 Hz coalescing loop cheap.

use dioxus::prelude::*;
use mesa_proto::{
    auth_required_harness, live_title, own_words, AttachmentSummary, ClientBody, HarnessId,
    HarnessOp, MessageRole, MessageStatus, ToolCallDelta, TurnCheckpointSummary,
    AUTH_REQUIRED_PREFIX,
};

use crate::bridge;
use crate::chat::{Block, TailView};
use crate::model::{ActiveStreamState, AppModel, MessageView};
use crate::ui::chat::copy::{open_source_select, CopyButton, CopySource, SelectTextButton};
use crate::ui::chat::picture_view::{is_picture, open_picture};
use crate::ui::chat::step_facts::Step;
use crate::ui::chat::steps::{live_activity, step_summary, StepLine};
use crate::ui::kit::icons::{Icon, IconName};
use crate::ui::own_tasks::{OwnCards, OwnMark};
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
/// A message this young was sent on this screen: it flies in from the composer.
const SENT_JUST_NOW_MS: f64 = 2500.0;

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
    let created = view.msg.created_at_ms;
    let fresh = use_hook(|| js_sys::Date::now() - (created as f64) < SENT_JUST_NOW_MS);
    let class = if is_user && fresh {
        "msg-row user new"
    } else if is_user {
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
    let footer = if app.read().usage_footer_enabled && !is_user {
        let app = app.read();
        // The plan is as it is now, so it stands below the newest answer only.
        let cli = HarnessId::parse(&app.selection.provider_id).filter(|_| is_last);
        let cli = cli.and_then(|id| app.harnesses.get(&id));
        let limits = cli.map(|cli| cli.plan.of_model(&app.selection.model_id));
        let limits = limits.unwrap_or_default();
        let used = crate::model::usage_footer_text(&view.msg, &limits, js_sys::Date::now() as u64);
        let waited = stream.peek().first_words.get(&view.msg.id).copied();
        match (used, waited) {
            (Some(used), Some(ms)) => Some(format!(
                "First word after {:.1} s · {used}",
                f64::from(ms) / 1000.0
            )),
            (used, _) => used,
        }
    } else {
        None
    };
    let dom_id = format!("msg-{key}");
    rsx! {
        div { key: "{key}", id: "{dom_id}", class: "{class}",
            if is_user && own_words(&view.msg.content).is_some() {
                OwnMark { text: view.msg.content.clone(), at_ms: created }
            } else if is_user {
                UserBubble {
                    app,
                    stream,
                    overlay,
                    files: sent_files(&app.read(), &view),
                    view: view.clone(),
                }
            } else {
                AssistantBody { app, stream, overlay, view: view.clone(), is_last, footer }
                OwnCards { app, message_id: key.clone() }
            }
            if let Some(pill) = pill {
                CheckpointPill { app, overlay, pill }
            }
        }
    }
}

/// Lines of a sent message that a phone shows while it is folded. Must equal the clamp of
/// `.msg-user-text.folded`.
const FOLDED_LINES: usize = 10;

/// Whether a sent message is so long that it is folded at first. There is no text to measure
/// yet, so this counts lines as wide as those of a phone. A little more than fits is shown whole.
fn is_long(text: &str) -> bool {
    const LETTERS_IN_A_LINE: usize = 36;
    let lines = text.trim_end().lines();
    let lines = lines.map(|line| line.chars().count().div_ceil(LETTERS_IN_A_LINE).max(1));
    lines.sum::<usize>() > FOLDED_LINES + 3
}

/// The text of a sent message with at most one empty line in a row. "Copy" still gives
/// every one of them.
fn without_gaps(text: &str) -> String {
    let mut lines: Vec<&str> = Vec::new();
    for line in text.trim().lines() {
        let empty = |line: &str| line.trim().is_empty();
        if !(empty(line) && lines.last().is_some_and(|last| empty(last))) {
            lines.push(line);
        }
    }
    lines.join("\n")
}

/// The right-aligned soft bubble, with attachment names above it and the
/// always-visible Copy message / Select text row below. A long text is folded.
#[component]
fn UserBubble(
    app: Signal<AppModel>,
    stream: Signal<ActiveStreamState>,
    overlay: Signal<Overlay>,
    view: MessageView,
    files: Vec<AttachmentSummary>,
) -> Element {
    let nav = use_context::<Nav>();
    let count = files.len().min(4);
    let picture = files.iter().find(|file| is_picture(file));
    let picture = picture.map(|file| file.id.clone());
    let source = CopySource::Message(view.msg.id.clone());
    let has_text = !view.msg.content.trim().is_empty();
    let press_source = source.clone();
    let mut open = use_signal(|| false);
    let text = without_gaps(&view.msg.content);
    let long = is_long(&text);
    let folded = long && !open();
    let row = format!("msg-{}", view.msg.id);
    rsx! {
        div { class: "msg-user",
            if !files.is_empty() {
                div { class: "msg-attachments n{count}",
                    for file in files {
                        if file.thumbnail.is_empty() {
                            div { class: "sent-file",
                                Icon { name: IconName::File, size: 18 }
                                span { class: "att-ext", "{crate::ui::chat::composer::file_type(&file.name)}" }
                                span { class: "att-name", "{file.name}" }
                            }
                        } else {
                            img {
                                class: "sent-img",
                                alt: "{file.name}",
                                src: "data:image/jpeg;base64,{file.thumbnail}",
                                onclick: move |_| {
                                    if is_picture(&file) {
                                        open_picture(app, nav, overlay, file.clone());
                                    }
                                },
                            }
                        }
                    }
                }
            }
            if has_text {
                div {
                    class: "msg-user-bubble",
                    oncontextmenu: move |event| {
                        // Long press: isolated selection of this message only.
                        event.prevent_default();
                        open_source_select(app, stream, &press_source, "message");
                    },
                    div {
                        class: if folded { "msg-user-text folded" } else { "msg-user-text" },
                        "{text}"
                    }
                    if long {
                        button {
                            class: "msg-fold",
                            r#type: "button",
                            aria_expanded: "{open}",
                            onclick: move |_| {
                                open.toggle();
                                if !open() {
                                    // Its end is gone, and with it the place that was being read.
                                    bridge::show_start(&row);
                                }
                            },
                            if folded {
                                "Show more"
                            } else {
                                "Show less"
                            }
                            Icon { name: IconName::ChevronDown, size: 16 }
                        }
                    }
                }
            }
            if has_text || picture.is_some() {
                div { class: "msg-actions",
                    CopyButton {
                        app,
                        stream,
                        source: source.clone(),
                        label: "Copy message".to_owned(),
                        what: "message".to_owned(),
                        picture,
                    }
                    if has_text {
                        SelectTextButton { app, stream, source, what: "message".to_owned() }
                    }
                }
            }
        }
    }
}

/// The files that went with a message. Of messages from older versions only the names are left.
fn sent_files(app: &AppModel, view: &MessageView) -> Vec<AttachmentSummary> {
    if let Some(files) = app.sent_files.get(&view.msg.id) {
        return files.clone();
    }
    let names = view.msg.attachment_names.iter();
    let named = names.map(|name| AttachmentSummary {
        name: name.clone(),
        ..AttachmentSummary::default()
    });
    named.collect()
}

/// A streaming row renders its live tail from the stream signal; this
/// conditional read is the only subscription, so settled rows never
/// re-render per delta. The entry is seeded from the static view on its
/// first delta, so the prefix is never doubled or lost.
pub(crate) fn live_view(mut view: MessageView, stream: Signal<ActiveStreamState>) -> MessageView {
    if view.msg.status == MessageStatus::Streaming {
        if let Some(entry) = stream.read().by_id.get(&view.msg.id) {
            view.msg.content.clone_from(&entry.content);
            view.msg.thinking.clone_from(&entry.thinking);
            view.msg.tool_trace.clone_from(&entry.tool_trace);
            view.msg.thinking_steps.clone_from(&entry.thinking_steps);
            view.doc = entry.doc.clone();
            view.tool_marks.clone_from(&entry.tool_marks);
        }
    }
    view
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

/// Whether the newest thing of a running turn is its text, and no step.
pub(crate) fn writes(view: &MessageView) -> bool {
    let buckets = tool_pill_buckets(view);
    !view.msg.content.is_empty() && buckets.last().is_none_or(Vec::is_empty)
}

/// Glyph for a group: the shared tool glyph, or the generic one for a mix.
fn group_icon(calls: &[ToolCallDelta]) -> IconName {
    let Some(first) = calls.first() else {
        return IconName::Code;
    };
    if calls.iter().all(|call| call.name == first.name) {
        Step::of(first).kind.icon()
    } else {
        IconName::Code
    }
}

/// One finished group of tool calls as a single step line.
#[component]
fn GroupLine(message_id: String, overlay: Signal<Overlay>, calls: Vec<ToolCallDelta>) -> Element {
    rsx! {
        StepLine {
            message_id,
            overlay,
            text: step_summary(&calls, false),
            icon: group_icon(&calls),
            live: false,
            failed: calls.iter().any(|call| call.failed),
        }
    }
}

/// What was said between two groups of steps, below the group before it.
#[derive(Clone, PartialEq, Default)]
struct Said {
    after: Vec<ToolCallDelta>,
    blocks: Vec<Block>,
}

/// The finished blocks as bubbles: a new one begins below each group of steps.
fn bubbles(blocks: &[Block], buckets: &[Vec<ToolCallDelta>]) -> Vec<Said> {
    let mut said: Vec<Said> = Vec::new();
    for (block, calls) in blocks.iter().zip(buckets) {
        if said.is_empty() || !calls.is_empty() {
            said.push(Said {
                after: calls.clone(),
                blocks: Vec::new(),
            });
        }
        if let Some(last) = said.last_mut() {
            last.blocks.push(block.clone());
        }
    }
    said
}

/// Combine the raw Markdown of one rendered `.said` bubble (its settled blocks
/// plus any streaming tail). When a bubble mixes prose with a `live` card, the
/// raw `live` HTML/CSS/JS fence is omitted so long-pressing the prose selects
/// the visible reply; a live-only bubble still falls back to its raw source.
fn bubble_source(blocks: &[Block], tail: Option<&str>) -> Option<String> {
    let mut raw = String::new();
    for block in blocks {
        append_source_chunk(&mut raw, &block.source);
    }
    if let Some(tail) = tail {
        append_source_chunk(&mut raw, tail);
    }
    let stripped = strip_live_fences(&raw);
    let chosen = if !stripped.trim().is_empty() {
        stripped
    } else {
        raw
    };
    mesa_proto::non_blank(chosen.trim())
}

fn append_source_chunk(out: &mut String, chunk: &str) {
    if chunk.is_empty() {
        return;
    }
    if !out.is_empty() && !chunk.starts_with('\n') && !out.ends_with("\n\n") {
        if out.ends_with('\n') {
            out.push('\n');
        } else {
            out.push_str("\n\n");
        }
    }
    out.push_str(chunk);
}

fn fence_prefix(line: &str) -> Option<(char, usize, &str)> {
    let spaces = line.bytes().take(3).take_while(|&b| b == b' ').count();
    let trimmed = &line[spaces..];
    let ch = trimmed.chars().next()?;
    if ch != '`' && ch != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == ch).count();
    if count < 3 {
        return None;
    }
    Some((ch, count, &trimmed[count..]))
}

/// Remove ` ```live ... ``` ` blocks (and unclosed streaming live fences) while
/// preserving normal fenced code blocks and surrounding prose verbatim.
fn strip_live_fences(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut fence: Option<(char, usize, bool)> = None;
    let mut skip_blank_after_live = false;
    for segment in raw.split_inclusive('\n') {
        let body = segment.strip_suffix('\n').unwrap_or(segment);
        let body = body.strip_suffix('\r').unwrap_or(body);
        if let Some((fc, flen, is_live)) = fence {
            if !is_live {
                out.push_str(segment);
            }
            if let Some((ch, count, rest)) = fence_prefix(body) {
                if ch == fc && count >= flen && rest.trim().is_empty() {
                    fence = None;
                    if is_live {
                        skip_blank_after_live = true;
                    }
                }
            }
            continue;
        }
        if skip_blank_after_live && body.trim().is_empty() {
            skip_blank_after_live = false;
            continue;
        }
        skip_blank_after_live = false;
        if let Some((ch, count, info)) = fence_prefix(body) {
            if ch == '`' && info.contains('`') {
                out.push_str(segment);
                continue;
            }
            let is_live = live_title(info).is_some();
            fence = Some((ch, count, is_live));
            if !is_live {
                out.push_str(segment);
            }
            continue;
        }
        out.push_str(segment);
    }
    out
}

/// One bubble below its group of steps. `tail` is the text that is still coming.
#[component]
fn Bubble(
    app: Signal<AppModel>,
    stream: Signal<ActiveStreamState>,
    message_id: String,
    overlay: Signal<Overlay>,
    said: Said,
    tail: Option<TailView>,
) -> Element {
    let bubble_text = bubble_source(&said.blocks, tail.as_ref().map(|t| t.raw.as_str()));
    let fallback = CopySource::Message(message_id.clone());
    rsx! {
        if !said.after.is_empty() {
            GroupLine { message_id, overlay, calls: said.after }
        }
        div {
            class: "said",
            oncontextmenu: move |event| {
                // Long press: isolated selection of this rendered bubble only.
                event.prevent_default();
                event.stop_propagation();
                let source = match &bubble_text {
                    Some(text) => CopySource::Text(text.clone()),
                    None => fallback.clone(),
                };
                open_source_select(app, stream, &source, "message");
            },
            for block in said.blocks {
                div { key: "{block.id}", dangerous_inner_html: "{block.html}" }
            }
            if let Some(tail) = tail {
                {render_tail(tail)}
            }
        }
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
    view: MessageView,
    is_last: bool,
    footer: Option<String>,
) -> Element {
    let msg = &view.msg;
    let streaming = msg.status == MessageStatus::Streaming;
    let empty = msg.content.is_empty();
    let thinking =
        !msg.thinking_steps.is_empty() || !visible_thinking_text(&msg.thinking).is_empty();
    let tail = streaming.then(|| view.doc.tail_view());
    let tail = tail.filter(|tail| !tail.prose_html.is_empty() || tail.open_fence.is_some());
    let buckets = tool_pill_buckets(&view);
    let said = bubbles(&view.doc.completed, &buckets);
    let message_id = msg.id.clone();
    let activity = live_activity(&msg.thinking, &msg.tool_trace, writes(&view));
    let last_calls = buckets.last().cloned().unwrap_or_default();
    let show_live = streaming && !activity.is_empty();
    let waiting = streaming && empty && !show_live;
    // Text that is coming goes on in the last bubble, unless steps came in between.
    let goes_on = !show_live && last_calls.is_empty() && !said.is_empty();
    let ends_with = if goes_on { said.len() - 1 } else { usize::MAX };
    let mut pinned = use_signal(|| false);
    let has_text = !msg.content.trim().is_empty();
    let extras = !streaming && !empty && (is_last || pinned());
    let press_source = CopySource::Message(msg.id.clone());
    rsx! {
        div { class: "msg-assistant",
            if thinking || waiting {
                StepLine {
                    message_id: message_id.clone(),
                    overlay,
                    text: if waiting { "Thinking…".to_owned() } else { "Thought".to_owned() },
                    icon: IconName::Sparkle,
                    live: waiting,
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
                for (index, said) in said.into_iter().enumerate() {
                    Bubble {
                        key: "{index}",
                        app,
                        stream,
                        message_id: message_id.clone(),
                        overlay,
                        said,
                        tail: if index == ends_with {
                            tail.clone()
                        } else {
                            None
                        },
                    }
                }
                if show_live {
                    StepLine {
                        message_id: message_id.clone(),
                        overlay,
                        text: activity.clone(),
                        icon: IconName::Code,
                        live: true,
                        failed: false,
                    }
                } else if !last_calls.is_empty() {
                    GroupLine { message_id: message_id.clone(), overlay, calls: last_calls }
                }
                if let Some(tail) = tail.filter(|_| ends_with == usize::MAX) {
                    {
                        let tail_text = bubble_source(&[], Some(tail.raw.as_str()));
                        let tail_fallback = CopySource::Message(message_id.clone());
                        rsx! {
                            div {
                                class: "said",
                                oncontextmenu: move |event| {
                                    event.prevent_default();
                                    event.stop_propagation();
                                    let source = match &tail_text {
                                        Some(text) => CopySource::Text(text.clone()),
                                        None => tail_fallback.clone(),
                                    };
                                    open_source_select(app, stream, &source, "message");
                                },
                                {render_tail(tail)}
                            }
                        }
                    }
                }
            }
            ReplyNotes { app, view: view.clone(), is_last }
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

fn local_failure(text: &str) -> Option<&'static str> {
    if !text.starts_with("Local model failed")
        && !text.contains("Native engine exited")
        && !text.starts_with("Local engine stopped")
        && !text.starts_with("llama-server exited")
    {
        return None;
    }
    if text.contains("signal 4") || text.contains("SIGILL") || text.contains("signal: 4") {
        Some("The engine hit an unsupported instruction. Try CPU only in Tuning, then reload the model.")
    } else if text.contains("missing") || text.contains("Invalid model file") {
        Some("The model file is missing or incomplete. Import it again or download a fresh copy.")
    } else {
        Some("Reload the model in Local models. If it stops again, try CPU only in Tuning.")
    }
}

/// Continue pill, stopped note and the error card under a reply.
#[component]
fn ReplyNotes(app: Signal<AppModel>, view: MessageView, is_last: bool) -> Element {
    let nav = use_context::<Nav>();
    let msg = &view.msg;
    let stopped = msg.status == MessageStatus::Cancelled;
    let error = msg.error_text.clone();
    let auth = error.as_deref().and_then(auth_required_harness);
    let shown = error.as_deref().map(|text| {
        text.strip_prefix(AUTH_REQUIRED_PREFIX)
            .unwrap_or(text)
            .trim()
            .to_owned()
    });
    let guidance = shown.as_deref().and_then(local_failure);
    let continue_session = msg.session_id.clone();
    let show_continue = show_continue_chip(view.tool_capped, is_last, msg.status);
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
            div { class: "error-card", role: "alert",
                Icon { name: IconName::Alert, size: 18 }
                if let Some(help) = guidance {
                    div { class: "reply-problem",
                        strong { "Local model stopped" }
                        span { "{help}" }
                        button {
                            class: "pill-btn",
                            r#type: "button",
                            onclick: move |_| nav.open_settings(app, SettingsPage::Local),
                            "Local models"
                        }
                        details { class: "diagnostic-details",
                            summary { "Technical details" }
                            pre { dir: "ltr", "{text}" }
                        }
                    }
                } else if text.chars().count() > 360 || text.lines().count() > 6 {
                    details { class: "diagnostic-details",
                        summary { "Couldn’t finish the reply · Show details" }
                        pre { dir: "ltr", "{text}" }
                    }
                } else {
                    span { class: "error-text", "{text}" }
                }
                if let Some(harness) = auth {
                    button {
                        class: "pill-btn primary",
                        r#type: "button",
                        onclick: move |_| {
                            bridge::send_body(ClientBody::HarnessCommand {
                                harness,
                                op: HarnessOp::StartLogin,
                            });
                            nav.open_cli(app, harness);
                        },
                        "Sign in again"
                    }
                }
            }
        }
    }
}

/// Render the text that is still coming: escaped prose, then an open block of code or a live one.
pub(crate) fn render_tail(tail: TailView) -> Element {
    let TailView {
        prose_html,
        mut open_fence,
        ..
    } = tail;
    let title = open_fence.as_ref().and_then(|(info, _)| live_title(info));
    let title = title.map(str::to_owned);
    let live = title.and_then(|title| open_fence.take().map(|(_, code)| (title, code)));
    rsx! {
        if !prose_html.is_empty() {
            div { dangerous_inner_html: "{prose_html}" }
        }
        if let Some((title, code)) = live {
            // `mesa-live.js` shows what there is of it so far.
            div { class: "live-block writing", "data-title": "{title}",
                pre { class: "live-code",
                    code { "{code}" }
                }
            }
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

    use super::{bubbles, files_label, group_icon, show_continue_chip, visible_thinking_text};
    use crate::chat::Block;
    use crate::ui::kit::icons::IconName;

    #[test]
    fn a_new_bubble_begins_below_each_group_of_steps() {
        let block = |id| Block {
            id,
            source: format!("{id}\n\n"),
            html: format!("<p>{id}</p>"),
        };
        let call = || {
            vec![ToolCallDelta {
                id: "c".to_owned(),
                name: "Bash".to_owned(),
                arguments: String::new(),
                result: None,
                failed: false,
            }]
        };
        let blocks = [block(1), block(2), block(3), block(4)];
        // Steps came before the third block, and after the last one.
        let said = bubbles(&blocks, &[vec![], vec![], call(), vec![], call()]);
        let ids = |at: usize| said[at].blocks.iter().map(|one| one.id).collect::<Vec<_>>();
        assert_eq!(said.len(), 2);
        assert_eq!((ids(0), ids(1)), (vec![1, 2], vec![3, 4]));
        assert_eq!((said[0].after.len(), said[1].after.len()), (0, 1));
        // An answer that begins with steps has no empty bubble above them.
        assert_eq!(bubbles(&blocks[..1], &[call(), vec![]]).len(), 1);
        assert!(bubbles(&[], &[call()]).is_empty());
    }

    #[test]
    fn a_sent_message_has_no_holes() {
        let sent = "\nLook at this\n\n \n\nIn depth please\n\n";
        assert_eq!(super::without_gaps(sent), "Look at this\n\nIn depth please");
        assert_eq!(super::without_gaps("a\n  b\n\nc"), "a\n  b\n\nc");
    }

    #[test]
    fn only_a_really_long_message_is_folded() {
        assert!(!super::is_long("hello"));
        assert!(!super::is_long(&"a line\n".repeat(13)));
        assert!(super::is_long(&"a line\n".repeat(14)));
        assert!(super::is_long(&"word ".repeat(120)));
        assert!(!super::is_long(&"word ".repeat(80)));
    }

    #[test]
    fn local_errors_keep_the_log_behind_an_actionable_summary() {
        for log in [
            "Local model failed to start: llama-server exited\nvroot: terminated with signal 4",
            "Native engine exited (signal: 4 (SIGILL))",
        ] {
            assert!(super::local_failure(log).unwrap().contains("CPU only"));
        }
        assert!(super::local_failure("Provider unavailable").is_none());
        assert!(super::local_failure("Remote process got signal 4").is_none());
    }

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
    fn a_group_uses_the_shared_glyph_or_the_generic_one() {
        let call = |name: &str| ToolCallDelta {
            id: name.to_owned(),
            name: name.to_owned(),
            ..ToolCallDelta::default()
        };
        assert_eq!(group_icon(&[]), IconName::Code);
        assert_eq!(group_icon(&[call("read_file")]), IconName::File);
        let mixed = [call("read_file"), call("run_command")];
        assert_eq!(group_icon(&mixed), IconName::Code);
    }

    #[test]
    fn bubble_source_isolates_each_assistant_bubble_and_omits_live_html_beside_prose() {
        use crate::chat::StreamingDoc;

        let mut doc = StreamingDoc::default();
        doc.push("On it — every single topic will be covered.\n\n");
        let after_first = doc.completed_len();
        doc.push("```live Kawa Matrix\n<style>body{color:red}</style><div>hi</div>\n```\n\n");
        doc.push("2. Existing Kawa Source vs. Fresh MIT Candidate\n\n");
        doc.push("```rust\nfn keep_me() {}\n```\n");
        doc.finish();

        let call = || {
            vec![ToolCallDelta {
                id: "c1".to_owned(),
                name: "delegate_tasks".to_owned(),
                arguments: String::new(),
                result: Some("ok".to_owned()),
                failed: false,
            }]
        };
        let mut buckets = vec![Vec::new(); doc.completed_len() + 1];
        buckets[after_first] = call();
        let said = bubbles(&doc.completed, &buckets);
        assert_eq!(said.len(), 2);

        let first = super::bubble_source(&said[0].blocks, None).expect("first bubble");
        assert_eq!(first, "On it — every single topic will be covered.");

        let second = super::bubble_source(&said[1].blocks, None).expect("second bubble");
        assert!(
            !second.contains("On it — every single topic"),
            "must not bleed earlier bubble: {second}"
        );
        assert!(
            !second.contains("<style>"),
            "must omit raw live HTML beside prose: {second}"
        );
        assert!(second.contains("2. Existing Kawa Source vs. Fresh MIT Candidate"));
        assert!(second.contains("```rust\nfn keep_me() {}\n```"));

        // A live-only bubble still falls back to its raw source.
        let mut only_live = StreamingDoc::default();
        only_live.push("```live Solo\n<div>only</div>\n```\n");
        only_live.finish();
        let solo = super::bubble_source(&only_live.completed, None).expect("live fallback");
        assert!(solo.contains("<div>only</div>"));

        // A streaming tail bubble selects its live tail text.
        let streaming = super::bubble_source(&[], Some("Streaming final answer…")).expect("tail");
        assert_eq!(streaming, "Streaming final answer…");
    }
}
