//! Shizuku / pilot status and its self-test.

use super::*;

impl AppModel {
    /// Apply one live `PilotStatus` frame without a full snapshot.
    pub fn apply_pilot_status(&mut self, status: PilotStatus) {
        self.shizuku = status.shizuku;
        self.pilot_active = status.active;
    }

    /// Store one background pilot self-test report and clear the running
    /// flag the Test button set when the run started.
    pub fn apply_pilot_selftest(&mut self, report: PilotSelfTestReport) {
        self.pilot_selftest = Some(report);
        self.pilot_selftest_running = false;
    }
}
