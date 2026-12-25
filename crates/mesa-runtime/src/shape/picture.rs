//! The picture: finds the thing in it, and prepares it for the networks.

use std::path::Path;

use image::imageops::{self, FilterType};
use image::{GenericImageView, Rgb, RgbImage, RgbaImage};

/// Larger pictures are made smaller first.
const LARGEST: u32 = 2000;
/// The side of the picture for the network that finds the thing.
pub const MASK_SIDE: u32 = 512;
/// The network that looks at the thing takes the middle of a slightly larger picture.
const SEEN: u32 = 224;
const AROUND_SEEN: u32 = 256;
/// So much of the thing's size stays free on each side.
const MARGIN: f32 = 0.1;
/// How far two colours may be apart to be the same background.
const ALIKE: i32 = 14;
/// Of 100 points at the edge, so many have to be background.
const PLAIN: usize = 92;
/// Smaller spots than this part of the biggest one do not belong to the thing.
const SPOT: usize = 50;

pub fn read(path: &Path) -> Result<RgbaImage, String> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let image = image::ImageReader::open(path)
        .and_then(image::ImageReader::with_guessed_format)
        .map_err(|err| format!("{name} cannot be read: {err}"))?;
    let image = image.decode();
    let image = image.map_err(|err| format!("{name} is no PNG or JPEG picture: {err}"))?;
    let (width, height) = image.dimensions();
    Ok(match width.max(height) > LARGEST {
        true => image.resize(LARGEST, LARGEST, FilterType::Triangle),
        false => image,
    }
    .into_rgba8())
}

pub fn on_white(image: &RgbaImage) -> RgbImage {
    let mut out = RgbImage::new(image.width(), image.height());
    for (to, from) in out.pixels_mut().zip(image.pixels()) {
        let alpha = u32::from(from[3]);
        let blend = |colour: u8| ((u32::from(colour) * alpha + 255 * (255 - alpha)) / 255) as u8;
        *to = Rgb([blend(from[0]), blend(from[1]), blend(from[2])]);
    }
    out
}

/// Where the thing is, when that is easy to see: the rest is transparent or of one colour.
pub fn plain_mask(image: &RgbaImage) -> Option<Vec<bool>> {
    let all = image.pixels().len();
    let solid: Vec<bool> = image.pixels().map(|pixel| pixel[3] > 127).collect();
    let clear = solid.iter().filter(|is_solid| !**is_solid).count();
    if clear * 100 >= all && clear < all {
        return Some(solid);
    }
    let (width, height) = (image.width() as usize, image.height() as usize);
    let colours: Vec<[u8; 3]> = image.pixels().map(|one| [one[0], one[1], one[2]]).collect();
    let top_and_bottom = (0..width).flat_map(|x| [x, (height - 1) * width + x]);
    let sides = (0..height).flat_map(|y| [y * width, y * width + width - 1]);
    let edge: Vec<usize> = top_and_bottom.chain(sides).collect();
    let middle = [0, 1, 2].map(|part| {
        let mut values: Vec<u8> = edge.iter().map(|&at| colours[at][part]).collect();
        values.sort_unstable();
        values[values.len() / 2]
    });
    let is_alike = |one: [u8; 3], two: [u8; 3]| {
        let apart = |(a, b): (u8, u8)| (i32::from(a) - i32::from(b)).abs() <= ALIKE;
        one.into_iter().zip(two).all(apart)
    };
    let plain = edge.iter().filter(|&&at| is_alike(colours[at], middle));
    if plain.count() * 100 < edge.len() * PLAIN {
        return None;
    }
    // From the edge inwards, as far as it is the same colour. White inside the thing stays.
    let mut mask = vec![true; all];
    let mut next = edge;
    while let Some(at) = next.pop() {
        if !mask[at] || !is_alike(colours[at], middle) {
            continue;
        }
        mask[at] = false;
        next.extend(beside(at, width, height));
    }
    Some(mask)
}

fn beside(at: usize, width: usize, height: usize) -> impl Iterator<Item = usize> {
    let (x, y) = (at % width, at / width);
    [
        (x > 0).then(|| at - 1),
        (x + 1 < width).then(|| at + 1),
        (y > 0).then(|| at - width),
        (y + 1 < height).then(|| at + width),
    ]
    .into_iter()
    .flatten()
}

/// The small answer of the network, for the whole picture.
pub fn grow_mask(found: &[f32], image: &RgbaImage) -> Vec<bool> {
    let side = MASK_SIDE as usize;
    let low = found.iter().copied().fold(f32::INFINITY, f32::min);
    let high = found.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let middle = (low + high) / 2.0;
    let (width, height) = image.dimensions();
    let place = |at: u32, of: u32| (at as usize * side / of as usize).min(side - 1);
    let points = (0..height).flat_map(|y| (0..width).map(move |x| (x, y)));
    let is_thing = points.map(|(x, y)| {
        let value = found.get(place(y, height) * side + place(x, width));
        value.is_some_and(|value| *value > middle)
    });
    is_thing.collect()
}

/// Three colours in the way that networks for pictures want them.
pub fn tensor(image: &RgbImage) -> Vec<f32> {
    const MEAN: [f32; 3] = [0.485, 0.456, 0.406];
    const SPREAD: [f32; 3] = [0.229, 0.224, 0.225];
    let one = |part: usize| {
        let values = image
            .pixels()
            .map(move |pixel| f32::from(pixel[part]) / 255.0);
        values.map(move |value| (value - MEAN[part]) / SPREAD[part])
    };
    (0..3).flat_map(one).collect()
}

/// The thing alone, cut close.
pub struct Cut {
    /// Around it is white.
    pub image: RgbImage,
    pub mask: Vec<bool>,
}

impl Cut {
    /// `None` when there is nothing.
    pub fn new(image: &RgbaImage, mut mask: Vec<bool>) -> Option<Self> {
        let (width, height) = (image.width() as usize, image.height() as usize);
        without_spots(&mut mask, width, height);
        let points = || mask.iter().enumerate().filter(|(_, is_thing)| **is_thing);
        let left = points().map(|(at, _)| at % width).min()?;
        let right = points().map(|(at, _)| at % width).max()?;
        let top = points().next()?.0 / width;
        let bottom = points().next_back()?.0 / width;
        let (wide, high) = (right - left + 1, bottom - top + 1);
        if wide < 16 || high < 16 {
            return None;
        }
        let plain = on_white(image);
        let mut cut = RgbImage::from_pixel(wide as u32, high as u32, Rgb([255; 3]));
        let mut cut_mask = vec![false; wide * high];
        for y in 0..high {
            for x in 0..wide {
                if mask[(top + y) * width + left + x] {
                    cut_mask[y * wide + x] = true;
                    let from = plain.get_pixel((left + x) as u32, (top + y) as u32);
                    cut.put_pixel(x as u32, y as u32, *from);
                }
            }
        }
        Some(Self {
            image: cut,
            mask: cut_mask,
        })
    }

    /// In the middle of a white square, as the network for shapes has learned it.
    pub fn for_the_shape(&self) -> Vec<f32> {
        let (width, height) = self.image.dimensions();
        let longer = width.max(height);
        let side = longer + 2 * (longer as f32 * MARGIN) as u32;
        let mut square = RgbImage::from_pixel(side, side, Rgb([255; 3]));
        let (x, y) = ((side - width) / 2, (side - height) / 2);
        imageops::replace(&mut square, &self.image, x.into(), y.into());
        let small = imageops::resize(&square, AROUND_SEEN, AROUND_SEEN, FilterType::CatmullRom);
        let edge = (AROUND_SEEN - SEEN) / 2;
        tensor(&imageops::crop_imm(&small, edge, edge, SEEN, SEEN).to_image())
    }
}

/// Take out what is far smaller than the thing itself.
fn without_spots(mask: &mut [bool], width: usize, height: usize) {
    let mut seen = vec![false; mask.len()];
    let mut spots: Vec<Vec<usize>> = Vec::new();
    for start in 0..mask.len() {
        if !mask[start] || seen[start] {
            continue;
        }
        seen[start] = true;
        let mut spot = vec![start];
        let mut done = 0;
        while let Some(&at) = spot.get(done) {
            done += 1;
            for next in beside(at, width, height) {
                if mask[next] && !seen[next] {
                    seen[next] = true;
                    spot.push(next);
                }
            }
        }
        spots.push(spot);
    }
    let biggest = spots.iter().map(Vec::len).max().unwrap_or(0);
    for spot in spots.iter().filter(|spot| spot.len() * SPOT < biggest) {
        for &at in spot {
            mask[at] = false;
        }
    }
}
