//! Transcript-first video pipeline for `mesa-x` and `mesa-reddit`.
//!
//! Research turns rarely need raw MP4 or image files. This module extracts
//! spoken text from X and Reddit videos in three cascading tiers, deleting
//! any temporary audio extract immediately:
//! 1. Native HLS WebVTT subtitle tracks (`#EXT-X-MEDIA:TYPE=SUBTITLES`).
//! 2. On-device Whisper (`WhisperServerService`) over audio-only `ffmpeg` WAV.
//! 3. Fast cloud audio transcription via the user's configured Gemini or
//!    OpenAI key when no local Whisper model is installed yet.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use mesa_core::now_ms;
use reqwest::{Client, Url};
use serde_json::{json, Value};

use crate::shell::{build_exec_plan, GuestExec, LaunchOptions, ShellLauncher};
use crate::util::shell::shell_quote;
use crate::voice_server::WhisperServerService;

const MAX_CACHE_ENTRIES: usize = 48;
const MAX_PLAYLIST_BYTES: usize = 512 * 1024;
const MAX_VTT_SEGMENTS: usize = 40;
const MAX_AUDIO_SECONDS: u32 = 600;
const MAX_AUDIO_BYTES: usize = 12 * 1024 * 1024;
const FFMPEG_TIMEOUT: Duration = Duration::from_secs(45);
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);

/// Completed video transcript with provenance (`captions` | `whisper` | `gemini` | `openai`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptOutcome {
    pub source: String,
    pub text: String,
}

/// Paginated slice of a transcript, matching `youtube_transcript`'s contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptPage {
    pub total_chars: usize,
    pub offset_chars: usize,
    pub returned_chars: usize,
    pub next_offset_chars: usize,
    pub has_more: bool,
    pub transcript: String,
}

/// Shared runtime handles and in-memory transcript cache for `WebMcpService`.
#[derive(Default)]
pub struct TranscriptRuntime {
    data_dir: Mutex<Option<PathBuf>>,
    whisper_server: Mutex<Option<Arc<WhisperServerService>>>,
    launcher: Mutex<Option<ShellLauncher>>,
    gemini_key: Mutex<String>,
    openai_key: Mutex<String>,
    cache: Mutex<HashMap<String, TranscriptOutcome>>,
}

impl TranscriptRuntime {
    /// Attach daemon `data_dir` and managed `WhisperServerService` on boot.
    pub fn set_runtime(&self, data_dir: PathBuf, whisper_server: Arc<WhisperServerService>) {
        *self.data_dir.lock().unwrap_or_else(PoisonError::into_inner) = Some(data_dir);
        *self
            .whisper_server
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(whisper_server);
    }

    /// Mirror the active vroot launcher so guest `ffmpeg` and Whisper can run.
    pub fn set_launcher(&self, launcher: ShellLauncher) {
        *self.launcher.lock().unwrap_or_else(PoisonError::into_inner) = Some(launcher);
    }

    /// Snapshot `(data_dir, launcher)` when the Ubuntu guest is ready.
    pub fn guest_runtime(&self) -> Option<(PathBuf, ShellLauncher)> {
        let data_dir = self
            .data_dir
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()?;
        let launcher = self
            .launcher
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()?;
        Some((data_dir, launcher))
    }

    /// Mirror Gemini or OpenAI API keys for optional cloud audio fallback.
    pub fn set_api_key(&self, provider_id: &str, value: &str) {
        let clean = value.trim().to_owned();
        if provider_id == "gemini" {
            *self
                .gemini_key
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = clean;
        } else if provider_id == "openai" {
            *self
                .openai_key
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = clean;
        }
    }

    /// Transcribe an X or Reddit video via native captions, local Whisper, or API audio fallback.
    pub async fn transcribe_video(
        &self,
        mp4_url: &str,
        hls_url: &str,
    ) -> Result<TranscriptOutcome, String> {
        let mp4 = mp4_url.trim();
        let hls = hls_url.trim();
        let cache_key = if !hls.is_empty() { hls } else { mp4 };
        if cache_key.is_empty() {
            return Err("No downloadable video stream URL found for this post.".to_owned());
        }
        if let Some(hit) = self.cached(cache_key) {
            return Ok(hit);
        }
        let client = Client::builder()
            .timeout(HTTP_TIMEOUT)
            .no_proxy()
            .build()
            .map_err(|err| format!("transcript HTTP client failed: {err}"))?;

        // Tier 1: embedded HLS WebVTT captions (instant, 0 CPU, 0 API cost).
        if hls.starts_with("https://") {
            if let Ok(text) = fetch_hls_subtitles(&client, hls).await {
                if !text.trim().is_empty() {
                    let out = TranscriptOutcome {
                        source: "captions".to_owned(),
                        text,
                    };
                    self.store_cache(cache_key, out.clone());
                    return Ok(out);
                }
            }
        }

        // Choose best audio-bearing stream: Reddit `v.redd.it` MP4 fallback is video-only,
        // so prefer HLS there; X direct MP4 carries muxed audio and fetches fastest.
        let audio_src = pick_audio_source(mp4, hls)
            .ok_or_else(|| "Video stream URL must be HTTPS.".to_owned())?;

        let data_dir = self
            .data_dir
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let launcher = self
            .launcher
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let whisper_srv = self
            .whisper_server
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let gemini_key = self
            .gemini_key
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let openai_key = self
            .openai_key
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();

        let local_model = data_dir.as_deref().and_then(find_installed_whisper_model);
        let has_local = local_model.is_some() && whisper_srv.is_some();
        let has_cloud = !gemini_key.is_empty() || !openai_key.is_empty();

        if !has_local && !has_cloud {
            return Err(
                "No embedded captions found. Install a local Whisper model in Mesa Settings -> Voice (or add a Gemini/OpenAI API key) for automatic X/Reddit video transcripts."
                    .to_owned(),
            );
        }
        let (Some(data_dir), Some(launcher)) = (data_dir, launcher) else {
            return Err("Ubuntu guest is not ready to extract video audio yet.".to_owned());
        };

        // Tier 2: on-device Whisper over 16 kHz mono WAV extracted by guest `ffmpeg`.
        if let (Some(model_guest_path), Some(whisper)) = (local_model, whisper_srv) {
            if let Ok(wav) = extract_audio_bytes(&launcher, &data_dir, audio_src, true).await {
                if let Ok(text) = whisper
                    .transcribe_wav(&launcher, &model_guest_path, wav)
                    .await
                {
                    let clean = text.trim().to_owned();
                    if !clean.is_empty() {
                        let out = TranscriptOutcome {
                            source: "whisper".to_owned(),
                            text: clean,
                        };
                        self.store_cache(cache_key, out.clone());
                        return Ok(out);
                    }
                }
            }
        }

        // Tier 3: tiny audio-only MP3 to Gemini Flash or OpenAI audio transcription.
        if has_cloud {
            let mp3 = extract_audio_bytes(&launcher, &data_dir, audio_src, false).await?;
            if !gemini_key.is_empty() {
                match transcribe_with_gemini(&client, &gemini_key, &mp3).await {
                    Ok(text) if !text.trim().is_empty() => {
                        let out = TranscriptOutcome {
                            source: "gemini".to_owned(),
                            text: text.trim().to_owned(),
                        };
                        self.store_cache(cache_key, out.clone());
                        return Ok(out);
                    }
                    Ok(_) => {}
                    Err(err) if openai_key.is_empty() => return Err(err),
                    Err(err) => log::warn!("Gemini video transcription fallback failed: {err}"),
                }
            }
            if !openai_key.is_empty() {
                let text = transcribe_with_openai(&client, &openai_key, &mp3).await?;
                let clean = text.trim().to_owned();
                if !clean.is_empty() {
                    let out = TranscriptOutcome {
                        source: "openai".to_owned(),
                        text: clean,
                    };
                    self.store_cache(cache_key, out.clone());
                    return Ok(out);
                }
            }
        }

        Err("Video contained no recognizable speech or captions.".to_owned())
    }

    fn cached(&self, key: &str) -> Option<TranscriptOutcome> {
        self.cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(key)
            .cloned()
    }

    fn store_cache(&self, key: &str, value: TranscriptOutcome) {
        let mut guard = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.len() >= MAX_CACHE_ENTRIES {
            guard.clear();
        }
        guard.insert(key.to_owned(), value);
    }
}

/// Paginate a transcript cleanly on newline boundaries (UTF-8 char-safe).
pub fn paginate_transcript(text: &str, offset_chars: usize, max_chars: usize) -> TranscriptPage {
    let chars: Vec<char> = text.chars().collect();
    let total = chars.len();
    let start = offset_chars.min(total);
    let cap = max_chars.clamp(1_000, 60_000);
    let mut end = (start.saturating_add(cap)).min(total);
    if end < total {
        if let Some(rel) = chars[start..end].iter().rposition(|&ch| ch == '\n') {
            if rel > 200 {
                end = start + rel;
            }
        }
    }
    let slice: String = chars[start..end].iter().collect();
    let has_more = end < total;
    let next_offset = if has_more {
        if chars.get(end) == Some(&'\n') {
            end + 1
        } else {
            end
        }
    } else {
        total
    };
    TranscriptPage {
        total_chars: total,
        offset_chars: start,
        returned_chars: slice.chars().count(),
        next_offset_chars: next_offset,
        has_more,
        transcript: slice,
    }
}

fn pick_audio_source<'a>(mp4: &'a str, hls: &'a str) -> Option<&'a str> {
    let is_reddit = mp4.contains("v.redd.it") || hls.contains("v.redd.it");
    if is_reddit {
        if hls.starts_with("https://") {
            return Some(hls);
        }
        if mp4.starts_with("https://") {
            return Some(mp4);
        }
        None
    } else if mp4.starts_with("https://") {
        Some(mp4)
    } else if hls.starts_with("https://") {
        Some(hls)
    } else {
        None
    }
}

fn find_installed_whisper_model(data_dir: &Path) -> Option<String> {
    let rootfs = crate::ubuntu::ubuntu_rootfs_dir(data_dir);
    let host_dir = rootfs.join("root/.local/share/whisper");
    let entries = std::fs::read_dir(&host_dir).ok()?;
    let mut files: Vec<String> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let ok = entry.path().is_file() && name.ends_with(".bin");
            ok.then_some(name)
        })
        .collect();
    if files.is_empty() {
        return None;
    }
    files.sort();
    let preferred = [
        "ggml-base.bin",
        "ggml-small-q5_1.bin",
        "ggml-small.bin",
        "ggml-large-v3-turbo-q5_0.bin",
        "ggml-tiny.en.bin",
        "ggml-tiny.bin",
    ];
    for name in preferred {
        if files.iter().any(|f| f == name) {
            return Some(format!("/root/.local/share/whisper/{name}"));
        }
    }
    Some(format!("/root/.local/share/whisper/{}", files[0]))
}

async fn extract_audio_bytes(
    launcher: &ShellLauncher,
    data_dir: &Path,
    url: &str,
    as_wav: bool,
) -> Result<Vec<u8>, String> {
    let ext = if as_wav { "wav" } else { "mp3" };
    let stem = format!("wmcp-audio-{}-{ext}", now_ms());
    let rel = format!(".mesa/tmp/{stem}.{ext}");
    let workspace = data_dir.join("workspace");
    let host_out = workspace.join(&rel);
    if let Some(parent) = host_out.parent() {
        let _ = tokio::fs::create_dir_all(parent).await;
    }
    let guest_out = format!("/workspace/{rel}");
    let codec_flags = if as_wav {
        "-ac 1 -ar 16000 -f wav"
    } else {
        "-ac 1 -ar 16000 -b:a 32k -f mp3"
    };
    let script = format!(
        "command -v ffmpeg >/dev/null 2>&1 || {{ echo MESA_NO_FFMPEG; exit 127; }}; \
         ffmpeg -y -nostdin -loglevel error -t {MAX_AUDIO_SECONDS} -i {} -vn {codec_flags} {}",
        shell_quote(url),
        shell_quote(&guest_out),
    );
    let options = LaunchOptions {
        cols: 80,
        rows: 24,
        workspace: Some(workspace),
        guest_cwd: Some("/workspace".to_owned()),
        exec: Some(GuestExec {
            script,
            args: Vec::new(),
        }),
        extra_env: Vec::new(),
    };
    let plan = build_exec_plan(launcher, &options)
        .map_err(|err| format!("could not launch guest ffmpeg: {err}"))?;
    let mut cmd = plan.into_tokio_command(&[]);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = tokio::time::timeout(FFMPEG_TIMEOUT, cmd.output())
        .await
        .map_err(|_| "Video audio extraction timed out".to_owned())?
        .map_err(|err| format!("ffmpeg launch failed: {err}"))?;

    let bytes = tokio::fs::read(&host_out).await.ok();
    let _ = tokio::fs::remove_file(&host_out).await;

    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    if combined.contains("MESA_NO_FFMPEG") {
        return Err("ffmpeg is not installed in Mesa's Ubuntu guest.".to_owned());
    }
    let Some(bytes) = bytes.filter(|b| !b.is_empty()) else {
        let detail = combined.trim();
        return Err(if detail.is_empty() {
            "Video has no extractable audio track.".to_owned()
        } else {
            format!("Audio extraction failed: {detail}")
        });
    };
    if bytes.len() > MAX_AUDIO_BYTES {
        return Err("Extracted audio exceeded 12 MB transcription limit.".to_owned());
    }
    Ok(bytes)
}

async fn transcribe_with_gemini(
    client: &Client,
    api_key: &str,
    mp3_bytes: &[u8],
) -> Result<String, String> {
    let encoded = STANDARD.encode(mp3_bytes);
    let body = json!({
        "contents": [{
            "parts": [
                {
                    "text": "Transcribe the spoken speech in this audio accurately. Return only the transcript text, with no intro or markdown."
                },
                {
                    "inline_data": {
                        "mime_type": "audio/mpeg",
                        "data": encoded,
                    }
                }
            ]
        }]
    });
    let mut last_err = String::from("Gemini audio transcription failed");
    for model in [
        "gemini-3.5-flash-lite",
        "gemini-2.5-flash",
        "gemini-2.0-flash",
    ] {
        let url = format!(
            "https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent"
        );
        let res = match client
            .post(&url)
            .header("x-goog-api-key", api_key)
            .json(&body)
            .send()
            .await
        {
            Ok(res) => res,
            Err(err) => {
                last_err = format!("Gemini audio ({model}) request failed: {err}");
                continue;
            }
        };
        let status = res.status();
        let val: Value = match res.json().await {
            Ok(val) => val,
            Err(err) => {
                last_err = format!("Gemini audio ({model}) invalid JSON: {err}");
                continue;
            }
        };
        if !status.is_success() {
            let code = status.as_u16();
            let detail = val
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("");
            last_err = if detail.is_empty() {
                format!("Gemini audio ({model}) HTTP {code}")
            } else {
                format!("Gemini audio ({model}) HTTP {code}: {detail}")
            };
            // Retry next model on 404/400 (model deprecated or unavailable).
            if code == 404 || code == 400 {
                continue;
            }
            return Err(last_err);
        }
        let parts = val
            .get("candidates")
            .and_then(|c| c.get(0))
            .and_then(|c| c.get("content"))
            .and_then(|c| c.get("parts"))
            .and_then(Value::as_array);
        let text = parts
            .map(|arr| {
                arr.iter()
                    .filter_map(|p| p.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
        return Ok(text);
    }
    Err(last_err)
}

async fn transcribe_with_openai(
    client: &Client,
    api_key: &str,
    mp3_bytes: &[u8],
) -> Result<String, String> {
    let boundary = format!("----MesaAudioTranscribe{}", now_ms());
    let mut body = Vec::with_capacity(mp3_bytes.len() + 512);
    body.extend_from_slice(
        format!(
            "--{boundary}\r\n\
             Content-Disposition: form-data; name=\"model\"\r\n\r\n\
             gpt-4o-mini-transcribe\r\n\
             --{boundary}\r\n\
             Content-Disposition: form-data; name=\"response_format\"\r\n\r\n\
             text\r\n\
             --{boundary}\r\n\
             Content-Disposition: form-data; name=\"file\"; filename=\"audio.mp3\"\r\n\
             Content-Type: audio/mpeg\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(mp3_bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let content_type = format!("multipart/form-data; boundary={boundary}");
    let res = client
        .post("https://api.openai.com/v1/audio/transcriptions")
        .header("authorization", format!("Bearer {api_key}"))
        .header("content-type", content_type)
        .body(body)
        .send()
        .await
        .map_err(|err| format!("OpenAI audio request failed: {err}"))?;
    let status = res.status();
    let text = res
        .text()
        .await
        .map_err(|err| format!("OpenAI audio read failed: {err}"))?;
    if !status.is_success() {
        let code = status.as_u16();
        return Err(format!("OpenAI audio HTTP {code}"));
    }
    Ok(text)
}

async fn fetch_hls_subtitles(client: &Client, hls_url: &str) -> Result<String, String> {
    let master = fetch_small_text(client, hls_url).await?;
    let sub_uri = extract_hls_subtitle_uri(&master)
        .ok_or_else(|| "no subtitle track in HLS playlist".to_owned())?;
    let sub_url = resolve_url(hls_url, &sub_uri)?;
    let sub_body = fetch_small_text(client, &sub_url).await?;
    if sub_body.trim_start().starts_with("WEBVTT") {
        return Ok(parse_vtt_cues(&sub_body));
    }
    let mut cues: Vec<String> = Vec::new();
    let mut seg_count = 0usize;
    for line in sub_body.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if seg_count >= MAX_VTT_SEGMENTS {
            break;
        }
        seg_count += 1;
        if let Ok(seg_url) = resolve_url(&sub_url, trimmed) {
            if let Ok(vtt) = fetch_small_text(client, &seg_url).await {
                let parsed = parse_vtt_cues(&vtt);
                if !parsed.is_empty() {
                    cues.push(parsed);
                }
            }
        }
    }
    Ok(cues.join("\n"))
}

async fn fetch_small_text(client: &Client, url: &str) -> Result<String, String> {
    if !url.starts_with("https://") {
        return Err("non-HTTPS subtitle URL".to_owned());
    }
    let mut res = client
        .get(url)
        .send()
        .await
        .map_err(|err| format!("subtitle fetch failed: {err}"))?;
    if !res.status().is_success() {
        let code = res.status().as_u16();
        return Err(format!("subtitle HTTP {code}"));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = res
        .chunk()
        .await
        .map_err(|err| format!("subtitle read failed: {err}"))?
    {
        if bytes.len() + chunk.len() > MAX_PLAYLIST_BYTES {
            break;
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn resolve_url(base: &str, rel: &str) -> Result<String, String> {
    let base_url = Url::parse(base).map_err(|err| err.to_string())?;
    let joined = base_url.join(rel).map_err(|err| err.to_string())?;
    Ok(joined.into())
}

/// Extract preferred `TYPE=SUBTITLES` URI from an HLS master playlist.
pub fn extract_hls_subtitle_uri(playlist: &str) -> Option<String> {
    let mut fallback: Option<String> = None;
    for line in playlist.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with("#EXT-X-MEDIA:") || !trimmed.contains("TYPE=SUBTITLES") {
            continue;
        }
        let Some(uri) = extract_quoted_attr(trimmed, "URI=") else {
            continue;
        };
        let is_en = trimmed.contains("LANGUAGE=\"en") || trimmed.contains("DEFAULT=YES");
        if is_en {
            return Some(uri);
        }
        if fallback.is_none() {
            fallback = Some(uri);
        }
    }
    fallback
}

fn extract_quoted_attr(line: &str, prefix: &str) -> Option<String> {
    let start = line.find(prefix)? + prefix.len();
    let rest = line.get(start..)?;
    let quoted = rest.strip_prefix('"')?;
    let end = quoted.find('"')?;
    let value = &quoted[..end];
    (!value.trim().is_empty()).then(|| value.trim().to_owned())
}

/// Parse WebVTT cues into deduplicated `[mm:ss] text` lines.
pub fn parse_vtt_cues(vtt: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut current_time: Option<String> = None;
    let mut buf: Vec<String> = Vec::new();
    let flush = |time: &mut Option<String>, buf: &mut Vec<String>, out: &mut Vec<String>| {
        let Some(stamp) = time.take() else {
            buf.clear();
            return;
        };
        let text = strip_vtt_tags(&buf.join(" "));
        buf.clear();
        if text.is_empty() {
            return;
        }
        let line = format!("[{stamp}] {text}");
        if out.last().map(String::as_str) != Some(line.as_str()) {
            out.push(line);
        }
    };
    for raw in vtt.lines() {
        let line = raw.trim();
        if line.is_empty() {
            flush(&mut current_time, &mut buf, &mut out);
            continue;
        }
        if line.contains("-->") {
            flush(&mut current_time, &mut buf, &mut out);
            let start = line.split("-->").next().unwrap_or("").trim();
            current_time = Some(short_vtt_time(start));
            continue;
        }
        if current_time.is_some() {
            buf.push(line.to_owned());
        }
    }
    flush(&mut current_time, &mut buf, &mut out);
    out.join("\n")
}

fn short_vtt_time(raw: &str) -> String {
    let base = raw.split('.').next().unwrap_or(raw).trim();
    if let Some(rest) = base.strip_prefix("00:") {
        rest.to_owned()
    } else {
        base.to_owned()
    }
}

fn strip_vtt_tags(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_tag = false;
    for ch in raw.chars() {
        if ch == '<' {
            in_tag = true;
        } else if ch == '>' {
            in_tag = false;
        } else if !in_tag {
            out.push(ch);
        }
    }
    out.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hls_subtitles_and_vtt_parse_cleanly() {
        let m3u8 = "#EXTM3U\n\
            #EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"subs\",NAME=\"Spanish\",LANGUAGE=\"es\",URI=\"es.m3u8\"\n\
            #EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"subs\",NAME=\"English\",LANGUAGE=\"en\",DEFAULT=YES,URI=\"en/subs.m3u8\"\n";
        assert_eq!(
            extract_hls_subtitle_uri(m3u8).as_deref(),
            Some("en/subs.m3u8")
        );

        let vtt = "WEBVTT\n\n\
            00:00:01.200 --> 00:00:03.500\n\
            <c>Hello &amp; welcome</c>\n\n\
            00:00:04.000 --> 00:00:06.100\n\
            T3 Code is fast.\n";
        assert_eq!(
            parse_vtt_cues(vtt),
            "[00:01] Hello & welcome\n[00:04] T3 Code is fast."
        );
    }

    #[test]
    fn pagination_snaps_to_line_boundaries() {
        let lines = (0..50)
            .map(|i| format!("[00:{i:02}] spoken line number {i} with research detail"))
            .collect::<Vec<_>>()
            .join("\n");
        let page1 = paginate_transcript(&lines, 0, 1_000);
        assert!(page1.has_more);
        assert!(!page1.transcript.ends_with('\n'));
        let page2 = paginate_transcript(&lines, page1.next_offset_chars, 1_000);
        assert!(page2.transcript.starts_with("[00:"));
    }
}
