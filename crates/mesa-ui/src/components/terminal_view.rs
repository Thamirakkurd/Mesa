use dioxus::prelude::*;

use crate::bridge;
use crate::components::switcher::View;

#[component]
pub fn TerminalView(view: Signal<View>) -> Element {
    // Reading `view` keeps this effect reactive: fitting re-runs whenever the
    // Terminal tab becomes visible, while attachTerminal stays idempotent.
    use_effect(move || {
        let show = view() == View::Terminal;
        bridge::attach_terminal("term-host");
        if show {
            bridge::fit_terminal();
        }
    });
    let class = if view() == View::Terminal {
        "term-host"
    } else {
        "term-host hidden"
    };
    rsx! {
        div { id: "term-host", class: class }
    }
}
