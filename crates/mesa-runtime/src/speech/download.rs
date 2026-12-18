//! Restricted HTTPS download of the speech model.
//!
//! Only the pinned model URL is ever fetched. The client sends no credentials,
//! no proxy and no identifying headers, and it follows redirects only to
//! Hugging Face hosts over https. A partial file (`<model>.part`) is resumed
//! with a `Range` request when the server honours it. The whole file is
//! verified against the pinned size and SHA-256 before it is renamed into place,
//! so a damaged download can never be installed.

use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::header::RANGE;
use reqwest::{redirect, Client, Response, StatusCode};
use tokio::fs::{self, OpenOptions};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

/// The message for a failed write, which is almost always a full disk.
const WRITE_FAILED: &str = "Could not write the speech model. Check free storage.";

/// Attempts for transient failures (network drops, timeouts, 5xx and 429).
pub const MAX_ATTEMPTS: u32 = 3;
const RETRY_DELAYS: [Duration; 2] = [Duration::from_secs(1), Duration::from_millis(2500)];
const MAX_REDIRECTS: usize = 5;
/// Progress is reported at most once per this many bytes, to bound the frames.
const PROGRESS_STEP: u64 = 1024 * 1024;

/// How a fetch ended without installing anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchError {
    /// The person cancelled. The partial file is kept for the next install.
    Cancelled,
    /// The fetch failed. The message is one plain line for the UI.
    Failed(String),
}

/// The outcome of one HTTP attempt.
#[derive(Debug, PartialEq, Eq)]
enum Attempt {
    Cancelled,
    /// Transient: try again after a pause.
    Retry(String),
    /// Permanent for this URL: do not retry.
    Fatal(String),
}

/// Whether a redirect target host may serve the model.
pub fn host_allowed(host: &str) -> bool {
    host == "huggingface.co"
        || host.ends_with(".huggingface.co")
        || host == "hf.co"
        || host.ends_with(".hf.co")
}

/// Only the pinned URL is fetched. Tests may also use a loopback server.
fn url_allowed(url: &str) -> bool {
    if cfg!(test) && url.starts_with("http://127.0.0.1:") {
        return true;
    }
    url == super::WHISPER_MODEL_URL
}

/// A client with no proxy, no credentials and a bounded redirect chain. Any
/// redirect to a host outside the allowlist, or to plain http, stops the download.
pub fn client() -> Result<Client, String> {
    let policy = redirect::Policy::custom(|attempt| {
        let target = attempt.url();
        let allowed = target.scheme() == "https" && target.host_str().is_some_and(host_allowed);
        if attempt.previous().len() >= MAX_REDIRECTS {
            attempt.error("too many redirects")
        } else if !allowed {
            attempt.stop()
        } else {
            attempt.follow()
        }
    });
    Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_secs(20))
        .redirect(policy)
        .user_agent("mesa-speech-setup")
        .build()
        .map_err(|_| "Could not start the download.".to_owned())
}

/// The partial file next to `dest`: `<dest>.part`.
pub fn part_path(dest: &Path) -> PathBuf {
    let mut name = dest.as_os_str().to_owned();
    name.push(".part");
    PathBuf::from(name)
}

/// Download `url` to `dest` and install it only when the size and SHA-256 match.
/// `progress(done, total)` is called with bytes on disk. Nothing is written to
/// `dest` until the verified file is renamed into place.
pub async fn fetch_verified<F>(
    client: &Client,
    url: &str,
    dest: &Path,
    expected_len: u64,
    expected_sha256: &str,
    cancel: &CancellationToken,
    mut progress: F,
) -> Result<(), FetchError>
where
    F: FnMut(u64, u64) + Send,
{
    if !url_allowed(url) {
        return Err(FetchError::Failed(
            "The speech model address is not allowed.".to_owned(),
        ));
    }
    let part = part_path(dest);
    let mut attempt = 0_u32;
    loop {
        attempt += 1;
        match fetch_once(client, url, &part, expected_len, cancel, &mut progress).await {
            Ok(()) => break,
            Err(Attempt::Cancelled) => return Err(FetchError::Cancelled),
            Err(Attempt::Fatal(message)) => return Err(FetchError::Failed(message)),
            Err(Attempt::Retry(message)) => {
                if attempt >= MAX_ATTEMPTS {
                    return Err(FetchError::Failed(format!(
                        "{message} Press Retry to continue."
                    )));
                }
                let delay = RETRY_DELAYS[(attempt - 1) as usize];
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => return Err(FetchError::Cancelled),
                    () = tokio::time::sleep(delay) => {}
                }
            }
        }
    }
    if let Err(message) = verify(&part, expected_len, expected_sha256.to_owned()).await {
        // A file that does not match the pin is never resumed: discard it.
        let _ = fs::remove_file(&part).await;
        return Err(FetchError::Failed(message));
    }
    fs::rename(&part, dest)
        .await
        .map_err(|_| FetchError::Failed("Could not install the speech model.".to_owned()))
}

/// Check the size and SHA-256 of a complete download, off the async threads.
async fn verify(part: &Path, expected_len: u64, expected_sha256: String) -> Result<(), String> {
    let part = part.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let len = std::fs::metadata(&part).map(|meta| meta.len()).unwrap_or(0);
        if len != expected_len {
            return Err("The download was the wrong size. Press Retry.".to_owned());
        }
        crate::ubuntu::verify_sha256(&part, &expected_sha256).map_err(|_| {
            "The download did not match the pinned speech model. It was discarded.".to_owned()
        })
    })
    .await
    .unwrap_or_else(|_| Err("The download could not be checked.".to_owned()))
}

/// One attempt. Resumes `part` with a Range request, restarts when the server
/// ignores the range, and returns `Ok` only when `part` holds every byte.
async fn fetch_once<F>(
    client: &Client,
    url: &str,
    part: &Path,
    expected_len: u64,
    cancel: &CancellationToken,
    progress: &mut F,
) -> Result<(), Attempt>
where
    F: FnMut(u64, u64),
{
    let mut from = match fs::metadata(part).await {
        Ok(meta) => meta.len(),
        Err(_) => 0,
    };
    if from > expected_len {
        // Longer than the pin: it cannot be a prefix of the model.
        let _ = fs::remove_file(part).await;
        from = 0;
    }
    if from == expected_len {
        progress(from, expected_len);
        return Ok(());
    }
    let mut request = client.get(url);
    if from > 0 {
        request = request.header(RANGE, format!("bytes={from}-"));
    }
    let mut response: Response = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(Attempt::Cancelled),
        result = request.send() => result.map_err(|err| classify(&err))?,
    };
    let status = response.status();
    if status == StatusCode::RANGE_NOT_SATISFIABLE {
        let _ = fs::remove_file(part).await;
        return Err(Attempt::Retry("The partial download was reset.".to_owned()));
    }
    if !status.is_success() {
        return Err(status_failure(status));
    }
    let resumed = from > 0 && status == StatusCode::PARTIAL_CONTENT;
    if from > 0 && !resumed {
        // The server ignored the range, so the whole file follows: start over.
        from = 0;
    }
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(!resumed)
        .open(part)
        .await
        .map_err(|_| Attempt::Fatal("Could not write the speech model file.".to_owned()))?;
    if resumed {
        file.seek(std::io::SeekFrom::Start(from))
            .await
            .map_err(|_| Attempt::Fatal("Could not write the speech model file.".to_owned()))?;
    }
    let mut done = from;
    let mut reported = from;
    progress(done, expected_len);
    loop {
        let chunk = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                let _ = file.flush().await;
                return Err(Attempt::Cancelled);
            }
            chunk = response.chunk() => chunk,
        };
        match chunk {
            Ok(Some(bytes)) => {
                file.write_all(&bytes)
                    .await
                    .map_err(|_| Attempt::Fatal(WRITE_FAILED.to_owned()))?;
                done = done.saturating_add(u64::try_from(bytes.len()).unwrap_or(u64::MAX));
                if done.saturating_sub(reported) >= PROGRESS_STEP {
                    progress(done, expected_len);
                    reported = done;
                }
            }
            Ok(None) => break,
            Err(_) => {
                let _ = file.flush().await;
                return Err(Attempt::Retry(
                    "The connection dropped during the download.".to_owned(),
                ));
            }
        }
    }
    file.flush()
        .await
        .map_err(|_| Attempt::Fatal(WRITE_FAILED.to_owned()))?;
    file.sync_all()
        .await
        .map_err(|_| Attempt::Fatal(WRITE_FAILED.to_owned()))?;
    progress(done, expected_len);
    if done < expected_len {
        return Err(Attempt::Retry(
            "The download stopped before the end.".to_owned(),
        ));
    }
    Ok(())
}

/// Map a transport error. A redirect the policy refused is permanent.
fn classify(err: &reqwest::Error) -> Attempt {
    if err.is_redirect() {
        Attempt::Fatal("The download was sent to an address Mesa does not allow.".to_owned())
    } else {
        Attempt::Retry("The network dropped before the download started.".to_owned())
    }
}

/// Map a non-success status. Server errors and rate limits are transient.
fn status_failure(status: StatusCode) -> Attempt {
    if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS {
        Attempt::Retry(format!("The server is busy (HTTP {}).", status.as_u16()))
    } else {
        Attempt::Fatal(format!(
            "The download was refused (HTTP {}).",
            status.as_u16()
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    use sha2::{Digest, Sha256};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio_util::sync::CancellationToken;

    use super::{client, fetch_verified, host_allowed, part_path, FetchError};

    fn sha_hex(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }

    /// What the loopback server does with each request.
    #[derive(Clone)]
    struct Script {
        body: Vec<u8>,
        honor_range: bool,
        /// The first N requests get `503` instead of the body.
        busy_first: u32,
        /// Answer every request with this status instead of the body.
        refuse: Option<u16>,
    }

    /// A raw HTTP/1.1 response: the status line, the extra headers, then the body.
    fn response(status: &str, extra: &str, body: &[u8]) -> Vec<u8> {
        let mut bytes = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        bytes.extend_from_slice(body);
        bytes
    }

    /// Serve `script` on 127.0.0.1 and return the URL and the request heads seen.
    async fn serve(script: Script) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/ggml-base.bin", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            let mut busy_left = script.busy_first;
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let mut head = Vec::new();
                let mut byte = [0_u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    if socket.read_exact(&mut byte).await.is_err() {
                        break;
                    }
                    head.push(byte[0]);
                }
                // HTTP header names are case-insensitive; reqwest sends them lowercase.
                let text = String::from_utf8_lossy(&head).to_ascii_lowercase();
                log.lock().unwrap().push(text.clone());
                let range = text
                    .lines()
                    .find_map(|line| line.strip_prefix("range: bytes="))
                    .and_then(|rest| rest.strip_suffix('-'))
                    .and_then(|start| start.trim().parse::<usize>().ok());
                let reply = if let Some(code) = script.refuse {
                    response(&format!("{code} Nope"), "", &[])
                } else if busy_left > 0 {
                    busy_left -= 1;
                    response("503 Busy", "", &[])
                } else {
                    let total = script.body.len();
                    match range {
                        Some(start) if script.honor_range && start < total => {
                            let extra =
                                format!("Content-Range: bytes {start}-{}/{total}\r\n", total - 1);
                            response("206 Partial Content", &extra, &script.body[start..])
                        }
                        _ => response("200 OK", "", &script.body),
                    }
                };
                let _ = socket.write_all(&reply).await;
                let _ = socket.shutdown().await;
            }
        });
        (url, seen)
    }

    fn body() -> Vec<u8> {
        (0..20_000_u32).map(|n| (n % 251) as u8).collect()
    }

    async fn run(
        url: &str,
        dest: &Path,
        bytes: &[u8],
        cancel: &CancellationToken,
    ) -> Result<(), FetchError> {
        let http = client().unwrap();
        fetch_verified(
            &http,
            url,
            dest,
            bytes.len() as u64,
            &sha_hex(bytes),
            cancel,
            |_, _| {},
        )
        .await
    }

    #[test]
    fn only_hugging_face_hosts_are_allowed_for_redirects() {
        assert!(host_allowed("huggingface.co"));
        assert!(host_allowed("cdn-lfs.hf.co"));
        assert!(host_allowed("us.aws.cdn.hf.co"));
        assert!(!host_allowed("hf.co.evil.example"));
        assert!(!host_allowed("evil.example"));
        assert!(!host_allowed("nothuggingface.co"));
    }

    #[tokio::test]
    async fn a_fresh_download_is_verified_then_renamed_into_place() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("ggml-base.bin");
        let bytes = body();
        let (url, _) = serve(Script {
            body: bytes.clone(),
            honor_range: true,
            busy_first: 0,
            refuse: None,
        })
        .await;
        run(&url, &dest, &bytes, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), bytes);
        assert!(!part_path(&dest).exists());
    }

    #[tokio::test]
    async fn a_partial_file_resumes_with_a_range_request() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("ggml-base.bin");
        let bytes = body();
        std::fs::write(part_path(&dest), &bytes[..7_000]).unwrap();
        let (url, seen) = serve(Script {
            body: bytes.clone(),
            honor_range: true,
            busy_first: 0,
            refuse: None,
        })
        .await;
        run(&url, &dest, &bytes, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), bytes);
        let heads = seen.lock().unwrap().clone();
        assert!(heads.iter().any(|head| head.contains("range: bytes=7000-")));
    }

    #[tokio::test]
    async fn a_server_that_ignores_the_range_restarts_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("ggml-base.bin");
        let bytes = body();
        std::fs::write(part_path(&dest), vec![9_u8; 1_000]).unwrap();
        let (url, _) = serve(Script {
            body: bytes.clone(),
            honor_range: false,
            busy_first: 0,
            refuse: None,
        })
        .await;
        run(&url, &dest, &bytes, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), bytes);
    }

    #[tokio::test]
    async fn a_corrupt_complete_partial_is_discarded_and_never_installed() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("ggml-base.bin");
        let bytes = body();
        let mut corrupt = bytes.clone();
        corrupt[10] ^= 0xff;
        std::fs::write(part_path(&dest), &corrupt).unwrap();
        let (url, _) = serve(Script {
            body: bytes.clone(),
            honor_range: true,
            busy_first: 0,
            refuse: None,
        })
        .await;
        let err = run(&url, &dest, &bytes, &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(err, FetchError::Failed(ref m) if m.contains("did not match")));
        assert!(!dest.exists());
        assert!(!part_path(&dest).exists(), "the bad partial is removed");
    }

    #[tokio::test]
    async fn a_busy_server_is_retried_then_succeeds() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("ggml-base.bin");
        let bytes = body();
        let (url, seen) = serve(Script {
            body: bytes.clone(),
            honor_range: true,
            busy_first: 1,
            refuse: None,
        })
        .await;
        run(&url, &dest, &bytes, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(
            seen.lock().unwrap().len(),
            2,
            "one busy answer, one success"
        );
    }

    #[tokio::test]
    async fn a_refused_download_is_not_retried() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("ggml-base.bin");
        let bytes = body();
        let (url, seen) = serve(Script {
            body: bytes.clone(),
            honor_range: true,
            busy_first: 0,
            refuse: Some(404),
        })
        .await;
        let err = run(&url, &dest, &bytes, &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(err, FetchError::Failed(ref m) if m.contains("HTTP 404")));
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn cancelling_keeps_the_partial_file_for_the_next_install() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("ggml-base.bin");
        let bytes = body();
        std::fs::write(part_path(&dest), &bytes[..500]).unwrap();
        let cancel = CancellationToken::new();
        cancel.cancel();
        let (url, _) = serve(Script {
            body: bytes.clone(),
            honor_range: true,
            busy_first: 0,
            refuse: None,
        })
        .await;
        let err = run(&url, &dest, &bytes, &cancel).await.unwrap_err();
        assert_eq!(err, FetchError::Cancelled);
        assert_eq!(std::fs::read(part_path(&dest)).unwrap(), &bytes[..500]);
        assert!(!dest.exists());
    }

    #[tokio::test]
    async fn an_address_outside_the_pin_is_refused_before_any_request() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("ggml-base.bin");
        let http = client().unwrap();
        let err = fetch_verified(
            &http,
            "https://example.com/ggml-base.bin",
            &dest,
            4,
            &sha_hex(b"abcd"),
            &CancellationToken::new(),
            |_, _| {},
        )
        .await
        .unwrap_err();
        assert!(matches!(err, FetchError::Failed(ref m) if m.contains("not allowed")));
        assert!(!dest.exists());
    }
}
