//! Optional English recognition files. Never send audio to a download host.
use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc::Sender;

use super::AssistantWorkerEvent;

const ROOT: &str = "https://github.com/k2-fsa/sherpa-onnx/releases/download";
const CPU: &str =
    "asr-models/sherpa-onnx-nemotron-speech-streaming-en-0.6b-1120ms-int8-2026-04-25.tar.bz2";
const QNN: &str = "asr-models-qnn-2/sherpa-onnx-qnn-nemotron-speech-streaming-en-0.6b-1120s-android-aarch64.tar.bz2";
const LIBS: &str = "asr-models-qnn/qnn-libs-2.40.0.251030.tar.bz2";
const CPU_HASH: &str = "840c48deed02d4a5975716e7b12dc0a8b1ba620776c6366f7e5677d8907edd73";
const QNN_HASH: &str = "2f8c9cd051a97547b17f9b151d1e986365b60a31f8ca62ad40e2c5d579f2ab3a";
const LIBS_HASH: &str = "1078c0833b1e948518ff433e081eda511475c7fd9a82c7798a862f59b95a7ce5";

pub fn directory(data: &Path, npu: bool) -> PathBuf {
    data.join("assistant-speech").join(if npu {
        "nemotron-1120-htp-v2"
    } else {
        "nemotron-1120-cpu-v2"
    })
}

pub fn installed(data: &Path, npu: bool) -> bool {
    directory(data, npu).join("ready").is_file()
}

/// How often in a row the NPU may fail before voice stays on the CPU.
const NPU_FAILURES: u32 = 2;

/// Written next to the NPU files: how often it has failed since it last worked, or that
/// the CPU won the test. Without it, the NPU was not tried yet.
fn npu_record(data: &Path) -> PathBuf {
    directory(data, true).join("failures")
}

/// Whether voice should run on the NPU. Whoever downloads its files wants that.
pub fn npu_wanted(data: &Path) -> bool {
    let failures = std::fs::read_to_string(npu_record(data)).ok();
    let failures = failures.map_or(0, |text| text.trim().parse().unwrap_or(NPU_FAILURES));
    installed(data, true) && failures < NPU_FAILURES
}

/// Remember that the NPU worked, or that the CPU does better.
pub fn npu_result(data: &Path, works: bool) {
    note_failures(data, if works { 0 } else { NPU_FAILURES });
}

/// Remember that the NPU failed once.
pub fn npu_failed(data: &Path) {
    let failures = std::fs::read_to_string(npu_record(data)).unwrap_or_default();
    note_failures(data, failures.trim().parse::<u32>().unwrap_or(0) + 1);
}

fn note_failures(data: &Path, count: u32) {
    if !installed(data, true) {
        return;
    }
    if let Err(err) = std::fs::write(npu_record(data), count.to_string()) {
        log::warn!("speech: the NPU result was not saved: {err}");
    }
}

fn progress(tx: &Sender<AssistantWorkerEvent>, note: String) {
    let _ = tx.try_send(AssistantWorkerEvent::Pack { busy: true, note });
}

/// Hash the existing prefix again before resuming a partial transfer. A host
/// ignoring Range restarts from byte zero. Never unpack an unverified file.
async fn download(
    dir: &Path,
    source: &str,
    hash: &str,
    label: &str,
    tx: &Sender<AssistantWorkerEvent>,
) -> Result<(), String> {
    let part = dir.with_file_name(format!("{hash}.part"));
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(20))
        .read_timeout(Duration::from_secs(60))
        .https_only(true)
        .build()
        .map_err(io_error)?;
    let mut offset = tokio::fs::metadata(&part).await.map_or(0, |m| m.len());
    let mut request = client.get(format!("{ROOT}/{source}"));
    if offset > 0 {
        request = request.header("Range", format!("bytes={offset}-"));
    }
    let mut response = request.send().await.map_err(io_error)?;
    if response.status() == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
        tokio::fs::remove_file(&part).await.map_err(io_error)?;
        return Err("Download could not resume. Please retry.".into());
    }
    if response.status() != reqwest::StatusCode::PARTIAL_CONTENT {
        offset = 0;
    }
    response = response.error_for_status().map_err(io_error)?;
    let total = offset + response.content_length().unwrap_or_default();
    let mut file = tokio::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(offset == 0)
        .append(offset > 0)
        .open(&part)
        .await
        .map_err(io_error)?;
    let mut shown = 0;
    while let Some(bytes) = response.chunk().await.map_err(io_error)? {
        offset += bytes.len() as u64;
        if offset > 520_000_000 {
            drop(file);
            let _ = tokio::fs::remove_file(&part).await;
            return Err("Unexpected speech file size".into());
        }
        file.write_all(&bytes).await.map_err(io_error)?;
        if offset - shown > 4_000_000 {
            shown = offset;
            let mb = offset / 1_000_000;
            let size = total / 1_000_000;
            progress(tx, format!("{label} · {mb} of {size} MB"));
        }
    }
    file.flush().await.map_err(io_error)?;
    drop(file);
    progress(tx, format!("Checking {label}…"));
    let mut file = tokio::fs::File::open(&part).await.map_err(io_error)?;
    let mut digest = Sha256::new();
    let mut buffer = vec![0; 256 * 1024];
    loop {
        let n = file.read(&mut buffer).await.map_err(io_error)?;
        if n == 0 {
            break;
        }
        digest.update(&buffer[..n]);
    }
    if format!("{:x}", digest.finalize()) != hash {
        let _ = tokio::fs::remove_file(&part).await;
        return Err("Speech file failed verification. Please retry.".into());
    }
    progress(tx, format!("Installing {label}…"));
    let dest = dir.to_owned();
    let result = tokio::task::spawn_blocking(move || {
        let result = extract(&part, &dest);
        let _ = std::fs::remove_file(&part);
        result
    })
    .await
    .map_err(io_error)?;
    result.map_err(io_error)
}

fn io_error(e: impl std::fmt::Display) -> String {
    format!("Speech install failed. {e}")
}

fn extract(path: &Path, dest: &Path) -> std::io::Result<()> {
    let decoder = bzip2::read::BzDecoder::new(File::open(path)?);
    let mut archive = tar::Archive::new(decoder);
    for entry in archive.entries()? {
        let mut item = entry?;
        if !item.header().entry_type().is_file() {
            continue;
        }
        let path = item.path()?;
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !(name == "tokens.txt"
            || name.ends_with(".int8.onnx")
            || (name.starts_with("lib") && name.ends_with(".so")))
        {
            continue;
        }
        // Only flat, regular files, owner readable and read-only before writing.
        let target = dest.join(name);
        let mut file = File::create_new(&target)?;
        let mut permissions = file.metadata()?.permissions();
        permissions.set_readonly(true);
        file.set_permissions(permissions)?;
        std::io::copy(&mut item, &mut file)?;
    }
    Ok(())
}

pub async fn change(
    data: PathBuf,
    npu: bool,
    remove: bool,
    tx: Sender<AssistantWorkerEvent>,
) -> Result<String, String> {
    let final_dir = directory(&data, npu);
    let stage = final_dir.with_extension("installing");
    let _ = tokio::fs::remove_dir_all(&stage).await;
    if remove {
        if !npu && installed(&data, true) {
            return Err("Remove the NPU pack before the CPU fallback.".into());
        }
        if final_dir.exists() {
            tokio::fs::remove_dir_all(&final_dir)
                .await
                .map_err(io_error)?;
        }
        for hash in if npu {
            &[QNN_HASH, LIBS_HASH][..]
        } else {
            &[CPU_HASH][..]
        } {
            let path = stage.with_file_name(format!("{hash}.part"));
            let _ = tokio::fs::remove_file(path).await;
        }
        return Ok("Removed".into());
    }
    if installed(&data, npu) {
        return Ok("Already installed".into());
    }
    if npu && !installed(&data, false) {
        return Err("Install English speech first for CPU fallback.".into());
    }
    tokio::fs::create_dir_all(&stage).await.map_err(io_error)?;
    if npu {
        download(&stage, QNN, QNN_HASH, "Qualcomm model", &tx).await?;
        download(&stage, LIBS, LIBS_HASH, "Qualcomm runtime", &tx).await?;
    } else {
        download(&stage, CPU, CPU_HASH, "English speech", &tx).await?;
    }
    let files: &[&str] = if npu {
        &[
            "libencoder.so",
            "libdecoder.so",
            "libjoiner.so",
            "libQnnHtp.so",
            "libQnnSystem.so",
        ]
    } else {
        &["encoder.int8.onnx", "decoder.int8.onnx", "joiner.int8.onnx"]
    };
    if !stage.join("tokens.txt").is_file() || files.iter().any(|f| !stage.join(f).is_file()) {
        return Err("Incomplete speech download. Please retry.".into());
    }
    tokio::fs::write(stage.join("ready"), b"1120ms")
        .await
        .map_err(io_error)?;
    tokio::fs::rename(stage, final_dir)
        .await
        .map_err(io_error)?;
    Ok("English speech ready. Turn on the Assistant microphone.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_npu_is_used_again_after_a_restart_until_it_fails_twice() {
        let dir = tempfile::tempdir().expect("a folder");
        let data = dir.path();
        assert!(!npu_wanted(data), "nothing is installed");
        npu_result(data, true);
        assert!(!npu_wanted(data));
        std::fs::create_dir_all(directory(data, true)).expect("a folder");
        std::fs::write(directory(data, true).join("ready"), b"1120ms").expect("a file");
        assert!(npu_wanted(data), "downloaded, and not tried yet");
        npu_failed(data);
        assert!(npu_wanted(data), "once can be bad luck");
        npu_failed(data);
        assert!(!npu_wanted(data));
        npu_result(data, true);
        assert!(npu_wanted(data));
        npu_result(data, false);
        assert!(!npu_wanted(data), "the CPU was faster");
    }
}
