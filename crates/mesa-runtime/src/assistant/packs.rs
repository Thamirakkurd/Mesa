//! Optional English recognition files. Never send audio to a download host.
use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc::Sender;

use super::AssistantWorkerEvent;
use crate::resources::storage::check_room;

const ROOT: &str = "https://github.com/k2-fsa/sherpa-onnx/releases/download";
const CPU: &str =
    "asr-models/sherpa-onnx-nemotron-speech-streaming-en-0.6b-1120ms-int8-2026-04-25.tar.bz2";
/// The same model, but it hands over words every 560 ms and not every 1120 ms. On 200 spoken
/// sentences it got 2.35 % of the words wrong, against 2.56 %.
const QNN: &str = "asr-models-qnn-2/sherpa-onnx-qnn-nemotron-speech-streaming-en-0.6b-560s-android-aarch64.tar.bz2";
const LIBS: &str = "asr-models-qnn/qnn-libs-2.40.0.251030.tar.bz2";
const CPU_HASH: &str = "840c48deed02d4a5975716e7b12dc0a8b1ba620776c6366f7e5677d8907edd73";
const QNN_HASH: &str = "2741bde1618acaaae6de58896ab6aace94cd57d741e8558982de87d2640d054f";
const LIBS_HASH: &str = "1078c0833b1e948518ff433e081eda511475c7fd9a82c7798a862f59b95a7ce5";
/// Tells voices apart (CAM++ from 3D-Speaker, Apache 2.0). Of ten such models, it was right
/// most often about short commands with other people talking behind them.
const SPEAKER: &str =
    "speaker-recongition-models/3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced.onnx";
const SPEAKER_HASH: &str = "53cab20ba8f2eb2f6e2d89ecc18e88ef3222169b61b4419cbc13666744a4574b";

const NPU_NEW: &str = "nemotron-560-htp";
const NPU_OLD: &str = "nemotron-1120-htp-v2";

fn pack(data: &Path, name: &str) -> PathBuf {
    data.join("assistant-speech").join(name)
}

fn is_ready(directory: &Path) -> bool {
    directory.join("ready").is_file()
}

/// The files that are in use, or where they will be.
pub fn directory(data: &Path, npu: bool) -> PathBuf {
    if !npu {
        return pack(data, "nemotron-1120-cpu-v2");
    }
    let new = pack(data, NPU_NEW);
    // Should the newer one not work on this phone, the older one goes on.
    let use_old = !is_ready(&new) || failures(&new) >= NPU_FAILURES;
    match use_old && older_npu(data) {
        true => pack(data, NPU_OLD),
        false => new,
    }
}

pub fn installed(data: &Path, npu: bool) -> bool {
    is_ready(&directory(data, npu))
}

/// Whether the NPU uses the model that hands over words sooner.
pub fn newest_npu(data: &Path) -> bool {
    installed(data, true) && directory(data, true) == pack(data, NPU_NEW)
}

/// Whether the model before that is still there. The user may go back to it.
pub fn older_npu(data: &Path) -> bool {
    is_ready(&pack(data, NPU_OLD))
}

pub async fn remove_older_npu(data: &Path) {
    if newest_npu(data) {
        let _ = tokio::fs::remove_dir_all(pack(data, NPU_OLD)).await;
    }
}

/// Where the speech engine looks for what it needs to tell voices apart.
pub fn speaker_directory(data: &Path) -> PathBuf {
    data.join("assistant-speech").join("voice")
}

/// Where the model before that is. It described voices in its own way, so what it has
/// learned about the owner's is of no use to this one.
fn older_speaker(data: &Path) -> PathBuf {
    data.join("assistant-speech").join("speaker")
}

/// Whether Mesa knew its owner's voice before it had this model.
pub fn knew_the_owner(data: &Path) -> bool {
    older_speaker(data).join("owner").is_file()
}

pub fn speaker_installed(data: &Path) -> bool {
    speaker_directory(data).join("model.onnx").is_file()
}

pub async fn install_speaker(
    data: PathBuf,
    tx: Sender<AssistantWorkerEvent>,
) -> Result<(), String> {
    let dir = speaker_directory(&data);
    tokio::fs::create_dir_all(&dir).await.map_err(io_error)?;
    let part = fetch(&dir, SPEAKER, SPEAKER_HASH, "Voice recognition", &tx).await?;
    // Only a complete, checked file ever gets this name.
    tokio::fs::rename(part, dir.join("model.onnx"))
        .await
        .map_err(io_error)?;
    let _ = tokio::fs::remove_dir_all(older_speaker(&data)).await;
    Ok(())
}

/// How often in a row the NPU may fail before voice stays on the CPU.
const NPU_FAILURES: u32 = 2;

/// Written next to the NPU files: how often it has failed since it last worked, or that
/// the CPU won the test. Without it, the NPU was not tried yet.
fn failures(directory: &Path) -> u32 {
    std::fs::read_to_string(directory.join("failures"))
        .map_or(0, |text| text.trim().parse().unwrap_or(NPU_FAILURES))
}

/// Whether voice should run on the NPU. Whoever downloads its files wants that.
pub fn npu_wanted(data: &Path) -> bool {
    installed(data, true) && failures(&directory(data, true)) < NPU_FAILURES
}

/// Remember that the NPU worked, or that the CPU does better.
pub fn npu_result(data: &Path, works: bool) {
    note_failures(data, if works { 0 } else { NPU_FAILURES });
}

/// Remember that the NPU failed once.
pub fn npu_failed(data: &Path) {
    note_failures(data, failures(&directory(data, true)).saturating_add(1));
}

fn note_failures(data: &Path, count: u32) {
    if !installed(data, true) {
        return;
    }
    let record = directory(data, true).join("failures");
    if let Err(err) = std::fs::write(record, count.to_string()) {
        log::warn!("speech: the NPU result was not saved: {err}");
    }
}

fn progress(tx: &Sender<AssistantWorkerEvent>, note: String) {
    let _ = tx.try_send(AssistantWorkerEvent::Pack { busy: true, note });
}

/// Download one file next to `dir` and check it. A partial transfer is resumed, unless the
/// host ignores Range: then it restarts from byte zero.
async fn fetch(
    dir: &Path,
    source: &str,
    hash: &str,
    label: &str,
    tx: &Sender<AssistantWorkerEvent>,
) -> Result<PathBuf, String> {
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
    // An archive and what comes out of it are there at the same time.
    let unpacked = if source.ends_with(".tar.bz2") {
        total * 3 / 2
    } else {
        0
    };
    check_room(dir.parent().unwrap_or(dir), total - offset + unpacked)?;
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
    Ok(part)
}

/// Never unpack an unverified file.
async fn download(
    dir: &Path,
    source: &str,
    hash: &str,
    label: &str,
    tx: &Sender<AssistantWorkerEvent>,
) -> Result<(), String> {
    let part = fetch(dir, source, hash, label, tx).await?;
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

/// Take Qualcomm's own libraries from the older pack instead of loading them again.
/// `false` when they are not all there.
fn copy_runtime(from: &Path, to: &Path) -> std::io::Result<bool> {
    if !is_ready(from) {
        return Ok(false);
    }
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_string_lossy().starts_with("libQnn") {
            std::fs::copy(entry.path(), to.join(&name))?;
        }
    }
    let there = |name: &str| to.join(name).is_file();
    Ok(there("libQnnHtp.so") && there("libQnnSystem.so"))
}

pub async fn change(
    data: PathBuf,
    npu: bool,
    remove: bool,
    tx: Sender<AssistantWorkerEvent>,
) -> Result<String, String> {
    let final_dir = match npu && !remove {
        true => pack(&data, NPU_NEW),
        false => directory(&data, npu),
    };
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
    if is_ready(&final_dir) {
        // Asked for again, it gets another chance.
        let _ = tokio::fs::remove_file(final_dir.join("failures")).await;
        return Ok("Already installed".into());
    }
    if npu && !installed(&data, false) {
        return Err("Install English speech first for CPU fallback.".into());
    }
    tokio::fs::create_dir_all(&stage).await.map_err(io_error)?;
    if npu {
        download(&stage, QNN, QNN_HASH, "Qualcomm model", &tx).await?;
        let runtime = pack(&data, NPU_OLD);
        let copied = stage.clone();
        let copy = move || copy_runtime(&runtime, &copied);
        if !matches!(tokio::task::spawn_blocking(copy).await, Ok(Ok(true))) {
            download(&stage, LIBS, LIBS_HASH, "Qualcomm runtime", &tx).await?;
        }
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
    // The engine reads from it how much silence completes the last word.
    let step = if npu { "560ms" } else { "1120ms" };
    tokio::fs::write(stage.join("ready"), step)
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

    #[test]
    fn the_older_model_stays_until_it_is_removed() {
        let dir = tempfile::tempdir().expect("a folder");
        let data = dir.path();
        let old = pack(data, NPU_OLD);
        std::fs::create_dir_all(&old).expect("a folder");
        for file in ["ready", "libQnnHtp.so", "libQnnSystem.so", "libencoder.so"] {
            std::fs::write(old.join(file), b"x").expect("a file");
        }
        assert!(installed(data, true) && older_npu(data) && !newest_npu(data));
        assert_eq!(directory(data, true), old);
        npu_result(data, false);

        let new = pack(data, NPU_NEW);
        std::fs::create_dir_all(&new).expect("a folder");
        assert!(copy_runtime(&old, &new).expect("copied"));
        assert!(!new.join("libencoder.so").exists(), "that is the model");
        std::fs::write(new.join("ready"), b"560ms").expect("a file");
        assert_eq!(directory(data, true), new);
        assert!(npu_wanted(data), "the new one gets its own chance");
        assert!(older_npu(data));
        npu_failed(data);
        npu_failed(data);
        assert_eq!(directory(data, true), old, "the new one does not work here");

        std::fs::remove_dir_all(&new).expect("removed");
        assert_eq!(directory(data, true), old, "back to the older one");
    }
}
