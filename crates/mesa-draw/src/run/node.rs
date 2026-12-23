//! What there is to see, and how it is written as a page.

use std::fmt::Write;

use crate::ast::{Name, Place};

#[derive(Debug, Clone)]
pub enum Node {
    Text(String),
    /// Finished markup of the app itself, such as an icon.
    Markup(String),
    Element(Box<Shown>),
}

#[derive(Debug, Clone)]
pub struct Shown {
    pub tag: Name,
    pub attributes: Vec<(String, String)>,
    /// The event and the number of what it does.
    pub on: Vec<(String, usize)>,
    pub children: Vec<Node>,
    pub place: Place,
}

/// Around the call of a script whose result belongs here as it is, and as plain text.
pub const SCRIPT: char = '\u{e000}';
pub const SCRIPT_END: char = '\u{e001}';
const SCRIPT_AS_TEXT: &str = "\u{e002}";

/// Elements that have no end tag.
const LONELY: [&str; 8] = ["input", "img", "br", "hr", "col", "meta", "link", "source"];

pub fn write_page(nodes: &[Node], files: &[String]) -> String {
    let mut page = String::new();
    write_nodes(&mut page, nodes, files);
    page
}

fn write_nodes(page: &mut String, nodes: &[Node], files: &[String]) {
    for node in nodes {
        match node {
            Node::Text(text) => page.push_str(&escape(text)),
            Node::Markup(markup) => page.push_str(markup),
            Node::Element(shown) => {
                let _ = write!(page, "<{}", shown.tag);
                for (name, value) in &shown.attributes {
                    let _ = write!(page, " {name}=\"{}\"", escape(value));
                }
                for (event, number) in &shown.on {
                    let _ = write!(page, " data-on-{event}=\"{number}\"");
                }
                if let Some(file) = files.get(shown.place.file as usize) {
                    let _ = write!(page, " data-src=\"{}:{}\"", escape(file), shown.place.line);
                }
                page.push('>');
                if LONELY.contains(&&*shown.tag) {
                    continue;
                }
                write_nodes(page, &shown.children, files);
                let _ = write!(page, "</{}>", shown.tag);
            }
        }
    }
}

pub fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace(SCRIPT, SCRIPT_AS_TEXT)
}
