//! Compact on-device Spike 2 status strip fed by `ProcHealth` control frames.

use dioxus::prelude::*;
use mesa_proto::ProcHealth;

#[component]
pub fn Spike2Hud(health: Signal<Option<ProcHealth>>) -> Element {
    let health = health.read();
    let Some(h) = health.as_ref() else {
        return rsx! {
            div { class: "spike2-strip", "Spike 2: waiting for daemon…" }
        };
    };

    let seccomp = if h.no_seccomp { "off" } else { "on" };
    let fgs = if h.fgs_active { "on" } else { "off" };
    let battery = if h.battery_exempt {
        "exempt"
    } else {
        "optimized"
    };
    let shell = if h.shell_pid == 0 {
        "no shell".to_string()
    } else {
        format!("pid {}/pgid {}", h.shell_pid, h.shell_pgid)
    };
    let desc = format!(
        "desc {} (peak {}, tracer {}/{})",
        h.descendant_count, h.peak_descendants, h.tracer_count, h.tracee_count
    );
    let desc_class = if h.descendant_count >= 20 { "warn" } else { "" };
    let cpu_whole = h.bg_cpu_permille / 10;
    let cpu_frac = h.bg_cpu_permille % 10;

    rsx! {
        div { class: "spike2-strip",
            span { "page {h.host_page_size}" }
            span { "seccomp {seccomp}" }
            span { "{shell}" }
            span { class: desc_class, "{desc}" }
            span { "zombies {h.zombie_count}" }
            span { "SIGKILL {h.unexpected_sigkills}" }
            span { "bg cpu {cpu_whole}.{cpu_frac}%" }
            span { "FGS {fgs}" }
            span { "battery {battery}" }
            span { "exit: {h.last_os_exit_reason}" }
            span { "shell: {h.last_shell_exit}" }
            span { "teardown: {h.last_teardown}" }
        }
    }
}
