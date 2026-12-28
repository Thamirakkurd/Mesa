//! One chat turn: a soft user bubble, or unboxed serif assistant prose with
//! step lines, an action row and a checkpoint card.
//!
//! Completed Markdown blocks are rendered to HTML once. A streaming turn's
//! tail and open fence are re-rendered each tick without touching settled
//! HTML, which keeps the 30 Hz coalescing loop cheap.

use std::rc::Rc;

use dioxus::prelude::*;
use mesa_proto::{
    auth_required_harness, live_title, own_words, sent_path, AttachmentSummary, ClientBody,
    HarnessId, HarnessOp, MessageRole, MessageStatus, OwnTask, ToolCallDelta,
    TurnCheckpointSummary, AUTH_REQUIRED_PREFIX,
};

use crate::bridge;
use crate::chat::{Block, TailView};
use crate::model::{usage_footer_text, ActiveStreamState, AppModel, MessageView};
use crate::ui::chat::copy::{CopyButton, CopySource};
use crate::ui::chat::picture_view::{is_picture, open_picture};
use crate::ui::chat::step_facts::Step;
use crate::ui::chat::steps::{live_activity, step_summary, StepLine};
use crate::ui::kit::icons::{Icon, IconName};
use crate::ui::own_tasks::{OwnCard, OwnMark};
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

/// What the app knows of a message beside its text. The whole chat asks for it at once: a look
/// of each row into the app, for every typed letter, took longer than the letter itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Extras {
    /// What an answer has used is shown below it.
    usage: bool,
    /// The same with the plan as it is now. That stands below the newest answer only.
    with_plan: Option<String>,
    files: Option<Rc<Vec<AttachmentSummary>>>,
    /// What an answer has set up.
    own: Vec<OwnTask>,
}

impl Extras {
    pub fn of(app: &AppModel, view: &MessageView) -> Self {
        let own = app.own_tasks.rows.iter();
        Self {
            usage: app.usage_footer_enabled && view.msg.role != MessageRole::User,
            with_plan: None,
            files: app.sent_files.get(&view.msg.id).cloned(),
            own: own
                .filter(|row| row.message_id == view.msg.id)
                .cloned()
                .collect(),
        }
    }

    pub fn add_plan(&mut self, app: &AppModel, view: &MessageView, now: u64) {
        let cli = HarnessId::parse(&app.selection.provider_id);
        let cli = cli.and_then(|id| app.harnesses.get(&id));
        let limits = cli.map(|cli| cli.plan.of_model(&app.selection.model_id));
        self.with_plan = self
            .usage
            .then(|| usage_footer_text(&view.msg, &limits.unwrap_or_default(), now))
            .flatten();
    }

    /// What an answer has used, and how long its first word took.
    fn footer(&self, stream: Signal<ActiveStreamState>, view: &MessageView) -> Option<String> {
        let used = match &self.with_plan {
            Some(used) => used.clone(),
            None if self.usage => usage_footer_text(&view.msg, &[], 0)?,
            None => return None,
        };
        let waited = stream.peek().first_words.get(&view.msg.id).copied();
        Some(match waited {
            Some(ms) => format!("First word after {:.1} s · {used}", f64::from(ms) / 1000.0),
            None => used,
        })
    }

    /// The files that went with a message. Of messages from older versions only the names are left.
    fn files(&self, view: &MessageView) -> Rc<Vec<AttachmentSummary>> {
        self.files.clone().unwrap_or_else(|| {
            let names = view.msg.attachment_names.iter();
            let named = names.map(|name| AttachmentSummary {
                name: name.clone(),
                ..AttachmentSummary::default()
            });
            Rc::new(named.collect())
        })
    }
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
    view: Rc<MessageView>,
    mut overlay: Signal<Overlay>,
    checkpoint: Option<TurnCheckpointSummary>,
    extras: Extras,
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
                    files: extras.files(&view),
                    view: view.clone(),
                }
            } else {
                AssistantBody {
                    app,
                    stream,
                    overlay,
                    view: view.clone(),
                    is_last,
                    footer: extras.footer(stream, &view),
                }
                for row in extras.own {
                    OwnCard { key: "{row.id}", app, row }
                }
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

/// The right-aligned soft bubble, with attachment previews above it and the
/// Copy button below. A long text is folded.
#[component]
fn UserBubble(
    app: Signal<AppModel>,
    stream: Signal<ActiveStreamState>,
    overlay: Signal<Overlay>,
    view: Rc<MessageView>,
    files: Rc<Vec<AttachmentSummary>>,
) -> Element {
    let nav = use_context::<Nav>();
    let count = files.len().min(4);
    let picture = files.iter().find(|file| is_picture(file));
    let picture = picture.map(|file| file.id.clone());
    let source = CopySource::Message(view.msg.id.clone());
    let has_text = !view.msg.content.trim().is_empty();
    let mut open = use_signal(|| false);
    let text = without_gaps(&view.msg.content);
    let long = is_long(&text);
    let folded = long && !open();
    let row = format!("msg-{}", view.msg.id);
    rsx! {
        div { class: "msg-user",
            if !files.is_empty() {
                div { class: "msg-attachments n{count}",
                    for file in files.iter().cloned() {
                        if file.thumbnail.is_empty() && file.kind != "video" {
                            div { class: "sent-file",
                                Icon { name: IconName::File, size: 18 }
                                span { class: "att-ext", "{crate::ui::chat::composer::file_type(&file.name)}" }
                                span { class: "att-name", "{file.name}" }
                            }
                        } else if file.kind == "video" {
                            // `mesa-made.js` plays it when it is tapped.
                            div {
                                class: "sent-video",
                                role: "button",
                                aria_label: "Play {file.name}",
                                "data-file": sent_path(&view.msg.session_id, &file.id, &file.name),
                                if file.thumbnail.is_empty() {
                                    span { class: "sent-file", span { class: "att-name", "{file.name}" } }
                                } else {
                                    img {
                                        class: "sent-img",
                                        alt: "{file.name}",
                                        src: "data:image/jpeg;base64,{file.thumbnail}",
                                    }
                                    span { class: "att-badge",
                                        if file.detail.is_empty() {
                                            "Video"
                                        } else {
                                            "{file.detail}"
                                        }
                                    }
                                }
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
                div { class: "msg-user-bubble",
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
                        source,
                        label: "Copy message".to_owned(),
                        what: "message".to_owned(),
                        picture,
                    }
                }
            }
        }
    }
}

/// A streaming row renders its live tail from the stream signal; this
/// conditional read is the only subscription, so settled rows never
/// re-render per delta. The entry is seeded from the static view on its
/// first delta, so the prefix is never doubled or lost.
pub(crate) fn live_view(
    mut view: Rc<MessageView>,
    stream: Signal<ActiveStreamState>,
) -> Rc<MessageView> {
    if view.msg.status == MessageStatus::Streaming {
        if let Some(entry) = stream.read().by_id.get(&view.msg.id) {
            let view = Rc::make_mut(&mut view);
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

/// Icon row under a reply. Copy message is always shown for a reply with
/// text; Fork, Export and the usage footer appear with `extras` (last turn,
/// or after a tap on the reply).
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
                source,
                label: "Copy message".to_owned(),
                what: "message".to_owned(),
            }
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

/// One bubble below its group of steps. `tail` is the text that is still coming.
#[component]
fn Bubble(
    message_id: String,
    overlay: Signal<Overlay>,
    said: Said,
    tail: Option<TailView>,
) -> Element {
    rsx! {
        if !said.after.is_empty() {
            GroupLine { message_id, overlay, calls: said.after }
        }
        div { class: "said",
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
    view: Rc<MessageView>,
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
                onclick: move |_| {
                    if !bridge::has_text_selection() {
                        pinned.set(!pinned());
                    }
                },
                for (index, said) in said.into_iter().enumerate() {
                    Bubble {
                        key: "{index}",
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
                    div { class: "said", {render_tail(tail)} }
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
fn ReplyNotes(app: Signal<AppModel>, view: Rc<MessageView>, is_last: bool) -> Element {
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
}
