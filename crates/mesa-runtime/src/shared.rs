//! Process-wide state shared by the session actor and the outbound pump.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use mesa_proto::{encode_daemon_frame, DaemonBody, ProtoError};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use crate::host::{HostStatus, OsExitReason};
use crate::own_tasks::{DeskAsk, DeskPort};
use crate::programs::{ProgramNeed, ProgramsPort};
use crate::shell::ShellLauncher;
use crate::transport::Transport;

/// Epoch fencing, monotonic sequencing and lock-free telemetry.
pub struct Shared {
    epoch: AtomicU64,
    seq: AtomicU64,
    host: Mutex<HostStatus>,
    launcher: Mutex<Option<ShellLauncher>>,
    shell_setup: Mutex<String>,
    last_os_exit: Mutex<Option<OsExitReason>>,
    /// Decrypted provider keys, resident only in daemon memory.
    provider_keys: Mutex<HashMap<String, String>>,
    /// Loopback URL ports recently printed to a PTY (`(port, seen_ms)`),
    /// newest last, capped at 16; Tier 3 discovery hints. Ports only —
    /// the PTY text itself is never retained here.
    recent_pty_ports: Mutex<VecDeque<(u16, u64)>>,
    /// App-private data directory: parent of the SQLite file.
    data_dir: PathBuf,
    /// Serializes guest install/toolchain jobs that contend for the apt lock.
    guest_jobs: crate::ubuntu::GuestJobs,
    /// Concrete Android application id reported by the host.
    app_id: Mutex<String>,
    /// First-party Shizuku host bridge shared with the MCP listener.
    pilot: Arc<crate::pilot::PilotService>,
    /// Built-in Kling AI consumer session state and sanitized route trace.
    kling: Arc<crate::kling::KlingService>,
    /// Built-in Reddit, X and YouTube WebView research MCP router.
    web_mcp: Arc<crate::web_mcp::WebMcpService>,
    /// Built-in Orchestrator V3 (`mesa-agents`) delegation service.
    agents: Arc<crate::agents::AgentsService>,
    /// The user's remote MCP servers, for the CLIs that reach them through the bridge.
    remote_mcp: Arc<crate::mcp::remote::RemoteServers>,
    /// Loopback port of the daemon's MCP bridge; 0 until it is bound.
    pilot_port: AtomicU16,
    /// The way to the triggers and tasks of models, and what comes out at its end.
    desk: DeskPort,
    desk_asks: Mutex<Option<UnboundedReceiver<DeskAsk>>>,
    /// The same for programs that somebody in Linux needs.
    needs: UnboundedSender<ProgramNeed>,
    needed: Mutex<Option<UnboundedReceiver<ProgramNeed>>>,
    /// Managed local `llama-server` child (guest vroot, loopback only).
    local_llm: Arc<crate::local_llm::LocalLlmService>,
    /// Managed local `whisper-server` child (guest vroot, loopback only).
    whisper_server: Arc<crate::voice_server::WhisperServerService>,
    /// Managed warm Vekol Kurdish TTS worker (guest vroot, loopback only).
    vekol_server: Arc<crate::tts::VekolServerService>,
    /// Warm in-process cache for on-device TinyASR models.
    tinyasr: Arc<crate::tinyasr::TinyAsrService>,
    /// Active Assistant run id (0 when idle). Lets JNI media callbacks reject
    /// stale PCM/frames immediately without queuing onto the control channel.
    assistant_run_id: AtomicU64,
    dictation_id: AtomicU64,
    pub transport: Arc<dyn Transport>,
}

impl Shared {
    pub fn new(transport: Arc<dyn Transport>, data_dir: PathBuf) -> Self {
        let app_id = crate::pilot::rish::DEFAULT_APP_ID.to_owned();
        let pilot = Arc::new(crate::pilot::PilotService::new(&data_dir, &app_id));
        Self::build(transport, data_dir, app_id, pilot)
    }

    #[cfg(test)]
    pub(crate) fn with_pilot(
        transport: Arc<dyn Transport>,
        data_dir: PathBuf,
        pilot: Arc<crate::pilot::PilotService>,
    ) -> Self {
        let app_id = pilot.app_id();
        Self::build(transport, data_dir, app_id, pilot)
    }

    fn build(
        transport: Arc<dyn Transport>,
        data_dir: PathBuf,
        app_id: String,
        pilot: Arc<crate::pilot::PilotService>,
    ) -> Self {
        let (desk, desk_asks) = DeskPort::new();
        let (needs, needed) = tokio::sync::mpsc::unbounded_channel();
        let whisper_server = Arc::new(crate::voice_server::WhisperServerService::new());
        let web_mcp = Arc::new(crate::web_mcp::WebMcpService::new(Arc::clone(&transport)));
        web_mcp.set_transcript_runtime(data_dir.clone(), Arc::clone(&whisper_server));
        let kling = Arc::new(crate::kling::KlingService::new(data_dir.join("workspace")));
        let agents = Arc::new(crate::agents::AgentsService::new(Arc::clone(&web_mcp)));
        Self {
            epoch: AtomicU64::new(0),
            seq: AtomicU64::new(0),
            host: Mutex::new(HostStatus::default()),
            launcher: Mutex::new(None),
            shell_setup: Mutex::new(String::new()),
            last_os_exit: Mutex::new(None),
            provider_keys: Mutex::new(HashMap::new()),
            recent_pty_ports: Mutex::new(VecDeque::new()),
            data_dir,
            guest_jobs: crate::ubuntu::GuestJobs::default(),
            app_id: Mutex::new(app_id),
            pilot,
            kling,
            web_mcp,
            agents,
            remote_mcp: Arc::default(),
            pilot_port: AtomicU16::new(0),
            desk,
            desk_asks: Mutex::new(Some(desk_asks)),
            needs,
            needed: Mutex::new(Some(needed)),
            local_llm: Arc::new(crate::local_llm::LocalLlmService::new()),
            whisper_server,
            vekol_server: Arc::new(crate::tts::VekolServerService::new()),
            tinyasr: Arc::new(crate::tinyasr::TinyAsrService::new()),
            assistant_run_id: AtomicU64::new(0),
            dictation_id: AtomicU64::new(0),
            transport,
        }
    }

    /// Record the active Assistant run id (0 when no run is active).
    pub fn set_assistant_run_id(&self, run_id: u64) {
        self.assistant_run_id.store(run_id, Ordering::SeqCst);
    }

    /// The active Assistant run id, or 0 when idle.
    pub fn active_assistant_run_id(&self) -> u64 {
        self.assistant_run_id.load(Ordering::SeqCst)
    }

    /// The microphone is open for the chat box or a lesson (0 when it is not).
    pub fn set_dictation_id(&self, id: u64) {
        self.dictation_id.store(id, Ordering::SeqCst);
    }

    /// Whom the microphone belongs to now, or 0.
    pub fn microphone_owner(&self) -> u64 {
        match self.dictation_id.load(Ordering::SeqCst) {
            0 => self.active_assistant_run_id(),
            id => id,
        }
    }

    /// App-private root that holds the SQLite file, workspace and rootfs.
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// Directory that holds all project folders and the vroot `/workspace`.
    pub fn workspace_root(&self) -> PathBuf {
        self.data_dir.join("workspace")
    }

    /// Clone of the guest-job queue handle used to serialize apt/dpkg work.
    pub fn guest_jobs(&self) -> crate::ubuntu::GuestJobs {
        self.guest_jobs.clone()
    }

    /// Shared handle to the managed local `llama-server` service.
    pub fn local_llm(&self) -> Arc<crate::local_llm::LocalLlmService> {
        Arc::clone(&self.local_llm)
    }

    /// Shared handle to the managed persistent `whisper-server` service.
    pub fn whisper_server(&self) -> Arc<crate::voice_server::WhisperServerService> {
        Arc::clone(&self.whisper_server)
    }

    /// Shared handle to the managed warm Vekol Kurdish TTS worker.
    pub fn vekol_server(&self) -> Arc<crate::tts::VekolServerService> {
        Arc::clone(&self.vekol_server)
    }

    /// Shared handle to the warm in-process TinyASR model cache.
    pub fn tinyasr(&self) -> Arc<crate::tinyasr::TinyAsrService> {
        Arc::clone(&self.tinyasr)
    }

    /// Shared handle to the built-in Kling AI consumer bridge state.
    pub fn kling(&self) -> Arc<crate::kling::KlingService> {
        Arc::clone(&self.kling)
    }

    /// Shared handle to the built-in Orchestrator V3 (`mesa-agents`) delegation service.
    pub fn agents(&self) -> Arc<crate::agents::AgentsService> {
        Arc::clone(&self.agents)
    }

    pub fn remote_mcp(&self) -> Arc<crate::mcp::remote::RemoteServers> {
        Arc::clone(&self.remote_mcp)
    }

    /// Shared handle to the built-in Reddit, X and YouTube research MCP router.
    pub fn web_mcp(&self) -> Arc<crate::web_mcp::WebMcpService> {
        Arc::clone(&self.web_mcp)
    }

    /// Epoch stamped onto frames produced right now.
    pub fn current_epoch(&self) -> u64 {
        self.epoch.load(Ordering::SeqCst)
    }

    /// Start a new client generation; returns the freshly minted epoch.
    pub fn bump_epoch(&self) -> u64 {
        self.epoch.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Monotonic daemon sequence number, starting at 1.
    pub fn next_seq(&self) -> u64 {
        self.seq.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Frame a body with the current epoch and encode it for the transport.
    pub fn stamp(&self, body: DaemonBody) -> Result<Vec<u8>, ProtoError> {
        let frame = mesa_proto::DaemonFrame {
            client_epoch: self.current_epoch(),
            seq: self.next_seq(),
            body,
        };
        encode_daemon_frame(&frame)
    }

    /// Host lifecycle snapshot; the guard is dropped before returning.
    pub fn host_status(&self) -> HostStatus {
        *self.host.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Replace the host lifecycle snapshot.
    ///
    /// This is the single chokepoint for host reports (`nativeReportHostStatus`
    /// reaches it via `Daemon::report_host_status`), so the pilot mirror is
    /// updated here immediately — rendered pilot errors then name the real
    /// fgs/foreground values without waiting for the session health tick.
    /// Returns the previous snapshot so callers can detect a background→
    /// foreground transition and replay a missed app snapshot.
    pub fn set_host_status(&self, status: HostStatus) -> HostStatus {
        let previous = std::mem::replace(
            &mut *self.host.lock().unwrap_or_else(PoisonError::into_inner),
            status,
        );
        self.pilot
            .set_host_state(status.fgs_active, status.ui_foreground);
        previous
    }

    /// Clone of the configured shell launcher, if one has been installed.
    pub fn launcher(&self) -> Option<ShellLauncher> {
        self.launcher
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Install (or replace) the shell launcher used by Spike 2 sessions.
    pub fn set_launcher(&self, launcher: ShellLauncher) {
        self.pilot.set_guest_launcher(launcher.clone());
        self.web_mcp.set_launcher(launcher.clone());
        *self.launcher.lock().unwrap_or_else(PoisonError::into_inner) = Some(launcher);
    }

    /// Point the configured vroot launcher at a fully staged Ubuntu rootfs.
    ///
    /// Alpine stays the default until the Ubuntu tree is complete and valid, so
    /// an interrupted download can never become the active guest. Returns true
    /// when a switch actually happened.
    pub fn activate_ubuntu_rootfs(&self) -> bool {
        if !crate::ubuntu::ubuntu_ready(&self.data_dir) {
            return false;
        }
        let ubuntu = crate::ubuntu::ubuntu_rootfs_dir(&self.data_dir);
        if let Err(err) = crate::ubuntu::ensure_guest_groups(&ubuntu) {
            log::warn!("could not add guest groups: {err}");
        }
        crate::ubuntu::ensure_guest_network(&ubuntu);
        let switched = {
            let mut guard = self.launcher.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(launcher) = guard.as_mut() else {
                return false;
            };
            match launcher {
                ShellLauncher::Vroot { rootfs, .. } if *rootfs == ubuntu => false,
                ShellLauncher::Vroot { rootfs, .. } => {
                    log::info!("activating Ubuntu guest at {}", ubuntu.display());
                    *rootfs = ubuntu;
                    self.pilot.set_guest_launcher(launcher.clone());
                    self.web_mcp.set_launcher(launcher.clone());
                    true
                }
                ShellLauncher::Direct { .. } => false,
            }
        };
        if switched {
            self.write_pilot_bridge();
        }
        switched
    }

    /// Concrete Android application id reported by `MesaService` (`[.dev]`).
    pub fn app_id(&self) -> String {
        self.app_id
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Store a host-reported application id; returns true when it changed.
    pub fn set_app_id(&self, app_id: &str) -> bool {
        let app_id = app_id.trim();
        if !crate::pilot::rish::valid_app_id(app_id) {
            log::warn!("ignoring invalid application id from the host");
            return false;
        }
        let mut guard = self.app_id.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.as_str() == app_id {
            return false;
        }
        *guard = app_id.to_owned();
        drop(guard);
        self.pilot.set_app_id(app_id);
        self.write_pilot_bridge();
        true
    }

    /// True for a legacy install of the retired side-by-side
    /// `com.thamir.mesa.dev` flavor (new builds are production only).
    pub fn is_dev_flavor(&self) -> bool {
        self.app_id().ends_with(".dev")
    }

    /// Shared first-party Shizuku bridge service.
    pub fn pilot(&self) -> Arc<crate::pilot::PilotService> {
        Arc::clone(&self.pilot)
    }

    pub fn desk(&self) -> &DeskPort {
        &self.desk
    }

    /// The session takes this once.
    pub fn take_desk_asks(&self) -> Option<UnboundedReceiver<DeskAsk>> {
        let asks = self.desk_asks.lock();
        asks.unwrap_or_else(PoisonError::into_inner).take()
    }

    /// What the bridge needs to run programs for those in Linux.
    pub fn programs_port(self: &Arc<Self>) -> ProgramsPort {
        ProgramsPort {
            shared: Arc::downgrade(self),
            needs: self.needs.clone(),
        }
    }

    /// The session takes this once.
    pub fn take_program_needs(&self) -> Option<UnboundedReceiver<ProgramNeed>> {
        let needed = self.needed.lock();
        needed.unwrap_or_else(PoisonError::into_inner).take()
    }

    /// Bring the commands in Ubuntu up to date that lead to other programs.
    pub fn write_doors(&self) {
        let port = self.pilot_port();
        if port == 0 || !crate::ubuntu::ubuntu_ready(&self.data_dir) {
            return;
        }
        let ubuntu = crate::ubuntu::ubuntu_rootfs_dir(&self.data_dir);
        let token = self.pilot.bridge_token();
        let written = crate::programs::write_doors(&self.data_dir, &ubuntu, port, &token);
        if let Err(err) = written {
            log::warn!("the doors to the programs could not be written: {err}");
        }
    }

    /// Loopback port of the in-daemon MCP bridge (0 when unavailable).
    pub fn pilot_port(&self) -> u16 {
        self.pilot_port.load(Ordering::SeqCst)
    }

    /// Record the bridge port and write the guest relay when Ubuntu is ready.
    pub fn set_pilot_port(&self, port: u16) {
        self.pilot_port.store(port, Ordering::SeqCst);
        self.write_pilot_bridge();
    }

    /// Write `<ubuntu_rootfs>/usr/local/bin/mesa-pilot` for the bound port.
    fn write_pilot_bridge(&self) {
        // The GitHub askpass helper rides along wherever the pilot bridge
        // script is ensured; it carries no credential material itself.
        if crate::ubuntu::ubuntu_ready(&self.data_dir) {
            let rootfs = crate::ubuntu::ubuntu_rootfs_dir(&self.data_dir);
            if let Err(err) = crate::git::ensure_askpass(&rootfs) {
                log::warn!("could not write the git askpass helper: {err}");
            }
        }
        let port = self.pilot_port();
        let token = self.pilot.bridge_token();
        match crate::pilot::bridge::ensure_guest_bridge_if_ready(&self.data_dir, port, &token) {
            Ok(Some(_)) => {
                log::info!("mesa-pilot guest bridge ready on 127.0.0.1:{port}");
            }
            Ok(None) => {}
            Err(err) => log::warn!("could not write the mesa-pilot guest bridge: {err}"),
        }
        self.write_doors();
    }

    /// Clone of the shell setup progress/error reported by the host.
    pub fn shell_setup(&self) -> String {
        self.shell_setup
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Replace the shell setup status replayed in every health frame.
    pub fn set_shell_setup(&self, status: String) {
        *self
            .shell_setup
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = status;
    }

    /// Clone of the last OS-reported process exit reason, if any.
    pub fn last_os_exit(&self) -> Option<OsExitReason> {
        self.last_os_exit
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Remember an OS-reported process exit reason for HUD/telemetry replay.
    pub fn set_last_os_exit(&self, reason: OsExitReason) {
        *self
            .last_os_exit
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(reason);
    }

    /// Install or clear a provider key in the in-memory vault.
    ///
    /// Empty or whitespace-only values remove the entry. Key values are never
    /// logged, framed or persisted by this crate.
    pub fn set_provider_key(&self, id: &str, key: &str) {
        let value = key.trim().to_owned();
        {
            let mut keys = self
                .provider_keys
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if value.is_empty() {
                keys.remove(id);
            } else {
                keys.insert(id.to_owned(), value.clone());
            }
        }
        if id == "git_pat" {
            // Single chokepoint for every vault load (startup JNI bridge,
            // device flow, settings): the pilot CI tools mirror the token.
            self.pilot.set_github_token(&value);
        }
        if id == crate::kling::oauth::OAUTH_VAULT_SLOT {
            self.kling.load_tokens_json(&value);
        }
        if id == "gemini" || id == "openai" {
            self.web_mcp.set_api_key(id, &value);
        }
    }

    /// Clone of a loaded key, if one is present. Callers must not log it.
    pub fn provider_key(&self, id: &str) -> Option<String> {
        self.provider_keys
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
            .cloned()
    }

    /// Note any loopback URL ports printed in one PTY chunk (dev-server
    /// banners) as Tier 3 discovery hints. Only ports are retained.
    pub fn note_pty_output(&self, bytes: &[u8]) {
        let text = String::from_utf8_lossy(bytes);
        if !text.contains("127.0.0.1")
            && !text.contains("0.0.0.0")
            && !text.contains("localhost")
            && !text.contains("Localhost")
            && !text.contains("LOCALHOST")
        {
            return;
        }
        let ports = crate::files::parse_loopback_url_ports(&text);
        if ports.is_empty() {
            return;
        }
        let now = mesa_core::now_ms();
        let mut guard = self
            .recent_pty_ports
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for port in ports {
            if let Some(index) = guard.iter().position(|(seen, _)| *seen == port) {
                guard.remove(index);
            }
            guard.push_back((port, now));
        }
        while guard.len() > 16 {
            guard.pop_front();
        }
    }

    /// Loopback ports printed to a PTY in the last 10 minutes, oldest first.
    pub fn recent_pty_ports(&self) -> Vec<u16> {
        let now = mesa_core::now_ms();
        let mut guard = self
            .recent_pty_ports
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.retain(|(_, seen_ms)| now.saturating_sub(*seen_ms) <= 600_000);
        guard.iter().map(|(port, _)| *port).collect()
    }

    /// Whether a key is loaded, without exposing the value.
    pub fn has_provider_key(&self, id: &str) -> bool {
        self.provider_keys
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(id)
    }

    /// Whether a host lifecycle report moved Mesa from background to foreground.
    pub fn entered_foreground(previous: &HostStatus, current: &HostStatus) -> bool {
        !previous.ui_foreground && current.ui_foreground
    }
}
