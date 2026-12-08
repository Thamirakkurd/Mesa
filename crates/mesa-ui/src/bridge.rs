//! Thin wasm-bindgen shims over the plain JS transport bridge.
//!
//! The bridge owns the `MessagePort`, the terminal and the rAF metrics loop;
//! this module only exchanges binary frames and reads counters.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use js_sys::Uint8Array;
use mesa_proto::{
    decode_daemon_frame, encode_client_frame, ClientBody, ClientFrame, DaemonBody, DaemonFrame,
    SHELL_STREAM_ID,
};
use wasm_bindgen::prelude::*;

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = mesaBridge)]
    fn send(bytes: &[u8]);
    #[wasm_bindgen(js_namespace = mesaBridge, js_name = onControl)]
    fn on_control(callback: &Closure<dyn FnMut(Uint8Array)>);
    #[wasm_bindgen(js_namespace = mesaBridge)]
    fn epoch() -> f64;
    #[wasm_bindgen(js_namespace = mesaBridge, js_name = nextSeq)]
    fn next_seq() -> f64;
    #[wasm_bindgen(js_namespace = mesaBridge, js_name = attachTerminal)]
    fn js_attach_terminal(id: &str);
    #[wasm_bindgen(js_namespace = mesaBridge, js_name = fitTerminal)]
    fn js_fit_terminal();
    #[wasm_bindgen(js_namespace = mesaBridge, js_name = resetTerminal)]
    fn js_reset_terminal();
    #[wasm_bindgen(js_namespace = mesaBridge, js_name = stickChatBottom)]
    fn js_stick_chat_bottom(id: &str);
    #[wasm_bindgen(js_namespace = mesaBridge, js_name = loadPref)]
    fn load_pref(key: &str) -> Option<String>;
    #[wasm_bindgen(js_namespace = mesaBridge, js_name = savePref)]
    fn save_pref(key: &str, value: &str);
    #[wasm_bindgen(js_namespace = mesaBridge)]
    fn fps() -> f64;
    #[wasm_bindgen(js_namespace = mesaBridge, js_name = msgPerSec)]
    fn msg_per_sec() -> f64;
    #[wasm_bindgen(js_namespace = mesaBridge, js_name = ptyBytesPerSec)]
    fn pty_bytes_per_sec() -> f64;
    #[wasm_bindgen(js_namespace = mesaBridge, js_name = droppedStale)]
    fn dropped_stale() -> f64;
    #[wasm_bindgen(js_namespace = mesaBridge, js_name = onTermInput)]
    fn on_term_input(callback: &Closure<dyn FnMut(Uint8Array)>);
    #[wasm_bindgen(js_namespace = mesaBridge, js_name = onTermResize)]
    fn on_term_resize(callback: &Closure<dyn FnMut(f64, f64)>);
    #[wasm_bindgen(js_namespace = mesaBridge, js_name = termCols)]
    fn term_cols() -> f64;
    #[wasm_bindgen(js_namespace = mesaBridge, js_name = termRows)]
    fn term_rows() -> f64;
}

/// FIFO of decoded control-plane frames received from the daemon.
pub type Inbox = Rc<RefCell<VecDeque<DaemonFrame>>>;

/// Register the one control callback; it is leaked for the page lifetime.
///
/// `ShellSpawned` is handled synchronously inside `port.onmessage` so xterm.js
/// resets, scrolls to bottom, refits and sends `TIOCSWINSZ` strictly before
/// the newly spawned shell's first prompt arrives on the PTY lane.
pub fn install_inbox(inbox: Inbox) {
    let callback = Closure::wrap(Box::new(move |bytes: Uint8Array| {
        let Ok(frame) = decode_daemon_frame(&bytes.to_vec()) else {
            return;
        };
        if let DaemonBody::ShellSpawned(ev) = frame.body {
            js_reset_terminal();
            let (cols, rows) = term_size();
            if cols > 0 && rows > 0 {
                send_body(ClientBody::PtyResize {
                    stream_id: ev.stream_id,
                    cols,
                    rows,
                });
            }
            return;
        }
        inbox.borrow_mut().push_back(frame);
    }) as Box<dyn FnMut(Uint8Array)>);
    on_control(&callback);
    callback.forget();
}

/// Send one client command, stamped with the epoch the WebView adopted.
pub fn send_body(body: ClientBody) {
    let client_epoch = epoch() as u64;
    if client_epoch == 0 {
        return;
    }
    let frame = ClientFrame {
        client_epoch,
        seq: next_seq() as u64,
        body,
    };
    if let Ok(bytes) = encode_client_frame(&frame) {
        send(&bytes);
    }
}

/// Wire xterm.js keystrokes and grid resizes to the shell's PTY lane.
///
/// Both callbacks send straight through `send_body` instead of waiting for the
/// 33 ms coalescing loop, keeping keystroke latency low. Like the inbox
/// callback, the two closures are leaked for the page lifetime.
pub fn install_terminal_callbacks() {
    let input = Closure::wrap(Box::new(move |bytes: Uint8Array| {
        send_body(ClientBody::PtyInput {
            stream_id: SHELL_STREAM_ID,
            data: bytes.to_vec(),
        });
    }) as Box<dyn FnMut(Uint8Array)>);
    on_term_input(&input);
    input.forget();

    let resize = Closure::wrap(Box::new(move |c: f64, r: f64| {
        send_body(ClientBody::PtyResize {
            stream_id: SHELL_STREAM_ID,
            cols: c as u16,
            rows: r as u16,
        });
    }) as Box<dyn FnMut(f64, f64)>);
    on_term_resize(&resize);
    resize.forget();
}

/// Current xterm.js grid size in columns and rows.
pub fn term_size() -> (u16, u16) {
    (term_cols() as u16, term_rows() as u16)
}

/// Send one command line (with a trailing newline) into the shell PTY.
pub fn send_shell_line(line: &str) {
    let mut data = line.as_bytes().to_vec();
    data.push(b'\n');
    send_body(ClientBody::PtyInput {
        stream_id: SHELL_STREAM_ID,
        data,
    });
}

/// Attach the lazily-created xterm instance to its DOM host.
pub fn attach_terminal(id: &str) {
    js_attach_terminal(id);
}

/// Refit the terminal after the Terminal view becomes visible.
pub fn fit_terminal() {
    js_fit_terminal();
}

/// localStorage key holding the last selected stress view.
const VIEW_PREF_KEY: &str = "mesa.view";

/// Restore the selected tab after a renderer crash reloads the page.
pub fn load_view_pref() -> Option<String> {
    load_pref(VIEW_PREF_KEY)
}

/// Persist the selected tab so a renderer crash reload restores it.
pub fn save_view_pref(v: &str) {
    save_pref(VIEW_PREF_KEY, v);
}

/// Record whether the chat viewport is currently pinned to the bottom.
pub fn stick_chat_bottom(id: &str) {
    js_stick_chat_bottom(id);
}

/// Counters sampled from the JS rAF loop.
#[derive(Debug, Clone, Copy, Default)]
pub struct WebMetrics {
    pub fps: f64,
    pub msg_per_sec: f64,
    pub pty_bytes_per_sec: f64,
    pub dropped_stale: u64,
    pub epoch: u64,
}

/// Read one consistent snapshot of the JS-side counters.
pub fn web_metrics() -> WebMetrics {
    WebMetrics {
        fps: fps(),
        msg_per_sec: msg_per_sec(),
        pty_bytes_per_sec: pty_bytes_per_sec(),
        dropped_stale: dropped_stale() as u64,
        epoch: epoch() as u64,
    }
}
