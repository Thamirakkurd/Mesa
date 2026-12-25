//! Builds in Ubuntu and tells what happens: with `build.sh`, or by the project's own recipe.

use std::collections::VecDeque;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use mesa_proto::BuildProblem;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::oneshot;

use super::plan::Plan;
use super::recipe::{self, Guest, Now, Program, Recipe};
use super::{work_folder, TOOLS};
use crate::github::fetch_login;
use crate::harness::strip_ansi;
use crate::shell::{build_exec_plan, GuestExec, LaunchOptions, ShellLauncher};
use crate::util::process::{merge_output, start, stop_group};

const SCRIPTS: [(&str, &str); 10] = [
    ("app.sh", include_str!("guest/app.sh")),
    ("build.sh", include_str!("guest/build.sh")),
    ("computer.sh", include_str!("guest/computer.sh")),
    ("flutter.sh", include_str!("guest/flutter.sh")),
    ("game.sh", include_str!("guest/game.sh")),
    ("intel.c", include_str!("guest/intel.c")),
    ("mesa.gradle", include_str!("guest/mesa.gradle")),
    ("sdkmanager.sh", include_str!("guest/sdkmanager.sh")),
    ("Sysroot.java", include_str!("guest/Sysroot.java")),
    ("tools.sh", TOOLS_SCRIPT),
];
/// Finds and installs tools in Ubuntu.
pub const TOOLS_SCRIPT: &str = include_str!("guest/tools.sh");
/// So many lines of the log are kept, to find what went wrong.
const KEPT: usize = 600;
const TICK: Duration = Duration::from_secs(1);
/// A program that has ended may leave others behind that hold on to its output.
const LAST_WORDS: Duration = Duration::from_millis(300);
const GITHUB_LIMIT: Duration = Duration::from_secs(10);

/// What a build tells while it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum News {
    /// The next part begins, by the name that the user sees.
    Step(String),
    /// It works on this now.
    Now(String),
    Percent(u8),
    /// A second has passed.
    Tick,
    /// The app is made: its file in Ubuntu and its id.
    Made {
        file: String,
        id: String,
    },
    Failed(BuildProblem),
}

/// A build that runs. It stops when this is dropped.
pub struct Build(#[allow(dead_code)] oneshot::Sender<()>);

/// Where the project lies, and what its build may use.
pub struct Place {
    pub launcher: ShellLauncher,
    pub rootfs: PathBuf,
    pub workspace: PathBuf,
    /// The name of its folder in the workspace.
    pub folder: String,
    pub heap_mb: u64,
    /// How many programs may work at the same time.
    pub hands: usize,
    /// The way to GitHub and the user's key for it.
    pub github: Option<(reqwest::Client, String)>,
}

pub fn build(plan: &Plan, place: Place, tell: impl Fn(News) + Send + Sync + 'static) -> Build {
    let (stop, stopped) = oneshot::channel();
    let plan = plan.clone();
    tokio::spawn(async move {
        let mut ubuntu = Ubuntu {
            log: Log::new(&project_in_guest(&plan, &place)),
            place: &place,
            tell: &tell,
            stopped,
        };
        let ended = match &plan.recipe {
            Some(recipe) => ubuntu.follow_recipe(&plan, recipe).await,
            None if plan.is_game => ubuntu.build_game(&plan).await,
            None => ubuntu.build_directly(&plan).await,
        };
        match ended {
            Ok(news) => tell(news),
            // The user has stopped it.
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => tell(News::Failed(BuildProblem {
                what: format!("The build could not go on: {err}"),
                ours: true,
                ..BuildProblem::default()
            })),
        }
    });
    Build(stop)
}

/// How a program ended.
enum Ended {
    /// It has told Mesa how the build came out.
    Said(News),
    /// It said nothing about that, but whether all went well.
    Quiet(bool),
}

/// Ubuntu while something is built in it.
struct Ubuntu<'a, F> {
    place: &'a Place,
    tell: &'a F,
    stopped: oneshot::Receiver<()>,
    log: Log,
}

impl<F: Fn(News) + Send + Sync> Ubuntu<'_, F> {
    async fn build_game(&mut self, plan: &Plan) -> io::Result<News> {
        write_scripts(&self.place.rootfs, &SCRIPTS)?;
        // What is noted about the project stands there.
        let out = work_folder(&self.place.folder);
        fs::create_dir_all(self.place.rootfs.join(out.trim_start_matches('/')))?;
        let settings = [
            ("PROJECT", project_in_guest(plan, self.place)),
            ("NAME", plan.test_name()),
        ];
        self.script("game.sh", &settings).await
    }

    async fn build_directly(&mut self, plan: &Plan) -> io::Result<News> {
        write_scripts(&self.place.rootfs, &SCRIPTS)?;
        let settings = [
            ("PROJECT", project_in_guest(plan, self.place)),
            ("OUT", work_folder(&self.place.folder)),
            ("GRADLE", plan.gradle.clone()),
            ("JAVA", plan.java.to_string()),
            ("MODULE", plan.module.clone()),
            ("NAME", plan.test_name()),
            ("RUST", plan.rust.join("\n")),
            ("MIN_SDK", plan.min_sdk.to_string()),
            ("HEAP_MB", self.place.heap_mb.to_string()),
        ];
        self.script("build.sh", &settings).await
    }

    /// Make Ubuntu ready, do what the recipe says, and look for the app.
    async fn follow_recipe(&mut self, plan: &Plan, recipe: &Recipe) -> io::Result<News> {
        write_scripts(&self.place.rootfs, &SCRIPTS)?;
        let out = work_folder(&self.place.folder);
        let settings = [
            ("PROJECT", format!("/workspace/{}", self.place.folder)),
            ("OUT", out.clone()),
            ("JAVA", recipe::JAVA.to_string()),
            ("HEAP_MB", self.place.heap_mb.to_string()),
            ("HANDS", self.place.hands.to_string()),
            ("WANTS", recipe.wants()),
            ("GRADLE", plan.gradle.clone()),
        ];
        let ready = self.script("computer.sh", &settings).await?;
        if matches!(ready, News::Failed(_)) {
            return Ok(ready);
        }
        let place = recipe::Place {
            rootfs: self.place.rootfs.clone(),
            tools: TOOLS.to_owned(),
            out: out.clone(),
        };
        let user = self.github_user().await;
        let now = Now::read(&place, plan.test_name(), self.place.hands, user)?;
        self.log.project = format!("{}/", place.source());
        self.log.hidden = now.token.clone();
        let followed = recipe.follower(place, &mut *self, &now).follow().await?;
        if let Err(mistake) = followed {
            let what = format!("\"{}\" in the project's recipe went wrong", mistake.step);
            return Ok(News::Failed(BuildProblem {
                what,
                lines: mistake.why,
                ours: false,
            }));
        }
        self.script("app.sh", &[("OUT", out)]).await
    }

    /// The user's name on GitHub and their key. A recipe fetches with it what GitHub has
    /// finished already.
    async fn github_user(&self) -> Option<(String, String)> {
        let (client, key) = self.place.github.as_ref()?;
        let asked = fetch_login(client, key);
        let name = tokio::time::timeout(GITHUB_LIMIT, asked).await.ok()?;
        let name = name.inspect_err(|err| log::warn!("GitHub did not say who the user is: {err}"));
        Some((name.ok()?, key.clone()))
    }

    /// One of Mesa's own scripts, which says how it came out.
    async fn script(&mut self, name: &str, settings: &[(&str, String)]) -> io::Result<News> {
        let settings = settings.iter();
        let options = LaunchOptions {
            exec: Some(GuestExec {
                script: format!("exec bash {TOOLS}/own/{name}"),
                args: Vec::new(),
            }),
            extra_env: settings
                .map(|(key, value)| ((*key).to_owned(), value.clone()))
                .collect(),
            ..self.options()
        };
        Ok(match self.follow(&options).await? {
            Ended::Said(news) => news,
            // The script is gone without a last word.
            Ended::Quiet(_) => News::Failed(BuildProblem {
                ours: true,
                ..self
                    .log
                    .problem("Android stopped the build. The phone may have been short of memory")
            }),
        })
    }

    /// The project, and no other one, is there for a program that starts in it.
    fn options(&self) -> LaunchOptions {
        LaunchOptions {
            no_seccomp: false,
            cols: 100,
            rows: 30,
            workspace: Some(self.place.workspace.clone()),
            guest_cwd: Some(format!("/workspace/{}", self.place.folder)),
            exec: None,
            extra_env: Vec::new(),
        }
    }

    /// A recipe works on the copy. It sees no project at all.
    fn recipe_options(&self, program: Program) -> LaunchOptions {
        // Names of settings may have signs in recipes that Mesa's own way of starting refuses.
        let env = program.env.into_iter();
        let env = env.map(|(name, value)| format!("{name}={value}"));
        LaunchOptions {
            workspace: None,
            guest_cwd: Some(program.folder),
            exec: Some(GuestExec {
                script: "exec env \"$@\"".to_owned(),
                args: env.chain(program.words).collect(),
            }),
            ..self.options()
        }
    }

    /// Start a program and listen to it until its end.
    async fn follow(&mut self, options: &LaunchOptions) -> io::Result<Ended> {
        let plan = build_exec_plan(&self.place.launcher, options)?;
        let mut command = plan.into_tokio_command(&[]);
        command.process_group(0).stdin(std::process::Stdio::null());
        let output = merge_output(&mut command)?;
        let mut child = start(command).await?;
        let group = child.id().unwrap_or(0) as libc::pid_t;
        let mut lines = BufReader::new(output).split(b'\n');
        let mut tick = tokio::time::interval(TICK);
        let mut ended = None;
        let said = loop {
            let line = tokio::select! {
                line = lines.next_segment() => line,
                status = child.wait(), if ended.is_none() => {
                    ended = Some(status?.success());
                    continue;
                }
                () = tokio::time::sleep(LAST_WORDS), if ended.is_some() => break None,
                _ = tick.tick(), if ended.is_none() => {
                    (self.tell)(News::Tick);
                    continue;
                }
                // Also when nobody holds the other end any more.
                _ = &mut self.stopped => {
                    stop_group(group, &mut child).await;
                    return Err(io::ErrorKind::Interrupted.into());
                }
            };
            let Ok(Some(line)) = line else {
                break None;
            };
            match self.log.read(&strip_ansi(&String::from_utf8_lossy(&line))) {
                Some(result @ (News::Made { .. } | News::Failed(_))) => break Some(result),
                Some(news) => (self.tell)(news),
                None => {}
            }
        };
        // Gradle leaves helpers behind that wait for more work. They go with the program.
        if ended.is_none() {
            match tokio::time::timeout(2 * TICK, child.wait()).await {
                Ok(status) => ended = Some(status?.success()),
                Err(_) => stop_group(group, &mut child).await,
            }
        }
        Ok(match said {
            Some(news) => Ended::Said(news),
            None => Ended::Quiet(ended.unwrap_or(false)),
        })
    }
}

impl<F: Fn(News) + Send + Sync> Guest for &mut Ubuntu<'_, F> {
    async fn run(&mut self, program: Program) -> io::Result<bool> {
        let options = self.recipe_options(program);
        Ok(match self.follow(&options).await? {
            Ended::Quiet(is_well) => is_well,
            // One of Mesa's own tools knows what is wrong.
            Ended::Said(News::Failed(problem)) => {
                let line = format!("ERROR: {}", problem.what);
                self.log.lines.push_back(line);
                false
            }
            Ended::Said(_) => false,
        })
    }

    fn job(&mut self, name: &str) {
        (self.tell)(News::Step(name.to_owned()));
    }

    fn step(&mut self, name: &str) {
        self.log.begin();
        (self.tell)(News::Now(name.to_owned()));
    }

    fn said(&self) -> Vec<String> {
        self.log.mistakes()
    }
}

fn project_in_guest(plan: &Plan, place: &Place) -> String {
    let project = format!("/workspace/{}", place.folder);
    match plan.home.as_str() {
        "" => project,
        home => format!("{project}/{home}"),
    }
}

/// Mesa may be newer than what lies there from last time.
pub fn write_scripts(rootfs: &Path, scripts: &[(&str, &str)]) -> io::Result<()> {
    let folder = rootfs.join(&TOOLS[1..]).join("own");
    fs::create_dir_all(&folder)?;
    for (name, text) in scripts {
        fs::write(folder.join(name), text)?;
    }
    Ok(())
}

/// Reads what is printed: lines with `@@` are for Mesa, all others are kept for the case that
/// something goes wrong.
pub struct Log {
    /// How paths of the project begin. The user knows where it lies.
    project: String,
    lines: VecDeque<String>,
    tasks: u32,
    done: u32,
    percent: u8,
    file: String,
    id: String,
    /// The user's key for GitHub, which must not stand anywhere.
    hidden: String,
}

impl Log {
    pub fn new(project: &str) -> Self {
        Self {
            project: format!("{project}/"),
            lines: VecDeque::new(),
            tasks: 0,
            done: 0,
            percent: 0,
            file: String::new(),
            id: String::new(),
            hidden: String::new(),
        }
    }

    /// Something new begins, and what was said before is no longer of use.
    fn begin(&mut self) {
        self.lines.clear();
        (self.tasks, self.done, self.percent) = (0, 0, 0);
    }

    pub fn read(&mut self, line: &str) -> Option<News> {
        let line = line.trim_end();
        if let Some(rest) = line.strip_prefix("@@ ") {
            let (word, rest) = rest.split_once(' ').unwrap_or((rest, ""));
            return self.follow(word, rest);
        }
        if line.starts_with("> Task ") {
            self.done += 1;
            let percent = (self.done * 100)
                .checked_div(self.tasks)
                .unwrap_or(0)
                .min(99) as u8;
            if percent > self.percent {
                self.percent = percent;
                return Some(News::Percent(percent));
            }
            return None;
        }
        if self.lines.len() == KEPT {
            self.lines.pop_front();
        }
        let mut line = line.replace(&self.project, "");
        if !self.hidden.is_empty() {
            line = line.replace(&self.hidden, "***");
        }
        self.lines.push_back(line);
        None
    }

    fn follow(&mut self, word: &str, rest: &str) -> Option<News> {
        match word {
            "step" => {
                self.begin();
                return Some(News::Step(rest.to_owned()));
            }
            "tool" => return Some(News::Now(rest.to_owned())),
            "tasks" => self.tasks = rest.parse().unwrap_or(0),
            "id" => self.id = rest.to_owned(),
            "apk" => self.file = rest.to_owned(),
            "done" => {
                return Some(News::Made {
                    file: std::mem::take(&mut self.file),
                    id: std::mem::take(&mut self.id),
                })
            }
            "fail" => {
                let ours = true;
                let problem = self.problem(rest);
                return Some(News::Failed(BuildProblem { ours, ..problem }));
            }
            "mistake" => return Some(News::Failed(self.problem(rest))),
            _ => {}
        }
        None
    }

    /// `what` went wrong, and what the tools have said about it.
    pub fn problem(&self, what: &str) -> BuildProblem {
        BuildProblem {
            what: what.to_owned(),
            lines: self.mistakes(),
            ours: false,
        }
    }

    fn mistakes(&self) -> Vec<String> {
        mistakes(self.lines.iter().map(String::as_str))
    }
}

/// The lines of a log that say what is wrong. Kotlin, Java, Rust and the packer of resources
/// each have a way to say it. Without any of these, Gradle's own words or the end of the log.
fn mistakes<'a>(log: impl Iterator<Item = &'a str> + Clone) -> Vec<String> {
    const MOST: usize = 12;
    const LONGEST: usize = 300;
    let mut found: Vec<&str> = Vec::new();
    let mut was_rust = false;
    for line in log.clone() {
        let plain = line.trim_start();
        let is_rust = line.starts_with("error");
        let is_place = was_rust && plain.starts_with("--> ");
        let is_said = is_rust
            || plain.starts_with("e: ")
            || line.contains(": error: ")
            || line.contains("ERROR: ");
        if is_said || is_place {
            let plain = plain
                .trim_start_matches("e: ")
                .trim_start_matches("file://");
            if !found.contains(&plain) {
                found.push(plain);
            }
        }
        was_rust = is_rust || (was_rust && !is_place && !line.is_empty());
    }
    if found.is_empty() {
        let said = log
            .clone()
            .skip_while(|line| !line.starts_with("* What went wrong"));
        let said = said.skip(1).take_while(|line| !line.starts_with("* "));
        found = said.filter(|line| !line.trim().is_empty()).collect();
    }
    if found.is_empty() {
        let full = log.filter(|line| !line.trim().is_empty());
        let mut last: Vec<&str> = full.collect();
        found = last.split_off(last.len().saturating_sub(MOST));
    }
    let short = |line: &str| line.chars().take(LONGEST).collect();
    found.into_iter().take(MOST).map(short).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Vec<News> {
        let mut log = Log::new("/workspace/star");
        text.lines().filter_map(|line| log.read(line)).collect()
    }

    fn problem(text: &str) -> BuildProblem {
        match read(text).pop() {
            Some(News::Failed(problem)) => problem,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_build_tells_its_steps_and_how_far_it_is() {
        let news = read(
            "@@ step Tools\n@@ tool Gradle 8.9\n@@ step App\n@@ tasks 4\n@@ id com.star.mesatest\n\
             > Task :app:one\n> Task :app:two UP-TO-DATE\nw: a warning\n> Task :app:three\n\
             > Task :app:four\n@@ apk /opt/a.apk\n@@ done",
        );
        let expected = [
            News::Step("Tools".to_owned()),
            News::Now("Gradle 8.9".to_owned()),
            News::Step("App".to_owned()),
            News::Percent(25),
            News::Percent(50),
            News::Percent(75),
            News::Percent(99),
            News::Made {
                file: "/opt/a.apk".to_owned(),
                id: "com.star.mesatest".to_owned(),
            },
        ];
        assert_eq!(news, expected);
    }

    #[test]
    fn mistakes_in_kotlin_and_rust_are_named_with_their_place() {
        let kotlin = problem(
            "@@ step App\nw: file:///workspace/star/app/A.kt:1:1 old\n\
             e: file:///workspace/star/app/A.kt:9:5 Unresolved reference 'sun'.\n\
             FAILURE: Build failed with an exception.\n* What went wrong:\nCompilation error\n\
             @@ mistake The app has a mistake",
        );
        assert_eq!(kotlin.what, "The app has a mistake");
        assert!(!kotlin.ours);
        assert_eq!(kotlin.lines, ["app/A.kt:9:5 Unresolved reference 'sun'."]);
        let rust = problem(
            "@@ step Rust part\nwarning: unused\n --> src/a.rs:1:1\n\
             error[E0425]: cannot find value `sun`\n --> src/lib.rs:4:5\n  |\n@@ fail x",
        );
        assert_eq!(
            rust.lines,
            [
                "error[E0425]: cannot find value `sun`",
                "--> src/lib.rs:4:5"
            ]
        );
    }

    #[test]
    fn without_a_mistake_in_the_code_gradle_says_what_is_wrong() {
        let said = problem(
            "@@ step App\nmuch\n* What went wrong:\nNo matching client found.\n\n* Try:\n> x\n@@ fail y",
        );
        assert_eq!(said.lines, ["No matching client found."]);
        let last = problem("@@ step Tools\none\n\ntwo\n@@ fail z");
        assert_eq!(last.lines, ["one", "two"]);
        assert!(last.ours, "no change to the project helps");
    }

    /// A shell instead of Ubuntu.
    fn place(rootfs: &Path, script: &str) -> Place {
        Place {
            launcher: ShellLauncher::Direct {
                program: PathBuf::from("/bin/sh"),
                args: vec!["-c".to_owned(), script.to_owned()],
            },
            rootfs: rootfs.to_owned(),
            workspace: rootfs.to_owned(),
            folder: "star".to_owned(),
            heap_mb: 1024,
            hands: 2,
            github: None,
        }
    }

    #[test]
    fn only_the_scripts_of_mesa_see_the_project() {
        let place = place(Path::new("/ubuntu"), "");
        let ubuntu = Ubuntu {
            place: &place,
            tell: &|_| {},
            stopped: oneshot::channel().1,
            log: Log::new("/workspace/star"),
        };
        let own = ubuntu.options();
        assert_eq!(own.guest_cwd.as_deref(), Some("/workspace/star"));
        let recipe = ubuntu.recipe_options(Program {
            words: vec!["make".to_owned()],
            folder: "/opt/src".to_owned(),
            env: vec![("INPUT_JAVA-VERSION".to_owned(), "17".to_owned())],
        });
        assert_eq!(
            (recipe.workspace, recipe.guest_cwd.as_deref()),
            (None, Some("/opt/src"))
        );
        assert_eq!(
            recipe.exec.map(|exec| exec.args),
            Some(vec!["INPUT_JAVA-VERSION=17".to_owned(), "make".to_owned()])
        );
    }

    #[tokio::test]
    async fn a_script_is_followed_to_its_end() {
        let dir = tempfile::tempdir().expect("a folder");
        let (tell, mut news) = tokio::sync::mpsc::unbounded_channel();
        let follow = |script: &str| {
            let tell = tell.clone();
            build(&Plan::default(), place(dir.path(), script), move |one| {
                let _ = tell.send(one);
            })
        };
        let mut last = async || loop {
            match news.recv().await.expect("news") {
                News::Tick => {}
                one => break one,
            }
        };
        // What it leaves running does not hold anything up.
        let made = follow("echo '@@ step App'; echo '@@ apk /a.apk'; echo '@@ done'; sleep 60 &");
        assert_eq!(last().await, News::Step("App".to_owned()));
        assert!(matches!(last().await, News::Made { file, .. } if file == "/a.apk"));
        drop(made);
        let gone = follow("echo 'out of memory'; exit 9");
        assert!(
            matches!(last().await, News::Failed(problem) if problem.lines == ["out of memory"])
        );
        drop(gone);
        assert!(dir.path().join("opt/mesa-android/own/build.sh").is_file());
    }

    #[tokio::test]
    async fn a_stopped_build_ends_its_programs() {
        let dir = tempfile::tempdir().expect("a folder");
        let sign = dir.path().join("lives");
        let script = format!(
            "trap 'rm {0}; exit' INT; touch {0}; sleep 60 & wait",
            sign.display()
        );
        let running = build(&Plan::default(), place(dir.path(), &script), |_| {});
        let is_there = async |wanted: bool| {
            for _ in 0..200 {
                if sign.exists() == wanted {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            false
        };
        assert!(is_there(true).await, "it did not start");
        drop(running);
        assert!(is_there(false).await, "it goes on");
    }
}
