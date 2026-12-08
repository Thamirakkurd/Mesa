use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use dioxus::prelude::*;
use gloo_timers::future::TimeoutFuture;
use mesa_proto::{DaemonBody, DaemonFrame, ProcHealth};

use crate::bridge::{self, Inbox};
use crate::chat::ChatModel;
use crate::components::chat_view::ChatView;
use crate::components::composer::Composer;
use crate::components::switcher::{Switcher, View};
use crate::components::telemetry::Telemetry;
use crate::components::terminal_view::TerminalView;
use crate::state::Telemetry as TelemetryState;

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
    let view = use_signal(|| View::from_pref(bridge::load_view_pref()));

    // One 30 Hz coalescing loop drains the inbox and repaints the signals.
    use_future(move || {
        let inbox = inbox.clone();
        let mut loop_chat = chat;
        let mut loop_stats = stats;
        let mut loop_health = health;
        async move {
            loop {
                TimeoutFuture::new(33).await;
                let batch: Vec<DaemonFrame> = inbox.borrow_mut().drain(..).collect();
                for frame in batch {
                    apply_frame(frame, &mut loop_chat, &mut loop_stats, &mut loop_health);
                }
                loop_stats
                    .write()
                    .refresh_js(bridge::web_metrics(), loop_chat.read().latency_ms());
            }
        }
    });

    let chat_visible = view() == View::Chat;
    rsx! {
        div { class: "mesa-shell",
            header { class: "mesa-header",
                Switcher { view }
                Telemetry { stats }
            }
            ChatView { model: chat, visible: chat_visible }
            TerminalView { view, health }
            Composer {}
        }
    }
}

fn apply_frame(
    frame: DaemonFrame,
    chat: &mut Signal<ChatModel>,
    stats: &mut Signal<TelemetryState>,
    health: &mut Signal<Option<ProcHealth>>,
) {
    match frame.body {
        DaemonBody::StateSnapshot(snapshot) => chat.write().apply_snapshot(snapshot),
        DaemonBody::ChatDeltaBatch(batch) => chat.write().apply_batch(batch),
        DaemonBody::StatsTick(tick) => stats.write().apply_stats(tick),
        // Lane 1 is written straight into xterm.js by the JS bridge.
        DaemonBody::PtyChunk(_) => {}
        DaemonBody::ProcHealth(h) => health.set(Some(h)),
        // Handled synchronously in `bridge::install_inbox`.
        DaemonBody::ShellSpawned(_) => {}
        _ => {}
    }
}
