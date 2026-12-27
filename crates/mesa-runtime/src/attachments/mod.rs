//! Filesystem staging for picked files and screenshots.
//!
//! All work here is blocking and pure: callers wrap the staging functions in
//! `spawn_blocking`. Only names, paths and a tiny base64 JPEG thumbnail leave
//! this module; attachment bytes never reach a control frame.

use std::fmt;
use std::fs;
use std::io::{Cursor, ErrorKind};
use std::path::{Path, PathBuf};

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

/// Location for staged attachments, scoped to a project when one is active.
///
/// The general (no-project) folder lives under `workspace/` — the tree bind
/// mounted at `/workspace` in the guest — so CLI harnesses can read the same
/// `.mesa/attachments/…` guest path in both modes.
pub fn attachments_dir(data_dir: &Path, project_dir: Option<&Path>) -> PathBuf {
    let dir = match project_dir {
        Some(project) => project.join(".mesa").join("attachments"),
        None => data_dir.join("workspace").join(".mesa").join("attachments"),
    };
    if let Err(err) = fs::create_dir_all(&dir) {
        log::debug!("cannot create {}: {err}", dir.display());
    }
    dir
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
        attachments_dir, ensure_git_exclude, guest_path_for, sanitize_name, sent_copy, stage_bytes,
        with_mime_extension, AttachmentKind, SENT_AS_IS_BYTES,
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
    fn attachments_dir_prefers_the_project_workspace() {
        let dir = tempdir().expect("tempdir");
        let data = dir.path().join("data");
        let project = dir.path().join("project");
        let global = attachments_dir(&data, None);
        assert_eq!(global, data.join("workspace/.mesa/attachments"));
        assert!(global.is_dir());
        let scoped = attachments_dir(&data, Some(&project));
        assert_eq!(scoped, project.join(".mesa").join("attachments"));
        assert!(scoped.is_dir());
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
