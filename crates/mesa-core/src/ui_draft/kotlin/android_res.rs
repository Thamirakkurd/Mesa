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
pub fn parse_layout_xml(
    path: &str,
    xml: &str,
    strings: &HashMap<String, String>,
) -> Option<UiScreen> {
    let mut reader = Reader::from_str(xml);
    let mut stack: Vec<UiNode> = Vec::new();
    let mut root: Option<UiNode> = None;

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                stack.push(xml_element_to_node(path, &e, strings));
            }
            Ok(Event::Empty(e)) => {
                let node = xml_element_to_node(path, &e, strings);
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

fn xml_element_to_node(
    path: &str,
    e: &quick_xml::events::BytesStart<'_>,
    strings: &HashMap<String, String>,
) -> UiNode {
    let raw_tag = String::from_utf8_lossy(e.name().as_ref()).into_owned();
    let short_tag = raw_tag.rsplit('.').next().unwrap_or(&raw_tag).to_owned();
    let mut text = None;
    let mut style = UiStyle::default();
    for attr in e.attributes().flatten() {
        let key = String::from_utf8_lossy(attr.key.as_ref());
        let val = attr
            .unescape_value()
            .map(|v| v.into_owned())
            .unwrap_or_default();
        if key.ends_with(":text") {
            text = Some(resolve_string_ref(&val, strings));
        } else if key.ends_with(":background") && val.starts_with('#') {
            style.background = Some(val);
        } else if key.ends_with(":layout_width") && val == "match_parent" {
            style.fill_max_width = true;
        }
    }
    UiNode {
        kind: short_tag,
        text,
        source_loc: format!("{path}:1"),
        style,
        children: Vec::new(),
        known: true,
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
