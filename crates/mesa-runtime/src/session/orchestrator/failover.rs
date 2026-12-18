//! Quota failover to the next fallback model.

use super::*;

impl Session {
    /// Respawn a quota-failed section once on the quota-fallback model.
    pub(super) async fn try_section_fallback(
        &mut self,
        run_id: &str,
        section_id: &str,
        error: &str,
    ) -> bool {
        if !pipeline::is_quota_error(error) {
            return false;
        }
        if self.section.fallback_used.contains(section_id) {
            return false;
        }
        let (Some(mut job), Some(context)) = (
            self.section.jobs.get(section_id).cloned(),
            self.section.contexts.get(run_id).cloned(),
        ) else {
            return false;
        };
        let current = pipeline::ModelRef::new(&job.row.provider_id, &job.row.model_id);
        let Some(fallback) = pipeline::resolve_quota_fallback(&context.settings, &current, false)
        else {
            return false;
        };
        self.section.fallback_used.insert(section_id.to_owned());
        // The job clone feeds `spawn_section`, so it must carry the fallback
        // too: otherwise the respawn reuses the quota-exhausted model.
        job.row.provider_id.clone_from(&fallback.provider_id);
        job.row.model_id.clone_from(&fallback.model);
        if let Some(run) = self.section.runs.get_mut(run_id) {
            if let Some(row) = run.sections.iter_mut().find(|row| row.id == section_id) {
                row.provider_id.clone_from(&fallback.provider_id);
                row.model_id.clone_from(&fallback.model);
            }
        }
        self.spawn_section(job, &context, Some(fallback)).await;
        true
    }
}
