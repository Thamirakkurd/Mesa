//! What other apps share with Mesa: it opens a new chat and waits in its text box.

use mesa_core::new_id;
use mesa_proto::{live_page, DaemonBody};

use super::{AuxEvent, Session};
use crate::attachments::page::{self, Page};
use crate::attachments::{self, AttachmentKind};

/// The longest text that goes into the text box. A longer one becomes a file.
const BOX_CHARS: usize = 2_000;

/// What stands in the file of a page as long as its words are not there.
fn only_address(url: &str) -> String {
    format!("Address: {url}\n\nMesa could not read this page. Only its address is known.\n")
}

fn page_file(url: &str, page: &Page) -> String {
    format!("{}\nAddress: {url}\n\n{}\n", page.title, page.text)
}

impl Session {
    /// `rest` is `<id>\t<subject>\t<text>`. Files follow as picks with this id.
    pub(super) async fn on_shared(&mut self, rest: &str) {
        let mut parts = rest.splitn(3, '\t');
        let (Some(id), Some(subject), Some(text)) = (parts.next(), parts.next(), parts.next())
        else {
            return;
        };
        // Nobody else's files belong into this chat.
        self.draft_key = new_id("draft");
        self.attachments.clear();
        self.pending_pick = Some((id.to_owned(), "media".to_owned()));
        self.select_session(String::new());
        self.emit_active_session_patch().await;
        self.emit_attachments().await;
        let text = text.trim();
        let mut for_box = String::new();
        if let Some((url, rest)) = page::link_in(text).filter(|(_, rest)| rest.len() < 300) {
            let title = [rest.as_str(), subject.trim()];
            let title = title.into_iter().find(|title| !title.is_empty());
            self.share_page(url, title.unwrap_or_default()).await;
        } else if text.chars().count() > BOX_CHARS {
            let name = if subject.trim().is_empty() {
                "Shared text"
            } else {
                subject.trim()
            };
            self.stage_words(
                &format!("{name}.txt"),
                text.to_owned(),
                AttachmentKind::File,
                "",
            )
            .await;
        } else {
            text.clone_into(&mut for_box);
        }
        self.emit(DaemonBody::Shared { text: for_box }).await;
    }

    /// Attach the page at once, and its words when they are here.
    async fn share_page(&mut self, url: reqwest::Url, title: &str) {
        let site = page::host_of(&url);
        let title = if title.is_empty() {
            site.as_str()
        } else {
            title
        };
        let address = url.to_string();
        let detail = format!("{site} · reading…");
        let words = only_address(&address);
        let Some(id) = self
            .stage_words(title, words, AttachmentKind::Page, &detail)
            .await
        else {
            return;
        };
        let tx = self.aux_tx.clone();
        tokio::spawn(async move {
            let read = page::read(url).await;
            let _ = tx.send(AuxEvent::PageRead {
                id,
                site,
                address,
                read,
            });
        });
    }

    /// Stage `words` as a file of the new chat. Its id, unless it could not be written.
    async fn stage_words(
        &mut self,
        name: &str,
        words: String,
        kind: AttachmentKind,
        detail: &str,
    ) -> Option<String> {
        let id = new_id("att");
        let dir = self.attachment_dir_for_active_project().await?;
        let (file_id, file_name) = (id.clone(), name.to_owned());
        let staged = tokio::task::spawn_blocking(move || {
            let mime = "text/plain".to_owned();
            attachments::stage_bytes(&dir, &file_name, mime, words.into_bytes(), &file_id)
        });
        let mut staged = staged.await.ok()?.ok()?;
        staged.kind = kind;
        detail.clone_into(&mut staged.detail);
        self.attachments.push(staged);
        self.emit_attachments().await;
        Some(id)
    }

    /// The words of a shared page are here, or they never will be.
    pub(super) async fn on_page_read(
        &mut self,
        id: &str,
        site: &str,
        address: &str,
        read: Result<Page, String>,
    ) {
        let Some(row) = self.attachments.iter_mut().find(|row| row.id == id) else {
            // It was sent or taken away in the meantime.
            return;
        };
        match read {
            Ok(page) => {
                let words = page_file(address, &page);
                let count = page.text.split_whitespace().count();
                let path = row.local_path.clone();
                let size = words.len() as u64;
                let written = tokio::task::spawn_blocking(move || std::fs::write(path, words));
                if !matches!(written.await, Ok(Ok(()))) {
                    return;
                }
                row.size_bytes = size;
                row.detail = format!("{site} · {count} words");
                if row.name == site && !page.title.is_empty() {
                    row.name = page.title;
                }
            }
            Err(err) => {
                log::info!("a shared page was not read: {err}");
                row.detail = format!("{site} · only the link");
            }
        }
        self.emit_attachments().await;
    }

    /// Keep a live block as a file: in the open project, or where the user chooses.
    pub(super) async fn save_live(&mut self, title: &str, code: &str) {
        let slug = match mesa_core::export_slug(title) {
            // A title in another script leaves nothing behind.
            slug if slug == "session" => "live".to_owned(),
            slug => slug,
        };
        let page = live_page(title, code);
        let project = self.active_project_dir().await;
        let dir = match &project {
            Some(name) => self.shared.workspace_root().join(name).join("live"),
            None => self.shared.data_dir().join("cache").join("exports"),
        };
        let written = tokio::task::spawn_blocking(move || {
            std::fs::create_dir_all(&dir)?;
            // An older one with this name may be another version, so it stays.
            let free = |name: &String| project.is_none() || !dir.join(name).exists();
            let numbered = (2..100).map(|number| format!("{slug}-{number}.html"));
            let name = std::iter::once(format!("{slug}.html")).chain(numbered);
            let name = name
                .into_iter()
                .find(free)
                .unwrap_or_else(|| "live.html".to_owned());
            let path = dir.join(&name);
            std::fs::write(&path, page)?;
            Ok::<_, std::io::Error>((project.is_some(), name, path))
        });
        match written.await {
            Ok(Ok((true, name, _))) => {
                let text = format!("Saved in Files: live/{name}");
                self.emit_notice("files", true, text).await;
            }
            Ok(Ok((false, _, path))) => {
                let path = path.to_string_lossy().into_owned();
                let _ = self.shared.transport.host_request("export_file", &path);
            }
            _ => {
                self.emit_notice("files", false, "It could not be saved")
                    .await
            }
        }
    }
}
