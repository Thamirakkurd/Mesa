//! Emit approximate HTML/CSS/JS from translated Kotlin [`UiScreen`] trees.
//!
//! Every element carries `data-src="file:line"`; unknown composables render as
//! labelled boxes so nothing is ever silently dropped.

use std::collections::HashMap;

use super::anim::{anim_css_value, animation_keyframes_css};
use super::model::{ThemeTokens, TranslatedBundle, UiNode, UiScreen};

/// Render all screens and theme tokens into an in-memory web bundle.
pub fn emit_html_bundle(
    screens: &[UiScreen],
    theme: &ThemeTokens,
    routes: &[String],
) -> TranslatedBundle {
    let mut warnings = 0usize;
    let mut screen_html = String::new();
    for (idx, screen) in screens.iter().enumerate() {
        let active = if idx == 0 { " active" } else { "" };
        screen_html.push_str(&format!(
            "<section class=\"mesa-screen{active}\" data-screen=\"{}\">",
            esc(&screen.name)
        ));
        render_node(&screen.root, &mut screen_html, &mut warnings);
        screen_html.push_str("</section>");
    }
    if screens.is_empty() {
        screen_html.push_str(
            "<p class=\"mesa-empty\">No @Composable functions or res/layout/*.xml screens found yet.</p>",
        );
    }

    let mut nav_buttons = String::new();
    for (idx, screen) in screens.iter().enumerate() {
        let active = if idx == 0 { " active" } else { "" };
        nav_buttons.push_str(&format!(
            "<button class=\"mesa-nav-btn{active}\" data-target=\"{}\">{}</button>",
            esc(&screen.name),
            esc(&screen.name)
        ));
    }
    let route_hint = if routes.is_empty() {
        String::new()
    } else {
        format!(
            "<div class=\"mesa-routes\">Routes: {}</div>",
            esc(&routes.join(", "))
        )
    };

    let css = build_css(theme);
    let html = format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>Kotlin Translator · Approximate</title>
<link rel="stylesheet" href="style.css">
</head>
<body>
<div class="mesa-banner">Approximate · instant (use Real render for 100% accuracy)</div>
<nav class="mesa-nav">{nav_buttons}</nav>
{route_hint}
<main class="mesa-canvas">{screen_html}</main>
<script>
document.querySelectorAll(".mesa-nav-btn").forEach(btn => {{
  btn.onclick = () => {{
    const target = btn.dataset.target;
    document.querySelectorAll(".mesa-nav-btn").forEach(b => b.classList.toggle("active", b === btn));
    document.querySelectorAll(".mesa-screen").forEach(s => s.classList.toggle("active", s.dataset.screen === target));
  }};
}});
document.addEventListener("click", ev => {{
  const el = ev.target.closest("[data-src]");
  if (el) fetch("/__mesa/src?loc=" + encodeURIComponent(el.dataset.src)).catch(() => {{}});
}});
</script>
</body>
</html>"#
    );

    let mut files = HashMap::new();
    files.insert("index.html".to_owned(), html);
    files.insert("style.css".to_owned(), css);
    TranslatedBundle {
        files,
        screen_count: screens.len(),
        warning_count: warnings,
    }
}

fn build_css(theme: &ThemeTokens) -> String {
    format!(
        r#":root {{
  --primary: {primary};
  --on-primary: {on_primary};
  --surface: {surface};
  --on-surface: {on_surface};
  --bg: {bg};
  --on-bg: {on_bg};
  --surface-variant: {sv};
  --outline: {outline};
}}
* {{ box-sizing: border-box; }}
body {{ margin: 0; font-family: system-ui, sans-serif; background: var(--bg); color: var(--on-bg); }}
.mesa-banner {{ font-size: 11px; padding: 6px 10px; background: var(--surface-variant); color: var(--on-surface); border-bottom: 1px solid var(--outline); }}
.mesa-nav {{ display: flex; gap: 6px; padding: 8px; overflow-x: auto; background: var(--surface); }}
.mesa-nav-btn {{ border: 1px solid var(--outline); background: transparent; color: var(--on-surface); border-radius: 999px; padding: 4px 10px; font-size: 12px; cursor: pointer; }}
.mesa-nav-btn.active {{ background: var(--primary); color: var(--on-primary); border-color: var(--primary); }}
.mesa-routes {{ font-size: 11px; padding: 4px 10px; opacity: 0.8; }}
.mesa-screen {{ display: none; padding: 12px; flex-direction: column; gap: 10px; }}
.mesa-screen.active {{ display: flex; }}
.k-card {{ background: var(--surface); border: 1px solid var(--outline); border-radius: 12px; padding: 12px; }}
.k-topbar {{ background: var(--surface); border-bottom: 1px solid var(--outline); padding: 10px 12px; font-weight: 600; }}
.k-btn {{ align-self: flex-start; background: var(--primary); color: var(--on-primary); border: 0; border-radius: 999px; padding: 8px 16px; font-weight: 600; font-size: 14px; }}
.k-unknown {{ border: 1px dashed var(--outline); border-radius: 8px; padding: 8px; font-size: 12px; opacity: 0.85; }}
.k-box {{ display: flex; flex-direction: column; gap: 8px; min-width: 0; }}
.k-row {{ flex-direction: row; flex-wrap: wrap; align-items: center; }}
.k-text {{ margin: 0; line-height: 1.35; }}
.k-input {{ width: 100%; padding: 10px 12px; border: 1px solid var(--outline); border-radius: 8px; background: var(--surface); color: var(--on-surface); font: inherit; }}
.k-toggle {{ display: flex; align-items: center; gap: 8px; }}
.k-image {{ min-width: 40px; min-height: 40px; display: flex; align-items: center; justify-content: center; background: var(--surface-variant); border-radius: 8px; font-size: 11px; opacity: 0.8; }}
.k-progress {{ height: 4px; width: 100%; background: var(--surface-variant); border-radius: 2px; overflow: hidden; }}
.k-progress span {{ display: block; height: 100%; width: 40%; background: var(--primary); }}
.k-slider {{ width: 100%; accent-color: var(--primary); }}
.k-native {{ min-height: 120px; display: flex; align-items: center; justify-content: center; background: repeating-linear-gradient(45deg, var(--surface), var(--surface) 10px, var(--surface-variant) 10px, var(--surface-variant) 20px); border: 1px dashed var(--outline); border-radius: 8px; font-size: 12px; color: var(--on-surface); }}
{keyframes}"#,
        primary = theme.primary,
        on_primary = theme.on_primary,
        surface = theme.surface,
        on_surface = theme.on_surface,
        bg = theme.background,
        on_bg = theme.on_background,
        sv = theme.surface_variant,
        outline = theme.outline,
        keyframes = animation_keyframes_css()
    )
}

/// HTML rendering role for a Compose composable or Android View kind.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    TopBar,
    Card,
    Button,
    Text,
    Input,
    Toggle,
    Image,
    Progress,
    Slider,
    Row,
    Box,
}

const TOPBAR_KINDS: &[&str] = &[
    "TopAppBar",
    "SmallTopAppBar",
    "CenterAlignedTopAppBar",
    "Toolbar",
    "MaterialToolbar",
    "AppBarLayout",
];
const CARD_KINDS: &[&str] = &[
    "Card",
    "ElevatedCard",
    "OutlinedCard",
    "Surface",
    "CardView",
    "MaterialCardView",
];
const BUTTON_KINDS: &[&str] = &[
    "Button",
    "OutlinedButton",
    "TextButton",
    "FilledTonalButton",
    "IconButton",
    "MaterialButton",
    "AppCompatButton",
    "ImageButton",
    "FloatingActionButton",
    "ExtendedFloatingActionButton",
    "Chip",
];
const TEXT_KINDS: &[&str] = &["Text", "TextView", "MaterialTextView", "AppCompatTextView"];
const INPUT_KINDS: &[&str] = &[
    "EditText",
    "TextInputEditText",
    "AppCompatEditText",
    "AutoCompleteTextView",
    "TextField",
    "OutlinedTextField",
];
const TOGGLE_KINDS: &[&str] = &[
    "CheckBox",
    "Checkbox",
    "MaterialCheckBox",
    "Switch",
    "SwitchCompat",
    "SwitchMaterial",
    "MaterialSwitch",
    "RadioButton",
    "MaterialRadioButton",
];
const IMAGE_KINDS: &[&str] = &[
    "ImageView",
    "AppCompatImageView",
    "ShapeableImageView",
    "Image",
    "Icon",
];
const PROGRESS_KINDS: &[&str] = &[
    "ProgressBar",
    "LinearProgressIndicator",
    "CircularProgressIndicator",
];
const SLIDER_KINDS: &[&str] = &["SeekBar", "Slider", "RangeSlider"];
const ROW_KINDS: &[&str] = &["Row", "LazyRow", "FlowRow"];

fn role_for(kind: &str) -> Role {
    const TABLE: &[(&[&str], Role)] = &[
        (TOPBAR_KINDS, Role::TopBar),
        (CARD_KINDS, Role::Card),
        (BUTTON_KINDS, Role::Button),
        (TEXT_KINDS, Role::Text),
        (INPUT_KINDS, Role::Input),
        (TOGGLE_KINDS, Role::Toggle),
        (IMAGE_KINDS, Role::Image),
        (PROGRESS_KINDS, Role::Progress),
        (SLIDER_KINDS, Role::Slider),
        (ROW_KINDS, Role::Row),
    ];
    TABLE
        .iter()
        .find(|(kinds, _)| kinds.contains(&kind))
        .map_or(Role::Box, |(_, role)| *role)
}

fn node_style(node: &UiNode) -> String {
    let mut style = String::new();
    if let Some(px) = node.style.padding_px {
        style.push_str(&format!("padding:{px}px;"));
    }
    if let Some(bg) = &node.style.background {
        style.push_str(&format!("background:{};", esc(bg)));
    }
    if node.style.fill_max_width {
        style.push_str("width:100%;align-self:stretch;");
    }
    if let Some(anim) = &node.style.animation {
        style.push_str(&format!("animation:{};", anim_css_value(anim)));
    }
    style.push_str(&esc(&node.style.extra_css));
    if style.is_empty() {
        String::new()
    } else {
        format!(" style=\"{style}\"")
    }
}

fn render_node(node: &UiNode, out: &mut String, warnings: &mut usize) {
    let style_attr = node_style(node);
    let src = esc(&node.source_loc);
    let label = node
        .text
        .as_deref()
        .or(node.style.hint.as_deref())
        .map(esc)
        .unwrap_or_default();

    if !node.known {
        *warnings += 1;
        out.push_str(&format!(
            "<div class=\"k-unknown\" data-src=\"{src}\"{style_attr}>[{}] {}</div>",
            esc(&node.kind),
            esc(node.text.as_deref().unwrap_or(&node.source_loc))
        ));
        return;
    }
    if node.style.opaque_view && node.children.is_empty() {
        out.push_str(&format!(
            "<div class=\"k-native\" data-src=\"{src}\"{style_attr}>{}</div>",
            esc(&node.kind)
        ));
        return;
    }

    let attrs = format!("data-src=\"{src}\"{style_attr}");
    match role_for(&node.kind) {
        Role::Input => {
            out.push_str(&format!("<input class='k-input' readonly {attrs}"));
            out.push_str(&format!(" placeholder='{label}'>"));
        }
        Role::Toggle => {
            out.push_str(&format!("<label class='k-toggle' {attrs}>"));
            out.push_str(&format!("<input type='checkbox' disabled> {label}</label>"));
        }
        Role::Image => {
            out.push_str(&format!("<div class='k-image' {attrs}>{label}</div>"));
        }
        Role::Progress => {
            out.push_str(&format!(
                "<div class='k-progress' {attrs}><span></span></div>"
            ));
        }
        Role::Slider => {
            out.push_str(&format!(
                "<input class='k-slider' type='range' disabled {attrs}>"
            ));
        }
        role => render_container(node, role, &attrs, &label, out, warnings),
    }
}

fn render_container(
    node: &UiNode,
    role: Role,
    attrs: &str,
    label: &str,
    out: &mut String,
    warnings: &mut usize,
) {
    let (tag, class) = match role {
        Role::TopBar => ("div", "k-topbar"),
        Role::Card => ("div", "k-card"),
        Role::Button => ("button", "k-btn"),
        Role::Text => ("p", "k-text"),
        Role::Row => ("div", "k-box k-row"),
        _ => ("div", "k-box"),
    };
    out.push_str(&format!("<{tag} class=\"{class}\" {attrs}>"));
    // Hints/content descriptions label leaf widgets, never layout containers.
    if matches!(role, Role::Button | Role::Text) {
        out.push_str(label);
    } else if let Some(text) = &node.text {
        out.push_str(&esc(text));
    }
    for child in &node.children {
        render_node(child, out, warnings);
    }
    out.push_str(&format!("</{tag}>"));
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}
