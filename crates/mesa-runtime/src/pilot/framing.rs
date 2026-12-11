//! Pure sentinel framing for the persistent `rish` shell.
//!
//! One wrapped command is a single shell line: the command travels as
//! base64 (so quoting and newlines are safe), runs under a device-side
//! `timeout` with stdin detached from the control channel, and the shell
//! then prints a unique `\n<marker>:<exit>\n` line on stdout plus a bare
//! `\n<marker>\n` line on stderr. [`split_stdout`] and [`split_stderr`]
//! recover the payload and the exit code from the drained buffers without
//! any process, IO, or async machinery, so they stay unit-testable in
//! isolation.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::{engine::general_purpose::STANDARD, Engine as _};

/// Default raw chunk size for [`chunk_b64`] (512 KiB before encoding).
///
/// Only the staged-APK fallback upload chunks at this size; ordinary
/// framed commands never chunk, so a larger value costs nothing elsewhere
/// and cuts a 13 MB APK upload from ~280 shell round-trips to ~26.
pub const DEFAULT_CHUNK_BYTES: usize = 512 * 1024;

/// Maximum `stderr` characters kept in a rendered [`PilotError`].
const STDERR_TAIL_MAX_CHARS: usize = 600;

static MARKER_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Fresh unique sentinel of the form `__MESA_DONE_<32 hex>__`.
///
/// No `rand`/`uuid` crate is available in this workspace, so uniqueness
/// comes from the wall-clock nanosecond timestamp combined with a
/// process-wide atomic counter: consecutive calls always differ, and the
/// 128-bit space makes collision with command output negligible.
pub fn new_marker() -> String {
    let nanos = match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => d
            .as_secs()
            .wrapping_mul(1_000_000_000)
            .wrapping_add(u64::from(d.subsec_nanos())),
        Err(_) => 0,
    };
    let counter = MARKER_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("__MESA_DONE_{nanos:016x}{counter:016x}__")
}

/// Build the one line sent to the persistent shell for `cmd`.
///
/// The command is base64-encoded so quotes, newlines and other shell
/// metacharacters cannot break out of the invocation; `</dev/null` keeps
/// the command from ever reading the shell's control stdin; the
/// device-side `timeout -s KILL` bounds runaway remote children; and the
/// two trailing `printf` calls emit the stdout/stderr sentinels.
pub fn wrap_command(cmd: &str, marker: &str, device_timeout_secs: u32) -> String {
    let encoded = STANDARD.encode(cmd.as_bytes());
    let mut out = String::with_capacity(encoded.len() + marker.len() * 2 + 96);
    out.push_str("timeout -s KILL ");
    out.push_str(&device_timeout_secs.to_string());
    out.push_str(" sh -c \"$(printf %s '");
    out.push_str(&encoded);
    out.push_str("' | base64 -d)\" </dev/null; ");
    out.push_str(&format!("printf '\\n{marker}:%d\\n' $?; "));
    out.push_str(&format!("printf '\\n{marker}\\n' >&2"));
    out
}

/// First offset of `needle` in `haystack`, used for byte-level searches.
fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Split drained stdout at the `\n<marker>:` sentinel.
///
/// Returns the bytes before the sentinel (binary-safe) and the parsed
/// exit code. A missing trailing newline after the code is accepted;
/// while the marker or the code is still incomplete this returns `None`
/// so the caller can keep buffering.
pub fn split_stdout(buf: &[u8], marker: &str) -> Option<(Vec<u8>, i32)> {
    if marker.is_empty() {
        return None;
    }
    let needle = format!("\n{marker}:");
    let at = find_bytes(buf, needle.as_bytes())?;
    let rest = &buf[at + needle.len()..];
    let negative = rest.first() == Some(&b'-');
    let digits_begin = usize::from(negative);
    let mut idx = digits_begin;
    while idx < rest.len() && rest[idx].is_ascii_digit() {
        idx += 1;
    }
    if idx == digits_begin {
        return None;
    }
    let digits = std::str::from_utf8(&rest[digits_begin..idx]).ok()?;
    let magnitude: i64 = digits.parse().ok()?;
    let signed = if negative { -magnitude } else { magnitude };
    let code = i32::try_from(signed).ok()?;
    Some((buf[..at].to_vec(), code))
}

/// Split drained stderr at the bare `\n<marker>` sentinel line.
///
/// Returns the preceding stderr text (lossy UTF-8). A missing trailing
/// newline after the marker is accepted; while the marker is incomplete
/// this returns `None` so the caller can keep buffering.
pub fn split_stderr(buf: &[u8], marker: &str) -> Option<String> {
    if marker.is_empty() {
        return None;
    }
    let needle = format!("\n{marker}");
    let mut search_from = 0;
    while let Some(relative) = find_bytes(&buf[search_from..], needle.as_bytes()) {
        let at = search_from + relative;
        let after = at + needle.len();
        match buf.get(after) {
            None => return Some(String::from_utf8_lossy(&buf[..at]).into_owned()),
            Some(b'\n' | b'\r') => {
                return Some(String::from_utf8_lossy(&buf[..at]).into_owned());
            }
            Some(_) => search_from = after,
        }
    }
    None
}

/// Keep the last `max` characters of a message.
pub(crate) fn tail_chars(text: &str, max: usize) -> &str {
    let skip = text.chars().count().saturating_sub(max);
    let cut = text
        .char_indices()
        .nth(skip)
        .map(|(index, _)| index)
        .unwrap_or(0);
    &text[cut..]
}

/// Phase in which a `mesa-pilot` call stalled or failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PilotPhase {
    /// Spawning (or respawning) the host shell process failed.
    Spawn,
    /// The `rish` Binder handshake with Shizuku never completed.
    BinderHandshake,
    /// A command exceeded its allotted time.
    CommandTimeout,
    /// The shell pipe reached EOF before the sentinel arrived.
    ReadEof,
    /// The guest-to-host MCP transport stalled or broke.
    McpTransport,
    /// The caller cancelled the call.
    Cancelled,
}

impl PilotPhase {
    /// Stable machine-readable name for this phase.
    pub fn as_str(&self) -> &'static str {
        match self {
            PilotPhase::Spawn => "spawn",
            PilotPhase::BinderHandshake => "binder_handshake",
            PilotPhase::CommandTimeout => "command_timeout",
            PilotPhase::ReadEof => "read_eof",
            PilotPhase::McpTransport => "mcp_transport",
            PilotPhase::Cancelled => "cancelled",
        }
    }
}

/// One structured `mesa-pilot` failure with real diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PilotError {
    /// Phase that stalled or failed.
    pub phase: PilotPhase,
    /// Wall-clock milliseconds spent before the failure surfaced.
    pub elapsed_ms: u64,
    /// Whether the foreground service was active, when known.
    pub fgs_active: Option<bool>,
    /// Whether Mesa was in the foreground, when known.
    pub ui_foreground: Option<bool>,
    /// Captured `rish` stderr tail (capped again at render time).
    pub stderr_tail: String,
    /// Human-readable detail about the failure.
    pub detail: String,
}

impl PilotError {
    /// Fill any unknown foreground flags from the host mirror, keeping
    /// values already known at the failure site.
    pub fn with_host_state(
        mut self,
        fgs_active: Option<bool>,
        ui_foreground: Option<bool>,
    ) -> Self {
        if self.fgs_active.is_none() {
            self.fgs_active = fgs_active;
        }
        if self.ui_foreground.is_none() {
            self.ui_foreground = ui_foreground;
        }
        self
    }

    /// Render one compact diagnostics block naming the exact phase,
    /// elapsed time, foreground state and the capped stderr tail.
    pub fn render(&self) -> String {
        let fgs = match self.fgs_active {
            Some(true) => "on",
            Some(false) => "off",
            None => "unknown",
        };
        let mesa = match self.ui_foreground {
            Some(true) => "foreground",
            Some(false) => "background",
            None => "unknown",
        };
        let tail = tail_chars(self.stderr_tail.trim(), STDERR_TAIL_MAX_CHARS);
        format!(
            "mesa-pilot {} after {}ms (fgs={fgs}, mesa={mesa}): {}\nstderr: {}",
            self.phase.as_str(),
            self.elapsed_ms,
            self.detail,
            tail
        )
    }
}

/// Encode `bytes` as base64 chunks of at most `chunk` raw bytes each.
///
/// Concatenating the decoded chunks reproduces the input exactly. An
/// empty input yields no chunks; `chunk == 0` falls back to one chunk
/// holding the whole input.
pub fn chunk_b64(bytes: &[u8], chunk: usize) -> Vec<String> {
    if bytes.is_empty() {
        return Vec::new();
    }
    if chunk == 0 {
        return vec![STANDARD.encode(bytes)];
    }
    bytes.chunks(chunk).map(|c| STANDARD.encode(c)).collect()
}

/// Decode base64 capture bytes drained from `rish` stdout.
///
/// Device-side `base64` wraps its output with newlines, so all ASCII
/// whitespace is stripped before decoding. An all-whitespace (or empty)
/// capture decodes to an empty `Vec`; callers turn that into their own
/// "no image data" error naming the capture that produced nothing.
pub fn decode_b64_stdout(stdout: &[u8]) -> Result<Vec<u8>, String> {
    let compact: Vec<u8> = stdout
        .iter()
        .copied()
        .filter(|byte| !byte.is_ascii_whitespace())
        .collect();
    STANDARD
        .decode(&compact)
        .map_err(|err| format!("cannot decode base64 capture from rish stdout: {err}"))
}

#[cfg(test)]
mod tests {
    use base64::{engine::general_purpose::STANDARD, Engine as _};

    use super::{
        chunk_b64, decode_b64_stdout, new_marker, split_stderr, split_stdout, tail_chars,
        wrap_command, PilotError, PilotPhase, DEFAULT_CHUNK_BYTES,
    };

    fn embedded_payload(wrapped: &str) -> &str {
        let start = wrapped.find('\'').expect("open quote") + 1;
        let end = wrapped[start..].find('\'').expect("close quote") + start;
        &wrapped[start..end]
    }

    fn sample_error() -> PilotError {
        PilotError {
            phase: PilotPhase::CommandTimeout,
            elapsed_ms: 1234,
            fgs_active: Some(true),
            ui_foreground: Some(false),
            stderr_tail: "boom".to_owned(),
            detail: "command timed out".to_owned(),
        }
    }

    #[test]
    fn new_markers_are_unique_32_hex_sentinels() {
        let first = new_marker();
        let second = new_marker();
        assert_ne!(first, second);
        for marker in [&first, &second] {
            assert!(marker.starts_with("__MESA_DONE_"));
            assert!(marker.ends_with("__"));
            let inner = &marker["__MESA_DONE_".len()..marker.len() - 2];
            assert_eq!(inner.len(), 32);
            assert!(inner.bytes().all(|b| b.is_ascii_hexdigit()));
        }
    }

    #[test]
    fn wrap_round_trips_quotes_and_newlines_as_one_line() {
        let cmd = "echo \"hi\"\nprintf '%s' 'quoted text'\ndone";
        let marker = new_marker();
        let wrapped = wrap_command(cmd, &marker, 6);
        assert!(!wrapped.contains('\n'));
        assert!(wrapped.starts_with("timeout -s KILL 6 sh -c \"$(printf %s '"));
        assert!(wrapped.contains("' | base64 -d)\" </dev/null; "));
        assert!(wrapped.contains(&format!("printf '\\n{marker}:%d\\n' $?")));
        assert!(wrapped.ends_with(&format!("printf '\\n{marker}\\n' >&2")));
        let decoded = STANDARD.decode(embedded_payload(&wrapped)).expect("decode");
        assert_eq!(decoded, cmd.as_bytes());
    }

    #[test]
    fn split_stdout_recovers_text_and_zero_code() {
        let marker = new_marker();
        let buf = format!("hello\nworld\n{marker}:0\n");
        let (out, code) = split_stdout(buf.as_bytes(), &marker).expect("split");
        assert_eq!(out, b"hello\nworld".to_vec());
        assert_eq!(code, 0);
    }

    #[test]
    fn split_stdout_handles_binary_and_missing_trailing_newline() {
        let marker = new_marker();
        let payload: Vec<u8> = vec![0, 1, b'\n', 0xff, 0, b'x', b'\n', 0];
        let mut buf = payload.clone();
        buf.extend_from_slice(format!("\n{marker}:-9").as_bytes());
        let (out, code) = split_stdout(&buf, &marker).expect("split");
        assert_eq!(out, payload);
        assert_eq!(code, -9);
    }

    #[test]
    fn split_stdout_parses_nonzero_and_negative_codes() {
        let marker = new_marker();
        let cases = [(":0\n", 0), (":137\n", 137), (":-1\n", -1), (":42", 42)];
        for (suffix, expected) in cases {
            let buf = format!("out\n{marker}{suffix}");
            let (out, code) = split_stdout(buf.as_bytes(), &marker).expect("split");
            assert_eq!(out, b"out".to_vec());
            assert_eq!(code, expected);
        }
    }

    #[test]
    fn partial_buffers_return_none_until_complete() {
        let marker = new_marker();
        assert_eq!(split_stdout(b"no sentinel here", &marker), None);
        let mid_marker = format!("hello\n{}", &marker[..12]);
        assert_eq!(split_stdout(mid_marker.as_bytes(), &marker), None);
        let no_code = format!("hello\n{marker}:");
        assert_eq!(split_stdout(no_code.as_bytes(), &marker), None);
        let bare_minus = format!("hello\n{marker}:-");
        assert_eq!(split_stdout(bare_minus.as_bytes(), &marker), None);
        let mid_stderr = format!("oops\n{}", &marker[..marker.len() - 2]);
        assert_eq!(split_stderr(mid_stderr.as_bytes(), &marker), None);
    }

    #[test]
    fn split_stderr_returns_text_before_the_marker_line() {
        let marker = new_marker();
        let buf = format!("warn: something failed\n{marker}\n");
        assert_eq!(
            split_stderr(buf.as_bytes(), &marker).as_deref(),
            Some("warn: something failed")
        );
        let no_nl = format!("warn: something failed\n{marker}");
        assert_eq!(
            split_stderr(no_nl.as_bytes(), &marker).as_deref(),
            Some("warn: something failed")
        );
        let empty = format!("\n{marker}\n");
        assert_eq!(split_stderr(empty.as_bytes(), &marker), Some(String::new()));
    }

    #[test]
    fn phase_names_are_stable() {
        let cases = [
            (PilotPhase::Spawn, "spawn"),
            (PilotPhase::BinderHandshake, "binder_handshake"),
            (PilotPhase::CommandTimeout, "command_timeout"),
            (PilotPhase::ReadEof, "read_eof"),
            (PilotPhase::McpTransport, "mcp_transport"),
            (PilotPhase::Cancelled, "cancelled"),
        ];
        for (phase, expected) in cases {
            assert_eq!(phase.as_str(), expected);
        }
    }

    #[test]
    fn render_names_phase_elapsed_and_foreground_states() {
        let rendered = sample_error().render();
        assert_eq!(
            rendered,
            "mesa-pilot command_timeout after 1234ms \
             (fgs=on, mesa=background): command timed out\nstderr: boom"
        );

        let mut unknown = sample_error();
        unknown.phase = PilotPhase::Spawn;
        unknown.fgs_active = None;
        unknown.ui_foreground = None;
        let rendered = unknown.render();
        assert!(rendered.contains("mesa-pilot spawn after 1234ms"));
        assert!(rendered.contains("(fgs=unknown, mesa=unknown)"));

        let mut foreground = sample_error();
        foreground.fgs_active = Some(false);
        foreground.ui_foreground = Some(true);
        let rendered = foreground.render();
        assert!(rendered.contains("(fgs=off, mesa=foreground)"));
    }

    #[test]
    fn with_host_state_fills_only_unknown_flags() {
        let filled = sample_error().with_host_state(Some(false), Some(true));
        assert_eq!(filled.fgs_active, Some(true), "known values are kept");
        assert_eq!(filled.ui_foreground, Some(false));
        let mut unknown = sample_error();
        unknown.fgs_active = None;
        unknown.ui_foreground = None;
        let filled = unknown.with_host_state(Some(true), Some(false));
        let rendered = filled.render();
        assert!(rendered.contains("(fgs=on, mesa=background)"), "{rendered}");
    }

    #[test]
    fn render_caps_the_stderr_tail_at_600_chars() {
        let mut err = sample_error();
        err.stderr_tail = "x".repeat(700);
        let rendered = err.render();
        let tail = rendered.split("\nstderr: ").nth(1).expect("tail line");
        assert_eq!(tail.chars().count(), 600);
        assert_eq!(tail_chars("abcdef", 3), "def");
        assert_eq!(tail_chars("abc", 10), "abc");
    }

    #[test]
    fn chunk_b64_sizes_round_trip_per_chunk() {
        let bytes: Vec<u8> = (0..=255u8).collect();
        let chunks = chunk_b64(&bytes, 10);
        assert_eq!(chunks.len(), 26);
        let mut joined = Vec::new();
        for chunk in &chunks {
            joined.extend_from_slice(&STANDARD.decode(chunk).expect("decode chunk"));
        }
        assert_eq!(joined, bytes);
        let last = STANDARD
            .decode(chunks.last().expect("last"))
            .expect("decode");
        assert_eq!(last.len(), 6);

        assert!(chunk_b64(&[], 10).is_empty());
        let whole = chunk_b64(&bytes, 0);
        assert_eq!(whole.len(), 1);
        assert_eq!(STANDARD.decode(&whole[0]).expect("decode whole"), bytes);
    }

    #[test]
    fn chunk_b64_default_chunk_is_512_kib_of_raw_bytes() {
        assert_eq!(DEFAULT_CHUNK_BYTES, 512 * 1024);
        let bytes = vec![7u8; DEFAULT_CHUNK_BYTES + 5];
        let chunks = chunk_b64(&bytes, DEFAULT_CHUNK_BYTES);
        assert_eq!(chunks.len(), 2);
        let first = STANDARD.decode(&chunks[0]).expect("decode first");
        let second = STANDARD.decode(&chunks[1]).expect("decode second");
        assert_eq!(first.len(), DEFAULT_CHUNK_BYTES);
        assert_eq!(second.len(), 5);
    }

    #[test]
    fn decode_b64_stdout_strips_whitespace_and_rejects_garbage() {
        let raw: Vec<u8> = (0..=255_u8).collect();
        let encoded = STANDARD.encode(&raw);
        // Device-side `base64` wraps lines; blank lines and mixed
        // whitespace must not corrupt the payload.
        let mut wrapped = String::new();
        for (index, ch) in encoded.chars().enumerate() {
            if index > 0 && index % 17 == 0 {
                wrapped.push('\n');
            }
            if index % 29 == 0 {
                wrapped.push(' ');
            }
            wrapped.push(ch);
        }
        wrapped.push_str("\r\n\t");
        assert_eq!(decode_b64_stdout(wrapped.as_bytes()).expect("decode"), raw);
        assert_eq!(
            decode_b64_stdout(b" \n\t").expect("empty"),
            Vec::<u8>::new()
        );
        assert_eq!(
            decode_b64_stdout(b"").expect("empty input"),
            Vec::<u8>::new()
        );
        assert!(decode_b64_stdout(b"not!base64!").is_err());
        assert!(decode_b64_stdout(b"a").is_err());
    }
}
