use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use dioxus::prelude::*;
use js_sys::{Date, Reflect};
use mesa_proto::{
    AppPatch, ClientBody, DaemonBody, DaemonFrame, FramePacingPhase, MessageStatus, ProcHealth,
    StreamDelta,
};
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
use crate::components::dock::Dock;
use crate::components::drawer::Drawer;
use crate::components::files_view::FilesView;
use crate::components::git_sheet::GitSheet;
use crate::components::header::{ChatMenu, Header, TerminalMenu, View};
use crate::components::keybar::KeyBar;
use crate::components::mcp_sheet::McpServersSheet;
use crate::components::model_picker_sheet::ModelPicker;
use crate::components::new_project_sheet::NewProjectSheet;
use crate::components::overlay::Overlay;
use crate::components::permission::PermissionModal;
use crate::components::preview_sheet::PreviewSheet;
use crate::components::projects_view::ProjectsView;
use crate::components::section_sheet::SectionSheet;
use crate::components::settings::SettingsSheet;
use crate::components::skills_sheet::SkillsHubSheet;
use crate::components::table_view::TableSheet;
use crate::components::terminal_view::TerminalView;
use crate::components::toast::CompletionToasts;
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
    // A visible permission pop-up minimizes before any sheet closes.
    // (Signal is Copy, so `app` stays usable below.)
    let mut back_perm = app;
    use_hook(move || {
        let mut back_overlay = overlay;
        let callback = Closure::wrap(Box::new(move || -> bool {
            {
                let mut model = back_perm.write();
                if !model.permission_queue.is_empty() && !model.permission_minimized {
                    model.permission_minimized = true;
                    return true;
                }
            }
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

    // One commit per animation frame (250 ms fallback when hidden).
    use_future(move || {
        run_coalescing_loop(inbox.clone(), chat, stats, health, app, stream, overlay)
    });

    let chat_visible = view() == View::Chat;
    let files_visible = view() == View::Files;
    let term_visible = view() == View::Terminal;
    let projects_visible = view() == View::Projects;
    // Files stays hidden for the General project: coerce on render.
    let files_available = View::files_available(&app.read());
    rsx! {
        div { class: "app app-shell",
            // Hidden gesture targets driven by mesa-bridge.js (spec a/b).
            button {
                class: "gesture-target",
                "data-open-drawer": "true",
                aria_hidden: "true",
                tabindex: "-1",
                onclick: move |_| overlay.set(Overlay::Drawer),
                ""
            }
            button {
                class: "gesture-target",
                "data-tab-next": "true",
                aria_hidden: "true",
                tabindex: "-1",
                onclick: move |_| {
                    let model = app.read();
                    view.set(view().next(&model));
                },
                ""
            }
            button {
                class: "gesture-target",
                "data-tab-prev": "true",
                aria_hidden: "true",
                tabindex: "-1",
                onclick: move |_| {
                    let model = app.read();
                    view.set(view().prev(&model));
                },
                ""
            }
            Header { app, view, overlay }
            main { class: "stage view-body", "data-view": "{view().pref()}",
                div {
                    class: if chat_visible { "chat-pane view-pane" } else { "chat-pane view-pane hidden" },
                    ChatPane { app, stream, overlay }
                }
                div {
                    class: if projects_visible { "projects-pane view-pane" } else { "projects-pane view-pane hidden" },
                    ProjectsView { app, view, overlay }
                }
                div {
                    class: if term_visible { "term-pane view-pane" } else { "term-pane view-pane hidden" },
                    TerminalView { view, health, app }
                }
                if files_available {
                    div {
                        class: if files_visible { "files-pane view-pane" } else { "files-pane view-pane hidden" },
                        FilesView { app, view }
                    }
                }
            }
            CompletionToasts { app, overlay, view }
            if chat_visible {
                Composer { app, overlay }
            }
            if term_visible {
                KeyBar {}
            }
            Dock { app, view, overlay }
            match overlay() {
                Overlay::ModelPicker => rsx! { ModelPicker { overlay, app } },
                Overlay::Drawer => rsx! { Drawer { app, overlay, view } },
                Overlay::ChatMenu => rsx! { ChatMenu { app, overlay } },
                Overlay::TerminalMenu => rsx! { TerminalMenu { overlay } },
                Overlay::DockSessions => rsx! {},
                Overlay::ProjectsSearch => rsx! { ProjectsView { app, view, overlay } },
                Overlay::FilesSearch => rsx! {},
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
            PermissionModal { app }
        }
    }
}

/// Drain loop: one reactive commit per animation frame, however many
/// daemon frames arrived since the last vsync.
async fn run_coalescing_loop(
    inbox: Inbox,
    chat: Signal<ChatModel>,
    mut stats: Signal<TelemetryState>,
    health: Signal<Option<ProcHealth>>,
    app: Signal<AppModel>,
    stream: Signal<ActiveStreamState>,
    overlay: Signal<Overlay>,
) {
    let mut last_stats_ms = 0.0f64;
    loop {
        bridge::next_frame().await;
        let batch: Vec<DaemonFrame> = inbox.borrow_mut().drain(..).collect();
        let mut stores = Stores {
            chat,
            stats,
            health,
            app,
            stream,
        };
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
        if *overlay.peek() == Overlay::Diagnostics {
            let now = Date::now();
            if now - last_stats_ms >= 250.0 {
                last_stats_ms = now;
                stats
                    .write()
                    .refresh_js(bridge::web_metrics(), chat.peek().latency_ms());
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
    stores.stream.write().apply_delta(delta, seed.as_ref());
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
            let session_id = finished.session_id.clone();
            {
                let mut model = stores.app.write();
                let active = model.active_session_id.clone();
                model.mark_stream_finished(&session_id, active.as_deref());
                model.apply_finished(finished, entry.as_ref());
            }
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
        other => apply_phase4_frame(other, stores),
    }
}

/// Phase 4 / later daemon bodies, split out so each dispatch stays short.
fn apply_phase4_frame(body: DaemonBody, stores: &mut Stores) {
    match body {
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
        DaemonBody::FramePacingProbe(phase) => on_frame_pacing_probe(phase),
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
