//! Shizuku / pilot status and the device self-tests.

use super::*;

impl SessionModelOption {
    /// The stable identity of one Live session choice: its provider and model
    /// ids. It never depends on list position, so a refreshed picker keeps the
    /// choice on the same model, and a custom model id survives a refresh.
    pub fn key(&self) -> String {
        format!("{}\u{1f}{}", self.provider_id, self.model_id)
    }
}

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

    /// Replace the Live session state with the daemon's latest view.
    pub fn apply_pilot_session(&mut self, view: mesa_proto::PilotSessionView) {
        self.pilot_session = view;
    }

    /// Replace the speech setup state with the daemon's latest view.
    pub fn apply_speech_setup(&mut self, view: mesa_proto::SpeechSetupView) {
        self.speech_setup = view;
    }

    /// Replace the assistant state with the daemon's latest view.
    pub fn apply_assistant(&mut self, view: mesa_proto::AssistantView) {
        self.assistant = view;
    }

    /// Replace the voice test state with the daemon's latest view.
    pub fn apply_pilot_voice_test(&mut self, view: mesa_proto::PilotVoiceTestView) {
        self.pilot_voice_test = view;
    }

    /// Picker rows for a Live session: every model the chat picker offers.
    /// CLI harness rows stay visible, marked unavailable.
    pub fn session_model_options(&self) -> Vec<SessionModelOption> {
        let mut options = Vec::new();
        for group in self.model_options() {
            let cli = group.provider_id.starts_with("cli-");
            for model in group.models {
                let label = if cli {
                    format!(
                        "{} · {model} (unavailable: CLI harnesses cannot run a Live session yet)",
                        group.label
                    )
                } else {
                    format!("{} · {model}", group.label)
                };
                options.push(SessionModelOption {
                    provider_id: group.provider_id.clone(),
                    model_id: model,
                    label,
                    selectable: !cli,
                });
            }
        }
        options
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
