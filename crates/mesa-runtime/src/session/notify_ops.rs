//! Host notification bridge: content is non-secret and bounded.

use mesa_proto::{ClientBody, DaemonBody};

use super::Session;
use crate::util::text::plain_words;

const MAX_TITLE: usize = 80;
const MAX_BODY: usize = 240;

impl Session {
    /// Dispatch notification control bodies.
    pub(super) async fn on_notify_command(&mut self, body: ClientBody) {
        match body {
            ClientBody::SendNotification { title, body } => {
                self.post_notification(&title, &body).await;
            }
            ClientBody::ClearNotifications => {
                self.clear_notifications("");
            }
            _ => {}
        }
    }

    /// Ask the Kotlin shell to post one notification through `MesaService`.
    pub(super) async fn post_notification(&self, title: &str, body: &str) {
        self.notify(title, body, "");
    }

    /// The same about a chat: a tap opens it. Each chat has one, the newest.
    pub(super) fn notify_about(&self, session_id: &str, title: &str, body: &str) {
        self.notify(title, body, session_id);
    }

    fn notify(&self, title: &str, body: &str, session_id: &str) {
        let title = clean(title, MAX_TITLE);
        let body = clean(&plain_words(body), MAX_BODY);
        if title.is_empty() || body.is_empty() {
            return;
        }
        let _ = self
            .shared
            .transport
            .host_request("notify", &format!("{title}\n{body}\n{session_id}"));
    }

    /// Of one chat, or of all when `session_id` is empty.
    pub(super) fn clear_notifications(&self, session_id: &str) {
        let _ = self
            .shared
            .transport
            .host_request("clear_notifications", session_id);
    }

    /// Whoever looks at a chat needs no notification about it.
    pub(super) async fn open_chat_is_seen(&self) {
        if !self.shared.host_status().ui_foreground {
            return;
        }
        if let Some(id) = self.load_active_session_id().await.flatten() {
            self.clear_notifications(&id);
        }
    }

    /// The user has tapped the notification about this chat.
    pub(super) async fn on_notification_tapped(&mut self, session_id: &str) {
        if self.get_session(session_id).await.is_none() {
            return;
        }
        if !self.is_open_chat(session_id).await {
            self.open_session(session_id.to_owned()).await;
        }
        self.emit(DaemonBody::ShowChat).await;
    }
}

/// Collapse newlines and clip to a mobile notification's practical length.
fn clean(value: &str, limit: usize) -> String {
    value
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(limit)
        .collect()
}
