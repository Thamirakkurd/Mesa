//! Diagnostics sheet: every Spike 1/2 gate stays reachable from the phone.

use dioxus::prelude::*;
use mesa_proto::{ClientBody, DeviceSelfTestStatus, ProcHealth};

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
            DeviceSelfTestCard { app }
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

/// One-tap zero-token Full Device Self-Test: live per-step timeline
/// (Running → pass/fail/skip with timings) plus Copy for the final
/// Markdown report. The daemon rejects a second concurrent start.
#[component]
fn DeviceSelfTestCard(app: Signal<AppModel>) -> Element {
    let running = app.read().device_selftest_running;
    let steps = app.read().device_selftest_steps.clone();
    let markdown = app.read().device_selftest_markdown.clone();
    let run_label = if running {
        "Self-Test Running…"
    } else {
        "Run Full Device Self-Test"
    };
    rsx! {
        div { class: "diag-section",
            h3 { class: "menu-group-title", "Full Device Self-Test" }
            p { class: "diag-note",
                "Zero-token on-device probe (Keystore, PRoot, frame pacing, \
                 background pilot, files/preview, backup dry run). $0 / 0 LLM tokens."
            }
            div { class: "diag-actions",
                button {
                    class: "btn primary",
                    r#type: "button",
                    disabled: running,
                    onclick: move |_| {
                        let mut model = app.write();
                        model.device_selftest_running = true;
                        model.device_selftest_steps.clear();
                        model.device_selftest_markdown = None;
                        drop(model);
                        bridge::send_body(ClientBody::RunDeviceSelfTest);
                    },
                    "{run_label}"
                }
                if markdown.is_some() {
                    button {
                        class: "btn ghost",
                        r#type: "button",
                        onclick: move |_| {
                            if let Some(markdown) = markdown.as_ref() {
                                bridge::copy_text(markdown);
                            }
                        },
                        "Copy report"
                    }
                }
            }
            if !steps.is_empty() {
                div { class: "device-selftest",
                    for step in steps.iter() {
                        div { key: "{step.step}", class: "device-selftest-step",
                            div { class: "row",
                                span { "{step_mark(step.status)}" }
                                span { "{step.step}" }
                                span { class: "status-badge", "{step.ms} ms" }
                                span { class: "status-badge", "{step.status.label()}" }
                            }
                            if !step.detail.is_empty() {
                                pre { class: "device-selftest-detail", "{step.detail}" }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Timeline glyph per step status.
fn step_mark(status: DeviceSelfTestStatus) -> &'static str {
    match status {
        DeviceSelfTestStatus::Running => "…",
        DeviceSelfTestStatus::Pass => "✓",
        DeviceSelfTestStatus::Fail => "✗",
        DeviceSelfTestStatus::Skip => "–",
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
