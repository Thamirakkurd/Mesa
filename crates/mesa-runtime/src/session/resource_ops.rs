//! Storage and memory: what Mesa takes of them, and giving back what nobody uses.

use std::path::{Path, PathBuf};
use std::time::Duration;

use mesa_proto::{DaemonBody, ResourceStatus, StorageReport};

use super::{AuxEvent, Session};
use crate::local_llm;
use crate::resources::{memory, storage};

/// So long after the last answer, a model may go when the phone runs out of memory.
const UNUSED_MS: u64 = 30_000;

#[derive(Default)]
pub(super) struct Resources {
    storage: StorageReport,
    /// How many installs there were when Mesa last cleaned up after them.
    cleaned_after: u64,
}

impl Session {
    /// Show what is free and in memory, after taking out what nobody uses if `free`.
    pub(super) async fn on_resources(&mut self, free: bool) {
        let mut wait = Duration::ZERO;
        if free {
            self.free_memory();
            // Processes need a moment to end.
            wait = Duration::from_millis(900);
        }
        let service = self.shared.local_llm();
        let model = match service.is_running() {
            true => format!("{} · {}", service.running_model(), service.backend()),
            false => String::new(),
        };
        let can_free = !free && self.holds_unused_memory();
        let data = self.shared.data_dir().to_path_buf();
        let tx = self.aux_tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(wait).await;
            let look = move || {
                let (memory_free, memory_total) = memory::free_and_total().unwrap_or_default();
                let (storage_free, storage_total) =
                    storage::free_and_total(&data).unwrap_or_default();
                ResourceStatus {
                    memory_total,
                    memory_free,
                    in_memory: memory::in_memory(&model),
                    can_free,
                    storage_total,
                    storage_free,
                }
            };
            if let Ok(status) = tokio::task::spawn_blocking(look).await {
                let status = DaemonBody::ResourceStatus(status);
                let _ = tx.send(AuxEvent::Show(Box::new(status)));
            }
        });
    }

    fn holds_unused_memory(&self) -> bool {
        let model = self.shared.local_llm().is_running() && !self.is_local_llm_busy();
        let whisper = self.shared.whisper_server().is_running() && !self.voice.listening;
        let cli = self
            .open_cli
            .as_ref()
            .is_some_and(|cli| !cli.say.is_closed());
        model || whisper || cli || self.assistant.speech_pool.is_warm()
    }

    /// Take everything out of memory that is not in use. It comes back when it is needed.
    fn free_memory(&mut self) {
        self.open_cli = None;
        if self.shared.local_llm().is_running() && !self.is_local_llm_busy() {
            self.stop_local_llm();
        }
        // A microphone that is open has taken its engine out of the pool.
        self.assistant.speech_pool.clear();
        let whisper = self.shared.whisper_server();
        if whisper.is_running() && !self.voice.listening {
            tokio::spawn(async move { whisper.stop().await });
        }
    }

    /// Whether the phone runs out of memory while nobody uses the model.
    pub(super) fn needs_the_models_memory(&self, last_used_ms: u64) -> bool {
        mesa_core::now_ms().saturating_sub(last_used_ms) >= UNUSED_MS && memory::is_tight()
    }

    /// Count what Mesa stores, after deleting what installs left behind if `clean`.
    pub(super) async fn on_storage(&mut self, clean: bool) {
        if self.resources.storage.busy {
            return;
        }
        let jobs = self.shared.guest_jobs();
        if clean && jobs.is_busy() {
            self.resources.storage.note =
                "Something is being installed. Try again after it.".into();
            self.emit_storage().await;
            return;
        }
        self.resources.storage.busy = true;
        self.resources.storage.note.clear();
        self.emit_storage().await;
        let data = self.shared.data_dir().to_path_buf();
        // Android keeps the app, and what its pages store, outside of Mesa's own folder.
        let pages = data
            .parent()
            .filter(|home| home.join("app_webview").is_dir());
        let mut around: Vec<PathBuf> = pages.map(Path::to_path_buf).into_iter().collect();
        around.extend(local_llm::app_dir());
        let tx = self.aux_tx.clone();
        tokio::spawn(async move {
            // Nothing new is installed in the meantime.
            let _guard = jobs.lock().await;
            let count = move || {
                let freed = clean.then(|| storage::clean(&data, true));
                let mut report = storage::report(&data, &around);
                if let Some(freed) = freed {
                    report.note = format!("Cleaned up {} MB.", (freed + 500_000) / 1_000_000);
                }
                report
            };
            let report = tokio::task::spawn_blocking(count).await;
            let _ = tx.send(AuxEvent::StorageCounted(report.unwrap_or_default()));
        });
    }

    pub(super) async fn on_storage_counted(&mut self, report: StorageReport) {
        self.resources.storage = report;
        self.emit_storage().await;
        self.on_resources(false).await;
    }

    async fn emit_storage(&self) {
        let report = self.resources.storage.clone();
        self.emit(DaemonBody::StorageReport(report)).await;
    }

    /// Installers keep what they have downloaded. Once they are done, that goes.
    pub(super) fn clean_after_installs(&mut self) {
        let jobs = self.shared.guest_jobs();
        let installs = jobs.installs();
        if installs == self.resources.cleaned_after || jobs.is_busy() {
            return;
        }
        self.resources.cleaned_after = installs;
        let data = self.shared.data_dir().to_path_buf();
        tokio::task::spawn_blocking(move || storage::clean(&data, false));
    }

    /// Whether so many megabytes still fit. If not, this says so where the install is.
    pub(super) async fn has_storage(&self, megabytes: u64, scope: &str) -> bool {
        let room = storage::check_room(self.shared.data_dir(), megabytes * 1_000_000);
        if let Err(problem) = &room {
            self.emit_notice(scope, false, problem.clone()).await;
        }
        room.is_ok()
    }
}
