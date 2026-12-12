//! `video_frames`: let image-only models turn a workspace video into frames.
//!
//! Most providers accept still images but not video. This read-only builtin
//! probes a confined workspace video with guest `ffprobe`, grabs `count`
//! evenly spaced frames with one input-seeking `ffmpeg` call per timestamp,
//! and returns them as inline images (2×2 timestamped contact sheets by
//! default). Frames are staged under the git-excluded `.mesa/tmp/` scratch
//! folder and removed before the result is returned.

use std::fs;
use std::path::Path;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use mesa_core::now_ms;
use serde_json::{json, Value};

use super::tools::{
    confined_arg, confined_script, err, host_path, ok, run_guest, ParsedToolCall, ToolResultData,
    ToolWorkspace,
};
use crate::pilot::burst::{contact_sheets, frame_jpegs, BurstFrame};
use crate::util::shell::shell_quote;

/// Builtin tool name.
pub const NAME: &str = "video_frames";

/// Model-facing description; it tells the model when to reach for the tool.
pub const DESCRIPTION: &str = "Turn a workspace video (mp4, webm, mov, ...) into evenly \
     spaced, timestamped still images so you can see its motion, animation and UI changes. \
     Use it whenever the user attaches or mentions a video; attachments live under \
     .mesa/attachments/.";

const DEFAULT_COUNT: u64 = 8;
const MAX_COUNT: u64 = 16;
/// Cell width inside a 2×2 contact sheet (sheet is twice as wide).
const GRID_FRAME_WIDTH: u32 = 540;
/// Width of an individually returned frame (Quota Saver screenshot default).
const SINGLE_FRAME_WIDTH: u32 = 720;
/// Printed by the probe when the guest has no `ffprobe` binary.
const NO_FFMPEG: &str = "MESA_NO_FFMPEG";

/// JSON Schema for the tool arguments.
pub fn parameters() -> Value {
    json!({
        "type": "object",
        "properties": {
            "path": {
                "type": "string",
                "description": "Workspace-relative or absolute video path.",
            },
            "count": {
                "type": "integer",
                "minimum": 1,
                "maximum": MAX_COUNT,
                "description": "Frames to sample (default 8, max 16).",
            },
            "start_sec": {
                "type": "number",
                "minimum": 0,
                "description": "Optional window start in seconds (default 0).",
            },
            "end_sec": {
                "type": "number",
                "minimum": 0,
                "description": "Optional window end in seconds (default: end of video).",
            },
            "grid": {
                "type": "boolean",
                "description": "Pack frames into 2x2 timestamped sheets (default true); \
                                false returns one image per frame.",
            }
        },
        "required": ["path"],
        "additionalProperties": false,
    })
}

/// Validated `video_frames` arguments.
struct FrameRequest {
    rel: String,
    count: usize,
    start: Option<f64>,
    end: Option<f64>,
    grid: bool,
}

/// Sampling window `(start, span)` clamped to `duration`; `None` when empty.
pub fn sample_window(duration: f64, start: Option<f64>, end: Option<f64>) -> Option<(f64, f64)> {
    if !duration.is_finite() || duration <= 0.0 {
        return None;
    }
    let start = start.filter(|value| value.is_finite()).unwrap_or(0.0);
    let end = end.filter(|value| value.is_finite()).unwrap_or(duration);
    let (start, end) = (start.clamp(0.0, duration), end.clamp(0.0, duration));
    (end > start).then_some((start, end - start))
}

/// Midpoints of `count` equal slices of the window, so neither the (often
/// black) first frame nor the end-of-stream position is ever requested.
pub fn sample_times(start: f64, span: f64, count: usize) -> Vec<f64> {
    let count = count.max(1);
    (0..count)
        .map(|index| start + (index as f64 + 0.5) * span / count as f64)
        .collect()
}

/// Guest probe body printing the container duration (or the no-ffmpeg flag).
pub fn probe_body(rel: &str) -> String {
    format!(
        "if ! command -v ffprobe >/dev/null 2>&1; then echo {NO_FFMPEG}; false; else \
         timeout 20 ffprobe -v error -show_entries format=duration \
         -of default=noprint_wrappers=1:nokey=1 {}; fi",
        shell_quote(&format!("./{rel}"))
    )
}

/// Guest body extracting one scaled JPEG per timestamp into `out_dir`.
pub fn extract_body(rel: &str, out_dir: &str, times: &[f64], width: u32) -> String {
    let input = shell_quote(&format!("./{rel}"));
    let mut steps = vec![format!("mkdir -p {}", shell_quote(out_dir))];
    for (index, time) in times.iter().enumerate() {
        let target = shell_quote(&format!("{out_dir}/f_{:02}.jpg", index + 1));
        steps.push(format!(
            "timeout 30 ffmpeg -v error -y -ss {time:.3} -i {input} -frames:v 1 \
             -vf \"scale='min({width},iw)':-2\" -q:v 3 {target}"
        ));
    }
    steps.join(" &&\n")
}

/// First line of probe output that parses as a positive duration.
fn parse_duration(output: &str) -> Option<f64> {
    output
        .lines()
        .find_map(|line| line.trim().parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value > 0.0)
}

fn parse_request(
    call: &ParsedToolCall,
    workspace: &ToolWorkspace,
) -> Result<FrameRequest, ToolResultData> {
    let args = &call.arguments;
    let raw = args
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| err(call, "missing required string argument: path"))?;
    let rel = confined_arg(call, workspace, raw)?;
    let target = host_path(workspace, &rel).map_err(|reason| err(call, reason))?;
    if !target.is_file() {
        return Err(err(call, format!("'{rel}' is not a file")));
    }
    let count = args
        .get("count")
        .and_then(Value::as_f64)
        .map_or(DEFAULT_COUNT, |value| value.round().max(1.0) as u64)
        .clamp(1, MAX_COUNT);
    Ok(FrameRequest {
        rel,
        count: count as usize,
        start: args.get("start_sec").and_then(Value::as_f64),
        end: args.get("end_sec").and_then(Value::as_f64),
        grid: args.get("grid").and_then(Value::as_bool).unwrap_or(true),
    })
}

/// Run guest `ffprobe`; missing tools become an actionable tool error.
fn probe_duration(
    call: &ParsedToolCall,
    workspace: &ToolWorkspace,
    request: &FrameRequest,
) -> Result<f64, ToolResultData> {
    let script = confined_script(workspace, &probe_body(&request.rel));
    let (_, clean) = run_guest(workspace, &script)
        .map_err(|reason| err(call, format!("guest execution failed: {reason}")))?;
    if clean.contains(NO_FFMPEG) {
        return Err(err(
            call,
            "ffmpeg is not installed in the guest. Install it (Settings → Developer tools → \
             FFmpeg, or run_command `apt-get install -y ffmpeg`) and call video_frames again.",
        ));
    }
    // Containers without a duration (some webm) can still be sampled when the
    // model supplies an explicit window end.
    let message = format!(
        "could not read the video duration of '{}'; pass end_sec",
        request.rel
    );
    parse_duration(&clean)
        .or(request.end)
        .ok_or_else(|| err(call, message))
}

/// Extract the frames in the guest and decode them on the host.
fn extract_frames(
    call: &ParsedToolCall,
    workspace: &ToolWorkspace,
    request: &FrameRequest,
    times: &[f64],
) -> Result<Vec<BurstFrame>, ToolResultData> {
    let out_dir = format!(".mesa/tmp/video-frames-{}", now_ms());
    let width = if request.grid {
        GRID_FRAME_WIDTH
    } else {
        SINGLE_FRAME_WIDTH
    };
    let body = extract_body(&request.rel, &out_dir, times, width);
    let ran = run_guest(workspace, &confined_script(workspace, &body));
    let host_dir = workspace.host_project_dir().join(&out_dir);
    let frames = load_frames(&host_dir, times);
    let _ = fs::remove_dir_all(&host_dir);
    let (code, clean) = match ran {
        Ok(output) => output,
        Err(reason) => return Err(err(call, format!("guest execution failed: {reason}"))),
    };
    if frames.is_empty() {
        let code = code.unwrap_or(-1);
        let message = format!("ffmpeg made no frames (exit {code}): {}", clean.trim());
        return Err(err(call, message));
    }
    Ok(frames)
}

/// Decode `f_NN.jpg` files in timestamp order, skipping unreadable ones.
fn load_frames(dir: &Path, times: &[f64]) -> Vec<BurstFrame> {
    times
        .iter()
        .enumerate()
        .filter_map(|(index, time)| {
            let path = dir.join(format!("f_{:02}.jpg", index + 1));
            let image = image::open(path).ok()?;
            Some(BurstFrame {
                image,
                timestamp_sec: *time as f32,
            })
        })
        .collect()
}

/// `video_frames`: probe, sample and return frames as inline JPEG images.
pub fn tool_video_frames(call: &ParsedToolCall, workspace: &ToolWorkspace) -> ToolResultData {
    let request = match parse_request(call, workspace) {
        Ok(request) => request,
        Err(result) => return result,
    };
    let duration = match probe_duration(call, workspace, &request) {
        Ok(duration) => duration,
        Err(result) => return result,
    };
    let Some((start, span)) = sample_window(duration, request.start, request.end) else {
        let message = format!("empty sampling window for a {duration:.2}s video");
        return err(call, message);
    };
    let times = sample_times(start, span, request.count);
    let frames = match extract_frames(call, workspace, &request, &times) {
        Ok(frames) => frames,
        Err(result) => return result,
    };
    let payloads = if request.grid {
        contact_sheets(&frames)
    } else {
        match frame_jpegs(&frames) {
            Ok(payloads) => payloads,
            Err(reason) => return err(call, reason),
        }
    };
    let stamps: Vec<String> = frames
        .iter()
        .map(|frame| format!("{:.2}s", frame.timestamp_sec))
        .collect();
    let layout = if request.grid {
        "2x2 contact sheets, left-to-right then top-to-bottom, each cell labelled"
    } else {
        "one image per frame, in order"
    };
    let summary = format!(
        "{} frames from {} ({duration:.2}s video, window {start:.2}-{:.2}s) at {} \
         returned as {} image(s): {layout}.",
        frames.len(),
        request.rel,
        start + span,
        stamps.join(", "),
        payloads.len(),
    );
    let mut result = ok(call, summary);
    result.images = payloads
        .iter()
        .map(|bytes| ("image/jpeg".to_owned(), STANDARD.encode(bytes)))
        .collect();
    result
}

#[cfg(test)]
mod tests {
    use super::{extract_body, parse_duration, probe_body, sample_times, sample_window};

    #[test]
    fn window_clamps_to_the_video_and_rejects_empty_spans() {
        assert_eq!(sample_window(10.0, None, None), Some((0.0, 10.0)));
        assert_eq!(sample_window(10.0, Some(2.0), Some(6.0)), Some((2.0, 4.0)));
        let clamped = sample_window(10.0, Some(-1.0), Some(99.0));
        assert_eq!(clamped, Some((0.0, 10.0)));
        assert_eq!(sample_window(10.0, Some(6.0), Some(2.0)), None);
        assert_eq!(sample_window(0.0, None, None), None);
        assert_eq!(sample_window(f64::NAN, None, None), None);
    }

    #[test]
    fn times_are_slice_midpoints() {
        assert_eq!(sample_times(0.0, 8.0, 4), vec![1.0, 3.0, 5.0, 7.0]);
        assert_eq!(sample_times(2.0, 2.0, 1), vec![3.0]);
        assert_eq!(sample_times(0.0, 1.0, 0).len(), 1);
    }

    #[test]
    fn scripts_quote_paths_and_seek_per_frame() {
        let probe = probe_body(".mesa/attachments/a b.mp4");
        assert!(probe.contains("'./.mesa/attachments/a b.mp4'"));
        assert!(probe.contains("MESA_NO_FFMPEG"));
        let body = extract_body("-clip.mp4", ".mesa/tmp/x", &[0.5, 1.5], 540);
        assert!(body.starts_with("mkdir -p '.mesa/tmp/x' &&\n"));
        assert!(body.contains("-ss 0.500 -i './-clip.mp4' -frames:v 1"));
        assert!(body.contains("-ss 1.500 "));
        assert!(body.contains("scale='min(540,iw)':-2"));
        assert!(body.ends_with("'.mesa/tmp/x/f_02.jpg'"));
    }

    #[test]
    fn duration_parsing_skips_noise() {
        assert_eq!(parse_duration("warning\n12.480000\n"), Some(12.48));
        assert_eq!(parse_duration("N/A\n"), None);
        assert_eq!(parse_duration("0.000\n"), None);
    }
}
