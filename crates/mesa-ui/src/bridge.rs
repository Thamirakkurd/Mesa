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
    DaemonFrame, FramePacingJsSamples, MadePiece, SHELL_STREAM_ID,
};
use wasm_bindgen::prelude::*;

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = mesaScene, js_name = art)]
    fn js_scene_art(name: &str, view: &str) -> String;
    #[wasm_bindgen(js_namespace = mesaScene, js_name = tint)]
    fn js_scene_tint(name: &str) -> String;
    #[wasm_bindgen(js_namespace = mesaScene, js_name = nearest)]
    fn js_scene_nearest() -> String;
    #[wasm_bindgen(js_namespace = mesaScene, js_name = choice)]
    fn js_scene_choice() -> String;
    #[wasm_bindgen(js_namespace = mesaScene, js_name = setScene)]
    fn js_set_scene(name: &str);
    #[wasm_bindgen(js_namespace = mesaScene, js_name = blur)]
    fn js_blur() -> bool;
    #[wasm_bindgen(js_namespace = mesaScene, js_name = setBlur)]
    fn js_set_blur(on: bool);
    #[wasm_bindgen(js_namespace = mesaLive, js_name = stage)]
    fn js_live_stage(id: &str, code: &str);
    #[wasm_bindgen(js_namespace = mesaLive, js_name = unstage)]
    fn js_live_unstage();
    #[wasm_bindgen(js_namespace = mesaDraft, js_name = show)]
    fn js_draft_show(
        id: &str,
        page: &str,
        calls: Vec<String>,
        styles: &str,
        scripts: Option<Vec<String>>,
    );
    #[wasm_bindgen(js_namespace = mesaDraft, js_name = isDark)]
    fn js_is_dark() -> bool;
    #[wasm_bindgen(js_namespace = mesaDraft, js_name = stop)]
    fn js_draft_stop();
    #[wasm_bindgen(js_namespace = mesaMade, js_name = take)]
    fn js_made_take(path: &str, mime: &str, size: f64, stamp: f64, at: f64, bytes: Uint8Array);
    #[wasm_bindgen(js_namespace = mesaMade, js_name = url)]
    fn js_made_url(path: &str) -> String;
    #[wasm_bindgen(js_namespace = mesaMade, js_name = open)]
    fn js_made_open(path: &str);
    #[wasm_bindgen(js_name = mesaPicture)]
    fn js_picture_view(id: &str);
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
    #[wasm_bindgen(js_namespace = mesaBridge, js_name = showStart)]
    fn js_show_start(id: &str);
    #[wasm_bindgen(js_namespace = mesaBridge, js_name = followEnd)]
    fn js_follow_end(id: &str, always: bool);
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

thread_local! {
    /// What was sent before the daemon answered for the first time.
    static EARLY: RefCell<Vec<ClientBody>> = const { RefCell::new(Vec::new()) };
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
        for body in EARLY.take() {
            send_body(body);
        }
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
        // The terminal sends its size again on its own. Anything else must not be lost.
        if !matches!(
            body,
            ClientBody::PtyInput { .. } | ClientBody::PtyResize { .. }
        ) {
            EARLY.with_borrow_mut(|early| early.push(body));
        }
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
    type_in_shell(&format!("{line}\n"));
}

/// Type into the shell PTY. The user presses Enter.
pub fn type_in_shell(text: &str) {
    let data = text.as_bytes().to_vec();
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

/// Run a live block in the element `id`, in the place of the one before it.
pub fn live_stage(id: &str, code: &str) {
    js_live_stage(id, code);
}

/// Stop the live block that has the whole screen.
pub fn live_unstage() {
    js_live_unstage();
}

/// Whether Mesa is in its dark look now.
pub fn is_dark() -> bool {
    js_is_dark()
}

/// Show a new drawing of an app in the element `id`.
pub fn draft_show(id: &str, page: mesa_proto::DraftPage) {
    let look = page.look.map(|look| (look.styles, look.scripts));
    let (styles, scripts) = look.unzip();
    let styles = styles.unwrap_or_default();
    js_draft_show(id, &page.html, page.calls, &styles, scripts);
}

/// Take the drawing away.
pub fn draft_stop() {
    js_draft_stop();
}

/// Hand a piece of a file to the page, which shows it when it is whole.
pub fn made_piece(piece: &MadePiece) {
    js_made_take(
        &piece.path,
        &piece.mime,
        piece.size as f64,
        piece.stamp as f64,
        piece.at as f64,
        Uint8Array::from(piece.bytes.as_slice()),
    );
}

/// The address, only in this page, of a file that is shown already.
pub fn made_url(path: &str) -> String {
    js_made_url(path)
}

/// Open a file of the phone in the way that fits it.
pub fn open_made(path: &str) {
    js_made_open(path);
}

/// Let two fingers zoom the picture in the element `id`, and a pull down close it.
pub fn picture_view(id: &str) {
    js_picture_view(id);
}

/// Pin a chat scroller and glide to the newest message.
pub fn scroll_chat_to_bottom(id: &str) {
    js_scroll_chat_to_bottom(id);
}

/// Scroll one message row (DOM id `msg-<message_id>`) into view.
/// Returns false while the row has not rendered yet (paging in flight).
pub fn scroll_to_message(element_id: &str) -> bool {
    js_scroll_to_message(element_id)
}

/// After the next render, scroll up to the beginning of an element if that is out of sight.
pub fn show_start(element_id: &str) {
    js_show_start(element_id);
}

/// After the next render, keep the end of a list in sight if it was in sight before.
/// `always`: show it in any case, as when the list has just been opened.
pub fn follow_end(element_id: &str, always: bool) {
    js_follow_end(element_id, always);
}

/// Send one accessory-key sequence into the shell PTY.
pub fn term_key(name: &str) {
    js_term_key(name);
}

/// Arm or disarm the Ctrl modifier; returns the new armed state.
pub fn toggle_ctrl() -> bool {
    js_toggle_ctrl()
}

/// Give xterm.js keyboard focus after using a mobile accessory key.
pub fn focus_terminal() {
    js_focus_terminal();
}

/// Grow a composer textarea to fit its content, capped by the bridge.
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

/// The drawing of a landscape as SVG markup, `""` for the one in use. `view` cuts out a part
/// of its 400 by 860 units. The markup is made of fixed shapes; no user text is in it.
pub fn scene_art(name: &str, view: &str) -> String {
    js_scene_art(name, view)
}

/// The colours of one landscape as an inline style.
pub fn scene_tint(name: &str) -> String {
    js_scene_tint(name)
}

/// The landscape that fits the phone's wallpaper best.
pub fn scene_nearest() -> String {
    js_scene_nearest()
}

/// The chosen landscape, or `wallpaper` when Mesa follows the phone.
pub fn scene_choice() -> String {
    js_scene_choice()
}

pub fn set_scene(name: &str) {
    js_set_scene(name);
}

/// Whether panels blur what is behind them.
pub fn blur() -> bool {
    js_blur()
}

pub fn set_blur(on: bool) {
    js_set_blur(on);
}

/// Turn Mesa's own movement off (`reduced`) or on (`full`); remembered by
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
