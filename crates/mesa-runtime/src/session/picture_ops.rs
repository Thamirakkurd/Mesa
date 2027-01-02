//! The files that went with messages: show them again, open a picture large, copy or save it.

use base64::{engine::general_purpose::STANDARD, Engine as _};
use mesa_proto::{made_kind, AttachmentSummary, ClientBody, DaemonBody, SentFiles, MADE_ID};
use tokio::sync::oneshot;

use super::Session;
use crate::attachments::{sent_copy, StagedAttachment};
use crate::conv_writer::ConvCmd;

/// A picture above this size is shown from its smaller copy, or not at all.
const SHOWN_BYTES: u64 = 12 * 1024 * 1024;

/// The files of a chat by message, the newest message first.
pub(super) type FilesByMessage = Vec<(String, Vec<StagedAttachment>)>;

/// Read what [`Session::keep_files`] has written. A row that cannot be read is left out.
pub(super) fn read_files(rows: Vec<(String, String)>) -> FilesByMessage {
    let read = |(id, json): (String, String)| Some((id, serde_json::from_str(&json).ok()?));
    rows.into_iter().filter_map(read).collect()
}

pub(super) fn summary(file: &StagedAttachment) -> AttachmentSummary {
    AttachmentSummary {
        id: file.id.clone(),
        name: file.name.clone(),
        kind: file.kind.as_str().to_owned(),
        size_bytes: file.size_bytes,
        thumbnail: file.thumbnail.clone(),
        detail: file.detail.clone(),
    }
}

impl Session {
    pub(super) async fn on_picture_command(&mut self, body: ClientBody) {
        match body {
            ClientBody::ShowFiles { session_id } => self.show_files(&session_id).await,
            ClientBody::OpenPicture { session_id, id } => self.open_picture(&session_id, id).await,
            ClientBody::TakePicture {
                session_id,
                id,
                words,
                save,
            } => self.take_picture(&session_id, &id, &words, save).await,
            _ => {}
        }
    }

    /// Keep the files that go with the message `id`, and show them with it. A later question
    /// can be about them too.
    pub(super) async fn keep_files(&mut self, id: &str) {
        let files = &self.pending_turn_attachments;
        if files.is_empty() {
            return;
        }
        match serde_json::to_string(files) {
            Ok(json) => self.conv(ConvCmd::SetMessageFiles {
                message_id: id.to_owned(),
                files: json,
            }),
            Err(err) => log::error!("cannot keep the files of a message: {err}"),
        }
        let files = files.iter().map(summary).collect();
        let message_id = id.to_owned();
        self.emit(DaemonBody::SentFiles {
            messages: vec![SentFiles { message_id, files }],
        })
        .await;
    }

    pub(super) async fn files_of_chat(&self, session_id: &str) -> FilesByMessage {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::LoadMessageFiles {
            session_id: session_id.to_owned(),
            reply,
        });
        match receiver.await {
            Ok(Ok(rows)) => read_files(rows),
            _ => Vec::new(),
        }
    }

    async fn show_files(&self, session_id: &str) {
        let files = self.files_of_chat(session_id).await;
        let messages = files.into_iter().map(|(message_id, files)| SentFiles {
            message_id,
            files: files.iter().map(summary).collect(),
        });
        let messages = messages.collect();
        self.emit(DaemonBody::SentFiles { messages }).await;
    }

    /// The attached or sent file with this id.
    pub(super) async fn find_file(&self, session_id: &str, id: &str) -> Option<StagedAttachment> {
        if let Some(file) = self.attachments.iter().find(|file| file.id == id) {
            return Some(file.clone());
        }
        let sent = self.files_of_chat(session_id).await;
        let mut sent = sent.into_iter().flat_map(|(_, files)| files);
        sent.find(|file| file.id == id)
    }

    async fn open_picture(&self, session_id: &str, id: String) {
        let mut mime = String::new();
        let mut data = String::new();
        if let Some(file) = self.find_file(session_id, &id).await {
            if let Ok(small) = tokio::fs::read(sent_copy(&file.local_path)).await {
                mime = "image/jpeg".to_owned();
                data = STANDARD.encode(small);
            } else if file.size_bytes <= SHOWN_BYTES {
                if let Ok(bytes) = tokio::fs::read(&file.local_path).await {
                    mime = file.mime;
                    data = STANDARD.encode(bytes);
                }
            }
        }
        self.emit(DaemonBody::Picture { id, mime, data }).await;
    }

    /// Android copies or saves the picture as it was attached, not the smaller one.
    async fn take_picture(&self, session_id: &str, id: &str, words: &str, save: bool) {
        let there = match id.strip_prefix(MADE_ID) {
            Some(path) => self.made_file(path).await.map(|file| {
                let mime = made_kind(&file.name).map_or("image/jpeg", |(mime, _)| mime);
                let path = file.host.to_string_lossy().into_owned();
                (path, file.name, mime.to_owned())
            }),
            None => {
                let file = self.find_file(session_id, id).await;
                let file = file.map(|file| (file.local_path, file.name, file.mime));
                file.filter(|(path, ..)| std::path::Path::new(path).is_file())
            }
        };
        let Some((path, name, mime)) = there else {
            let gone = "This picture is not on the phone any more";
            return self.emit_notice("chat", false, gone).await;
        };
        let what = if save { "save_picture" } else { "copy_picture" };
        let asked = serde_json::json!({
            "path": path,
            "name": name,
            "mime": mime,
            "words": words,
        });
        let _ = self.shared.transport.host_request(what, &asked.to_string());
    }
}
