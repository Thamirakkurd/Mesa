//! Floating composer: attachments, model and mode chips, and one round button
//! that is mic, send or stop depending on the moment.

use dioxus::prelude::*;
use mesa_proto::{AttachmentSummary, ClientBody, Notice, OrchestratorPipeline};

use crate::bridge;
use crate::model::{AppModel, ComposerMode};
use crate::ui::chat::picture_view::{is_picture, open_picture};
use crate::ui::kit::icons::{Icon, IconName};
use crate::ui::kit::{ActionRow, PopAnchor, Popover, Press};
use crate::ui::shell::nav::{use_back_layer, Nav};
use crate::ui::shell::overlay::Overlay;

const INPUT_ID: &str = "composer-input";
const SCROLLER_ID: &str = "chat-scroller";
/// The engine keeps an unused connection for 15 s.
const LINE_STAYS_OPEN_MS: f64 = 12_000.0;

/// Attachments cannot ride Orchestrator/Table runs (no wire field for them).
const NO_RUN_ATTACHMENTS: &str = "Attachments aren't supported in Orchestrator/Table yet";

/// Resize the composer textarea after a programmatic draft change: once now
/// and once after the next frame, when the new value has reached the DOM.
pub(crate) fn autosize_composer() {
    bridge::autosize_textarea(INPUT_ID);
    spawn(async {
        bridge::next_frame().await;
        bridge::autosize_textarea(INPUT_ID);
    });
}

/// Compact pill text for a model label: `Provider · Model · High` drops the
/// provider (the model name is what distinguishes it), so the pill does not
/// truncate to `Gemini 4 Neon · …` needlessly.
fn compact_model_label(label: &str) -> String {
    let parts: Vec<&str> = label.split(" · ").collect();
    if parts.len() >= 3 {
        parts[1..].join(" · ")
    } else {
        mesa_proto::short_name(label).to_owned()
    }
}

/// `Auto-fix N` / Read-only / pipeline summary for the Orchestrator badge.
fn pipeline_badge_label(pipeline: OrchestratorPipeline) -> &'static str {
    match pipeline {
        OrchestratorPipeline::ExecutorReview => "Executor + Review",
        OrchestratorPipeline::PlannerExecutor => "Planner + Executor",
        OrchestratorPipeline::PlannerExecutorReviewer => "Planner + Executor + Reviewer",
        OrchestratorPipeline::Sectioned => "Parallel worktrees",
    }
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
pub fn Composer(
    mut app: Signal<AppModel>,
    overlay: Signal<Overlay>,
    /// It stands below Draft UI, small, and always asks one model.
    #[props(default)]
    draft: bool,
) -> Element {
    let attach_open = use_signal(|| false);
    let mode = if draft {
        ComposerMode::Single
    } else {
        app.read().composer_mode()
    };
    let placeholder = match mode {
        _ if draft => "Ask for a change",
        ComposerMode::Table => "Ask the table",
        ComposerMode::Orchestrator => "Ask the orchestrator",
        ComposerMode::Single => "Ask Mesa",
    };
    let generating = app.read().is_generating();
    // The draft lives on the app model, not in a component-local signal, so
    // it survives this component unmounting (other tabs) and is never
    // reset by stream-finish or snapshot handling.
    let text = app.read().draft.clone();
    let blank = text.trim().is_empty();
    let slash = slash_token(&text);
    // Android Back dismisses the picker for the current text only; typing
    // anything changes the text and brings completions back.
    let slash_dismissed = use_signal(|| None::<String>);
    let mut told_typing = use_signal(|| 0.0);
    let matches = if slash_dismissed().as_deref() == Some(text.as_str()) {
        Vec::new()
    } else {
        slash_matches(&app, slash.as_deref())
    };
    let attachments = app.read().attachments.clone();
    let listening = app.read().voice_listening;
    let spoken = match (app.read().voice_partial.as_str(), app.read().voice_closing) {
        ("", false) => "Listening…".to_owned(),
        ("", true) => "Writing…".to_owned(),
        (words, _) => words.to_owned(),
    };
    // A table hears one question at a time. Everything else can be talked to while it works.
    let talks = generating && app.read().running_table_run_id().is_none();
    let idle = blank && attachments.is_empty() && !generating && !listening;
    let class = match (draft, idle) {
        (true, _) => "composer slim",
        (false, true) => "composer idle",
        (false, false) => "composer",
    };
    rsx! {
        div { class: "{class}",
            if !attachments.is_empty() {
                AttachmentStrip { app, overlay, items: attachments }
            }
            if !matches.is_empty() {
                SlashPicker { matches, slash, app, dismissed: slash_dismissed }
            }
            if listening {
                div { class: "voice-ghost",
                    span { class: "voice-ghost-dot" }
                    "{spoken}"
                }
            }
            textarea {
                id: "{INPUT_ID}",
                class: "composer-input",
                placeholder: "{placeholder}",
                rows: "1",
                value: "{text}",
                onfocus: move |_| {
                    let mut open = attach_open;
                    open.set(false);
                    app.read().prepare_model(false);
                },
                oninput: move |event| {
                    app.write().draft = event.value();
                    bridge::autosize_textarea(INPUT_ID);
                    let now = js_sys::Date::now();
                    if now - *told_typing.peek() > LINE_STAYS_OPEN_MS {
                        told_typing.set(now);
                        app.peek().typing();
                    }
                },
            }
            div { class: "composer-row",
                AttachmentMenu { app, open: attach_open }
                if !draft {
                    ModelChips { app, overlay, mode, locked: talks }
                }
                if listening {
                    StopVoice { app }
                } else if talks {
                    TalkActions { app }
                } else {
                    ComposerActions { app, overlay, mode, generating, blank }
                }
            }
        }
    }
}

/// The one model pill. It names the model in Single mode and the run mode
/// otherwise; either way it opens the model picker, which holds the
/// run-mode control.
#[component]
fn ModelChips(
    app: Signal<AppModel>,
    mut overlay: Signal<Overlay>,
    mode: ComposerMode,
    /// A model works. It cannot change in the middle.
    locked: bool,
) -> Element {
    let label = match mode {
        ComposerMode::Single => compact_model_label(&app.read().selection_label()),
        other => other.segment().to_owned(),
    };
    let chip_class = if mode == ComposerMode::Orchestrator {
        "chip model-chip orchestrator"
    } else {
        "chip model-chip"
    };
    let badge = (mode == ComposerMode::Orchestrator).then(|| {
        let settings = app.read().sectioned_settings.clone();
        (
            pipeline_badge_label(settings.pipeline),
            settings.read_only,
            settings.auto_fix.then_some(settings.max_fix_cycles),
        )
    });
    rsx! {
        div { class: "composer-chips",
            button {
                class: "{chip_class}",
                r#type: "button",
                title: "Choose model and run mode",
                disabled: locked,
                onclick: move |_| overlay.set(Overlay::ModelPicker),
                match mode {
                    ComposerMode::Single => rsx! {},
                    ComposerMode::Orchestrator => rsx! { Icon { name: IconName::Layers, size: 14 } },
                    ComposerMode::Table => rsx! { Icon { name: IconName::Table, size: 14 } },
                }
                span { class: "chip-label", "{label}" }
                Icon { name: IconName::ChevronDown, size: 12 }
            }
            if let Some((pipeline, read_only, auto_fix)) = badge {
                span { class: "composer-mode-badge", title: "Orchestrator pipeline",
                    span { "{pipeline}" }
                    if read_only {
                        span { title: "Read-only", "🔒 Read-only" }
                    }
                    if let Some(cycles) = auto_fix {
                        span { "Auto-fix {cycles}" }
                    }
                }
            }
        }
    }
}

/// While Mesa listens there is one button: it ends that, and the words go into the text box.
#[component]
fn StopVoice(app: Signal<AppModel>) -> Element {
    rsx! {
        button {
            class: "round-btn listening",
            r#type: "button",
            title: "Stop and write it down",
            disabled: app.read().voice_closing,
            onclick: move |_| toggle_voice(app),
            Icon { name: IconName::Stop, size: 24 }
        }
    }
}

/// Key in `localStorage` for whether tapping Send while a model works queues by default.
pub(crate) const QUEUE_DEFAULT_KEY: &str = "mesa.queue_default";

/// True when the user chose to queue messages by default while a model is working.
pub(crate) fn queue_by_default() -> bool {
    bridge::pref(QUEUE_DEFAULT_KEY).as_deref() == Some("queue")
}

/// Primary and secondary composer actions while a model is working.
/// Returns `(primary_now, secondary_label, primary_label)`.
fn talk_action_modes(queue_default: bool) -> (bool, &'static str, &'static str) {
    if queue_default {
        (false, "Send now", "Queue. Hold to send now")
    } else {
        (true, "Queue", "Send now. Hold to queue")
    }
}

/// While a model works, one can either send immediately or queue for afterwards.
#[component]
fn TalkActions(app: Signal<AppModel>) -> Element {
    let blank = {
        let state = app.read();
        state.draft.trim().is_empty() && state.attachments.is_empty()
    };
    let (primary_now, secondary_label, primary_label) = talk_action_modes(queue_by_default());
    let secondary_title = if primary_now {
        "Queue until this finishes"
    } else {
        "Send now while the model works"
    };
    rsx! {
        button {
            class: "round-btn ghost stop-beside",
            r#type: "button",
            title: "Stop",
            onclick: move |_| cancel_generation(app),
            Icon { name: IconName::Stop, size: 24 }
        }
        if blank {
            button {
                class: "round-btn ghost",
                r#type: "button",
                title: "Add by voice",
                onclick: move |_| toggle_voice(app),
                Icon { name: IconName::Mic, size: 24 }
            }
        } else {
            button {
                class: "chip queue-btn",
                r#type: "button",
                title: "{secondary_title}",
                onclick: move |_| send_while_working(app, !primary_now),
                "{secondary_label}"
            }
        }
        Press {
            class: if blank { "round-btn blank".to_owned() } else { "round-btn".to_owned() },
            label: primary_label.to_owned(),
            on_tap: move |_| send_while_working(app, primary_now),
            on_long: move |_| send_while_working(app, !primary_now),
            Icon {
                name: if primary_now { IconName::ArrowUp } else { IconName::Alarm },
                size: 24,
            }
        }
    }
}

/// The microphone, and the round send or stop button.
#[component]
fn ComposerActions(
    app: Signal<AppModel>,
    overlay: Signal<Overlay>,
    mode: ComposerMode,
    generating: bool,
    blank: bool,
) -> Element {
    // Attachment-only turns send the chips alone ("look at this"): blank
    // text with staged attachments is a Send, not a voice-input trigger.
    let has_attachments = !app.read().attachments.is_empty();
    let sendable = !blank || has_attachments;
    let (class, title, icon) = if generating {
        ("round-btn stop", "Stop", IconName::Stop)
    } else if !sendable {
        ("round-btn ghost", "Voice input", IconName::Mic)
    } else {
        ("round-btn", "Send", IconName::ArrowUp)
    };
    // What was said is added to the text, so there may be more to say. While an answer runs,
    // the round button stops it, and the microphone keeps a place of its own.
    let own_mic = generating || sendable;
    rsx! {
        if own_mic {
            button {
                class: "round-btn ghost",
                r#type: "button",
                title: if sendable { "Add by voice" } else { "Voice input" },
                onclick: move |_| toggle_voice(app),
                Icon { name: IconName::Mic, size: 24 }
            }
        }
        button {
            class: "{class}",
            r#type: "button",
            title: "{title}",
            onclick: move |_| {
                if app.read().is_generating() {
                    cancel_generation(app);
                } else if app.read().draft.trim().is_empty() && app.read().attachments.is_empty() {
                    toggle_voice(app);
                } else {
                    submit_message(app, overlay, mode);
                }
            },
            Icon { name: icon, size: 24 }
        }
    }
}

/// Skill completions for a trailing `/<prefix>` token.
#[component]
fn SlashPicker(
    matches: Vec<mesa_proto::SkillSummary>,
    slash: Option<String>,
    mut app: Signal<AppModel>,
    mut dismissed: Signal<Option<String>>,
) -> Element {
    let close = use_callback(move |()| {
        let current = app.peek().draft.clone();
        dismissed.set(Some(current));
    });
    use_back_layer(true, close);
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
                            autosize_composer();
                        }
                    },
                    span { class: "slash-name", "/{skill.slug}" }
                    span { class: "slash-desc", "{skill.name}" }
                }
            }
        }
    }
}

/// Staged attachments as big tiles: pictures fill their tile, videos keep a
/// length badge, other files show their type. The ✕ removes one.
#[component]
fn AttachmentStrip(
    app: Signal<AppModel>,
    overlay: Signal<Overlay>,
    items: Vec<AttachmentSummary>,
) -> Element {
    let nav = use_context::<Nav>();
    rsx! {
        div { class: "attachment-strip",
            for item in items {
                div { key: "{item.id}", class: "att-tile {item.kind}",
                    if item.kind == "page" {
                        div { class: "att-page",
                            Icon { name: IconName::Link, size: 22 }
                            span { class: "att-page-words",
                                span { class: "att-name", "{item.name}" }
                                span { class: "att-detail", "{item.detail}" }
                            }
                        }
                    } else if item.thumbnail.is_empty() {
                        div { class: "att-file",
                            Icon { name: IconName::File, size: 22 }
                            span { class: "att-ext", "{file_type(&item.name)}" }
                            span { class: "att-name", "{item.name}" }
                        }
                    } else {
                        img {
                            class: "att-img",
                            alt: "{item.name}",
                            src: "data:image/jpeg;base64,{item.thumbnail}",
                            onclick: {
                                let file = item.clone();
                                move |_| {
                                    if is_picture(&file) {
                                        open_picture(app, nav, overlay, file.clone());
                                    }
                                }
                            },
                        }
                    }
                    if item.kind == "video" {
                        span { class: "att-badge", "Video" }
                    }
                    button {
                        class: "att-remove",
                        r#type: "button",
                        title: "Remove attachment",
                        onclick: move |_| bridge::send_body(ClientBody::RemoveAttachment {
                            id: item.id.clone(),
                        }),
                        Icon { name: IconName::Close, size: 12 }
                    }
                }
            }
        }
    }
}

/// Upper-case extension for a file tile ("PDF"), or "File".
pub(crate) fn file_type(name: &str) -> String {
    name.rsplit_once('.')
        .map(|(_, ext)| ext)
        .filter(|ext| !ext.is_empty() && ext.len() <= 5)
        .map_or_else(|| "File".to_owned(), str::to_uppercase)
}

/// `m:ss` for a video length badge.
fn clock(duration_ms: u64) -> String {
    let secs = duration_ms / 1000;
    format!("{}:{:02}", secs / 60, secs % 60)
}

/// Long-press pop-up: one row of the newest photos and videos, then All.
#[component]
fn RecentMediaRow(mut app: Signal<AppModel>, items: Vec<mesa_proto::RecentMediaItem>) -> Element {
    let loading = items.is_empty();
    let close = use_callback(move |()| app.write().recent_media = None);
    use_back_layer(true, close);
    rsx! {
        Popover {
            anchor: PopAnchor::AboveDock,
            title: "Recent photos".to_owned(),
            on_close: move |_| app.write().recent_media = None,
            div { class: "media-row",
                if loading {
                    for index in 0..4 {
                        div { key: "{index}", class: "media-cell loading" }
                    }
                }
                for item in items.into_iter().take(12) {
                    button {
                        key: "{item.uri}",
                        class: "media-cell",
                        r#type: "button",
                        onclick: {
                            let uri = item.uri.clone();
                            move |_| {
                                app.write().recent_media = None;
                                bridge::send_body(ClientBody::AttachRecentMedia { uri: uri.clone() });
                            }
                        },
                        if !item.thumbnail.is_empty() {
                            img { src: "data:image/jpeg;base64,{item.thumbnail}", alt: "" }
                        }
                        if item.video {
                            span { class: "att-badge", "{clock(item.duration_ms)}" }
                        }
                    }
                }
                button {
                    class: "media-all",
                    r#type: "button",
                    onclick: move |_| {
                        app.write().recent_media = None;
                        bridge::send_body(ClientBody::PickMedia);
                    },
                    "All"
                    Icon { name: IconName::ChevronRight, size: 14 }
                }
            }
        }
    }
}

/// Photo, document and live-screenshot entry points (popover above the
/// composer). Closes on pick, on an outside tap and when the textarea
/// regains focus.
#[component]
fn AttachmentMenu(mut app: Signal<AppModel>, mut open: Signal<bool>) -> Element {
    let recent = app.read().recent_media.clone();
    let close = use_callback(move |()| open.set(false));
    use_back_layer(open(), close);
    rsx! {
        Press {
            class: "round-btn ghost attach-btn".to_owned(),
            label: "Add attachment".to_owned(),
            on_tap: move |_| open.set(!open()),
            on_long: move |_| {
                open.set(false);
                app.write().recent_media = Some(Vec::new());
                bridge::send_body(ClientBody::ListRecentMedia);
            },
            Icon { name: IconName::Plus, size: 24 }
        }
        if let Some(items) = recent {
            RecentMediaRow { app, items }
        }
        if open() {
            Popover {
                anchor: PopAnchor::AboveDock,
                title: "Add to chat".to_owned(),
                on_close: move |_| open.set(false),
                ActionRow {
                    label: "Photos".to_owned(),
                    danger: false,
                    on_tap: move |_| {
                        open.set(false);
                        bridge::send_body(ClientBody::PickMedia);
                    },
                }
                ActionRow {
                    label: "Files".to_owned(),
                    danger: false,
                    on_tap: move |_| {
                        open.set(false);
                        bridge::send_body(ClientBody::PickFile);
                    },
                }
                ActionRow {
                    label: "Live screenshot".to_owned(),
                    danger: false,
                    on_tap: move |_| {
                        open.set(false);
                        bridge::send_body(ClientBody::CaptureScreenAttachment);
                    },
                }
            }
        }
    }
}

/// Listen, or stop and write down what was said. The words stay on the screen until the engine
/// sends the last ones, and the model puts those into the text box.
fn toggle_voice(mut app: Signal<AppModel>) {
    let mut state = app.write();
    if state.voice_listening {
        if !std::mem::replace(&mut state.voice_closing, true) {
            bridge::send_body(ClientBody::StopVoice);
        }
    } else {
        state.voice_listening = true;
        state.voice_partial.clear();
        bridge::send_body(ClientBody::StartVoice { lang: None });
    }
}

fn cancel_generation(app: Signal<AppModel>) {
    // Stop cancels whichever live work the active session has: a plain
    // streaming turn, an Orchestrator run or a Table Mode run.
    let (session_id, sectioned, table) = {
        let model = app.read();
        (
            model.active_session_id.clone().unwrap_or_default(),
            model.running_sectioned_run_id(),
            model.running_table_run_id(),
        )
    };
    if let Some(run_id) = sectioned {
        bridge::send_body(ClientBody::CancelSectionedRun { run_id });
    }
    if let Some(run_id) = table {
        bridge::send_body(ClientBody::CancelTableRun { run_id });
    }
    bridge::send_body(ClientBody::CancelGeneration { session_id });
}

fn submit_message(mut app: Signal<AppModel>, mut overlay: Signal<Overlay>, mode: ComposerMode) {
    // Send follows the pill mode: Orchestrator and Table runs consume the
    // draft as their prompt; Single Agent sends a plain chat turn below.
    // Orchestrator Mode always starts an Orchestrator run — never a plain
    // chat turn on the top picker. The daemon resolves every role
    // (Planner/Executor/Reviewer/Fixer) from the persisted role routing
    // and dispatches each on its own provider (`resolve_role` +
    // `spawn_section`), so no CLI harness needs to be selected: an API
    // selection (e.g. Muse Ember) runs the API tool loop, a harness
    // selection spawns the harness. Role-routed models therefore win
    // over the top picker here.
    if mode != ComposerMode::Single && !app.read().attachments.is_empty() {
        // Keep the chips staged: dropping them silently would lose them.
        app.write().notice = Some(Notice {
            scope: "composer".to_owned(),
            ok: false,
            text: NO_RUN_ATTACHMENTS.to_owned(),
        });
        return;
    }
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
    autosize_composer();
    bridge::scroll_chat_to_bottom(SCROLLER_ID);
}

/// Send `words` to the open chat as they are. What is being written stays where it is.
/// `false`: there is no model yet, and the picker is open now.
pub(crate) fn send_words(app: Signal<AppModel>, mut overlay: Signal<Overlay>, words: &str) -> bool {
    let Some(fields) = turn_fields(&app, words, Some(&mut overlay)) else {
        return false;
    };
    if app.read().is_generating() {
        say_now(app, words);
        return true;
    }
    bridge::send_body(ClientBody::SendTurn {
        session_id: fields.session_id,
        text: fields.text,
        provider_id: fields.provider_id,
        model_id: fields.model_id,
        thinking_level: fields.thinking,
        attachment_ids: Vec::new(),
    });
    bridge::scroll_chat_to_bottom(SCROLLER_ID);
    true
}

/// Send the draft as an Orchestrator Mode run. Provider/model ride along
/// as the run defaults; the daemon resolves each role from the role
/// routing and dispatches API or harness per ref. This is an explicit
/// send of the current draft, so it clears it like the other submit paths.
fn start_orchestrator_run(mut app: Signal<AppModel>) {
    let draft_text = app.read().draft.clone();
    if draft_text.trim().is_empty() {
        write_first_notice(app);
        return;
    }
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
        write_first_notice(app);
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
    autosize_composer();
}

/// Say why an empty Orchestrator/Table send did nothing.
fn write_first_notice(mut app: Signal<AppModel>) {
    app.write().notice = Some(Notice {
        scope: "composer".to_owned(),
        ok: false,
        text: "Write a message first".to_owned(),
    });
}

/// Send the draft as a Table Mode run with the seats/Chair/toggles configured
/// in the Table sheet. An incomplete configuration opens that sheet (with the
/// exact validation message) instead of dropping the draft.
fn start_table_run(mut app: Signal<AppModel>, mut overlay: Signal<Overlay>) {
    let draft_text = app.read().draft.clone();
    if draft_text.trim().is_empty() {
        write_first_notice(app);
        return;
    }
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
        overlay.set(Overlay::ModelPicker);
        return;
    }
    bridge::send_body(ClientBody::StartTableTurn { session_id, start });
    app.write().clear_draft();
    autosize_composer();
}

/// Say what is written to the model that works, or keep it for afterwards.
fn send_while_working(mut app: Signal<AppModel>, now: bool) {
    let draft_text = app.read().draft.clone();
    let Some(fields) = turn_fields(&app, &draft_text, None) else {
        return;
    };
    let submitted = fields.attachment_ids.clone();
    bridge::send_body(fields.while_working(now));
    let mut state = app.write();
    state.clear_submitted_attachments(&submitted);
    state.clear_draft();
    drop(state);
    autosize_composer();
    bridge::scroll_chat_to_bottom(SCROLLER_ID);
}

/// Say `words` to the model that works. What is being written stays where it is.
fn say_now(app: Signal<AppModel>, words: &str) {
    if let Some(mut fields) = turn_fields(&app, words, None) {
        fields.attachment_ids.clear();
        bridge::send_body(fields.while_working(true));
    }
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

impl TurnFields {
    /// For the model that works: as soon as it can read, or after it has finished.
    fn while_working(self, now: bool) -> ClientBody {
        let Self {
            session_id,
            text,
            provider_id,
            model_id,
            thinking: thinking_level,
            attachment_ids,
        } = self;
        if now {
            ClientBody::SteerGeneration {
                session_id,
                text,
                queue_id: None,
                provider_id,
                model_id,
                thinking_level,
                attachment_ids,
            }
        } else {
            ClientBody::QueueUserMessage {
                session_id,
                text,
                provider_id,
                model_id,
                thinking_level,
                attachment_ids,
            }
        }
    }
}

fn turn_fields(
    app: &Signal<AppModel>,
    draft_text: &str,
    mut overlay: Option<&mut Signal<Overlay>>,
) -> Option<TurnFields> {
    let text = draft_text.trim().to_owned();
    let state = app.read();
    // Attachment-only turns are valid sends: the staged chips themselves
    // are the message ("look at this screenshot"). Rejecting empty text
    // unconditionally stranded users whose only content was a file.
    if text.is_empty() && state.attachments.is_empty() {
        return None;
    }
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

#[cfg(test)]
mod tests {
    use super::talk_action_modes;

    #[test]
    fn talk_actions_swap_primary_and_secondary_for_queue_default() {
        assert_eq!(
            talk_action_modes(false),
            (true, "Queue", "Send now. Hold to queue")
        );
        assert_eq!(
            talk_action_modes(true),
            (false, "Send now", "Queue. Hold to send now")
        );
    }
}
