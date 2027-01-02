//! Attachment staging: SAF picks, live screenshots and chip-strip state.

use std::path::{Path, PathBuf};
use std::time::Duration;

use mesa_core::new_id;
use mesa_proto::ClientBody;

use super::tools_ops::guest_output;
use super::{AuxEvent, Session};
use crate::attachments::{self, guest_path_for, AttachmentKind, StagedAttachment};
use crate::pilot::vision;
use crate::shell::ShellLauncher;

impl Session {
    /// Dispatch attachment control bodies.
    pub(super) async fn on_attachment_command(&mut self, body: ClientBody) {
        match body {
            ClientBody::PickMedia => self.request_pick("pick_media", "media").await,
            ClientBody::PickFile => self.request_pick("pick_file", "file").await,
            ClientBody::RemoveAttachment { id } => {
                self.attachments.retain(|row| row.id != id);
                self.emit_attachments().await;
            }
            ClientBody::CaptureScreenAttachment => self.capture_screen().await,
            ClientBody::ListRecentMedia => {
                let _ = self.shared.transport.host_request("recent_media", "");
            }
            ClientBody::AttachRecentMedia { uri } => {
                // Same staging path as a SAF pick: the host copies the item
                // and answers through `on_media_picked` with this id.
                let id = format!("media-{}", new_id("pick"));
                self.pending_pick = Some((id.clone(), "media".to_owned()));
                let _ = self
                    .shared
                    .transport
                    .host_request("attach_uri", &format!("{id}\t{uri}"));
            }
            _ => {}
        }
    }

    /// Relay the host's newest-media list (JSON from the Kotlin shell).
    pub(super) async fn on_recent_media(&mut self, json: &str) {
        let (items, denied) = parse_recent_media(json);
        self.emit(mesa_proto::DaemonBody::RecentMedia { items, denied })
            .await;
    }

    /// Ask the host SAF for a project `.zip` (label keeps the reply routable).
    pub(super) async fn request_zip_import(&mut self) {
        let id = format!("zip-{}", new_id("pick"));
        self.pending_pick = Some((id.clone(), "zip".to_owned()));
        let _ = self.shared.transport.host_request("pick_file", &id);
        self.emit_notice("projects", true, "Waiting for the ZIP picker")
            .await;
    }

    /// Ask the Kotlin shell to open SAF; the id is echoed back on delivery.
    async fn request_pick(&mut self, kind: &str, label: &str) {
        let id = format!("{label}-{}", new_id("pick"));
        self.pending_pick = Some((id.clone(), label.to_owned()));
        let _ = self.shared.transport.host_request(kind, &id);
        self.emit_notice("files", true, format!("Waiting for the {label} picker"))
            .await;
    }

    /// Stage a document copied into app-private storage by the SAF launcher.
    pub(super) async fn on_media_picked(
        &mut self,
        request_id: &str,
        path: &str,
        name: &str,
        mime: &str,
    ) {
        // The pending pick stays in place, so a multi-select returns every
        // chosen file under the same id; the next request replaces it.
        let Some((pending_id, label)) = self.pending_pick.as_ref() else {
            return;
        };
        if label == "backup" || request_id != pending_id {
            return;
        }
        let id = new_id("att");
        let Some(target) = self.attachment_staging_target().await else {
            self.emit_notice("files", false, "Could not stage that file")
                .await;
            return;
        };
        let dir = target.dir.clone();
        let (source, name, mime) = (
            Path::new(path).to_path_buf(),
            name.to_owned(),
            mime.to_owned(),
        );
        let result = tokio::task::spawn_blocking(move || {
            attachments::stage_file(&dir, &source, &name, &mime, &id)
        })
        .await;
        match result {
            Ok(Ok(attachment)) => {
                let is_video = attachment.kind == AttachmentKind::Video;
                self.attachments.push(attachment.clone());
                self.emit_attachments().await;
                self.emit_notice("files", true, "Attachment staged").await;
                if is_video {
                    // Probe duration/poster thumbnail and extract fallback
                    // keyframes quietly in the background. Frames stay attached
                    // inside the video item and never appear as extra UI chips.
                    if let Some(launcher) = self.shared.launcher() {
                        let workspace = target.guest_workspace;
                        let project = target.project_name;
                        let tx = self.aux_tx.clone();
                        tokio::spawn(async move {
                            let prepared =
                                prepare_video(&launcher, &workspace, &project, &attachment).await;
                            let _ = tx.send(AuxEvent::VideoPrepared {
                                id: attachment.id,
                                thumbnail: prepared.thumbnail,
                                detail: prepared.detail,
                                frames: prepared.frames,
                            });
                        });
                    }
                }
            }
            _ => {
                self.emit_notice("files", false, "Could not stage that file")
                    .await
            }
        }
    }

    /// Capture a live Shizuku screenshot and stage it as a JPEG attachment.
    async fn capture_screen(&mut self) {
        let pilot = self.shared.pilot();
        let call = pilot.begin_call();
        // Keep the pilot pill out of the staged frame, like a pilot capture.
        // The capture rides the serialized pilot lock like every tool call.
        pilot.begin_capture().await;
        let shot = vision::capture_screenshot(&pilot, &call, None, None, None).await;
        pilot.end_capture();
        drop(call);
        let shot = match shot {
            Ok(shot) => shot,
            Err(_) => {
                self.emit_notice("files", false, "Screenshot needs Shizuku access")
                    .await;
                return;
            }
        };
        let id = new_id("att");
        let Some(target) = self.attachment_dir_for_active_project().await else {
            self.emit_notice("files", false, "Could not attach the screenshot")
                .await;
            return;
        };
        let name = format!("screen-{id}.jpg");
        let bytes = std::fs::read(&shot.staged_path);
        let result = match bytes {
            Ok(bytes) => {
                tokio::task::spawn_blocking(move || {
                    attachments::stage_bytes(&target, &name, shot.mime_type.clone(), bytes, &id)
                })
                .await
            }
            Err(_) => {
                self.emit_notice("files", false, "Could not read the screenshot")
                    .await;
                return;
            }
        };
        match result {
            Ok(Ok(mut attachment)) => {
                attachment.kind = AttachmentKind::Screenshot;
                self.attachments.push(attachment);
                self.emit_attachments().await;
                self.emit_notice("files", true, "Screenshot attached").await;
            }
            _ => {
                self.emit_notice("files", false, "Could not attach the screenshot")
                    .await
            }
        }
    }

    // (spawn_video_prep removed: extraction is now synchronous at attach
    // time so Send can never race a detached prep task.)

    /// Attachments for a project are excluded from guest commits via `.mesa/`.
    /// General chats stage inside `<data>/chat-files/<chat>/workspace/.mesa/attachments/<chat>`
    /// so the file lives directly inside the private `/workspace` bound into the guest.
    pub(super) async fn attachment_staging_target(&self) -> Option<AttachmentTarget> {
        let data_dir = self.shared.data_dir().to_path_buf();
        let project_name = self.active_project_dir().await;
        let project_dir = project_name
            .as_deref()
            .map(|name| self.shared.workspace_root().join(name));
        let result = project_dir
            .as_deref()
            .map(attachments::ensure_git_exclude)
            .unwrap_or(Ok(false));
        if let Ok(true) = result {
            log::debug!("added .mesa/ to guest git exclude");
        }
        // One folder per chat (or per new-chat draft) so a turn can never
        // stumble on files another chat attached.
        let chat = match self.load_active_session_id().await {
            Some(Some(id)) if !id.trim().is_empty() => id,
            _ => self.draft_key.clone(),
        };
        let chat = attachments::sanitize_chat_key(&chat);
        let dir =
            match attachments::attachments_dir_for_chat(&data_dir, project_dir.as_deref(), &chat) {
                Ok(dir) => dir,
                Err(err) => {
                    log::warn!("cannot prepare attachment folder: {err}");
                    return None;
                }
            };
        let (guest_workspace, project_name) = match project_name {
            Some(name) => (self.shared.workspace_root(), name),
            None => (
                crate::files::outputs::chat_workspace(&data_dir, &chat)?,
                String::new(),
            ),
        };
        Some(AttachmentTarget {
            dir,
            guest_workspace,
            project_name,
        })
    }

    /// Staging folder for the active project or General chat/draft.
    pub(super) async fn attachment_dir_for_active_project(&self) -> Option<PathBuf> {
        self.attachment_staging_target()
            .await
            .map(|target| target.dir)
    }

    /// Move staged attachments into `session_id`'s guest-visible workspace folder
    /// when they were staged under a pre-session `draft_*` key or another project.
    pub(super) async fn adopt_attachments(
        &self,
        session_id: &str,
        mut items: Vec<StagedAttachment>,
    ) -> Vec<StagedAttachment> {
        if items.is_empty() {
            return items;
        }
        let data_dir = self.shared.data_dir().to_path_buf();
        let project_dir = self
            .project_of_chat(session_id)
            .await
            .map(|project| self.shared.workspace_root().join(project.root_path));
        if let Some(dir) = project_dir.as_deref() {
            if let Ok(true) = attachments::ensure_git_exclude(dir) {
                log::debug!("added .mesa/ to guest git exclude");
            }
        }
        let target_dir = match attachments::attachments_dir_for_chat(
            &data_dir,
            project_dir.as_deref(),
            session_id,
        ) {
            Ok(dir) => dir,
            Err(err) => {
                log::warn!("cannot prepare attachment folder for {session_id}: {err}");
                return items;
            }
        };
        if !items.iter().any(|item| needs_relocate(item, &target_dir)) {
            return items;
        }
        let moved = tokio::task::spawn_blocking(move || {
            for item in &mut items {
                if let Err(err) = attachments::relocate_attachment(
                    &data_dir,
                    project_dir.as_deref(),
                    &target_dir,
                    item,
                ) {
                    log::warn!("could not adopt attachment {}: {err}", item.id);
                }
            }
            items
        })
        .await;
        moved.unwrap_or_default()
    }

    /// Adopt `self.pending_turn_attachments` into `session_id`'s guest workspace.
    pub(super) async fn adopt_pending_attachments(&mut self, session_id: &str) {
        if self.pending_turn_attachments.is_empty() {
            return;
        }
        let items = std::mem::take(&mut self.pending_turn_attachments);
        self.pending_turn_attachments = self.adopt_attachments(session_id, items).await;
    }

    /// Copy any pre-isolation General attachments of `session_id` from
    /// `<data>/workspace/.mesa/attachments/` into the chat's private `/workspace`.
    pub(super) async fn sync_legacy_general_attachments(&self, session_id: &str) {
        let data_dir = self.shared.data_dir().to_path_buf();
        if !attachments::legacy_general_attachments_dir(&data_dir).is_dir() {
            return;
        }
        let files = self.files_of_chat(session_id).await;
        let mut recorded = Vec::new();
        for (_, group) in files {
            for item in group {
                collect_attachment_paths(&item, &mut recorded);
            }
        }
        let sid = session_id.to_owned();
        let synced = tokio::task::spawn_blocking(move || {
            attachments::sync_legacy_general_attachments(&data_dir, &sid, &recorded)
        })
        .await;
        if let Ok(Err(err)) = synced {
            log::warn!("could not sync legacy General attachments for {session_id}: {err}");
        }
    }

    /// Mirror General chat attachments into `<data>/workspace/.mesa/attachments/<session_id>`
    /// for text-only Orchestrator runs, which mount the shared workspace root for scratch worktrees.
    pub(super) async fn mirror_general_attachments_to_shared_workspace(
        &self,
        session_id: &str,
        items: &[StagedAttachment],
    ) {
        let data_dir = self.shared.data_dir().to_path_buf();
        let chat = attachments::sanitize_chat_key(session_id);
        let mut sources = Vec::new();
        for item in items {
            collect_attachment_paths(item, &mut sources);
        }
        if sources.is_empty() {
            return;
        }
        let _ = tokio::task::spawn_blocking(move || {
            let dest_dir = attachments::legacy_general_attachments_dir(&data_dir).join(&chat);
            if crate::pilot::paths::reject_symlinks(&dest_dir, &data_dir).is_err()
                || std::fs::create_dir_all(&dest_dir).is_err()
                || !crate::files::outputs::confined(&data_dir, &dest_dir)
            {
                return;
            }
            for raw in sources {
                let src = PathBuf::from(&raw);
                let Some(name) = src.file_name() else {
                    continue;
                };
                if crate::pilot::paths::reject_symlinks(&src, &data_dir).is_err()
                    || !std::fs::symlink_metadata(&src).is_ok_and(|m| m.is_file())
                    || !crate::files::outputs::confined(&data_dir, &src)
                {
                    continue;
                }
                let dst = dest_dir.join(name);
                if dst == src
                    || crate::pilot::paths::reject_symlinks(&dst, &data_dir).is_err()
                    || dst.symlink_metadata().is_ok()
                {
                    continue;
                }
                let _ = std::fs::copy(&src, &dst);
            }
        })
        .await;
    }
}

/// Host staging directory plus the guest `/workspace` bind that exposes it.
pub(super) struct AttachmentTarget {
    pub(super) dir: PathBuf,
    pub(super) guest_workspace: PathBuf,
    pub(super) project_name: String,
}

fn needs_relocate(item: &StagedAttachment, target_dir: &Path) -> bool {
    Path::new(&item.local_path).parent() != Some(target_dir)
        || item
            .video_frames
            .iter()
            .any(|frame| needs_relocate(frame, target_dir))
}

fn collect_attachment_paths(item: &StagedAttachment, out: &mut Vec<String>) {
    if !item.local_path.is_empty() {
        out.push(item.local_path.clone());
    }
    for frame in &item.video_frames {
        collect_attachment_paths(frame, out);
    }
}

/// Background result for one staged video: poster thumbnail, `m:ss` duration
/// badge, and hidden keyframes kept for image-only models.
#[derive(Default)]
struct PreparedVideo {
    thumbnail: String,
    detail: String,
    frames: Vec<StagedAttachment>,
}

/// Format a video duration in seconds as `m:ss` (e.g. `0:11`, `1:05`).
fn format_video_duration(duration_secs: f64) -> String {
    if !duration_secs.is_finite() || duration_secs <= 0.0 {
        return String::new();
    }
    let total = duration_secs.round() as u64;
    format!("{}:{:02}", total / 60, total % 60)
}

/// Probe a staged video for its poster thumbnail, duration and internal keyframes.
///
/// Runs detached from the session actor (spawned by `on_media_picked`). Every
/// failure is non-fatal and leaves the video chip intact with no extra chips.
async fn prepare_video(
    launcher: &ShellLauncher,
    workspace: &Path,
    project: &str,
    attachment: &StagedAttachment,
) -> PreparedVideo {
    let relative = attachments::attachment_relative(&attachment.local_path);
    let guest = guest_path_for(project, &relative);
    let bind = Some(workspace.to_path_buf());
    let probe = crate::attachments::video::ffprobe_script(&guest);
    let raw = match probe_video(launcher, &probe, bind.clone()).await {
        Some(raw) => raw,
        None => {
            // Guest was provisioned before ffmpeg shipped (or it was never
            // installed): install it on demand, then retry once. Without
            // this every video silently yielded zero frames.
            let install = crate::devtools::install_script("ffmpeg").unwrap_or_default();
            if install.is_empty() {
                return PreparedVideo::default();
            }
            let installed =
                guest_output(launcher, &install, Duration::from_secs(180), bind.clone())
                    .await
                    .is_some_and(|out| {
                        String::from_utf8_lossy(&out).contains(crate::devtools::SENTINEL)
                    });
            if !installed {
                return PreparedVideo::default();
            }
            match probe_video(launcher, &probe, bind.clone()).await {
                Some(raw) => raw,
                None => return PreparedVideo::default(),
            }
        }
    };
    let Some((duration, _width, _height, _codec)) =
        crate::attachments::video::parse_ffprobe(&String::from_utf8_lossy(&raw))
    else {
        return PreparedVideo::default();
    };
    let detail = format_video_duration(duration);
    let strategy =
        crate::attachments::video::choose_video_strategy("", "", attachment.size_bytes, duration);
    use crate::attachments::video::VideoStrategy;

    if let VideoStrategy::ExtractKeyframes { frame_count } = strategy {
        let frames_dir = format!("{guest}-frames");
        let script =
            crate::attachments::video::keyframe_script(&guest, &frames_dir, frame_count, duration);
        let extracted = guest_output(launcher, &script, Duration::from_secs(60), bind)
            .await
            .is_some_and(|raw| {
                String::from_utf8_lossy(&raw).contains(crate::attachments::video::SENTINEL)
            });
        if extracted {
            let staged = attachment.clone();
            let frames = tokio::task::spawn_blocking(move || stage_video_frames(&staged))
                .await
                .unwrap_or_default();
            let thumbnail = frames
                .first()
                .map(|frame| frame.thumbnail.clone())
                .unwrap_or_default();
            return PreparedVideo {
                thumbnail,
                detail,
                frames,
            };
        }
    }
    PreparedVideo {
        thumbnail: String::new(),
        detail,
        frames: Vec::new(),
    }
}

/// Run the ffprobe script; `None` unless it printed the success sentinel.
///
/// The guest shell exits 0 even when `ffprobe` is missing, so only the
/// sentinel (printed after a successful probe) proves the tool ran. Treating
/// any stdout as success skipped the on-demand ffmpeg install and left every
/// video with zero frames.
async fn probe_video(
    launcher: &ShellLauncher,
    script: &str,
    bind: Option<std::path::PathBuf>,
) -> Option<Vec<u8>> {
    let raw = guest_output(launcher, script, Duration::from_secs(15), bind).await?;
    String::from_utf8_lossy(&raw)
        .contains(crate::attachments::video::SENTINEL)
        .then_some(raw)
}

/// Copy extracted keyframe JPEGs from `<video>-frames/` into image chips.
fn stage_video_frames(attachment: &StagedAttachment) -> Vec<StagedAttachment> {
    let host_dir = std::path::PathBuf::from(format!("{}-frames", attachment.local_path));
    let parent = match Path::new(&attachment.local_path).parent() {
        Some(parent) => parent.to_path_buf(),
        None => return Vec::new(),
    };
    let base = Path::new(&attachment.local_path)
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let mut files: Vec<std::path::PathBuf> = match std::fs::read_dir(&host_dir) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "jpg"))
            .collect(),
        Err(_) => return Vec::new(),
    };
    files.sort();
    let mut frames = Vec::new();
    for (index, file) in files.iter().enumerate() {
        let Ok(bytes) = std::fs::read(file) else {
            continue;
        };
        let frame_name = format!("{base}-frame-{:02}.jpg", index + 1);
        let id = new_id("att");
        if let Ok(staged) =
            attachments::stage_bytes(&parent, &frame_name, "image/jpeg".to_owned(), bytes, &id)
        {
            frames.push(staged);
        }
    }
    frames
}

/// Parse `{"denied":bool,"items":[{uri,video,duration_ms,thumbnail}]}`;
/// anything malformed reads as an empty, allowed list.
fn parse_recent_media(json: &str) -> (Vec<mesa_proto::RecentMediaItem>, bool) {
    #[derive(serde::Deserialize, Default)]
    struct Reply {
        #[serde(default)]
        denied: bool,
        #[serde(default)]
        items: Vec<mesa_proto::RecentMediaItem>,
    }
    let reply: Reply = serde_json::from_str(json).unwrap_or_default();
    (reply.items.into_iter().take(12).collect(), reply.denied)
}

#[cfg(test)]
mod recent_media_tests {
    #[test]
    fn host_media_json_parses_and_caps() {
        let (items, denied) = super::parse_recent_media(
            r#"{"denied":false,"items":[{"uri":"content://m/1","video":true,"duration_ms":1500,"thumbnail":"abc"}]}"#,
        );
        assert!(!denied);
        assert_eq!(items[0].uri, "content://m/1");
        assert!(items[0].video);
        assert_eq!(super::parse_recent_media("nope").0.len(), 0);
        assert!(super::parse_recent_media(r#"{"denied":true}"#).1);
    }

    #[test]
    fn video_duration_formats_compact_badge() {
        assert_eq!(super::format_video_duration(11.4), "0:11");
        assert_eq!(super::format_video_duration(65.0), "1:05");
        assert_eq!(super::format_video_duration(0.0), "");
        assert_eq!(super::format_video_duration(f64::NAN), "");
    }
}
