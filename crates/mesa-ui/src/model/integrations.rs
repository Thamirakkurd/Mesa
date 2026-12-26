//! GitHub, MCP, skills, dev tools, backup, CI and local LLM.

use super::*;

impl AppModel {
    /// Apply one live `LocalLlmStatus` frame (install/download progress).
    pub fn apply_local_llm(&mut self, status: LocalLlmStatus) {
        self.local_llm = status;
    }

    /// Replace the GitHub repository list after a fetch.
    pub fn apply_github_repos(&mut self, username: String, repos: Vec<GitHubRepo>, error: String) {
        if !username.is_empty() {
            self.github_username = username;
        }
        self.github_repos = repos;
        self.github_error = error;
        self.github_device_flow = None;
    }

    /// Show the device-flow prompt in the GitHub connect modal.
    pub fn apply_github_device_flow(&mut self, flow: GitHubDeviceFlow) {
        self.github_device_flow = Some(flow);
    }

    /// Store the newest probe result for one MCP server.
    pub fn apply_mcp_test(&mut self, result: McpTestResult) {
        self.mcp_tests.insert(result.server_id.clone(), result);
    }

    /// Apply one live `KlingStatus` frame from the isolated Kling WebView.
    pub fn apply_kling_status(&mut self, status: KlingStatus) {
        self.kling = status;
    }

    /// Apply one live `WebAccountStatus` frame for Reddit, X or YouTube.
    pub fn apply_web_account(&mut self, status: WebAccountStatus) {
        self.web_accounts.insert(status.site.clone(), status);
    }

    /// Show the inspected `SKILL.md` body in the Skills Hub.
    pub fn apply_skill_detail(&mut self, detail: SkillDetail) {
        self.skill_detail = Some(detail);
    }

    /// Update the live guest developer-tool status from a daemon frame.
    pub fn apply_dev_tools(&mut self, tools: Vec<DevToolInfo>) {
        self.dev_tools = tools;
    }

    /// Replace the locally stored backup list.
    pub fn apply_backup_list(&mut self, files: Vec<BackupFile>) {
        self.backups = files;
    }

    /// Insert or refresh one exported archive without dropping the others.
    pub fn apply_backup_file(&mut self, file: BackupFile) {
        if let Some(existing) = self.backups.iter_mut().find(|row| row.path == file.path) {
            *existing = file;
        } else {
            self.backups.push(file);
        }
    }

    /// Remember the non-secret report of a completed restore.
    pub fn apply_restore_report(&mut self, report: RestoreReport) {
        self.restore_report = Some(report);
    }

    /// Apply one CI watcher snapshot.
    pub fn apply_ci(&mut self, status: CiStatus) {
        self.ci = status;
    }

    /// Number of enabled MCP servers (the Settings entry row count).
    pub fn enabled_mcp_count(&self) -> usize {
        self.mcp_servers
            .iter()
            .filter(|server| server.enabled)
            .count()
    }

    /// Append a bounded, sanitised harness console line (last 200 lines).
    /// A screen frame replaces earlier frames for that harness so a full-screen
    /// redraw shows one clean frame instead of stacking duplicate screens.
    pub fn push_harness_log(&mut self, log: HarnessLog) {
        if log.screen {
            let id = log.id;
            self.harness_log.retain(|e| e.id != id || !e.screen);
        }
        self.harness_log.push(log);
        if self.harness_log.len() > 200 {
            let excess = self.harness_log.len() - 200;
            self.harness_log.drain(..excess);
        }
    }

    pub(super) fn upsert_skill_row(&mut self, summary: SkillSummary) {
        let slug = summary.slug.clone();
        if let Some(existing) = self.skills.iter_mut().find(|row| row.slug == slug) {
            *existing = summary;
            return;
        }
        let needle = slug.to_lowercase();
        let pos = self
            .skills
            .iter()
            .position(|row| row.slug.to_lowercase() >= needle)
            .unwrap_or(self.skills.len());
        self.skills.insert(pos, summary);
    }
}
