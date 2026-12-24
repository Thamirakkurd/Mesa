//! Finds in a project's recipes the job that makes the Android app, and leaves out all that the
//! app does not need: checks, other systems, and what comes after the app is there.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use super::workflow::{read_action, read_all, ActionKind, Job, Step, Workflow};

/// How deep actions of the project may use each other.
const DEEPEST: usize = 4;
/// Longer files are no scripts.
const LONGEST: u64 = 200_000;

/// The jobs in the order in which they run. The last one makes the app and hands it over.
pub fn find(root: &Path) -> Option<Workflow> {
    let mut best: Option<(i32, Workflow, String, usize)> = None;
    for flow in read_all(root) {
        for job in &flow.jobs {
            let Some((worth, step)) = app_step(root, &flow, job) else {
                continue;
            };
            if best.as_ref().is_none_or(|(most, ..)| worth > *most) {
                best = Some((worth, flow.clone(), job.id.clone(), step));
            }
        }
    }
    let (_, mut flow, id, step) = best?;
    let app = flow.jobs.iter_mut().find(|job| job.id == id)?;
    // A recipe may build somewhere else than in the project. Then only the step that hands the
    // app over says where it lies.
    let after = app.steps.split_off(step + 1);
    app.steps
        .extend(after.into_iter().filter(gives_app).map(|step| Step {
            may_fail: true.into(),
            ..step
        }));
    flow.jobs = needed(root, &flow, &id);
    for job in &mut flow.jobs {
        job.steps.retain(|step| !is_check(&step.run));
    }
    Some(flow)
}

/// Whether a step hands an app over to the people on GitHub.
fn gives_app(step: &Step) -> bool {
    let path = step.with.get("path").and_then(|path| path.as_str());
    step.uses.starts_with("actions/upload-artifact")
        && path.is_some_and(|path| path.contains(".apk"))
}

/// The step of a job that makes the app, and how well it fits.
fn app_step(root: &Path, flow: &Workflow, job: &Job) -> Option<(i32, usize)> {
    let steps = job.steps.iter().enumerate();
    let found = steps.filter_map(|(at, step)| {
        let texts = texts_of(root, step, DEEPEST);
        let worth = texts.iter().filter_map(|text| makes_app(text)).max()?;
        Some((worth, at))
    });
    // Of several the first one.
    let (mut worth, at) = found.max_by_key(|(worth, at)| (*worth, usize::MAX - at))?;
    let starts = ["push", "workflow_dispatch", "pull_request", "release"];
    worth += i32::from(starts.iter().any(|name| flow.on.get(name).is_some()));
    let hands_over = |step: &Step| {
        let with = step.with.values();
        step.run.contains(".apk") || with.into_iter().any(|one| one.to_string().contains(".apk"))
    };
    worth += i32::from(job.steps.iter().any(hands_over));
    let system = job.runs_on.to_lowercase();
    if system.contains("macos") || system.contains("windows") {
        worth -= 4;
    }
    Some((worth, at))
}

/// All commands of a step: its own, those of the project's scripts that it calls, and those of
/// the project's actions.
fn texts_of(root: &Path, step: &Step, deep: usize) -> Vec<String> {
    let mut texts = Vec::new();
    if let Some(arguments) = step.with.get("arguments").and_then(|one| one.as_str()) {
        if step.uses.contains("gradle") {
            texts.push(format!("gradle {arguments}"));
        }
    }
    for word in step.run.split_whitespace() {
        let path = root.join(&step.folder).join(word.trim_matches(['"', '\'']));
        let end = path.extension().map(|end| end.to_string_lossy());
        // Gradle's own starter is one, too, but it is long and says nothing.
        let is_script = !word.starts_with('/')
            && !word.ends_with("gradlew")
            && matches!(end.as_deref(), None | Some("sh" | "bash"))
            && fs::metadata(&path).is_ok_and(|file| file.is_file() && file.len() < LONGEST);
        if is_script {
            texts.extend(fs::read_to_string(&path));
        }
    }
    for inner in own_action(root, step, deep) {
        texts.extend(texts_of(root, &inner, deep - 1));
    }
    texts.push(step.run.clone());
    texts
}

/// The steps of an action that belongs to the project.
fn own_action(root: &Path, step: &Step, deep: usize) -> Vec<Step> {
    let folder = step.uses.strip_prefix("./").filter(|_| deep > 0);
    match folder.map(|folder| read_action(&root.join(folder))) {
        Some(Ok(action)) => match action.kind {
            ActionKind::Steps(steps) => steps,
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

/// Commands as they are written, one after the other, without remarks and quotes.
fn commands(text: &str) -> Vec<Vec<String>> {
    let text = text
        .replace("\\\n", " ")
        .replace("2>&1", "")
        .replace(">&2", "");
    let mut commands = vec![vec![String::new()]];
    let (mut quote, mut is_remark) = (None, false);
    for letter in text.chars() {
        let command = commands.last_mut().expect("there is always one");
        let word = command.last_mut().expect("there is always one");
        match letter {
            '\n' if quote.is_none() => {
                is_remark = false;
                commands.push(vec![String::new()]);
            }
            _ if is_remark => {}
            _ if quote == Some(letter) => quote = None,
            _ if quote.is_some() => word.push(letter),
            '"' | '\'' => quote = Some(letter),
            '#' if word.is_empty() => is_remark = true,
            ';' | '|' | '&' | '(' => commands.push(vec![String::new()]),
            letter if letter.is_whitespace() => command.push(String::new()),
            letter => word.push(letter),
        }
    }
    for command in &mut commands {
        command.retain(|word| !word.is_empty());
    }
    commands.retain(|command| !command.is_empty());
    commands
}

/// The tasks of a command for Gradle.
fn gradle_tasks(command: &[String]) -> Option<Vec<&str>> {
    let is_gradle = |word: &String| {
        let name = word.rsplit('/').next().unwrap_or(word);
        matches!(name, "gradle" | "gradlew" | "gradlew.bat")
    };
    let at = command.iter().take(6).position(is_gradle)?;
    let after = command[at + 1..].iter().map(String::as_str);
    Some(after.filter(|word| !word.starts_with('-')).collect())
}

/// Whether a recipe starts Gradle by its name and counts on GitHub's computers to have one.
pub fn wants_gradle(flow: &Workflow) -> bool {
    let mut steps = flow.jobs.iter().flat_map(|job| &job.steps);
    let brings_it = steps
        .clone()
        .any(|step| step.with.contains_key("gradle-version"));
    let is_call = |command: Vec<String>| command.first().is_some_and(|word| word == "gradle");
    !brings_it && steps.any(|step| commands(&step.run).into_iter().any(is_call))
}

/// Whether commands make an Android app, and how sure that is.
fn makes_app(text: &str) -> Option<i32> {
    let worth = |command: Vec<String>| {
        if let Some(tasks) = gradle_tasks(&command) {
            let worth = tasks.into_iter().filter_map(|task| {
                let name = task.rsplit(':').next().unwrap_or(task);
                if name.starts_with("assemble") && !name.contains("Test") {
                    return Some(if name.contains("Release") { 5 } else { 4 });
                }
                (name == "build").then_some(2)
            });
            return worth.max();
        }
        let line = command.join(" ");
        let has = |words: &[&str]| words.iter().all(|word| line.contains(word));
        let others: [&[&str]; 7] = [
            &["flutter build apk"],
            &["tauri android build"],
            &["cargo apk build"],
            &["dx b", "android"],
            &["cap build android"],
            &["briefcase build android"],
            &["buildozer", "android"],
        ];
        others.into_iter().any(has).then_some(5)
    };
    commands(text).into_iter().filter_map(worth).max()
}

/// Whether a step only looks for mistakes. GitHub does that, and the app is the same without.
fn is_check(text: &str) -> bool {
    // Rights for an emulator, which only tests need.
    if text.contains("/dev/kvm") || text.contains("udevadm") {
        return true;
    }
    let commands = commands(text);
    let is_one = |command: &Vec<String>| {
        if let Some(tasks) = gradle_tasks(command) {
            let checks = [
                "test", "lint", "check", "detekt", "spotless", "verify", "validat", "guard",
                "kover",
            ];
            let is_check = |task: &&str| {
                let task = task.to_lowercase();
                // Gradle's way to make an emulator ready: `pixel6Api33Setup`.
                let is_phone = task.contains("api") && task.ends_with("setup");
                is_phone || checks.iter().any(|check| task.contains(check))
            };
            return !tasks.is_empty() && tasks.iter().all(is_check);
        }
        let words: Vec<&str> = command.iter().map(String::as_str).collect();
        matches!(
            words[..],
            [
                "cargo",
                "test" | "clippy" | "fmt" | "deny" | "audit" | "nextest",
                ..
            ] | ["npm" | "pnpm" | "yarn", "test" | "lint", ..]
                | [
                    "npm" | "pnpm" | "yarn",
                    "run",
                    "test" | "lint" | "check",
                    ..
                ]
                | ["flutter", "test" | "analyze", ..]
        )
    };
    !commands.is_empty() && commands.iter().all(is_one)
}

/// Whether a recipe does nothing but start Gradle, and the Rust parts that Mesa builds itself.
/// `build.sh` is faster then, and knows how to keep what did not change.
pub fn is_plain(root: &Path, flow: &Workflow) -> bool {
    // They look at something, or make a tool ready.
    const HARMLESS: &str = " [ [[ { } base64 cat cd chmod do done echo elif else exit export fi \
        for grep head if java ls mkdir printf rustc rustup sdkmanager set sort tail test then \
        true yes ";
    const READY: [&str; 5] = ["checkout", "cache", "setup-", "gradle", "rust"];
    let is_harmless = |command: &Vec<String>| {
        let words: Vec<&str> = command.iter().map(String::as_str).collect();
        if let ["cargo", what, ..] = words[..] {
            return " ndk build fetch install binstall --version ".contains(&format!(" {what} "));
        }
        let first = words.first().copied().unwrap_or("");
        let name = first.rsplit('/').next().unwrap_or(first);
        let name = name.trim_end_matches(')');
        // NAME=value, or a program that is known.
        let is_setting = first
            .split_once('=')
            .is_some_and(|(name, _)| name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
        is_setting || HARMLESS.contains(&format!(" {name} ")) || gradle_tasks(command).is_some()
    };
    let is_plain_step = |step: &Step| {
        let is_own = step.uses.is_empty() || step.uses.starts_with("./");
        let texts = texts_of(root, step, DEEPEST);
        let mut commands = texts.iter().flat_map(|text| commands(text));
        (is_own || READY.iter().any(|word| step.uses.contains(word)))
            && commands.all(|command| is_harmless(&command))
    };
    let [job] = &flow.jobs[..] else {
        return false;
    };
    job.steps
        .iter()
        .all(|step| gives_app(step) || is_plain_step(step))
}

/// The job that makes the app, and before it all jobs that hand something over to it.
fn needed(root: &Path, flow: &Workflow, app: &str) -> Vec<Job> {
    let mut wanted = vec![app.to_owned()];
    let mut order: Vec<Job> = Vec::new();
    while let Some(id) = wanted.pop() {
        let Some(job) = flow.job(&id) else {
            continue;
        };
        // One that several ask for runs before all of them.
        order.retain(|other| other.id != id);
        let said = format!("{job:?}");
        let takes = artifacts(root, &job.steps, "download-artifact", DEEPEST);
        for before in ancestors(flow, job) {
            let gives = artifacts(root, &before.steps, "upload-artifact", DEEPEST);
            let hands_over = takes
                .iter()
                .any(|name| gives.iter().any(|other| fit(name, other)));
            let is_asked = said.contains(&format!("needs.{}.outputs", before.id));
            if hands_over || is_asked {
                wanted.push(before.id.clone());
            }
        }
        order.push(job.clone());
    }
    order.reverse();
    order
}

fn ancestors<'a>(flow: &'a Workflow, job: &Job) -> Vec<&'a Job> {
    let mut known = BTreeSet::new();
    let mut wanted = job.needs.clone();
    while let Some(id) = wanted.pop() {
        let Some(before) = flow.job(&id).filter(|_| known.insert(id.clone())) else {
            continue;
        };
        wanted.extend(before.needs.iter().cloned());
    }
    known.iter().filter_map(|id| flow.job(id)).collect()
}

/// The names under which steps give or take files. An empty one means all.
fn artifacts(root: &Path, steps: &[Step], action: &str, deep: usize) -> Vec<String> {
    let mut names = Vec::new();
    for step in steps {
        if step.uses.contains(action) {
            let name = step.with.get("name").or_else(|| step.with.get("pattern"));
            let name = name.and_then(|name| name.as_str()).unwrap_or("");
            // What is only known while it runs may be anything.
            let end = name.find("${{").or_else(|| name.find('*'));
            let known = end.map_or(name.to_owned(), |end| format!("{}*", &name[..end]));
            names.push(known);
        }
        let inner = own_action(root, step, deep);
        names.extend(artifacts(root, &inner, action, deep.saturating_sub(1)));
    }
    names
}

fn fit(one: &str, other: &str) -> bool {
    let start = |name: &str| name.trim_end_matches('*').to_owned();
    match (
        one.ends_with('*') || one.is_empty(),
        other.ends_with('*') || other.is_empty(),
    ) {
        (false, false) => one == other,
        (true, false) => other.starts_with(&start(one)),
        (false, true) => one.starts_with(&start(other)),
        (true, true) => {
            let (one, other) = (start(one), start(other));
            one.starts_with(&other) || other.starts_with(&one)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_that_make_an_app_are_known() {
        for (text, worth) in [
            ("./gradlew assembleRelease", Some(5)),
            ("gradle --no-daemon :app:assembleProdRelease", Some(5)),
            (
                "cd android && ./gradlew \\\n  clean app:assembleDebug",
                Some(4),
            ),
            ("./gradlew build --stacktrace", Some(2)),
            ("./gradlew assembleDebugAndroidTest lint", None),
            ("# ./gradlew assembleDebug", None),
            ("flutter build apk --release", Some(5)),
            ("npx tauri android build --apk", Some(5)),
            ("dx bundle --platform android", Some(5)),
            ("dx bundle --platform web", None),
            ("cargo build --release", None),
        ] {
            assert_eq!(makes_app(text), worth, "{text}");
        }
        let wants_gradle = |uses: &str| {
            let text =
                format!("jobs: {{a: {{steps: [{uses}{{run: cd a && gradle assembleDebug}}]}}}}");
            let whole = super::super::workflow::read_yaml(&text).expect("yaml");
            wants_gradle(&Workflow::from("a.yml".to_owned(), &whole))
        };
        let action = "{uses: gradle/actions/setup-gradle@v4}, ";
        let with_version = action.replace('}', ", with: {gradle-version: '8.9'}}");
        assert!(wants_gradle("") && wants_gradle(action) && !wants_gradle(&with_version));
    }

    #[test]
    fn checks_are_told_apart_from_work() {
        for text in [
            "cargo test --all",
            "./gradlew lintDebug testDebugUnitTest",
            "cargo fmt --check\ncargo clippy",
            "./gradlew verifySqlDelightMigration",
            "./gradlew :benchmarks:pixel6Api33Setup --info",
            "echo 'KERNEL==\"kvm\"' | sudo tee /etc/x\nsudo udevadm control --reload-rules\nls /dev/kvm",
        ] {
            assert!(is_check(text), "{text}");
        }
        for text in [
            "",
            "cargo test\ncargo build",
            "./gradlew test assembleDebug",
            "./gradlew",
            "npm run build",
        ] {
            assert!(!is_check(text), "{text}");
        }
    }

    struct Project(std::path::PathBuf);

    impl Project {
        fn new(name: &str, files: &[(&str, &str)]) -> Self {
            let dir = std::env::temp_dir().join(format!("mesa-{name}-{}", std::process::id()));
            for (file, text) in files {
                let path = dir.join(file);
                fs::create_dir_all(path.parent().expect("a folder")).expect("folders");
                fs::write(path, text).expect("a file");
            }
            Self(dir)
        }
    }

    impl Drop for Project {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn only_what_the_app_needs_is_left() {
        let ci = "
on: {push: {branches: ['**']}}
jobs:
  checks: {runs-on: ubuntu-latest, steps: [{run: cargo test}]}
  web:
    runs-on: ubuntu-latest
    outputs: {up: 'yes'}
    steps: [{uses: ./.github/actions/web}]
  icons:
    runs-on: ubuntu-latest
    steps: [{run: make icons}]
    outputs: {name: star}
  engine:
    runs-on: ubuntu-latest
    needs: icons
    steps:
      - {uses: ./.github/actions/store, with: {name: speech}}
      - {uses: actions/upload-artifact@v4, with: {name: core, path: core}}
      - {run: 'echo ${{ needs.icons.outputs.name }}'}
  app:
    runs-on: ubuntu-latest
    needs: [checks, web, engine]
    steps:
      - {uses: actions/checkout@v4}
      - {uses: actions/download-artifact@v4, with: {name: pages, path: web}}
      - {uses: actions/download-artifact@v4, with: {name: core}}
      - {run: ./gradlew test}
      - {run: bash scripts/app.sh}
      - {run: gh release create x a.apk}
      - {uses: actions/upload-artifact@v4, with: {name: a, path: /tmp/a.apk}}
      - {uses: actions/upload-artifact@v4, with: {name: log, path: log.txt}}
";
        let other =
            "on: push\njobs: {x: {runs-on: macos-15, steps: [{run: ./gradlew assembleRelease}]}}";
        let web = "runs: {using: composite, steps: [{uses: actions/upload-artifact@v4, with: {name: pages, path: out}}]}";
        let store = "runs: {using: composite, steps: [{uses: actions/upload-artifact@v4, with: {name: 'engine-${{ inputs.name }}', path: out}}]}";
        let project = Project::new(
            "choose",
            &[
                (".github/workflows/a.yml", other),
                (".github/workflows/ci.yml", ci),
                (".github/workflows/broken.yml", "a: [b"),
                (".github/actions/web/action.yml", web),
                (".github/actions/store/action.yml", store),
                ("scripts/app.sh", "cd android\n./gradlew assembleRelease\n"),
            ],
        );
        let flow = find(&project.0).expect("a recipe");
        assert_eq!(flow.file, "ci.yml");
        let ids: Vec<&str> = flow.jobs.iter().map(|job| &*job.id).collect();
        let place = |id| {
            ids.iter()
                .position(|one| *one == id)
                .unwrap_or_else(|| panic!("{ids:?}"))
        };
        assert!(
            ids.len() == 4 && place("icons") < place("engine") && place("app") == 3,
            "{ids:?}"
        );
        let last = flow.jobs.last().expect("the app");
        assert_eq!(last.steps.len(), 5);
        assert_eq!(last.steps[3].run, "bash scripts/app.sh");
        assert_eq!(last.steps[4].with["path"], "/tmp/a.apk");
    }

    #[test]
    fn a_project_without_an_app_has_no_recipe() {
        let ci = "on: push\njobs: {t: {runs-on: ubuntu-latest, steps: [{run: cargo build}]}}";
        let project = Project::new("none", &[(".github/workflows/ci.yml", ci)]);
        assert_eq!(find(&project.0), None);
        assert_eq!(find(Path::new("/nowhere")), None);
    }

    #[test]
    fn a_recipe_that_only_starts_gradle_is_plain() {
        let is_plain = |name: &str, steps: &str| {
            let ci = format!("on: push\njobs: {{a: {{runs-on: ubuntu-latest, steps: [{steps}]}}}}");
            let project = Project::new(name, &[(".github/workflows/ci.yml", &ci)]);
            super::is_plain(&project.0, &find(&project.0).expect("a recipe"))
        };
        assert!(is_plain(
            "plain",
            "{uses: actions/checkout@v4}, {uses: actions/setup-java@v4}, \
             {run: 'echo \"$KEY\" | base64 -d > key.jks'}, {uses: actions/setup-python@v5}, \
             {run: 'if [ -z \"$NDK\" ]; then NDK=$(ls -d x | tail -n 1 || true); fi'}, \
             {run: 'yes | \"$HOME/bin/sdkmanager\" --install \"ndk;27.2\"'}, \
             {run: 'cd core && cargo ndk -t arm64-v8a build'}, \
             {run: 'chmod +x gradlew && VERSION=2 ./gradlew assembleRelease'}, \
             {uses: actions/upload-artifact@v4, with: {path: app/build/a.apk}}"
        ));
        assert!(!is_plain(
            "web",
            "{run: npm run build}, {run: ./gradlew assembleRelease}"
        ));
        assert!(!is_plain(
            "maps",
            "{uses: other/maps@v1}, {run: ./gradlew assembleRelease}"
        ));
    }

    /// Mesa builds itself.
    #[test]
    fn mesas_own_recipe_is_understood() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let flow = find(&root).expect("a recipe");
        let ids: Vec<&str> = flow.jobs.iter().map(|job| &*job.id).collect();
        assert_eq!(ids.last(), Some(&"package"));
        assert!(
            ids.contains(&"web-bundle") && ids.contains(&"native-payload") && ids.len() == 3,
            "{ids:?}"
        );
        let last = flow
            .jobs
            .last()
            .and_then(|job| job.steps.last())
            .expect("a step");
        assert!(last.run.contains("assembleProdRelease"));
        assert!(!is_plain(&root, &flow));
    }
}
