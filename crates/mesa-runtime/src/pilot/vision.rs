//! Screenshot capture, Rust-side downscaling and JPEG/base64 staging.
//!
//! `screencap -p` runs through `rish` on the Android host; the daemon decodes
//! the PNG with the pure-Rust `image` crate, downscales proportionally and
//! stages a compact JPEG under `<data_dir>/pilot/screenshots/` so multimodal
//! models receive a small, directly readable image.

use std::path::{Path, PathBuf};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use image::{codecs::jpeg::JpegEncoder, imageops::FilterType, ExtendedColorType, ImageFormat};
use mesa_core::now_ms;
use tokio_util::sync::CancellationToken;

use super::rish::RishRunner;

/// Width used when the caller does not ask for a specific one.
pub const DEFAULT_MAX_WIDTH: u32 = 720;
/// Smallest accepted downscale width.
pub const MIN_MAX_WIDTH: u32 = 240;
/// Largest accepted downscale width (bounded for the control lane).
pub const MAX_MAX_WIDTH: u32 = 1440;
/// Compact JPEG quality used for screenshots.
pub const JPEG_QUALITY: u8 = 75;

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

/// Proportional target size for one downscale.
pub fn scaled_size(width: u32, height: u32, max_width: u32) -> (u32, u32) {
    if width == 0 || height == 0 || width <= max_width {
        return (width.max(1), height.max(1));
    }
    let scaled_height =
        (u64::from(height) * u64::from(max_width) + u64::from(width) / 2) / u64::from(width);
    (max_width, (scaled_height as u32).max(1))
}

/// Capture a screenshot through `rish` on the Android host.
pub async fn capture_screenshot(
    runner: &dyn RishRunner,
    cancel: &CancellationToken,
    screenshots_dir: &Path,
    display_id: Option<u32>,
    max_width: Option<u32>,
) -> Result<Screenshot, String> {
    let command = match display_id {
        Some(id) => format!("screencap -d {id} -p"),
        None => "screencap -p".to_owned(),
    };
    let output = runner.run_shell(&command, cancel).await?;
    if !output.ok() {
        return Err(format!("screencap failed: {}", output.combined()));
    }
    if output.stdout.is_empty() {
        return Err("screencap returned no image data".to_owned());
    }
    encode_screenshot(&output.stdout, screenshots_dir, max_width)
}

/// Decode a PNG, downscale it and stage a compact JPEG.
///
/// Kept synchronous and pure so host tests exercise the exact same path as the
/// on-device daemon.
pub fn encode_screenshot(
    png: &[u8],
    screenshots_dir: &Path,
    max_width: Option<u32>,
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
    let mut encoder = JpegEncoder::new_with_quality(&mut jpeg, JPEG_QUALITY);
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

    use super::{clamp_max_width, encode_screenshot, scaled_size};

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
        let shot =
            encode_screenshot(&png_bytes(1000, 500), &screenshots, Some(400)).expect("screenshot");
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
        let error = encode_screenshot(b"not a png", dir.path(), None).expect_err("rejected");
        assert!(error.contains("PNG"));
    }
}
