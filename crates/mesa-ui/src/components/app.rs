use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use dioxus::prelude::*;
use gloo_timers::future::TimeoutFuture;
use mesa_proto::{decode_daemon_frame, DaemonBody};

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
        inbox
    });
    let chat = use_signal(ChatModel::default);
    let stats = use_signal(TelemetryState::default);
    let view = use_signal(|| View::Chat);

    let loop_chat = chat.clone();
    let loop_stats = stats.clone();
    // One 30 Hz coalescing loop drains the inbox and repaints the signals.
    use_future(move || {
        let inbox = inbox.clone();
        let loop_chat = loop_chat.clone();
        let loop_stats = loop_stats.clone();
        async move {
            loop {
                TimeoutFuture::new(33).await;
                let batch: Vec<Vec<u8>> = inbox.borrow_mut().drain(..).collect();
                for bytes in batch {
                    apply_frame(&bytes, &loop_chat, &loop_stats);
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
            Switcher { view }
            Telemetry { stats }
            ChatView { model: chat, visible: chat_visible }
            TerminalView { visible: !chat_visible }
            Composer {}
        }
    }
}

fn apply_frame(bytes: &[u8], chat: &Signal<ChatModel>, stats: &Signal<TelemetryState>) {
    let Ok(frame) = decode_daemon_frame(bytes) else {
        return;
    };
    match frame.body {
        DaemonBody::StateSnapshot(snapshot) => chat.write().apply_snapshot(snapshot),
        DaemonBody::ChatDeltaBatch(batch) => chat.write().apply_batch(batch),
        DaemonBody::StatsTick(tick) => stats.write().apply_stats(tick),
        // Lane 1 is written straight into xterm.js by the JS bridge.
        DaemonBody::PtyChunk(_) => {}
    }
}
