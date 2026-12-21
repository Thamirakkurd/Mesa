//! Pure-Rust Set-of-Mark (SoM) JPEG annotator and high-res zoom cropper.
//!
//! Renders high-contrast numbered bounding boxes (`#1`, `#2`, ...) directly onto
//! the ~512px screenshot sent to vision models using a zero-dependency 5×7 pixel
//! bitmap font, and produces full-clarity zoom crops for `inspect X Y W H`.

use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{ImageFormat, Rgb, RgbImage};
use mesa_core::assistant::som::SomBox;

/// Default longest edge for Set-of-Mark overview frames (fast + low tokens).
pub const SOM_OVERVIEW_EDGE: u32 = 512;
/// Longest edge for high-res zoom crops (`inspect X Y W H`).
pub const ZOOM_CROP_EDGE: u32 = 768;
/// Default JPEG quality for annotated vision frames.
pub const SOM_JPEG_QUALITY: u8 = 74;

/// High-contrast border/badge palette cycling across numbered boxes.
const PALETTE: [[u8; 3]; 6] = [
    [255, 68, 68],   // red
    [0, 188, 212],   // cyan
    [255, 193, 7],   // amber
    [76, 175, 80],   // green
    [186, 104, 200], // purple
    [255, 112, 67],  // deep orange
];

/// 5×7 monochrome bitmap glyphs for digits `0`-`9` (5 bits wide, 7 rows).
const DIGITS_5X7: [[u8; 7]; 10] = [
    [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E], // 0
    [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E], // 1
    [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F], // 2
    [0x1E, 0x01, 0x01, 0x0E, 0x01, 0x01, 0x1E], // 3
    [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02], // 4
    [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E], // 5
    [0x0E, 0x10, 0x1E, 0x11, 0x11, 0x11, 0x0E], // 6
    [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08], // 7
    [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E], // 8
    [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C], // 9
];

fn set_px(img: &mut RgbImage, x: i32, y: i32, color: Rgb<u8>) {
    if x >= 0 && y >= 0 && (x as u32) < img.width() && (y as u32) < img.height() {
        img.put_pixel(x as u32, y as u32, color);
    }
}

fn fill_rect(img: &mut RgbImage, x0: i32, y0: i32, x1: i32, y1: i32, color: Rgb<u8>) {
    let min_x = x0.max(0);
    let min_y = y0.max(0);
    let max_x = x1.min(img.width() as i32);
    let max_y = y1.min(img.height() as i32);
    for y in min_y..max_y {
        for x in min_x..max_x {
            img.put_pixel(x as u32, y as u32, color);
        }
    }
}

fn draw_rect_outline(img: &mut RgbImage, x0: i32, y0: i32, x1: i32, y1: i32, color: Rgb<u8>) {
    for t in 0..2 {
        for x in x0..x1 {
            set_px(img, x, y0 + t, color);
            set_px(img, x, y1 - 1 - t, color);
        }
        for y in y0..y1 {
            set_px(img, x0 + t, y, color);
            set_px(img, x1 - 1 - t, y, color);
        }
    }
}

fn draw_number_badge(img: &mut RgbImage, x0: i32, y0: i32, index: u32, bg: Rgb<u8>) {
    let text = index.to_string();
    let digits: Vec<usize> = text
        .bytes()
        .filter_map(|b| (b'0'..=b'9').contains(&b).then_some((b - b'0') as usize))
        .collect();
    if digits.is_empty() {
        return;
    }
    let badge_w = (digits.len() as i32) * 6 + 3;
    let badge_h = 11;
    let bx = x0.clamp(0, (img.width() as i32 - badge_w).max(0));
    let by = y0.clamp(0, (img.height() as i32 - badge_h).max(0));
    fill_rect(img, bx, by, bx + badge_w, by + badge_h, bg);
    let fg = Rgb([255, 255, 255]);
    for (slot, digit) in digits.iter().enumerate() {
        let glyph = DIGITS_5X7[*digit];
        let gx = bx + 2 + (slot as i32) * 6;
        let gy = by + 2;
        for (row, bits) in glyph.iter().enumerate() {
            for col in 0..5 {
                if (bits & (1 << (4 - col))) != 0 {
                    set_px(img, gx + col, gy + row as i32, fg);
                }
            }
        }
    }
}

/// Downscale `jpeg` to `max_edge`, draw crisp numbered Set-of-Mark boxes
/// matching `boxes`, and re-encode to JPEG. Pure CPU work: call in `spawn_blocking`.
pub fn annotate_som_jpeg(
    jpeg: &[u8],
    boxes: &[SomBox],
    screen_w: i32,
    screen_h: i32,
    max_edge: u32,
    quality: u8,
) -> Option<(Vec<u8>, u32, u32)> {
    let decoded = image::load_from_memory_with_format(jpeg, ImageFormat::Jpeg).ok()?;
    let (src_w, src_h) = (decoded.width(), decoded.height());
    let longest = src_w.max(src_h);
    let scaled = if max_edge > 0 && longest > max_edge {
        let ratio = max_edge as f32 / longest as f32;
        let nw = ((src_w as f32 * ratio).round() as u32).max(1);
        let nh = ((src_h as f32 * ratio).round() as u32).max(1);
        decoded.resize_exact(nw, nh, FilterType::Triangle)
    } else {
        decoded
    };
    let mut rgb = scaled.to_rgb8();
    let (out_w, out_h) = (rgb.width(), rgb.height());
    if screen_w > 0 && screen_h > 0 {
        let sx = out_w as f32 / screen_w as f32;
        let sy = out_h as f32 / screen_h as f32;
        for (i, item) in boxes.iter().enumerate() {
            let color = Rgb(PALETTE[i % PALETTE.len()]);
            let x0 = (item.left as f32 * sx).round() as i32;
            let y0 = (item.top as f32 * sy).round() as i32;
            let x1 = ((item.right as f32 * sx).round() as i32).max(x0 + 4);
            let y1 = ((item.bottom as f32 * sy).round() as i32).max(y0 + 4);
            draw_rect_outline(&mut rgb, x0, y0, x1, y1, color);
            draw_number_badge(&mut rgb, x0, y0, item.index, color);
        }
    }
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, quality.clamp(40, 92))
        .encode_image(&rgb)
        .ok()?;
    Some((out, out_w, out_h))
}

/// Crop a device-pixel `(cx, cy, cw, ch)` region from `jpeg` and encode it at
/// high clarity (`max_edge`) for on-demand `inspect X Y W H`.
pub fn crop_zoom_jpeg(
    jpeg: &[u8],
    crop: (u32, u32, u32, u32),
    screen_w: i32,
    screen_h: i32,
    max_edge: u32,
    quality: u8,
) -> Option<(Vec<u8>, u32, u32)> {
    if screen_w <= 0 || screen_h <= 0 {
        return None;
    }
    let decoded = image::load_from_memory_with_format(jpeg, ImageFormat::Jpeg).ok()?;
    let (img_w, img_h) = (decoded.width(), decoded.height());
    let sx = img_w as f32 / screen_w as f32;
    let sy = img_h as f32 / screen_h as f32;
    let x = ((crop.0 as f32 * sx).floor() as u32).min(img_w.saturating_sub(1));
    let y = ((crop.1 as f32 * sy).floor() as u32).min(img_h.saturating_sub(1));
    let w = ((crop.2 as f32 * sx).ceil() as u32)
        .max(1)
        .min(img_w.saturating_sub(x));
    let h = ((crop.3 as f32 * sy).ceil() as u32)
        .max(1)
        .min(img_h.saturating_sub(y));
    let cropped = decoded.crop_imm(x, y, w, h);
    let longest = cropped.width().max(cropped.height());
    let final_img = if max_edge > 0 && longest > max_edge {
        cropped.thumbnail(max_edge, max_edge)
    } else {
        cropped
    };
    let (out_w, out_h) = (final_img.width(), final_img.height());
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, quality.clamp(50, 95))
        .encode_image(&final_img.to_rgb8())
        .ok()?;
    Some((out, out_w, out_h))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blank_jpeg(w: u32, h: u32) -> Vec<u8> {
        let img = RgbImage::from_pixel(w, h, Rgb([20, 20, 20]));
        let mut out = Vec::new();
        JpegEncoder::new_with_quality(&mut out, 90)
            .encode_image(&img)
            .expect("jpeg");
        out
    }

    #[test]
    fn annotate_som_jpeg_scales_to_512_and_paints_numbered_badges() {
        let raw = blank_jpeg(540, 1200);
        let boxes = vec![SomBox {
            index: 7,
            left: 100,
            top: 200,
            right: 400,
            bottom: 360,
            cx: 250,
            cy: 280,
            label: "Send".to_owned(),
        }];
        let (annotated, w, h) = annotate_som_jpeg(
            &raw,
            &boxes,
            1080,
            2400,
            SOM_OVERVIEW_EDGE,
            SOM_JPEG_QUALITY,
        )
        .expect("annotated");
        assert_eq!(w.max(h), SOM_OVERVIEW_EDGE);
        assert!(annotated.starts_with(&[0xFF, 0xD8]));
        let decoded = image::load_from_memory(&annotated)
            .expect("decode")
            .to_rgb8();
        let has_bright_badge = decoded.pixels().any(|p| p[0] > 180);
        assert!(has_bright_badge, "numbered badge must be visibly drawn");
    }

    #[test]
    fn crop_zoom_jpeg_extracts_target_region() {
        let raw = blank_jpeg(540, 1200);
        let (cropped, w, h) =
            crop_zoom_jpeg(&raw, (100, 200, 320, 320), 1080, 2400, ZOOM_CROP_EDGE, 85)
                .expect("cropped");
        assert!(cropped.starts_with(&[0xFF, 0xD8]));
        assert!(w > 0 && h > 0 && w <= 200 && h <= 200);
    }
}
