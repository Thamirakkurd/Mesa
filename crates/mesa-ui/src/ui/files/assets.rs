//! All pictures, 3D models and sounds of a project side by side. `mesa-made.js` brings each one
//! when it comes near the screen, and opens the one that is tapped.

use std::rc::Rc;

use dioxus::prelude::*;
use mesa_proto::{made_kind, Asset, Assets as AssetList, MadeKind};

use crate::chat::asset_html;

const PARTS: [(&str, &str, MadeKind); 4] = [
    ("Models", "asset-grid", MadeKind::Model),
    ("Pictures", "asset-grid small", MadeKind::Picture),
    ("Videos", "asset-grid", MadeKind::Video),
    ("Sounds", "asset-list", MadeKind::Sound),
];

/// Those of one kind whose name has `needle` in it.
fn of_kind<'a>(files: &'a [Asset], kind: MadeKind, needle: &str) -> Vec<&'a Asset> {
    let fits = |asset: &&Asset| {
        made_kind(&asset.path).is_some_and(|(_, own)| own == kind)
            && asset.path.to_lowercase().contains(needle)
    };
    files.iter().filter(fits).collect()
}

#[component]
pub fn Assets(all: Rc<AssetList>, needle: String) -> Element {
    let parts =
        PARTS.map(|(title, class, kind)| (title, class, of_kind(&all.files, kind, &needle)));
    let is_empty = parts.iter().all(|(.., files)| files.is_empty());
    rsx! {
        div { class: "assets", "data-made-scope": "project:{all.project_id}/",
            for (title, class, files) in parts {
                if !files.is_empty() {
                    section { key: "{title}",
                        h3 { class: "asset-title",
                            "{title}"
                            span { "{files.len()}" }
                        }
                        div { class: "{class}",
                            for asset in files {
                                div {
                                    key: "{all.project_id} {asset.path} {asset.size_bytes}",
                                    class: "asset",
                                    dangerous_inner_html: asset_html(asset),
                                }
                            }
                        }
                    }
                }
            }
            if is_empty {
                p { class: "empty-note", "No matches." }
            }
            if all.more {
                p { class: "empty-note", "There are more. Look for them by name in All files." }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_kind_stands_in_its_own_part() {
        let asset = |path: &str| Asset {
            path: path.to_owned(),
            size_bytes: 1,
        };
        let files = ["a/Man.glb", "a/man.png", "jump.wav", "tree.glb"].map(asset);
        let names = |kind, needle: &str| -> Vec<String> {
            let found = of_kind(&files, kind, needle);
            found.iter().map(|asset| asset.path.clone()).collect()
        };
        assert_eq!(names(MadeKind::Model, ""), ["a/Man.glb", "tree.glb"]);
        assert_eq!(names(MadeKind::Model, "man"), ["a/Man.glb"]);
        assert_eq!(names(MadeKind::Sound, ""), ["jump.wav"]);
        assert!(names(MadeKind::Video, "").is_empty());
    }
}
