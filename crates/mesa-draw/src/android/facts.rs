//! What an Android app says about itself: its name and its icon.

use std::fs;
use std::path::{Path, PathBuf};

use super::resources::{Drawing, Resources};
use super::xml::{self, Tag};
use crate::look;

/// The app of a project, as the phone would show it among all apps.
pub struct AndroidApp {
    /// The folder of the part that makes the app.
    pub module: PathBuf,
    pub name: String,
    /// Its icon as an address of a picture.
    pub icon: Option<String>,
}

impl AndroidApp {
    pub fn read(root: &Path) -> Option<Self> {
        let mut modules = super::modules(root).into_iter();
        let (module, manifest) = modules.find_map(|module| {
            let manifest = Manifest::read(&module)?;
            manifest.first_screen()?;
            Some((module, manifest))
        })?;
        let folder = module.join("src/main/res");
        let resources = Resources::read(std::slice::from_ref(&folder));
        let app = manifest.app()?;
        let label = app.get("label").unwrap_or("");
        let name = match label.strip_prefix("@string/") {
            Some(name) => resources.string(name).unwrap_or_default(),
            None => label.to_owned(),
        };
        let icon = app
            .get("icon")
            .and_then(|icon| draw(&folder, &resources, icon));
        Some(Self { module, name, icon })
    }
}

pub struct Manifest(Tag);

impl Manifest {
    pub fn read(module: &Path) -> Option<Self> {
        let text = fs::read_to_string(module.join("src/main/AndroidManifest.xml")).ok()?;
        xml::read(&text).map(Self)
    }

    pub fn app(&self) -> Option<&Tag> {
        let mut all = self.0.children.iter();
        all.find(|tag| &*tag.name == "application")
    }

    /// The one that the phone opens.
    pub fn first_screen(&self) -> Option<&Tag> {
        let is_first = |tag: &&Tag| {
            let words = tag.children.iter().flat_map(|filter| &filter.children);
            let mut names = words.filter_map(|one| one.get("name"));
            matches!(&*tag.name, "activity" | "activity-alias")
                && names.any(|name| name.ends_with(".LAUNCHER"))
        };
        self.app()?.children.iter().find(is_first)
    }
}

/// What lies in front of what in an icon that is made of layers.
fn layers(folder: &Path, name: &str) -> Option<Vec<String>> {
    let kinds = fs::read_dir(folder).ok()?.flatten();
    let mut files = kinds.map(|kind| kind.path().join(format!("{name}.xml")));
    let icon = files.find_map(|file| {
        let icon = xml::read(&fs::read_to_string(file).ok()?)?;
        (&*icon.name == "adaptive-icon").then_some(icon)
    })?;
    let layer = |name: &str| {
        let layer = icon.children.iter().find(|tag| &*tag.name == name)?;
        layer.get("drawable").map(str::to_owned)
    };
    Some(vec![layer("background")?, layer("foreground")?])
}

/// An icon in two layers is larger than what one sees of it: 72 of 108 parts.
const WHOLE: f64 = 108.0;
const HIDDEN: f64 = 18.0;

fn draw(folder: &Path, resources: &Resources, value: &str) -> Option<String> {
    let name = value.split_once('/')?.1;
    let svg = |view: &str, inner: &str| {
        let text =
            format!("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"{view}\">{inner}</svg>");
        look::data_of("image/svg+xml", text.as_bytes())
    };
    let Some(layers) = layers(folder, name) else {
        return match &*resources.drawing(name, false)? {
            Drawing::Picture(data) => Some(data.clone()),
            Drawing::Lines(lines, wide, high) => Some(svg(&format!("0 0 {wide} {high}"), lines)),
        };
    };
    let mut all = String::new();
    for layer in layers {
        if let Some(color) = resources.color_of(&layer, false) {
            let css = color.css();
            all.push_str(&format!(
                "<rect width=\"{WHOLE}\" height=\"{WHOLE}\" fill=\"{css}\"/>"
            ));
        } else if let Some(drawing) = resources.drawing(layer.split_once('/')?.1, false) {
            all.push_str(&match &*drawing {
                Drawing::Picture(data) => {
                    format!("<image href=\"{data}\" width=\"{WHOLE}\" height=\"{WHOLE}\"/>")
                }
                Drawing::Lines(lines, wide, high) => format!(
                    "<svg width=\"{WHOLE}\" height=\"{WHOLE}\" viewBox=\"0 0 {wide} {high}\">{lines}</svg>"
                ),
            });
        }
    }
    let seen = WHOLE - 2.0 * HIDDEN;
    Some(svg(&format!("{HIDDEN} {HIDDEN} {seen} {seen}"), &all))
}
