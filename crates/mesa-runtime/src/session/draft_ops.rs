//! Draft UI: opens the drawing of an app and passes touches on.

use mesa_proto::{ClientBody, DaemonBody, DraftCode, DraftPhone, DraftView, NoDraft};

use super::{AuxEvent, Session};
use crate::draft::Drawing;

/// What a model has to know about Draft UI. It is all that goes with a wish: with nothing more
/// a model needs the fewest tokens, and finds the right place itself.
const DRAFT_NOTE: &str = "[Draft UI]\n\
    The user looks at a live drawing of this app. Mesa makes it directly from the app's code \
    and draws it again as soon as a file is saved. So change the real code, and only that. Do \
    exactly what is asked, with as few steps as possible. Do not build, run or test anything. \
    At the end say in one short sentence what is different now.";

impl Session {
    pub(super) async fn on_draft_command(&mut self, body: ClientBody) {
        match body {
            ClientBody::OpenDraft(phone) => self.open_draft(phone).await,
            ClientBody::CloseDraft => self.draft = None,
            ClientBody::TouchDraft { numbers, value } => {
                if let Some(draft) = &self.draft {
                    draft.touch(numbers, value);
                }
            }
            ClientBody::BackDraft => {
                if let Some(draft) = &self.draft {
                    draft.back();
                }
            }
            ClientBody::SeeDraft(places) => {
                if let Some(draft) = &self.draft {
                    draft.see(places);
                }
            }
            ClientBody::LoadDraftCode => {
                let Some(draft) = &self.draft else {
                    return;
                };
                let code = draft.code().await.into_iter();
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

    async fn open_draft(&mut self, phone: DraftPhone) {
        self.draft = None;
        let id = self.active_project_id().await;
        let (Some(id), Some(dir)) = (id, self.active_project_dir().await) else {
            let nothing = DraftView::Nothing(NoDraft::NoProject);
            self.emit(DaemonBody::Draft(nothing)).await;
            return;
        };
        let root = self.shared.workspace_root().join(dir);
        self.draft_number += 1;
        let (tell, number) = (self.aux_tx.clone(), self.draft_number);
        self.draft = Some(Drawing::open(id, root, phone, move |view| {
            let _ = tell.send(AuxEvent::Draft(number, view));
        }));
    }

    /// The thread has drawn something. One that was closed since then does not count.
    pub(super) async fn on_draft_drawn(&mut self, number: u32, view: DraftView) {
        if self.draft.is_some() && number == self.draft_number {
            self.emit(DaemonBody::Draft(view)).await;
        }
    }

    /// Whether the user talks in this chat while looking at Draft UI.
    pub(super) async fn is_in_draft(&self, session_id: &str) -> bool {
        self.draft.is_some() && self.is_open_chat(session_id).await
    }

    /// What goes with a question in Draft UI. `None`: it is closed.
    pub(super) async fn draft_note(&self, session_id: &str) -> Option<&'static str> {
        let draft = self.draft.as_ref()?;
        if !self.is_open_chat(session_id).await {
            return None;
        }
        let active = self.active_project_id().await;
        (active.as_deref() == Some(draft.project_id.as_str())).then_some(DRAFT_NOTE)
    }
}
