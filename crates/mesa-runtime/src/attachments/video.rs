//! Provider-aware video handling: native upload or bounded keyframe extraction.
//!
//! Scripts here are pure strings. The caller runs them through the guest shell
//! and looks for the in-band success sentinel; no media bytes or paths are
//! logged by this module.

use serde_json::Value;

use crate::util::shell::shell_quote;

/// Success marker printed only when the ffprobe or ffmpeg step exits 0, so a
/// missing binary is distinguishable from a successful run.
pub const SENTINEL: &str = "MESA_VIDEO_OK";

const GEMINI_MAX_BYTES: u64 = 20 * 1024 * 1024;
const CLI_AGY_MAX_BYTES: u64 = 50 * 1024 * 1024;

/// Gemini's inline payload ceiling, measured in base64 bytes (~20 MiB).
pub const GEMINI_INLINE_MAX_BYTES: usize = 20 * 1024 * 1024;

/// True when an already base64-encoded payload fits Gemini's inline limit.
pub fn inline_payload_fits(encoded_len: usize) -> bool {
    encoded_len <= GEMINI_INLINE_MAX_BYTES
}

/// Concise, non-secret notice for a video the provider cannot carry natively.
///
/// `strategy` is chosen by [`choose_video_strategy`]; the caller may run the
/// probe/extraction scripts to turn the video into image parts later.
pub fn video_note(name: &str, size_bytes: u64, strategy: &VideoStrategy) -> String {
    match strategy {
        VideoStrategy::ExtractKeyframes { frame_count } => {
            format!("[video: {name} ({size_bytes} bytes, {frame_count} keyframes advised)]")
        }
        VideoStrategy::NativeVideo => {
            format!("[video: {name} ({size_bytes} bytes, native upload unavailable)]")
        }
    }
}

/// How a video is presented to a provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoStrategy {
    NativeVideo,
    ExtractKeyframes { frame_count: usize },
}

fn is_gemini_model(model_id: &str) -> bool {
    let model = model_id.trim().to_ascii_lowercase();
    model.is_empty() || model == "default" || model.contains("gemini")
}

/// Pick native upload for Gemini-class providers within their size limits,
/// otherwise fall back to a small, duration-bucketed keyframe set.
pub fn choose_video_strategy(
    provider_id: &str,
    model_id: &str,
    size_bytes: u64,
    duration_secs: f64,
) -> VideoStrategy {
    if provider_id == "gemini" && size_bytes <= GEMINI_MAX_BYTES {
        return VideoStrategy::NativeVideo;
    }
    if provider_id == "cli-agy" && is_gemini_model(model_id) && size_bytes <= CLI_AGY_MAX_BYTES {
        return VideoStrategy::NativeVideo;
    }
    // Dense enough to follow UI animations and transitions, while one video
    // plus its frames stays under the 16-input per-turn budget.
    let frame_count = if duration_secs <= 15.0 {
        8
    } else if duration_secs <= 45.0 {
        10
    } else {
        12
    };
    VideoStrategy::ExtractKeyframes { frame_count }
}

/// Probe a video for duration, dimensions and codec, keeping the path quoted.
pub fn ffprobe_script(path: &str) -> String {
    format!(
        "ffprobe -v quiet -print_format json -show_format -show_streams {} && echo {SENTINEL}\n",
        shell_quote(path)
    )
}

fn json_duration(value: &Value) -> Option<f64> {
    match value {
        Value::String(text) => text.parse::<f64>().ok(),
        Value::Number(number) => number.as_f64(),
        _ => None,
    }
}

fn duration_of(value: &Value) -> Option<f64> {
    if let Some(duration) = value
        .get("format")
        .and_then(|format| format.get("duration"))
        .and_then(json_duration)
    {
        return Some(duration);
    }
    value
        .get("streams")
        .and_then(Value::as_array)?
        .iter()
        .find_map(|stream| stream.get("duration").and_then(json_duration))
}

/// Parse ffprobe's JSON into `(duration, width, height, codec_name)`.
///
/// Non-positive or non-finite durations are rejected.
pub fn parse_ffprobe(raw: &str) -> Option<(f64, u32, u32, String)> {
    // The guest script appends the success sentinel after the JSON, so decode
    // only the first JSON value and ignore any trailing output.
    let mut stream = serde_json::Deserializer::from_str(raw).into_iter::<Value>();
    let value = stream.next()?.ok()?;
    let duration = duration_of(&value)?;
    if !duration.is_finite() || duration <= 0.0 {
        return None;
    }
    let streams = value.get("streams")?.as_array()?;
    let video = streams
        .iter()
        .find(|stream| stream.get("codec_type").and_then(Value::as_str) == Some("video"))
        .or_else(|| streams.iter().find(|stream| stream.get("width").is_some()))?;
    let width = u32::try_from(video.get("width")?.as_u64()?).ok()?;
    let height = u32::try_from(video.get("height")?.as_u64()?).ok()?;
    let codec = video
        .get("codec_name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    Some((duration, width, height, codec))
}

fn fps_text(count: usize, duration_secs: f64) -> String {
    let fps = if duration_secs.is_finite() && duration_secs > 0.0 {
        count as f64 / duration_secs
    } else {
        1.0
    };
    let fps = if fps.is_finite() && fps > 0.0 {
        fps.max(0.0001)
    } else {
        1.0
    };
    format!("{fps:.4}")
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_owned()
}

/// Build an ffmpeg script that writes `count` evenly spaced JPEG frames.
///
/// `duration_secs` comes from the probe step; it is used to compute the `fps`
/// filter and is clamped to a positive value.
pub fn keyframe_script(path: &str, out_dir: &str, count: usize, duration_secs: f64) -> String {
    let fps = fps_text(count, duration_secs);
    let filter = format!("fps={fps},scale='min(768,iw)':-2");
    let pattern = if out_dir.ends_with('/') {
        format!("{out_dir}frame_%02d.jpg")
    } else {
        format!("{out_dir}/frame_%02d.jpg")
    };
    format!(
        "mkdir -p {dir}\n\
         ffmpeg -v error -y -i {input} -vf \"{filter}\" -q:v 5 {pattern} && echo {SENTINEL}\n",
        dir = shell_quote(out_dir),
        input = shell_quote(path),
        pattern = shell_quote(&pattern),
    )
}

/// One-line, non-secret metadata summary for notices and diagnostics.
pub fn metadata_summary(duration: f64, width: u32, height: u32, codec: &str) -> String {
    format!("{width}x{height} {codec}, {duration:.1}s")
}

#[cfg(test)]
mod tests {
    use super::{
        choose_video_strategy, ffprobe_script, fps_text, inline_payload_fits, keyframe_script,
        metadata_summary, parse_ffprobe, video_note, VideoStrategy, GEMINI_INLINE_MAX_BYTES,
        SENTINEL,
    };

    #[test]
    fn strategies_follow_provider_size_and_duration() {
        let mib: u64 = 1024 * 1024;
        let keyframes = |frame_count| VideoStrategy::ExtractKeyframes { frame_count };
        let cases = [
            (
                "gemini",
                "gemini-2.5-flash",
                20 * mib,
                60.0,
                VideoStrategy::NativeVideo,
            ),
            (
                "gemini",
                "gemini-2.5-flash",
                20 * mib + 1,
                60.0,
                keyframes(12),
            ),
            (
                "cli-agy",
                "gemini-3-pro",
                50 * mib,
                60.0,
                VideoStrategy::NativeVideo,
            ),
            (
                "cli-agy",
                "default",
                50 * mib,
                10.0,
                VideoStrategy::NativeVideo,
            ),
            ("cli-agy", "", 50 * mib, 30.0, VideoStrategy::NativeVideo),
            ("cli-agy", "claude-sonnet", mib, 10.0, keyframes(8)),
            ("cli-agy", "gemini", 50 * mib + 1, 15.0, keyframes(8)),
            ("cli-claude", "sonnet", mib, 10.0, keyframes(8)),
            ("openai", "gpt-4o", mib, 10.0, keyframes(8)),
            ("openai", "gpt-4o", mib, 30.0, keyframes(10)),
            ("openai", "gpt-4o", mib, 60.0, keyframes(12)),
        ];
        for (provider, model, size, duration, expected) in cases {
            assert_eq!(
                choose_video_strategy(provider, model, size, duration),
                expected,
                "provider={provider} model={model} size={size} duration={duration}"
            );
        }
    }

    #[test]
    fn ffprobe_json_yields_video_metadata() {
        let raw = r#"{
          "format": {"duration": "12.5"},
          "streams": [
            {"codec_type": "audio", "codec_name": "aac"},
            {"codec_type": "video", "codec_name": "h264", "width": 640, "height": 360}
          ]
        }"#;
        assert_eq!(
            parse_ffprobe(raw),
            Some((12.5, 640, 360, "h264".to_owned()))
        );
        assert_eq!(parse_ffprobe(r#"{"format":{"duration":"0.0"}}"#), None);
        assert_eq!(parse_ffprobe("not json"), None);
    }

    #[test]
    fn metadata_summary_is_one_compact_line() {
        assert_eq!(
            metadata_summary(12.5, 640, 360, "h264"),
            "640x360 h264, 12.5s"
        );
        assert!(!metadata_summary(30.0, 1920, 1080, "vp9").contains('\n'));
    }

    #[test]
    fn inline_guardrail_and_notes_stay_compact() {
        assert!(inline_payload_fits(GEMINI_INLINE_MAX_BYTES));
        assert!(!inline_payload_fits(GEMINI_INLINE_MAX_BYTES + 1));
        let keyframes = VideoStrategy::ExtractKeyframes { frame_count: 4 };
        let note = video_note("clip.mp4", 1024, &keyframes);
        assert_eq!(note, "[video: clip.mp4 (1024 bytes, 4 keyframes advised)]");
        assert!(!note.contains('\n'));
        let native = video_note("clip.mp4", 1024, &VideoStrategy::NativeVideo);
        assert!(native.contains("native upload unavailable"));
    }

    #[test]
    fn scripts_are_quoted_and_sentinel_terminated() {
        let probe = ffprobe_script("/tmp/a b'c.mp4");
        let prefix = "ffprobe -v quiet -print_format json -show_format -show_streams ";
        assert!(probe.starts_with(prefix));
        assert!(probe.contains("'/tmp/a b'\\''c.mp4'"));
        assert!(probe.ends_with(&format!(" && echo {SENTINEL}\n")));

        let frames = keyframe_script("/tmp/v.mp4", "/tmp/frames", 4, 20.0);
        assert!(frames.contains("fps=0.2,scale='min(768,iw)':-2"));
        assert!(frames.contains("-q:v 5 '/tmp/frames/frame_%02d.jpg'"));
        assert!(frames.ends_with(&format!(" && echo {SENTINEL}\n")));
        assert_eq!(fps_text(4, 0.0), "1");
        assert_eq!(fps_text(4, -5.0), "1");
        assert_eq!(fps_text(6, 20.0), "0.3");
    }
}
