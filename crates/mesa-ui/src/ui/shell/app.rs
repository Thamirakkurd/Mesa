use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use dioxus::prelude::*;
use gloo_timers::future::TimeoutFuture;
use js_sys::{Date, Reflect};
use mesa_proto::{
    AppPatch, ClientBody, DaemonBody, DaemonFrame, FramePacingPhase, MessageStatus, ProcHealth,
    StreamDelta, TestStage,
};
use wasm_bindgen::{prelude::Closure, JsCast, JsValue};

use crate::bridge::{self, Inbox};
use crate::chat::ChatModel;
use crate::model::{table_status_settled, ActiveStreamState, AppModel, LargePicture};
use crate::state::Telemetry as TelemetryState;
use crate::ui::chat::chat_pane::ChatPane;
use crate::ui::chat::composer::{autosize_composer, Composer};
use crate::ui::chat::live_view::{install_live_handler, LiveView};
use crate::ui::chat::made::install_made_handler;
use crate::ui::chat::picture_view::PictureView;
use crate::ui::chat::select_text::SelectTextHost;
use crate::ui::chat::steps_sheet::StepsSheet;
use crate::ui::draft::{install_draft_handler, on_draft, DraftUi};
use crate::ui::files::files_view::{parent_rel, FilesView};
use crate::ui::kit::NoticeToast;
use crate::ui::menu::diagnostics::DiagnosticsSheet;
use crate::ui::menu::menu_home::MenuTab;
use crate::ui::sheets::assistant_sheet::AssistantSheet;
use crate::ui::sheets::backup_sheet::BackupSheet;
use crate::ui::sheets::ci_sheet::CiSheet;
use crate::ui::sheets::devtools_sheet::DevToolsSheet;
use crate::ui::sheets::diff_sheet::DiffSheet;
use crate::ui::sheets::git_sheet::GitSheet;
use crate::ui::sheets::mcp_sheet::McpServersSheet;
use crate::ui::sheets::model_picker::ModelPicker;
use crate::ui::sheets::new_project_sheet::NewProjectSheet;
use crate::ui::sheets::permission::{PermissionModal, PermissionToast};
use crate::ui::sheets::preview_sheet::PreviewSheet;
use crate::ui::sheets::repo_sheets::{CommitSheet, GetCodeSheet, ReleaseSheet};
use crate::ui::sheets::skills_sheet::SkillsHubSheet;
use crate::ui::shell::header::Header;
use crate::ui::shell::layers::Layers;
use crate::ui::shell::nav::{MenuRoute, Nav, Popup, View};
use crate::ui::shell::overlay::Overlay;
use crate::ui::shell::tab_bar::TabBar;
use crate::ui::terminal::keybar::KeyBar;
use crate::ui::terminal::terminal_view::TerminalView;

/// While this lasts, the page that was left is still there and the new one arrives, row by
/// row. Longer than the longest of these movements in `80-motion.css`.
const LEAVE_MS: u32 = 900;

/// Signal bundle carried through the coalescing loop into `apply_frame`.
#[derive(Clone, Copy)]
struct Stores {
    chat: Signal<ChatModel>,
    stats: Signal<TelemetryState>,
    health: Signal<Option<ProcHealth>>,
    app: Signal<AppModel>,
    stream: Signal<ActiveStreamState>,
    overlay: Signal<Overlay>,
    nav: Nav,
}

#[component]
pub fn App() -> Element {
    let inbox = use_hook(|| {
        let inbox: Inbox = Rc::new(RefCell::new(VecDeque::new()));
        bridge::install_inbox(inbox.clone());
        bridge::install_terminal_callbacks();
        inbox
    });
    let chat = use_signal(ChatModel::default);
    let stats = use_signal(TelemetryState::default);
    let health = use_signal(|| None::<ProcHealth>);
    let app = use_signal(AppModel::from_prefs);
    let stream = use_signal(ActiveStreamState::default);
    let overlay = use_signal(|| Overlay::None);
    let files_search = use_signal(|| false);
    let view = use_signal(|| View::from_pref(bridge::load_view_pref()));
    let route = use_signal(|| vec![MenuRoute::Home]);
    let popup = use_signal(|| Popup::None);
    let action = use_signal(|| None);
    let steps = use_signal(|| None);
    let live = use_signal(|| None);
    let picture = use_signal(|| None);
    let draft = use_signal(|| false);
    let history = use_signal(Vec::new);
    let from = use_signal(|| View::Chat);
    let layers = use_signal(Vec::new);
    let nav = use_context_provider(|| Nav {
        view,
        route,
        popup,
        action,
        steps,
        live,
        picture,
        draft,
        history,
        from,
        layers,
    });
    install_back_handler(app, overlay, nav);
    install_swipe_handler(app, nav);
    install_assistant_opener(overlay);
    install_live_handler(app, overlay, nav);
    install_made_handler(app, overlay, nav);
    install_draft_handler(app);

    // One commit per animation frame (250 ms fallback when hidden).
    use_future(move || {
        let stores = Stores {
            chat,
            stats,
            health,
            app,
            stream,
            overlay,
            nav,
        };
        run_coalescing_loop(inbox.clone(), stores)
    });

    // The very first page arrives like any other.
    let mut first = use_signal(|| true);
    use_hook(move || {
        spawn(async move {
            TimeoutFuture::new(LEAVE_MS).await;
            first.set(false);
        });
    });
    // The tab just left stays on screen while the new one slides over it.
    let mut leaving = use_signal(|| None::<View>);
    let mut leave_gen = use_signal(|| 0u32);
    use_effect(move || {
        let now = view();
        let before = *from.peek();
        if before != now {
            let id = *leave_gen.peek() + 1;
            leave_gen.set(id);
            leaving.set(Some(before));
            spawn(async move {
                TimeoutFuture::new(LEAVE_MS).await;
                if *leave_gen.peek() == id {
                    leaving.set(None);
                }
            });
        }
    });

    let current = view();
    // The tab being entered slides in from the side of the tab it left, and
    // the tab it left slides the other way.
    let entering_right = tab_order(from()) <= tab_order(current);
    let (enter, leave) = if entering_right {
        ("enter-right", "leave-left")
    } else {
        ("enter-left", "leave-right")
    };
    let leaving_view = leaving();
    let pane = |this: View, base: &str| -> String {
        if current == this {
            format!("{base} {enter}")
        } else if leaving_view == Some(this) {
            format!("{base} {leave}")
        } else {
            format!("{base} hidden")
        }
    };
    // The empty chat is the home page: it shows the landscape, every other page covers it.
    let home = current == View::Chat && app.read().is_home();
    let app_class = if home { "app home" } else { "app" };
    let stage_class = if leaving_view.is_some() || first() {
        "stage moving"
    } else {
        "stage"
    };
    // Changes when a chat opens, so that it can grow out of the card that was tapped.
    let open_chat = if current == View::Chat && !home {
        app.read().active_session_id.clone().unwrap_or_default()
    } else {
        String::new()
    };
    let chat_class = pane(View::Chat, "chat-pane");
    let term_class = pane(View::Terminal, "term-pane");
    let files_class = pane(View::Files, "files-pane");
    let menu_class = pane(View::Menu, "menu-pane");
    rsx! {
        div { class: "{app_class}", "data-chat": "{open_chat}",
            Header { app, overlay }
            main { class: "{stage_class}",
                div { class: "{chat_class}",
                    ChatPane { app, stream, overlay }
                }
                div { class: "{term_class}",
                    TerminalView { health, app }
                }
                div { class: "{files_class}",
                    FilesView { app, overlay, files_search }
                }
                div { class: "{menu_class}",
                    MenuTab { app, overlay }
                }
            }
            Dock { app, stream, overlay, current }
            if draft() {
                DraftUi { app, stream, overlay }
            }
            Layers { app, overlay }
            {sheet_for(overlay(), app, stream, overlay, chat, stats, health, nav)}
            SelectTextHost { app }
            PermissionModal { app }
        }
    }
}

/// Bottom container: toasts, then one floating panel with the composer or key bar above
/// the tabs. It rides on the keyboard.
#[component]
fn Dock(
    app: Signal<AppModel>,
    stream: Signal<ActiveStreamState>,
    overlay: Signal<Overlay>,
    current: View,
) -> Element {
    let nav = use_context::<Nav>();
    rsx! {
        div { class: "dock",
            div { class: "toast-slot",
                PermissionToast { app }
                NoticeToast { app, overlay }
            }
            div { class: "dock-bar",
                // Draft UI has the text box while it is open.
                if current == View::Chat && !(nav.draft)() {
                    Composer { app, stream, overlay }
                } else if current == View::Terminal {
                    KeyBar {}
                }
                TabBar { app }
            }
        }
    }
}

/// The sheet for the current overlay.
#[allow(clippy::too_many_arguments)]
fn sheet_for(
    current: Overlay,
    app: Signal<AppModel>,
    stream: Signal<ActiveStreamState>,
    overlay: Signal<Overlay>,
    chat: Signal<ChatModel>,
    stats: Signal<TelemetryState>,
    health: Signal<Option<ProcHealth>>,
    nav: Nav,
) -> Element {
    let view = nav.view;
    match current {
        Overlay::ModelPicker => rsx! { ModelPicker { overlay, app } },
        Overlay::Diagnostics => rsx! {
            DiagnosticsSheet { overlay, view, chat, stats, health, app }
        },
        Overlay::Git => rsx! { GitSheet { app, overlay } },
        Overlay::Commit => rsx! { CommitSheet { app, overlay } },
        Overlay::Release => rsx! { ReleaseSheet { app, overlay } },
        Overlay::GetCode => rsx! { GetCodeSheet { app, overlay } },
        Overlay::McpServers => rsx! { McpServersSheet { app, overlay } },
        Overlay::Skills => rsx! { SkillsHubSheet { app, overlay } },
        Overlay::DevTools => rsx! { DevToolsSheet { app, overlay } },
        Overlay::Backup => rsx! { BackupSheet { app, overlay } },
        Overlay::Diff => rsx! { DiffSheet { app, overlay } },
        Overlay::Ci => rsx! { CiSheet { app, overlay } },
        Overlay::NewProject => rsx! { NewProjectSheet { app, overlay, view } },
        Overlay::Preview => rsx! { PreviewSheet { app, overlay } },
        Overlay::Steps => rsx! { StepsSheet { app, stream, overlay } },
        Overlay::Assistant => rsx! { AssistantSheet { app, overlay } },
        Overlay::Live => rsx! { LiveView { app, overlay } },
        Overlay::Picture => rsx! { PictureView { app, overlay } },
        Overlay::None => rsx! {},
    }
}

/// Android Back: undo the most transient thing first. Order: minimise a
/// permission prompt, close an action sheet, close a popover, close a
/// sheet, pop a Menu sub-page, go up one folder (or close the open file)
/// in Files; otherwise let the host exit the Activity.
fn install_back_handler(app: Signal<AppModel>, overlay: Signal<Overlay>, nav: Nav) {
    // The unsaved Quick Edit draft a first Back warned about; a second Back
    // with the same draft discards it.
    let discard_armed = use_signal(|| None::<String>);
    use_hook(move || {
        let mut back_app = app;
        let mut back_overlay = overlay;
        let mut back_action = nav.action;
        let mut back_popup = nav.popup;
        let callback = Closure::wrap(Box::new(move || -> bool {
            {
                let mut model = back_app.write();
                if !model.permission_queue.is_empty() && !model.permission_minimized {
                    model.permission_minimized = true;
                    return true;
                }
            }
            if back_action.peek().is_some() {
                back_action.set(None);
                return true;
            }
            if *back_popup.peek() != Popup::None {
                back_popup.set(Popup::None);
                return true;
            }
            // Open transient layers (the + popover, pickers, sub-pages) close
            // before any sheet or tab navigation.
            if nav.pop_layer() {
                return true;
            }
            if *back_overlay.peek() != Overlay::None {
                back_overlay.set(Overlay::None);
                return true;
            }
            let current = *nav.view.peek();
            if current == View::Menu && nav.pop_route() {
                return true;
            }
            if current == View::Files && files_back(back_app, discard_armed) {
                return true;
            }
            if nav.back_tab(back_app) {
                return true;
            }
            // An open chat steps back to the new-chat home before exiting.
            if current == View::Chat && back_app.peek().active_session_id.is_some() {
                bridge::send_body(mesa_proto::ClientBody::SelectSession {
                    session_id: String::new(),
                });
                return true;
            }
            false
        }) as Box<dyn FnMut() -> bool>);
        let _ = Reflect::set(
            &js_sys::global(),
            &JsValue::from_str("onMesaBack"),
            callback.as_ref().unchecked_ref(),
        );
        callback.forget();
    });
}

/// Android's quick settings tile opens the assistant sheet through this.
fn install_assistant_opener(mut overlay: Signal<Overlay>) {
    use_hook(move || {
        // A page that was closed with its sheet open could not say so.
        bridge::send_body(ClientBody::AssistantSheetOpen(false));
        let callback = Closure::wrap(Box::new(move || -> bool {
            overlay.set(Overlay::Assistant);
            true
        }) as Box<dyn FnMut() -> bool>);
        let _ = Reflect::set(
            &js_sys::global(),
            &JsValue::from_str("onMesaAssistant"),
            callback.as_ref().unchecked_ref(),
        );
        callback.forget();
    });
}

/// A sideways page swipe from the bridge: `+1` opens the tab to the right,
/// `-1` the one to the left; at either end nothing happens.
fn install_swipe_handler(app: Signal<AppModel>, nav: Nav) {
    use_hook(move || {
        let callback = Closure::wrap(Box::new(move |step: i32| -> bool {
            let order = [View::Chat, View::Files, View::Terminal, View::Menu];
            let current = *nav.view.peek();
            let Some(index) = order.iter().position(|view| *view == current) else {
                return false;
            };
            let next = if step > 0 {
                order.get(index + 1)
            } else {
                index.checked_sub(1).and_then(|at| order.get(at))
            };
            if let Some(view) = next {
                nav.select(app, *view);
                true
            } else {
                false
            }
        }) as Box<dyn FnMut(i32) -> bool>);
        let _ = Reflect::set(
            &js_sys::global(),
            &JsValue::from_str("onMesaSwipe"),
            callback.as_ref().unchecked_ref(),
        );
        callback.forget();
    });
}

/// Left-to-right position of a tab, for the slide direction.
fn tab_order(view: View) -> u8 {
    match view {
        View::Chat => 0,
        View::Files => 1,
        View::Terminal => 2,
        View::Menu => 3,
    }
}

/// Close the open file, else go up one folder; `false` at the project root.
/// Unsaved Quick Edit changes are never dropped silently: the first Back
/// warns, a second Back with the same draft discards.
fn files_back(mut app: Signal<AppModel>, mut armed: Signal<Option<String>>) -> bool {
    let unsaved = {
        let model = app.peek();
        model
            .files_file
            .as_ref()
            .filter(|file| model.files_editing && model.files_draft != file.content)
            .map(|_| model.files_draft.clone())
    };
    if let Some(draft) = unsaved {
        if armed.peek().as_deref() != Some(draft.as_str()) {
            armed.set(Some(draft));
            app.write().notice = Some(mesa_proto::Notice {
                scope: "files".to_owned(),
                ok: true,
                text: "Unsaved edits — press Back again to discard".to_owned(),
            });
            return true;
        }
    }
    armed.set(None);
    if app.peek().files_file.is_some() {
        app.write().close_file();
        return true;
    }
    let rel = app.peek().files_rel.clone();
    match parent_rel(&rel) {
        Some(parent) => {
            app.peek().list_dir(&parent);
            true
        }
        None => false,
    }
}

/// Drain loop: one reactive commit per animation frame, however many
/// daemon frames arrived since the last vsync.
async fn run_coalescing_loop(inbox: Inbox, mut stores: Stores) {
    let mut last_stats_ms = 0.0f64;
    loop {
        bridge::next_frame().await;
        let batch: Vec<DaemonFrame> = inbox.borrow_mut().drain(..).collect();
        if !batch.is_empty() {
            bridge::commit_begin();
            for frame in batch {
                apply_frame(frame, &mut stores);
            }
            bridge::commit_end();
        }
        // The bridge-metrics sample only feeds the Diagnostics sheet;
        // refresh it at most every 250 ms while that sheet is open, and
        // not at all while it is closed. `peek()` keeps this loop
        // unsubscribed from both signals.
        if *stores.overlay.peek() == Overlay::Diagnostics {
            let now = Date::now();
            if now - last_stats_ms >= 250.0 {
                last_stats_ms = now;
                let latency = stores.chat.peek().latency_ms();
                let mut stats = stores.stats.write();
                stats.refresh_js(bridge::web_metrics(), latency);
            }
        }
    }
}

/// Deltas write only the stream signal. Seed a fresh entry once from the
/// static streaming row (reattach mid-turn); `peek()` keeps this loop
/// unsubscribed from both signals.
fn apply_stream_delta(delta: StreamDelta, stores: &mut Stores) {
    let seed = if stores.stream.peek().contains(&delta.message_id) {
        None
    } else {
        stores
            .app
            .peek()
            .messages
            .iter()
            .find(|view| {
                view.msg.id == delta.message_id
                    && view.msg.session_id == delta.session_id
                    && view.msg.status == MessageStatus::Streaming
            })
            .cloned()
    };
    let id = delta.message_id.clone();
    let mut stream = stores.stream.write();
    stream.apply_delta(delta, seed.as_ref());
    if stream.is_first_word(&id) {
        let app = stores.app.peek();
        let row = app.messages.iter().find(|view| view.msg.id == id);
        // The row was made when the message was sent, on this phone's clock.
        if let Some(asked_ms) = row.map(|view| view.msg.created_at_ms as f64) {
            let waited = (js_sys::Date::now() - asked_ms).max(0.0);
            stream.first_words.insert(id, waited as u32);
        }
    }
}

fn apply_frame(frame: DaemonFrame, stores: &mut Stores) {
    match frame.body {
        DaemonBody::StateSnapshot(snapshot) => stores.chat.write().apply_snapshot(snapshot),
        DaemonBody::ChatDeltaBatch(batch) => stores.chat.write().apply_batch(batch),
        DaemonBody::StatsTick(tick) => stores.stats.write().apply_stats(tick),
        // Lane 1 is written straight into xterm.js by the JS bridge.
        DaemonBody::PtyChunk(_) => {}
        DaemonBody::ProcHealth(h) => stores.health.set(Some(h)),
        // Handled synchronously in `bridge::install_inbox`.
        DaemonBody::ShellSpawned(_) => {}
        DaemonBody::AppSnapshot(snap) => {
            stores.health.set(Some(snap.health.clone()));
            stores.app.write().apply_snapshot(snap);
            // Replay reseeds any live tail from the snapshot rows on its
            // next delta; drop pre-reattach stream entries.
            stores.stream.write().clear();
        }
        DaemonBody::AppPatch(patch) => {
            let replaces_messages = matches!(patch, AppPatch::ActiveSession { .. });
            stores.app.write().apply_patch(patch);
            if replaces_messages {
                stores.stream.write().clear();
            }
        }
        DaemonBody::MessageCreated(msg) => stores.app.write().apply_created(msg),
        DaemonBody::StreamDelta(delta) => apply_stream_delta(delta, stores),
        DaemonBody::StreamFinished(finished) => {
            let entry = stores.stream.write().take(&finished.message_id);
            stores.app.write().apply_finished(finished, entry.as_ref());
        }
        DaemonBody::MessagePage(page) => stores.app.write().apply_page(page),
        DaemonBody::Notice(notice) => stores.app.write().notice = Some(notice),
        DaemonBody::RootfsProgress(progress) => stores.app.write().rootfs = progress,
        DaemonBody::GitResult(result) => stores.app.write().git = Some(result),
        DaemonBody::GitHubRepos {
            username,
            repos,
            error,
        } => stores
            .app
            .write()
            .apply_github_repos(username, repos, error),
        DaemonBody::GitHubDeviceFlow(flow) => stores.app.write().apply_github_device_flow(flow),
        DaemonBody::UpdateStatus(status) => stores.app.write().update = status,
        DaemonBody::HarnessLog(log) => stores.app.write().push_harness_log(log),
        DaemonBody::PilotStatus(status) => stores.app.write().apply_pilot_status(status),
        DaemonBody::PilotSelfTest(report) => stores.app.write().apply_pilot_selftest(report),
        DaemonBody::DeviceSelfTestStep(step) => {
            stores.app.write().apply_device_selftest_step(step);
        }
        DaemonBody::DeviceSelfTestReport(report) => {
            stores.app.write().apply_device_selftest_report(report);
        }
        DaemonBody::McpTestResult(result) => stores.app.write().apply_mcp_test(result),
        DaemonBody::SkillDetail(detail) => stores.app.write().apply_skill_detail(detail),
        DaemonBody::DevToolsUpdated(tools) => stores.app.write().apply_dev_tools(tools),
        DaemonBody::BackupList(files) => stores.app.write().apply_backup_list(files),
        DaemonBody::BackupExported(file) => stores.app.write().apply_backup_file(file),
        DaemonBody::BackupRestored(report) => stores.app.write().apply_restore_report(report),
        DaemonBody::TurnCheckpointUpdated(checkpoint) => {
            stores.app.write().apply_checkpoint(checkpoint);
        }
        DaemonBody::TurnDiff(diff) => stores.app.write().apply_turn_diff(diff),
        DaemonBody::QueueUpdated { session_id, items } => {
            stores.app.write().apply_queue(&session_id, items);
        }
        DaemonBody::AttachmentsUpdated { items } => {
            stores.app.write().apply_attachments(items);
        }
        DaemonBody::SentFiles { messages } => stores.app.write().apply_sent_files(messages),
        DaemonBody::Made(piece) => bridge::made_piece(&piece),
        DaemonBody::Picture { id, mime, data } => {
            stores.app.write().picture = Some(LargePicture { id, mime, data });
        }
        DaemonBody::RecentMedia { items, denied } => {
            stores.app.write().apply_recent_media(items, denied);
        }
        DaemonBody::CiStatus(status) => stores.app.write().apply_ci(status),
        DaemonBody::SectionedRunUpdated(run) => {
            stores.app.write().apply_sectioned_run(run);
        }
        DaemonBody::SectionUpdated { run_id, section } => {
            stores.app.write().apply_section_update(&run_id, section);
        }
        DaemonBody::TableRunUpdated(run) => {
            let settled = table_status_settled(run.status);
            let run_id = run.id.clone();
            stores.app.write().apply_table_run(run);
            if settled {
                stores.stream.write().drop_table_run(&run_id);
            }
        }
        // Per-token seat text writes only the stream signal.
        DaemonBody::TableSeatDelta(delta) => stores.stream.write().apply_table_delta(&delta),
        DaemonBody::TableSynthesis(synthesis) => {
            stores.app.write().apply_table_synthesis(synthesis);
        }
        // Assistant frames update the sheet and dock state; without these arms
        // a failed Start would never reach the error banner.
        DaemonBody::AssistantStatus(status) => stores.app.write().assistant.apply_status(status),
        DaemonBody::AssistantControls {
            voice_on,
            input_enabled,
            confirm_id,
        } => stores.app.write().assistant.apply_controls(
            voice_on,
            input_enabled,
            confirm_id.as_deref(),
        ),
        DaemonBody::AssistantVoice {
            known,
            lesson,
            lessons,
            sentence,
            note,
        } => {
            let mut app = stores.app.write();
            app.assistant.voice_known = known;
            app.assistant.lesson = lesson;
            app.assistant.lessons = lessons;
            app.assistant.lesson_sentence = sentence;
            app.assistant.lesson_note = note;
        }
        DaemonBody::AssistantSpeechTest {
            testing,
            paused,
            report,
        } => {
            let mut app = stores.app.write();
            app.assistant.speech_testing = testing;
            app.assistant.npu_paused = paused;
            app.assistant.speech_report = report;
        }
        DaemonBody::AssistantSpeech {
            installed,
            accelerated,
            newest,
            older,
            busy,
            note,
        } => {
            let mut app = stores.app.write();
            app.assistant.speech_installed = installed;
            app.assistant.speech_newest = newest;
            app.assistant.speech_older = older;
            app.assistant.speech_npu = accelerated;
            app.assistant.speech_busy = busy;
            app.assistant.speech_note = note;
        }
        DaemonBody::AssistantTranscript {
            role,
            text,
            final_turn,
        } => stores
            .app
            .write()
            .assistant
            .apply_transcript(role, text, final_turn),
        DaemonBody::AssistantConfirmRequest(prompt) => {
            stores.app.write().assistant.apply_confirm(Some(prompt));
        }
        DaemonBody::AssistantDraw(items) => {
            stores.app.write().assistant.apply_draw(items);
        }
        DaemonBody::AssistantPreview(picture) => {
            stores.app.write().assistant.preview = picture;
        }
        DaemonBody::AssistantWorkflows(workflows) => {
            stores.app.write().assistant.workflows = workflows;
        }
        DaemonBody::AssistantWorkflowSaveable(saveable) => {
            stores.app.write().assistant.workflow_saveable = saveable;
        }
        other => apply_phase4_frame(other, stores),
    }
}

fn show_chat(stores: &mut Stores) {
    stores.overlay.set(Overlay::None);
    stores.nav.select(stores.app, View::Chat);
}

/// Phase 4 / later daemon bodies, split out so each dispatch stays short.
fn apply_phase4_frame(body: DaemonBody, stores: &mut Stores) {
    match body {
        DaemonBody::FilesListing(listing) => stores.app.write().apply_files_listing(listing),
        DaemonBody::FileContent(content) => stores.app.write().apply_file_content(content),
        DaemonBody::LocalPorts(ports) => stores.app.write().apply_local_ports(ports),
        DaemonBody::Shared { text } => {
            stores.app.write().add_to_draft(&text);
            show_chat(stores);
            autosize_composer();
        }
        DaemonBody::ShowChat => show_chat(stores),
        DaemonBody::PreviewConsole { lines } => {
            stores.app.write().apply_preview_console(lines);
        }
        DaemonBody::VoiceTranscript {
            partial,
            text,
            error,
        } => {
            let appended = !partial && error.is_empty() && !text.trim().is_empty();
            stores
                .app
                .write()
                .apply_voice_transcript(partial, text, error);
            if appended {
                // A dictated final grows the draft; resize the textarea.
                autosize_composer();
            }
        }
        DaemonBody::LocalLlmStatus(status) => stores.app.write().apply_local_llm(status),
        DaemonBody::ResourceStatus(status) => stores.app.write().resources = status,
        DaemonBody::StorageReport(report) => stores.app.write().storage = report,
        DaemonBody::SearchResults {
            query,
            hits,
            fts_available,
        } => stores
            .app
            .write()
            .apply_search_results(query, hits, fts_available),
        DaemonBody::MessageUsage(usage) => stores.app.write().apply_message_usage(usage),
        DaemonBody::UsageSummary(summary) => stores.app.write().apply_usage_summary(summary),
        DaemonBody::SessionExported { markdown, .. } => {
            // The daemon already handed the file to the SAF export action;
            // mirror the same text onto the clipboard for instant paste.
            bridge::copy_text(&markdown);
            stores.app.write().last_export_markdown = Some(markdown);
        }
        DaemonBody::FramePacingProbe(phase) => on_frame_pacing_probe(phase),
        DaemonBody::Draft(view) => on_draft(&mut stores.app.write(), view),
        DaemonBody::DraftCode(code) => stores.app.write().draft_code = code,
        DaemonBody::OwnTasks(own_tasks) => stores.app.write().own_tasks = own_tasks,
        DaemonBody::TestApp(test_app) => stores.app.write().test_app = test_app,
        DaemonBody::TestAppSteps(steps) => {
            stores.app.write().test_app.stage = TestStage::Building(steps);
        }
        _ => {}
    }
}

/// Self-test frame-pacing markers: arm the JS perf capture on `Begin`,
/// report the collected samples back to the daemon on `Report`.
fn on_frame_pacing_probe(phase: FramePacingPhase) {
    match phase {
        FramePacingPhase::Begin => bridge::perf_begin(),
        FramePacingPhase::Report => {
            bridge::send_body(ClientBody::FramePacingJsSamples(bridge::perf_report()));
        }
    }
}
