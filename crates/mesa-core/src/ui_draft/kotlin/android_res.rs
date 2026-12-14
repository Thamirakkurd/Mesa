//! Pure-Rust `quick-xml` parser for Android `res/values/*.xml` resources and
//! `res/layout/*.xml` view hierarchies.

use std::collections::HashMap;

use quick_xml::events::Event;
use quick_xml::Reader;

use super::model::{UiNode, UiScreen, UiStyle};

/// Parsed Android XML resources (`colors.xml`, `strings.xml`).
#[derive(Debug, Default)]
pub struct AndroidResources {
    pub colors: HashMap<String, String>,
    pub strings: HashMap<String, String>,
}

/// Extract `<color>` and `<string>` entries from `values/*.xml` files.
pub fn parse_values_xml(files: &[(&str, &str)]) -> AndroidResources {
    let mut res = AndroidResources::default();
    for (path, text) in files {
        let norm = path.replace('\\', "/");
        if !norm.contains("res/values") || !norm.ends_with(".xml") {
            continue;
        }
        parse_one_values(text, &mut res);
    }
    res
}

fn parse_one_values(xml: &str, res: &mut AndroidResources) {
    let mut reader = Reader::from_str(xml);
    let mut current_tag: Option<String> = None;
    let mut current_name: Option<String> = None;
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let tag = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                if tag == "color" || tag == "string" {
                    current_tag = Some(tag);
                    current_name = e
                        .attributes()
                        .flatten()
                        .find(|a| a.key.as_ref() == b"name")
                        .and_then(|a| a.unescape_value().ok().map(|v| v.into_owned()));
                }
            }
            Ok(Event::Text(t)) => {
                if let (Some(tag), Some(name)) = (&current_tag, &current_name) {
                    if let Ok(val) = t.unescape() {
                        let val = val.trim().to_owned();
                        if tag == "color" {
                            res.colors.insert(name.to_ascii_lowercase(), val);
                        } else if tag == "string" {
                            res.strings.insert(name.clone(), val);
                        }
                    }
                }
            }
            Ok(Event::End(_)) => {
                current_tag = None;
                current_name = None;
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
}

/// Parse one `res/layout/*.xml` file into a [`UiScreen`].
pub fn parse_layout_xml(path: &str, xml: &str, res: &AndroidResources) -> Option<UiScreen> {
    let mut reader = Reader::from_str(xml);
    let mut stack: Vec<UiNode> = Vec::new();
    let mut root: Option<UiNode> = None;

    loop {
        let event = reader.read_event();
        let line = tag_line(xml, reader.buffer_position());
        match event {
            Ok(Event::Start(e)) => {
                stack.push(xml_element_to_node(path, line, &e, res));
            }
            Ok(Event::Empty(e)) => {
                let node = xml_element_to_node(path, line, &e, res);
                if let Some(parent) = stack.last_mut() {
                    parent.children.push(node);
                } else {
                    root = Some(node);
                }
            }
            Ok(Event::End(_)) => {
                if let Some(node) = stack.pop() {
                    if let Some(parent) = stack.last_mut() {
                        parent.children.push(node);
                    } else {
                        root = Some(node);
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }

    let file_name = path
        .rsplit('/')
        .next()
        .unwrap_or(path)
        .trim_end_matches(".xml");
    root.map(|r| UiScreen {
        name: file_name.to_owned(),
        route: None,
        root: r,
    })
}

/// Native Android views with no HTML equivalent, rendered as placeholders.
const OPAQUE_VIEWS: &[&str] = &[
    "MapView",
    "fragment",
    "FragmentContainerView",
    "SurfaceView",
    "TextureView",
    "GLSurfaceView",
    "WebView",
    "PreviewView",
    "VideoView",
    "RecyclerView",
    "ListView",
    "GridView",
    "ViewPager",
    "ViewPager2",
];

/// 1-based line of the tag ending at byte offset `end_pos` (the last `<`
/// before it is the tag's own opening bracket).
fn tag_line(xml: &str, end_pos: u64) -> usize {
    let end = usize::try_from(end_pos)
        .unwrap_or(usize::MAX)
        .min(xml.len());
    let bytes = &xml.as_bytes()[..end];
    let start = bytes.iter().rposition(|b| *b == b'<').unwrap_or(0);
    bytes[..start].iter().filter(|b| **b == b'\n').count() + 1
}

fn xml_element_to_node(
    path: &str,
    line: usize,
    e: &quick_xml::events::BytesStart<'_>,
    res: &AndroidResources,
) -> UiNode {
    let raw_tag = String::from_utf8_lossy(e.name().as_ref()).into_owned();
    let short_tag = raw_tag.rsplit('.').next().unwrap_or(&raw_tag).to_owned();
    let mut text = None;
    let mut style = UiStyle {
        opaque_view: OPAQUE_VIEWS.contains(&short_tag.as_str()),
        ..UiStyle::default()
    };
    for attr in e.attributes().flatten() {
        let key = String::from_utf8_lossy(attr.key.as_ref()).into_owned();
        let name = key.rsplit(':').next().unwrap_or(&key);
        let val = attr
            .unescape_value()
            .map(|v| v.into_owned())
            .unwrap_or_default();
        match name {
            "text" => text = Some(resolve_string_ref(&val, &res.strings)),
            "hint" | "contentDescription" if style.hint.is_none() => {
                style.hint = Some(resolve_string_ref(&val, &res.strings));
            }
            _ => apply_xml_attr(name, &val, res, &mut style),
        }
    }
    UiNode {
        kind: short_tag,
        text,
        source_loc: format!("{path}:{line}"),
        style,
        children: Vec::new(),
        known: true,
    }
}

/// Map one Android layout attribute onto [`UiStyle`] / inline CSS.
fn apply_xml_attr(name: &str, val: &str, res: &AndroidResources, style: &mut UiStyle) {
    let css = &mut style.extra_css;
    match name {
        "background" => style.background = resolve_color(val, &res.colors),
        "layout_width" if matches!(val, "match_parent" | "fill_parent") => {
            style.fill_max_width = true;
        }
        "layout_width" => push_dim(css, "width", val),
        "layout_height" => push_dim(css, "height", val),
        "orientation" if val == "horizontal" => {
            css.push_str("flex-direction:row;flex-wrap:wrap;align-items:center;");
        }
        n if n.starts_with("padding") => {
            push_box(css, "padding", n.trim_start_matches("padding"), val);
        }
        n if n.starts_with("layout_margin") => {
            push_box(css, "margin", n.trim_start_matches("layout_margin"), val);
        }
        "textSize" => push_dim(css, "font-size", val),
        "textColor" => {
            if let Some(c) = resolve_color(val, &res.colors) {
                css.push_str(&format!("color:{c};"));
            }
        }
        "textStyle" if val.contains("bold") => css.push_str("font-weight:600;"),
        "gravity" if val.contains("center") => {
            css.push_str("align-items:center;justify-content:center;text-align:center;");
        }
        "layout_gravity" if val.contains("center") => css.push_str("align-self:center;"),
        "layout_weight" => {
            if let Ok(w) = val.parse::<f32>() {
                if w > 0.0 {
                    css.push_str(&format!("flex:{w} 1 0;"));
                }
            }
        }
        "visibility" if val == "gone" => css.push_str("display:none;"),
        "visibility" if val == "invisible" => css.push_str("visibility:hidden;"),
        _ => {}
    }
}

/// Parse `16dp` / `14sp` / `2.5px` into CSS pixels (dp ≈ px in the preview).
fn parse_dim(val: &str) -> Option<f32> {
    let num = val
        .trim_end_matches("dip")
        .trim_end_matches("dp")
        .trim_end_matches("sp")
        .trim_end_matches("px");
    num.parse::<f32>().ok().filter(|n| n.is_finite())
}

fn push_dim(css: &mut String, prop: &str, val: &str) {
    if let Some(px) = parse_dim(val) {
        css.push_str(&format!("{prop}:{px}px;"));
    }
}

fn push_box(css: &mut String, prop: &str, side: &str, val: &str) {
    let Some(px) = parse_dim(val) else {
        return;
    };
    let sides: &[&str] = match side {
        "" => &[""],
        "Top" => &["-top"],
        "Bottom" => &["-bottom"],
        "Start" | "Left" => &["-left"],
        "End" | "Right" => &["-right"],
        "Horizontal" => &["-left", "-right"],
        "Vertical" => &["-top", "-bottom"],
        _ => &[],
    };
    for s in sides {
        css.push_str(&format!("{prop}{s}:{px}px;"));
    }
}

/// Resolve `#RGB` / `#RRGGBB` / Android `#AARRGGBB` / `@color/name` to CSS.
fn resolve_color(val: &str, colors: &HashMap<String, String>) -> Option<String> {
    let raw = match val.strip_prefix("@color/") {
        Some(name) => colors.get(&name.to_ascii_lowercase())?.as_str(),
        None => val,
    };
    let hex = raw.strip_prefix('#')?;
    if !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    match hex.len() {
        3 | 6 => Some(format!("#{hex}")),
        // Android stores alpha first; CSS expects it last.
        8 => Some(format!("#{}{}", &hex[2..], &hex[..2])),
        _ => None,
    }
}

fn resolve_string_ref(raw: &str, strings: &HashMap<String, String>) -> String {
    if let Some(key) = raw.strip_prefix("@string/") {
        if let Some(val) = strings.get(key) {
            return val.clone();
        }
    }
    raw.to_owned()
}

#[cfg(test)]
mod tests {
    use super::{parse_layout_xml, resolve_color, AndroidResources};

    #[test]
    fn layout_attrs_map_to_css_and_real_lines() {
        let xml = "<LinearLayout\n    android:orientation=\"horizontal\"\n    android:padding=\"8dp\">\n  <Button android:text=\"Go\" android:textSize=\"18sp\"/>\n  <com.google.android.gms.maps.MapView android:layout_height=\"200dp\"/>\n</LinearLayout>";
        let screen = parse_layout_xml("res/layout/main.xml", xml, &AndroidResources::default())
            .expect("screen");
        assert!(screen.root.style.extra_css.contains("flex-direction:row"));
        assert!(screen.root.style.extra_css.contains("padding:8px"));
        assert_eq!(screen.root.source_loc, "res/layout/main.xml:1");
        let button = &screen.root.children[0];
        assert_eq!(button.source_loc, "res/layout/main.xml:4");
        assert!(button.style.extra_css.contains("font-size:18px"));
        let map = &screen.root.children[1];
        assert_eq!(map.kind, "MapView");
        assert!(map.style.opaque_view);
        assert!(map.style.extra_css.contains("height:200px"));
    }

    #[test]
    fn android_argb_colors_become_css_rgba() {
        let mut res = AndroidResources::default();
        res.colors
            .insert("brand".to_owned(), "#FF112233".to_owned());
        assert_eq!(
            resolve_color("@color/brand", &res.colors).as_deref(),
            Some("#112233FF")
        );
        assert_eq!(resolve_color("#abc", &res.colors).as_deref(), Some("#abc"));
        assert_eq!(resolve_color("?attr/colorPrimary", &res.colors), None);
    }
}
