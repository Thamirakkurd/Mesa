//! Pure-Rust synchronous Kotlin UI translator (Jetpack Compose + XML Views).

pub mod android_res;
pub mod anim;
pub mod compose;
pub mod html;
pub mod lexer;
pub mod model;
pub mod nav;
pub mod sample;
pub mod theme;

pub use model::{ThemeTokens, TranslatedBundle, UiAnim, UiNode, UiScreen, UiStyle};

/// Translate a set of `(relative_path, source_text)` project files into an
/// in-memory approximate web bundle served at `/translator/*`.
pub fn translate_project(files: &[(&str, &str)]) -> TranslatedBundle {
    let resources = android_res::parse_values_xml(files);
    let kt_files: Vec<(&str, &str)> = files
        .iter()
        .copied()
        .filter(|(p, _)| p.ends_with(".kt"))
        .collect();
    let theme = theme::extract_theme(&kt_files, &resources.colors);
    let routes = nav::extract_nav_routes(&kt_files);

    let mut screens = Vec::new();
    for (path, text) in &kt_files {
        screens.extend(compose::parse_compose_file(path, text, &resources.strings));
    }
    for (path, text) in files {
        let norm = path.replace('\\', "/");
        if norm.contains("res/layout/") && norm.ends_with(".xml") {
            if let Some(screen) = android_res::parse_layout_xml(&norm, text, &resources.strings) {
                screens.push(screen);
            }
        }
    }

    html::emit_html_bundle(&screens, &theme, &routes)
}
