//! Continuous local EN transcription for the Planner. One process per mic
//! session with fresh transducer state at each utterance boundary.
use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{ChildStdin, ChildStdout};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

mod diagnostics;
mod engine;

use super::{packs, voice, AssistantWorkerEvent as Event};
use engine::Engine;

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
        try_npu: bool,
    ) -> Self {
        // Bounded 20 ms frames cover both startup deadlines plus handoff.
        let (input, mut frames) = mpsc::channel(1600);
        let stop = run.child_token();
        let cancel = stop.clone();
        tokio::spawn(async move {
            let tx = Reporter {
                run_id,
                output,
                cancel: cancel.clone(),
            };
            let task = async {
                if try_npu && packs::installed(&data, true) {
                    let (reason, started) = match Engine::open(&data, true, false).await {
                        Ok(mut engine) => {
                            tx.status("English · NPU").await;
                            let Err(reason) = live(&mut engine, &mut frames, &tx).await else {
                                return;
                            };
                            (engine.failure(reason).await, true)
                        }
                        Err(reason) => (reason, false),
                    };
                    // Before ready, the engine has consumed no frames. Keep the
                    // complete first command. Never replay a split utterance.
                    if started {
                        while frames.try_recv().is_ok() {}
                    }
                    tx.send(Event::NpuFailed {
                        run_id,
                        reason,
                        started,
                    })
                    .await;
                }
                let cpu = async {
                    let mut engine = Engine::open(&data, false, false).await?;
                    tx.status("English · CPU").await;
                    match live(&mut engine, &mut frames, &tx).await {
                        Ok(()) => Ok(()),
                        Err(reason) => Err(engine.failure(reason).await),
                    }
                };
                if let Err(reason) = cpu.await {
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

/// A diagnostic has no microphone, planner or command sender. The actor
/// serializes it with pack changes and waits for cancellation before reuse.
pub struct SpeechTest(CancellationToken);

impl Drop for SpeechTest {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl SpeechTest {
    pub fn cancel(&self) {
        self.0.cancel();
    }

    pub fn cancelled(&self) -> bool {
        self.0.is_cancelled()
    }

    pub fn start(data: PathBuf, output: mpsc::Sender<Event>) -> Self {
        let cancel = CancellationToken::new();
        let signal = cancel.clone();
        tokio::spawn(async move {
            let work = async {
                let npu = engine::benchmark(&data, true).await;
                let cpu = engine::benchmark(&data, false).await;
                (npu, cpu)
            };
            let results = tokio::select! {
                biased;
                () = signal.cancelled() => None,
                results = work => Some(results),
            };
            let _ = output.send(Event::SpeechTest { results }).await;
        });
        Self(cancel)
    }
}

pub type TestResults = (Result<String, String>, Result<String, String>);

pub fn test_report((npu, cpu): TestResults) -> (bool, String) {
    let passed = npu.is_ok();
    let outcome = |result| match result {
        Ok(times) => format!("passed · {times}"),
        Err(reason) => format!("failed · {reason}"),
    };
    let report = format!("NPU {}\nCPU {}", outcome(npu), outcome(cpu));
    (passed, report)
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

async fn live(
    engine: &mut Engine,
    frames: &mut mpsc::Receiver<Frame>,
    tx: &Reporter,
) -> Result<(), String> {
    let mut voice = Endpoint::default();
    let mut deadlines: VecDeque<(tokio::time::Instant, bool)> = VecDeque::new();
    let mut partial = String::new();
    loop {
        // Preserve the partially-read frame when another audio chunk arrives.
        let result = read(&mut engine.output);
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
                    let push = voice.push(&mut engine.input, frame, &partial);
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
    fn cpu_success_does_not_mask_npu_failure() {
        let fail = Err("QNN deviceCreate · code 14001".into());
        let ok = Ok("120 ms warm".into());
        let (passed, report) = test_report((fail.clone(), ok.clone()));
        assert!(!passed);
        assert!(report.contains("14001"));
        assert!(report.contains("CPU passed"));
        assert!(test_report((ok, fail)).0);
    }

    #[test]
    fn a_pause_inside_a_sentence_gets_more_time_than_an_explicit_control() {
        assert!(trailing_ms("Go back.") < trailing_ms("Go back to"));
        assert!(trailing_ms("Search for") > trailing_ms("Search for cats"));
        assert_eq!(trailing_ms("Stop!"), 220);
    }
}
