//! Paints a shape with the pictures of it. Each face takes its colours from the picture that sees
//! it best. The front of the shape looks along +Z, and +Y is up.

use image::imageops::{self, FilterType};
use image::{Rgb, RgbImage};

use super::picture::Cut;
use super::surface::Mesh;

/// The side of the part of the painting that one picture has. There are two by two.
const TILE: u32 = 1024;
/// The line around a drawing is no colour of the thing.
const LINE: usize = 3;
/// The longest side of the model, in metres.
const SIZE: f32 = 1.0;
/// Between two pictures that see a face almost equally well, the front has more details.
const FRONT_FIRST: f32 = 0.1;

/// The model, ready to be saved.
pub struct Painted {
    pub points: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    /// Where each point is in the painting.
    pub places: Vec<[f32; 2]>,
    pub faces: Vec<[u32; 3]>,
    pub painting: RgbImage,
}

/// From the front, from behind, from its right and from its left. The right of a thing that
/// looks at us is on our left.
const LOOKS: [[f32; 3]; 4] = [
    [0.0, 0.0, 1.0],
    [0.0, 0.0, -1.0],
    [-1.0, 0.0, 0.0],
    [1.0, 0.0, 0.0],
];

pub fn paint(mesh: Mesh, front: &Cut, others: &[Option<Cut>; 3]) -> Painted {
    let normals = mesh.normals();
    let cuts = [
        Some(front),
        others[0].as_ref(),
        others[1].as_ref(),
        others[2].as_ref(),
    ];
    let mut painting = RgbImage::new(TILE * 2, TILE * 2);
    for (side, cut) in cuts.iter().enumerate() {
        let tile = match cut {
            Some(cut) => filled(cut),
            // Nobody knows that side. It gets the colours of the front, without what is on them.
            None => without_details(&filled(front)),
        };
        let at = [side as u32 % 2, side as u32 / 2].map(|at| i64::from(at * TILE));
        imageops::replace(&mut painting, &tile, at[0], at[1]);
    }

    let (low, high) = ends(&mesh.points);
    let mut new: Vec<[u32; 4]> = vec![[u32::MAX; 4]; mesh.points.len()];
    let mut out = Painted {
        points: Vec::new(),
        normals: Vec::new(),
        places: Vec::new(),
        faces: Vec::with_capacity(mesh.faces.len()),
        painting,
    };
    let longest = (0..3)
        .map(|axis| high[axis] - low[axis])
        .fold(0.0, f32::max);
    let scale = SIZE / longest.max(f32::EPSILON);
    let ground = [(low[0] + high[0]) / 2.0, low[1], (low[2] + high[2]) / 2.0];
    for face in &mesh.faces {
        let looks = face.map(|corner| normals[corner as usize]);
        let looks = [0, 1, 2].map(|axis| looks.iter().map(|look| look[axis]).sum::<f32>() / 3.0);
        let side = side_of(looks, &cuts.map(|cut| cut.is_some()));
        out.faces.push(face.map(|corner| {
            let old = corner as usize;
            if new[old][side] == u32::MAX {
                new[old][side] = out.points.len() as u32;
                let point = mesh.points[old];
                out.points
                    .push([0, 1, 2].map(|axis| (point[axis] - ground[axis]) * scale));
                out.normals.push(normals[old]);
                out.places.push(place(point, side, low, high));
            }
            new[old][side]
        }));
    }
    out
}

/// The picture for a face that looks this way.
fn side_of(looks: [f32; 3], has: &[bool; 4]) -> usize {
    let sees = |side: usize| {
        let sees: f32 = LOOKS[side].iter().zip(looks).map(|(a, b)| a * b).sum();
        sees + if side == 0 { FRONT_FIRST } else { 0.0 }
    };
    let best = |sides: &mut dyn Iterator<Item = usize>| {
        sides.max_by(|one, two| sees(*one).total_cmp(&sees(*two)))
    };
    let known = best(&mut (0..4).filter(|side| has[*side])).unwrap_or(0);
    // A picture says little about what it sees from the edge, and nothing about what it does
    // not see.
    match sees(known) > -0.2 {
        true => known,
        false => best(&mut (0..4)).unwrap_or(0),
    }
}

/// Where a point of the shape is in the painting.
fn place(point: [f32; 3], side: usize, low: [f32; 3], high: [f32; 3]) -> [f32; 2] {
    let part = |axis: usize| {
        let whole = (high[axis] - low[axis]).max(f32::EPSILON);
        ((point[axis] - low[axis]) / whole).clamp(0.0, 1.0)
    };
    let across = match side {
        0 => part(0),
        1 => 1.0 - part(0),
        2 => part(2),
        _ => 1.0 - part(2),
    };
    let down = 1.0 - part(1);
    // Half a point inside, so that the neighbour never shines through.
    let inside = |along: f32| (0.5 + along * (TILE - 1) as f32) / (TILE * 2) as f32;
    [
        inside(across) + (side % 2) as f32 / 2.0,
        inside(down) + (side / 2) as f32 / 2.0,
    ]
}

fn ends(points: &[[f32; 3]]) -> ([f32; 3], [f32; 3]) {
    let along = |axis: usize| points.iter().map(move |point| point[axis]);
    (
        [0, 1, 2].map(|axis| along(axis).fold(f32::INFINITY, f32::min)),
        [0, 1, 2].map(|axis| along(axis).fold(f32::NEG_INFINITY, f32::max)),
    )
}

/// The picture without a background: each empty point takes the nearest colour of its line.
fn filled(cut: &Cut) -> RgbImage {
    let (width, height) = (cut.image.width() as usize, cut.image.height() as usize);
    let mut lines: Vec<Option<Vec<Rgb<u8>>>> = Vec::with_capacity(height);
    for y in 0..height {
        let row = &cut.mask[y * width..(y + 1) * width];
        // Without the line around the drawing, as long as something is left.
        let inner: Vec<usize> = (0..width)
            .filter(|&x| {
                let from = x.saturating_sub(LINE);
                row[from..(x + LINE + 1).min(width)].iter().all(|is| *is)
            })
            .collect();
        let good = match inner.is_empty() {
            true => (0..width).filter(|&x| row[x]).collect(),
            false => inner,
        };
        lines.push((!good.is_empty()).then(|| {
            let nearest = |x: usize| {
                let after = good.partition_point(|&one| one < x);
                let sides = [after.checked_sub(1), Some(after)];
                let sides = sides.into_iter().flatten().filter_map(|at| good.get(at));
                *sides.min_by_key(|&&one| one.abs_diff(x)).unwrap_or(&x)
            };
            (0..width)
                .map(|x| *cut.image.get_pixel(nearest(x) as u32, y as u32))
                .collect()
        }));
    }
    let mut out = RgbImage::new(width as u32, height as u32);
    let mut last = lines.iter().flatten().next().cloned().unwrap_or_default();
    for (y, line) in lines.into_iter().enumerate() {
        last = line.unwrap_or(last);
        for (x, colour) in last.iter().enumerate() {
            out.put_pixel(x as u32, y as u32, *colour);
        }
    }
    imageops::resize(&out, TILE, TILE, FilterType::Triangle)
}

fn without_details(tile: &RgbImage) -> RgbImage {
    let small = imageops::resize(tile, 6, 24, FilterType::Triangle);
    imageops::resize(&small, TILE, TILE, FilterType::Triangle)
}
