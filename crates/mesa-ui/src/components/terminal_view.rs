use dioxus::prelude::*;

use crate::bridge;

#[component]
pub fn TerminalView(visible: bool) -> Element {
    // use_effect runs after the DOM host is committed; attachTerminal is
    // idempotent, so this creates the xterm instance exactly once.
    use_effect(move || {
        bridge::attach_terminal("term-host");
        if visible {
            bridge::fit_terminal();
        }
    });
    let class = if visible {
        "term-host"
    } else {
        "term-host hidden"
    };
    rsx! {
        div { id: "term-host", class: class }
    }
}
