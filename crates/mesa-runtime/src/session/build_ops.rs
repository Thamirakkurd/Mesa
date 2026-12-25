//! The app of a project as a real app: builds its test app on the phone and hands it over to
//! Android, which asks the user before it installs it.

use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime};

use mesa_proto::{BuildProblem, BuildStep, DaemonBody, StepState, TestApp, TestAppOp, TestStage};

use super::{AuxEvent, Session};
use crate::build::{self, Buildable, News, Plan, Recipe};
use crate::resources::{memory, storage::check_room};
use crate::ubuntu::{links, ubuntu_ready, ubuntu_rootfs_dir};

/// What building takes besides the tools, and what a whole recipe takes.
const ROOM_MB: u32 = 400;
const RECIPE_ROOM_MB: u32 = 2500;
/// The name that Android's answers about the test app carry.
pub(super) const SCOPE: &str = "test_app";
/// Android says whether a test app of an earlier day is still on the phone.
pub(super) const THERE: &str = "test_app_there";

/// The test app that was looked at last.
#[derive(Default)]
pub(super) struct TestAppState {
    pub app: TestApp,
    pub project_id: String,
    folder: String,
    plan: Plan,
    /// The build that runs, and which one it is.
    running: Option<build::Build>,
    number: u32,
    /// When the step that runs now began, and when the whole build did.
    began: Option<Instant>,
    started: Option<Instant>,
    /// What Android calls the test app.
    pub id: String,
    /// The phone has it, maybe an older one than the last that was built.
    pub is_there: bool,
    /// When the build of the one on the phone began, and that of the newest one. Code that is
    /// newer is not in it.
    pub built: Option<SystemTime>,
    building: Option<SystemTime>,
    /// Another project is open now. Its page must not show this app.
    is_elsewhere: bool,
}

impl Session {
    pub(super) async fn on_test_app(&mut self, op: TestAppOp) {
        match op {
            TestAppOp::Look => {
                self.look_at_test_app().await;
            }
            TestAppOp::Build => self.build_test_app().await,
            TestAppOp::Stop => {
                if self.test_app.running.take().is_some() {
                    self.keepalive_end();
                    self.look_at_test_app().await;
                }
            }
            TestAppOp::Install => {
                if self.test_app.app.stage == TestStage::Ready {
                    self.install_test_app().await;
                }
            }
            TestAppOp::Open => {
                let _ = self
                    .shared
                    .transport
                    .host_request("open_app", &self.test_app.id);
            }
            TestAppOp::RemoveTools => self.remove_build_tools().await,
        }
    }

    async fn install_test_app(&mut self) {
        let file = test_app_file(self.shared.data_dir());
        let asked = self
            .shared
            .transport
            .host_request("install_app", &file.to_string_lossy());
        match asked {
            Ok(_) => self.set_test_stage(TestStage::Installing).await,
            Err(err) => {
                self.test_app.app.note = format!("Android could not be asked: {err}");
                self.tell_test_app(TestStage::Ready).await;
            }
        }
    }

    /// Say how the test app of the open project is.
    pub(super) async fn look_at_test_app(&mut self) -> TestStage {
        let id = self.active_project_id().await;
        let (Some(id), Some(folder)) = (id, self.active_project_dir().await) else {
            self.emit(DaemonBody::TestApp(TestApp::default())).await;
            return TestStage::NoApp;
        };
        let is_known = self.test_app.project_id == id;
        self.test_app.is_elsewhere = self.test_app.running.is_some() && !is_known;
        if self.test_app.is_elsewhere {
            let mut app = self.read_test_app(&folder).await.0;
            if app.stage != TestStage::NoApp {
                let other = &self.test_app.app.name;
                app.stage = TestStage::Cannot(format!("Mesa is building {other} now."));
            }
            let stage = app.stage.clone();
            self.emit(DaemonBody::TestApp(app)).await;
            return stage;
        }
        let has_news = !matches!(
            self.test_app.app.stage,
            TestStage::NoApp
                | TestStage::New { .. }
                | TestStage::Cannot(_)
                | TestStage::Building(_)
        );
        if !(is_known && (has_news || self.test_app.running.is_some())) {
            let (app, plan) = self.read_test_app(&folder).await;
            let rootfs = ubuntu_rootfs_dir(self.shared.data_dir());
            let installed = build::installed(&rootfs, &folder);
            let (id_on_phone, built) = installed.unzip();
            self.test_app = TestAppState {
                app,
                plan,
                folder,
                project_id: id,
                number: self.test_app.number,
                id: id_on_phone.unwrap_or_default(),
                built,
                ..TestAppState::default()
            };
        }
        if !self.test_app.id.is_empty() {
            // The user may have removed it. The answer comes as a notice.
            let _ = self
                .shared
                .transport
                .host_request("app_there", &self.test_app.id);
        }
        self.emit(DaemonBody::TestApp(self.test_app.app.clone()))
            .await;
        self.test_app.app.stage.clone()
    }

    /// Android knows whether the test app is on the phone.
    pub(super) async fn on_test_app_there(&mut self, is_there: bool, id: &str) {
        if id != self.test_app.id {
            return;
        }
        self.test_app.is_there = is_there;
        let stage = &self.test_app.app.stage;
        if is_there {
            if matches!(stage, TestStage::New { .. }) {
                self.set_test_stage(TestStage::Installed).await;
            }
            self.show_app().await;
        } else if *stage == TestStage::Installed {
            let rootfs = ubuntu_rootfs_dir(self.shared.data_dir());
            build::forget_installed(&rootfs, &self.test_app.folder);
            self.test_app.app.stage = TestStage::NoApp;
            self.look_at_test_app().await;
        }
    }

    /// Read from the code of a project what its app needs.
    async fn read_test_app(&self, folder: &str) -> (TestApp, Plan) {
        let root = self.shared.workspace_root().join(folder);
        let rootfs = ubuntu_rootfs_dir(self.shared.data_dir());
        let project = folder.to_owned();
        let read = move || match Plan::read(&root) {
            Buildable::Yes(plan) => {
                let app = TestApp {
                    name: plan.name.clone(),
                    test_name: plan.test_name(),
                    icon: plan.icon.clone(),
                    is_game: plan.is_game,
                    stage: TestStage::New {
                        tools_mb: plan.missing_mb(&rootfs),
                        parts: plan.recipe.as_ref().map_or(Vec::new(), Recipe::jobs),
                        minutes: build::last_minutes(&rootfs, &project),
                    },
                    ..TestApp::default()
                };
                (app, *plan)
            }
            Buildable::No { name, why } => {
                let app = TestApp {
                    name,
                    stage: TestStage::Cannot(why),
                    ..TestApp::default()
                };
                (app, Plan::default())
            }
            Buildable::NoApp => <(TestApp, Plan)>::default(),
        };
        tokio::task::spawn_blocking(read).await.unwrap_or_default()
    }

    pub(super) async fn build_test_app(&mut self) {
        if self.test_app.running.is_some() {
            return;
        }
        // The code may have changed since the last look.
        let is_there = self.test_app.is_there;
        self.test_app.app.stage = TestStage::NoApp;
        self.look_at_test_app().await;
        self.test_app.is_there = is_there;
        let TestStage::New { tools_mb, .. } = self.test_app.app.stage else {
            return;
        };
        let data = self.shared.data_dir().to_path_buf();
        let own_room = match &self.test_app.plan.recipe {
            Some(_) => RECIPE_ROOM_MB,
            None => ROOM_MB,
        };
        let room = u64::from(tools_mb + own_room) * 1_000_000;
        let problem = match (self.shared.launcher(), check_room(&data, room)) {
            (Some(launcher), Ok(())) if ubuntu_ready(&data) => {
                let free = memory::free_and_total().map_or(0, |(free, _)| free);
                let key = self.shared.pilot().github_token();
                let github = (!key.is_empty()).then(|| (self.http_client(), key));
                let place = build::Place {
                    launcher,
                    rootfs: ubuntu_rootfs_dir(&data),
                    workspace: self.shared.workspace_root(),
                    folder: self.test_app.folder.clone(),
                    heap_mb: build::heap_mb(free),
                    hands: build::hands(free),
                    github,
                };
                self.start_build(place).await;
                return;
            }
            (Some(_), Err(problem)) if ubuntu_ready(&data) => problem,
            _ => "Install Ubuntu first: Settings, under Terminal.".to_owned(),
        };
        self.set_test_stage(TestStage::Failed(BuildProblem {
            what: problem,
            ours: true,
            ..BuildProblem::default()
        }))
        .await;
    }

    async fn start_build(&mut self, place: build::Place) {
        self.keepalive_begin();
        let state = &mut self.test_app;
        state.number += 1;
        let (tell, number) = (self.aux_tx.clone(), state.number);
        state.running = Some(build::build(&state.plan, place, move |news| {
            let _ = tell.send(AuxEvent::TestApp(number, news));
        }));
        state.started = Some(Instant::now());
        state.building = Some(SystemTime::now());
        let parts = match &state.plan.recipe {
            Some(recipe) => recipe.jobs(),
            None if state.plan.rust.is_empty() => vec!["App".to_owned()],
            None => vec!["Rust part".to_owned(), "App".to_owned()],
        };
        let names = [vec!["Tools".to_owned()], parts, vec!["Install".to_owned()]].concat();
        let steps = names.into_iter().map(|name| BuildStep {
            name,
            ..BuildStep::default()
        });
        let steps = steps.collect();
        self.set_test_stage(TestStage::Building(steps)).await;
    }

    pub(super) async fn on_build_news(&mut self, number: u32, news: News) {
        let state = &mut self.test_app;
        if number != state.number || state.running.is_none() {
            return;
        }
        match news {
            News::Made { file, id } => {
                state.id = id;
                let minutes = state
                    .started
                    .map_or(0, |at| at.elapsed().as_secs().div_ceil(60));
                let rootfs = ubuntu_rootfs_dir(self.shared.data_dir());
                build::note_minutes(&rootfs, &state.folder, minutes as u32);
                self.take_test_app(&file).await;
            }
            News::Failed(problem) => {
                self.build_ended(TestStage::Failed(problem)).await;
            }
            news => {
                let TestStage::Building(steps) = &mut state.app.stage else {
                    return;
                };
                go_on(steps, &mut state.began, news);
                if !state.is_elsewhere {
                    let steps = steps.clone();
                    self.emit(DaemonBody::TestAppSteps(steps)).await;
                }
            }
        }
    }

    /// Copy what was made out of Ubuntu, to where Android may read it.
    async fn take_test_app(&mut self, file: &str) {
        let data = self.shared.data_dir().to_path_buf();
        let from = ubuntu_rootfs_dir(&data).join(file.trim_start_matches('/'));
        let copy = move || {
            let to = test_app_file(&data);
            std::fs::create_dir_all(to.parent().unwrap_or(&data))?;
            std::fs::copy(from, to)
        };
        let copied = tokio::task::spawn_blocking(copy).await;
        let stage = match copied.map_err(std::io::Error::other).and_then(|done| done) {
            Ok(_) => TestStage::Ready,
            Err(err) => TestStage::Failed(BuildProblem {
                what: format!("The app was made, but could not be copied: {err}"),
                ours: true,
                ..BuildProblem::default()
            }),
        };
        let is_made = stage == TestStage::Ready;
        self.build_ended(stage).await;
        if is_made && self.is_at_app() && self.shared.host_status().ui_foreground {
            // The user waits for it.
            self.install_test_app().await;
        }
    }

    async fn build_ended(&mut self, stage: TestStage) {
        self.test_app.running = None;
        self.keepalive_end();
        let name = self.test_app.app.test_name.clone();
        let (title, body) = match &stage {
            TestStage::Failed(_) => (
                format!("{name} was not built"),
                "Draft UI shows why.".to_owned(),
            ),
            _ => (
                format!("{name} is ready"),
                "Open Draft UI to install it.".to_owned(),
            ),
        };
        if !self.shared.host_status().ui_foreground {
            self.post_notification(&title, &body).await;
        } else if !self.is_at_app() {
            // The user is in the chat. Draft UI itself shows it on its button.
            let is_ready = !matches!(stage, TestStage::Failed(_));
            let text = format!("{title}. {body}");
            self.emit_notice(SCOPE, is_ready, text).await;
        }
        self.set_test_stage(stage).await;
    }

    /// Android tells how installing went.
    pub(super) async fn on_test_app_notice(&mut self, ok: bool, text: String) {
        if self.test_app.app.stage != TestStage::Installing {
            return;
        }
        if ok {
            let state = &mut self.test_app;
            state.is_there = true;
            state.built = state.building.take();
            if let Some(built) = state.built {
                let rootfs = ubuntu_rootfs_dir(self.shared.data_dir());
                build::note_installed(&rootfs, &state.folder, &state.id, built);
            }
            self.set_test_stage(TestStage::Installed).await;
            self.on_app_installed().await;
            return;
        }
        self.test_app.app.note = text;
        self.tell_test_app(TestStage::Ready).await;
    }

    async fn set_test_stage(&mut self, stage: TestStage) {
        self.test_app.app.note.clear();
        self.tell_test_app(stage).await;
    }

    async fn tell_test_app(&mut self, stage: TestStage) {
        self.test_app.app.stage = stage;
        if !self.test_app.is_elsewhere {
            self.emit(DaemonBody::TestApp(self.test_app.app.clone()))
                .await;
        }
    }

    async fn remove_build_tools(&mut self) {
        if self.test_app.running.is_some() {
            let text = "Mesa is building an app with them now.";
            self.emit_notice(SCOPE, false, text).await;
            return;
        }
        let rootfs = ubuntu_rootfs_dir(self.shared.data_dir());
        let tools = rootfs.join(&build::TOOLS[1..]);
        let removed = tokio::task::spawn_blocking(move || links::remove_tree(&rootfs, &tools));
        if let Err(err) = removed.await.map_err(std::io::Error::other).and_then(|r| r) {
            let text = format!("Not everything could be removed: {err}");
            self.emit_notice(SCOPE, false, text).await;
        }
        self.on_storage(false).await;
    }
}

/// The only place besides updates from which Mesa hands an app to Android.
fn test_app_file(data: &Path) -> PathBuf {
    data.join("updates").join("test-app.apk")
}

/// Bring the steps up to date. `began`: when the one that runs now did.
pub(super) fn go_on(steps: &mut [BuildStep], began: &mut Option<Instant>, news: News) {
    if let News::Step(name) = &news {
        // A recipe may have a part that is called as one of Mesa's own.
        let is_next = |step: &BuildStep| step.state == StepState::Waiting && step.name == *name;
        let Some(at) = steps.iter().position(is_next) else {
            return;
        };
        for step in &mut steps[..at] {
            step.state = StepState::Done;
            step.now.clear();
        }
        steps[at].state = StepState::Running;
        *began = Some(Instant::now());
        return;
    }
    let mut all = steps.iter_mut();
    let Some(step) = all.find(|step| step.state == StepState::Running) else {
        return;
    };
    match news {
        News::Now(what) => {
            step.now = what;
            step.percent = 0;
        }
        News::Percent(percent) => step.percent = percent,
        _ => step.seconds = began.map_or(0, |began| began.elapsed().as_secs() as u32),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_follow_each_other() {
        let names = ["Tools", "Tools", "app", "Install"];
        let mut steps: Vec<BuildStep> = names
            .map(|name| BuildStep {
                name: name.to_owned(),
                ..BuildStep::default()
            })
            .into();
        let mut began = None;
        let mut hear = |news: News| go_on(&mut steps, &mut began, news);
        // Nothing runs yet.
        hear(News::Tick);
        hear(News::Step("Tools".to_owned()));
        hear(News::Now("Gradle 8.9".to_owned()));
        hear(News::Tick);
        // This one is the project's own.
        hear(News::Step("Tools".to_owned()));
        hear(News::Now("Make a tool".to_owned()));
        hear(News::Step("app".to_owned()));
        hear(News::Percent(40));
        let states = steps.iter().map(|step| step.state).collect::<Vec<_>>();
        use StepState::{Done, Running, Waiting};
        assert_eq!(states, [Done, Done, Running, Waiting]);
        assert_eq!((steps[0].now.as_str(), steps[2].percent), ("", 40));
    }
}
