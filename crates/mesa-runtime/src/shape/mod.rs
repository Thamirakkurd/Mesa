//! The 3D maker: a 3D model from a picture, on the phone and without the internet.
//!
//! TripoSG (by VAST, MIT) finds the shape on the Snapdragon's NPU. It runs in a process of its
//! own, see [`worker`]. Mesa cuts the thing out of the picture, makes the surface, and paints it
//! with the picture itself. With more pictures of the same thing, such as `hero_back.png` beside
//! `hero_front.png`, each side gets its own.

mod glb;
mod pack;
mod paint;
mod picture;
mod surface;
mod worker;

use std::path::{Path, PathBuf};
use std::sync::Arc;

pub use pack::{install, is_there, remove, MEGABYTES};

use crate::transport::Transport;
use picture::Cut;
use surface::Field;
use worker::Worker;

/// Its name among the programs, that of its "package", and its command.
pub const ID: &str = "shape";
pub const COMMAND: &str = "mesa-shape";
pub const VERSION: &str = "3";

/// More steps make the shape closer to the picture. Fifty is what its makers advise.
const STEPS: u32 = 50;
const GUIDANCE: f32 = 7.0;
const SEED: u32 = 42;
/// How many points are asked for at once.
const POINTS: usize = 1 << 16;

/// The NPU has room for one of them.
static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Pictures of one thing. Only the first one shapes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pictures {
    pub front: PathBuf,
    /// From behind, from its right side and from its left side.
    pub others: [Option<PathBuf>; 3],
}

impl Pictures {
    /// `hero_front.png` has others beside it: `hero_back.png`, `hero_right.png` or
    /// `hero_right_side.png`, and the same for the left.
    pub fn beside(front: &Path) -> Self {
        let name = front.file_name().unwrap_or_default().to_string_lossy();
        let other = |words: [&str; 2]| {
            let names = words.iter().map(|word| name.replacen("front", word, 1));
            let mut files = names.map(|name| front.with_file_name(name));
            files.find(|file| file.as_path() != front && file.is_file())
        };
        Self {
            front: front.to_owned(),
            others: [
                other(["back", "back_side"]),
                other(["right", "right_side"]),
                other(["left", "left_side"]),
            ],
        }
    }
}

/// Make the model and save it as `to`. `tell` hears what is done now, and how far it is of 100.
pub async fn make(
    data: &Path,
    transport: Arc<dyn Transport>,
    pictures: Pictures,
    to: &Path,
    tell: impl Fn(&str, u8) + Send + Sync,
) -> Result<(), String> {
    if !is_there(data) {
        return Err("The 3D maker is not installed. It is on the Programs page.".to_owned());
    }
    let _only = ONE.lock().await;
    tell("Looking at the picture", 1);
    let mut worker = Worker::start(data, transport).await?;
    let front = cut(&mut worker, &pictures.front).await?;
    let mut others = [None, None, None];
    for (other, path) in others.iter_mut().zip(&pictures.others) {
        if let Some(path) = path {
            *other = Some(cut(&mut worker, path).await?);
        }
    }

    let seen = front.for_the_shape();
    tell("Making the shape", 4);
    let step = |percent: u8| tell("Making the shape", percent);
    worker.draw(&seen, STEPS, GUIDANCE, SEED, step).await?;

    let mut field = Field::new();
    measure(&mut worker, &mut field, Field::everywhere, 89, &tell).await?;
    measure(&mut worker, &mut field, Field::near_the_surface, 93, &tell).await?;
    drop(worker);

    tell("Painting it", 97);
    let to = to.to_owned();
    let finish = move || {
        let mesh = field.surface()?;
        let painted = paint::paint(mesh, &front, &others);
        let part = to.with_extension("glb.part");
        std::fs::write(&part, glb::write(&painted)?)
            .and_then(|()| std::fs::rename(&part, &to))
            .map_err(|err| format!("The model could not be saved: {err}"))
    };
    let done = tokio::task::spawn_blocking(finish).await;
    done.unwrap_or_else(|err| Err(err.to_string()))
}

/// The thing in this picture. When the background is not plain, a network finds it.
async fn cut(worker: &mut Worker, path: &Path) -> Result<Cut, String> {
    let from = path.to_owned();
    let read = tokio::task::spawn_blocking(move || picture::read(&from)).await;
    let image = read.unwrap_or_else(|err| Err(err.to_string()))?;
    let mask = match picture::plain_mask(&image) {
        Some(mask) => mask,
        None => {
            let small = picture::tensor(&image::imageops::resize(
                &picture::on_white(&image),
                picture::MASK_SIDE,
                picture::MASK_SIDE,
                image::imageops::FilterType::Triangle,
            ));
            let found = worker.mask(&small).await?;
            picture::grow_mask(&found, &image)
        }
    };
    Cut::new(&image, mask).ok_or_else(|| format!("Nothing was found in {}", path.display()))
}

/// Ask for the points that the field wants to know now.
async fn measure(
    worker: &mut Worker,
    field: &mut Field,
    wanted: fn(&mut Field) -> Vec<u32>,
    from: u8,
    tell: &(impl Fn(&str, u8) + Sync),
) -> Result<(), String> {
    let points = wanted(field);
    let all = points.len().div_ceil(POINTS).max(1);
    for (at, some) in points.chunks(POINTS).enumerate() {
        tell("Making the surface", from + (4 * at / all) as u8);
        let values = worker.ask(&Field::places(some)).await?;
        field.set(some, &values);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
