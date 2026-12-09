//! Diagnostics sheet: every Spike 1/2 gate stays reachable from the phone.

use dioxus::prelude::*;
use mesa_proto::{ClientBody, ProcHealth};

use crate::app_model::AppModel;
use crate::bridge;
use crate::chat::ChatModel;
use crate::components::header::View;
use crate::components::overlay::Overlay;
use crate::components::sheet::Sheet;
use crate::components::spike2_actions::Spike2Actions;
use crate::components::spike2_hud::Spike2Hud;
use crate::components::stress_view::StressView;
use crate::components::telemetry::Telemetry;
use crate::components::updates::UpdatesCard;
use crate::state::Telemetry as TelemetryState;

#[component]
pub fn DiagnosticsSheet(
    mut overlay: Signal<Overlay>,
    mut view: Signal<View>,
    chat: Signal<ChatModel>,
    stats: Signal<TelemetryState>,
    health: Signal<Option<ProcHealth>>,
    app: Signal<AppModel>,
) -> Element {
    let rootfs = app.read().rootfs.clone();
    rsx! {
        Sheet {
            title: "Diagnostics".to_string(),
            on_close: move |_| overlay.set(Overlay::None),
            div { class: "diag-section",
                h3 { class: "menu-group-title", "Build & transport" }
                Telemetry { stats }
            }
            UpdatesCard { app }
            div { class: "diag-section",
                h3 { class: "menu-group-title", "Spike 1 — WebMessagePort" }
                Spike1Actions {}
                StressView { model: chat }
            }
            div { class: "diag-section",
                h3 { class: "menu-group-title", "Ubuntu 24.04 rootfs" }
                p { class: "diag-note", "{rootfs.message} ({rootfs.percent}%)" }
                div { class: "diag-actions",
                    button {
                        class: "btn",
                        r#type: "button",
                        onclick: move |_| bridge::send_body(ClientBody::InstallUbuntuRootfs {
                            force: false,
                        }),
                        "Install / Resume"
                    }
                    button {
                        class: "btn",
                        r#type: "button",
                        onclick: move |_| bridge::send_body(ClientBody::BootstrapToolchain),
                        "Install tools"
                    }
                    button {
                        class: "btn",
                        r#type: "button",
                        onclick: move |_| overlay.set(Overlay::Git),
                        "Open Git"
                    }
                }
            }
            div { class: "diag-section",
                h3 { class: "menu-group-title", "Spike 2 — PRoot / PTY / PPK" }
                Spike2Hud { health }
                Spike2Actions {}
                button {
                    class: "btn",
                    r#type: "button",
                    onclick: move |_| {
                        bridge::save_view_pref(View::Terminal.as_pref());
                        view.set(View::Terminal);
                        overlay.set(Overlay::None);
                    },
                    "Open Terminal"
                }
            }
        }
    }
}

#[component]
fn Spike1Actions() -> Element {
    rsx! {
        div { class: "diag-actions",
            button {
                class: "btn",
                onclick: move |_| bridge::send_body(ClientBody::StartChatFlood {
                    tokens_per_sec: 1000,
                    max_tokens: 120_000,
                }),
                "Chat 1k tok/s"
            }
            button {
                class: "btn",
                onclick: move |_| bridge::send_body(ClientBody::StartPtyFlood { stream_id: 1 }),
                "PTY flood"
            }
            button {
                class: "btn",
                onclick: move |_| bridge::send_body(ClientBody::StopFlood),
                "Stop"
            }
            button {
                class: "btn danger",
                onclick: move |_| bridge::send_body(ClientBody::TriggerSyntheticCrash),
                "Simulate Renderer Crash"
            }
        }
    }
}
