//! Extract `@Composable` functions, call trees, named arguments, trailing
//! lambdas and `Modifier` chains into [`UiScreen`] trees.

use std::collections::HashMap;

use super::anim::detect_animation;
use super::lexer::{lex_lines, SourceLine};
use super::model::{UiNode, UiScreen, UiStyle};
use super::sample::{sample_text, SAMPLE_LIST_ITEMS};

const KNOWN_COMPOSABLES: &[&str] = &[
    "Scaffold",
    "TopAppBar",
    "SmallTopAppBar",
    "CenterAlignedTopAppBar",
    "Column",
    "Row",
    "Box",
    "LazyColumn",
    "LazyRow",
    "Card",
    "ElevatedCard",
    "Surface",
    "Text",
    "Button",
    "OutlinedButton",
    "TextButton",
    "IconButton",
    "FloatingActionButton",
    "TextField",
    "OutlinedTextField",
    "Spacer",
    "Divider",
    "HorizontalDivider",
    "AnimatedVisibility",
    "ModalBottomSheet",
];

/// Parse all `@Composable fun ...` declarations in one Kotlin file.
pub fn parse_compose_file(
    path: &str,
    src: &str,
    strings: &HashMap<String, String>,
) -> Vec<UiScreen> {
    let lines = lex_lines(src);
    let mut screens = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if lines[i].text.starts_with("@Composable") {
            let mut j = i + 1;
            while j < lines.len() && !lines[j].text.contains("fun ") {
                j += 1;
            }
            if j < lines.len() {
                if let Some(name) = extract_fun_name(lines[j].text) {
                    let end = find_block_end(&lines, j);
                    let body = &lines[j..=end.min(lines.len().saturating_sub(1))];
                    let children = parse_calls(path, body, strings);
                    let root = UiNode {
                        kind: "Column".to_owned(),
                        text: None,
                        source_loc: format!("{path}:{}", lines[j].line_no),
                        style: UiStyle {
                            fill_max_size: true,
                            ..UiStyle::default()
                        },
                        children,
                        known: true,
                    };
                    screens.push(UiScreen {
                        name,
                        route: None,
                        root,
                    });
                    i = end + 1;
                    continue;
                }
            }
        }
        i += 1;
    }
    screens
}

fn extract_fun_name(line: &str) -> Option<String> {
    let idx = line.find("fun ")? + 4;
    let name: String = line[idx..]
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect();
    if name.is_empty() {
        None
    } else {
        Some(name)
    }
}

fn find_block_end(lines: &[SourceLine<'_>], start: usize) -> usize {
    let mut depth = 0i32;
    let mut seen_open = false;
    for (offset, line) in lines[start..].iter().enumerate() {
        for ch in line.text.chars() {
            if ch == '{' {
                depth += 1;
                seen_open = true;
            } else if ch == '}' {
                depth -= 1;
            }
        }
        if seen_open && depth <= 0 {
            return start + offset;
        }
    }
    lines.len().saturating_sub(1)
}

fn parse_calls(
    path: &str,
    body: &[SourceLine<'_>],
    strings: &HashMap<String, String>,
) -> Vec<UiNode> {
    let mut nodes = Vec::new();
    for line in body {
        if let Some(call_name) = leading_composable_call(line.text) {
            let known = KNOWN_COMPOSABLES.contains(&call_name.as_str());
            let mut style = parse_modifier(line.text);
            if style.animation.is_none() {
                style.animation = detect_animation(line.text);
            }
            let text = extract_text_arg(line.text, strings);
            let mut children = Vec::new();
            if call_name == "LazyColumn" || call_name == "LazyRow" {
                for item in SAMPLE_LIST_ITEMS {
                    children.push(UiNode {
                        kind: "Card".to_owned(),
                        text: Some(item.to_owned()),
                        source_loc: format!("{path}:{}", line.line_no),
                        style: UiStyle::default(),
                        children: Vec::new(),
                        known: true,
                    });
                }
            }
            nodes.push(UiNode {
                kind: call_name,
                text,
                source_loc: format!("{path}:{}", line.line_no),
                style,
                children,
                known,
            });
        }
    }
    nodes
}

fn leading_composable_call(line: &str) -> Option<String> {
    let first = line.chars().next()?;
    if !first.is_ascii_uppercase() {
        return None;
    }
    let name: String = line
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect();
    let rest = &line[name.len()..];
    if rest.starts_with('(') || rest.starts_with(" {") || rest.starts_with('{') {
        Some(name)
    } else {
        None
    }
}

fn parse_modifier(line: &str) -> UiStyle {
    let mut style = UiStyle::default();
    if line.contains("fillMaxWidth") {
        style.fill_max_width = true;
    }
    if line.contains("fillMaxSize") {
        style.fill_max_size = true;
    }
    if let Some(idx) = line.find(".padding(") {
        let digits: String = line[idx + 9..]
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if let Ok(dp) = digits.parse::<u32>() {
            style.padding_px = Some(dp);
        }
    }
    style
}

fn extract_text_arg(line: &str, strings: &HashMap<String, String>) -> Option<String> {
    if let Some(idx) = line.find("stringResource(R.string.") {
        let key: String = line[idx + "stringResource(R.string.".len()..]
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        if let Some(val) = strings.get(&key) {
            return Some(val.clone());
        }
    }
    let start = line.find('"')?;
    let rest = &line[start + 1..];
    let end = rest.find('"')?;
    Some(sample_text(&format!("\"{}\"", &rest[..end])))
}
