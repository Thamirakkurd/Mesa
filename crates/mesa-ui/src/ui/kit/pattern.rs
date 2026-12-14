//! Small pattern drawings for cards and the empty chat.
//!
//! Each drawing is built in code from dots, stripes, waves, a sun and hills,
//! in palette colours, so it costs no image file. The same seed always draws
//! the same picture, which is how a project keeps its own pattern.

use dioxus::prelude::*;

/// Width and height of the drawing's own coordinate space.
const W: u32 = 160;
const H: u32 = 64;

/// FNV-1a over the seed's bytes.
fn hash(seed: &str) -> u64 {
    let mut value: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in seed.bytes() {
        value ^= u64::from(byte);
        value = value.wrapping_mul(0x0100_0000_01b3);
    }
    value
}

/// The numbers one seed decides: sun position, hill height, line count and
/// which fill (dots or stripes) the hill gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Layout {
    sun_x: u32,
    sun_r: u32,
    hill: u32,
    waves: u32,
    stripes: bool,
}

fn layout(seed: &str) -> Layout {
    let bits = hash(seed);
    Layout {
        sun_x: 30 + (bits % 100) as u32,
        sun_r: 9 + ((bits >> 8) % 8) as u32,
        hill: 26 + ((bits >> 16) % 14) as u32,
        waves: 2 + ((bits >> 24) % 3) as u32,
        stripes: (bits >> 32).is_multiple_of(2),
    }
}

/// The SVG body for one layout. Pattern fills (`url(#mp-dots)` /
/// `url(#mp-stripes)`) are **document-global** in SVG: two `<defs>` blocks
/// with the same ids anywhere in the page collide, and the browser
/// resolves every reference to the *first* match. Since `Pattern` renders
/// in many cards (and is re-rendered on every state change), each instance
/// gets its own id suffix from the seed hash plus the caller-supplied
/// `unique` counter, so no two live instances share a def.
fn markup_for(spec: Layout, unique: &str) -> String {
    let Layout {
        sun_x,
        sun_r,
        hill,
        waves,
        stripes,
    } = spec;
    let hill_top = H - hill;
    let sun_y = hill_top.saturating_sub(4);
    let fill = if stripes {
        format!("url(#mp-stripes-{unique})")
    } else {
        format!("url(#mp-dots-{unique})")
    };
    let mut lines = String::new();
    for index in 0..waves {
        let y = hill_top + 5 + index * 6;
        lines.push_str(&format!(
            r#"<path d="M0 {y} Q40 {up} 80 {y} T160 {y}" fill="none" stroke="var(--on-card)" stroke-width="1.4" opacity="0.8"/>"#,
            up = y.saturating_sub(7)
        ));
    }
    format!(
        r#"<defs><pattern id="mp-dots-{unique}" width="6" height="6" patternUnits="userSpaceOnUse"><circle cx="3" cy="3" r="1.1" fill="var(--on-card)"/></pattern><pattern id="mp-stripes-{unique}" width="5" height="5" patternUnits="userSpaceOnUse" patternTransform="rotate(45)"><rect width="2" height="5" fill="var(--on-card)"/></pattern></defs><circle cx="{sun_x}" cy="{sun_y}" r="{sun_r}" fill="var(--danger)"/><path d="M0 {hill_top} Q60 {peak} 110 {hill_top} T160 {hill_top} V{H} H0 Z" fill="{fill}" opacity="0.55"/>{lines}"#,
        peak = hill_top.saturating_sub(10),
    )
}

/// A pattern drawing that fills its parent card; the card sets the colour
/// behind it and the drawing uses the on-card colour.
///
/// Each instance mounts its own `<defs>` with unique pattern ids
/// (`mp-dots-<n>` / `mp-stripes-<n>`): SVG fill references are
/// document-global, so two cards redefining `#mp-dots` collide.
#[component]
pub fn Pattern(seed: String, #[props(default)] class: String) -> Element {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    // Allocated once per mounted instance: a render-time `fetch_add` would
    // change the SVG ids (and so the markup) on every parent re-render.
    let unique = use_hook(|| COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    let body = markup_for(layout(&seed), &unique.to_string());
    let html = format!(
        r#"<svg viewBox="0 0 {W} {H}" preserveAspectRatio="xMidYMax slice" aria-hidden="true">{body}</svg>"#
    );
    rsx! {
        span { class: "pattern {class}", dangerous_inner_html: "{html}" }
    }
}

#[cfg(test)]
mod tests {
    use super::{layout, markup_for};

    #[test]
    fn same_seed_draws_the_same_picture() {
        assert_eq!(
            markup_for(layout("mesa"), "7"),
            markup_for(layout("mesa"), "7")
        );
    }

    #[test]
    fn different_seeds_draw_different_pictures() {
        let names = ["mesa", "terrasync", "docs", "garden", "notes", "tools"];
        let mut seen: Vec<String> = names
            .iter()
            .map(|name| markup_for(layout(name), "7"))
            .collect();
        seen.sort();
        seen.dedup();
        assert!(seen.len() >= 5);
    }

    #[test]
    fn layout_stays_inside_the_canvas() {
        for seed in ["", "a", "Mesa", "a much longer project name"] {
            let spec = layout(seed);
            assert!(spec.sun_x + spec.sun_r < 160);
            assert!(spec.hill < 64);
        }
    }
}
