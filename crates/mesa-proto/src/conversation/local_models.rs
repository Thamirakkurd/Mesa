//! The models Mesa offers to download, and what each `.gguf` file is for.

use serde::{Deserialize, Serialize};

/// Optional small on-device reader, installed through the ordinary GGUF downloader.
pub const READER_MODEL: &str = "SmolVLM-500M-Instruct-Q8_0.gguf";
pub const READER_PROJECTOR: &str = "mmproj-SmolVLM-500M-Instruct-Q8_0.gguf";

pub fn reader_url(projector: bool) -> String {
    let file = if projector {
        READER_PROJECTOR
    } else {
        READER_MODEL
    };
    format!("https://huggingface.co/ggml-org/SmolVLM-500M-Instruct-GGUF/resolve/main/{file}")
}

/// What a `.gguf` file is for. Only a chat model can answer on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelFileKind {
    Chat,
    /// Lets one particular model look at pictures.
    Projector,
    /// Drafts words ahead for one particular model, which then checks them.
    Booster,
}

/// Tell what a file is for by its name, which is how these files are published.
pub fn model_file_kind(name: &str) -> ModelFileKind {
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("mmproj")
        || lower.ends_with(".mmproj.gguf")
        || lower.contains(".mmproj-")
        || lower.contains("-mmproj-")
        || lower.contains("-mmproj.")
    {
        ModelFileKind::Projector
    } else if booster_mark(&lower).is_some() {
        ModelFileKind::Booster
    } else {
        ModelFileKind::Chat
    }
}

/// Where the booster part of a lowercase file name starts.
fn booster_mark(lower: &str) -> Option<usize> {
    ["-dflash", "-dspark", "-lilicorr", "-eagle3"]
        .iter()
        .find_map(|mark| lower.find(mark))
}

/// A projector belongs in the file manager, never in the chat model list.
pub fn is_vision_projector(name: &str) -> bool {
    model_file_kind(name) == ModelFileKind::Projector
}

/// Whether this file can answer on its own.
pub fn is_chat_model(name: &str) -> bool {
    model_file_kind(name) == ModelFileKind::Chat
}

/// Whether `booster` was made for `model`. A booster is named after its model:
/// `LFM3-1.7B-DFlash2-Q4_0.gguf` speeds up every `LFM3-1.7B-….gguf`.
pub fn boosts(booster: &str, model: &str) -> bool {
    let (booster, model) = (booster.to_ascii_lowercase(), model.to_ascii_lowercase());
    let Some(end) = booster_mark(&booster) else {
        return false;
    };
    is_chat_model(&model)
        && model
            .strip_prefix(&booster[..end])
            .is_some_and(|rest| rest.starts_with(['-', '.', '_']))
}

/// A curated GGUF download with a pinned digest. Custom URLs are separate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalModelPreset {
    pub id: &'static str,
    pub label: &'static str,
    /// One line that helps to choose. Empty when the label says it all.
    pub note: &'static str,
    pub repo: &'static str,
    /// Pinned where known, so that the digest always fits the file.
    pub revision: &'static str,
    pub file: &'static str,
    pub sha256: &'static str,
    /// Approximate download size in megabytes, for display only.
    pub approx_size_mb: u32,
    /// The id of the model this is an optional extra for. Empty for a model.
    pub extra_for: &'static str,
}

impl LocalModelPreset {
    /// The resumable download URL for this preset.
    pub fn url(self) -> String {
        format!(
            "https://huggingface.co/{}/resolve/{}/{}",
            self.repo, self.revision, self.file
        )
    }

    /// The optional extras that belong to this model.
    pub fn extras(self) -> impl Iterator<Item = &'static Self> {
        LOCAL_MODEL_PRESETS
            .iter()
            .filter(move |preset| preset.extra_for == self.id)
    }
}

/// Curated chat models of up to about 6 GB, and the extras for some of them.
pub const LOCAL_MODEL_PRESETS: &[LocalModelPreset] = &[
    LocalModelPreset {
        id: "gemma4-e4b",
        label: "Gemma 4 E4B Q4_K_M (smart assistant)",
        note: "Assistant test: 106 of 115 tasks. Large, so it needs plenty of free memory.",
        repo: "unsloth/gemma-4-E4B-it-GGUF",
        revision: "bfc15c382204943c3a8fff0c750b94ae2364d7a3",
        file: "gemma-4-E4B-it-Q4_K_M.gguf",
        sha256: "85a896a047553e842f25297ee5b031d64ff30147d9c4af17b1e4b394cd1fab87",
        approx_size_mb: 4977,
        extra_for: "",
    },
    LocalModelPreset {
        id: "nemotron35-e4b",
        label: "Nemotron 3.5 Bolt E4B Q4_K_M (smart assistant)",
        note: "Assistant test: 107 of 115 tasks. The largest file here, best with 16 GB of memory.",
        repo: "nvidia/NVIDIA-Nemotron-3.5-Bolt-E4B-4GB",
        revision: "f42033d1f1cbbb6c01610ee05d33644e7a611f49",
        file: "Nemotron-3.5-Bolt-E4B-Q4_K_M.gguf",
        sha256: "813360d24b7a366bd376f6ad479d4064d33c00568a9ca69eee514832f31f6514",
        approx_size_mb: 6180,
        extra_for: "",
    },
    LocalModelPreset {
        id: "qwen35-9b",
        label: "Qwen3.5 9B Q4_K_M (best thinker)",
        note: "Assistant test: 106 of 115 tasks. Slower, and best with 16 GB of memory.",
        repo: "unsloth/Qwen3.5-9B-GGUF",
        revision: "3885219b6810b007914f3a7950a8d1b469d598a5",
        file: "Qwen3.5-9B-Q4_K_M.gguf",
        sha256: "03b74727a860a56338e042c4420bb3f04b2fec5734175f4cb9fa853daf52b7e8",
        approx_size_mb: 5680,
        extra_for: "",
    },
    LocalModelPreset {
        id: "lfm3-1.7b",
        label: "LFM3 1.7B Q4_0 (newest, fast)",
        note: "Assistant test: 90 of 115 tasks. 16 languages, including Arabic.",
        repo: "LiquidAI/LFM3-1.7B-GGUF",
        revision: "cd0c74c575b5c416f3011b5b4c298077f26ca8c2",
        file: "LFM3-1.7B-QAD-Q4_0.gguf",
        sha256: "43a7d09a0e9cba91b63eb7052488b9564569bddfd65754d2e426465e572a7452",
        approx_size_mb: 1050,
        extra_for: "",
    },
    LocalModelPreset {
        id: "lfm3-1.7b-booster",
        label: "Booster",
        note: "Guesses words ahead. It can also be slower: run the speed test first.",
        repo: "LiquidAI/LFM3-1.7B-DFlash2-GGUF",
        revision: "d061c25fbbc1c516a1e0ff077e0195bf860d2277",
        file: "LFM3-1.7B-DFlash2-Q4_0.gguf",
        sha256: "21f902addbb3c402f022a63fc2b06f94393eccc091de3c9da7f61451ddd63707",
        approx_size_mb: 232,
        extra_for: "lfm3-1.7b",
    },
    LocalModelPreset {
        id: "lfm3-vl-2b",
        label: "LFM3-VL 2B Q4_0 (can see pictures)",
        note: "Assistant test: 94 of 115 tasks. Needs the picture part below to see.",
        repo: "LiquidAI/LFM3-VL-2B-GGUF",
        revision: "1add221a5ea6c047fcf1eaaf2d247939d7cf8849",
        file: "LFM3-VL-2B-QAD-Q4_0.gguf",
        sha256: "621c455376cb96a20891697deb9975c6fb47dd5ea98ed3ad1f3b7e8f24f0b1e6",
        approx_size_mb: 1050,
        extra_for: "",
    },
    LocalModelPreset {
        id: "lfm3-vl-2b-projector",
        label: "Picture part",
        note: "",
        repo: "LiquidAI/LFM3-VL-2B-GGUF",
        revision: "1add221a5ea6c047fcf1eaaf2d247939d7cf8849",
        file: "mmproj-LFM3-VL-2B-Q8_0.gguf",
        sha256: "c5c5b58d544a18da919172d2d0368090ea1a4a351b6feb7f8a326a264a5918ab",
        approx_size_mb: 203,
        extra_for: "lfm3-vl-2b",
    },
    LocalModelPreset {
        id: "lfm3-vl-2b-booster",
        label: "Booster",
        note: "Guesses words ahead. It can also be slower: run the speed test first.",
        repo: "LiquidAI/LFM3-VL-2B-DFlash2-GGUF",
        revision: "029d22bdaef815fd6ec44e9a6b01521b947a1729",
        file: "LFM3-VL-2B-DFlash2-Q4_0.gguf",
        sha256: "f6df837d96a28440f252450cabc8ba9555300eb86f68231c75ffeac9c596feeb",
        approx_size_mb: 232,
        extra_for: "lfm3-vl-2b",
    },
    LocalModelPreset {
        id: "nemotron35-e2b",
        label: "Nemotron 3.5 Bolt E2B Q4_K_M (fast assistant)",
        note: "Assistant test: 104 of 115 tasks.",
        repo: "nvidia/NVIDIA-Nemotron-3.5-Bolt-E2B-2GB",
        revision: "2d9e14bfc11f514814d65fd3c1f7126ded6cc524",
        file: "Nemotron-3.5-Bolt-E2B-Q4_K_M.gguf",
        sha256: "ca72b685d193c997f7a118aa00d95bf82b6ca69de7b91e540b4b602ac570c014",
        approx_size_mb: 4094,
        extra_for: "",
    },
    LocalModelPreset {
        id: "qwen35-4b",
        label: "Qwen3.5 4B Q4_K_M (careful assistant)",
        note: "Assistant test: 100 of 115 tasks. Slow in that test.",
        repo: "unsloth/Qwen3.5-4B-GGUF",
        revision: "e87f176479d0855a907a41277aca2f8ee7a09523",
        file: "Qwen3.5-4B-Q4_K_M.gguf",
        sha256: "00fe7986ff5f6b463e62455821146049db6f9313603938a70800d1fb69ef11a4",
        approx_size_mb: 2741,
        extra_for: "",
    },
    LocalModelPreset {
        id: "llama32-1b",
        label: "Llama 3.2 1B Q4_K_M (lightweight)",
        note: "Assistant test: 74 of 115 tasks.",
        repo: "bartowski/Llama-3.2-1B-Instruct-GGUF",
        revision: "main",
        file: "Llama-3.2-1B-Instruct-Q4_K_M.gguf",
        sha256: "6f85a640a97cf2bf5b8e764087b1e83da0fdb51d7c9fab7d0fece9385611df83",
        approx_size_mb: 810,
        extra_for: "",
    },
    LocalModelPreset {
        id: "qwen25-1.5b",
        label: "Qwen2.5 1.5B Q4_K_M (small)",
        note: "Assistant test: 83 of 115 tasks.",
        repo: "Qwen/Qwen2.5-1.5B-Instruct-GGUF",
        revision: "main",
        file: "qwen2.5-1.5b-instruct-q4_k_m.gguf",
        sha256: "6a1a2eb6d15622bf3c96857206351ba97e1af16c30d7a74ee38970e434e9407e",
        approx_size_mb: 1120,
        extra_for: "",
    },
    LocalModelPreset {
        id: "qwen25-coder-3b",
        label: "Qwen2.5-Coder 3B Q4_K_M (coding)",
        note: "Assistant test: 95 of 115 tasks.",
        repo: "Qwen/Qwen2.5-Coder-3B-Instruct-GGUF",
        revision: "main",
        file: "qwen2.5-coder-3b-instruct-q4_k_m.gguf",
        sha256: "724fb256bec1ff062b2f65e4569e871ad2e95ab2a3989723d1769c54294730b7",
        approx_size_mb: 2100,
        extra_for: "",
    },
    LocalModelPreset {
        id: "llama32-3b",
        label: "Llama 3.2 3B Q4_K_M (general)",
        note: "Assistant test: 62 of 115 tasks.",
        repo: "bartowski/Llama-3.2-3B-Instruct-GGUF",
        revision: "main",
        file: "Llama-3.2-3B-Instruct-Q4_K_M.gguf",
        sha256: "6c1a2b41161032677be168d354123594c0e6e67d2b9227c84f296ad037c728ff",
        approx_size_mb: 2020,
        extra_for: "",
    },
    LocalModelPreset {
        id: "phi4-mini",
        label: "Phi-4-mini 3.8B Q4_K_M (general)",
        note: "Assistant test: 92 of 115 tasks.",
        repo: "bartowski/microsoft_Phi-4-mini-instruct-GGUF",
        revision: "main",
        file: "microsoft_Phi-4-mini-instruct-Q4_K_M.gguf",
        sha256: "01999f17c39cc3074afae5e9c539bc82d45f2dd7faa3917c66cbef76fce8c0c2",
        approx_size_mb: 2490,
        extra_for: "",
    },
];

/// Where an on-phone model runs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LocalProcessor {
    /// The fastest one that was measured, otherwise the first one that works.
    #[default]
    Auto,
    Npu,
    Gpu,
    Cpu,
}

impl LocalProcessor {
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Npu => "NPU",
            Self::Gpu => "GPU",
            Self::Cpu => "CPU",
        }
    }
}

/// How on-phone models run. Kept between starts of the app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LocalTuning {
    /// How many tokens the model can keep in mind.
    pub ctx: u32,
    /// CPU threads while writing (0 = choose automatically).
    pub threads: u32,
    /// CPU threads while reading (0 = choose automatically).
    pub threads_batch: u32,
    /// Flash Attention with a smaller, quantized memory.
    pub flash_attn: bool,
    /// Reuse earlier text in pieces of at least this many tokens (0 = off).
    pub cache_reuse: u32,
    /// Unload the model after this many unused minutes (0 = never).
    pub idle_minutes: u32,
    /// Tools in local chats: `"auto"`, `"on"` or `"off"`.
    pub tool_calling: String,
    /// A small model of the same family that drafts words ahead (empty = off).
    pub draft_model: String,
    pub processor: LocalProcessor,
    /// Use the booster made for a model whenever it is installed.
    pub boost: bool,
}

impl Default for LocalTuning {
    fn default() -> Self {
        Self {
            ctx: 4096,
            threads: 0,
            threads_batch: 0,
            flash_attn: true,
            cache_reuse: 256,
            idle_minutes: 10,
            tool_calling: "auto".to_owned(),
            draft_model: String::new(),
            processor: LocalProcessor::Auto,
            boost: true,
        }
    }
}

/// One measured way of running one model on this phone.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LocalSpeed {
    pub model: String,
    pub processor: LocalProcessor,
    pub boosted: bool,
    /// Tokens read per second.
    pub read: u32,
    /// Tokens written per second.
    pub write: u32,
    /// Seconds until the model was ready.
    pub load: u32,
    /// Why it cannot be used. Empty when it works.
    pub error: String,
}

impl LocalSpeed {
    pub fn works(&self) -> bool {
        self.error.is_empty() && self.read > 0 && self.write > 0
    }

    /// Milliseconds for a typical assistant step: some screen to read, a line to write.
    pub fn step_ms(&self) -> u32 {
        if !self.works() {
            return u32::MAX;
        }
        300_000 / self.read + 30_000 / self.write
    }
}

/// The fastest working way to run `model`, if it was measured.
pub fn fastest<'a>(speeds: &'a [LocalSpeed], model: &str) -> Option<&'a LocalSpeed> {
    speeds
        .iter()
        .filter(|speed| speed.model == model && speed.works())
        .min_by_key(|speed| speed.step_ms())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_booster_belongs_to_its_own_model_only() {
        let text = "LFM3-1.7B-DFlash2-Q4_0.gguf";
        assert!(boosts(text, "LFM3-1.7B-QAD-Q4_0.gguf"));
        assert!(boosts(text, "lfm3-1.7b-q8_0.gguf"));
        assert!(!boosts(text, "LFM3-VL-2B-QAD-Q4_0.gguf"));
        assert!(!boosts(text, "LFM3-1.7Bx-Q4_0.gguf"));
        assert!(!boosts(text, text));
        assert!(!boosts("LFM3-1.7B-QAD-Q4_0.gguf", "LFM3-1.7B-Q8_0.gguf"));
    }

    #[test]
    fn extras_are_never_offered_as_chat_models() {
        assert_eq!(
            model_file_kind("model.mmproj.gguf"),
            ModelFileKind::Projector
        );
        assert_eq!(
            model_file_kind("GUI-Owl-1.5-4B-Instruct.mmproj-Q8_0.gguf"),
            ModelFileKind::Projector
        );
        assert_eq!(
            model_file_kind("GUI-Owl-1.5-4B-Instruct-mmproj-f16.gguf"),
            ModelFileKind::Projector
        );
        assert!(is_chat_model("LFM3-1.7B-QAD-Q4_0.gguf"));
        for preset in LOCAL_MODEL_PRESETS {
            assert_eq!(is_chat_model(preset.file), preset.extra_for.is_empty());
        }
    }

    #[test]
    fn every_extra_fits_a_listed_model() {
        for extra in LOCAL_MODEL_PRESETS {
            if extra.extra_for.is_empty() {
                continue;
            }
            let model = LOCAL_MODEL_PRESETS
                .iter()
                .find(|preset| preset.id == extra.extra_for)
                .expect("the model of an extra");
            assert!(model.extras().any(|found| found == extra));
            if model_file_kind(extra.file) == ModelFileKind::Booster {
                assert!(boosts(extra.file, model.file), "{}", extra.id);
            }
        }
    }

    #[test]
    fn the_fastest_way_must_also_work() {
        let speed = |processor, read, write, error: &str| LocalSpeed {
            model: "m.gguf".to_owned(),
            processor,
            read,
            write,
            error: error.to_owned(),
            ..LocalSpeed::default()
        };
        let speeds = [
            speed(LocalProcessor::Npu, 3000, 60, "wrong answer"),
            speed(LocalProcessor::Gpu, 400, 25, ""),
            speed(LocalProcessor::Cpu, 90, 30, ""),
        ];
        let best = fastest(&speeds, "m.gguf").expect("one works");
        assert_eq!(best.processor, LocalProcessor::Gpu);
        assert!(fastest(&speeds, "other.gguf").is_none());
    }

    #[test]
    fn digests_are_complete() {
        for preset in LOCAL_MODEL_PRESETS {
            assert_eq!(preset.sha256.len(), 64, "{}", preset.id);
            assert!(preset.sha256.bytes().all(|byte| byte.is_ascii_hexdigit()));
        }
    }
}
