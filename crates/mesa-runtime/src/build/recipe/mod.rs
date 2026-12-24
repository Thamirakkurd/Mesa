//! Builds an app in the way that its project has written down for GitHub.
//!
//! [`choose`] finds the job that makes the app and what it needs, [`follow`] does what GitHub's
//! runner would do. GitHub's Intel computers become the phone's Ubuntu: `guest/computer.sh`
//! brings the tools that recipes count on.

mod choose;
mod expression;
mod files;
mod follow;
mod matrix;
mod stand_ins;
mod workflow;

use std::collections::HashMap;
use std::path::Path;
use std::{fs, io};

use serde_json::{json, Map, Value};

use self::workflow::{Job, Step, Workflow};

pub use self::follow::{Follower, Guest, Place, Program};

/// GitHub's computers have this version when nobody asks for another one.
pub const JAVA: u8 = 17;
/// Has to be the same as `USUAL_NDK` in `guest/tools.sh`.
const NDK: &str = "27.3.13750724";

/// How a project makes its app on GitHub.
#[derive(Debug, Clone, PartialEq)]
pub struct Recipe {
    flow: Workflow,
    /// Gradle builds parts in C++, which the recipe itself may not speak of.
    pub has_cpp: bool,
}

/// What is only known when the build begins.
#[derive(Debug, Clone, Default)]
pub struct Now {
    /// What the test app is called.
    pub test_name: String,
    /// The user's key for GitHub if the project is their own. Empty otherwise.
    pub token: String,
    /// How many programs may work at the same time.
    pub hands: usize,
    /// What `computer.sh` wrote down about the project: `branch`, `commit`, `origin`, `tag`
    /// and `runs`.
    pub facts: HashMap<String, String>,
}

impl Now {
    /// `github`: the user's name there, and their key.
    pub fn read(
        place: &Place,
        test_name: String,
        hands: usize,
        github: Option<(String, String)>,
    ) -> io::Result<Self> {
        let facts = fs::read_to_string(place.seen(&format!("{}/facts", place.out)))?;
        let facts = facts.lines().filter_map(|line| line.split_once('='));
        let facts = facts.map(|(name, value)| (name.to_owned(), value.to_owned()));
        let mut now = Self {
            test_name,
            hands,
            facts: facts.collect(),
            token: String::new(),
        };
        // Nobody looks after what a recipe does with the key, so it is only for the user's own.
        if let (Some((name, key)), Some((owner, _))) = (github, now.project()) {
            if owner.eq_ignore_ascii_case(&name) {
                now.token = key;
            }
        }
        Ok(now)
    }

    /// The owner and the name of the project, if it is on GitHub.
    fn project(&self) -> Option<(&str, &str)> {
        let origin = self
            .facts
            .get("origin")?
            .trim_end_matches('/')
            .trim_end_matches(".git");
        let starts = [
            "https://github.com/",
            "git@github.com:",
            "ssh://git@github.com/",
        ];
        let place = starts.iter().find_map(|start| origin.strip_prefix(start))?;
        place.split_once('/')
    }
}

impl Recipe {
    pub fn find(root: &Path) -> Option<Self> {
        let flow = choose::find(root)?;
        Some(Self {
            flow,
            has_cpp: false,
        })
    }

    /// For a project that has written nothing down: one command in one of its folders.
    pub fn of_command(command: &str, folder: &str) -> Self {
        let step = Step {
            name: command.to_owned(),
            run: command.to_owned(),
            folder: folder.to_owned(),
            ..Step::default()
        };
        let job = Job {
            id: "app".to_owned(),
            name: "App".to_owned(),
            steps: vec![step],
            ..Job::default()
        };
        let flow = Workflow {
            jobs: vec![job],
            ..Workflow::default()
        };
        Self {
            flow,
            has_cpp: false,
        }
    }

    /// Whether it does nothing that `build.sh` can't do.
    pub fn is_plain(&self, root: &Path) -> bool {
        choose::is_plain(root, &self.flow)
    }

    /// The file that it is written in. Empty when it is Mesa's own.
    pub fn file(&self) -> &str {
        &self.flow.file
    }

    /// Tools that take long to download, and only some recipes speak of.
    pub fn wants(&self) -> String {
        let text = format!("{:?}", self.flow).to_lowercase();
        let has = |words: &[&str]| words.iter().any(|word| text.contains(word));
        let mut wants = Vec::new();
        if has(&["cargo", "rust", "tauri", "dioxus"]) {
            wants.push("rust");
        }
        // React Native and Flutter have parts in C++.
        if self.has_cpp || has(&["ndk", "expo", "react-native", "flutter"]) {
            wants.push("ndk");
        }
        if choose::wants_gradle(&self.flow) {
            wants.push("gradle");
        }
        wants.join(" ")
    }

    /// The names of its jobs, in their order.
    pub fn jobs(&self) -> Vec<String> {
        self.flow.jobs.iter().map(follow::name_of).collect()
    }

    pub fn follower<G: Guest>(&self, place: Place, guest: G, now: &Now) -> Follower<'_, G> {
        let mut follower = Follower::new(&self.flow, place, guest);
        follower.github = self.github(&follower.place, now);
        follower.around = self.around(&follower.place, now);
        follower.token = now.token.clone();
        follower
    }

    /// What GitHub would tell about the project and this run.
    fn github(&self, place: &Place, now: &Now) -> Map<String, Value> {
        let fact = |name: &str| now.facts.get(name).map_or("", String::as_str);
        let (owner, project) = now.project().unwrap_or(("me", "app"));
        let (event, is_tag) = self.event();
        let (kind, folder, name) = match (is_tag, fact("tag"), fact("branch")) {
            (true, "", _) => ("tag", "tags", "v0.0.1"),
            (true, tag, _) => ("tag", "tags", tag),
            (false, _, "") => ("branch", "heads", "main"),
            (false, _, branch) => ("branch", "heads", branch),
        };
        let facts = json!({
            "event_name": event,
            "event": {},
            "event_path": format!("{}/run/event.json", place.out),
            "ref": format!("refs/{folder}/{name}"),
            "ref_name": name,
            "ref_type": kind,
            "head_ref": "",
            "base_ref": "",
            "sha": fact("commit"),
            "repository": format!("{owner}/{project}"),
            "repository_owner": owner,
            "actor": owner,
            "triggering_actor": owner,
            "run_id": fact("runs"),
            "run_number": fact("runs"),
            "run_attempt": "1",
            "workflow": self.flow.name,
            "workspace": place.source(),
            "server_url": "https://github.com",
            "api_url": "https://api.github.com",
            "graphql_url": "https://api.github.com/graphql",
        });
        facts.as_object().cloned().unwrap_or_default()
    }

    /// What started the recipe, and whether that was a tag. A push of code comes first, because
    /// after a tag a recipe may want to publish something.
    fn event(&self) -> (&str, bool) {
        let on = &self.flow.on;
        let push = &on["push"];
        let only_tags = push.get("tags").is_some() && push.get("branches").is_none();
        let has = |name: &str| on.get(name).is_some();
        match () {
            () if has("push") && !only_tags => ("push", false),
            () if has("workflow_dispatch") => ("workflow_dispatch", false),
            () if has("push") => ("push", true),
            () if has("release") => ("release", true),
            () => ("workflow_dispatch", false),
        }
    }

    /// What every program of GitHub's computers finds around it.
    fn around(&self, place: &Place, now: &Now) -> Map<String, Value> {
        let tools = &place.tools;
        let (sdk, home) = (format!("{tools}/sdk"), place.home());
        let java = format!("/usr/lib/jvm/java-{JAVA}-openjdk-arm64");
        let path = [
            &format!("{tools}/bin"),
            &format!("{home}/.cargo/bin"),
            &format!("{tools}/node/bin"),
            &format!("{sdk}/cmdline-tools/latest/bin"),
            &format!("{sdk}/platform-tools"),
            "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        ];
        let cache = format!("{tools}/toolcache");
        let hands = now.hands.max(1).to_string();
        let mut around = HashMap::from([
            ("PATH", path.join(":")),
            ("HOME", home.clone()),
            // The key for test apps lies there. `build.sh` uses the same, so that Android takes
            // the next test app for a newer version of the last one.
            ("ANDROID_USER_HOME", "/root/.android".to_owned()),
            ("LANG", "C.UTF-8".to_owned()),
            ("CI", "true".to_owned()),
            ("GITHUB_ACTIONS", "true".to_owned()),
            ("RUNNER_OS", "Linux".to_owned()),
            ("RUNNER_ARCH", "ARM64".to_owned()),
            ("RUNNER_TEMP", format!("{}/temp", place.out)),
            ("RUNNER_TOOL_CACHE", cache.clone()),
            ("AGENT_TOOLSDIRECTORY", cache),
            ("ANDROID_SDK_ROOT", sdk.clone()),
            ("JAVA_HOME", java.clone()),
            ("JAVA_HOME_17_X64", java.clone()),
            ("JAVA_HOME_17_arm64", java),
            ("GRADLE_USER_HOME", format!("{tools}/gradle-home")),
            ("DEBIAN_FRONTEND", "noninteractive".to_owned()),
            ("GIT_TERMINAL_PROMPT", "0".to_owned()),
            // The files belong to Mesa, and git asks whether that is all right.
            ("GIT_CONFIG_COUNT", "1".to_owned()),
            ("GIT_CONFIG_KEY_0", "safe.directory".to_owned()),
            ("GIT_CONFIG_VALUE_0", "*".to_owned()),
            // Each of them needs memory, and Android ends apps that take too much.
            ("CARGO_BUILD_JOBS", hands.clone()),
            ("CMAKE_BUILD_PARALLEL_LEVEL", hands),
            // Intel programs run through this.
            ("LD_PRELOAD", format!("{tools}/x86/start.so")),
            // For `guest/mesa.gradle`, which makes a test app out of the real one.
            ("MESA_NAME", now.test_name.clone()),
            ("MESA_OUT", place.out.clone()),
        ]);
        if self.wants().contains("ndk") {
            let names = [
                "ANDROID_NDK",
                "ANDROID_NDK_HOME",
                "ANDROID_NDK_ROOT",
                "ANDROID_NDK_LATEST_HOME",
            ];
            around.extend(names.map(|name| (name, format!("{sdk}/ndk/{NDK}"))));
        }
        around.insert("ANDROID_HOME", sdk);
        let around = around.into_iter();
        around
            .map(|(name, value)| (name.to_owned(), json!(value)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recipe(text: &str) -> Recipe {
        let whole = workflow::read_yaml(text).expect("yaml");
        Recipe {
            flow: Workflow::from("ci.yml".to_owned(), &whole),
            has_cpp: false,
        }
    }

    #[test]
    fn a_recipe_learns_about_the_project() {
        let place = Place {
            out: "/out".to_owned(),
            tools: "/tools".to_owned(),
            ..Place::default()
        };
        let fact = |name: &str, value: &str| (name.to_owned(), value.to_owned());
        let now = Now {
            facts: HashMap::from([
                fact("origin", "https://github.com/Me/Star.git"),
                fact("branch", "try"),
                fact("tag", "v2.1"),
                fact("runs", "7"),
            ]),
            ..Now::default()
        };
        let asked = |on: &str| recipe(&format!("on: {on}\njobs: {{}}")).github(&place, &now);
        let push = asked("{push: {branches: ['**'], tags: ['v*']}}");
        assert_eq!(
            (&push["repository"], &push["ref"]),
            (&json!("Me/Star"), &json!("refs/heads/try"))
        );
        assert_eq!(
            (&push["workspace"], &push["run_number"]),
            (&json!("/out/src"), &json!("7"))
        );
        let tag = asked("{push: {tags: ['v*']}}");
        assert_eq!(
            (&tag["event_name"], &tag["ref"]),
            (&json!("push"), &json!("refs/tags/v2.1"))
        );
        let hand = asked("{push: {tags: ['v*']}, workflow_dispatch: }");
        assert_eq!(
            (&hand["event_name"], &hand["ref_type"]),
            (&json!("workflow_dispatch"), &json!("branch"))
        );
    }

    #[test]
    fn the_key_is_only_for_projects_of_the_user() {
        let out = std::env::temp_dir().join(format!("mesa-now-{}", std::process::id()));
        fs::create_dir_all(&out).expect("a folder");
        let place = Place {
            rootfs: "/".into(),
            out: out.to_string_lossy().into_owned(),
            ..Place::default()
        };
        let key = |origin: &str| {
            fs::write(out.join("facts"), format!("branch=main\norigin={origin}\n"))
                .expect("a file");
            let user = Some(("Me".to_owned(), "secret".to_owned()));
            Now::read(&place, "Star Test".to_owned(), 2, user)
                .expect("facts")
                .token
        };
        assert_eq!(key("git@github.com:me/star.git"), "secret");
        assert_eq!(key("https://github.com/Me/star"), "secret");
        assert_eq!(key("https://github.com/other/me"), "");
        assert_eq!(key("https://elsewhere.com/me/star"), "");
        assert_eq!(key(""), "");
        fs::remove_dir_all(&out).expect("an end");
    }

    #[test]
    fn large_tools_come_only_when_they_are_spoken_of() {
        let plain = recipe("on: push\njobs: {a: {steps: [{run: ./gradlew assembleDebug}]}}");
        assert_eq!(plain.wants(), "");
        let native = recipe("on: push\njobs: {a: {name: 'For ${{ matrix.x }}', strategy: {matrix: {x: [arm64]}}, steps: [{run: cargo ndk build}]}}");
        assert_eq!(
            (native.wants().as_str(), native.jobs()),
            ("rust ndk", vec!["For arm64".to_owned()])
        );
    }
}
