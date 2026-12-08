//! Full-height xterm.js host; Spike 2 gates now live in the Diagnostics sheet.

use dioxus::prelude::*;

use crate::bridge;
use crate::components::header::View;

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
    let show = view() == View::Terminal;
    let class = if show { "term-host" } else { "term-host hidden" };
    rsx! {
        div { id: "term-host", class: class }
    }
}
