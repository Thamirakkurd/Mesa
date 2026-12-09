//! Process-wide state shared by the session actor and the outbound pump.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use mesa_proto::{encode_daemon_frame, DaemonBody, ProtoError};

use crate::host::{HostStatus, OsExitReason};
use crate::shell::ShellLauncher;
use crate::stats::Stats;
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
    /// App-private data directory: parent of the SQLite file.
    data_dir: PathBuf,
    /// Serializes guest install/toolchain jobs that contend for the apt lock.
    guest_jobs: crate::ubuntu::GuestJobs,
    pub stats: Stats,
    pub transport: Arc<dyn Transport>,
}

impl Shared {
    pub fn new(transport: Arc<dyn Transport>, data_dir: PathBuf) -> Self {
        Self {
            epoch: AtomicU64::new(0),
            seq: AtomicU64::new(0),
            host: Mutex::new(HostStatus::default()),
            launcher: Mutex::new(None),
            shell_setup: Mutex::new(String::new()),
            last_os_exit: Mutex::new(None),
            provider_keys: Mutex::new(HashMap::new()),
            data_dir,
            guest_jobs: crate::ubuntu::GuestJobs::default(),
            stats: Stats::default(),
            transport,
        }
    }

    /// App-private root that holds the SQLite file, workspace and rootfs.
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// Directory that holds all project folders and the PRoot `/workspace`.
    pub fn workspace_root(&self) -> PathBuf {
        self.data_dir.join("workspace")
    }

    /// Clone of the guest-job queue handle used to serialize apt/dpkg work.
    pub fn guest_jobs(&self) -> crate::ubuntu::GuestJobs {
        self.guest_jobs.clone()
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
    pub fn set_host_status(&self, status: HostStatus) {
        *self.host.lock().unwrap_or_else(PoisonError::into_inner) = status;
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
        *self.launcher.lock().unwrap_or_else(PoisonError::into_inner) = Some(launcher);
    }

    /// Point the configured PRoot launcher at a fully staged Ubuntu rootfs.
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
        let mut guard = self.launcher.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(launcher) = guard.as_mut() else {
            return false;
        };
        match launcher {
            ShellLauncher::Proot { rootfs, .. } if *rootfs == ubuntu => false,
            ShellLauncher::Proot { rootfs, .. } => {
                log::info!("activating Ubuntu guest at {}", ubuntu.display());
                *rootfs = ubuntu;
                true
            }
            ShellLauncher::Direct { .. } => false,
        }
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
        let mut keys = self
            .provider_keys
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let value = key.trim();
        if value.is_empty() {
            keys.remove(id);
        } else {
            keys.insert(id.to_owned(), value.to_owned());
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

    /// Whether a key is loaded, without exposing the value.
    pub fn has_provider_key(&self, id: &str) -> bool {
        self.provider_keys
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(id)
    }
}
