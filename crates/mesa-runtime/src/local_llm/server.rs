//! Shared model tuning, memory accounting and legacy guest argument helpers.
//! Android runs the pipe worker in native.rs.

use std::time::Duration;

use mesa_proto::LOCAL_LLM_PORT;

use crate::procmon::online_cpus;

/// Health endpoint of the managed server.
pub const HEALTH_URL: &str = "http://127.0.0.1:9931/health";

/// How long startup may take before the health poll gives up.
pub const HEALTH_TIMEOUT: Duration = Duration::from_secs(90);

/// Default idle window before the server is stopped to save battery/RAM.
pub const DEFAULT_IDLE_MINUTES: u64 = 10;

/// Default prefix KV cache reuse chunk size (`--cache-reuse`).
pub const DEFAULT_CACHE_REUSE: u32 = 256;

/// Context sizes offered by the UI (`-c` values).
pub const ALLOWED_CTX: [u32; 3] = [4096, 8192, 16384];

/// Options controlling one `llama-server` launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerLaunchOpts {
    pub ctx: u32,
    pub threads: u32,
    pub threads_batch: u32,
    pub flash_attn: bool,
    pub cache_reuse: u32,
}

impl Default for ServerLaunchOpts {
    fn default() -> Self {
        Self {
            ctx: ALLOWED_CTX[0],
            threads: 0,
            threads_batch: 0,
            flash_attn: true,
            cache_reuse: DEFAULT_CACHE_REUSE,
        }
    }
}

/// Default batch/prefill thread count: uses more cores than decode on 6-8 core
/// phones so prompt evaluation finishes much faster.
pub fn default_threads_batch() -> u32 {
    let cpus = online_cpus() as u32;
    cpus.clamp(1, 8)
}

/// Normalize a requested batch thread count (0 means "use the default").
pub fn normalize_threads_batch(threads_batch: u32) -> u32 {
    if threads_batch == 0 {
        default_threads_batch()
    } else {
        threads_batch.clamp(1, 16)
    }
}

/// Normalize `--cache-reuse` (0 = disabled, otherwise snapped to safe range).
pub fn normalize_cache_reuse(cache_reuse: u32) -> u32 {
    if cache_reuse == 0 {
        0
    } else {
        cache_reuse.clamp(64, 1024)
    }
}

/// Normalize idle shutdown minutes (0 = never while alive/active).
pub fn normalize_idle_minutes(idle_minutes: u32) -> u32 {
    match idle_minutes {
        0 => 0,
        1..=5 => 5,
        6..=15 => 10,
        _ => 30,
    }
}

/// Success sentinel printed by [`install_script`].
pub const INSTALL_SENTINEL: &str = "MESA_LLAMA_OK";

/// Pinned fallback release archive (used only when apt has no `llama.cpp`).
pub const LLAMA_RELEASE_URL: &str = concat!(
    "https://github.com/ggml-org/llama.cpp/releases/download/",
    "b5200/llama-b5200-bin-ubuntu-arm64.zip"
);

/// SHA-256 of the pinned archive at [`LLAMA_RELEASE_URL`] (verified against
/// the published b5200 ubuntu-arm64 asset). Update both constants together.
pub const LLAMA_ARCHIVE_SHA256: &str =
    "f22e51f23f1882ca67791d719f06ced7ab0b8aae4eaf0834fd37b04d742d738b";

/// Guest paths of the `llama-server` binary (apt, then pinned download).
pub const BINARY_GUEST_PATHS: [&str; 2] =
    ["/usr/bin/llama-server", "/root/.local/bin/llama-server"];

/// Normalize a requested context size to one of [`ALLOWED_CTX`].
pub fn normalize_ctx(ctx: u32) -> u32 {
    if ctx <= ALLOWED_CTX[0] {
        ALLOWED_CTX[0]
    } else if ctx <= ALLOWED_CTX[1] {
        ALLOWED_CTX[1]
    } else {
        ALLOWED_CTX[2]
    }
}

/// Default thread count: `min(4, online_cpus)`, at least 1.
pub fn default_threads() -> u32 {
    let cpus = online_cpus() as u32;
    cpus.clamp(1, 4)
}

/// Normalize a requested thread count (0 means "use the default").
pub fn normalize_threads(threads: u32) -> u32 {
    if threads == 0 {
        default_threads()
    } else {
        threads.clamp(1, 16)
    }
}

/// Exact `llama-server` argv (without the binary name) for one launch.
///
/// Always passes `--jinja` (so tool-calling requests never HTTP 500),
/// `--no-webui`, `-np 1` (single slot for prefix KV reuse), `-t` decode
/// threads, `-tb` prefill threads, and optionally `-fa -ctk q8_0 -ctv q8_0`
/// plus `--cache-reuse`.
pub fn server_args_opts(model_guest_path: &str, opts: &ServerLaunchOpts) -> Vec<String> {
    let mut args = vec![
        "--host".to_owned(),
        "127.0.0.1".to_owned(),
        "--port".to_owned(),
        LOCAL_LLM_PORT.to_string(),
        "-m".to_owned(),
        model_guest_path.to_owned(),
        "-c".to_owned(),
        normalize_ctx(opts.ctx).to_string(),
        "-t".to_owned(),
        normalize_threads(opts.threads).to_string(),
        "-tb".to_owned(),
        normalize_threads_batch(opts.threads_batch).to_string(),
        "-np".to_owned(),
        "1".to_owned(),
        "--jinja".to_owned(),
        "--no-webui".to_owned(),
    ];
    let reuse = normalize_cache_reuse(opts.cache_reuse);
    if reuse > 0 {
        args.push("--cache-reuse".to_owned());
        args.push(reuse.to_string());
    }
    if opts.flash_attn {
        args.push("-fa".to_owned());
        args.push("-ctk".to_owned());
        args.push("q8_0".to_owned());
        args.push("-ctv".to_owned());
        args.push("q8_0".to_owned());
    }
    args
}

/// Legacy signature kept for callers that only pass `(model, ctx, threads)`.
pub fn server_args(model_guest_path: &str, ctx: u32, threads: u32) -> Vec<String> {
    server_args_opts(
        model_guest_path,
        &ServerLaunchOpts {
            ctx,
            threads,
            ..ServerLaunchOpts::default()
        },
    )
}

/// Pure idle check evaluated on the session tick: stop when the server has
/// been unused for at least `idle_minutes` (0 disables idle stop).
pub fn should_idle_stop(last_used_ms: u64, now_ms: u64, idle_minutes: u64) -> bool {
    if last_used_ms == 0 || idle_minutes == 0 {
        return false;
    }
    let idle_ms = idle_minutes.saturating_mul(60_000);
    now_ms.saturating_sub(last_used_ms) >= idle_ms
}

/// Parse `VmRSS` (kB) out of `/proc/<pid>/status` text into whole megabytes.
pub fn parse_rss_mb(status_text: &str) -> u32 {
    for line in status_text.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let kb: u64 = rest
                .split_whitespace()
                .next()
                .and_then(|value| value.parse().ok())
                .unwrap_or(0);
            return (kb / 1024) as u32;
        }
    }
    0
}

/// Read the resident set size of a host pid from `/proc` (0 when unavailable).
pub(super) fn rss_mb_for_pid(pid: i32) -> u32 {
    if pid <= 0 {
        return 0;
    }
    match std::fs::read_to_string(format!("/proc/{pid}/status")) {
        Ok(text) => parse_rss_mb(&text),
        Err(_) => 0,
    }
}

/// Guest install script: apt first, pinned verified download as fallback.
///
/// Prints [`INSTALL_SENTINEL`] only after `llama-server` resolves on PATH.
pub fn install_script() -> String {
    format!(
        "set -eu\nexport DEBIAN_FRONTEND=noninteractive\n\
         if command -v llama-server >/dev/null 2>&1; then echo {INSTALL_SENTINEL}; exit 0; fi\n\
         apt-get -o DPkg::Lock::Timeout=60 update\n\
         if apt-get -o DPkg::Lock::Timeout=60 install -y --no-install-recommends llama.cpp; then\n\
         \x20 command -v llama-server >/dev/null 2>&1 && {{ echo {INSTALL_SENTINEL}; exit 0; }}\n\
         fi\n\
         apt-get -o DPkg::Lock::Timeout=60 install -y \\\n\x20 --no-install-recommends curl ca-certificates unzip\n\
         curl -fL -o /tmp/mesa-llama.zip '{LLAMA_RELEASE_URL}'\n\
         echo '{LLAMA_ARCHIVE_SHA256}  /tmp/mesa-llama.zip' | sha256sum -c -\n\
         rm -rf /tmp/mesa-llama && mkdir -p /tmp/mesa-llama\n\
         unzip -oq /tmp/mesa-llama.zip -d /tmp/mesa-llama\n\
         mkdir -p /root/.local/bin /root/.local/lib\n\
         cp /tmp/mesa-llama/build/bin/llama-server /root/.local/bin/llama-server\n\
         cp -P /tmp/mesa-llama/build/bin/*.so* /root/.local/lib/\n\
         chmod 0755 /root/.local/bin/llama-server\n\
         rm -rf /tmp/mesa-llama /tmp/mesa-llama.zip\n\
         hash -r\n\
         command -v llama-server >/dev/null\n\
         echo {INSTALL_SENTINEL}\n"
    )
}

/// Trim `s` down to its last `max` bytes, starting on a char boundary.
///
/// Draining at an arbitrary byte offset panics inside `String` when the
/// offset lands mid-character, which multi-byte (Kurdish/Arabic/emoji)
/// stderr output hits readily; advance to the next boundary instead.
pub(crate) fn trim_tail(s: &mut String, max: usize) {
    if s.len() <= max {
        return;
    }
    let mut start = s.len() - max;
    while start < s.len() && !s.is_char_boundary(start) {
        start += 1;
    }
    s.drain(..start);
}

/// Decode the longest valid UTF-8 prefix of `carry`, keeping any incomplete
/// trailing sequence in `carry` for the next read.
///
/// A raw `from_utf8_lossy` per read turns a character split across two
/// reads into replacement characters; `valid_up_to` from the UTF-8 error
/// identifies the safe prefix, and a genuinely invalid sequence
/// (`error_len` present) falls back to lossy decoding of the whole buffer.
pub(super) fn take_utf8_text(carry: &mut Vec<u8>) -> String {
    match std::str::from_utf8(carry) {
        Ok(text) => {
            let text = text.to_owned();
            carry.clear();
            text
        }
        Err(err) if err.error_len().is_some() => {
            let text = String::from_utf8_lossy(carry).into_owned();
            carry.clear();
            text
        }
        Err(err) => {
            let valid = err.valid_up_to();
            let text = std::str::from_utf8(&carry[..valid])
                .unwrap_or_default()
                .to_owned();
            carry.drain(..valid);
            text
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        normalize_ctx, normalize_threads, parse_rss_mb, server_args, should_idle_stop,
        take_utf8_text, trim_tail, HEALTH_URL, INSTALL_SENTINEL,
    };

    #[test]
    fn server_args_have_the_exact_pinned_shape() {
        let args = server_args("/root/.mesa/models/m.gguf", 8192, 4);
        assert_eq!(
            &args[..10],
            [
                "--host",
                "127.0.0.1",
                "--port",
                "9931",
                "-m",
                "/root/.mesa/models/m.gguf",
                "-c",
                "8192",
                "-t",
                "4",
            ]
        );
        assert!(args.contains(&"--jinja".to_owned()));
        assert!(args.contains(&"--no-webui".to_owned()));
        assert!(args.contains(&"-np".to_owned()));
        assert!(args.contains(&"-fa".to_owned()));
        assert!(args.contains(&"--cache-reuse".to_owned()));
        assert!(args.contains(&"-tb".to_owned()));
        // Defaults: ctx snaps to the allowed ladder, threads 0 -> min(4, cpus).
        let args = server_args("/root/.mesa/models/m.gguf", 1000, 0);
        assert_eq!(args[7], "4096");
        let threads: u32 = args[9].parse().unwrap();
        assert!((1..=4).contains(&threads), "{threads}");
        assert_eq!(server_args("m", 99999, 99)[7], "16384");
        assert_eq!(server_args("m", 4097, 1)[7], "8192");
        assert_eq!(normalize_ctx(16384), 16384);
        assert_eq!(normalize_threads(0), super::default_threads());
        assert!(!should_idle_stop(1_000_000, u64::MAX, 0));
    }

    #[test]
    fn idle_stop_uses_the_configured_window() {
        let start = 1_000_000_u64;
        let ten_minutes = 10 * 60_000;
        assert!(!should_idle_stop(start, start + ten_minutes - 1, 10));
        assert!(should_idle_stop(start, start + ten_minutes, 10));
        assert!(should_idle_stop(start, start + ten_minutes * 3, 10));
        assert!(!should_idle_stop(start, start + ten_minutes * 3 - 1, 30));
        assert!(should_idle_stop(start, start + ten_minutes * 3, 30));
        assert!(!should_idle_stop(0, u64::MAX, 10));
        assert!(should_idle_stop(start, u64::MAX, 10));
        // Clock skew (now before last use) never stops the server.
        assert!(!should_idle_stop(start + 5000, start, 10));
    }

    #[test]
    fn install_script_prefers_apt_and_pins_the_fallback() {
        let script = super::install_script();
        assert!(script.contains("apt-get"));
        assert!(script.contains("install -y --no-install-recommends llama.cpp"));
        assert!(script.contains(super::LLAMA_RELEASE_URL));
        assert!(script.contains(super::LLAMA_ARCHIVE_SHA256));
        assert!(script.contains("sha256sum -c"));
        assert!(script.contains("/root/.local/bin"));
        // Versioned shared libraries land beside the binary's lib dir.
        assert!(script.contains("cp -P /tmp/mesa-llama/build/bin/*.so* /root/.local/lib/"));
        assert!(script.contains("mkdir -p /root/.local/bin /root/.local/lib"));
        assert!(script.contains(INSTALL_SENTINEL));
        assert_eq!(super::LLAMA_ARCHIVE_SHA256.len(), 64);
        assert!(super::LLAMA_ARCHIVE_SHA256
            .chars()
            .all(|ch| ch.is_ascii_hexdigit()));
    }

    #[test]
    fn health_url_matches_the_server_port() {
        assert_eq!(HEALTH_URL, "http://127.0.0.1:9931/health");
        assert!(super::BINARY_GUEST_PATHS
            .iter()
            .all(|path| path.ends_with("/llama-server")));
    }

    #[test]
    fn trim_tail_never_panics_on_multibyte_text() {
        // 2000 × 'é' = 4000 bytes; an arbitrary byte-offset drain lands
        // mid-character for odd caps and used to panic in String::drain.
        let mut tail = "é".repeat(2000);
        trim_tail(&mut tail, 2048);
        assert!(tail.len() <= 2048, "len {}", tail.len());
        assert!(tail.ends_with('é'));
        let mut tail = "é".repeat(2000);
        trim_tail(&mut tail, 2047);
        assert!(tail.len() <= 2047, "len {}", tail.len());
        assert!(tail.ends_with('é'));
        assert!(std::str::from_utf8(tail.as_bytes()).is_ok());
        // Short strings and a zero cap are both safe.
        let mut short = "héllo".to_owned();
        trim_tail(&mut short, 2048);
        assert_eq!(short, "héllo");
        let mut one = "é".to_owned();
        trim_tail(&mut one, 0);
        assert!(one.is_empty());
    }

    #[test]
    fn utf8_carry_keeps_an_incomplete_tail_across_reads() {
        // 'é' is two bytes; feeding them one at a time must not lose or
        // mangle the character the way per-read lossy decoding did.
        let mut carry = Vec::new();
        carry.extend_from_slice(&"é".as_bytes()[..1]);
        assert_eq!(take_utf8_text(&mut carry), "");
        assert_eq!(carry.len(), 1);
        carry.extend_from_slice(&"é".as_bytes()[1..]);
        assert_eq!(take_utf8_text(&mut carry), "é");
        assert!(carry.is_empty());
        // A genuinely invalid sequence still decodes lossily, not stuck.
        carry.extend_from_slice(&[0xff, b'a']);
        assert_eq!(take_utf8_text(&mut carry), "\u{fffd}a");
        assert!(carry.is_empty());
    }

    #[test]
    fn rss_parsing_reads_vm_rss_megabytes() {
        let status = "Name:\tllama-server\nVmRSS:\t  204800 kB\nVmSize:\t 999 kB\n";
        assert_eq!(parse_rss_mb(status), 200);
        assert_eq!(parse_rss_mb("VmSize:\t 999 kB\n"), 0);
        assert_eq!(parse_rss_mb(""), 0);
    }
}
