//! Running the speech engine on one WAV file.
//!
//! The native engine runs on the host as the app's own executable, so it needs
//! neither PRoot nor the Ubuntu guest. The guest engine keeps its existing path
//! (the PRoot script in `session::voice_ops`). Either way the transcript is
//! returned as text and the audio file is removed by the caller.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;

use super::clip;

/// One recording is transcribed within this limit.
pub const NATIVE_TIMEOUT: Duration = Duration::from_secs(180);
/// The smoke test on the bundled clip must finish within this limit.
pub const SMOKE_TIMEOUT: Duration = Duration::from_secs(90);

/// The engine that transcribes for the current plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Backend {
    /// Run the native binary with the model file on the host.
    Native { binary: PathBuf, model: PathBuf },
    /// Run `whisper-cli` in the Ubuntu guest with the guest model path.
    Guest,
}

/// The argument list for one transcription. `-nt` drops timestamps, `-np` drops
/// progress output, and `-l auto` lets the multilingual model pick the language.
pub fn native_args(model: &Path, wav: &Path) -> Vec<String> {
    vec![
        "-m".to_owned(),
        model.to_string_lossy().into_owned(),
        "-f".to_owned(),
        wav.to_string_lossy().into_owned(),
        "-nt".to_owned(),
        "-np".to_owned(),
        "-l".to_owned(),
        "auto".to_owned(),
    ]
}

/// Run the native engine on `wav` and return the trimmed transcript, which may
/// be empty for a clip with no speech. The child is killed when the timeout
/// drops the future.
pub async fn run_native(
    binary: &Path,
    model: &Path,
    wav: &Path,
    limit: Duration,
) -> Result<String, String> {
    let mut command = Command::new(binary);
    command
        .args(native_args(model, wav))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = match tokio::time::timeout(limit, command.output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(_)) => return Err("The speech engine could not start.".to_owned()),
        Err(_) => return Err("The speech engine did not finish in time.".to_owned()),
    };
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "The speech engine failed: {}",
            clip(first_line(&stderr))
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// The smoke test for the native engine: load the model and process the bundled
/// clip. Success means the engine ran to the end. The clip has no speech, so the
/// transcript itself is not checked. Nothing here uses the microphone.
pub async fn smoke_native(binary: &Path, model: &Path, scratch_dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(scratch_dir)
        .map_err(|_| "Could not create the speech folder.".to_owned())?;
    let wav = scratch_dir.join(format!("smoke-{}.wav", unique_suffix()));
    std::fs::write(&wav, super::SMOKE_FIXTURE)
        .map_err(|_| "Could not write the speech test clip.".to_owned())?;
    let result = run_native(binary, model, &wav, SMOKE_TIMEOUT).await;
    let _ = std::fs::remove_file(&wav);
    result.map(|_| ())
}

/// The first non-empty line of a diagnostic.
pub fn first_line(text: &str) -> &str {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default()
}

/// A per-call suffix so two smoke tests never share a scratch file.
fn unique_suffix() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let seq = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("{}-{seq}", std::process::id())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use super::{first_line, native_args, run_native, smoke_native, NATIVE_TIMEOUT};

    /// Write an executable shell script standing in for the native engine.
    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[test]
    fn the_native_arguments_pin_the_model_the_clip_and_the_output_mode() {
        let args = native_args(Path::new("/m/ggml-base.bin"), Path::new("/t/a.wav"));
        assert_eq!(
            args,
            vec![
                "-m",
                "/m/ggml-base.bin",
                "-f",
                "/t/a.wav",
                "-nt",
                "-np",
                "-l",
                "auto"
            ]
        );
    }

    #[test]
    fn the_first_line_skips_blank_lines() {
        assert_eq!(
            first_line("\n  \nerror: bad model\nmore"),
            "error: bad model"
        );
        assert_eq!(first_line(""), "");
    }

    #[tokio::test]
    async fn a_successful_engine_run_returns_its_transcript_offline() {
        let dir = tempfile::tempdir().unwrap();
        let engine = script(dir.path(), "engine", "echo ' hello there '");
        let text = run_native(
            &engine,
            Path::new("/unused/model.bin"),
            Path::new("/unused/a.wav"),
            Duration::from_secs(10),
        )
        .await
        .unwrap();
        assert_eq!(text, "hello there");
    }

    #[tokio::test]
    async fn a_failing_engine_reports_its_first_error_line() {
        let dir = tempfile::tempdir().unwrap();
        let engine = script(dir.path(), "engine", "echo 'bad model file' >&2; exit 3");
        let err = run_native(
            &engine,
            Path::new("/m"),
            Path::new("/a.wav"),
            Duration::from_secs(10),
        )
        .await
        .unwrap_err();
        assert_eq!(err, "The speech engine failed: bad model file");
    }

    #[tokio::test]
    async fn a_hung_engine_is_killed_at_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let engine = script(dir.path(), "engine", "sleep 30");
        let err = run_native(
            &engine,
            Path::new("/m"),
            Path::new("/a.wav"),
            Duration::from_millis(200),
        )
        .await
        .unwrap_err();
        assert!(err.contains("did not finish in time"), "{err}");
    }

    #[tokio::test]
    async fn a_missing_engine_cannot_start() {
        let err = run_native(
            Path::new("/no/such/libwhisper-cli.so"),
            Path::new("/m"),
            Path::new("/a.wav"),
            Duration::from_secs(5),
        )
        .await
        .unwrap_err();
        assert_eq!(err, "The speech engine could not start.");
    }

    #[tokio::test]
    async fn the_smoke_test_passes_for_an_engine_that_runs_and_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let engine = script(dir.path(), "engine", "exit 0");
        let scratch = dir.path().join("speech");
        smoke_native(&engine, Path::new("/m"), &scratch)
            .await
            .unwrap();
        let leftover = std::fs::read_dir(&scratch).unwrap().count();
        assert_eq!(leftover, 0, "the test clip is removed after the smoke test");
    }

    #[tokio::test]
    async fn the_smoke_test_fails_for_a_broken_engine() {
        let dir = tempfile::tempdir().unwrap();
        let engine = script(dir.path(), "engine", "echo 'cannot load' >&2; exit 1");
        let err = smoke_native(&engine, Path::new("/m"), &dir.path().join("s"))
            .await
            .unwrap_err();
        assert!(err.contains("cannot load"), "{err}");
    }

    /// Opt-in and never run by CI: it needs a real `whisper-cli`, its model and a
    /// recording of a known phrase on the machine that runs it. Set
    /// `MESA_WHISPER_BIN`, `MESA_WHISPER_MODEL`, `MESA_SPEECH_FIXTURE` (a 16 kHz
    /// mono WAV) and `MESA_SPEECH_EXPECT` (words that must appear in the transcript),
    /// then run it with `cargo test -- --ignored known_phrase`.
    #[tokio::test]
    #[ignore = "needs whisper-cli, its model and a recording from the environment"]
    async fn known_phrase_is_transcribed_by_the_native_engine() {
        let (Ok(bin), Ok(model), Ok(wav), Ok(expect)) = (
            std::env::var("MESA_WHISPER_BIN"),
            std::env::var("MESA_WHISPER_MODEL"),
            std::env::var("MESA_SPEECH_FIXTURE"),
            std::env::var("MESA_SPEECH_EXPECT"),
        ) else {
            panic!("set the MESA_WHISPER_* and MESA_SPEECH_* variables");
        };
        let text = run_native(
            Path::new(&bin),
            Path::new(&model),
            Path::new(&wav),
            NATIVE_TIMEOUT,
        )
        .await
        .expect("the engine ran");
        assert!(
            text.to_lowercase().contains(&expect.to_lowercase()),
            "heard {text:?}, expected {expect:?}"
        );
    }
}
