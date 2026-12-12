//! Pinned composer: attachments, visible queue, and a send/stop/steer action.

use dioxus::prelude::*;
use mesa_proto::{AttachmentSummary, ClientBody, MessageStatus, Notice, QueuedItemSummary};

use crate::app_model::{AppModel, ComposerMode};
use crate::bridge;
use crate::components::icons::{Icon, IconName};
use crate::components::overlay::Overlay;

const INPUT_ID: &str = "composer-input";
const SCROLLER_ID: &str = "chat-scroller";

/// Latest `▸` tool-activity line of the streaming turn, or empty.
///
/// API tool calls now live in the trace (rendered as pills), so the
/// latest trace entry supplies the same line when thinking has none.
fn streaming_activity(app: &Signal<AppModel>) -> String {
    app.read()
        .messages
        .iter()
        .rev()
        .find(|view| view.msg.status == MessageStatus::Streaming)
        .and_then(|view| {
            let line = view
                .msg
                .thinking
                .lines()
                .rev()
                .find(|line| line.trim_start().starts_with('▸'))
                .map(str::to_owned);
            line.or_else(|| {
                view.msg
                    .tool_trace
                    .last()
                    .map(|call| format!("▸ {} {}", call.name, call.arguments))
            })
        })
        .unwrap_or_default()
}

/// Enabled installed skills matching a trailing `/<prefix>` token (max 8).
fn slash_matches(app: &Signal<AppModel>, token: Option<&str>) -> Vec<mesa_proto::SkillSummary> {
    let Some(token) = token else {
        return Vec::new();
    };
    let lowered = token.to_ascii_lowercase();
    app.read()
        .skills
        .iter()
        .filter(|skill| skill.enabled)
        .filter(|skill| {
            skill.slug.contains(token) || skill.name.to_ascii_lowercase().contains(&lowered)
        })
        .take(8)
        .cloned()
        .collect()
}

#[component]
pub fn Composer(mut app: Signal<AppModel>, overlay: Signal<Overlay>) -> Element {
    let mut attach_open = use_signal(|| false);
    // One mode status chip mirroring the shared run-mode menu (the shell
    // bar above; see `mod_menu::ModMenu`). Read-only: mode selection lives
    // in that one menu, identical on every screen, so the chip, the menu
    // and the Orchestrator/Table sheets always agree.
    let mode = app.read().composer_mode();
    let pill_class = match mode {
        ComposerMode::Orchestrator => "btn ghost orchestrator-on",
        ComposerMode::Table => "btn ghost table-on",
        ComposerMode::Single => "btn ghost",
    };
    let placeholder = match mode {
        ComposerMode::Table => "Message the table…",
        _ => "Message Mesa",
    };
    let generating = app.read().is_generating();
    let activity = streaming_activity(&app);
    // The draft lives on the app model, not in a component-local signal, so
    // it survives this component unmounting (Terminal view) and is never
    // reset by stream-finish or snapshot handling.
    let text = app.read().draft.clone();
    let blank = text.trim().is_empty();
    let slash = slash_token(&text);
    let matches = slash_matches(&app, slash.as_deref());
    let queue = app.read().queue.clone();
    let attachments = app.read().attachments.clone();
    let listening = app.read().voice_listening;
    let voice_partial = app.read().voice_partial.clone();
    // Notices that must be seen in chat view (not only inside a sheet):
    // backend Orchestrator/Table failures and composer send failures. The
    // `"sections"`/`"table"` backends otherwise emit into scopes nobody
    // renders in chat — exactly the silent-send bug from the bug video.
    let composer_notice = app
        .read()
        .notice
        .clone()
        .filter(|note| matches!(note.scope.as_str(), "composer" | "sections" | "table"));
    rsx! {
        div { class: "composer",
            if let Some(notice) = &composer_notice {
                div { class: if notice.ok { "notice ok" } else { "notice err" },
                    "{notice.text}"
                }
            }
            if !queue.is_empty() {
                QueueStrip { items: queue }
            }
            if !attachments.is_empty() {
                AttachmentStrip { items: attachments }
            }
            if !matches.is_empty() {
                SlashPicker { matches, slash, app }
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
                onfocus: move |_| attach_open.set(false),
                oninput: move |event| {
                    app.write().draft = event.value();
                    bridge::autosize_textarea(INPUT_ID);
                },
            }
            div { class: "composer-row",
                AttachmentMenu { open: attach_open }
                button {
                    class: if listening { "voice-mic listening" } else { "voice-mic" },
                    r#type: "button",
                    title: if listening { "Stop voice input" } else { "Voice input" },
                    onclick: move |_| toggle_voice(app),
                    Icon { name: IconName::Mic, size: 18 }
                }
                if !activity.is_empty() {
                    span {
                        class: "thinking-pill active",
                        title: "Tool activity",
                        span { class: "thinking-activity", "{activity}" }
                    }
                }
                ComposerActions { app, overlay, generating, blank, pill_class, mode }
            }
        }
    }
}

/// Right side of the composer row: Queue/Steer while generating, the mode
/// pill while idle, then the flex spacer and the send/stop button.
#[component]
fn ComposerActions(
    app: Signal<AppModel>,
    overlay: Signal<Overlay>,
    generating: bool,
    blank: bool,
    pill_class: &'static str,
    mode: ComposerMode,
) -> Element {
    rsx! {
        if generating {
            button {
                class: "btn ghost",
                r#type: "button",
                title: "Queue for after this turn",
                disabled: blank,
                onclick: move |_| queue_message(app),
                "Queue"
            }
            button {
                class: "btn ghost",
                r#type: "button",
                title: "Send as steering instruction",
                disabled: blank,
                onclick: move |_| steer_message(app),
                "Steer"
            }
        } else {
            span {
                class: pill_class,
                title: "Run mode — change it in the menu at the top of the screen",
                aria_label: "Run mode: {mode.label()}",
                "{mode.label()}"
            }
        }
        div { style: "flex: 1 1 auto" }
        button {
            class: if generating { "send-btn stop" } else { "send-btn" },
            r#type: "button",
            title: if generating { "Stop" } else { "Send" },
            disabled: !generating && blank,
            onclick: move |_| {
                if app.read().is_generating() {
                    cancel_generation(app);
                } else {
                    submit_message(app, overlay);
                }
            },
            if generating {
                Icon { name: IconName::Stop, size: 18 }
            } else {
                Icon { name: IconName::ArrowUp, size: 18 }
            }
        }
    }
}

/// Skill completions for a trailing `/<prefix>` token.
#[component]
fn SlashPicker(
    matches: Vec<mesa_proto::SkillSummary>,
    slash: Option<String>,
    mut app: Signal<AppModel>,
) -> Element {
    rsx! {
        div { class: "slash-picker",
            for skill in matches {
                button {
                    key: "{skill.slug}",
                    class: "slash-item",
                    r#type: "button",
                    onclick: {
                        let click_token = slash.clone();
                        let slug = skill.slug.clone();
                        move |_| {
                            let mut current = app.read().draft.clone();
                            if let Some(token) = click_token.as_ref() {
                                let at = current.rfind('/').unwrap_or(current.len());
                                let mut end = (at + token.len() + 1).min(current.len());
                                while end > at && !current.is_char_boundary(end) {
                                    end -= 1;
                                }
                                current.replace_range(at..end, &format!("/{} ", slug));
                            }
                            app.write().draft = current;
                            bridge::autosize_textarea(INPUT_ID);
                        }
                    },
                    span { class: "slash-name", "/{skill.slug}" }
                    span { class: "slash-desc", "{skill.name}" }
                }
            }
        }
    }
}

/// Staged file chips; tapping one removes it before the next send.
#[component]
fn AttachmentStrip(items: Vec<AttachmentSummary>) -> Element {
    rsx! {
        div { class: "attachment-strip",
            for item in items {
                button {
                    key: "{item.id}",
                    class: "attachment-chip",
                    r#type: "button",
                    title: "Remove attachment",
                    onclick: move |_| bridge::send_body(ClientBody::RemoveAttachment {
                        id: item.id.clone(),
                    }),
                    if !item.thumbnail.is_empty() {
                        img {
                            class: "attachment-thumb",
                            alt: "{item.name}",
                            src: "data:image/jpeg;base64,{item.thumbnail}",
                        }
                    }
                    span { class: "attachment-name", "{item.name}" }
                }
            }
        }
    }
}

/// Visible queue strip: one row per pending turn, with edit, reorder and
/// cancel controls. The editing target lives in two signals owned here so
/// every row shares one inline editor at a time.
#[component]
fn QueueStrip(items: Vec<QueuedItemSummary>) -> Element {
    let editing = use_signal(|| None::<String>);
    let edit_text = use_signal(String::new);
    rsx! {
        div { class: "queue-strip",
            for (index, item) in items.into_iter().enumerate() {
                QueueItem { key: "{item.id}", index, item, editing, edit_text }
            }
        }
    }
}

/// One pending turn. Tapping its text (or the ✎ button) swaps the text for
/// the inline [`QueueEditor`]; reorder/cancel stay reachable either way.
#[component]
fn QueueItem(
    index: usize,
    item: QueuedItemSummary,
    mut editing: Signal<Option<String>>,
    mut edit_text: Signal<String>,
) -> Element {
    let is_editing = editing() == Some(item.id.clone());
    rsx! {
        div { class: "queue-item",
            span { class: "queue-index", "{index + 1}" }
            if is_editing {
                QueueEditor {
                    session_id: item.session_id.clone(),
                    queue_id: item.id.clone(),
                    edit_text,
                    editing,
                }
            } else {
                span {
                    class: "queue-text",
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
                    class: "btn ghost",
                    r#type: "button",
                    title: "Edit queued message",
                    onclick: {
                        let queue_id = item.id.clone();
                        let text = item.text.clone();
                        move |_| {
                            edit_text.set(text.clone());
                            editing.set(Some(queue_id.clone()));
                        }
                    },
                    Icon { name: IconName::Edit, size: 16 }
                }
            }
            button {
                class: "btn ghost",
                r#type: "button",
                title: "Move earlier",
                onclick: {
                    let session_id = item.session_id.clone();
                    let queue_id = item.id.clone();
                    move |_| bridge::send_body(ClientBody::ReorderQueuedMessage {
                        session_id: session_id.clone(),
                        queue_id: queue_id.clone(),
                        up: true,
                    })
                },
                Icon { name: IconName::ArrowUp, size: 16 }
            }
            button {
                class: "btn ghost",
                r#type: "button",
                title: "Move later",
                onclick: {
                    let session_id = item.session_id.clone();
                    let queue_id = item.id.clone();
                    move |_| bridge::send_body(ClientBody::ReorderQueuedMessage {
                        session_id: session_id.clone(),
                        queue_id: queue_id.clone(),
                        up: false,
                    })
                },
                Icon { name: IconName::ArrowDown, size: 16 }
            }
            button {
                class: "btn ghost",
                r#type: "button",
                title: "Cancel",
                onclick: {
                    let session_id = item.session_id.clone();
                    let queue_id = item.id.clone();
                    move |_| bridge::send_body(ClientBody::CancelQueuedMessage {
                        session_id: session_id.clone(),
                        queue_id: queue_id.clone(),
                    })
                },
                Icon { name: IconName::Close, size: 16 }
            }
        }
    }
}

/// Inline editor for one queued turn: Save (or Enter) sends
/// `EditQueuedMessage`, Cancel just closes the editor.
#[component]
fn QueueEditor(
    session_id: String,
    queue_id: String,
    mut edit_text: Signal<String>,
    mut editing: Signal<Option<String>>,
) -> Element {
    let enter_session = session_id.clone();
    let enter_queue = queue_id.clone();
    let save_session = session_id.clone();
    let save_queue = queue_id.clone();
    rsx! {
        input {
            class: "queue-edit-input",
            r#type: "text",
            value: "{edit_text}",
            oninput: move |event| edit_text.set(event.value()),
            onkeydown: move |event| {
                if event.key() == Key::Enter {
                    let text = edit_text().trim().to_owned();
                    if !text.is_empty() {
                        bridge::send_body(ClientBody::EditQueuedMessage {
                            session_id: enter_session.clone(),
                            queue_id: enter_queue.clone(),
                            text,
                        });
                    }
                    editing.set(None);
                }
            },
        }
        button {
            class: "btn ghost",
            r#type: "button",
            title: "Save edited message",
            onclick: move |_| {
                let text = edit_text().trim().to_owned();
                if !text.is_empty() {
                    bridge::send_body(ClientBody::EditQueuedMessage {
                        session_id: save_session.clone(),
                        queue_id: save_queue.clone(),
                        text,
                    });
                }
                editing.set(None);
            },
            "Save"
        }
        button {
            class: "btn ghost",
            r#type: "button",
            title: "Cancel edit",
            onclick: move |_| editing.set(None),
            "Cancel"
        }
    }
}

/// Photo, document and live-screenshot entry points (signal popover).
///
/// Closes on pick, on an outside tap (transparent scrim), and when the
/// composer textarea regains focus.
#[component]
fn AttachmentMenu(mut open: Signal<bool>) -> Element {
    rsx! {
        div { class: "attach-menu",
            button {
                class: "btn ghost",
                r#type: "button",
                title: "Add attachment",
                onclick: move |_| open.set(!open()),
                Icon { name: IconName::Plus, size: 18 }
            }
            if open() {
                div {
                    class: "attach-scrim",
                    onclick: move |_| open.set(false),
                }
                div { class: "attach-menu-items",
                    button {
                        class: "btn ghost",
                        r#type: "button",
                        onclick: move |_| {
                            open.set(false);
                            bridge::send_body(ClientBody::PickMedia);
                        },
                        "Photo / video"
                    }
                    button {
                        class: "btn ghost",
                        r#type: "button",
                        onclick: move |_| {
                            open.set(false);
                            bridge::send_body(ClientBody::PickFile);
                        },
                        "Document"
                    }
                    button {
                        class: "btn ghost",
                        r#type: "button",
                        onclick: move |_| {
                            open.set(false);
                            bridge::send_body(ClientBody::CaptureScreenAttachment);
                        },
                        "Live screenshot"
                    }
                }
            }
        }
    }
}

/// Toggle voice-to-prompt: start sends `StartVoice` (device-default
/// language), stop sends `StopVoice`. Interim/final transcripts arrive as
/// `VoiceTranscript` frames; a final appends to the draft in the model.
fn toggle_voice(mut app: Signal<AppModel>) {
    let listening = app.read().voice_listening;
    if listening {
        let mut state = app.write();
        state.voice_listening = false;
        state.voice_partial.clear();
        drop(state);
        bridge::send_body(ClientBody::StopVoice);
    } else {
        let mut state = app.write();
        state.voice_listening = true;
        state.voice_partial.clear();
        drop(state);
        bridge::send_body(ClientBody::StartVoice { lang: None });
    }
}

fn cancel_generation(app: Signal<AppModel>) {
    let session_id = app.read().active_session_id.clone().unwrap_or_default();
    bridge::send_body(ClientBody::CancelGeneration { session_id });
}

fn submit_message(mut app: Signal<AppModel>, mut overlay: Signal<Overlay>) {
    // Send follows the pill mode: Orchestrator and Table runs consume the
    // draft as their prompt; Single Agent sends a plain chat turn below.
    // The mode is copied out first: matching on the read guard would keep
    // it borrowed while the arms take a write lock and panic.
    let mode = app.read().composer_mode();
    // Orchestrator Mode always starts an Orchestrator run — never a plain
    // chat turn on the top picker. The daemon resolves every role
    // (Planner/Executor/Reviewer/Fixer) from the persisted role routing
    // and dispatches each on its own provider (`resolve_role` +
    // `spawn_section`), so no CLI harness needs to be selected: an API
    // selection (e.g. Muse Ember) runs the API tool loop, a harness
    // selection spawns the harness. Role-routed models therefore win
    // over the top picker here.
    match mode {
        ComposerMode::Table => {
            start_table_run(app, overlay);
            return;
        }
        ComposerMode::Orchestrator => {
            // An unset model is auto-selected inside start_orchestrator_run
            // (first configured model) — never silently drop the send or
            // just reopen a picker with no explanation.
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
    bridge::send_body(ClientBody::SendTurn {
        session_id: fields.session_id,
        text: fields.text,
        provider_id: fields.provider_id,
        model_id: fields.model_id,
        thinking_level: fields.thinking,
        attachment_ids: fields.attachment_ids,
    });
    // Explicit send: the only path that clears the draft, alongside the
    // submitted attachment chips.
    let mut state = app.write();
    state.clear_submitted_attachments(&submitted);
    state.clear_draft();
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
    bridge::send_body(ClientBody::QueueUserMessage {
        session_id: fields.session_id,
        text: fields.text,
        provider_id: fields.provider_id,
        model_id: fields.model_id,
        thinking_level: fields.thinking,
        attachment_ids: fields.attachment_ids,
    });
    let mut state = app.write();
    state.clear_submitted_attachments(&submitted);
    state.clear_draft();
    drop(state);
    bridge::autosize_textarea(INPUT_ID);
}

/// Send the draft as an Orchestrator Mode run. Provider/model ride along
/// as the run defaults; the daemon resolves each role from the role
/// routing and dispatches API or harness per ref. This is an explicit
/// send of the current draft, so it clears it like the other submit paths.
fn start_orchestrator_run(mut app: Signal<AppModel>) {
    let draft_text = app.read().draft.clone();
    // Never drop a send silently: when no model is selected, pick the first
    // usable model automatically (skipping the "Default" placeholder at
    // index 0), and say so in place. Role pickers encode
    // `<provider_id>::<model_id>`; decode it back into the selection pair.
    if app.read().selection.model_id.is_empty() {
        let fallback =
            app.read()
                .role_model_options()
                .into_iter()
                .nth(1)
                .and_then(|(value, _label)| {
                    value
                        .split_once("::")
                        .map(|(p, m)| (p.to_owned(), m.to_owned()))
                });
        match fallback {
            Some((provider_id, model_id)) => {
                let mut state = app.write();
                state.selection.provider_id = provider_id;
                state.selection.model_id = model_id;
                state.notice = Some(Notice {
                    scope: "composer".to_owned(),
                    ok: true,
                    text: "No model was selected — using your first configured model".to_owned(),
                });
            }
            None => {
                app.write().notice = Some(Notice {
                    scope: "composer".to_owned(),
                    ok: false,
                    text:
                        "Select a model in Orchestrator mode — open Providers & Models to add one"
                            .to_owned(),
                });
                return;
            }
        }
    }
    let Some(fields) = turn_fields(&app, &draft_text, None) else {
        app.write().notice = Some(Notice {
            scope: "composer".to_owned(),
            ok: false,
            text: "Write a message first".to_owned(),
        });
        return;
    };
    bridge::send_body(ClientBody::StartSectionedTurn {
        session_id: fields.session_id,
        prompt: fields.text,
        provider_id: fields.provider_id,
        model_id: fields.model_id,
        // Plan up to six parallel worktrees; how many run at once is the
        // persisted concurrency wave size, not the plan size.
        section_count: 6,
    });
    app.write().clear_draft();
}

/// Send the draft as a Table Mode run with the seats/Chair/toggles configured
/// in the Table sheet. An incomplete configuration opens that sheet (with the
/// exact validation message) instead of dropping the draft.
fn start_table_run(mut app: Signal<AppModel>, mut overlay: Signal<Overlay>) {
    let draft_text = app.read().draft.clone();
    let (session_id, start) = {
        let state = app.read();
        (
            state.active_session_id.clone().unwrap_or_default(),
            state.table_start(draft_text.trim().to_owned()),
        )
    };
    // A fresh "New chat" has no session yet: the daemon creates and
    // selects one on first send (like Single mode) and broadcasts a
    // snapshot, so only validate the Table payload here.
    let rejection = start.validate().err().map(str::to_owned);
    if let Some(message) = rejection {
        app.write().notice = Some(Notice {
            scope: "table".to_owned(),
            ok: false,
            text: message,
        });
        overlay.set(Overlay::Table);
        return;
    }
    bridge::send_body(ClientBody::StartTableTurn { session_id, start });
    app.write().clear_draft();
    overlay.set(Overlay::Table);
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
        queue_id: None,
        provider_id: fields.provider_id,
        model_id: fields.model_id,
        thinking_level: fields.thinking,
        attachment_ids: fields.attachment_ids,
    });
    let mut state = app.write();
    state.clear_submitted_attachments(&submitted);
    state.clear_draft();
    drop(state);
    bridge::autosize_textarea(INPUT_ID);
}

/// Common draft/model/attachment fields, or `None` when the model is unset.
struct TurnFields {
    session_id: String,
    text: String,
    provider_id: String,
    model_id: String,
    thinking: mesa_proto::ThinkingLevel,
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
    if state.selection.model_id.is_empty() {
        if let Some(overlay) = overlay.as_mut() {
            overlay.set(Overlay::ModelPicker);
        }
        return None;
    }
    Some(TurnFields {
        session_id: state.active_session_id.clone().unwrap_or_default(),
        text,
        provider_id: state.selection.provider_id.clone(),
        model_id: state.selection.model_id.clone(),
        thinking: state.thinking,
        attachment_ids: state.attachments.iter().map(|row| row.id.clone()).collect(),
    })
}

/// The active `/<prefix>` token at the end of the draft, when the slash is at
/// the start of the input or follows whitespace. An empty prefix opens the full
/// installed-skills list.
fn slash_token(text: &str) -> Option<String> {
    let at = text.rfind('/')?;
    let before = text[..at].chars().next_back();
    if before.is_some_and(|ch| !ch.is_whitespace()) {
        return None;
    }
    let tail = &text[at + 1..];
    if tail.chars().any(char::is_whitespace) {
        return None;
    }
    Some(tail.to_owned())
}
