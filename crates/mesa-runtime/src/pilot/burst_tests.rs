use std::sync::{Arc, Mutex};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use image::codecs::png::PngEncoder;
use image::{ExtendedColorType, ImageEncoder, ImageFormat, RgbImage};
use serde_json::json;
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

use super::{
    burst_fetch_command, burst_params, burst_script, clamp_duration, clamp_fps, contact_sheets,
    dedup_frames, fallback_trigger, fallback_trigger_index, ffmpeg_command, format_ts, frame_jpegs,
    frame_timestamps, is_record_exit_ok, parse_display_size, record_command, trigger_commands,
    BurstFrame, BurstParams, HOST_BURST_PATH, SIGINT_COMMAND,
};
use crate::pilot::rish::{RishFuture, RishOutput, RishRunner, DEFAULT_APP_ID};
use crate::pilot::ui_tree::parse_ui_xml;
use crate::pilot::PilotService;

fn solid(width: u32, height: u32, rgb: [u8; 3], ts: f32) -> BurstFrame {
    BurstFrame {
        image: image::DynamicImage::ImageRgb8(RgbImage::from_pixel(width, height, image::Rgb(rgb))),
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
