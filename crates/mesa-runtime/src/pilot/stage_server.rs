//! Single-use loopback staging socket for fast APK uploads to `rish`.
//!
//! The persistent runner binds a `tokio::net::TcpListener` on the loopback
//! address with an ephemeral port, hands the port (plus a one-time token)
//! to a device-side `nc` as `uid=2000`, and streams the APK bytes to that
//! one connection. This is a **staging socket only** — it is not a UI
//! transport (the `WebMessagePort`-only transport rule still holds, see
//! `ARCHITECTURE.md`) and it closes as soon as the single transfer lands.
//! A peer that presents the wrong token is dropped and the server keeps
//! waiting until its deadline; there is no HTTP framing on this socket.

use std::fs::File;
use std::io::Read;
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

/// How long the staging server waits for its one correct-token connection.
pub const STAGE_ACCEPT_TIMEOUT: Duration = Duration::from_secs(30);
/// Bytes written per socket write while streaming an APK.
const STREAM_CHUNK_BYTES: usize = 64 * 1024;
/// Cap on the token line; a valid token line is 33 bytes (`<32 hex>\n`).
const MAX_TOKEN_LINE_BYTES: usize = 64;

static TOKEN_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Lowercase hex encoding of `bytes` (two chars per byte).
fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Fallback token when `/dev/urandom` cannot be read: the first 16 bytes
/// of a SHA-256 over the wall-clock nanos, the process id and a
/// process-wide counter. The workspace carries no `rand`/`uuid` crate, so
/// the OS CSPRNG (`/dev/urandom`, present on Linux and Android) is the
/// primary source and this fallback only ever fires on a broken host.
fn fallback_token() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| (d.as_secs(), d.subsec_nanos()))
        .unwrap_or((0, 0));
    let counter = TOKEN_COUNTER.fetch_add(1, Ordering::Relaxed);
    let seed = format!("{}:{}:{}:{}", nanos.0, nanos.1, std::process::id(), counter);
    hex_encode(&Sha256::digest(seed.as_bytes())[..16])
}

/// Fresh one-time staging token: 32 lowercase hex chars from the OS CSPRNG.
pub fn new_stage_token() -> String {
    let mut bytes = [0_u8; 16];
    if let Ok(mut file) = File::open("/dev/urandom") {
        if file.read_exact(&mut bytes).is_ok() {
            return hex_encode(&bytes);
        }
    }
    fallback_token()
}

/// Hex SHA-256 of `bytes`, matching device-side `sha256sum` output.
pub fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Parse `stat -c %s` + `sha256sum` output into `(size, sha256_hex)`.
///
/// Lines are scanned in order: the first all-digit token is the
/// size and the first 64-char hex token (lowercased) is the hash, so both
/// GNU (`<hash>  <path>`) and toybox layouts parse. `None` when either
/// piece is missing.
pub fn parse_stage_verify(stdout: &str) -> Option<(u64, String)> {
    let mut size: Option<u64> = None;
    let mut hash: Option<String> = None;
    for line in stdout.lines() {
        let Some(first) = line.split_whitespace().next() else {
            continue;
        };
        if first.len() == 64 && first.bytes().all(|b| b.is_ascii_hexdigit()) {
            if hash.is_none() {
                hash = Some(first.to_ascii_lowercase());
            }
        } else if size.is_none() {
            if let Ok(value) = first.parse::<u64>() {
                size = Some(value);
            }
        }
    }
    match (size, hash) {
        (Some(size), Some(hash)) => Some((size, hash)),
        _ => None,
    }
}

/// Device-side pull command for one staged transfer (`uid=2000`, toybox).
///
/// Prints the token line to the staging socket, redirects whatever the
/// server streams into `staging`, then prints the staged size and its
/// SHA-256 so the host can verify both before running `pm install`.
pub fn stage_download_command(token: &str, port: u16, staging: &str) -> String {
    format!(
        "printf '%s\\n' '{token}' | nc 127.0.0.1 {port} > {staging} \
         && stat -c %s {staging} && sha256sum {staging}"
    )
}

/// Read one token line (byte at a time, capped) within `timeout`.
///
/// Returns `None` on EOF, timeout, read error or an overlong line; the
/// caller then drops the connection and keeps waiting for the real peer.
async fn read_token_line(stream: &mut TcpStream, timeout: Duration) -> Option<String> {
    let read = tokio::time::timeout(timeout, async {
        let mut line: Vec<u8> = Vec::new();
        let mut byte = [0_u8; 1];
        loop {
            match stream.read(&mut byte).await {
                Ok(0) | Err(_) => return None,
                Ok(_) => {
                    if byte[0] == b'\n' {
                        return Some(line);
                    }
                    line.push(byte[0]);
                    if line.len() > MAX_TOKEN_LINE_BYTES {
                        return None;
                    }
                }
            }
        }
    })
    .await;
    match read {
        Ok(Some(bytes)) => String::from_utf8(bytes).ok(),
        _ => None,
    }
}

/// Stream `bytes` to the authenticated peer, reporting 0%, the first
/// crossing of the halfway point, and 100% through `progress`.
async fn stream_apk(
    mut stream: TcpStream,
    bytes: &[u8],
    cancel: &CancellationToken,
    progress: &Arc<dyn Fn(u64, u64) + Send + Sync>,
) -> Result<u64, String> {
    if cancel.is_cancelled() {
        return Err("mesa-pilot APK staging was cancelled".to_owned());
    }
    let total = bytes.len() as u64;
    progress(0, total);
    let mut sent: u64 = 0;
    let mut mid_reported = false;
    for chunk in bytes.chunks(STREAM_CHUNK_BYTES) {
        if cancel.is_cancelled() {
            return Err("mesa-pilot APK staging was cancelled".to_owned());
        }
        stream
            .write_all(chunk)
            .await
            .map_err(|err| format!("cannot stream the staged APK: {err}"))?;
        sent += chunk.len() as u64;
        if !mid_reported
            && total > 0
            && sent < total
            && sent.saturating_mul(2) >= total
            && !cancel.is_cancelled()
        {
            mid_reported = true;
            progress(sent, total);
        }
    }
    stream
        .flush()
        .await
        .map_err(|err| format!("cannot flush the staged APK: {err}"))?;
    stream
        .shutdown()
        .await
        .map_err(|err| format!("cannot close the staged APK stream: {err}"))?;
    if cancel.is_cancelled() {
        return Err("mesa-pilot APK staging was cancelled".to_owned());
    }
    progress(total, total);
    Ok(sent)
}

/// Single-use loopback staging listener bound to an ephemeral port.
pub struct StageServer {
    listener: TcpListener,
    token: String,
    port: u16,
}

impl StageServer {
    /// Bind the loopback address on port 0 (kernel picks a free port)
    /// with a fresh one-time token. Never binds a wildcard address.
    pub async fn bind() -> Result<Self, String> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|err| format!("cannot bind the mesa-pilot staging socket: {err}"))?;
        let port = listener
            .local_addr()
            .map_err(|err| format!("cannot read the mesa-pilot staging port: {err}"))?
            .port();
        Ok(Self {
            listener,
            token: new_stage_token(),
            port,
        })
    }

    /// Ephemeral loopback port the device-side pull should connect to.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// One-time token the peer must present as its first line.
    pub fn token(&self) -> &str {
        &self.token
    }

    /// Wait (bounded by `deadline`) for the one correct-token connection,
    /// stream `bytes` to it, and return the byte count sent.
    ///
    /// Consuming `self` guarantees the listener is dropped — and the port
    /// closed — when this future returns on every path. Wrong-token,
    /// EOF and overlong peers are dropped while the deadline lasts.
    pub async fn serve_once(
        self,
        bytes: Vec<u8>,
        deadline: Duration,
        cancel: &CancellationToken,
        progress: &Arc<dyn Fn(u64, u64) + Send + Sync>,
    ) -> Result<u64, String> {
        let end = Instant::now()
            .checked_add(deadline)
            .ok_or_else(|| "mesa-pilot staging deadline overflow".to_owned())?;
        loop {
            let remaining = end.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(
                    "mesa-pilot APK staging timed out waiting for the device pull".to_owned(),
                );
            }
            let accepted = tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    return Err("mesa-pilot APK staging was cancelled".to_owned());
                }
                result = tokio::time::timeout(remaining, self.listener.accept()) => result,
            };
            let (mut stream, _peer) = match accepted {
                Ok(Ok(pair)) => pair,
                Ok(Err(err)) => {
                    return Err(format!("mesa-pilot staging accept failed: {err}"));
                }
                Err(_) => {
                    return Err(
                        "mesa-pilot APK staging timed out waiting for the device pull".to_owned(),
                    );
                }
            };
            let remaining = end.saturating_duration_since(Instant::now());
            let Some(line) = read_token_line(&mut stream, remaining).await else {
                continue;
            };
            if line.trim() != self.token {
                continue;
            }
            return stream_apk(stream, &bytes, cancel, progress).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_util::sync::CancellationToken;

    use super::{
        new_stage_token, parse_stage_verify, sha256_hex, stage_download_command, StageServer,
        STAGE_ACCEPT_TIMEOUT,
    };

    fn noop_progress() -> Arc<dyn Fn(u64, u64) + Send + Sync> {
        Arc::new(|_, _| {})
    }

    #[test]
    fn tokens_are_32_hex_chars_and_unique() {
        let first = new_stage_token();
        let second = new_stage_token();
        assert_eq!(first.len(), 32);
        assert!(first.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_ne!(first, second);
    }

    #[test]
    fn sha256_hex_matches_the_known_abc_digest() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn parse_stage_verify_reads_size_and_hash() {
        let hash = "a".repeat(64);
        let out = format!("13631488\n{hash}  /data/local/tmp/mesa-pilot-install.apk\n");
        assert_eq!(parse_stage_verify(&out), Some((13_631_488, hash.clone())));
        // Uppercase device output normalizes to lowercase.
        let upper = format!("42\n{} /data/local/tmp/x.apk", hash.to_uppercase());
        assert_eq!(parse_stage_verify(&upper), Some((42, hash.clone())));
        assert_eq!(parse_stage_verify(""), None);
        assert_eq!(parse_stage_verify("42\n"), None);
        assert_eq!(parse_stage_verify(&format!("{hash}  /x.apk\n")), None);
        assert_eq!(parse_stage_verify("not-a-size\nnope\n"), None);
    }

    #[test]
    fn download_command_pulls_with_token_then_stats() {
        assert_eq!(
            stage_download_command("deadbeef", 43210, "/data/local/tmp/mesa-pilot-install.apk"),
            "printf '%s\\n' 'deadbeef' | nc 127.0.0.1 43210 \
             > /data/local/tmp/mesa-pilot-install.apk \
             && stat -c %s /data/local/tmp/mesa-pilot-install.apk \
             && sha256sum /data/local/tmp/mesa-pilot-install.apk"
        );
    }

    #[tokio::test]
    async fn correct_token_receives_the_bytes_with_progress() {
        let server = StageServer::bind().await.expect("bind");
        let port = server.port();
        let token = server.token().to_owned();
        assert!(port > 0);
        let bytes: Vec<u8> = (0..200_000_u32).map(|i| (i % 251) as u8).collect();
        let ticks: Arc<Mutex<Vec<(u64, u64)>>> = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&ticks);
        let progress: Arc<dyn Fn(u64, u64) + Send + Sync> =
            Arc::new(move |sent, total| recorded.lock().expect("ticks").push((sent, total)));
        let served = tokio::spawn(async move {
            let cancel = CancellationToken::new();
            server
                .serve_once(bytes.clone(), Duration::from_secs(5), &cancel, &progress)
                .await
        });
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .expect("connect");
        stream
            .write_all(format!("{token}\n").as_bytes())
            .await
            .expect("token");
        let mut received = Vec::new();
        stream.read_to_end(&mut received).await.expect("read");
        assert_eq!(received.len(), 200_000);
        assert_eq!(
            received.iter().take(4).copied().collect::<Vec<_>>(),
            vec![0, 1, 2, 3]
        );
        assert_eq!(served.await.expect("task").expect("serve"), 200_000);
        let ticks = ticks.lock().expect("ticks").clone();
        assert_eq!(ticks.first(), Some(&(0, 200_000)), "{ticks:?}");
        assert_eq!(ticks.last(), Some(&(200_000, 200_000)), "{ticks:?}");
        assert!(
            ticks
                .iter()
                .any(|(sent, total)| *sent > 0 && *sent < *total && sent * 2 >= *total),
            "a mid-transfer tick fired: {ticks:?}"
        );
    }

    #[tokio::test]
    async fn wrong_token_is_dropped_and_the_right_peer_still_connects() {
        let server = StageServer::bind().await.expect("bind");
        let port = server.port();
        let token = server.token().to_owned();
        let bytes = b"apk-bytes".to_vec();
        let served = tokio::spawn(async move {
            let progress = noop_progress();
            let cancel = CancellationToken::new();
            server
                .serve_once(bytes, Duration::from_secs(5), &cancel, &progress)
                .await
        });
        let mut wrong = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .expect("wrong connect");
        wrong
            .write_all(b"00000000000000000000000000000000\n")
            .await
            .expect("wrong token");
        let mut rejected = Vec::new();
        wrong.read_to_end(&mut rejected).await.expect("wrong read");
        assert!(rejected.is_empty(), "wrong-token peer got no bytes");

        let mut right = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .expect("right connect");
        right
            .write_all(format!("{token}\n").as_bytes())
            .await
            .expect("right token");
        let mut received = Vec::new();
        right.read_to_end(&mut received).await.expect("right read");
        assert_eq!(received, b"apk-bytes");
        assert_eq!(served.await.expect("task").expect("serve"), 9);
    }

    #[test]
    fn accept_timeout_is_the_documented_thirty_seconds() {
        assert_eq!(STAGE_ACCEPT_TIMEOUT, Duration::from_secs(30));
    }

    #[tokio::test]
    async fn cancelled_stage_server_suppresses_final_progress_after_shutdown() {
        let server = StageServer::bind().await.expect("bind");
        let port = server.port();
        let token = server.token().to_owned();
        let bytes = vec![7_u8; 32];
        let cancel = CancellationToken::new();
        let cancel_on_mid = cancel.clone();
        let ticks: Arc<Mutex<Vec<(u64, u64)>>> = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&ticks);
        let progress: Arc<dyn Fn(u64, u64) + Send + Sync> = Arc::new(move |sent, total| {
            recorded.lock().expect("ticks").push((sent, total));
            if sent == 0 {
                // Cancel as soon as the transfer begins so `stream_apk`
                // cannot emit a final `100%` tick after flushing/closing.
                cancel_on_mid.cancel();
            }
        });
        let served = tokio::spawn(async move {
            server
                .serve_once(bytes, Duration::from_secs(5), &cancel, &progress)
                .await
        });
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .expect("connect");
        stream
            .write_all(format!("{token}\n").as_bytes())
            .await
            .expect("token");
        let mut received = Vec::new();
        let _ = stream.read_to_end(&mut received).await;
        let result = served.await.expect("task");
        assert!(result.is_err(), "cancelled transfer must error: {result:?}");
        let ticks = ticks.lock().expect("ticks").clone();
        assert!(
            !ticks
                .iter()
                .any(|(sent, total)| *sent == *total && *total > 0),
            "cancelled transfer must not emit final 100% tick: {ticks:?}"
        );
    }
}
