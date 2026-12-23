//! A small landscape for every project and every run.
//!
//! Each drawing is built in code from a sky, a sun, a table mountain and two dunes, so it
//! costs no image file. The same seed always draws the same picture, which is how a project
//! keeps its own. Colours are turns of the page's hue: a new wallpaper recolours them all.

use dioxus::prelude::*;

/// Width and height of the drawing's own coordinate space.
const W: u32 = 160;
const H: u32 = 64;

/// How far a drawing may turn away from the page's hue, in degrees.
const TURNS: [i32; 6] = [0, 30, -40, 60, -75, -110];

/// FNV-1a over the seed's bytes.
fn hash(seed: &str) -> u64 {
    let mut value: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in seed.bytes() {
        value ^= u64::from(byte);
        value = value.wrapping_mul(0x0100_0000_01b3);
    }
    value
}

/// The numbers one seed decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Layout {
    turn: i32,
    sun_x: u32,
    sun_y: u32,
    sun_r: u32,
    /// Left edge and width of the mountain's flat top.
    table_x: u32,
    table_w: u32,
    table_h: u32,
    dune: u32,
}

fn layout(seed: &str) -> Layout {
    let bits = hash(seed);
    let pick = |shift: u32, from: u32, choices: u64| from + ((bits >> shift) % choices) as u32;
    Layout {
        turn: TURNS[(bits % TURNS.len() as u64) as usize],
        sun_x: pick(8, 24, 112),
        sun_y: pick(16, 16, 14),
        sun_r: pick(22, 7, 6),
        table_x: pick(28, 14, 80),
        table_w: pick(36, 22, 26),
        table_h: pick(42, 15, 13),
        dune: pick(48, 0, 12),
    }
}

/// A colour as lightness, colourfulness and a turn of the page's hue.
fn colour(light: f32, colourful: f32, turn: i32) -> String {
    format!("oklch({light} calc({colourful} * var(--c)) calc(var(--h) + {turn}))")
}

fn markup(spec: Layout) -> String {
    let Layout {
        turn,
        sun_x,
        sun_y,
        sun_r,
        table_x,
        table_w,
        table_h,
        dune,
    } = spec;
    let top = 50 - table_h;
    // The mountain's sides run on behind the nearest dune, so its foot never shows.
    let foot = 7 * (table_h + 12) / table_h;
    let (left, right) = (table_x as i32 - foot as i32, table_x + table_w + foot);
    let shape = |fill: &str, path: String| format!(r#"<path d="{path}" style="fill:{fill}"/>"#);
    // Both dunes go on past the left and right edges, for boxes wider than the picture.
    let far = (46 + dune / 4, 36 + dune);
    let near = (58, 48 + dune / 2);
    let body = [
        format!(
            r#"<circle cx="{sun_x}" cy="{sun_y}" r="{sun_r}" style="fill:{}"/>"#,
            colour(0.95, 0.06, turn + 60)
        ),
        shape(
            &colour(0.5, 0.13, turn),
            format!(
                "M{left} 62 L{table_x} {top} H{} L{right} 62Z",
                table_x + table_w
            ),
        ),
        shape(
            &colour(0.4, 0.11, turn - 8),
            format!(
                "M-100 {0} Q-50 {1} 0 {0} T92 48 T160 44 T280 48 V{H} H-100Z",
                far.0,
                2 * far.0 - far.1
            ),
        ),
        shape(
            &colour(0.28, 0.08, turn - 18),
            format!(
                "M-92 {0} Q-46 {1} 0 {0} T88 56 T160 {2} T280 56 V{H} H-92Z",
                near.0,
                2 * near.0 - near.1,
                52 + dune / 3
            ),
        ),
    ];
    format!(
        r#"<svg viewBox="0 0 {W} {H}" preserveAspectRatio="xMidYMax meet" aria-hidden="true" style="overflow:visible;background:linear-gradient({},{})">{}</svg>"#,
        colour(0.7, 0.13, turn + 12),
        colour(0.9, 0.08, turn + 50),
        body.concat()
    )
}

/// A landscape that fills its parent.
#[component]
pub fn Pattern(seed: String) -> Element {
    let html = markup(layout(&seed));
    rsx! {
        span { class: "pattern", dangerous_inner_html: "{html}" }
    }
}

#[cfg(test)]
mod tests {
    use super::{layout, markup, H, W};

    #[test]
    fn same_seed_draws_the_same_picture() {
        assert_eq!(markup(layout("mesa")), markup(layout("mesa")));
    }

    #[test]
    fn different_seeds_draw_different_pictures() {
        let names = ["mesa", "terrasync", "docs", "garden", "notes", "tools"];
        let mut seen: Vec<String> = names.iter().map(|name| markup(layout(name))).collect();
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), names.len());
    }

    #[test]
    fn everything_stays_inside_the_picture() {
        for seed in ["", "a", "Mesa", "a much longer project name"] {
            let spec = layout(seed);
            assert!(spec.sun_x + spec.sun_r < W && spec.sun_y >= spec.sun_r);
            assert!(spec.table_x + spec.table_w + 7 < W && spec.table_h < H);
        }
    }
}
