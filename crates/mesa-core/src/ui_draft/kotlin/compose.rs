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
    let mut stack: Vec<(i32, UiNode)> = Vec::new();
    let mut roots: Vec<UiNode> = Vec::new();
    let mut depth: i32 = 0;
    let mut i = 0;

    while i < body.len() {
        let start_line = body[i].line_no;
        if let Some(call_name) = leading_composable_call(body[i].text) {
            let (header, next_i) = collect_call_header(body, i);
            let known = KNOWN_COMPOSABLES.contains(&call_name.as_str());
            let mut style = parse_modifier(&header);
            if style.animation.is_none() {
                style.animation = detect_animation(&header);
            }
            let text = extract_text_arg(&header, strings);
            let mut children = Vec::new();
            if call_name == "LazyColumn" || call_name == "LazyRow" {
                for item in SAMPLE_LIST_ITEMS {
                    children.push(UiNode {
                        kind: "Card".to_owned(),
                        text: Some(item.to_owned()),
                        source_loc: format!("{path}:{start_line}"),
                        style: UiStyle::default(),
                        children: Vec::new(),
                        known: true,
                    });
                }
            }
            let node = UiNode {
                kind: call_name,
                text,
                source_loc: format!("{path}:{start_line}"),
                style,
                children,
                known,
            };
            let delta = brace_delta(&header);
            let parent_depth = depth;
            depth += delta;
            if delta > 0 {
                stack.push((parent_depth, node));
            } else {
                attach_node(&mut stack, &mut roots, node);
            }
            pop_closed(&mut stack, &mut roots, depth);
            i = next_i;
            continue;
        }
        depth += brace_delta(body[i].text);
        pop_closed(&mut stack, &mut roots, depth);
        i += 1;
    }
    while let Some((_, node)) = stack.pop() {
        attach_node(&mut stack, &mut roots, node);
    }
    roots
}

fn collect_call_header(body: &[SourceLine<'_>], start: usize) -> (String, usize) {
    let mut joined = body[start].text.to_owned();
    let mut parens = paren_delta(body[start].text);
    let mut idx = start + 1;
    while parens > 0 && idx < body.len() {
        joined.push(' ');
        joined.push_str(body[idx].text);
        parens += paren_delta(body[idx].text);
        idx += 1;
    }
    (joined, idx)
}

fn paren_delta(s: &str) -> i32 {
    let mut d = 0i32;
    for ch in s.chars() {
        if ch == '(' {
            d += 1;
        } else if ch == ')' {
            d -= 1;
        }
    }
    d
}

fn brace_delta(s: &str) -> i32 {
    let mut d = 0i32;
    for ch in s.chars() {
        if ch == '{' {
            d += 1;
        } else if ch == '}' {
            d -= 1;
        }
    }
    d
}

fn attach_node(stack: &mut [(i32, UiNode)], roots: &mut Vec<UiNode>, node: UiNode) {
    if let Some((_, parent)) = stack.last_mut() {
        parent.children.push(node);
    } else {
        roots.push(node);
    }
}

fn pop_closed(stack: &mut Vec<(i32, UiNode)>, roots: &mut Vec<UiNode>, depth: i32) {
    while stack.last().is_some_and(|(open_d, _)| depth <= *open_d) {
        if let Some((_, finished)) = stack.pop() {
            attach_node(stack, roots, finished);
        }
    }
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
