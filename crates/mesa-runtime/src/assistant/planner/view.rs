//! What a game looks like: the picture for the model, and whether it is still the same one.
//!
//! Most games paint their own picture, and Android reports no change in them. So the only way
//! to see what a move did is to compare the pictures before and after it.

use image::codecs::jpeg::JpegEncoder;
use image::{ImageFormat, Rgb, RgbImage};

use crate::assistant::frame_ring::ScreenFrame;

/// The longer side of the picture. The small print of a quiz can still be read.
const PICTURE_EDGE: u32 = 1280;
const QUALITY: u8 = 80;
/// So many points of the picture become one of the print that is compared.
const CELL: u32 = 8;
/// A cell this much lighter or darker has changed, and so many of them are no noise.
const SHADE: u8 = 14;
const FEW: usize = 5;
/// One in so many cells is much of the picture.
const MUCH: usize = 50;
/// What lies under Mesa's button is painted over with this, and a little around it.
const COVER: Rgb<u8> = Rgb([90, 90, 90]);
const AROUND: i32 = 8;

/// A place on the screen: left, top, right, bottom.
pub type Place = [i32; 4];

/// A small grey copy. `None` stands for what Mesa's own button covered.
#[derive(Debug, PartialEq, Eq)]
pub struct Print {
    width: u32,
    cells: Vec<Option<u8>>,
}

impl Print {
    fn of(picture: &RgbImage, covered: Option<[u32; 4]>) -> Self {
        let (width, height) = (picture.width() / CELL, picture.height() / CELL);
        let small = image::imageops::thumbnail(picture, width.max(1), height.max(1));
        let is_covered = |x: u32, y: u32| {
            covered.is_some_and(|[left, top, right, bottom]| {
                (left / CELL..=right / CELL).contains(&x)
                    && (top / CELL..=bottom / CELL).contains(&y)
            })
        };
        let shade = |pixel: &Rgb<u8>| {
            let [r, g, b] = pixel.0.map(u32::from);
            ((r * 3 + g * 6 + b) / 10) as u8
        };
        Self {
            width: small.width(),
            cells: small
                .enumerate_pixels()
                .map(|(x, y, pixel)| (!is_covered(x, y)).then(|| shade(pixel)))
                .collect(),
        }
    }

    pub fn differs(&self, other: &Self) -> bool {
        if self.width != other.width || self.cells.len() != other.cells.len() {
            // The phone was turned.
            return true;
        }
        self.changes(other) >= FEW
    }

    fn changes(&self, other: &Self) -> usize {
        let both = self.cells.iter().zip(&other.cells);
        both.filter(|cells| matches!(cells, (Some(a), Some(b)) if a.abs_diff(*b) > SHADE))
            .count()
    }

    /// Whether much of it is new: the next question, or another page. Less than that can be a
    /// clock, or a flag that turns by itself.
    pub fn is_another(&self, other: &Self) -> bool {
        let same_shape = self.width == other.width && self.cells.len() == other.cells.len();
        !same_shape || self.changes(other) * MUCH >= self.cells.len()
    }
}

/// Paint over Mesa's own button, and make the picture small enough to send. `screen` is the
/// size that `button` is told in.
pub async fn prepare(
    frame: ScreenFrame,
    button: Option<Place>,
    screen: (i32, i32),
) -> Option<(ScreenFrame, Print)> {
    tokio::task::spawn_blocking(move || prepare_now(frame, button, screen))
        .await
        .ok()?
}

/// Only what is compared.
pub async fn print(frame: ScreenFrame, button: Option<Place>, screen: (i32, i32)) -> Option<Print> {
    let print = move || read(&frame, button, screen).map(|(_, print)| print);
    tokio::task::spawn_blocking(print).await.ok()?
}

fn prepare_now(
    mut frame: ScreenFrame,
    button: Option<Place>,
    screen: (i32, i32),
) -> Option<(ScreenFrame, Print)> {
    let (picture, print) = read(&frame, button, screen)?;
    let mut jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg, QUALITY)
        .encode_image(&picture)
        .ok()?;
    (frame.width, frame.height) = picture.dimensions();
    frame.jpeg = jpeg;
    Some((frame, print))
}

fn read(
    frame: &ScreenFrame,
    button: Option<Place>,
    screen: (i32, i32),
) -> Option<(RgbImage, Print)> {
    let image = image::load_from_memory_with_format(&frame.jpeg, ImageFormat::Jpeg).ok()?;
    let mut picture = match image.width().max(image.height()) > PICTURE_EDGE {
        true => image.thumbnail(PICTURE_EDGE, PICTURE_EDGE).into_rgb8(),
        false => image.into_rgb8(),
    };
    let covered = button.and_then(|place| in_picture(place, screen, picture.dimensions()));
    if let Some([left, top, right, bottom]) = covered {
        for y in top..=bottom {
            for x in left..=right {
                picture.put_pixel(x, y, COVER);
            }
        }
    }
    let print = Print::of(&picture, covered);
    Some((picture, print))
}

/// The same place in a picture of another size. Its sides belong to it.
fn in_picture(place: Place, screen: (i32, i32), picture: (u32, u32)) -> Option<[u32; 4]> {
    if screen.0 <= 0 || screen.1 <= 0 {
        return None;
    }
    let scaled = |side: i32, whole: i32, points: u32| {
        let side = i64::from(side.clamp(0, whole)) * i64::from(points) / i64::from(whole);
        (side as u32).min(points - 1)
    };
    let [left, top, right, bottom] = place;
    let place = [
        scaled(left - AROUND, screen.0, picture.0),
        scaled(top - AROUND, screen.1, picture.1),
        scaled(right + AROUND, screen.0, picture.0),
        scaled(bottom + AROUND, screen.1, picture.1),
    ];
    (left < right && top < bottom).then_some(place)
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    const SCREEN: (i32, i32) = (1080, 2400);

    /// A screen with light squares on it, each `side` points wide.
    fn screen(squares: &[(u32, u32, u32)]) -> ScreenFrame {
        let mut picture = RgbImage::from_pixel(1080, 2400, Rgb([30, 60, 40]));
        for (left, top, side) in squares {
            for y in *top..top + side {
                for x in *left..left + side {
                    picture.put_pixel(x, y, Rgb([240, 230, 200]));
                }
            }
        }
        let mut jpeg = Vec::new();
        JpegEncoder::new_with_quality(&mut jpeg, 80)
            .encode_image(&picture)
            .unwrap();
        ScreenFrame {
            seq: 1,
            width: 1080,
            height: 2400,
            jpeg,
            captured_at: Instant::now(),
            changed: true,
            diff_score: 0.0,
            activity: String::new(),
            hold_generation: 0,
        }
    }

    fn print(squares: &[(u32, u32, u32)], button: Option<Place>) -> Print {
        read(&screen(squares), button, SCREEN).unwrap().1
    }

    #[test]
    fn a_move_is_seen_in_the_picture_alone() {
        let before = print(&[(200, 600, 60)], None);
        assert!(!before.differs(&print(&[(200, 600, 60)], None)));
        // A small piece went one field further, and a letter was written.
        assert!(before.differs(&print(&[(300, 600, 60)], None)));
        assert!(before.differs(&print(&[(200, 600, 60), (700, 1800, 50)], None)));
    }

    #[test]
    fn a_clock_is_not_another_page() {
        let before = print(&[(200, 600, 60)], None);
        let clock = print(&[(200, 600, 60), (900, 700, 90)], None);
        assert!(before.differs(&clock) && !before.is_another(&clock));
        assert!(before.is_another(&print(&[(100, 500, 500)], None)));
    }

    #[test]
    fn mesas_own_button_is_neither_shown_nor_compared() {
        let button = Some([700, 2000, 1060, 2160]);
        let before = print(&[(200, 600, 60)], button);
        let counted = print(&[(200, 600, 60), (760, 2040, 80)], button);
        assert!(!before.differs(&counted), "only its words changed");
        // It went to the other side. What it covered then or covers now says nothing.
        let moved = print(
            &[(200, 600, 60), (60, 2040, 80)],
            Some([40, 2000, 400, 2160]),
        );
        assert!(!before.differs(&moved));

        let (sent, _) = prepare_now(screen(&[(760, 2040, 80)]), button, SCREEN).unwrap();
        assert_eq!((sent.width, sent.height), (576, 1280));
        let seen = image::load_from_memory(&sent.jpeg).unwrap().into_rgb8();
        assert!(seen.get_pixel(426, 1109).0[0].abs_diff(COVER.0[0]) < 8);
    }

    #[test]
    fn a_button_beside_the_picture_does_no_harm() {
        assert_eq!(in_picture([0, 0, 0, 0], SCREEN, (576, 1280)), None);
        assert_eq!(in_picture([10, 10, 90, 90], (0, 0), (576, 1280)), None);
        let far = in_picture([1000, 2300, 5000, 5000], SCREEN, (576, 1280));
        assert_eq!(far.map(|side| (side[2], side[3])), Some((575, 1279)));
    }
}
