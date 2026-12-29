//! Visual video-watching pipeline for `mesa-youtube`, `mesa-x`, and `mesa-reddit`.
//!
//! Turns a video into evenly spaced, timestamped JPEG contact sheets (or
//! individual frames) returned as inline MCP image blocks. Every call enforces:
//! - Strict argument validation (`url_or_id`, `start_sec`, `end_sec`, `frames` 1..=48, `layout`).
//! - Black/blank and repeated-frame detection so defective captures are never
//!   passed off as good pictures.
//! - A hard total image byte budget so responses stay AI-friendly.
//! - Clean timeout/cancellation handling (`kill_on_drop` + RAII temp cleanup).
//! - Zero leakage of cookies, auth tokens, or signed media stream URLs in
//!   answers or logs.

use std::fs;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use image::codecs::jpeg::JpegEncoder;
use image::imageops::{self, FilterType};
use image::{DynamicImage, ExtendedColorType, Rgb, RgbImage};
use mesa_core::now_ms;
use reqwest::Client;
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt as _;

use super::mcp::WebMcpOutcome;
use super::{WebMcpService, WebMcpSite};
use crate::shell::{build_exec_plan, GuestExec, LaunchOptions, ShellLauncher};
use crate::util::shell::shell_quote;

/// Default number of frames sampled when the caller omits `frames`.
pub const DEFAULT_FRAMES: usize = 12;
/// Hard ceiling on requested frames per call.
pub const MAX_FRAMES: usize = 48;
/// Hard ceiling on total encoded JPEG bytes returned across all images in one call (~2.0 MB base64).
pub const MAX_TOTAL_IMAGE_BYTES: usize = 1_500_000;
/// Direct MP4/WebM streams up to this size are fetched once locally for ultra-fast seeking.
const MAX_LOCAL_DOWNLOAD_BYTES: u64 = 18 * 1024 * 1024;
/// Overall wall-clock timeout for one `*_watch` call.
const WATCH_TIMEOUT: Duration = Duration::from_secs(75);
/// Per-HTTP request timeout for metadata / stream fetch.
const HTTP_TIMEOUT: Duration = Duration::from_secs(25);
/// Per-worker `ffmpeg` execution timeout.
const FFMPEG_WORKER_TIMEOUT: Duration = Duration::from_secs(45);
/// Maximum concurrent guest `ffmpeg` worker chunks.
const MAX_PARALLEL_WORKERS: usize = 4;

/// Edge length of the grayscale thumbnail used for black/duplicate checks.
const QUALITY_THUMB_SIZE: u32 = 48;
/// Mean luminance below this (with low peak and variance) marks a frame black.
const BLACK_MEAN_THRESHOLD: f32 = 8.0;
const BLACK_P98_THRESHOLD: u8 = 24;
const BLACK_STD_THRESHOLD: f32 = 5.0;
/// Almost-zero luminance std-dev + chroma spread marks a flat blank frame.
const FLAT_STD_THRESHOLD: f32 = 1.5;
const FLAT_CHROMA_RANGE: u8 = 4;
/// Consecutive-frame diff below BOTH thresholds marks a repeated/frozen frame.
/// Requiring low 98th-percentile diff avoids false positives when a small
/// subject moves against a plain background.
const DUPLICATE_MAD_THRESHOLD: f32 = 0.6;
const DUPLICATE_P98_DIFF_THRESHOLD: u8 = 8;

/// Height of the dark timestamp bar above each frame/cell.
const LABEL_BAR_HEIGHT: u32 = 24;
const MIN_CELL_WIDTH: u32 = 160;
const MIN_JPEG_QUALITY: u8 = 42;

const YT_ANDROID_UA: &str = "com.google.android.youtube/20.10.38 (Linux; U; Android 11) gzip";
const YT_IOS_UA: &str =
    "com.google.ios.youtube/20.10.4 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)";

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// How pictures are packed in the MCP answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchLayout {
    Grid,
    Individual,
}

impl WatchLayout {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Grid => "grid",
            Self::Individual => "individual",
        }
    }
}

/// Validated arguments shared by `youtube_watch`, `x_video_watch`, and `reddit_video_watch`.
#[derive(Debug, Clone, PartialEq)]
pub struct WatchParams {
    pub url_or_id: String,
    pub start_sec: Option<f64>,
    pub end_sec: Option<f64>,
    pub frames: usize,
    pub layout: WatchLayout,
}

/// Evenly spaced sampling plan clamped to a video's real duration.
#[derive(Debug, Clone, PartialEq)]
pub struct SamplePlan {
    pub duration_sec: f64,
    pub start_sec: f64,
    pub end_sec: f64,
    pub clamped_end: bool,
    pub times: Vec<f64>,
}

/// Clean, non-secret metadata describing the video being watched.
#[derive(Debug, Clone, Default)]
pub struct VideoMeta {
    pub site: &'static str,
    pub id: String,
    pub canonical_url: String,
    pub title: String,
    pub author: String,
    pub duration_sec: f64,
}

/// Internal playable media stream candidate (never returned or logged).
#[derive(Debug, Clone)]
pub struct VideoStreamCandidate {
    pub url: String,
    pub user_agent: Option<String>,
    pub width: u32,
    pub height: u32,
    pub content_length: Option<u64>,
    pub is_hls: bool,
    pub codec: String,
}

/// One decoded frame paired with its target timestamp in seconds.
#[derive(Debug, Clone)]
pub struct ExtractedFrame {
    pub image: DynamicImage,
    pub timestamp_sec: f64,
}

/// Quality metrics computed on one decoded frame.
#[derive(Debug, Clone)]
pub struct FrameMetrics {
    pub thumb: Vec<u8>,
    pub mean_luma: f32,
    pub std_luma: f32,
    pub p98_luma: u8,
    pub chroma_range: u8,
    pub is_black: bool,
    pub is_flat: bool,
}

impl FrameMetrics {
    pub fn is_blank(&self) -> bool {
        self.is_black || self.is_flat
    }
}

/// Result of inspecting extracted frames for black/blank and repeated pictures.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct QualityReport {
    pub extracted_count: usize,
    pub kept_count: usize,
    pub black_timestamps: Vec<f64>,
    pub repeated_timestamps: Vec<f64>,
    pub all_identical: bool,
    pub quality_status: &'static str,
    pub warnings: Vec<String>,
}

/// Encoded JPEG images that are guaranteed to fit within the byte budget.
#[derive(Debug, Clone)]
pub struct EncodedPictures {
    pub images: Vec<(String, String)>,
    pub total_bytes: usize,
    pub max_total_bytes: usize,
    pub kept_frames: Vec<ExtractedFrame>,
    pub grid_cols: usize,
    pub grid_rows: usize,
    pub trimmed_for_size_limit: bool,
}

/// RAII cleanup guard for temporary download/frame directories.
struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(path: PathBuf) -> Self {
        Self { path }
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Parse and strictly validate shared `*_watch` tool arguments.
pub fn parse_watch_params(args: &Value) -> Result<WatchParams, String> {
    let url_or_id = args
        .get("url_or_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "url_or_id must be a non-empty string".to_owned())?
        .to_owned();

    let start_sec = parse_optional_nonneg_f64(args, "start_sec")?;
    let end_sec = parse_optional_nonneg_f64(args, "end_sec")?;
    if let Some(end) = end_sec {
        if end <= 0.0 {
            return Err("end_sec must be greater than 0".to_owned());
        }
    }
    if let (Some(start), Some(end)) = (start_sec, end_sec) {
        if end <= start {
            return Err(format!(
                "end_sec ({end:.2}s) must be greater than start_sec ({start:.2}s)"
            ));
        }
    }

    let frames = match args.get("frames") {
        None | Some(Value::Null) => DEFAULT_FRAMES,
        Some(val) => {
            let n = parse_exact_integer(val)
                .ok_or_else(|| format!("frames must be an integer between 1 and {MAX_FRAMES}"))?;
            if !(1..=MAX_FRAMES as i64).contains(&n) {
                return Err(format!(
                    "frames must be between 1 and {MAX_FRAMES} (got {n})"
                ));
            }
            n as usize
        }
    };

    let layout = match args.get("layout") {
        None | Some(Value::Null) => WatchLayout::Grid,
        Some(Value::String(raw)) => match raw.trim().to_ascii_lowercase().as_str() {
            "grid" => WatchLayout::Grid,
            "individual" => WatchLayout::Individual,
            other => {
                return Err(format!(
                    "unsupported layout '{other}'; use 'grid' or 'individual'"
                ));
            }
        },
        Some(_) => return Err("layout must be 'grid' or 'individual'".to_owned()),
    };

    Ok(WatchParams {
        url_or_id,
        start_sec,
        end_sec,
        frames,
        layout,
    })
}

fn parse_optional_nonneg_f64(args: &Value, key: &str) -> Result<Option<f64>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(val) => {
            let num = val
                .as_f64()
                .ok_or_else(|| format!("{key} must be a non-negative number"))?;
            if !num.is_finite() || num < 0.0 {
                return Err(format!("{key} must be a non-negative finite number"));
            }
            Ok(Some(num))
        }
    }
}

fn parse_exact_integer(val: &Value) -> Option<i64> {
    if let Some(i) = val.as_i64() {
        return Some(i);
    }
    if let Some(u) = val.as_u64() {
        return i64::try_from(u).ok();
    }
    if let Some(f) = val.as_f64() {
        if f.is_finite() && f.fract() == 0.0 && (i64::MIN as f64..=i64::MAX as f64).contains(&f) {
            return Some(f as i64);
        }
    }
    None
}

/// Plan `frames` evenly spaced midpoint timestamps inside `[start_sec, end_sec]`.
///
/// Using slice midpoints (`start + (i + 0.5) * span / n`) avoids requesting
/// `t = 0.0` (often a black fade-in) and `t = duration` (EOF). Timestamps are
/// strictly ordered and safely bounded below EOF.
pub fn plan_sample_times(
    duration_sec: f64,
    start_sec: Option<f64>,
    end_sec: Option<f64>,
    frames: usize,
) -> Result<SamplePlan, String> {
    if !duration_sec.is_finite() || duration_sec <= 0.0 {
        return Err("Could not determine video duration.".to_owned());
    }
    let frames = frames.clamp(1, MAX_FRAMES);
    let start = start_sec.unwrap_or(0.0);
    if !start.is_finite() || start < 0.0 {
        return Err("start_sec must be a non-negative number".to_owned());
    }
    if start >= duration_sec {
        return Err(format!(
            "start_sec ({start:.2}s) is past the end of this {duration_sec:.2}s video"
        ));
    }
    let raw_end = end_sec.unwrap_or(duration_sec);
    if !raw_end.is_finite() || raw_end <= start {
        return Err("end_sec must be greater than start_sec".to_owned());
    }
    let clamped_end = raw_end > duration_sec;
    let end = raw_end.min(duration_sec);
    let span = end - start;
    if span <= 0.0 {
        return Err("Empty time range for this video".to_owned());
    }
    let safe_max = (duration_sec - 0.05).max(0.0);
    let times: Vec<f64> = (0..frames)
        .map(|i| {
            let t = start + (i as f64 + 0.5) * span / frames as f64;
            t.clamp(0.0, safe_max)
        })
        .collect();
    Ok(SamplePlan {
        duration_sec,
        start_sec: start,
        end_sec: end,
        clamped_end,
        times,
    })
}

/// Extract an 11-character YouTube video id from a URL or bare id.
pub fn extract_youtube_video_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if is_valid_yt_id(trimmed) {
        return Some(trimmed.to_owned());
    }
    for marker in ["v=", "youtu.be/", "/shorts/", "/live/", "/embed/", "/v/"] {
        if let Some(idx) = trimmed.find(marker) {
            let rest = &trimmed[idx + marker.len()..];
            let cand: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                .collect();
            if is_valid_yt_id(&cand) {
                return Some(cand);
            }
        }
    }
    None
}

fn is_valid_yt_id(s: &str) -> bool {
    s.len() == 11
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Scrub URLs, cookies, bearer tokens, and signed query keys from any text
/// before it can reach an MCP answer or log line.
pub fn sanitize_sensitive_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for line in raw.lines() {
        if !out.is_empty() {
            out.push('\n');
        }
        let mut words_out: Vec<String> = Vec::new();
        let mut redact_next = false;
        for token in line.split_whitespace() {
            let low = token.to_ascii_lowercase();
            let header_key = low.starts_with("cookie:")
                || low.starts_with("set-cookie:")
                || low.starts_with("authorization:")
                || low == "bearer"
                || low.starts_with("bearer:");
            if redact_next {
                redact_next = low == "bearer" || low.starts_with("bearer:");
                words_out.push("[redacted]".to_owned());
                continue;
            }
            if header_key {
                redact_next = true;
                words_out.push("[redacted]".to_owned());
                continue;
            }
            if low.contains("http://")
                || low.contains("https://")
                || low.contains("googlevideo.com")
                || low.contains("video.twimg.com")
                || low.contains("v.redd.it")
                || low.contains("signature=")
                || low.contains("sig=")
                || low.contains("lsig=")
                || low.contains("token=")
                || low.contains("api_key=")
                || low.contains("key=")
                || low.contains("cookie=")
            {
                words_out.push("[redacted]".to_owned());
            } else {
                words_out.push(token.to_owned());
            }
        }
        out.push_str(&words_out.join(" "));
    }
    // Keep error details concise.
    if out.len() > 600 {
        out.truncate(600);
        out.push('…');
    }
    out
}

/// Compute luminance and flatness metrics on a 48x48 thumbnail of one frame.
pub fn analyze_frame(image: &DynamicImage) -> FrameMetrics {
    let small_rgb = image
        .resize_exact(QUALITY_THUMB_SIZE, QUALITY_THUMB_SIZE, FilterType::Triangle)
        .to_rgb8();
    let pixels = small_rgb.as_raw();
    let count = (QUALITY_THUMB_SIZE * QUALITY_THUMB_SIZE) as usize;
    let mut thumb = Vec::with_capacity(count);
    let mut sum: f64 = 0.0;
    let mut min_r = 255u8;
    let mut max_r = 0u8;
    let mut min_g = 255u8;
    let mut max_g = 0u8;
    let mut min_b = 255u8;
    let mut max_b = 0u8;

    for px in pixels.chunks_exact(3) {
        let (r, g, b) = (px[0], px[1], px[2]);
        min_r = min_r.min(r);
        max_r = max_r.max(r);
        min_g = min_g.min(g);
        max_g = max_g.max(g);
        min_b = min_b.min(b);
        max_b = max_b.max(b);
        // ITU-R BT.601 luma
        let y = ((77u32 * u32::from(r) + 150u32 * u32::from(g) + 29u32 * u32::from(b)) >> 8) as u8;
        thumb.push(y);
        sum += f64::from(y);
    }

    let mean_luma = (sum / count as f64) as f32;
    let var: f64 = thumb
        .iter()
        .map(|&v| {
            let d = f64::from(v) - f64::from(mean_luma);
            d * d
        })
        .sum::<f64>()
        / count as f64;
    let std_luma = var.sqrt() as f32;

    let mut sorted = thumb.clone();
    sorted.sort_unstable();
    let p98_idx = ((count as f64 * 0.98) as usize).min(count - 1);
    let p98_luma = sorted[p98_idx];
    let chroma_range = (max_r - min_r).max(max_g - min_g).max(max_b - min_b);

    let is_black = mean_luma < BLACK_MEAN_THRESHOLD
        && p98_luma < BLACK_P98_THRESHOLD
        && std_luma < BLACK_STD_THRESHOLD;
    let is_flat = std_luma < FLAT_STD_THRESHOLD && chroma_range <= FLAT_CHROMA_RANGE;

    FrameMetrics {
        thumb,
        mean_luma,
        std_luma,
        p98_luma,
        chroma_range,
        is_black,
        is_flat,
    }
}

/// Mean absolute difference and 98th-percentile absolute pixel difference
/// between two equal-length grayscale thumbnails.
pub fn frame_diff_stats(a: &[u8], b: &[u8]) -> (f32, u8) {
    if a.is_empty() || a.len() != b.len() {
        return (f32::MAX, u8::MAX);
    }
    let mut diffs: Vec<u8> = a.iter().zip(b).map(|(l, r)| l.abs_diff(*r)).collect();
    let sum: u64 = diffs.iter().map(|&d| u64::from(d)).sum();
    let mad = sum as f32 / diffs.len() as f32;
    diffs.sort_unstable();
    let p98_idx = ((diffs.len() as f64 * 0.98) as usize).min(diffs.len() - 1);
    (mad, diffs[p98_idx])
}

/// True when two frames are visually indistinguishable (frozen/repeated).
pub fn is_repeated_frame(a: &[u8], b: &[u8]) -> bool {
    let (mad, p98) = frame_diff_stats(a, b);
    mad < DUPLICATE_MAD_THRESHOLD && p98 < DUPLICATE_P98_DIFF_THRESHOLD
}

/// Inspect extracted frames, drop black/blank and repeated copies, and produce
/// a transparent quality report (or error when no usable frames remain).
pub fn filter_and_check_frames(
    frames: Vec<ExtractedFrame>,
    requested: usize,
) -> Result<(Vec<ExtractedFrame>, QualityReport), String> {
    let extracted_count = frames.len();
    if extracted_count == 0 {
        return Err("No frames could be extracted from this video.".to_owned());
    }
    let mut kept: Vec<ExtractedFrame> = Vec::with_capacity(extracted_count);
    let mut black_timestamps: Vec<f64> = Vec::new();
    let mut repeated_timestamps: Vec<f64> = Vec::new();
    let mut prev_thumb: Option<Vec<u8>> = None;

    for frame in frames {
        let metrics = analyze_frame(&frame.image);
        if metrics.is_blank() {
            black_timestamps.push(round2(frame.timestamp_sec));
            continue;
        }
        if let Some(prev) = prev_thumb.as_ref() {
            if is_repeated_frame(prev, &metrics.thumb) {
                repeated_timestamps.push(round2(frame.timestamp_sec));
                continue;
            }
        }
        prev_thumb = Some(metrics.thumb);
        kept.push(frame);
    }

    if kept.is_empty() {
        return Err(format!(
            "All {extracted_count} extracted frames were black or blank; refusing to return bad pictures."
        ));
    }

    let all_identical = requested >= 2 && extracted_count >= 2 && kept.len() == 1;
    let mut warnings: Vec<String> = Vec::new();
    if !black_timestamps.is_empty() {
        let ts_list = join_times(&black_timestamps);
        warnings.push(format!(
            "{} black/blank frame(s) were detected and omitted ({ts_list}).",
            black_timestamps.len()
        ));
    }
    if all_identical {
        warnings.push(format!(
            "All {} non-blank timestamps showed the same still picture; {} repeated frame(s) were omitted.",
            1 + repeated_timestamps.len(),
            repeated_timestamps.len()
        ));
    } else if !repeated_timestamps.is_empty() {
        let ts_list = join_times(&repeated_timestamps);
        warnings.push(format!(
            "{} repeated/unchanged frame(s) were detected and omitted ({ts_list}).",
            repeated_timestamps.len()
        ));
    }

    let quality_status = if all_identical {
        "static_video"
    } else if !warnings.is_empty() {
        "warnings"
    } else {
        "ok"
    };

    let report = QualityReport {
        extracted_count,
        kept_count: kept.len(),
        black_timestamps,
        repeated_timestamps,
        all_identical,
        quality_status,
        warnings,
    };
    Ok((kept, report))
}

fn join_times(times: &[f64]) -> String {
    times
        .iter()
        .map(|&t| format_timestamp_label(t))
        .collect::<Vec<_>>()
        .join(", ")
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// Compact timestamp label (`00:00.1`, `01:23.4`, or `1:05:12` for >= 1 hour).
pub fn format_timestamp_label(sec: f64) -> String {
    let clamped = if sec.is_finite() && sec > 0.0 {
        sec
    } else {
        0.0
    };
    let tenths = (clamped * 10.0).round() as u64;
    let total_secs = tenths / 10;
    let frac = tenths % 10;
    let h = total_secs / 3600;
    let m = (total_secs % 3600) / 60;
    let s = total_secs % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}.{frac}")
    }
}

/// Aspect-aware grid columns × rows per contact sheet.
pub fn grid_dimensions(cell_w: u32, cell_h: u32, count: usize) -> (usize, usize) {
    match count {
        0 | 1 => (1, 1),
        2 => (2, 1),
        3 | 4 => (2, 2),
        _ if cell_h > cell_w => (3, 2), // Portrait (e.g. Shorts): 3x2 = 6 per sheet
        _ => (2, 3),                    // Landscape/square: 2x3 = 6 per sheet
    }
}

/// 5x7 bitmap font rows (bit 4 = leftmost pixel) for frame indices & timestamps.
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
        ':' => [0, 0b00100, 0b00100, 0, 0b00100, 0b00100, 0],
        '.' => [0, 0, 0, 0, 0, 0b01100, 0b01100],
        '#' => [
            0b01010, 0b01010, 0b11111, 0b01010, 0b11111, 0b01010, 0b01010,
        ],
        '-' => [0, 0, 0, 0b11111, 0, 0, 0],
        's' | 'S' => [0, 0, 0b01110, 0b10000, 0b01110, 0b00001, 0b01110],
        _ => [0; 7],
    }
}

fn draw_label(canvas: &mut RgbImage, x: u32, y: u32, text: &str, scale: u32, color: Rgb<u8>) {
    let mut cursor = x;
    for ch in text.chars() {
        for (row, bits) in glyph_rows(ch).iter().enumerate() {
            for col in 0..5u32 {
                if bits & (0x10 >> col) == 0 {
                    continue;
                }
                for dy in 0..scale {
                    for dx in 0..scale {
                        let px = cursor + col * scale + dx;
                        let py = y + row as u32 * scale + dy;
                        if px < canvas.width() && py < canvas.height() {
                            canvas.put_pixel(px, py, color);
                        }
                    }
                }
            }
        }
        cursor += 6 * scale;
    }
}

fn encode_jpeg_rgb(rgb: &RgbImage, quality: u8) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut enc = JpegEncoder::new_with_quality(&mut out, quality.clamp(MIN_JPEG_QUALITY, 90));
    enc.encode(
        rgb.as_raw(),
        rgb.width(),
        rgb.height(),
        ExtendedColorType::Rgb8,
    )
    .map_err(|err| format!("JPEG encoding failed: {err}"))?;
    Ok(out)
}

fn scaled_dims(src_w: u32, src_h: u32, target_w: u32) -> (u32, u32) {
    let w = src_w.max(1);
    let h = src_h.max(1);
    let tw = target_w.clamp(1, w);
    let th = ((u64::from(h) * u64::from(tw) + u64::from(w) / 2) / u64::from(w)).max(1) as u32;
    (tw, th)
}

fn render_grid_sheets(
    frames: &[ExtractedFrame],
    target_cell_w: u32,
    quality: u8,
) -> Result<(Vec<Vec<u8>>, usize, usize), String> {
    if frames.is_empty() {
        return Ok((Vec::new(), 1, 1));
    }
    let src_w = frames[0].image.width().max(1);
    let src_h = frames[0].image.height().max(1);
    let (cell_w, cell_h) = scaled_dims(src_w, src_h, target_cell_w);
    let (cols, max_rows) = grid_dimensions(cell_w, cell_h, frames.len());
    let per_sheet = cols * max_rows;
    let gap: u32 = 4;
    let scale = if cell_w < 200 { 1 } else { 2 };
    let bar_h = if scale == 1 { 14 } else { LABEL_BAR_HEIGHT };
    let text_y = (bar_h.saturating_sub(7 * scale)) / 2;

    let mut sheets = Vec::new();
    for (sheet_idx, chunk) in frames.chunks(per_sheet).enumerate() {
        let actual_cols = cols.min(chunk.len().max(1));
        let actual_rows = chunk.len().div_ceil(actual_cols).max(1);
        let sheet_w = actual_cols as u32 * cell_w + (actual_cols.saturating_sub(1) as u32) * gap;
        let sheet_h =
            actual_rows as u32 * (cell_h + bar_h) + (actual_rows.saturating_sub(1) as u32) * gap;
        let mut canvas = RgbImage::from_pixel(sheet_w, sheet_h, Rgb([18, 18, 22]));

        for (slot, frame) in chunk.iter().enumerate() {
            let col = (slot % actual_cols) as u32;
            let row = (slot / actual_cols) as u32;
            let x = col * (cell_w + gap);
            let y = row * (cell_h + bar_h + gap);
            let cell = frame
                .image
                .resize_exact(cell_w, cell_h, FilterType::Triangle)
                .to_rgb8();
            imageops::overlay(&mut canvas, &cell, i64::from(x), i64::from(y + bar_h));
            let global_num = sheet_idx * per_sheet + slot + 1;
            let label = format!(
                "#{global_num} {}",
                format_timestamp_label(frame.timestamp_sec)
            );
            draw_label(
                &mut canvas,
                x + 6,
                y + text_y,
                &label,
                scale,
                Rgb([255, 255, 255]),
            );
        }
        sheets.push(encode_jpeg_rgb(&canvas, quality)?);
    }
    Ok((sheets, cols, max_rows))
}

fn render_individual_frames(
    frames: &[ExtractedFrame],
    target_w: u32,
    quality: u8,
) -> Result<Vec<Vec<u8>>, String> {
    let mut out = Vec::with_capacity(frames.len());
    for (idx, frame) in frames.iter().enumerate() {
        let (w, h) = scaled_dims(frame.image.width(), frame.image.height(), target_w);
        let scale = if w < 200 { 1 } else { 2 };
        let bar_h = if scale == 1 { 14 } else { LABEL_BAR_HEIGHT };
        let text_y = (bar_h.saturating_sub(7 * scale)) / 2;
        let mut canvas = RgbImage::from_pixel(w, h + bar_h, Rgb([18, 18, 22]));
        let resized = frame
            .image
            .resize_exact(w, h, FilterType::Triangle)
            .to_rgb8();
        imageops::overlay(&mut canvas, &resized, 0, i64::from(bar_h));
        let label = format!(
            "#{} {}",
            idx + 1,
            format_timestamp_label(frame.timestamp_sec)
        );
        draw_label(&mut canvas, 6, text_y, &label, scale, Rgb([255, 255, 255]));
        out.push(encode_jpeg_rgb(&canvas, quality)?);
    }
    Ok(out)
}

/// Evenly thin `frames` down to `target_len`, preserving first and last frames.
fn thin_evenly(frames: &[ExtractedFrame], target_len: usize) -> Vec<ExtractedFrame> {
    if target_len >= frames.len() || frames.is_empty() {
        return frames.to_vec();
    }
    if target_len <= 1 {
        return vec![frames[0].clone()];
    }
    let last = frames.len() - 1;
    (0..target_len)
        .map(|i| {
            let idx = (i * last + (target_len - 1) / 2) / (target_len - 1);
            frames[idx.min(last)].clone()
        })
        .collect()
}

/// Render pictures for `layout` and adapt quality/width (and, as a last resort,
/// frame count) so total JPEG bytes strictly obey `max_total_bytes`.
pub fn encode_within_budget(
    frames: &[ExtractedFrame],
    layout: WatchLayout,
    max_total_bytes: usize,
) -> Result<EncodedPictures, String> {
    if frames.is_empty() {
        return Err("No frames available to encode.".to_owned());
    }
    let is_portrait = frames[0].image.height() > frames[0].image.width();
    let initial_width = match layout {
        WatchLayout::Grid => {
            if is_portrait {
                320
            } else {
                480
            }
        }
        WatchLayout::Individual => {
            if frames.len() > 24 {
                360
            } else if frames.len() > 12 {
                480
            } else {
                640
            }
        }
    };

    let steps: [(u32, u8); 5] = [
        (initial_width, 74),
        (initial_width, 60),
        ((initial_width * 3 / 4).max(MIN_CELL_WIDTH), 56),
        ((initial_width / 2).max(MIN_CELL_WIDTH), 48),
        (MIN_CELL_WIDTH, MIN_JPEG_QUALITY),
    ];

    let mut last_total = usize::MAX;
    for &(w, q) in &steps {
        let (payloads, cols, rows) = match layout {
            WatchLayout::Grid => render_grid_sheets(frames, w, q)?,
            WatchLayout::Individual => (render_individual_frames(frames, w, q)?, 1, 1),
        };
        let total: usize = payloads.iter().map(Vec::len).sum();
        last_total = total;
        if total <= max_total_bytes {
            let images = payloads
                .into_iter()
                .map(|bytes| ("image/jpeg".to_owned(), STANDARD.encode(bytes)))
                .collect();
            return Ok(EncodedPictures {
                images,
                total_bytes: total,
                max_total_bytes,
                kept_frames: frames.to_vec(),
                grid_cols: cols,
                grid_rows: rows,
                trimmed_for_size_limit: false,
            });
        }
    }

    // Even at minimum cell width and quality, total exceeded the cap: thin
    // frames proportionally while keeping chronological start and end.
    let mut working = frames.to_vec();
    while working.len() > 1 {
        let est = ((working.len() as u128 * max_total_bytes as u128) / (last_total.max(1) as u128))
            as usize;
        let next_len = est.clamp(1, working.len() - 1);
        working = thin_evenly(&working, next_len);
        let (payloads, cols, rows) = match layout {
            WatchLayout::Grid => render_grid_sheets(&working, MIN_CELL_WIDTH, MIN_JPEG_QUALITY)?,
            WatchLayout::Individual => (
                render_individual_frames(&working, MIN_CELL_WIDTH, MIN_JPEG_QUALITY)?,
                1,
                1,
            ),
        };
        let total: usize = payloads.iter().map(Vec::len).sum();
        last_total = total;
        if total <= max_total_bytes {
            let images = payloads
                .into_iter()
                .map(|bytes| ("image/jpeg".to_owned(), STANDARD.encode(bytes)))
                .collect();
            return Ok(EncodedPictures {
                images,
                total_bytes: total,
                max_total_bytes,
                kept_frames: working,
                grid_cols: cols,
                grid_rows: rows,
                trimmed_for_size_limit: true,
            });
        }
    }

    // Final fallback for a single frame under an ultra-small cap.
    let (payloads, cols, rows) = match layout {
        WatchLayout::Grid => render_grid_sheets(&working, 96, MIN_JPEG_QUALITY)?,
        WatchLayout::Individual => (
            render_individual_frames(&working, 96, MIN_JPEG_QUALITY)?,
            1,
            1,
        ),
    };
    let total: usize = payloads.iter().map(Vec::len).sum();
    if total > max_total_bytes {
        return Err(format!(
            "Rendered image ({total} bytes) exceeded total size limit ({max_total_bytes} bytes)."
        ));
    }
    let images = payloads
        .into_iter()
        .map(|bytes| ("image/jpeg".to_owned(), STANDARD.encode(bytes)))
        .collect();
    let trimmed_for_size_limit = working.len() < frames.len();
    Ok(EncodedPictures {
        images,
        total_bytes: total,
        max_total_bytes,
        kept_frames: working,
        grid_cols: cols,
        grid_rows: rows,
        trimmed_for_size_limit,
    })
}

/// Parse YouTube Innertube `/player` JSON into clean metadata + ranked stream candidates.
pub fn parse_youtube_player_response(
    val: &Value,
    video_id: &str,
    user_agent: Option<&str>,
) -> Result<(VideoMeta, Vec<VideoStreamCandidate>), String> {
    let playability = val.get("playabilityStatus").unwrap_or(&Value::Null);
    let status = playability
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("");
    let reason = playability
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();

    let vd = val.get("videoDetails").unwrap_or(&Value::Null);
    let is_live_now = vd.get("isLive").and_then(Value::as_bool).unwrap_or(false);
    let duration_sec = vd
        .get("lengthSeconds")
        .and_then(|v| {
            v.as_str()
                .and_then(|s| s.parse::<f64>().ok())
                .or_else(|| v.as_f64())
        })
        .unwrap_or(0.0);

    if is_live_now
        || (vd
            .get("isLiveContent")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            && duration_sec <= 0.0)
    {
        return Err(
            "Live YouTube streams cannot be watched frame-by-frame yet; wait until the stream ends."
                .to_owned(),
        );
    }

    if !status.is_empty() && status != "OK" {
        let clean = sanitize_sensitive_text(reason);
        let msg = if status == "LOGIN_REQUIRED" || clean.to_ascii_lowercase().contains("sign in") {
            if clean.is_empty() {
                "This YouTube video requires sign-in — open YouTube in Mesa's MCP menu to sign in."
                    .to_owned()
            } else {
                format!("{clean} (open YouTube in Mesa's MCP menu to sign in)")
            }
        } else if clean.is_empty() {
            format!("YouTube video is not playable ({status}).")
        } else {
            format!("YouTube video is not playable: {clean}")
        };
        return Err(msg);
    }

    let meta = VideoMeta {
        site: "youtube",
        id: video_id.to_owned(),
        canonical_url: format!("https://www.youtube.com/watch?v={video_id}"),
        title: vd
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        author: vd
            .get("author")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        duration_sec,
    };

    let sd = val.get("streamingData").unwrap_or(&Value::Null);
    let mut candidates: Vec<VideoStreamCandidate> = Vec::new();
    for key in ["adaptiveFormats", "formats"] {
        if let Some(arr) = sd.get(key).and_then(Value::as_array) {
            for item in arr {
                let Some(url) = item
                    .get("url")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|u| u.starts_with("https://"))
                else {
                    continue;
                };
                let mime = item.get("mimeType").and_then(Value::as_str).unwrap_or("");
                if !mime.starts_with("video/") {
                    continue;
                }
                let width = item.get("width").and_then(Value::as_u64).unwrap_or(0) as u32;
                let height = item.get("height").and_then(Value::as_u64).unwrap_or(0) as u32;
                let content_length = item.get("contentLength").and_then(|v| {
                    v.as_str()
                        .and_then(|s| s.parse::<u64>().ok())
                        .or_else(|| v.as_u64())
                });
                candidates.push(VideoStreamCandidate {
                    url: url.to_owned(),
                    user_agent: user_agent.map(str::to_owned),
                    width,
                    height,
                    content_length,
                    is_hls: false,
                    codec: mime.to_owned(),
                });
            }
        }
    }

    rank_candidates(&mut candidates);

    if let Some(hls) = sd
        .get("hlsManifestUrl")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|u| u.starts_with("https://"))
    {
        candidates.push(VideoStreamCandidate {
            url: hls.to_owned(),
            user_agent: user_agent.map(str::to_owned),
            width: 0,
            height: 0,
            content_length: None,
            is_hls: true,
            codec: "hls".to_owned(),
        });
    }

    Ok((meta, candidates))
}

/// Rank direct video candidates: prefer H.264 MP4 around 480p short-side, then
/// VP9 WebM around 480p, avoiding bloated 4K streams and blurry 144p streams.
fn rank_candidates(candidates: &mut [VideoStreamCandidate]) {
    candidates.sort_by_key(|c| {
        let low = c.codec.to_ascii_lowercase();
        let codec_rank: u32 = if low.contains("video/mp4") && low.contains("avc1") {
            0
        } else if low.contains("vp9") || low.contains("vp09") {
            1
        } else if low.contains("video/mp4") {
            2
        } else {
            3
        };
        let short_side = c.width.min(c.height);
        let res_bucket: u32 = match short_side {
            360..=720 => 0,
            240..=359 => 1,
            721..=1080 => 2,
            1..=239 => 3,
            _ => 4,
        };
        let dist_480 = short_side.abs_diff(480);
        let size_mb = c.content_length.unwrap_or(u64::MAX) / (1024 * 1024);
        (res_bucket, codec_rank, dist_480, size_mb)
    });
}

/// `youtube_watch`: watch a YouTube video (or Short) as timestamped pictures.
pub async fn watch_youtube(args: &Value, service: &WebMcpService) -> Result<WebMcpOutcome, String> {
    let started = Instant::now();
    let params = parse_watch_params(args)?;
    let video_id = extract_youtube_video_id(&params.url_or_id)
        .ok_or_else(|| "Could not parse a YouTube video id from url_or_id.".to_owned())?;

    tokio::time::timeout(WATCH_TIMEOUT, async {
        let (meta, candidates) = resolve_youtube_streams(&video_id, service).await?;
        run_watch_pipeline(&params, &meta, &candidates, service, started).await
    })
    .await
    .map_err(|_| "youtube_watch timed out before finishing.".to_owned())?
}

/// `x_video_watch`: watch an X (Twitter) video post as timestamped pictures.
pub async fn watch_x(args: &Value, service: &WebMcpService) -> Result<WebMcpOutcome, String> {
    let started = Instant::now();
    let params = parse_watch_params(args)?;

    tokio::time::timeout(WATCH_TIMEOUT, async {
        let raw = service
            .call_rpc(
                WebMcpSite::X,
                "x_thread",
                json!({ "url_or_id": params.url_or_id, "limit": 1 }),
            )
            .await
            .map_err(|err| sanitize_sensitive_text(&err))?;
        let parsed: Value = serde_json::from_str(&raw)
            .map_err(|_| "Could not parse X post data for video watch.".to_owned())?;
        let focal = parsed
            .get("posts")
            .and_then(|p| p.get(0))
            .ok_or_else(|| "Could not find this X post.".to_owned())?;
        let (meta, candidates) = extract_x_watch_streams(focal, &params.url_or_id)?;
        run_watch_pipeline(&params, &meta, &candidates, service, started).await
    })
    .await
    .map_err(|_| "x_video_watch timed out before finishing.".to_owned())?
}

/// `reddit_video_watch`: watch a Reddit video post as timestamped pictures.
pub async fn watch_reddit(args: &Value, service: &WebMcpService) -> Result<WebMcpOutcome, String> {
    let started = Instant::now();
    let params = parse_watch_params(args)?;

    tokio::time::timeout(WATCH_TIMEOUT, async {
        let raw = service
            .call_rpc(
                WebMcpSite::Reddit,
                "reddit_post",
                json!({ "url_or_id": params.url_or_id, "comment_limit": 1 }),
            )
            .await
            .map_err(|err| sanitize_sensitive_text(&err))?;
        let parsed: Value = serde_json::from_str(&raw)
            .map_err(|_| "Could not parse Reddit post data for video watch.".to_owned())?;
        let post = parsed
            .get("post")
            .filter(|p| p.is_object())
            .ok_or_else(|| "Could not find this Reddit post.".to_owned())?;
        let (meta, candidates) = extract_reddit_watch_streams(post)?;
        run_watch_pipeline(&params, &meta, &candidates, service, started).await
    })
    .await
    .map_err(|_| "reddit_video_watch timed out before finishing.".to_owned())?
}

async fn resolve_youtube_streams(
    video_id: &str,
    service: &WebMcpService,
) -> Result<(VideoMeta, Vec<VideoStreamCandidate>), String> {
    let client = build_http_client()?;
    let clients = [
        (
            json!({
                "clientName": "ANDROID",
                "clientVersion": "20.10.38",
                "androidSdkVersion": 30,
                "hl": "en",
                "gl": "US"
            }),
            YT_ANDROID_UA,
        ),
        (
            json!({
                "clientName": "IOS",
                "clientVersion": "20.10.4",
                "deviceModel": "iPhone16,2",
                "hl": "en",
                "gl": "US"
            }),
            YT_IOS_UA,
        ),
    ];

    let mut last_err = String::new();
    for (client_ctx, ua) in clients {
        let body = json!({
            "videoId": video_id,
            "context": { "client": client_ctx }
        });
        let res = client
            .post("https://www.youtube.com/youtubei/v1/player?prettyPrint=false")
            .header("user-agent", ua)
            .json(&body)
            .send()
            .await;
        match res {
            Ok(resp) if resp.status().is_success() => {
                if let Ok(val) = resp.json::<Value>().await {
                    match parse_youtube_player_response(&val, video_id, Some(ua)) {
                        Ok((meta, cands)) if !cands.is_empty() => return Ok((meta, cands)),
                        Ok(_) => {
                            last_err = "YouTube returned no direct video streams.".to_owned();
                        }
                        Err(err) => {
                            // Live streams are definitively rejected immediately.
                            if err.contains("Live YouTube streams") {
                                return Err(err);
                            }
                            last_err = err;
                        }
                    }
                }
            }
            Ok(resp) => {
                last_err = format!("YouTube player HTTP {}", resp.status().as_u16());
            }
            Err(err) => {
                last_err = sanitize_sensitive_text(&format!("YouTube request failed: {err}"));
            }
        }
    }

    // Fallback: ask the YouTube WebView (which carries optional signed-in session cookies).
    if let Ok(raw) = service
        .call_rpc(
            WebMcpSite::Youtube,
            "youtube_watch_info",
            json!({ "url_or_id": video_id }),
        )
        .await
    {
        if let Ok(val) = serde_json::from_str::<Value>(&raw) {
            let ua = val.get("user_agent").and_then(Value::as_str);
            match parse_youtube_player_response(&val, video_id, ua) {
                Ok((meta, cands)) if !cands.is_empty() => return Ok((meta, cands)),
                Ok(_) => {}
                Err(err) => return Err(err),
            }
        }
    }

    Err(if last_err.is_empty() {
        "Could not load playable video streams for this YouTube video.".to_owned()
    } else {
        last_err
    })
}

fn extract_x_watch_streams(
    focal: &Value,
    fallback_url: &str,
) -> Result<(VideoMeta, Vec<VideoStreamCandidate>), String> {
    let first = focal
        .get("videos")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .ok_or_else(|| "This X post does not contain a video.".to_owned())?;

    let mut candidates = Vec::new();
    for key in ["watch_mp4_url", "mp4_url"] {
        if let Some(url) = first
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|u| u.starts_with("https://"))
        {
            if !candidates
                .iter()
                .any(|c: &VideoStreamCandidate| c.url == url)
            {
                candidates.push(VideoStreamCandidate {
                    url: url.to_owned(),
                    user_agent: None,
                    width: 0,
                    height: 0,
                    content_length: None,
                    is_hls: false,
                    codec: "video/mp4".to_owned(),
                });
            }
        }
    }
    if let Some(hls) = first
        .get("hls_url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|u| u.starts_with("https://"))
    {
        candidates.push(VideoStreamCandidate {
            url: hls.to_owned(),
            user_agent: None,
            width: 0,
            height: 0,
            content_length: None,
            is_hls: true,
            codec: "hls".to_owned(),
        });
    }
    if candidates.is_empty() {
        return Err("This X post does not have a readable video stream.".to_owned());
    }

    let id = focal
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let raw_url = focal
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or(fallback_url);
    let canonical_url = strip_url_query(raw_url);
    let author = focal
        .get("handle")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| focal.get("author_name").and_then(Value::as_str))
        .unwrap_or("")
        .to_owned();
    let title: String = focal
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .lines()
        .next()
        .unwrap_or("")
        .chars()
        .take(140)
        .collect();
    let duration_sec = first
        .get("duration_sec")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);

    Ok((
        VideoMeta {
            site: "x",
            id,
            canonical_url,
            title,
            author,
            duration_sec,
        },
        candidates,
    ))
}

fn extract_reddit_watch_streams(
    post: &Value,
) -> Result<(VideoMeta, Vec<VideoStreamCandidate>), String> {
    let Some(video) = post.get("video").filter(|v| v.is_object()) else {
        let external = post.get("url").and_then(Value::as_str).unwrap_or("");
        if external.contains("youtube.com") || external.contains("youtu.be") {
            return Err(
                "This Reddit post links to a YouTube video instead of a Reddit video. Use youtube_watch for it."
                    .to_owned(),
            );
        }
        return Err("This Reddit post does not contain a video.".to_owned());
    };

    let width = video.get("width").and_then(Value::as_u64).unwrap_or(0) as u32;
    let height = video.get("height").and_then(Value::as_u64).unwrap_or(0) as u32;
    let mut candidates = Vec::new();
    if let Some(mp4) = video
        .get("mp4_url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|u| u.starts_with("https://"))
    {
        candidates.push(VideoStreamCandidate {
            url: mp4.to_owned(),
            user_agent: None,
            width,
            height,
            content_length: None,
            is_hls: false,
            codec: "video/mp4".to_owned(),
        });
    }
    if let Some(hls) = video
        .get("hls_url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|u| u.starts_with("https://"))
    {
        candidates.push(VideoStreamCandidate {
            url: hls.to_owned(),
            user_agent: None,
            width,
            height,
            content_length: None,
            is_hls: true,
            codec: "hls".to_owned(),
        });
    }
    if candidates.is_empty() {
        return Err("This Reddit post does not have a readable video stream.".to_owned());
    }

    let id = post
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let permalink = post.get("permalink").and_then(Value::as_str).unwrap_or("");
    let canonical_url = if !permalink.is_empty() {
        strip_url_query(permalink)
    } else if !id.is_empty() {
        format!("https://www.reddit.com/comments/{id}/")
    } else {
        String::new()
    };
    let author = post
        .get("author")
        .and_then(Value::as_str)
        .map(|a| {
            if a.is_empty() || a.starts_with("u/") {
                a.to_owned()
            } else {
                format!("u/{a}")
            }
        })
        .unwrap_or_default();
    let title = post
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let duration_sec = video
        .get("duration_sec")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);

    Ok((
        VideoMeta {
            site: "reddit",
            id,
            canonical_url,
            title,
            author,
            duration_sec,
        },
        candidates,
    ))
}

fn strip_url_query(raw: &str) -> String {
    raw.split(['?', '#']).next().unwrap_or(raw).to_owned()
}

fn build_http_client() -> Result<Client, String> {
    Client::builder()
        .timeout(HTTP_TIMEOUT)
        .no_proxy()
        .build()
        .map_err(|err| sanitize_sensitive_text(&format!("HTTP client failed: {err}")))
}

async fn run_watch_pipeline(
    params: &WatchParams,
    meta: &VideoMeta,
    candidates: &[VideoStreamCandidate],
    service: &WebMcpService,
    started: Instant,
) -> Result<WebMcpOutcome, String> {
    let Some((data_dir, launcher)) = service.guest_runtime() else {
        return Err("Ubuntu guest is not ready to extract video pictures yet.".to_owned());
    };
    let client = build_http_client()?;

    // Try up to 3 best stream candidates in case one fails HTTP 403 or codec decode.
    let mut last_err = String::from("Could not extract pictures from this video.");
    for candidate in candidates.iter().take(3) {
        match extract_with_candidate(&client, &data_dir, &launcher, params, meta, candidate).await {
            Ok((plan, frames)) => {
                let (kept, report) = match filter_and_check_frames(frames, params.frames) {
                    Ok(ok) => ok,
                    Err(err) => {
                        last_err = err;
                        continue;
                    }
                };
                let encoded = encode_within_budget(&kept, params.layout, MAX_TOTAL_IMAGE_BYTES)?;
                return Ok(build_watch_outcome(
                    params, meta, &plan, &report, &encoded, started,
                ));
            }
            Err(err) => {
                // Parameter/window errors (e.g. start_sec past EOF) fail immediately without retrying.
                if err.contains("past the end of this")
                    || err.contains("ffmpeg is not installed")
                    || err.contains("Empty time range")
                {
                    return Err(err);
                }
                last_err = err;
            }
        }
    }
    Err(last_err)
}

async fn extract_with_candidate(
    client: &Client,
    data_dir: &Path,
    launcher: &ShellLauncher,
    params: &WatchParams,
    meta: &VideoMeta,
    candidate: &VideoStreamCandidate,
) -> Result<(SamplePlan, Vec<ExtractedFrame>), String> {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let rel_dir = format!(".mesa/tmp/wmcp-watch-{}-{seq}", now_ms());
    let workspace = data_dir.join("workspace");
    let host_dir = workspace.join(&rel_dir);
    tokio::fs::create_dir_all(&host_dir)
        .await
        .map_err(|err| format!("Could not prepare temporary frame folder: {err}"))?;
    let _guard = TempDirGuard::new(host_dir.clone());
    let guest_dir = format!("/workspace/{rel_dir}");

    // Prefer downloading compact direct streams once locally: zero URL exposure
    // to ffmpeg/shell and ~0.5s total frame extraction for 24 frames.
    let try_local = !candidate.is_hls
        && candidate
            .content_length
            .map_or(meta.duration_sec <= 180.0, |len| {
                len <= MAX_LOCAL_DOWNLOAD_BYTES
            });

    let local_host = host_dir.join("video.bin");
    let downloaded_local = if try_local {
        download_bounded(client, candidate, &local_host)
            .await
            .is_ok()
    } else {
        false
    };

    let (guest_input, url_file_guest) = if downloaded_local {
        (format!("{guest_dir}/video.bin"), None)
    } else {
        // Keep stream URL out of shell argv & logs by placing it in a 0600 file.
        let url_host = host_dir.join("src.url");
        write_private_file(&url_host, candidate.url.as_bytes())?;
        (String::new(), Some(format!("{guest_dir}/src.url")))
    };

    // Determine exact duration (local ffprobe is ~0.08s and more precise than rounded metadata).
    let probed_dur = probe_guest_duration(
        launcher,
        &workspace,
        if downloaded_local {
            Some(guest_input.as_str())
        } else {
            None
        },
        url_file_guest.as_deref(),
        candidate.user_agent.as_deref(),
    )
    .await?;

    let duration_sec = probed_dur
        .or_else(|| (meta.duration_sec > 0.0).then_some(meta.duration_sec))
        .ok_or_else(|| "Could not determine video duration.".to_owned())?;

    let plan = plan_sample_times(
        duration_sec,
        params.start_sec,
        params.end_sec,
        params.frames,
    )?;

    let scale_width = match params.layout {
        WatchLayout::Grid => 540u32,
        WatchLayout::Individual => 720u32,
    };

    extract_timestamps_parallel(
        launcher,
        &workspace,
        &guest_dir,
        if downloaded_local {
            Some(guest_input.as_str())
        } else {
            None
        },
        url_file_guest.as_deref(),
        candidate.user_agent.as_deref(),
        &plan.times,
        scale_width,
    )
    .await?;

    let frames = load_extracted_frames(&host_dir, &plan.times);
    if frames.is_empty() {
        return Err("ffmpeg produced no readable pictures from this video.".to_owned());
    }
    Ok((plan, frames))
}

fn write_private_file(path: &Path, data: &[u8]) -> Result<(), String> {
    use std::io::Write as _;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .map_err(|err| format!("Could not stage temporary file: {err}"))?;
    file.write_all(data)
        .map_err(|err| format!("Could not write temporary file: {err}"))
}

async fn download_bounded(
    client: &Client,
    candidate: &VideoStreamCandidate,
    dest: &Path,
) -> Result<u64, String> {
    let mut req = client.get(&candidate.url);
    if let Some(ua) = candidate.user_agent.as_deref().filter(|s| !s.is_empty()) {
        req = req.header("user-agent", ua);
    }
    let mut res = req
        .send()
        .await
        .map_err(|err| sanitize_sensitive_text(&format!("video download failed: {err}")))?;
    if !res.status().is_success() {
        return Err(format!("video stream HTTP {}", res.status().as_u16()));
    }
    if let Some(len) = res.content_length() {
        if len > MAX_LOCAL_DOWNLOAD_BYTES {
            return Err("stream exceeds local download cap".to_owned());
        }
    }
    let mut file = tokio::fs::File::create(dest)
        .await
        .map_err(|err| format!("Could not create temp video file: {err}"))?;
    let mut written: u64 = 0;
    while let Some(chunk) = res
        .chunk()
        .await
        .map_err(|err| sanitize_sensitive_text(&format!("video read failed: {err}")))?
    {
        written = written.saturating_add(chunk.len() as u64);
        if written > MAX_LOCAL_DOWNLOAD_BYTES {
            drop(file);
            let _ = tokio::fs::remove_file(dest).await;
            return Err("stream exceeded local download cap".to_owned());
        }
        file.write_all(&chunk)
            .await
            .map_err(|err| format!("Could not write temp video file: {err}"))?;
    }
    file.flush()
        .await
        .map_err(|err| format!("Could not flush temp video file: {err}"))?;
    if written < 512 {
        let _ = tokio::fs::remove_file(dest).await;
        return Err("video stream returned empty data".to_owned());
    }
    Ok(written)
}

async fn probe_guest_duration(
    launcher: &ShellLauncher,
    workspace: &Path,
    local_guest: Option<&str>,
    url_file_guest: Option<&str>,
    user_agent: Option<&str>,
) -> Result<Option<f64>, String> {
    let ua_flag = match (local_guest.is_none(), user_agent.filter(|s| !s.is_empty())) {
        (true, Some(ua)) => format!("-user_agent {} ", shell_quote(ua)),
        _ => String::new(),
    };
    let script = if let Some(path) = local_guest {
        format!(
            "command -v ffprobe >/dev/null 2>&1 || {{ echo MESA_NO_FFMPEG; exit 127; }}; \
             timeout 15 ffprobe -v error -show_entries format=duration \
             -of default=noprint_wrappers=1:nokey=1 {}",
            shell_quote(path)
        )
    } else if let Some(url_file) = url_file_guest {
        format!(
            "command -v ffprobe >/dev/null 2>&1 || {{ echo MESA_NO_FFMPEG; exit 127; }}; \
             SRC=$(cat {}); \
             timeout 15 ffprobe -v error {ua_flag}-show_entries format=duration \
             -of default=noprint_wrappers=1:nokey=1 \"$SRC\"",
            shell_quote(url_file)
        )
    } else {
        return Ok(None);
    };
    let output = run_guest_script(launcher, workspace, script, Duration::from_secs(20)).await?;
    if output.contains("MESA_NO_FFMPEG") {
        return Err("ffmpeg is not installed in Mesa's Ubuntu guest.".to_owned());
    }
    let dur = output
        .lines()
        .find_map(|line| line.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v > 0.0);
    Ok(dur)
}

#[allow(clippy::too_many_arguments)]
async fn extract_timestamps_parallel(
    launcher: &ShellLauncher,
    workspace: &Path,
    guest_dir: &str,
    local_guest: Option<&str>,
    url_file_guest: Option<&str>,
    user_agent: Option<&str>,
    times: &[f64],
    scale_width: u32,
) -> Result<(), String> {
    let worker_count = times.len().clamp(1, MAX_PARALLEL_WORKERS);
    let chunk_size = times.len().div_ceil(worker_count);
    let ua_flag = match (local_guest.is_none(), user_agent.filter(|s| !s.is_empty())) {
        (true, Some(ua)) => format!("-user_agent {} ", shell_quote(ua)),
        _ => String::new(),
    };

    // JoinSet aborts every worker task automatically if this future is dropped
    // on timeout or MCP cancellation, and each Command has kill_on_drop(true).
    let mut set = tokio::task::JoinSet::new();
    for (chunk_idx, chunk) in times.chunks(chunk_size).enumerate() {
        let base_idx = chunk_idx * chunk_size;
        let script = build_worker_ffmpeg_script(
            guest_dir,
            local_guest,
            url_file_guest,
            &ua_flag,
            base_idx,
            chunk,
            scale_width,
        );
        let launcher = launcher.clone();
        let workspace = workspace.to_path_buf();
        set.spawn(async move {
            run_guest_script(&launcher, &workspace, script, FFMPEG_WORKER_TIMEOUT).await
        });
    }

    let mut first_err: Option<String> = None;
    while let Some(joined) = set.join_next().await {
        match joined {
            Ok(Ok(out)) => {
                if out.contains("MESA_NO_FFMPEG") {
                    set.abort_all();
                    return Err("ffmpeg is not installed in Mesa's Ubuntu guest.".to_owned());
                }
            }
            Ok(Err(err)) => {
                if first_err.is_none() {
                    first_err = Some(err);
                }
            }
            Err(_) => {
                if first_err.is_none() {
                    first_err = Some("Video frame worker stopped unexpectedly.".to_owned());
                }
            }
        }
    }
    if let Some(err) = first_err {
        return Err(err);
    }
    Ok(())
}

fn build_worker_ffmpeg_script(
    guest_dir: &str,
    local_guest: Option<&str>,
    url_file_guest: Option<&str>,
    ua_flag: &str,
    base_idx: usize,
    chunk: &[f64],
    scale_width: u32,
) -> String {
    let mut lines =
        vec!["command -v ffmpeg >/dev/null 2>&1 || { echo MESA_NO_FFMPEG; exit 127; }".to_owned()];
    let src_expr = if let Some(path) = local_guest {
        shell_quote(path)
    } else {
        let file = url_file_guest.unwrap_or("");
        lines.push(format!("SRC=$(cat {})", shell_quote(file)));
        "\"$SRC\"".to_owned()
    };
    let vf = format!("scale='min({scale_width},iw)':-2");
    for (offset, &ts) in chunk.iter().enumerate() {
        let num = base_idx + offset + 1;
        let out = shell_quote(&format!("{guest_dir}/f_{num:03}.jpg"));
        let fallback_ts = (ts - 0.15).max(0.0);
        // Fast input-seek; if EOF prevented emitting a frame at the exact tail, retry 0.15s earlier.
        lines.push(format!(
            "timeout 20 ffmpeg -nostdin -loglevel error -y {ua_flag}-ss {ts:.3} -i {src_expr} \
             -frames:v 1 -vf \"{vf}\" -q:v 3 {out} || true; \
             if [ ! -s {out} ]; then \
               timeout 20 ffmpeg -nostdin -loglevel error -y {ua_flag}-ss {fallback_ts:.3} \
               -i {src_expr} -frames:v 1 -vf \"{vf}\" -q:v 3 {out} || true; \
             fi"
        ));
    }
    lines.join("\n")
}

async fn run_guest_script(
    launcher: &ShellLauncher,
    workspace: &Path,
    script: String,
    timeout: Duration,
) -> Result<String, String> {
    let options = LaunchOptions {
        cols: 80,
        rows: 24,
        workspace: Some(workspace.to_path_buf()),
        guest_cwd: Some("/workspace".to_owned()),
        exec: Some(GuestExec {
            script,
            args: Vec::new(),
        }),
        extra_env: Vec::new(),
    };
    let plan = build_exec_plan(launcher, &options)
        .map_err(|err| sanitize_sensitive_text(&format!("Could not launch guest ffmpeg: {err}")))?;
    let mut cmd = plan.into_tokio_command(&[]);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = tokio::time::timeout(timeout, cmd.output())
        .await
        .map_err(|_| "Video frame extraction timed out.".to_owned())?
        .map_err(|err| sanitize_sensitive_text(&format!("ffmpeg launch failed: {err}")))?;
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(sanitize_sensitive_text(&combined))
}

fn load_extracted_frames(dir: &Path, times: &[f64]) -> Vec<ExtractedFrame> {
    times
        .iter()
        .enumerate()
        .filter_map(|(idx, &ts)| {
            let path = dir.join(format!("f_{:03}.jpg", idx + 1));
            let image = image::open(path).ok()?;
            Some(ExtractedFrame {
                image,
                timestamp_sec: ts,
            })
        })
        .collect()
}

fn build_watch_outcome(
    params: &WatchParams,
    meta: &VideoMeta,
    plan: &SamplePlan,
    report: &QualityReport,
    encoded: &EncodedPictures,
    started: Instant,
) -> WebMcpOutcome {
    let per_sheet = (encoded.grid_cols * encoded.grid_rows).max(1);
    let frames_meta: Vec<Value> = encoded
        .kept_frames
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let mut item = json!({
                "index": i + 1,
                "time_sec": round2(f.timestamp_sec),
                "time": format_timestamp_label(f.timestamp_sec),
            });
            if params.layout == WatchLayout::Grid {
                item["sheet"] = json!(i / per_sheet + 1);
                item["cell"] = json!(i % per_sheet + 1);
            }
            item
        })
        .collect();

    let mut warnings = report.warnings.clone();
    if plan.clamped_end {
        warnings.push(format!(
            "end_sec was clamped to the video's {:.2}s length.",
            plan.duration_sec
        ));
    }
    if encoded.trimmed_for_size_limit {
        warnings.push(format!(
            "Returned {} frames (trimmed from {}) to stay within the {} KB size limit.",
            encoded.kept_frames.len(),
            report.kept_count,
            encoded.max_total_bytes / 1024
        ));
    }

    let reading_order = match params.layout {
        WatchLayout::Grid => format!(
            "contact sheets ({}x{} per sheet), read left-to-right then top-to-bottom in chronological order",
            encoded.grid_cols, encoded.grid_rows
        ),
        WatchLayout::Individual => "one timestamped image per frame, in chronological order".to_owned(),
    };

    let summary = json!({
        "site": meta.site,
        "id": meta.id,
        "url": meta.canonical_url,
        "title": meta.title,
        "author": meta.author,
        "duration_sec": round2(plan.duration_sec),
        "window_start_sec": round2(plan.start_sec),
        "window_end_sec": round2(plan.end_sec),
        "requested_frames": params.frames,
        "returned_frames": encoded.kept_frames.len(),
        "layout": params.layout.as_str(),
        "reading_order": reading_order,
        "image_count": encoded.images.len(),
        "total_image_bytes": encoded.total_bytes,
        "max_total_image_bytes": encoded.max_total_bytes,
        "elapsed_ms": started.elapsed().as_millis() as u64,
        "quality_status": if warnings.is_empty() { "ok" } else { report.quality_status },
        "warnings": warnings,
        "black_frames_removed": report.black_timestamps,
        "repeated_frames_removed": report.repeated_timestamps,
        "frames": frames_meta,
    });

    WebMcpOutcome {
        text: serde_json::to_string_pretty(&summary).unwrap_or_else(|_| summary.to_string()),
        images: encoded.images.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;

    fn solid_frame(w: u32, h: u32, rgb: [u8; 3], ts: f64) -> ExtractedFrame {
        ExtractedFrame {
            image: DynamicImage::ImageRgb8(RgbImage::from_pixel(w, h, Rgb(rgb))),
            timestamp_sec: ts,
        }
    }

    fn patterned_frame(w: u32, h: u32, seed: u8, ts: f64) -> ExtractedFrame {
        let mut img = RgbImage::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let r = ((x as u16 * 3 + u16::from(seed) * 41) % 256) as u8;
                let g = ((y as u16 * 5 + u16::from(seed) * 29) % 256) as u8;
                let b = (((x + y) as u16 * 7 + u16::from(seed) * 17) % 256) as u8;
                img.put_pixel(x, y, Rgb([r, g, b]));
            }
        }
        ExtractedFrame {
            image: DynamicImage::ImageRgb8(img),
            timestamp_sec: ts,
        }
    }

    #[test]
    fn params_validate_defaults_ranges_and_errors() {
        let defaults = parse_watch_params(&json!({ "url_or_id": "oj-IjZr5Uyo" })).expect("valid");
        assert_eq!(defaults.frames, DEFAULT_FRAMES);
        assert_eq!(defaults.layout, WatchLayout::Grid);
        assert_eq!(defaults.start_sec, None);
        assert_eq!(defaults.end_sec, None);

        let custom = parse_watch_params(&json!({
            "url_or_id": "https://youtube.com/shorts/oj-IjZr5Uyo",
            "start_sec": 1.5,
            "end_sec": 6.5,
            "frames": 24,
            "layout": "individual"
        }))
        .expect("valid custom");
        assert_eq!(custom.frames, 24);
        assert_eq!(custom.layout, WatchLayout::Individual);
        assert_eq!(custom.start_sec, Some(1.5));
        assert_eq!(custom.end_sec, Some(6.5));

        let max_ok = parse_watch_params(&json!({ "url_or_id": "abc", "frames": 48 })).expect("48");
        assert_eq!(max_ok.frames, 48);

        assert!(parse_watch_params(&json!({})).is_err());
        assert!(parse_watch_params(&json!({ "url_or_id": "   " })).is_err());
        assert!(parse_watch_params(&json!({ "url_or_id": "abc", "frames": 0 })).is_err());
        assert!(parse_watch_params(&json!({ "url_or_id": "abc", "frames": 49 })).is_err());
        assert!(parse_watch_params(&json!({ "url_or_id": "abc", "frames": 12.5 })).is_err());
        assert!(parse_watch_params(&json!({ "url_or_id": "abc", "start_sec": -1.0 })).is_err());
        assert!(parse_watch_params(&json!({ "url_or_id": "abc", "end_sec": 0.0 })).is_err());
        assert!(parse_watch_params(
            &json!({ "url_or_id": "abc", "start_sec": 5.0, "end_sec": 5.0 })
        )
        .is_err());
        assert!(parse_watch_params(&json!({ "url_or_id": "abc", "layout": "filmstrip" })).is_err());
    }

    #[test]
    fn sample_times_are_evenly_spread_ordered_and_bounded() {
        let plan = plan_sample_times(7.1, None, None, 24).expect("plan");
        assert_eq!(plan.times.len(), 24);
        assert!(!plan.clamped_end);
        assert!(plan.times[0] > 0.0);
        assert!(plan.times[23] < 7.1);
        for pair in plan.times.windows(2) {
            assert!(pair[1] > pair[0], "must be strictly increasing: {pair:?}");
        }

        let clamped = plan_sample_times(10.0, Some(2.0), Some(99.0), 4).expect("clamped");
        assert!(clamped.clamped_end);
        assert_eq!(clamped.start_sec, 2.0);
        assert_eq!(clamped.end_sec, 10.0);
        assert_eq!(clamped.times, vec![3.0, 5.0, 7.0, 9.0]);

        assert!(plan_sample_times(7.0, Some(8.0), None, 4).is_err());
        assert!(plan_sample_times(0.0, None, None, 4).is_err());
    }

    #[test]
    fn youtube_id_extraction_handles_shorts_watch_and_bare_ids() {
        assert_eq!(
            extract_youtube_video_id("https://youtube.com/shorts/oj-IjZr5Uyo").as_deref(),
            Some("oj-IjZr5Uyo")
        );
        assert_eq!(
            extract_youtube_video_id("https://www.youtube.com/watch?v=c_7863tHPa8&t=3s").as_deref(),
            Some("c_7863tHPa8")
        );
        assert_eq!(
            extract_youtube_video_id("https://youtu.be/WkR2-QO_PWI").as_deref(),
            Some("WkR2-QO_PWI")
        );
        assert_eq!(
            extract_youtube_video_id("oj-IjZr5Uyo").as_deref(),
            Some("oj-IjZr5Uyo")
        );
        assert_eq!(extract_youtube_video_id("not-a-valid-id"), None);
    }

    #[test]
    fn black_and_repeated_frames_are_caught_and_never_silently_trusted() {
        let all_black = vec![
            solid_frame(160, 240, [0, 0, 0], 0.5),
            solid_frame(160, 240, [2, 2, 2], 1.5),
        ];
        let err = filter_and_check_frames(all_black, 2).expect_err("all black must error");
        assert!(err.contains("black or blank"));

        let f1 = patterned_frame(160, 240, 1, 0.5);
        let f2 = patterned_frame(160, 240, 2, 1.5);
        let f2_dup = patterned_frame(160, 240, 2, 2.5);
        let f_black = solid_frame(160, 240, [0, 0, 0], 3.5);
        let (kept, report) =
            filter_and_check_frames(vec![f1, f2, f2_dup, f_black], 4).expect("partial ok");
        assert_eq!(kept.len(), 2);
        assert_eq!(report.black_timestamps, vec![3.5]);
        assert_eq!(report.repeated_timestamps, vec![2.5]);
        assert_eq!(report.quality_status, "warnings");
        assert_eq!(report.warnings.len(), 2);

        // Static video: all frames identical must be flagged clearly.
        let static_frames = vec![
            patterned_frame(160, 240, 7, 0.5),
            patterned_frame(160, 240, 7, 1.5),
            patterned_frame(160, 240, 7, 2.5),
        ];
        let (kept_static, report_static) =
            filter_and_check_frames(static_frames, 3).expect("static flagged");
        assert_eq!(kept_static.len(), 1);
        assert!(report_static.all_identical);
        assert_eq!(report_static.quality_status, "static_video");
    }

    #[test]
    fn grid_and_individual_encoding_respect_size_limit_and_layout() {
        let frames: Vec<ExtractedFrame> = (0..24)
            .map(|i| {
                patterned_frame(
                    360,
                    640,
                    (i as u8).wrapping_mul(9).wrapping_add(1),
                    i as f64 * 0.3,
                )
            })
            .collect();

        // Portrait 24 frames -> 4 sheets (3x2 = 6 cells/sheet)
        let grid =
            encode_within_budget(&frames, WatchLayout::Grid, MAX_TOTAL_IMAGE_BYTES).expect("grid");
        assert_eq!(grid.images.len(), 4);
        assert_eq!((grid.grid_cols, grid.grid_rows), (3, 2));
        assert!(grid.total_bytes <= MAX_TOTAL_IMAGE_BYTES);
        assert_eq!(grid.kept_frames.len(), 24);
        assert_eq!(grid.images[0].0, "image/jpeg");
        let first_bytes = STANDARD.decode(&grid.images[0].1).expect("b64");
        assert_eq!(&first_bytes[..2], &[0xFF, 0xD8]);

        // Individual layout -> one image per frame
        let indiv =
            encode_within_budget(&frames[..6], WatchLayout::Individual, MAX_TOTAL_IMAGE_BYTES)
                .expect("individual");
        assert_eq!(indiv.images.len(), 6);
        assert!(indiv.total_bytes <= MAX_TOTAL_IMAGE_BYTES);

        // Tight size limit forces adaptive compression / thinning so budget is never exceeded.
        let tight = encode_within_budget(&frames, WatchLayout::Grid, 80_000).expect("tight");
        assert!(tight.total_bytes <= 80_000);
    }

    #[test]
    fn sensitive_urls_cookies_and_tokens_are_scrubbed() {
        let leaked = "ffmpeg failed on https://rr3---sn-test.googlevideo.com/videoplayback?expire=1&sig=SECRET123&key=yt8 \
                      Cookie: SID=abc Authorization: Bearer tok_999 \
                      https://v.redd.it/abc/HLSPlaylist.m3u8?a=signed_token";
        let clean = sanitize_sensitive_text(leaked);
        assert!(!clean.contains("googlevideo.com"));
        assert!(!clean.contains("SECRET123"));
        assert!(!clean.contains("SID=abc"));
        assert!(!clean.contains("tok_999"));
        assert!(!clean.contains("signed_token"));
        assert!(clean.contains("[redacted]"));
    }

    #[test]
    fn youtube_player_parser_handles_live_private_and_ranks_480p_mp4_first() {
        let live = json!({
            "playabilityStatus": { "status": "OK" },
            "videoDetails": { "isLive": true, "lengthSeconds": "0" }
        });
        assert!(parse_youtube_player_response(&live, "oj-IjZr5Uyo", None)
            .unwrap_err()
            .contains("Live YouTube streams"));

        let private = json!({
            "playabilityStatus": { "status": "LOGIN_REQUIRED", "reason": "This video is private" },
            "videoDetails": {}
        });
        assert!(parse_youtube_player_response(&private, "oj-IjZr5Uyo", None)
            .unwrap_err()
            .contains("private"));

        let ok = json!({
            "playabilityStatus": { "status": "OK" },
            "videoDetails": { "title": "Hammer", "author": "J Light", "lengthSeconds": "7" },
            "streamingData": {
                "adaptiveFormats": [
                    { "url": "https://rr.googlevideo.com/4k", "mimeType": "video/webm; codecs=\"vp9\"", "width": 2160, "height": 3840, "contentLength": "300000000" },
                    { "url": "https://rr.googlevideo.com/144", "mimeType": "video/mp4; codecs=\"avc1\"", "width": 144, "height": 256, "contentLength": "100000" },
                    { "url": "https://rr.googlevideo.com/480", "mimeType": "video/mp4; codecs=\"avc1.4D401F\"", "width": 480, "height": 854, "contentLength": "760000" },
                    { "url": "https://rr.googlevideo.com/audio", "mimeType": "audio/mp4; codecs=\"mp4a\"", "contentLength": "90000" }
                ]
            }
        });
        let (meta, cands) =
            parse_youtube_player_response(&ok, "oj-IjZr5Uyo", Some(YT_ANDROID_UA)).expect("parsed");
        assert_eq!(meta.title, "Hammer");
        assert_eq!(cands.len(), 3);
        assert_eq!(cands[0].width, 480);
        assert!(cands[0].codec.contains("avc1"));
    }

    #[test]
    fn timestamp_formatting_handles_seconds_and_hours() {
        assert_eq!(format_timestamp_label(0.15), "00:00.2");
        assert_eq!(format_timestamp_label(7.1), "00:07.1");
        assert_eq!(format_timestamp_label(125.4), "02:05.4");
        assert_eq!(format_timestamp_label(3661.0), "1:01:01");
    }

    #[test]
    fn x_and_reddit_stream_extractors_validate_and_strip_query_params() {
        let x_post = json!({
            "id": "2137122619698909310",
            "url": "https://x.com/MengTo/status/2137122619698909310?s=20&t=SECRET",
            "handle": "@MengTo",
            "text": "Great tools\nsecond line",
            "videos": [{
                "duration_sec": 11,
                "mp4_url": "https://video.twimg.com/1080.mp4?tag=14",
                "watch_mp4_url": "https://video.twimg.com/480.mp4?tag=14",
                "hls_url": "https://video.twimg.com/pl.m3u8?tag=14"
            }]
        });
        let (x_meta, x_cands) = extract_x_watch_streams(&x_post, "fallback").expect("x streams");
        assert_eq!(x_meta.site, "x");
        assert_eq!(
            x_meta.canonical_url,
            "https://x.com/MengTo/status/2137122619698909310"
        );
        assert_eq!(x_cands.len(), 3);
        assert!(x_cands[0].url.contains("480.mp4"));
        assert!(!x_cands[0].is_hls);
        assert!(x_cands[2].is_hls);

        let x_no_vid = json!({ "id": "1", "text": "hello" });
        assert!(extract_x_watch_streams(&x_no_vid, "1")
            .unwrap_err()
            .contains("does not contain a video"));

        let reddit_post = json!({
            "id": "1ykx7wp",
            "title": "Bobs Burgers animation",
            "author": "alice",
            "permalink": "https://www.reddit.com/r/blender/comments/1ykx7wp/bobs/?utm=secret",
            "video": {
                "duration_sec": 59,
                "width": 480,
                "height": 854,
                "mp4_url": "https://v.redd.it/abc/CMAF_480.mp4?source=fallback",
                "hls_url": "https://v.redd.it/abc/HLSPlaylist.m3u8?a=SECRET_SIG"
            }
        });
        let (r_meta, r_cands) = extract_reddit_watch_streams(&reddit_post).expect("reddit");
        assert_eq!(r_meta.site, "reddit");
        assert_eq!(r_meta.author, "u/alice");
        assert_eq!(
            r_meta.canonical_url,
            "https://www.reddit.com/r/blender/comments/1ykx7wp/bobs/"
        );
        assert_eq!(r_cands.len(), 2);
        assert!(!r_cands[0].is_hls);
        assert!(r_cands[1].is_hls);

        let reddit_yt = json!({
            "id": "2",
            "url": "https://youtube.com/shorts/oj-IjZr5Uyo"
        });
        assert!(extract_reddit_watch_streams(&reddit_yt)
            .unwrap_err()
            .contains("youtube_watch"));

        let reddit_text = json!({ "id": "3", "title": "Just text" });
        assert!(extract_reddit_watch_streams(&reddit_text)
            .unwrap_err()
            .contains("does not contain a video"));
    }

    #[test]
    fn outcome_summary_and_temp_dir_cleanup_behave_strictly() {
        let dir = tempfile::tempdir().expect("tempdir");
        let scratch = dir.path().join("watch-cleanup-test");
        std::fs::create_dir_all(&scratch).expect("mkdir");
        std::fs::write(scratch.join("video.bin"), b"1234").expect("write");
        {
            let _guard = TempDirGuard::new(scratch.clone());
            assert!(scratch.exists());
        }
        assert!(!scratch.exists(), "TempDirGuard must clean up on drop");

        let frames = vec![
            patterned_frame(360, 640, 1, 0.5),
            patterned_frame(360, 640, 2, 1.5),
            patterned_frame(360, 640, 3, 2.5),
            patterned_frame(360, 640, 4, 3.5),
        ];
        let (kept, report) = filter_and_check_frames(frames, 4).expect("quality");
        let encoded =
            encode_within_budget(&kept, WatchLayout::Grid, MAX_TOTAL_IMAGE_BYTES).expect("encoded");
        let params = WatchParams {
            url_or_id: "oj-IjZr5Uyo".to_owned(),
            start_sec: None,
            end_sec: None,
            frames: 4,
            layout: WatchLayout::Grid,
        };
        let meta = VideoMeta {
            site: "youtube",
            id: "oj-IjZr5Uyo".to_owned(),
            canonical_url: "https://www.youtube.com/watch?v=oj-IjZr5Uyo".to_owned(),
            title: "Hammer".to_owned(),
            author: "J Light Studio".to_owned(),
            duration_sec: 4.0,
        };
        let plan = plan_sample_times(4.0, None, None, 4).expect("plan");
        let outcome = build_watch_outcome(&params, &meta, &plan, &report, &encoded, Instant::now());
        assert_eq!(outcome.images.len(), 1);
        let parsed: Value = serde_json::from_str(&outcome.text).expect("json");
        assert_eq!(parsed["returned_frames"], 4);
        assert_eq!(parsed["quality_status"], "ok");
        assert_eq!(parsed["frames"][0]["sheet"], 1);
        assert_eq!(parsed["frames"][0]["cell"], 1);
        assert_eq!(parsed["frames"][3]["cell"], 4);
        assert!(!outcome.text.contains("googlevideo.com"));
        assert!(!outcome.text.contains("Cookie"));
    }
}
