//! Continuous local EN transcription for the Planner. One process per mic
//! session with fresh transducer state at each utterance boundary.
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{ChildStdin, ChildStdout, Command};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::{packs, voice, AssistantWorkerEvent as Event};

struct Frame {
    pcm: Vec<u8>,
    protected: bool,
}

pub struct Microphone {
    input: mpsc::Sender<Frame>,
    stop: CancellationToken,
}

impl Drop for Microphone {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

impl Microphone {
    pub fn feed(&self, pcm: Vec<u8>, protected: bool) -> bool {
        self.input.try_send(Frame { pcm, protected }).is_ok()
    }

    pub fn open(
        data: PathBuf,
        run_id: u64,
        output: mpsc::Sender<Event>,
        run: &CancellationToken,
    ) -> Self {
        // Bound startup audio and avoid an overflow while a slow DSP initializes.
        let (input, mut frames) = mpsc::channel(800);
        let stop = run.child_token();
        let cancel = stop.clone();
        tokio::spawn(async move {
            let tx = Reporter {
                run_id,
                output,
                cancel: cancel.clone(),
            };
            let task = async {
                if packs::installed(&data, true) {
                    let _ = session(&data, true, &mut frames, &tx).await;
                    if cancel.is_cancelled() {
                        return;
                    }
                    // Never execute an utterance split across two engines.
                    while frames.try_recv().is_ok() {}
                    tx.status("NPU unavailable. Switching to CPU. Please repeat.")
                        .await;
                }
                if let Err(reason) = session(&data, false, &mut frames, &tx).await {
                    tx.send(Event::VoiceFailed { run_id, reason }).await;
                }
            };
            tokio::select! {
                biased;
                () = cancel.cancelled() => {}
                () = task => {}
            }
        });
        Self { input, stop }
    }
}

struct Reporter {
    run_id: u64,
    output: mpsc::Sender<Event>,
    cancel: CancellationToken,
}

impl Reporter {
    async fn send(&self, event: Event) {
        let _ = self.output.send(event.scoped(&self.cancel)).await;
    }

    async fn status(&self, text: &str) {
        self.send(Event::SpeechStatus {
            run_id: self.run_id,
            text: text.into(),
        })
        .await;
    }
}

fn failure(_: std::io::Error) -> String {
    "The English recognizer stopped. Retry or reinstall it in Voice & safety.".into()
}

async fn read(reader: &mut ChildStdout) -> Result<(u8, String), String> {
    let size = reader.read_u32_le().await.map_err(failure)?;
    if !(1..=32769).contains(&size) {
        return Err("Invalid speech result".into());
    }
    let kind = reader.read_u8().await.map_err(failure)?;
    let mut data = vec![0; size as usize - 1];
    reader.read_exact(&mut data).await.map_err(failure)?;
    Ok((kind, String::from_utf8_lossy(&data).trim().to_owned()))
}

async fn session(
    data: &Path,
    npu: bool,
    frames: &mut mpsc::Receiver<Frame>,
    tx: &Reporter,
) -> Result<(), String> {
    let worker = crate::local_llm::speech_binary().ok_or("Missing speech engine")?;
    let lib = worker.parent().ok_or("Missing native libraries")?;
    let dir = packs::directory(data, npu);
    let mut command = Command::new(&worker);
    command.env_clear().env("LD_LIBRARY_PATH", lib);
    if npu {
        command
            .env(
                "LD_LIBRARY_PATH",
                format!("{}:{}", lib.display(), dir.display()),
            )
            .env(
                "ADSP_LIBRARY_PATH",
                format!(
                    "{};/vendor/lib/rfsa/adsp;/system/lib/rfsa/adsp;/dsp",
                    dir.display()
                ),
            );
    }
    let mut child = command
        .arg(&dir)
        .arg(if npu { "qnn" } else { "cpu" })
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(failure)?;
    let mut writer = child.stdin.take().ok_or("No speech input")?;
    let mut reader = child.stdout.take().ok_or("No speech output")?;
    let (kind, _) = tokio::time::timeout(Duration::from_secs(15), read(&mut reader))
        .await
        .map_err(|_| "English recognizer startup timed out")??;
    if kind != b'R' {
        return Err("English recognizer failed to start".into());
    }
    tx.status(if npu {
        "English · NPU"
    } else {
        "English · CPU"
    })
    .await;
    let mut voice = Endpoint::default();
    let mut deadlines: VecDeque<(tokio::time::Instant, bool)> = VecDeque::new();
    let mut partial = String::new();
    loop {
        // Preserve the partially-read frame when another audio chunk arrives.
        let result = read(&mut reader);
        tokio::pin!(result);
        let (kind, text) = loop {
            let deadline = deadlines
                .front()
                .map(|d| d.0)
                .unwrap_or_else(tokio::time::Instant::now);
            tokio::select! {
                biased;
                () = tokio::time::sleep_until(deadline), if !deadlines.is_empty() => {
                    return Err("Speech engine timed out".into());
                }
                message = &mut result => break message?,
                pcm = frames.recv() => {
                    let Some(frame) = pcm else { return Ok(()) };
                    let limit = Duration::from_secs(4);
                    let push = voice.push(&mut writer, frame, &partial);
                    if tokio::time::timeout(limit, push).await.map_err(|_| "Speech input stalled")?? {
                        let protected = std::mem::take(&mut voice.protected);
                        deadlines.push_back((tokio::time::Instant::now() + limit, protected));
                        partial.clear();
                    }
                }
            }
        };
        if kind == b'F' {
            // Check capture time too. Playback may have ended by the time
            // the engine finalizes an echo or a confirmation dialog closes.
            let (_, protected) = deadlines
                .pop_front()
                .ok_or("Unexpected final speech result")?;
            let text = if protected && !voice::is_spoken_stop(&text) {
                String::new()
            } else {
                text
            };
            partial.clear();
            tx.send(Event::SpeechText {
                run_id: tx.run_id,
                text,
                done: true,
            })
            .await;
        } else if kind == b'P' && deadlines.is_empty() && !voice.protected {
            partial.clone_from(&text);
            tx.send(Event::SpeechText {
                run_id: tx.run_id,
                text,
                done: false,
            })
            .await;
        }
    }
}

#[derive(Default)]
struct Endpoint {
    lead: VecDeque<Vec<u8>>,
    active: usize,
    silence: usize,
    protected: bool,
}

fn trailing_ms(partial: &str) -> usize {
    let trimmed = partial
        .trim_end_matches(['.', '!', '?', ','])
        .to_ascii_lowercase();
    if matches!(
        trimmed.as_str(),
        "stop" | "pause" | "wait" | "go back" | "scroll down" | "scroll up" | "faster" | "continue"
    ) {
        220
    } else if matches!(
        trimmed.split_whitespace().next_back(),
        Some("and" | "for" | "to" | "the" | "actually" | "open" | "search")
    ) {
        780
    } else {
        380
    }
}

async fn write_pcm(writer: &mut ChildStdin, pcm: &[u8]) -> Result<(), String> {
    writer
        .write_u32_le((pcm.len() / 2) as u32)
        .await
        .map_err(failure)?;
    writer.write_all(pcm).await.map_err(failure)
}

impl Endpoint {
    async fn push(
        &mut self,
        writer: &mut ChildStdin,
        frame: Frame,
        partial: &str,
    ) -> Result<bool, String> {
        let Frame { pcm, protected } = frame;
        if pcm.is_empty() || pcm.len() > 32000 || !pcm.len().is_multiple_of(2) {
            return Err("Invalid microphone frame".into());
        }
        let voiced = voice::is_voiced_pcm16(&pcm);
        if !voiced && self.active == 0 {
            // Pre-roll keeps an initial quiet consonant without burning battery on idle audio.
            self.lead.push_back(pcm);
            if self.lead.len() > 10 {
                self.lead.pop_front();
            }
            return Ok(false);
        }
        self.protected |= protected && voiced;
        while let Some(lead) = self.lead.pop_front() {
            write_pcm(writer, &lead).await?;
        }
        write_pcm(writer, &pcm).await?;
        self.active += pcm.len();
        self.silence = if voiced { 0 } else { self.silence + pcm.len() };
        // The cap fails closed. Never run a truncated command.
        if self.active > 60 * 32000 {
            return Err("Long recording. Try a shorter command.".into());
        }
        if self.silence >= trailing_ms(partial) * 32 {
            write_pcm(writer, &[]).await?;
            self.active = 0;
            self.silence = 0;
            return Ok(true);
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pause_inside_a_sentence_gets_more_time_than_an_explicit_control() {
        assert!(trailing_ms("Go back.") < trailing_ms("Go back to"));
        assert!(trailing_ms("Search for") > trailing_ms("Search for cats"));
        assert_eq!(trailing_ms("Stop!"), 220);
    }
}
