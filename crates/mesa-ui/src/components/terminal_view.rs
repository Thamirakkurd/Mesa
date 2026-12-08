use dioxus::prelude::*;
use mesa_proto::ProcHealth;

use crate::bridge;
use crate::components::spike2_actions::Spike2Actions;
use crate::components::spike2_hud::Spike2Hud;
use crate::components::switcher::View;

#[component]
pub fn TerminalView(view: Signal<View>, health: Signal<Option<ProcHealth>>) -> Element {
    // Reading `view` keeps this effect reactive: fitting re-runs whenever the
    // Terminal tab becomes visible, while attachTerminal stays idempotent.
    use_effect(move || {
        let show = view() == View::Terminal;
        bridge::attach_terminal("term-host");
        if show {
            bridge::fit_terminal();
        }
    });
    let show = view() == View::Terminal;
    let class = if show {
        "term-host"
    } else {
        "term-host hidden"
    };
    rsx! {
        if show {
            Spike2Hud { health }
            Spike2Actions {}
        }
        div { id: "term-host", class: class }
    }
}
