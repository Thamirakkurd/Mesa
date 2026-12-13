//! Map Compose animation calls (`AnimatedVisibility`, `slideInVertically`,
//! `slideInHorizontally`, `fadeIn`, `tween`, `spring`) to CSS keyframes.

use super::model::UiAnim;

/// Inspect a Compose call snippet for animation cues and return a [`UiAnim`].
pub fn detect_animation(snippet: &str) -> Option<UiAnim> {
    let duration_ms = extract_tween_ms(snippet).unwrap_or(280);
    if snippet.contains("slideInVertically") {
        let from_top = snippet.contains("-it") || snippet.contains("-fullHeight");
        return Some(UiAnim {
            kind: "slide-y".to_owned(),
            direction: if from_top { "from-top" } else { "from-bottom" }.to_owned(),
            duration_ms,
        });
    }
    if snippet.contains("slideInHorizontally") {
        let from_left = snippet.contains("-it") || snippet.contains("-fullWidth");
        return Some(UiAnim {
            kind: "slide-x".to_owned(),
            direction: if from_left { "from-left" } else { "from-right" }.to_owned(),
            duration_ms,
        });
    }
    if snippet.contains("fadeIn") || snippet.contains("AnimatedVisibility") {
        return Some(UiAnim {
            kind: "fade".to_owned(),
            direction: "in".to_owned(),
            duration_ms,
        });
    }
    None
}

fn extract_tween_ms(snippet: &str) -> Option<u32> {
    let idx = snippet.find("tween(")?;
    let rest = &snippet[idx + "tween(".len()..];
    let digits: String = rest
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse().ok()
}

/// Emit standard CSS `@keyframes` supporting all translated animations.
pub fn animation_keyframes_css() -> &'static str {
    r#"@keyframes mesa-from-top { from { transform: translateY(-28px); opacity: 0; } to { transform: translateY(0); opacity: 1; } }
@keyframes mesa-from-bottom { from { transform: translateY(28px); opacity: 0; } to { transform: translateY(0); opacity: 1; } }
@keyframes mesa-from-left { from { transform: translateX(-28px); opacity: 0; } to { transform: translateX(0); opacity: 1; } }
@keyframes mesa-from-right { from { transform: translateX(28px); opacity: 0; } to { transform: translateX(0); opacity: 1; } }
@keyframes mesa-fade { from { opacity: 0; } to { opacity: 1; } }
"#
}

/// CSS `animation:` value for one [`UiAnim`].
pub fn anim_css_value(anim: &UiAnim) -> String {
    let name = match anim.direction.as_str() {
        "from-top" => "mesa-from-top",
        "from-bottom" => "mesa-from-bottom",
        "from-left" => "mesa-from-left",
        "from-right" => "mesa-from-right",
        _ => "mesa-fade",
    };
    format!("{name} {}ms ease-out both", anim.duration_ms)
}
