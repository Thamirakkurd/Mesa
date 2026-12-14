//! Phase 5 Draft UI mode types shared between the daemon and the WebView UI.
//!
//! All fields are non-secret metadata: framework detection, engine status,
//! viewport selection and revision history.

use serde::{Deserialize, Serialize};

/// UI framework detected in a user project workspace.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum UiFramework {
    Dioxus,
    KotlinCompose,
    KotlinViews,
    #[default]
    Unsupported,
}

impl UiFramework {
    /// Stable lowercase identifier persisted in SQLite.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dioxus => "dioxus",
            Self::KotlinCompose => "kotlin_compose",
            Self::KotlinViews => "kotlin_views",
            Self::Unsupported => "unsupported",
        }
    }

    /// Parse a persisted SQLite framework identifier.
    pub fn parse(raw: &str) -> Self {
        match raw {
            "dioxus" => Self::Dioxus,
            "kotlin_compose" => Self::KotlinCompose,
            "kotlin_views" => Self::KotlinViews,
            _ => Self::Unsupported,
        }
    }

    /// Human-readable label shown in the Draft UI sheet.
    pub fn label(self) -> &'static str {
        match self {
            Self::Dioxus => "Dioxus (Rust)",
            Self::KotlinCompose => "Kotlin (Jetpack Compose)",
            Self::KotlinViews => "Kotlin (XML Views)",
            Self::Unsupported => "Unsupported",
        }
    }
}

/// Rendering engine tab inside the shared Draft UI preview page.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum UiDraftEngine {
    #[default]
    DioxusLive,
    Translator,
    RealRender,
}

impl UiDraftEngine {
    /// Stable query parameter value for the preview shell.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DioxusLive => "live",
            Self::Translator => "translator",
            Self::RealRender => "real",
        }
    }

    /// Human-readable tab label.
    pub fn label(self) -> &'static str {
        match self {
            Self::DioxusLive => "Live",
            Self::Translator => "Translator",
            Self::RealRender => "Real render",
        }
    }
}

/// Lifecycle state of a project's Draft UI session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum UiDraftStatus {
    #[default]
    Idle,
    SettingUp,
    Building,
    Ready,
    Error,
}

impl UiDraftStatus {
    /// Stable lowercase identifier persisted in SQLite.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::SettingUp => "setting_up",
            Self::Building => "building",
            Self::Ready => "ready",
            Self::Error => "error",
        }
    }

    /// Short human-readable label for status pills.
    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "Idle",
            Self::SettingUp => "Setting up",
            Self::Building => "Building",
            Self::Ready => "Ready",
            Self::Error => "Error",
        }
    }

    /// Parse a persisted SQLite status identifier.
    pub fn parse(raw: &str) -> Self {
        match raw {
            "setting_up" => Self::SettingUp,
            "building" => Self::Building,
            "ready" => Self::Ready,
            "error" => Self::Error,
            _ => Self::Idle,
        }
    }
}

/// Progress stage reported during toolchain setup, build, or real render.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum UiDraftStage {
    #[default]
    Detecting,
    CopyingWorkspace,
    InstallingToolchain,
    Translating,
    Building,
    InstallingApk,
    Capturing,
    Ready,
    Error,
}

impl UiDraftStage {
    /// Short human-readable label for progress bars.
    pub fn label(self) -> &'static str {
        match self {
            Self::Detecting => "Detecting framework",
            Self::CopyingWorkspace => "Preparing draft copy",
            Self::InstallingToolchain => "Installing toolchain",
            Self::Translating => "Translating UI",
            Self::Building => "Building preview",
            Self::InstallingApk => "Installing draft APK",
            Self::Capturing => "Capturing screenshot",
            Self::Ready => "Ready",
            Self::Error => "Error",
        }
    }
}

/// Viewport preset for the shared Draft UI preview page.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum UiDraftViewport {
    #[default]
    Phone,
    PhoneLandscape,
    Foldable,
    Tablet,
    Desktop,
    Fill,
}

impl UiDraftViewport {
    /// Stable query parameter value for the preview shell.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Phone => "phone",
            Self::PhoneLandscape => "phone-landscape",
            Self::Foldable => "foldable",
            Self::Tablet => "tablet",
            Self::Desktop => "desktop",
            Self::Fill => "fill",
        }
    }

    /// Human-readable label shown in the viewport picker.
    pub fn label(self) -> &'static str {
        match self {
            Self::Phone => "Phone",
            Self::PhoneLandscape => "Phone landscape",
            Self::Foldable => "Foldable",
            Self::Tablet => "Tablet",
            Self::Desktop => "Desktop",
            Self::Fill => "Fill",
        }
    }
}

/// Persisted and live state of a project's Draft UI session.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiDraftInfo {
    pub project_id: String,
    pub framework: UiFramework,
    pub status: UiDraftStatus,
    pub active_engine: UiDraftEngine,
    pub current_rev: u32,
    pub last_build_ok: bool,
    pub last_build_ms: u64,
    pub last_error: String,
    pub preview_port: Option<u16>,
    pub updated_at_ms: i64,
    #[serde(default)]
    pub version_hint: String,
    #[serde(default)]
    pub toolchain_installed: Option<bool>,
    #[serde(default)]
    pub toolchain_detail: String,
}

/// One revision recorded in a draft's private git history.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiDraftRevision {
    pub project_id: String,
    pub rev: u32,
    pub summary: String,
    pub session_id: String,
    pub message_id: String,
    pub files_changed: u32,
    pub insertions: u32,
    pub deletions: u32,
    pub screenshot_path: String,
    pub created_at_ms: i64,
}
