//! Shizuku / pilot status and the device self-tests.

use super::*;

impl AppModel {
    /// Apply one live `PilotStatus` frame without a full snapshot.
    pub fn apply_pilot_status(&mut self, status: PilotStatus) {
        self.shizuku = status.shizuku;
        self.pilot_active = status.active;
    }

    /// Replace the Pilot Live preview state with the daemon's latest view.
    pub fn apply_pilot_live(&mut self, view: mesa_proto::PilotLiveView) {
        self.pilot_live = view;
    }

    /// Store one background pilot self-test report and clear the running
    /// flag the Test button set when the run started.
    pub fn apply_pilot_selftest(&mut self, report: PilotSelfTestReport) {
        self.pilot_selftest = Some(report);
        self.pilot_selftest_running = false;
    }

    /// Upsert one live Full Device Self-Test step (Running, then its
    /// verdict) and mark the run active while steps stream in.
    pub fn apply_device_selftest_step(&mut self, step: DeviceSelfTestStep) {
        if step.status == DeviceSelfTestStatus::Running {
            self.device_selftest_running = true;
        }
        match self
            .device_selftest_steps
            .iter_mut()
            .find(|row| row.step == step.step)
        {
            Some(existing) => *existing = step,
            None => self.device_selftest_steps.push(step),
        }
    }

    /// Store the final Full Device Self-Test Markdown and clear the
    /// running flag the Run button set when the run started.
    pub fn apply_device_selftest_report(&mut self, report: DeviceSelfTestReport) {
        self.device_selftest_markdown = Some(report.markdown);
        self.device_selftest_running = false;
    }
}
