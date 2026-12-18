//! Wire vocabulary for speech setup: the one state Settings shows for Hands-free
//! and voice-to-prompt, the engine and model it refers to, and the microphone
//! permission the phone reports.
//!
//! Decisions use the stable `STAGE_*` ids, never the display text. The view holds
//! plain status only: no audio, no transcript, no file path and no URL.

use serde::{Deserialize, Serialize};

/// The engine or model is still being checked. Also the state before any answer.
pub const STAGE_CHECKING: &str = "checking";
/// The speech engine is missing from this build.
pub const STAGE_MISSING_ENGINE: &str = "missing_engine";
/// The Ubuntu environment is required (the only engine on this build needs it) and is absent.
pub const STAGE_MISSING_GUEST: &str = "missing_guest";
/// The engine is present and the model is not installed yet.
pub const STAGE_MISSING_MODEL: &str = "missing_model";
/// A model file is present but is the wrong size, format or checksum.
pub const STAGE_INVALID_MODEL: &str = "invalid_model";
/// The model is downloading; `done` and `total` carry the progress.
pub const STAGE_DOWNLOADING: &str = "downloading";
/// The last install or smoke test failed; `message` and `fix` say why.
pub const STAGE_FAILED: &str = "failed";
/// The engine loads the model and transcribes the bundled fixture.
pub const STAGE_READY: &str = "ready";

/// The engine shipped inside the app's native library directory.
pub const ENGINE_NATIVE: &str = "native";
/// The whisper-cli inside the Ubuntu environment, from an existing install.
pub const ENGINE_GUEST: &str = "guest";

/// Microphone permission granted for Mesa.
pub const MIC_ALLOWED: &str = "allowed";
/// Not granted yet. Android asks when Hands-free starts.
pub const MIC_ASK_ON_START: &str = "ask_on_start";
/// The answer has not arrived yet.
pub const MIC_UNKNOWN: &str = "unknown";

/// Approximate size of the Whisper Base model download, in bytes, shown before
/// the user starts a download. The exact size is checked on install.
pub const WHISPER_MODEL_DOWNLOAD_BYTES: u64 = 147_951_465;

/// What Settings shows for speech setup. Sent after every change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpeechSetupView {
    /// One of the `STAGE_*` ids. Empty only before the first view.
    pub stage: String,
    /// `ENGINE_NATIVE`, `ENGINE_GUEST`, or empty when no engine is usable.
    pub engine: String,
    /// One line of status, in plain text.
    pub message: String,
    /// One line of fix, in plain text. Empty when nothing is needed.
    pub fix: String,
    /// The download size shown before a download starts.
    pub download_bytes: u64,
    /// Bytes received so far while `stage` is `STAGE_DOWNLOADING`.
    pub done: u64,
    /// Total bytes of the download, or zero when unknown.
    pub total: u64,
    /// One of the `MIC_*` ids.
    pub mic: String,
}

impl Default for SpeechSetupView {
    fn default() -> Self {
        Self {
            stage: STAGE_CHECKING.to_owned(),
            engine: String::new(),
            message: "Checking speech setup…".to_owned(),
            fix: String::new(),
            download_bytes: WHISPER_MODEL_DOWNLOAD_BYTES,
            done: 0,
            total: 0,
            mic: MIC_UNKNOWN.to_owned(),
        }
    }
}

impl SpeechSetupView {
    /// True when the stage is `STAGE_READY`.
    pub fn is_ready(&self) -> bool {
        self.stage == STAGE_READY
    }

    /// True when the stage offers the one-tap install (missing or invalid model,
    /// or a failed attempt that can be retried).
    pub fn offers_install(&self) -> bool {
        matches!(
            self.stage.as_str(),
            STAGE_MISSING_MODEL | STAGE_INVALID_MODEL | STAGE_FAILED
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        SpeechSetupView, STAGE_CHECKING, STAGE_DOWNLOADING, STAGE_FAILED, STAGE_INVALID_MODEL,
        STAGE_MISSING_ENGINE, STAGE_MISSING_MODEL, STAGE_READY, WHISPER_MODEL_DOWNLOAD_BYTES,
    };

    #[test]
    fn the_default_view_is_checking_with_the_download_size() {
        let view = SpeechSetupView::default();
        assert_eq!(view.stage, STAGE_CHECKING);
        assert!(!view.is_ready());
        assert!(!view.offers_install());
        assert_eq!(view.download_bytes, WHISPER_MODEL_DOWNLOAD_BYTES);
        assert_eq!(view.mic, super::MIC_UNKNOWN);
    }

    #[test]
    fn install_is_offered_only_for_model_stages_and_retries() {
        let mut view = SpeechSetupView::default();
        for (stage, offered) in [
            (STAGE_MISSING_MODEL, true),
            (STAGE_INVALID_MODEL, true),
            (STAGE_FAILED, true),
            (STAGE_MISSING_ENGINE, false),
            (STAGE_DOWNLOADING, false),
            (STAGE_READY, false),
        ] {
            view.stage = stage.to_owned();
            assert_eq!(view.offers_install(), offered, "{stage}");
        }
        view.stage = STAGE_READY.to_owned();
        assert!(view.is_ready());
    }
}
