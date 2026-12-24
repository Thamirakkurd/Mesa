//! Runs `build.sh` in Ubuntu and tells what it does.

use std::collections::VecDeque;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use mesa_proto::BuildProblem;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::oneshot;

use super::plan::Plan;
use super::TOOLS;
use crate::harness::strip_ansi;
use crate::shell::{build_exec_plan, GuestExec, LaunchOptions, ShellLauncher};
use crate::util::process::{merge_output, start, stop_group};

const SCRIPTS: [(&str, &str); 3] = [
    ("build.sh", include_str!("guest/build.sh")),
    ("mesa.gradle", include_str!("guest/mesa.gradle")),
    ("Sysroot.java", include_str!("guest/Sysroot.java")),
];
/// So many lines of the log are kept, to find what went wrong.
const KEPT: usize = 600;
const TICK: Duration = Duration::from_secs(1);

/// What a build tells while it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum News {
    /// The next step begins: `tools`, `rust` or `app`.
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
}

pub fn build(plan: &Plan, place: Place, tell: impl Fn(News) + Send + Sync + 'static) -> Build {
    let (stop, stopped) = oneshot::channel();
    let plan = plan.clone();
    tokio::spawn(async move {
        if let Err(err) = run(&plan, &place, &tell, stopped).await {
            tell(News::Failed(BuildProblem {
                what: format!("The build could not start: {err}"),
                lines: Vec::new(),
            }));
        }
    });
    Build(stop)
}

async fn run(
    plan: &Plan,
    place: &Place,
    tell: &(impl Fn(News) + Sync),
    mut stopped: oneshot::Receiver<()>,
) -> io::Result<()> {
    write_scripts(&place.rootfs)?;
    let project = project_in_guest(plan, place);
    let mut command = plan_command(plan, place, &project)?;
    let output = merge_output(&mut command)?;
    let mut child = start(command).await?;
    let group = child.id().unwrap_or(0) as libc::pid_t;
    let mut lines = BufReader::new(output).split(b'\n');
    let mut tick = tokio::time::interval(TICK);
    let mut log = Log::new(&project);
    let result = loop {
        let line = tokio::select! {
            line = lines.next_segment() => line,
            _ = tick.tick() => {
                tell(News::Tick);
                continue;
            }
            // Also when nobody holds the other end any more.
            _ = &mut stopped => {
                stop_group(group, &mut child).await;
                return Ok(());
            }
        };
        let Ok(Some(line)) = line else {
            break log.ended();
        };
        match log.read(&strip_ansi(&String::from_utf8_lossy(&line))) {
            Some(result @ (News::Made { .. } | News::Failed(_))) => break result,
            Some(news) => tell(news),
            None => {}
        }
    };
    // Gradle leaves helpers behind that wait for more work. They go with the script.
    if tokio::time::timeout(2 * TICK, child.wait()).await.is_err() {
        stop_group(group, &mut child).await;
    }
    tell(result);
    Ok(())
}

fn project_in_guest(plan: &Plan, place: &Place) -> String {
    let project = format!("/workspace/{}", place.folder);
    match plan.home.as_str() {
        "" => project,
        home => format!("{project}/{home}"),
    }
}

/// Mesa may be newer than what lies there from last time.
fn write_scripts(rootfs: &Path) -> io::Result<()> {
    let folder = rootfs.join(&TOOLS[1..]).join("own");
    fs::create_dir_all(&folder)?;
    for (name, text) in SCRIPTS {
        fs::write(folder.join(name), text)?;
    }
    Ok(())
}

fn plan_command(plan: &Plan, place: &Place, project: &str) -> io::Result<tokio::process::Command> {
    let settings = [
        ("PROJECT", project.to_owned()),
        ("OUT", format!("{TOOLS}/work/{}", place.folder)),
        ("GRADLE", plan.gradle.clone()),
        ("JAVA", plan.java.to_string()),
        ("MODULE", plan.module.clone()),
        ("NAME", plan.test_name()),
        ("RUST", plan.rust.join("\n")),
        ("MIN_SDK", plan.min_sdk.to_string()),
        ("HEAP_MB", place.heap_mb.to_string()),
    ];
    let options = LaunchOptions {
        no_seccomp: false,
        cols: 100,
        rows: 30,
        workspace: Some(place.workspace.clone()),
        guest_cwd: Some(format!("/workspace/{}", place.folder)),
        exec: Some(GuestExec {
            script: format!("exec bash {TOOLS}/own/build.sh"),
            args: Vec::new(),
        }),
        extra_env: settings.map(|(key, value)| (key.to_owned(), value)).into(),
    };
    let mut command = build_exec_plan(&place.launcher, &options)?.into_tokio_command(&[]);
    command.process_group(0).stdin(std::process::Stdio::null());
    Ok(command)
}

/// Reads what the script prints: lines with `@@` are for Mesa, all others are kept for the case
/// that something goes wrong.
struct Log {
    /// How paths of the project begin. The user knows where it lies.
    project: String,
    lines: VecDeque<String>,
    tasks: u32,
    done: u32,
    percent: u8,
    file: String,
    id: String,
}

impl Log {
    fn new(project: &str) -> Self {
        Self {
            project: format!("{project}/"),
            lines: VecDeque::new(),
            tasks: 0,
            done: 0,
            percent: 0,
            file: String::new(),
            id: String::new(),
        }
    }

    fn read(&mut self, line: &str) -> Option<News> {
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
        self.lines.push_back(line.replace(&self.project, ""));
        None
    }

    fn follow(&mut self, word: &str, rest: &str) -> Option<News> {
        match word {
            "step" => {
                self.lines.clear();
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
            "fail" => return Some(self.failed(rest)),
            _ => {}
        }
        None
    }

    /// The script is gone without a last word.
    fn ended(&self) -> News {
        self.failed("Android stopped the build. The phone may have been short of memory")
    }

    fn failed(&self, what: &str) -> News {
        News::Failed(BuildProblem {
            what: what.to_owned(),
            lines: mistakes(self.lines.iter().map(String::as_str)),
        })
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
            "@@ step tools\n@@ tool Gradle 8.9\n@@ step app\n@@ tasks 4\n@@ id com.star.mesatest\n\
             > Task :app:one\n> Task :app:two UP-TO-DATE\nw: a warning\n> Task :app:three\n\
             > Task :app:four\n@@ apk /opt/a.apk\n@@ done",
        );
        let expected = [
            News::Step("tools".to_owned()),
            News::Now("Gradle 8.9".to_owned()),
            News::Step("app".to_owned()),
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
            "@@ step app\nw: file:///workspace/star/app/A.kt:1:1 old\n\
             e: file:///workspace/star/app/A.kt:9:5 Unresolved reference 'sun'.\n\
             FAILURE: Build failed with an exception.\n* What went wrong:\nCompilation error\n\
             @@ fail The app has a mistake",
        );
        assert_eq!(kotlin.what, "The app has a mistake");
        assert_eq!(kotlin.lines, ["app/A.kt:9:5 Unresolved reference 'sun'."]);
        let rust = problem(
            "@@ step rust\nwarning: unused\n --> src/a.rs:1:1\n\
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
            "@@ step app\nmuch\n* What went wrong:\nNo matching client found.\n\n* Try:\n> x\n@@ fail y",
        );
        assert_eq!(said.lines, ["No matching client found."]);
        let last = problem("@@ step tools\none\n\ntwo\n@@ fail z");
        assert_eq!(last.lines, ["one", "two"]);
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
        }
    }

    #[tokio::test]
    async fn a_script_is_followed_to_its_end() {
        let dir = tempfile::tempdir().expect("a folder");
        let (tell, mut news) = tokio::sync::mpsc::unbounded_channel();
        let mut follow = |script: &str| {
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
        let made = follow("echo '@@ step app'; echo '@@ apk /a.apk'; echo '@@ done'; sleep 60 &");
        assert_eq!(last().await, News::Step("app".to_owned()));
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
