//! Pure-Rust `uiautomator dump` scanner for the hybrid UI tree.
//!
//! The daemon never parses XML on the Android side. `rish` writes the dump to
//! `/data/local/tmp/mesa_ui.xml` and `cat`s it back; this module turns that
//! document into a compact, numbered list of `[e1]`, `[e2]`, ... interactive
//! elements that a multimodal model can reason about and `tap(ref_id)` into.

use super::rows;

/// One node from a `uiautomator` window hierarchy.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UiElement {
    /// Stable per-snapshot reference (`e1`, `e2`, ...).
    pub ref_id: String,
    pub text: String,
    pub content_desc: String,
    pub resource_id: String,
    pub class_name: String,
    pub clickable: bool,
    pub long_clickable: bool,
    pub scrollable: bool,
    pub focusable: bool,
    pub enabled: bool,
    /// Whether it can be on or off, such as a switch.
    pub checkable: bool,
    pub checked: bool,
    /// Whether it is the current one, such as the open tab.
    pub selected: bool,
    pub focused: bool,
    /// Android `password="true"`: the field masks its contents.
    pub password: bool,
    /// `text` only says what belongs into this empty box.
    pub shows_hint: bool,
    /// Screen bounds as `(left, top, right, bottom)` in display pixels.
    pub bounds: (i32, i32, i32, i32),
}

impl UiElement {
    /// Whether a tap/scroll/typing action can target this node.
    ///
    /// Clickable nodes are the obvious targets; a focusable, labelled node is
    /// also useful because `uiautomator` marks some edit fields that way.
    pub fn is_interactive(&self) -> bool {
        self.clickable
            || self.long_clickable
            || self.scrollable
            || (self.focusable && !self.label().is_empty())
    }

    /// Visible label: `text` first, then `content-desc`.
    pub fn label(&self) -> &str {
        let text = self.text.trim();
        if !text.is_empty() {
            return text;
        }
        self.content_desc.trim()
    }

    /// True only for a non-empty, non-inverted rectangle.
    pub fn has_valid_bounds(&self) -> bool {
        let (left, top, right, bottom) = self.bounds;
        right > left && bottom > top
    }

    /// Center of the bounds, or `None` for an empty/inverted rectangle.
    pub fn center(&self) -> Option<(i32, i32)> {
        if !self.has_valid_bounds() {
            return None;
        }
        let (left, top, right, bottom) = self.bounds;
        Some((left + (right - left) / 2, top + (bottom - top) / 2))
    }
}

/// Host command that dumps the hierarchy and echoes it back over `rish`.
///
/// The stale dump is removed first and the device-side `timeout 6`
/// bounds an `uiautomator` that never reaches idle on animated apps;
/// the `&&` before `cat` means a failed/timed-out dump can never
/// return a previous snapshot's XML.
pub const UI_DUMP_COMMAND: &str = concat!(
    "rm -f /data/local/tmp/mesa_ui.xml; timeout 6 uiautomator dump ",
    "/data/local/tmp/mesa_ui.xml >/dev/null 2>&1 && cat /data/local/tmp/mesa_ui.xml",
);

/// Longest label kept in the compact rendered snapshot.
const MAX_LABEL_CHARS: usize = 120;
/// Longest label for a plain-text (non-interactive) ref: enough to identify
/// it, never a whole chat message.
const MAX_TEXT_LABEL_CHARS: usize = 48;
/// Most plain-text refs kept per snapshot, so a text-heavy screen (long
/// chats, articles) cannot blow up the token cost; controls are never capped.
pub const MAX_TEXT_LABELS: usize = 80;

/// Scan a `uiautomator dump` document into numbered elements.
///
/// Interactive nodes are always kept. A labelled, non-interactive node is
/// kept too when it lies on screen: WebView / Compose UIs (Mesa's own Dioxus
/// shell included) expose their buttons and text as plain labelled `View`s
/// because the click handlers live in JavaScript or a parent, so dropping
/// them left a snapshot of one `WebView` line. A label that only repeats
/// the element it sits inside (a button's own text child) is skipped.
pub fn parse_ui_xml(xml: &str) -> Vec<UiElement> {
    let (parsed, parents) = parse_nodes_with_parents(xml);
    let screen = largest_screen_bounds(&parsed);
    filter_and_number_with_screen(parsed, Some(parents), screen)
}

/// Filter and number pre-parsed elements (used by `mesa-driver` JSON trees).
pub(crate) fn filter_and_number_elements_with_parents(
    parsed: Vec<UiElement>,
    parents: Option<Vec<Option<usize>>>,
    width: i32,
    height: i32,
) -> Vec<UiElement> {
    let screen = if width > 0 && height > 0 {
        Some((0, 0, width, height))
    } else {
        largest_screen_bounds(&parsed)
    };
    filter_and_number_with_screen(parsed, parents, screen)
}

fn filter_and_number_with_screen(
    parsed: Vec<UiElement>,
    parents: Option<Vec<Option<usize>>>,
    screen: Option<(i32, i32, i32, i32)>,
) -> Vec<UiElement> {
    let height = screen.map_or(0, |(_, top, _, bottom)| bottom - top);
    let parsed = rows::join_with_parents(parsed, height, parents);
    let mut elements: Vec<UiElement> = Vec::new();
    let mut text_labels = 0usize;
    for mut element in parsed {
        // Empty / zero-area bounds and nodes fully outside the screen carry
        // no tappable coordinates; long chats expose hundreds of them and
        // they would push the composer and bottom tabs out of the snapshot.
        if !element.has_valid_bounds() || is_off_screen(element.bounds, screen) {
            continue;
        }
        if !element.is_interactive() {
            if text_labels >= MAX_TEXT_LABELS
                || !is_visible_label(&element, screen, elements.last())
            {
                continue;
            }
            text_labels += 1;
        }
        element.ref_id = format!("e{}", elements.len() + 1);
        elements.push(element);
    }
    elements
}

/// Every `<node>` of a dump with its real XML parent index, unfiltered and unnumbered.
fn parse_nodes_with_parents(xml: &str) -> (Vec<UiElement>, Vec<Option<usize>>) {
    let mut parsed: Vec<UiElement> = Vec::new();
    let mut parents: Vec<Option<usize>> = Vec::new();
    let mut stack: Vec<usize> = Vec::new();
    let mut index = 0usize;
    while let Some(offset) = xml[index..].find('<') {
        let open = index + offset;
        let rest = &xml[open..];
        if let Some(after) = rest.strip_prefix("</node") {
            let Some(end) = tag_end(xml, open) else {
                break;
            };
            if after.starts_with(['>', ' ', '\t', '\n', '\r']) {
                stack.pop();
            }
            index = end + 1;
        } else if let Some(after) = rest.strip_prefix("<node") {
            let Some(end) = tag_end(xml, open) else {
                break;
            };
            if after.starts_with([' ', '\t', '\n', '\r', '>', '/']) {
                let body = &xml[open + "<node".len()..end];
                let self_closing = body.trim_end().ends_with('/');
                let parent = stack.last().copied();
                let my_index = parsed.len();
                parsed.push(parse_node(body));
                parents.push(parent);
                if !self_closing {
                    stack.push(my_index);
                }
            }
            index = end + 1;
        } else {
            index = tag_end(xml, open).map_or(xml.len(), |end| end + 1);
        }
    }
    (parsed, parents)
}

/// Every `<node>` of a dump, unfiltered and unnumbered.
fn parse_nodes(xml: &str) -> Vec<UiElement> {
    parse_nodes_with_parents(xml).0
}

/// Screen size `(width, height)` in device pixels from a dump's root
/// node, when one is anchored at `(0, 0)`.
pub fn screen_size(xml: &str) -> Option<(i32, i32)> {
    largest_screen_bounds(&parse_nodes(xml)).map(|(_, _, right, bottom)| (right, bottom))
}

/// Select the largest-area valid bounds rectangle anchored at the display
/// origin `(0, 0)` across all parsed nodes. Partial fragments without a
/// top-left root return `None` so sibling widgets do not clip each other.
fn largest_screen_bounds(nodes: &[UiElement]) -> Option<(i32, i32, i32, i32)> {
    let mut best: Option<((i32, i32, i32, i32), i64)> = None;
    for node in nodes {
        if !node.has_valid_bounds() {
            continue;
        }
        let (left, top, right, bottom) = node.bounds;
        if left != 0 || top != 0 {
            continue;
        }
        let area = (i64::from(right) - i64::from(left)) * (i64::from(bottom) - i64::from(top));
        if best.is_none_or(|(_, best_area)| area > best_area) {
            best = Some((node.bounds, area));
        }
    }
    best.map(|(bounds, _)| bounds)
}

/// Whether `bounds` does not intersect the screen rectangle at all.
fn is_off_screen(bounds: (i32, i32, i32, i32), screen: Option<(i32, i32, i32, i32)>) -> bool {
    let Some((s_left, s_top, s_right, s_bottom)) = screen else {
        return false;
    };
    let (left, top, right, bottom) = bounds;
    right <= s_left || left >= s_right || bottom <= s_top || top >= s_bottom
}

/// Whether an element is the frame of a web page: Android's own, or Chrome's.
pub fn is_web_page(element: &UiElement) -> bool {
    element.class_name.contains("WebView") || element.label() == "Web View"
}

/// Whether a parsed snapshot is just a bare WebView shell whose Chromium
/// AXTree has not yet woken up (at most 2 nodes, at least one `WebView`,
/// and no labelled elements).
pub fn is_bare_webview_snapshot(elements: &[UiElement]) -> bool {
    elements.len() <= 2
        && elements
            .iter()
            .any(|element| element.class_name.contains("WebView"))
        && elements.iter().all(|element| element.label().is_empty())
}

/// Whether a non-interactive node is worth a ref: it has a label, sits on
/// screen and does not just repeat the previously kept element's label
/// inside that element's bounds.
fn is_visible_label(
    element: &UiElement,
    screen: Option<(i32, i32, i32, i32)>,
    previous: Option<&UiElement>,
) -> bool {
    if element.label().is_empty() {
        return false;
    }
    let Some((x, y)) = element.center() else {
        return false;
    };
    if let Some((left, top, right, bottom)) = screen {
        if x < left || x >= right || y < top || y >= bottom {
            return false;
        }
    }
    match previous {
        Some(parent) => !(parent.label() == element.label() && contains(parent.bounds, (x, y))),
        None => true,
    }
}

/// Whether `bounds` contains the point.
fn contains(bounds: (i32, i32, i32, i32), point: (i32, i32)) -> bool {
    let (left, top, right, bottom) = bounds;
    point.0 >= left && point.0 < right && point.1 >= top && point.1 < bottom
}

/// Render a snapshot as one compact line per element.
///
/// Interactive elements always render; a non-interactive leaf renders only
/// when it carries visible text (its label), so decoration-only nodes never
/// spend tokens in the snapshot.
pub fn render_snapshot(elements: &[UiElement]) -> String {
    elements
        .iter()
        .filter(|element| element.is_interactive() || !element.label().is_empty())
        .map(render_element)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Find the first element matching `needle` by ref, resource-id or label.
///
/// Exact ref/resource-id/label matches win; otherwise the first
/// case-insensitive label substring or resource-id substring matches, so
/// `wait_for_ui("btn_export")` and `wait_for_ui("Export")` both land.
pub fn find_element<'a>(elements: &'a [UiElement], needle: &str) -> Option<&'a UiElement> {
    let needle = needle.trim();
    if needle.is_empty() {
        return None;
    }
    let exact = elements
        .iter()
        .find(|element| element.ref_id == needle || element.resource_id == needle);
    exact
        .or_else(|| elements.iter().find(|element| element.label() == needle))
        .or_else(|| {
            let lowered = needle.to_lowercase();
            elements.iter().find(|element| {
                element.label().to_lowercase().contains(&lowered)
                    || element.resource_id.contains(needle)
            })
        })
}

/// Find the `>` that closes a tag, ignoring quoted attribute values.
fn tag_end(xml: &str, open: usize) -> Option<usize> {
    let mut quoted = false;
    for (offset, ch) in xml[open..].char_indices() {
        match ch {
            '"' => quoted = !quoted,
            '>' if !quoted => return Some(open + offset),
            _ => {}
        }
    }
    None
}

/// Build one element from the attribute text between `<node` and `>`.
fn parse_node(body: &str) -> UiElement {
    let mut element = UiElement::default();
    for (key, value) in parse_attributes(body) {
        match key.as_str() {
            "text" => element.text = value,
            "content-desc" => element.content_desc = value,
            "resource-id" => element.resource_id = value,
            "class" => element.class_name = value,
            "clickable" => element.clickable = value == "true",
            "long-clickable" => element.long_clickable = value == "true",
            "scrollable" => element.scrollable = value == "true",
            "focusable" => element.focusable = value == "true",
            "enabled" => element.enabled = value == "true",
            "checkable" => element.checkable = value == "true",
            "checked" => element.checked = value == "true",
            "selected" => element.selected = value == "true",
            "focused" => element.focused = value == "true",
            "password" => element.password = value == "true",
            "bounds" => element.bounds = parse_bounds(&value).unwrap_or_default(),
            _ => {}
        }
    }
    element
}

/// Parse `key="value"` pairs; values are entity-decoded.
fn parse_attributes(body: &str) -> Vec<(String, String)> {
    let bytes = body.as_bytes();
    let mut attributes: Vec<(String, String)> = Vec::new();
    let mut index = 0usize;
    while index < bytes.len() {
        while index < bytes.len() && (bytes[index].is_ascii_whitespace() || bytes[index] == b'/') {
            index += 1;
        }
        let start = index;
        while index < bytes.len() && bytes[index] != b'=' && !bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        if start == index {
            index += 1;
            continue;
        }
        let key = &body[start..index];
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        if index >= bytes.len() || bytes[index] != b'=' {
            attributes.push((key.to_owned(), String::new()));
            continue;
        }
        index += 1;
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        if index >= bytes.len() || bytes[index] != b'"' {
            break;
        }
        index += 1;
        let value_start = index;
        while index < bytes.len() && bytes[index] != b'"' {
            index += 1;
        }
        attributes.push((key.to_owned(), decode_entities(&body[value_start..index])));
        if index < bytes.len() {
            index += 1;
        }
    }
    attributes
}

/// Decode XML entities, including decimal and hexadecimal character refs.
pub fn decode_entities(value: &str) -> String {
    if !value.contains('&') {
        return value.to_owned();
    }
    let mut decoded = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(position) = rest.find('&') {
        decoded.push_str(&rest[..position]);
        let tail = &rest[position..];
        if let Some(semicolon) = tail.find(';') {
            if semicolon <= 12 {
                if let Some(ch) = decode_entity(&tail[1..semicolon]) {
                    decoded.push(ch);
                    rest = &tail[semicolon + 1..];
                    continue;
                }
            }
        }
        decoded.push('&');
        rest = &tail[1..];
    }
    decoded.push_str(rest);
    decoded
}

/// Decode one named or numeric entity body (without `&` and `;`).
fn decode_entity(entity: &str) -> Option<char> {
    match entity {
        "amp" => Some('&'),
        "quot" => Some('"'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "apos" => Some('\''),
        _ => {
            let digits = entity.strip_prefix('#')?;
            let hex = digits
                .strip_prefix('x')
                .or_else(|| digits.strip_prefix('X'));
            let code = match hex {
                Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                None => digits.parse::<u32>().ok()?,
            };
            char::from_u32(code)
        }
    }
}

/// Parse a `[left,top][right,bottom]` bounds attribute.
pub fn parse_bounds(value: &str) -> Option<(i32, i32, i32, i32)> {
    let value = value.trim();
    let open = value.find('[')?;
    let close = value.rfind(']')?;
    if close <= open {
        return None;
    }
    let mut parts = value[open + 1..close].split("][");
    let (x1, y1) = parse_pair(parts.next()?)?;
    let (x2, y2) = parse_pair(parts.next()?)?;
    Some((x1, y1, x2, y2))
}

/// Parse one `x,y` coordinate pair.
fn parse_pair(text: &str) -> Option<(i32, i32)> {
    let (x, y) = text.split_once(',')?;
    Some((x.trim().parse().ok()?, y.trim().parse().ok()?))
}

/// Drop the package prefix from an Android class name.
fn short_class(class_name: &str) -> String {
    match class_name.rsplit_once('.') {
        Some((_, tail)) if !tail.is_empty() => tail.to_owned(),
        _ => class_name.to_owned(),
    }
}

/// Collapse whitespace and bound a single-line label.
fn clean_inline(text: &str, max_chars: usize) -> String {
    let mut cleaned = String::new();
    for (index, ch) in text.chars().enumerate() {
        if index >= max_chars {
            break;
        }
        cleaned.push(if ch.is_control() { ' ' } else { ch });
    }
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.replace('"', "'")
}

/// Render one element as a compact, deterministic line, e.g.
/// `[e1] Button "Export" (540,1820)` — ref, short class, quoted label and
/// the bounds center; state flags trail only when they differ from plain.
pub fn render_element(element: &UiElement) -> String {
    let mut parts: Vec<String> = vec![format!("[{}]", element.ref_id)];
    let class = short_class(&element.class_name);
    if !class.is_empty() {
        parts.push(class);
    }
    let max_chars = if element.is_interactive() {
        MAX_LABEL_CHARS
    } else {
        MAX_TEXT_LABEL_CHARS
    };
    let label = clean_inline(element.label(), max_chars);
    if !label.is_empty() {
        parts.push(format!("\"{label}\""));
    }
    if let Some((x, y)) = element.center() {
        parts.push(format!("({x},{y})"));
    }
    if !element.enabled {
        parts.push("disabled".to_owned());
    }
    if element.checked {
        parts.push("checked".to_owned());
    }
    if element.focused {
        parts.push("focused".to_owned());
    }
    if !element.is_interactive() {
        // A plain label: tapping its center still reaches whatever handles
        // clicks there (WebView/Compose), but it is not itself clickable.
        parts.push("text".to_owned());
    }
    parts.join(" ")
}

#[cfg(test)]
mod tests {
    use super::{
        decode_entities, find_element, is_bare_webview_snapshot, parse_bounds, parse_ui_xml,
        render_element, render_snapshot, screen_size, UiElement, MAX_TEXT_LABELS, UI_DUMP_COMMAND,
    };

    const DUMP: &str = r#"<?xml version='1.0' encoding='UTF-8' standalone='yes' ?>
<hierarchy rotation="0">
  <node index="0" text="" resource-id="" class="android.widget.FrameLayout" package="com.thamir.mesa" content-desc="" checkable="false" checked="false" clickable="false" enabled="true" focusable="false" focused="false" scrollable="false" long-clickable="false" password="false" selected="false" bounds="[0,0][1080,2400]">
    <node index="1" text="Sign in &amp; sync" resource-id="com.thamir.mesa:id/btn_sign_in" class="android.widget.Button" package="com.thamir.mesa" content-desc="Sign in button" checkable="false" checked="false" clickable="true" enabled="true" focusable="true" focused="false" scrollable="false" long-clickable="false" password="false" selected="false" bounds="[42,300][1038,420]" />
    <node index="2" text="" resource-id="com.thamir.mesa:id/search" class="android.widget.EditText" package="com.thamir.mesa" content-desc="Search &quot;mesa&quot;" checkable="false" checked="true" clickable="true" enabled="true" focusable="true" focused="true" scrollable="false" long-clickable="true" password="false" selected="false" bounds="[42,500][1038,600]" />
    <node index="3" text="Zero" resource-id="zero" class="android.widget.Button" clickable="true" enabled="true" bounds="[100,100][100,200]" />
    <node index="4" text="Label only" resource-id="label" class="android.widget.TextView" clickable="false" enabled="true" focusable="false" bounds="[0,700][300,760]" />
  </node>
</hierarchy>"#;

    #[test]
    fn parses_numbered_interactive_elements_and_entities() {
        let elements = parse_ui_xml(DUMP);
        // The zero-width "Zero" button has no coordinates and is dropped.
        assert_eq!(elements.len(), 3);
        assert_eq!(elements[0].ref_id, "e1");
        assert_eq!(elements[0].text, "Sign in & sync");
        assert_eq!(elements[0].content_desc, "Sign in button");
        assert_eq!(elements[0].resource_id, "com.thamir.mesa:id/btn_sign_in");
        assert_eq!(elements[0].class_name, "android.widget.Button");
        assert!(elements[0].clickable);
        assert!(elements[0].enabled);
        assert_eq!(elements[0].bounds, (42, 300, 1038, 420));

        assert_eq!(elements[1].ref_id, "e2");
        assert_eq!(elements[1].content_desc, "Search \"mesa\"");
        assert!(elements[1].checked);
        assert!(elements[1].focused);
        assert!(elements[1].long_clickable);
        // password="true" is parsed, and defaults to false elsewhere.
        assert!(!elements[1].password);

        // A labelled on-screen TextView is kept as a plain-text ref.
        assert_eq!(elements[2].ref_id, "e3");
        assert_eq!(elements[2].text, "Label only");
        assert!(!elements[2].is_interactive());
    }

    #[test]
    fn parses_the_android_password_attribute() {
        let xml = concat!(
            "<hierarchy>",
            "<node text=\"PIN\" class=\"android.widget.EditText\" password=\"true\" ",
            "clickable=\"true\" enabled=\"true\" bounds=\"[0,100][400,200]\" />",
            "<node text=\"Name\" class=\"android.widget.EditText\" ",
            "clickable=\"true\" enabled=\"true\" bounds=\"[0,300][400,400]\" />",
            "</hierarchy>",
        );
        let elements = parse_ui_xml(xml);
        assert_eq!(elements.len(), 2);
        assert!(elements[0].password);
        assert!(!elements[1].password, "missing attribute defaults to false");
    }

    #[test]
    fn center_rejects_empty_and_inverted_bounds() {
        let elements = parse_ui_xml(DUMP);
        assert_eq!(elements[0].center(), Some((540, 360)));
        assert_eq!(elements[1].center(), Some((540, 550)));

        let inverted = UiElement {
            bounds: (900, 900, 100, 100),
            ..UiElement::default()
        };
        assert_eq!(inverted.center(), None);
        let zero = UiElement {
            bounds: (10, 10, 10, 40),
            ..UiElement::default()
        };
        assert_eq!(zero.center(), None);
        assert!(!zero.has_valid_bounds());
    }

    #[test]
    fn bounds_and_entities_decode_every_form() {
        assert_eq!(parse_bounds("[10,20][110,60]"), Some((10, 20, 110, 60)));
        assert_eq!(parse_bounds("bad"), None);
        assert_eq!(parse_bounds("[1,2]"), None);
        assert_eq!(decode_entities("a &amp; b"), "a & b");
        assert_eq!(decode_entities("&quot;quoted&quot;"), "\"quoted\"");
        assert_eq!(decode_entities("&lt;tag&gt; &apos;x&apos;"), "<tag> 'x'");
        assert_eq!(decode_entities("&#20320;&#x597D;"), "你好");
        assert_eq!(decode_entities("100 & 200"), "100 & 200");
        assert_eq!(decode_entities("&unknown;"), "&unknown;");
    }

    #[test]
    fn rendered_snapshot_is_compact_and_numbered() {
        let elements = parse_ui_xml(DUMP);
        let rendered = render_snapshot(&elements);
        let lines: Vec<&str> = rendered.lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(lines[0].starts_with("[e1] Button \"Sign in & sync\""));
        assert!(lines[0].contains("(540,360)"), "{}", lines[0]);
        assert!(!lines[0].contains("bounds="), "{}", lines[0]);
        assert!(lines[1].contains("checked"));
        assert!(lines[1].contains("focused"));
        assert_eq!(lines[2], "[e3] TextView \"Label only\" (150,730) text");
        assert!(!rendered.contains("FrameLayout"));
        assert_eq!(
            UI_DUMP_COMMAND,
            "rm -f /data/local/tmp/mesa_ui.xml; timeout 6 uiautomator dump \
             /data/local/tmp/mesa_ui.xml >/dev/null 2>&1 && cat /data/local/tmp/mesa_ui.xml"
        );
    }

    #[test]
    fn rendered_line_is_compact_ref_class_label_center() {
        let element = UiElement {
            ref_id: "e1".to_owned(),
            text: "Export".to_owned(),
            class_name: "android.widget.Button".to_owned(),
            clickable: true,
            enabled: true,
            bounds: (500, 1800, 580, 1840),
            ..UiElement::default()
        };
        assert_eq!(
            render_element(&element),
            "[e1] Button \"Export\" (540,1820)"
        );
    }

    #[test]
    fn snapshot_drops_non_interactive_leaves_without_text() {
        let button = UiElement {
            ref_id: "e1".to_owned(),
            text: "Export".to_owned(),
            class_name: "android.widget.Button".to_owned(),
            clickable: true,
            enabled: true,
            bounds: (500, 1800, 580, 1840),
            ..UiElement::default()
        };
        let frame = UiElement {
            ref_id: "e2".to_owned(),
            class_name: "android.widget.FrameLayout".to_owned(),
            enabled: true,
            bounds: (0, 0, 1080, 2400),
            ..UiElement::default()
        };
        let label = UiElement {
            ref_id: "e3".to_owned(),
            text: "Title".to_owned(),
            class_name: "android.widget.TextView".to_owned(),
            enabled: true,
            bounds: (0, 0, 300, 60),
            ..UiElement::default()
        };
        let rendered = render_snapshot(&[button, frame, label]);
        let lines: Vec<&str> = rendered.lines().collect();
        assert_eq!(lines.len(), 2, "{rendered}");
        assert!(lines[0].starts_with("[e1] Button \"Export\""));
        assert!(lines[1].contains("\"Title\""), "{rendered}");
        assert!(!rendered.contains("FrameLayout"));
    }

    #[test]
    fn webview_labels_are_kept_on_screen_and_not_duplicated() {
        let xml = r#"<hierarchy rotation="0">
  <node text="" class="android.widget.FrameLayout" clickable="false" enabled="true" bounds="[0,0][1280,2800]">
    <node text="" class="android.webkit.WebView" clickable="true" focusable="true" enabled="true" bounds="[0,0][1280,2800]">
      <node text="Chat" class="android.view.View" clickable="false" enabled="true" bounds="[0,2600][320,2800]" />
      <node text="Send" class="android.widget.Button" clickable="true" enabled="true" bounds="[1100,2400][1260,2500]">
        <node text="Send" class="android.widget.TextView" clickable="false" enabled="true" bounds="[1120,2420][1240,2480]" />
      </node>
      <node text="Scrolled away" class="android.view.View" clickable="false" enabled="true" bounds="[0,-400][1280,-200]" />
      <node text="" class="android.view.View" clickable="false" enabled="true" bounds="[0,100][1280,200]" />
    </node>
  </node>
</hierarchy>"#;
        let elements = parse_ui_xml(xml);
        let labels: Vec<&str> = elements.iter().map(UiElement::label).collect();
        assert_eq!(labels, vec!["", "Chat", "Send"]);
        assert_eq!(elements[1].ref_id, "e2");
        assert_eq!(elements[1].center(), Some((160, 2700)));
        assert_eq!(
            find_element(&elements, "chat").map(|el| el.ref_id.as_str()),
            Some("e2")
        );
    }

    #[test]
    fn text_refs_are_capped_and_clipped_but_controls_are_not() {
        let mut xml = String::from(
            "<hierarchy><node class=\"android.widget.FrameLayout\" bounds=\"[0,0][1000,4000]\">",
        );
        for row in 0..100 {
            let top = row * 30;
            xml.push_str(&format!(
                "<node text=\"{} line {row}\" class=\"android.view.View\" \
                 bounds=\"[0,{top}][900,{}]\"/>",
                "word ".repeat(30),
                top + 20
            ));
        }
        xml.push_str(
            "<node text=\"Send\" class=\"android.widget.Button\" clickable=\"true\" \
             enabled=\"true\" bounds=\"[900,3900][1000,4000]\"/></node></hierarchy>",
        );
        let elements = parse_ui_xml(&xml);
        let texts = elements.iter().filter(|el| !el.is_interactive()).count();
        assert_eq!(texts, MAX_TEXT_LABELS);
        assert_eq!(elements.last().map(UiElement::label), Some("Send"));
        let line = render_element(&elements[0]);
        assert!(line.len() < 100, "{line}");
    }

    #[test]
    fn off_screen_and_zero_area_nodes_are_dropped_so_bottom_controls_survive() {
        let mut xml = String::from(
            "<hierarchy><node class=\"android.widget.FrameLayout\" bounds=\"[0,0][1080,2400]\">",
        );
        for row in 0..250 {
            // Recycled chat rows: focusable, labelled, zero bounds or far below the screen.
            let bounds = if row % 2 == 0 {
                "[0,0][0,0]".to_owned()
            } else {
                format!("[0,{}][1080,{}]", 5000 + row * 10, 5008 + row * 10)
            };
            xml.push_str(&format!(
                "<node text=\"row {row}\" class=\"android.view.View\" focusable=\"true\" \
                 enabled=\"true\" bounds=\"{bounds}\"/>"
            ));
        }
        xml.push_str(
            "<node text=\"Message\" class=\"android.widget.EditText\" clickable=\"true\" \
             enabled=\"true\" bounds=\"[40,2100][900,2200]\"/>\
             <node text=\"Chat\" class=\"android.view.View\" clickable=\"true\" \
             enabled=\"true\" bounds=\"[0,2250][270,2400]\"/></node></hierarchy>",
        );
        let elements = parse_ui_xml(&xml);
        let labels: Vec<&str> = elements.iter().map(UiElement::label).collect();
        assert_eq!(labels, vec!["Message", "Chat"]);
        assert_eq!(elements[0].ref_id, "e1");
    }

    #[test]
    fn small_first_node_does_not_clip_later_fullscreen_nodes() {
        let xml = r#"<hierarchy rotation="0">
  <node text="" class="android.view.View" clickable="false" enabled="true" bounds="[0,0][1080,80]" />
  <node text="" class="android.widget.FrameLayout" clickable="false" enabled="true" bounds="[0,0][1080,2400]">
    <node text="Bottom Action" class="android.widget.TextView" clickable="false" enabled="true" bounds="[40,2200][500,2300]" />
  </node>
</hierarchy>"#;
        let elements = parse_ui_xml(xml);
        assert_eq!(elements.len(), 1);
        assert_eq!(elements[0].label(), "Bottom Action");
        assert_eq!(elements[0].center(), Some((270, 2250)));
    }

    #[test]
    fn bare_webview_snapshot_detects_lazy_axtree() {
        let bare_xml = r#"<hierarchy rotation="0">
  <node text="" class="android.webkit.WebView" clickable="true" focusable="true" enabled="true" bounds="[0,0][1080,2400]" />
</hierarchy>"#;
        let bare = parse_ui_xml(bare_xml);
        assert!(is_bare_webview_snapshot(&bare));

        let loaded_xml = r#"<hierarchy rotation="0">
  <node text="" class="android.webkit.WebView" clickable="true" focusable="true" enabled="true" bounds="[0,0][1080,2400]">
    <node text="Chat" class="android.view.View" clickable="false" enabled="true" bounds="[0,2200][300,2350]" />
  </node>
</hierarchy>"#;
        let loaded = parse_ui_xml(loaded_xml);
        assert!(!is_bare_webview_snapshot(&loaded));
        assert!(!is_bare_webview_snapshot(&[]));
    }

    #[test]
    fn xml_overlay_sibling_controls_are_not_merged_into_list_row_behind_them() {
        let xml = r#"<hierarchy rotation="0">
  <node text="" class="android.widget.FrameLayout" clickable="false" enabled="true" bounds="[0,0][1280,2800]">
    <node text="" class="androidx.recyclerview.widget.RecyclerView" clickable="false" scrollable="true" enabled="true" bounds="[0,200][1280,2800]">
      <node text="" class="android.widget.FrameLayout" clickable="true" enabled="true" bounds="[40,2500][1240,2744]">
        <node text="Old note" class="android.widget.TextView" clickable="false" enabled="true" bounds="[80,2530][800,2600]" />
        <node text="1 attachment" class="android.widget.TextView" clickable="false" enabled="true" bounds="[80,2610][400,2680]" />
      </node>
    </node>
    <node text="" class="android.widget.LinearLayout" clickable="false" enabled="true" bounds="[320,2500][960,2740]">
      <node text="" content-desc="More" class="android.widget.ImageView" clickable="false" enabled="true" bounds="[360,2540][480,2700]" />
      <node text="" content-desc="Typed note" class="android.widget.ImageView" clickable="false" enabled="true" bounds="[540,2520][740,2720]" />
      <node text="" content-desc="Recordings" class="android.widget.ImageView" clickable="false" enabled="true" bounds="[800,2540][920,2700]" />
    </node>
  </node>
</hierarchy>"#;
        let elements = parse_ui_xml(xml);
        let labels: Vec<&str> = elements
            .iter()
            .filter(|el| !el.label().is_empty())
            .map(UiElement::label)
            .collect();
        assert_eq!(
            labels,
            vec!["Old note, 1 attachment", "More", "Typed note", "Recordings"]
        );
    }

    #[test]
    fn find_element_matches_ref_resource_and_label() {
        let elements = parse_ui_xml(DUMP);
        assert_eq!(
            find_element(&elements, "e1").map(|el| el.ref_id.as_str()),
            Some("e1")
        );
        assert_eq!(
            find_element(&elements, "com.thamir.mesa:id/btn_sign_in").map(|el| el.ref_id.as_str()),
            Some("e1")
        );
        assert_eq!(
            find_element(&elements, "Sign in & sync").map(|el| el.ref_id.as_str()),
            Some("e1")
        );
        assert_eq!(
            find_element(&elements, "sign in").map(|el| el.ref_id.as_str()),
            Some("e1")
        );
        assert_eq!(find_element(&elements, "missing"), None);
        assert_eq!(find_element(&elements, "  "), None);
        assert!(render_element(&elements[0]).starts_with("[e1] Button"));
    }

    #[test]
    fn screen_size_comes_from_the_origin_anchored_root() {
        assert_eq!(screen_size(DUMP), Some((1080, 2400)));
        assert_eq!(screen_size("<hierarchy/>"), None);
    }
}
