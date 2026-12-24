//! Draft UI: opens it for the project of the chat, and shows its app itself, its website or a
//! drawing of the app.

use std::path::PathBuf;

use mesa_proto::{
    ClientBody, DaemonBody, DraftCode, DraftLive, DraftPhone, DraftView, DraftWay, LiveStage,
    NoDraft, TestStage,
};

use super::{AuxEvent, Session};
use crate::draft::{can_draw, Drawing};
use crate::site::Site;

/// What a model has to know about Draft UI. With as little as possible it needs the fewest
/// tokens, and finds the right place itself.
const DRAFT_NOTE: &str = "So change the real code, and only that. Do exactly what is asked, with \
    as few steps as possible. Do not build, run or test anything. At the end say in one short \
    sentence what is different now.";
const DRAWING_NOTE: &str = "[Draft UI]\n\
    The user looks at a live drawing of this app. Mesa makes it directly from the app's code \
    and draws it again as soon as a file is saved.";
const APP_NOTE: &str = "[Draft UI]\n\
    The user looks at this app itself, which runs in Mesa. When you are done, Mesa builds it \
    again and starts it.";
const SITE_NOTE: &str = "[Draft UI]\n\
    The user looks at this website in Mesa. Its own server shows every change as soon as a file \
    is saved.";
/// So many words of the page help a model to find its code.
const NOTE_WORDS: usize = 12;

/// Draft UI while it is open.
pub(super) struct OpenDraft {
    pub project_id: String,
    /// The folder of the project in the workspace, and all of its path.
    pub folder: String,
    pub root: PathBuf,
    phone: DraftPhone,
    pub live: DraftLive,
    drawing: Option<Drawing>,
    pub site: Option<Site>,
    /// The page of a website that is open now.
    pub address: String,
    /// The pages of a website that Mesa went through.
    pub pages: Vec<String>,
    /// What the browser said is wrong, the newest last.
    pub mistakes: Vec<String>,
}

impl Session {
    pub(super) async fn on_draft_command(&mut self, body: ClientBody) {
        match body {
            ClientBody::OpenDraft(phone) => self.open_draft(phone).await,
            ClientBody::OpenServer { url, phone } => self.open_server(&url, phone).await,
            ClientBody::CloseDraft => self.close_draft().await,
            ClientBody::TouchDraft { numbers, value } => {
                if let Some(drawing) = self.drawing() {
                    drawing.touch(numbers, value);
                }
            }
            ClientBody::BackDraft => match self.drawing() {
                Some(drawing) => drawing.back(),
                None => self.go_back_live().await,
            },
            ClientBody::SeeDraft(places) => {
                if let Some(drawing) = self.drawing() {
                    drawing.see(places);
                }
            }
            ClientBody::LoadDraftCode => {
                let Some(drawing) = self.drawing() else {
                    self.read_live_words().await;
                    return;
                };
                let code = drawing.code().await.into_iter();
                let code = code.map(|piece| DraftCode {
                    name: piece.name,
                    path: piece.path,
                    from: piece.from,
                    text: piece.text,
                });
                self.emit(DaemonBody::DraftCode(code.collect())).await;
            }
            _ => {}
        }
    }

    fn drawing(&self) -> Option<&Drawing> {
        self.draft.as_ref()?.drawing.as_ref()
    }

    /// Open it for the project of the chat, without anything to see yet.
    async fn begin_draft(&mut self, phone: DraftPhone) -> bool {
        self.close_draft().await;
        self.draft_number += 1;
        let id = self.active_project_id().await;
        let (Some(project_id), Some(folder)) = (id, self.active_project_dir().await) else {
            return false;
        };
        let root = self.shared.workspace_root().join(&folder);
        self.draft = Some(OpenDraft {
            project_id,
            folder,
            root,
            phone,
            live: DraftLive::default(),
            drawing: None,
            site: None,
            address: String::new(),
            pages: Vec::new(),
            mistakes: Vec::new(),
        });
        true
    }

    async fn open_draft(&mut self, phone: DraftPhone) {
        if !self.begin_draft(phone).await {
            let nothing = DraftView::Nothing(NoDraft::NoProject);
            self.emit(DaemonBody::Draft(nothing)).await;
            return;
        }
        let app = self.look_at_test_app().await;
        let Some(draft) = &self.draft else {
            return;
        };
        let (root, id) = (draft.root.clone(), draft.project_id.clone());
        let drawn = root.clone();
        let site = tokio::task::spawn_blocking(move || Site::find(&root));
        let site = site.await.unwrap_or(None);
        let name = match self.get_project(&id).await {
            Some(project) => project.name,
            None => String::new(),
        };
        let can_run = !matches!(app, TestStage::NoApp | TestStage::Cannot(_));
        let first = match &site {
            _ if can_run => DraftWay::App,
            Some(_) => DraftWay::Site,
            None => DraftWay::Drawing,
        };
        // What the user has chosen for this project before.
        let way = self.draft_ways.get(&id).copied().unwrap_or(first);
        let has_app = app != TestStage::NoApp;
        if let Some(draft) = &mut self.draft {
            draft.live = DraftLive {
                has_app,
                has_site: site.is_some(),
                site: name,
                ..DraftLive::default()
            };
            draft.site = site;
        }
        self.show_draft(way).await;
        // Offered only where it shows something. That takes a moment.
        if way != DraftWay::Drawing && has_app {
            let (tell, number) = (self.aux_tx.clone(), self.draft_number);
            tokio::spawn(async move {
                if can_draw(drawn, phone).await {
                    let _ = tell.send(AuxEvent::CanDraw(number));
                }
            });
        }
    }

    pub(super) async fn on_can_draw(&mut self, number: u32) {
        let is_same = number == self.draft_number;
        if let Some(draft) = self.draft.as_mut().filter(|_| is_same) {
            draft.live.can_draw = true;
            let live = draft.live.clone();
            self.emit(DaemonBody::Live(live)).await;
        }
    }

    pub(super) async fn choose_draft(&mut self, way: DraftWay) {
        let Some(draft) = &self.draft else {
            return;
        };
        if draft.live.way != way {
            self.draft_ways.insert(draft.project_id.clone(), way);
            self.leave_live().await;
            self.show_draft(way).await;
        }
    }

    async fn show_draft(&mut self, way: DraftWay) {
        let Some(draft) = &mut self.draft else {
            return;
        };
        draft.live.way = way;
        draft.live.stage = LiveStage::Off;
        draft.live.walks = false;
        draft.drawing = None;
        let live = draft.live.clone();
        let (root, phone) = (draft.root.clone(), draft.phone);
        self.emit(DaemonBody::Live(live)).await;
        match way {
            DraftWay::App => self.show_app().await,
            DraftWay::Site => self.show_site(false).await,
            DraftWay::Drawing => {
                let (tell, number) = (self.aux_tx.clone(), self.draft_number);
                let drawing = Drawing::open(root, phone, move |view| {
                    let _ = tell.send(AuxEvent::Draft(number, view));
                });
                if let Some(draft) = &mut self.draft {
                    draft.drawing = Some(drawing);
                }
            }
        }
    }

    /// A model has started a server and names its address in the chat.
    async fn open_server(&mut self, url: &str, phone: DraftPhone) {
        let Some(url) = mesa_proto::server_url(url) else {
            return;
        };
        if !self.begin_draft(phone).await {
            let nothing = DraftView::Nothing(NoDraft::NoProject);
            self.emit(DaemonBody::Draft(nothing)).await;
            return;
        }
        if let Some(draft) = &mut self.draft {
            let place = url.trim_start_matches("http://").split('/').next();
            draft.live = DraftLive {
                way: DraftWay::Site,
                has_site: true,
                site: place.unwrap_or("").to_owned(),
                ..DraftLive::default()
            };
        }
        self.open_page_of(&url).await;
    }

    pub(super) async fn close_draft(&mut self) {
        if self.draft.is_some() {
            self.leave_live().await;
            self.draft = None;
        }
    }

    /// The thread has drawn something. One that was closed since then does not count.
    pub(super) async fn on_draft_drawn(&mut self, number: u32, view: DraftView) {
        let draft = self.draft.as_mut().filter(|draft| draft.drawing.is_some());
        if let Some(draft) = draft.filter(|_| number == self.draft_number) {
            draft.live.can_draw |= matches!(view, DraftView::Page(_));
            self.emit(DaemonBody::Draft(view)).await;
        }
    }

    /// Whether the user talks in this chat while looking at Draft UI.
    pub(super) async fn is_in_draft(&self, session_id: &str) -> bool {
        self.draft.is_some() && self.is_open_chat(session_id).await
    }

    /// What goes with a question in Draft UI. `None`: it is closed.
    pub(super) async fn draft_note(&self, session_id: &str) -> Option<String> {
        let draft = self.draft.as_ref()?;
        if !self.is_open_chat(session_id).await {
            return None;
        }
        let active = self.active_project_id().await;
        if active.as_deref() != Some(draft.project_id.as_str()) {
            return None;
        }
        let place = match draft.live.way {
            DraftWay::Drawing => DRAWING_NOTE.to_owned(),
            DraftWay::App => {
                let words = self.words_of_app().await;
                let words: Vec<&str> = words.lines().take(NOTE_WORDS).collect();
                match words.is_empty() {
                    true => APP_NOTE.to_owned(),
                    false => format!("{APP_NOTE} The page shows: {}.", words.join(" | ")),
                }
            }
            DraftWay::Site => {
                let mut note = SITE_NOTE.to_owned();
                if !draft.address.is_empty() {
                    note = format!("{note} The page is {}.", draft.address);
                }
                if let Some(mistake) = draft.mistakes.last() {
                    note = format!("{note} The browser says: {mistake}");
                }
                note
            }
        };
        Some(format!("{place} {DRAFT_NOTE}"))
    }
}
