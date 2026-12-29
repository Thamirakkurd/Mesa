use super::{append_transcript, format_usd, normalize_voice_engine};

#[test]
fn usd_format_uses_four_decimals() {
    assert_eq!(format_usd(0), "$0.0000");
    assert_eq!(format_usd(4_200), "$0.0042");
    assert_eq!(format_usd(1_234_567), "$1.2345");
    assert_eq!(format_usd(1_000_000), "$1.0000");
    assert_eq!(format_usd(999), "$0.0009");
}

#[test]
fn append_transcript_handles_empty_and_blank_text() {
    assert_eq!(append_transcript("", "hello"), "hello");
    assert_eq!(append_transcript("", "  hello  "), "hello");
    assert_eq!(append_transcript("draft", ""), "draft");
    assert_eq!(append_transcript("draft", "   "), "draft");
    assert_eq!(append_transcript("", ""), "");
}

#[test]
fn append_transcript_inserts_exactly_one_space_when_needed() {
    assert_eq!(append_transcript("hello", "world"), "hello world");
    assert_eq!(append_transcript("hello ", "world"), "hello world");
    assert_eq!(append_transcript("hello  ", "world"), "hello  world");
    assert_eq!(append_transcript("hello\n", "world"), "hello\nworld");
    // Existing text is never cleared or rewritten.
    assert_eq!(append_transcript("keep  me", "and me"), "keep  me and me");
}

#[test]
fn append_transcript_preserves_kurdish_and_arabic_text() {
    // Kurdish Sorani (Arabic script) and Arabic survive verbatim.
    assert_eq!(append_transcript("", "سڵاو"), "سڵاو");
    assert_eq!(append_transcript("سڵاو", "چۆنیت"), "سڵاو چۆنیت");
    assert_eq!(append_transcript("مرحبا ", "بالعالم"), "مرحبا بالعالم");
    assert_eq!(append_transcript("hello", "سڵاو چۆنیت"), "hello سڵاو چۆنیت");
}

#[test]
fn local_gguf_is_a_known_keyless_provider() {
    assert!(super::is_known_provider(super::LOCAL_GGUF_PROVIDER_ID));
    assert!(super::is_chat_provider(super::LOCAL_GGUF_PROVIDER_ID));
    assert!(!super::provider_needs_api_key(
        super::LOCAL_GGUF_PROVIDER_ID
    ));
    assert!(!super::provider_needs_api_key("custom"));
    assert!(super::provider_needs_api_key("anthropic"));
    // CLI harnesses authenticate inside their own signed-in CLI.
    for cli in super::HarnessId::ALL {
        assert!(!super::provider_needs_api_key(cli.provider_id()), "{cli:?}");
    }
    assert_eq!(super::LOCAL_LLM_PORT, 9931);
    assert_eq!(super::LOCAL_LLM_BASE_URL, "http://127.0.0.1:9931/v1");
}

#[test]
fn local_model_presets_build_download_urls() {
    for preset in super::LOCAL_MODEL_PRESETS {
        let url = preset.url();
        assert!(url.starts_with("https://huggingface.co/"), "{url}");
        assert!(url.contains("/resolve/"), "{url}");
        assert!(url.ends_with(".gguf"), "{url}");
        assert!(preset.approx_size_mb > 0, "{}", preset.id);
    }
}

#[test]
fn normalize_voice_engine_defaults_to_speech() {
    assert_eq!(normalize_voice_engine(""), "speech");
    assert_eq!(normalize_voice_engine("speech"), "speech");
    assert_eq!(normalize_voice_engine("bogus"), "speech");
    assert_eq!(normalize_voice_engine("whisper"), "whisper");
    assert_eq!(normalize_voice_engine(" Whisper "), "whisper");
    assert_eq!(normalize_voice_engine("Phone"), "phone");
    assert_eq!(normalize_voice_engine("tinyasr"), "tinyasr");
    assert_eq!(normalize_voice_engine(" TinyASR "), "tinyasr");
}
