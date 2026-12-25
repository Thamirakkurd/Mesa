//! Reads from a project how its Android app is built: which Gradle, which Java, which parts in
//! Rust. A project often says it only to GitHub, so its workflows are read, too, and where they
//! do more than that, Mesa does all of it.

use std::fs;
use std::path::{Path, PathBuf};

use mesa_draw::AndroidApp;

use super::recipe::Recipe;
use super::{game, TOOLS};

/// Everything that a build has to know.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Plan {
    /// It is made with Godot. Of the words below only the folder, the name and the icon count.
    pub is_game: bool,
    /// What the project does on GitHub, if the app needs more than `build.sh` can do. The words
    /// below for Gradle and Rust are of no use then.
    pub recipe: Option<Recipe>,
    /// The folder of the whole build below the project, or empty.
    pub home: String,
    /// The part that makes the app, as Gradle names it: `:app`.
    pub module: String,
    pub name: String,
    pub icon: String,
    pub gradle: String,
    pub java: u8,
    /// Folders of its Rust parts, seen from `home`.
    pub rust: Vec<String>,
    pub min_sdk: u32,
}

pub enum Buildable {
    Yes(Box<Plan>),
    /// There is an app, but something stands in the way.
    No {
        name: String,
        why: String,
    },
    NoApp,
}

/// How long the name of an app may be below its icon.
const SHORT: usize = 10;
/// Android's libraries exist from this version on.
const OLDEST_SDK: u32 = 21;
const JAVA: [u8; 2] = [17, 21];

impl Plan {
    /// "TerraSync Test": a launcher cuts off long names, and the end is what matters here.
    pub fn test_name(&self) -> String {
        let mut short = String::new();
        for word in self.name.split_whitespace() {
            if !short.is_empty() && short.chars().count() + word.chars().count() >= SHORT {
                break;
            }
            if !short.is_empty() {
                short.push(' ');
            }
            short.push_str(word);
        }
        format!("{short} Test")
    }

    /// So many megabytes of tools are not in Ubuntu yet. Measured with a small and a large app.
    pub fn missing_mb(&self, rootfs: &Path) -> u32 {
        if self.is_game {
            return game::missing_mb(rootfs);
        }
        let tools = &TOOLS[1..];
        let mut needed = vec![
            (format!("usr/lib/jvm/java-{}-openjdk-arm64", self.java), 300),
            (format!("{tools}/sdk/platforms"), 320),
            (format!("{tools}/gradle-home/caches"), 850),
        ];
        // Each release of Ubuntu has it under another name.
        let qemu = ["usr/bin/qemu-x86_64", "usr/bin/qemu-x86_64-static"];
        if !qemu.iter().any(|name| rootfs.join(name).exists()) {
            needed.push((qemu[0].to_owned(), 180));
        }
        let wants = self.recipe.as_ref().map(Recipe::wants);
        // What other people have made for recipes, and the tools that it brings.
        if self
            .recipe
            .as_ref()
            .is_some_and(|recipe| !recipe.file().is_empty())
        {
            needed.push((format!("{tools}/actions"), 600));
        }
        if let Some(wants) = &wants {
            needed.push(("usr/bin/gawk".to_owned(), 500));
            needed.push((format!("{tools}/node"), 210));
            needed.push((format!("{tools}/sdk/cmdline-tools"), 160));
            if wants.contains("ndk") {
                needed.push((format!("{tools}/ndk-r31/ready"), 2080));
            }
            if wants.contains("rust") {
                needed.push((format!("{tools}/home/.cargo/bin/rustup"), 1800));
            }
        }
        if wants.is_none_or(|wants| wants.contains("gradle")) {
            needed.push((format!("{tools}/gradle-{}", self.gradle), 150));
        }
        if self.recipe.is_none() && !self.rust.is_empty() {
            needed.push(("usr/bin/clang".to_owned(), 300));
            needed.push(("root/.cargo/bin/rustup".to_owned(), 720));
            needed.push((format!("{tools}/ndk/ready"), 90));
        }
        let missing = needed
            .iter()
            .filter(|(path, _)| !rootfs.join(path).exists());
        missing.map(|(_, size)| size).sum()
    }

    pub fn read(root: &Path) -> Buildable {
        if let Some(plan) = game::read(root, folder_name(root)) {
            return Buildable::Yes(Box::new(plan));
        }
        let recipe = Recipe::find(root);
        let app = AndroidApp::read(root);
        let home = app.as_ref().and_then(|app| home_of(root, &app.module));
        let (Some(app), Some(home)) = (app, home) else {
            // Its Android part may only come to be while it is built.
            return recipe.map_or(Buildable::NoApp, |recipe| {
                Buildable::Yes(Box::new(Plan {
                    recipe: Some(recipe),
                    name: folder_name(root),
                    gradle: gradle_version(root, root, ""),
                    java: JAVA[0],
                    ..Plan::default()
                }))
            });
        };
        let name = match app.name.trim() {
            // The words of Gradle for "it is only known while building".
            name if name.is_empty() || name.contains("${") => folder_name(root),
            name => name.to_owned(),
        };
        let files = BuildFiles::read(&home, &app.module);
        let module = app.module.strip_prefix(&home).unwrap_or(Path::new(""));
        let module = format!(":{}", module.to_string_lossy().replace('/', ":"));
        let relative = home.strip_prefix(root).unwrap_or(Path::new(""));
        let mut plan = Plan {
            is_game: false,
            recipe: recipe.filter(|recipe| files.has_cpp() || !recipe.is_plain(root)),
            home: relative.to_string_lossy().into_owned(),
            module,
            name,
            icon: app.icon.unwrap_or_default(),
            gradle: gradle_version(root, &home, &files.text),
            java: java_version(&home, &files.text),
            rust: rust_parts(root, &home, &app.module),
            min_sdk: min_sdk(&files.text),
        };
        if files.has_cpp() && plan.recipe.is_none() {
            if !plan.rust.is_empty() {
                let why = "This app has parts in C++ and in Rust. To build both, Mesa needs a \
                           recipe for GitHub in the project. The AI can write one.";
                return Buildable::No {
                    name: plan.name,
                    why: why.to_owned(),
                };
            }
            let command = format!("gradle {}:assembleDebug", plan.module);
            plan.recipe = Some(Recipe::of_command(&command, &plan.home));
        }
        if let Some(recipe) = &mut plan.recipe {
            recipe.has_cpp = files.has_cpp();
        }
        Buildable::Yes(Box::new(plan))
    }
}

/// What a project is called when its app does not say it.
fn folder_name(root: &Path) -> String {
    let name = root.file_name().unwrap_or_default().to_string_lossy();
    let mut letters = name.chars();
    let first = letters.next().map(|first| first.to_uppercase().to_string());
    first.unwrap_or_default() + letters.as_str()
}

/// How much memory each Java may take, when so many bytes are free. Two of them run at the same
/// time, and Android ends apps that take too much.
pub fn heap_mb(free: u64) -> u64 {
    ((free >> 20) / 4).clamp(768, 2048)
}

/// How many programs may work at the same time: one for each part of the processor, but each of
/// them may need more than a gigabyte.
pub fn hands(free: u64) -> usize {
    let parts = std::thread::available_parallelism().map_or(4, usize::from);
    parts.min((free >> 30) as usize).clamp(2, 8)
}

/// The folder with the settings of Gradle, on the way from the app up to the project.
fn home_of(root: &Path, module: &Path) -> Option<PathBuf> {
    let above = module.ancestors().take_while(|dir| dir.starts_with(root));
    let is_home = |dir: &&Path| {
        ["settings.gradle.kts", "settings.gradle"]
            .iter()
            .any(|name| dir.join(name).is_file())
    };
    above.into_iter().find(is_home).map(Path::to_path_buf)
}

/// What Gradle reads.
struct BuildFiles {
    text: String,
}

impl BuildFiles {
    fn read(home: &Path, module: &Path) -> Self {
        let one = |path: PathBuf| fs::read_to_string(path).unwrap_or_default();
        let both = |dir: &Path| one(dir.join("build.gradle.kts")) + &one(dir.join("build.gradle"));
        let versions = one(home.join("gradle/libs.versions.toml"));
        let text = [both(module), both(home), versions].join("\n");
        Self { text }
    }

    fn has_cpp(&self) -> bool {
        self.text.contains("externalNativeBuild")
    }
}

/// `8.9` out of `…gradle-8.9-bin.zip` and such.
fn version_after<'a>(text: &'a str, words: &str) -> Option<&'a str> {
    let at = text.find(words)? + words.len();
    let rest = text[at..].trim_start_matches([' ', '=', ':', '"', '\'', '(']);
    let end = rest.find(|c: char| !(c.is_ascii_digit() || c == '.'));
    let version = rest[..end.unwrap_or(rest.len())].trim_end_matches('.');
    (version.contains('.') && version.len() < 12).then_some(version)
}

fn numbers(version: &str) -> (u32, u32) {
    let mut parts = version.split('.').map(|part| part.parse().unwrap_or(0));
    (parts.next().unwrap_or(0), parts.next().unwrap_or(0))
}

/// The version that the project names, or the one that fits its Android plugin.
fn gradle_version(root: &Path, home: &Path, build: &str) -> String {
    let wrapper = home.join("gradle/wrapper/gradle-wrapper.properties");
    let wrapper = fs::read_to_string(wrapper).unwrap_or_default();
    if let Some(version) = version_after(&wrapper, "/gradle-") {
        return version.to_owned();
    }
    let flows = fs::read_dir(root.join(".github/workflows"));
    let mut flows: Vec<PathBuf> = flows
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .collect();
    flows.sort();
    let mut texts = flows
        .iter()
        .filter_map(|path| fs::read_to_string(path).ok());
    if let Some(version) = texts.find_map(|text| {
        let version = version_after(&text, "gradle-version:")?;
        Some(version.to_owned())
    }) {
        return version;
    }
    let plugin = plugin_version(build).map_or((0, 0), |version| numbers(&version));
    let fits = match plugin {
        (7, 0..=2) => "7.6.4",
        (7, _) | (8, 0..=1) => "8.0.2",
        (8, 2..=5) => "8.9",
        (8, 6..=8) => "8.10.2",
        (8, _) => "8.13",
        (9, 0) => "9.1.0",
        (9, _) => "9.9.1",
        _ => "8.13",
    };
    fits.to_owned()
}

/// The version of Android's plugin for Gradle, however a project writes it down.
fn plugin_version(build: &str) -> Option<String> {
    let direct = build.lines().find_map(|line| {
        if line.contains("com.android.application") && line.contains("version") {
            return version_after(line, "version");
        }
        version_after(line, "com.android.tools.build:gradle:")
    });
    // A list of versions: `android-application = { id = "…", version.ref = "agp" }`.
    let listed = || {
        let line = build.lines().find(|line| {
            line.contains("com.android.application") && line.contains("version.ref")
        })?;
        let name = line.split("version.ref").nth(1)?.split('"').nth(1)?;
        let is_it = |line: &&str| {
            let known = line.split('=').next().unwrap_or("").trim();
            known == name
        };
        version_after(build.lines().find(is_it)?, name)
    };
    direct.or_else(listed).map(str::to_owned)
}

/// 17 does for almost all. Some ask for a newer one.
fn java_version(home: &Path, build: &str) -> u8 {
    let daemon = home.join("gradle/gradle-daemon-jvm.properties");
    let daemon = fs::read_to_string(daemon).unwrap_or_default();
    let asks = |version: u8| {
        let words = [
            format!("VERSION_{version}"),
            format!("JVM_{version}"),
            format!("jvmToolchain({version})"),
            format!("JavaLanguageVersion.of({version})"),
        ];
        words.iter().any(|word| build.contains(word.as_str()))
            || daemon.contains(&format!("toolchainVersion={version}"))
    };
    let newest = JAVA.into_iter().rev().find(|version| asks(*version));
    newest.unwrap_or(JAVA[0])
}

fn min_sdk(build: &str) -> u32 {
    let named = build.split("minSdk").skip(1).find_map(|rest| {
        let rest = rest.strip_prefix("Version").unwrap_or(rest);
        let rest = rest.trim_start_matches([' ', '=', '(', '"']);
        let end = rest.find(|c: char| !c.is_ascii_digit());
        rest[..end.unwrap_or(rest.len())].parse().ok()
    });
    named.unwrap_or(OLDEST_SDK).max(OLDEST_SDK)
}

/// The crates that the app loads as a library. Others, such as tools, are not built.
fn rust_parts(root: &Path, home: &Path, module: &Path) -> Vec<String> {
    let mut loaded = Vec::new();
    look_in(&module.join("src/main"), 12, &mut |path| {
        let is_code = path
            .extension()
            .is_some_and(|end| end == "kt" || end == "java");
        let text = is_code.then(|| fs::read_to_string(path).ok()).flatten();
        for call in text
            .iter()
            .flat_map(|text| text.split("loadLibrary(").skip(1))
        {
            loaded.extend(call.split('"').nth(1).map(str::to_owned));
        }
    });
    let mut parts = Vec::new();
    look_in(root, 4, &mut |path| {
        if path.file_name().is_none_or(|name| name != "Cargo.toml") {
            return;
        }
        let text = fs::read_to_string(path).unwrap_or_default();
        if !text.contains("cdylib") {
            return;
        }
        let name = |part: &str| {
            let words = text.split(part).nth(1)?;
            let words = words.split("\n[").next()?;
            let line = words
                .lines()
                .find(|line| line.trim_start().starts_with("name"))?;
            line.split('"').nth(1).map(|name| name.replace('-', "_"))
        };
        let made = name("[lib]").or_else(|| name("[package]"));
        if made.is_some_and(|name| loaded.contains(&name)) {
            let folder = path.parent().unwrap_or(root);
            parts.extend(seen_from(home, folder));
        }
    });
    parts.sort();
    parts
}

/// The way from one folder to another that is below it or beside it.
fn seen_from(home: &Path, folder: &Path) -> Option<String> {
    let mut up = String::new();
    for above in home.ancestors() {
        if let Ok(rest) = folder.strip_prefix(above) {
            return Some(up + &rest.to_string_lossy());
        }
        up.push_str("../");
    }
    None
}

fn look_in(dir: &Path, deep: usize, each: &mut dyn FnMut(&Path)) {
    let entries = fs::read_dir(dir).into_iter().flatten().flatten();
    for entry in entries {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_file() {
            each(&path);
        } else if kind.is_dir() && deep > 0 {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let skipped = name.starts_with('.')
                || matches!(
                    &*name,
                    "target" | "build" | "node_modules" | "res" | "assets"
                );
            if !skipped {
                look_in(&path, deep - 1, each);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("a folder");
        for (name, text) in files {
            let path = dir.path().join(name);
            fs::create_dir_all(path.parent().expect("a folder")).expect("folders");
            fs::write(path, text).expect("a file");
        }
        dir
    }

    const MANIFEST: &str = r#"<manifest><application android:label="Star Map Pro"><activity
        android:name=".Main"><intent-filter><category
        android:name="android.intent.category.LAUNCHER"/></intent-filter></activity>
        </application></manifest>"#;
    const LOADS: &str = "init { System.loadLibrary(\"star_core\") }";
    const CRATE: &str = "[package]\nname = \"star-core\"\n[lib]\ncrate-type = [\"cdylib\"]\n";

    fn plan(dir: &tempfile::TempDir) -> Plan {
        match Plan::read(dir.path()) {
            Buildable::Yes(plan) => *plan,
            Buildable::No { why, .. } => panic!("{why}"),
            Buildable::NoApp => panic!("no app"),
        }
    }

    #[test]
    fn an_app_with_a_rust_part_and_no_wrapper() {
        let build = "android { defaultConfig { \n minSdk = 26\n } }";
        let dir = project(&[
            ("settings.gradle.kts", ""),
            ("app/build.gradle.kts", build),
            ("app/src/main/AndroidManifest.xml", MANIFEST),
            ("app/src/main/java/Core.kt", LOADS),
            ("rust/star-core/Cargo.toml", CRATE),
            ("tools/Cargo.toml", "[package]\nname = \"tools\"\n"),
            (
                ".github/workflows/build.yml",
                "  with:\n    gradle-version: '9.9.1'\n",
            ),
        ]);
        let plan = plan(&dir);
        assert_eq!(plan.gradle, "9.9.1");
        assert_eq!((plan.java, plan.min_sdk), (17, 26));
        assert_eq!((&*plan.home, &*plan.module), ("", ":app"));
        assert_eq!(plan.rust, ["rust/star-core"]);
        assert_eq!(plan.test_name(), "Star Map Test");
    }

    #[test]
    fn an_app_in_a_folder_of_a_larger_project() {
        let wrapper =
            "distributionUrl=https\\://services.gradle.org/distributions/gradle-8.4-bin.zip";
        let dir = project(&[
            ("phone/settings.gradle", ""),
            ("phone/gradle/wrapper/gradle-wrapper.properties", wrapper),
            (
                "phone/ui/app/build.gradle",
                "minSdkVersion 19\nJavaVersion.VERSION_21",
            ),
            ("phone/ui/app/src/main/AndroidManifest.xml", MANIFEST),
            ("phone/ui/app/src/main/java/Core.java", LOADS),
            ("core/Cargo.toml", CRATE),
        ]);
        let plan = plan(&dir);
        assert_eq!((&*plan.home, &*plan.module), ("phone", ":ui:app"));
        assert_eq!((&*plan.gradle, plan.java, plan.min_sdk), ("8.4", 21, 21));
        assert_eq!(plan.rust, ["../core"]);
    }

    #[test]
    fn gradle_follows_the_android_plugin() {
        let none = tempfile::tempdir().expect("a folder");
        let fits = |build: &str| gradle_version(none.path(), none.path(), build);
        assert_eq!(
            fits("id(\"com.android.application\") version \"8.5.2\" apply false"),
            "8.9"
        );
        assert_eq!(
            fits("classpath 'com.android.tools.build:gradle:8.10.1'"),
            "8.13"
        );
        let listed = "[versions]\nagp = \"9.0.0\"\nkotlin = \"2.2\"\n[plugins]\n\
            android-app = { id = \"com.android.application\", version.ref = \"agp\" }";
        assert_eq!(fits(listed), "9.1.0");
        assert_eq!(fits("nothing"), "8.13");
    }

    #[test]
    fn tools_that_are_there_do_not_count() {
        let plan = Plan {
            java: 17,
            gradle: "8.9".to_owned(),
            ..Plan::default()
        };
        let empty = tempfile::tempdir().expect("a folder");
        let with_rust = Plan {
            rust: vec!["core".to_owned()],
            ..plan.clone()
        };
        assert!(with_rust.missing_mb(empty.path()) > plan.missing_mb(empty.path()));
        let full = project(&[
            ("usr/lib/jvm/java-17-openjdk-arm64/release", ""),
            ("usr/bin/qemu-x86_64-static", ""),
            ("opt/mesa-android/gradle-8.9/bin/gradle", ""),
            ("opt/mesa-android/sdk/platforms/x", ""),
            ("opt/mesa-android/gradle-home/caches/x", ""),
        ]);
        assert_eq!(plan.missing_mb(full.path()), 0);
        let recipe = Some(Recipe::of_command("gradle build", ""));
        let more = Plan { recipe, ..plan };
        assert!(more.missing_mb(full.path()) > 0);
        assert_eq!((heap_mb(1 << 30), heap_mb(12 << 30)), (768, 2048));
        assert_eq!(hands(1 << 30), 2);
    }

    #[test]
    fn what_can_not_be_built_says_why() {
        assert!(matches!(
            Plan::read(project(&[("src/main.rs", "")]).path()),
            Buildable::NoApp
        ));
        let cpp = "android { externalNativeBuild { cmake {} } }";
        let mut files = vec![
            ("settings.gradle", ""),
            ("app/build.gradle", cpp),
            ("app/src/main/AndroidManifest.xml", MANIFEST),
            ("app/src/main/java/A.kt", ""),
        ];
        let made = plan(&project(&files)).recipe.expect("a recipe");
        assert_eq!(
            (made.jobs(), made.wants()),
            (vec!["App".to_owned()], "ndk gradle".to_owned())
        );
        files.extend([
            ("app/src/main/java/A.kt", LOADS),
            ("core/Cargo.toml", CRATE),
        ]);
        let both = Plan::read(project(&files).path());
        assert!(matches!(both, Buildable::No { why, .. } if why.contains("C++")));
    }

    #[test]
    fn a_recipe_is_followed_where_it_does_more() {
        let plain = "on: push\njobs: {a: {steps: [{run: ./gradlew assembleDebug}]}}";
        let web =
            "on: push\njobs: {a: {steps: [{run: npm run build}, {run: ./gradlew assembleDebug}]}}";
        let ci = ".github/workflows/ci.yml";
        let mut files = vec![
            ("settings.gradle", ""),
            ("app/build.gradle", ""),
            ("app/src/main/AndroidManifest.xml", MANIFEST),
            ("app/src/main/java/A.kt", ""),
            (ci, plain),
        ];
        assert_eq!(plan(&project(&files)).recipe, None);
        files[4].1 = web;
        assert!(plan(&project(&files)).recipe.is_some());
        // Tools like Tauri write the Android part while they build.
        let bare = plan(&project(&[(ci, web)]));
        assert!(bare.recipe.is_some() && !bare.name.is_empty());
    }
}
