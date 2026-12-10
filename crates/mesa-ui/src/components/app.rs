use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use dioxus::prelude::*;
use gloo_timers::future::TimeoutFuture;
use mesa_proto::{DaemonBody, DaemonFrame, ProcHealth};

use crate::app_model::AppModel;
use crate::bridge::{self, Inbox};
use crate::chat::ChatModel;
use crate::components::chat_pane::ChatPane;
use crate::components::composer::Composer;
use crate::components::diagnostics::DiagnosticsSheet;
use crate::components::drawer::Drawer;
use crate::components::git_sheet::GitSheet;
use crate::components::header::{Header, ModelPicker, View};
use crate::components::keybar::KeyBar;
use crate::components::mcp_sheet::McpServersSheet;
use crate::components::overlay::Overlay;
use crate::components::settings::SettingsSheet;
use crate::components::terminal_view::TerminalView;
use crate::state::Telemetry as TelemetryState;

/// Signal bundle carried through the coalescing loop into `apply_frame`.
#[derive(Clone, Copy)]
struct Stores {
    chat: Signal<ChatModel>,
    stats: Signal<TelemetryState>,
    health: Signal<Option<ProcHealth>>,
    app: Signal<AppModel>,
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
    let view = use_signal(|| View::from_pref(bridge::load_view_pref()));
    let overlay = use_signal(|| Overlay::None);

    // One 30 Hz coalescing loop drains the inbox and repaints the signals.
    use_future(move || {
        let inbox = inbox.clone();
        let loop_chat = chat;
        let mut loop_stats = stats;
        let loop_health = health;
        let loop_app = app;
        async move {
            loop {
                TimeoutFuture::new(33).await;
                let batch: Vec<DaemonFrame> = inbox.borrow_mut().drain(..).collect();
                let mut stores = Stores {
                    chat: loop_chat,
                    stats: loop_stats,
                    health: loop_health,
                    app: loop_app,
                };
                for frame in batch {
                    apply_frame(frame, &mut stores);
                }
                loop_stats
                    .write()
                    .refresh_js(bridge::web_metrics(), loop_chat.read().latency_ms());
            }
        }
    });

    let chat_visible = view() == View::Chat;
    rsx! {
        div { class: "app",
            Header { view, overlay, app }
            main { class: "stage",
                div {
                    class: if chat_visible { "chat-pane" } else { "chat-pane hidden" },
                    ChatPane { app, overlay }
                }
                div {
                    class: if chat_visible { "term-pane hidden" } else { "term-pane" },
                    TerminalView { view, health, app }
                }
            }
            footer { class: "skirt",
                if chat_visible {
                    Composer { app, overlay }
                } else {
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
        }
        DaemonBody::MessageCreated(msg) => stores.app.write().apply_created(msg),
        DaemonBody::StreamDelta(delta) => stores.app.write().apply_delta(delta),
        DaemonBody::StreamFinished(finished) => stores.app.write().apply_finished(finished),
        DaemonBody::MessagePage(page) => stores.app.write().apply_page(page),
        DaemonBody::Notice(notice) => stores.app.write().notice = Some(notice),
        DaemonBody::RootfsProgress(progress) => stores.app.write().rootfs = progress,
        DaemonBody::GitResult(result) => stores.app.write().git = Some(result),
        DaemonBody::UpdateStatus(status) => stores.app.write().update = status,
        DaemonBody::HarnessLog(log) => stores.app.write().push_harness_log(log),
        DaemonBody::PilotStatus(status) => stores.app.write().apply_pilot_status(status),
        DaemonBody::McpTestResult(result) => stores.app.write().apply_mcp_test(result),
    }
}
