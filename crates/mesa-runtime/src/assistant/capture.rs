//! Screen capture for the assistant.
//!
//! Fast path: pull a raw `screencap -p` stream over an authenticated ephemeral
//! loopback port. Fallback: the existing Shizuku screenshot path. External
//! MediaProjection frames can also be pushed in directly.

use std::time::{Duration, Instant};

use image::{codecs::jpeg::JpegEncoder, imageops::FilterType, ImageFormat};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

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
const BURST_WINDOW: Duration = Duration::from_secs(2);
/// Do not poll Shizuku while MediaProjection is delivering frames.
const EXTERNAL_FRESH: Duration = Duration::from_secs(3);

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

/// Decode a PNG screencap and re-encode it as a model-sized JPEG.
///
/// Pure CPU work: run it inside `spawn_blocking`.
pub fn png_to_jpeg(png: &[u8]) -> Result<(Vec<u8>, u32, u32), String> {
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
    let rgb = scaled.to_rgb8();
    let mut jpeg = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut jpeg, JPEG_QUALITY);
    encoder
        .encode_image(&rgb)
        .map_err(|err| format!("cannot encode frame JPEG: {err}"))?;
    Ok((jpeg, out_w, out_h))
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
    let handle = tokio::spawn({
        let pilot = pilot.clone();
        async move {
            let call = pilot.begin_call();
            pilot
                .run_with_timeout(&call, &command, ACCEPT_TIMEOUT)
                .await
        }
    });
    let result = accept_capture(listener, &token).await;
    let _ = handle.await;
    result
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
    let call = pilot.begin_call();
    let _guard = pilot.begin_capture_for(&call).await?;
    match pull_raw_screencap(pilot).await {
        Ok(raw) => tokio::task::spawn_blocking(move || png_to_jpeg(&raw))
            .await
            .map_err(|err| format!("capture task failed: {err}"))?,
        Err(raw_err) => {
            log::debug!("fast capture failed ({raw_err}); using Shizuku screenshot");
            let shot = crate::pilot::vision::capture_screenshot_opts(
                pilot, &call, None, None, None, false,
            )
            .await
            .map_err(|err| format!("{raw_err}; fallback failed: {err}"))?;
            let jpeg = tokio::fs::read(&shot.staged_path)
                .await
                .map_err(|err| format!("{raw_err}; cannot read staged screenshot: {err}"))?;
            Ok((jpeg, shot.width, shot.height))
        }
    }
}

/// Push a frame from an external source (MediaProjection).
pub async fn push_external_frame(
    ring: &FrameRing,
    jpeg: Vec<u8>,
    width: u32,
    height: u32,
    activity: String,
) -> Option<super::frame_ring::ScreenFrame> {
    let thumb = tokio::task::spawn_blocking({
        let jpeg = jpeg.clone();
        move || FrameRing::compute_thumb_96x60(&jpeg)
    })
    .await
    .ok()?
    .ok()?;
    ring.push_with_thumb(jpeg, width, height, thumb, activity)
}

/// Feed the ring from Shizuku capture, backing off while external frames flow.
pub async fn spawn_shizuku_capture_loop(
    pilot: std::sync::Arc<PilotService>,
    ring: FrameRing,
    activity: std::sync::Arc<std::sync::Mutex<String>>,
    last_external: std::sync::Arc<std::sync::Mutex<Option<Instant>>>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut last_action: Option<Instant> = None;
        loop {
            if crate::assistant::frame_ring::FrameRing::is_held(&ring).is_some() {
                tokio::time::sleep(IDLE_POLL).await;
                continue;
            }
            let external_recent = last_external
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .map(|at| at.elapsed() < EXTERNAL_FRESH)
                .unwrap_or(false);
            if external_recent {
                tokio::time::sleep(IDLE_POLL).await;
                continue;
            }
            match capture_frame(&pilot).await {
                Ok((jpeg, width, height)) => {
                    let current = activity
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner())
                        .clone();
                    push_external_frame(&ring, jpeg, width, height, current).await;
                }
                Err(err) => {
                    log::debug!("assistant capture failed: {err}");
                }
            }
            let poll = match last_action {
                Some(at) if at.elapsed() < BURST_WINDOW => BURST_POLL,
                _ => IDLE_POLL,
            };
            if last_action
                .map(|at| at.elapsed() >= BURST_WINDOW)
                .unwrap_or(false)
            {
                last_action = None;
            }
            tokio::time::sleep(poll).await;
        }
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
}
