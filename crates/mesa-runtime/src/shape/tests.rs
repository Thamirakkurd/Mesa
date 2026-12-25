use image::{Rgba, RgbaImage};

use super::picture::{plain_mask, Cut};
use super::surface::{Field, Mesh};
use super::{glb, paint, Pictures};

/// A long ball, with a crumb beside it that belongs to nothing.
fn field(x: f32, y: f32, z: f32) -> f32 {
    let ball = (x / 0.4).powi(2) + (y / 0.8).powi(2) + (z / 0.3).powi(2);
    let crumb = ((x - 0.8).powi(2) + (y - 0.8).powi(2) + z.powi(2)).sqrt() / 0.03;
    1.0 - ball.sqrt().min(crumb)
}

fn shape(sign: f32) -> Mesh {
    let mut all = Field::new();
    for wanted in [Field::everywhere, Field::near_the_surface] {
        let points = wanted(&mut all);
        let places = Field::places(&points);
        let values = places.chunks(3).map(|at| sign * field(at[0], at[1], at[2]));
        all.set(&points, &values.collect::<Vec<_>>());
    }
    all.surface().unwrap()
}

#[test]
fn a_field_becomes_a_closed_surface_that_looks_outside() {
    let mesh = shape(1.0);
    // Whether inside is above or below zero makes no difference.
    assert_eq!(mesh.faces.len(), shape(-1.0).faces.len());
    let end = |axis: usize| mesh.points.iter().map(|at| at[axis]).fold(0.0, f32::max);
    for (axis, size) in [0.4, 0.8, 0.3].into_iter().enumerate() {
        assert!((end(axis) - size).abs() < 0.02, "{axis}: {}", end(axis));
    }
    // Each edge belongs to two faces, once in each direction.
    let mut edges = std::collections::HashMap::new();
    for [a, b, c] in &mesh.faces {
        for (from, to) in [(a, b), (b, c), (c, a)] {
            *edges.entry((*from, *to)).or_insert(0) += 1;
        }
    }
    assert!(edges
        .iter()
        .all(|(&(from, to), count)| *count == 1 && edges.contains_key(&(to, from))));
    let normals = mesh.normals();
    let outside = mesh.points.iter().zip(&normals).filter(|(at, look)| {
        let along: f32 = at.iter().zip(*look).map(|(one, two)| one * two).sum();
        along > 0.0
    });
    assert_eq!(outside.count(), mesh.points.len());
}

/// A red thing with a blue foot on white.
fn picture() -> RgbaImage {
    RgbaImage::from_fn(300, 500, |x, y| match (x, y) {
        (100..200, 50..350) => Rgba([200, 30, 30, 255]),
        (100..200, 350..450) => Rgba([30, 30, 200, 255]),
        _ => Rgba([255, 255, 255, 255]),
    })
}

#[test]
fn a_thing_on_a_plain_background_is_found() {
    let image = picture();
    let cut = Cut::new(&image, plain_mask(&image).unwrap()).unwrap();
    assert_eq!(cut.image.dimensions(), (100, 400));
    assert_eq!(cut.for_the_shape().len(), 3 * 224 * 224);
    let busy = RgbaImage::from_fn(64, 64, |x, y| Rgba([(x * 4) as u8, (y * 4) as u8, 90, 255]));
    assert!(plain_mask(&busy).is_none());
    let empty = RgbaImage::from_pixel(64, 64, Rgba([255; 4]));
    assert!(Cut::new(&empty, plain_mask(&empty).unwrap()).is_none());
}

#[test]
fn the_shape_wears_the_picture() {
    let image = picture();
    let cut = Cut::new(&image, plain_mask(&image).unwrap()).unwrap();
    let painted = paint::paint(shape(1.0), &cut, &[None, None, None]);
    let colour = |at: [f32; 2]| {
        let side = painted.painting.width() as f32;
        let pixel = painted
            .painting
            .get_pixel((at[0] * side) as u32, (at[1] * side) as u32);
        pixel.0
    };
    // It stands on the ground, one metre high, and its foot is blue in front.
    for (point, place) in painted.points.iter().zip(&painted.places) {
        assert!((-0.001..=1.001).contains(&point[1]));
        let [red, _, blue] = colour(*place);
        if point[2] > 0.05 && point[1] < 0.2 {
            assert!(blue > red, "{point:?}");
        }
        if point[2] > 0.05 && point[1] > 0.4 {
            assert!(red > blue, "{point:?}");
        }
    }
    let file = glb::write(&painted).unwrap();
    assert_eq!(&file[..4], b"glTF");
    assert_eq!(
        u32::from_le_bytes(file[8..12].try_into().unwrap()) as usize,
        file.len()
    );
}

#[test]
fn the_left_side_is_the_right_one_in_a_mirror() {
    let front = picture();
    let cut = |image: &RgbaImage| Cut::new(image, plain_mask(image).unwrap()).unwrap();
    // Green towards the front, which is on the right in this picture.
    let right = RgbaImage::from_fn(200, 500, |x, y| match (x, y) {
        (50..100, 50..450) => Rgba([90, 90, 90, 255]),
        (100..150, 50..450) => Rgba([20, 160, 20, 255]),
        _ => Rgba([255, 255, 255, 255]),
    });
    let painted = paint::paint(shape(1.0), &cut(&front), &[None, Some(cut(&right)), None]);
    let side = painted.painting.width() as f32;
    let mut seen = [0, 0];
    for ((point, normal), place) in painted
        .points
        .iter()
        .zip(&painted.normals)
        .zip(&painted.places)
    {
        if normal[0].abs() < 0.95 || point[2].abs() < 0.03 {
            continue;
        }
        let at = place.map(|along| (along * side) as u32);
        let [red, green, _] = painted.painting.get_pixel(at[0], at[1]).0;
        assert_eq!(green > red + 40, point[2] > 0.0, "{point:?}");
        seen[usize::from(point[0] > 0.0)] += 1;
    }
    assert!(seen.iter().all(|count| *count > 20), "{seen:?}");
}

#[test]
fn other_sides_lie_beside_the_front() {
    let folder = tempfile::tempdir().unwrap();
    for name in ["kawa_front.png", "kawa_back.png", "kawa_right_side.png"] {
        std::fs::write(folder.path().join(name), "").unwrap();
    }
    let front = folder.path().join("kawa_front.png");
    let found = Pictures::beside(&front);
    assert_eq!(found.others[0], Some(folder.path().join("kawa_back.png")));
    assert_eq!(
        found.others[1],
        Some(folder.path().join("kawa_right_side.png"))
    );
    assert_eq!(found.others[2], None);
    let alone = Pictures::beside(&folder.path().join("kawa_back.png"));
    assert_eq!(alone.others, [None, None, None]);
}
