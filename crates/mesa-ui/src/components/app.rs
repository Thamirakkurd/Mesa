use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use dioxus::prelude::*;
use gloo_timers::future::TimeoutFuture;
use js_sys::Reflect;
use mesa_proto::{AppPatch, DaemonBody, DaemonFrame, MessageStatus, ProcHealth};
use wasm_bindgen::{prelude::Closure, JsCast, JsValue};

use crate::app_model::{ActiveStreamState, AppModel};
use crate::bridge::{self, Inbox};
use crate::chat::ChatModel;
use crate::components::backup_sheet::BackupSheet;
use crate::components::chat_pane::ChatPane;
use crate::components::ci_sheet::CiSheet;
use crate::components::composer::Composer;
use crate::components::devtools_sheet::DevToolsSheet;
use crate::components::diagnostics::DiagnosticsSheet;
use crate::components::diff_sheet::DiffSheet;
use crate::components::drawer::Drawer;
use crate::components::files_view::FilesView;
use crate::components::git_sheet::GitSheet;
use crate::components::header::{Header, ModelPicker, View};
use crate::components::keybar::KeyBar;
use crate::components::mcp_sheet::McpServersSheet;
use crate::components::new_project_sheet::NewProjectSheet;
use crate::components::overlay::Overlay;
use crate::components::preview_sheet::PreviewSheet;
use crate::components::section_sheet::SectionSheet;
use crate::components::settings::SettingsSheet;
use crate::components::skills_sheet::SkillsHubSheet;
use crate::components::table_view::TableSheet;
use crate::components::terminal_view::TerminalView;
use crate::state::Telemetry as TelemetryState;

/// Signal bundle carried through the coalescing loop into `apply_frame`.
#[derive(Clone, Copy)]
struct Stores {
    chat: Signal<ChatModel>,
    stats: Signal<TelemetryState>,
    health: Signal<Option<ProcHealth>>,
    app: Signal<AppModel>,
    stream: Signal<ActiveStreamState>,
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
    let view = use_signal(|| View::from_pref(bridge::load_view_pref()));
    let overlay = use_signal(|| Overlay::None);

    // Android Back closes the topmost sheet before the host exits the Activity.
    use_hook(move || {
        let mut back_overlay = overlay;
        let callback = Closure::wrap(Box::new(move || -> bool {
            let mut current = back_overlay.write();
            if *current == Overlay::None {
                false
            } else {
                *current = Overlay::None;
                true
            }
        }) as Box<dyn FnMut() -> bool>);
        let _ = Reflect::set(
            &js_sys::global(),
            &JsValue::from_str("onMesaBack"),
            callback.as_ref().unchecked_ref(),
        );
        callback.forget();
    });

    // One 30 Hz coalescing loop drains the inbox and repaints the signals.
    use_future(move || {
        let inbox = inbox.clone();
        let loop_chat = chat;
        let mut loop_stats = stats;
        let loop_health = health;
        let loop_app = app;
        let loop_stream = stream;
        let loop_overlay = overlay;
        async move {
            loop {
                TimeoutFuture::new(33).await;
                let batch: Vec<DaemonFrame> = inbox.borrow_mut().drain(..).collect();
                let mut stores = Stores {
                    chat: loop_chat,
                    stats: loop_stats,
                    health: loop_health,
                    app: loop_app,
                    stream: loop_stream,
                };
                for frame in batch {
                    apply_frame(frame, &mut stores);
                }
                // The 30 Hz bridge-metrics sample only feeds the
                // Diagnostics sheet; skip the write (and its renders)
                // entirely while that sheet is closed. `peek()` keeps
                // this loop from subscribing to the overlay signal.
                if *loop_overlay.peek() == Overlay::Diagnostics {
                    loop_stats.write().refresh_js(
                        bridge::web_metrics(),
                        loop_chat.read().latency_ms(),
                    );
                }
            }
        }
    });

    let chat_visible = view() == View::Chat;
    let files_visible = view() == View::Files;
    let term_visible = view() == View::Terminal;
    rsx! {
        div { class: "app",
            Header { view, overlay, app }
            main { class: "stage",
                div {
                    class: if chat_visible { "chat-pane" } else { "chat-pane hidden" },
                    ChatPane { app, stream, overlay }
                }
                div {
                    class: if term_visible { "term-pane" } else { "term-pane hidden" },
                    TerminalView { view, health, app }
                }
                div {
                    class: if files_visible { "files-pane" } else { "files-pane hidden" },
                    FilesView { app, view }
                }
            }
            footer { class: "skirt",
                if chat_visible {
                    Composer { app, overlay }
                } else if term_visible {
                    KeyBar {}
                }
            }
            match overlay() {
                Overlay::ModelPicker => rsx! { ModelPicker { overlay, app } },
                Overlay::Drawer => rsx! { Drawer { app, overlay, view } },
                Overlay::Diagnostics => rsx! {
                    DiagnosticsSheet { overlay, view, chat, stats, health, app }
                },
                Overlay::Settings => rsx! { SettingsSheet { app, overlay } },
                Overlay::Git => rsx! { GitSheet { app, overlay } },
                Overlay::McpServers => rsx! { McpServersSheet { app, overlay } },
                Overlay::Skills => rsx! { SkillsHubSheet { app, overlay } },
                Overlay::DevTools => rsx! { DevToolsSheet { app, overlay } },
                Overlay::Backup => rsx! { BackupSheet { app, overlay } },
                Overlay::Diff => rsx! { DiffSheet { app, overlay } },
                Overlay::Ci => rsx! { CiSheet { app, overlay } },
                Overlay::Sections => rsx! { SectionSheet { app, overlay } },
                Overlay::Table => rsx! { TableSheet { app, overlay } },
                Overlay::NewProject => rsx! { NewProjectSheet { app, overlay, view } },
                Overlay::Preview => rsx! { PreviewSheet { app, overlay } },
                Overlay::None => rsx! {},
            }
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
        DaemonBody::StreamDelta(delta) => {
            // Deltas write only the stream signal. Seed a fresh entry
            // once from the static streaming row (reattach mid-turn);
            // `peek()` keeps this loop unsubscribed from both signals.
            let seed = if !stores.stream.peek().contains(&delta.message_id) {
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
            } else {
                None
            };
            stores.stream.write().apply_delta(delta, seed.as_ref());
        }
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
        DaemonBody::CiStatus(status) => stores.app.write().apply_ci(status),
        DaemonBody::SectionedRunUpdated(run) => {
            stores.app.write().apply_sectioned_run(run);
        }
        DaemonBody::SectionUpdated { run_id, section } => {
            stores.app.write().apply_section_update(&run_id, section);
        }
        DaemonBody::TableRunUpdated(run) => stores.app.write().apply_table_run(run),
        DaemonBody::TableSeatDelta(delta) => stores.app.write().apply_table_delta(delta),
        DaemonBody::TableSynthesis(synthesis) => {
            stores.app.write().apply_table_synthesis(synthesis);
        }
        DaemonBody::FilesListing(listing) => stores.app.write().apply_files_listing(listing),
        DaemonBody::FileContent(content) => stores.app.write().apply_file_content(content),
        DaemonBody::LocalPorts(ports) => stores.app.write().apply_local_ports(ports),
        DaemonBody::PreviewConsole { lines } => {
            stores.app.write().apply_preview_console(lines);
        }
        DaemonBody::VoiceTranscript {
            partial,
            text,
            error,
        } => {
            stores
                .app
                .write()
                .apply_voice_transcript(partial, text, error);
        }
        DaemonBody::LocalLlmStatus(status) => stores.app.write().apply_local_llm(status),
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
    }
}
