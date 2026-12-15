//! `capture_burst`: up to 4 FPS screen recording, static-frame dedup and
//! timestamped 2×2 JPEG contact sheets.
//!
//! The primary path runs one device-side script through the serialized
//! pilot service: `screenrecord` backgrounds, the optional trigger fires
//! ~150ms in, and the recorder is stopped with SIGINT (`kill -INT $p`;
//! never SIGKILL) so it finalizes the MP4. The MP4 is then base64-framed
//! back over the persistent shell (and always removed device-side) and
//! frames are extracted with PRoot `ffmpeg` through
//! `provider::tools::run_guest`. When `screenrecord`, `ffmpeg` or the guest
//! workspace is unavailable a timed per-frame `screencap` capture at `1/fps`
//! takes over, each frame fetched the same base64 way. Kept frames are
//! deduplicated on 32×32 grayscale thumbnails and, for the default `grid`
//! layout, stitched four at a time into one JPEG per sheet.

use std::path::Path;
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use image::codecs::jpeg::JpegEncoder;
use image::imageops::{self, FilterType};
use image::{DynamicImage, ExtendedColorType, ImageFormat, Rgb, RgbImage};
use mesa_core::now_ms;
use serde_json::Value;

use super::framing::{decode_b64_stdout, new_marker};
use super::input;
use super::rish::{self, RishOutput};
use super::ui_tree::UiElement;
use super::vision;
use super::{PilotCall, PilotService, CAPTURE_TIMEOUT};
use crate::provider::tools::{run_guest, ToolWorkspace};

/// Slowest accepted burst frame rate.
pub const MIN_FPS: f32 = 0.5;
/// Fastest accepted burst frame rate.
pub const MAX_FPS: f32 = 24.0;
/// Frame rate used when the caller does not specify one.
pub const DEFAULT_FPS: f32 = 2.0;
/// Shortest accepted burst duration in seconds.
pub const MIN_DURATION_SEC: f32 = 0.5;
/// Longest accepted burst duration in seconds.
pub const MAX_DURATION_SEC: f32 = 6.0;
/// Duration used when the caller does not specify one.
pub const DEFAULT_DURATION_SEC: f32 = 1.0;
/// Default mean-absolute-difference threshold (0..=255) for frame dedup.
pub const DEFAULT_DEDUP_THRESHOLD: f32 = 2.0;
/// `screenrecord` video bit rate (4 Mbit/s).
pub const BURST_BITRATE: u32 = 4_000_000;
/// Shell-owned host staging path for the recorded MP4.
pub const HOST_BURST_PATH: &str = "/data/local/tmp/mesa_burst.mp4";
/// Guest file name of the MP4 inside the PRoot `/tmp`.
pub const GUEST_BURST_MP4: &str = "mesa_burst.mp4";
/// Guest frame pattern written by ffmpeg (`%03d` is the 1-based index).
pub const GUEST_BURST_FRAMES: &str = "mesa_burst_%03d.png";
/// Delay before `trigger_action` fires after recording starts.
pub const TRIGGER_DELAY: Duration = Duration::from_millis(150);
/// Host command that SIGINTs the running `screenrecord` (never SIGKILL).
pub const SIGINT_COMMAND: &str = "kill -INT $(pidof screenrecord) 2>/dev/null; true";
/// Height of the black timestamp strip above each contact-sheet cell.
const LABEL_HEIGHT: u32 = 28;
/// Scale of the built-in 5×7 label font.
const FONT_SCALE: u32 = 2;
/// Edge length of the grayscale dedup thumbnail.
const THUMB_SIZE: u32 = 32;

/// Validated `capture_burst` arguments after clamping.
#[derive(Debug, Clone, PartialEq)]
pub struct BurstParams {
    pub duration_sec: f32,
    pub fps: f32,
    pub max_width: u32,
    /// `true` for the default 2×2 contact-sheet grid, `false` for individual frames.
    pub grid: bool,
}

/// One extracted frame and its offset from the burst start.
#[derive(Debug, Clone)]
pub struct BurstFrame {
    pub image: DynamicImage,
    pub timestamp_sec: f32,
}

/// Result of one burst: human-readable summary plus inline JPEG images.
#[derive(Debug, Clone)]
pub struct BurstResult {
    pub text: String,
    /// `(mime_type, base64)` per attached image, grid sheets first.
    pub images: Vec<(String, String)>,
}

/// Clamp a frame rate into `0.5..=24.0` (NaN falls back to the default).
pub fn clamp_fps(fps: f32) -> f32 {
    if fps.is_nan() {
        return DEFAULT_FPS;
    }
    fps.clamp(MIN_FPS, MAX_FPS)
}

/// Clamp a duration into `0.5..=6.0` seconds (NaN falls back to the default).
pub fn clamp_duration(duration_sec: f32) -> f32 {
    if duration_sec.is_nan() {
        return DEFAULT_DURATION_SEC;
    }
    duration_sec.clamp(MIN_DURATION_SEC, MAX_DURATION_SEC)
}

/// Frame index after which the `screencap` fallback fires its trigger:
/// the first frame (`Some(0)`), or `None` when the burst has no frames.
/// Mirrors the `screenrecord` path, where the trigger fires ~150ms in.
pub fn fallback_trigger_index(total_frames: usize) -> Option<usize> {
    if total_frames == 0 {
        None
    } else {
        Some(0)
    }
}

/// Frame offsets for one burst: `round_up(duration × fps)` frames starting
/// at `0.00s` (`4fps × 1s` gives `0.00, 0.25, 0.50, 0.75`).
pub fn frame_timestamps(fps: f32, duration_sec: f32) -> Vec<f32> {
    let fps = clamp_fps(fps);
    let duration = clamp_duration(duration_sec);
    let count = ((duration * fps).ceil() as usize).clamp(1, 144);
    (0..count).map(|index| index as f32 / fps).collect()
}

/// Parse and clamp `capture_burst` arguments.
pub fn burst_params(args: &Value) -> Result<BurstParams, String> {
    let duration_sec =
        clamp_duration(value_f32(args, "duration_sec").unwrap_or(DEFAULT_DURATION_SEC));
    let fps = clamp_fps(value_f32(args, "fps").unwrap_or(DEFAULT_FPS));
    let grid = match args.get("layout").and_then(Value::as_str) {
        None | Some("grid") => true,
        Some("individual") => false,
        Some(other) => {
            return Err(format!(
                "unsupported capture_burst layout '{other}'; use grid or individual"
            ));
        }
    };
    let max_width = value_u32(args, "max_width").unwrap_or(vision::DEFAULT_MAX_WIDTH);
    Ok(BurstParams {
        duration_sec,
        fps,
        max_width: vision::clamp_max_width(max_width),
        grid,
    })
}

/// Optional f32 argument.
fn value_f32(args: &Value, key: &str) -> Option<f32> {
    args.get(key).and_then(Value::as_f64).map(|v| v as f32)
}

/// Optional u32 argument.
fn value_u32(args: &Value, key: &str) -> Option<u32> {
    args.get(key)
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
}

/// Optional i32 argument.
fn value_i32(args: &Value, key: &str) -> Option<i32> {
    args.get(key)
        .and_then(Value::as_i64)
        .and_then(|value| i32::try_from(value).ok())
}

/// Required i32 argument of one trigger object.
fn required_i32(args: &Value, key: &str) -> Result<i32, String> {
    value_i32(args, key).ok_or_else(|| format!("trigger_action requires integer argument: {key}"))
}

/// Host commands for an optional in-burst gesture, fired ~150ms after start.
///
/// Accepts `{"tap":{ref_id|x,y}}`, `{"swipe":{x1,y1,x2,y2,duration_ms?}}` or
/// `{"press_key":"BACK"}`, reusing the `pilot/input.rs` builders. Absent or
/// null means no gesture.
pub fn trigger_commands(
    args: &Value,
    elements: &[UiElement],
    display_id: Option<u32>,
) -> Result<Vec<String>, String> {
    let Some(action) = args.get("trigger_action") else {
        return Ok(Vec::new());
    };
    if action.is_null() {
        return Ok(Vec::new());
    }
    let Some(object) = action.as_object() else {
        return Err("trigger_action must be an object such as \
                    {\"tap\":{\"x\":1,\"y\":2}} or {\"press_key\":\"BACK\"}"
            .to_owned());
    };
    if let Some(tap) = object.get("tap") {
        let (x, y) = input::resolve_tap(
            tap.get("ref_id").and_then(Value::as_str),
            value_i32(tap, "x"),
            value_i32(tap, "y"),
            elements,
        )?;
        return Ok(vec![input::tap_command(x, y, display_id)]);
    }
    if let Some(swipe) = object.get("swipe") {
        let command = input::swipe_command(
            required_i32(swipe, "x1")?,
            required_i32(swipe, "y1")?,
            required_i32(swipe, "x2")?,
            required_i32(swipe, "y2")?,
            value_u32(swipe, "duration_ms"),
            display_id,
        );
        return Ok(vec![command]);
    }
    if let Some(key) = object.get("press_key").and_then(Value::as_str) {
        return Ok(vec![input::press_key_command(key, display_id)?]);
    }
    Err(
        "unsupported trigger_action; use {\"tap\":{...}}, {\"swipe\":{...}} \
         or {\"press_key\":\"BACK\"}"
            .to_owned(),
    )
}

/// 32×32 grayscale thumbnail used for dedup comparisons.
pub(crate) fn thumbnail(image: &DynamicImage) -> Vec<u8> {
    image
        .resize_exact(THUMB_SIZE, THUMB_SIZE, FilterType::Triangle)
        .to_luma8()
        .into_raw()
}

/// Mean absolute per-pixel difference of two equal-length buffers.
pub(crate) fn mean_abs_diff(a: &[u8], b: &[u8]) -> f32 {
    if a.is_empty() || a.len() != b.len() {
        return f32::MAX;
    }
    let total: u64 = a
        .iter()
        .zip(b)
        .map(|(left, right)| u64::from(left.abs_diff(*right)))
        .sum();
    total as f32 / a.len() as f32
}

/// Drop frames that barely differ from the last kept frame.
///
/// Returns the kept frames plus the timestamps of the skipped duplicates.
pub fn dedup_frames(frames: &[BurstFrame], threshold: f32) -> (Vec<BurstFrame>, Vec<f32>) {
    let mut kept: Vec<BurstFrame> = Vec::new();
    let mut skipped_ts: Vec<f32> = Vec::new();
    let mut last_thumb: Option<Vec<u8>> = None;
    for frame in frames {
        let thumb = thumbnail(&frame.image);
        let duplicate = last_thumb
            .as_ref()
            .is_some_and(|prev| mean_abs_diff(prev, &thumb) <= threshold);
        if duplicate {
            skipped_ts.push(frame.timestamp_sec);
            continue;
        }
        last_thumb = Some(thumb);
        kept.push(frame.clone());
    }
    (kept, skipped_ts)
}

/// One timestamp label, `"0.25s"` style.
pub fn format_ts(timestamp_sec: f32) -> String {
    format!("{timestamp_sec:.2}s")
}

/// Encode one image as JPEG at `quality`.
pub fn encode_jpeg(image: &DynamicImage, quality: u8) -> Result<Vec<u8>, String> {
    let rgb = image.to_rgb8();
    let mut jpeg: Vec<u8> = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut jpeg, vision::clamp_quality(quality));
    encoder
        .encode(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            ExtendedColorType::Rgb8,
        )
        .map_err(|err| format!("cannot encode burst JPEG: {err}"))?;
    Ok(jpeg)
}

/// JPEG payloads for the `individual` layout (one per frame).
pub fn frame_jpegs(frames: &[BurstFrame]) -> Result<Vec<Vec<u8>>, String> {
    frames
        .iter()
        .map(|frame| encode_jpeg(&frame.image, vision::JPEG_QUALITY))
        .collect()
}

/// 5×7 bitmap rows (bit 4 = leftmost column) for digits, `.` and `s`.
fn glyph_rows(ch: char) -> [u8; 7] {
    match ch {
        '0' => [
            0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110,
        ],
        '1' => [
            0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        '2' => [
            0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b01000, 0b11111,
        ],
        '3' => [
            0b01110, 0b10001, 0b00001, 0b00110, 0b00001, 0b10001, 0b01110,
        ],
        '4' => [
            0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010,
        ],
        '5' => [
            0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110,
        ],
        '6' => [
            0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110,
        ],
        '7' => [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000,
        ],
        '8' => [
            0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110,
        ],
        '9' => [
            0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100,
        ],
        '.' => [0, 0, 0, 0, 0, 0b01100, 0b01100],
        's' | 'S' => [0, 0, 0b01110, 0b10000, 0b01110, 0b00001, 0b01110],
        _ => [0; 7],
    }
}

/// Draw one label with the tiny built-in 5×7 font, clipped to the canvas.
fn draw_text(canvas: &mut RgbImage, x: u32, y: u32, text: &str, color: Rgb<u8>) {
    let mut cursor = x;
    for ch in text.chars() {
        for (row, bits) in glyph_rows(ch).iter().enumerate() {
            for col in 0..5 {
                if bits & (0x10 >> col) == 0 {
                    continue;
                }
                for dy in 0..FONT_SCALE {
                    for dx in 0..FONT_SCALE {
                        let px = cursor + col * FONT_SCALE + dx;
                        let py = y + row as u32 * FONT_SCALE + dy;
                        if px < canvas.width() && py < canvas.height() {
                            canvas.put_pixel(px, py, color);
                        }
                    }
                }
            }
        }
        cursor += 6 * FONT_SCALE;
    }
}

/// Stitch frames into 2×2 timestamped JPEG contact sheets (4 frames each).
///
/// Quarter sheets (1–3 frames) keep their empty cells black. Returns one
/// encoded JPEG per sheet, in frame order.
pub fn contact_sheets(frames: &[BurstFrame]) -> Vec<Vec<u8>> {
    if frames.is_empty() {
        return Vec::new();
    }
    let cell_w = frames[0].image.width().max(1);
    let cell_h = frames[0].image.height().max(1);
    let mut sheets: Vec<Vec<u8>> = Vec::new();
    for chunk in frames.chunks(4) {
        let mut canvas =
            RgbImage::from_pixel(cell_w * 2, (cell_h + LABEL_HEIGHT) * 2, Rgb([0, 0, 0]));
        for (slot, frame) in chunk.iter().enumerate() {
            let x = (slot % 2) as u32 * cell_w;
            let y = (slot / 2) as u32 * (cell_h + LABEL_HEIGHT);
            let cell = frame
                .image
                .resize_exact(cell_w, cell_h, FilterType::Triangle)
                .to_rgb8();
            imageops::overlay(
                &mut canvas,
                &cell,
                i64::from(x),
                i64::from(y + LABEL_HEIGHT),
            );
            draw_text(
                &mut canvas,
                x + 6,
                y + 7,
                &format_ts(frame.timestamp_sec),
                Rgb([255, 255, 255]),
            );
        }
        let sheet = DynamicImage::ImageRgb8(canvas);
        if let Ok(bytes) = encode_jpeg(&sheet, vision::JPEG_QUALITY) {
            sheets.push(bytes);
        }
    }
    sheets
}

/// Host `screenrecord` command for one burst, writing to `path`.
pub fn record_command(time_limit_sec: u32, width: u32, height: u32, path: &str) -> String {
    format!(
        "screenrecord --time-limit {time_limit_sec} --bit-rate {BURST_BITRATE} \
         --size {width}x{height} {path}"
    )
}

/// The one device-side burst script: record in the background, fire the
/// trigger ~150ms in, then SIGINT the recorder (`kill -INT $p`, never
/// SIGKILL) so the MP4 finalizes, and wait for it to exit. Runs as a
/// single command through the serialized pilot service — no concurrent
/// host spawns.
pub fn burst_script(duration_sec: f32, size: (u32, u32), trigger: &[String], tmp: &str) -> String {
    let duration = clamp_duration(duration_sec);
    let limit = duration.ceil().max(1.0) as u32;
    let record = record_command(limit, size.0, size.1, tmp);
    let mut script = format!(
        "{record} & p=$!; sleep {:.2}; ",
        TRIGGER_DELAY.as_secs_f32()
    );
    for command in trigger {
        script.push_str(command);
        script.push_str("; ");
    }
    script.push_str(&format!("sleep {duration:.2}; kill -INT $p; wait $p"));
    script
}

/// Host command fetching one recorded MP4 back as base64 stdout and
/// always removing the tmp file; the fetch exit code is preserved.
pub fn burst_fetch_command(tmp: &str) -> String {
    format!("base64 {tmp}; rc=$?; rm -f {tmp}; exit $rc")
}

/// Guest `ffmpeg` command extracting frames at `fps` scaled to `width`.
pub fn ffmpeg_command(fps: f32, width: u32) -> String {
    format!(
        "timeout 60 ffmpeg -v error -i /tmp/{GUEST_BURST_MP4} \
         -vf fps={fps:.2},scale={width}:-2 /tmp/{GUEST_BURST_FRAMES}"
    )
}

/// Guest script for [`ffmpeg_command`] with the shared exit marker appended.
fn ffmpeg_script(fps: f32, width: u32) -> String {
    format!(
        "{}\ncode=$?\nprintf '\\n@@MESA_EXIT %d\\n' \"$code\"\n",
        ffmpeg_command(fps, width)
    )
}

/// Parse `wm size` output (`Physical size:` wins over nothing; `Override
/// size:` is the effective size when present).
pub fn parse_display_size(text: &str) -> Option<(u32, u32)> {
    let mut physical: Option<(u32, u32)> = None;
    let mut override_size: Option<(u32, u32)> = None;
    for line in text.lines() {
        let Some((kind, size)) = line.split_once(':') else {
            continue;
        };
        let parsed = size.trim().split_once('x').and_then(|(w, h)| {
            let width: u32 = w.trim().parse().ok()?;
            let height: u32 = h.trim().parse().ok()?;
            Some((width, height))
        });
        match kind.trim() {
            "Physical size" => physical = parsed,
            "Override size" => override_size = parsed,
            _ => {}
        }
    }
    override_size.or(physical)
}

/// Runner timeout for one recording: the `--time-limit` plus generous slack.
fn record_timeout(duration_sec: f32) -> Duration {
    Duration::from_secs_f32(clamp_duration(duration_sec) + 15.0)
}

/// Display size from `wm size`, scaled to the requested max width.
async fn scaled_display_size(
    service: &PilotService,
    call: &PilotCall,
    max_width: u32,
) -> (u32, u32) {
    let native = match service.run(call, "wm size").await {
        Ok(output) => parse_display_size(&output.stdout_text()),
        Err(_) => None,
    };
    let (width, height) = native.unwrap_or((1080, 2400));
    vision::scaled_size(width, height, vision::clamp_max_width(max_width))
}

/// Record one MP4 to `tmp` through the single device-side burst script
/// (trigger fired ~150ms in, recorder stopped with SIGINT, never SIGKILL).
async fn record_video(
    service: &PilotService,
    call: &PilotCall,
    params: &BurstParams,
    size: (u32, u32),
    trigger: &[String],
    tmp: &str,
) -> Result<RishOutput, String> {
    let script = burst_script(params.duration_sec, size, trigger, tmp);
    service
        .run_with_timeout(call, &script, record_timeout(params.duration_sec))
        .await
}

/// Remove the guest-side burst MP4 and extracted PNGs (best effort).
fn remove_guest_artifacts(tmp_dir: &Path, count: usize) {
    let _ = std::fs::remove_file(tmp_dir.join(GUEST_BURST_MP4));
    for index in 1..=count {
        let _ = std::fs::remove_file(tmp_dir.join(format!("mesa_burst_{index:03}.png")));
    }
}

/// Decode PNG bytes into a scaled frame.
fn decode_frame(png: &[u8], max_width: u32, timestamp_sec: f32) -> Option<BurstFrame> {
    let image = image::load_from_memory_with_format(png, ImageFormat::Png).ok()?;
    let (target_w, target_h) = vision::scaled_size(
        image.width(),
        image.height(),
        vision::clamp_max_width(max_width),
    );
    let scaled = if (target_w, target_h) == (image.width(), image.height()) {
        image
    } else {
        image.resize_exact(target_w, target_h, FilterType::Triangle)
    };
    Some(BurstFrame {
        image: scaled,
        timestamp_sec,
    })
}

/// Extract frames from the recorded MP4 with PRoot `ffmpeg` (blocking).
fn frames_from_mp4(
    data_dir: &Path,
    workspace: &ToolWorkspace,
    mp4: &[u8],
    params: &BurstParams,
    target_width: u32,
) -> Option<Vec<BurstFrame>> {
    let tmp_dir = crate::ubuntu::ubuntu_rootfs_dir(data_dir).join("tmp");
    std::fs::create_dir_all(&tmp_dir).ok()?;
    let mp4_path = tmp_dir.join(GUEST_BURST_MP4);
    std::fs::write(&mp4_path, mp4).ok()?;
    let (code, _) = run_guest(workspace, &ffmpeg_script(params.fps, target_width)).ok()?;
    let cap = frame_timestamps(params.fps, params.duration_sec).len() + 4;
    if code != Some(0) {
        remove_guest_artifacts(&tmp_dir, cap);
        return None;
    }
    let mut frames: Vec<BurstFrame> = Vec::new();
    for index in 1..=cap {
        let path = tmp_dir.join(format!("mesa_burst_{index:03}.png"));
        let Ok(bytes) = std::fs::read(&path) else {
            break;
        };
        let ts = (index - 1) as f32 / clamp_fps(params.fps);
        if let Some(frame) = decode_frame(&bytes, params.max_width, ts) {
            frames.push(frame);
        }
    }
    remove_guest_artifacts(&tmp_dir, cap);
    if frames.is_empty() {
        None
    } else {
        Some(frames)
    }
}

/// Whether `screenrecord` exited cleanly (`0`) or was stopped via
/// `SIGINT` (`130`) / `SIGTERM` (`143`) after writing the MP4.
pub fn is_record_exit_ok(code: i32) -> bool {
    matches!(code, 0 | 130 | 143)
}

/// Trigger commands for the `screencap` fallback: empty once `record_video`
/// has already run (and fired the gesture inside `burst_script`).
pub fn fallback_trigger(trigger: &[String], record_ran: bool) -> &[String] {
    if record_ran {
        &[]
    } else {
        trigger
    }
}

/// Best-effort removal of a host-side staging file on error paths.
///
/// Runs on its own token (see [`PilotService::run_cleanup`]): a stopped
/// call's token is cancelled, yet the recording it left behind must still go.
async fn cleanup_remote_tmp(service: &PilotService, tmp: &str) {
    let cmd = format!("rm -f {tmp}");
    service.run_cleanup(&cmd, CAPTURE_TIMEOUT).await;
}

/// Pull the recorded MP4 back base64-framed over the persistent shell and
/// extract its frames.
async fn recorded_frames(
    service: &PilotService,
    call: &PilotCall,
    workspace: Option<&ToolWorkspace>,
    params: &BurstParams,
    size: (u32, u32),
    trigger: &[String],
    record_ran: &mut bool,
) -> Result<Vec<BurstFrame>, String> {
    // Check for the guest ffmpeg workspace before recording so we never fire
    // `trigger_action` here and then fire it a second time in the screencap
    // fallback. Over the loopback MCP bridge, `workspace` is `None`, so fall
    // back to the daemon's live PRoot launcher mirrored onto `PilotService`.
    let Some(workspace) = workspace.cloned().or_else(|| service.guest_workspace()) else {
        return Err("guest ffmpeg extraction unavailable (no workspace)".to_owned());
    };
    let marker = new_marker();
    let tmp = format!("/data/local/tmp/mesa_pilot_{marker}.mp4");
    *record_ran = true;
    let record = match record_video(service, call, params, size, trigger, &tmp).await {
        Ok(output) => output,
        Err(err) => {
            // A recording Stop reached before it was sent created no file.
            if !rish::is_not_sent(&err) {
                cleanup_remote_tmp(service, &tmp).await;
            }
            return Err(err);
        }
    };
    if !is_record_exit_ok(record.code) {
        cleanup_remote_tmp(service, &tmp).await;
        return Err(format!(
            "screenrecord failed (exit {}): {}",
            record.code,
            record.combined().trim()
        ));
    }
    let fetch = match service.run(call, &burst_fetch_command(&tmp)).await {
        Ok(output) => output,
        Err(err) => {
            cleanup_remote_tmp(service, &tmp).await;
            return Err(err);
        }
    };
    if !fetch.ok() {
        cleanup_remote_tmp(service, &tmp).await;
        return Err(format!(
            "screenrecord fetch failed (exit {}): {}",
            fetch.code,
            fetch.combined().trim()
        ));
    }
    let mp4 = decode_b64_stdout(&fetch.stdout)?;
    if mp4.is_empty() {
        return Err("screenrecord produced no video data".to_owned());
    }
    let data_dir = service.data_dir().to_path_buf();
    let width = size.0;
    let params = params.clone();
    let joined = tokio::task::spawn_blocking(move || {
        frames_from_mp4(&data_dir, &workspace, &mp4, &params, width)
    })
    .await;
    match joined {
        Ok(Some(frames)) => Ok(frames),
        _ => Err("ffmpeg frame extraction failed".to_owned()),
    }
}

/// Fallback capture: a timed per-frame `screencap` loop at `1/fps`, each
/// frame base64-framed back over the persistent shell like a screenshot.
///
/// The already-parsed trigger commands fire once, after the first frame
/// (see [`fallback_trigger_index`]) and [`TRIGGER_DELAY`] later — the same
/// gesture the `screenrecord` script fires ~150ms in. The trigger is
/// built by the caller from `args` plus the cached snapshot, so this
/// fallback also works over the loopback MCP bridge where there is no
/// guest workspace.
async fn screencap_frames(
    service: &PilotService,
    call: &PilotCall,
    params: &BurstParams,
    trigger: &[String],
) -> Result<Vec<BurstFrame>, String> {
    let timestamps = frame_timestamps(params.fps, params.duration_sec);
    let total = timestamps.len() as u32;
    let interval = Duration::from_secs_f32(1.0 / clamp_fps(params.fps));
    let mut frames: Vec<BurstFrame> = Vec::new();
    for (index, ts) in timestamps.iter().enumerate() {
        if call.token.is_cancelled() {
            return Err(rish::CANCELLED.to_owned());
        }
        let marker = new_marker();
        let tmp = format!("/data/local/tmp/mesa_pilot_{marker}.png");
        let command = vision::screencap_command(None, &tmp);
        let output = service
            .run_with_timeout(call, &command, CAPTURE_TIMEOUT)
            .await?;
        if output.ok() {
            if let Ok(png) = decode_b64_stdout(&output.stdout) {
                if let Some(frame) = decode_frame(&png, params.max_width, *ts) {
                    frames.push(frame);
                }
            }
        }
        burst_progress(service, call, params, index as u32 + 1, total);
        if fallback_trigger_index(timestamps.len()) == Some(index) && !trigger.is_empty() {
            tokio::select! {
                biased;
                _ = call.token.cancelled() => return Err(rish::CANCELLED.to_owned()),
                _ = tokio::time::sleep(TRIGGER_DELAY) => {}
            }
            // Best effort, like the trigger inside the recording script:
            // a failed gesture must not discard the frames, but a Stop
            // during it surfaces on the next cancellation check.
            let _ = service
                .run_with_timeout(call, &trigger.join("; "), CAPTURE_TIMEOUT)
                .await;
            if call.token.is_cancelled() {
                return Err(rish::CANCELLED.to_owned());
            }
        }
        if index + 1 < timestamps.len() {
            tokio::select! {
                biased;
                _ = call.token.cancelled() => return Err(rish::CANCELLED.to_owned()),
                _ = tokio::time::sleep(interval) => {}
            }
        }
    }
    if frames.is_empty() {
        return Err("capture_burst produced no frames (screenrecord and \
                    screencap both unavailable)"
            .to_owned());
    }
    Ok(frames)
}

/// Staged burst payloads: `(mime, base64)` image pairs and their disk paths.
type StagedImages = (Vec<(String, String)>, Vec<String>);

/// Encode kept frames (grid sheets or individual JPEGs) and stage them.
fn stage_images(
    kept: &[BurstFrame],
    params: &BurstParams,
    dir: &Path,
) -> Result<StagedImages, String> {
    let payloads = if params.grid {
        contact_sheets(kept)
    } else {
        frame_jpegs(kept)?
    };
    if payloads.is_empty() {
        return Err("capture_burst produced no images after dedup".to_owned());
    }
    std::fs::create_dir_all(dir)
        .map_err(|err| format!("cannot create {}: {err}", dir.display()))?;
    let stamp = now_ms();
    let mut images: Vec<(String, String)> = Vec::with_capacity(payloads.len());
    let mut paths: Vec<String> = Vec::with_capacity(payloads.len());
    for (index, bytes) in payloads.iter().enumerate() {
        let path = dir.join(format!("burst-{stamp}-{index}.jpg"));
        std::fs::write(&path, bytes)
            .map_err(|err| format!("cannot write {}: {err}", path.display()))?;
        paths.push(path.display().to_string());
        images.push(("image/jpeg".to_owned(), STANDARD.encode(bytes)));
    }
    Ok((images, paths))
}

/// Live progress update for one burst: `Pilot: 4fps burst (2/4)`.
fn burst_progress(
    service: &PilotService,
    call: &PilotCall,
    params: &BurstParams,
    current: u32,
    total: u32,
) {
    let step = format!(
        "Pilot: {}fps burst ({current}/{total})",
        super::status::format_fps(clamp_fps(params.fps))
    );
    service.emit_call_status(
        call,
        super::PilotStatusUpdate::progress(step, current, total),
    );
}

/// Capture one burst and shape it for the MCP tool result.
///
/// Hides the pilot overlay for the whole capture through the RAII
/// `begin_capture`/`capture_guard` hooks and publishes per-frame burst
/// progress.
pub async fn capture_burst(
    service: &PilotService,
    call: &PilotCall,
    workspace: Option<&ToolWorkspace>,
    params: &BurstParams,
    trigger: &[String],
) -> Result<BurstResult, String> {
    call.ensure_live()?;
    let total = frame_timestamps(params.fps, params.duration_sec).len() as u32;
    burst_progress(service, call, params, 0, total);
    let _guard = service.begin_capture_for(call).await?;
    capture_burst_run(service, call, workspace, params, trigger).await
}

/// Capture, dedup and stage one burst (see [`capture_burst`]).
async fn capture_burst_run(
    service: &PilotService,
    call: &PilotCall,
    workspace: Option<&ToolWorkspace>,
    params: &BurstParams,
    trigger: &[String],
) -> Result<BurstResult, String> {
    let size = scaled_display_size(service, call, params.max_width).await;
    let mut record_ran = false;
    let frames = match recorded_frames(
        service,
        call,
        workspace,
        params,
        size,
        trigger,
        &mut record_ran,
    )
    .await
    {
        Ok(frames) => {
            let total = frame_timestamps(params.fps, params.duration_sec).len() as u32;
            burst_progress(
                service,
                call,
                params,
                (frames.len() as u32).min(total),
                total,
            );
            frames
        }
        Err(err) => {
            // Stop is not a recording failure: never retry through screencap.
            if call.is_cancelled() {
                return Err(err);
            }
            let fallback = fallback_trigger(trigger, record_ran);
            screencap_frames(service, call, params, fallback).await?
        }
    };
    let (kept, skipped) = dedup_frames(&frames, DEFAULT_DEDUP_THRESHOLD);
    let (images, paths) = stage_images(&kept, params, &service.screenshot_dir())?;
    let skipped_text = if skipped.is_empty() {
        "none".to_owned()
    } else {
        skipped
            .iter()
            .map(|ts| format_ts(*ts))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let layout = if params.grid { "grid" } else { "individual" };
    let text = format!(
        "capture_burst {:.2}fps for {:.2}s ({layout}): {} frames kept, \
         {} duplicates skipped ({}); {} image(s) attached\nstaged: {}",
        clamp_fps(params.fps),
        clamp_duration(params.duration_sec),
        kept.len(),
        skipped.len(),
        skipped_text,
        images.len(),
        paths.join(", ")
    );
    Ok(BurstResult { text, images })
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use image::codecs::png::PngEncoder;
    use image::{ExtendedColorType, ImageEncoder, ImageFormat, RgbImage};
    use serde_json::json;
    use tempfile::tempdir;
    use tokio_util::sync::CancellationToken;

    use super::{
        burst_fetch_command, burst_params, burst_script, clamp_duration, clamp_fps, contact_sheets,
        dedup_frames, fallback_trigger, fallback_trigger_index, ffmpeg_command, format_ts,
        frame_jpegs, frame_timestamps, is_record_exit_ok, parse_display_size, record_command,
        trigger_commands, BurstFrame, BurstParams, HOST_BURST_PATH, SIGINT_COMMAND,
    };
    use crate::pilot::rish::{RishFuture, RishOutput, RishRunner, DEFAULT_APP_ID};
    use crate::pilot::ui_tree::parse_ui_xml;
    use crate::pilot::PilotService;

    fn solid(width: u32, height: u32, rgb: [u8; 3], ts: f32) -> BurstFrame {
        BurstFrame {
            image: image::DynamicImage::ImageRgb8(RgbImage::from_pixel(
                width,
                height,
                image::Rgb(rgb),
            )),
            timestamp_sec: ts,
        }
    }

    fn png_bytes(width: u32, height: u32) -> Vec<u8> {
        let buffer = RgbImage::from_pixel(width, height, image::Rgb([24, 32, 48]));
        let mut png: Vec<u8> = Vec::new();
        PngEncoder::new(&mut png)
            .write_image(buffer.as_raw(), width, height, ExtendedColorType::Rgb8)
            .expect("png encodes");
        png
    }

    #[test]
    fn fps_and_duration_clamp_at_their_bounds() {
        assert_eq!(clamp_fps(0.0), 0.5);
        assert_eq!(clamp_fps(0.49), 0.5);
        assert_eq!(clamp_fps(0.5), 0.5);
        assert_eq!(clamp_fps(4.0), 4.0);
        assert_eq!(clamp_fps(24.0), 24.0);
        assert_eq!(clamp_fps(24.01), 24.0);
        assert_eq!(clamp_fps(f32::INFINITY), 24.0);
        assert_eq!(clamp_fps(f32::NAN), 2.0);
        assert_eq!(clamp_duration(0.0), 0.5);
        assert_eq!(clamp_duration(0.5), 0.5);
        assert_eq!(clamp_duration(6.0), 6.0);
        assert_eq!(clamp_duration(60.0), 6.0);
        assert_eq!(clamp_duration(f32::NAN), 1.0);
    }

    #[test]
    fn timestamps_cover_the_burst_at_fps_steps() {
        assert_eq!(frame_timestamps(4.0, 1.0), vec![0.0, 0.25, 0.5, 0.75]);
        assert_eq!(frame_timestamps(2.0, 1.5), vec![0.0, 0.5, 1.0]);
        assert_eq!(frame_timestamps(0.5, 0.5), vec![0.0]);
        // Out-of-range inputs clamp before the count is computed.
        assert_eq!(frame_timestamps(99.0, 99.0).len(), 144);
        assert_eq!(format_ts(0.25), "0.25s");
        assert_eq!(format_ts(5.75), "5.75s");
    }

    #[test]
    fn dedup_drops_identical_frames_and_keeps_changed_ones() {
        let frames = vec![
            solid(64, 64, [0, 0, 0], 0.0),
            solid(64, 64, [0, 0, 0], 0.25),
            solid(64, 64, [255, 255, 255], 0.5),
            solid(64, 64, [255, 255, 255], 0.75),
            solid(64, 64, [0, 0, 0], 1.0),
        ];
        let (kept, skipped) = dedup_frames(&frames, 2.0);
        let kept_ts: Vec<f32> = kept.iter().map(|frame| frame.timestamp_sec).collect();
        assert_eq!(kept_ts, vec![0.0, 0.5, 1.0]);
        assert_eq!(skipped, vec![0.25, 0.75]);
        assert!(dedup_frames(&[], 2.0).0.is_empty());
    }

    #[test]
    fn grid_of_three_frames_is_one_sheet_and_five_is_two() {
        let three: Vec<BurstFrame> = (0..3)
            .map(|index| solid(64, 48, [index as u8 * 40, 10, 20], index as f32 * 0.25))
            .collect();
        let sheets = contact_sheets(&three);
        assert_eq!(sheets.len(), 1);
        let decoded = image::load_from_memory_with_format(&sheets[0], ImageFormat::Jpeg)
            .expect("sheet decodes as JPEG");
        assert_eq!((decoded.width(), decoded.height()), (128, 152));

        let five: Vec<BurstFrame> = (0..5)
            .map(|index| solid(64, 48, [10, index as u8 * 40, 30], index as f32 * 0.25))
            .collect();
        let sheets = contact_sheets(&five);
        assert_eq!(sheets.len(), 2);
        for sheet in &sheets {
            let decoded = image::load_from_memory_with_format(sheet, ImageFormat::Jpeg)
                .expect("sheet decodes as JPEG");
            assert_eq!((decoded.width(), decoded.height()), (128, 152));
        }
        assert!(contact_sheets(&[]).is_empty());
        assert_eq!(frame_jpegs(&five).expect("jpegs").len(), 5);
    }

    #[test]
    fn trigger_action_parser_builds_input_commands() {
        let none = trigger_commands(&json!({}), &[], None).expect("no trigger");
        assert!(none.is_empty());
        let null = trigger_commands(&json!({"trigger_action": null}), &[], None).expect("null");
        assert!(null.is_empty());

        let tap = trigger_commands(
            &json!({"trigger_action": {"tap": {"x": 10, "y": 20}}}),
            &[],
            None,
        )
        .expect("tap");
        assert_eq!(tap, vec!["input tap 10 20".to_owned()]);

        let elements = parse_ui_xml(
            r#"<hierarchy><node text="Go" class="android.widget.Button" clickable="true" \
               enabled="true" bounds="[20,40][220,140]"/></hierarchy>"#,
        );
        let tap_ref = trigger_commands(
            &json!({"trigger_action": {"tap": {"ref_id": "e1"}}}),
            &elements,
            Some(2),
        )
        .expect("tap by ref");
        assert_eq!(tap_ref, vec!["input -d 2 tap 120 90".to_owned()]);

        let swipe = trigger_commands(
            &json!({"trigger_action": {"swipe": {"x1":0,"y1":1,"x2":2,"y2":3,"duration_ms":250}}}),
            &[],
            None,
        )
        .expect("swipe");
        assert_eq!(swipe, vec!["input swipe 0 1 2 3 250".to_owned()]);

        let key = trigger_commands(&json!({"trigger_action": {"press_key": "BACK"}}), &[], None)
            .expect("press_key");
        assert_eq!(key, vec!["input keyevent 4".to_owned()]);

        assert!(trigger_commands(&json!({"trigger_action": {}}), &[], None).is_err());
        assert!(trigger_commands(&json!({"trigger_action": {"tap": {}}}), &[], None).is_err());
        assert!(trigger_commands(&json!({"trigger_action": "tap"}), &[], None).is_err());
    }

    #[test]
    fn fallback_trigger_fires_once_after_the_first_frame() {
        assert_eq!(fallback_trigger_index(0), None);
        assert_eq!(fallback_trigger_index(1), Some(0));
        assert_eq!(fallback_trigger_index(24), Some(0));
    }

    #[test]
    fn trigger_ref_id_resolves_from_the_cached_snapshot_without_a_display() {
        // Loopback bridge shape: no guest workspace and no display id, so
        // `trigger_commands` resolves `ref_id` from the cached snapshot
        // elements alone (the `None` workspace case in `mcp.rs`).
        let elements = parse_ui_xml(
            r#"<hierarchy><node text="Go" class="android.widget.Button" clickable="true" \
               enabled="true" bounds="[20,40][220,140]"/></hierarchy>"#,
        );
        let tap = trigger_commands(
            &json!({"trigger_action": {"tap": {"ref_id": "e1"}}}),
            &elements,
            None,
        )
        .expect("tap by ref");
        assert_eq!(tap, vec!["input tap 120 90".to_owned()]);
    }

    #[test]
    fn params_default_clamp_and_reject_bad_layout() {
        let defaults = burst_params(&json!({})).expect("defaults");
        assert_eq!(defaults.fps, 2.0);
        assert_eq!(defaults.duration_sec, 1.0);
        assert_eq!(defaults.max_width, 720);
        assert!(defaults.grid);

        let clamped = burst_params(&json!({
            "duration_sec": 60.0, "fps": 99.0, "layout": "individual", "max_width": 8000
        }))
        .expect("clamped");
        assert_eq!(clamped.duration_sec, 6.0);
        assert_eq!(clamped.fps, 24.0);
        assert_eq!(clamped.max_width, 1440);
        assert!(!clamped.grid);

        assert!(burst_params(&json!({"layout": "filmstrip"})).is_err());
    }

    #[test]
    fn record_and_ffmpeg_commands_match_the_spec() {
        let record = record_command(2, 720, 1600, HOST_BURST_PATH);
        assert!(record.starts_with("screenrecord --time-limit 2 --bit-rate 4000000"));
        assert!(record.contains("--size 720x1600"));
        assert!(record.contains("/data/local/tmp/mesa_burst.mp4"));
        assert!(SIGINT_COMMAND.contains("kill -INT"));
        assert!(!SIGINT_COMMAND.contains("-KILL"));

        let ffmpeg = ffmpeg_command(4.0, 720);
        assert!(ffmpeg.contains("ffmpeg -v error -i /tmp/mesa_burst.mp4"));
        assert!(ffmpeg.contains("fps=4.00,scale=720:-2"));
        assert!(ffmpeg.contains("/tmp/mesa_burst_%03d.png"));
    }

    #[test]
    fn burst_script_is_one_device_script_with_sigint_stop() {
        let tmp = "/data/local/tmp/mesa_pilot_marker.mp4";
        let bare = burst_script(1.0, (720, 1600), &[], tmp);
        assert_eq!(
            bare,
            format!(
                "screenrecord --time-limit 1 --bit-rate 4000000 --size 720x1600 {tmp} \
                 & p=$!; sleep 0.15; sleep 1.00; kill -INT $p; wait $p"
            )
        );
        let triggered = burst_script(
            2.5,
            (1080, 2400),
            &["input tap 10 20".to_owned(), "input keyevent 4".to_owned()],
            tmp,
        );
        assert_eq!(
            triggered,
            format!(
                "screenrecord --time-limit 3 --bit-rate 4000000 --size 1080x2400 {tmp} \
                 & p=$!; sleep 0.15; input tap 10 20; input keyevent 4; \
                 sleep 2.50; kill -INT $p; wait $p"
            )
        );
        assert!(triggered.contains("kill -INT $p"));
        assert!(!triggered.contains("kill -9"));
        assert_eq!(
            burst_fetch_command(tmp),
            format!("base64 {tmp}; rc=$?; rm -f {tmp}; exit $rc")
        );
    }

    #[test]
    fn wm_size_parsing_prefers_the_override_size() {
        let text = "Physical size: 1080x2400\nOverride size: 720x1600\n";
        assert_eq!(parse_display_size(text), Some((720, 1600)));
        assert_eq!(
            parse_display_size("Physical size: 1080x2400"),
            Some((1080, 2400))
        );
        assert_eq!(parse_display_size("nothing"), None);
    }

    struct BurstMockRunner {
        png: Vec<u8>,
    }

    impl RishRunner for BurstMockRunner {
        fn run_shell<'a>(&'a self, cmd: &'a str, _cancel: &'a CancellationToken) -> RishFuture<'a> {
            let png = self.png.clone();
            Box::pin(async move {
                let stdout: Vec<u8> = if cmd == "wm size" {
                    b"Physical size: 1080x2400\n".to_vec()
                } else if cmd.contains("screenrecord") {
                    // The single burst script: recording exits cleanly.
                    Vec::new()
                } else if cmd.starts_with("base64 ") {
                    STANDARD.encode(b"fake-mp4-bytes").into_bytes()
                } else if cmd.contains("screencap -p") {
                    STANDARD.encode(&png).into_bytes()
                } else {
                    b"ok".to_vec()
                };
                Ok(RishOutput {
                    code: 0,
                    stdout,
                    stderr: String::new(),
                })
            })
        }
    }

    #[tokio::test]
    async fn burst_falls_back_to_a_timed_screencap_loop_without_a_workspace() {
        let dir = tempdir().expect("tempdir");
        let runner = Arc::new(BurstMockRunner {
            png: png_bytes(1080, 2400),
        });
        let service = Arc::new(PilotService::with_runner(
            dir.path(),
            DEFAULT_APP_ID,
            runner,
        ));
        let call = service.begin_call();
        let params = BurstParams {
            duration_sec: 1.0,
            fps: 2.0,
            max_width: 720,
            grid: true,
        };
        let result = super::capture_burst(&service, &call, None, &params, &[])
            .await
            .expect("burst succeeds via the fallback");
        // Two identical screencaps: one kept, one skipped duplicate.
        assert_eq!(result.images.len(), 1);
        assert_eq!(result.images[0].0, "image/jpeg");
        assert!(result.text.contains("1 frames kept"), "{}", result.text);
        assert!(result.text.contains("0.50s"), "{}", result.text);
        assert!(result.text.contains("staged:"), "{}", result.text);
    }

    /// Like [`BurstMockRunner`] but records every host command, so a test
    /// can prove the fallback trigger ran as its own command, once,
    /// between the first and second screencap frames.
    struct TriggerRecordingRunner {
        png: Vec<u8>,
        calls: Arc<Mutex<Vec<String>>>,
    }

    impl RishRunner for TriggerRecordingRunner {
        fn run_shell<'a>(&'a self, cmd: &'a str, _cancel: &'a CancellationToken) -> RishFuture<'a> {
            let png = self.png.clone();
            self.calls.lock().expect("calls").push(cmd.to_owned());
            Box::pin(async move {
                let stdout: Vec<u8> = if cmd == "wm size" {
                    b"Physical size: 1080x2400\n".to_vec()
                } else if cmd.contains("screenrecord") {
                    Vec::new()
                } else if cmd.starts_with("base64 ") {
                    STANDARD.encode(b"fake-mp4-bytes").into_bytes()
                } else if cmd.contains("screencap -p") {
                    STANDARD.encode(&png).into_bytes()
                } else {
                    b"ok".to_vec()
                };
                Ok(RishOutput {
                    code: 0,
                    stdout,
                    stderr: String::new(),
                })
            })
        }
    }

    #[tokio::test]
    async fn burst_fallback_fires_the_trigger_after_the_first_frame() {
        let dir = tempdir().expect("tempdir");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let runner = Arc::new(TriggerRecordingRunner {
            png: png_bytes(1080, 2400),
            calls: Arc::clone(&calls),
        });
        let service = Arc::new(PilotService::with_runner(
            dir.path(),
            DEFAULT_APP_ID,
            runner,
        ));
        let call = service.begin_call();
        let params = BurstParams {
            duration_sec: 1.0,
            fps: 2.0,
            max_width: 720,
            grid: true,
        };
        // No workspace (loopback bridge): the screenrecord path cannot
        // extract frames, so the screencap fallback must fire the trigger.
        let trigger = vec!["input tap 10 20".to_owned()];
        let result = super::capture_burst(&service, &call, None, &params, &trigger)
            .await
            .expect("burst succeeds via the fallback");
        assert_eq!(result.images.len(), 1);
        let recorded = calls.lock().expect("calls").clone();
        let screencaps: Vec<usize> = recorded
            .iter()
            .enumerate()
            .filter(|(_, cmd)| cmd.contains("screencap -p"))
            .map(|(index, _)| index)
            .collect();
        assert_eq!(screencaps.len(), 2, "{recorded:?}");
        let triggers: Vec<usize> = recorded
            .iter()
            .enumerate()
            .filter(|(_, cmd)| *cmd == "input tap 10 20")
            .map(|(index, _)| index)
            .collect();
        assert_eq!(triggers.len(), 1, "{recorded:?}");
        assert!(
            screencaps[0] < triggers[0] && triggers[0] < screencaps[1],
            "{recorded:?}"
        );
    }

    #[test]
    fn record_exit_accepts_zero_sigint_and_sigterm() {
        assert!(is_record_exit_ok(0));
        assert!(is_record_exit_ok(130));
        assert!(is_record_exit_ok(143));
        assert!(!is_record_exit_ok(1));
        assert!(!is_record_exit_ok(127));
        assert!(!is_record_exit_ok(-1));
    }

    #[test]
    fn fallback_trigger_skips_when_record_already_ran() {
        let trigger = vec!["input tap 10 20".to_owned()];
        assert_eq!(fallback_trigger(&trigger, false), trigger.as_slice());
        assert!(fallback_trigger(&trigger, true).is_empty());
        assert!(fallback_trigger(&[], false).is_empty());
    }
}
