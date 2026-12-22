//! Saved choices for on-phone models, kept within what the engine accepts.

use mesa_proto::{boosts, fastest, LocalProcessor, LocalSpeed, LocalTuning};
use serde::{Deserialize, Serialize};

use super::models::sanitize_model_name;
use crate::procmon::online_cpus;

/// Raised when a change to the engine makes older speed measurements meaningless.
/// Version 1 could not reach the NPU and the GPU of real phones.
const ENGINE: u32 = 2;

/// Context sizes offered by the UI (`-c` values).
const CONTEXT_SIZES: [u32; 3] = [4096, 8192, 16384];

/// Everything remembered about on-phone models, as one JSON value.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LocalLlmSettings {
    /// Selected model file name (empty = first installed model).
    pub model: String,
    #[serde(flatten)]
    pub tuning: LocalTuning,
    /// What the speed test measured, newest per model and way of running it.
    pub speeds: Vec<LocalSpeed>,
    /// The [`ENGINE`] that `speeds` were measured with.
    pub engine: u32,
}

/// How one model is going to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// Where to try it, best first.
    pub processors: Vec<LocalProcessor>,
    /// The file that drafts words ahead.
    pub draft: Option<String>,
}

impl LocalLlmSettings {
    /// Read the stored JSON. Anything unreadable becomes the defaults.
    pub fn decode(raw: &str) -> Self {
        let mut settings: Self = serde_json::from_str(raw).unwrap_or_default();
        // Up to v7.0 there was only a "CPU only" switch.
        let old: serde_json::Value = serde_json::from_str(raw).unwrap_or_default();
        if old["cpu_only"] == true {
            settings.tuning.processor = LocalProcessor::Cpu;
        }
        if settings.engine != ENGINE {
            settings.speeds.clear();
        }
        settings.normalized()
    }

    pub fn encode(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// Bring every value into the range the engine accepts.
    pub fn normalized(mut self) -> Self {
        self.engine = ENGINE;
        let tuning = &mut self.tuning;
        tuning.ctx = CONTEXT_SIZES
            .into_iter()
            .find(|size| tuning.ctx <= *size)
            .unwrap_or(CONTEXT_SIZES[2]);
        let cpus = online_cpus() as u32;
        tuning.threads = match tuning.threads {
            0 => cpus.clamp(1, 4),
            threads => threads.min(16),
        };
        // Reading a prompt gains from every core, writing does not.
        tuning.threads_batch = match tuning.threads_batch {
            0 => cpus.clamp(1, 8),
            threads => threads.min(16),
        };
        tuning.cache_reuse = match tuning.cache_reuse {
            0 => 0,
            size => size.clamp(64, 1024),
        };
        tuning.idle_minutes = match tuning.idle_minutes {
            0 => 0,
            1..=5 => 5,
            6..=15 => 10,
            _ => 30,
        };
        if !matches!(tuning.tool_calling.as_str(), "on" | "off") {
            tuning.tool_calling = "auto".to_owned();
        }
        self.model = sanitize_model_name(&self.model).unwrap_or_default();
        let model = &self.model;
        tuning.draft_model = sanitize_model_name(&tuning.draft_model)
            .filter(|draft| !mesa_proto::is_vision_projector(draft) && draft != model)
            .unwrap_or_default();
        self
    }

    /// Whether local chats may use tools. A small context has no room for them.
    pub fn tools_enabled(&self) -> bool {
        match self.tuning.tool_calling.as_str() {
            "on" => true,
            "off" => false,
            _ => self.tuning.ctx >= 8192,
        }
    }

    /// Remember a measurement in place of an older one of the same kind.
    pub fn remember(&mut self, speed: LocalSpeed) {
        self.speeds.retain(|old| {
            (&old.model, old.processor, old.boosted)
                != (&speed.model, speed.processor, speed.boosted)
        });
        self.speeds.push(speed);
    }

    /// Decide how to run `model`, given the names of the installed files.
    pub fn plan(&self, model: &str, installed: &[String]) -> Plan {
        let best = fastest(&self.speeds, model);
        // Without a measurement, the one that is usually fastest where it exists.
        let first = match self.tuning.processor {
            LocalProcessor::Auto => best.map_or(LocalProcessor::Npu, |best| best.processor),
            chosen => chosen,
        };
        // Every phone can fall back to the CPU, and most to the GPU.
        let mut processors = vec![first];
        if first == LocalProcessor::Npu {
            processors.push(LocalProcessor::Gpu);
        }
        if first != LocalProcessor::Cpu {
            processors.push(LocalProcessor::Cpu);
        }
        Plan {
            draft: self.draft_for(model, first, installed),
            processors,
        }
    }

    fn draft_for(
        &self,
        model: &str,
        processor: LocalProcessor,
        installed: &[String],
    ) -> Option<String> {
        let chosen = &self.tuning.draft_model;
        if mesa_proto::is_chat_model(chosen) && chosen != model && installed.contains(chosen) {
            return Some(chosen.clone());
        }
        let measured = |boosted: bool| {
            self.speeds
                .iter()
                .filter(|speed| speed.model == model && speed.processor == processor)
                .find(|speed| speed.boosted == boosted)
                .map(LocalSpeed::step_ms)
        };
        // A booster that was slower on this phone only costs memory.
        let helps = match (measured(true), measured(false)) {
            (Some(with), Some(without)) => with < without,
            _ => true,
        };
        (self.tuning.boost && helps)
            .then(|| booster_for(model, installed))
            .flatten()
    }
}

/// The installed booster that was made for `model`.
pub fn booster_for(model: &str, installed: &[String]) -> Option<String> {
    installed.iter().find(|file| boosts(file, model)).cloned()
}

/// Whether a model has been unused for so long that it should be unloaded.
pub fn should_idle_stop(last_used_ms: u64, now_ms: u64, idle_minutes: u64) -> bool {
    last_used_ms != 0
        && idle_minutes != 0
        && now_ms.saturating_sub(last_used_ms) >= idle_minutes.saturating_mul(60_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MODEL: &str = "LFM3-1.7B-QAD-Q4_0.gguf";
    const BOOSTER: &str = "LFM3-1.7B-DFlash2-Q4_0.gguf";

    fn speed(processor: LocalProcessor, boosted: bool, write: u32) -> LocalSpeed {
        LocalSpeed {
            model: MODEL.to_owned(),
            processor,
            boosted,
            read: 500,
            write,
            ..LocalSpeed::default()
        }
    }

    #[test]
    fn settings_survive_being_stored() {
        let mut settings = LocalLlmSettings {
            model: MODEL.to_owned(),
            ..LocalLlmSettings::default()
        };
        settings.tuning.ctx = 8192;
        settings.tuning.processor = LocalProcessor::Npu;
        settings.remember(speed(LocalProcessor::Npu, true, 60));
        let settings = settings.normalized();
        assert_eq!(LocalLlmSettings::decode(&settings.encode()), settings);
    }

    #[test]
    fn measurements_of_an_older_engine_do_not_count() {
        let mut settings = LocalLlmSettings::default().normalized();
        settings.remember(speed(LocalProcessor::Cpu, false, 20));
        let kept = LocalLlmSettings::decode(&settings.encode());
        assert_eq!(kept.speeds.len(), 1);
        settings.engine = 1;
        assert!(LocalLlmSettings::decode(&settings.encode())
            .speeds
            .is_empty());
    }

    #[test]
    fn settings_of_older_versions_are_understood() {
        let raw = r#"{"model":"m.gguf","ctx":8192,"threads":4,"threads_batch":6,
            "flash_attn":false,"cpu_only":true,"cache_reuse":128,"idle_minutes":30,
            "tool_calling":"on","draft_model":"draft.gguf"}"#;
        let settings = LocalLlmSettings::decode(raw);
        assert_eq!(settings.model, "m.gguf");
        assert_eq!((settings.tuning.ctx, settings.tuning.threads), (8192, 4));
        assert_eq!(settings.tuning.processor, LocalProcessor::Cpu);
        assert!(!settings.tuning.flash_attn);
        assert!(settings.tuning.boost);
        assert_eq!(settings.tuning.draft_model, "draft.gguf");
        assert!(settings.tools_enabled());
    }

    #[test]
    fn unreadable_settings_become_defaults() {
        for raw in ["not json", "{}", r#"{"ctx":"x"}"#] {
            let settings = LocalLlmSettings::decode(raw);
            assert_eq!(settings.tuning.ctx, 4096, "{raw}");
            assert!(settings.tuning.flash_attn);
            assert!((1..=4).contains(&settings.tuning.threads));
            assert!(!settings.tools_enabled());
        }
    }

    #[test]
    fn unsafe_names_are_dropped() {
        let mut settings = LocalLlmSettings {
            model: "../evil.bin".to_owned(),
            ..LocalLlmSettings::default()
        };
        settings.tuning.draft_model = "mmproj-SmolVLM-500M-Q8_0.gguf".to_owned();
        let settings = settings.normalized();
        assert_eq!(settings.model, "");
        assert_eq!(settings.tuning.draft_model, "");
    }

    #[test]
    fn a_booster_is_used_for_its_own_model_only() {
        let installed = [MODEL, BOOSTER, "other.gguf"].map(str::to_owned);
        let mut settings = LocalLlmSettings::default();
        let plan = settings.plan(MODEL, &installed);
        assert_eq!(plan.draft.as_deref(), Some(BOOSTER));
        assert_eq!(plan.processors[0], LocalProcessor::Npu);
        assert_eq!(plan.processors.last(), Some(&LocalProcessor::Cpu));
        assert_eq!(settings.plan("other.gguf", &installed).draft, None);
        settings.tuning.boost = false;
        assert_eq!(settings.plan(MODEL, &installed).draft, None);
    }

    #[test]
    fn measurements_decide_what_auto_means() {
        let installed = [MODEL, BOOSTER].map(str::to_owned);
        let mut settings = LocalLlmSettings::default();
        settings.remember(speed(LocalProcessor::Gpu, false, 20));
        settings.remember(speed(LocalProcessor::Npu, false, 50));
        settings.remember(speed(LocalProcessor::Npu, true, 30));
        let plan = settings.plan(MODEL, &installed);
        assert_eq!(
            plan.processors,
            [
                LocalProcessor::Npu,
                LocalProcessor::Gpu,
                LocalProcessor::Cpu
            ]
        );
        assert_eq!(plan.draft, None, "it was slower with the booster");
        settings.remember(speed(LocalProcessor::Npu, true, 90));
        assert_eq!(settings.speeds.len(), 3, "the old measurement is replaced");
        assert!(settings.plan(MODEL, &installed).draft.is_some());
        settings.tuning.processor = LocalProcessor::Cpu;
        assert_eq!(
            settings.plan(MODEL, &installed).processors,
            [LocalProcessor::Cpu]
        );
    }

    #[test]
    fn idle_models_are_unloaded_after_the_chosen_time() {
        let start = 1_000_000;
        assert!(!should_idle_stop(start, start + 599_999, 10));
        assert!(should_idle_stop(start, start + 600_000, 10));
        assert!(!should_idle_stop(start, u64::MAX, 0), "0 means never");
        assert!(!should_idle_stop(0, u64::MAX, 10), "never used");
        assert!(!should_idle_stop(start + 5000, start, 10), "clock skew");
    }
}
