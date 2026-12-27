//! Actor-side MCP commands: registry mutations, harness sync and probes.
//!
//! Commands go through the same writer FIFO as every other conversation
//! mutation, so the config sync and snapshot that follow always observe the
//! committed registry. Raw secret values only ever touch the in-memory vault.

use mesa_core::{new_id, AppData, McpEnvEntry, McpServerConfig};
use mesa_proto::{is_mcp_secret_id, ClientBody, DaemonBody, McpTransport};
use tokio::sync::oneshot;

use super::{AuxEvent, Session};
use crate::conv_writer::ConvCmd;
use crate::mcp::{
    probe::{self, ProbeRequest},
    sync, AGENTS_SERVER_ID, KLING_SERVER_ID, PILOT_DISABLED_META_KEY, PILOT_SERVER_ID,
    REDDIT_SERVER_ID, X_SERVER_ID, YOUTUBE_SERVER_ID,
};
use crate::shared::Shared;

/// Upper bound on one MCP server's args/env/header lists.
const MAX_LIST_ENTRIES: usize = 64;

/// Longest accepted MCP server id and display name.
const MAX_ID_CHARS: usize = 64;
const MAX_NAME_CHARS: usize = 64;

impl Session {
    /// Dispatch one MCP control body; other commands are ignored.
    pub(super) async fn on_mcp_command(&mut self, body: ClientBody) {
        match body {
            ClientBody::SaveMcpServer { server } => self.save_mcp_server(server).await,
            ClientBody::ToggleMcpServer { id, enabled } => {
                self.toggle_mcp_server(id, enabled).await;
            }
            ClientBody::DeleteMcpServer { id } => self.delete_mcp_server(id).await,
            ClientBody::SetMcpSecret { slot, value } => self.set_mcp_secret(slot, value).await,
            ClientBody::TestMcpServer { id } => self.test_mcp_server(id).await,
            _ => {}
        }
    }

    /// Validate, persist and immediately fan out one MCP server change.
    async fn save_mcp_server(&mut self, server: McpServerConfig) {
        let Some(data) = self.load_app_data().await else {
            return;
        };
        let server = match prepare_server(server, &data) {
            Ok(server) => server,
            Err(err) => {
                self.emit_notice("mcp", false, err).await;
                return;
            }
        };
        self.conv(ConvCmd::SaveMcpServer(server));
        self.sync_mcp_configs().await;
        self.send_app_snapshot().await;
        self.emit_notice("mcp", true, "MCP server saved").await;
    }

    /// Flip one server and remember an explicit `mesa-pilot` disable.
    async fn toggle_mcp_server(&mut self, id: String, enabled: bool) {
        let Some(data) = self.load_app_data().await else {
            return;
        };
        let Some(server) = find_server(&data, &id) else {
            return;
        };
        let builtin = server.is_pilot();
        self.conv(ConvCmd::ToggleMcpServer { id, enabled });
        if builtin {
            self.pilot.mcp_enabled = Some(enabled);
            self.conv(ConvCmd::SetMeta {
                key: PILOT_DISABLED_META_KEY.to_owned(),
                value: if enabled { None } else { Some("1".to_owned()) },
            });
            if enabled {
                self.shared.pilot().arm_bridge();
            } else {
                self.shared.pilot().latch_bridge_if_engaged();
            }
        }
        self.sync_mcp_configs().await;
        self.send_app_snapshot().await;
    }

    /// Delete one user server; built-in rows stay reachable through their toggle.
    async fn delete_mcp_server(&mut self, id: String) {
        let Some(data) = self.load_app_data().await else {
            return;
        };
        let Some(server) = find_server(&data, &id) else {
            return;
        };
        if server.builtin
            || server.is_pilot()
            || server.is_kling()
            || server.is_web_research()
            || server.is_agents()
        {
            self.emit_notice(
                "mcp",
                false,
                format!("The built-in {} row cannot be deleted", server.name),
            )
            .await;
            return;
        }
        self.conv(ConvCmd::DeleteMcpServer { id });
        self.sync_mcp_configs().await;
        self.send_app_snapshot().await;
        self.emit_notice("mcp", true, "MCP server deleted").await;
    }

    /// Store one `mcp_secret:` value in memory and the AndroidKeyStore vault.
    async fn set_mcp_secret(&mut self, slot: String, value: String) {
        let slot = slot.trim().to_owned();
        if !is_mcp_secret_id(&slot) {
            self.emit_notice("mcp", false, "Invalid MCP secret slot")
                .await;
            return;
        }
        let value = value.trim().to_owned();
        self.shared.set_provider_key(&slot, &value);
        if let Err(err) = self.shared.transport.persist_provider_key(&slot, &value) {
            log::error!("MCP secret persistence failed: {err}");
        }
        let text = if value.is_empty() {
            "MCP secret cleared"
        } else {
            "MCP secret stored in AndroidKeyStore"
        };
        // Harness configs embed resolved secrets, so rewrite them now.
        self.sync_mcp_configs().await;
        self.send_app_snapshot().await;
        self.emit_notice("mcp", true, text).await;
    }

    /// Probe one server on a worker task and stream back its tool count.
    async fn test_mcp_server(&mut self, id: String) {
        let Some(data) = self.load_app_data().await else {
            return;
        };
        let Some(server) = find_server(&data, &id).cloned() else {
            return;
        };
        if server.is_kling() {
            let kling = self.shared.kling();
            if kling.is_oauth_connected() {
                let tx = self.aux_tx.clone();
                tokio::spawn(async move {
                    let _ = kling.refresh_from_mcp().await;
                    let result = kling.probe(&server);
                    let _ = tx.send(AuxEvent::McpTestResult(result));
                });
                self.emit_notice("mcp", true, "Testing Kling MCP…").await;
            } else {
                let result = kling.probe(&server);
                let _ = self.aux_tx.send(AuxEvent::McpTestResult(result));
            }
            return;
        }
        if server.is_web_research() {
            let result = self.shared.web_mcp().probe(&server);
            let _ = self.aux_tx.send(AuxEvent::McpTestResult(result));
            return;
        }
        if server.is_agents() {
            let result = self.shared.agents().probe(&server);
            let _ = self.aux_tx.send(AuxEvent::McpTestResult(result));
            return;
        }
        let env = resolve_entries(&server.env, &self.shared);
        let headers = resolve_entries(&server.headers, &self.shared);
        let guest_cwd = probe_cwd(&server, &data);
        let launcher = self.shared.launcher();
        let pilot = self.shared.pilot();
        let workspace = Some(self.shared.workspace_root());
        let github_env = crate::git::github_env(self.shared.provider_key("git_pat").as_deref());
        let tx = self.aux_tx.clone();
        tokio::spawn(async move {
            let result = probe::probe(ProbeRequest {
                server,
                env,
                headers,
                launcher,
                pilot,
                workspace,
                guest_cwd,
                extra_env: github_env,
            })
            .await;
            let _ = tx.send(AuxEvent::McpTestResult(result));
        });
        self.emit_notice("mcp", true, "Testing MCP server…").await;
    }

    /// Rewrite both harness configs and the active project's `.mcp.json`.
    pub(super) async fn sync_mcp_configs(&self) {
        let data_dir = self.shared.data_dir().to_path_buf();
        if !crate::ubuntu::ubuntu_ready(&data_dir) {
            return;
        }
        let Some(data) = self.load_app_data().await else {
            return;
        };
        let active_project = data
            .active_project_id
            .as_deref()
            .and_then(|id| data.projects.iter().find(|project| project.id == id))
            .cloned();
        let research_on = self.section.settings.research_mode;
        let orchestrator_on = self.section.settings.enabled;
        let mut servers: Vec<McpServerConfig> = data
            .mcp_servers
            .into_iter()
            .map(|mut server| {
                // Token efficiency: only expose research MCPs when Research mode is ON,
                // and only expose `mesa-agents` when Orchestrator mode is active.
                if server.is_web_research() && !research_on {
                    server.enabled = false;
                }
                if server.is_agents() && !orchestrator_on {
                    server.enabled = false;
                }
                server
            })
            .collect();
        if self.own_tasks.desk.all.allowed {
            servers.push(crate::own_tasks::mcp::server());
        }
        let workspace = self.shared.workspace_root();
        let rootfs = crate::ubuntu::ubuntu_rootfs_dir(&data_dir);
        let shared = std::sync::Arc::clone(&self.shared);
        let joined = tokio::task::spawn_blocking(move || {
            let secrets = sync::collect_secrets(&servers, |slot| shared.provider_key(slot));
            shared.remote_mcp().set(&servers, &secrets);
            let active = active_project.as_ref();
            sync::sync_all(&rootfs, &workspace, active, &servers, &secrets)
        })
        .await;
        match joined {
            Ok(Ok(report)) => log::info!(
                "synced {} MCP servers into {} config files",
                report.servers_synced,
                report.files_written
            ),
            Ok(Err(err)) => {
                self.emit_notice("mcp", false, format!("MCP config sync failed: {err}"))
                    .await;
            }
            Err(err) => log::error!("MCP config sync task failed: {err}"),
        }
    }

    /// Recompute every secret slot's `has_secret` from the live vault so a
    /// cleared or missing Keystore value is reported accurately.
    pub(super) fn mark_mcp_secrets(
        &self,
        mut servers: Vec<McpServerConfig>,
    ) -> Vec<McpServerConfig> {
        for server in &mut servers {
            let entries = server.env.iter_mut().chain(server.headers.iter_mut());
            for entry in entries {
                if let Some(slot) = entry.secret_slot.as_deref() {
                    entry.has_secret = self.shared.has_provider_key(slot);
                    entry.value.clear();
                } else if entry.has_secret {
                    entry.value.clear();
                }
            }
        }
        servers
    }

    /// Enable `mesa-pilot` on the first Shizuku connection; returns `true`
    /// only when a row was actually flipped.
    pub(super) async fn auto_enable_pilot(&mut self) -> bool {
        if self.pilot_user_disabled().await {
            return false;
        }
        let Some(data) = self.load_app_data().await else {
            return false;
        };
        let Some(server) = find_server(&data, PILOT_SERVER_ID) else {
            return false;
        };
        if server.enabled {
            self.pilot.mcp_enabled = Some(true);
            return false;
        }
        self.pilot.mcp_enabled = Some(true);
        self.conv(ConvCmd::ToggleMcpServer {
            id: PILOT_SERVER_ID.to_owned(),
            enabled: true,
        });
        self.conv(ConvCmd::SetMeta {
            key: PILOT_DISABLED_META_KEY.to_owned(),
            value: None,
        });
        true
    }

    /// Handle Kling WebView actions triggered from the MCP Servers sheet.
    pub(super) async fn on_kling_command(&mut self, body: ClientBody) {
        match body {
            ClientBody::ConnectKlingOAuth => {
                self.shared
                    .kling()
                    .start_oauth(std::sync::Arc::clone(&self.shared.transport));
            }
            ClientBody::OpenKling => {
                if let Err(err) = self.shared.transport.host_request("kling", "open") {
                    self.emit_notice("mcp", false, format!("Could not open Kling: {err}"))
                        .await;
                }
            }
            ClientBody::RefreshKling => {
                if self.shared.kling().is_oauth_connected() {
                    let kling = self.shared.kling();
                    tokio::spawn(async move {
                        let _ = kling.refresh_from_mcp().await;
                    });
                    self.emit_notice("mcp", true, "Refreshing Kling credits & tools…")
                        .await;
                } else if let Err(err) = self.shared.transport.host_request("kling", "refresh") {
                    self.emit_notice("mcp", false, format!("Could not refresh Kling: {err}"))
                        .await;
                } else {
                    self.emit_notice("mcp", true, "Refreshing Kling status…")
                        .await;
                }
            }
            ClientBody::SignOutKling => {
                let _ = self.shared.transport.host_request("kling", "sign_out");
                let status = self.shared.kling().sign_out();
                self.emit(DaemonBody::KlingStatus(status)).await;
                self.emit_notice("mcp", true, "Signed out of Kling").await;
            }
            ClientBody::ExportKlingTrace => {
                let root = self.kling_trace_root().await;
                let kling = self.shared.kling();
                let workspace = self.shared.workspace_root();
                let saved = tokio::task::spawn_blocking(move || kling.export_trace(&root)).await;
                match saved {
                    Ok(Ok(path)) => {
                        let shown = path
                            .strip_prefix(&workspace)
                            .map(|rel| format!("/workspace/{}", rel.display()))
                            .unwrap_or_else(|_| ".mesa/kling/routes-trace.json".to_owned());
                        self.emit_notice("mcp", true, format!("Saved Kling trace to {shown}"))
                            .await;
                    }
                    Ok(Err(err)) => self.emit_notice("mcp", false, err).await,
                    Err(err) => {
                        self.emit_notice("mcp", false, format!("Trace export failed: {err}"))
                            .await;
                    }
                }
            }
            _ => {}
        }
    }

    /// Handle async requests from the Kling MCP proxy (approval, tokens, job completion).
    pub(super) async fn on_kling_ask(&mut self, ask: crate::kling::KlingAsk) {
        match ask {
            crate::kling::KlingAsk::Approve {
                chat_session_id,
                tool_name,
                summary,
                target,
                preview,
                reply,
            } => {
                self.register_kling_approval(
                    chat_session_id,
                    tool_name,
                    summary,
                    target,
                    preview,
                    reply,
                )
                .await;
            }
            crate::kling::KlingAsk::SaveTokens { json } => {
                let slot = crate::kling::oauth::OAUTH_VAULT_SLOT;
                self.shared.set_provider_key(slot, &json);
                if let Err(err) = self.shared.transport.persist_provider_key(slot, &json) {
                    log::error!("Kling OAuth token persistence failed: {err}");
                }
            }
            crate::kling::KlingAsk::StatusChanged(status) => {
                self.emit(DaemonBody::KlingStatus(status)).await;
            }
            crate::kling::KlingAsk::Notice { ok, text } => {
                self.emit_notice("mcp", ok, text).await;
            }
            crate::kling::KlingAsk::JobFinished {
                chat_session_id,
                generation_id,
                tool_name,
                saved_paths,
                error,
            } => {
                self.wake_chat_from_kling(
                    chat_session_id,
                    generation_id,
                    tool_name,
                    saved_paths,
                    error,
                )
                .await;
            }
        }
    }

    async fn wake_chat_from_kling(
        &mut self,
        chat_session_id: String,
        generation_id: String,
        tool_name: String,
        saved_paths: Vec<String>,
        error: Option<String>,
    ) {
        let status = self.shared.kling().status();
        let credits_line = match status.credits_remaining {
            Some(cr) => format!("Remaining Kling credits: {cr}."),
            None => String::new(),
        };
        let head = format!("Kling {tool_name} ({generation_id})");
        let (title, body) = match error {
            Some(err) => {
                let msg = format!("{head} failed: {err}. {credits_line}");
                ("Kling job failed", msg.trim().to_owned())
            }
            None => {
                let files = if saved_paths.is_empty() {
                    "No downloadable files returned; call query_tasks for details.".to_owned()
                } else {
                    format!("Saved to:\n{}", saved_paths.join("\n"))
                };
                let msg = format!("{head} finished. {files}\n{credits_line}");
                ("Kling render ready", msg.trim().to_owned())
            }
        };
        let Some(data) = self.load_app_data().await else {
            return;
        };
        let target_id = if chat_session_id.trim().is_empty() {
            data.active_session_id.clone()
        } else {
            Some(chat_session_id)
        };
        let chat = target_id
            .as_deref()
            .and_then(|id| data.sessions.iter().find(|s| s.id == id))
            .cloned();
        let notify_chat = chat.as_ref().map(|c| c.id.as_str()).unwrap_or("");
        let _ = self
            .shared
            .transport
            .host_request("notify", &format!("{title}\n{body}\n{notify_chat}"));
        if let Some(chat) = chat {
            let wake_text = format!("{}Kling {tool_name}]\n{body}", mesa_proto::WOKE_UP);
            self.say_for_the_user(chat, wake_text).await;
        }
    }

    /// Fold one non-secret Kling WebView callback into daemon state and UI.
    pub(super) async fn on_kling_event(&mut self, kind: String, payload: String) {
        match kind.as_str() {
            "status" => {
                let status = self.shared.kling().apply_status_json(&payload);
                self.emit(DaemonBody::KlingStatus(status)).await;
            }
            "trace" => {
                let status = self.shared.kling().record_trace_json(&payload);
                let root = self.kling_trace_root().await;
                let kling = self.shared.kling();
                let _ = tokio::task::spawn_blocking(move || kling.export_trace(&root)).await;
                self.emit(DaemonBody::KlingStatus(status)).await;
            }
            "notice" => {
                if !payload.trim().is_empty() {
                    self.emit_notice("mcp", true, payload).await;
                }
            }
            "error" => {
                if !payload.trim().is_empty() {
                    self.emit_notice("mcp", false, payload).await;
                }
            }
            other => log::debug!("ignoring unknown Kling event kind: {other}"),
        }
    }

    /// Handle Reddit, X and YouTube WebView sheet commands from the MCP menu.
    pub(super) async fn on_web_mcp_command(&mut self, body: ClientBody) {
        match body {
            ClientBody::OpenWebMcp { site } => {
                let Some(parsed) = crate::web_mcp::WebMcpSite::parse(&site) else {
                    return;
                };
                let payload = format!("{}\topen", parsed.key());
                if let Err(err) = self.shared.transport.host_request("web_mcp", &payload) {
                    let msg = format!("Could not open {}: {err}", parsed.label());
                    self.emit_notice("mcp", false, msg).await;
                }
            }
            ClientBody::RefreshWebMcp { site } => {
                let Some(parsed) = crate::web_mcp::WebMcpSite::parse(&site) else {
                    return;
                };
                let payload = format!("{}\trefresh", parsed.key());
                if let Err(err) = self.shared.transport.host_request("web_mcp", &payload) {
                    let msg = format!("Could not refresh {}: {err}", parsed.label());
                    self.emit_notice("mcp", false, msg).await;
                } else {
                    let msg = format!("Refreshing {} status…", parsed.label());
                    self.emit_notice("mcp", true, msg).await;
                }
            }
            ClientBody::SignOutWebMcp { site } => {
                let Some(parsed) = crate::web_mcp::WebMcpSite::parse(&site) else {
                    return;
                };
                let payload = format!("{}\tsign_out", parsed.key());
                let _ = self.shared.transport.host_request("web_mcp", &payload);
                if let Some(status) = self.shared.web_mcp().clear_session(parsed.key()) {
                    self.emit(DaemonBody::WebAccountStatus(status)).await;
                }
                let msg = format!("Signed out of {}", parsed.label());
                self.emit_notice("mcp", true, msg).await;
            }
            _ => {}
        }
    }

    /// Fold one non-secret Reddit/X/YouTube WebView event into daemon state and UI.
    pub(super) async fn on_web_mcp_event(&mut self, site: String, kind: String, payload: String) {
        match kind.as_str() {
            "status" => {
                if let Some(status) = self.shared.web_mcp().apply_status_json(&site, &payload) {
                    self.emit(DaemonBody::WebAccountStatus(status)).await;
                }
            }
            "notice" => {
                if !payload.trim().is_empty() {
                    self.emit_notice("mcp", true, payload).await;
                }
            }
            "error" => {
                if !payload.trim().is_empty() {
                    self.emit_notice("mcp", false, payload).await;
                }
            }
            other => log::debug!("ignoring unknown web_mcp event kind: {other}"),
        }
    }

    /// Handle requests from the built-in Orchestrator V3 (`mesa-agents`) service.
    pub(super) async fn on_agent_ask(&mut self, ask: crate::agents::AgentAsk) {
        match ask {
            crate::agents::AgentAsk::RuntimeInfo { reply } => {
                let snap = self.build_agents_runtime_snapshot().await;
                let _ = reply.send(snap);
            }
            crate::agents::AgentAsk::Approve {
                chat_session_id,
                provider_id,
                model_id,
                mode,
                role_label,
                summary,
                preview,
                approval_mode,
                reply,
            } => {
                self.register_agent_approval(
                    chat_session_id,
                    provider_id,
                    model_id,
                    mode,
                    role_label,
                    summary,
                    preview,
                    approval_mode,
                    reply,
                )
                .await;
            }
            crate::agents::AgentAsk::Notice { ok, text } => {
                self.emit_notice("sections", ok, text).await;
            }
            crate::agents::AgentAsk::RunUpsert(run) => {
                self.conv(ConvCmd::UpsertSectionedRun { run: run.clone() });
                self.emit_run(&run).await;
            }
            crate::agents::AgentAsk::SectionUpsert(section) => {
                self.persist_and_emit_section(section).await;
            }
            crate::agents::AgentAsk::SectionDelta {
                session_id,
                section_id,
                text,
            } => {
                self.emit(DaemonBody::StreamDelta(mesa_proto::StreamDelta {
                    session_id,
                    message_id: section_id,
                    text_delta: text,
                    thinking_delta: String::new(),
                    tool_call: None,
                }))
                .await;
            }
        }
    }

    async fn build_agents_runtime_snapshot(&mut self) -> crate::agents::AgentsRuntimeSnapshot {
        let data = self.load_app_data().await;
        let active_session_id = data.as_ref().and_then(|d| d.active_session_id.clone());
        let active_project_root = data.as_ref().and_then(|d| {
            let pid = d.active_project_id.as_deref()?;
            d.projects
                .iter()
                .find(|p| p.id == pid)
                .map(|p| p.root_path.clone())
        });
        let mut providers = Vec::new();
        let mut api_keys = std::collections::HashMap::new();
        if let Some(d) = data.as_ref() {
            for cfg in &d.providers {
                if !cfg.enabled {
                    continue;
                }
                let has_key = self.shared.has_provider_key(&cfg.provider_id);
                if has_key {
                    if let Some(key) = self.shared.provider_key(&cfg.provider_id) {
                        api_keys.insert(cfg.provider_id.clone(), key);
                    }
                }
                let mut models = Vec::new();
                if !cfg.default_model.trim().is_empty() {
                    models.push(cfg.default_model.clone());
                }
                for m in crate::provider::catalog_models(&cfg.provider_id)
                    .into_iter()
                    .chain(cfg.custom_models.iter().cloned())
                {
                    if !m.trim().is_empty() && !models.iter().any(|x| x == &m) {
                        models.push(m);
                    }
                }
                providers.push(crate::agents::AvailableProvider {
                    id: cfg.provider_id.clone(),
                    display_name: cfg.display_name.clone(),
                    base_url: cfg.base_url.clone(),
                    has_key,
                    models,
                });
            }
        }
        let harnesses = self
            .harnesses
            .iter()
            .map(|h| {
                let mut models: Vec<String> = h
                    .discovered_models
                    .iter()
                    .map(|m| m.slug.clone())
                    .filter(|s| !s.trim().is_empty())
                    .collect();
                if !h.model_override.trim().is_empty()
                    && !models.iter().any(|m| m == &h.model_override)
                {
                    models.insert(0, h.model_override.clone());
                }
                let ready = h.installed && h.state == mesa_proto::HarnessState::Ready;
                crate::agents::AvailableHarness {
                    id: h.id,
                    ready,
                    signed_in: ready,
                    models,
                }
            })
            .collect();
        let research_sites = if self.section.settings.research_mode {
            data.as_ref()
                .map(|d| {
                    d.mcp_servers
                        .iter()
                        .filter(|s| s.enabled)
                        .filter_map(|s| crate::web_mcp::WebMcpSite::from_server_id(&s.id))
                        .collect()
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        crate::agents::AgentsRuntimeSnapshot {
            active_session_id,
            active_project_root,
            workspace_root: self.shared.workspace_root(),
            launcher: self.shared.launcher(),
            http_client: self.http_client(),
            settings: self.section.settings.clone(),
            quota: self.quota_settings.clone(),
            providers,
            harnesses,
            research_sites,
            git_pat: self.shared.provider_key("git_pat"),
            api_keys,
        }
    }

    /// Active project folder for `.mesa/kling/routes-trace.json`, falling back to workspace root.
    async fn kling_trace_root(&self) -> std::path::PathBuf {
        let workspace = self.shared.workspace_root();
        let Some(data) = self.load_app_data().await else {
            return workspace;
        };
        let Some(project_id) = data.active_project_id.as_deref() else {
            return workspace;
        };
        let Some(project) = data.projects.iter().find(|row| row.id == project_id) else {
            return workspace;
        };
        let rel = project.root_path.trim().trim_matches('/');
        if rel.is_empty() {
            workspace
        } else {
            workspace.join(rel)
        }
    }

    /// Whether the user explicitly turned the built-in pilot row off.
    async fn pilot_user_disabled(&self) -> bool {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::GetMeta {
            key: PILOT_DISABLED_META_KEY.to_owned(),
            reply,
        });
        let value = receiver.await.ok().and_then(|result| result.ok()).flatten();
        value.is_some()
    }
}

/// One registry row by id.
fn find_server<'a>(data: &'a AppData, id: &str) -> Option<&'a McpServerConfig> {
    data.mcp_servers.iter().find(|row| row.id == id)
}

/// Validate and normalize one save request before it reaches SQLite.
fn prepare_server(mut server: McpServerConfig, data: &AppData) -> Result<McpServerConfig, String> {
    let id = server.id.trim().to_owned();
    let is_builtin_id = matches!(
        id.as_str(),
        PILOT_SERVER_ID
            | KLING_SERVER_ID
            | REDDIT_SERVER_ID
            | X_SERVER_ID
            | YOUTUBE_SERVER_ID
            | AGENTS_SERVER_ID
    );
    if server.builtin || is_builtin_id {
        return Err("Built-in MCP server rows are managed by their toggles.".to_owned());
    }
    let name: String = server.name.trim().chars().take(MAX_NAME_CHARS).collect();
    if name.is_empty() {
        return Err("MCP server name is required.".to_owned());
    }
    let duplicate = data
        .mcp_servers
        .iter()
        .any(|row| row.id != id && row.name.eq_ignore_ascii_case(&name));
    if duplicate {
        return Err(format!("An MCP server named '{name}' already exists."));
    }
    if id.is_empty() {
        server.id = new_id("mcp");
    } else if !valid_id(&id) {
        return Err("Invalid MCP server id.".to_owned());
    } else {
        server.id = id;
    }
    server.project_id = match server
        .project_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        Some(id) if data.projects.iter().any(|project| project.id == id) => Some(id.to_owned()),
        Some(_) => return Err("Unknown project for this MCP server.".to_owned()),
        None => None,
    };
    server.name = name;
    server.command = server.command.trim().to_owned();
    server.url = server.url.trim().to_owned();
    match server.transport {
        McpTransport::Stdio => {
            if server.command.is_empty() {
                return Err("A stdio MCP server needs a command.".to_owned());
            }
        }
        McpTransport::Http => {
            if !server.url.starts_with("http://") && !server.url.starts_with("https://") {
                return Err("An HTTP MCP server needs an http(s) URL.".to_owned());
            }
        }
    }
    server.args = clean_args(server.args);
    server.env = clean_entries(server.env)?;
    server.headers = clean_entries(server.headers)?;
    Ok(server)
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_ID_CHARS
        && id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
}

fn clean_args(args: Vec<String>) -> Vec<String> {
    let mut clean = Vec::new();
    for arg in args {
        let arg = arg.trim();
        if arg.is_empty() {
            continue;
        }
        if clean.len() == MAX_LIST_ENTRIES {
            break;
        }
        clean.push(arg.to_owned());
    }
    clean
}

/// Drop blank/duplicate keys and enforce the vault-slot rule for secrets.
fn clean_entries(entries: Vec<McpEnvEntry>) -> Result<Vec<McpEnvEntry>, String> {
    let mut clean: Vec<McpEnvEntry> = Vec::new();
    for entry in entries {
        let key = entry.key.trim();
        if key.is_empty()
            || key.contains('=')
            || key.chars().any(char::is_whitespace)
            || clean.iter().any(|existing| existing.key == key)
        {
            continue;
        }
        if clean.len() == MAX_LIST_ENTRIES {
            break;
        }
        let raw_slot = entry.secret_slot.as_deref();
        let secret_slot = raw_slot.map(str::trim).filter(|slot| !slot.is_empty());
        if raw_slot.is_some() && secret_slot.is_none() {
            return Err(format!("Invalid MCP secret slot for '{key}'."));
        }
        if let Some(slot) = secret_slot {
            if !is_mcp_secret_id(slot) {
                return Err(format!("Invalid MCP secret slot for '{key}'."));
            }
        } else if entry.has_secret {
            return Err(format!("MCP entry '{key}' is missing its secret slot."));
        }
        clean.push(McpEnvEntry {
            key: key.to_owned(),
            value: if secret_slot.is_some() {
                String::new()
            } else {
                entry.value.clone()
            },
            secret_slot: secret_slot.map(str::to_owned),
            has_secret: entry.has_secret || secret_slot.is_some(),
        });
    }
    Ok(clean)
}

/// Resolve secret slots from daemon memory only; unresolved entries are skipped.
fn resolve_entries(entries: &[McpEnvEntry], shared: &Shared) -> Vec<(String, String)> {
    let mut resolved = Vec::new();
    for entry in entries {
        let key = entry.key.trim();
        if key.is_empty() {
            continue;
        }
        let value = match entry
            .secret_slot
            .as_deref()
            .map(str::trim)
            .filter(|slot| !slot.is_empty())
        {
            Some(slot) => match shared.provider_key(slot) {
                Some(secret) if !secret.is_empty() => secret,
                _ => continue,
            },
            None => entry.value.clone(),
        };
        resolved.push((key.to_owned(), value));
    }
    resolved
}

/// Guest cwd for a stdio probe: the server's project, else the active one.
fn probe_cwd(server: &McpServerConfig, data: &AppData) -> Option<String> {
    let project_id = server
        .project_id
        .as_deref()
        .or(data.active_project_id.as_deref())?;
    let project = data.projects.iter().find(|row| row.id == project_id)?;
    Some(format!("/workspace/{}", project.root_path))
}

#[cfg(test)]
mod tests {
    use mesa_core::{AppData, McpEnvEntry, McpServerConfig, McpTransport};

    use super::{clean_args, clean_entries, prepare_server, valid_id};

    fn stdio(name: &str) -> McpServerConfig {
        McpServerConfig {
            name: name.to_owned(),
            transport: McpTransport::Stdio,
            command: "/usr/bin/node".to_owned(),
            args: vec!["server.js".to_owned()],
            enabled: true,
            ..McpServerConfig::default()
        }
    }

    #[test]
    fn save_validation_rejects_builtin_harness_and_bad_transports() {
        let data = AppData::default();
        let mut builtin = stdio("pilot");
        builtin.id = "builtin-mesa-pilot".to_owned();
        assert!(prepare_server(builtin, &data).is_err());

        let mut kling = stdio("kling");
        kling.id = "builtin-mesa-kling".to_owned();
        assert!(prepare_server(kling, &data).is_err());

        let mut http = stdio("remote");
        http.transport = McpTransport::Http;
        assert!(prepare_server(http, &data).is_err());
        let mut empty = stdio("empty");
        empty.command.clear();
        assert!(prepare_server(empty, &data).is_err());

        let prepared = prepare_server(stdio("ok"), &data).expect("valid");
        assert!(prepared.id.starts_with("mcp_"));
        assert!(valid_id(&prepared.id));
        assert!(!valid_id("bad id"));
    }

    #[test]
    fn secret_entries_are_stripped_and_slots_validated() {
        let clean = clean_entries(vec![McpEnvEntry {
            key: "TOKEN".to_owned(),
            value: "plaintext".to_owned(),
            secret_slot: Some("mcp_secret:token".to_owned()),
            has_secret: false,
        }])
        .expect("valid slot");
        assert!(clean[0].value.is_empty());
        assert!(clean[0].has_secret);

        let bad = clean_entries(vec![McpEnvEntry {
            key: "TOKEN".to_owned(),
            value: "plaintext".to_owned(),
            secret_slot: Some("not-a-slot".to_owned()),
            has_secret: true,
        }]);
        assert!(bad.is_err());

        let missing = clean_entries(vec![McpEnvEntry {
            key: "TOKEN".to_owned(),
            value: "plaintext".to_owned(),
            secret_slot: None,
            has_secret: true,
        }]);
        assert!(missing.is_err());

        assert_eq!(
            clean_args(vec![" a ".to_owned(), String::new(), "b".to_owned()]),
            vec!["a".to_owned(), "b".to_owned()]
        );
    }
}
