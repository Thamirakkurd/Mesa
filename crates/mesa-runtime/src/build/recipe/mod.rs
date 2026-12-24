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

use serde_json::{json, Map, Value};

use self::workflow::Workflow;

pub use self::follow::{Follower, Guest, Mistake, Place, Program};

/// GitHub's computers have this version when nobody asks for another one.
pub const JAVA: u8 = 17;
/// Has to be the same as `USUAL_NDK` in `guest/tools.sh`.
const NDK: &str = "27.3.13750724";

/// How a project makes its app on GitHub.
#[derive(Debug, Clone, PartialEq)]
pub struct Recipe {
    flow: Workflow,
}

/// What is only known when the build begins.
#[derive(Debug, Clone, Default)]
pub struct Now {
    /// What the test app is called.
    pub test_name: String,
    /// The user's key for GitHub if the project is their own, or empty.
    pub token: String,
    /// How many programs may work at the same time.
    pub hands: usize,
    /// What `computer.sh` wrote down about the project: `branch`, `commit`, `origin`, `tag`
    /// and `runs`.
    pub facts: HashMap<String, String>,
}

impl Recipe {
    pub fn find(root: &Path) -> Option<Self> {
        choose::find(root).map(|flow| Self { flow })
    }

    /// The file that it is written in.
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
        if has(&["ndk"]) {
            wants.push("ndk");
        }
        wants.join(" ")
    }

    /// The names of its jobs, in their order.
    pub fn jobs(&self) -> Vec<String> {
        let nobody = Follower::new(&self.flow, Place::default(), Nobody);
        self.flow.jobs.iter().map(|job| nobody.name_of(job)).collect()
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
        let origin = fact("origin").trim_end_matches('/').trim_end_matches(".git");
        let mut parts = origin.rsplit(['/', ':']);
        let project = parts.next().filter(|name| !name.is_empty()).unwrap_or("app");
        let owner = parts.next().filter(|name| !name.is_empty()).unwrap_or("me");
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
        let sdk = format!("{tools}/sdk");
        let java = format!("/usr/lib/jvm/java-{JAVA}-openjdk-arm64");
        let path = [
            &format!("{tools}/bin"),
            "/root/.cargo/bin",
            &format!("{tools}/node/bin"),
            &format!("{sdk}/cmdline-tools/latest/bin"),
            &format!("{sdk}/platform-tools"),
            "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        ];
        let cache = format!("{tools}/toolcache");
        let hands = now.hands.max(1).to_string();
        let mut around = HashMap::from([
            ("PATH", path.join(":")),
            ("HOME", "/root".to_owned()),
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
            let names = ["ANDROID_NDK", "ANDROID_NDK_HOME", "ANDROID_NDK_ROOT", "ANDROID_NDK_LATEST_HOME"];
            around.extend(names.map(|name| (name, format!("{sdk}/ndk/{NDK}"))));
        }
        around.insert("ANDROID_HOME", sdk);
        let around = around.into_iter();
        around.map(|(name, value)| (name.to_owned(), json!(value))).collect()
    }
}

/// Nothing runs while names are looked up.
struct Nobody;

impl Guest for Nobody {
    async fn run(&mut self, _: Program) -> std::io::Result<bool> {
        Ok(false)
    }
    fn job(&mut self, _: &str) {}
    fn step(&mut self, _: &str) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recipe(text: &str) -> Recipe {
        let whole = workflow::read_yaml(text).expect("yaml");
        Recipe { flow: Workflow::from("ci.yml".to_owned(), &whole) }
    }

    #[test]
    fn a_recipe_learns_about_the_project() {
        let place = Place { out: "/out".to_owned(), tools: "/tools".to_owned(), ..Place::default() };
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
        assert_eq!((&push["repository"], &push["ref"]), (&json!("Me/Star"), &json!("refs/heads/try")));
        assert_eq!((&push["workspace"], &push["run_number"]), (&json!("/out/src"), &json!("7")));
        let tag = asked("{push: {tags: ['v*']}}");
        assert_eq!((&tag["event_name"], &tag["ref"]), (&json!("push"), &json!("refs/tags/v2.1")));
        let hand = asked("{push: {tags: ['v*']}, workflow_dispatch: }");
        assert_eq!((&hand["event_name"], &hand["ref_type"]), (&json!("workflow_dispatch"), &json!("branch")));
    }

    #[test]
    fn large_tools_come_only_when_they_are_spoken_of() {
        let plain = recipe("on: push\njobs: {a: {steps: [{run: ./gradlew assembleDebug}]}}");
        assert_eq!(plain.wants(), "");
        let native = recipe("on: push\njobs: {a: {name: 'For ${{ matrix.x }}', strategy: {matrix: {x: [arm64]}}, steps: [{run: cargo ndk build}]}}");
        assert_eq!((native.wants().as_str(), native.jobs()), ("rust ndk", vec!["For arm64".to_owned()]));
    }
}
