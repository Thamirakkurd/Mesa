//! Persistent Shizuku `app_process` driver client (`com.thamir.mesa.driver.Main`).
//!
//! Launches Mesa's thin Android OS primitive helper once per session over
//! Shizuku (`app_process /system/bin com.thamir.mesa.driver.Main <port>`) and
//! talks to it over an authenticated ephemeral `127.0.0.1` TCP socket:
//! - ~13 ms live `UiAutomation` tree reads (`TREE`)
//! - Event-driven `AccessibilityEvent` screen-change waits (`WAIT_CHANGE`)
//! - <5 ms direct `InputEvent` tap / double-tap / swipe / key injection
//! - ~5 ms full-Unicode `ACTION_SET_TEXT` / clipboard text injection (`SET_TEXT`)
//! - Change-gated `UiAutomation.takeScreenshot()` JPEG frames (`FRAME`)
//!
//! When the driver is unavailable (e.g. Shizuku disconnected or OEM restriction),
//! every caller falls back seamlessly to Mesa's existing `rish` commands.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use crate::assistant::capture::constant_time_eq;
use crate::pilot::bridge::mint_bridge_token;
use crate::pilot::rish::RishRunner;
use crate::pilot::ui_tree::{self, UiElement};

/// Wait for `app_process` to boot and connect back on loopback.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(6);
/// Per-RPC deadline for normal driver commands (`TREE`, `TAP`, `SET_TEXT`, `FRAME`).
const RPC_TIMEOUT: Duration = Duration::from_secs(4);
/// Maximum binary JPEG frame accepted from the driver (8 MiB).
const MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;
/// Backoff after a failed launch attempt so callers fall back immediately to `rish`.
const LAUNCH_BACKOFF: Duration = Duration::from_secs(20);

/// Parsed result of one `TREE` command from `mesa-driver`.
#[derive(Debug, Clone)]
pub struct DriverTree {
    pub ui_version: u64,
    pub activity: String,
    pub width: i32,
    pub height: i32,
    pub elements: Vec<UiElement>,
}

/// Result of one change-gated `FRAME` command from `mesa-driver`.
#[derive(Debug, Clone)]
pub enum DriverFrame {
    Unchanged {
        ui_version: u64,
    },
    Changed {
        ui_version: u64,
        width: u32,
        height: u32,
        jpeg: Vec<u8>,
    },
}

/// Live authenticated socket connection to `com.thamir.mesa.driver.Main`.
struct DriverConn {
    reader: BufReader<OwnedReadHalf>,
    writer: OwnedWriteHalf,
    /// Keeps the background `rish` spawn task alive until shutdown.
    _launch_cancel: CancellationToken,
}

impl DriverConn {
    fn from_stream(stream: TcpStream, launch_cancel: CancellationToken) -> Self {
        let _ = stream.set_nodelay(true);
        let (read_half, write_half) = stream.into_split();
        Self {
            reader: BufReader::new(read_half),
            writer: write_half,
            _launch_cancel: launch_cancel,
        }
    }

    async fn send_line(&mut self, line: &str) -> Result<(), String> {
        let mut payload = String::with_capacity(line.len() + 1);
        payload.push_str(line);
        payload.push('\n');
        self.writer
            .write_all(payload.as_bytes())
            .await
            .map_err(|err| format!("driver write failed: {err}"))?;
        self.writer
            .flush()
            .await
            .map_err(|err| format!("driver flush failed: {err}"))
    }

    async fn read_line(&mut self, deadline: Duration) -> Result<String, String> {
        let mut line = String::new();
        let n = timeout(deadline, self.reader.read_line(&mut line))
            .await
            .map_err(|_| "driver response timed out".to_owned())?
            .map_err(|err| format!("driver read failed: {err}"))?;
        if n == 0 {
            return Err("driver closed connection".to_owned());
        }
        Ok(line.trim_end_matches(['\r', '\n']).to_owned())
    }

    async fn read_exact(&mut self, len: usize, deadline: Duration) -> Result<Vec<u8>, String> {
        if len > MAX_FRAME_BYTES {
            return Err(format!("driver frame too large ({len} bytes)"));
        }
        let mut buf = vec![0u8; len];
        timeout(deadline, self.reader.read_exact(&mut buf))
            .await
            .map_err(|_| "driver frame payload timed out".to_owned())?
            .map_err(|err| format!("driver frame read failed: {err}"))?;
        Ok(buf)
    }

    async fn shutdown(mut self) {
        let _ = timeout(Duration::from_millis(250), self.send_line("QUIT")).await;
        let _ = self.writer.shutdown().await;
        self._launch_cancel.cancel();
    }
}

/// Persistent client for `com.thamir.mesa.driver.Main`.
pub struct DriverClient {
    runner: Arc<dyn RishRunner>,
    app_id: std::sync::Mutex<String>,
    conn: Mutex<Option<DriverConn>>,
    last_version: AtomicU64,
    /// Set to `true` only when a live connection is currently open.
    connected: AtomicBool,
    failed_at: std::sync::Mutex<Option<Instant>>,
}

impl DriverClient {
    pub fn new(runner: Arc<dyn RishRunner>, app_id: impl Into<String>) -> Self {
        Self {
            runner,
            app_id: std::sync::Mutex::new(app_id.into()),
            conn: Mutex::new(None),
            last_version: AtomicU64::new(0),
            connected: AtomicBool::new(false),
            failed_at: std::sync::Mutex::new(None),
        }
    }

    /// Build a driver client pre-attached to an existing stream (used by tests).
    #[cfg(test)]
    pub(crate) fn from_connected_stream(runner: Arc<dyn RishRunner>, stream: TcpStream) -> Self {
        let client = Self::new(runner, "com.thamir.mesa");
        let conn = DriverConn::from_stream(stream, CancellationToken::new());
        *client.conn.try_lock().expect("fresh lock") = Some(conn);
        client.connected.store(true, Ordering::Release);
        client
    }

    pub fn set_app_id(&self, app_id: String) {
        if !app_id.trim().is_empty() {
            *self
                .app_id
                .lock()
                .unwrap_or_else(|poison| poison.into_inner()) = app_id;
        }
    }

    /// Whether a warm driver connection is currently active.
    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Acquire)
    }

    /// Latest `AccessibilityEvent` version observed from the driver.
    pub fn last_ui_version(&self) -> u64 {
        self.last_version.load(Ordering::Acquire)
    }

    /// Disconnect and stop the `app_process` helper cleanly.
    pub async fn stop(&self) {
        self.connected.store(false, Ordering::Release);
        let existing = self.conn.lock().await.take();
        if let Some(conn) = existing {
            conn.shutdown().await;
        }
    }

    /// Clear launch failure backoff (e.g. after Shizuku reconnects).
    pub fn reset_backoff(&self) {
        *self
            .failed_at
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = None;
    }

    /// Best-effort non-blocking background warmup so Assistant/Pilot actions
    /// never block on a cold `app_process` handshake.
    pub fn prewarm(self: &Arc<Self>) {
        if self.is_connected() {
            return;
        }
        let drv = Arc::clone(self);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let mut guard = drv.conn.lock().await;
                if let Err(err) = drv.ensure_connected(&mut guard).await {
                    log::debug!("mesa-driver background warm-up skipped: {err}");
                }
            });
        }
    }

    /// Build the Shizuku shell command launching `com.thamir.mesa.driver.Main`.
    ///
    /// Uses Mesa's own installed `base.apk` (`pm path <app_id>`) so Android 14+
    /// read-only DEX checks always pass with zero `/data/local/tmp` staging.
    /// Token is passed through `MESA_DRIVER_TOKEN` env, never in argv.
    pub fn launch_command(app_id: &str, port: u16, token: &str) -> String {
        format!(
            "APK=\"$(pm path {app_id} | head -n1 | cut -d: -f2 | tr -d '\\r')\"; \
             [ -n \"$APK\" ] || exit 12; \
             MESA_DRIVER_TOKEN='{token}' CLASSPATH=\"$APK\" \
             nohup app_process /system/bin com.thamir.mesa.driver.Main {port} >/dev/null 2>&1 &"
        )
    }

    async fn ensure_connected<'a>(
        &'a self,
        guard: &'a mut Option<DriverConn>,
    ) -> Result<&'a mut DriverConn, String> {
        if guard.is_some() {
            return Ok(guard.as_mut().expect("checked"));
        }
        {
            let failed = self
                .failed_at
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if let Some(at) = *failed {
                if at.elapsed() < LAUNCH_BACKOFF {
                    return Err("mesa-driver launch cooling down".to_owned());
                }
            }
        }
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .map_err(|err| format!("driver bind failed: {err}"))?;
        let port = listener
            .local_addr()
            .map_err(|err| format!("driver addr failed: {err}"))?
            .port();
        let token = mint_bridge_token();
        let app_id = self
            .app_id
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        let cmd = Self::launch_command(&app_id, port, &token);
        let launch_cancel = CancellationToken::new();
        let runner = self.runner.clone();
        let cancel_clone = launch_cancel.clone();
        tokio::spawn(async move {
            let _ = runner.run_shell(&cmd, &cancel_clone).await;
        });
        match accept_driver(listener, &token, HANDSHAKE_TIMEOUT).await {
            Ok(stream) => {
                *self
                    .failed_at
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner()) = None;
                self.connected.store(true, Ordering::Release);
                *guard = Some(DriverConn::from_stream(stream, launch_cancel));
                Ok(guard.as_mut().expect("inserted"))
            }
            Err(err) => {
                launch_cancel.cancel();
                self.connected.store(false, Ordering::Release);
                *self
                    .failed_at
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner()) = Some(Instant::now());
                Err(err)
            }
        }
    }

    fn drop_dead(&self, guard: &mut Option<DriverConn>) {
        self.connected.store(false, Ordering::Release);
        if let Some(conn) = guard.take() {
            conn._launch_cancel.cancel();
        }
    }

    fn record_version(&self, v: u64) {
        if v > 0 {
            self.last_version.fetch_max(v, Ordering::AcqRel);
        }
    }

    async fn simple_cmd(&self, line: &str) -> Result<u64, String> {
        let mut guard = self.conn.lock().await;
        let conn = self.ensure_connected(&mut guard).await?;
        let reply = match conn.send_line(line).await {
            Ok(()) => conn.read_line(RPC_TIMEOUT).await,
            Err(err) => Err(err),
        };
        let reply = match reply {
            Ok(reply) => reply,
            Err(err) => {
                self.drop_dead(&mut guard);
                return Err(err);
            }
        };
        if let Some(rest) = reply.strip_prefix("OK") {
            let v = rest.trim().parse::<u64>().unwrap_or(0);
            self.record_version(v);
            Ok(v)
        } else if let Some(msg) = reply.strip_prefix("ERR ") {
            Err(msg.to_owned())
        } else {
            self.drop_dead(&mut guard);
            Err(format!("unexpected driver reply: {reply}"))
        }
    }

    /// Fast ~13 ms `UiAutomation` tree read.
    pub async fn ui_tree(&self, display_id: Option<u32>) -> Result<DriverTree, String> {
        let cmd = match display_id {
            Some(id) => format!("TREE {id}"),
            None => "TREE 0".to_owned(),
        };
        let mut guard = self.conn.lock().await;
        let conn = self.ensure_connected(&mut guard).await?;
        let reply = match conn.send_line(&cmd).await {
            Ok(()) => conn.read_line(RPC_TIMEOUT).await,
            Err(err) => Err(err),
        };
        let reply = match reply {
            Ok(reply) => reply,
            Err(err) => {
                self.drop_dead(&mut guard);
                return Err(err);
            }
        };
        if let Some(json) = reply.strip_prefix("TREE ") {
            let tree = parse_driver_tree_json(json)?;
            self.record_version(tree.ui_version);
            Ok(tree)
        } else if let Some(msg) = reply.strip_prefix("ERR ") {
            Err(msg.to_owned())
        } else {
            self.drop_dead(&mut guard);
            Err(format!("unexpected TREE reply: {reply}"))
        }
    }

    /// Direct <5 ms tap injection.
    pub async fn tap(&self, x: i32, y: i32, display_id: Option<u32>) -> Result<u64, String> {
        let d = display_id.unwrap_or(0);
        self.simple_cmd(&format!("TAP {x} {y} {d}")).await
    }

    /// Direct double-tap injection.
    pub async fn double_tap(&self, x: i32, y: i32, display_id: Option<u32>) -> Result<u64, String> {
        let d = display_id.unwrap_or(0);
        self.simple_cmd(&format!("DOUBLE_TAP {x} {y} {d}")).await
    }

    /// Direct interpolated swipe / long-press injection.
    pub async fn swipe(
        &self,
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
        duration_ms: u32,
        display_id: Option<u32>,
    ) -> Result<u64, String> {
        let d = display_id.unwrap_or(0);
        self.simple_cmd(&format!("SWIPE {x1} {y1} {x2} {y2} {duration_ms} {d}"))
            .await
    }

    /// Direct Android keycode injection.
    pub async fn key(&self, key_code: u32, display_id: Option<u32>) -> Result<u64, String> {
        let d = display_id.unwrap_or(0);
        self.simple_cmd(&format!("KEY {key_code} {d}")).await
    }

    /// Direct ~5 ms full-Unicode text injection (`ACTION_SET_TEXT` + clipboard fallback).
    pub async fn set_text(&self, text: &str, display_id: Option<u32>) -> Result<u64, String> {
        let d = display_id.unwrap_or(0);
        let b64 = STANDARD.encode(text.as_bytes());
        self.simple_cmd(&format!("SET_TEXT {b64} {d}")).await
    }

    /// Event-driven wait for the UI tree/window to change after `after_version`.
    ///
    /// Returns `Ok(Some(new_version))` when a change arrived before `timeout_ms`,
    /// or `Ok(None)` when the screen remained unchanged.
    pub async fn wait_change(
        &self,
        after_version: u64,
        timeout_ms: u32,
    ) -> Result<Option<u64>, String> {
        let timeout_ms = timeout_ms.clamp(20, 5_000);
        let cmd = format!("WAIT_CHANGE {after_version} {timeout_ms}");
        let deadline = Duration::from_millis(u64::from(timeout_ms) + 1_500);
        let mut guard = self.conn.lock().await;
        let conn = self.ensure_connected(&mut guard).await?;
        let reply = match conn.send_line(&cmd).await {
            Ok(()) => conn.read_line(deadline).await,
            Err(err) => Err(err),
        };
        let reply = match reply {
            Ok(reply) => reply,
            Err(err) => {
                self.drop_dead(&mut guard);
                return Err(err);
            }
        };
        if let Some(rest) = reply.strip_prefix("CHANGED ") {
            let v = rest.trim().parse::<u64>().unwrap_or(after_version + 1);
            self.record_version(v);
            Ok(Some(v))
        } else if let Some(rest) = reply.strip_prefix("TIMEOUT ") {
            let v = rest.trim().parse::<u64>().unwrap_or(after_version);
            self.record_version(v);
            Ok(None)
        } else if let Some(msg) = reply.strip_prefix("ERR ") {
            Err(msg.to_owned())
        } else {
            self.drop_dead(&mut guard);
            Err(format!("unexpected WAIT_CHANGE reply: {reply}"))
        }
    }

    /// Change-gated JPEG screenshot capture.
    ///
    /// When `after_version > 0` and no accessibility change has happened since,
    /// the driver returns `UNCHANGED` in <1 ms with zero bitmap allocation.
    pub async fn frame(
        &self,
        after_version: u64,
        max_edge: u32,
        quality: u8,
        display_id: Option<u32>,
    ) -> Result<DriverFrame, String> {
        let d = display_id.unwrap_or(0);
        let cmd = format!("FRAME {after_version} {max_edge} {quality} {d}");
        let mut guard = self.conn.lock().await;
        let conn = self.ensure_connected(&mut guard).await?;
        let header = match conn.send_line(&cmd).await {
            Ok(()) => conn.read_line(RPC_TIMEOUT).await,
            Err(err) => Err(err),
        };
        let header = match header {
            Ok(header) => header,
            Err(err) => {
                self.drop_dead(&mut guard);
                return Err(err);
            }
        };
        if let Some(rest) = header.strip_prefix("UNCHANGED ") {
            let v = rest.trim().parse::<u64>().unwrap_or(after_version);
            self.record_version(v);
            return Ok(DriverFrame::Unchanged { ui_version: v });
        }
        if let Some(rest) = header.strip_prefix("FRAME ") {
            let mut parts = rest.split_whitespace();
            let v = parts
                .next()
                .and_then(|s| s.parse::<u64>().ok())
                .ok_or_else(|| "invalid FRAME version".to_owned())?;
            let width = parts
                .next()
                .and_then(|s| s.parse::<u32>().ok())
                .ok_or_else(|| "invalid FRAME width".to_owned())?;
            let height = parts
                .next()
                .and_then(|s| s.parse::<u32>().ok())
                .ok_or_else(|| "invalid FRAME height".to_owned())?;
            let len = parts
                .next()
                .and_then(|s| s.parse::<usize>().ok())
                .ok_or_else(|| "invalid FRAME length".to_owned())?;
            let jpeg = match conn.read_exact(len, RPC_TIMEOUT).await {
                Ok(bytes) => bytes,
                Err(err) => {
                    self.drop_dead(&mut guard);
                    return Err(err);
                }
            };
            self.record_version(v);
            return Ok(DriverFrame::Changed {
                ui_version: v,
                width,
                height,
                jpeg,
            });
        }
        if let Some(msg) = header.strip_prefix("ERR ") {
            return Err(msg.to_owned());
        }
        self.drop_dead(&mut guard);
        Err(format!("unexpected FRAME reply: {header}"))
    }

    /// Create an off-screen Android VirtualDisplay for invisible background automation.
    pub async fn create_virtual_display(
        &self,
        width: u32,
        height: u32,
        dpi: u32,
    ) -> Result<u32, String> {
        let mut guard = self.conn.lock().await;
        let conn = self.ensure_connected(&mut guard).await?;
        let line = format!("VD_CREATE {width} {height} {dpi}");
        let reply = match conn.send_line(&line).await {
            Ok(()) => conn.read_line(RPC_TIMEOUT).await,
            Err(err) => Err(err),
        };
        let reply = match reply {
            Ok(reply) => reply,
            Err(err) => {
                self.drop_dead(&mut guard);
                return Err(err);
            }
        };
        if let Some(rest) = reply.strip_prefix("VD ") {
            let id = rest
                .trim()
                .parse::<u32>()
                .map_err(|_| format!("invalid VD id: {rest}"))?;
            if id == 0 {
                return Err("driver returned display 0 for virtual display".to_owned());
            }
            return Ok(id);
        }
        if let Some(msg) = reply.strip_prefix("ERR ") {
            return Err(msg.to_owned());
        }
        self.drop_dead(&mut guard);
        Err(format!("unexpected VD_CREATE reply: {reply}"))
    }

    /// Release an off-screen VirtualDisplay created by [`Self::create_virtual_display`].
    pub async fn destroy_virtual_display(&self, display_id: u32) -> Result<(), String> {
        if display_id == 0 {
            return Ok(());
        }
        self.simple_cmd(&format!("VD_DESTROY {display_id}"))
            .await
            .map(|_| ())
    }
}

/// Accept one incoming loopback connection from `mesa-driver` and verify its
/// one-shot authentication token in constant time.
pub(crate) async fn accept_driver(
    listener: TcpListener,
    expected_token: &str,
    limit: Duration,
) -> Result<TcpStream, String> {
    let (stream, _) = timeout(limit, listener.accept())
        .await
        .map_err(|_| "mesa-driver handshake timed out".to_owned())?
        .map_err(|err| format!("mesa-driver accept failed: {err}"))?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let n = timeout(Duration::from_secs(2), reader.read_line(&mut line))
        .await
        .map_err(|_| "mesa-driver auth timed out".to_owned())?
        .map_err(|err| format!("mesa-driver auth read failed: {err}"))?;
    if n == 0 {
        return Err("mesa-driver disconnected before auth".to_owned());
    }
    let presented = line.trim_end_matches(['\r', '\n']);
    if !constant_time_eq(presented.as_bytes(), expected_token.as_bytes()) {
        return Err("mesa-driver auth token rejected".to_owned());
    }
    Ok(reader.into_inner())
}

#[derive(Deserialize)]
struct RawDriverTree {
    #[serde(default)]
    v: u64,
    #[serde(default)]
    pkg: String,
    #[serde(default)]
    act: String,
    #[serde(default)]
    w: i32,
    #[serde(default)]
    h: i32,
    #[serde(default)]
    nodes: Vec<RawDriverNode>,
}

#[derive(Deserialize)]
struct RawDriverNode {
    #[serde(default)]
    t: String,
    #[serde(default)]
    d: String,
    #[serde(default)]
    r: String,
    #[serde(default)]
    c: String,
    #[serde(default)]
    b: [i32; 4],
    #[serde(default)]
    cl: bool,
    #[serde(default)]
    lc: bool,
    #[serde(default)]
    sc: bool,
    #[serde(default)]
    fo: bool,
    #[serde(default = "default_true")]
    en: bool,
    #[serde(default)]
    ch: bool,
    #[serde(default)]
    fc: bool,
    #[serde(default)]
    pw: bool,
}

fn default_true() -> bool {
    true
}

/// Parse `TREE <json>` into numbered on-screen [`UiElement`]s matching
/// `ui_tree::parse_ui_xml` semantics.
pub fn parse_driver_tree_json(json: &str) -> Result<DriverTree, String> {
    let raw: RawDriverTree =
        serde_json::from_str(json).map_err(|err| format!("invalid driver TREE json: {err}"))?;
    let parsed: Vec<UiElement> = raw
        .nodes
        .into_iter()
        .map(|node| UiElement {
            ref_id: String::new(),
            text: node.t,
            content_desc: node.d,
            resource_id: node.r,
            class_name: node.c,
            clickable: node.cl,
            long_clickable: node.lc,
            scrollable: node.sc,
            focusable: node.fo,
            enabled: node.en,
            checked: node.ch,
            focused: node.fc,
            password: node.pw,
            bounds: (node.b[0], node.b[1], node.b[2], node.b[3]),
        })
        .collect();
    let elements = ui_tree::filter_and_number_elements(parsed, raw.w, raw.h);
    let activity = if !raw.act.trim().is_empty() {
        raw.act
    } else {
        raw.pkg
    };
    Ok(DriverTree {
        ui_version: raw.v,
        activity,
        width: raw.w,
        height: raw.h,
        elements,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pilot::rish::{RishFuture, RishOutput};

    struct NoopRunner;

    impl RishRunner for NoopRunner {
        fn run_shell<'a>(
            &'a self,
            _cmd: &'a str,
            _cancel: &'a CancellationToken,
        ) -> RishFuture<'a> {
            Box::pin(async move {
                Ok(RishOutput {
                    code: 0,
                    stdout: Vec::new(),
                    stderr: String::new(),
                })
            })
        }
    }

    #[test]
    fn launch_command_passes_token_via_env_not_argv() {
        let cmd = DriverClient::launch_command("com.thamir.mesa", 43210, "secret-tok");
        assert!(cmd.contains("MESA_DRIVER_TOKEN='secret-tok'"));
        assert!(cmd.contains("com.thamir.mesa.driver.Main 43210"));
        assert!(!cmd.contains("Main 43210 secret-tok"));
    }

    #[test]
    fn parses_driver_tree_json_and_numbers_elements() {
        let json = r#"{
            "v": 42,
            "pkg": "com.example.app",
            "act": "com.example.app/.Home",
            "w": 1080,
            "h": 2400,
            "nodes": [
                {"t":"Search","c":"android.widget.EditText","b":[40,100,1040,220],"cl":true,"fo":true,"en":true,"fc":true},
                {"t":"Offscreen","c":"android.widget.Button","b":[0,2600,100,2700],"cl":true,"en":true},
                {"t":"Send","d":"Send message","c":"android.widget.Button","b":[900,2100,1060,2220],"cl":true,"en":true}
            ]
        }"#;
        let tree = parse_driver_tree_json(json).expect("tree");
        assert_eq!(tree.ui_version, 42);
        assert_eq!(tree.activity, "com.example.app/.Home");
        assert_eq!(tree.elements.len(), 2);
        assert_eq!(tree.elements[0].ref_id, "e1");
        assert_eq!(tree.elements[0].text, "Search");
        assert!(tree.elements[0].focused);
        assert_eq!(tree.elements[1].ref_id, "e2");
        assert_eq!(tree.elements[1].text, "Send");
    }

    #[tokio::test]
    async fn accept_driver_rejects_wrong_token_and_accepts_exact_token() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(accept_driver(
            listener,
            "good-token",
            Duration::from_secs(2),
        ));
        let mut client = TcpStream::connect(addr).await.expect("connect");
        client.write_all(b"wrong-token\n").await.expect("write");
        assert!(server.await.expect("join").is_err());

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(accept_driver(
            listener,
            "good-token",
            Duration::from_secs(2),
        ));
        let mut client = TcpStream::connect(addr).await.expect("connect");
        client.write_all(b"good-token\n").await.expect("write");
        assert!(server.await.expect("join").is_ok());
    }

    #[tokio::test]
    async fn driver_client_round_trips_tree_unicode_text_wait_and_change_gated_frames() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let mock_server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept");
            let (read_half, mut write_half) = stream.into_split();
            let mut reader = BufReader::new(read_half);
            let mut line = String::new();
            while reader.read_line(&mut line).await.expect("read") > 0 {
                let cmd = line.trim().to_owned();
                line.clear();
                if cmd.starts_with("TREE ") {
                    let reply = "TREE {\"v\":7,\"pkg\":\"com.app\",\"act\":\"com.app/.Main\",\"w\":1080,\"h\":2400,\"nodes\":[{\"t\":\"OK\",\"c\":\"android.widget.Button\",\"b\":[10,10,110,110],\"cl\":true,\"en\":true}]}\n";
                    write_half.write_all(reply.as_bytes()).await.expect("write");
                } else if cmd.starts_with("SET_TEXT ") {
                    let b64 = cmd.split_whitespace().nth(1).expect("b64");
                    let raw = STANDARD.decode(b64).expect("dec");
                    let decoded = String::from_utf8(raw).expect("utf8");
                    assert_eq!(decoded, "سڵاو جیهان 🚀");
                    write_half.write_all(b"OK 8\n").await.expect("write");
                } else if cmd.starts_with("WAIT_CHANGE ") {
                    write_half.write_all(b"CHANGED 9\n").await.expect("write");
                } else if cmd.starts_with("FRAME 9 ") {
                    write_half.write_all(b"UNCHANGED 9\n").await.expect("write");
                } else if cmd.starts_with("FRAME 0 ") {
                    let fake_jpeg = b"\xff\xd8\xff\xd9";
                    let header = format!("FRAME 10 540 1200 {}\n", fake_jpeg.len());
                    write_half.write_all(header.as_bytes()).await.expect("hdr");
                    write_half.write_all(fake_jpeg).await.expect("jpg");
                } else if cmd == "QUIT" {
                    write_half.write_all(b"OK\n").await.expect("write");
                    break;
                }
            }
        });

        let stream = TcpStream::connect(addr).await.expect("connect");
        let client = DriverClient::from_connected_stream(Arc::new(NoopRunner), stream);

        let tree = client.ui_tree(None).await.expect("tree");
        assert_eq!(tree.ui_version, 7);
        assert_eq!(tree.elements.len(), 1);
        assert_eq!(tree.elements[0].text, "OK");

        let v = client
            .set_text("سڵاو جیهان 🚀", None)
            .await
            .expect("set_text");
        assert_eq!(v, 8);

        let changed = client.wait_change(8, 200).await.expect("wait");
        assert_eq!(changed, Some(9));

        match client.frame(9, 1280, 75, None).await.expect("unchanged") {
            DriverFrame::Unchanged { ui_version } => assert_eq!(ui_version, 9),
            other => panic!("expected Unchanged, got {other:?}"),
        }

        match client.frame(0, 1280, 75, None).await.expect("changed") {
            DriverFrame::Changed {
                ui_version,
                width,
                height,
                jpeg,
            } => {
                assert_eq!((ui_version, width, height), (10, 540, 1200));
                assert_eq!(jpeg, b"\xff\xd8\xff\xd9");
            }
            other => panic!("expected Changed, got {other:?}"),
        }

        client.stop().await;
        mock_server.await.expect("server");
    }

    #[tokio::test]
    async fn driver_client_creates_captures_and_destroys_virtual_display() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let mock_server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept");
            let (read_half, mut write_half) = stream.into_split();
            let mut reader = BufReader::new(read_half);
            let mut line = String::new();
            while reader.read_line(&mut line).await.expect("read") > 0 {
                let cmd = line.trim().to_owned();
                line.clear();
                if cmd == "VD_CREATE 720 1280 320" {
                    write_half.write_all(b"VD 42\n").await.expect("write");
                } else if cmd == "FRAME 0 512 74 42" {
                    let fake_jpeg = b"\xff\xd8\xff\xd9";
                    let header = format!("FRAME 11 512 910 {}\n", fake_jpeg.len());
                    write_half.write_all(header.as_bytes()).await.expect("hdr");
                    write_half.write_all(fake_jpeg).await.expect("jpg");
                } else if cmd == "VD_DESTROY 42" {
                    write_half.write_all(b"OK 12\n").await.expect("write");
                } else if cmd == "QUIT" {
                    write_half.write_all(b"OK\n").await.expect("write");
                    break;
                }
            }
        });

        let stream = TcpStream::connect(addr).await.expect("connect");
        let client = DriverClient::from_connected_stream(Arc::new(NoopRunner), stream);

        let vd = client
            .create_virtual_display(720, 1280, 320)
            .await
            .expect("vd");
        assert_eq!(vd, 42);

        match client.frame(0, 512, 74, Some(vd)).await.expect("frame") {
            DriverFrame::Changed {
                ui_version,
                width,
                height,
                ..
            } => assert_eq!((ui_version, width, height), (11, 512, 910)),
            other => panic!("expected Changed, got {other:?}"),
        }

        client.destroy_virtual_display(vd).await.expect("destroy");
        client.stop().await;
        mock_server.await.expect("server");
    }
}
