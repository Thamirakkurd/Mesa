//! Session history extras: FTS5 search, fork-from-here, Markdown export and
//! the Usage & Quota summary (Section 11).
//!
//! Search answers in the drawer, fork lands the user in the branch session,
//! export writes `<data>/cache/exports/<slug>.md` and hands it to the
//! host's existing `export_file` SAF action (plus returns the text for
//! clipboard copy), and the usage summary replays persisted USD telemetry.

use mesa_core::{export_markdown, export_slug, now_ms};
use mesa_proto::{ClientBody, DaemonBody};
use tokio::sync::oneshot;

use super::Session;
use crate::conv_writer::ConvCmd;

/// `app_meta` key for the per-turn usage footer toggle.
const USAGE_FOOTER_KEY: &str = "usage_footer";

/// `app_meta` key holding user USD rate overrides (JSON, see `mesa-core`).
const PRICING_OVERRIDES_KEY: &str = "pricing_overrides";

/// Drawer search page size.
const SEARCH_LIMIT: usize = 50;

impl Session {
    /// Dispatch history/search/export/usage control bodies.
    pub(super) async fn on_history_command(&mut self, body: ClientBody) {
        match body {
            ClientBody::SearchSessions { q } => self.search_sessions(&q).await,
            ClientBody::ForkSession { message_id } => self.fork_from(&message_id).await,
            ClientBody::ExportSession { session_id } => self.export_session(&session_id).await,
            ClientBody::SaveLive { title, code } => self.save_live(&title, &code).await,
            ClientBody::Typing { provider_id } => self.open_line(&provider_id).await,
            ClientBody::RequestUsageSummary => self.send_usage_summary().await,
            ClientBody::SetUsageFooter { enabled } => self.set_usage_footer(enabled).await,
            _ => {}
        }
    }

    /// Load the persisted footer toggle once on cold start (default on).
    pub(super) async fn load_usage_footer(&mut self) {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::GetMeta {
            key: USAGE_FOOTER_KEY.to_owned(),
            reply,
        });
        if let Ok(Ok(Some(value))) = receiver.await {
            self.usage_footer = !matches!(value.trim(), "0" | "false");
        }
    }

    /// Load the user rate overrides once on cold start.
    pub(super) async fn load_pricing_overrides(&mut self) {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::GetMeta {
            key: PRICING_OVERRIDES_KEY.to_owned(),
            reply,
        });
        if let Ok(Ok(Some(value))) = receiver.await {
            self.pricing_overrides = value;
        }
    }

    /// Answer one drawer search with hits (FTS5, or `LIKE` when unavailable).
    async fn search_sessions(&mut self, query: &str) {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::SearchMessages {
            query: query.to_owned(),
            limit: SEARCH_LIMIT,
            reply,
        });
        let (hits, fts_available) = match receiver.await {
            Ok(Ok(pair)) => pair,
            _ => (Vec::new(), false),
        };
        self.emit(DaemonBody::SearchResults {
            query: query.to_owned(),
            hits,
            fts_available,
        })
        .await;
    }

    /// Fork at `message_id`, select the branch session and snapshot so the
    /// user lands in the new conversation at the forked turn.
    async fn fork_from(&mut self, message_id: &str) {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::ForkSession {
            message_id: message_id.to_owned(),
            reply,
        });
        match receiver.await {
            Ok(Ok(Some(new_session_id))) => {
                self.conv(ConvCmd::SetActiveSession(Some(new_session_id)));
                self.emit_active_session_patch().await;
                self.emit_notice("sessions", true, "Forked session").await;
            }
            Ok(Ok(None)) => {
                self.emit_notice("sessions", false, "Message not found")
                    .await;
            }
            _ => {
                self.emit_notice("sessions", false, "Fork failed").await;
            }
        }
    }

    /// Render one session to Markdown, write it under the app cache and
    /// hand the file to the host `export_file` action; the same text rides
    /// back in `SessionExported` for clipboard copy in the UI.
    async fn export_session(&mut self, session_id: &str) {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::LoadExport {
            session_id: session_id.to_owned(),
            reply,
        });
        let data = match receiver.await {
            Ok(Ok(Some(data))) => data,
            Ok(Ok(None)) => {
                self.emit_notice("export", false, "Session not found").await;
                return;
            }
            _ => {
                self.emit_notice("export", false, "Export failed").await;
                return;
            }
        };
        let markdown = export_markdown(
            &data.session,
            &data.messages,
            &data.sectioned_runs,
            &data.table_runs,
        );
        let title = data.session.title.clone();
        let dir = self.shared.data_dir().join("cache").join("exports");
        let path = dir.join(format!("{}.md", export_slug(&title)));
        let text = markdown.clone();
        let path_text = path.to_string_lossy().into_owned();
        let written = tokio::task::spawn_blocking(move || {
            std::fs::create_dir_all(&dir)?;
            std::fs::write(&path, text)
        })
        .await;
        match written {
            Ok(Ok(())) => {
                let _ = self
                    .shared
                    .transport
                    .host_request("export_file", &path_text);
                self.emit(DaemonBody::SessionExported {
                    session_id: session_id.to_owned(),
                    path: path_text,
                    markdown,
                })
                .await;
                self.emit_notice("export", true, format!("Exported {title}.md"))
                    .await;
            }
            _ => {
                self.emit_notice("export", false, "Export failed").await;
            }
        }
    }

    /// Publish a fresh Usage & Quota rollup (refreshing rate overrides too).
    async fn send_usage_summary(&mut self) {
        self.load_pricing_overrides().await;
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::LoadUsageSummary {
            at_ms: now_ms(),
            reply,
        });
        if let Ok(Ok(summary)) = receiver.await {
            self.emit(DaemonBody::UsageSummary(summary)).await;
        }
    }

    /// Persist and replay the per-turn footer toggle.
    async fn set_usage_footer(&mut self, enabled: bool) {
        self.usage_footer = enabled;
        self.conv(ConvCmd::SetMeta {
            key: USAGE_FOOTER_KEY.to_owned(),
            value: Some(if enabled { "1" } else { "0" }.to_owned()),
        });
        self.emit_setting_patch(USAGE_FOOTER_KEY, enabled.to_string())
            .await;
    }
}
