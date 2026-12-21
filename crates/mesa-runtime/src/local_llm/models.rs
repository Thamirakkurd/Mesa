//! GGUF model storage inside the Ubuntu PRoot rootfs (`/root/.mesa/models`).
//!
//! Models arrive by SAF import (copied host-side into the rootfs tree) or by
//! resumable HTTPS download from a validated Hugging Face `resolve` URL.
//! Nothing model-sized is ever bundled into the APK.

use std::io::{Read, SeekFrom};
use std::path::{Path, PathBuf};

use mesa_proto::{LocalModelInfo, LocalModelPreset, LOCAL_MODEL_PRESETS};
use reqwest::{Client, StatusCode};
use sha2::{Digest, Sha256};

use super::MODELS_GUEST_DIR;

/// Curated download presets, re-exported under the module-local name.
pub const PRESETS: [LocalModelPreset; 5] = LOCAL_MODEL_PRESETS;

/// SHA-256 of the two ggml-org/SmolVLM-500M-Instruct-GGUF Q8_0 files.
fn model_digest(url: &str) -> Option<&'static str> {
    if url == mesa_proto::reader_url(false) {
        return Some("9d4612de6a42214499e301494a3ecc2be0abdd9de44e663bda63f1152fad1bf4");
    }
    if url == mesa_proto::reader_url(true) {
        return Some("d1eb8b6b23979205fdf63703ed10f788131a3f812c7b1f72e0119d5d81295150");
    }
    PRESETS
        .iter()
        .find(|preset| preset.url() == url)
        .map(|preset| preset.sha256)
}

/// Guest directory holding every imported/downloaded `.gguf` file.
pub fn guest_model_path(file_name: &str) -> String {
    format!("{MODELS_GUEST_DIR}/{file_name}")
}

/// Host directory mirroring guest [`MODELS_GUEST_DIR`] inside the rootfs.
///
/// PRoot maps the rootfs root onto guest `/`, so guest `/root/.mesa/models`
/// is `<rootfs>/root/.mesa/models` on the host.
pub fn models_host_dir(rootfs: &Path) -> PathBuf {
    rootfs.join("root").join(".mesa").join("models")
}

/// Reduce a user-supplied name to one safe `.gguf` file name.
///
/// Directory components, `..` tricks and every character outside
/// `[A-Za-z0-9._-]` are rejected or `_`-mapped so the result can never
/// escape the models directory. Returns `None` unless the name ends in `.gguf`
/// (case-insensitive) with a non-empty stem.
pub fn sanitize_model_name(name: &str) -> Option<String> {
    let base = name.rsplit(['/', '\\']).next()?.trim();
    if base.is_empty() || base == "." || base == ".." {
        return None;
    }
    if !base.to_ascii_lowercase().ends_with(".gguf") {
        return None;
    }
    let stem = &base[..base.len() - ".gguf".len()];
    if stem.is_empty() || stem == "." || stem == ".." {
        return None;
    }
    let cleaned: String = base
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    // A name of only dots/dashes stem is useless and pathological.
    if cleaned[..cleaned.len() - 5]
        .trim_matches(['.', '-', '_'])
        .is_empty()
    {
        return None;
    }
    Some(cleaned)
}

/// Whether `url` is exactly of the form
/// `https://huggingface.co/<repo>/resolve/<rev>/<file>.gguf`.
pub fn valid_hf_model_url(url: &str) -> bool {
    hf_model_file(url).is_some()
}

/// Alias kept for call-site readability (`validate_*` reads as an action).
pub fn validate_hf_model_url(url: &str) -> bool {
    valid_hf_model_url(url)
}

/// Alias: true when `url` passes the strict Hugging Face model-URL rule.
pub fn is_hf_model_url(url: &str) -> bool {
    valid_hf_model_url(url)
}

/// Extract the `.gguf` file name from a valid HF resolve URL, else `None`.
///
/// Accepted shape:
/// `https://huggingface.co/<owner>/<name>/resolve/<rev>[/<subdir>…]/<file>.gguf`
/// — https scheme, that exact host, a two-segment repo, a `resolve` segment
/// and at least five path segments in total, every segment valid (no empty,
/// `.` or `..` segment) and the last one a `.gguf` file. A `?query` or
/// `#fragment` suffix (e.g. `?download=true`) is stripped before validating;
/// credentials, ports and other hosts are rejected.
pub fn hf_model_file(url: &str) -> Option<String> {
    let raw = url.trim();
    if raw.is_empty() || raw.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
        return None;
    }
    let end = raw.find(['?', '#']).unwrap_or(raw.len());
    let raw = &raw[..end];
    let rest = raw.strip_prefix("https://")?;
    let (host, path) = rest.split_once('/')?;
    if !host.eq_ignore_ascii_case("huggingface.co") {
        return None;
    }
    if path.contains(['@', '\\']) {
        return None;
    }
    let segments: Vec<&str> = path.split('/').collect();
    if segments.len() < 5 || segments[2] != "resolve" {
        return None;
    }
    let valid_segment = |segment: &str| {
        !segment.is_empty()
            && segment != "."
            && segment != ".."
            && segment
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
    };
    if !segments.iter().all(|segment| valid_segment(segment)) {
        return None;
    }
    sanitize_model_name(segments[segments.len() - 1])
}

/// Byte offset a resumable download should continue from.
///
/// A partial file at or beyond the known total is treated as complete and
/// restarts from zero (the caller re-verifies by size); partial files resume
/// at their current length.
pub fn resume_offset(part_len: u64, total: u64) -> u64 {
    if total > 0 && part_len >= total {
        0
    } else {
        part_len
    }
}

/// `Range` header value for a resume offset; `None` at offset zero.
pub fn range_header(offset: u64) -> Option<String> {
    (offset > 0).then(|| format!("bytes={offset}-"))
}

/// List installed `.gguf` models in `dir`, sorted by file name.
pub fn scan_models(dir: &Path) -> Vec<LocalModelInfo> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut models: Vec<LocalModelInfo> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if sanitize_model_name(&name).as_deref() != Some(name.as_str()) {
                return None;
            }
            let meta = entry.metadata().ok()?;
            if !meta.is_file() {
                return None;
            }
            let size_bytes = meta.len();
            Some(LocalModelInfo { name, size_bytes })
        })
        .collect();
    models.sort_by(|left, right| left.name.cmp(&right.name));
    models
}

/// The picker stages files in private storage. Validate before replacing
/// a model, then rename atomically so a live mmap can finish using its inode.
pub fn import_model(source: &Path, picked_name: &str, models_dir: &Path) -> Result<String, String> {
    let name = sanitize_model_name(picked_name).ok_or_else(|| "Not a .gguf file".to_owned())?;
    verify_file(source, None)?;
    std::fs::create_dir_all(models_dir).map_err(|err| err.to_string())?;
    std::fs::rename(source, models_dir.join(&name)).map_err(|err| err.to_string())?;
    Ok(name)
}

/// Runs on a blocking thread, including when checking resumed downloads.
fn verify_file(path: &Path, expected: Option<&str>) -> Result<(), String> {
    let meta = std::fs::symlink_metadata(path).map_err(|err| err.to_string())?;
    if !meta.is_file() || meta.len() < 32 {
        return Err("Incomplete GGUF model.".to_owned());
    }
    let mut file = std::fs::File::open(path).map_err(|err| err.to_string())?;
    let mut header = [0; 4];
    file.read_exact(&mut header)
        .map_err(|err| err.to_string())?;
    if &header != b"GGUF" {
        return Err("Invalid GGUF file. Check the model link.".to_owned());
    }
    if let Some(hash) = expected {
        let mut hasher = Sha256::new();
        hasher.update(header);
        std::io::copy(&mut file, &mut hasher).map_err(|err| err.to_string())?;
        if format!("{:x}", hasher.finalize()) != hash {
            return Err("Model verification failed. Download a fresh copy.".to_owned());
        }
    }
    Ok(())
}

/// Download `url` into `models_dir/<file>` with HTTP Range resume.
///
/// An existing `<file>.part` resumes at its length when the server honours
/// the range (206); a 200 answer restarts from zero. `progress` receives
/// `(bytes_done, bytes_total)`; the total is zero when the server does not
/// report one. The `.part` file is promoted only when the stream completes.
pub async fn download_model<F>(
    client: &Client,
    url: &str,
    models_dir: &Path,
    mut progress: F,
) -> Result<String, String>
where
    F: FnMut(u64, u64),
{
    let file_name = hf_model_file(url).ok_or_else(|| "Not a Hugging Face .gguf URL".to_owned())?;
    tokio::fs::create_dir_all(models_dir)
        .await
        .map_err(|err| err.to_string())?;
    let dest = models_dir.join(&file_name);
    let part = dest.with_extension("gguf.part");
    let part_len = tokio::fs::metadata(&part)
        .await
        .map(|meta| meta.len())
        .unwrap_or(0);
    let mut offset = resume_offset(part_len, 0);
    let mut request = client.get(url);
    if let Some(range) = range_header(offset) {
        request = request.header("Range", range);
    }
    let mut response = request.send().await.map_err(|err| err.to_string())?;
    if offset > 0 && response.status() == StatusCode::OK {
        // Server ignored Range: restart instead of appending a corrupt tail.
        offset = 0;
    }
    if offset > 0 && response.status() == StatusCode::RANGE_NOT_SATISFIABLE {
        let _ = tokio::fs::remove_file(&part).await;
        offset = 0;
        response = client
            .get(url)
            .send()
            .await
            .map_err(|err| err.to_string())?;
    }
    if !response.status().is_success() {
        return Err(format!("download HTTP {}", response.status().as_u16()));
    }
    let total = response
        .content_length()
        .map(|remaining| offset.saturating_add(remaining))
        .unwrap_or(0);
    // Async file I/O: a multi-GB download written with blocking std::fs
    // calls would starve the two Tokio worker threads (chat/PTY) for its
    // whole duration.
    let mut file = tokio::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(offset == 0)
        .open(&part)
        .await
        .map_err(|err| err.to_string())?;
    if offset > 0 {
        tokio::io::AsyncSeekExt::seek(&mut file, SeekFrom::Start(offset))
            .await
            .map_err(|err| err.to_string())?;
    }
    let mut done = offset;
    while let Some(chunk) = response.chunk().await.map_err(|err| err.to_string())? {
        tokio::io::AsyncWriteExt::write_all(&mut file, &chunk)
            .await
            .map_err(|err| err.to_string())?;
        done = done.saturating_add(chunk.len() as u64);
        progress(done, total);
    }
    tokio::io::AsyncWriteExt::flush(&mut file)
        .await
        .map_err(|err| err.to_string())?;
    drop(file);
    if total > 0 && done != total {
        return Err("Incomplete model. Retry to resume the download.".to_owned());
    }
    let digest = model_digest(url);
    let path = part.clone();
    let verified = tokio::task::spawn_blocking(move || verify_file(&path, digest))
        .await
        .map_err(|err| err.to_string())?;
    if let Err(err) = verified {
        let _ = tokio::fs::remove_file(&part).await;
        return Err(err);
    }
    tokio::fs::rename(&part, &dest)
        .await
        .map_err(|err| err.to_string())?;
    Ok(file_name)
}

/// Sibling `.part` path used while a model download is in flight.
pub fn part_path(models_dir: &Path, file_name: &str) -> PathBuf {
    models_dir.join(file_name).with_extension("gguf.part")
}

#[cfg(test)]
mod tests {
    use super::{
        hf_model_file, range_header, resume_offset, sanitize_model_name, scan_models,
        valid_hf_model_url, MODELS_GUEST_DIR,
    };
    use std::path::Path;

    #[test]
    fn guest_model_paths_live_under_the_models_dir() {
        assert_eq!(MODELS_GUEST_DIR, "/root/.mesa/models");
        assert_eq!(
            super::guest_model_path("a.gguf"),
            "/root/.mesa/models/a.gguf"
        );
        assert_eq!(
            super::models_host_dir(Path::new("/data/ubuntu")),
            Path::new("/data/ubuntu/root/.mesa/models")
        );
    }

    #[test]
    fn hf_url_validation_accepts_only_resolve_gguf_urls() {
        let good = concat!(
            "https://huggingface.co/Qwen/Qwen2.5-Coder-3B-Instruct-GGUF",
            "/resolve/main/qwen2.5-coder-3b-instruct-q4_k_m.gguf"
        );
        assert!(valid_hf_model_url(good));
        assert_eq!(
            hf_model_file(good).as_deref(),
            Some("qwen2.5-coder-3b-instruct-q4_k_m.gguf")
        );
        // Nested subdirectories, download query strings and fragments are
        // accepted; the returned name is the last path segment.
        let nested = "https://huggingface.co/o/r/resolve/main/IQ2_XS/model.gguf";
        assert!(valid_hf_model_url(nested));
        assert_eq!(hf_model_file(nested).as_deref(), Some("model.gguf"));
        let deep = "https://huggingface.co/o/r/resolve/main/a/b/c/model.gguf?download=true";
        assert_eq!(hf_model_file(deep).as_deref(), Some("model.gguf"));
        assert!(valid_hf_model_url(
            "https://huggingface.co/o/r/resolve/main/m.gguf#x"
        ));
        for bad in [
            "http://huggingface.co/o/r/resolve/main/m.gguf",
            "https://huggingface.co/o/r/resolve/main/m.bin",
            "https://huggingface.co/o/resolve/main/m.gguf",
            "https://huggingface.co/o/r/blob/main/m.gguf",
            "https://example.com/o/r/resolve/main/m.gguf",
            "https://huggingface.co.evil.example/o/r/resolve/main/m.gguf",
            "https://huggingface.co:443/o/r/resolve/main/m.gguf",
            "https://user@huggingface.co/o/r/resolve/main/m.gguf",
            "https://huggingface.co/o/r/resolve//m.gguf",
            "https://huggingface.co/o/r/resolve/main/",
            "https://huggingface.co/o/r/resolve/main/../m.gguf",
            "https://huggingface.co/o/../resolve/main/m.gguf",
            "https://huggingface.co/o/r/resolve/../m.gguf",
            "",
            "not a url",
        ] {
            assert!(!valid_hf_model_url(bad), "{bad}");
            assert_eq!(hf_model_file(bad), None, "{bad}");
        }
        // A pinned revision and uppercase host/extension still pass.
        assert!(valid_hf_model_url(
            "https://huggingface.co/o/r/resolve/v1.2/M.GGUF"
        ));
    }

    #[test]
    fn resume_offset_and_range_header_track_partial_bytes() {
        assert_eq!(resume_offset(0, 100), 0);
        assert_eq!(resume_offset(40, 100), 40);
        assert_eq!(resume_offset(100, 100), 0);
        assert_eq!(resume_offset(120, 100), 0);
        assert_eq!(resume_offset(40, 0), 40);
        assert_eq!(range_header(0), None);
        assert_eq!(range_header(40).as_deref(), Some("bytes=40-"));
    }

    #[test]
    fn both_vision_downloads_are_allowed_and_pinned() {
        for projector in [true, false] {
            let url = mesa_proto::reader_url(projector);
            let file = hf_model_file(&url).unwrap();
            assert_eq!(mesa_proto::is_vision_projector(&file), projector);
            let hash = super::model_digest(&url).unwrap();
            assert_eq!(hash.len(), 64);
            assert!(hash.bytes().all(|b| b.is_ascii_hexdigit()));
        }
    }

    #[test]
    fn model_names_are_sanitized_to_gguf_basenames() {
        assert_eq!(
            sanitize_model_name("/tmp/../evil.gguf").as_deref(),
            Some("evil.gguf")
        );
        assert_eq!(
            sanitize_model_name("my model (v2).gguf").as_deref(),
            Some("my_model__v2_.gguf")
        );
        assert_eq!(sanitize_model_name("model.bin"), None);
        assert_eq!(sanitize_model_name(".gguf"), None);
        assert_eq!(sanitize_model_name(""), None);
        assert_eq!(sanitize_model_name("..gguf"), None);
    }

    #[test]
    fn scan_lists_only_sanitized_gguf_files_sorted() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("b.gguf"), b"12345").unwrap();
        std::fs::write(dir.path().join("a.gguf"), b"12").unwrap();
        std::fs::write(dir.path().join("notes.txt"), b"x").unwrap();
        let models = scan_models(dir.path());
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].name, "a.gguf");
        assert_eq!(models[0].size_bytes, 2);
        assert_eq!(models[1].name, "b.gguf");
        assert_eq!(models[1].size_bytes, 5);
        assert!(scan_models(Path::new("/nonexistent-mesa-models")).is_empty());
    }

    #[test]
    fn part_path_appends_after_the_extension() {
        let part = super::part_path(Path::new("/m"), "a.gguf");
        assert_eq!(part.to_str().unwrap(), "/m/a.gguf.part");
    }

    #[test]
    fn invalid_import_keeps_the_existing_model() {
        let dir = tempfile::tempdir().unwrap();
        let staged = dir.path().join("staged");
        let current = dir.path().join("one.gguf");
        std::fs::write(&current, b"original").unwrap();
        std::fs::write(&staged, [0; 64]).unwrap();
        assert!(super::import_model(&staged, "one.gguf", dir.path()).is_err());
        assert_eq!(std::fs::read(current).unwrap(), b"original");
    }

    #[test]
    fn verify_checks_the_entire_file_including_the_header() {
        use sha2::{Digest, Sha256};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.gguf");
        let data = b"GGUF test data for checking resumed downloads";
        std::fs::write(&path, data).unwrap();
        let hash = format!("{:x}", Sha256::digest(data));
        assert!(super::verify_file(&path, Some(&hash)).is_ok());
        assert!(super::verify_file(&path, Some("wrong")).is_err());
    }

    #[test]
    fn import_moves_into_the_models_dir_and_removes_the_staging_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let source = dir.path().join("staged");
        std::fs::write(&source, b"GGUF example data for testing import").unwrap();
        let models = dir.path().join("models");
        let name = super::import_model(&source, "picked.gguf", &models).expect("import");
        assert_eq!(name, "picked.gguf");
        assert_eq!(
            std::fs::read(models.join("picked.gguf")).unwrap(),
            b"GGUF example data for testing import"
        );
        assert!(!source.exists());
        assert!(super::import_model(&source, "x.bin", &models).is_err());
    }
}
