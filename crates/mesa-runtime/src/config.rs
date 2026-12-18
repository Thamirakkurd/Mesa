//! Tuning constants for the Spike 1 daemon and the Spike 2 PPK monitor.

use std::time::Duration;

/// Bound on inbound `nativeOnMessage` frames waiting for the session actor.
pub const INBOUND_CAPACITY: usize = 1024;
/// Bound on stamped outbound frames waiting for the transport pump.
pub const OUTBOUND_CAPACITY: usize = 512;
/// How often the writer thread flushes buffered deltas.
pub const FLUSH_INTERVAL: Duration = Duration::from_millis(300);
/// Total capacity of the bounded PTY replay ring.
pub const PTY_RING_CAPACITY: usize = 256 * 1024;
/// Initial credit window handed to the client, in bytes.
pub const PTY_CREDIT_WINDOW: u32 = 128 * 1024;
/// Largest single `PtyChunk` payload.
pub const PTY_MAX_CHUNK: usize = 16 * 1024;
/// Ring tail replayed to a freshly attached renderer.
pub const PTY_REPLAY_TAIL: usize = 64 * 1024;
/// Maximum ANSI bytes generated per PTY tick.
pub const PTY_PRODUCE_BUDGET: usize = 32 * 1024;
/// Chat token batch cadence (~30 Hz coalescing at the wire boundary).
pub const CHAT_TICK: Duration = Duration::from_millis(33);
/// Pilot Live microphone timer: the meter, silence hints and Heard line. Armed
/// only while a Hands-free run exists, so it never wakes an idle daemon.
pub const PILOT_TICK: Duration = Duration::from_millis(250);
/// PTY production cadence (~250 Hz) while the stream has work; the timer is
/// not armed otherwise (see `PtyState::needs_tick`).
pub const PTY_TICK: Duration = Duration::from_millis(4);
/// Telemetry cadence.
pub const STATS_TICK: Duration = Duration::from_millis(1000);
/// How often the PPK monitor rescans `/proc` for descendants and zombies.
pub const PROC_SCAN_INTERVAL: Duration = Duration::from_secs(3);
/// How often the reaper polls for reaped children (SIGKILL telemetry).
pub const REAP_INTERVAL: Duration = Duration::from_millis(250);
/// GitHub Actions watcher cadence while enabled.
pub const CI_POLL_INTERVAL: Duration = Duration::from_secs(60);
/// Grace window in which a `SIGSYS` exit is retried with `PROOT_NO_SECCOMP=1`.
pub const SECCOMP_FALLBACK_WINDOW: Duration = Duration::from_secs(3);
/// Descendant count that flags a likely phantom-process-kill event.
///
/// The verification HUD mirrors this threshold with its own warn badge.
pub const DESCENDANT_WARN: u32 = 20;

/// Maximum time spent in each `SIGHUP`/`SIGTERM`/`SIGKILL` teardown stage.
pub const TEARDOWN_STAGE_WAIT: Duration = Duration::from_millis(250);
/// Poll cadence while waiting for a teardown stage to finish.
pub const TEARDOWN_POLL: Duration = Duration::from_millis(10);
/// Bound on PTY output chunks queued for the session actor.
pub const SHELL_OUTPUT_CHANNEL: usize = 8;
/// Read size used by the PTY reader thread (one max-size wire chunk).
pub const SHELL_READ_CHUNK: usize = PTY_MAX_CHUNK;
/// Host event carrying the current number of active PTY sessions.
pub const HOST_EVENT_SESSIONS: u32 = 1;
/// Host event asking Kotlin to request a battery-optimization exemption.
pub const HOST_EVENT_REQUEST_BATTERY_EXEMPTION: u32 = 2;
// 3 is reserved (removed Google OAuth); 4 is reserved (unused).
/// Host event reporting whether an agent/pilot run is active (`1` while any
/// generation, harness or self-test run is live, `0` once none is). Kotlin
/// holds the partial WakeLock and foreground notification on it exactly like
/// the PTY session count; see `HOST_EVENT_PILOT_ACTIVE` in `MesaService.kt`.
pub const HOST_EVENT_PILOT_ACTIVE: u32 = 5;

/// Newest messages replayed into a freshly attached renderer.
pub const APP_MESSAGE_LIMIT: usize = 200;
/// Sessions listed in the snapshot and navigation drawer.
pub const APP_SESSION_LIMIT: usize = 200;
/// Page size used by `LoadOlderMessages` replay.
pub const PAGE_LIMIT: usize = 100;
/// Maximum number of characters kept from a user-supplied session title.
pub const MAX_TITLE_CHARS: usize = 120;
/// Upper bound on model ids persisted per provider (refreshed catalog,
/// which is itself capped at 200 ids, merged with manually added models).
pub const MAX_CUSTOM_MODELS: usize = 512;
/// Idle window for one provider SSE stream before the turn is failed.
pub const GEN_IDLE_TIMEOUT: Duration = Duration::from_secs(120);
/// TCP/TLS connect budget for a provider request.
pub const GEN_CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// How often in-flight text is checkpointed into the SQLite WAL.
pub const GEN_CHECKPOINT: Duration = Duration::from_millis(1000);
/// Replayed history turns sent with one generation request.
pub const HISTORY_LIMIT: usize = 64;
/// Reject user turns larger than this many UTF-8 bytes.
pub const MAX_USER_TEXT_BYTES: usize = 200 * 1024;

/// Git sha of this daemon build, injected by CI (`dev` for local builds).
pub const DAEMON_SHA: &str = match option_env!("MESA_GIT_SHA") {
    Some(s) => s,
    None => "dev",
};

/// Monotonic version code injected by CI alongside the Gradle versionCode.
pub fn app_version_code() -> u32 {
    option_env!("MESA_VERSION_CODE")
        .and_then(|value| value.parse::<u32>().ok())
        .unwrap_or(0)
}

/// Human-readable version injected by CI; `dev` for local builds.
pub const APP_VERSION_NAME: &str = match option_env!("MESA_VERSION_NAME") {
    Some(s) => s,
    None => "dev",
};
