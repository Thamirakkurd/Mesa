use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::task::JoinHandle;
use tokio::time::timeout;

use super::{diagnostics, packs, read};

pub(super) struct Engine {
    child: Child,
    pub input: ChildStdin,
    pub output: ChildStdout,
    diagnostics: JoinHandle<diagnostics::Diagnostics>,
}

impl Engine {
    pub async fn open(data: &Path, npu: bool, test: bool) -> Result<Self, String> {
        let worker = crate::local_llm::speech_binary().ok_or("Missing speech engine")?;
        let lib = worker.parent().ok_or("Missing native libraries")?;
        let dir = packs::directory(data, npu);
        let backend = if npu { "qnn" } else { "cpu" };
        let mut command = Command::new(&worker);
        command.env_clear().env("LD_LIBRARY_PATH", lib);
        if npu {
            // Different FastRPC builds use either name. The verified pack
            // must precede any vendor copies of the DSP skeleton.
            let dsp = format!(
                "{};/vendor/lib/rfsa/adsp;/vendor/dsp/cdsp;/system/lib/rfsa/adsp;/dsp",
                dir.display()
            );
            command
                .env(
                    "LD_LIBRARY_PATH",
                    format!("{}:{}", lib.display(), dir.display()),
                )
                .env("ADSP_LIBRARY_PATH", &dsp)
                .env("DSP_LIBRARY_PATH", &dsp);
        }
        command.arg(&dir).arg(backend);
        if test {
            command.arg("test");
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("Cannot start speech worker ({})", e.kind()))?;
        let mut engine = Self {
            input: child.stdin.take().ok_or("No speech input")?,
            output: child.stdout.take().ok_or("No speech output")?,
            diagnostics: tokio::spawn(diagnostics::drain(
                child.stderr.take().ok_or("No speech diagnostics")?,
            )),
            child,
        };
        let ready = timeout(Duration::from_secs(15), read(&mut engine.output)).await;
        let reason = match ready {
            Ok(Ok((b'R', name))) if name == backend => return Ok(engine),
            Ok(Ok(_)) => "Unexpected speech backend",
            Ok(Err(_)) => "Worker stopped during startup",
            Err(_) => "English recognizer startup timed out (15 s)",
        };
        Err(engine.failure(reason.into()).await)
    }

    pub async fn failure(mut self, mut reason: String) -> String {
        // sherpa can exit immediately after its final diagnostic. Wait for
        // the last pipe bytes, but never stall fallback on a hung driver.
        match timeout(Duration::from_millis(80), self.child.wait()).await {
            Ok(Ok(status)) if !status.success() => reason.push_str(&format!(" · {status}")),
            Err(_) => {
                let _ = self.child.start_kill();
            }
            _ => {}
        }
        match timeout(Duration::from_millis(200), &mut self.diagnostics).await {
            Ok(Ok(report)) => report.describe(reason),
            _ => {
                self.diagnostics.abort();
                reason
            }
        }
    }

    async fn measure(&mut self) -> Result<(u64, u64), String> {
        let frame = timeout(Duration::from_secs(20), read(&mut self.output))
            .await
            .map_err(|_| "Sample decode timed out (20 s)")?
            .map_err(|_| "Worker stopped during sample decode")?;
        timing(frame).ok_or_else(|| "Invalid speech benchmark result".into())
    }
}

fn timing((kind, value): (u8, String)) -> Option<(u64, u64)> {
    let (audio, elapsed) = value.split_once(' ')?;
    let audio = audio.parse().ok()?;
    let elapsed = elapsed.parse().ok()?;
    (kind == b'B' && (1000..=8000).contains(&audio) && elapsed > 0).then_some((audio, elapsed))
}

pub(super) async fn benchmark(data: &Path, npu: bool) -> Result<String, String> {
    let started = Instant::now();
    let mut engine = Engine::open(data, npu, true).await?;
    let setup = started.elapsed().as_millis();
    let result = async {
        let (audio, first) = engine.measure().await?;
        let (repeat, warm) = engine.measure().await?;
        if repeat != audio {
            return Err("Mismatched speech samples".into());
        }
        let status = timeout(Duration::from_secs(3), engine.child.wait())
            .await
            .map_err(|_| "Speech worker shutdown timed out")?
            .map_err(|_| "Speech worker shutdown failed")?;
        if !status.success() {
            return Err("Speech worker shutdown failed".into());
        }
        Ok(format!(
            "{setup} ms startup · {first} ms first · {warm} ms warm ({audio} ms audio)"
        ))
    }
    .await;
    match result {
        Ok(report) => Ok(report),
        Err(reason) => Err(engine.failure(reason).await),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ready_signal_or_a_transcript_can_never_pass_the_benchmark() {
        for kind in [b'R', b'P', b'F'] {
            assert_eq!(timing((kind, "3000 42".into())), None);
        }
        assert_eq!(timing((b'B', "3000 0".into())), None);
        assert_eq!(timing((b'B', "3000 42".into())), Some((3000, 42)));
    }
}
