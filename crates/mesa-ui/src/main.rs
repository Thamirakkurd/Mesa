//! Mesa WebView UI: a Dioxus 0.7 WASM app backed by the plain JS transport
//! bridge in `static/mesa-bridge.js`.

mod bridge;
mod chat;
mod format;
// The data model carries state for features the shell does not read yet.
mod model;
mod ui;

use crate::ui::shell::app::App;

fn main() {
    // By default Dioxus notes when each small piece of work begins and ends, in a list that the
    // browser keeps for ever. That took half of the time of a typed letter.
    let _ = dioxus::logger::init(dioxus::logger::tracing::Level::WARN);
    dioxus::launch(App);
}
