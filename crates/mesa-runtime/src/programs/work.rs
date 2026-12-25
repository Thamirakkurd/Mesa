//! Runs `apt.sh` in one of the Linux systems, and tells how far it is.

use std::collections::VecDeque;

use tokio::io::{AsyncBufReadExt, BufReader};

use super::runner::Running;
use crate::shell::{build_exec_plan, GuestExec, LaunchOptions, ShellLauncher};
use crate::util::process::{merge_output, start};

/// Where the scripts are, seen from inside.
const SCRIPT: &str = "exec bash \"/usr/local/share/mesa/$1\" \"${@:2}\"";
/// So many lines are kept for the log.
const LAST_WORDS: usize = 20;
/// This much of the way is the download.
const LOADING: f32 = 45.0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum News {
    /// Of 100.
    Percent(u8),
    /// It takes so many megabytes more on the phone, or fewer.
    Grows(i32),
    /// A program that was looked for, and what it does.
    Found(String, String),
    /// So many parts of the script are done.
    Part(u8),
    /// Something that whoever asked for the work should know.
    Says(String),
    Done(Result<(), String>),
}

/// A script of Mesa for one of the Linux systems.
pub struct Work {
    pub launcher: ShellLauncher,
    pub script: &'static str,
    pub args: Vec<String>,
    /// Folders that it sees besides its own: `/on/the/phone:/in/linux`.
    pub binds: Vec<String>,
}

/// Do it, and end with it. `tell` hears all but the end. The work stops when this is dropped.
pub async fn run(work: Work, mut tell: impl FnMut(News)) -> Result<(), String> {
    let mut args = vec![work.script.to_owned()];
    args.extend(work.args);
    let options = LaunchOptions {
        no_seccomp: false,
        cols: 80,
        rows: 24,
        workspace: None,
        guest_cwd: Some("/root".to_owned()),
        exec: Some(GuestExec {
            script: SCRIPT.to_owned(),
            args,
        }),
        extra_env: Vec::new(),
    };
    let not_started = |err: std::io::Error| format!("Linux did not start: {err}");
    let mut plan = build_exec_plan(&work.launcher, &options).map_err(not_started)?;
    for bind in &work.binds {
        plan.bind(bind).map_err(not_started)?;
    }
    let mut command = plan.into_tokio_command(&[]);
    command.stdin(std::process::Stdio::null()).process_group(0);
    let output = merge_output(&mut command).map_err(not_started)?;
    let _running = Running(start(command).await.map_err(not_started)?);
    let mut lines = BufReader::new(output).split(b'\n');
    // The last words of apt say why something did not succeed.
    let mut last = VecDeque::new();
    while let Ok(Some(line)) = lines.next_segment().await {
        let line = String::from_utf8_lossy(&line);
        match read_line(&line) {
            // Nothing after this matters, and a program may hold the output open.
            Some(News::Done(done)) => {
                if done.is_err() {
                    let words: Vec<String> = last.into();
                    log::warn!("{} did not succeed:\n{}", work.script, words.join("\n"));
                }
                return done;
            }
            Some(news) => tell(news),
            None => {
                if last.len() == LAST_WORDS {
                    last.pop_front();
                }
                last.push_back(line.trim().to_owned());
            }
        }
    }
    Err("It ended before it was done. Try it again.".to_owned())
}

pub(super) fn read_line(line: &str) -> Option<News> {
    let line = line.trim();
    if let Some(words) = line.strip_prefix("@@ ") {
        let (what, rest) = words.split_once(' ').unwrap_or((words, ""));
        return match what {
            "done" => Some(News::Done(Ok(()))),
            "fail" => Some(News::Done(Err(rest.to_owned()))),
            "part" => rest.parse().ok().map(News::Part),
            "say" => Some(News::Says(rest.to_owned())),
            "found" => {
                let (name, about) = rest.split_once(" - ")?;
                Some(News::Found(name.to_owned(), about.to_owned()))
            }
            _ => None,
        };
    }
    if let Some(rest) = line.strip_prefix("After this operation, ") {
        let mut words = rest.split(' ');
        let number: f32 = words.next()?.replace(',', "").parse().ok()?;
        let megabytes = match words.next()? {
            "GB" => number * 1000.0,
            "MB" => number,
            _ => 1.0,
        };
        let sign = if rest.contains("freed") { -1.0 } else { 1.0 };
        return Some(News::Grows((megabytes * sign) as i32));
    }
    // `dlstatus:2:35.12:Retrieving file 2 of 30` and `pmstatus:blender:60.5:Installing blender`
    let (kind, rest) = line.split_once("status:")?;
    let percent: f32 = rest.split(':').nth(1)?.parse().ok()?;
    let percent = match kind {
        "dl" => percent / 100.0 * LOADING,
        "pm" => LOADING + percent / 100.0 * (100.0 - LOADING),
        _ => return None,
    };
    Some(News::Percent(percent.clamp(0.0, 99.0) as u8))
}
