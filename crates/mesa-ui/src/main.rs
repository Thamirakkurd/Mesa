//! Mesa WebView UI: a Dioxus 0.7 WASM app backed by the plain JS transport
//! bridge in `static/mesa-bridge.js`.

mod bridge;
mod chat;
mod components;
mod state;

use dioxus::prelude::*;

use crate::components::app::App;

fn main() {
    dioxus::launch(App);
}
