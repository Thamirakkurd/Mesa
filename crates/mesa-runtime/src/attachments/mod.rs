//! Filesystem staging for picked files and screenshots.
//!
//! All work here is blocking and pure: callers wrap the staging functions in
//! `spawn_blocking`. Only names, paths and a tiny base64 JPEG thumbnail leave
//! this module; attachment bytes never reach a control frame.

use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::io::{self, Cursor, ErrorKind};
use std::path::{Component, Path, PathBuf};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use image::{
    codecs::jpeg::JpegEncoder, imageops::FilterType, metadata::Orientation, DynamicImage,
    ImageDecoder, ImageReader,
};
use serde::{Deserialize, Serialize};

pub mod page;
pub mod text;
pub mod video;

pub use video::{
    choose_video_strategy, ffprobe_script, keyframe_script, metadata_summary, parse_ffprobe,
    VideoStrategy,
};

/// Hard cap for one staged attachment (100 MiB).
pub const MAX_ATTACHMENT_BYTES: u64 = 100 * 1024 * 1024;

/// The longest side of a picture that goes to a model. They look at no more than this.
const SENT_EDGE: u32 = 2048;
const SENT_QUALITY: u8 = 85;
/// A smaller file is sent as it is.
const SENT_AS_IS_BYTES: usize = 600 * 1024;
const THUMBNAIL_WIDTH: u32 = 320;
const THUMBNAIL_QUALITY: u8 = 65;
const NAME_MAX_CHARS: usize = 96;

/// One attachment staged in an app-private directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StagedAttachment {
    pub id: String,
    pub name: String,
    pub mime: String,
    pub size_bytes: u64,
    /// Empty until the caller fills it via [`guest_path_for`]. Host paths are
    /// never derived here.
    pub guest_path: String,
    /// Daemon-visible path of the staged copy.
    pub local_path: String,
    /// Base64 JPEG (at most 320px wide); empty when no thumbnail was possible.
    pub thumbnail: String,
    pub kind: AttachmentKind,
    /// What else the user should see of it, such as the site of a page or a video's duration.
    #[serde(default)]
    pub detail: String,
    /// Keyframe image copies extracted under the hood for image-only models.
    /// Never exposed as separate composer chips or sent-bubble pictures;
    /// removed with the parent video and expanded only for providers/CLIs that
    /// cannot read video natively.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub video_frames: Vec<StagedAttachment>,
}

/// Coarse media class used to choose a preview and a provider payload shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AttachmentKind {
    Image,
    Video,
    File,
    Screenshot,
    /// A web page that was shared: its words, or only its address.
    Page,
}

impl AttachmentKind {
    /// Stable lowercase value used by the UI wire type and notices.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Video => "video",
            Self::File => "file",
            Self::Screenshot => "screenshot",
            Self::Page => "page",
        }
    }
}

impl fmt::Display for AttachmentKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Build the guest-side path for a staged attachment.
///
/// The host path is deliberately private to the daemon; this is the only way a
/// caller turns `<id>-<name>` into a `/workspace/<project>/...` guest path.
pub fn guest_path_for(project_dir_name: &str, relative: &str) -> String {
    let project = project_dir_name.trim().trim_matches('/');
    let relative = relative.trim().trim_start_matches('/');
    match (project.is_empty(), relative.is_empty()) {
        (true, true) => "/workspace".to_owned(),
        (true, false) => format!("/workspace/{relative}"),
        (false, true) => format!("/workspace/{project}"),
        (false, false) => format!("/workspace/{project}/{relative}"),
    }
}

/// Map an arbitrary picked name to a safe single path component.
///
/// Non-ASCII and punctuation become `_`, runs of `_` collapse, leading dots are
/// dropped and the result is capped at 96 characters.
pub fn sanitize_name(raw: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len());
    let mut previous_underscore = false;
    for ch in raw.chars() {
        let allowed = ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-');
        let ch = if allowed { ch } else { '_' };
        if ch == '_' && previous_underscore {
            continue;
        }
        previous_underscore = ch == '_';
        cleaned.push(ch);
    }
    let capped: String = cleaned
        .trim_start_matches('.')
        .chars()
        .take(NAME_MAX_CHARS)
        .collect();
    if capped.is_empty() {
        "file".to_owned()
    } else {
        capped
    }
}

/// Copy a picked file into `attachments_dir` and stage its preview.
pub fn stage_file(
    attachments_dir: &Path,
    source: &Path,
    name: &str,
    mime: &str,
    id: &str,
) -> Result<StagedAttachment, String> {
    let metadata =
        fs::metadata(source).map_err(|err| format!("cannot stat {}: {err}", source.display()))?;
    if metadata.len() > MAX_ATTACHMENT_BYTES {
        return Err(too_large());
    }
    let bytes =
        fs::read(source).map_err(|err| format!("cannot read {}: {err}", source.display()))?;
    store_attachment(attachments_dir, name, id, mime, bytes, kind_from_mime(mime))
}

/// Stage in-memory bytes (used by screenshots and SAF picks).
pub fn stage_bytes(
    attachments_dir: &Path,
    name: &str,
    mime: String,
    bytes: Vec<u8>,
    id: &str,
) -> Result<StagedAttachment, String> {
    let lowered = mime.to_ascii_lowercase();
    let kind = if lowered.contains("screenshot") || name.starts_with("screen-") {
        AttachmentKind::Screenshot
    } else {
        kind_from_mime(&mime)
    };
    store_attachment(attachments_dir, name, id, &mime, bytes, kind)
}

/// Ensure the project's git exclude file ignores the `.mesa/` work folder.
///
/// Returns `true` only when the line was actually appended. A missing `.git`
/// directory is a no-op, and repeated calls never duplicate the line.
pub fn ensure_git_exclude(project_dir: &Path) -> Result<bool, String> {
    let git_dir = project_dir.join(".git");
    if !git_dir.exists() {
        return Ok(false);
    }
    let exclude = git_dir.join("info").join("exclude");
    let existing = match fs::read(&exclude) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(err) if err.kind() == ErrorKind::NotFound => String::new(),
        Err(err) => return Err(format!("cannot read {}: {err}", exclude.display())),
    };
    if existing.lines().any(|line| line.trim() == ".mesa/") {
        return Ok(false);
    }
    let parent = exclude.parent().unwrap_or(project_dir);
    fs::create_dir_all(parent)
        .map_err(|err| format!("cannot create {}: {err}", parent.display()))?;
    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(".mesa/\n");
    fs::write(&exclude, updated)
        .map_err(|err| format!("cannot write {}: {err}", exclude.display()))?;
    Ok(true)
}

/// Keep only safe path-component characters for a chat or draft attachment folder.
pub fn sanitize_chat_key(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .collect();
    if clean.is_empty() {
        "draft".to_owned()
    } else {
        clean
    }
}

/// Legacy pre-isolation General attachment root (`<data>/workspace/.mesa/attachments`).
pub fn legacy_general_attachments_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("workspace").join(".mesa").join("attachments")
}

/// Location for staged attachments of `chat_id`, matching the host directory
/// bind-mounted into the Linux guest.
///
/// Project chats bind `<project>` at `/workspace/<project>`, so attachments live
/// under `<project>/.mesa/attachments/<chat>`. General chats never mount the
/// shared `workspace/` parent — each chat mounts its own private
/// `<data>/chat-files/<chat>/workspace` at `/workspace` — so their attachments
/// live under `<data>/chat-files/<chat>/workspace/.mesa/attachments/<chat>`.
pub fn attachments_dir_for_chat(
    data_dir: &Path,
    project_dir: Option<&Path>,
    chat_id: &str,
) -> Result<PathBuf, String> {
    let chat = sanitize_chat_key(chat_id);
    let (base, dir) = match project_dir {
        Some(project) => (
            project,
            project.join(".mesa").join("attachments").join(&chat),
        ),
        None => {
            let workspace = crate::files::outputs::chat_workspace(data_dir, &chat)
                .ok_or_else(|| "invalid chat id for attachments".to_owned())?;
            (
                data_dir,
                workspace.join(".mesa").join("attachments").join(&chat),
            )
        }
    };
    crate::pilot::paths::reject_symlinks(&dir, base)?;
    fs::create_dir_all(&dir).map_err(|err| format!("cannot create {}: {err}", dir.display()))?;
    if !crate::files::outputs::confined(base, &dir) {
        return Err(format!(
            "attachment folder escapes boundary: {}",
            dir.display()
        ));
    }
    Ok(dir)
}

/// Move one pending attachment (plus its `.sent.jpg` copy and extracted video
/// frames) into `target_dir` when it was staged under a different folder (for
/// example a pre-session `draft_*` folder or another project before switching).
pub fn relocate_attachment(
    data_dir: &Path,
    project_dir: Option<&Path>,
    target_dir: &Path,
    item: &mut StagedAttachment,
) -> Result<(), String> {
    for frame in &mut item.video_frames {
        relocate_attachment(data_dir, project_dir, target_dir, frame)?;
    }
    let src = PathBuf::from(&item.local_path);
    if src.parent() == Some(target_dir) {
        return Ok(());
    }
    let dest_base = project_dir.unwrap_or(data_dir);
    crate::pilot::paths::reject_symlinks(target_dir, dest_base)?;
    fs::create_dir_all(target_dir)
        .map_err(|err| format!("cannot create {}: {err}", target_dir.display()))?;
    if !crate::files::outputs::confined(dest_base, target_dir) {
        return Err(format!(
            "attachment folder escapes boundary: {}",
            target_dir.display()
        ));
    }
    let src_base = if src.starts_with(data_dir) {
        data_dir
    } else if src.starts_with(dest_base) {
        dest_base
    } else {
        return Err(format!(
            "staged attachment outside data dir: {}",
            src.display()
        ));
    };
    crate::pilot::paths::reject_symlinks(&src, src_base)?;
    let meta = fs::symlink_metadata(&src)
        .map_err(|err| format!("cannot stat {}: {err}", src.display()))?;
    if !meta.is_file() {
        return Err(format!(
            "staged attachment is not a file: {}",
            src.display()
        ));
    }
    if !crate::files::outputs::confined(src_base, &src) {
        return Err(format!(
            "staged attachment escapes boundary: {}",
            src.display()
        ));
    }
    let file_name = src
        .file_name()
        .ok_or_else(|| format!("missing file name in {}", src.display()))?;
    let dst = target_dir.join(file_name);
    crate::pilot::paths::reject_symlinks(&dst, dest_base)?;
    move_file(&src, &dst)?;
    if !crate::files::outputs::confined(dest_base, &dst) {
        return Err(format!(
            "relocated attachment escapes boundary: {}",
            dst.display()
        ));
    }
    let old_sent = sent_copy(&item.local_path);
    if fs::symlink_metadata(&old_sent).is_ok_and(|meta| meta.is_file()) {
        let new_sent = sent_copy(&dst.to_string_lossy());
        if crate::pilot::paths::reject_symlinks(&new_sent, dest_base).is_ok() {
            if let Err(err) = move_file(&old_sent, &new_sent) {
                log::warn!("cannot move {}: {err}", old_sent.display());
            }
        }
    }
    let old_frames = PathBuf::from(format!("{}-frames", item.local_path));
    if fs::symlink_metadata(&old_frames).is_ok_and(|meta| meta.is_dir())
        && crate::files::outputs::confined(src_base, &old_frames)
    {
        let _ = fs::remove_dir_all(&old_frames);
    }
    prune_empty_draft_ancestors(data_dir, src.parent());
    item.local_path = dst.to_string_lossy().into_owned();
    Ok(())
}

/// Mirror pre-isolation General attachments of `session_id` from
/// `<data>/workspace/.mesa/attachments/` into the chat's private
/// `<data>/chat-files/<session_id>/workspace/.mesa/attachments/` tree.
///
/// Originals are copied (never moved) so existing SQLite `message_files` rows
/// keep resolving when the user taps an older attachment in chat history.
pub fn sync_legacy_general_attachments(
    data_dir: &Path,
    session_id: &str,
    recorded_local_paths: &[String],
) -> io::Result<()> {
    let Some(chat_ws) = crate::files::outputs::chat_workspace(data_dir, session_id) else {
        return Ok(());
    };
    let legacy_root = legacy_general_attachments_dir(data_dir);
    if !legacy_root.is_dir() {
        return Ok(());
    }
    let mut sources = BTreeSet::new();
    let canonical_legacy = legacy_root.canonicalize().ok();
    for raw in recorded_local_paths {
        let candidate = PathBuf::from(raw);
        if candidate.starts_with(&legacy_root) {
            sources.insert(candidate);
        } else if let Some(canon) = canonical_legacy.as_deref() {
            // Handle Android `/data/data` vs `/data/user/0` prefix drift cleanly.
            if let Ok(resolved) = candidate.canonicalize() {
                if let Ok(rel) = resolved.strip_prefix(canon) {
                    if !rel.as_os_str().is_empty()
                        && rel
                            .components()
                            .all(|component| matches!(component, Component::Normal(_)))
                    {
                        sources.insert(legacy_root.join(rel));
                    }
                }
            }
        }
    }
    let session_legacy = legacy_root.join(session_id);
    if crate::pilot::paths::reject_symlinks(&session_legacy, data_dir).is_ok()
        && fs::symlink_metadata(&session_legacy).is_ok_and(|meta| meta.is_dir())
    {
        if let Ok(entries) = fs::read_dir(&session_legacy) {
            for entry in entries.flatten() {
                let path = entry.path();
                if fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file()) {
                    sources.insert(path);
                }
            }
        }
    }
    if sources.is_empty() {
        return Ok(());
    }
    let dest_root = chat_ws.join(".mesa").join("attachments");
    for src in sources {
        if crate::pilot::paths::reject_symlinks(&src, data_dir).is_err() {
            continue;
        }
        if !fs::symlink_metadata(&src).is_ok_and(|meta| meta.is_file()) {
            continue;
        }
        if !crate::files::outputs::confined(data_dir, &src) {
            continue;
        }
        let Ok(rel) = src.strip_prefix(&legacy_root) else {
            continue;
        };
        if rel.as_os_str().is_empty()
            || !rel
                .components()
                .all(|component| matches!(component, Component::Normal(_)))
        {
            continue;
        }
        let dst = dest_root.join(rel);
        crate::pilot::paths::reject_symlinks(&dst, data_dir).map_err(io::Error::other)?;
        if dst.symlink_metadata().is_ok() {
            continue;
        }
        let Some(parent) = dst.parent() else {
            continue;
        };
        crate::pilot::paths::reject_symlinks(parent, data_dir).map_err(io::Error::other)?;
        fs::create_dir_all(parent)?;
        if !crate::files::outputs::confined(data_dir, parent) {
            return Err(io::Error::other("Invalid legacy attachment folder"));
        }
        fs::copy(&src, &dst)?;
        if !crate::files::outputs::confined(data_dir, &dst) {
            let _ = fs::remove_file(&dst);
            return Err(io::Error::other("Invalid legacy attachment path"));
        }
    }
    Ok(())
}

fn move_file(src: &Path, dst: &Path) -> Result<(), String> {
    if src == dst {
        return Ok(());
    }
    if fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    fs::copy(src, dst)
        .map_err(|err| format!("cannot copy {} to {}: {err}", src.display(), dst.display()))?;
    let _ = fs::remove_file(src);
    Ok(())
}

/// Remove empty `draft_*` directories left behind after adopting draft attachments.
/// `fs::remove_dir` only removes empty directories, so active files stay untouched.
fn prune_empty_draft_ancestors(data_dir: &Path, start: Option<&Path>) {
    let Some(dir) = start else {
        return;
    };
    let is_draft = dir
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with("draft_"));
    if !is_draft {
        return;
    }
    let chat_files = data_dir.join("chat-files");
    if dir.starts_with(&chat_files) {
        let mut current = Some(dir);
        while let Some(folder) = current {
            if folder == chat_files || folder == data_dir {
                break;
            }
            if fs::remove_dir(folder).is_err() {
                break;
            }
            current = folder.parent();
        }
    } else {
        let _ = fs::remove_dir(dir);
    }
}

/// Workspace-relative path of a staged copy: `.mesa/attachments/<chat>/<file>`
/// for per-chat folders, `.mesa/attachments/<file>` for older flat copies.
pub fn attachment_relative(local_path: &str) -> String {
    let path = Path::new(local_path);
    let file = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let parent = path
        .parent()
        .and_then(Path::file_name)
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    if parent.is_empty() || parent == "attachments" {
        format!(".mesa/attachments/{file}")
    } else {
        format!(".mesa/attachments/{parent}/{file}")
    }
}

fn too_large() -> String {
    format!(
        "attachment exceeds {} MiB",
        MAX_ATTACHMENT_BYTES / (1024 * 1024)
    )
}

fn kind_from_mime(mime: &str) -> AttachmentKind {
    let lowered = mime.trim().to_ascii_lowercase();
    if lowered.starts_with("image/") {
        AttachmentKind::Image
    } else if lowered.starts_with("video/") {
        AttachmentKind::Video
    } else {
        AttachmentKind::File
    }
}

/// File extension for common media MIME types.
fn extension_for_mime(mime: &str) -> Option<&'static str> {
    let lowered = mime.trim().to_ascii_lowercase();
    let essence = lowered.split(';').next().unwrap_or_default().trim();
    let ext = match essence {
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "video/quicktime" => "mov",
        "video/3gpp" => "3gp",
        "video/x-matroska" => "mkv",
        "audio/mp4" | "audio/x-m4a" | "audio/m4a" => "m4a",
        "audio/mpeg" => "mp3",
        "audio/wav" | "audio/x-wav" => "wav",
        "audio/ogg" => "ogg",
        "audio/flac" => "flac",
        "audio/aac" => "aac",
        "audio/webm" => "webm",
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/heic" => "heic",
        "application/pdf" => "pdf",
        "text/plain" => "txt",
        _ => return None,
    };
    Some(ext)
}

/// Append a MIME-derived extension when the picked name has none.
///
/// SAF often reports bare names such as `video_833502`; without an extension
/// CLI agents and their file tools cannot tell the staged copy is a video.
fn with_mime_extension(name: String, mime: &str) -> String {
    if Path::new(&name).extension().is_some() {
        return name;
    }
    match extension_for_mime(mime) {
        Some(ext) => format!("{name}.{ext}"),
        None => name,
    }
}

fn store_attachment(
    attachments_dir: &Path,
    name: &str,
    id: &str,
    mime: &str,
    bytes: Vec<u8>,
    kind: AttachmentKind,
) -> Result<StagedAttachment, String> {
    if bytes.len() as u64 > MAX_ATTACHMENT_BYTES {
        return Err(too_large());
    }
    let safe_name = with_mime_extension(sanitize_name(name), mime);
    let file_name = format!("{}-{safe_name}", sanitize_name(id));
    fs::create_dir_all(attachments_dir)
        .map_err(|err| format!("cannot create {}: {err}", attachments_dir.display()))?;
    let destination = attachments_dir.join(&file_name);
    if fs::symlink_metadata(&destination).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Err(format!("symlink not allowed: {}", destination.display()));
    }
    fs::write(&destination, &bytes)
        .map_err(|err| format!("cannot write {}: {err}", destination.display()))?;
    let thumbnail = if matches!(kind, AttachmentKind::Image | AttachmentKind::Screenshot) {
        prepare_picture(&bytes, &destination)
    } else {
        String::new()
    };
    Ok(StagedAttachment {
        id: id.to_owned(),
        name: if name.trim().is_empty() {
            file_name
        } else {
            name.trim().to_owned()
        },
        mime: mime.to_owned(),
        size_bytes: bytes.len() as u64,
        guest_path: String::new(),
        local_path: destination.to_string_lossy().into_owned(),
        thumbnail,
        kind,
        detail: String::new(),
        video_frames: Vec::new(),
    })
}

/// The smaller copy of a staged picture, for sending. A phone's photo has several MB, and
/// that takes seconds on a mobile network.
pub(crate) fn sent_copy(local_path: &str) -> PathBuf {
    PathBuf::from(format!("{local_path}.sent.jpg"))
}

/// Keep a smaller copy for sending if the picture is large. The answer is its thumbnail.
fn prepare_picture(bytes: &[u8], destination: &Path) -> String {
    let Some(mut picture) = decode_upright(bytes) else {
        return String::new();
    };
    if bytes.len() > SENT_AS_IS_BYTES && !see_through(&picture) {
        if picture.width().max(picture.height()) > SENT_EDGE {
            picture = picture.resize(SENT_EDGE, SENT_EDGE, FilterType::Triangle);
        }
        let small = jpeg(&picture, SENT_QUALITY).filter(|small| small.len() < bytes.len());
        if let Some(small) = small {
            if let Err(err) = fs::write(sent_copy(&destination.to_string_lossy()), small) {
                log::warn!("cannot keep the smaller picture: {err}");
            }
        }
    }
    let (width, height) = thumbnail_size(picture.width(), picture.height());
    if (width, height) != (picture.width(), picture.height()) {
        picture = picture.resize_exact(width, height, FilterType::Triangle);
    }
    jpeg(&picture, THUMBNAIL_QUALITY).map_or_else(String::new, |small| STANDARD.encode(small))
}

/// Cameras store a photo as the sensor saw it, and beside it how to turn it.
fn decode_upright(bytes: &[u8]) -> Option<DynamicImage> {
    let reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format();
    let mut decoder = reader.ok()?.into_decoder().ok()?;
    let turned = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut picture = DynamicImage::from_decoder(decoder).ok()?;
    picture.apply_orientation(turned);
    Some(picture)
}

/// Whether something shows through it. A JPEG cannot keep that.
fn see_through(picture: &DynamicImage) -> bool {
    picture.color().has_alpha() && picture.to_rgba8().pixels().any(|dot| dot.0[3] < u8::MAX)
}

fn jpeg(picture: &DynamicImage, quality: u8) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    let encoder = JpegEncoder::new_with_quality(&mut bytes, quality);
    picture.to_rgb8().write_with_encoder(encoder).ok()?;
    Some(bytes)
}

fn thumbnail_size(width: u32, height: u32) -> (u32, u32) {
    if width == 0 || height == 0 || width <= THUMBNAIL_WIDTH {
        return (width.max(1), height.max(1));
    }
    let scaled_height =
        (u64::from(height) * u64::from(THUMBNAIL_WIDTH) + u64::from(width) / 2) / u64::from(width);
    (THUMBNAIL_WIDTH, scaled_height.max(1) as u32)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use image::codecs::{jpeg::JpegEncoder, png::PngEncoder};
    use image::{ExtendedColorType, ImageEncoder, Rgb, RgbImage};
    use tempfile::tempdir;

    use super::{
        attachments_dir_for_chat, ensure_git_exclude, guest_path_for,
        legacy_general_attachments_dir, relocate_attachment, sanitize_name, sent_copy, stage_bytes,
        sync_legacy_general_attachments, with_mime_extension, AttachmentKind, SENT_AS_IS_BYTES,
    };

    fn png_bytes() -> Vec<u8> {
        let source = RgbImage::from_pixel(200, 100, Rgb([12, 34, 56]));
        let mut png = Vec::new();
        PngEncoder::new(&mut png)
            .write_image(source.as_raw(), 200, 100, ExtendedColorType::Rgb8)
            .expect("png encodes");
        png
    }

    #[test]
    fn sanitize_name_removes_traversal_and_bounds_length() {
        assert_eq!(sanitize_name("../evil"), "_evil");
        assert_eq!(sanitize_name("  a__b/c.png "), "_a_b_c.png_");
        assert_eq!(sanitize_name("..."), "file");
        assert_eq!(sanitize_name(""), "file");
        assert_eq!(sanitize_name(&"a".repeat(100)).len(), 96);
    }

    #[test]
    fn kind_has_stable_wire_names() {
        let kinds = [
            AttachmentKind::Image,
            AttachmentKind::Video,
            AttachmentKind::File,
            AttachmentKind::Screenshot,
        ];
        let names: Vec<&str> = kinds.iter().map(AttachmentKind::as_str).collect();
        assert_eq!(names, vec!["image", "video", "file", "screenshot"]);
        assert_eq!(AttachmentKind::Screenshot.to_string(), "screenshot");
    }

    #[test]
    fn guest_path_is_only_built_by_the_helper() {
        assert_eq!(
            guest_path_for("my-app", "att-1-photo.png"),
            "/workspace/my-app/att-1-photo.png"
        );
        assert_eq!(guest_path_for("my-app", ""), "/workspace/my-app");
        assert_eq!(guest_path_for("", "att-1"), "/workspace/att-1");
    }

    #[test]
    fn ensure_git_exclude_is_idempotent() {
        let dir = tempdir().expect("tempdir");
        let project = dir.path();
        assert!(!ensure_git_exclude(project).expect("no git repo"));
        let info = project.join(".git").join("info");
        fs::create_dir_all(&info).expect("git info");
        fs::write(info.join("exclude"), "build/\n").expect("exclude");
        assert!(ensure_git_exclude(project).expect("line added"));
        let exclude = fs::read_to_string(info.join("exclude")).expect("exclude");
        assert_eq!(exclude, "build/\n.mesa/\n");
        assert!(!ensure_git_exclude(project).expect("already present"));
    }

    #[test]
    fn attachments_dir_scopes_projects_and_general_chats_to_their_guest_workspace() {
        let dir = tempdir().expect("tempdir");
        let data = dir.path().join("data");
        let project = dir.path().join("project");
        let general = attachments_dir_for_chat(&data, None, "ses_1").expect("general dir");
        assert_eq!(
            general,
            data.join("chat-files/ses_1/workspace/.mesa/attachments/ses_1")
        );
        assert!(general.is_dir());
        let scoped = attachments_dir_for_chat(&data, Some(&project), "ses_2").expect("project dir");
        assert_eq!(scoped, project.join(".mesa/attachments/ses_2"));
        assert!(scoped.is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn attachments_dir_rejects_guest_planted_symlinks() {
        let dir = tempdir().expect("tempdir");
        let data = dir.path().join("data");
        let outside = dir.path().join("outside");
        fs::create_dir_all(data.join("chat-files/ses_1/workspace")).expect("ws");
        fs::create_dir_all(&outside).expect("outside");
        std::os::unix::fs::symlink(&outside, data.join("chat-files/ses_1/workspace/.mesa"))
            .expect("symlink");
        assert!(attachments_dir_for_chat(&data, None, "ses_1").is_err());
    }

    #[test]
    fn relocate_moves_draft_general_attachment_and_video_frames_to_session() {
        let dir = tempdir().expect("tempdir");
        let data = dir.path();
        let draft_dir = attachments_dir_for_chat(data, None, "draft_1").expect("draft dir");
        let mut video = stage_bytes(
            &draft_dir,
            "936582.mp4",
            "video/mp4".to_owned(),
            b"video-bytes".to_vec(),
            "att_v1",
        )
        .expect("video staged");
        let frame = stage_bytes(
            &draft_dir,
            "936582-frame-01.jpg",
            "image/jpeg".to_owned(),
            large_photo(),
            "att_f1",
        )
        .expect("frame staged");
        assert!(sent_copy(&frame.local_path).is_file());
        let old_video_path = std::path::PathBuf::from(&video.local_path);
        let old_frame_path = std::path::PathBuf::from(&frame.local_path);
        let old_sent_path = sent_copy(&frame.local_path);
        video.video_frames.push(frame);

        let session_dir = attachments_dir_for_chat(data, None, "ses_1").expect("session dir");
        relocate_attachment(data, None, &session_dir, &mut video).expect("relocated");

        let new_video_path = session_dir.join("att_v1-936582.mp4");
        let new_frame_path = session_dir.join("att_f1-936582-frame-01.jpg");
        assert_eq!(video.local_path, new_video_path.to_string_lossy());
        assert_eq!(
            video.video_frames[0].local_path,
            new_frame_path.to_string_lossy()
        );
        assert_eq!(fs::read(&new_video_path).expect("video"), b"video-bytes");
        assert!(new_frame_path.is_file());
        assert!(sent_copy(&video.video_frames[0].local_path).is_file());
        assert!(!old_video_path.exists());
        assert!(!old_frame_path.exists());
        assert!(!old_sent_path.exists());
        assert!(!data.join("chat-files/draft_1").exists());
        assert_eq!(
            super::attachment_relative(&video.local_path),
            ".mesa/attachments/ses_1/att_v1-936582.mp4"
        );
    }

    #[test]
    fn legacy_general_attachments_sync_only_the_chats_own_files() {
        let dir = tempdir().expect("tempdir");
        let data = dir.path();
        let legacy = legacy_general_attachments_dir(data);
        fs::create_dir_all(legacy.join("ses_1")).expect("ses_1");
        fs::create_dir_all(legacy.join("draft_old")).expect("draft_old");
        fs::create_dir_all(legacy.join("ses_other")).expect("ses_other");

        let clip = legacy.join("ses_1/att_1-936582.mp4");
        let audio = legacy.join("draft_old/att_0-Recorder.m4a");
        let other = legacy.join("ses_other/att_2-secret.txt");
        fs::write(&clip, b"mp4").expect("clip");
        fs::write(&audio, b"m4a").expect("audio");
        fs::write(&other, b"secret").expect("other");

        let recorded = vec![audio.to_string_lossy().into_owned()];
        sync_legacy_general_attachments(data, "ses_1", &recorded).expect("synced");

        let chat_att = data.join("chat-files/ses_1/workspace/.mesa/attachments");
        assert_eq!(
            fs::read(chat_att.join("ses_1/att_1-936582.mp4")).expect("copied clip"),
            b"mp4"
        );
        assert_eq!(
            fs::read(chat_att.join("draft_old/att_0-Recorder.m4a")).expect("copied audio"),
            b"m4a"
        );
        assert!(!chat_att.join("ses_other/att_2-secret.txt").exists());
        // Originals remain intact for historical SQLite message_files rows.
        assert!(clip.is_file());
        assert!(audio.is_file());

        // Second sync is a clean no-op even if the copy was read.
        sync_legacy_general_attachments(data, "ses_1", &recorded).expect("idempotent");
    }

    #[cfg(unix)]
    #[test]
    fn legacy_general_attachments_sync_rejects_symlinks() {
        let dir = tempdir().expect("tempdir");
        let data = dir.path();
        let outside = dir.path().join("outside");
        fs::create_dir_all(&outside).expect("outside");
        let legacy = legacy_general_attachments_dir(data).join("ses_1");
        fs::create_dir_all(&legacy).expect("legacy");
        let clip = legacy.join("att_1-clip.mp4");
        fs::write(&clip, b"mp4").expect("clip");

        fs::create_dir_all(data.join("chat-files/ses_1/workspace")).expect("ws");
        std::os::unix::fs::symlink(&outside, data.join("chat-files/ses_1/workspace/.mesa"))
            .expect("symlink");
        assert!(sync_legacy_general_attachments(data, "ses_1", &[]).is_err());
        assert!(!outside.join("attachments/ses_1/att_1-clip.mp4").exists());
    }

    #[test]
    fn bytes_are_staged_with_a_compact_thumbnail() {
        let dir = tempdir().expect("tempdir");
        let root = dir.path().join("attachments");
        let bytes = png_bytes();
        let expected_size = bytes.len() as u64;
        let staged = stage_bytes(&root, "photo.png", "image/png".to_owned(), bytes, "att-1")
            .expect("staged");
        assert_eq!(staged.id, "att-1");
        assert_eq!(staged.name, "photo.png");
        assert_eq!(staged.kind, AttachmentKind::Image);
        assert_eq!(staged.size_bytes, expected_size);
        assert!(staged.thumbnail.starts_with("/9j/"));
        assert!(staged.guest_path.is_empty());
        assert_eq!(
            staged.local_path,
            root.join("att-1-photo.png").to_string_lossy()
        );
        assert!(root.join("att-1-photo.png").is_file());
    }

    /// A photo that is stored lying on its side, as cameras do. Its left half is noise.
    fn large_photo() -> Vec<u8> {
        let photo = RgbImage::from_fn(3000, 2000, |x, y| {
            let noise = (x.wrapping_mul(7919) ^ y.wrapping_mul(104_729)) as u8;
            Rgb(if x < 1500 { [noise; 3] } else { [250, 0, 0] })
        });
        let mut bytes = Vec::new();
        let mut encoder = JpegEncoder::new_with_quality(&mut bytes, 92);
        // One EXIF entry: orientation 6, a quarter turn to the right.
        let mut exif = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0".to_vec();
        exif.extend([0; 4]);
        encoder.set_exif_metadata(exif).expect("exif");
        photo.write_with_encoder(encoder).expect("jpeg encodes");
        bytes
    }

    #[test]
    fn a_large_photo_gets_a_smaller_upright_copy_for_sending() {
        let dir = tempdir().expect("tempdir");
        let photo = large_photo();
        assert!(photo.len() > SENT_AS_IS_BYTES);
        let staged = stage_bytes(
            dir.path(),
            "cat.jpg",
            "image/jpeg".to_owned(),
            photo,
            "att-1",
        )
        .expect("staged");
        let small = fs::read(sent_copy(&staged.local_path)).expect("a smaller copy");
        assert!(
            small.len() as u64 * 2 < staged.size_bytes,
            "{}",
            small.len()
        );
        let small = image::load_from_memory(&small)
            .expect("a picture")
            .to_rgb8();
        assert_eq!(small.dimensions(), (1365, 2048));
        // The red half is at the bottom after the turn.
        let red = small.get_pixel(700, 1900).0;
        assert!(red[0] > 200 && red[1] < 60, "{red:?}");
        assert!(!staged.thumbnail.is_empty());

        let little = stage_bytes(
            dir.path(),
            "a.png",
            "image/png".to_owned(),
            png_bytes(),
            "b",
        )
        .expect("staged");
        assert!(!sent_copy(&little.local_path).exists());
    }

    #[test]
    fn bare_names_gain_a_mime_extension() {
        assert_eq!(
            with_mime_extension("video_833502".to_owned(), "video/mp4"),
            "video_833502.mp4"
        );
        assert_eq!(
            with_mime_extension("clip.mov".to_owned(), "video/mp4"),
            "clip.mov"
        );
        assert_eq!(
            with_mime_extension("notes".to_owned(), "application/x-unknown"),
            "notes"
        );
        let dir = tempdir().expect("tempdir");
        let root = dir.path().join("attachments");
        let bytes = vec![0; 8];
        let staged =
            stage_bytes(&root, "video_1", "video/mp4".to_owned(), bytes, "att-2").expect("staged");
        assert_eq!(staged.kind, AttachmentKind::Video);
        assert!(staged.local_path.ends_with("att-2-video_1.mp4"));
    }

    #[test]
    fn screenshot_names_force_screenshot_kind() {
        let dir = tempdir().expect("tempdir");
        let staged = stage_bytes(
            &dir.path().join("attachments"),
            "screen-1.png",
            "image/png".to_owned(),
            png_bytes(),
            "shot-1",
        )
        .expect("staged");
        assert_eq!(staged.kind, AttachmentKind::Screenshot);
        assert!(staged.thumbnail.starts_with("/9j/"));
    }

    #[test]
    fn attachment_paths_keep_the_chat_folder() {
        assert_eq!(
            super::attachment_relative("/data/w/p/.mesa/attachments/s-1/att-x.png"),
            ".mesa/attachments/s-1/att-x.png"
        );
        assert_eq!(
            super::attachment_relative("/data/w/p/.mesa/attachments/att-x.png"),
            ".mesa/attachments/att-x.png"
        );
    }
}
