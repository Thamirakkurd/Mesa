//! Pictures that the app paints itself: `Canvas(Bitmap.createBitmap(w, h, …))`.

use super::super::compose::ui::Kind;
use super::super::library::number::DENSITY;
use super::super::modifier::short;
use super::super::run::{set_part, Leave, Run};
use super::super::value::{Args, Val};
use super::number;

/// More marks than this make no small picture.
const MOST_BYTES: usize = 200_000;

/// `Bitmap.createBitmap(…)`, `BitmapFactory.decodeResource(…)`, `Canvas(bitmap)`
pub fn call(path: &str, name: &str, args: &Args) -> Option<Val> {
    let first = args.first();
    Some(match (path, name) {
        ("Bitmap", "createBitmap") | ("", "ImageBitmap") if first.int().is_some() => Val::thing(
            "Bitmap",
            vec![
                ("width", first),
                ("height", args.at(1)),
                ("lines", Val::text("")),
            ],
        ),
        ("Bitmap", "createBitmap" | "createScaledBitmap") => first,
        ("BitmapFactory", "decodeResource") => args.at(1),
        ("", "Canvas") if first.is_thing("Bitmap") => Val::thing(
            "Canvas",
            vec![
                ("width", first.part("width")?),
                ("height", first.part("height")?),
                ("open", Val::list(vec![Val::Int(0)])),
                ("into", first),
            ],
        ),
        _ => return None,
    })
}

pub fn method(on: &Val, name: &str) -> Option<Val> {
    Some(match name {
        "asImageBitmap" | "asAndroidBitmap" | "copy" | "toDrawable" => on.clone(),
        "recycle" | "prepareToDraw" => Val::Unit,
        _ => return None,
    })
}

fn lines_of(bitmap: &Val) -> String {
    bitmap
        .part("lines")
        .map(|lines| lines.shown())
        .unwrap_or_default()
}

/// Such a picture as part of a page.
pub fn drawn(bitmap: &Val, fit: &'static str, tint: Option<String>) -> Kind {
    let side = |name: &str| number(bitmap, name).unwrap_or(0.0).max(1.0) / DENSITY;
    let lines = format!(
        "<g transform=\"scale({})\">{}</g>",
        short(1.0 / DENSITY),
        lines_of(bitmap)
    );
    Kind::Lines(lines, (side("width"), side("height")), fit, tint)
}

/// `canvas.drawBitmap(bitmap, …)`
pub fn on_canvas(args: &Args) -> Option<String> {
    let bitmap = args.first();
    if !bitmap.is_thing("Bitmap") {
        return None;
    }
    let to = args.at(2);
    let how = match to.part("left") {
        Some(_) => {
            let n = |of: &Val, name: &str| number(of, name).unwrap_or(0.0);
            let wide = (n(&to, "right") - n(&to, "left")) / n(&bitmap, "width").max(1.0);
            let high = (n(&to, "bottom") - n(&to, "top")) / n(&bitmap, "height").max(1.0);
            let (x, y) = (short(n(&to, "left")), short(n(&to, "top")));
            format!("translate({x} {y}) scale({} {})", short(wide), short(high))
        }
        None => {
            let n = |at: usize| short(args.at(at).float().unwrap_or(0.0));
            format!("translate({} {})", n(1), n(2))
        }
    };
    Some(format!("<g transform=\"{how}\">{}</g>", lines_of(&bitmap)))
}

impl Run {
    /// Paint with a `Canvas`, into a view or into a picture.
    pub(super) fn canvas_method(
        &mut self,
        on: &Val,
        name: &str,
        args: &Args,
    ) -> Result<Option<Val>, Leave> {
        let from = self.ui.canvas.len();
        let done = self.paint_with(on, name, args);
        if let Some(Val::Thing(into)) = on.part("into") {
            let new = self.ui.canvas.split_off(from).concat();
            let before = lines_of(&Val::Thing(into.clone()));
            if !new.is_empty() && before.len() < MOST_BYTES {
                set_part(&into, "lines", Val::text(before + &new));
            }
        }
        done
    }
}
