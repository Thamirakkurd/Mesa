//! Projects made for a test, and a finger for them.

use std::fs;
use std::path::Path;

use mesa_draw::App;

pub fn write(root: &Path, path: &str, text: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().expect("parent")).expect("folders");
    fs::write(path, text).expect("file");
}

/// The page without where things come from.
pub fn page(app: &mut App) -> String {
    let page = app.page();
    let mut clean = String::new();
    let mut rest = page.as_str();
    while let Some(at) = rest.find(" data-src=\"") {
        clean.push_str(&rest[..at]);
        let after = &rest[at + 11..];
        rest = &after[after.find('"').expect("end") + 1..];
    }
    clean + rest
}

/// Tap on the element that `text` stands in.
pub fn tap(app: &mut App, text: &str) {
    let page = page(app);
    let before = &page[..page.find(text).expect(text)];
    let at = before.rfind("data-on-click=\"").expect("something to tap") + 15;
    let number = before[at..].split('"').next().expect("number");
    app.act(&[number.parse().expect("number")], "");
}
