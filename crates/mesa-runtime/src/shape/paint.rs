//! Paints a shape with the pictures of it. Each face takes its colours from the picture that sees
//! it best. The front of the shape looks along +Z, and +Y is up.

use image::imageops::{self, FilterType};
use image::RgbImage;

use super::picture::Cut;
use super::surface::Mesh;

/// The side of the part of the painting that one picture has. There are two by two. A picture
/// with more details than the small one can hold gets the big one.
const TILES: [u32; 2] = [1024, 2048];
/// The edge of a picture, where the background still shines through, is this part of the height.
const EDGE: u32 = 150;
/// The line around a drawing reaches no further inside than this part of it.
const LINE: u32 = 60;
/// The longest side of the model, in metres.
const SIZE: f32 = 1.0;
/// Between two pictures that see a face almost equally well, the front has more details.
const FRONT_FIRST: f32 = 0.2;
/// So often each point takes the direction of its neighbours. Then a nose or a fold is no reason
/// to change the picture, and a cheek is painted from one side only.
const CALM: usize = 60;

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
    let tile = TILES[usize::from(front.image.height() > TILES[0] * 5 / 4)];
    let mut painting = RgbImage::new(tile * 2, tile * 2);
    for (side, cut) in cuts.iter().enumerate() {
        let part = match (cut, cuts[side ^ 1]) {
            (Some(cut), _) => filled(cut, tile),
            // The left looks like the right in a mirror.
            (None, Some(other)) if side > 1 => imageops::flip_horizontal(&filled(other, tile)),
            // Nobody knows that side. It gets the colours of the front, without what is on them.
            _ => without_details(&filled(front, tile)),
        };
        let at = [side as u32 % 2, side as u32 / 2].map(|at| i64::from(at * tile));
        imageops::replace(&mut painting, &part, at[0], at[1]);
    }
    let has_side = cuts[2].is_some() || cuts[3].is_some();
    let has = [true, cuts[1].is_some(), has_side, has_side];
    let calm = calm(&mesh, &normals);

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
        let looks = face.map(|corner| calm[corner as usize]);
        let looks = [0, 1, 2].map(|axis| looks.iter().map(|look| look[axis]).sum::<f32>() / 3.0);
        let side = side_of(looks, &has);
        out.faces.push(face.map(|corner| {
            let old = corner as usize;
            if new[old][side] == u32::MAX {
                new[old][side] = out.points.len() as u32;
                let point = mesh.points[old];
                out.points
                    .push([0, 1, 2].map(|axis| (point[axis] - ground[axis]) * scale));
                out.normals.push(normals[old]);
                out.places.push(place(point, side, tile, low, high));
            }
            new[old][side]
        }));
    }
    out
}

/// Which way the shape looks at each point when its small parts do not count.
fn calm(mesh: &Mesh, normals: &[[f32; 3]]) -> Vec<[f32; 3]> {
    let mut now = normals.to_vec();
    for _ in 0..CALM {
        let mut next = now.clone();
        for face in &mesh.faces {
            let sum =
                [0, 1, 2].map(|axis| face.map(|at| now[at as usize][axis]).iter().sum::<f32>());
            for corner in face {
                for (to, part) in next[*corner as usize].iter_mut().zip(sum) {
                    *to += part;
                }
            }
        }
        for look in &mut next {
            let length = look.iter().map(|part| part * part).sum::<f32>().sqrt();
            *look = look.map(|part| part / length.max(f32::EPSILON));
        }
        now = next;
    }
    now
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
fn place(point: [f32; 3], side: usize, tile: u32, low: [f32; 3], high: [f32; 3]) -> [f32; 2] {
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
    let inside = |along: f32| (0.5 + along * (tile - 1) as f32) / (tile * 2) as f32;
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

/// The picture without a background: each empty point takes the nearest colour of the thing, in
/// any direction. The shape never fits the picture exactly, and what sticks out goes on in the
/// colour that is there.
fn filled(cut: &Cut, tile: u32) -> RgbImage {
    let (width, height) = cut.image.dimensions();
    let (wide, high) = (width as usize, height as usize);
    let away = from_edge(cut, wide, high);
    let edge = edge_of(high);
    let inner = without_line(cut, &away, wide, high);
    // Something thin may be nothing but line.
    let good = match inner.contains(&true) {
        true => &inner,
        false => &cut.mask,
    };
    let nearest = spread(good, wide, high);
    let out = RgbImage::from_fn(width, height, |x, y| {
        let at = y as usize * wide + x as usize;
        // Inside, everything stays as it was drawn, also the line.
        let from = match away[at] > edge {
            true => at as u32,
            false => nearest[at].1,
        };
        *cut.image.get_pixel(from % width, from / width)
    });
    imageops::resize(&out, tile, tile, FilterType::Triangle)
}

fn edge_of(high: usize) -> u32 {
    (high as u32 / EDGE).max(3)
}

/// How far each point of the picture is inside the thing.
fn from_edge(cut: &Cut, wide: usize, high: usize) -> Vec<u32> {
    let empty: Vec<bool> = cut.mask.iter().map(|is_thing| !is_thing).collect();
    let away = spread(&empty, wide, high).into_iter().enumerate();
    let away = away.map(|(at, (steps, _))| {
        let (x, y) = (at % wide, at / wide);
        let end = (x + 1).min(wide - x).min(y + 1).min(high - y);
        steps.min(end as u32)
    });
    away.collect()
}

/// The points whose colours may go on beyond the thing: not its edge, and not the dark line that
/// is drawn around it.
fn without_line(cut: &Cut, away: &[u32], wide: usize, high: usize) -> Vec<bool> {
    let bright = |at: usize| {
        let pixel = cut.image.get_pixel((at % wide) as u32, (at / wide) as u32);
        pixel.0.iter().map(|part| u32::from(*part)).sum::<u32>()
    };
    let edge = edge_of(high);
    let line = high as u32 / LINE;
    // The colour further inside tells whether something at the edge is dark or a line.
    let deep: Vec<bool> = away.iter().map(|away| *away > line).collect();
    let deep = deep.contains(&true).then(|| spread(&deep, wide, high));
    let is_dark = |at: usize| {
        let inside = deep.as_ref().map_or(0, |deep| bright(deep[at].1 as usize));
        away[at] > edge && away[at] <= line && bright(at) * 9 / 5 < inside
    };
    // It begins right at the edge. Dark points elsewhere belong to the drawing.
    let mut bad: Vec<bool> = away.iter().map(|away| *away <= edge).collect();
    let mut next: Vec<usize> = (0..away.len()).filter(|&at| away[at] == edge + 1).collect();
    while let Some(at) = next.pop() {
        if bad[at] || !is_dark(at) {
            continue;
        }
        bad[at] = true;
        next.extend(around(at, wide, high));
    }
    // Where the line ends, its colour mixes with that of the thing.
    let from_line = spread(&bad, wide, high);
    from_line.iter().map(|one| one.0 > edge / 2).collect()
}

fn around(at: usize, wide: usize, high: usize) -> impl Iterator<Item = usize> {
    let (x, y) = (at % wide, at / wide);
    let rows = y.saturating_sub(1)..(y + 2).min(high);
    rows.flat_map(move |y| (x.saturating_sub(1)..(x + 2).min(wide)).map(move |x| y * wide + x))
}

/// How far each point is from the nearest start, and which one that is.
fn spread(starts: &[bool], width: usize, height: usize) -> Vec<(u32, u32)> {
    let mut found = vec![(u32::MAX, 0); starts.len()];
    let mut line: Vec<usize> = (0..starts.len()).filter(|&at| starts[at]).collect();
    for &at in &line {
        found[at] = (0, at as u32);
    }
    let mut done = 0;
    while let Some(&at) = line.get(done) {
        done += 1;
        let (steps, from) = found[at];
        for near in around(at, width, height) {
            if found[near].0 == u32::MAX {
                found[near] = (steps + 1, from);
                line.push(near);
            }
        }
    }
    found
}

fn without_details(tile: &RgbImage) -> RgbImage {
    let small = imageops::resize(tile, 6, 24, FilterType::Triangle);
    imageops::resize(&small, tile.width(), tile.height(), FilterType::Triangle)
}
