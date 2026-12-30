//! On-device multilingual speech recognition powered by Telegram's TinyASR.
//!
//! Models are `.tzf` INT4 Zipformer packs (downloaded as `.tzf.gz` or `.tzf`
//! from Hugging Face or any HTTPS URL) paired with a shared `silero_vad.onnx`
//! voice-activity detector under `<data_dir>/tinyasr/`.

use std::collections::VecDeque;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::assistant::speech::{FeedOutcome, Guard};
use crate::assistant::{voice, AssistantWorkerEvent};
use crate::procmon::online_cpus;
use crate::resources::storage::check_room;

/// Hugging Face repository hosting official TinyASR model packs.
pub const TINYASR_REPO_ROOT: &str = "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main";

/// Official Silero VAD model shipped with TinyASR (gzipped ONNX).
const VAD_SOURCE: &str = "models/silero_vad.onnx.gz";
const VAD_GZ_SHA256: &str = "4f4fd094f7d05a852d037c5c190c91fd2c0b87047f4f788da63ad7322e7fbc13";
const VAD_FILENAME: &str = "silero_vad.onnx";

/// Safety caps for remote downloads and gzip decompression.
const MAX_DOWNLOAD_BYTES: u64 = 250 * 1024 * 1024;
const MAX_UNPACKED_BYTES: u64 = 500 * 1024 * 1024;
const MAX_VAD_UNPACKED_BYTES: u64 = 32 * 1024 * 1024;

/// Bounded PCM chunk queue matching the Nemotron speech pipe.
const QUEUE_CAPACITY: usize = 1600;
/// The recognizer timestamps words in seconds of 16 kHz mono input.
const SAMPLE_RATE: f64 = 16_000.0;
/// Allow for sound still coming through the speaker after playback finishes.
const ECHO_TAIL: f64 = 0.25;

/// Metadata for a curated TinyASR preset pack.
#[derive(Debug, Clone, Copy)]
pub struct TinyAsrPreset {
    pub id: &'static str,
    pub filename: &'static str,
    pub label: &'static str,
    pub size_label: &'static str,
    pub source_path: &'static str,
    pub sha256: &'static str,
}

/// Curated TinyASR language packs from `TelegramMessenger/TinyASR` (Apache-2.0).
pub const TINYASR_PRESETS: &[TinyAsrPreset] = &[
    TinyAsrPreset {
        id: "ku",
        filename: "ku.tzf",
        label: "Kurdish (Sorani & Kurmanji)",
        size_label: "~35 MB",
        source_path: "models/ku.tzf.gz",
        sha256: "142e1985f19571e75761fecd7d40d27d67f6c21090e4245cdebbb28205b08ae8",
    },
    TinyAsrPreset {
        id: "en-ru-uk",
        filename: "en-ru-uk.tzf",
        label: "English / Russian / Ukrainian",
        size_label: "~32 MB",
        source_path: "models/en-ru-uk.tzf.gz",
        sha256: "5215d4e6c90b9c119f1267862d83833ba5b6ea9c28c5df4ebefe4265e26f2f53",
    },
    TinyAsrPreset {
        id: "en-es-it-pt",
        filename: "en-es-it-pt.tzf",
        label: "English / Spanish / Italian / Portuguese",
        size_label: "~31 MB",
        source_path: "models/en-es-it-pt.tzf.gz",
        sha256: "7f2dcfcf16abd076769291aff538afa48ae08697c1ec69b90c7b9896f28b2e20",
    },
    TinyAsrPreset {
        id: "ar",
        filename: "ar.tzf",
        label: "Arabic",
        size_label: "~30 MB",
        source_path: "models/ar.tzf.gz",
        sha256: "ab77dcb6a17fd2b4b0d0ecf1534f6b1147ab28dbabcd6e5a4c4340bdd5eeb4e3",
    },
    TinyAsrPreset {
        id: "fa",
        filename: "fa.tzf",
        label: "Persian (Farsi)",
        size_label: "~34 MB",
        source_path: "models/fa.tzf.gz",
        sha256: "88dce8f9af55e337f325834222808017fe5764a35e5a8ac52375b4779808e71f",
    },
    TinyAsrPreset {
        id: "fr-de",
        filename: "fr-de.tzf",
        label: "French / German",
        size_label: "~31 MB",
        source_path: "models/fr-de.tzf.gz",
        sha256: "bad824503ae2250abab9004e36e863746e540209e01200a2294314e185a6b226",
    },
    TinyAsrPreset {
        id: "tr-az",
        filename: "tr-az.tzf",
        label: "Turkish / Azerbaijani",
        size_label: "~30 MB",
        source_path: "models/tr-az.tzf.gz",
        sha256: "8c24de3262e4615cb0734a32be7ebf9e48eaddf60d9a9bfd4f95d16bb0691a78",
    },
    TinyAsrPreset {
        id: "hi-mr-ur",
        filename: "hi-mr-ur.tzf",
        label: "Hindi / Marathi / Urdu",
        size_label: "~30 MB",
        source_path: "models/hi-mr-ur.tzf.gz",
        sha256: "e3e961db0dfb0fc7508b70015280a1e7aae97d5a458840ca08b7d475e59a94ed",
    },
    TinyAsrPreset {
        id: "zh",
        filename: "zh.tzf",
        label: "Chinese",
        size_label: "~36 MB",
        source_path: "models/zh.tzf.gz",
        sha256: "533cd1ccf30fc6f4e0308dfa81f80f0323bacc51a927c1850a24e7a8e176bb59",
    },
    TinyAsrPreset {
        id: "ja",
        filename: "ja.tzf",
        label: "Japanese",
        size_label: "~37 MB",
        source_path: "models/ja.tzf.gz",
        sha256: "a45ae9ceefd835f445129186d305162ee40a2c7603b2c8bd762e4a51cbb303d",
    },
    TinyAsrPreset {
        id: "ko",
        filename: "ko.tzf",
        label: "Korean",
        size_label: "~36 MB",
        source_path: "models/ko.tzf.gz",
        sha256: "90628502ceb88b0d06f7d47a0d01f2a2c5be7ff5df940050c8a58837396a24f0",
    },
];

/// Directory holding installed TinyASR models and the shared Silero VAD file.
pub fn models_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("tinyasr")
}

/// Path to the shared uncompressed Silero VAD ONNX model.
pub fn vad_path(data_dir: &Path) -> PathBuf {
    models_dir(data_dir).join(VAD_FILENAME)
}

/// Look up a curated preset by id or `.tzf` filename (case-insensitive).
pub fn preset_by_id(id_or_file: &str) -> Option<&'static TinyAsrPreset> {
    let trimmed = id_or_file.trim();
    TINYASR_PRESETS
        .iter()
        .find(|p| p.id.eq_ignore_ascii_case(trimmed) || p.filename.eq_ignore_ascii_case(trimmed))
}

/// Sanitize a TinyASR model id or `.tzf` filename into a flat `<stem>.tzf` name.
pub fn sanitize_model_filename(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if let Some(preset) = preset_by_id(trimmed) {
        return Some(preset.filename.to_owned());
    }
    let base = trimmed.rsplit(['/', '\\']).next()?.trim();
    if base.is_empty() || base == "." || base == ".." {
        return None;
    }
    let lower = base.to_ascii_lowercase();
    let stem = if lower.ends_with(".tzf.gz") {
        &base[..base.len() - 7]
    } else if lower.ends_with(".tzf") {
        &base[..base.len() - 4]
    } else {
        return None;
    };
    clean_stem(stem).map(|clean| format!("{clean}.tzf"))
}

/// Validate a custom HTTPS TinyASR URL and return `(dest_filename, compressed)`.
pub fn parse_custom_url(url: &str) -> Result<(String, bool), String> {
    let trimmed = url.trim();
    if !trimmed.starts_with("https://") {
        return Err("URL must start with https://".to_owned());
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err("URL must not contain whitespace".to_owned());
    }
    let without_query = trimmed.split(['?', '#']).next().unwrap_or(trimmed);
    let Some(base) = without_query.rsplit('/').next() else {
        return Err("URL must point to a .tzf or .tzf.gz TinyASR model file".to_owned());
    };
    let lower = base.to_ascii_lowercase();
    let (stem, compressed) = if lower.ends_with(".tzf.gz") {
        (&base[..base.len() - 7], true)
    } else if lower.ends_with(".tzf") {
        (&base[..base.len() - 4], false)
    } else {
        return Err("URL must point to a .tzf or .tzf.gz TinyASR model file".to_owned());
    };
    let Some(clean) = clean_stem(stem) else {
        return Err("Invalid TinyASR model filename in URL".to_owned());
    };
    Ok((format!("{clean}.tzf"), compressed))
}

fn clean_stem(stem: &str) -> Option<String> {
    let stem = stem.trim();
    if stem.is_empty() || stem == "." || stem == ".." || stem.contains("..") {
        return None;
    }
    let cleaned: String = stem
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.trim_matches(['.', '_']).is_empty() {
        return None;
    }
    Some(cleaned)
}

/// Load a `tinyasr::Models` instance from disk paths (`.tzf` + `silero_vad.onnx`).
fn load_models_from_paths(asr_path: &Path, vad_path: &Path) -> Result<tinyasr::Models, String> {
    let asr =
        std::fs::read(asr_path).map_err(|err| format!("Could not read TinyASR model: {err}"))?;
    let vad =
        std::fs::read(vad_path).map_err(|err| format!("Could not read Silero VAD model: {err}"))?;
    tinyasr::Models::load(tinyasr::Files {
        asr: &asr,
        vad: &vad,
    })
    .map_err(|err| format!("Invalid TinyASR model file: {err}"))
}

/// Sidecar path caching the authoritative language codes of `<stem>.tzf`.
fn langs_sidecar_path(tzf_path: &Path) -> PathBuf {
    let mut os = tzf_path.as_os_str().to_os_string();
    os.push(".langs");
    PathBuf::from(os)
}

fn read_langs_sidecar(tzf_path: &Path) -> Option<Vec<String>> {
    let text = std::fs::read_to_string(langs_sidecar_path(tzf_path)).ok()?;
    let langs: Vec<String> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect();
    (!langs.is_empty()).then_some(langs)
}

fn write_langs_sidecar(tzf_path: &Path, langs: &[String]) -> std::io::Result<()> {
    let path = langs_sidecar_path(tzf_path);
    let body = langs.join("\n");
    std::fs::write(path, body)
}

/// Discover all installed `.tzf` models and their language codes.
/// Returns `(ready, models)` where `ready` requires `silero_vad.onnx` and at
/// least one valid `.tzf` file.
pub fn scan_installed(data_dir: &Path) -> (bool, Vec<(String, Vec<String>)>) {
    let dir = models_dir(data_dir);
    let vad = vad_path(data_dir);
    let vad_ok = vad.metadata().is_ok_and(|m| m.is_file() && m.len() > 0);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return (false, Vec::new());
    };
    let mut files: Vec<String> = entries
        .flatten()
        .filter_map(|entry| {
            let meta = entry.metadata().ok()?;
            if !meta.is_file() || meta.len() == 0 {
                return None;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.to_ascii_lowercase().ends_with(".tzf") {
                sanitize_model_filename(&name)
            } else {
                None
            }
        })
        .collect();
    files.sort();
    files.dedup();
    let mut models = Vec::with_capacity(files.len());
    for file in files {
        let path = dir.join(&file);
        let langs = if let Some(cached) = read_langs_sidecar(&path) {
            cached
        } else if vad_ok {
            match load_models_from_paths(&path, &vad) {
                Ok(loaded) => {
                    let langs: Vec<String> =
                        loaded.langs().into_iter().map(str::to_owned).collect();
                    let _ = write_langs_sidecar(&path, &langs);
                    langs
                }
                Err(_) => Vec::new(),
            }
        } else {
            Vec::new()
        };
        models.push((file, langs));
    }
    let ready = vad_ok && !models.is_empty();
    (ready, models)
}

/// Check if TinyASR has both Silero VAD and the selected model (or any model) ready.
pub fn is_model_ready(data_dir: &Path, model_filename: &str) -> bool {
    let vad = vad_path(data_dir);
    if !vad.metadata().is_ok_and(|m| m.is_file() && m.len() > 0) {
        return false;
    }
    let Some(clean) = sanitize_model_filename(model_filename) else {
        return false;
    };
    models_dir(data_dir)
        .join(clean)
        .metadata()
        .is_ok_and(|m| m.is_file() && m.len() > 0)
}

/// Delete one installed `.tzf` model file and its `.langs` sidecar.
pub fn delete_model(data_dir: &Path, model: &str) -> Result<String, String> {
    let clean =
        sanitize_model_filename(model).ok_or_else(|| "Invalid TinyASR model name".to_owned())?;
    let path = models_dir(data_dir).join(&clean);
    if path.exists() {
        std::fs::remove_file(&path).map_err(|err| format!("Failed to delete {clean}: {err}"))?;
    }
    let _ = std::fs::remove_file(langs_sidecar_path(&path));
    Ok(clean)
}

/// Install a curated TinyASR preset pack by id.
pub async fn install_preset<F>(
    data_dir: PathBuf,
    preset_id: &str,
    on_progress: F,
) -> Result<(String, Vec<String>), String>
where
    F: Fn(String) + Send + Sync + 'static,
{
    let preset =
        preset_by_id(preset_id).ok_or_else(|| format!("Unknown TinyASR preset: {preset_id}"))?;
    let url = format!("{TINYASR_REPO_ROOT}/{}", preset.source_path);
    install_from_url(
        data_dir,
        url,
        preset.filename.to_owned(),
        true,
        Some(preset.sha256.to_owned()),
        preset.label.to_owned(),
        on_progress,
    )
    .await
}

/// Install a TinyASR model from any HTTPS `.tzf.gz` or `.tzf` URL.
pub async fn install_custom_url<F>(
    data_dir: PathBuf,
    url: &str,
    on_progress: F,
) -> Result<(String, Vec<String>), String>
where
    F: Fn(String) + Send + Sync + 'static,
{
    let (filename, compressed) = parse_custom_url(url)?;
    install_from_url(
        data_dir,
        url.trim().to_owned(),
        filename.clone(),
        compressed,
        None,
        filename,
        on_progress,
    )
    .await
}

/// Install a TinyASR model from a local `.tzf` or `.tzf.gz` file picked from the device.
///
/// Always removes `source_path` (the temporary SAF copy staged by the host shell) once done.
pub async fn install_local_file<F>(
    data_dir: PathBuf,
    source_path: PathBuf,
    picked_name: String,
    on_progress: F,
) -> Result<(String, Vec<String>), String>
where
    F: Fn(String) + Send + Sync + 'static,
{
    let (filename, compressed) = match resolve_local_filename(&source_path, &picked_name) {
        Ok(pair) => pair,
        Err(err) => {
            let _ = tokio::fs::remove_file(&source_path).await;
            return Err(err);
        }
    };
    let dir = models_dir(&data_dir);
    if let Err(err) = tokio::fs::create_dir_all(&dir).await {
        let _ = tokio::fs::remove_file(&source_path).await;
        return Err(format!("Could not prepare TinyASR folder: {err}"));
    }
    let client = match reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(20))
        .read_timeout(Duration::from_secs(60))
        .https_only(true)
        .build()
    {
        Ok(client) => client,
        Err(err) => {
            let _ = tokio::fs::remove_file(&source_path).await;
            return Err(format!("HTTP client error: {err}"));
        }
    };

    if let Err(err) = ensure_vad(&client, &dir, &on_progress).await {
        let _ = tokio::fs::remove_file(&source_path).await;
        return Err(err);
    }

    let staged_tzf = dir.join(format!("{filename}.tzf.part"));
    let _ = tokio::fs::remove_file(&staged_tzf).await;

    let src_len = tokio::fs::metadata(&source_path)
        .await
        .map_or(0, |m| m.len());
    let needed = if compressed {
        src_len.saturating_mul(3)
    } else {
        src_len
    };
    if needed > 0 {
        if let Err(err) = check_room(&dir, needed) {
            let _ = tokio::fs::remove_file(&source_path).await;
            return Err(err);
        }
    }

    if compressed {
        on_progress(format!("Unpacking {filename}…"));
        let src = source_path.clone();
        let dst = staged_tzf.clone();
        let unpack = tokio::task::spawn_blocking(move || {
            let res = gunzip_bounded(&src, &dst, MAX_UNPACKED_BYTES);
            let _ = std::fs::remove_file(&src);
            res
        })
        .await
        .map_err(|e| format!("Unpack task failed: {e}"))?;
        if let Err(err) = unpack {
            let _ = tokio::fs::remove_file(&staged_tzf).await;
            return Err(format!("Could not unpack {filename}: {err}"));
        }
    } else {
        on_progress(format!("Importing {filename}…"));
        let src = source_path.clone();
        let dst = staged_tzf.clone();
        let moved = tokio::task::spawn_blocking(move || {
            std::fs::rename(&src, &dst).or_else(|_| {
                std::fs::copy(&src, &dst)?;
                let _ = std::fs::remove_file(&src);
                Ok::<(), std::io::Error>(())
            })
        })
        .await
        .map_err(|e| format!("Import task failed: {e}"))?;
        if let Err(err) = moved {
            let _ = tokio::fs::remove_file(&source_path).await;
            let _ = tokio::fs::remove_file(&staged_tzf).await;
            return Err(format!("Could not stage {filename}: {err}"));
        }
    }

    finalize_staged_model(&data_dir, &dir, &staged_tzf, filename, &on_progress).await
}

/// Determine the destination `<stem>.tzf` filename and whether a local file is gzip-compressed.
/// Checks both the picked filename extension and the file's leading magic bytes (`1f 8b` vs `TZF`).
pub fn resolve_local_filename(
    source_path: &Path,
    picked_name: &str,
) -> Result<(String, bool), String> {
    let mut header = [0u8; 4];
    let read_n = File::open(source_path)
        .and_then(|mut f| f.read(&mut header))
        .map_err(|err| format!("Could not read picked file: {err}"))?;
    let is_gzip = read_n >= 2 && header[0] == 0x1f && header[1] == 0x8b;
    let is_tzf = read_n >= 3 && &header[..3] == b"TZF";

    let raw_name = if picked_name.trim().is_empty() {
        source_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
    } else {
        picked_name
    };
    let base = raw_name.rsplit(['/', '\\']).next().unwrap_or("").trim();
    let lower = base.to_ascii_lowercase();

    if lower.ends_with(".tzf.gz") {
        let stem = clean_stem(&base[..base.len() - 7])
            .ok_or_else(|| "Invalid TinyASR filename".to_owned())?;
        return Ok((format!("{stem}.tzf"), true));
    }
    if lower.ends_with(".tzf") {
        let stem = clean_stem(&base[..base.len() - 4])
            .ok_or_else(|| "Invalid TinyASR filename".to_owned())?;
        return Ok((format!("{stem}.tzf"), is_gzip));
    }
    // Some Android file pickers strip extensions or append `.gz`/`.bin` to downloaded files.
    if is_gzip || is_tzf {
        let stem_raw = base
            .strip_suffix(".gz")
            .or_else(|| base.strip_suffix(".GZ"))
            .unwrap_or(base);
        let stem = clean_stem(stem_raw).unwrap_or_else(|| "custom".to_owned());
        return Ok((format!("{stem}.tzf"), is_gzip));
    }
    Err("Pick a TinyASR .tzf or .tzf.gz model file".to_owned())
}

async fn finalize_staged_model<F>(
    data_dir: &Path,
    dir: &Path,
    staged_tzf: &Path,
    filename: String,
    on_progress: &F,
) -> Result<(String, Vec<String>), String>
where
    F: Fn(String) + Send + Sync,
{
    on_progress(format!("Checking {filename}…"));
    let vad = vad_path(data_dir);
    let check_tzf = staged_tzf.to_path_buf();
    let langs = tokio::task::spawn_blocking(move || {
        let loaded = load_models_from_paths(&check_tzf, &vad)?;
        let langs: Vec<String> = loaded.langs().into_iter().map(str::to_owned).collect();
        if langs.is_empty() {
            return Err("TinyASR model contains no languages".to_owned());
        }
        Ok::<Vec<String>, String>(langs)
    })
    .await
    .map_err(|e| format!("Validation task failed: {e}"))?;

    let langs = match langs {
        Ok(langs) => langs,
        Err(err) => {
            let _ = tokio::fs::remove_file(staged_tzf).await;
            return Err(err);
        }
    };

    let final_path = dir.join(&filename);
    tokio::fs::rename(staged_tzf, &final_path)
        .await
        .map_err(|e| format!("Could not save {filename}: {e}"))?;
    let _ = write_langs_sidecar(&final_path, &langs);
    Ok((filename, langs))
}

async fn install_from_url<F>(
    data_dir: PathBuf,
    url: String,
    filename: String,
    compressed: bool,
    expected_sha256: Option<String>,
    label: String,
    on_progress: F,
) -> Result<(String, Vec<String>), String>
where
    F: Fn(String) + Send + Sync + 'static,
{
    let dir = models_dir(&data_dir);
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| format!("Could not prepare TinyASR folder: {e}"))?;
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(20))
        .read_timeout(Duration::from_secs(60))
        .https_only(true)
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))?;

    // Ensure shared Silero VAD is installed before validating the ASR model.
    ensure_vad(&client, &dir, &on_progress).await?;

    let download_part = dir.join(format!("{filename}.dl.part"));
    download_file(
        &client,
        &url,
        &download_part,
        expected_sha256.as_deref(),
        &label,
        if compressed { 3 } else { 1 },
        &on_progress,
    )
    .await?;

    let staged_tzf = dir.join(format!("{filename}.tzf.part"));
    let _ = tokio::fs::remove_file(&staged_tzf).await;

    if compressed {
        on_progress(format!("Unpacking {label}…"));
        let src = download_part.clone();
        let dst = staged_tzf.clone();
        let unpack = tokio::task::spawn_blocking(move || {
            let res = gunzip_bounded(&src, &dst, MAX_UNPACKED_BYTES);
            let _ = std::fs::remove_file(&src);
            res
        })
        .await
        .map_err(|e| format!("Unpack task failed: {e}"))?;
        if let Err(err) = unpack {
            let _ = tokio::fs::remove_file(&staged_tzf).await;
            return Err(format!("Could not unpack {label}: {err}"));
        }
    } else {
        tokio::fs::rename(&download_part, &staged_tzf)
            .await
            .map_err(|e| format!("Could not stage {filename}: {e}"))?;
    }

    finalize_staged_model(&data_dir, &dir, &staged_tzf, filename, &on_progress).await
}

async fn ensure_vad<F>(client: &reqwest::Client, dir: &Path, on_progress: &F) -> Result<(), String>
where
    F: Fn(String) + Send + Sync,
{
    let target = dir.join(VAD_FILENAME);
    if target.metadata().is_ok_and(|m| m.is_file() && m.len() > 0) {
        return Ok(());
    }
    let part = dir.join("silero_vad.onnx.gz.part");
    let url = format!("{TINYASR_REPO_ROOT}/{VAD_SOURCE}");
    download_file(
        client,
        &url,
        &part,
        Some(VAD_GZ_SHA256),
        "Voice activity detector",
        2,
        on_progress,
    )
    .await?;
    on_progress("Unpacking voice activity detector…".to_owned());
    let staged = dir.join("silero_vad.onnx.part");
    let src = part.clone();
    let dst = staged.clone();
    let unpack = tokio::task::spawn_blocking(move || {
        let res = gunzip_bounded(&src, &dst, MAX_VAD_UNPACKED_BYTES);
        let _ = std::fs::remove_file(&src);
        res
    })
    .await
    .map_err(|e| format!("VAD unpack task failed: {e}"))?;
    if let Err(err) = unpack {
        let _ = tokio::fs::remove_file(&staged).await;
        return Err(format!("Could not unpack Silero VAD: {err}"));
    }
    tokio::fs::rename(&staged, &target)
        .await
        .map_err(|e| format!("Could not save Silero VAD: {e}"))?;
    Ok(())
}

async fn download_file<F>(
    client: &reqwest::Client,
    url: &str,
    part: &Path,
    expected_sha256: Option<&str>,
    label: &str,
    space_multiplier: u64,
    on_progress: &F,
) -> Result<(), String>
where
    F: Fn(String) + Send + Sync,
{
    let mut offset = tokio::fs::metadata(part).await.map_or(0, |m| m.len());
    let mut request = client.get(url);
    if offset > 0 {
        request = request.header("Range", format!("bytes={offset}-"));
    }
    on_progress(format!("Connecting for {label}…"));
    let mut response = request
        .send()
        .await
        .map_err(|e| format!("Download failed for {label}: {e}"))?;
    if response.status() == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
        let _ = tokio::fs::remove_file(part).await;
        offset = 0;
        response = client
            .get(url)
            .send()
            .await
            .map_err(|e| format!("Download failed for {label}: {e}"))?;
    } else if response.status() != reqwest::StatusCode::PARTIAL_CONTENT {
        offset = 0;
    }
    response = response
        .error_for_status()
        .map_err(|e| format!("Download failed for {label}: {e}"))?;
    let total = offset + response.content_length().unwrap_or_default();
    let needed = total
        .saturating_sub(offset)
        .saturating_mul(space_multiplier);
    if needed > 0 {
        check_room(part.parent().unwrap_or(part), needed)?;
    }
    let mut file = tokio::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(offset == 0)
        .append(offset > 0)
        .open(part)
        .await
        .map_err(|e| format!("Could not write {label}: {e}"))?;
    let mut shown = offset;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| format!("Download interrupted for {label}: {e}"))?
    {
        offset = offset.saturating_add(chunk.len() as u64);
        if offset > MAX_DOWNLOAD_BYTES {
            drop(file);
            let _ = tokio::fs::remove_file(part).await;
            return Err(format!("{label} is larger than 250 MB"));
        }
        file.write_all(&chunk)
            .await
            .map_err(|e| format!("Could not write {label}: {e}"))?;
        if offset.saturating_sub(shown) >= 2_000_000 {
            shown = offset;
            let mb = offset / 1_000_000;
            if total > 0 {
                let total_mb = (total / 1_000_000).max(1);
                on_progress(format!("Downloading {label} · {mb} of {total_mb} MB"));
            } else {
                on_progress(format!("Downloading {label} · {mb} MB"));
            }
        }
    }
    file.flush()
        .await
        .map_err(|e| format!("Could not flush {label}: {e}"))?;
    drop(file);

    if let Some(expected) = expected_sha256 {
        on_progress(format!("Verifying {label}…"));
        let mut f = tokio::fs::File::open(part)
            .await
            .map_err(|e| format!("Could not read {label}: {e}"))?;
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            let n = f
                .read(&mut buf)
                .await
                .map_err(|e| format!("Could not verify {label}: {e}"))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        let actual = format!("{:x}", hasher.finalize());
        if actual != expected {
            let _ = tokio::fs::remove_file(part).await;
            return Err(format!(
                "{label} failed checksum verification. Please retry."
            ));
        }
    }
    Ok(())
}

fn gunzip_bounded(src: &Path, dst: &Path, limit: u64) -> std::io::Result<()> {
    let input = File::open(src)?;
    let decoder = GzDecoder::new(input);
    let mut limited = decoder.take(limit + 1);
    let mut out = File::create(dst)?;
    let written = std::io::copy(&mut limited, &mut out)?;
    if written > limit {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "decompressed model exceeds size limit",
        ));
    }
    if written == 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "decompressed model is empty",
        ));
    }
    Ok(())
}

struct CachedModel {
    path: PathBuf,
    models: Arc<tinyasr::Models>,
}

/// Process-wide warm cache for the active TinyASR model pack.
pub struct TinyAsrService {
    cached: Mutex<Option<CachedModel>>,
}

impl Default for TinyAsrService {
    fn default() -> Self {
        Self::new()
    }
}

impl TinyAsrService {
    pub fn new() -> Self {
        Self {
            cached: Mutex::new(None),
        }
    }

    /// Return the loaded model pack from cache, or load it from disk.
    pub fn load_models(
        &self,
        data_dir: &Path,
        model_filename: &str,
    ) -> Result<Arc<tinyasr::Models>, String> {
        let clean = sanitize_model_filename(model_filename)
            .ok_or_else(|| "No TinyASR model selected".to_owned())?;
        let asr_path = models_dir(data_dir).join(&clean);
        let vad = vad_path(data_dir);
        if !asr_path.is_file() {
            return Err(format!("TinyASR model {clean} is not installed"));
        }
        if !vad.is_file() {
            return Err("TinyASR voice detector is missing. Reinstall a model.".to_owned());
        }
        {
            let guard = self.cached.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(entry) = guard.as_ref().filter(|e| e.path == asr_path) {
                return Ok(Arc::clone(&entry.models));
            }
        }
        let mut models = load_models_from_paths(&asr_path, &vad)?;
        let threads = (online_cpus() / 2).clamp(2, 4) as usize;
        models.set_threads(threads);
        let models = Arc::new(models);
        let mut guard = self.cached.lock().unwrap_or_else(PoisonError::into_inner);
        *guard = Some(CachedModel {
            path: asr_path,
            models: Arc::clone(&models),
        });
        Ok(models)
    }

    /// Drop any cached model so RAM is freed (or before deleting a model file).
    pub fn evict(&self) {
        let mut guard = self.cached.lock().unwrap_or_else(PoisonError::into_inner);
        *guard = None;
    }

    /// Evict the cached model only if it matches `model_filename`.
    pub fn evict_model(&self, data_dir: &Path, model_filename: &str) {
        let Some(clean) = sanitize_model_filename(model_filename) else {
            return;
        };
        let target = models_dir(data_dir).join(clean);
        let mut guard = self.cached.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.as_ref().is_some_and(|e| e.path == target) {
            *guard = None;
        }
    }
}

enum MicMsg {
    Frame { pcm: Vec<u8>, guard: Guard },
    Finish,
}

/// Live streaming TinyASR recognizer driven by 16 kHz 16-bit LE PCM frames.
pub struct TinyAsrMic {
    tx: std::sync::mpsc::SyncSender<MicMsg>,
    stop: CancellationToken,
}

impl Drop for TinyAsrMic {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

impl TinyAsrMic {
    /// Push one 16 kHz 16-bit LE PCM chunk into the streaming recognizer.
    pub fn feed(&self, pcm: Vec<u8>, guard: Guard) -> FeedOutcome {
        if self.stop.is_cancelled() {
            return FeedOutcome::Closed;
        }
        match self.tx.try_send(MicMsg::Frame { pcm, guard }) {
            Ok(()) => FeedOutcome::Sent,
            Err(std::sync::mpsc::TrySendError::Full(_)) => FeedOutcome::Full,
            Err(std::sync::mpsc::TrySendError::Disconnected(_)) => FeedOutcome::Closed,
        }
    }

    /// Signal end of audio so the recognizer flushes its final words and emits `SpeechOver`.
    pub fn finish(&self) {
        let _ = self.tx.try_send(MicMsg::Finish);
    }

    /// Spawn a live TinyASR worker thread for `model_filename` and `lang`.
    pub fn open(
        data_dir: PathBuf,
        service: Arc<TinyAsrService>,
        model_filename: String,
        lang: String,
        run_id: u64,
        output: mpsc::Sender<AssistantWorkerEvent>,
        run: &CancellationToken,
    ) -> Self {
        let (tx, rx) = std::sync::mpsc::sync_channel::<MicMsg>(QUEUE_CAPACITY);
        let stop = run.child_token();
        let cancel = stop.clone();
        let builder = std::thread::Builder::new().name("mesa-tinyasr".to_owned());
        let worker_out = output.clone();
        let spawn = builder.spawn(move || {
            run_worker(
                &data_dir,
                &service,
                &model_filename,
                &lang,
                run_id,
                &worker_out,
                &cancel,
                rx,
            );
        });
        if let Err(err) = spawn {
            let reason = format!("Could not start TinyASR thread: {err}");
            let _ =
                output.try_send(AssistantWorkerEvent::VoiceFailed { run_id, reason }.scoped(&stop));
        }
        Self { tx, stop }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_worker(
    data_dir: &Path,
    service: &TinyAsrService,
    model_filename: &str,
    requested_lang: &str,
    run_id: u64,
    output: &mpsc::Sender<AssistantWorkerEvent>,
    cancel: &CancellationToken,
    rx: std::sync::mpsc::Receiver<MicMsg>,
) {
    let send = |event: AssistantWorkerEvent| {
        if cancel.is_cancelled() {
            return;
        }
        let _ = output.blocking_send(event.scoped(cancel));
    };

    let models = match service.load_models(data_dir, model_filename) {
        Ok(m) => m,
        Err(reason) => {
            send(AssistantWorkerEvent::VoiceFailed { run_id, reason });
            return;
        }
    };
    let available = models.langs();
    let effective_lang = resolve_lang(&available, requested_lang);
    let session_langs: Vec<&str> = if effective_lang.is_empty() {
        Vec::new()
    } else {
        vec![effective_lang.as_str()]
    };
    let mut session = tinyasr::Session::new(&models, &session_langs, Default::default());

    let label = if effective_lang.is_empty() {
        "auto".to_owned()
    } else {
        effective_lang
    };
    send(AssistantWorkerEvent::SpeechStatus {
        run_id,
        text: format!("TinyASR · {label}"),
    });

    let mut samples: Vec<f32> = Vec::with_capacity(640);
    let mut guard_state = UtteranceGuard::default();

    loop {
        if cancel.is_cancelled() {
            return;
        }
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(MicMsg::Frame { pcm, guard }) => {
                pcm16le_to_f32(&pcm, &mut samples);
                if samples.is_empty() {
                    continue;
                }
                guard_state.observe_frame(guard, samples.len());
                let events = session.push(&samples);
                emit_events(&events, run_id, &mut guard_state, &send);
            }
            Ok(MicMsg::Finish) => {
                let events = session.finish();
                emit_events(&events, run_id, &mut guard_state, &send);
                send(AssistantWorkerEvent::SpeechOver { run_id });
                return;
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// TinyASR can commit words seconds after playback ended, even without a
/// partial. Match the words to the microphone samples that produced them.
#[derive(Default)]
struct UtteranceGuard {
    samples: u64,
    windows: VecDeque<(f64, f64, Guard)>,
    active: Guard,
    last_partial: String,
}

impl UtteranceGuard {
    fn observe_frame(&mut self, guard: Guard, count: usize) {
        let start = self.samples as f64 / SAMPLE_RATE;
        self.samples += count as u64;
        if guard == Guard::None {
            return;
        }
        let end = self.samples as f64 / SAMPLE_RATE;
        if let Some((_, previous, kind)) = self.windows.back_mut() {
            if *kind == guard && *previous >= start {
                *previous = end;
                return;
            }
        }
        // Only guarded spans are stored. No audio or transcript is retained.
        if self.windows.len() == 32 {
            self.windows.pop_front();
        }
        self.windows.push_back((start, end, guard));
    }

    fn during(&self, words: &[tinyasr::Word]) -> Guard {
        self.windows
            .iter()
            .fold(self.active, |guard, &(start, end, kind)| {
                let end = if kind == Guard::Reading {
                    end + ECHO_TAIL
                } else {
                    end
                };
                if words
                    .iter()
                    .any(|word| f64::from(word.start) < end && f64::from(word.end) > start)
                {
                    guard.max(kind)
                } else {
                    guard
                }
            })
    }
}

fn emit_events(
    events: &[tinyasr::Event],
    run_id: u64,
    guard_state: &mut UtteranceGuard,
    send: &dyn Fn(AssistantWorkerEvent),
) {
    for event in events {
        match event {
            tinyasr::Event::Partial { open, tail } => {
                let text = format_partial(open, tail);
                if text.is_empty() || text == guard_state.last_partial {
                    continue;
                }
                let guard = guard_state.during(open).max(guard_state.during(tail));
                guard_state.active = guard;
                if guard == Guard::Asking && !voice::is_spoken_stop(&text) {
                    continue;
                }
                guard_state.last_partial.clone_from(&text);
                send(AssistantWorkerEvent::SpeechText {
                    run_id,
                    text,
                    done: false,
                    over: guard == Guard::Reading,
                });
            }
            tinyasr::Event::Commit(words) => {
                let guard = guard_state.during(words);
                guard_state.active = Guard::None;
                guard_state.last_partial.clear();
                let text = format_words(words);
                if text.is_empty() {
                    continue;
                }
                if guard == Guard::Asking && !voice::is_spoken_stop(&text) {
                    continue;
                }
                send(AssistantWorkerEvent::SpeechText {
                    run_id,
                    text,
                    done: true,
                    over: guard == Guard::Reading,
                });
            }
            tinyasr::Event::Language(code) => {
                send(AssistantWorkerEvent::SpeechStatus {
                    run_id,
                    text: format!("TinyASR · {code}"),
                });
            }
            // Replace reformats the entire committed transcript on finish.
            // Replaying it would submit the same commands a second time.
            tinyasr::Event::Replace(_) | tinyasr::Event::Eou { .. } => {}
        }
    }
}

/// Resolve the requested language code against a model's available codes.
/// Returns `""` when `"auto"` is requested on a multi-language pack (so TinyASR
/// auto-detects among the pack's languages), otherwise an exact/prefix match or
/// the pack's first language.
pub fn resolve_lang(available: &[&str], requested: &str) -> String {
    let trimmed = requested.trim();
    if trimmed.eq_ignore_ascii_case("auto") && available.len() > 1 {
        return String::new();
    }
    if !trimmed.is_empty() {
        if let Some(exact) = available.iter().find(|c| c.eq_ignore_ascii_case(trimmed)) {
            return (*exact).to_owned();
        }
        if let Some(prefix) = available.iter().find(|c| {
            c.split(['-', '_'])
                .next()
                .is_some_and(|base| base.eq_ignore_ascii_case(trimmed))
        }) {
            return (*prefix).to_owned();
        }
    }
    available.first().copied().unwrap_or_default().to_owned()
}

/// Convert 16-bit signed little-endian PCM bytes to normalized `[-1.0, 1.0]` floats.
pub fn pcm16le_to_f32(pcm: &[u8], out: &mut Vec<f32>) {
    out.clear();
    out.reserve(pcm.len() / 2);
    for pair in pcm.chunks_exact(2) {
        let sample = i16::from_le_bytes([pair[0], pair[1]]);
        out.push(f32::from(sample) / 32768.0);
    }
}

/// Format a slice of TinyASR words, honoring `word.join` for no-space scripts.
pub fn format_words(words: &[tinyasr::Word]) -> String {
    let mut out = String::new();
    for word in words {
        let piece = word.text.trim();
        if piece.is_empty() {
            continue;
        }
        if !out.is_empty() && !word.join {
            out.push(' ');
        }
        out.push_str(piece);
    }
    out
}

/// Combine `open` (full-context re-decoded) and `tail` (streaming) partial words.
pub fn format_partial(open: &[tinyasr::Word], tail: &[tinyasr::Word]) -> String {
    let mut out = String::new();
    for word in open.iter().chain(tail.iter()) {
        let piece = word.text.trim();
        if piece.is_empty() {
            continue;
        }
        if !out.is_empty() && !word.join {
            out.push(' ');
        }
        out.push_str(piece);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_url_accepts_tzf_and_tzf_gz() {
        assert_eq!(
            parse_custom_url(
                "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models/ku.tzf.gz"
            ),
            Ok(("ku.tzf".to_owned(), true))
        );
        assert_eq!(
            parse_custom_url(
                "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models/ku.tzf.gz?download=true"
            ),
            Ok(("ku.tzf".to_owned(), true))
        );
        assert_eq!(
            parse_custom_url("https://example.com/models/en-ru-uk.tzf#sha"),
            Ok(("en-ru-uk.tzf".to_owned(), false))
        );
    }

    #[test]
    fn custom_url_rejects_bad_scheme_and_extensions() {
        assert!(parse_custom_url("http://example.com/ku.tzf.gz").is_err());
        assert!(parse_custom_url("https://example.com/ggml-base.bin").is_err());
        assert!(parse_custom_url("https://example.com/..tzf.gz").is_err());
        assert!(parse_custom_url("https://example.com/ku model.tzf.gz").is_err());
    }

    #[test]
    fn sanitize_model_filename_accepts_presets_and_tzf() {
        assert_eq!(sanitize_model_filename("ku"), Some("ku.tzf".to_owned()));
        assert_eq!(sanitize_model_filename("ku.tzf"), Some("ku.tzf".to_owned()));
        assert_eq!(
            sanitize_model_filename("ku.tzf.gz"),
            Some("ku.tzf".to_owned())
        );
        assert_eq!(
            sanitize_model_filename("../evil/ku.tzf"),
            Some("ku.tzf".to_owned())
        );
        assert_eq!(sanitize_model_filename("ggml-base.bin"), None);
        assert_eq!(sanitize_model_filename(".."), None);
    }

    #[test]
    fn resolve_lang_picks_exact_or_prefix_or_first() {
        let langs = ["ku-Kurmanji", "ku-Sorani"];
        assert_eq!(resolve_lang(&langs, "ku-Sorani"), "ku-Sorani");
        assert_eq!(resolve_lang(&langs, "ku-sorani"), "ku-Sorani");
        assert_eq!(resolve_lang(&langs, "ku"), "ku-Kurmanji");
        assert_eq!(resolve_lang(&langs, ""), "ku-Kurmanji");
        assert_eq!(resolve_lang(&langs, "en"), "ku-Kurmanji");
    }

    #[test]
    fn format_words_respects_join_flag() {
        let words = [
            tinyasr::Word {
                text: "سڵاو".to_owned(),
                start: 0.0,
                end: 0.4,
                join: false,
            },
            tinyasr::Word {
                text: "چۆنیت".to_owned(),
                start: 0.4,
                end: 0.9,
                join: false,
            },
        ];
        assert_eq!(format_words(&words), "سڵاو چۆنیت");

        let joined = [
            tinyasr::Word {
                text: "你".to_owned(),
                start: 0.0,
                end: 0.2,
                join: false,
            },
            tinyasr::Word {
                text: "好".to_owned(),
                start: 0.2,
                end: 0.4,
                join: true,
            },
        ];
        assert_eq!(format_words(&joined), "你好");
    }

    #[test]
    fn pcm_conversion_maps_extremes() {
        let mut out = Vec::new();
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&0i16.to_le_bytes());
        bytes.extend_from_slice(&16384i16.to_le_bytes());
        bytes.extend_from_slice(&(-32768i16).to_le_bytes());
        pcm16le_to_f32(&bytes, &mut out);
        assert_eq!(out, vec![0.0, 0.5, -1.0]);
    }

    #[test]
    fn scan_and_delete_models_in_temp_dir() {
        let dir = tempfile::tempdir().expect("temp dir");
        let tdir = models_dir(dir.path());
        std::fs::create_dir_all(&tdir).expect("mkdir");
        std::fs::write(vad_path(dir.path()), b"vad").expect("vad");
        let ku = tdir.join("ku.tzf");
        std::fs::write(&ku, b"TZF7").expect("tzf");
        write_langs_sidecar(&ku, &["ku-Kurmanji".to_owned(), "ku-Sorani".to_owned()])
            .expect("sidecar");

        let (ready, models) = scan_installed(dir.path());
        assert!(ready);
        assert_eq!(
            models,
            vec![(
                "ku.tzf".to_owned(),
                vec!["ku-Kurmanji".to_owned(), "ku-Sorani".to_owned()]
            )]
        );
        assert!(is_model_ready(dir.path(), "ku"));
        assert!(is_model_ready(dir.path(), "ku.tzf"));

        assert_eq!(delete_model(dir.path(), "ku.tzf"), Ok("ku.tzf".to_owned()));
        let (ready_after, models_after) = scan_installed(dir.path());
        assert!(!ready_after);
        assert!(models_after.is_empty());
    }

    #[test]
    fn resolve_local_filename_handles_tzf_gz_and_magic_bytes() {
        let dir = tempfile::tempdir().expect("temp dir");
        let gz_file = dir.path().join("ku.tzf.gz");
        std::fs::write(&gz_file, [0x1f, 0x8b, 0x08, 0x00]).expect("gz");
        assert_eq!(
            resolve_local_filename(&gz_file, "ku.tzf.gz"),
            Ok(("ku.tzf".to_owned(), true))
        );
        // Android SAF sometimes drops extension or renames to a generic `.gz`.
        assert_eq!(
            resolve_local_filename(&gz_file, "ku.gz"),
            Ok(("ku.tzf".to_owned(), true))
        );

        let raw_file = dir.path().join("ku.tzf");
        std::fs::write(&raw_file, b"TZF7rest").expect("tzf");
        assert_eq!(
            resolve_local_filename(&raw_file, "ku.tzf"),
            Ok(("ku.tzf".to_owned(), false))
        );

        let junk = dir.path().join("notes.txt");
        std::fs::write(&junk, b"hello").expect("txt");
        assert!(resolve_local_filename(&junk, "notes.txt").is_err());
    }

    #[test]
    fn delayed_echo_uses_capture_time_even_without_a_partial() {
        let mut g = UtteranceGuard::default();
        g.observe_frame(Guard::Reading, 8_000);
        g.observe_frame(Guard::Reading, 8_000);
        g.observe_frame(Guard::None, 48_000);
        let word = |start| tinyasr::Word {
            start,
            end: start + 0.2,
            text: "Hello".into(),
            join: false,
        };
        assert_eq!(g.during(&[word(0.2)]), Guard::Reading);
        assert_eq!(g.during(&[word(1.1)]), Guard::Reading);
        assert_eq!(g.during(&[word(1.5)]), Guard::None);
        g.observe_frame(Guard::Asking, 16_000);
        assert_eq!(g.during(&[word(0.9), word(4.1)]), Guard::Asking);
    }

    #[test]
    fn a_partial_stays_guarded_and_the_final_transcript_is_never_replayed() {
        let mut g = UtteranceGuard::default();
        g.observe_frame(Guard::Reading, 16_000);
        let word = |start| tinyasr::Word {
            start,
            end: start + 0.2,
            text: "Hello".into(),
            join: false,
        };
        let events = std::cell::RefCell::new(Vec::new());
        let capture = |event| {
            if let AssistantWorkerEvent::SpeechText { done, over, .. } = event {
                events.borrow_mut().push((done, over));
            }
        };
        let partial = tinyasr::Event::Partial {
            open: vec![],
            tail: vec![word(0.7)],
        };
        emit_events(&[partial], 1, &mut g, &capture);
        g.observe_frame(Guard::None, 48_000);
        emit_events(
            &[
                tinyasr::Event::Commit(vec![word(1.4)]),
                tinyasr::Event::Commit(vec![word(2.5)]),
                tinyasr::Event::Replace(vec![word(1.4), word(2.5)]),
            ],
            1,
            &mut g,
            &capture,
        );
        assert_eq!(
            events.into_inner(),
            [(false, true), (true, true), (true, false)]
        );
    }
}
