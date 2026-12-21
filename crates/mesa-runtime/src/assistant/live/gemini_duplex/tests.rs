//! Tests for the Gemini Live Duplex backend.

use serde_json::json;

use super::*;
use crate::assistant::live::traits::{base64_decode, base64_encode};

#[test]
fn handshake_disables_storage_and_uses_low_thinking() {
    let frame = handshake_frame(&DuplexConfig::new("test-key"));
    let create = &frame["interaction"]["create"];
    assert_eq!(create["store"], json!(false));
    assert_eq!(create["thinking_level"], json!("low"));
    assert_ne!(create["thinking_level"], json!("minimal"));
    assert_eq!(
        create["generation_config"]["audio_config"]["input_stream"],
        json!("audio/pcm;rate=16000")
    );
    assert_eq!(create["model"], json!(MODEL));
    assert_eq!(create["tools"].as_array().expect("tools").len(), 6);
    assert!(create["system_instruction"]
        .as_str()
        .expect("prompt")
        .contains("Skydive"));
}

#[test]
fn the_api_key_never_appears_in_the_handshake_body() {
    let frame = handshake_frame(&DuplexConfig::new("super-secret-key")).to_string();
    assert!(
        !frame.contains("super-secret-key"),
        "key goes in a header, never the body"
    );
}

#[test]
fn readiness_requires_a_server_confirmation() {
    assert!(!is_ready_frame(&json!({ "interaction": {} })));
    assert!(is_ready_frame(&json!({ "interaction": { "created": {} } })));
    assert!(is_ready_frame(
        &json!({ "interaction": { "connected": {} } })
    ));
    assert!(requires_reconnection(
        &json!({ "interaction": { "requires_reconnection": {} } })
    ));
    assert!(!requires_reconnection(
        &json!({ "interaction": { "created": {} } })
    ));
}

#[test]
fn parses_audio_and_transcripts_and_skips_interim() {
    let audio = base64_encode(&[1u8, 2, 3, 4]);
    let events = parse_server_frame(&json!({
        "output": {
            "audio": { "append": { "data": audio } },
            "transcript": { "delta": { "text": "hello" } },
        }
    }));
    assert!(events.contains(&LiveEvent::AudioOut {
        pcm_24k: vec![1, 2, 3, 4]
    }));
    assert!(events.contains(&LiveEvent::TranscriptOut {
        text: "hello".to_owned()
    }));

    let interim = parse_server_frame(&json!({
        "input": { "transcript": { "text": "hmm", "interim": true } }
    }));
    assert!(interim.is_empty(), "interim input transcripts are skipped");

    let final_input = parse_server_frame(&json!({
        "input": { "transcript": { "text": "open settings", "final": true } }
    }));
    assert_eq!(
        final_input,
        vec![LiveEvent::TranscriptIn {
            text: "open settings".to_owned(),
            final_turn: true
        }]
    );
}

#[test]
fn parses_tool_calls_interruptions_and_completion() {
    let events = parse_server_frame(&json!({
        "function_call": [{ "id": "c1", "name": "act", "args": { "command": "tap 1 2" } }],
        "output": { "interrupted": {} },
        "interaction": { "completed": {} },
    }));
    assert!(events
        .iter()
        .any(|e| matches!(e, LiveEvent::ToolCall { call_id, name, .. } if call_id == "c1" && name == "act")));
    assert!(events.contains(&LiveEvent::Interrupted));
    assert!(events.contains(&LiveEvent::TurnComplete));
}

#[test]
fn errors_are_redacted() {
    let events = parse_server_frame(&json!({
        "error": { "message": "bad request at ?key=SECRET123" }
    }));
    match &events[0] {
        LiveEvent::Error(message) => {
            assert!(!message.contains("SECRET123"), "{message}");
            assert!(message.contains("<redacted>"), "{message}");
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn frame_budget_allows_one_per_second() {
    let mut times = std::collections::VecDeque::new();
    let now = std::time::Instant::now();
    assert!(frame_times_ok(&times, MAX_FPS));
    times.push_back(now);
    assert!(
        !frame_times_ok(&times, MAX_FPS),
        "second frame in the same second is refused"
    );
    times.pop_front();
    times.push_back(now - std::time::Duration::from_secs(2));
    assert!(frame_times_ok(&times, MAX_FPS), "an old frame ages out");
}

#[test]
fn video_frames_carry_a_jpeg_mime_type() {
    let frame = GeminiDuplex::video_frame(&[0xFF, 0xD8, 0xFF]);
    assert_eq!(
        frame["input"]["video"]["append"]["mime_type"],
        json!("image/jpeg")
    );
    let encoded = frame["input"]["video"]["append"]["data"]
        .as_str()
        .expect("data");
    assert_eq!(
        base64_decode(encoded).expect("decodes"),
        vec![0xFF, 0xD8, 0xFF]
    );
}
