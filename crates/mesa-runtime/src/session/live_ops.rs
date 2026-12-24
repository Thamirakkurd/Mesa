//! The live part of Draft UI: the test app on a screen of its own, and the project's website.
//!
//! Android draws both in Mesa's window (`LiveStage.kt`). The helper that runs through Shizuku
//! has the screen for the app.

use std::time::{Duration, Instant};

use base64::Engine as _;
use mesa_proto::{
    BuildProblem, BuildStep, DaemonBody, DraftView, DraftWay, LiveOp, LivePage, LiveStage,
    TestStage,
};

use super::build_ops::go_on;
use super::{AuxEvent, Session};
use crate::build;
use crate::draft::words;
use crate::site::{self, News};
use crate::ubuntu::{ubuntu_ready, ubuntu_rootfs_dir};
use crate::util::newest::newest_change;

/// A server goes on for so long after Draft UI was closed. Starting it again takes longer.
const SERVER_STAYS: Duration = Duration::from_secs(300);
/// Longest walk through all pages of an app.
const WALK_SECONDS: u32 = 240;
const MOST_MISTAKES: usize = 5;
/// An app that is built in so many minutes is brought up to date without being asked.
const SOON_BUILT: u32 = 5;

/// The website of a project whose server runs.
pub(super) struct RunningSite {
    project_id: String,
    number: u32,
    #[allow(dead_code)] // It stops with this.
    server: site::Server,
    /// The first one is that of the site. Empty: it does not answer yet.
    ports: Vec<u16>,
    steps: Vec<BuildStep>,
    began: Option<Instant>,
}

/// What Android tells about the app or website in its window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveNews {
    pub what: String,
    pub text: String,
    pub number: u32,
    pub picture: Vec<u8>,
}

fn problem(what: impl Into<String>, lines: &str) -> LiveStage {
    LiveStage::Failed(BuildProblem {
        what: what.into(),
        lines: lines.lines().map(str::to_owned).collect(),
        ours: false,
    })
}

impl Session {
    pub(super) async fn on_live_command(&mut self, op: LiveOp) {
        let Some(way) = self.draft.as_ref().map(|draft| draft.live.way) else {
            return;
        };
        match (op, way) {
            (LiveOp::Way(way), _) => self.choose_draft(way).await,
            (LiveOp::Start, DraftWay::App) => self.start_app_again().await,
            (LiveOp::Start, DraftWay::Site) => self.show_site(true).await,
            (LiveOp::Stop, DraftWay::App) => {
                self.leave_live().await;
                self.set_live_stage(LiveStage::Off).await;
            }
            (LiveOp::Stop, DraftWay::Site) => {
                self.leave_live().await;
                self.end_site();
                self.set_live_stage(LiveStage::Off).await;
            }
            (LiveOp::Walk, DraftWay::App) => {
                let walk = format!("LIVE_WALK {WALK_SECONDS}");
                let is_on = self.tell_app(&walk).await;
                self.set_walks(is_on).await;
            }
            (LiveOp::Walk, DraftWay::Site) => {
                self.ask_window("walk");
                self.set_walks(true).await;
            }
            (LiveOp::StopWalk, DraftWay::App) => {
                self.tell_app("LIVE_STAY").await;
            }
            (LiveOp::StopWalk, DraftWay::Site) => self.ask_window("stay"),
            (LiveOp::OpenPage(number), DraftWay::App) => {
                self.tell_app(&format!("LIVE_PAGE {number}")).await;
            }
            (LiveOp::OpenPage(number), DraftWay::Site) => {
                let draft = self.draft.as_ref();
                let page = draft.and_then(|draft| draft.pages.get(number as usize));
                if let Some(page) = page {
                    self.ask_window(&format!("go\t{page}"));
                }
            }
            (_, DraftWay::Drawing) => {}
        }
    }

    /// Ask Android for something in its window.
    fn ask_window(&self, words: &str) {
        if let Err(err) = self.shared.transport.host_request("live", words) {
            log::warn!("Mesa's window did not hear \"{words}\": {err}");
        }
    }

    /// Ask the helper for something with the app on its screen.
    async fn tell_app(&self, command: &str) -> bool {
        let driver = self.shared.pilot().driver();
        let answer = driver.live(command.to_owned()).await;
        if let Err(err) = &answer {
            log::warn!("{command}: {err}");
        }
        answer.is_ok()
    }

    async fn set_live_stage(&mut self, stage: LiveStage) {
        let Some(draft) = &mut self.draft else {
            return;
        };
        if draft.live.stage != stage {
            draft.live.stage = stage;
            let live = draft.live.clone();
            self.emit(DaemonBody::Live(live)).await;
        }
    }

    async fn set_walks(&mut self, walks: bool) {
        let Some(draft) = &mut self.draft else {
            return;
        };
        if walks {
            draft.pages.clear();
        }
        draft.live.walks = walks;
        let live = draft.live.clone();
        self.emit(DaemonBody::Live(live)).await;
    }

    /// Take away what is shown. A server stays for a while.
    pub(super) async fn leave_live(&mut self) {
        let way = self.draft.as_ref().map(|draft| draft.live.way);
        match way {
            Some(DraftWay::App) => {
                self.ask_window("end");
                self.shared.pilot().driver().close_live().await;
            }
            Some(DraftWay::Site) => {
                self.ask_window("end");
                if let Some(site) = &self.site {
                    let (tell, number) = (self.aux_tx.clone(), site.number);
                    tokio::spawn(async move {
                        tokio::time::sleep(SERVER_STAYS).await;
                        let _ = tell.send(AuxEvent::SiteIdle(number));
                    });
                }
            }
            _ => {}
        }
    }

    pub(super) async fn go_back_live(&mut self) {
        let Some(draft) = &self.draft else {
            return;
        };
        match (&draft.live.stage, draft.live.way) {
            (LiveStage::On, DraftWay::App) => {
                self.tell_app("LIVE_BACK").await;
            }
            (LiveStage::On, DraftWay::Site) => self.ask_window("back"),
            _ => self.emit(DaemonBody::Draft(DraftView::Closed)).await,
        }
    }

    // ---- the app ----

    /// Whether the user looks at the app of this project now.
    pub(super) fn is_at_app(&self) -> bool {
        let draft = self.draft.as_ref();
        draft.is_some_and(|draft| {
            draft.live.way == DraftWay::App && draft.project_id == self.test_app.project_id
        })
    }

    /// Show the test app, if it is on the phone already.
    pub(super) async fn show_app(&mut self) {
        let is_idle = self.draft.as_ref().is_some_and(|draft| {
            !matches!(draft.live.stage, LiveStage::Starting(_) | LiveStage::On)
        });
        if !self.is_at_app() || !is_idle || !self.test_app.is_there {
            return;
        }
        self.set_live_stage(LiveStage::Starting(Vec::new())).await;
        let driver = self.shared.pilot().driver();
        let (tell, number) = (self.aux_tx.clone(), self.draft_number);
        tokio::spawn(async move {
            let opened = driver.open_live().await;
            let _ = tell.send(AuxEvent::LiveScreen(number, opened));
        });
        // Opening Draft UI alone does not start hours of work.
        let folder = self.draft.as_ref().map_or("", |draft| &draft.folder);
        let rootfs = ubuntu_rootfs_dir(self.shared.data_dir());
        if build::last_minutes(&rootfs, folder) <= SOON_BUILT {
            self.follow_code();
        }
    }

    /// The helper has a screen, or there is none.
    pub(super) async fn on_live_screen(&mut self, number: u32, opened: Result<(), String>) {
        if number != self.draft_number || !self.is_at_app() {
            return;
        }
        match opened {
            Ok(()) => self.ask_window(&format!("app\t{}", self.test_app.id)),
            Err(err) => {
                let what = format!("Mesa needs Shizuku to show the app in here: {err}");
                self.set_live_stage(problem(what, "")).await;
            }
        }
    }

    /// Start the app again, with the newest code.
    async fn start_app_again(&mut self) {
        let is_on = self
            .draft
            .as_ref()
            .is_some_and(|d| d.live.stage == LiveStage::On);
        if is_on {
            self.tell_app("LIVE_START").await;
        } else {
            self.set_live_stage(LiveStage::Off).await;
            self.show_app().await;
        }
        self.follow_code();
    }

    /// Build the app again if its code is newer. The one on the screen stays meanwhile.
    pub(super) fn follow_code(&self) {
        let Some(built) = self.test_app.built.filter(|_| self.is_at_app()) else {
            return;
        };
        let Some(root) = self.draft.as_ref().map(|draft| draft.root.clone()) else {
            return;
        };
        let (tell, number) = (self.aux_tx.clone(), self.draft_number);
        tokio::task::spawn_blocking(move || {
            if newest_change(&root).is_some_and(|newest| newest > built) {
                let _ = tell.send(AuxEvent::CodeIsNewer(number));
            }
        });
    }

    pub(super) async fn on_newer_code(&mut self, number: u32) {
        if number == self.draft_number && self.is_at_app() {
            self.build_test_app().await;
        }
    }

    /// The test app is on the phone, in the version that was built last.
    pub(super) async fn on_app_installed(&mut self) {
        let stage = self.draft.as_ref().map(|draft| draft.live.stage.clone());
        if self.is_at_app() && stage == Some(LiveStage::On) {
            self.tell_app("LIVE_START").await;
        } else {
            self.show_app().await;
        }
        // Something may have been saved while it was built.
        self.follow_code();
    }

    // ---- the website ----

    /// Show the website. Its server starts when it does not run, or when it has to start again.
    pub(super) async fn show_site(&mut self, again: bool) {
        let Some(draft) = &self.draft else {
            return;
        };
        let Some(site) = draft.site.clone() else {
            // Somebody else runs this server.
            self.ask_window("reload");
            return;
        };
        let (id, folder) = (draft.project_id.clone(), draft.folder.clone());
        if self.site.as_ref().is_some_and(|site| site.project_id == id) && !again {
            let ports = self
                .site
                .as_ref()
                .map_or(Vec::new(), |site| site.ports.clone());
            if ports.is_empty() {
                let steps = self
                    .site
                    .as_ref()
                    .map_or(Vec::new(), |site| site.steps.clone());
                self.set_live_stage(LiveStage::Starting(steps)).await;
            } else {
                self.open_ports(&ports).await;
            }
            return;
        }
        self.end_site();
        let data = self.shared.data_dir().to_path_buf();
        let launcher = self.shared.launcher().filter(|_| ubuntu_ready(&data));
        let Some(launcher) = launcher else {
            let what = "Install Ubuntu first: Settings, under Terminal";
            self.set_live_stage(problem(what, "")).await;
            return;
        };
        let place = site::Place {
            launcher,
            rootfs: ubuntu_rootfs_dir(&data),
            workspace: self.shared.workspace_root(),
            folder,
        };
        self.site_number += 1;
        let (tell, number) = (self.aux_tx.clone(), self.site_number);
        let server = site::serve(&site, place, move |news| {
            let _ = tell.send(AuxEvent::Site(number, news));
        });
        let steps = ["Tools", "Packages", "Site"].map(|name| BuildStep {
            name: name.to_owned(),
            ..BuildStep::default()
        });
        self.site = Some(RunningSite {
            project_id: id,
            number,
            server,
            ports: Vec::new(),
            steps: steps.to_vec(),
            began: None,
        });
        // The first start takes minutes, and the user may look at something else.
        self.keepalive_begin();
        self.set_live_stage(LiveStage::Starting(steps.to_vec()))
            .await;
    }

    /// Stop the server.
    pub(super) fn end_site(&mut self) {
        if self.site.take().is_some_and(|site| site.ports.is_empty()) {
            self.keepalive_end();
        }
    }

    pub(super) async fn on_site_news(&mut self, number: u32, news: News) {
        let Some(site) = self.site.as_mut().filter(|site| site.number == number) else {
            return;
        };
        let is_shown = self.draft.as_ref().is_some_and(|draft| {
            draft.live.way == DraftWay::Site
                && draft.site.is_some()
                && draft.project_id == site.project_id
        });
        match news {
            News::Open(ports) => {
                site.ports.clone_from(&ports);
                self.keepalive_end();
                if is_shown {
                    self.open_ports(&ports).await;
                }
            }
            News::Ports(ports) => {
                // The first one stays the site.
                let first = site.ports.first().copied();
                let others = ports.into_iter().filter(|port| Some(*port) != first);
                site.ports = first.into_iter().chain(others).collect();
                let ports = list(&site.ports);
                if is_shown {
                    self.ask_window(&format!("ports\t{ports}"));
                }
            }
            News::Changed => {
                if is_shown {
                    self.ask_window("reload");
                }
            }
            News::Failed(why) => {
                self.end_site();
                if is_shown {
                    self.ask_window("end");
                    self.set_live_stage(LiveStage::Failed(why)).await;
                }
            }
            News::Step(_) | News::Now(_) | News::Tick if site.ports.is_empty() => {
                go_on(&mut site.steps, &mut site.began, news.into());
                let steps = site.steps.clone();
                if is_shown {
                    self.set_live_stage(LiveStage::Starting(steps)).await;
                }
            }
            // The page is open, and how it got there does not matter any more.
            _ => {}
        }
    }

    pub(super) async fn on_site_idle(&mut self, number: u32) {
        let site = self.site.as_ref().filter(|site| site.number == number);
        let Some(id) = site.map(|site| site.project_id.clone()) else {
            return;
        };
        let is_shown = self
            .draft
            .as_ref()
            .is_some_and(|draft| draft.live.way == DraftWay::Site && draft.project_id == id);
        if !is_shown {
            self.end_site();
        }
    }

    /// Open the page of a server that Mesa does not run itself.
    pub(super) async fn open_page_of(&mut self, url: &str) {
        let own = url.trim_start_matches("http://").split('/').next();
        let own = own.and_then(|place| place.rsplit(':').next()?.parse().ok());
        // Its parts may be at other ports that were named in the terminal.
        let ports: Vec<u16> = own
            .into_iter()
            .chain(self.shared.recent_pty_ports())
            .collect();
        self.ask_window(&format!("site\t{}\t{url}", list(&ports)));
        self.set_live_stage(LiveStage::On).await;
    }

    async fn open_ports(&mut self, ports: &[u16]) {
        let Some(port) = ports.first() else {
            return;
        };
        if let Some(draft) = &mut self.draft {
            draft.mistakes.clear();
        }
        let url = format!("http://127.0.0.1:{port}/");
        self.ask_window(&format!("site\t{}\t{url}", list(ports)));
        self.set_live_stage(LiveStage::On).await;
    }

    // ---- what Android tells ----

    pub(super) async fn on_live_news(&mut self, news: LiveNews) {
        let Some(draft) = &mut self.draft else {
            return;
        };
        let LiveNews {
            what,
            text,
            number,
            picture,
        } = news;
        let is_app = draft.live.way == DraftWay::App;
        match what.as_str() {
            "shown" => self.set_live_stage(LiveStage::On).await,
            "failed" => {
                let stage = problem("The app could not be started", &text);
                self.set_live_stage(stage).await;
            }
            // Android closes an app to install its new version. That one starts in a moment.
            "ended" if is_app && self.test_app.app.stage == TestStage::Installing => {}
            "ended" => {
                let what = match is_app {
                    true => "The app has ended by itself",
                    false => "The page of the website has crashed",
                };
                self.ask_window("end");
                self.set_live_stage(problem(what, &text)).await;
            }
            // There was no way back, so the user leaves Draft UI.
            "left" => self.emit(DaemonBody::Draft(DraftView::Closed)).await,
            "page" => {
                let (name, address) = text.split_once('\t').unwrap_or((&text, ""));
                draft.pages.push(address.to_owned());
                let page = LivePage {
                    number,
                    name: name.to_owned(),
                    picture: base64::engine::general_purpose::STANDARD.encode(picture),
                };
                self.emit(DaemonBody::LivePage(page)).await;
            }
            "walked" => {
                if draft.live.walks {
                    draft.live.walks = false;
                    let live = draft.live.clone();
                    self.emit(DaemonBody::Live(live)).await;
                }
            }
            "address" => draft.address = text,
            "mistake" => {
                draft.mistakes.retain(|known| *known != text);
                draft.mistakes.push(text);
                if draft.mistakes.len() > MOST_MISTAKES {
                    draft.mistakes.remove(0);
                }
            }
            "words" => self.show_code_of(text),
            _ => log::warn!("unknown news from Mesa's window: {what}"),
        }
    }

    // ---- the code of what can be seen ----

    /// The words on the app's page, one line each.
    pub(super) async fn words_of_app(&self) -> String {
        let driver = self.shared.pilot().driver();
        let answer = driver
            .live("LIVE_WORDS".to_owned())
            .await
            .unwrap_or_default();
        let words = answer.strip_prefix("WORDS ").unwrap_or("");
        let words = base64::engine::general_purpose::STANDARD.decode(words);
        String::from_utf8(words.unwrap_or_default()).unwrap_or_default()
    }

    pub(super) async fn read_live_words(&mut self) {
        match self.draft.as_ref().map(|draft| draft.live.way) {
            Some(DraftWay::App) => {
                let words = self.words_of_app().await;
                self.show_code_of(words);
            }
            Some(DraftWay::Site) => self.ask_window("words"),
            _ => {}
        }
    }

    fn show_code_of(&self, page: String) {
        let Some(draft) = &self.draft else {
            return;
        };
        let (root, tell) = (draft.root.clone(), self.aux_tx.clone());
        tokio::task::spawn_blocking(move || {
            let code = DaemonBody::DraftCode(words::pieces(&root, &page));
            let _ = tell.send(AuxEvent::Show(Box::new(code)));
        });
    }
}

fn list(ports: &[u16]) -> String {
    let ports: Vec<String> = ports.iter().map(u16::to_string).collect();
    ports.join(",")
}

impl From<News> for build::News {
    fn from(news: News) -> Self {
        match news {
            News::Step(name) => Self::Step(name),
            News::Now(what) => Self::Now(what),
            News::Failed(problem) => Self::Failed(problem),
            _ => Self::Tick,
        }
    }
}
