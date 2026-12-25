//! Assistant (Skydive) settings, status and event payloads.
//!
//! Nothing here carries a secret: `disclosed_providers` lists vendor names the
//! user has been shown, never keys.

use serde::{Deserialize, Serialize};

/// How much the assistant is allowed to do with the device.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AssistantMode {
    /// Explain and annotate only; never injects input.
    #[default]
    Guide,
    /// Plans actions and shows them without injecting input.
    DryRun,
    /// Executes actions behind the safety gate.
    Act,
}

impl AssistantMode {
    /// Short badge label used by the overlay and the UI.
    pub fn label(self) -> &'static str {
        match self {
            Self::Guide => "Guide",
            Self::DryRun => "Dry",
            Self::Act => "Act",
        }
    }
}

/// Which model backend drives the assistant.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AssistantBackendKind {
    /// Text planner over the user's configured provider.
    #[default]
    Planner,
    /// Half-duplex Gemini Live.
    GeminiLive1,
    /// Full-duplex Gemini Live.
    GeminiLiveDuplex1,
    /// OpenAI Realtime.
    OpenAiRealtime,
}

impl AssistantBackendKind {
    /// Vendor that receives screen frames / microphone audio.
    pub fn vendor(self) -> &'static str {
        match self {
            Self::Planner => "mesa",
            Self::GeminiLive1 | Self::GeminiLiveDuplex1 => "google",
            Self::OpenAiRealtime => "openai",
        }
    }

    /// Human label for the settings sheet.
    pub fn label(self) -> &'static str {
        match self {
            Self::Planner => "Planner",
            Self::GeminiLive1 => "Gemini Live 1",
            Self::GeminiLiveDuplex1 => "Gemini Live Duplex 1",
            Self::OpenAiRealtime => "OpenAI Realtime",
        }
    }
}

/// Where screen frames come from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AssistantCaptureSource {
    /// Raw screencap over the Shizuku bridge.
    #[default]
    Shizuku,
    /// Continuous Android MediaProjection frames.
    MediaProjection,
}

impl AssistantCaptureSource {
    /// Whether this source polls the screen over Shizuku.
    ///
    /// MediaProjection-only setups never spawn the Shizuku loop; the default
    /// (`Shizuku`) keeps the fallback available, which the loop itself
    /// suppresses while MediaProjection frames are fresh.
    pub fn captures_shizuku(self) -> bool {
        matches!(self, Self::Shizuku)
    }
}

/// Persisted assistant preferences (`app_meta["assistant_settings"]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssistantSettings {
    pub mode: AssistantMode,
    pub backend: AssistantBackendKind,
    /// Overrides the backend's default live model when non-empty.
    pub live_model: String,
    pub capture_source: AssistantCaptureSource,
    pub spoken_replies: bool,
    /// Ask before risky actions. Defaults to ON.
    #[serde(default = "default_true")]
    pub confirmations: bool,
    /// Whether the first-use disclosure has been accepted.
    pub disclosure_accepted: bool,
    /// Vendors named in the accepted disclosure.
    pub disclosed_providers: Vec<String>,
    /// Explicit provider picked in the Assistant sheet (empty = fall back to
    /// the active chat session's provider). Values mirror `ProviderKind` ids,
    /// e.g. `"local"`, `"deepseek"`, `"gemini"`, `"anthropic"`, `"openai"`,
    /// `"openrouter"`, `"custom"`.
    #[serde(default)]
    pub provider_id: String,
    /// Explicit model picked in the Assistant sheet (empty = the provider's
    /// default, or the active session's model). A GGUF filename for local.
    #[serde(default)]
    pub model_id: String,
    /// Optional on-device vision pair. These are private model-library basenames.
    #[serde(default)]
    pub screen_model: String,
    #[serde(default)]
    pub screen_projector: String,
    /// Send only screen descriptions and controls to the selected API model.
    #[serde(default)]
    pub describe_only: bool,
    /// Show numbered Set-of-Mark badges on screen so the user can say "tap 7".
    #[serde(default)]
    pub show_numbers: bool,
    /// Run Assistant/Pilot automation on an off-screen VirtualDisplay (M5).
    #[serde(default)]
    pub background_display: bool,
    /// Learn and replay verified multi-step navigation edges locally (M6).
    #[serde(default = "default_true")]
    pub action_memory_enabled: bool,
    /// Ignore every voice but the one that Mesa was taught.
    #[serde(default)]
    pub only_my_voice: bool,
    /// Who translates and answers questions about the words on the screen. Empty: Mesa
    /// picks a service or CLI that the user has set up.
    #[serde(default)]
    pub words_provider: String,
    #[serde(default)]
    pub words_model: String,
    /// The language of the last translation.
    #[serde(default)]
    pub words_language: String,
    /// Packages that the user has locked: Mesa neither looks nor touches anything in them.
    #[serde(default)]
    pub locked_apps: Vec<String>,
    /// Packages that Mesa would lock by itself, such as banks, and the user does not want to.
    #[serde(default)]
    pub unlocked_apps: Vec<String>,
}

/// One app on the phone.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhoneApp {
    pub package: String,
    pub name: String,
    /// `Bank`, `Payment` or `Passwords`, or nothing.
    pub kind: String,
    pub locked: bool,
}

fn default_true() -> bool {
    true
}

impl Default for AssistantSettings {
    fn default() -> Self {
        Self {
            mode: AssistantMode::default(),
            backend: AssistantBackendKind::default(),
            live_model: String::new(),
            capture_source: AssistantCaptureSource::default(),
            spoken_replies: false,
            confirmations: true,
            disclosure_accepted: false,
            disclosed_providers: Vec::new(),
            provider_id: String::new(),
            model_id: String::new(),
            screen_model: String::new(),
            screen_projector: String::new(),
            describe_only: false,
            show_numbers: false,
            background_display: false,
            action_memory_enabled: true,
            only_my_voice: false,
            words_provider: String::new(),
            words_model: String::new(),
            words_language: String::new(),
            locked_apps: Vec::new(),
            unlocked_apps: Vec::new(),
        }
    }
}

/// Vendor that receives Assistant data for `provider_id`.
///
/// One mapping for the whole workspace: the runtime checks the disclosure
/// with it and the UI lists the same vendors, so Start can never stall
/// because the two sides spelled a provider differently.
pub fn assistant_vendor_for(provider_id: &str) -> &str {
    match provider_id {
        // Local GGUF never leaves the device.
        "local-gguf" | "local-llm" | "local" => "local",
        "gemini" | "google" => "google",
        "anthropic" | "claude" => "anthropic",
        "openai" => "openai",
        "openrouter" => "openrouter",
        "deepseek" => "deepseek",
        "opencode" => "opencode",
        "custom" => "custom",
        other => other,
    }
}

/// Merge freshly accepted vendors into an existing disclosure list.
///
/// Appends each provider (trimmed, empty entries skipped) that is not already
/// present, so accepting a new vendor never revokes consent for older ones.
pub fn merge_disclosed_providers(existing: &[String], incoming: &[String]) -> Vec<String> {
    let mut merged: Vec<String> = existing.to_vec();
    for provider in incoming {
        let provider = provider.trim();
        if !provider.is_empty() && !merged.iter().any(|seen| seen == provider) {
            merged.push(provider.to_owned());
        }
    }
    merged
}

/// Vendors that must be disclosed before an Assistant run may start.
///
/// The live backend's vendor always comes first; a Planner run adds the
/// explicitly picked provider (or the active session's provider when the
/// picker is empty). Local GGUF adds nothing: it stays on the device.
pub fn required_disclosed_providers(
    settings: &AssistantSettings,
    active_provider_id: &str,
) -> Vec<String> {
    let mut required = Vec::new();
    let mut push = |vendor: &str| {
        if !vendor.is_empty() && vendor != "local" && !required.iter().any(|seen| seen == vendor) {
            required.push(vendor.to_owned());
        }
    };
    match settings.backend {
        AssistantBackendKind::Planner => {
            let provider_id = if settings.provider_id.is_empty() {
                active_provider_id
            } else {
                settings.provider_id.as_str()
            };
            push(assistant_vendor_for(provider_id));
        }
        AssistantBackendKind::GeminiLive1 | AssistantBackendKind::GeminiLiveDuplex1 => {
            push("google");
        }
        AssistantBackendKind::OpenAiRealtime => push("openai"),
    }
    required
}

/// Live assistant state shown in the dock and the settings sheet.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssistantStatus {
    pub running: bool,
    pub label: String,
    pub mode: AssistantMode,
    pub backend: AssistantBackendKind,
    pub error: String,
    /// Where the time of the newest task went, in words.
    pub timing: String,
    /// How Mesa touches the screen right now. Empty: it cannot.
    pub control: String,
    pub role: AssistantRole,
}

/// Whether Mesa is the phone's digital assistant, which the power button opens.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AssistantRole {
    /// This phone does not let Mesa be one.
    #[default]
    Unsupported,
    Free,
    Held,
}

/// A risky action waiting for the user's yes/no.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssistantConfirmPrompt {
    pub confirm_id: String,
    pub summary: String,
    pub reason: String,
    pub countdown_s: u32,
}

/// One step inside a user-saved procedural Assistant workflow.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssistantWorkflowStep {
    /// Step kind: `"open"`, `"key"`, `"tap_label"`, `"type_var"`,
    /// `"copy_from_screen"`, or `"act_goal"`.
    pub kind: String,
    /// Target URL/app, key name, UI label, variable name, or focused goal.
    pub value: String,
    /// Optional human label shown in the Assistant sheet.
    #[serde(default)]
    pub label: String,
}

/// Non-secret saved procedural workflow for fast local/hybrid replay.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssistantWorkflowInfo {
    pub id: String,
    pub name: String,
    pub trigger_text: String,
    pub steps: Vec<AssistantWorkflowStep>,
    pub use_count: u32,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// One annotation to paint, mirroring the overlay's flat draw line.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssistantDrawItem {
    pub id: String,
    pub kind: String,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub x2: i32,
    pub y2: i32,
    pub r: i32,
    pub step: u32,
    pub text: String,
    pub color: String,
    pub keep: bool,
}

impl AssistantDrawItem {
    /// The tab-separated line `AssistantDrawOverlay` parses.
    ///
    /// Tabs and newlines inside text/id fields are replaced with spaces so
    /// untrusted labels can never corrupt the flat 13-field wire format.
    pub fn to_wire_line(&self) -> String {
        let clean = |s: &str| s.replace(['\t', '\n', '\r'], " ");
        format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            clean(&self.id),
            clean(&self.kind),
            self.x,
            self.y,
            self.w,
            self.h,
            self.x2,
            self.y2,
            self.r,
            self.step,
            clean(&self.color),
            u8::from(self.keep),
            clean(&self.text),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_default_to_confirmations_on() {
        let settings = AssistantSettings::default();
        assert!(settings.confirmations);
        assert_eq!(settings.mode, AssistantMode::Guide);
        assert_eq!(settings.backend, AssistantBackendKind::Planner);
        assert_eq!(settings.capture_source, AssistantCaptureSource::Shizuku);
        assert!(!settings.disclosure_accepted);
    }

    #[test]
    fn legacy_settings_json_without_confirmations_keeps_it_on() {
        let json = r#"{"mode":"Act","backend":"Planner","live_model":"","capture_source":"Shizuku",
            "spoken_replies":false,"disclosure_accepted":true,"disclosed_providers":["google"]}"#;
        let settings: AssistantSettings = serde_json::from_str(json).expect("legacy json");
        assert!(settings.screen_model.is_empty());
        assert!(settings.screen_projector.is_empty());
        assert!(!settings.describe_only);
        assert!(settings.confirmations, "missing field must default to true");
        assert_eq!(settings.mode, AssistantMode::Act);
    }

    #[test]
    fn vendors_map_to_backends() {
        assert_eq!(AssistantBackendKind::Planner.vendor(), "mesa");
        assert_eq!(AssistantBackendKind::GeminiLiveDuplex1.vendor(), "google");
        assert_eq!(AssistantBackendKind::OpenAiRealtime.vendor(), "openai");
    }

    #[test]
    fn draw_item_wire_line_is_tab_separated() {
        let item = AssistantDrawItem {
            id: "a1".to_owned(),
            kind: "label".to_owned(),
            x: 10,
            y: 20,
            color: "red".to_owned(),
            keep: true,
            text: "hello".to_owned(),
            ..AssistantDrawItem::default()
        };
        let line = item.to_wire_line();
        let fields: Vec<&str> = line.split('\t').collect();
        assert_eq!(fields.len(), 13);
        assert_eq!(fields[0], "a1");
        assert_eq!(fields[1], "label");
        assert_eq!(fields[11], "1");
        assert_eq!(fields[12], "hello");
    }
}
