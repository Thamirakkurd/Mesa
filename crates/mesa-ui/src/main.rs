//! Mesa WebView UI: a Dioxus 0.7 WASM app backed by the plain JS transport
//! bridge in `static/mesa-bridge.js`.

mod bridge;
mod chat;
mod format;
// The data model carries state for features the shell does not read yet.
#[allow(dead_code)]
mod model;
mod state;
mod ui;

use crate::ui::shell::app::App;

fn main() {
    dioxus::launch(App);
}
