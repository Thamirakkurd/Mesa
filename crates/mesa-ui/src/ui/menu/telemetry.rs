use dioxus::prelude::*;

use crate::state::Telemetry as TelemetryState;

pub const BUILD_SHA: &str = env!("MESA_GIT_SHA");

#[component]
pub fn Telemetry(stats: Signal<TelemetryState>) -> Element {
    let t = stats.read();
    let fps = t.fps.round() as u32;
    let msg = t.msg_per_sec.round() as u32;
    let credits = t.credits_kib;
    let epoch = t.epoch;
    let dropped = t.dropped();
    let mib = format!("{:.2}", t.mib_per_sec);
    let latency = t.latency_ms.round() as u32;
    rsx! {
        div { class: "pill",
            span { class: "pill-item", "FPS {fps}" }
            span { class: "pill-item", "msg/s {msg}" }
            span { class: "pill-item", "credits {credits} KiB" }
            span { class: "pill-item", "epoch {epoch}" }
            span { class: "pill-item", "dropped {dropped}" }
            span { class: "pill-item", "{mib} MB/s" }
            span { class: "pill-item", "{latency} ms" }
            span { class: "pill-item", "sha {BUILD_SHA}" }
        }
    }
}
