//! Finds the interface in a project, reads it, and reads it again when a file changes.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::SystemTime;

use crate::android::{self, Phone};
use crate::look;
use crate::program::Program;
use crate::run::Run;
use crate::rust;
use crate::seen::{self, Piece, Unclear};

/// Folders that hold no code of the app.
const SKIPPED: [&str; 9] = [
    "target",
    "node_modules",
    "build",
    "dist",
    "tests",
    "benches",
    "examples",
    "assets_out",
    "gradle",
];
/// More code than this is no interface.
const MOST_FILES: usize = 4000;

/// Where the scripts of a page mostly lie.
const SCRIPT_FOLDERS: [&str; 3] = ["static", "assets", "public"];
const MOST_SCRIPT_BYTES: u64 = 200_000;

/// Why there is nothing to draw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoApp {
    /// No interface was found that this reader knows.
    Unknown,
    Empty,
}

/// The app itself, as the reader of its language runs it.
enum Engine {
    Dioxus(Box<Run>),
    Android(Box<Phone>),
}

pub struct App {
    root: PathBuf,
    /// The folder of the interface itself, below `root`.
    home: PathBuf,
    code: Vec<PathBuf>,
    styles: Vec<PathBuf>,
    scripts: Vec<PathBuf>,
    /// When each file was changed last.
    seen: HashMap<PathBuf, (SystemTime, u64)>,
    engine: Engine,
    pub unclear: Vec<Unclear>,
    pictures: HashMap<String, Option<String>>,
    /// Nothing was drawn yet.
    is_new: bool,
}

impl App {
    /// The app of the project in `root`.
    pub fn open(root: &Path) -> Result<Self, NoApp> {
        let dioxus = find_home(root);
        let modules = if dioxus.is_none() {
            android::modules(root)
        } else {
            Vec::new()
        };
        let home = dioxus.clone().or(modules.first().cloned());
        let home = home.ok_or(NoApp::Unknown)?;
        let mut app = Self {
            root: root.to_path_buf(),
            home,
            code: Vec::new(),
            styles: Vec::new(),
            scripts: Vec::new(),
            seen: HashMap::new(),
            engine: Engine::Dioxus(Box::new(Run::new(Rc::new(Program::default())))),
            unclear: Vec::new(),
            pictures: HashMap::new(),
            is_new: true,
        };
        let has_root = if dioxus.is_some() {
            app.read();
            matches!(&app.engine, Engine::Dioxus(run) if run.has_root())
        } else {
            app.read_android()
        };
        if has_root {
            Ok(app)
        } else {
            Err(NoApp::Empty)
        }
    }

    pub fn set_clock(&mut self, now_ms: i64, ahead_min: i64) {
        match &mut self.engine {
            Engine::Dioxus(run) => (run.now_ms, run.ahead_min) = (now_ms, ahead_min),
            Engine::Android(phone) => {
                (phone.run.now_ms, phone.run.ahead_min) = (now_ms, ahead_min);
            }
        }
    }

    /// Before the first page: whether the phone is in its dark look, and how wide and high
    /// its screen is.
    pub fn set_phone(&mut self, dark: bool, (wide, high): (f64, f64)) {
        match &mut self.engine {
            Engine::Dioxus(run) => run.dark = dark,
            Engine::Android(phone) => {
                // Its first screen may have chosen its colors already.
                if self.is_new {
                    phone.forget();
                }
                phone.run.dark = dark;
                if wide > 0.0 && high > 0.0 {
                    phone.run.ui.screen = (wide, high);
                }
                if self.is_new {
                    phone.start();
                }
            }
        }
    }

    /// Read all files. The app stays on the page where it is.
    fn read(&mut self) {
        self.code.clear();
        self.styles.clear();
        collect(&self.home, "css", &mut self.styles);
        self.styles.sort();
        self.scripts.clear();
        for folder in SCRIPT_FOLDERS {
            collect(&self.home.join(folder), "js", &mut self.scripts);
        }
        self.scripts.sort();
        for part in parts_of(&self.root, &self.home) {
            collect(&part.join("src"), "rs", &mut self.code);
        }
        self.code.sort();
        self.code.truncate(MOST_FILES);
        self.unclear.clear();
        let mut program = Program::default();
        for path in &self.code {
            let Ok(text) = fs::read_to_string(path) else {
                continue;
            };
            let name = below(&self.root, path);
            let (items, unclear) = rust::read(program.files.len() as u32, &text);
            self.unclear.extend(unclear.into_iter().map(|one| Unclear {
                path: name.clone(),
                line: one.line,
                why: one.why,
            }));
            program.add(&name, items);
        }
        if let Engine::Dioxus(run) = &mut self.engine {
            run.replace(Rc::new(program));
        }
        self.pictures.clear();
        self.seen = self.stamps();
    }

    /// Read an app for Android. `false`: it has no interface that can be drawn.
    fn read_android(&mut self) -> bool {
        self.code.clear();
        for module in android::modules(&self.root) {
            for folder in android::code_folders(&module) {
                collect(&folder, "kt", &mut self.code);
            }
        }
        self.code.sort();
        self.code.truncate(MOST_FILES);
        self.unclear.clear();
        let files = self.code.iter();
        let files: Vec<(String, PathBuf)> = files
            .map(|path| (below(&self.root, path), path.clone()))
            .collect();
        let mut phone = Phone::read(&self.root, &files, &mut self.unclear);
        if let Engine::Android(before) = &mut self.engine {
            phone.take_over(before);
        }
        let starts = phone.start();
        phone.touch_again();
        self.engine = Engine::Android(Box::new(phone));
        self.seen = self.stamps();
        starts
    }

    fn stamps(&self) -> HashMap<PathBuf, (SystemTime, u64)> {
        let all = self.code.iter().chain(&self.styles).chain(&self.scripts);
        let stamp = |path: &PathBuf| {
            let about = fs::metadata(path).ok()?;
            Some((path.clone(), (about.modified().ok()?, about.len())))
        };
        all.filter_map(stamp).collect()
    }

    /// Read again if a file has changed. `true`: it did.
    pub fn refresh(&mut self) -> bool {
        if self.stamps() == self.seen {
            return false;
        }
        match &self.engine {
            Engine::Dioxus(_) => self.read(),
            Engine::Android(_) => {
                self.read_android();
            }
        }
        true
    }

    /// So many milliseconds have passed since the app was opened.
    pub fn set_time(&mut self, ms: u64) {
        match &mut self.engine {
            Engine::Dioxus(run) => run.clock = ms,
            Engine::Android(phone) => phone.set_time(ms),
        }
    }

    /// When something changes by itself.
    pub fn next_due(&self) -> Option<u64> {
        match &self.engine {
            Engine::Dioxus(run) => run.next_due(),
            Engine::Android(phone) => phone.next_due(),
        }
    }

    /// The page as it is now, as HTML.
    pub fn page(&mut self) -> String {
        self.is_new = false;
        let page = match &mut self.engine {
            Engine::Dioxus(run) => run.page(),
            Engine::Android(phone) => return phone.page(),
        };
        self.with_pictures(&page)
    }

    /// What the scripts of the app are to do now, as `myMap.show ["here"]`.
    pub fn calls(&mut self) -> Vec<String> {
        match &mut self.engine {
            Engine::Dioxus(run) => std::mem::take(&mut run.calls),
            Engine::Android(_) => Vec::new(),
        }
    }

    /// The user has touched things with these numbers, the innermost first.
    pub fn act(&mut self, numbers: &[usize], value: &str) {
        match &mut self.engine {
            Engine::Dioxus(run) => run.act(numbers, value),
            Engine::Android(phone) => phone.act(numbers, value),
        }
    }

    /// The phone's button to go back. `false`: the app has nothing to go back to.
    pub fn go_back(&mut self) -> bool {
        match &mut self.engine {
            Engine::Dioxus(_) => false,
            Engine::Android(phone) => phone.go_back(),
        }
    }

    /// The page needs styles now that it had no use for before.
    pub fn is_restyled(&self) -> bool {
        matches!(&self.engine, Engine::Android(phone) if phone.is_restyled())
    }

    /// All styles of the app, with its fonts and pictures in them.
    pub fn styles(&mut self) -> String {
        if let Engine::Android(phone) = &mut self.engine {
            return phone.styles();
        }
        let mut all = String::new();
        for path in &self.styles {
            if let Ok(text) = fs::read_to_string(path) {
                all.push_str(&look::with_files(&text, path, &self.home));
                all.push('\n');
            }
        }
        all
    }

    /// The scripts that the app brings for its page. Libraries are left out.
    pub fn scripts(&self) -> Vec<String> {
        if let Engine::Android(_) = &self.engine {
            return Phone::scripts();
        }
        let small = |path: &&PathBuf| {
            let is_library = path.to_string_lossy().ends_with(".min.js");
            !is_library && fs::metadata(path).is_ok_and(|about| about.len() < MOST_SCRIPT_BYTES)
        };
        let small = self.scripts.iter().filter(small);
        small
            .filter_map(|path| fs::read_to_string(path).ok())
            .collect()
    }

    /// Pictures of the project take the place of their paths.
    fn with_pictures(&mut self, page: &str) -> String {
        let mut all = String::with_capacity(page.len());
        let mut rest = page;
        while let Some(at) = rest.find(" src=\"") {
            let (before, after) = rest.split_at(at + 6);
            all.push_str(before);
            let end = after.find('"').unwrap_or(after.len());
            let path = &after[..end];
            let found = self.pictures.entry(path.to_owned()).or_insert_with(|| {
                look::find(path, &self.home, &self.home).and_then(|file| look::as_data(&file))
            });
            all.push_str(found.as_deref().unwrap_or(path));
            rest = &after[end..];
        }
        all.push_str(rest);
        all
    }

    /// The functions that draw `places` (`src/menu.rs:42`), those that draw the most first.
    pub fn code_of(&self, places: &[String]) -> Vec<Piece> {
        let places = places.iter().filter_map(|place| {
            let (path, line) = place.rsplit_once(':')?;
            Some((path, line.parse().ok()?))
        });
        let functions = seen::functions(places, |path, line| match &self.engine {
            Engine::Dioxus(run) => {
                let function = run.program().at(path, line)?;
                Some((function.name.clone(), function.place.line, function.end))
            }
            Engine::Android(phone) => {
                let function = phone.run.program.at(path, line)?;
                Some((function.name.clone(), function.line, function.end))
            }
        });
        let mut texts: HashMap<String, String> = HashMap::new();
        let mut code = Vec::new();
        for (path, (name, from, to)) in functions {
            let text = texts
                .entry(path.clone())
                .or_insert_with(|| fs::read_to_string(self.root.join(&path)).unwrap_or_default());
            code.push(Piece {
                name: name.to_string(),
                from,
                to,
                text: seen::lines(text, from, to),
                path,
            });
        }
        code
    }

    pub fn missing(&self) -> Vec<(String, usize)> {
        let missing = match &self.engine {
            Engine::Dioxus(run) => &run.missing,
            Engine::Android(phone) => &phone.run.missing,
        };
        let mut all: Vec<_> = missing.iter().map(|(what, n)| (what.clone(), *n)).collect();
        all.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
        all
    }
}

fn below(root: &Path, path: &Path) -> String {
    let short = path.strip_prefix(root).unwrap_or(path);
    short.to_string_lossy().into_owned()
}

fn is_skipped(path: &Path) -> bool {
    let name = path.file_name().map(|name| name.to_string_lossy());
    name.is_none_or(|name| name.starts_with('.') || SKIPPED.contains(&&*name))
}

/// All files with the ending `kind` below `dir`.
fn collect(dir: &Path, kind: &str, all: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for path in entries.flatten().map(|entry| entry.path()) {
        let is_dir = fs::symlink_metadata(&path).is_ok_and(|about| about.is_dir());
        if is_dir && !is_skipped(&path) && all.len() < MOST_FILES {
            collect(&path, kind, all);
        } else if path.extension().is_some_and(|ending| ending == kind) {
            all.push(path);
        }
    }
}

/// The folders with a `Cargo.toml`, the first levels of the project only.
fn crates(dir: &Path, deep: usize, all: &mut Vec<PathBuf>) {
    if dir.join("Cargo.toml").is_file() {
        all.push(dir.to_path_buf());
    }
    if deep == 0 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut below: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    below.sort();
    for path in below {
        if path.is_dir() && !is_skipped(&path) {
            crates(&path, deep - 1, all);
        }
    }
}

/// The names of what a crate is built from.
fn needs(home: &Path) -> Vec<String> {
    let text = fs::read_to_string(home.join("Cargo.toml")).unwrap_or_default();
    let mut inside = false;
    let mut all = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            inside = line.contains("dependencies");
            // `[dependencies.name]`
            if let Some((_, name)) = line.trim_end_matches(']').split_once("dependencies.") {
                all.push(name.to_owned());
            }
        } else if inside {
            let name = line.split(['=', '.', ' ']).next().unwrap_or("");
            if !name.is_empty() && !name.starts_with('#') {
                all.push(name.trim_matches('"').to_owned());
            }
        }
    }
    all
}

/// The crate with the interface.
fn find_home(root: &Path) -> Option<PathBuf> {
    let mut all = Vec::new();
    crates(root, 4, &mut all);
    let uses_dioxus = |home: &PathBuf| needs(home).iter().any(|name| name == "dioxus");
    let homes: Vec<PathBuf> = all.into_iter().filter(uses_dioxus).collect();
    let starts = |home: &&PathBuf| {
        let mut code = Vec::new();
        collect(&home.join("src"), "rs", &mut code);
        code.iter().any(|path| {
            fs::read_to_string(path)
                .is_ok_and(|text| text.contains("launch(") || text.contains("LaunchBuilder"))
        })
    };
    homes.iter().find(starts).or(homes.first()).cloned()
}

/// The crate with the interface and those of the project that it needs.
fn parts_of(root: &Path, home: &Path) -> Vec<PathBuf> {
    let mut all = Vec::new();
    crates(root, 4, &mut all);
    let needed = needs(home);
    all.retain(|path| {
        let text = fs::read_to_string(path.join("Cargo.toml")).unwrap_or_default();
        let name = text.lines().find_map(|line| {
            let value = line.trim().strip_prefix("name")?.trim().strip_prefix('=')?;
            Some(value.trim().trim_matches('"').to_owned())
        });
        path == home || name.is_some_and(|name| needed.contains(&name))
    });
    all
}
