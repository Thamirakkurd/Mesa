//! Single-process daemon lifecycle and epoch-fenced frame pump.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use mesa_core::{ConversationStore, ProcEvent, ProcEventKind, SqliteStore, Store};
use mesa_proto::{is_mcp_secret_id, is_vault_id, peek_epoch};
use tokio::runtime::{Builder, Runtime};
use tokio::sync::mpsc;
use tokio::task::JoinHandle as TokioJoinHandle;

use crate::assistant::voice::MicSound;
use crate::config::{INBOUND_CAPACITY, OUTBOUND_CAPACITY};
use crate::error::DaemonError;
use crate::host::{HostStatus, OsExitReason};
use crate::session::{LiveNews, Session, SessionCmd};
use crate::shared::Shared;
use crate::shell::ShellLauncher;
use crate::transport::Transport;
use crate::writer::{spawn_writer, WriterCmd};

/// Bounded PCM chunk buffer: high-rate mic audio never starves control commands.
const ASSISTANT_AUDIO_CAPACITY: usize = 128;

/// One unconsumed MediaProjection frame awaiting delivery to `Session`.
pub struct PendingMediaFrame {
    pub run_id: u64,
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// Latest-frame-wins slot for MediaProjection screenshots.
pub struct LatestFrameSlot {
    pub slot: Mutex<Option<PendingMediaFrame>>,
    pub notify: tokio::sync::Notify,
}

impl Default for LatestFrameSlot {
    fn default() -> Self {
        Self {
            slot: Mutex::new(None),
            notify: tokio::sync::Notify::new(),
        }
    }
}

/// Owns the writer thread, the Tokio runtime and the session actor.
pub struct MesaDaemon {
    shared: Arc<Shared>,
    cmd_tx: mpsc::UnboundedSender<SessionCmd>,
    inbound_tx: mpsc::Sender<Vec<u8>>,
    writer_tx: std::sync::mpsc::Sender<WriterCmd>,
    assistant_audio_tx: mpsc::Sender<MicSound>,
    assistant_frame_slot: Arc<LatestFrameSlot>,
    /// Highest already-persisted OS exit timestamp, for cold-start dedupe.
    last_os_exit_at: AtomicU64,
    runtime: Mutex<Option<Runtime>>,
    session: Mutex<Option<TokioJoinHandle<()>>>,
    writer: Mutex<Option<JoinHandle<()>>>,
}

impl MesaDaemon {
    /// Open the store and start all background workers.
    pub fn start(db_path: &Path, transport: Arc<dyn Transport>) -> Result<Arc<Self>, DaemonError> {
        // Orphaned guest processes must re-parent here so `ReapMode::All` can
        // collect them; on host builds no subreaper is installed.
        #[cfg(target_os = "android")]
        {
            if unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) } != 0 {
                log::error!(
                    "PR_SET_CHILD_SUBREAPER failed: {}",
                    std::io::Error::last_os_error()
                );
            }
        }

        // rustls has no compiled-in default provider: the WebSocket backends
        // would panic on their first TLS handshake without this. Installing it
        // twice is harmless (the second call returns an error we ignore).
        //
        // `ring` is the provider this build targets, and it has no post-quantum
        // key-exchange group (only X25519/P-256/P-384), so the deprecation note
        // cannot be acted on here without switching crypto backends.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();

        let mut store = SqliteStore::open(db_path)?;
        let interrupted_messages = store.mark_streaming_messages_interrupted()?;
        if interrupted_messages > 0 {
            log::info!("marked {interrupted_messages} streaming messages as interrupted");
        }
        let data_dir = db_path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        let shared = Arc::new(Shared::new(transport, data_dir));
        // Seed the HUD before the store moves to the writer thread. Kotlin
        // re-forwards the same record on every cold start; the timestamp gate
        // in `record_os_exit_reason` keeps it from being persisted twice.
        if let Some(event) = store.latest_proc_event(ProcEventKind::OsExitReason)? {
            shared.set_last_os_exit(OsExitReason {
                reason: event.code as i32,
                status: 0,
                at_ms: event.at_ms,
                description: event.detail,
            });
        }
        let last_os_exit_at =
            AtomicU64::new(shared.last_os_exit().map_or(0, |reason| reason.at_ms));

        let (writer_tx, writer_handle) = spawn_writer(store, db_path.to_path_buf())?;
        // Provider streams use reqwest/hyper, which need Tokio's IO driver in
        // addition to timers; without it a generation cannot open a socket.
        let runtime = Builder::new_multi_thread()
            .worker_threads(4)
            .thread_name("mesa-tokio")
            .enable_all()
            .build()?;

        // Bind the loopback MCP bridge before the actor starts so an early
        // `agy`/`claude` MCP handshake cannot race the daemon boot.
        let pilot_port = runtime
            .block_on(crate::pilot::bridge::start_pilot_bridge_full(
                shared.pilot(),
                shared.desk().clone(),
                Some(shared.programs_port()),
                Some(shared.kling()),
                Some(shared.web_mcp()),
                Some(shared.agents()),
                shared.remote_mcp(),
            ))
            .unwrap_or_else(|err| {
                log::error!("mesa-pilot bridge did not start: {err}");
                0
            });
        if pilot_port > 0 {
            shared.set_pilot_port(pilot_port);
        }

        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (inbound_tx, inbound_rx) = mpsc::channel(INBOUND_CAPACITY);
        let (outbound_tx, outbound_rx) = mpsc::channel(OUTBOUND_CAPACITY);
        let (assistant_audio_tx, assistant_audio_rx) = mpsc::channel(ASSISTANT_AUDIO_CAPACITY);
        let assistant_frame_slot = Arc::new(LatestFrameSlot::default());

        let mut session = Session::new(Arc::clone(&shared), writer_tx.clone(), outbound_tx);
        session.set_assistant_media_channels(assistant_audio_rx, Arc::clone(&assistant_frame_slot));
        let session_handle = runtime.spawn(session.run(cmd_rx, inbound_rx));

        let pump_shared = Arc::clone(&shared);
        runtime.spawn(pump_loop(pump_shared, outbound_rx));

        Ok(Arc::new(Self {
            shared,
            cmd_tx,
            inbound_tx,
            writer_tx,
            assistant_audio_tx,
            assistant_frame_slot,
            last_os_exit_at,
            runtime: Mutex::new(Some(runtime)),
            session: Mutex::new(Some(session_handle)),
            writer: Mutex::new(Some(writer_handle)),
        }))
    }

    /// Begin a new client generation and trigger snapshot/ring replay.
    pub fn attach_client(&self) -> u64 {
        let epoch = self.shared.bump_epoch();
        let _ = self.cmd_tx.send(SessionCmd::Reattach { epoch });
        epoch
    }

    /// Non-blocking inbound handoff used directly on the JNI callback thread.
    pub fn on_message(&self, frame: Vec<u8>) -> bool {
        self.inbound_tx.try_send(frame).is_ok()
    }

    pub fn epoch(&self) -> u64 {
        self.shared.current_epoch()
    }

    /// Store the concrete Android application id reported by `MesaService`.
    ///
    /// The generated `rish` script is rewritten for the new id, and the `.dev`
    /// flavor flag is republished so the UI can show its badge.
    pub fn set_app_id(&self, app_id: &str) {
        if self.shared.set_app_id(app_id) {
            let _ = self.cmd_tx.send(SessionCmd::PublishApp);
        }
    }

    /// Install the launcher used for the next Spike 2 shell session.
    pub fn configure_shell(&self, launcher: ShellLauncher) {
        self.shared.set_launcher(launcher);
        // A completed Ubuntu install persists across restarts; reuse it instead
        // of falling back to Alpine on every cold start.
        self.shared.activate_ubuntu_rootfs();
        let _ = self.cmd_tx.send(SessionCmd::HealthNow);
        // A persisted Ubuntu tree may only become reachable now.
        let _ = self.cmd_tx.send(SessionCmd::SyncMcp);
        // On device, top up the Ubuntu rootfs in the background when missing.
        // Host-only tests must never touch the network here.
        #[cfg(target_os = "android")]
        let _ = self.cmd_tx.send(SessionCmd::EnsureUbuntu { force: false });
    }

    /// Load a host-decrypted key into the in-memory vault and republish state.
    ///
    /// Returns `false` for an unknown vault id (provider or secret slot).
    ///
    /// This is the load path: the host already owns the encrypted record, so
    /// nothing is re-persisted here.
    pub fn set_provider_key(&self, provider_id: &str, api_key: &str) -> bool {
        if !is_vault_id(provider_id) {
            return false;
        }
        // The host loads every stored key in one startup batch; an unchanged
        // value must not trigger another full PublishApp broadcast.
        let unchanged = self.shared.provider_key(provider_id).as_deref() == Some(api_key.trim())
            || (api_key.trim().is_empty() && self.shared.provider_key(provider_id).is_none());
        if unchanged {
            return true;
        }
        self.shared.set_provider_key(provider_id, api_key);
        let _ = self.cmd_tx.send(SessionCmd::PublishApp);
        if is_mcp_secret_id(provider_id) {
            // Vault keys load after the boot-time sync; refresh resolved secrets.
            let _ = self.cmd_tx.send(SessionCmd::SyncMcp);
        }
        true
    }

    /// Mirror Kotlin's rootfs/launcher setup progress into the HUD.
    pub fn report_shell_setup(&self, status: String) {
        self.shared.set_shell_setup(status);
        let _ = self.cmd_tx.send(SessionCmd::HealthNow);
    }

    /// Mirror a host action result back into the actor (never carries a secret).
    pub fn report_host_notice(&self, scope: String, ok: bool, text: String) -> bool {
        self.cmd_tx
            .send(SessionCmd::HostNotice { scope, ok, text })
            .is_ok()
    }

    /// Forward a pilot notification/overlay action (`stop` /
    /// `back_to_mesa`) from the host shims to the actor. Non-secret.
    pub fn pilot_action(&self, action: &str) {
        let _ = self.cmd_tx.send(SessionCmd::PilotAction {
            action: action.to_owned(),
        });
    }

    /// Microphone audio from the host audio shim, and how much of the assistant's
    /// own voice the speaker had played by then. Returns false only when no
    /// run is active or the session channel is closed; a momentary full queue
    /// drops the single 20 ms chunk instead of killing the microphone thread.
    pub fn assistant_audio_in(&self, pcm: Vec<u8>, spoken_ms: usize) -> bool {
        let run_id = self.shared.microphone_owner();
        if run_id == 0 {
            return false;
        }
        match self.assistant_audio_tx.try_send(MicSound {
            run_id,
            pcm,
            spoken_ms,
        }) {
            Ok(()) | Err(mpsc::error::TrySendError::Full(_)) => true,
            Err(mpsc::error::TrySendError::Closed(_)) => false,
        }
    }

    /// One MediaProjection frame. Latest frame replaces any unconsumed frame so
    /// screenshots never pile up or starve Stop/Deny commands.
    pub fn assistant_frame(&self, jpeg: Vec<u8>, width: u32, height: u32) -> bool {
        let run_id = self.shared.active_assistant_run_id();
        if run_id == 0 {
            return false;
        }
        let mut guard = self
            .assistant_frame_slot
            .slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *guard = Some(PendingMediaFrame {
            run_id,
            jpeg,
            width,
            height,
        });
        drop(guard);
        self.assistant_frame_slot.notify.notify_one();
        true
    }

    /// Forward real Android microphone/AudioRecord state straight to Session.
    pub fn assistant_audio_state(
        &self,
        run_id: u64,
        request_id: u64,
        state: String,
        message: String,
    ) {
        let _ = self.cmd_tx.send(SessionCmd::AssistantAudioState {
            run_id,
            request_id,
            state,
            message,
        });
    }

    /// The user's answer to a pending confirmation.
    pub fn assistant_confirm_reply(&self, confirm_id: String, approved: bool) {
        let _ = self.cmd_tx.send(SessionCmd::AssistantConfirmReply {
            confirm_id,
            approved,
        });
    }

    /// Text typed (or dictated) in the floating dock. Returns false when the
    /// daemon is gone, so the dock can clear its input only on success.
    pub fn assistant_text(&self, text: String) -> bool {
        self.cmd_tx.send(SessionCmd::AssistantText { text }).is_ok()
    }

    /// Something happened with the app or website in Draft UI.
    pub fn live_news(&self, news: LiveNews) {
        let _ = self.cmd_tx.send(SessionCmd::LiveNews(news));
    }

    /// Forward one `SpeechRecognizer` callback (`partial` | `final` |
    /// `error`, plain strings only) from the host shim to the actor.
    pub fn speech_event(&self, kind: &str, text: &str) {
        let _ = self.cmd_tx.send(SessionCmd::SpeechEvent {
            kind: kind.to_owned(),
            text: text.to_owned(),
        });
    }

    /// Forward one non-secret Kling WebView callback (`status` | `trace` |
    /// `notice`) from Android `KlingSheet` to the actor.
    pub fn kling_event(&self, kind: &str, payload: &str) {
        let _ = self.cmd_tx.send(SessionCmd::KlingEvent {
            kind: kind.to_owned(),
            payload: payload.to_owned(),
        });
    }

    /// Forward one non-secret research WebView callback (`status` | `notice` |
    /// `error`) from Android `WebMcpSheet` to the actor.
    pub fn web_mcp_event(&self, site: &str, kind: &str, payload: &str) {
        let _ = self.cmd_tx.send(SessionCmd::WebMcpEvent {
            site: site.to_owned(),
            kind: kind.to_owned(),
            payload: payload.to_owned(),
        });
    }

    /// Complete one in-flight Reddit/X/YouTube WebView RPC directly on the shared router.
    pub fn web_mcp_rpc_result(&self, req_id: &str, ok: bool, payload: String) -> bool {
        self.shared.web_mcp().complete_rpc(req_id, ok, payload)
    }

    /// Forward a SAF-picked file's staged app-private path to the actor.
    pub fn report_file_picked(&self, request_id: String, path: String, name: String, mime: String) {
        let _ = self.cmd_tx.send(SessionCmd::FilePicked {
            request_id,
            path,
            name,
            mime,
        });
    }

    /// Mirror the latest Kotlin host lifecycle flags into the HUD.
    pub fn report_host_status(&self, status: HostStatus) {
        let previous = self.shared.set_host_status(status);
        let _ = self.cmd_tx.send(SessionCmd::HealthNow);
        // Missed/throttled deltas while backgrounded are reconciled against
        // SQLite + live gens. `PublishApp` keeps client_epoch unchanged, so
        // the xterm.js instance is not reset on resume.
        if Shared::entered_foreground(&previous, &status) {
            let _ = self.cmd_tx.send(SessionCmd::PublishApp);
        }
    }

    /// Mirror an OS-reported exit reason, persisting only newer observations.
    ///
    /// Kotlin forwards the last historical exit on every cold start, so a
    /// timestamp no greater than the seeded one is shown but not written twice.
    pub fn record_os_exit_reason(&self, reason: OsExitReason) {
        let at_ms = reason.at_ms;
        if at_ms > self.last_os_exit_at.fetch_max(at_ms, Ordering::SeqCst) {
            let _ = self.writer_tx.send(WriterCmd::ProcEvent(ProcEvent {
                kind: ProcEventKind::OsExitReason,
                pid: 0,
                code: i64::from(reason.reason),
                detail: reason.description.clone(),
                at_ms,
            }));
        }
        self.shared.set_last_os_exit(reason);
        let _ = self.cmd_tx.send(SessionCmd::HealthNow);
    }

    /// Synchronously ask the actor to stop every shell; `None` on timeout.
    pub fn stop_sessions(&self) -> Option<u32> {
        let (done, reply) = std_mpsc::channel();
        self.cmd_tx.send(SessionCmd::StopSessions { done }).ok()?;
        reply.recv_timeout(Duration::from_secs(3)).ok()
    }

    /// Stop actors first, then the writer, never holding a lock across work.
    pub fn shutdown(&self) {
        let _ = self.cmd_tx.send(SessionCmd::Shutdown);
        let runtime = self
            .runtime
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let session = self
            .session
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(runtime) = runtime {
            await_session(&runtime, session);
            runtime.shutdown_timeout(Duration::from_millis(500));
        }
        let _ = self.writer_tx.send(WriterCmd::Shutdown);
        let writer = self
            .writer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(handle) = writer {
            if handle.join().is_err() {
                log::error!("sqlite writer thread panicked");
            }
        }
    }
}

/// Give the session actor a bounded window to finish shell teardown.
fn await_session(runtime: &Runtime, session: Option<TokioJoinHandle<()>>) {
    if let Some(session) = session {
        runtime.block_on(async {
            let _ = tokio::time::timeout(Duration::from_secs(2), session).await;
        });
    }
}

async fn pump_loop(shared: Arc<Shared>, mut outbound_rx: mpsc::Receiver<Vec<u8>>) {
    while let Some(bytes) = outbound_rx.recv().await {
        let current = shared.current_epoch();
        let fresh = matches!(peek_epoch(&bytes), Some(epoch) if epoch == current && current != 0);
        if !fresh {
            continue;
        }
        if let Err(err) = shared.transport.send(&bytes) {
            log::error!("outbound delivery failed: {err}");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn foreground_report_replays_app_snapshot_only_on_resume() {
        let transport = Arc::new(crate::transport::RecordingTransport::default());
        let shared = Arc::new(Shared::new(transport, PathBuf::from(".")));
        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
        let daemon = MesaDaemon {
            shared,
            cmd_tx,
            inbound_tx: mpsc::channel(INBOUND_CAPACITY).0,
            writer_tx: std_mpsc::channel().0,
            assistant_audio_tx: mpsc::channel(ASSISTANT_AUDIO_CAPACITY).0,
            assistant_frame_slot: Arc::new(LatestFrameSlot::default()),
            last_os_exit_at: AtomicU64::new(0),
            runtime: Mutex::new(None),
            session: Mutex::new(None),
            writer: Mutex::new(None),
        };
        let background = HostStatus {
            ui_foreground: false,
            fgs_active: true,
            battery_exempt: true,
        };
        let foreground = HostStatus {
            ui_foreground: true,
            ..background
        };
        daemon.report_host_status(background);
        assert!(matches!(cmd_rx.try_recv(), Ok(SessionCmd::HealthNow)));
        assert!(cmd_rx.try_recv().is_err());
        daemon.report_host_status(foreground);
        assert!(matches!(cmd_rx.try_recv(), Ok(SessionCmd::HealthNow)));
        assert!(matches!(cmd_rx.try_recv(), Ok(SessionCmd::PublishApp)));
        assert!(cmd_rx.try_recv().is_err());
        daemon.report_host_status(background);
        assert!(matches!(cmd_rx.try_recv(), Ok(SessionCmd::HealthNow)));
        assert!(cmd_rx.try_recv().is_err());
        daemon.report_host_status(foreground);
        assert!(matches!(cmd_rx.try_recv(), Ok(SessionCmd::HealthNow)));
        assert!(matches!(cmd_rx.try_recv(), Ok(SessionCmd::PublishApp)));
        assert!(cmd_rx.try_recv().is_err());
    }
}
