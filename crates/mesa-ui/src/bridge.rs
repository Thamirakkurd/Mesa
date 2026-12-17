//! Thin wasm-bindgen shims over the plain JS transport bridge.
//!
//! The bridge owns the `MessagePort`, the terminal and the rAF metrics loop;
//! this module only exchanges binary frames and reads counters.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use js_sys::{Promise, Uint32Array, Uint8Array};
use mesa_proto::{
    decode_daemon_frame, encode_client_frame, AppearanceMode, ClientBody, ClientFrame, DaemonBody,
    DaemonFrame, FramePacingJsSamples, SHELL_STREAM_ID,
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
    #[wasm_bindgen(js_namespace = mesaBridge, js_name = copyText)]
    fn js_copy_text(text: &str) -> Promise;
    #[wasm_bindgen(js_namespace = mesaBridge, js_name = focusSelectable)]
    fn js_focus_selectable(id: &str) -> bool;
    #[wasm_bindgen(js_namespace = mesaBridge, js_name = selectAllIn)]
    fn js_select_all_in(id: &str) -> bool;
    #[wasm_bindgen(js_namespace = mesaBridge, js_name = haptic)]
    fn js_haptic(kind: &str);
    #[wasm_bindgen(js_namespace = mesaBridge, js_name = chatAfterRender)]
    fn js_chat_after_render(id: &str);
    #[wasm_bindgen(js_namespace = mesaBridge, js_name = scrollChatToBottom)]
    fn js_scroll_chat_to_bottom(id: &str);
    #[wasm_bindgen(js_namespace = mesaBridge, js_name = scrollToMessage)]
    fn js_scroll_to_message(id: &str) -> bool;
    #[wasm_bindgen(js_namespace = mesaBridge, js_name = termKey)]
    fn js_term_key(name: &str);
    #[wasm_bindgen(js_namespace = mesaBridge, js_name = toggleCtrl)]
    fn js_toggle_ctrl() -> bool;
    #[wasm_bindgen(js_namespace = mesaBridge, js_name = focusTerminal)]
    fn js_focus_terminal();
    #[wasm_bindgen(js_namespace = mesaBridge, js_name = autosizeTextarea)]
    fn js_autosize_textarea(id: &str);
    #[wasm_bindgen(js_namespace = mesaBridge, js_name = loadPref)]
    fn load_pref(key: &str) -> Option<String>;
    #[wasm_bindgen(js_namespace = mesaBridge, js_name = savePref)]
    fn save_pref(key: &str, value: &str);
    #[wasm_bindgen(js_namespace = mesaBridge, js_name = setAppearance)]
    fn js_set_appearance(mode: &str);
    #[wasm_bindgen(js_namespace = mesaBridge, js_name = setMotion)]
    fn js_set_motion(mode: &str);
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
    #[wasm_bindgen(js_namespace = mesaBridge, js_name = nextFrame)]
    fn js_next_frame() -> Promise;
    #[wasm_bindgen(js_namespace = mesaBridge, js_name = commitBegin)]
    fn js_commit_begin();
    #[wasm_bindgen(js_namespace = mesaBridge, js_name = commitEnd)]
    fn js_commit_end();
    #[wasm_bindgen(js_namespace = mesaBridge, js_name = perfBegin)]
    fn js_perf_begin();
    #[wasm_bindgen(js_namespace = mesaBridge, js_name = perfTake)]
    fn perf_take(kind: &str) -> Uint32Array;
    #[wasm_bindgen(js_namespace = mesaBridge, js_name = perfEnd)]
    fn js_perf_end();
}

/// FIFO of decoded control-plane frames received from the daemon.
pub type Inbox = Rc<RefCell<VecDeque<DaemonFrame>>>;

/// Page effects a daemon control frame can trigger. The trait keeps the epoch
/// rules in [`route_control_frame`] testable on the host with a recording sink.
pub trait ControlEffects {
    /// The client epoch the WebView currently holds.
    fn current_epoch(&self) -> u64;
    /// Reset xterm.js and scroll it to the bottom for a freshly spawned shell.
    fn reset_terminal(&mut self);
    /// Current xterm.js grid size; `(0, 0)` before the terminal is attached.
    fn terminal_size(&self) -> (u16, u16);
    /// Send `PtyResize` for the shell's stream, stamped with the current epoch.
    fn send_pty_resize(&mut self, stream_id: u32, cols: u16, rows: u16);
}

/// Route one decoded control frame.
///
/// A frame from any epoch but the current one is dropped before it can reset
/// the terminal, resize the PTY or reach the inbox. A current `ShellSpawned` is
/// handled here, synchronously, and never queued, so xterm.js resets and sends
/// its resize before the shell's first prompt arrives on the PTY lane.
pub fn route_control_frame(
    frame: DaemonFrame,
    effects: &mut impl ControlEffects,
    inbox: &mut VecDeque<DaemonFrame>,
) {
    if frame.client_epoch != effects.current_epoch() {
        return;
    }
    if let DaemonBody::ShellSpawned(ev) = frame.body {
        effects.reset_terminal();
        let (cols, rows) = effects.terminal_size();
        if cols > 0 && rows > 0 {
            effects.send_pty_resize(ev.stream_id, cols, rows);
        }
        return;
    }
    inbox.push_back(frame);
}

/// Drain every queued frame stamped with `current`, in arrival order, and drop
/// the rest. Frames from an older connection never reach `apply_frame`.
pub fn drain_current(queue: &mut VecDeque<DaemonFrame>, current: u64) -> Vec<DaemonFrame> {
    queue
        .drain(..)
        .filter(|frame| frame.client_epoch == current)
        .collect()
}

/// The client epoch the JS bridge holds right now.
fn bridge_epoch() -> u64 {
    epoch() as u64
}

/// The page-backed effects of [`route_control_frame`].
struct PageEffects;

impl ControlEffects for PageEffects {
    fn current_epoch(&self) -> u64 {
        bridge_epoch()
    }

    fn reset_terminal(&mut self) {
        js_reset_terminal();
    }

    fn terminal_size(&self) -> (u16, u16) {
        term_size()
    }

    fn send_pty_resize(&mut self, stream_id: u32, cols: u16, rows: u16) {
        send_body(ClientBody::PtyResize {
            stream_id,
            cols,
            rows,
        });
    }
}

/// Take the frames queued for this animation frame, keeping only those of the
/// epoch the bridge holds now. The bridge is asked only when something is
/// queued, so an idle animation frame makes no call into JS.
pub fn take_current_batch(inbox: &Inbox) -> Vec<DaemonFrame> {
    let mut queue = inbox.borrow_mut();
    if queue.is_empty() {
        return Vec::new();
    }
    drain_current(&mut queue, bridge_epoch())
}

/// Register the one control callback; it is leaked for the page lifetime.
///
/// Stale frames are rejected here, before any `ShellSpawned` effect or inbox
/// insertion. A frame that arrives for a current epoch is routed as usual.
pub fn install_inbox(inbox: Inbox) {
    let callback = Closure::wrap(Box::new(move |bytes: Uint8Array| {
        let Ok(frame) = decode_daemon_frame(&bytes.to_vec()) else {
            return;
        };
        let mut queue = inbox.borrow_mut();
        route_control_frame(frame, &mut PageEffects, &mut queue);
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
/// animation-frame coalescing loop, keeping keystroke latency low. Like the inbox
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

/// One haptic tick: `long` (long-press buzz), `confirm`, or a light tap.
pub fn haptic(kind: &str) {
    js_haptic(kind);
}

/// Copy plain text through the browser clipboard bridge and report whether
/// it really reached the clipboard (`false` on denial, rejection or a
/// failed fallback). One clipboard write per call.
pub async fn copy_text_checked(text: &str) -> bool {
    let promise = js_copy_text(text);
    wasm_bindgen_futures::JsFuture::from(promise)
        .await
        .ok()
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
}

/// Copy plain text for callers that have no feedback surface of their own.
pub fn copy_text(text: &str) {
    let text = text.to_owned();
    wasm_bindgen_futures::spawn_local(async move {
        let _ = copy_text_checked(&text).await;
    });
}

/// Focus the isolated Select text control so Android's native selection
/// handles act on it (it is read-only, so no keyboard opens).
pub fn focus_selectable(id: &str) -> bool {
    js_focus_selectable(id)
}

/// Select all text inside one read-only control, and nowhere else.
pub fn select_all_in(id: &str) -> bool {
    js_select_all_in(id)
}

/// Install/refresh the chat scroller listener and pin it when appropriate.
pub fn chat_after_render(id: &str) {
    js_chat_after_render(id);
}

/// Pin a chat scroller and jump it to the newest message.
#[allow(dead_code)]
pub fn scroll_chat_to_bottom(id: &str) {
    js_scroll_chat_to_bottom(id);
}

/// Scroll one message row (DOM id `msg-<message_id>`) into view.
/// Returns false while the row has not rendered yet (paging in flight).
pub fn scroll_to_message(element_id: &str) -> bool {
    js_scroll_to_message(element_id)
}

/// Send one accessory-key sequence into the shell PTY.
#[allow(dead_code)]
pub fn term_key(name: &str) {
    js_term_key(name);
}

/// Arm or disarm the Ctrl modifier; returns the new armed state.
#[allow(dead_code)]
pub fn toggle_ctrl() -> bool {
    js_toggle_ctrl()
}

/// Give xterm.js keyboard focus after using a mobile accessory key.
#[allow(dead_code)]
pub fn focus_terminal() {
    js_focus_terminal();
}

/// Grow a composer textarea to fit its content, capped by the bridge.
#[allow(dead_code)]
pub fn autosize_textarea(id: &str) {
    js_autosize_textarea(id);
}

/// Read a non-secret preference from localStorage.
pub fn pref(key: &str) -> Option<String> {
    load_pref(key)
}

/// Write a non-secret preference to localStorage.
pub fn set_pref(key: &str, value: &str) {
    save_pref(key, value);
}

/// Apply the Dark/Light/System palette in the WebView.
///
/// The JS bridge writes `data-theme` on `<html>` and (in `system` mode) follows
/// `prefers-color-scheme`; the daemon mirrors the choice onto the host's
/// transparent system bars.
pub fn apply_appearance(mode: AppearanceMode) {
    js_set_appearance(mode.as_str());
}

/// Turn Mesa's own paper motion off (`reduced`) or on (`full`); remembered by
/// the JS bridge and applied before first paint on the next launch.
pub fn set_motion(reduced: bool) {
    js_set_motion(if reduced { "reduced" } else { "full" });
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

/// Resolve on the next animation frame (250 ms fallback when hidden).
pub async fn next_frame() {
    let _ = wasm_bindgen_futures::JsFuture::from(js_next_frame()).await;
}

/// Mark the start of one rAF-batched Rust commit (perf capture).
pub fn commit_begin() {
    js_commit_begin();
}

/// Mark the end of one rAF-batched Rust commit (perf capture).
pub fn commit_end() {
    js_commit_end();
}

/// Arm the JS perf capture (self-test frame flood window).
pub fn perf_begin() {
    js_perf_begin();
}

/// Drain the JS perf capture and disarm it.
pub fn perf_report() -> FramePacingJsSamples {
    let samples = FramePacingJsSamples {
        handler_us: perf_take("handler").to_vec(),
        commit_us: perf_take("commit").to_vec(),
        raf_us: perf_take("raf").to_vec(),
    };
    js_perf_end();
    samples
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

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use mesa_proto::{ChatDeltaBatch, DaemonBody, DaemonFrame, ShellSpawned, StateSnapshot};

    use super::{drain_current, route_control_frame, ControlEffects};

    /// Records the page effects instead of touching the WebView.
    struct Recorder {
        epoch: u64,
        size: (u16, u16),
        resets: usize,
        resizes: Vec<(u32, u16, u16)>,
    }

    impl Recorder {
        fn at(epoch: u64, size: (u16, u16)) -> Self {
            Self {
                epoch,
                size,
                resets: 0,
                resizes: Vec::new(),
            }
        }
    }

    impl ControlEffects for Recorder {
        fn current_epoch(&self) -> u64 {
            self.epoch
        }

        fn reset_terminal(&mut self) {
            self.resets += 1;
        }

        fn terminal_size(&self) -> (u16, u16) {
            self.size
        }

        fn send_pty_resize(&mut self, stream_id: u32, cols: u16, rows: u16) {
            self.resizes.push((stream_id, cols, rows));
        }
    }

    fn frame(client_epoch: u64, seq: u64, body: DaemonBody) -> DaemonFrame {
        DaemonFrame {
            client_epoch,
            seq,
            body,
        }
    }

    fn shell_spawned(client_epoch: u64) -> DaemonFrame {
        let body = DaemonBody::ShellSpawned(ShellSpawned {
            stream_id: 3,
            generation: 9,
            pid: 42,
        });
        frame(client_epoch, 1, body)
    }

    fn snapshot(client_epoch: u64, seq: u64) -> DaemonFrame {
        let body = DaemonBody::StateSnapshot(StateSnapshot { runs: Vec::new() });
        frame(client_epoch, seq, body)
    }

    fn delta(client_epoch: u64, seq: u64, text: &str) -> DaemonFrame {
        let body = DaemonBody::ChatDeltaBatch(ChatDeltaBatch {
            run_id: 1,
            first_token: 0,
            token_count: 1,
            text: text.to_owned(),
            sent_at_ms: 0,
        });
        frame(client_epoch, seq, body)
    }

    fn seqs<'a>(frames: impl Iterator<Item = &'a DaemonFrame>) -> Vec<u64> {
        frames.map(|frame| frame.seq).collect()
    }

    #[test]
    fn stale_shell_spawned_resets_and_resizes_nothing() {
        let mut effects = Recorder::at(8, (80, 24));
        let mut inbox = VecDeque::new();
        route_control_frame(shell_spawned(7), &mut effects, &mut inbox);
        assert_eq!(effects.resets, 0);
        assert!(effects.resizes.is_empty());
        assert!(inbox.is_empty());
    }

    #[test]
    fn current_shell_spawned_resets_and_resizes_once_and_skips_the_inbox() {
        let mut effects = Recorder::at(8, (80, 24));
        let mut inbox = VecDeque::new();
        route_control_frame(shell_spawned(8), &mut effects, &mut inbox);
        assert_eq!(effects.resets, 1);
        assert_eq!(effects.resizes, vec![(3, 80, 24)]);
        assert!(inbox.is_empty());
    }

    #[test]
    fn shell_spawned_without_a_terminal_size_resets_but_never_resizes() {
        let mut effects = Recorder::at(8, (0, 0));
        let mut inbox = VecDeque::new();
        route_control_frame(shell_spawned(8), &mut effects, &mut inbox);
        assert_eq!(effects.resets, 1);
        assert!(effects.resizes.is_empty());
    }

    #[test]
    fn stale_control_frames_never_enter_the_inbox() {
        let mut effects = Recorder::at(8, (80, 24));
        let mut inbox = VecDeque::new();
        route_control_frame(snapshot(7, 1), &mut effects, &mut inbox);
        route_control_frame(snapshot(8, 2), &mut effects, &mut inbox);
        route_control_frame(delta(8, 3, "more"), &mut effects, &mut inbox);
        assert_eq!(seqs(inbox.iter()), vec![2, 3]);
    }

    #[test]
    fn stale_queued_update_is_discarded_before_drain() {
        let mut queue = VecDeque::new();
        queue.push_back(delta(7, 1, "old"));
        queue.push_back(snapshot(8, 2));
        queue.push_back(delta(8, 3, "new"));
        let batch = drain_current(&mut queue, 8);
        assert!(queue.is_empty());
        assert_eq!(seqs(batch.iter()), vec![2, 3]);
    }

    #[test]
    fn current_snapshot_then_delta_drain_in_arrival_order() {
        let mut queue = VecDeque::new();
        queue.push_back(snapshot(8, 1));
        queue.push_back(delta(8, 2, "a"));
        queue.push_back(delta(8, 3, "b"));
        let batch = drain_current(&mut queue, 8);
        assert!(matches!(batch[0].body, DaemonBody::StateSnapshot(_)));
        assert!(matches!(batch[1].body, DaemonBody::ChatDeltaBatch(_)));
        assert_eq!(seqs(batch.iter()), vec![1, 2, 3]);
    }
}
