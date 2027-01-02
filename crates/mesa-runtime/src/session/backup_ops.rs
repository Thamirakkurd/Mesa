//! Backup commands: consistent export, local list and validated restore.
//!
//! All archive work runs on blocking threads; only non-secret paths and counts
//! reach the UI. The vault is never read by this module.

use tokio::sync::oneshot;

use mesa_proto::{ClientBody, DaemonBody};

use super::Session;
use crate::backup::{self, BackupPrefs};
use crate::conv_writer::ConvCmd;

impl Session {
    /// Dispatch backup control bodies.
    pub(super) async fn on_backup_command(&mut self, body: ClientBody) {
        match body {
            ClientBody::ExportBackup => self.export_backup().await,
            ClientBody::ListBackups => self.list_backups().await,
            ClientBody::RestoreBackup { path } => self.restore_backup(&path).await,
            ClientBody::SaveBackupCopy { path } => self.save_backup_copy(&path),
            ClientBody::PickBackupFile => {
                let _ = self.shared.transport.host_request("pick_backup", "");
            }
            _ => {}
        }
    }

    /// Handle a file the Android SAF copied into app-private storage.
    pub(super) async fn on_file_picked(
        &mut self,
        request_id: &str,
        path: &str,
        name: &str,
        mime: &str,
    ) {
        if request_id.starts_with("backup") {
            self.restore_backup(path).await;
            return;
        }
        if request_id.starts_with("shizuku") {
            self.pending_pick.take();
            self.on_shizuku_dex_picked(path).await;
            return;
        }
        if request_id.starts_with("zip") {
            self.pending_pick.take();
            self.on_project_zip_picked(path, name).await;
            return;
        }
        if request_id.starts_with("gguf") {
            self.pending_pick.take();
            self.on_gguf_picked(path, name).await;
            return;
        }
        if request_id.starts_with("tinyasr") {
            self.pending_pick.take();
            self.on_tinyasr_file_picked(path, name).await;
            return;
        }
        if request_id.starts_with("skill") {
            self.pending_pick.take();
            self.on_skill_file_picked(path, name).await;
            return;
        }
        self.on_media_picked(request_id, path, name, mime).await;
    }

    /// Create a new `.tar.gz` snapshot in app-private storage.
    async fn export_backup(&mut self) {
        let data_dir = self.shared.data_dir().to_path_buf();
        let skills_root = data_dir.join("skills");
        let servers = self
            .load_app_data()
            .await
            .map(|data| data.mcp_servers)
            .unwrap_or_default();
        let prefs = BackupPrefs {
            appearance: self.appearance.as_str().to_owned(),
            auto_commit_global: self.auto_commit_global,
        };
        let tx = self.writer_tx.clone();
        let file = tokio::task::spawn_blocking(move || {
            backup::export_backup(&data_dir, &skills_root, &servers, &prefs, &tx)
        })
        .await;
        match file {
            Ok(Ok(file)) => {
                self.emit(DaemonBody::BackupExported(file)).await;
                self.emit_notice("backup", true, "Backup exported").await;
                self.list_backups().await;
            }
            Ok(Err(err)) => self.emit_notice("backup", false, err).await,
            Err(_) => {
                self.emit_notice("backup", false, "Backup task failed")
                    .await
            }
        }
    }

    /// Publish the locally stored archives.
    async fn list_backups(&self) {
        let dir = self.shared.data_dir().to_path_buf();
        let files = tokio::task::spawn_blocking(move || backup::list_backups(&dir))
            .await
            .unwrap_or_default();
        self.emit(DaemonBody::BackupList(files)).await;
    }

    /// Validate and restore one archive, then replay fresh state.
    async fn restore_backup(&mut self, path: &str) {
        if !self.gens.is_empty() {
            self.emit_notice("backup", false, "Stop active turns before restoring")
                .await;
            return;
        }
        let data_dir = self.shared.data_dir().to_path_buf();
        let skills_root = data_dir.join("skills");
        let archive = std::path::PathBuf::from(path);
        let tx = self.writer_tx.clone();
        let result = tokio::task::spawn_blocking(move || {
            backup::restore_backup(&data_dir, &archive, &skills_root, &tx)
        })
        .await;
        match result {
            Ok(Ok(report)) => self.finish_restore(report).await,
            Ok(Err(err)) => self.emit_notice("backup", false, err).await,
            Err(_) => {
                self.emit_notice("backup", false, "Restore task failed")
                    .await
            }
        }
    }

    /// Reload every persisted setting from SQLite, in cold-start order.
    ///
    /// Shared by `cold_start_init` and backup restore so the two paths can
    /// never drift apart again: a restored archive previously kept the
    /// pre-restore `pilot_overlay`, `usage_footer`, `pricing_overrides`,
    /// `voice_engine`, `local_llm_settings` and in-memory `table_runs`
    /// until the next daemon restart.
    pub(super) async fn reload_persisted_settings(&mut self) {
        self.load_harness_prefs().await;
        self.load_appearance().await;
        self.load_auto_commit().await;
        self.fail_interrupted_runs().await;
        self.load_sectioned_settings().await;
        self.load_table_runs().await;
        self.load_github_username().await;
        self.load_pilot_overlay().await;
        self.load_usage_footer().await;
        self.load_own_tasks().await;
        self.load_pricing_overrides().await;
        self.load_quota_settings().await;
        self.load_assistant_settings().await;
        self.load_voice_engine().await;
        self.load_local_llm_settings().await;
        self.load_harness_models().await;
        self.load_plans();
        self.load_provider_models().await;
    }

    /// Reload every in-memory preference the archive can replace.
    async fn finish_restore(&mut self, report: mesa_proto::RestoreReport) {
        self.emit(DaemonBody::BackupRestored(report)).await;
        self.reload_persisted_settings().await;
        self.mark_streaming_interrupted().await;
        self.sync_mcp_configs().await;
        self.sync_skill_configs().await;
        self.send_app_snapshot().await;
        self.emit_notice("backup", true, "Backup restored").await;
    }

    /// A restored database can contain half-streamed assistant rows.
    async fn mark_streaming_interrupted(&self) {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::MarkStreamingInterrupted { reply });
        if let Ok(Ok(count)) = receiver.await {
            if count > 0 {
                log::info!("marked {count} restored streaming rows as interrupted");
            }
        }
    }

    /// Ask the host SAF to save a copy of a local archive; no archive bytes are
    /// read by Rust for this action.
    fn save_backup_copy(&self, path: &str) {
        if path.contains('\t') || path.contains('\n') || path.is_empty() {
            return;
        }
        let _ = self.shared.transport.host_request("export_file", path);
    }
}
