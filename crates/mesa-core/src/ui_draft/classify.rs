//! Classify changed draft file paths into the minimal rebuild action.

use mesa_proto::UiFramework;

/// Action the Draft UI runtime should take after a batch of file edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DraftAction {
    /// No runtime action needed (e.g. `dx serve` already hot-reloads it).
    Noop,
    /// Restart `dx serve` (Cargo.toml or build.rs changed).
    RestartDioxus,
    /// Rerun the instant Kotlin translator and queue an incremental real build.
    TranslateAndBuild,
    /// Full Gradle real build (build scripts or manifest changed).
    FullRealBuild,
}

/// Choose the highest-impact [`DraftAction`] needed for `changed_paths`.
pub fn classify_changes(framework: UiFramework, changed_paths: &[&str]) -> DraftAction {
    let mut action = DraftAction::Noop;
    for raw in changed_paths {
        let path = raw.replace('\\', "/");
        let next = match framework {
            UiFramework::Dioxus => classify_dioxus(&path),
            UiFramework::KotlinCompose | UiFramework::KotlinViews => classify_kotlin(&path),
            UiFramework::Unsupported => DraftAction::Noop,
        };
        action = merge_action(action, next);
    }
    action
}

fn classify_dioxus(path: &str) -> DraftAction {
    let file = path.rsplit('/').next().unwrap_or(path);
    if file == "Cargo.toml" || file == "Cargo.lock" || file == "build.rs" || file == "Dioxus.toml" {
        DraftAction::RestartDioxus
    } else {
        DraftAction::Noop
    }
}

fn classify_kotlin(path: &str) -> DraftAction {
    let file = path.rsplit('/').next().unwrap_or(path);
    if file.ends_with(".gradle")
        || file.ends_with(".gradle.kts")
        || file == "gradle.properties"
        || file == "libs.versions.toml"
        || file == "AndroidManifest.xml"
    {
        return DraftAction::FullRealBuild;
    }
    if file.ends_with(".kt") || file.ends_with(".kts") || file.ends_with(".xml") {
        return DraftAction::TranslateAndBuild;
    }
    DraftAction::Noop
}

fn merge_action(a: DraftAction, b: DraftAction) -> DraftAction {
    let rank = |x: DraftAction| match x {
        DraftAction::Noop => 0,
        DraftAction::TranslateAndBuild => 1,
        DraftAction::RestartDioxus => 2,
        DraftAction::FullRealBuild => 3,
    };
    if rank(b) > rank(a) {
        b
    } else {
        a
    }
}
