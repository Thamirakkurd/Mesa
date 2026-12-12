//! Floating composer above the dock: a resting pill that expands to an
//! elevated card on focus/content/attachments/queue. The draft lives on
//! [`AppModel`] (never a local signal) so it survives view switches. Only
//! explicit Send/Queue/Steer clear it (see [`submit_message`],
//! [`queue_message`], [`steer_message`]), exactly as before the redesign.

use dioxus::prelude::*;
use mesa_proto::{AttachmentSummary, ClientBody, QueuedItemSummary, SkillSummary, ThinkingLevel};

use crate::app_model::{AppModel, ComposerMode, ThinkingLevel as ModelThinkingLevel};
use crate::bridge;
use crate::components::overlay::Overlay;

const INPUT_ID: &str = "composer-input";
const SCROLLER_ID: &str = "chat-scroller";

/// Label for the `[Model · Effort]` pill: the active model plus the compact
/// effort-dots glyph in single-agent mode, or the Orchestrator/Table
/// summary in multi-agent modes.
pub fn pill_label(
    mode: ComposerMode,
    model_name: &str,
    effort: Option<ModelThinkingLevel>,
    pipeline: &str,
    seats: usize,
) -> String {
    match mode {
        ComposerMode::Single => match effort {
            Some(level) => format!("{model_name} · {}", effort_dots(level, true)),
            None => model_name.to_owned(),
        },
        ComposerMode::Orchestrator => format!("Orchestrator · {pipeline}"),
        ComposerMode::Table => format!("Table · {seats} seats"),
    }
}

/// Compact effort glyph: filled dots up to the level on a 4-dot track.
/// Returns an empty string for non-reasoning models (`supports == false`);
/// `Off` renders four hollow dots.
pub fn effort_dots(level: ThinkingLevel, supports: bool) -> String {
    if !supports {
        return String::new();
    }
    let filled = match level {
        ThinkingLevel::Off => 0usize,
        ThinkingLevel::Low => 1,
        ThinkingLevel::Medium => 2,
        ThinkingLevel::High => 3,
        ThinkingLevel::XHigh => 4,
    };
    let mut out = String::with_capacity(8);
    for index in 0..4 {
        out.push(if index < filled { '●' } else { '○' });
    }
    out
}

fn streaming_activity(app: &Signal<AppModel>) -> String {
    let state = app.read();
    if state.streaming.is_none() {
        return String::new();
    }
    state
        .streaming_activity
        .clone()
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| "Thinking…".to_owned())
}

fn slash_matches(app: &Signal<AppModel>, token: Option<&str>) -> Vec<SkillSummary> {
    let Some(token) = token else {
        return Vec::new();
    };
    app.read()
        .skills
        .iter()
        .filter(|skill| skill.name.contains(token))
        .take(8)
        .cloned()
        .collect()
}

#[component]
pub fn Composer(mut app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    let mut menu_open = use_signal(|| false);
    let mut focused = use_signal(|| false);
    let state = app.read();
    let mode = state.composer_mode();
    let generating = state.is_generating();
    let activity = streaming_activity(&app);
    let text = state.draft.clone();
    let blank = text.trim().is_empty();
    let slash = slash_token(&text);
    let matches = slash_matches(&app, slash.as_deref());
    let queue = state.queue.clone();
    let attachments = state.attachments.clone();
    let listening = state.voice_listening;
    let voice_partial = state.voice_partial.clone();
    let expanded =
        focused() || !text.trim().is_empty() || !attachments.is_empty() || !queue.is_empty();
    let composer_notice = state
        .notice
        .clone()
        .filter(|note| matches!(note.scope.as_str(), "composer" | "sections" | "table"));
    let placeholder = match mode {
        ComposerMode::Table => "Message the table…",
        ComposerMode::Orchestrator => "Ask the orchestrator…",
        ComposerMode::Single => "Ask Mesa",
    };
    drop(state);
    rsx! {
        div { class: "composer-wrap", "data-no-swipe": "true",
            if let Some(notice) = &composer_notice {
                div { class: if notice.ok { "notice ok" } else { "notice err" },
                    "{notice.text}"
                }
            }
            SlashPickerSlot { matches: matches.clone(), slash: slash.clone(), app, expanded }
            div {
                class: if expanded { "composer expanded" } else { "composer" },
                if !attachments.is_empty() {
                    { AttachmentStrip { items: attachments.clone() } }
                }
                if !queue.is_empty() {
                    { QueueStrip { items: queue } }
                }
                if listening {
                    div { class: "voice-ghost",
                        span { class: "voice-ghost-dot" }
                        if voice_partial.is_empty() {
                            "Listening…"
                        } else {
                            "{voice_partial}"
                        }
                    }
                }
                textarea {
                    id: "{INPUT_ID}",
                    class: "composer-input",
                    placeholder: "{placeholder}",
                    rows: "1",
                    value: "{text}",
                    onfocus: move |_| {
                        focused.set(true);
                        menu_open.set(false);
                    },
                    onblur: move |_| focused.set(false),
                    oninput: move |event| {
                        app.write().draft = event.value();
                        bridge::autosize_textarea(INPUT_ID);
                    },
                }
                div { class: "composer-toolbar",
                    PlusMenu { app, overlay, open: menu_open }
                    ModelPill { app, overlay, mode }
                    div { style: "flex: 1 1 auto" }
                    if !activity.is_empty() {
                        span {
                            class: "thinking-pill active",
                            title: "Tool activity",
                            span { class: "thinking-activity", "{activity}" }
                        }
                    }
                    button {
                        class: if listening { "voice-mic listening" } else { "voice-mic" },
                        r#type: "button",
                        title: if listening { "Stop voice input" } else { "Voice input" },
                        aria_label: if listening { "Stop voice input" } else { "Voice input" },
                        onclick: move |_| toggle_voice(app),
                        "🎙"
                    }
                    SendButton { app, overlay, generating, blank }
                }
            }
        }
    }
}

/// Slash completions floating above the composer card.
#[component]
fn SlashPickerSlot(
    matches: Vec<SkillSummary>,
    slash: Option<String>,
    app: Signal<AppModel>,
    expanded: bool,
) -> Element {
    if !expanded || matches.is_empty() {
        return rsx! {};
    }
    rsx! {
        div { class: "slash-picker",
            for skill in matches {
                SlashRow { key: "{skill.name}", skill, slash: slash.clone(), app }
            }
        }
    }
}

#[component]
fn SlashRow(skill: SkillSummary, slash: Option<String>, mut app: Signal<AppModel>) -> Element {
    rsx! {
        button {
            class: "slash-row",
            r#type: "button",
            onclick: move |_| {
                let insert = format!("/{name} ", name = skill.name);
                let mut state = app.write();
                let mut draft = state.draft.clone();
                if let Some(token) = &slash {
                    if let Some(pos) = draft.rfind(&format!("/{token}")) {
                        draft.replace_range(pos.., &insert);
                    } else {
                        draft.push_str(&insert);
                    }
                } else {
                    draft.push_str(&insert);
                }
                state.draft = draft;
                drop(state);
                bridge::autosize_textarea(INPUT_ID);
            },
            span { class: "slash-name", "/{skill.name}" }
            if !skill.description.is_empty() {
                span { class: "slash-desc", "{skill.description}" }
            }
        }
    }
}

/// `[Model · Effort]` inline pill opening the model sheet. Shows the active
/// model name (or the Orchestrator/Table summary) with the effort glyph.
#[component]
fn ModelPill(app: Signal<AppModel>, mut overlay: Signal<Overlay>, mode: ComposerMode) -> Element {
    let state = app.read();
    let model_name = match state.model_options().into_iter().find(|option| {
        option.provider_id == state.selection.provider_id
            && option.model_id == state.selection.model_id
    }) {
        Some(option) => option.label.clone(),
        None => state.selection.model_id.clone(),
    };
    let effort = match state.thinking {
        ModelThinkingLevel::Off => None,
        level => Some(level),
    };
    let pipeline = state.sectioned_settings.pipeline.label().to_owned();
    let seats = state.table_seats.len();
    drop(state);
    let label = pill_label(mode, &model_name, effort, &pipeline, seats);
    rsx! {
        button {
            class: "model-pill press",
            r#type: "button",
            title: "Model and effort",
            aria_label: "Model: {label}",
            onclick: move |_| overlay.set(Overlay::ModelPicker),
            "{label}"
        }
    }
}

/// Circular send/stop cross-fade: high-contrast ↑ at rest, ■ while
/// generating. Queue/Steer sit beside it during generation.
#[component]
fn SendButton(
    app: Signal<AppModel>,
    overlay: Signal<Overlay>,
    generating: bool,
    blank: bool,
) -> Element {
    rsx! {
        if generating {
            button {
                class: "btn ghost composer-queue-btn",
                r#type: "button",
                title: "Queue for after this turn",
                disabled: blank,
                onclick: move |_| queue_message(app),
                "Queue"
            }
            button {
                class: "btn ghost composer-queue-btn",
                r#type: "button",
                title: "Send as steering instruction",
                disabled: blank,
                onclick: move |_| steer_message(app),
                "Steer"
            }
        }
        button {
            class: if generating { "send-btn stop" } else { "send-btn" },
            r#type: "button",
            title: if generating { "Stop" } else { "Send" },
            disabled: !generating && blank,
            aria_label: if generating { "Stop" } else { "Send" },
            onclick: move |_| {
                if app.read().is_generating() {
                    cancel_generation(app);
                } else {
                    submit_message(app, overlay);
                }
            },
            span { class: "send-glyph", if generating { "■" } else { "↑" } }
        }
    }
}

/// `+` anchored popover: a component-local spring above the button with
/// icon+label rows. Every legacy attach capability is kept (Camera, Photos,
/// Files, Live screenshot) alongside the new destinations. Dismissal is by
/// an outside-tap scrim (the sheet's own scrim owns the rest).
#[component]
fn PlusMenu(
    app: Signal<AppModel>,
    mut overlay: Signal<Overlay>,
    mut open: Signal<bool>,
) -> Element {
    let is_open = open();
    rsx! {
        div { class: "plus-menu-wrap",
            button {
                class: if is_open { "plus-btn open press" } else { "plus-btn press" },
                r#type: "button",
                title: "Add to chat",
                aria_label: "Add to chat",
                aria_expanded: "{is_open}",
                onclick: move |_| open.set(!open()),
                "+"
            }
            if is_open {
                div {
                    class: "plus-scrim",
                    onclick: move |_| open.set(false),
                }
                div { class: "plus-popover", role: "menu",
                    PlusRow {
                        icon: "📷",
                        label: "Camera",
                        onclick: move |_| {
                            open.set(false);
                            bridge::send_body(ClientBody::PickMedia);
                        },
                    }
                    PlusRow {
                        icon: "🖼",
                        label: "Photos",
                        onclick: move |_| {
                            open.set(false);
                            bridge::send_body(ClientBody::PickMedia);
                        },
                    }
                    PlusRow {
                        icon: "📄",
                        label: "Files",
                        onclick: move |_| {
                            open.set(false);
                            bridge::send_body(ClientBody::PickFile);
                        },
                    }
                    PlusRow {
                        icon: "🖥",
                        label: "Live screenshot",
                        onclick: move |_| {
                            open.set(false);
                            bridge::send_body(ClientBody::CaptureScreenAttachment);
                        },
                    }
                    PlusRow {
                        icon: "＋",
                        label: "Project",
                        onclick: move |_| {
                            open.set(false);
                            overlay.set(Overlay::NewProject);
                        },
                    }
                    PlusRow {
                        icon: "✦",
                        label: "Skills Hub",
                        onclick: move |_| {
                            open.set(false);
                            overlay.set(Overlay::Skills);
                        },
                    }
                    PlusRow {
                        icon: "🔌",
                        label: "MCP Connectors",
                        onclick: move |_| {
                            open.set(false);
                            overlay.set(Overlay::McpServers);
                        },
                    }
                    PlusRow {
                        icon: "⎇",
                        label: "Git & Diff",
                        onclick: move |_| {
                            open.set(false);
                            overlay.set(Overlay::Git);
                        },
                    }
                    PlusRow {
                        icon: "👁",
                        label: "Local Preview",
                        onclick: move |_| {
                            open.set(false);
                            overlay.set(Overlay::Preview);
                        },
                    }
                    span { class: "plus-popover-hint", "More in the drawer" }
                }
            }
        }
    }
}

#[component]
fn PlusRow(icon: &'static str, label: &'static str, onclick: EventHandler<()>) -> Element {
    rsx! {
        button {
            class: "plus-row",
            r#type: "button",
            role: "menuitem",
            onclick: move |_| onclick.call(()),
            span { class: "plus-row-icon", "{icon}" }
            span { "{label}" }
        }
    }
}

/// Top attachment strip: rounded thumbnails with × badges in a horizontal
/// scroller; two or more images overlap into a deck.
#[component]
fn AttachmentStrip(items: Vec<AttachmentSummary>) -> Element {
    let deck = items.len() >= 2;
    rsx! {
        div { class: if deck { "attachment-strip hscroll deck" } else { "attachment-strip hscroll" },
            for item in items.into_iter() {
                AttachmentChip { key: "{item.id}", item }
            }
        }
    }
}

#[component]
fn AttachmentChip(item: AttachmentSummary) -> Element {
    rsx! {
        span { class: "attachment-chip-wrap",
            if !item.thumbnail.is_empty() {
                img {
                    class: "attachment-thumb",
                    alt: "{item.name}",
                    src: "data:image/jpeg;base64,{item.thumbnail}",
                }
            } else {
                span { class: "attachment-file", "{item.name}" }
            }
            button {
                class: "attachment-remove press",
                r#type: "button",
                title: "Remove attachment",
                aria_label: "Remove {item.name}",
                onclick: move |_| bridge::send_body(ClientBody::RemoveAttachment {
                    id: item.id.clone(),
                }),
                "×"
            }
        }
    }
}

/// Visible queue: compact pills (tap text to edit, × to cancel).
#[component]
fn QueueStrip(items: Vec<QueuedItemSummary>) -> Element {
    let editing = use_signal(|| None::<String>);
    let edit_text = use_signal(String::new);
    rsx! {
        div { class: "queue-strip hscroll",
            for (index, item) in items.into_iter().enumerate() {
                QueueItem { key: "{item.id}", index, item, editing, edit_text }
            }
        }
    }
}

#[component]
fn QueueItem(
    index: usize,
    item: QueuedItemSummary,
    mut editing: Signal<Option<String>>,
    mut edit_text: Signal<String>,
) -> Element {
    let is_editing = editing() == Some(item.id.clone());
    rsx! {
        span { class: "queue-pill",
            span { class: "queue-index", "{index + 1}" }
            if is_editing {
                QueueEditor {
                    session_id: item.session_id.clone(),
                    queue_id: item.id.clone(),
                    edit_text,
                    editing,
                }
            } else {
                button {
                    class: "queue-text press",
                    r#type: "button",
                    title: "Tap to edit",
                    onclick: {
                        let queue_id = item.id.clone();
                        let text = item.text.clone();
                        move |_| {
                            edit_text.set(text.clone());
                            editing.set(Some(queue_id.clone()));
                        }
                    },
                    "{item.text}"
                }
                button {
                    class: "queue-remove press",
                    r#type: "button",
                    title: "Remove queued message",
                    aria_label: "Remove queued message",
                    onclick: {
                        let session_id = item.session_id.clone();
                        let queue_id = item.id.clone();
                        move |_| bridge::send_body(ClientBody::CancelQueuedMessage {
                            session_id,
                            queue_id,
                        })
                    },
                    "×"
                }
            }
        }
    }
}

#[component]
fn QueueEditor(
    session_id: String,
    queue_id: String,
    mut edit_text: Signal<String>,
    mut editing: Signal<Option<String>>,
) -> Element {
    let value = edit_text();
    rsx! {
        input {
            class: "queue-edit-input",
            r#type: "text",
            value: "{value}",
            autofocus: true,
            oninput: move |event| edit_text.set(event.value()),
            onkeydown: move |event| {
                if event.key() == Key::Enter {
                    let text = edit_text().trim().to_owned();
                    if !text.is_empty() {
                        bridge::send_body(ClientBody::EditQueuedMessage {
                            session_id: session_id.clone(),
                            queue_id: queue_id.clone(),
                            text,
                        });
                        editing.set(None);
                    }
                }
                if event.key() == Key::Escape {
                    editing.set(None);
                }
            },
        }
        button {
            class: "btn ghost queue-edit-save press",
            r#type: "button",
            title: "Save queued message",
            onclick: {
                let session_id = session_id.clone();
                let queue_id = queue_id.clone();
                move |_| {
                    let text = edit_text().trim().to_owned();
                    if !text.is_empty() {
                        bridge::send_body(ClientBody::EditQueuedMessage {
                            session_id: session_id.clone(),
                            queue_id: queue_id.clone(),
                            text,
                        });
                    }
                    editing.set(None);
                }
            },
            "Save"
        }
        button {
            class: "btn ghost queue-edit-cancel press",
            r#type: "button",
            title: "Cancel editing",
            onclick: move |_| editing.set(None),
            "×"
        }
    }
}

/// Toggle voice-to-prompt: start sends `StartVoice` (device-default
/// language), stop sends `StopVoice`. Interim/final transcripts arrive as
/// `VoiceTranscript` frames; a final appends to the draft in the model.
fn toggle_voice(mut app: Signal<AppModel>) {
    let listening = app.read().voice_listening;
    let mut state = app.write();
    if listening {
        state.voice_listening = false;
        state.voice_partial.clear();
        drop(state);
        bridge::send_body(ClientBody::StopVoice);
    } else {
        state.voice_listening = true;
        state.voice_partial.clear();
        drop(state);
        bridge::send_body(ClientBody::StartVoice { lang: None });
    }
}

fn cancel_generation(app: Signal<AppModel>) {
    let session_id = app.read().active_session_id.clone();
    bridge::send_body(ClientBody::CancelGeneration { session_id });
}

fn submit_message(mut app: Signal<AppModel>, mut overlay: Signal<Overlay>) {
    // Send follows the pill mode: Orchestrator and Table runs consume the
    // draft as their prompt; Single Agent sends a plain chat turn below.
    let mode = app.read().composer_mode();
    match mode {
        ComposerMode::Table => {
            start_table_run(app, overlay);
            return;
        }
        ComposerMode::Orchestrator => {
            start_orchestrator_run(app);
            return;
        }
        ComposerMode::Single => {}
    }
    let draft_text = app.read().draft.clone();
    let Some(fields) = turn_fields(&app, &draft_text, Some(&mut overlay)) else {
        return;
    };
    let submitted = fields.attachment_ids.clone();
    bridge::send_body(ClientBody::SendUserMessage {
        session_id: fields.session_id,
        text: fields.text,
        provider_id: fields.provider_id,
        model_id: fields.model_id,
        thinking_level: fields.thinking_level,
        attachment_ids: fields.attachment_ids,
    });
    // Explicit send: the only path that clears the draft, alongside the
    // submitted attachment chips.
    let mut state = app.write();
    state.clear_submitted_attachments(&submitted);
    state.draft.clear();
    drop(state);
    bridge::autosize_textarea(INPUT_ID);
    bridge::scroll_chat_to_bottom(SCROLLER_ID);
}

/// Queue the draft behind the active turn so the visible queue is reachable.
fn queue_message(mut app: Signal<AppModel>) {
    let draft_text = app.read().draft.clone();
    let Some(fields) = turn_fields(&app, &draft_text, None) else {
        return;
    };
    let submitted = fields.attachment_ids.clone();
    bridge::send_body(ClientBody::QueueUserMessage { fields });
    let mut state = app.write();
    state.clear_submitted_attachments(&submitted);
    state.draft.clear();
    drop(state);
    bridge::autosize_textarea(INPUT_ID);
}

/// Send the draft as an Orchestrator Mode run. Provider/model ride along
/// as the run defaults; the daemon resolves each role from the role
/// routing and dispatches API or harness per ref.
fn start_orchestrator_run(mut app: Signal<AppModel>) {
    let draft_text = app.read().draft.clone();
    let Some(fields) = turn_fields(&app, &draft_text, None) else {
        app.write().notice = Some(mesa_proto::Notice {
            scope: "composer".to_owned(),
            ok: false,
            text: "Select a model in Orchestrator mode — open Providers & Models to add one"
                .to_owned(),
        });
        return;
    };
    bridge::send_body(ClientBody::StartSectionedTurn {
        session_id: fields.session_id,
        prompt: fields.text,
        provider_id: fields.provider_id,
        model_id: fields.model_id,
        thinking_level: fields.thinking_level,
        section_count: 6,
    });
    app.write().draft.clear();
}

/// Send the draft as a Table Mode run with the seats/Chair/toggles configured
/// in the Table sheet. `table_start` always returns a payload (the Chair
/// falls back to the first seat, then the active selection), so the run
/// starts without an extra round-trip through the sheet.
fn start_table_run(mut app: Signal<AppModel>, _overlay: Signal<Overlay>) {
    let draft_text = app.read().draft.clone();
    let (session_id, start) = {
        let state = app.read();
        (
            state.active_session_id.clone(),
            state.table_start(draft_text.trim().to_owned()),
        )
    };
    bridge::send_body(ClientBody::StartTableTurn {
        session_id,
        prompt: start.prompt,
        seats: start.seats,
        chair: start.chair,
        read_only_ctx: start.read_only_ctx,
        cross_critique: start.cross_critique,
    });
    app.write().draft.clear();
}

fn steer_message(mut app: Signal<AppModel>) {
    let draft_text = app.read().draft.clone();
    let Some(fields) = turn_fields(&app, &draft_text, None) else {
        return;
    };
    let submitted = fields.attachment_ids.clone();
    bridge::send_body(ClientBody::SteerGeneration {
        session_id: fields.session_id,
        text: fields.text,
        provider_id: fields.provider_id,
        model_id: fields.model_id,
        thinking_level: fields.thinking_level,
        attachment_ids: fields.attachment_ids,
    });
    let mut state = app.write();
    state.clear_submitted_attachments(&submitted);
    state.draft.clear();
    drop(state);
    bridge::autosize_textarea(INPUT_ID);
}

struct TurnFields {
    session_id: Option<String>,
    text: String,
    provider_id: String,
    model_id: String,
    thinking_level: ThinkingLevel,
    attachment_ids: Vec<String>,
}

fn turn_fields(
    app: &Signal<AppModel>,
    draft_text: &str,
    mut overlay: Option<&mut Signal<Overlay>>,
) -> Option<TurnFields> {
    let text = draft_text.trim().to_owned();
    if text.is_empty() {
        return None;
    }
    let state = app.read();
    let selection = state.selection.clone();
    let attachments = state
        .attachments
        .iter()
        .map(|row| row.id.clone())
        .collect::<Vec<_>>();
    let session_id = state.active_session_id.clone();
    let thinking_level = state.thinking;
    if selection.provider_id.is_empty() || selection.model_id.is_empty() {
        drop(state);
        if let Some(overlay) = overlay.as_deref_mut() {
            overlay.set(Overlay::ModelPicker);
        }
        return None;
    }
    Some(TurnFields {
        session_id,
        text,
        provider_id: selection.provider_id,
        model_id: selection.model_id,
        thinking_level: match thinking_level {
            ModelThinkingLevel::Off => ThinkingLevel::Auto,
            ModelThinkingLevel::Low => ThinkingLevel::Low,
            ModelThinkingLevel::Medium => ThinkingLevel::Medium,
            ModelThinkingLevel::High => ThinkingLevel::High,
            ModelThinkingLevel::XHigh => ThinkingLevel::XHigh,
        },
        attachment_ids: attachments,
    })
}

fn slash_token(text: &str) -> Option<String> {
    let tail = text.rsplit('\n').next().unwrap_or(text);
    let token_start = tail.rfind('/')?;
    let after = &tail[token_start + 1..];
    if after.contains(char::is_whitespace) {
        return None;
    }
    Some(after.to_owned())
}

#[cfg(test)]
mod tests {
    use super::{effort_dots, pill_label};
    use crate::app_model::{ComposerMode, ThinkingLevel};

    #[test]
    fn pill_shows_model_and_dots_for_single_agent() {
        let label = pill_label(
            ComposerMode::Single,
            "Muse Ember",
            Some(ThinkingLevel::High),
            "Planner+Executor",
            3,
        );
        assert_eq!(label, "Muse Ember · ●●●○");
    }

    #[test]
    fn pill_hides_dots_without_thinking_support() {
        let label = pill_label(
            ComposerMode::Single,
            "gpt-4o-mini",
            None,
            "Planner+Executor",
            3,
        );
        assert_eq!(label, "gpt-4o-mini");
        assert_eq!(effort_dots(ThinkingLevel::High, false), "");
    }

    #[test]
    fn pill_summarises_orchestrator_and_table_modes() {
        assert_eq!(
            pill_label(
                ComposerMode::Orchestrator,
                "Any",
                None,
                "Planner+Executor+Reviewer",
                4,
            ),
            "Orchestrator · Planner+Executor+Reviewer"
        );
        assert_eq!(
            pill_label(ComposerMode::Table, "Any", None, "Planner+Executor", 4),
            "Table · 4 seats"
        );
    }

    #[test]
    fn dots_fill_is_capped_at_xhigh() {
        assert_eq!(effort_dots(ThinkingLevel::Low, true), "●○○○");
        assert_eq!(effort_dots(ThinkingLevel::XHigh, true), "●●●●");
        assert_eq!(effort_dots(ThinkingLevel::Off, true), "○○○○");
    }
}
