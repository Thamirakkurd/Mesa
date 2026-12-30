//! Linux programs: the page that installs, updates and removes them, the question when somebody
//! in Linux needs one that is not there, and the Ubuntu below it all.
//!
//! Only one thing is done at a time. Whatever else is wanted meanwhile waits for its turn.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use mesa_core::now_ms;
use mesa_proto::{
    DaemonBody, Program, ProgramAsk, ProgramGroup, ProgramWork, Programs, ProgramsOp,
};
use tokio::sync::oneshot;

use super::{AuxEvent, Session};
use crate::conv_writer::ConvCmd;
use crate::files;
use crate::programs::{self, Kept, News, ProgramNeed, Work};
use crate::resources::storage;
use crate::shape;
use crate::ubuntu::{self, other_linux, ubuntu_ready, ubuntu_rootfs_dir};

/// How often it looks for newer versions automatically while somebody opens the page.
const LOOK_AGAIN: Duration = Duration::from_secs(15 * 60);
/// A "no" counts for so long. An AI that tries again at once must not ask again.
const NO_LASTS: Duration = Duration::from_secs(10 * 60);
/// Setting up Debian is this much of the first install, of 100.
const BASE_PART: u8 = 15;
const UPDATED_KEY: &str = "ubuntu_updated_at";

#[derive(Default)]
pub(super) struct ProgramsState {
    /// What the page was told last.
    shown: Programs,
    /// Those who wait for a program, by its id.
    needs: Vec<(String, ProgramNeed)>,
    asked: u32,
    refused: HashMap<String, Instant>,
    job: Option<Job>,
    number: u64,
    next: VecDeque<Task>,
    versions: programs::VersionCheck,
    looked_at: Option<Instant>,
    looking: bool,
    report_count: bool,
    updated_at: u64,
    /// This picture becomes a 3D model as soon as the 3D maker is there.
    picture: Option<Picture>,
}

/// A picture in a project, which becomes a 3D model.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Picture {
    project_id: String,
    root: PathBuf,
    /// Its place in the project.
    rel: String,
}

impl Picture {
    fn model(&self) -> String {
        let model = Path::new(&self.rel).with_extension("glb");
        model.to_string_lossy().into_owned()
    }
}

struct Job {
    task: Task,
    grows: i32,
    /// Ends it when it is dropped.
    _stop: oneshot::Sender<()>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Task {
    Install(String),
    Remove(String),
    UpdateUbuntu,
    MoveUbuntu,
    RemoveBefore,
    MakeShape(Picture),
}

impl Task {
    fn id(&self) -> &str {
        match self {
            Self::Install(id) | Self::Remove(id) => id,
            Self::MakeShape(_) => shape::ID,
            Self::UpdateUbuntu | Self::MoveUbuntu | Self::RemoveBefore => ProgramWork::UBUNTU,
        }
    }
}

/// What the work in the background tells.
#[derive(Debug)]
pub(crate) enum Told {
    News(u64, News),
    /// What it does now, and how far it is.
    Step(u64, String, u8),
    Newest(Result<programs::VersionCheck, String>),
    Found(Vec<Program>),
    /// How many megabytes the Ubuntu before takes.
    Before(u32),
}

impl Session {
    pub(super) async fn on_programs_command(&mut self, op: ProgramsOp) {
        match op {
            ProgramsOp::Look => {
                self.load_ubuntu_update().await;
                self.look_for_versions(false);
            }
            ProgramsOp::CheckUpdates => {
                self.load_ubuntu_update().await;
                self.look_for_versions(true);
            }
            ProgramsOp::Find(words) => self.find_programs(words.trim()),
            ProgramsOp::Install(id) => {
                self.want(Task::Install(programs::program_id(&id).to_owned()))
                    .await
            }
            ProgramsOp::Remove(id) => {
                self.want(Task::Remove(programs::program_id(&id).to_owned()))
                    .await
            }
            ProgramsOp::UpdateUbuntu => self.want(Task::UpdateUbuntu).await,
            ProgramsOp::MoveUbuntu => {
                self.want(Task::MoveUbuntu).await;
                // What somebody does in the terminal now would stay in the old one.
                if self.is_moving_ubuntu() {
                    self.on_kill_shell().await;
                    self.say_in_terminal(MOVING).await;
                }
            }
            ProgramsOp::Stop(id) => {
                let id = programs::program_id(&id);
                let job = self.programs.job.take_if(|job| job.task.id() == id);
                if let Some(job) = job {
                    self.keepalive_end();
                    if job.task == Task::MoveUbuntu {
                        self.reopen_terminal().await;
                    }
                }
                self.programs.next.retain(|task| task.id() != id);
                self.answer_needs(id, Err("The user has stopped it".to_owned()));
                self.begin_next().await;
            }
            ProgramsOp::Answer { number, install } => self.on_answer(number, install).await,
            ProgramsOp::MoveBack => {
                let data = self.shared.data_dir().to_path_buf();
                let done = if self.pilot.keepalive_count > 0 {
                    Err(BUSY.to_owned())
                } else {
                    ubuntu::move_back(&data)
                };
                match done {
                    Ok(()) => {
                        // Nobody knows when that one was brought up to date.
                        self.set_ubuntu_updated(0);
                        self.use_other_ubuntu().await;
                    }
                    Err(problem) => self.programs.shown.problem = problem,
                }
            }
            ProgramsOp::RemoveBefore => self.want(Task::RemoveBefore).await,
            ProgramsOp::MakeShape { project_id, rel } => self.make_shape(project_id, rel).await,
        }
        self.show_programs().await;
    }

    /// Without the 3D maker, the user is asked first whether to install it.
    async fn make_shape(&mut self, project_id: String, rel: String) {
        let Some((project_id, _, root)) = self.project_root(&project_id).await else {
            return self
                .emit_notice("files", false, "This project is gone")
                .await;
        };
        let picture = Picture {
            project_id,
            root,
            rel,
        };
        if shape::is_there(self.shared.data_dir()) {
            return self.want(Task::MakeShape(picture)).await;
        }
        self.programs.picture = Some(picture);
        if self.programs.shown.ask.is_none() {
            self.programs.asked += 1;
            let (number, program) = (self.programs.asked, self.program(shape::ID));
            self.programs.shown.ask = Some(ProgramAsk { number, program });
        }
    }

    async fn want(&mut self, task: Task) {
        self.programs.shown.problem.clear();
        let is_running = self
            .programs
            .job
            .as_ref()
            .is_some_and(|job| job.task == task);
        if !is_running && !self.programs.next.contains(&task) {
            self.programs.next.push_back(task);
        }
        self.begin_next().await;
    }

    async fn begin_next(&mut self) {
        while self.programs.job.is_none() {
            let Some(task) = self.programs.next.pop_front() else {
                break;
            };
            if let Err(problem) = self.begin(task.clone()) {
                self.answer_needs(task.id(), Err(problem.clone()));
                self.programs.shown.problem = problem;
            }
        }
        self.show_programs().await;
    }

    fn begin(&mut self, task: Task) -> Result<(), String> {
        let data = self.shared.data_dir().to_path_buf();
        let launcher = self.shared.launcher().filter(|_| ubuntu_ready(&data));
        let launcher = launcher.ok_or("Ubuntu has to be set up first")?;
        let transport = Arc::clone(&self.shared.transport);
        let debian = other_linux(&launcher, &programs::folder(&data));
        self.programs.number += 1;
        let number = self.programs.number;
        let tx = self.aux_tx.clone();
        let tell = move |told: Told| {
            let _ = tx.send(AuxEvent::Programs(told));
        };
        let jobs = self.shared.guest_jobs();
        let news = tell.clone();
        let news = move |one: News| news(Told::News(number, one));
        let step = tell.clone();
        let step =
            move |what: &str, percent: u8| step(Told::Step(number, what.to_owned(), percent));
        let mut update_to = None;
        let what = match &task {
            // It looks itself how much room it needs: a part may be there from before.
            Task::Install(id) if id == shape::ID => "Downloading",
            Task::MakeShape(_) => "Looking at the picture",
            Task::Install(id) => {
                let program = self.program(id);
                let needed = u64::from(program.download_mb + program.size_mb) * 1_000_000;
                storage::check_room(&data, needed)?;
                if program.has_update() {
                    update_to = Some(program.newest.clone());
                }
                match program.is_there() {
                    true => "Updating",
                    false => "Installing",
                }
            }
            Task::Remove(_) => "Removing",
            Task::UpdateUbuntu => "Updating",
            Task::MoveUbuntu if self.pilot.keepalive_count > 0 => return Err(BUSY.to_owned()),
            Task::MoveUbuntu => "Downloading",
            Task::RemoveBefore => "Deleting",
        };
        let (stop, stopped) = oneshot::channel();
        let does = task.clone();
        tokio::spawn(async move {
            let work = async {
                match does {
                    Task::Install(id) if id == shape::ID => {
                        shape::install(&data, |percent| news(News::Percent(percent))).await?;
                        news(News::Grows(shape::MEGABYTES as i32));
                        Ok(())
                    }
                    Task::Remove(id) if id == shape::ID => shape::remove(&data).await,
                    Task::MakeShape(picture) => {
                        let front = files::safe_join(&picture.root, &picture.rel)?;
                        let to = files::safe_join(&picture.root, &picture.model())?;
                        let pictures = shape::Pictures::beside(&front);
                        shape::make(&data, transport, pictures, &to, &step).await
                    }
                    Task::Install(id) => {
                        let is_new = !programs::folder(&data).join("etc/debian_version").exists();
                        programs::ensure_debian(&data, |percent| {
                            step("Setting up Debian", percent / (100 / BASE_PART));
                        })
                        .await?;
                        programs::furnish(&data).map_err(|err| err.to_string())?;
                        let from = if is_new { BASE_PART } else { 0 };
                        step(what, from);
                        let mut args = match update_to {
                            Some(version) => vec!["update".to_owned(), version],
                            None => vec!["install".to_owned()],
                        };
                        args.extend(programs::packages(&id));
                        let work = Work {
                            launcher: debian,
                            script: "apt.sh",
                            args,
                            binds: Vec::new(),
                        };
                        programs::run_work(work, |one| match one {
                            News::Percent(percent) => {
                                let left = u32::from(100 - from) * u32::from(percent) / 100;
                                news(News::Percent(from + left as u8));
                            }
                            other => news(other),
                        })
                        .await
                    }
                    Task::Remove(id) => {
                        programs::furnish(&data).map_err(|err| err.to_string())?;
                        let mut args = vec!["remove".to_owned()];
                        args.extend(programs::packages(&id));
                        let work = Work {
                            launcher: debian,
                            script: "apt.sh",
                            args,
                            binds: Vec::new(),
                        };
                        programs::run_work(work, &news).await
                    }
                    Task::UpdateUbuntu => {
                        let _only = jobs.lock_for_install().await;
                        let work = Work {
                            launcher: other_linux(&launcher, &ubuntu_rootfs_dir(&data)),
                            script: "apt.sh",
                            args: vec!["upgrade".to_owned()],
                            binds: Vec::new(),
                        };
                        programs::run_work(work, &news).await
                    }
                    Task::MoveUbuntu => {
                        let _only = jobs.lock_for_install().await;
                        let broken = ubuntu::move_on(&data, &launcher, &step).await?;
                        if !broken.is_empty() {
                            news(News::Says(broken.join(", ")));
                        }
                        Ok(())
                    }
                    Task::RemoveBefore => {
                        let done = move || ubuntu::remove_before(&data);
                        let done = tokio::task::spawn_blocking(done).await;
                        done.unwrap_or_else(|err| Err(err.to_string()))
                    }
                }
            };
            tokio::select! {
                done = work => news(News::Done(done)),
                // Nobody sends anything here. It is dropped when the work is to end.
                _ = stopped => {}
            }
        });
        self.keepalive_begin();
        self.programs.shown.work = Some(ProgramWork {
            id: task.id().to_owned(),
            what: what.to_owned(),
            percent: 0,
        });
        self.programs.job = Some(Job {
            task,
            grows: 0,
            _stop: stop,
        });
        Ok(())
    }

    pub(super) async fn on_programs_told(&mut self, told: Told) {
        match told {
            Told::Newest(result) => {
                self.programs.looking = false;
                let manual = std::mem::take(&mut self.programs.shown.checking);
                self.programs.report_count = manual && result.is_ok();
                match result {
                    Ok(check) => {
                        self.programs.looked_at = check.failed.is_empty().then(Instant::now);
                        self.programs.versions = check;
                    }
                    Err(err) => {
                        log::warn!("Programs version check failed: {err}");
                        self.programs.looked_at = None;
                        if manual {
                            self.programs.shown.problem =
                                "Could not check for updates. Is the phone online?".to_owned();
                        }
                    }
                }
                self.show_programs().await;
            }
            Told::Found(found) => {
                self.programs.shown.found = found;
                self.show_programs().await;
            }
            Told::Before(megabytes) => {
                self.programs.shown.ubuntu.before_mb = megabytes;
                self.show_programs().await;
            }
            Told::Step(number, what, percent) if number == self.programs.number => {
                self.on_step(Some(what), percent).await;
            }
            Told::News(number, news) if number == self.programs.number => match news {
                News::Percent(percent) => self.on_step(None, percent).await,
                News::Grows(megabytes) => {
                    if let Some(job) = &mut self.programs.job {
                        job.grows += megabytes;
                    }
                }
                News::Says(names) => {
                    let text = format!("Ubuntu is new. These do not start in it yet: {names}");
                    self.emit_notice("programs", false, text).await;
                }
                News::Done(done) => self.on_done(done).await,
                News::Part(_) | News::Found(..) => {}
            },
            // Of work that was stopped.
            _ => {}
        }
    }

    async fn on_step(&mut self, what: Option<String>, percent: u8) {
        let Some(work) = &mut self.programs.shown.work else {
            return;
        };
        let what = what.unwrap_or_else(|| work.what.clone());
        if work.what == what && work.percent >= percent {
            return;
        }
        let is_next = work.percent / 10 != percent / 10;
        (work.what, work.percent) = (what, percent);
        let (id, line) = (work.id.clone(), format!("{} {percent} %", work.what));
        if is_next {
            for (_, need) in self.programs.needs.iter().filter(|(of, _)| *of == id) {
                let _ = need.tell.send(line.clone());
            }
        }
        // Nothing else has changed, and this comes often.
        let shown = self.programs.shown.clone();
        self.emit(DaemonBody::Programs(shown)).await;
    }

    async fn on_done(&mut self, done: Result<(), String>) {
        let Some(job) = self.programs.job.take() else {
            return;
        };
        self.keepalive_end();
        let data = self.shared.data_dir().to_path_buf();
        self.programs.shown.problem = done.clone().err().unwrap_or_default();
        match (&job.task, &done) {
            (Task::Install(id), Ok(())) => {
                let program = self.program(id);
                let mut kept = Kept::read(&data);
                let old = kept.iter().position(|one| one.id == *id);
                let old = old.map(|at| kept.swap_remove(at));
                let before = old.map_or(0, |one| one.size_mb);
                let size = i64::from(before) + i64::from(job.grows);
                kept.push(Kept {
                    id: id.clone(),
                    about: match programs::by_id(id) {
                        Some(_) => String::new(),
                        None => program.about.clone(),
                    },
                    size_mb: u32::try_from(size.max(1)).unwrap_or(1),
                });
                if let Err(err) = Kept::write(&data, &kept) {
                    log::warn!("the list of programs could not be written: {err}");
                }
                if !self.shared.host_status().ui_foreground {
                    let text = format!("{} is ready", program.name);
                    self.post_notification("Programs", &text).await;
                }
            }
            (Task::Remove(id), Ok(())) => {
                let mut kept = Kept::read(&data);
                kept.retain(|one| one.id != *id);
                if let Err(err) = Kept::write(&data, &kept) {
                    log::warn!("the list of programs could not be written: {err}");
                }
            }
            (Task::MakeShape(picture), Ok(())) => {
                let model = picture.model();
                if !self.shared.host_status().ui_foreground {
                    let text = format!("{model} is ready");
                    self.post_notification("3D maker", &text).await;
                }
                self.show_new_file(&picture.project_id, &model).await;
            }
            (Task::MakeShape(_), Err(why)) => {
                self.emit_notice("programs", false, why.clone()).await;
            }
            (Task::UpdateUbuntu, Ok(())) => self.set_ubuntu_updated(now_ms()),
            (Task::MoveUbuntu, Ok(())) => {
                self.set_ubuntu_updated(now_ms());
                self.use_other_ubuntu().await;
            }
            (Task::MoveUbuntu, Err(_)) => self.reopen_terminal().await,
            _ => {}
        }
        self.shared.write_doors();
        if job.task == Task::Install(shape::ID.to_owned()) {
            let picture = self.programs.picture.take().filter(|_| done.is_ok());
            self.programs.next.extend(picture.map(Task::MakeShape));
        }
        if !matches!(job.task, Task::MakeShape(_)) {
            self.answer_needs(job.task.id(), done);
        }
        self.begin_next().await;
    }

    /// Everything that Mesa starts from now on is in the Ubuntu that is in use.
    async fn use_other_ubuntu(&mut self) {
        self.shared.activate_ubuntu_rootfs();
        self.open_cli = None;
        // Tells the page which one it is now.
        self.ensure_ubuntu(false);
        self.sync_mcp_configs().await;
        self.sync_skill_configs().await;
        // The terminal still is in the other one, or was closed for the move.
        self.reopen_terminal().await;
        self.refresh_dev_tools().await;
        self.refresh_all_harnesses();
    }

    /// Whatever begins in Ubuntu now would stay behind.
    pub(super) fn is_moving_ubuntu(&self) -> bool {
        let job = self.programs.job.as_ref();
        job.is_some_and(|job| job.task == Task::MoveUbuntu)
    }

    // ---- somebody in Linux needs a program ----

    pub(super) async fn on_program_need(&mut self, need: ProgramNeed) {
        let entry = match need.is_package {
            true => programs::by_id(programs::program_id(&need.name)),
            false => programs::by_command(&need.name),
        };
        let id = entry.map_or_else(|| need.name.clone(), |entry| entry.id.to_owned());
        let is_name = id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"+-.".contains(&byte));
        if !is_name || id.is_empty() || id.starts_with(['-', '.']) {
            let _ = need.done.send(Err(format!("{id} is no name of a program")));
            return;
        }
        let program = self.program(&id);
        if program.is_there() && need.is_package {
            let _ = need.done.send(Ok(()));
            return;
        }
        self.programs
            .refused
            .retain(|_, at| at.elapsed() < NO_LASTS);
        if self.programs.refused.contains_key(&id) {
            let _ = need.done.send(Err(refusal(&program.name)));
            return;
        }
        let is_coming = Task::Install(id.clone());
        let is_coming = self.programs.next.contains(&is_coming)
            || self
                .programs
                .job
                .as_ref()
                .is_some_and(|job| job.task == is_coming);
        let line = if is_coming {
            format!("{} is being installed.", program.name)
        } else {
            format!(
                "{} is not installed. Mesa is asking the user now.",
                program.name
            )
        };
        let _ = need.tell.send(format!(
            "{line} If this command is stopped before it is done, run it again."
        ));
        self.programs.needs.push((id, need));
        if !is_coming {
            self.ask_next().await;
        }
    }

    /// Ask the user about the next program that somebody waits for.
    async fn ask_next(&mut self) {
        if self.programs.shown.ask.is_some() {
            return;
        }
        let state = &self.programs;
        let coming: HashSet<&str> = state.next.iter().map(Task::id).collect();
        let running = state.job.as_ref().map(|job| job.task.id());
        let is_open = |id: &str| !coming.contains(id) && running != Some(id);
        let next = state.needs.iter().find(|(id, _)| is_open(id));
        let Some(id) = next.map(|(id, _)| id.clone()) else {
            return;
        };
        let program = self.program(&id);
        self.look_for_versions(false);
        self.programs.asked += 1;
        if !self.shared.host_status().ui_foreground {
            let text = format!("The AI needs {}. Shall Mesa install it?", program.name);
            self.post_notification("Install a program?", &text).await;
        }
        let number = self.programs.asked;
        self.programs.shown.ask = Some(ProgramAsk { number, program });
        self.show_programs().await;
    }

    async fn on_answer(&mut self, number: u32, install: bool) {
        let ask = self.programs.shown.ask.take_if(|ask| ask.number == number);
        let Some(ask) = ask else {
            return;
        };
        let (id, name) = (ask.program.id, ask.program.name);
        if install {
            self.want(Task::Install(id)).await;
        } else {
            // The user may tap the button again at once, and an AI may not.
            let was_a_tap = id == shape::ID && self.programs.picture.take().is_some();
            if !was_a_tap {
                self.programs.refused.insert(id.clone(), Instant::now());
            }
            self.answer_needs(&id, Err(refusal(&name)));
        }
        self.ask_next().await;
    }

    fn answer_needs(&mut self, id: &str, done: Result<(), String>) {
        let needs = std::mem::take(&mut self.programs.needs);
        for (of, need) in needs {
            if of == id {
                let _ = need.done.send(done.clone());
            } else {
                self.programs.needs.push((of, need));
            }
        }
    }

    // ---- the page ----

    async fn show_programs(&mut self) {
        let data = self.shared.data_dir().to_path_buf();
        let (kept, installed) = (Kept::read(&data), programs::installed(&data));
        let known = programs::known().iter().map(|entry| entry.id.to_owned());
        let others = kept.iter().map(|one| one.id.clone());
        let others = others.filter(|id| programs::by_id(id).is_none());
        let list = known.chain(others);
        let list = list
            .map(|id| self.describe(&id, &kept, &installed))
            .collect();
        let asked = self.programs.shown.ask.as_ref();
        let asked = asked.map(|ask| self.describe(&ask.program.id, &kept, &installed));
        let state = &mut self.programs;
        if let (Some(ask), Some(program)) = (&mut state.shown.ask, asked) {
            ask.program = program;
        }
        state.shown.list = list;
        state.shown.check_note = state.versions.note(&state.shown.list, state.report_count);
        state.shown.waiting = state.next.iter().map(|task| task.id().to_owned()).collect();
        if state.job.is_none() {
            state.shown.work = None;
        }
        state.shown.free_bytes = storage::free_and_total(&data).map_or(0, |(free, _)| free);
        let old = std::mem::take(&mut state.shown.ubuntu);
        state.shown.ubuntu = ubuntu::ubuntu_state(&data);
        state.shown.ubuntu.updated_at = state.updated_at;
        if state.shown.ubuntu.before == old.before {
            state.shown.ubuntu.before_mb = old.before_mb;
        } else if let Some(folder) = ubuntu::ubuntu_before(&data) {
            // Counting takes a while, and the other Ubuntu does not change.
            let tx = self.aux_tx.clone();
            tokio::task::spawn_blocking(move || {
                let megabytes = (storage::size(&folder) / 1_000_000) as u32;
                let _ = tx.send(AuxEvent::Programs(Told::Before(megabytes)));
            });
        }
        let shown = state.shown.clone();
        self.emit(DaemonBody::Programs(shown)).await;
    }

    /// A page that was opened again shows what goes on.
    pub(super) async fn emit_programs(&self) {
        let shown = &self.programs.shown;
        if shown.ask.is_some() || shown.work.is_some() {
            self.emit(DaemonBody::Programs(shown.clone())).await;
        }
    }

    fn program(&self, id: &str) -> Program {
        let data = self.shared.data_dir();
        self.describe(id, &Kept::read(data), &programs::installed(data))
    }

    fn describe(&self, id: &str, kept: &[Kept], installed: &HashMap<String, String>) -> Program {
        let entry = programs::by_id(id);
        let mine = kept.iter().find(|one| one.id == id);
        let found = self.programs.shown.found.iter().find(|one| one.id == id);
        let mut program = match (entry, found) {
            (Some(entry), _) => entry.program(),
            (None, Some(found)) => found.clone(),
            (None, None) => Program {
                id: id.to_owned(),
                name: id.to_owned(),
                about: mine.map(|one| one.about.clone()).unwrap_or_default(),
                group: ProgramGroup::Other,
                ..Program::default()
            },
        };
        let first = entry.map_or(id, |entry| entry.packages[0]);
        // Debian brings some of them for others. Only what the user wanted counts.
        if let Some(mine) = mine {
            program.version = installed.get(first).cloned().unwrap_or_default();
            program.size_mb = mine.size_mb;
            program.chip = programs::chip_of(self.shared.data_dir(), id);
        }
        program.newest = self
            .programs
            .versions
            .available
            .get(first)
            .cloned()
            .unwrap_or_default();
        program
    }

    fn look_for_versions(&mut self, force: bool) {
        let is_fresh = |at: Instant| at.elapsed() < LOOK_AGAIN;
        if force {
            self.programs.shown.checking = true;
            self.programs.shown.problem.clear();
        }
        if self.programs.looking || (!force && self.programs.looked_at.is_some_and(is_fresh)) {
            return;
        }
        self.programs.looking = true;
        let known = programs::known()
            .iter()
            .map(|entry| entry.packages[0].to_owned());
        let mine = Kept::read(self.shared.data_dir());
        let mine = mine.into_iter().map(|one| one.id);
        let mine = mine.filter(|id| programs::by_id(id).is_none());
        let packages: Vec<String> = known.chain(mine).collect();
        let tx = self.aux_tx.clone();
        tokio::spawn(async move {
            let result = programs::newest(&packages).await;
            let _ = tx.send(AuxEvent::Programs(Told::Newest(result)));
        });
    }

    fn find_programs(&mut self, words: &str) {
        self.programs.shown.found.clear();
        let data = self.shared.data_dir().to_path_buf();
        let debian = programs::folder(&data);
        let launcher = self.shared.launcher();
        let launcher = launcher.filter(|_| debian.join("etc/debian_version").exists());
        let (Some(launcher), false) = (launcher, words.is_empty()) else {
            return;
        };
        let work = Work {
            launcher: other_linux(&launcher, &debian),
            script: "apt.sh",
            args: vec!["find".to_owned(), words.to_owned()],
            binds: Vec::new(),
        };
        let tx = self.aux_tx.clone();
        tokio::spawn(async move {
            let mut found = Vec::new();
            let done = programs::run_work(work, |news| {
                if let News::Found(name, about) = news {
                    found.push(Program {
                        id: programs::program_id(&name).to_owned(),
                        name,
                        about,
                        ..Program::default()
                    });
                }
            });
            if done.await.is_ok() {
                let _ = tx.send(AuxEvent::Programs(Told::Found(found)));
            }
        });
    }

    async fn load_ubuntu_update(&mut self) {
        if self.programs.updated_at == 0 {
            let at = self.stored(UPDATED_KEY).await;
            self.programs.updated_at = at.and_then(|at| at.parse().ok()).unwrap_or(0);
        }
    }

    fn set_ubuntu_updated(&mut self, at: u64) {
        self.programs.updated_at = at;
        self.conv(ConvCmd::SetMeta {
            key: UPDATED_KEY.to_owned(),
            value: Some(at.to_string()),
        });
    }
}

/// Why nothing can begin in Ubuntu while it moves.
pub(super) const MOVING: &str =
    "Mesa goes over to the newer Ubuntu now. Try it again when that is done.";
const BUSY: &str = "An AI is working now. Wait until it is done, or stop it first.";

fn refusal(name: &str) -> String {
    format!(
        "The user does not want to install {name} now. Do it another way, or ask the user first."
    )
}
