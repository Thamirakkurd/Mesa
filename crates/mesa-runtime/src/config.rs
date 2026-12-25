//! Tuning constants of the daemon.

use std::sync::OnceLock;
use std::time::Duration;

/// Bound on inbound `nativeOnMessage` frames waiting for the session actor.
pub const INBOUND_CAPACITY: usize = 1024;
/// Bound on stamped outbound frames waiting for the transport pump.
pub const OUTBOUND_CAPACITY: usize = 512;
/// Total capacity of the bounded PTY replay ring.
pub const PTY_RING_CAPACITY: usize = 256 * 1024;
/// Initial credit window handed to the client, in bytes.
pub const PTY_CREDIT_WINDOW: u32 = 128 * 1024;
/// Largest single `PtyChunk` payload.
pub const PTY_MAX_CHUNK: usize = 16 * 1024;
/// Ring tail replayed to a freshly attached renderer.
pub const PTY_REPLAY_TAIL: usize = 64 * 1024;
/// How often streamed text is sent to the page (~30 Hz).
pub const CHAT_TICK: Duration = Duration::from_millis(33);
/// How soon the rest of a large terminal output follows.
pub const PTY_TICK: Duration = Duration::from_millis(4);
/// How often the small jobs of the daemon run.
pub const CHORES_TICK: Duration = Duration::from_millis(1000);
/// How often the PPK monitor rescans `/proc` for descendants and zombies.
pub const PROC_SCAN_INTERVAL: Duration = Duration::from_secs(3);
/// How often the reaper polls for reaped children (SIGKILL telemetry).
pub const REAP_INTERVAL: Duration = Duration::from_millis(250);
/// GitHub Actions watcher cadence while enabled.
pub const CI_POLL_INTERVAL: Duration = Duration::from_secs(60);
/// Grace window in which a `SIGSYS` exit is retried with `PROOT_NO_SECCOMP=1`.
pub const SECCOMP_FALLBACK_WINDOW: Duration = Duration::from_secs(3);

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
// 2, 3 and 4 are no longer used.
/// Host event reporting whether an agent/pilot run is active (`1` while any
/// generation, harness or self-test run is live, `0` once none is). Kotlin
/// holds the partial WakeLock and foreground notification on it exactly like
/// the PTY session count; see `HOST_EVENT_PILOT_ACTIVE` in `MesaService.kt`.
pub const HOST_EVENT_PILOT_ACTIVE: u32 = 5;
/// Host event asking Kotlin to bind (`1`) or unbind (`0`) the isolated
/// `:speech` worker service using `<filesDir>/speech/request`.
pub const HOST_EVENT_SPEECH_WORKER: u32 = 6;
/// The same for the `:shape` helper of the 3D maker, with `<filesDir>/shape/request`.
pub const HOST_EVENT_SHAPE_WORKER: u32 = 7;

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

/// The number and the name of the version that is installed. The app tells them when it starts,
/// because the engine is built apart from it and cannot know them.
static APP_VERSION: OnceLock<(u32, String)> = OnceLock::new();

pub fn set_app_version(code: u32, name: String) {
    let _ = APP_VERSION.set((code, name));
}

/// 0 outside of the app.
pub fn app_version_code() -> u32 {
    APP_VERSION.get().map_or(0, |(code, _)| *code)
}

pub fn app_version_name() -> String {
    APP_VERSION
        .get()
        .map_or_else(|| "dev".to_owned(), |(_, name)| name.clone())
}
