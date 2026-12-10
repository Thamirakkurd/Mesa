//! Host notification bridge: content is non-secret and bounded.

use mesa_proto::ClientBody;

use super::Session;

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
                let _ = self
                    .shared
                    .transport
                    .host_request("clear_notifications", "");
            }
            _ => {}
        }
    }

    /// Ask the Kotlin shell to post one notification through `MesaService`.
    pub(super) async fn post_notification(&self, title: &str, body: &str) {
        let title = clean(title, MAX_TITLE);
        let body = clean(body, MAX_BODY);
        if title.is_empty() || body.is_empty() {
            return;
        }
        let _ = self
            .shared
            .transport
            .host_request("notify", &format!("{title}\n{body}"));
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
