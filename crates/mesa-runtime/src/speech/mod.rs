//! Speech setup for Hands-free and voice-to-prompt.
//!
//! One engine turns speech into text on the phone. Either the `libwhisper-cli.so`
//! that this build ships in the native library directory, or an existing
//! `whisper-cli` inside the Ubuntu guest (an earlier install) can do it. Both use
//! the pinned Whisper Base multilingual model, which is downloaded on demand and
//! is never bundled. The planner routes (Local, API and CLI harnesses) do not
//! depend on this module.
//!
//! Every decision is a pure function of [`Facts`] (see [`plan`] and [`view_for`]).
//! The probe in [`probe`] gathers the facts and the actor applies the answer.
//! Nothing here opens the microphone.

pub mod download;
pub mod engine;
pub mod model;
pub mod probe;

use std::path::PathBuf;
use std::sync::OnceLock;

use mesa_proto::{
    SpeechSetupView, ENGINE_GUEST, ENGINE_NATIVE, STAGE_DOWNLOADING, STAGE_FAILED,
    STAGE_INVALID_MODEL, STAGE_MISSING_ENGINE, STAGE_MISSING_GUEST, STAGE_MISSING_MODEL,
    STAGE_READY, WHISPER_MODEL_DOWNLOAD_BYTES,
};

pub use model::ModelState;
pub use probe::Outcome;

/// File name of the pinned Whisper Base multilingual model.
pub const WHISPER_MODEL_FILE: &str = "ggml-base.bin";
/// The one URL the model is ever fetched from: an exact revision on Hugging Face.
pub const WHISPER_MODEL_URL: &str = "https://huggingface.co/ggerganov/whisper.cpp/resolve/0b364b566045a405be7225ee1e415a073e04da77/ggml-base.bin";
/// SHA-256 of the file at [`WHISPER_MODEL_URL`].
pub const WHISPER_MODEL_SHA256: &str =
    "60ed5bc3dd14eea856493d334349b405782ddcaf0028d4b5df4088345fba2efe";
/// Exact size of the file at [`WHISPER_MODEL_URL`], in bytes.
pub const WHISPER_MODEL_BYTES: u64 = WHISPER_MODEL_DOWNLOAD_BYTES;
/// Name of the native engine inside the app's native library directory. The
/// `lib` prefix and `.so` suffix make Android extract and execute it.
pub const NATIVE_ENGINE_FILE: &str = "libwhisper-cli.so";
/// Synthetic 1-second 16 kHz mono clip (a tone, no speech) for the smoke test.
pub const SMOKE_FIXTURE: &[u8] = include_bytes!("fixtures/smoke-16k-mono.wav");

/// Explains the feature in one line. Shown next to the install action.
pub const EXPLAIN: &str =
    "Whisper turns speech into text on this phone. The AI model you pick plans the task.";

static NATIVE_LIB_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Record the app's native library directory once, at shell bootstrap.
pub fn set_native_lib_dir(dir: PathBuf) {
    let _ = NATIVE_LIB_DIR.set(dir);
}

/// Path of the native engine, when the native library directory is known.
pub fn native_engine_path() -> Option<PathBuf> {
    NATIVE_LIB_DIR.get().map(|dir| dir.join(NATIVE_ENGINE_FILE))
}

/// Which engine a plan uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineKind {
    /// The engine shipped with this build. Needs no Ubuntu environment.
    Native,
    /// An existing `whisper-cli` inside the Ubuntu guest.
    Guest,
}

impl EngineKind {
    /// The stable engine id sent to the UI.
    pub fn id(self) -> &'static str {
        match self {
            Self::Native => ENGINE_NATIVE,
            Self::Guest => ENGINE_GUEST,
        }
    }
}

/// What the guest looked like. `Unavailable` covers no rootfs and a guest that
/// did not answer in time, so the native engine can still be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuestFacts {
    Unavailable,
    Present { cli: bool, model: ModelState },
}

/// Everything the probe learned. Plain values only, so [`plan`] is testable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Facts {
    /// The native engine exists in the native library directory.
    pub native_engine: bool,
    /// The model under the native store.
    pub native_model: ModelState,
    pub guest: GuestFacts,
}

/// The outcome of the facts, before the smoke test.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Plan {
    /// An engine and a model are present. The smoke test decides readiness.
    Usable(EngineKind),
    /// An engine is present but its model is not. `invalid` means a file exists
    /// and is the wrong size or format, so it is replaced, not kept.
    NeedModel { engine: EngineKind, invalid: bool },
    /// Nothing in this build can transcribe.
    MissingEngine,
    /// The only engine needs the Ubuntu environment, which is not set up.
    MissingGuest,
}

/// Choose the plan. Order matters and is fixed:
/// 1. A complete guest install is kept and used, so existing installs are unchanged.
/// 2. A complete native install is used, which needs no Ubuntu environment.
/// 3. A guest `whisper-cli` with a missing model gets the model (model-only repair).
/// 4. A native engine with a missing model gets the model.
/// 5. Otherwise the engine or the guest is what is missing.
pub fn plan(facts: Facts) -> Plan {
    if let GuestFacts::Present {
        cli: true,
        model: ModelState::Valid,
    } = facts.guest
    {
        return Plan::Usable(EngineKind::Guest);
    }
    if facts.native_engine && facts.native_model == ModelState::Valid {
        return Plan::Usable(EngineKind::Native);
    }
    if let GuestFacts::Present { cli: true, model } = facts.guest {
        return Plan::NeedModel {
            engine: EngineKind::Guest,
            invalid: model == ModelState::Invalid,
        };
    }
    if facts.native_engine {
        return Plan::NeedModel {
            engine: EngineKind::Native,
            invalid: facts.native_model == ModelState::Invalid,
        };
    }
    match facts.guest {
        GuestFacts::Present { cli: false, .. } => Plan::MissingEngine,
        GuestFacts::Present { cli: true, .. } | GuestFacts::Unavailable => Plan::MissingGuest,
    }
}

/// The view while the model downloads. `done` and `total` are bytes.
pub fn downloading_view(done: u64, total: u64, engine: EngineKind) -> SpeechSetupView {
    let percent = if total == 0 {
        0
    } else {
        (done.saturating_mul(100) / total).min(100)
    };
    SpeechSetupView {
        stage: STAGE_DOWNLOADING.to_owned(),
        engine: engine.id().to_owned(),
        message: format!("Downloading the speech model… {percent}%"),
        fix: "Keep Mesa open. Cancel stops the download and keeps what arrived.".to_owned(),
        download_bytes: WHISPER_MODEL_BYTES,
        done,
        total,
        mic: String::new(),
    }
}

/// The settled view for a plan. `smoke` is the test-clip result when one ran.
/// `mic` is the microphone answer, kept as the view already holds it.
pub fn view_for(plan: Plan, smoke: Option<&Result<(), String>>, mic: &str) -> SpeechSetupView {
    let (stage, engine, message, fix) = match plan {
        Plan::Usable(kind) => match smoke {
            None => (
                mesa_proto::STAGE_CHECKING,
                kind.id(),
                "Checking the speech engine…".to_owned(),
                String::new(),
            ),
            Some(Ok(())) => (
                STAGE_READY,
                kind.id(),
                "Speech is ready. Hands-free can listen for a task.".to_owned(),
                String::new(),
            ),
            Some(Err(reason)) => (
                STAGE_FAILED,
                kind.id(),
                format!("The speech check failed: {}", clip(reason)),
                "Press Retry. The model is checked against its full checksum first; a healthy model is kept."
                    .to_owned(),
            ),
        },
        Plan::NeedModel { engine, invalid } => {
            let (stage, message, fix) = if invalid {
                (
                    STAGE_INVALID_MODEL,
                    "The speech model on this phone is damaged. It will be replaced.",
                    "Press Install Whisper. Only the model is downloaded.",
                )
            } else {
                (
                    STAGE_MISSING_MODEL,
                    EXPLAIN,
                    "Press Install Whisper. Only the speech model (about 148 MB) is downloaded.",
                )
            };
            (stage, engine.id(), message.to_owned(), fix.to_owned())
        }
        Plan::MissingEngine => (
            STAGE_MISSING_ENGINE,
            "",
            "This build of Mesa has no speech engine.".to_owned(),
            "Update Mesa to a build that includes the speech engine.".to_owned(),
        ),
        Plan::MissingGuest => (
            STAGE_MISSING_GUEST,
            "",
            "Speech needs the Ubuntu environment on this build.".to_owned(),
            "Set up the Ubuntu environment first, or update Mesa to a build with the speech engine."
                .to_owned(),
        ),
    };
    SpeechSetupView {
        stage: stage.to_owned(),
        engine: engine.to_owned(),
        message,
        fix,
        download_bytes: WHISPER_MODEL_BYTES,
        done: 0,
        total: 0,
        mic: mic.to_owned(),
    }
}

/// A view for a failed install (download, space or checksum).
pub fn failed_view(message: &str, engine: EngineKind, mic: &str) -> SpeechSetupView {
    SpeechSetupView {
        stage: STAGE_FAILED.to_owned(),
        engine: engine.id().to_owned(),
        message: clip(message),
        fix: "Check the connection and free space, then press Retry.".to_owned(),
        download_bytes: WHISPER_MODEL_BYTES,
        done: 0,
        total: 0,
        mic: mic.to_owned(),
    }
}

/// The view after the person stops a download. The partial file is kept, so the
/// next install resumes it.
pub fn stopped_view(engine: EngineKind, mic: &str) -> SpeechSetupView {
    SpeechSetupView {
        stage: STAGE_MISSING_MODEL.to_owned(),
        engine: engine.id().to_owned(),
        message: "Download stopped. Install Whisper resumes from where it stopped.".to_owned(),
        fix: "Press Install Whisper to continue.".to_owned(),
        download_bytes: WHISPER_MODEL_BYTES,
        done: 0,
        total: 0,
        mic: mic.to_owned(),
    }
}

/// One line, bounded, with control characters replaced.
pub fn clip(text: &str) -> String {
    text.chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .take(200)
        .collect::<String>()
        .trim()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use mesa_proto::{
        ENGINE_GUEST, ENGINE_NATIVE, STAGE_DOWNLOADING, STAGE_FAILED, STAGE_INVALID_MODEL,
        STAGE_MISSING_ENGINE, STAGE_MISSING_GUEST, STAGE_MISSING_MODEL, STAGE_READY,
    };

    use super::{
        downloading_view, plan, view_for, EngineKind, Facts, GuestFacts, ModelState, Plan,
        SMOKE_FIXTURE, WHISPER_MODEL_SHA256,
    };

    fn facts(native_engine: bool, native_model: ModelState, guest: GuestFacts) -> Facts {
        Facts {
            native_engine,
            native_model,
            guest,
        }
    }

    const NO_GUEST: GuestFacts = GuestFacts::Unavailable;
    const GUEST_READY: GuestFacts = GuestFacts::Present {
        cli: true,
        model: ModelState::Valid,
    };

    #[test]
    fn a_clean_phone_with_the_native_engine_needs_only_the_model() {
        let clean = facts(true, ModelState::Missing, NO_GUEST);
        assert_eq!(
            plan(clean),
            Plan::NeedModel {
                engine: EngineKind::Native,
                invalid: false
            }
        );
    }

    #[test]
    fn a_native_engine_with_a_good_model_is_usable_without_ubuntu() {
        let ready = facts(true, ModelState::Valid, NO_GUEST);
        assert_eq!(plan(ready), Plan::Usable(EngineKind::Native));
    }

    #[test]
    fn an_existing_complete_guest_install_is_kept_and_used_first() {
        let both = facts(true, ModelState::Valid, GUEST_READY);
        assert_eq!(plan(both), Plan::Usable(EngineKind::Guest));
        let guest_only = facts(false, ModelState::Missing, GUEST_READY);
        assert_eq!(plan(guest_only), Plan::Usable(EngineKind::Guest));
    }

    #[test]
    fn a_guest_cli_with_a_missing_model_gets_only_the_model() {
        let repair = facts(
            true,
            ModelState::Missing,
            GuestFacts::Present {
                cli: true,
                model: ModelState::Missing,
            },
        );
        assert_eq!(
            plan(repair),
            Plan::NeedModel {
                engine: EngineKind::Guest,
                invalid: false
            }
        );
    }

    #[test]
    fn a_damaged_model_is_reported_as_invalid_not_missing() {
        let damaged = facts(true, ModelState::Invalid, NO_GUEST);
        assert_eq!(
            plan(damaged),
            Plan::NeedModel {
                engine: EngineKind::Native,
                invalid: true
            }
        );
        let stale_guest = facts(
            false,
            ModelState::Missing,
            GuestFacts::Present {
                cli: true,
                model: ModelState::Invalid,
            },
        );
        assert_eq!(
            plan(stale_guest),
            Plan::NeedModel {
                engine: EngineKind::Guest,
                invalid: true
            }
        );
    }

    #[test]
    fn a_missing_guest_cli_without_a_native_engine_is_a_missing_engine() {
        let no_cli = facts(
            false,
            ModelState::Missing,
            GuestFacts::Present {
                cli: false,
                model: ModelState::Missing,
            },
        );
        assert_eq!(plan(no_cli), Plan::MissingEngine);
    }

    #[test]
    fn no_native_engine_and_no_ubuntu_needs_the_guest() {
        assert_eq!(
            plan(facts(false, ModelState::Missing, NO_GUEST)),
            Plan::MissingGuest
        );
    }

    #[test]
    fn unavailable_ubuntu_never_blocks_the_native_engine() {
        assert_eq!(
            plan(facts(true, ModelState::Valid, NO_GUEST)),
            Plan::Usable(EngineKind::Native)
        );
    }

    #[test]
    fn views_use_stable_stage_ids_and_name_the_engine() {
        let clean = view_for(
            plan(facts(true, ModelState::Missing, NO_GUEST)),
            None,
            "ask_on_start",
        );
        assert_eq!(clean.stage, STAGE_MISSING_MODEL);
        assert_eq!(clean.engine, ENGINE_NATIVE);
        assert!(clean.message.contains("Whisper turns speech into text"));
        assert!(clean.fix.contains("148 MB"));
        assert_eq!(clean.mic, "ask_on_start");

        let damaged = view_for(
            Plan::NeedModel {
                engine: EngineKind::Native,
                invalid: true,
            },
            None,
            "",
        );
        assert_eq!(damaged.stage, STAGE_INVALID_MODEL);

        let ready = view_for(Plan::Usable(EngineKind::Guest), Some(&Ok(())), "");
        assert_eq!(ready.stage, STAGE_READY);
        assert_eq!(ready.engine, ENGINE_GUEST);

        let broken = view_for(
            Plan::Usable(EngineKind::Native),
            Some(&Err("exit 1".to_owned())),
            "",
        );
        assert_eq!(broken.stage, STAGE_FAILED);
        assert!(broken.message.contains("exit 1"));

        let checking = view_for(Plan::Usable(EngineKind::Native), None, "");
        assert_eq!(checking.stage, mesa_proto::STAGE_CHECKING);

        assert_eq!(
            view_for(Plan::MissingEngine, None, "").stage,
            STAGE_MISSING_ENGINE
        );
        assert_eq!(
            view_for(Plan::MissingGuest, None, "").stage,
            STAGE_MISSING_GUEST
        );
    }

    #[test]
    fn the_downloading_view_reports_a_bounded_percentage() {
        let half = downloading_view(50, 100, EngineKind::Native);
        assert_eq!(half.stage, STAGE_DOWNLOADING);
        assert!(half.message.ends_with("50%"), "{}", half.message);
        let unknown = downloading_view(10, 0, EngineKind::Native);
        assert!(unknown.message.ends_with("0%"));
        let over = downloading_view(200, 100, EngineKind::Native);
        assert!(over.message.ends_with("100%"));
    }

    #[test]
    fn the_pinned_model_and_fixture_are_fixed_values() {
        assert_eq!(WHISPER_MODEL_SHA256.len(), 64);
        assert!(SMOKE_FIXTURE.starts_with(b"RIFF"));
        assert_eq!(SMOKE_FIXTURE.len(), 32_044);
    }
}
