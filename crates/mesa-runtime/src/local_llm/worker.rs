//! One running engine process (`libmesa_compute.so`).
//!
//! It answers chat requests over its own input and output. Each message is a length
//! followed by that many bytes, an empty message ends an answer, and [`CANCEL`] in
//! place of a length stops the current answer.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use mesa_proto::LocalProcessor;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::mpsc;

use super::WORKER;

pub(super) const MAX_FRAME: usize = 16 * 1024 * 1024;
const CANCEL: u32 = u32::MAX;
/// A large model from slow storage can take this long.
const LOAD_TIMEOUT: Duration = Duration::from_secs(120);
/// How much of the engine's own messages is kept to explain a failure.
const LOG_TAIL: usize = 1536;

/// A file that drafts words ahead for the main model to check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    pub path: PathBuf,
    /// A booster drafts a whole block at once. An ordinary small model does not.
    pub booster: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnsureRequest {
    pub path: PathBuf,
    /// Only set by Assistant. Part of the worker cache key.
    pub projector: Option<PathBuf>,
    pub draft: Option<Draft>,
    /// App-private directory for compiled GPU programs and driver files.
    pub cache_dir: Option<PathBuf>,
    pub model_file: String,
    pub ctx: u32,
    pub threads: u32,
    pub threads_batch: u32,
    pub flash_attn: bool,
    pub cache_reuse: u32,
    /// Where to try it, best first.
    pub processors: Vec<LocalProcessor>,
}

pub(super) struct Worker {
    pub request: EnsureRequest,
    pub process: Child,
    /// Where it really runs: `NPU`, `GPU` or `CPU`.
    pub backend: String,
    pub draft: Option<PathBuf>,
    input: ChildStdin,
    output: mpsc::Receiver<Vec<u8>>,
}

fn arguments(request: &EnsureRequest, processor: LocalProcessor, draft: bool) -> Vec<String> {
    let cpu = processor == LocalProcessor::Cpu;
    let layers = if cpu { "0" } else { "99" };
    let mut args: Vec<String> = [
        "-np", "1", // One physical batch per step, so an interruption never waits for more.
        "-b", "512", "-ub", "512", "-cram", "512", "--jinja", "--fit", "off", "-ngl", layers,
    ]
    .map(String::from)
    .to_vec();
    let mut add = |name: &str, value: String| args.extend([name.to_owned(), value]);
    add("-m", request.path.to_string_lossy().into_owned());
    add("-c", request.ctx.to_string());
    add("-t", request.threads.to_string());
    add("-tb", request.threads_batch.to_string());
    if request.cache_reuse > 0 {
        add("--cache-reuse", request.cache_reuse.to_string());
    }
    // Named, so that a missing chip is an error. Otherwise the engine would quietly run
    // on the CPU with settings made for another chip.
    let device = match processor {
        LocalProcessor::Npu => Some("HTP0"),
        LocalProcessor::Gpu => Some("GPUOpenCL"),
        LocalProcessor::Auto | LocalProcessor::Cpu => None,
    };
    if let Some(device) = device {
        add("--device", device.to_owned());
        // The chip needs its own copy of the model, in memory that Android cannot take
        // back. Gemma's large word table stays in the file and is read where needed.
        add("--lazy-mode", "on".to_owned());
    }
    if let Some(projector) = &request.projector {
        add("--mmproj", projector.to_string_lossy().into_owned());
    }
    // The NPU and the boosters are made for flash attention.
    let draft = request.draft.as_ref().filter(|_| draft);
    let booster = draft.is_some_and(|draft| draft.booster);
    let flash = booster || processor == LocalProcessor::Npu || (request.flash_attn && !cpu);
    add("-fa", if flash { "on" } else { "off" }.to_owned());
    if request.flash_attn && !cpu {
        add("-ctk", "q8_0".to_owned());
        add("-ctv", "q8_0".to_owned());
    }
    if let Some(draft) = draft {
        add("--model-draft", draft.path.to_string_lossy().into_owned());
        add("-ngld", layers.to_owned());
        if let Some(device) = device {
            add("--device-draft", device.to_owned());
        }
        if draft.booster {
            // `draft-dflash` runs every booster of this family. The engine limits the
            // length to what the booster was trained for.
            add("--spec-type", "draft-dflash".to_owned());
            // Longer drafts are almost never right to the end, but cost time.
            add("--spec-draft-n-max", "8".to_owned());
        } else {
            add("--spec-type", "draft-simple".to_owned());
        }
    }
    if request.projector.is_none() {
        args.push("--no-mmproj".to_owned());
    } else if cpu {
        args.push("--no-mmproj-offload".to_owned());
    }
    if cpu {
        // Elsewhere the first run also proves that the driver works.
        args.push("--no-warmup".to_owned());
    }
    args
}

async fn command(
    binary: &Path,
    request: &EnsureRequest,
    processor: LocalProcessor,
    draft: bool,
) -> Command {
    let mut command = Command::new(binary);
    command
        .env_clear()
        .args(arguments(request, processor, draft))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(dir) = &request.cache_dir {
        let tmp = dir.join("tmp");
        let _ = tokio::fs::create_dir_all(&tmp).await;
        command
            .env("GGML_OPENCL_KERNEL_CACHE_DIR", dir)
            .env("TMPDIR", &tmp)
            .env("HOME", dir)
            .env("XDG_CACHE_HOME", dir);
    }
    match processor {
        LocalProcessor::Cpu => {
            command.env("MESA_CPU_ONLY", "1");
        }
        LocalProcessor::Npu => {
            command.env("MESA_NPU", "1").env("MESA_CPU_ONLY", "1");
            // The NPU loads its own program from the app's library folder.
            if let Some(dir) = binary.parent() {
                command
                    .env("GGML_HEXAGON_LIBHTP_DIR", dir)
                    .env("ADSP_LIBRARY_PATH", dir);
            }
        }
        LocalProcessor::Auto | LocalProcessor::Gpu => {}
    }
    command
}

impl Worker {
    /// Load the model in one particular way.
    pub async fn start(
        request: &EnsureRequest,
        processor: LocalProcessor,
        with_draft: bool,
    ) -> Result<Self, String> {
        let binary = WORKER.get().ok_or("Native engine unavailable")?;
        let command = command(binary, request, processor, with_draft).await;
        let mut process = crate::util::process::start(command)
            .await
            .map_err(|err| err.to_string())?;
        let input = process.stdin.take().ok_or("Missing model input")?;
        let mut output = process.stdout.take().ok_or("Missing model output")?;
        let errors = process.stderr.take().ok_or("Missing model diagnostics")?;
        let log = tokio::spawn(read_tail(errors));
        let backend = match tokio::time::timeout(LOAD_TIMEOUT, read_frame(&mut output)).await {
            Ok(Ok(frame)) if matches!(&frame[..], b"CPU" | b"GPU" | b"NPU") => {
                String::from_utf8_lossy(&frame).into_owned()
            }
            Err(_) => return Err("Model preparation exceeded two minutes".to_owned()),
            _ => {
                let _ = process.start_kill();
                let status = process.wait().await.map_err(|err| err.to_string())?;
                let tail = log.await.unwrap_or_default();
                let label = processor.label();
                log::warn!(
                    "the engine on the {label} ended ({status}):\n{}",
                    tail.trim()
                );
                return Err(reason(&tail));
            }
        };
        // Receiving from a channel can be cancelled at any moment. Reading a message
        // cannot: its length and its content must stay together.
        let (sender, frames) = mpsc::channel(4);
        tokio::spawn(async move {
            while let Ok(frame) = read_frame(&mut output).await {
                if sender.send(frame).await.is_err() {
                    break;
                }
            }
        });
        let draft = request.draft.as_ref().filter(|_| with_draft);
        Ok(Self {
            request: request.clone(),
            backend,
            draft: draft.map(|draft| draft.path.clone()),
            process,
            input,
            output: frames,
        })
    }

    pub fn is_alive(&mut self) -> bool {
        matches!(self.process.try_wait(), Ok(None))
    }

    pub async fn send(&mut self, payload: &[u8]) -> Result<(), String> {
        let gone = |err: std::io::Error| format!("Local engine stopped: {err}");
        self.input
            .write_u32_le(payload.len() as u32)
            .await
            .map_err(gone)?;
        self.input.write_all(payload).await.map_err(gone)
    }

    /// The next message, or `None` when the engine has gone.
    pub async fn receive(&mut self) -> Option<Vec<u8>> {
        self.output.recv().await
    }

    /// Stop the current answer and read what is left of it.
    pub async fn interrupt(&mut self) -> Option<()> {
        self.input.write_u32_le(CANCEL).await.ok()?;
        while !self.receive().await?.is_empty() {}
        Some(())
    }
}

async fn read_frame(reader: &mut (impl AsyncRead + Unpin)) -> Result<Vec<u8>, String> {
    let len = reader.read_u32_le().await.map_err(|err| err.to_string())? as usize;
    if len > MAX_FRAME {
        return Err("Invalid local response length".to_owned());
    }
    let mut data = vec![0; len];
    reader
        .read_exact(&mut data)
        .await
        .map_err(|err| err.to_string())?;
    Ok(data)
}

/// The line in the engine's messages that says best why it ended.
fn reason(messages: &str) -> String {
    const SIGNS: [&str; 5] = ["cannot", "failed", "error", "invalid", "unable"];
    let is_sign = |line: &&str| SIGNS.iter().any(|sign| line.to_lowercase().contains(sign));
    let mut lines = messages
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty());
    // Mesa's own messages know the cause. After that, what went wrong first.
    let own = lines.clone().find_map(|line| line.strip_prefix("mesa: "));
    let line = own
        .or_else(|| lines.clone().find(is_sign))
        .or_else(|| lines.next_back())
        .unwrap_or("The engine ended without a reason");
    line.chars().take(200).collect()
}

/// Read everything, and keep the end of it.
async fn read_tail(mut reader: impl AsyncRead + Unpin) -> String {
    let mut tail = Vec::new();
    let mut piece = [0; 4096];
    while let Ok(len @ 1..) = reader.read(&mut piece).await {
        tail.extend_from_slice(&piece[..len]);
        if tail.len() > 2 * LOG_TAIL {
            tail.drain(..tail.len() - LOG_TAIL);
        }
    }
    String::from_utf8_lossy(&tail[tail.len().saturating_sub(LOG_TAIL)..]).into_owned()
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub fn request() -> EnsureRequest {
        EnsureRequest {
            path: "/data/model.gguf".into(),
            projector: None,
            draft: None,
            cache_dir: None,
            model_file: "model.gguf".to_owned(),
            ctx: 4096,
            threads: 2,
            threads_batch: 4,
            flash_attn: true,
            cache_reuse: 128,
            processors: vec![LocalProcessor::Gpu, LocalProcessor::Cpu],
        }
    }

    fn has(args: &[String], name: &str, value: &str) -> bool {
        args.windows(2).any(|pair| pair == [name, value])
    }

    #[tokio::test]
    async fn messages_stay_separate_and_bad_lengths_are_rejected() {
        let mut valid = &b"\x03\0\0\0CPU\0\0\0\0"[..];
        assert_eq!(read_frame(&mut valid).await.unwrap(), b"CPU");
        assert!(read_frame(&mut valid).await.unwrap().is_empty());
        assert!(read_frame(&mut &b"\xff\xff\xff\xff"[..]).await.is_err());
        assert!(read_frame(&mut &b"\x04\0\0\0hi"[..]).await.is_err());
    }

    #[tokio::test]
    async fn only_the_end_of_a_long_log_is_kept() {
        let log = format!("{}the reason", "é".repeat(9000));
        let tail = read_tail(log.as_bytes()).await;
        assert!(tail.ends_with("the reason"));
        assert!(tail.len() <= LOG_TAIL + 4);
        assert_eq!(read_tail(&b"short"[..]).await, "short");
    }

    #[test]
    fn the_cause_is_shown_and_not_the_last_line() {
        let usage = "error while handling argument \"--device\": invalid device: HTP0\n\n\
            usage:\n--device <dev1>\n\nto show complete usage, run with -h\n";
        assert!(reason(usage).ends_with("invalid device: HTP0"));
        let cause = "mesa: libcdsprpc.so cannot be opened: not found";
        assert_eq!(
            reason(&format!("I starting\n{cause}\n{usage}")),
            "libcdsprpc.so cannot be opened: not found"
        );
        assert_eq!(reason("one\ntwo\n\n"), "two");
        assert_eq!(reason(""), "The engine ended without a reason");
    }

    #[test]
    fn each_processor_gets_its_own_arguments() {
        let request = request();
        let cpu = arguments(&request, LocalProcessor::Cpu, true);
        assert!(has(&cpu, "-ngl", "0") && has(&cpu, "-fa", "off"));
        assert!(cpu.iter().any(|arg| arg == "--no-warmup"));
        assert!(!cpu.iter().any(|arg| arg == "q8_0" || arg == "--device"));

        let gpu = arguments(&request, LocalProcessor::Gpu, true);
        assert!(has(&gpu, "-ngl", "99") && has(&gpu, "-ctk", "q8_0"));
        assert!(has(&gpu, "--device", "GPUOpenCL") && has(&gpu, "--lazy-mode", "on"));
        assert!(!gpu.iter().any(|arg| arg == "--no-warmup"));

        let npu = arguments(&request, LocalProcessor::Npu, true);
        assert!(has(&npu, "--device", "HTP0") && has(&npu, "-fa", "on"));
        for args in [cpu, gpu, npu] {
            assert!(has(&args, "-m", "/data/model.gguf") && has(&args, "-cram", "512"));
            assert!(args.iter().any(|arg| arg == "--no-mmproj"));
        }
    }

    #[test]
    fn boosters_and_ordinary_drafts_are_told_apart() {
        let mut request = request();
        request.draft = Some(Draft {
            path: "/data/draft.gguf".into(),
            booster: false,
        });
        let plain = arguments(&request, LocalProcessor::Cpu, true);
        assert!(has(&plain, "--model-draft", "/data/draft.gguf"));
        assert!(has(&plain, "--spec-type", "draft-simple") && has(&plain, "-ngld", "0"));

        request.draft = Some(Draft {
            path: "/data/booster.gguf".into(),
            booster: true,
        });
        let boosted = arguments(&request, LocalProcessor::Cpu, true);
        assert!(has(&boosted, "--spec-type", "draft-dflash") && has(&boosted, "-fa", "on"));
        let without = arguments(&request, LocalProcessor::Cpu, false);
        assert!(!without.iter().any(|arg| arg == "--model-draft"));
    }

    #[test]
    fn a_projector_stays_on_the_cpu_when_the_model_does() {
        let mut request = request();
        request.projector = Some("/data/mmproj.gguf".into());
        let cpu = arguments(&request, LocalProcessor::Cpu, true);
        assert!(has(&cpu, "--mmproj", "/data/mmproj.gguf"));
        assert!(cpu.iter().any(|arg| arg == "--no-mmproj-offload"));
        assert!(!cpu.iter().any(|arg| arg == "--no-mmproj"));
        let gpu = arguments(&request, LocalProcessor::Gpu, true);
        assert!(!gpu.iter().any(|arg| arg == "--no-mmproj-offload"));
    }
}
