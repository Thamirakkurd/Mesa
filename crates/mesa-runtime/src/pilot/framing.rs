//! Packing one shell command so that its result survives Shizuku's shell.
//!
//! Up to version 13.6, that shell loses what a command writes to its error stream, and
//! scatters the output over both streams. (Two of its threads read the output, and none
//! the errors. Fixed in its source in November 2026.) So Mesa collects both streams in
//! one pipe, and a packed command puts everything on its output: what it printed, then
//! `\n<marker>:<exit code>\n`, then its errors, then `\n<marker>\n`.
//!
//! The command itself travels as base64, so quotes and newlines are safe.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::{engine::general_purpose::STANDARD, Engine as _};

use super::rish::RishOutput;

/// Raw bytes of a file sent in one command, when a file has to travel that way.
///
/// Linux allows 128 KiB for one argument, and these bytes become base64 twice.
pub const DEFAULT_CHUNK_BYTES: usize = 64 * 1024;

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

/// Pack `cmd` into one line of shell that ends within `limit_secs`.
///
/// `input` says whether the command reads the shell's own input. For a shell that lives
/// on, it must not: that input holds the next commands.
pub fn wrap_command(cmd: &str, marker: &str, limit_secs: u32, input: bool) -> String {
    let encoded = STANDARD.encode(cmd.as_bytes());
    let input = if input { "" } else { " </dev/null" };
    // `e` collects the errors, while the output goes straight out through stream 3.
    // `echo` is part of the shell, and so has no limit on the length of the errors.
    format!(
        "{{ e=$(timeout -s KILL {limit_secs} sh -c \"$(printf %s '{encoded}' | base64 -d)\"\
         {input} 2>&1 >&3); }} 3>&1; printf '\\n{marker}:%d\\n' $?; echo \"$e\"; \
         printf '\\n{marker}\\n'"
    )
}

/// First offset of `needle` in `haystack`, used for byte-level searches.
fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Take the result of a packed command out of what arrived. `None` until all of it did.
pub fn split_output(buf: &[u8], marker: &str) -> Option<RishOutput> {
    let code_mark = format!("\n{marker}:");
    let at = find_bytes(buf, code_mark.as_bytes())?;
    let rest = &buf[at + code_mark.len()..];
    let end = find_bytes(rest, format!("\n{marker}").as_bytes())?;
    let rest = &rest[..end];
    let line = rest.iter().position(|byte| *byte == b'\n')?;
    let code = std::str::from_utf8(&rest[..line])
        .ok()?
        .trim()
        .parse()
        .ok()?;
    let errors = String::from_utf8_lossy(&rest[line + 1..]);
    Some(RishOutput {
        code,
        stdout: buf[..at].to_vec(),
        stderr: errors.trim_end_matches('\n').to_owned(),
    })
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
        chunk_b64, decode_b64_stdout, new_marker, split_output, tail_chars, wrap_command,
        PilotError, PilotPhase, DEFAULT_CHUNK_BYTES,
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

    /// What `sh` prints for a packed command.
    fn run(cmd: &str, marker: &str) -> Vec<u8> {
        std::process::Command::new("sh")
            .arg("-c")
            .arg(wrap_command(cmd, marker, 6, false))
            .output()
            .expect("sh")
            .stdout
    }

    #[test]
    fn a_packed_command_is_one_line_and_keeps_every_character() {
        let cmd = "echo \"hi\"\nprintf '%s' 'quoted text'";
        let marker = new_marker();
        let wrapped = wrap_command(cmd, &marker, 6, false);
        assert!(!wrapped.contains('\n'));
        assert_eq!(
            STANDARD.decode(embedded_payload(&wrapped)).expect("decode"),
            cmd.as_bytes()
        );
        let output = split_output(&run(cmd, &marker), &marker).expect("complete");
        assert_eq!(output.stdout, b"hi\nquoted text");
    }

    #[test]
    fn output_errors_and_exit_code_share_one_stream() {
        let marker = new_marker();
        let printed = run(
            "printf 'a\\0b\\n'; echo oops >&2; echo twice >&2; exit 7",
            &marker,
        );
        let output = split_output(&printed, &marker).expect("complete");
        assert_eq!(output.stdout, b"a\0b\n");
        assert_eq!(output.stderr, "oops\ntwice");
        assert_eq!(output.code, 7);
        let silent = split_output(&run("true", &marker), &marker).expect("complete");
        assert_eq!((silent.code, silent.stderr.as_str()), (0, ""));
        assert!(silent.stdout.is_empty());
    }

    #[test]
    fn a_result_is_only_taken_when_all_of_it_arrived() {
        let marker = new_marker();
        let printed = run("echo out; echo err >&2", &marker);
        let last = printed.len() - 1; // The final newline may be missing.
        for cut in 0..last {
            assert!(split_output(&printed[..cut], &marker).is_none(), "{cut}");
        }
        assert!(split_output(&printed[..last], &marker).is_some());
        assert!(split_output(&printed, "another marker").is_none());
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
    fn a_chunk_fits_into_one_argument_even_when_packed() {
        let chunk = STANDARD.encode(vec![7; DEFAULT_CHUNK_BYTES]);
        let command = format!("printf %s '{chunk}' | base64 -d >> /data/local/tmp/some-name.apk");
        assert!(STANDARD.encode(command).len() < 128 * 1024);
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
