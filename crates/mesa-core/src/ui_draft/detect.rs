//! Deterministic UI framework detection from workspace file paths and contents.

use mesa_proto::UiFramework;

/// Result of inspecting a project's files for a supported UI framework.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectionResult {
    pub framework: UiFramework,
    /// Detected Dioxus version (e.g. `"0.7"`) or Android `compileSdk` (e.g. `"35"`).
    pub version_hint: Option<String>,
    /// Human-readable reason explaining the detection.
    pub reason: String,
}

/// Detect the UI framework from `(relative_path, file_text)` pairs.
///
/// Paths may use `/` or `\` separators. Only small manifest/build files need
/// their text populated; layout XML paths can pass empty text.
pub fn detect_framework(files: &[(&str, &str)]) -> DetectionResult {
    if let Some(res) = detect_dioxus(files) {
        return res;
    }
    if let Some(res) = detect_kotlin_compose(files) {
        return res;
    }
    if let Some(res) = detect_kotlin_views(files) {
        return res;
    }
    DetectionResult {
        framework: UiFramework::Unsupported,
        version_hint: None,
        reason: "No Dioxus Cargo.toml or Android Kotlin UI project detected".to_owned(),
    }
}

fn detect_dioxus(files: &[(&str, &str)]) -> Option<DetectionResult> {
    for (path, text) in files {
        let norm = path.replace('\\', "/");
        if norm == "Cargo.toml" || norm.ends_with("/Cargo.toml") {
            if let Some(ver) = extract_dioxus_version(text) {
                return Some(DetectionResult {
                    framework: UiFramework::Dioxus,
                    version_hint: ver.clone(),
                    reason: match ver {
                        Some(v) => format!("Found dioxus {v} in {norm}"),
                        None => format!("Found dioxus dependency in {norm}"),
                    },
                });
            }
        }
    }
    None
}

/// Extract the version string from a `dioxus = ...` entry in `Cargo.toml`.
pub fn extract_dioxus_version(cargo_toml: &str) -> Option<Option<String>> {
    for line in cargo_toml.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            continue;
        }
        let Some(rest) = trimmed
            .strip_prefix("dioxus")
            .filter(|r| r.starts_with([' ', '\t', '=', '.']))
        else {
            continue;
        };
        if rest.starts_with('.') {
            continue;
        }
        let Some((_, rhs)) = rest.split_once('=') else {
            continue;
        };
        let eq = rhs.trim();
        if let Some(v) = quoted_value(eq) {
            return Some(Some(v));
        }
        if let Some(idx) = eq.find("version") {
            let after = &eq[idx + "version".len()..];
            if let Some((_, rhs)) = after.split_once('=') {
                if let Some(v) = quoted_value(rhs.trim()) {
                    return Some(Some(v));
                }
            }
        }
        return Some(None);
    }
    None
}

fn quoted_value(s: &str) -> Option<String> {
    let inner = s.strip_prefix('"')?;
    let end = inner.find('"')?;
    Some(inner[..end].to_owned())
}

fn detect_kotlin_compose(files: &[(&str, &str)]) -> Option<DetectionResult> {
    let mut has_android_app = false;
    let mut has_compose = false;
    let mut compile_sdk = None;

    for (path, text) in files {
        let norm = path.replace('\\', "/");
        if !(norm.ends_with("build.gradle") || norm.ends_with("build.gradle.kts")) {
            continue;
        }
        if text.contains("com.android.application") {
            has_android_app = true;
        }
        if text.contains("compose = true")
            || text.contains("compose true")
            || text.contains("androidx.compose")
            || text.contains("org.jetbrains.kotlin.plugin.compose")
        {
            has_compose = true;
        }
        if compile_sdk.is_none() {
            compile_sdk = extract_compile_sdk(text);
        }
    }

    if has_android_app && has_compose {
        return Some(DetectionResult {
            framework: UiFramework::KotlinCompose,
            version_hint: compile_sdk,
            reason: "Found com.android.application with Jetpack Compose enabled".to_owned(),
        });
    }
    None
}

fn detect_kotlin_views(files: &[(&str, &str)]) -> Option<DetectionResult> {
    let mut has_layout_xml = false;
    let mut compile_sdk = None;
    for (path, text) in files {
        let norm = path.replace('\\', "/");
        if norm.contains("res/layout/") && norm.ends_with(".xml") {
            has_layout_xml = true;
        }
        if (norm.ends_with("build.gradle") || norm.ends_with("build.gradle.kts"))
            && compile_sdk.is_none()
        {
            compile_sdk = extract_compile_sdk(text);
        }
    }
    if has_layout_xml {
        return Some(DetectionResult {
            framework: UiFramework::KotlinViews,
            version_hint: compile_sdk,
            reason: "Found Android res/layout/*.xml files".to_owned(),
        });
    }
    None
}

fn extract_compile_sdk(gradle: &str) -> Option<String> {
    for line in gradle.lines() {
        let trimmed = line.trim();
        let after = trimmed
            .find("compileSdkVersion")
            .map(|i| &trimmed[i + "compileSdkVersion".len()..])
            .or_else(|| {
                trimmed
                    .find("compileSdk")
                    .map(|i| &trimmed[i + "compileSdk".len()..])
            });
        if let Some(rest) = after {
            let digits: String = rest
                .trim_start_matches([' ', '=', '('])
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if !digits.is_empty() {
                return Some(digits);
            }
        }
    }
    None
}
