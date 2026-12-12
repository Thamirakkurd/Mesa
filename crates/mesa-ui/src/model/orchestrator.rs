//! Orchestrator runs and settings.

use super::*;

impl AppModel {
    /// Apply one changed orchestrator run without a full snapshot.
    pub fn apply_sectioned_run(&mut self, run: SectionedRunSummary) {
        self.sectioned_runs.retain(|row| row.id != run.id);
        self.sectioned_runs.insert(0, run);
    }

    /// Apply one changed section to its run.
    pub fn apply_section_update(&mut self, run_id: &str, section: mesa_proto::SectionSummary) {
        if let Some(run) = self.sectioned_runs.iter_mut().find(|row| row.id == run_id) {
            run.sections.retain(|row| row.id != section.id);
            run.sections.push(section);
        }
    }

    /// Persist the Orchestrator settings exactly as the mode pill sends them.
    pub(super) fn send_sectioned_settings(&self) {
        bridge::send_body(ClientBody::SetSectionedSettings {
            settings: self.sectioned_settings.clone().normalized(),
        });
    }
}
