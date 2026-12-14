//! Intermediate UI tree for the zero-token Kotlin translator.

use std::collections::HashMap;

/// Material 3 theme color tokens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeTokens {
    pub primary: String,
    pub on_primary: String,
    pub surface: String,
    pub on_surface: String,
    pub background: String,
    pub on_background: String,
    pub surface_variant: String,
    pub outline: String,
}

impl Default for ThemeTokens {
    fn default() -> Self {
        Self {
            primary: "#6750A4".to_owned(),
            on_primary: "#FFFFFF".to_owned(),
            surface: "#1C1B1F".to_owned(),
            on_surface: "#E6E1E5".to_owned(),
            background: "#141218".to_owned(),
            on_background: "#E6E1E5".to_owned(),
            surface_variant: "#2B2930".to_owned(),
            outline: "#49454F".to_owned(),
        }
    }
}

/// Animation descriptor mapped to CSS `@keyframes`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiAnim {
    pub kind: String,
    pub direction: String,
    pub duration_ms: u32,
}

/// Style attributes extracted from `Modifier` chains or XML attributes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UiStyle {
    pub padding_px: Option<u32>,
    pub background: Option<String>,
    pub text_color: Option<String>,
    pub fill_max_width: bool,
    pub fill_max_size: bool,
    pub animation: Option<UiAnim>,
    /// Extra inline CSS derived from Android XML attributes (orientation,
    /// padding, margin, text size/color, gravity, weight, visibility).
    pub extra_css: String,
    /// Placeholder text (`android:hint` / `contentDescription`).
    pub hint: Option<String>,
    /// Native view with no HTML equivalent (`MapView`, `SurfaceView`, custom
    /// views); rendered as a labelled placeholder box.
    pub opaque_view: bool,
}

/// One node in the translated UI tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiNode {
    pub kind: String,
    pub text: Option<String>,
    pub source_loc: String,
    pub style: UiStyle,
    pub children: Vec<UiNode>,
    pub known: bool,
}

/// One translated screen or composable entry point.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiScreen {
    pub name: String,
    pub route: Option<String>,
    pub root: UiNode,
}

/// Generated in-memory web bundle served at `/translator/*`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TranslatedBundle {
    pub files: HashMap<String, String>,
    pub screen_count: usize,
    pub warning_count: usize,
}
