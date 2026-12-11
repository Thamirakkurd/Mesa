//! Screenshot capture, Rust-side downscaling and JPEG/base64 staging.
//!
//! `screencap -p` runs through the serialized pilot service on the Android
//! host into a shell-owned tmp PNG, which is base64-framed back over the
//! persistent shell and always removed device-side; the daemon decodes the
//! PNG with the pure-Rust `image` crate, downscales proportionally and
//! stages a compact JPEG under `<data_dir>/pilot/screenshots/` so multimodal
//! models receive a small, directly readable image.

use std::path::{Path, PathBuf};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use image::{codecs::jpeg::JpegEncoder, imageops::FilterType, ExtendedColorType, ImageFormat};
use mesa_core::now_ms;

use super::framing::{decode_b64_stdout, new_marker};
use super::{PilotCall, PilotService, CAPTURE_TIMEOUT};

/// Width used when the caller does not ask for a specific one.
pub const DEFAULT_MAX_WIDTH: u32 = 720;
/// Smallest accepted downscale width.
pub const MIN_MAX_WIDTH: u32 = 240;
/// Largest accepted downscale width (bounded for the control lane).
pub const MAX_MAX_WIDTH: u32 = 1440;
/// Compact JPEG quality used for screenshots (quota-efficient default).
pub const JPEG_QUALITY: u8 = 72;
/// Smallest accepted JPEG quality for `screenshot(quality)`.
pub const MIN_QUALITY: u8 = 40;
/// Largest accepted JPEG quality for `screenshot(quality)`.
pub const MAX_QUALITY: u8 = 90;
/// Width used by `screenshot(high_res: true)`.
pub const HIGH_RES_MAX_WIDTH: u32 = 1440;

/// One captured, staged screenshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Screenshot {
    pub mime_type: String,
    pub base64: String,
    pub staged_path: PathBuf,
    pub width: u32,
    pub height: u32,
}

/// Clamp a requested width into `240..=1440`.
pub fn clamp_max_width(value: u32) -> u32 {
    value.clamp(MIN_MAX_WIDTH, MAX_MAX_WIDTH)
}

/// Clamp a requested JPEG quality into `40..=90`.
pub fn clamp_quality(value: u8) -> u8 {
    value.clamp(MIN_QUALITY, MAX_QUALITY)
}

/// Effective `screenshot` width: `high_res` always wins with 1440.
pub fn screenshot_width(max_width: Option<u32>, high_res: bool) -> u32 {
    if high_res {
        HIGH_RES_MAX_WIDTH
    } else {
        clamp_max_width(max_width.unwrap_or(DEFAULT_MAX_WIDTH))
    }
}

/// Proportional target size for one downscale.
pub fn scaled_size(width: u32, height: u32, max_width: u32) -> (u32, u32) {
    if width == 0 || height == 0 || width <= max_width {
        return (width.max(1), height.max(1));
    }
    let scaled_height =
        (u64::from(height) * u64::from(max_width) + u64::from(width) / 2) / u64::from(width);
    (max_width, (scaled_height as u32).max(1))
}

/// Host command capturing one PNG to `tmp`, base64-framing it back over
/// the shell stdout and always removing the tmp file; the capture's exit
/// code is preserved as the command's exit code.
///
/// Binary PNG bytes never travel raw over the control channel: the device
/// `base64` output is decoded in Rust by [`decode_b64_stdout`].
pub fn screencap_command(display_id: Option<u32>, tmp: &str) -> String {
    let capture = match display_id {
        Some(id) => format!("screencap -d {id} -p {tmp}"),
        None => format!("screencap -p {tmp}"),
    };
    format!("{capture} && base64 {tmp}; rc=$?; rm -f {tmp}; exit $rc")
}

/// Capture a screenshot through the serialized pilot service.
///
/// Runs under `rish_lock` via [`PilotService::run_with_timeout`], so a
/// capture can never overlap (or be overlapped by) another host command.
pub async fn capture_screenshot(
    service: &PilotService,
    call: &PilotCall,
    display_id: Option<u32>,
    max_width: Option<u32>,
    quality: Option<u8>,
) -> Result<Screenshot, String> {
    let marker = new_marker();
    let tmp = format!("/data/local/tmp/mesa_pilot_{marker}.png");
    let command = screencap_command(display_id, &tmp);
    let output = service
        .run_with_timeout(call, &command, CAPTURE_TIMEOUT)
        .await?;
    if !output.ok() {
        return Err(format!(
            "screencap failed (exit {}): {}",
            output.code,
            output.combined()
        ));
    }
    let png = decode_b64_stdout(&output.stdout)?;
    if png.is_empty() {
        return Err("screencap returned no image data".to_owned());
    }
    encode_screenshot(&png, &service.screenshot_dir(), max_width, quality)
}

/// Decode a PNG, downscale it and stage a compact JPEG.
///
/// Kept synchronous and pure so host tests exercise the exact same path as the
/// on-device daemon.
pub fn encode_screenshot(
    png: &[u8],
    screenshots_dir: &Path,
    max_width: Option<u32>,
    quality: Option<u8>,
) -> Result<Screenshot, String> {
    let image = image::load_from_memory_with_format(png, ImageFormat::Png)
        .map_err(|err| format!("cannot decode screenshot PNG: {err}"))?;
    let limit = clamp_max_width(max_width.unwrap_or(DEFAULT_MAX_WIDTH));
    let (width, height) = (image.width(), image.height());
    let (target_width, target_height) = scaled_size(width, height, limit);
    let scaled = if (target_width, target_height) == (width, height) {
        image
    } else {
        image.resize_exact(target_width, target_height, FilterType::Triangle)
    };
    let rgb = scaled.to_rgb8();
    let mut jpeg: Vec<u8> = Vec::new();
    let quality = clamp_quality(quality.unwrap_or(JPEG_QUALITY));
    let mut encoder = JpegEncoder::new_with_quality(&mut jpeg, quality);
    encoder
        .encode(
            rgb.as_raw(),
            target_width,
            target_height,
            ExtendedColorType::Rgb8,
        )
        .map_err(|err| format!("cannot encode screenshot JPEG: {err}"))?;
    std::fs::create_dir_all(screenshots_dir)
        .map_err(|err| format!("cannot create {}: {err}", screenshots_dir.display()))?;
    let staged_path = screenshots_dir.join(format!("cap-{}.jpg", now_ms()));
    std::fs::write(&staged_path, &jpeg)
        .map_err(|err| format!("cannot write {}: {err}", staged_path.display()))?;
    Ok(Screenshot {
        mime_type: "image/jpeg".to_owned(),
        base64: STANDARD.encode(&jpeg),
        staged_path,
        width: target_width,
        height: target_height,
    })
}

#[cfg(test)]
mod tests {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use image::{codecs::png::PngEncoder, ExtendedColorType, ImageEncoder, Rgb, RgbImage};
    use tempfile::tempdir;

    use super::{
        clamp_max_width, clamp_quality, encode_screenshot, scaled_size, screencap_command,
        screenshot_width, HIGH_RES_MAX_WIDTH, JPEG_QUALITY,
    };

    fn png_bytes(width: u32, height: u32) -> Vec<u8> {
        let buffer = RgbImage::from_pixel(width, height, Rgb([24, 32, 48]));
        let mut png: Vec<u8> = Vec::new();
        let encoder = PngEncoder::new(&mut png);
        encoder
            .write_image(buffer.as_raw(), width, height, ExtendedColorType::Rgb8)
            .expect("png encodes");
        png
    }

    #[test]
    fn width_is_clamped_and_aspect_ratio_is_kept() {
        assert_eq!(clamp_max_width(10), 240);
        assert_eq!(clamp_max_width(720), 720);
        assert_eq!(clamp_max_width(99_999), 1440);
        assert_eq!(scaled_size(1080, 2400, 720), (720, 1600));
        assert_eq!(scaled_size(300, 600, 720), (300, 600));
        assert_eq!(scaled_size(0, 600, 720), (1, 600));
    }

    #[test]
    fn screenshot_is_a_compact_staged_jpeg() {
        let dir = tempdir().expect("tempdir");
        let screenshots = dir.path().join("pilot").join("screenshots");
        let shot = encode_screenshot(&png_bytes(1000, 500), &screenshots, Some(400), None)
            .expect("screenshot");
        assert_eq!(shot.mime_type, "image/jpeg");
        assert_eq!((shot.width, shot.height), (400, 200));
        assert!(shot.staged_path.starts_with(&screenshots));
        assert_eq!(
            shot.staged_path.extension().and_then(|ext| ext.to_str()),
            Some("jpg")
        );
        let staged = std::fs::read(&shot.staged_path).expect("staged file");
        assert_eq!(staged.first().copied(), Some(0xFF));
        assert_eq!(staged.get(1).copied(), Some(0xD8));
        let decoded = STANDARD.decode(&shot.base64).expect("base64");
        assert_eq!(decoded, staged);
    }

    #[test]
    fn invalid_png_is_reported_without_panicking() {
        let dir = tempdir().expect("tempdir");
        let error = encode_screenshot(b"not a png", dir.path(), None, None).expect_err("rejected");
        assert!(error.contains("PNG"));
    }

    #[test]
    fn quality_defaults_to_72_and_clamps_to_40_through_90() {
        assert_eq!(JPEG_QUALITY, 72);
        assert_eq!(clamp_quality(0), 40);
        assert_eq!(clamp_quality(39), 40);
        assert_eq!(clamp_quality(72), 72);
        assert_eq!(clamp_quality(90), 90);
        assert_eq!(clamp_quality(255), 90);
    }

    #[test]
    fn high_res_forces_the_1440_width() {
        assert_eq!(HIGH_RES_MAX_WIDTH, 1440);
        assert_eq!(screenshot_width(None, true), 1440);
        assert_eq!(screenshot_width(Some(400), true), 1440);
        assert_eq!(screenshot_width(Some(400), false), 400);
        assert_eq!(screenshot_width(None, false), 720);
    }

    #[test]
    fn screencap_command_frames_png_as_base64_and_always_cleans_up() {
        let tmp = "/data/local/tmp/mesa_pilot_deadbeef.png";
        assert_eq!(
            screencap_command(None, tmp),
            format!("screencap -p {tmp} && base64 {tmp}; rc=$?; rm -f {tmp}; exit $rc")
        );
        assert_eq!(
            screencap_command(Some(2), tmp),
            format!("screencap -d 2 -p {tmp} && base64 {tmp}; rc=$?; rm -f {tmp}; exit $rc")
        );
    }

    #[test]
    fn explicit_quality_still_produces_a_jpeg() {
        let dir = tempdir().expect("tempdir");
        let shot = encode_screenshot(&png_bytes(320, 200), dir.path(), None, Some(95))
            .expect("screenshot at clamped quality");
        assert_eq!((shot.width, shot.height), (320, 200));
        assert!(shot.base64.len() > 16);
    }
}
