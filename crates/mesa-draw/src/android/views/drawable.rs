//! What stands behind a view: shapes, colors, and the drawings in the resource files.

use super::super::color::Color;
use super::super::library::number::DENSITY;
use super::super::modifier::{Corner, Mod, Paint, Shape, Stop, RECT};
use super::super::resources::size;
use super::super::run::{set_part, Run};
use super::super::value::{Args, Val};
use super::super::xml::Tag;
use super::{dp, number};

/// `GradientDrawable()` and its likes.
pub fn call(name: &str, args: &Args) -> Option<Val> {
    let first = args.first();
    let open = |parts: &[&'static str]| -> Vec<(&'static str, Val)> {
        parts.iter().map(|part| (*part, Val::Null)).collect()
    };
    Some(match name {
        "GradientDrawable" => {
            let mut parts = open(&[
                "color",
                "shape",
                "cornerRadius",
                "cornerRadii",
                "strokeWidth",
                "strokeColor",
                "colors",
                "orientation",
                "gradientType",
                "gradientRadius",
                "alpha",
            ]);
            if args.len() == 2 {
                parts[7].1 = first;
                parts[6].1 = args.at(1);
            }
            Val::thing("GradientDrawable", parts)
        }
        "PaintDrawable" | "ColorDrawable" => Val::thing(
            "GradientDrawable",
            vec![("color", first), ("alpha", Val::Null)],
        ),
        "ShapeDrawable" | "MaterialShapeDrawable" => {
            let parts = open(&[
                "fillColor",
                "strokeColor",
                "strokeWidth",
                "color",
                "cornerRadius",
                "alpha",
            ]);
            Val::thing("GradientDrawable", parts)
        }
        "RippleDrawable" => {
            let given = args.named("color content mask");
            let content = given.val("content");
            // Without a content it is only seen while it is touched.
            Val::thing("LayerDrawable", vec![("layers", Val::list(vec![content]))])
        }
        "LayerDrawable" => Val::thing(
            "LayerDrawable",
            vec![("layers", Val::list(first.items().unwrap_or_default()))],
        ),
        "InsetDrawable" => {
            let side = |at: usize| match args.at(at) {
                Val::Null => args.at(1),
                own => own,
            };
            let sides = vec![side(1), side(2), side(3), side(4)];
            Val::thing(
                "InsetDrawable",
                vec![("inner", first), ("sides", Val::list(sides))],
            )
        }
        "StateListDrawable" => {
            Val::thing("StateListDrawable", vec![("states", Val::list(Vec::new()))])
        }
        "BitmapDrawable" => args.last(),
        "ColorStateList" if args.len() == 2 => {
            let states = first.items().unwrap_or_default();
            let colors = args.at(1).items().unwrap_or_default();
            let all = states.into_iter().zip(colors);
            let all = all.map(|(state, color)| Val::pair(state, color)).collect();
            Val::thing("ColorStateList", vec![("states", Val::list(all))])
        }
        _ => return None,
    })
}

/// What can be done to such a drawing.
pub fn method(on: &Val, name: &str, args: &Args) -> Option<Val> {
    let Val::Thing(thing) = on else {
        return None;
    };
    if !matches!(
        &*thing.kind,
        "GradientDrawable" | "LayerDrawable" | "StateListDrawable" | "ColorStateList"
    ) {
        return None;
    }
    match name {
        "setStroke" => {
            set_part(thing, "strokeWidth", args.first());
            set_part(thing, "strokeColor", args.at(1));
            set_part(thing, "strokeDash", args.at(2));
        }
        "setSize" => {
            set_part(thing, "width", args.first());
            set_part(thing, "height", args.at(1));
        }
        "addState" => {
            if let Some(Val::List(all)) = on.part("states") {
                all.borrow_mut().push(Val::pair(args.first(), args.at(1)));
            }
        }
        "setTint" | "setTintList" | "setColorFilter" => set_part(thing, "tint", args.first()),
        "mutate" => return Some(on.clone()),
        "constantState" | "newDrawable" => return Some(on.clone()),
        "setBounds" | "setLayerInset" | "setHotspot" | "setCallback" | "invalidateSelf" => {}
        "getDrawable" => {
            let layers = on
                .part("layers")
                .and_then(|all| all.items())
                .unwrap_or_default();
            let at = usize::try_from(args.first().int().unwrap_or(0)).unwrap_or(0);
            return Some(layers.get(at).cloned().unwrap_or(Val::Null));
        }
        _ => {
            let rest = name.strip_prefix("set").filter(|_| args.len() > 0)?;
            let mut letters = rest.chars();
            let first = letters.next()?.to_lowercase().to_string();
            set_part(thing, &(first + letters.as_str()), args.first());
        }
    }
    Some(Val::Unit)
}

/// A color as one number, whatever it was before.
pub fn argb(value: &Val) -> Option<i64> {
    match value {
        Val::Int(n) => Some(*n & 0xffff_ffff),
        Val::Color(color) => Some(color.argb()),
        _ => None,
    }
}

/// `ColorUtils.setAlphaComponent(color, 40)` and its likes.
pub fn color_utils(name: &str, args: &Args) -> Option<Val> {
    let color = |at: usize| argb(&args.at(at)).map(Color::from_argb);
    Some(match name {
        "setAlphaComponent" => {
            let alpha = args.at(1).int()? & 0xff;
            Val::Int((alpha << 24) | (argb(&args.first())? & 0xff_ffff))
        }
        "blendARGB" => {
            let part = args.at(2).float().unwrap_or(0.5);
            Val::Int(color(0)?.mix(color(1)?, part).argb())
        }
        "compositeColors" => Val::Int(color(0)?.over(color(1)?).argb()),
        "calculateLuminance" => Val::Float(color(0)?.luminance()),
        _ => return None,
    })
}

/// Which states a view is in: `state_checked`, `state_selected`.
#[derive(Clone, Copy, Default)]
pub struct States {
    pub checked: bool,
    pub selected: bool,
    pub off: bool,
}

impl States {
    /// Whether something that holds for these states holds now.
    fn fit(self, wanted: &[(String, bool)]) -> bool {
        wanted.iter().all(|(name, yes)| {
            let is_so = match name.trim_start_matches("state_") {
                "checked" => self.checked,
                "selected" | "activated" => self.selected,
                "enabled" => !self.off,
                "window_focused" => true,
                _ => false,
            };
            is_so == *yes
        })
    }
}

/// `intArrayOf(android.R.attr.state_checked)`, with a minus for what must not be.
fn wanted(state: &Val) -> Vec<(String, bool)> {
    let one = |one: &Val| match one {
        Val::Lib(_) => Some((one.word().to_owned(), true)),
        Val::Thing(_) => Some((one.part("not")?.word().to_owned(), false)),
        _ => None,
    };
    state
        .items()
        .unwrap_or_default()
        .iter()
        .filter_map(one)
        .collect()
}

/// A color in any of the ways in which an app can say it.
pub fn color_in(run: &mut Run, value: &Val) -> Option<Color> {
    color_for(run, value, States::default())
}

pub fn color_for(run: &mut Run, value: &Val, states: States) -> Option<Color> {
    match value {
        Val::Int(0) => Some(Color::from_argb(0)),
        Val::Int(n) => Some(Color::from_argb(*n & 0xffff_ffff)),
        Val::Color(color) => Some(*color),
        Val::Text(text) => run.color_text(text, states),
        Val::Lib(path) => {
            let name = path.rsplit('.').next().unwrap_or("");
            if path.contains("attr.") {
                return run.color_text(&format!("?attr/{name}"), states);
            }
            run.color_text(&format!("@color/{name}"), states)
        }
        Val::Thing(thing) if &*thing.kind == "ColorStateList" => {
            let all = value.part("states")?.items()?;
            let fits = all.iter().find(|one| {
                one.part("first")
                    .is_some_and(|state| states.fit(&wanted(&state)))
            });
            let color = fits.or(all.last())?.part("second")?;
            color_for(run, &color, states)
        }
        _ => None,
    }
}

/// Everything that is painted behind a view, and its shape.
#[derive(Default)]
pub struct Look {
    pub mods: Vec<Mod>,
    pub shape: Option<Shape>,
    /// A drawing or a picture that fills it.
    pub picture: Option<Val>,
}

impl Run {
    /// `#112233`, `@color/name`, `?attr/colorPrimary`
    pub(super) fn color_text(&mut self, text: &str, states: States) -> Option<Color> {
        let resources = self.resources.clone();
        let mut text = text.trim().to_owned();
        for _ in 0..8 {
            if let Some(attr) = text.strip_prefix('?') {
                let name = attr.rsplit(['/', ':']).next().unwrap_or(attr).to_owned();
                if let Some(own) = self.views.theme.get(&name).cloned() {
                    if own != text {
                        text = own;
                        continue;
                    }
                }
                return self.theme_color(&name);
            }
            if let Some(color) = resources.color_of(&text, self.dark) {
                return Some(color);
            }
            let name = text.strip_prefix("@color/")?;
            // A file with one color for each state.
            let tag = resources.tag("color", name)?;
            let item = tag
                .children
                .iter()
                .find(|item| states.fit(&states_of(item)));
            let item = item.or(tag.children.last())?;
            let color = item.get("color")?.to_owned();
            let alpha = item.get("alpha").and_then(|n| n.parse::<f64>().ok());
            if let Some(alpha) = alpha {
                return self
                    .color_text(&color, states)
                    .map(|color| color.alpha(color.a * alpha));
            }
            text = color;
        }
        None
    }

    /// Something of the theme that the app does not say itself.
    fn theme_color(&mut self, name: &str) -> Option<Color> {
        Some(match name {
            "colorPrimary" | "colorAccent" | "colorControlActivated" => self.color("primary"),
            "colorOnPrimary" => self.color("onPrimary"),
            "colorPrimaryContainer" => self.color("primaryContainer"),
            "colorOnPrimaryContainer" => self.color("onPrimaryContainer"),
            "colorSecondary" => self.color("secondary"),
            "colorOnSecondary" => self.color("onSecondary"),
            "colorSecondaryContainer" => self.color("secondaryContainer"),
            "colorOnSecondaryContainer" => self.color("onSecondaryContainer"),
            "colorTertiary" => self.color("tertiary"),
            "colorTertiaryContainer" => self.color("tertiaryContainer"),
            "colorError" => self.color("error"),
            "colorOnError" => self.color("onError"),
            "colorErrorContainer" => self.color("errorContainer"),
            "colorOnErrorContainer" => self.color("onErrorContainer"),
            "colorSurface" => self.color("surface"),
            "colorSurfaceContainer" => self.color("surfaceContainer"),
            "colorSurfaceContainerLow" => self.color("surfaceContainerLow"),
            "colorSurfaceContainerHigh" => self.color("surfaceContainerHigh"),
            "colorSurfaceContainerHighest" => self.color("surfaceContainerHighest"),
            "colorSurfaceVariant" => self.color("surfaceVariant"),
            "colorOnSurface" | "textColorPrimary" | "colorOnBackground" | "textColor" => {
                self.color("onSurface")
            }
            "colorOnSurfaceVariant" | "textColorSecondary" | "colorControlNormal" => {
                self.color("onSurfaceVariant")
            }
            "textColorHint" | "textColorTertiary" | "colorOutline" => self.color("outline"),
            "colorOutlineVariant" | "dividerColor" => self.color("outlineVariant"),
            "colorBackground" | "windowBackground" => self.color("background"),
            "colorControlHighlight" => Color::from_argb(0),
            _ => return None,
        })
    }

    /// How something looks that stands behind a view or in it.
    pub(super) fn look_behind(&mut self, from: &Val, states: States, deep: usize) -> Look {
        let mut look = Look::default();
        if deep > 6 {
            return look;
        }
        match from {
            Val::Int(_) | Val::Color(_) => {
                if let Some(color) = color_for(self, from, states).filter(|color| color.a > 0.0) {
                    look.mods.push(Mod::Paint(Paint::Flat(color), RECT));
                }
            }
            Val::Lib(path) if path.contains("color.") => {
                if let Some(color) = color_for(self, from, states) {
                    look.mods.push(Mod::Paint(Paint::Flat(color), RECT));
                }
            }
            Val::Lib(path) if path.contains("drawable.") || path.contains("mipmap.") => {
                let name = path.rsplit('.').next().unwrap_or("").to_owned();
                let resources = self.resources.clone();
                match resources.tag("drawable", &name) {
                    Some(tag) if &*tag.name != "vector" => {
                        return self.look_of_tag(&tag, states, deep)
                    }
                    _ => look.picture = Some(from.clone()),
                }
            }
            Val::Text(text) => {
                let text = text.to_string();
                if let Some(name) = text
                    .strip_prefix("@drawable/")
                    .or(text.strip_prefix("@mipmap/"))
                {
                    let from = Val::Lib(format!("R.drawable.{name}").into());
                    return self.look_behind(&from, states, deep + 1);
                }
                if let Some(color) = self.color_text(&text, states).filter(|color| color.a > 0.0) {
                    look.mods.push(Mod::Paint(Paint::Flat(color), RECT));
                }
            }
            Val::Thing(thing) => match &*thing.kind {
                "GradientDrawable" => return self.look_of_shape(from, states),
                // What stands in front of it stands within these sides too.
                "InsetDrawable" => {
                    let sides = from
                        .part("sides")
                        .and_then(|all| all.items())
                        .unwrap_or_default();
                    let side = |at: usize| sides.get(at).and_then(Val::float).map_or(0.0, dp);
                    let inner = from.part("inner").unwrap_or(Val::Null);
                    look = self.look_behind(&inner, states, deep + 1);
                    let sides = Mod::Padding([side(0), side(1), side(2), side(3)]);
                    look.mods.insert(0, sides);
                }
                "LayerDrawable" => {
                    for layer in from
                        .part("layers")
                        .and_then(|all| all.items())
                        .unwrap_or_default()
                    {
                        let one = self.look_behind(&layer, states, deep + 1);
                        look.mods.extend(one.mods);
                        look.shape = one.shape.or(look.shape);
                        look.picture = one.picture.or(look.picture);
                    }
                }
                "StateListDrawable" => {
                    let all = from
                        .part("states")
                        .and_then(|all| all.items())
                        .unwrap_or_default();
                    let fits = |one: &&Val| {
                        one.part("first")
                            .is_some_and(|state| states.fit(&wanted(&state)))
                    };
                    if let Some(one) = all.iter().find(fits).and_then(|one| one.part("second")) {
                        return self.look_behind(&one, states, deep + 1);
                    }
                }
                _ => look.picture = Some(from.clone()),
            },
            _ => {}
        }
        look
    }

    fn look_of_shape(&mut self, from: &Val, states: States) -> Look {
        let is_oval = from.part("shape").and_then(|shape| shape.int()) == Some(1);
        let radii = from.part("cornerRadii").and_then(|all| all.items());
        let shape = if is_oval {
            Shape::Round([Corner::Percent(50.0); 4])
        } else if let Some(all) = radii.filter(|all| all.len() == 8) {
            // Two numbers for each corner, from the top left on, clockwise.
            let one = |at: usize| Corner::Dp(dp(all[at * 2].float().unwrap_or(0.0)));
            Shape::Round([one(0), one(1), one(2), one(3)])
        } else {
            Shape::Round([Corner::Dp(dp(number(from, "cornerRadius").unwrap_or(0.0))); 4])
        };
        let faded =
            number(from, "alpha")
                .map_or(1.0, |alpha| if alpha > 1.0 { alpha / 255.0 } else { alpha });
        let mut look = Look {
            shape: Some(shape.clone()),
            ..Look::default()
        };
        let colors = from
            .part("colors")
            .and_then(|all| all.items())
            .unwrap_or_default();
        let colors: Vec<Color> = colors
            .iter()
            .filter_map(|one| color_for(self, one, states))
            .collect();
        if colors.len() > 1 {
            let last = colors.len() - 1;
            let stop = |(at, color): (usize, &Color)| Stop {
                at: Some(at as f64 / last as f64),
                color: *color,
            };
            let stops = colors.iter().enumerate().map(stop).collect();
            let way = from.part("orientation");
            let paint = match from.part("gradientType").and_then(|n| n.int()) {
                Some(1) => {
                    let far = number(from, "gradientRadius").map(dp);
                    Paint::Radial(stops, None, far)
                }
                Some(2) => Paint::Sweep(stops),
                _ => gradient(stops, way.as_ref().map_or("TOP_BOTTOM", |way| way.word())),
            };
            look.mods
                .push(Mod::Paint(paint.faded(faded), shape.clone()));
        } else {
            let own = ["tint", "color", "fillColor"]
                .iter()
                .find_map(|name| from.part(name).filter(|value| !value.is_nothing()));
            let color = own
                .and_then(|own| color_for(self, &own, states))
                .or(colors.first().copied());
            if let Some(color) = color.filter(|color| color.a > 0.0) {
                look.mods
                    .push(Mod::Paint(Paint::Flat(color).faded(faded), shape.clone()));
            }
        }
        let line = from
            .part("strokeColor")
            .and_then(|color| color_for(self, &color, states));
        let wide = number(from, "strokeWidth").unwrap_or(0.0);
        if let (Some(color), true) = (line.filter(|color| color.a > 0.0), wide > 0.0) {
            look.mods.push(Mod::Border(
                dp(wide).max(0.5),
                Paint::Flat(color).faded(faded),
                shape,
            ));
        }
        look
    }

    /// A drawing as it stands in a file: `<shape>`, `<selector>`, `<ripple>`, `<layer-list>`.
    fn look_of_tag(&mut self, tag: &Tag, states: States, deep: usize) -> Look {
        match &*tag.name {
            "shape" => {
                let part = |name: &str| tag.children.iter().find(|one| &*one.name == name);
                let resources = self.resources.clone();
                let px = |text: Option<&str>| {
                    let dp = text.and_then(|text| match text.strip_prefix("@dimen/") {
                        Some(name) => resources.dimen(name),
                        None => size(text),
                    });
                    Val::Float(dp.unwrap_or(0.0) * DENSITY)
                };
                let shape = Val::thing("GradientDrawable", Vec::new());
                let put = |name: &str, value: Val| super::set_field(&shape, name, value);
                if tag.get("shape") == Some("oval") {
                    put("shape", Val::Int(1));
                }
                if let Some(color) = part("solid").and_then(|one| one.get("color")) {
                    put("color", Val::text(color));
                }
                if let Some(corners) = part("corners") {
                    let sides = [
                        "topLeftRadius",
                        "topRightRadius",
                        "bottomRightRadius",
                        "bottomLeftRadius",
                    ];
                    if sides.iter().any(|side| corners.get(side).is_some()) {
                        let all = sides.iter().flat_map(|side| {
                            let one = px(corners.get(side).or(corners.get("radius")));
                            [one.clone(), one]
                        });
                        put("cornerRadii", Val::list(all.collect()));
                    } else {
                        put("cornerRadius", px(corners.get("radius")));
                    }
                }
                if let Some(line) = part("stroke") {
                    put("strokeWidth", px(line.get("width")));
                    put("strokeColor", Val::text(line.get("color").unwrap_or("")));
                }
                if let Some(gradient) = part("gradient") {
                    let colors = ["startColor", "centerColor", "endColor"];
                    let colors = colors
                        .iter()
                        .filter_map(|name| gradient.get(name))
                        .map(Val::text);
                    put("colors", Val::list(colors.collect()));
                    let turned: i64 = gradient
                        .get("angle")
                        .and_then(|n| n.parse().ok())
                        .unwrap_or(0);
                    let ways = [
                        "LEFT_RIGHT",
                        "BL_TR",
                        "BOTTOM_TOP",
                        "BR_TL",
                        "RIGHT_LEFT",
                        "TR_BL",
                        "TOP_BOTTOM",
                        "TL_BR",
                    ];
                    let way = ways[(turned.rem_euclid(360) / 45) as usize % 8];
                    put("orientation", Val::Lib(way.into()));
                    match gradient.get("type") {
                        Some("radial") => {
                            put("gradientType", Val::Int(1));
                            if gradient
                                .get("gradientRadius")
                                .is_some_and(|one| !one.contains('%'))
                            {
                                put("gradientRadius", px(gradient.get("gradientRadius")));
                            }
                        }
                        Some("sweep") => put("gradientType", Val::Int(2)),
                        _ => {}
                    }
                }
                self.look_of_shape(&shape, states)
            }
            "selector" => {
                let item = tag
                    .children
                    .iter()
                    .find(|item| states.fit(&states_of(item)));
                item.map_or_else(Look::default, |item| self.look_of_item(item, states, deep))
            }
            "ripple" | "layer-list" | "inset" | "transition" | "level-list" => {
                let mut look = Look::default();
                for item in &tag.children {
                    if item.get("id").is_some_and(|id| id.ends_with("/mask")) {
                        continue;
                    }
                    let one = self.look_of_item(item, states, deep);
                    look.mods.extend(one.mods);
                    look.shape = one.shape.or(look.shape);
                    look.picture = one.picture.or(look.picture);
                }
                if let ("inset", Some(from)) = (&*tag.name, tag.get("drawable")) {
                    return self.look_behind(&Val::text(from), states, deep + 1);
                }
                look
            }
            "color" => {
                let color = tag
                    .get("color")
                    .and_then(|color| self.color_text(color, states));
                let paint = color.map(|color| Mod::Paint(Paint::Flat(color), RECT));
                Look {
                    mods: paint.into_iter().collect(),
                    ..Look::default()
                }
            }
            "bitmap" => {
                let from = tag.get("src").unwrap_or("").to_owned();
                self.look_behind(&Val::text(from), states, deep + 1)
            }
            _ => Look::default(),
        }
    }

    fn look_of_item(&mut self, item: &Tag, states: States, deep: usize) -> Look {
        if let Some(from) = item.get("drawable").or(item.get("color")) {
            return self.look_behind(&Val::text(from), states, deep + 1);
        }
        if &*item.name == "shape" {
            return self.look_of_tag(item, states, deep + 1);
        }
        match item.children.first() {
            Some(inner) => self.look_of_tag(inner, states, deep + 1),
            None => Look::default(),
        }
    }
}

/// `android:state_selected="true"` of an item.
fn states_of(item: &Tag) -> Vec<(String, bool)> {
    let all = item
        .attributes
        .iter()
        .filter(|(name, _)| name.starts_with("state_"));
    all.map(|(name, value)| (name.to_string(), value == "true"))
        .collect()
}

/// A gradient from one side to another: `LEFT_RIGHT`, `TL_BR`.
fn gradient(stops: Vec<Stop>, way: &str) -> Paint {
    let far = f64::INFINITY;
    let (from, to) = match way {
        "BOTTOM_TOP" => ((0.0, far), (0.0, 0.0)),
        "LEFT_RIGHT" => ((0.0, 0.0), (far, 0.0)),
        "RIGHT_LEFT" => ((far, 0.0), (0.0, 0.0)),
        "TL_BR" => ((0.0, 0.0), (far, far)),
        "TR_BL" => ((far, 0.0), (0.0, far)),
        "BL_TR" => ((0.0, far), (far, 0.0)),
        "BR_TL" => ((far, far), (0.0, 0.0)),
        _ => ((0.0, 0.0), (0.0, far)),
    };
    Paint::Linear(stops, from, to)
}
