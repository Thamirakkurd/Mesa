//! Screenshot capture, Rust-side downscaling and JPEG/base64 staging.
//!
//! The Shizuku driver sends JPEGs directly for ordinary shots and stability
//! checks. For precise grid overlays, high-resolution shots or no driver,
//! `screencap -p` runs through the serialized pilot service on the Android
//! host into a shell-owned tmp PNG, which is base64-framed back over the
//! persistent shell and always removed device-side; the daemon decodes the
//! PNG with the pure-Rust `image` crate, downscales proportionally and
//! stages a compact JPEG under `<data_dir>/pilot/screenshots/` so multimodal
//! models receive a small, directly readable image.

use std::path::{Path, PathBuf};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use image::{
    codecs::jpeg::JpegEncoder, imageops::FilterType, ExtendedColorType, ImageFormat, Rgb, RgbImage,
};
use mesa_core::now_ms;

use super::framing::{decode_b64_stdout, new_marker};
use super::hands::{Frame, HandsError};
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
    /// Full device screen size the image was downscaled from.
    pub screen_width: u32,
    pub screen_height: u32,
}

impl Screenshot {
    /// Image-to-screen mapping for this capture.
    pub fn geometry(&self) -> ScreenGeometry {
        ScreenGeometry {
            screen_width: self.screen_width,
            screen_height: self.screen_height,
            image_width: self.width,
            image_height: self.height,
        }
    }

    /// One-line summary: image size, screen size, tap scale and file.
    pub fn describe(&self) -> String {
        format!(
            "{}x{} JPEG of the {}x{} screen ({}) staged at {}",
            self.width,
            self.height,
            self.screen_width,
            self.screen_height,
            self.geometry().scale_hint(),
            self.staged_path.display()
        )
    }
}

/// How screenshot pixels map onto real (tap/swipe) screen pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenGeometry {
    pub screen_width: u32,
    pub screen_height: u32,
    pub image_width: u32,
    pub image_height: u32,
}

impl ScreenGeometry {
    /// Map a point read off the screenshot to device pixels (rounded).
    pub fn map_point(&self, x: i32, y: i32) -> (i32, i32) {
        (
            scale_axis(x, self.screen_width, self.image_width),
            scale_axis(y, self.screen_height, self.image_height),
        )
    }

    /// Agent-facing hint on how to tap a point seen in the image.
    pub fn scale_hint(&self) -> String {
        if self.screen_width == self.image_width && self.screen_height == self.image_height {
            return "image pixels = tap pixels".to_owned();
        }
        let factor = f64::from(self.screen_width) / f64::from(self.image_width.max(1));
        format!(
            "tap pixels = image pixels x {factor:.3}, or pass from_screenshot=true \
             to tap/swipe/long_press with image pixels"
        )
    }
}

/// Scale one coordinate from `image` to `screen` units, rounding to nearest.
fn scale_axis(value: i32, screen: u32, image: u32) -> i32 {
    if image == 0 || screen == image {
        return value;
    }
    let scaled = (f64::from(value) * f64::from(screen) / f64::from(image)).round();
    scaled.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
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
/// Both paths acquire the same host command slot before capturing.
pub async fn capture_screenshot(
    service: &PilotService,
    call: &PilotCall,
    display_id: Option<u32>,
    max_width: Option<u32>,
    quality: Option<u8>,
) -> Result<Screenshot, String> {
    capture_screenshot_opts(service, call, display_id, max_width, quality, false).await
}

/// [`capture_screenshot`] with an optional device-pixel coordinate grid
/// drawn over the image (see [`draw_grid`]).
pub async fn capture_screenshot_opts(
    service: &PilotService,
    call: &PilotCall,
    display_id: Option<u32>,
    max_width: Option<u32>,
    quality: Option<u8>,
    grid: bool,
) -> Result<Screenshot, String> {
    let limit = screenshot_width(max_width, false);
    if !grid && limit < HIGH_RES_MAX_WIDTH {
        let quality = clamp_quality(quality.unwrap_or(JPEG_QUALITY));
        // FRAME reports its *scaled* size only. Zero requests the native pixels,
        // even after a rotation. Never infer tap coordinates from an older frame.
        if let Some(frame) = driver_frame(service, call, display_id, 0, quality).await? {
            return stage_frame(frame, &service.screenshot_dir(), limit, quality);
        }
    }
    let png = capture_png(service, call, display_id).await?;
    encode_screenshot_opts(&png, &service.screenshot_dir(), max_width, quality, grid)
}

/// Capture without writing a PNG to the phone or sending it through the shell.
/// The driver's FRAME checks app locks at capture time, including on other displays.
async fn driver_frame(
    service: &PilotService,
    call: &PilotCall,
    display_id: Option<u32>,
    edge: u32,
    quality: u8,
) -> Result<Option<Frame>, String> {
    if !service.driver().is_connected() {
        return Ok(None);
    }
    call.ensure_live()?;
    service.refuse_locked(call, display_id).await?;
    let _guard = service.lock_shell(call).await?;
    let Some(hands) = service.hands_on(display_id).filter(|h| h.has_shizuku()) else {
        return Ok(None);
    };
    let frame = tokio::select! {
        biased;
        () = call.token.cancelled() => return Err(super::rish::CANCELLED.to_owned()),
        frame = tokio::time::timeout(CAPTURE_TIMEOUT, hands.frame(edge, quality, display_id)) =>
            frame.map_err(|_| "timed out waiting for a screenshot".to_owned())?,
    };
    call.ensure_live()?;
    service.ensure_foreground_current(call)?;
    match frame {
        Ok(frame) => Ok(Some(frame)),
        Err(HandsError::NotSent(_)) => Ok(None),
        Err(HandsError::Refused(reason)) if reason == "screenshot unavailable" => Ok(None),
        // In particular, never try the shell to get around a lock.
        Err(err) => Err(err.to_string()),
    }
}

fn stage_frame(frame: Frame, dir: &Path, limit: u32, quality: u8) -> Result<Screenshot, String> {
    let reader =
        image::ImageReader::with_format(std::io::Cursor::new(&frame.jpeg), ImageFormat::Jpeg);
    if frame.width <= limit {
        // No resize. Keep the JPEG byte-for-byte, checking just its header.
        let (w, h) = reader
            .into_dimensions()
            .map_err(|err| format!("invalid driver JPEG: {err}"))?;
        if (w, h) != (frame.width, frame.height) {
            return Err("driver JPEG size does not match the screen".to_owned());
        }
        return stage_jpeg(dir, &frame.jpeg, w, h, w, h);
    }
    let image = reader
        .decode()
        .map_err(|err| format!("cannot decode driver JPEG: {err}"))?;
    if (image.width(), image.height()) != (frame.width, frame.height) {
        return Err("driver JPEG size does not match the screen".to_owned());
    }
    encode_image(image, dir, limit, quality, false)
}

/// Raw PNG bytes of one `screencap`, framed back as base64.
pub(crate) async fn capture_png(
    service: &PilotService,
    call: &PilotCall,
    display_id: Option<u32>,
) -> Result<Vec<u8>, String> {
    service.refuse_locked(call, display_id).await?;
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
    Ok(png)
}

/// 32x32 grayscale thumbnail of the current screen for `wait_for_stable`
/// (nothing is staged on disk).
pub async fn capture_thumbnail(
    service: &PilotService,
    call: &PilotCall,
    display_id: Option<u32>,
) -> Result<Vec<u8>, String> {
    // Only a 32x32 comparison survives. Have the phone shrink the source before
    // transmission, with some extra detail for the final grayscale downsample.
    let (bytes, format) = match driver_frame(service, call, display_id, 240, JPEG_QUALITY).await? {
        Some(frame) => (frame.jpeg, ImageFormat::Jpeg),
        None => (
            capture_png(service, call, display_id).await?,
            ImageFormat::Png,
        ),
    };
    let image = image::load_from_memory_with_format(&bytes, format)
        .map_err(|err| format!("cannot decode screenshot: {err}"))?;
    Ok(super::burst::thumbnail(&image))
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
    encode_screenshot_opts(png, screenshots_dir, max_width, quality, false)
}

/// [`encode_screenshot`] with an optional coordinate grid.
pub fn encode_screenshot_opts(
    png: &[u8],
    screenshots_dir: &Path,
    max_width: Option<u32>,
    quality: Option<u8>,
    grid: bool,
) -> Result<Screenshot, String> {
    let image = image::load_from_memory_with_format(png, ImageFormat::Png)
        .map_err(|err| format!("cannot decode screenshot PNG: {err}"))?;
    let limit = screenshot_width(max_width, false);
    let quality = clamp_quality(quality.unwrap_or(JPEG_QUALITY));
    encode_image(image, screenshots_dir, limit, quality, grid)
}

fn encode_image(
    image: image::DynamicImage,
    screenshots_dir: &Path,
    limit: u32,
    quality: u8,
    grid: bool,
) -> Result<Screenshot, String> {
    let (width, height) = (image.width(), image.height());
    let (target_width, target_height) = scaled_size(width, height, limit);
    let scaled = if (target_width, target_height) == (width, height) {
        image
    } else {
        image.resize_exact(target_width, target_height, FilterType::Triangle)
    };
    let mut rgb = scaled.to_rgb8();
    if grid {
        draw_grid(&mut rgb, width, height);
    }
    let mut jpeg: Vec<u8> = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut jpeg, quality);
    encoder
        .encode(
            rgb.as_raw(),
            target_width,
            target_height,
            ExtendedColorType::Rgb8,
        )
        .map_err(|err| format!("cannot encode screenshot JPEG: {err}"))?;
    stage_jpeg(
        screenshots_dir,
        &jpeg,
        target_width,
        target_height,
        width,
        height,
    )
}

fn stage_jpeg(
    screenshots_dir: &Path,
    jpeg: &[u8],
    target_width: u32,
    target_height: u32,
    width: u32,
    height: u32,
) -> Result<Screenshot, String> {
    std::fs::create_dir_all(screenshots_dir)
        .map_err(|err| format!("cannot create {}: {err}", screenshots_dir.display()))?;
    let staged_path = screenshots_dir.join(format!("cap-{}.jpg", now_ms()));
    std::fs::write(&staged_path, jpeg)
        .map_err(|err| format!("cannot write {}: {err}", staged_path.display()))?;
    Ok(Screenshot {
        mime_type: "image/jpeg".to_owned(),
        base64: STANDARD.encode(jpeg),
        staged_path,
        width: target_width,
        height: target_height,
        screen_width: width,
        screen_height: height,
    })
}

/// 3x5 bitmap digits for grid labels (bit 2 = leftmost column).
const DIGITS: [[u8; 5]; 10] = [
    [0b111, 0b101, 0b101, 0b101, 0b111],
    [0b010, 0b110, 0b010, 0b010, 0b111],
    [0b111, 0b001, 0b111, 0b100, 0b111],
    [0b111, 0b001, 0b111, 0b001, 0b111],
    [0b101, 0b101, 0b111, 0b001, 0b001],
    [0b111, 0b100, 0b111, 0b001, 0b111],
    [0b111, 0b100, 0b111, 0b101, 0b111],
    [0b111, 0b001, 0b001, 0b001, 0b001],
    [0b111, 0b101, 0b111, 0b101, 0b111],
    [0b111, 0b101, 0b111, 0b001, 0b111],
];
/// Grid line colour, blended 50% over the screenshot.
const GRID_COLOR: [u8; 3] = [255, 0, 200];
/// Pixel size of one bitmap-font dot.
const LABEL_SCALE: u32 = 2;

/// Device-pixel spacing of grid lines for a screen this wide.
pub fn grid_step(screen_width: u32) -> u32 {
    if screen_width > 1600 {
        200
    } else {
        100
    }
}

/// Blend one pixel 50% towards `color`; out-of-range points are ignored.
fn blend(image: &mut RgbImage, x: u32, y: u32, color: [u8; 3]) {
    if x >= image.width() || y >= image.height() {
        return;
    }
    let pixel = image.get_pixel_mut(x, y);
    for (channel, target) in pixel.0.iter_mut().zip(color) {
        *channel = ((u16::from(*channel) + u16::from(target)) / 2) as u8;
    }
}

/// Fill a clipped rectangle with a solid colour.
fn fill(image: &mut RgbImage, x: u32, y: u32, width: u32, height: u32, color: [u8; 3]) {
    let right = x.saturating_add(width).min(image.width());
    let bottom = y.saturating_add(height).min(image.height());
    for row in y..bottom {
        for col in x..right {
            image.put_pixel(col, row, Rgb(color));
        }
    }
}

/// Draw `value` as white digits on a black plate with its top-left at `x,y`.
fn draw_number(image: &mut RgbImage, x: u32, y: u32, value: u32) {
    let text = value.to_string();
    let advance = 4 * LABEL_SCALE;
    let plate_width = text.len() as u32 * advance + LABEL_SCALE;
    fill(image, x, y, plate_width, 7 * LABEL_SCALE, [0, 0, 0]);
    for (index, byte) in text.bytes().enumerate() {
        let glyph = DIGITS[usize::from(byte - b'0')];
        let left = x + LABEL_SCALE + index as u32 * advance;
        for (row, bits) in glyph.iter().enumerate() {
            for col in 0..3u32 {
                if bits & (0b100 >> col) != 0 {
                    let top = y + LABEL_SCALE + row as u32 * LABEL_SCALE;
                    let dot_left = left + col * LABEL_SCALE;
                    fill(
                        image,
                        dot_left,
                        top,
                        LABEL_SCALE,
                        LABEL_SCALE,
                        [255, 255, 255],
                    );
                }
            }
        }
    }
}

/// Overlay a coordinate grid on a (possibly downscaled) screenshot: one
/// line every [`grid_step`] *device* pixels, each labelled with its device
/// coordinate along the top and left edges, so a point read off the grid
/// can be tapped directly without `from_screenshot`. Returns the step.
pub fn draw_grid(image: &mut RgbImage, screen_width: u32, screen_height: u32) -> u32 {
    let step = grid_step(screen_width);
    let (width, height) = image.dimensions();
    let scale = |device: u32, screen: u32, image_len: u32| {
        (u64::from(device) * u64::from(image_len) / u64::from(screen.max(1))) as u32
    };
    let columns: Vec<u32> = (1..)
        .map(|n| n * step)
        .take_while(|v| *v < screen_width)
        .collect();
    let rows: Vec<u32> = (1..)
        .map(|n| n * step)
        .take_while(|v| *v < screen_height)
        .collect();
    for device in &columns {
        let x = scale(*device, screen_width, width);
        for y in 0..height {
            blend(image, x, y, GRID_COLOR);
        }
    }
    for device in &rows {
        let y = scale(*device, screen_height, height);
        for x in 0..width {
            blend(image, x, y, GRID_COLOR);
        }
    }
    for device in columns {
        draw_number(image, scale(device, screen_width, width) + 2, 2, device);
    }
    for device in rows {
        draw_number(image, 2, scale(device, screen_height, height) + 2, device);
    }
    step
}

#[cfg(test)]
mod tests {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use image::{codecs::png::PngEncoder, ExtendedColorType, ImageEncoder, Rgb, RgbImage};
    use tempfile::tempdir;

    use super::{
        clamp_max_width, clamp_quality, draw_grid, encode_screenshot, grid_step, scaled_size,
        screencap_command, screenshot_width, ScreenGeometry, HIGH_RES_MAX_WIDTH, JPEG_QUALITY,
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
        assert_eq!((shot.screen_width, shot.screen_height), (1000, 500));
        assert_eq!(shot.geometry().map_point(200, 100), (500, 250));
        let described = shot.describe();
        assert!(described.contains("of the 1000x500 screen"), "{described}");
        assert!(described.contains("x 2.500"), "{described}");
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

    fn native_frame() -> super::Frame {
        let (width, height) = (320, 700);
        let rgb = RgbImage::from_pixel(width, height, Rgb([30, 22, 100]));
        let mut jpeg = Vec::new();
        super::JpegEncoder::new_with_quality(&mut jpeg, 81)
            .encode_image(&rgb)
            .expect("encode native frame");
        super::Frame {
            width,
            height,
            jpeg,
        }
    }

    #[test]
    fn direct_shot_keeps_native_jpeg_when_it_fits() {
        let dir = tempdir().unwrap();
        let frame = native_frame();
        let shot = super::stage_frame(frame.clone(), dir.path(), 720, 81).unwrap();
        assert_eq!(std::fs::read(&shot.staged_path).unwrap(), frame.jpeg);
        assert_eq!(STANDARD.decode(&shot.base64).unwrap(), frame.jpeg);
        assert_eq!(shot.geometry().map_point(150, 450), (150, 450));
    }

    #[test]
    fn direct_shot_maps_resized_portrait_taps_to_the_original_screen() {
        let dir = tempdir().unwrap();
        let shot = super::stage_frame(native_frame(), dir.path(), 240, 81).unwrap();
        assert_eq!((shot.width, shot.height), (240, 525));
        assert_eq!(shot.geometry().map_point(120, 450), (160, 600));
        assert_eq!(
            image::image_dimensions(shot.staged_path).unwrap(),
            (240, 525)
        );
    }

    #[test]
    fn driver_size_mismatch_never_yields_wrong_tap_coordinates() {
        let dir = tempdir().unwrap();
        let mut frame = native_frame();
        frame.height = 701;
        for limit in [240, 720] {
            assert!(super::stage_frame(frame.clone(), dir.path(), limit, 81).is_err());
        }
        assert_eq!(dir.path().read_dir().unwrap().count(), 0);
    }

    #[test]
    fn geometry_maps_screenshot_points_onto_the_device_screen() {
        let geometry = ScreenGeometry {
            screen_width: 1280,
            screen_height: 2800,
            image_width: 720,
            image_height: 1575,
        };
        assert_eq!(geometry.map_point(360, 1400), (640, 2489));
        assert_eq!(geometry.map_point(0, 0), (0, 0));
        let hint = geometry.scale_hint();
        assert!(hint.contains("x 1.778"), "{hint}");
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
        assert!(shot.describe().contains("image pixels = tap pixels"));
        assert!(shot.base64.len() > 16);
    }

    #[test]
    fn grid_lines_land_on_device_coordinates() {
        let mut image = RgbImage::from_pixel(640, 1400, Rgb([0, 0, 0]));
        assert_eq!(draw_grid(&mut image, 1280, 2800), 100);
        // 100 device px = 50 image px at this 2x downscale; a pixel on the
        // vertical line is blended halfway towards the grid colour.
        assert_eq!(image.get_pixel(50, 725).0, [127, 0, 100]);
        assert_eq!(image.get_pixel(75, 725).0, [0, 0, 0]);
        // The "100" label plate starts just right of the line at the top.
        assert_eq!(image.get_pixel(52, 2).0, [0, 0, 0]);
        assert_eq!(image.get_pixel(56, 4).0, [255, 255, 255]);
        assert_eq!(grid_step(1080), 100);
        assert_eq!(grid_step(2160), 200);
    }
}
