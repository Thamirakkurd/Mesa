//! UI-side Phase 5 Draft UI state reducer (scoped per project).

use std::collections::HashMap;

use mesa_proto::{
    UiDraftEngine, UiDraftInfo, UiDraftRevision, UiDraftStage, UiDraftStatus, UiDraftViewport,
};

const MAX_LOG_LINES: usize = 12;

/// Per-project live progress and recent log tail for Draft UI operations.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DraftProgressState {
    pub stage: UiDraftStage,
    pub pct: u8,
    pub line: String,
    pub logs: Vec<String>,
}

/// Client-side state for Draft UI across projects.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UiDraftUiState {
    pub by_project: HashMap<String, UiDraftInfo>,
    pub revisions_by_project: HashMap<String, Vec<UiDraftRevision>>,
    pub progress_by_project: HashMap<String, DraftProgressState>,
    pub selected_viewport: UiDraftViewport,
    pub selected_engine: UiDraftEngine,
    pub sdk_licenses_accepted: bool,
}

impl UiDraftUiState {
    /// Replace known drafts from an authoritative `AppSnapshot`.
    pub fn apply_snapshot(&mut self, drafts: Vec<UiDraftInfo>) {
        self.by_project.clear();
        for d in drafts {
            self.by_project.insert(d.project_id.clone(), d);
        }
    }

    /// Apply one `DaemonBody::UiDraftState` update.
    pub fn apply_state(&mut self, info: UiDraftInfo) {
        self.selected_engine = info.active_engine;
        self.by_project.insert(info.project_id.clone(), info);
    }

    /// Apply one `DaemonBody::UiDraftProgress` update for `project_id`.
    pub fn apply_progress(
        &mut self,
        project_id: String,
        stage: UiDraftStage,
        pct: u8,
        line: String,
    ) {
        let entry = self.progress_by_project.entry(project_id).or_default();
        entry.stage = stage;
        entry.pct = pct.min(100);
        entry.line = line.clone();
        if !line.trim().is_empty() && entry.logs.last().map(String::as_str) != Some(line.as_str()) {
            entry.logs.push(line);
            if entry.logs.len() > MAX_LOG_LINES {
                let extra = entry.logs.len() - MAX_LOG_LINES;
                entry.logs.drain(0..extra);
            }
        }
    }

    /// Clear progress/logs for one project when starting a fresh action.
    pub fn clear_progress(&mut self, project_id: &str) {
        self.progress_by_project.remove(project_id);
    }

    /// Apply one `DaemonBody::UiDraftRevisions` update.
    pub fn apply_revisions(&mut self, project_id: String, revisions: Vec<UiDraftRevision>) {
        self.revisions_by_project.insert(project_id, revisions);
    }

    /// Return the active draft for `project_id`, if its status is not `Idle`.
    pub fn active_for(&self, project_id: &str) -> Option<&UiDraftInfo> {
        self.by_project
            .get(project_id)
            .filter(|d| d.status != UiDraftStatus::Idle)
    }
}

#[cfg(test)]
mod tests {
    use mesa_proto::{
        UiDraftEngine, UiDraftInfo, UiDraftRevision, UiDraftStage, UiDraftStatus, UiFramework,
    };

    use super::UiDraftUiState;

    #[test]
    fn ui_draft_reducer_tracks_state_progress_and_revisions() {
        let mut st = UiDraftUiState::default();
        let info = UiDraftInfo {
            project_id: "p1".to_owned(),
            framework: UiFramework::KotlinCompose,
            status: UiDraftStatus::Ready,
            active_engine: UiDraftEngine::Translator,
            current_rev: 2,
            last_build_ok: true,
            last_build_ms: 120,
            last_error: String::new(),
            preview_port: Some(40123),
            updated_at_ms: 99,
            ..UiDraftInfo::default()
        };
        st.apply_state(info.clone());
        assert_eq!(st.active_for("p1"), Some(&info));
        st.apply_progress(
            "p1".to_owned(),
            UiDraftStage::Building,
            60,
            "Building...".to_owned(),
        );
        let prog = st.progress_by_project.get("p1").expect("progress");
        assert_eq!(prog.pct, 60);
        assert_eq!(prog.logs.len(), 1);
        assert!(!st.progress_by_project.contains_key("p2"));
        st.apply_revisions(
            "p1".to_owned(),
            vec![UiDraftRevision {
                project_id: "p1".to_owned(),
                rev: 2,
                summary: "Top slide".to_owned(),
                ..UiDraftRevision::default()
            }],
        );
        assert_eq!(st.revisions_by_project.get("p1").map(Vec::len), Some(1));
    }
}
