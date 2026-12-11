//! GitHub Actions watcher integration: detached polls and failure notices.
//!
//! Network work never runs on the session actor: a slow GitHub response must
//! not stall PTY output chat streaming or the notification Stop action.

use mesa_core::now_ms;
use mesa_proto::{CiRun, CiStatus, ClientBody, DaemonBody};

use super::Session;
use crate::ci;

impl Session {
    /// Dispatch CI control bodies.
    pub(super) async fn on_ci_command(&mut self, body: ClientBody) {
        match body {
            ClientBody::WatchCi {
                enabled,
                repository,
            } => {
                let parsed = if enabled {
                    ci::parse_repository(&repository)
                } else {
                    None
                };
                if enabled && parsed.is_none() {
                    self.emit_notice("ci", false, "Use owner/repo or a GitHub URL")
                        .await;
                    return;
                }
                self.ci.repository = parsed
                    .map(|(owner, repo)| format!("{owner}/{repo}"))
                    .unwrap_or_default();
                self.ci.status.watching = enabled && !self.ci.repository.is_empty();
                self.emit_ci_status().await;
                if self.ci.status.watching {
                    self.poll_ci();
                }
            }
            ClientBody::CheckCi => {
                if self.ci.repository.is_empty() {
                    self.emit_notice("ci", false, "No repository is being watched")
                        .await;
                    return;
                }
                self.poll_ci();
            }
            _ => {}
        }
    }

    /// Poll on the shared tick only while a repository is watched.
    pub(super) fn on_ci_tick(&mut self) {
        if self.ci.status.watching && !self.ci.repository.is_empty() {
            self.poll_ci();
        }
    }

    /// Start one detached poll, ignoring ticks while a poll is in flight.
    fn poll_ci(&mut self) {
        if self.ci.inflight {
            return;
        }
        let Some((owner, repo)) = ci::parse_repository(&self.ci.repository) else {
            return;
        };
        let client = self.http_client();
        let token = self.shared.provider_key("git_pat");
        let previous_failures = self.ci.status.runs.iter().filter(|run| run.failed).count();
        let tx = self.aux_tx.clone();
        self.ci.inflight = true;
        tokio::spawn(async move {
            let result = ci::fetch_runs(&client, &owner, &repo, token.as_deref()).await;
            let _ = tx.send(super::AuxEvent::CiFetched {
                result,
                previous_failures,
            });
        });
    }

    /// Apply one detached poll result on the actor thread.
    pub(super) async fn on_ci_fetched(
        &mut self,
        result: Result<Vec<CiRun>, String>,
        previous_failures: usize,
    ) {
        self.ci.inflight = false;
        let (runs, error) = match result {
            Ok(runs) => (runs, None),
            Err(err) => {
                log::warn!("CI poll failed: {err}");
                (Vec::new(), Some(err))
            }
        };
        let status: CiStatus = ci::merge_status(&self.ci.status, runs, now_ms(), error);
        let notice = ci::watch_notice(&status);
        let new_failures = status.runs.iter().filter(|run| run.failed).count();
        self.ci.status = status.clone();
        self.emit_ci_status().await;
        if let Some(text) = notice {
            if new_failures > previous_failures {
                self.post_notification("Mesa CI", &text).await;
            }
        }
    }

    /// Publish the non-secret CI snapshot to the UI.
    pub(super) async fn emit_ci_status(&self) {
        self.emit(DaemonBody::CiStatus(CiStatus {
            runs: self.ci.status.runs.clone(),
            last_checked_ms: self.ci.status.last_checked_ms,
            watching: self.ci.status.watching,
            error: self.ci.status.error.clone(),
        }))
        .await;
    }
}
