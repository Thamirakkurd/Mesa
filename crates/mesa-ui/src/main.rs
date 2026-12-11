//! Mesa WebView UI: a Dioxus 0.7 WASM app backed by the plain JS transport
//! bridge in `static/mesa-bridge.js`.

// The Phase 1 data model is populated by this section; the production Chat,
// Drawer and Settings views that read its fields are wired up in the next one.
#[allow(dead_code)]
mod app_model;
mod bridge;
mod chat;
mod components;
mod format;
mod state;

use crate::components::app::App;

fn main() {
    dioxus::launch(App);
}
