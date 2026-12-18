//! Voice-to-prompt commands: Android `SpeechRecognizer` relay and the
//! optional local Whisper (`whisper-cli` in PRoot) recording path.
//!
//! The Kotlin shim is strings-only: partial/final/error callbacks cross JNI
//! as (`kind`, `text`) and are relayed verbatim (bounded) as
//! [`DaemonBody::VoiceTranscript`]. The UI applies a final transcript to
//! the composer draft with [`mesa_proto::append_transcript`], which never
//! clears existing text. Whisper mode records a 16 kHz WAV on the host
//! (`record_audio` host request), stages it at a guest `/tmp` file of its own
//! and transcribes it in PRoot; the default engine is always the instant
//! `SpeechRecognizer` shim.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use mesa_core::now_ms;
use mesa_proto::{normalize_voice_engine, ClientBody, DaemonBody, VOICE_ENGINE_WHISPER};
use tokio::sync::oneshot;

use super::tools_ops::guest_output_full;
use super::{AuxEvent, Session};
use crate::conv_writer::ConvCmd;
use crate::devtools;
use crate::shell::ShellLauncher;
use crate::speech::engine::{self, Backend};

/// Characters kept per relayed transcript fragment.
const MAX_TRANSCRIPT_CHARS: usize = 4096;

const TRANSCRIBE_TIMEOUT: Duration = Duration::from_secs(180);

/// Map one shim `kind` (`partial` | `final` | `error`) to the wire triple
/// `(partial, text, error)`; unknown kinds are ignored (`None`).
fn voice_event(kind: &str, text: &str) -> Option<(bool, String, String)> {
    let bounded: String = text.chars().take(MAX_TRANSCRIPT_CHARS).collect();
    match kind {
        "partial" => Some((true, bounded, String::new())),
        "final" => Some((false, bounded, String::new())),
        "error" => {
            let error = if bounded.trim().is_empty() {
                "Voice recognition failed".to_owned()
            } else {
                bounded
            };
            Some((false, String::new(), error))
        }
        _ => None,
    }
}

impl Session {
    /// Dispatch voice control bodies; other commands are ignored.
    pub(super) async fn on_voice_command(&mut self, body: ClientBody) {
        match body {
            ClientBody::StartVoice { lang } => self.start_voice(lang).await,
            ClientBody::StopVoice => self.stop_voice().await,
            ClientBody::SetVoiceEngine { engine } => self.set_voice_engine(engine).await,
            _ => {}
        }
    }

    /// Load the persisted voice engine once on cold start (default speech).
    pub(super) async fn load_voice_engine(&mut self) {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::GetMeta {
            key: "voice_engine".to_owned(),
            reply,
        });
        match receiver.await {
            Ok(Ok(Some(value))) => self.voice.engine = normalize_voice_engine(&value),
            Ok(Ok(None)) => {}
            Ok(Err(err)) => log::error!("voice engine load failed: {err}"),
            Err(_) => log::error!("voice engine receiver was dropped"),
        }
    }

    /// Normalize, persist and republish the voice engine selection. Picking
    /// Whisper re-runs guest detection so the snapshot flag is fresh.
    async fn set_voice_engine(&mut self, engine: String) {
        self.voice.engine = normalize_voice_engine(&engine);
        self.conv(ConvCmd::SetMeta {
            key: "voice_engine".to_owned(),
            value: Some(self.voice.engine.clone()),
        });
        let value_json = serde_json::to_string(&self.voice.engine).unwrap_or_default();
        self.emit_setting_patch("voice_engine", value_json).await;
        if self.voice.engine == VOICE_ENGINE_WHISPER {
            self.start_speech_probe();
        }
    }

    /// Whether the Whisper recording path serves this start: selected in
    /// Settings and detected in the guest. Anything else is the shim.
    fn whisper_active(&self) -> bool {
        self.voice.engine == VOICE_ENGINE_WHISPER && self.voice.speech.ready()
    }

    /// Start listening. Whisper mode asks the host shim to record WAV;
    /// otherwise the `SpeechRecognizer` shim starts (device-default
    /// language unless `lang` is given).
    async fn start_voice(&mut self, lang: Option<String>) {
        if self.voice.listening {
            return;
        }
        // Pilot Live's one-shot microphone (including its permission wait)
        // holds the microphone; a chat recording never overlaps it.
        if self.pilot_live.voice_capture.is_some() {
            self.emit_voice(false, "", "Pilot Live is listening. Stop it first.")
                .await;
            return;
        }
        if self.assistant_holds_mic() {
            self.emit_voice(false, "", "The assistant is listening. Stop it first.")
                .await;
            return;
        }
        // The same rule for Hands-free, which holds the microphone for its whole run.
        if self.pilot_hands_free_listening() {
            self.emit_voice(false, "", "Hands-free is listening. Stop it first.")
                .await;
            return;
        }
        if self.whisper_active() {
            let path = self.voice_wav_path();
            if let Some(parent) = path.parent() {
                if std::fs::create_dir_all(parent).is_err() {
                    self.emit_voice(false, "", "Could not start recording")
                        .await;
                    return;
                }
            }
            self.voice.recording = Some(path.clone());
            self.voice.listening = true;
            let _ = self
                .shared
                .transport
                .host_request("record_audio", &path.to_string_lossy());
            return;
        }
        self.voice.listening = true;
        let lang = lang.unwrap_or_default().trim().to_owned();
        let _ = self.shared.transport.host_request("start_voice", &lang);
    }

    /// Stop listening. Whisper mode stops the recorder; transcription
    /// starts only when the shim reports `recorded` (its record thread
    /// patches the WAV header off the main thread, so reading the file
    /// here could race a half-written recording). Shim mode stops the
    /// recognizer (its trailing final still arrives and is relayed).
    async fn stop_voice(&mut self) {
        if self.voice.recording.is_some() {
            self.voice.listening = false;
            let _ = self.shared.transport.host_request("stop_record_audio", "");
            return;
        }
        if self.voice.listening {
            self.voice.listening = false;
            let _ = self.shared.transport.host_request("stop_voice", "");
        }
    }

    /// Relay one shim callback (`partial` | `final` | `error`) from JNI.
    /// Partials only flow while listening; finals/errors always land and
    /// end the listening state.
    pub(super) async fn on_speech_event(&mut self, kind: String, text: String) {
        // Pilot Live's one-shot microphone reports on its own capture id and
        // never touches the composer.
        if let Some(rest) = kind.strip_prefix("pilot_live:") {
            self.on_pilot_live_speech(rest, text).await;
            return;
        }
        // The host's string-event channel also carries the newest-media
        // list for the long-press photo pop-up.
        if kind == "recent_media" {
            self.on_recent_media(&text).await;
            return;
        }
        // The microphone permission answer for speech setup.
        if kind == "mic_status" {
            self.on_mic_status(&text).await;
            return;
        }
        // `recorded` is the Whisper shim's "WAV finished" signal, not a
        // transcript: consume the staging slot and transcribe off-actor.
        if kind == "recorded" {
            if let Some(path) = self.voice.recording.take() {
                self.spawn_whisper_transcription(path);
            }
            return;
        }
        let Some((partial, text, error)) = voice_event(&kind, &text) else {
            return;
        };
        if partial && !self.voice.listening {
            return;
        }
        if !partial {
            // A shim error mid-recording abandons the Whisper capture:
            // reset drops the staging slot so StopVoice cannot transcribe it.
            if self.voice.reset() {
                let _ = self.shared.transport.host_request("stop_record_audio", "");
            }
        }
        self.emit_voice(partial, &text, &error).await;
    }

    /// Apply a finished Whisper transcription as a final transcript (or a
    /// voice error the composer surfaces inline).
    pub(super) async fn on_voice_transcribed(&mut self, result: Result<String, String>) {
        match result {
            Ok(text) => self.emit_voice(false, &text, "").await,
            Err(error) => self.emit_voice(false, "", &error).await,
        }
    }

    /// Emit one bounded `VoiceTranscript` frame.
    async fn emit_voice(&self, partial: bool, text: &str, error: &str) {
        let bounded: String = text.chars().take(MAX_TRANSCRIPT_CHARS).collect();
        let error: String = error.chars().take(MAX_TRANSCRIPT_CHARS).collect();
        self.emit(DaemonBody::VoiceTranscript {
            partial,
            text: bounded,
            error,
        })
        .await;
    }

    /// Host WAV path for one Whisper recording (app-private `voice/` dir).
    /// Unique per recording via a monotonic counter as well as the clock:
    /// two recordings inside the same millisecond must never share a file,
    /// or the second one would append onto the first one's bytes.
    fn voice_wav_path(&self) -> PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.shared
            .data_dir()
            .join("voice")
            .join(format!("voice-{}-{}.wav", now_ms(), seq))
    }

    /// Transcribe the host WAV with the engine speech setup chose. Without a
    /// ready engine the recording is discarded and the composer is told why.
    fn spawn_whisper_transcription(&self, host_wav: PathBuf) {
        let backend = self.voice.speech.backend();
        let launcher = self.shared.launcher();
        let data_dir = self.shared.data_dir().to_path_buf();
        let tx = self.aux_tx.clone();
        tokio::spawn(async move {
            let result = match backend {
                Some(backend) => {
                    transcribe_with(&backend, launcher.as_ref(), &data_dir, &host_wav).await
                }
                None => {
                    let _ = std::fs::remove_file(&host_wav);
                    Err("Speech is not ready. Set it up in Settings.".to_owned())
                }
            };
            let _ = tx.send(AuxEvent::VoiceTranscribed(result));
        });
    }
}

/// Transcribe one recording with the engine speech setup chose. The native
/// engine reads the host file directly; the guest engine stages a copy in PRoot.
/// The host recording is removed on every path. Every transcription waits for
/// the one before it, since chat voice and Hands-free share the engine.
pub(super) async fn transcribe_with(
    backend: &Backend,
    launcher: Option<&ShellLauncher>,
    data_dir: &Path,
    host_wav: &Path,
) -> Result<String, String> {
    let _turn = transcription_gate().lock().await;
    match backend {
        Backend::Native { binary, model } => {
            let result = engine::run_native(binary, model, host_wav, engine::NATIVE_TIMEOUT).await;
            let _ = std::fs::remove_file(host_wav);
            let text = result?;
            if text.is_empty() {
                Err("No speech recognized".to_owned())
            } else {
                Ok(text)
            }
        }
        Backend::Guest => match launcher {
            Some(launcher) => transcribe_recording(launcher, data_dir, host_wav).await,
            None => {
                let _ = std::fs::remove_file(host_wav);
                Err("Whisper needs the Ubuntu guest".to_owned())
            }
        },
    }
}

/// The one gate for transcriptions. Each recording has its own file name, so
/// the gate only keeps two runs of the engine from competing for the device.
fn transcription_gate() -> &'static tokio::sync::Mutex<()> {
    static GATE: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    GATE.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// Copy the recorded WAV into the guest rootfs `/tmp` under its own file name,
/// run `whisper-cli` there and return the trimmed transcript. Runs off the
/// actor thread. The staged copy is removed on every path.
pub(super) async fn transcribe_recording(
    launcher: &ShellLauncher,
    data_dir: &Path,
    host_wav: &Path,
) -> Result<String, String> {
    let Some(file_name) = host_wav
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
    else {
        return Err("Could not stage the recording for transcription".to_owned());
    };
    let staged = tokio::task::spawn_blocking({
        let launcher = launcher.clone();
        let data_dir = data_dir.to_path_buf();
        let host_wav = host_wav.to_path_buf();
        let file_name = file_name.clone();
        move || stage_guest_wav(&launcher, &data_dir, &host_wav, &file_name)
    })
    .await
    .unwrap_or(false);
    if !staged {
        remove_guest_wav(launcher, data_dir, &file_name);
        return Err("Could not stage the recording for transcription".to_owned());
    }
    let script = devtools::whisper_transcribe_script(
        devtools::WHISPER_MODEL_PATH,
        &devtools::guest_wav_path(&file_name),
    );
    // Keep stderr: `whisper-cli` explains a failed run there (missing model,
    // corrupt WAV, bad flag), and reporting "No speech recognized" for those
    // sent the user hunting for a microphone problem that did not exist.
    let run = guest_output_full(launcher, &script, TRANSCRIBE_TIMEOUT, None).await;
    // The staged copy is scratch: drop it whether the run worked or not.
    remove_guest_wav(launcher, data_dir, &file_name);
    let Some((stdout, stderr)) = run else {
        return Err("Whisper did not finish in time".to_owned());
    };
    let text = String::from_utf8_lossy(&stdout).trim().to_owned();
    if text.is_empty() {
        let detail = String::from_utf8_lossy(&stderr).trim().to_owned();
        return Err(if detail.is_empty() {
            "No speech recognized".to_owned()
        } else {
            format!("Whisper could not transcribe: {}", first_line(&detail))
        });
    }
    Ok(text)
}

/// First non-empty line of a diagnostic, capped for a toast.
fn first_line(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    line.chars().take(200).collect()
}

/// Guest `/tmp` on the host (the rootfs's own `tmp` directory).
fn guest_tmp_dir(launcher: &ShellLauncher, data_dir: &Path) -> PathBuf {
    match launcher {
        ShellLauncher::Proot { rootfs, .. } => rootfs.join("tmp"),
        ShellLauncher::Direct { .. } => data_dir.join("ubuntu").join("tmp"),
    }
}

/// Delete the staged guest copy of one recording, ignoring failures.
fn remove_guest_wav(launcher: &ShellLauncher, data_dir: &Path, file_name: &str) {
    let _ = std::fs::remove_file(guest_tmp_dir(launcher, data_dir).join(file_name));
}

/// Copy the host recording to `<rootfs>/tmp/<file_name>` (guest `/tmp`) and
/// remove the host original. False when either step fails.
fn stage_guest_wav(
    launcher: &ShellLauncher,
    data_dir: &Path,
    host_wav: &Path,
    file_name: &str,
) -> bool {
    let tmp_dir = guest_tmp_dir(launcher, data_dir);
    if std::fs::create_dir_all(&tmp_dir).is_err() {
        return false;
    }
    let copied = std::fs::copy(host_wav, tmp_dir.join(file_name)).is_ok();
    if copied {
        let _ = std::fs::remove_file(host_wav);
    }
    copied
}

#[cfg(test)]
mod tests {
    use mesa_proto::append_transcript;

    use super::voice_event;

    #[test]
    fn append_transcript_contract_holds_in_the_runtime() {
        assert_eq!(append_transcript("", "hello"), "hello");
        assert_eq!(append_transcript("hello ", "world"), "hello world");
        assert_eq!(append_transcript("hello", "world"), "hello world");
        assert_eq!(append_transcript("سڵاو", "چۆنیت"), "سڵاو چۆنیت");
    }

    #[test]
    fn shim_kinds_map_to_partial_final_and_error_frames() {
        assert_eq!(
            voice_event("partial", "hel"),
            Some((true, "hel".to_owned(), String::new()))
        );
        assert_eq!(
            voice_event("final", "hello"),
            Some((false, "hello".to_owned(), String::new()))
        );
        assert_eq!(
            voice_event("error", "Microphone permission denied"),
            Some((
                false,
                String::new(),
                "Microphone permission denied".to_owned()
            ))
        );
        assert_eq!(
            voice_event("error", "  "),
            Some((false, String::new(), "Voice recognition failed".to_owned()))
        );
        assert_eq!(voice_event("ready", "ignored"), None);
        // `recorded` is handled before this mapping (WAV-finished signal).
        assert_eq!(voice_event("recorded", "/data/user/0/x/voice.wav"), None);
    }

    #[test]
    fn relayed_text_is_bounded() {
        let long = "x".repeat(5000);
        let (_, text, _) = voice_event("final", &long).expect("final maps");
        assert_eq!(text.chars().count(), 4096);
    }
}
