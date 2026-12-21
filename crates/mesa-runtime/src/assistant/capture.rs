//! Screen capture for the assistant.
//!
//! Fast path: pull a raw `screencap -p` stream over an authenticated ephemeral
//! loopback port. Fallback: the existing Shizuku screenshot path. External
//! MediaProjection frames can also be pushed in directly.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use image::{codecs::jpeg::JpegEncoder, imageops::FilterType, ImageFormat};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

use crate::pilot::bridge::mint_bridge_token;
use crate::pilot::PilotService;

use super::frame_ring::FrameRing;

/// Longest edge of the JPEG handed to models.
pub const MAX_EDGE: u32 = 1280;
/// JPEG quality for captured frames.
pub const JPEG_QUALITY: u8 = 75;
/// Largest raw screencap stream accepted.
pub const MAX_CAPTURE_BYTES: usize = 8 * 1024 * 1024;
/// How long to wait for the device to connect back.
const ACCEPT_TIMEOUT: Duration = Duration::from_secs(10);
/// Poll period of the Shizuku capture loop.
const IDLE_POLL: Duration = Duration::from_secs(1);
/// Faster poll right after an action.
const BURST_POLL: Duration = Duration::from_millis(500);
/// How often to look at a screen that reports no change.
const UNREPORTED_CHANGE_LOOK: Duration = Duration::from_millis(1_900);
const BURST_WINDOW: Duration = Duration::from_secs(2);
/// Do not poll Shizuku while MediaProjection is delivering frames.
const EXTERNAL_FRESH: Duration = Duration::from_secs(3);
/// Epoch-millisecond stamp of the last frame any source delivered.
///
/// The Shizuku loop reads it to stand down while MediaProjection is flowing;
/// `0` means "nothing has ever arrived".
static LAST_EXTERNAL_MS: AtomicU64 = AtomicU64::new(0);

/// Active planner turn count: pauses background capture polling so it never
/// fights `PilotService::rish_lock` during a live observe/act turn.
static ACTIVE_TURNS: AtomicUsize = AtomicUsize::new(0);

/// RAII guard that pauses `spawn_shizuku_capture_loop` while held.
pub struct TurnCaptureGuard;

impl Drop for TurnCaptureGuard {
    fn drop(&mut self) {
        ACTIVE_TURNS.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Pause background Shizuku capture polling until the returned guard drops.
pub fn pause_background_capture() -> TurnCaptureGuard {
    ACTIVE_TURNS.fetch_add(1, Ordering::AcqRel);
    TurnCaptureGuard
}

fn capture_paused() -> bool {
    ACTIVE_TURNS.load(Ordering::Acquire) > 0
}

/// Record that an external (MediaProjection) frame just arrived.
pub fn note_external_frame() {
    LAST_EXTERNAL_MS.store(epoch_millis(), Ordering::SeqCst);
}

/// Milliseconds since the last external frame, or `None` when none ever came.
pub fn external_frame_age() -> Option<Duration> {
    let stamp = LAST_EXTERNAL_MS.load(Ordering::SeqCst);
    (stamp != 0).then(|| Duration::from_millis(epoch_millis().saturating_sub(stamp)))
}

/// Wall-clock milliseconds; only differences are meaningful.
fn epoch_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// Constant-time byte comparison of two secrets of any length.
pub fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    let mut diff = left.len() ^ right.len();
    for index in 0..left.len().max(right.len()) {
        let a = left.get(index).copied().unwrap_or(0);
        let b = right.get(index).copied().unwrap_or(0);
        diff |= usize::from(a ^ b);
    }
    diff == 0
}

/// Decode a PNG screencap once and produce both the model-sized JPEG and its
/// 96x60 greyscale diff thumbnail, avoiding a second JPEG decode pass.
///
/// Pure CPU work: run it inside `spawn_blocking`.
pub fn png_to_jpeg_with_thumb(png: &[u8]) -> Result<(Vec<u8>, u32, u32, Vec<u8>), String> {
    let image = image::load_from_memory_with_format(png, ImageFormat::Png)
        .map_err(|err| format!("cannot decode screencap: {err}"))?;
    let (width, height) = (image.width(), image.height());
    let longest = width.max(height);
    let scaled = if longest > MAX_EDGE {
        let ratio = MAX_EDGE as f32 / longest as f32;
        let w = ((width as f32 * ratio).round() as u32).max(1);
        let h = ((height as f32 * ratio).round() as u32).max(1);
        image.resize_exact(w, h, FilterType::Triangle)
    } else {
        image
    };
    let (out_w, out_h) = (scaled.width(), scaled.height());
    let thumb = scaled
        .resize_exact(
            super::frame_ring::THUMB_WIDTH,
            super::frame_ring::THUMB_HEIGHT,
            FilterType::Triangle,
        )
        .to_luma8()
        .into_raw();
    let rgb = scaled.to_rgb8();
    let mut jpeg = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut jpeg, JPEG_QUALITY);
    encoder
        .encode_image(&rgb)
        .map_err(|err| format!("cannot encode frame JPEG: {err}"))?;
    Ok((jpeg, out_w, out_h, thumb))
}

/// Decode a PNG screencap and re-encode it as a model-sized JPEG.
///
/// Pure CPU work: run it inside `spawn_blocking`.
pub fn png_to_jpeg(png: &[u8]) -> Result<(Vec<u8>, u32, u32), String> {
    let (jpeg, w, h, _) = png_to_jpeg_with_thumb(png)?;
    Ok((jpeg, w, h))
}

/// Pull one raw screencap over an authenticated loopback socket.
///
/// The device runs `(printf '%s\n' '<token>'; screencap -p) | nc 127.0.0.1 <port>`,
/// so we only accept a connection that proves knowledge of the one-shot token.
pub async fn pull_raw_screencap(pilot: &std::sync::Arc<PilotService>) -> Result<Vec<u8>, String> {
    let token = mint_bridge_token();
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .map_err(|err| format!("cannot bind capture socket: {err}"))?;
    let port = listener.local_addr().map_err(|err| err.to_string())?.port();
    let command = format!("(printf '%s\\n' '{token}'; screencap -p) | nc 127.0.0.1 {port}");
    // Fail fast if nc is missing. Do not leave a detached shell task on Stop.
    let send = async {
        let call = pilot.begin_call();
        let output = pilot
            .run_with_timeout(&call, &command, ACCEPT_TIMEOUT)
            .await?;
        if !output.ok() {
            return Err("screen capture transport unavailable".to_owned());
        }
        Ok(())
    };
    let ((), bytes) = tokio::try_join!(send, accept_capture(listener, &token))?;
    Ok(bytes)
}

async fn accept_capture(listener: TcpListener, token: &str) -> Result<Vec<u8>, String> {
    let (mut stream, _) = tokio::time::timeout(ACCEPT_TIMEOUT, listener.accept())
        .await
        .map_err(|_| "capture socket timed out".to_owned())?
        .map_err(|err| format!("capture accept failed: {err}"))?;
    let mut data = Vec::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = tokio::time::timeout(ACCEPT_TIMEOUT, stream.read(&mut buf))
            .await
            .map_err(|_| "capture read timed out".to_owned())?
            .map_err(|err| format!("capture read failed: {err}"))?;
        if n == 0 {
            break;
        }
        data.extend_from_slice(&buf[..n]);
        if data.len() > MAX_CAPTURE_BYTES {
            return Err("capture stream too large".to_owned());
        }
    }
    let _ = stream.shutdown().await;
    let first_newline = data
        .iter()
        .position(|b| *b == b'\n')
        .ok_or("capture stream has no auth line")?;
    let presented = &data[..first_newline];
    if !constant_time_eq(presented, token.as_bytes()) {
        return Err("capture auth rejected".to_owned());
    }
    Ok(data[first_newline + 1..].to_vec())
}

/// Capture one frame through the fast path, falling back to Shizuku screenshots.
///
/// The capture guard hides overlays for the duration and restores them on drop.
pub async fn capture_frame(
    pilot: &std::sync::Arc<PilotService>,
) -> Result<(Vec<u8>, u32, u32), String> {
    let (jpeg, width, height, _) = capture_frame_with_thumb(pilot, true).await?;
    Ok((jpeg, width, height))
}

/// On-demand Assistant capture: skips the 220 ms `PilotOverlay` hide sleep
/// (already suppressed by the Assistant dock) and computes the 96x60 diff
/// thumbnail in the same decode pass as the JPEG.
pub async fn capture_frame_fast(
    pilot: &std::sync::Arc<PilotService>,
) -> Result<(Vec<u8>, u32, u32, Vec<u8>), String> {
    capture_frame_with_thumb(pilot, false).await
}

async fn capture_frame_with_thumb(
    pilot: &std::sync::Arc<PilotService>,
    hide_pilot_overlay: bool,
) -> Result<(Vec<u8>, u32, u32, Vec<u8>), String> {
    let call = pilot.begin_call();
    let _guard = if hide_pilot_overlay {
        Some(pilot.begin_capture_for(&call).await?)
    } else {
        None
    };
    let raw = match pull_raw_screencap(pilot).await {
        Ok(raw) => raw,
        Err(raw_err) => {
            log::debug!("fast capture failed ({raw_err}), using Shizuku screenshot");
            crate::pilot::vision::capture_png(pilot, &call, None)
                .await
                .map_err(|err| format!("{raw_err}, fallback failed: {err}"))?
        }
    };
    // Both transports share one decode, edge limit and thumbnail pass.
    // The ordinary Pilot attachment stager is never used by the live loop.
    tokio::task::spawn_blocking(move || png_to_jpeg_with_thumb(&raw))
        .await
        .map_err(|err| format!("capture task failed: {err}"))?
}

/// Push a frame that arrived as a JPEG, unless it looks like the last one.
pub async fn push_external_frame(
    ring: &FrameRing,
    jpeg: Vec<u8>,
    width: u32,
    height: u32,
    activity: String,
) -> Option<super::frame_ring::ScreenFrame> {
    let (jpeg, thumb) = with_thumb(jpeg).await?;
    ring.push_with_thumb(jpeg, width, height, thumb, activity)
}

/// Push a JPEG that was asked for, also when it looks like the last one.
pub async fn push_current_frame(
    ring: &FrameRing,
    jpeg: Vec<u8>,
    width: u32,
    height: u32,
) -> Option<super::frame_ring::ScreenFrame> {
    let (jpeg, thumb) = with_thumb(jpeg).await?;
    ring.push_current(jpeg, width, height, thumb, String::new())
}

/// Make the small picture used to compare frames, off the async threads.
async fn with_thumb(jpeg: Vec<u8>) -> Option<(Vec<u8>, Vec<u8>)> {
    tokio::task::spawn_blocking(move || {
        let thumb = FrameRing::compute_thumb_96x60(&jpeg).ok()?;
        Some((jpeg, thumb))
    })
    .await
    .ok()?
}

/// Epoch-millisecond stamp of the last acting command (drives the burst poll).
static LAST_ACTION_MS: AtomicU64 = AtomicU64::new(0);

/// Mark that the assistant just acted, so capture polls faster for a moment.
pub fn note_assistant_action() {
    LAST_ACTION_MS.store(epoch_millis(), Ordering::SeqCst);
}

/// Whether a burst poll is still wanted (an action happened < 2s ago).
fn burst_active() -> bool {
    let stamp = LAST_ACTION_MS.load(Ordering::SeqCst);
    let window = u64::try_from(BURST_WINDOW.as_millis()).unwrap_or(u64::MAX);
    stamp != 0 && epoch_millis().saturating_sub(stamp) < window
}

/// Sleep for `period`, waking early (and returning `false`) when cancelled.
async fn sleep_unless_cancelled(period: Duration, cancel: &CancellationToken) -> bool {
    tokio::select! {
        biased;
        () = cancel.cancelled() => false,
        () = tokio::time::sleep(period) => true,
    }
}

/// Feed the ring from Shizuku capture, backing off while external frames flow.
///
/// Synchronous spawn: returns the live [`tokio::task::JoinHandle`] right away
/// so callers can never accidentally drop an un-awaited future. The loop exits
/// as soon as `cancel` fires (Assistant Stop, user Stop, session shutdown).
pub fn spawn_shizuku_capture_loop(
    pilot: Arc<PilotService>,
    ring: FrameRing,
    activity: Arc<Mutex<String>>,
    cancel: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    // A user Stop (button, tile, spoken stop) must also end capture, even
    // when the assistant token is not the one being cancelled.
    let stop_epoch = pilot.stop_epoch();
    tokio::spawn(async move {
        let mut last_mark = None;
        let mut last_look = std::time::Instant::now();
        while !cancel.is_cancelled() && pilot.stop_epoch() == stop_epoch {
            if FrameRing::is_held(&ring).is_some() {
                if !sleep_unless_cancelled(IDLE_POLL, &cancel).await {
                    break;
                }
                continue;
            }
            if capture_paused() {
                if !sleep_unless_cancelled(Duration::from_millis(120), &cancel).await {
                    break;
                }
                continue;
            }
            let external_recent = external_frame_age()
                .map(|age| age < EXTERNAL_FRESH)
                .unwrap_or(false);
            if external_recent {
                if !sleep_unless_cancelled(IDLE_POLL, &cancel).await {
                    break;
                }
                continue;
            }
            // A direct screenshot, and only when something moved. Videos and games change
            // without telling anyone, so there is also one every now and then.
            let mut handled = false;
            if let Some(hands) = pilot.hands() {
                let mark = hands.changes().mark();
                if last_mark == Some(mark) && last_look.elapsed() < UNREPORTED_CHANGE_LOOK {
                    handled = true;
                } else {
                    let taken = tokio::select! {
                        biased;
                        () = cancel.cancelled() => return,
                        taken = hands.frame(MAX_EDGE, JPEG_QUALITY, None) => taken,
                    };
                    match taken {
                        Ok(frame) => {
                            handled = true;
                            last_mark = Some(mark);
                            last_look = std::time::Instant::now();
                            let current = activity
                                .lock()
                                .unwrap_or_else(|poison| poison.into_inner())
                                .clone();
                            let _ = push_external_frame(
                                &ring,
                                frame.jpeg,
                                frame.width,
                                frame.height,
                                current,
                            )
                            .await;
                        }
                        Err(err) => log::debug!("assistant: no direct screenshot: {err}"),
                    }
                }
            }
            // Without Shizuku there is no shell to take one instead.
            handled |= pilot.status().state != mesa_proto::ShizukuState::Connected
                && pilot.hands().is_some();
            if !handled {
                let result = tokio::select! {
                    biased;
                    () = cancel.cancelled() => return,
                    result = capture_frame_fast(&pilot) => result,
                };
                match result {
                    Ok((jpeg, width, height, thumb)) => {
                        let current = activity
                            .lock()
                            .unwrap_or_else(|poison| poison.into_inner())
                            .clone();
                        ring.push_with_thumb(jpeg, width, height, thumb, current);
                    }
                    Err(err) => {
                        log::debug!("assistant capture failed: {err}");
                    }
                }
            }
            let poll = if burst_active() {
                BURST_POLL
            } else {
                IDLE_POLL
            };
            if !sleep_unless_cancelled(poll, &cancel).await {
                break;
            }
        }
        log::debug!("assistant capture loop stopped");
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{codecs::png::PngEncoder, ExtendedColorType, ImageEncoder, Rgb, RgbImage};

    fn png(width: u32, height: u32) -> Vec<u8> {
        let image = RgbImage::from_pixel(width, height, Rgb([20, 40, 60]));
        let mut out = Vec::new();
        PngEncoder::new(&mut out)
            .write_image(image.as_raw(), width, height, ExtendedColorType::Rgb8)
            .expect("encode png");
        out
    }

    #[test]
    fn large_screencaps_are_downscaled_to_max_edge() {
        let (jpeg, width, height) = png_to_jpeg(&png(2560, 1440)).expect("jpeg");
        assert_eq!(width.max(height), MAX_EDGE);
        assert!(width > height);
        assert!(jpeg.starts_with(&[0xFF, 0xD8]), "JPEG magic");
    }

    #[test]
    fn small_screencaps_keep_their_size() {
        let (_, width, height) = png_to_jpeg(&png(100, 50)).expect("jpeg");
        assert_eq!((width, height), (100, 50));
    }

    #[test]
    fn non_png_input_is_rejected() {
        assert!(png_to_jpeg(b"nope").is_err());
    }

    /// Connect to `addr` with `line`, a newline, then `payload`.
    async fn connect(addr: std::net::SocketAddr, line: &str, payload: &[u8]) {
        let mut stream = tokio::net::TcpStream::connect(addr).await.expect("connect");
        stream.write_all(line.as_bytes()).await.expect("line");
        stream.write_all(b"\n").await.expect("newline");
        stream.write_all(payload).await.expect("payload");
        stream.shutdown().await.expect("close");
    }

    #[tokio::test]
    async fn capture_socket_rejects_a_wrong_token() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(accept_capture(listener, "good-token"));
        connect(addr, "bad-token", b"payload").await;
        assert!(server.await.expect("join").is_err());
    }

    #[tokio::test]
    async fn capture_socket_strips_the_auth_line() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(accept_capture(listener, "good-token"));
        connect(addr, "good-token", b"\x89PNG-bytes").await;
        let body = server.await.expect("join").expect("accepted");
        assert_eq!(body, b"\x89PNG-bytes");
    }

    /// Serializes the loop tests: the external-frame stamp is process-wide.
    static CAPTURE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    async fn lock_capture_tests() -> tokio::sync::MutexGuard<'static, ()> {
        let guard = CAPTURE_LOCK.lock().await;
        LAST_EXTERNAL_MS.store(0, Ordering::SeqCst);
        LAST_ACTION_MS.store(0, Ordering::SeqCst);
        guard
    }

    /// Fake `rish` that records every command and answers a screencap pull by
    /// connecting back to the loopback socket that command names.
    struct LoopRunner {
        commands: Mutex<Vec<String>>,
        payload: Vec<u8>,
        no_socket: std::sync::atomic::AtomicBool,
    }

    impl LoopRunner {
        fn commands(&self) -> Vec<String> {
            self.commands.lock().expect("commands").clone()
        }
    }

    /// `(token, port)` out of `(printf '%s\n' '<token>'; screencap -p) | nc 127.0.0.1 <port>`.
    fn capture_target(command: &str) -> Option<(String, u16)> {
        let token = command
            .split('\'')
            .find(|part| part.len() == 64 && part.chars().all(|c| c.is_ascii_hexdigit()))?
            .to_owned();
        let port = command.rsplit(' ').next()?.trim().parse().ok()?;
        Some((token, port))
    }

    impl crate::pilot::rish::RishRunner for LoopRunner {
        fn run_shell<'a>(
            &'a self,
            cmd: &'a str,
            _cancel: &'a CancellationToken,
        ) -> crate::pilot::rish::RishFuture<'a> {
            self.commands.lock().expect("commands").push(cmd.to_owned());
            let payload = self.payload.clone();
            if self.no_socket.load(Ordering::Relaxed) {
                use base64::{engine::general_purpose::STANDARD, Engine};
                let failed = cmd.contains("nc 127.0.0.1");
                return Box::pin(async move {
                    Ok(crate::pilot::rish::RishOutput {
                        code: if failed { 127 } else { 0 },
                        stdout: STANDARD.encode(payload).into_bytes(),
                        stderr: String::new(),
                    })
                });
            }
            let target = capture_target(cmd);
            Box::pin(async move {
                if let Some((token, port)) = target {
                    tokio::spawn(async move {
                        let addr = format!("127.0.0.1:{port}").parse().expect("loopback addr");
                        connect(addr, &token, &payload).await;
                    });
                }
                Ok(crate::pilot::rish::RishOutput {
                    code: 0,
                    stdout: Vec::new(),
                    stderr: String::new(),
                })
            })
        }
    }

    fn loop_rig() -> (tempfile::TempDir, Arc<PilotService>, Arc<LoopRunner>) {
        let dir = tempfile::tempdir().expect("tempdir");
        let runner = Arc::new(LoopRunner {
            commands: Mutex::new(Vec::new()),
            payload: png(120, 80),
            no_socket: std::sync::atomic::AtomicBool::new(false),
        });
        let pilot = Arc::new(PilotService::with_runner(
            dir.path(),
            crate::pilot::rish::DEFAULT_APP_ID,
            runner.clone(),
        ));
        pilot.set_status(mesa_proto::ShizukuStatus {
            state: mesa_proto::ShizukuState::Connected,
            uid: 2000,
            message: String::new(),
            rish_path: String::new(),
            dex_path: String::new(),
        });
        (dir, pilot, runner)
    }

    #[tokio::test]
    async fn a_missing_socket_tool_falls_back_without_staging_a_jpeg() {
        let (_dir, pilot, runner) = loop_rig();
        runner.no_socket.store(true, Ordering::Relaxed);
        let (_, w, h, thumb) =
            tokio::time::timeout(Duration::from_secs(3), capture_frame_fast(&pilot))
                .await
                .expect("fallback must not wait for the socket timeout")
                .unwrap();
        assert_eq!((w, h, thumb.len()), (120, 80, 96 * 60));
        assert_eq!(runner.commands().len(), 2);
        if let Ok(mut files) = std::fs::read_dir(pilot.screenshot_dir()) {
            assert!(files.next().is_none());
        }
    }

    #[tokio::test]
    async fn capture_loop_fills_the_ring_and_stops_on_cancel() {
        let _lock = lock_capture_tests().await;
        let (_dir, pilot, runner) = loop_rig();
        let ring = FrameRing::default();
        let cancel = CancellationToken::new();
        let handle = spawn_shizuku_capture_loop(
            pilot,
            ring.clone(),
            Arc::new(Mutex::new("test".to_owned())),
            cancel.clone(),
        );
        tokio::time::timeout(Duration::from_secs(5), async {
            while ring.newest().is_none() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("a captured frame reaches the ring");
        let seen = runner.commands().len();
        assert!(seen >= 1, "the loop pulled a screencap");
        cancel.cancel();
        let _ = handle.await;
        // More than one idle poll: a live loop would have captured again.
        tokio::time::sleep(Duration::from_millis(1200)).await;
        assert_eq!(
            runner.commands().len(),
            seen,
            "a cancelled loop must not reach the runner again"
        );
    }

    #[tokio::test]
    async fn fresh_external_frames_suppress_shizuku_polling() {
        let _lock = lock_capture_tests().await;
        let (_dir, pilot, runner) = loop_rig();
        note_external_frame();
        let cancel = CancellationToken::new();
        let handle = spawn_shizuku_capture_loop(
            pilot,
            FrameRing::default(),
            Arc::new(Mutex::new("test".to_owned())),
            cancel.clone(),
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            runner.commands().is_empty(),
            "fresh MediaProjection frames must suppress Shizuku polling: {:?}",
            runner.commands()
        );
        cancel.cancel();
        let _ = handle.await;
    }

    #[tokio::test]
    async fn a_user_stop_also_ends_the_capture_loop() {
        let _lock = lock_capture_tests().await;
        let (_dir, pilot, runner) = loop_rig();
        // An engaged call makes the next user stop bump the stop epoch.
        let call = pilot.begin_call();
        let cancel = CancellationToken::new();
        let handle = spawn_shizuku_capture_loop(
            pilot.clone(),
            FrameRing::default(),
            Arc::new(Mutex::new("test".to_owned())),
            cancel.clone(),
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(pilot.user_stop(), "the engaged call was stopped");
        drop(call);
        let _ = tokio::time::timeout(Duration::from_secs(3), handle)
            .await
            .expect("a user stop ends the loop");
        let seen = runner.commands().len();
        tokio::time::sleep(Duration::from_millis(1200)).await;
        assert_eq!(
            runner.commands().len(),
            seen,
            "no screencap after a user stop"
        );
    }
}
