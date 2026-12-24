//! Finds the website or web app of a project, and how its own server is started.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

/// A website, or an app that runs in a browser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Site {
    /// Its folder below the project, or empty.
    pub folder: String,
    pub way: Way,
}

/// How a browser gets to see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Way {
    /// Pages that are complete as they are.
    Files,
    /// A script of `package.json`, and what it has to be told so that it takes Mesa's port.
    Node {
        script: String,
        tells: String,
    },
    /// Vite without a script that starts it.
    Vite,
    Django,
    /// The file with the app, for these three.
    Flask(String),
    Fast(String),
    Streamlit(String),
    Laravel,
    Php,
    Jekyll,
    Hugo,
    Trunk,
    Dioxus,
}

impl Way {
    /// Whether the page changes by itself when a file is saved. For all others Mesa loads it
    /// again.
    pub fn follows_files(&self) -> bool {
        !matches!(
            self,
            Self::Files | Self::Django | Self::Flask(_) | Self::Fast(_) | Self::Laravel | Self::Php
        )
    }

    /// The same for `guest/site.sh`: which way, the file or script, and what it has to be told.
    pub fn settings(&self) -> [(&'static str, &str); 3] {
        let (way, file, tells) = match self {
            Self::Files => ("files", "", ""),
            Self::Node { script, tells } => ("node", script.as_str(), tells.as_str()),
            Self::Vite => ("vite", "", VITE),
            Self::Django => ("django", "", ""),
            Self::Flask(file) => ("flask", file.as_str(), ""),
            Self::Fast(file) => ("fast", file.as_str(), ""),
            Self::Streamlit(file) => ("streamlit", file.as_str(), ""),
            Self::Laravel => ("laravel", "", ""),
            Self::Php => ("php", "", ""),
            Self::Jekyll => ("jekyll", "", ""),
            Self::Hugo => ("hugo", "", ""),
            Self::Trunk => ("trunk", "", ""),
            Self::Dioxus => ("dioxus", "", ""),
        };
        [("WAY", way), ("FILE", file), ("TELLS", tells)]
    }
}

/// Tools that show a site while it is written, as the scripts of projects call them. After it:
/// their words for "listen only on this phone, at this port". Those without any read `PORT`.
const TOOLS: [(&str, &str); 27] = [
    ("astro", VITE),
    ("nuxt", VITE),
    ("nuxi", VITE),
    ("next", "--hostname 127.0.0.1 --port $PORT"),
    ("vitepress", VITE),
    ("vuepress", VITE),
    ("vite", VITE),
    ("vp", VITE),
    ("react-router", VITE),
    ("remix", VITE),
    ("vinxi", VITE),
    ("rsbuild", VITE),
    ("rspack", VITE),
    ("ng", VITE),
    ("vue-cli-service", VITE),
    ("webpack", VITE),
    ("webpack-dev-server", VITE),
    ("parcel", VITE),
    ("gatsby", VITE),
    ("docusaurus", "--host 127.0.0.1 --port $PORT --no-open"),
    ("eleventy", "--port $PORT"),
    ("quasar", "--hostname 127.0.0.1 --port $PORT"),
    ("expo", "--localhost --port $PORT --web"),
    ("live-server", "--host=127.0.0.1 --port=$PORT --no-browser"),
    ("http-server", "-a 127.0.0.1 -p $PORT"),
    ("react-scripts", ""),
    ("serve", "-l tcp://127.0.0.1:$PORT"),
];
const VITE: &str = "--host 127.0.0.1 --port $PORT";
/// Scripts that show a site while it is written, the usual names first.
const SCRIPTS: [&str; 10] = [
    "dev",
    "start",
    "serve",
    "develop",
    "dev:web",
    "web",
    "start:web",
    "dev:client",
    "dev:frontend",
    "docs:dev",
];
/// Node's version for all who do not ask for another one.
const NODE: u32 = 24;
const DEEPEST: usize = 4;
const SKIPPED: [&str; 12] = [
    "node_modules",
    "target",
    "build",
    "dist",
    "out",
    "vendor",
    "test",
    "tests",
    "__tests__",
    "e2e",
    "fixtures",
    "templates",
];

impl Site {
    /// The first number of the version of Node that the site needs.
    pub fn node(&self, root: &Path) -> u32 {
        let first = |text: &str| {
            let text = text.trim_start_matches(|c: char| !c.is_ascii_digit());
            let end = text.find(|c: char| !c.is_ascii_digit());
            text[..end.unwrap_or(text.len())].parse::<u32>().ok()
        };
        let folders = [root.join(&self.folder), root.to_path_buf()];
        let named = folders.iter().find_map(|dir| {
            let files = [".nvmrc", ".node-version"].iter();
            let mut texts = files.filter_map(|name| fs::read_to_string(dir.join(name)).ok());
            texts.find_map(|text| first(&text))
        });
        // "At least 26", but not "20 or 22".
        let least = folders.iter().find_map(|dir| {
            let package = fs::read_to_string(dir.join("package.json")).ok()?;
            let package: Value = serde_json::from_str(&package).ok()?;
            let words = package["engines"]["node"].as_str()?;
            first(words).filter(|least| *least > NODE && !words.contains("||"))
        });
        // Older ones than 16 do not exist for all ARM computers.
        least
            .or(named)
            .filter(|version| (16..90).contains(version))
            .unwrap_or(NODE)
    }

    /// The site that a project is about. `None`: it has none.
    pub fn find(root: &Path) -> Option<Self> {
        let mut all = Vec::new();
        look(root, root, 0, &mut all);
        // Of several the first one.
        let best = all.iter().map(|(worth, _)| *worth).max()?;
        all.into_iter()
            .find(|(worth, _)| *worth == best)
            .map(|(_, site)| site)
    }
}

fn look(root: &Path, dir: &Path, deep: usize, all: &mut Vec<(i32, Site)>) {
    if let Some((worth, way)) = way_of(dir) {
        let folder = dir
            .strip_prefix(root)
            .unwrap_or(dir)
            .to_string_lossy()
            .into_owned();
        all.push((worth - deep as i32 + liking(&folder), Site { folder, way }));
    }
    if deep == DEEPEST {
        return;
    }
    let entries = fs::read_dir(dir).into_iter().flatten().flatten();
    let mut below: Vec<PathBuf> = entries.map(|entry| entry.path()).collect();
    below.sort();
    for path in below {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let is_skipped = name.starts_with('.') || SKIPPED.contains(&&*name);
        if !is_skipped && fs::symlink_metadata(&path).is_ok_and(|about| about.is_dir()) {
            look(root, &path, deep + 1, all);
        }
    }
}

/// What the name of a folder says about it.
fn liking(folder: &str) -> i32 {
    let parts = folder.split(['/', '-', '_']);
    let likes = |names: &[&str]| parts.clone().any(|part| names.contains(&part));
    let side = [
        "docs",
        "doc",
        "examples",
        "example",
        "samples",
        "demo",
        "demos",
        "playground",
        "storybook",
        "benchmarks",
        "tools",
        "scripts",
    ];
    let main = [
        "web", "www", "website", "site", "frontend", "client", "webapp", "app",
    ];
    i32::from(likes(&main)) * 2 - i32::from(likes(&side)) * 6
}

/// How a folder is shown, and how sure that is.
fn way_of(dir: &Path) -> Option<(i32, Way)> {
    let has = |name: &str| dir.join(name).is_file();
    let text = |name: &str| fs::read_to_string(dir.join(name)).unwrap_or_default();
    let page = text("index.html");
    if has("Trunk.toml") || page.contains("data-trunk") {
        return Some((20, Way::Trunk));
    }
    if has("Dioxus.toml") {
        return Some((14, Way::Dioxus));
    }
    if has("artisan") {
        return Some((20, Way::Laravel));
    }
    if has("manage.py") {
        return Some((20, Way::Django));
    }
    let settings = ["hugo.toml", "hugo.yaml", "hugo.yml", "config.toml"];
    let settings = settings.map(text).concat().to_lowercase();
    let is_hugo = settings.contains("baseurl") && dir.join("content").is_dir();
    if let Some(found) = node(&text("package.json")) {
        // Hugo's sites often have scripts, too, that only start Hugo.
        if !is_hugo || found.0 > 18 {
            return Some(found);
        }
    }
    if is_hugo {
        return Some((18, Way::Hugo));
    }
    if !page.is_empty()
        && ["ts", "js", "mts", "mjs"]
            .iter()
            .any(|end| has(&format!("vite.config.{end}")))
    {
        return Some((16, Way::Vite));
    }
    if let Some(found) = python(dir) {
        return Some(found);
    }
    if has("_config.yml") && text("Gemfile").contains("jekyll") {
        return Some((18, Way::Jekyll));
    }
    if has("index.php") {
        return Some((8, Way::Php));
    }
    // The page of a tool names its code, which a browser can't read by itself.
    let needs_tool = [".tsx\"", ".ts\"", ".jsx\"", "%PUBLIC_URL%", "flutter"];
    let is_complete = !page.is_empty() && !needs_tool.iter().any(|sign| page.contains(sign));
    is_complete.then_some((6, Way::Files))
}

fn node(package: &str) -> Option<(i32, Way)> {
    let package: Value = serde_json::from_str(package).ok()?;
    let found = SCRIPTS.iter().filter_map(|name| {
        let script = package["scripts"][name].as_str()?;
        let (worth, tells) = serves(script)?;
        let way = Way::Node {
            script: (*name).to_owned(),
            tells: tells.to_owned(),
        };
        Some((worth, way))
    });
    // Of several the first one.
    let (worth, way) = found.reduce(|one, next| if next.0 > one.0 { next } else { one })?;
    let is_desktop = !package["devDependencies"]["electron"].is_null();
    Some((worth - i32::from(is_desktop) * 4, way))
}

/// Whether a script shows a site, how sure that is, and how it is told the port.
fn serves(script: &str) -> Option<(i32, &'static str)> {
    let words: Vec<&str> = script.split_whitespace().collect();
    // Only the last command of a row hears words that are added at the end.
    let last = words
        .iter()
        .rposition(|word| matches!(*word, "&&" | "||" | ";" | "&" | "|"));
    let last = &words[last.map_or(0, |at| at + 1)..];
    let is_setting = |word: &&&str| {
        word.contains('=') || matches!(**word, "cross-env" | "npx" | "bunx" | "dotenv" | "--")
    };
    let mut command = last.iter().skip_while(is_setting).copied();
    let (first, second) = (command.next()?, command.next().unwrap_or(""));
    // `vite build` makes files and ends.
    let ends = [
        "build", "preview", "test", "lint", "generate", "check", "watch",
    ];
    if let Some((_, tells)) = TOOLS.iter().find(|(name, _)| *name == first) {
        return (!ends.contains(&second)).then_some((20, tells));
    }
    // A server of its own, or a tool that starts others.
    let rows = [
        "turbo",
        "nx",
        "lerna",
        "concurrently",
        "run-p",
        "npm-run-all",
        "npm",
        "pnpm",
        "yarn",
        "bun",
    ];
    if rows.contains(&first) {
        return Some((9, ""));
    }
    let servers = [
        "node",
        "nodemon",
        "tsx",
        "ts-node",
        "ts-node-dev",
        "deno",
        "gulp",
        "browser-sync",
    ];
    servers.contains(&first).then_some((8, ""))
}

fn python(dir: &Path) -> Option<(i32, Way)> {
    let lists = ["requirements.txt", "pyproject.toml", "Pipfile"];
    let needs = lists.map(|name| fs::read_to_string(dir.join(name)).unwrap_or_default());
    let needs = needs.concat().to_lowercase();
    let files = [
        "app.py",
        "main.py",
        "wsgi.py",
        "streamlit_app.py",
        "server.py",
        "Home.py",
    ];
    let mut code = files
        .iter()
        .filter_map(|name| Some((*name, fs::read_to_string(dir.join(name)).ok()?)));
    let (name, text) = code.next()?;
    let file = name.to_owned();
    let uses = |package: &str| {
        text.contains(&format!("import {package}")) || text.contains(&format!("from {package}"))
    };
    let is_needed = |package: &str| needs.is_empty() || needs.contains(package);
    if uses("streamlit") && is_needed("streamlit") {
        return Some((18, Way::Streamlit(file)));
    }
    if uses("fastapi") {
        return Some((12, Way::Fast(file)));
    }
    uses("flask").then_some((16, Way::Flask(file)))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Project(PathBuf);

    impl Drop for Project {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    impl Project {
        fn new(name: &str, files: &[(&str, &str)]) -> Self {
            let name = format!("mesa-site-{name}-{}", std::process::id());
            let project = Self(std::env::temp_dir().join(name));
            for (path, text) in files {
                let path = project.0.join(path);
                fs::create_dir_all(path.parent().expect("a folder")).expect("folders");
                fs::write(path, text).expect("a file");
            }
            project
        }
    }

    fn found(name: &str, files: &[(&str, &str)]) -> Option<Site> {
        Site::find(&Project::new(name, files).0)
    }

    #[test]
    fn scripts_say_which_tool_they_start() {
        for (script, tells) in [
            ("vite", Some(VITE)),
            ("next dev", Some("--hostname 127.0.0.1 --port $PORT")),
            (
                "cross-env NODE_ENV=development vite --port 3000",
                Some(VITE),
            ),
            ("npm run make && astro dev", Some(VITE)),
            ("PORT=3001 react-scripts start", Some("")),
            ("turbo run dev", Some("")),
            ("node server.js", Some("")),
            ("vite build", None),
            ("astro dev && echo done", None),
            ("tsc -w", None),
            ("", None),
        ] {
            assert_eq!(serves(script).map(|(_, tells)| tells), tells, "{script}");
        }
    }

    #[test]
    fn the_site_itself_comes_before_its_documents() {
        let package = |script: &str| format!("{{\"scripts\": {{\"dev\": \"{script}\"}}}}");
        let (all, vite, docs) = (
            package("turbo dev"),
            package("vite"),
            package("vitepress dev"),
        );
        let site = found(
            "many",
            &[
                ("package.json", &all),
                ("apps/docs/package.json", &docs),
                ("apps/web/package.json", &vite),
                ("node_modules/x/package.json", &vite),
            ],
        );
        let way = Way::Node {
            script: "dev".to_owned(),
            tells: VITE.to_owned(),
        };
        assert_eq!(
            site,
            Some(Site {
                folder: "apps/web".to_owned(),
                way
            })
        );
    }

    #[test]
    fn a_site_gets_the_node_that_it_asks_for() {
        let version = |name: &str, files: &[(&str, &str)]| {
            let project = Project::new(name, files);
            Site {
                folder: "web".to_owned(),
                way: Way::Vite,
            }
            .node(&project.0)
        };
        assert_eq!(version("n0", &[("web/package.json", "{}")]), 24);
        assert_eq!(
            version(
                "n1",
                &[(".nvmrc", "v20.11.0\n"), ("web/package.json", "{}")]
            ),
            20
        );
        assert_eq!(version("n2", &[(".nvmrc", "lts/*")]), 24);
        let engines = |words: &str| format!("{{\"engines\": {{\"node\": \"{words}\"}}}}");
        assert_eq!(version("n3", &[("web/package.json", &engines(">=26"))]), 26);
        assert_eq!(
            version("n4", &[("package.json", &engines("^20 || >=22"))]),
            24
        );
    }

    #[test]
    fn sites_without_node_are_known_too() {
        let way = |name, files: &[(&str, &str)]| found(name, files).map(|site| site.way);
        assert_eq!(
            way("page", &[("index.html", "<h1>Hi</h1>")]),
            Some(Way::Files)
        );
        assert_eq!(
            way("tool", &[("index.html", "<script src=\"/src/main.tsx\">")]),
            None
        );
        assert_eq!(
            way("django", &[("manage.py", ""), ("index.html", "x")]),
            Some(Way::Django)
        );
        let flask = [
            ("requirements.txt", "Flask==3"),
            ("app.py", "from flask import Flask"),
        ];
        assert_eq!(way("flask", &flask), Some(Way::Flask("app.py".to_owned())));
        let script = "{\"scripts\": {\"serve\": \"npm run hugo\"}}";
        let hugo = [
            ("hugo.toml", "baseURL = 'x'"),
            ("content/_index.md", ""),
            ("package.json", script),
        ];
        assert_eq!(way("hugo", &hugo), Some(Way::Hugo));
        let jekyll = [("_config.yml", ""), ("Gemfile", "gem 'jekyll'")];
        assert_eq!(way("jekyll", &jekyll), Some(Way::Jekyll));
        assert_eq!(
            way(
                "vite",
                &[("index.html", "/src/a.ts\""), ("vite.config.ts", "")]
            ),
            Some(Way::Vite)
        );
        assert_eq!(way("none", &[("src/main.rs", "")]), None);
    }
}
