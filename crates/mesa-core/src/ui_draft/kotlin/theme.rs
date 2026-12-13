//! Material 3 theme token extraction from `Color.kt`, `Theme.kt` and `colors.xml`.

use std::collections::HashMap;

use super::model::ThemeTokens;

/// Merge Kotlin `Color(0xFF...)` definitions and XML color entries into [`ThemeTokens`].
pub fn extract_theme(
    kt_files: &[(&str, &str)],
    xml_colors: &HashMap<String, String>,
) -> ThemeTokens {
    let mut tokens = ThemeTokens::default();
    let mut named: HashMap<String, String> = xml_colors.clone();

    for (_, text) in kt_files {
        for line in text.lines() {
            if let Some((name, hex)) = parse_kotlin_color_val(line) {
                named.insert(name.to_ascii_lowercase(), hex);
            }
        }
    }

    apply_color(
        &named,
        &["primary", "md_theme_dark_primary", "purple80"],
        &mut tokens.primary,
    );
    apply_color(&named, &["onprimary", "on_primary"], &mut tokens.on_primary);
    apply_color(
        &named,
        &["surface", "md_theme_dark_surface"],
        &mut tokens.surface,
    );
    apply_color(&named, &["onsurface", "on_surface"], &mut tokens.on_surface);
    apply_color(
        &named,
        &["background", "md_theme_dark_background"],
        &mut tokens.background,
    );
    apply_color(
        &named,
        &["onbackground", "on_background"],
        &mut tokens.on_background,
    );
    tokens
}

fn apply_color(map: &HashMap<String, String>, keys: &[&str], target: &mut String) {
    for k in keys {
        if let Some(v) = map.get(*k) {
            *target = v.clone();
            return;
        }
    }
}

/// Parse `val Primary = Color(0xFF123456)` -> `("Primary", "#123456")`.
pub fn parse_kotlin_color_val(line: &str) -> Option<(String, String)> {
    let trimmed = line.trim();
    let rest = trimmed.strip_prefix("val ")?;
    let (name_part, rhs) = rest.split_once('=')?;
    let name = name_part.trim().split(':').next()?.trim();
    let hex_start = rhs.find("Color(0x")? + "Color(0x".len();
    let hex_raw: String = rhs[hex_start..]
        .chars()
        .take_while(|c| c.is_ascii_hexdigit())
        .collect();
    let css = match hex_raw.len() {
        8 => format!("#{}", &hex_raw[2..]),
        6 => format!("#{hex_raw}"),
        _ => return None,
    };
    Some((name.to_owned(), css))
}
