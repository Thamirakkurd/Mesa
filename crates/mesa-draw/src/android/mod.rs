//! Draws Android apps that are written in Kotlin.

pub mod color;
mod compose;
pub mod facts;
mod library;
pub mod modifier;
mod program;
mod resources;
mod run;
mod scope;
mod touched;
mod value;
mod views;
mod xml;

use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use self::facts::Manifest;
use self::program::Program;
use self::resources::Resources;
use self::run::Run;
use self::touched::Touched;
use self::value::Val;
use crate::kotlin;
use crate::look;
use crate::seen::Unclear;

const FILLED: &[u8] = include_bytes!("../../assets/icons-filled.woff2");
const OUTLINED: &[u8] = include_bytes!("../../assets/icons-outlined.woff2");
const ROUNDED: &[u8] = include_bytes!("../../assets/icons-rounded.woff2");

/// An Android app that is being shown.
pub struct Phone {
    pub run: Run,
    /// The styles as they were told last, and how many signs, fonts and pictures they hold.
    /// More is only added at their end, so that a page can keep what it has.
    styles: String,
    told: (usize, usize, usize),
    touched: Touched,
}

/// The parts of a project with code of the app: the folders with a `src/main`.
pub fn modules(root: &Path) -> Vec<PathBuf> {
    let mut all = Vec::new();
    find_modules(root, 4, &mut all);
    let builds = |path: &PathBuf| {
        ["build.gradle.kts", "build.gradle"].iter().any(|name| {
            fs::read_to_string(path.join(name)).is_ok_and(|text| {
                text.contains("com.android.application")
                    || text.contains("android.application")
                    || text.contains("androidApplication")
            })
        })
    };
    // A watch app beside the one for the phone is another app.
    if all.iter().any(|path| builds(path) && !is_for_others(path)) {
        all.retain(|path| !is_for_others(path));
    }
    // The part that makes the app comes first.
    all.sort_by_key(|path| (!builds(path), path.clone()));
    all
}

/// Whether a part is an app for a watch, a television or a car.
fn is_for_others(module: &Path) -> bool {
    let manifest = fs::read_to_string(module.join("src/main/AndroidManifest.xml"));
    let manifest = manifest.unwrap_or_default();
    let kinds = ["type.watch", "type.automotive", "software.leanback"];
    let is_needed = |tag: &str| {
        let kind = kinds.iter().any(|kind| tag.contains(kind));
        kind && !tag.contains("android:required=\"false\"")
    };
    let tags = manifest.split("<uses-feature").skip(1);
    tags.filter_map(|rest| rest.split('>').next())
        .any(is_needed)
}

fn find_modules(dir: &Path, deep: usize, all: &mut Vec<PathBuf>) {
    let has_code = [
        "src/main/java",
        "src/main/kotlin",
        "src/commonMain/kotlin",
        "src/androidMain/kotlin",
    ];
    if has_code.iter().any(|part| dir.join(part).is_dir()) {
        all.push(dir.to_path_buf());
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    if deep == 0 {
        return;
    }
    for path in entries.flatten().map(|entry| entry.path()) {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned());
        let skipped = name.is_none_or(|name| {
            name.starts_with('.')
                || matches!(
                    &*name,
                    "build" | "src" | "node_modules" | "target" | "gradle" | "buildSrc"
                )
        });
        if !skipped && path.is_dir() {
            find_modules(&path, deep - 1, all);
        }
    }
}

/// The folders with code in a module. What only runs in tests is left out.
pub fn code_folders(module: &Path) -> Vec<PathBuf> {
    let parts = [
        "src/main/java",
        "src/main/kotlin",
        "src/commonMain/kotlin",
        "src/androidMain/kotlin",
    ];
    let all = parts.iter().map(|part| module.join(part));
    all.filter(|path| path.is_dir()).collect()
}

impl Phone {
    /// Read the code in `files` (their short names and their paths). What cannot be read is
    /// added to `unclear`.
    pub fn read(root: &Path, files: &[(String, PathBuf)], unclear: &mut Vec<Unclear>) -> Self {
        let modules = modules(root);
        let folders = modules.iter().flat_map(|module| {
            [
                module.join("src/main/res"),
                module.join("src/androidMain/res"),
            ]
        });
        let folders: Vec<PathBuf> = folders.filter(|path| path.is_dir()).collect();
        let mut resources = Resources::read(&folders);
        resources.version = version_of(&modules).unwrap_or_else(|| "1.0".to_owned());
        resources.theme = theme_of(&modules);
        let mut program = Program::default();
        for (name, path) in files {
            let Ok(text) = fs::read_to_string(path) else {
                continue;
            };
            let (file, wrong) = kotlin::read(program.files.len() as u32, &text);
            unclear.extend(wrong.into_iter().map(|one| Unclear {
                path: name.clone(),
                line: one.line,
                why: one.why,
            }));
            program.add(name, file);
        }
        Self {
            run: Run::new(Rc::new(program), Rc::new(resources)),
            styles: compose::STYLES.to_owned(),
            told: (0, 0, 0),
            touched: Touched::default(),
        }
    }

    /// Go on for another one, after the code has changed.
    pub fn take_over(&mut self, before: &mut Self) {
        let (run, old) = (&mut self.run, &mut before.run);
        run.clock = old.clock;
        (run.now_ms, run.ahead_min) = (old.now_ms, old.ahead_min);
        run.dark = old.dark;
        run.ui.screen = old.ui.screen;
        // The page keeps the styles that it has.
        std::mem::swap(&mut run.ui.signs, &mut old.ui.signs);
        std::mem::swap(&mut run.ui.fonts, &mut old.ui.fonts);
        std::mem::swap(&mut run.ui.pictures, &mut old.ui.pictures);
        (self.styles, self.told) = (std::mem::take(&mut before.styles), before.told);
        self.touched = std::mem::take(&mut before.touched);
    }

    /// As if the app had never been started.
    pub fn forget(&mut self) {
        let run = Run::new(self.run.program.clone(), self.run.resources.clone());
        let before = std::mem::replace(&mut self.run, run);
        (self.run.now_ms, self.run.ahead_min) = (before.now_ms, before.ahead_min);
    }

    /// Start the app: what its first screen does when it is made. `false`: there is no interface.
    pub fn start(&mut self) -> bool {
        self.run.fresh(false);
        self.run.start();
        self.run.ui.root.is_some()
    }

    /// Something that the page needs was seen for the first time.
    pub fn is_restyled(&self) -> bool {
        self.told != self.now()
    }

    fn now(&self) -> (usize, usize, usize) {
        let ui = &self.run.ui;
        (ui.signs.len(), ui.fonts.len(), ui.pictures.len())
    }

    /// The styles, with the fonts and the pictures that were used so far.
    pub fn styles(&mut self) -> String {
        let now = self.now();
        let (signs, fonts, pictures) = std::mem::replace(&mut self.told, now);
        let all = &mut self.styles;
        for font in &self.run.ui.signs[signs..] {
            let bytes = match *font {
                "mo" => OUTLINED,
                "mr" => ROUNDED,
                _ => FILLED,
            };
            let _ = writeln!(
                all,
                "@font-face{{font-family:{font};src:url({}) format('woff2');font-display:block}}",
                look::data_of("font/woff2", bytes)
            );
        }
        for (what, path) in &self.run.ui.fonts[fonts..] {
            let mut parts = what.split('|');
            let name = parts.next().unwrap_or("");
            let weight = parts.next().unwrap_or("400");
            let slanted = parts.next() == Some("true");
            if let Some(data) = look::as_data(path) {
                let _ = writeln!(
                    all,
                    "@font-face{{font-family:'{name}';font-weight:{weight};font-style:{};src:url({data})}}",
                    if slanted { "italic" } else { "normal" }
                );
            }
        }
        for (at, picture) in self.run.ui.pictures.iter().enumerate().skip(pictures) {
            let _ = writeln!(all, ".pic{at}{{background-image:url({picture})}}");
        }
        self.styles.clone()
    }

    pub fn scripts() -> Vec<String> {
        vec![compose::SCRIPT.to_owned()]
    }
}

/// The theme that the manifest names, that of the first screen before that of all.
fn theme_of(modules: &[PathBuf]) -> Option<String> {
    let manifest = Manifest::read(modules.first()?)?;
    let screen = manifest.first_screen().and_then(|tag| tag.get("theme"));
    let all = manifest.app().and_then(|app| app.get("theme"));
    screen.or(all).map(str::to_owned)
}

/// `versionName = "1.2"` in the build file.
fn version_of(modules: &[PathBuf]) -> Option<String> {
    let text = ["build.gradle.kts", "build.gradle"]
        .iter()
        .find_map(|name| fs::read_to_string(modules.first()?.join(name)).ok())?;
    let line = text
        .lines()
        .find(|line| line.trim_start().starts_with("versionName"))?;
    let rest = line.split_once('"')?.1;
    Some(rest.split('"').next()?.to_owned())
}

impl Run {
    /// Make the first screen of the app and let it say what it shows.
    fn start(&mut self) {
        let program = self.program.clone();
        // The one that says `setContent { … }` itself. If several do, the one that is called main.
        let mut screens: Vec<_> = program
            .classes()
            .filter(|class| {
                class
                    .functions
                    .iter()
                    .any(|one| &*one.name == "onCreate" || &*one.name == "onCreateView")
                    && class
                        .above
                        .iter()
                        .any(|above| above.ty.name.ends_with("Activity"))
            })
            .cloned()
            .collect();
        screens.sort_by_key(|class| {
            (
                !class.name.contains("Main"),
                class.name.len(),
                class.name.clone(),
            )
        });
        for class in &screens {
            if self.open_screen(class, None) {
                return;
            }
        }
        // Apps for several systems start with a function: `fun App()`.
        let named = ["App", "MainApp", "MainScreen", "RootScreen", "Main"];
        let part = named.iter().find_map(|name| {
            program
                .all_functions()
                .find(|one| one.is_composable && *one.name == **name)
        });
        if let Some(part) = part {
            let closure = value::Closure {
                scope: scope::Scope::new(part.file, None),
                function: part.clone(),
                this: None,
            };
            self.ui.root = Some(Val::Closure(Rc::new(closure)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_app_for_the_phone_comes_before_the_one_for_the_watch() {
        let root = std::env::temp_dir().join(format!("mesa-modules-{}", std::process::id()));
        let write = |path: &str, text: &str| {
            let path = root.join(path);
            fs::create_dir_all(path.parent().expect("a folder")).expect("folders");
            fs::write(path, text).expect("a file");
        };
        let names = || {
            let all = modules(&root).into_iter();
            let names =
                all.filter_map(|path| Some(path.file_name()?.to_string_lossy().into_owned()));
            names.collect::<Vec<_>>()
        };
        let watch = "<uses-feature android:name=\"android.hardware.type.watch\" />";
        write("a-watch/src/main/AndroidManifest.xml", watch);
        write("a-watch/src/main/java/A.kt", "");
        write("a-watch/build.gradle", "id 'com.android.application'");
        write("core/src/main/java/B.kt", "");
        assert_eq!(names(), ["a-watch", "core"]);
        // It also fits a television, and that makes it no other app.
        let phone = "<uses-feature android:name=\"android.software.leanback\" android:required=\"false\" />";
        write("app/src/main/AndroidManifest.xml", phone);
        write("app/src/main/java/C.java", "");
        write("app/build.gradle", "id 'com.android.application'");
        assert_eq!(names(), ["app", "core"]);
        let _ = fs::remove_dir_all(&root);
    }
}
