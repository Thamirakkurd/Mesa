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
.k-btn {{ background: var(--primary); color: var(--on-primary); border: 0; border-radius: 999px; padding: 8px 16px; font-weight: 600; }}
.k-unknown {{ border: 1px dashed var(--outline); border-radius: 8px; padding: 8px; font-size: 12px; opacity: 0.85; }}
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

fn render_node(node: &UiNode, out: &mut String, warnings: &mut usize) {
    let mut style = String::new();
    if let Some(px) = node.style.padding_px {
        style.push_str(&format!("padding:{px}px;"));
    }
    if let Some(bg) = &node.style.background {
        style.push_str(&format!("background:{};", esc(bg)));
    }
    if node.style.fill_max_width {
        style.push_str("width:100%;");
    }
    if let Some(anim) = &node.style.animation {
        style.push_str(&format!("animation:{};", anim_css_value(anim)));
    }
    let style_attr = if style.is_empty() {
        String::new()
    } else {
        format!(" style=\"{style}\"")
    };
    let src = esc(&node.source_loc);

    if !node.known {
        *warnings += 1;
        out.push_str(&format!(
            "<div class=\"k-unknown\" data-src=\"{src}\"{style_attr}>[{}] {}</div>",
            esc(&node.kind),
            esc(node.text.as_deref().unwrap_or(&node.source_loc))
        ));
        return;
    }

    let (tag, class) = match node.kind.as_str() {
        "TopAppBar" | "SmallTopAppBar" | "CenterAlignedTopAppBar" => ("div", "k-topbar"),
        "Card" | "ElevatedCard" | "Surface" => ("div", "k-card"),
        "Button" | "OutlinedButton" | "TextButton" => ("button", "k-btn"),
        "Text" | "TextView" => ("p", "k-text"),
        _ => ("div", "k-box"),
    };
    out.push_str(&format!(
        "<{tag} class=\"{class}\" data-src=\"{src}\"{style_attr}>"
    ));
    if let Some(t) = &node.text {
        out.push_str(&esc(t));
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
}
