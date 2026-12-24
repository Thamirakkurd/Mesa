//! Views as what they look like on the page.

use std::fmt::Write;

use super::super::color::Color;
use super::super::compose::bridge::{click, touch, words};
use super::super::compose::ui::{Field, Kind, Line, Ui};
use super::super::library::number::DENSITY;
use super::super::modifier::{round, short, Mod, Paint, Shape, Tell, CIRCLE, RECT};
use super::super::run::{Leave, Run};
use super::super::value::{Args, Val};
use super::dialog::dialog_of;
use super::drawable::{color_for, States};
use super::{children, dp, flag, number, view_of};
use crate::run::node::escape;

/// What a view stands in.
#[derive(Clone, Copy, PartialEq)]
enum In {
    /// One below the other.
    Down,
    /// One beside the other.
    Across,
    /// On top of each other.
    Stack,
}

/// Stands where only the phone can draw a map.
const MAP: &str = "<g fill=\"none\" stroke-linecap=\"round\">\
    <path d=\"M-20 610C90 560 130 640 230 600S380 520 430 540\" stroke=\"#b9d3e6\" stroke-width=\"26\"/>\
    <path d=\"M60 -20C90 150 40 300 120 430S210 700 180 820M-20 210C120 190 260 250 420 200M-20 420C100 400 300 470 420 400\
    M300 -20C280 160 340 380 300 520S330 740 350 820\" stroke=\"#fff\" stroke-width=\"10\"/>\
    <path d=\"M120 430C190 380 240 330 292 210M-20 700C60 720 120 700 190 730M330 300C360 310 390 300 420 310M20 100C60 90 80 110 78 160\" \
    stroke=\"#fff\" stroke-width=\"5\"/></g>\
    <path d=\"M205 255C250 240 270 270 262 320S215 385 185 350S170 270 205 255ZM10 480C40 465 80 480 78 520S20 560 5 530Z\" fill=\"#cfe0c3\"/>";

const LEFT: i64 = 3;
const RIGHT: i64 = 5;

/// `Gravity.CENTER` as two words for down and across. `None`: it says nothing about that.
fn places(gravity: i64) -> (Option<&'static str>, Option<&'static str>) {
    if gravity < 0 {
        return (None, None);
    }
    let down = match gravity & 0x70 {
        0x10 => Some("center"),
        0x50 => Some("end"),
        0x30 => Some("start"),
        _ => None,
    };
    let across = match gravity & 7 {
        1 => Some("center"),
        LEFT => Some("start"),
        RIGHT => Some("end"),
        _ => None,
    };
    (down, across)
}

fn flat(color: Color, shape: &Shape) -> Mod {
    Mod::Paint(Paint::Flat(color), shape.clone())
}

fn fill() -> Vec<Mod> {
    vec![Mod::FillWidth(1.0), Mod::FillHeight(1.0)]
}

fn text_of(view: &Val, name: &str) -> String {
    match view.part(name) {
        Some(Val::Null | Val::Unknown(_)) | None => String::new(),
        Some(value) => value.shown().to_string(),
    }
}

impl Run {
    /// The whole screen.
    pub(crate) fn view_page(&mut self, root: &Val) -> Result<Option<Ui>, Leave> {
        self.know_theme();
        let back = self.color("background");
        let mut mods = fill();
        mods.push(flat(back, &RECT));
        let inside = self.view_ui(root, In::Stack, true)?;
        Ok(Some(Ui::stack(mods, inside.into_iter().collect())))
    }

    fn states(&self, view: &Val) -> States {
        States {
            checked: flag(view, "isChecked").unwrap_or(false),
            selected: flag(view, "isSelected").unwrap_or(false)
                || flag(view, "isActivated").unwrap_or(false),
            off: flag(view, "isEnabled") == Some(false),
        }
    }

    fn tint(&mut self, view: &Val, name: &str) -> Option<Color> {
        let states = self.states(view);
        let value = view.part(name).filter(|value| !value.is_nothing())?;
        color_for(self, &value, states)
    }

    /// One view. `None`: it is gone.
    fn view_ui(&mut self, on: &Val, around: In, is_root: bool) -> Result<Option<Ui>, Leave> {
        let Some(view) = view_of(on) else {
            return Ok(None);
        };
        let shown = number(&view, "visibility").unwrap_or(0.0);
        if shown == 8.0 {
            return Ok(None);
        }
        let mut mods = Vec::new();
        if let Some(to @ (0.0 | 1.0)) = number(&view, "layoutDirection") {
            mods.push(Mod::Direction(to == 1.0));
        }
        self.place_mods(&view, around, is_root, &mut mods);
        if let Some(behavior) = view
            .part("behavior")
            .filter(|one| one.is_thing("BottomSheetBehavior"))
        {
            if !sheet_mods(&behavior, &mut mods) {
                return Ok(None);
            }
        }
        if shown == 4.0 {
            mods.push(Mod::Alpha(0.0));
        } else {
            turned(&view, &mut mods);
        }
        self.kind_ui(on, &view, mods).map(Some)
    }

    /// Where a view stands and how much room it takes.
    fn place_mods(&mut self, view: &Val, around: In, is_root: bool, mods: &mut Vec<Mod>) {
        let params = view
            .part("layoutParams")
            .filter(|params| !params.is_nothing());
        let size = |name: &str, or: f64| {
            params
                .as_ref()
                .map_or(or, |params| number(params, name).unwrap_or(-2.0))
        };
        // Without a word about it a view is as wide as the line that it stands in.
        let (w, h) = match around {
            _ if is_root => (-1.0, -1.0),
            In::Down => (size("width", -1.0), size("height", -2.0)),
            In::Across => (size("width", -2.0), size("height", -2.0)),
            In::Stack => (size("width", -1.0), size("height", -1.0)),
        };
        let side = |name: &str| {
            params
                .as_ref()
                .and_then(|params| number(params, name))
                .map_or(0.0, dp)
        };
        let gravity = params.as_ref().and_then(|params| number(params, "gravity"));
        let (down, across) = places(gravity.unwrap_or(-1.0) as i64);
        match around {
            In::Down if across.is_some() => mods.push(Mod::Align(None, across)),
            In::Across if down.is_some() => mods.push(Mod::Align(down, None)),
            In::Stack => {
                // What fills the room has no place in it.
                let down = (h != -1.0).then_some(down.unwrap_or("start"));
                let across = (w != -1.0).then_some(across.unwrap_or("start"));
                mods.push(Mod::Align(down, across));
            }
            _ => {}
        }
        let weight = params
            .as_ref()
            .and_then(|params| number(params, "weight"))
            .unwrap_or(0.0);
        let shares = weight > 0.0 && around != In::Stack;
        if shares {
            mods.push(Mod::Weight(weight, true));
        }
        let margins = [
            side("marginStart"),
            side("topMargin"),
            side("marginEnd"),
            side("bottomMargin"),
        ];
        if margins.iter().any(|one| *one > 0.0) {
            mods.push(Mod::Padding(margins.map(|one| one.max(0.0))));
        }
        let (x, y) = (
            margins[0].min(0.0) - margins[2].min(0.0),
            margins[1].min(0.0) - margins[3].min(0.0),
        );
        if x != 0.0 || y != 0.0 {
            mods.push(Mod::Offset(x, y));
        }
        if !(shares && around == In::Across) {
            match w {
                -1.0 => mods.push(Mod::FillWidth(1.0)),
                w if w >= 0.0 => mods.push(Mod::Width(dp(w), true)),
                _ => {}
            }
        } else {
            mods.push(Mod::FillWidth(1.0));
        }
        if !(shares && around == In::Down) {
            match h {
                -1.0 => mods.push(Mod::FillHeight(1.0)),
                h if h >= 0.0 => mods.push(Mod::Height(dp(h), true)),
                _ => {}
            }
        } else {
            mods.push(Mod::FillHeight(1.0));
        }
        let least = |names: [&str; 2]| {
            names
                .iter()
                .filter_map(|name| number(view, name))
                .map(dp)
                .find(|n| *n > 0.0)
        };
        let (wide, high) = (
            least(["minimumWidth", "minWidth"]),
            least(["minimumHeight", "minHeight"]),
        );
        if wide.is_some() || high.is_some() {
            mods.push(Mod::AtLeast(wide, high));
        }
        let (wide, high) = (
            least(["maxWidth", "maxWidth"]),
            least(["maxHeight", "maxHeight"]),
        );
        if wide.is_some() || high.is_some() {
            mods.push(Mod::AtMost(wide, high));
        }
    }

    /// What is painted behind a view, and what happens when it is touched.
    fn back_mods(&mut self, on: &Val, view: &Val, mods: &mut Vec<Mod>) -> Option<Val> {
        let states = self.states(view);
        let back = view.part("background").filter(|back| !back.is_nothing());
        let mut look = back
            .map(|back| self.look_behind(&back, states, 0))
            .unwrap_or_default();
        if let Some(tint) = self.tint(view, "backgroundTintList") {
            for one in &mut look.mods {
                if let Mod::Paint(paint, _) = one {
                    *paint = Paint::Flat(tint);
                }
            }
        }
        let shape = look.shape.clone().unwrap_or(RECT);
        let high =
            number(view, "elevation").unwrap_or(0.0) + number(view, "translationZ").unwrap_or(0.0);
        if high > 0.0 && !look.mods.is_empty() {
            let color = self.tint(view, "outlineSpotShadowColor");
            mods.push(Mod::Shadow(dp(high), shape.clone(), color));
        }
        if flag(view, "clipToOutline") == Some(true) {
            mods.push(Mod::Clip(shape));
        }
        mods.append(&mut look.mods);
        self.touch_mods(on, view, mods);
        look.picture
    }

    fn touch_mods(&mut self, on: &Val, view: &Val, mods: &mut Vec<Mod>) {
        if flag(view, "isEnabled") == Some(false) {
            return;
        }
        let has = |name: &str| view.part(name).is_some_and(|who| !who.is_nothing());
        if let Some(own) = view.part("touch") {
            mods.push(click(own));
        } else if has("onClick") || has("onClickName") {
            mods.push(click(touch("click", vec![("view", on.clone())])));
        }
        if has("onLongClick") {
            let what = touch("long", vec![("view", on.clone())]);
            mods.push(Mod::On("contextmenu", what, Tell::Nothing));
        }
    }

    fn padding(view: &Val) -> [f64; 4] {
        ["paddingStart", "paddingTop", "paddingEnd", "paddingBottom"]
            .map(|side| number(view, side).map_or(0.0, dp).max(0.0))
    }

    fn kind_ui(&mut self, on: &Val, view: &Val, mut mods: Vec<Mod>) -> Result<Ui, Leave> {
        let kind = super::kind(view);
        let label = view
            .part("contentDescription")
            .map(|label| self.words_of(&label))
            .unwrap_or_default();
        if !label.is_empty() {
            mods.push(Mod::Label(label));
        }
        let mut place = (u32::MAX, 0);
        if let Some(at) = view.part("at").and_then(|at| at.items()) {
            if let [Val::Int(file), Val::Int(line)] = at[..] {
                place = (file as u32, line as u32);
            }
        }
        let mut ui = match &*kind {
            "Button" | "MaterialButton" => self.button_ui(on, view, mods, &kind),
            "FloatingActionButton" | "ExtendedFloatingActionButton" => self.fab_ui(on, view, mods),
            "Chip" => self.chip_ui(on, view, mods),
            "CardView" => self.card_ui(on, view, mods)?,
            "Toolbar" => self.toolbar_ui(on, view, mods)?,
            "BottomNavigationView" => self.bar_ui(on, view, mods),
            "TabLayout" => self.tabs_ui(on, view, mods),
            _ => {
                let picture = self.back_mods(on, view, &mut mods);
                let behind = picture.map(|picture| self.picture(&picture, "fill", None));
                let mut ui = self.inner_ui(on, view, mods, &kind)?;
                if let Some(behind) = behind {
                    // A picture as the background lies below everything else.
                    let mut under = Ui::new(behind, fill(), Vec::new());
                    under.mods.insert(0, Mod::MatchParent);
                    if matches!(ui.kind, Kind::Stack(..)) {
                        ui.children.insert(0, under);
                    }
                }
                ui
            }
        };
        ui.place = place;
        Ok(ui)
    }

    fn inner_ui(
        &mut self,
        on: &Val,
        view: &Val,
        mut mods: Vec<Mod>,
        kind: &str,
    ) -> Result<Ui, Leave> {
        let padding = Self::padding(view);
        let gravity = number(view, "gravity").map(|n| n as i64);
        if matches!(kind, "View" | "Outside") && self.draws_itself(on) {
            return Ok(Ui::new(Kind::Canvas(on.clone()), mods, Vec::new()));
        }
        if kind == "ScrollView" {
            mods.push(Mod::Scroll(true));
        } else if kind == "HorizontalScrollView" {
            mods.push(Mod::Scroll(false));
        }
        if padding.iter().any(|one| *one > 0.0) {
            mods.push(Mod::Padding(padding));
        }
        Ok(match kind {
            "LinearLayout" => {
                let is_down = number(view, "orientation") == Some(1.0);
                self.line_ui(view, mods, is_down, gravity)?
            }
            "FrameLayout" | "ConstraintLayout" => self.stack_ui(view, mods)?,
            "ScrollView" => {
                let inside = self.all(view, In::Down)?;
                Ui::column(mods, 0.0, inside)
            }
            "HorizontalScrollView" => {
                let inside = self.all(view, In::Across)?;
                Ui::row(mods, 0.0, inside)
            }
            "ChipGroup" => {
                let gap = number(view, "chipSpacing").map_or(8.0, dp);
                let line = Line {
                    gap,
                    wraps: Some(gap),
                    ..Line::new(false)
                };
                let inside = self.all(view, In::Across)?;
                Ui::new(Kind::Line(line), mods, inside)
            }
            "GridLayout" => {
                let count = number(view, "columnCount").unwrap_or(2.0).max(1.0);
                let inside = self.all(view, In::Stack)?;
                Ui::new(
                    Kind::Grid(format!("repeat({count},auto)"), 0.0, 0.0),
                    mods,
                    inside,
                )
            }
            "TextView" => self.text_ui(view, mods, 14.0, None),
            "EditText" => self.edit_ui(on, view, mods),
            "ImageView" | "ImageButton" => self.image_ui(view, mods),
            "CheckBox" | "RadioButton" | "Switch" => self.choice_ui(on, view, mods, kind),
            "SeekBar" => {
                let (max, min) = (
                    self.most(view),
                    number(view, "min")
                        .or(number(view, "valueFrom"))
                        .unwrap_or(0.0),
                );
                let now = number(view, "progress").unwrap_or(0.0);
                let part = ((now - min) / (max - min).max(1e-9)).clamp(0.0, 1.0);
                let what = touch(
                    "seek",
                    vec![
                        ("view", on.clone()),
                        ("from", Val::Float(min)),
                        ("to", Val::Float(max)),
                    ],
                );
                let slider = self.material_part(
                    "Slider",
                    vec![("value", Val::Float(part)), ("onValueChange", what)],
                );
                Ui::stack(mods, slider)
            }
            "ProgressBar" => {
                let is_round = flag(view, "isRound").unwrap_or(true);
                let is_endless = flag(view, "isIndeterminate")
                    .unwrap_or(is_round && view.part("progress").is_none());
                let mut all = Vec::new();
                if !is_endless {
                    let part = number(view, "progress").unwrap_or(0.0) / self.most(view).max(1.0);
                    all.push(("progress", Val::Float(part)));
                }
                if let Some(color) = self
                    .tint(view, "progressTintList")
                    .or(self.tint(view, "indeterminateTintList"))
                {
                    all.push(("color", Val::Color(color)));
                }
                let name = if is_round {
                    "CircularProgressIndicator"
                } else {
                    "LinearProgressIndicator"
                };
                let part = self.material_part(name, all);
                Ui::new(Kind::Stack("center", "center"), mods, part)
            }
            "RatingBar" => {
                let now = number(view, "rating")
                    .or(number(view, "progress"))
                    .unwrap_or(3.0) as usize;
                let stars = "★".repeat(now.min(5)) + &"☆".repeat(5 - now.min(5));
                let color = self.color("primary").css();
                Ui::stack(
                    mods,
                    vec![words(
                        stars,
                        format!("font-size:24px;color:{color};"),
                        Some(1),
                        false,
                    )],
                )
            }
            "Spinner" => self.spinner_ui(on, view, mods)?,
            "RecyclerView" | "ListView" => self.list_ui(on, view, mods)?,
            "Outside" => {
                let name = text_of(view, "is a view");
                let mut inside = if name.ends_with("MapView") {
                    let lines = MAP.to_owned();
                    let map = Kind::Lines(lines, (400.0, 800.0), "cover", None);
                    mods.push(flat(Color::from_argb(0xffe8_ebe4), &RECT));
                    vec![Ui::new(map, fill(), Vec::new())]
                } else {
                    let label = if name == "WebView" {
                        "Web page"
                    } else {
                        "Shown by the phone itself"
                    };
                    mods.push(flat(Color::from_argb(0x2280_8080), &RECT));
                    vec![Ui::new(
                        Kind::Markup(format!("<span class=\"stand\">{label}</span>")),
                        vec![Mod::Align(Some("center"), Some("center"))],
                        Vec::new(),
                    )]
                };
                inside.extend(self.all(view, In::Stack)?);
                Ui::stack(mods, inside)
            }
            _ => Ui::space(mods),
        })
    }

    fn most(&self, view: &Val) -> f64 {
        number(view, "max")
            .or(number(view, "valueTo"))
            .unwrap_or(100.0)
    }

    /// The views in a view.
    fn all(&mut self, view: &Val, around: In) -> Result<Vec<Ui>, Leave> {
        let mut shown = Vec::new();
        for child in children(view) {
            shown.extend(self.view_ui(&child, around, false)?);
        }
        Ok(shown)
    }

    fn line_ui(
        &mut self,
        view: &Val,
        mods: Vec<Mod>,
        is_down: bool,
        gravity: Option<i64>,
    ) -> Result<Ui, Leave> {
        let (down, across) = places(gravity.unwrap_or(-1));
        let inside = self.all(view, if is_down { In::Down } else { In::Across })?;
        let line = Line {
            along: if is_down { down } else { across }.unwrap_or("start"),
            across: if is_down { across } else { down }.unwrap_or("start"),
            ..Line::new(is_down)
        };
        Ok(Ui::new(Kind::Line(line), mods, inside))
    }

    /// Views on top of each other, or in places that depend on one another.
    fn stack_ui(&mut self, view: &Val, mods: Vec<Mod>) -> Result<Ui, Leave> {
        let name = text_of(view, "is a view");
        let all = children(view);
        // A bar at the top with a page below it.
        let scrolls = |one: &Val| {
            view_of(one)
                .and_then(|one| one.part("layoutParams")?.part("behavior"))
                .is_some()
        };
        let is_bar = |one: &Val| {
            view_of(one).is_some_and(|one| text_of(&one, "is a view") == "AppBarLayout")
        };
        if all.iter().any(is_bar) && all.iter().any(scrolls) {
            let (mut top, mut below, mut above) = (Vec::new(), Vec::new(), Vec::new());
            for one in &all {
                if is_bar(one) {
                    top.extend(self.view_ui(one, In::Down, false)?);
                } else if scrolls(one) {
                    below.extend(self.view_ui(one, In::Stack, false)?);
                } else {
                    above.extend(self.view_ui(one, In::Stack, false)?);
                }
            }
            below.extend(above);
            top.push(Ui::stack(
                vec![Mod::Weight(1.0, true), Mod::FillWidth(1.0)],
                below,
            ));
            return Ok(Ui::column(mods, 0.0, top));
        }
        if name.ends_with("ConstraintLayout") || name == "RelativeLayout" || name == "MotionLayout"
        {
            return self.tied_ui(&all, mods);
        }
        let is_drawer = name == "DrawerLayout";
        let is_open = flag(view, "isDrawerOpen") == Some(true);
        let one_only = matches!(&*name, "ViewFlipper" | "ViewSwitcher" | "ViewAnimator");
        let now = number(view, "displayedChild").unwrap_or(0.0) as usize;
        let mut shown = Vec::new();
        for (at, child) in all.iter().enumerate() {
            let params = view_of(child).and_then(|child| child.part("layoutParams"));
            let gravity = params
                .and_then(|params| number(&params, "gravity"))
                .unwrap_or(0.0) as i64;
            if is_drawer && at > 0 && gravity & 7 != 0 && !is_open || one_only && at != now {
                continue;
            }
            shown.extend(self.view_ui(child, In::Stack, false)?);
        }
        Ok(Ui::stack(mods, shown))
    }

    /// Views that say what they stand beside: `layout_constraintTop_toBottomOf`, `layout_below`.
    fn tied_ui(&mut self, all: &[Val], mods: Vec<Mod>) -> Result<Ui, Leave> {
        struct Tied {
            view: Val,
            id: String,
            row: Option<i64>,
            order: i64,
            low: bool,
        }
        let tie = |params: &Val, names: &[&str]| {
            names
                .iter()
                .find_map(|name| params.part(name))
                .map(|to| match &to {
                    Val::Bool(true) => "parent".to_owned(),
                    to => super::id_name(to),
                })
        };
        let params = |view: &Val| {
            view_of(view)
                .and_then(|view| view.part("layoutParams"))
                .unwrap_or(Val::Null)
        };
        let mut parts: Vec<Tied> = all
            .iter()
            .map(|view| Tied {
                view: view.clone(),
                id: view_of(view)
                    .and_then(|view| view.part("id"))
                    .map(|id| super::id_name(&id))
                    .unwrap_or_default(),
                row: None,
                order: 0,
                low: false,
            })
            .collect();
        let below = ["constraintTop_toBottomOf", "below", "BELOW"];
        let beside = [
            "constraintTop_toTopOf",
            "constraintBaseline_toBaselineOf",
            "constraintBottom_toBottomOf",
            "alignTop",
            "alignBaseline",
            "alignBottom",
        ];
        let above = ["constraintBottom_toTopOf", "above", "ABOVE"];
        let after = [
            "constraintStart_toEndOf",
            "constraintLeft_toRightOf",
            "toEndOf",
            "toRightOf",
        ];
        // Each looks at those it is tied to, until nothing changes any more.
        for _ in 0..parts.len() + 1 {
            for at in 0..parts.len() {
                let own = params(&parts[at].view);
                let row_of = |id: &str| {
                    parts
                        .iter()
                        .find(|one| one.id == *id)
                        .and_then(|one| one.row)
                };
                let mut row = parts[at].row;
                if let Some(to) = tie(&own, &below).filter(|to| to != "parent") {
                    row = row_of(&to).map(|row| row + 1).or(row);
                } else if let Some(to) =
                    tie(&own, &beside).filter(|to| to != "parent" && to != "true")
                {
                    row = row_of(&to).or(row);
                } else if let Some(to) = tie(&own, &above).filter(|to| to != "parent") {
                    if tie(&own, &["constraintTop_toTopOf"]).is_some() {
                        row = Some(0);
                    } else {
                        row = row_of(&to).map(|row| row - 1).or(row);
                    }
                } else {
                    row = row.or(Some(0));
                }
                let order = tie(&own, &after)
                    .filter(|to| to != "parent")
                    .and_then(|to| {
                        parts
                            .iter()
                            .find(|one| one.id == to)
                            .map(|one| one.order + 1)
                    });
                parts[at].row = row;
                parts[at].order = order.unwrap_or(parts[at].order);
            }
        }
        for part in &mut parts {
            let own = params(&part.view);
            let is_down = tie(
                &own,
                &[
                    "constraintBottom_toBottomOf",
                    "alignParentBottom",
                    "ALIGN_PARENT_BOTTOM",
                ],
            );
            let is_up = tie(
                &own,
                &[
                    "constraintTop_toTopOf",
                    "constraintTop_toBottomOf",
                    "alignParentTop",
                    "below",
                ],
            );
            part.low = is_down.is_some_and(|to| to == "parent" || to == "true") && is_up.is_none();
            part.row = part.row.or(Some(0));
        }
        // What is only tied to the edges stands by itself, everything else in lines.
        let is_simple = parts.iter().all(|one| one.low || one.row == Some(0)) && {
            parts.iter().all(|one| one.order == 0)
        };
        let align = |own: &Val| {
            let has = |names: &[&str]| tie(own, names).is_some();
            let center = has(&["centerInParent", "CENTER_IN_PARENT"]);
            let down = match (
                has(&["constraintTop_toTopOf", "alignParentTop"]),
                has(&[
                    "constraintBottom_toBottomOf",
                    "alignParentBottom",
                    "ALIGN_PARENT_BOTTOM",
                ]),
            ) {
                (true, true) => "center",
                (_, true) => "end",
                _ if center || has(&["centerVertical", "CENTER_VERTICAL"]) => "center",
                _ => "start",
            };
            let across = match (
                has(&[
                    "constraintStart_toStartOf",
                    "constraintLeft_toLeftOf",
                    "alignParentStart",
                    "alignParentLeft",
                ]),
                has(&[
                    "constraintEnd_toEndOf",
                    "constraintRight_toRightOf",
                    "alignParentEnd",
                    "alignParentRight",
                    "ALIGN_PARENT_END",
                    "ALIGN_PARENT_RIGHT",
                ]),
            ) {
                (true, true) => "center",
                (_, true) => "end",
                _ if center || has(&["centerHorizontal", "CENTER_HORIZONTAL"]) => "center",
                _ => "start",
            };
            (down, across)
        };
        // `0dp` between two ties is all the room between them.
        let fits = |ui: &mut Ui| {
            for one in &mut ui.mods {
                match one {
                    Mod::Width(w, _) if *w == 0.0 => *one = Mod::FillWidth(1.0),
                    Mod::Height(h, _) if *h == 0.0 => *one = Mod::FillHeight(1.0),
                    _ => {}
                }
            }
        };
        if is_simple {
            let mut shown = Vec::new();
            for part in &parts {
                let own = params(&part.view);
                let (down, across) = align(&own);
                if let Some(mut ui) = self.view_ui(&part.view, In::Stack, false)? {
                    ui.mods.retain(|one| !matches!(one, Mod::Align(..)));
                    ui.mods.insert(0, Mod::Align(Some(down), Some(across)));
                    fits(&mut ui);
                    shown.push(ui);
                }
            }
            return Ok(Ui::stack(mods, shown));
        }
        let mut names: Vec<i64> = parts
            .iter()
            .filter(|one| !one.low)
            .filter_map(|one| one.row)
            .collect();
        names.sort_unstable();
        names.dedup();
        let mut lines = Vec::new();
        let line_of = |run: &mut Self, mut some: Vec<&Tied>| -> Result<Option<Ui>, Leave> {
            some.sort_by_key(|one| one.order);
            let is_alone = some.len() == 1;
            let mut shown = Vec::new();
            for one in &some {
                let own = params(&one.view);
                if let Some(mut ui) = run.view_ui(
                    &one.view,
                    if is_alone { In::Down } else { In::Across },
                    false,
                )? {
                    let fills = ui
                        .mods
                        .iter()
                        .any(|one| matches!(one, Mod::Width(w, _) if *w == 0.0));
                    ui.mods.retain(|one| !matches!(one, Mod::Align(..)));
                    let (_, across) = align(&own);
                    if is_alone {
                        ui.mods.insert(0, Mod::Align(None, Some(across)));
                    } else if fills {
                        ui.mods.insert(0, Mod::Weight(1.0, true));
                    } else if across == "end" && one.order == 0 {
                        shown.push(Ui::space(vec![Mod::Weight(1.0, true)]));
                    }
                    fits(&mut ui);
                    shown.push(ui);
                }
            }
            Ok(match shown.len() {
                0 => None,
                1 => shown.pop(),
                _ => {
                    let line = Line {
                        across: "center",
                        ..Line::new(false)
                    };
                    Some(Ui::new(Kind::Line(line), vec![Mod::FillWidth(1.0)], shown))
                }
            })
        };
        for name in names {
            let some: Vec<&Tied> = parts
                .iter()
                .filter(|one| one.row == Some(name) && !one.low)
                .collect();
            lines.extend(line_of(self, some)?);
        }
        let low: Vec<&Tied> = parts.iter().filter(|one| one.low).collect();
        if !low.is_empty() {
            if !lines.iter().any(|line| {
                line.mods
                    .iter()
                    .any(|one| matches!(one, Mod::FillHeight(_)))
            }) {
                lines.push(Ui::space(vec![Mod::Weight(1.0, true)]));
            }
            lines.extend(line_of(self, low)?);
        }
        Ok(Ui::column(mods, 0.0, lines))
    }

    // ---- words ----

    /// Words as markup.
    fn html(&mut self, text: &Val) -> String {
        match text {
            Val::Thing(thing) if &*thing.kind == "Spannable" => self.styled_html(text),
            Val::Thing(thing) if &*thing.kind == "Annotated" => text
                .part("html")
                .map(|html| html.shown().to_string())
                .unwrap_or_default(),
            other => escape(&self.words_of(other)),
        }
    }

    /// How the letters of a view look.
    fn letters_css(&mut self, view: &Val, size: f64, color: Option<Color>) -> String {
        let color = self
            .tint(view, "textColor")
            .or(color)
            .unwrap_or_else(|| self.color("onSurface"));
        let size = number(view, "textSize").unwrap_or(size);
        let mut css = format!("color:{};font-size:{}px;", color.css(), short(size));
        let times = number(view, "lineSpacingMultiplier")
            .filter(|n| *n > 0.0)
            .unwrap_or(1.0);
        let more = number(view, "lineSpacingExtra").map_or(0.0, dp);
        let _ = write!(css, "line-height:{}px;", short(size * 1.172 * times + more));
        if let Some(face) = view.part("typeface").filter(|face| !face.is_nothing()) {
            css.push_str(&self.typeface_css(&face));
        }
        let style = number(view, "textStyle").unwrap_or(0.0) as i64;
        if style & 1 != 0 {
            css.push_str("font-weight:700;");
        }
        if style & 2 != 0 {
            css.push_str("font-style:italic;");
        }
        if let Some(weight) = number(view, "textFontWeight") {
            let _ = write!(css, "font-weight:{weight};");
        }
        if let Some(gap) = number(view, "letterSpacing").filter(|gap| *gap != 0.0) {
            let _ = write!(css, "letter-spacing:{}em;", short(gap));
        }
        let flags = number(view, "paintFlags").unwrap_or(0.0) as i64;
        if flags & 16 != 0 {
            css.push_str("text-decoration:line-through;");
        } else if flags & 8 != 0 {
            css.push_str("text-decoration:underline;");
        }
        if flag(view, "isAllCaps") == Some(true) {
            css.push_str("text-transform:uppercase;");
        }
        if text_of(view, "fontFeatureSettings").contains("tnum") {
            css.push_str("font-variant-numeric:tabular-nums;");
        }
        css
    }

    /// Where the words stand in their view: down and across.
    fn words_place(view: &Val) -> (&'static str, &'static str) {
        let (down, across) = places(number(view, "gravity").unwrap_or(-1.0) as i64);
        let across = match number(view, "textAlignment").unwrap_or(1.0) as i64 {
            4 => Some("center"),
            3 | 6 => Some("end"),
            2 | 5 => Some("start"),
            _ => across,
        };
        (down.unwrap_or("start"), across.unwrap_or("start"))
    }

    fn text_ui(&mut self, view: &Val, mods: Vec<Mod>, size: f64, color: Option<Color>) -> Ui {
        let text = view.part("text").unwrap_or(Val::Null);
        let is_empty = self.words_of(&text).is_empty();
        let (what, ink) = if is_empty && view.part("hint").is_some() {
            let grey = self.color("onSurfaceVariant");
            let own = self.tint(view, "hintTextColor").unwrap_or(grey);
            (view.part("hint").unwrap_or(Val::Null), Some(own))
        } else {
            (text, color)
        };
        let html = self.html(&what);
        let mut css = self.letters_css(view, size, ink);
        let (down, across) = Self::words_place(view);
        let _ = write!(css, "text-align:{across};");
        // Words go the way of their first letter, whatever is around them.
        css.push_str(match number(view, "textDirection").unwrap_or(0.0) as i64 {
            3 => "direction:ltr;",
            4 => "direction:rtl;",
            _ if self.words_of(&what).chars().any(char::is_alphabetic) => "unicode-bidi:plaintext;",
            _ => "",
        });
        let letters = number(view, "textSize").unwrap_or(size);
        // Android leaves some room above and below the letters.
        if flag(view, "includeFontPadding") != Some(false) {
            let _ = write!(
                css,
                "padding:{}px 0 {}px;",
                short(letters * 0.129),
                short(letters * 0.027)
            );
        }
        let one_line = flag(view, "isSingleLine") == Some(true);
        let most = if one_line {
            Some(1)
        } else {
            number(view, "maxLines").map(|n| n as i64)
        };
        let most = most.filter(|n| *n > 0 && *n < 1000);
        let least = number(view, "minLines")
            .or(number(view, "lines"))
            .unwrap_or(0.0);
        if least > 1.0 {
            let _ = write!(css, "min-height:{least}lh;");
        }
        let dots = !matches!(
            view.part("ellipsize").as_ref().map(Val::word),
            None | Some("" | "NONE")
        );
        let label = words(html, css, most, dots);
        let gap = number(view, "compoundDrawablePadding").map_or(0.0, dp);
        let mut sides = Vec::new();
        for side in [
            "drawableStart",
            "drawableTop",
            "drawableEnd",
            "drawableBottom",
        ] {
            let from = view.part(side).filter(|from| !from.is_nothing());
            let tint = self.tint(view, "compoundDrawableTintList");
            sides.push(from.map(|from| self.icon(&from, 24.0, tint)));
        }
        let is_plain = sides.iter().all(Option::is_none);
        let label = if is_plain {
            label
        } else {
            let [start, top, end, bottom] = <[Option<Ui>; 4]>::try_from(sides).unwrap_or_default();
            let is_down = top.is_some() || bottom.is_some();
            let mut inside: Vec<Ui> = Vec::new();
            inside.extend(if is_down { top } else { start });
            inside.push(label);
            inside.extend(if is_down { bottom } else { end });
            let line = Line {
                gap,
                across: "center",
                ..Line::new(is_down)
            };
            Ui::new(Kind::Line(line), Vec::new(), inside)
        };
        Ui::new(Kind::Stack(down, across), mods, vec![label])
    }

    /// A small drawing of this size.
    fn icon(&mut self, from: &Val, size: f64, tint: Option<Color>) -> Ui {
        let kind = self.picture(from, "contain", tint);
        Ui::new(
            kind,
            vec![Mod::Width(size, false), Mod::Height(size, false)],
            Vec::new(),
        )
    }

    fn edit_ui(&mut self, on: &Val, view: &Val, mut mods: Vec<Mod>) -> Ui {
        let text = view.part("text").unwrap_or(Val::Null);
        let value = self.words_of(&text);
        let kinds = number(view, "inputType").unwrap_or(1.0) as i64;
        let kind = match (kinds & 0xf, kinds & 0xff0) {
            (1, 0x80) | (2, 0x10) => "password",
            (1, 0x20) => "email",
            (1, 0x10) => "url",
            (2, _) => "decimal",
            (3, _) => "tel",
            _ => "text",
        };
        let is_long = kinds & 0x2_0000 != 0 || number(view, "minLines").unwrap_or(1.0) > 1.0;
        let one_line = flag(view, "isSingleLine") == Some(true)
            || number(view, "maxLines") == Some(1.0)
            || !is_long;
        let mut css = self.letters_css(view, 16.0, None);
        let (down, across) = Self::words_place(view);
        let _ = write!(css, "text-align:{across};");
        let field = Field {
            value: value.clone(),
            css,
            one_line,
            kind,
            off: flag(view, "isEnabled") == Some(false),
            action: Some((touch("text", vec![("view", on.clone())]), Tell::Words)),
            done: view
                .part("onEditorAction")
                .map(|_| touch("done", vec![("view", on.clone())])),
            lines: number(view, "minLines").unwrap_or(1.0) as i64,
        };
        let mut both = Vec::new();
        if value.is_empty() {
            let hint = view.part("hint").unwrap_or(Val::Null);
            let html = self.html(&hint);
            let grey = self.color("onSurfaceVariant");
            let grey = self.tint(view, "hintTextColor").unwrap_or(grey);
            let css = self.letters_css(view, 16.0, None)
                + &format!("color:{};text-align:{across};", grey.css());
            both.push(words(html, css, one_line.then_some(1), true));
        }
        both.push(Ui::new(
            Kind::Field(Box::new(field)),
            vec![Mod::FillWidth(1.0)],
            Vec::new(),
        ));
        if view.part("background").is_none() {
            // The line below a plain field.
            let line = self.color("outline");
            mods.push(Mod::Padding([4.0, 10.0, 4.0, 11.0]));
            both.push(Ui::space(vec![
                Mod::Align(Some("end"), Some("start")),
                Mod::FillWidth(1.0),
                Mod::Height(1.0, false),
                Mod::Offset(0.0, 4.0),
                flat(line, &RECT),
            ]));
        }
        let place = if one_line { "center" } else { down };
        Ui::new(Kind::Stack(place, "start"), mods, both)
    }

    fn image_ui(&mut self, view: &Val, mut mods: Vec<Mod>) -> Ui {
        let from = ["drawable", "icon"]
            .iter()
            .find_map(|name| view.part(name).filter(|from| !from.is_nothing()));
        let Some(from) = from else {
            return Ui::space(mods);
        };
        let tint = self.tint(view, "imageTintList");
        let states = self.states(view);
        let look = self.look_behind(&from, states, 0);
        if look.picture.is_none() && !look.mods.is_empty() {
            mods.extend(look.mods);
            return Ui::space(mods);
        }
        let is_button = super::kind(view) == "ImageButton";
        let fit = match view.part("scaleType").as_ref().map(Val::word) {
            Some("CENTER_CROP") => "cover",
            Some("FIT_XY") => "fill",
            Some("CENTER" | "MATRIX") => "none",
            Some("CENTER_INSIDE") => "scale-down",
            Some(_) => "contain",
            None if is_button => "none",
            None => "contain",
        };
        let picture = look.picture.unwrap_or(from);
        let kind = match self.picture(&picture, fit, tint) {
            // Nothing that is known: a quiet stand-in.
            Kind::Picture(address, fit) if address.is_empty() => {
                mods.push(flat(Color::from_argb(0x1a80_8080), &RECT));
                Kind::Picture(address, fit)
            }
            kind => kind,
        };
        Ui::new(kind, mods, Vec::new())
    }

    // ---- parts of Material ----

    fn is_new_material(&self) -> bool {
        self.views.theme.get("theme").is_some_and(|name| {
            name.contains("Material3") || self.resources.builds_on(name, "Material3")
        })
    }

    fn button_ui(&mut self, on: &Val, view: &Val, mut mods: Vec<Mod>, kind: &str) -> Ui {
        let is_new = self.is_new_material() || kind == "MaterialButton";
        let variant = text_of(view, "variant");
        let own = view.part("background").filter(|back| !back.is_nothing());
        let tint = self.tint(view, "backgroundTintList");
        let is_off = flag(view, "isEnabled") == Some(false);
        let (back, ink) = match &*variant {
            "outlined" | "text" => (None, self.color("primary")),
            "tonal" => (
                Some(self.color("secondaryContainer")),
                self.color("onSecondaryContainer"),
            ),
            _ => (Some(self.color("primary")), self.color("onPrimary")),
        };
        let ink = if is_off {
            self.color("onSurface").alpha(0.38)
        } else {
            ink
        };
        let radius = number(view, "cornerRadius").map(dp);
        let shape = radius.map_or(if is_new { CIRCLE } else { round(4.0) }, round);
        let has = |name: &str| number(view, name).is_some();
        // A plain button has some room around what is painted.
        let inset =
            |name: &str| number(view, name).map_or(if own.is_some() { 0.0 } else { 4.0 }, dp);
        let (top, bottom) = (inset("insetTop"), inset("insetBottom"));
        let fills = mods
            .iter()
            .any(|one| matches!(one, Mod::Height(..) | Mod::FillHeight(_)));
        if !fills && !has("minHeight") {
            mods.push(Mod::AtLeast(
                None,
                Some(if own.is_some() {
                    0.0
                } else {
                    40.0 + top + bottom
                }),
            ));
        }
        if top > 0.0 || bottom > 0.0 {
            mods.push(Mod::Padding([0.0, top, 0.0, bottom]));
            mods.push(Mod::FillHeight(1.0));
        }
        if own.is_some() {
            self.back_mods(on, view, &mut mods);
        } else {
            if let Some(color) = tint.or(back).filter(|_| tint.is_some() || back.is_some()) {
                let color = if is_off {
                    self.color("onSurface").alpha(0.12)
                } else {
                    color
                };
                mods.push(flat(color, &shape));
            }
            let line = self.tint(view, "strokeColor");
            let wide = number(view, "strokeWidth").map(dp);
            let wide = wide.unwrap_or(if variant == "outlined" { 1.0 } else { 0.0 });
            if wide > 0.0 {
                let color = line.unwrap_or_else(|| self.color("outline"));
                mods.push(Mod::Border(wide, Paint::Flat(color), shape));
            }
            self.touch_mods(on, view, &mut mods);
        }
        let icon = view.part("icon").filter(|icon| !icon.is_nothing());
        let sides = if variant == "text" { 12.0 } else { 24.0 };
        let mut padding = Self::padding(view);
        if view.part("paddingStart").is_none() {
            padding = [if icon.is_some() { 16.0 } else { sides }, 0.0, sides, 0.0];
        }
        mods.push(Mod::Padding(padding));
        let mut inside = Vec::new();
        if let Some(icon) = icon {
            let ink = self.tint(view, "textColor").unwrap_or(ink);
            let tint = self.tint(view, "iconTint").unwrap_or(ink);
            let size = number(view, "iconSize")
                .map(dp)
                .filter(|size| *size > 0.0)
                .unwrap_or(18.0);
            inside.push(self.icon(&icon, size, Some(tint)));
        }
        let text = view.part("text").unwrap_or(Val::Null);
        let html = self.html(&text);
        if !html.is_empty() {
            let mut css = self.letters_css(view, 14.0, Some(ink));
            if view.part("typeface").is_none() && view.part("textStyle").is_none() {
                css.push_str("font-weight:500;");
            }
            if !is_new && view.part("isAllCaps").is_none() {
                css.push_str("text-transform:uppercase;letter-spacing:.09em;");
            }
            css.push_str("text-align:center;");
            let most = number(view, "maxLines").map(|n| n as i64);
            let most = if flag(view, "isSingleLine") == Some(true) {
                Some(1)
            } else {
                most
            };
            inside.push(words(html, css, most, true));
        }
        let along = Self::words_place(view).1;
        let is_open = view.part("gravity").is_none();
        let gap = number(view, "iconPadding").map_or(8.0, dp);
        let line = Line {
            gap: if inside.len() > 1 { gap } else { 0.0 },
            along: if is_open { "center" } else { along },
            across: "center",
            ..Line::new(false)
        };
        Ui::new(Kind::Line(line), mods, inside)
    }

    fn fab_ui(&mut self, on: &Val, view: &Val, mut mods: Vec<Mod>) -> Ui {
        let back = self.color("primaryContainer");
        let back = self.tint(view, "backgroundTintList").unwrap_or(back);
        let ink = self.color("onPrimaryContainer");
        let ink = self
            .tint(view, "imageTintList")
            .or(self.tint(view, "iconTint"))
            .unwrap_or(ink);
        let shape = round(16.0);
        mods.push(Mod::AtLeast(Some(56.0), Some(56.0)));
        mods.push(Mod::Shadow(6.0, shape.clone(), None));
        mods.push(flat(back, &shape));
        self.touch_mods(on, view, &mut mods);
        let mut inside = Vec::new();
        let from = view
            .part("drawable")
            .or(view.part("icon"))
            .filter(|from| !from.is_nothing());
        if let Some(from) = from {
            inside.push(self.icon(&from, 24.0, Some(ink)));
        }
        let text = view.part("text").unwrap_or(Val::Null);
        let html = self.html(&text);
        if !html.is_empty() {
            mods.push(Mod::Padding([16.0, 0.0, 20.0, 0.0]));
            let css = self.letters_css(view, 14.0, Some(ink)) + "font-weight:500;";
            inside.push(words(html, css, Some(1), false));
        }
        let line = Line {
            gap: 12.0,
            along: "center",
            across: "center",
            ..Line::new(false)
        };
        Ui::new(Kind::Line(line), mods, inside)
    }

    fn chip_ui(&mut self, on: &Val, view: &Val, mut mods: Vec<Mod>) -> Ui {
        let is_on = flag(view, "isChecked").unwrap_or(false);
        let shape = round(number(view, "chipCornerRadius").map_or(8.0, dp));
        let back = self.tint(view, "chipBackgroundColor");
        let back = back.or_else(|| is_on.then(|| self.color("secondaryContainer")));
        mods.push(Mod::Height(32.0, false));
        if let Some(back) = back {
            mods.push(flat(back, &shape));
        }
        let line = self.color("outline");
        let line = self.tint(view, "chipStrokeColor").unwrap_or(line);
        let wide = number(view, "chipStrokeWidth").map_or(if is_on { 0.0 } else { 1.0 }, dp);
        if wide > 0.0 {
            mods.push(Mod::Border(wide, Paint::Flat(line), shape));
        }
        mods.push(click(touch("click", vec![("view", on.clone())])));
        mods.push(Mod::Padding([16.0, 0.0, 16.0, 0.0]));
        let ink = self.color(if is_on {
            "onSecondaryContainer"
        } else {
            "onSurfaceVariant"
        });
        let mut inside = Vec::new();
        if let Some(icon) = view.part("chipIcon").filter(|icon| !icon.is_nothing()) {
            inside.push(self.icon(&icon, 18.0, None));
        }
        let text = view.part("text").unwrap_or(Val::Null);
        let html = self.html(&text);
        let css = self.letters_css(view, 14.0, Some(ink)) + "font-weight:500;";
        inside.push(words(html, css, Some(1), true));
        Ui::row(mods, 8.0, inside)
    }

    fn card_ui(&mut self, on: &Val, view: &Val, mut mods: Vec<Mod>) -> Result<Ui, Leave> {
        let is_new = self.is_new_material();
        let shape = round(number(view, "radius").map_or(if is_new { 12.0 } else { 4.0 }, dp));
        let is_outlined = text_of(view, "variant") == "outlined";
        let name = if is_new && !is_outlined {
            "surfaceContainerHighest"
        } else {
            "surface"
        };
        let back = self.color(name);
        let own = self.tint(view, "cardBackgroundColor");
        let own = own.or_else(|| {
            let back = view.part("background").filter(|back| !back.is_nothing())?;
            color_for(self, &back, States::default())
        });
        let high = number(view, "cardElevation").or(number(view, "elevation"));
        let high = high.map_or(if is_new { 0.0 } else { 2.0 }, dp);
        if high > 0.0 {
            mods.push(Mod::Shadow(high, shape.clone(), None));
        }
        mods.push(Mod::Clip(shape.clone()));
        mods.push(flat(own.unwrap_or(back), &shape));
        let wide = number(view, "strokeWidth").map_or(if is_outlined { 1.0 } else { 0.0 }, dp);
        if wide > 0.0 {
            let line = self.color("outlineVariant");
            let line = self.tint(view, "strokeColor").unwrap_or(line);
            mods.push(Mod::Border(wide, Paint::Flat(line), shape));
        }
        self.touch_mods(on, view, &mut mods);
        let padding = Self::padding(view);
        if padding.iter().any(|one| *one > 0.0) {
            mods.push(Mod::Padding(padding));
        }
        let inside = self.all(view, In::Stack)?;
        Ok(Ui::stack(mods, inside))
    }

    /// A check box, a radio button or a switch, with the words beside it.
    fn choice_ui(&mut self, on: &Val, view: &Val, mods: Vec<Mod>, kind: &str) -> Ui {
        let is_on = flag(view, "isChecked").unwrap_or(false);
        let what = touch("click", vec![("view", on.clone())]);
        let mut all = vec![("enabled", Val::Bool(flag(view, "isEnabled") != Some(false)))];
        let name = match kind {
            "RadioButton" => {
                all.push(("selected", Val::Bool(is_on)));
                all.push(("onClick", what.clone()));
                "RadioButton"
            }
            _ => {
                all.push(("checked", Val::Bool(is_on)));
                all.push(("onCheckedChange", what.clone()));
                if kind == "Switch" {
                    "Switch"
                } else {
                    "Checkbox"
                }
            }
        };
        let states = States {
            checked: is_on,
            ..States::default()
        };
        let kinds = [
            ("trackTintList", "checkedTrackColor", "uncheckedTrackColor"),
            ("thumbTintList", "checkedThumbColor", "uncheckedThumbColor"),
            ("trackDecorationTintList", "", "uncheckedBorderColor"),
            ("buttonTintList", "checkedColor", "uncheckedColor"),
        ];
        let mut colors = Vec::new();
        for (from, checked, open) in kinds {
            let color = view
                .part(from)
                .and_then(|from| color_for(self, &from, states));
            if let Some(color) = color {
                colors.push((if is_on { checked } else { open }, Val::Color(color)));
            }
        }
        all.push(("colors", Val::thing("Colors", colors)));
        let mut parts = self.material_part(name, all);
        let has_words = view
            .part("text")
            .is_some_and(|text| !text.shown().is_empty());
        if has_words {
            let mut label = self.text_ui(
                view,
                vec![Mod::Weight(1.0, kind == "Switch"), click(what)],
                14.0,
                None,
            );
            label.kind = match label.kind {
                Kind::Stack(..) => Kind::Stack("center", "start"),
                other => other,
            };
            if kind == "Switch" {
                parts.insert(0, label);
            } else {
                parts.push(label);
            }
        }
        Ui::row(mods, if kind == "Switch" { 16.0 } else { 4.0 }, parts)
    }

    fn spinner_ui(&mut self, on: &Val, view: &Val, mut mods: Vec<Mod>) -> Result<Ui, Leave> {
        let adapter = view.part("adapter").unwrap_or(Val::Null);
        let items = adapter
            .part("items")
            .and_then(|all| all.items())
            .unwrap_or_default();
        let at = number(view, "selection").unwrap_or(0.0).max(0.0) as usize;
        let now = items
            .get(at)
            .map(|item| self.words_of(item))
            .unwrap_or_default();
        mods.push(click(touch("spinner", vec![("list", on.clone())])));
        mods.push(Mod::Padding([8.0, 8.0, 8.0, 8.0]));
        let color = self.color("onSurface").css();
        let label = words(
            escape(&now),
            format!("font-size:16px;color:{color};"),
            Some(1),
            true,
        );
        let sign = words(
            "▾".to_owned(),
            format!("font-size:16px;color:{color};"),
            Some(1),
            false,
        );
        Ok(Ui::row(
            mods,
            8.0,
            vec![Ui::stack(vec![Mod::Weight(1.0, true)], vec![label]), sign],
        ))
    }

    fn list_ui(&mut self, on: &Val, view: &Val, mut mods: Vec<Mod>) -> Result<Ui, Leave> {
        let manager = view.part("layoutManager").unwrap_or(Val::Null);
        let columns = number(&manager, "spanCount")
            .or(number(view, "spanCount"))
            .unwrap_or(1.0)
            .max(1.0);
        let is_across = number(&manager, "orientation") == Some(0.0)
            || number(view, "orientation") == Some(0.0);
        let is_pages = flag(view, "pages") == Some(true);
        let rows = self.rows(on)?;
        let mut inside = Vec::new();
        for row in rows {
            let around = if is_pages {
                In::Stack
            } else if is_across {
                In::Across
            } else {
                In::Down
            };
            inside.extend(self.view_ui(&row, around, false)?);
        }
        if is_pages {
            return Ok(Ui::stack(mods, inside));
        }
        // Before the padding, so that the rows go under it.
        let at = mods
            .iter()
            .rposition(|one| matches!(one, Mod::Padding(_)))
            .unwrap_or(mods.len());
        mods.insert(at, Mod::Scroll(!is_across));
        if columns > 1.0 && !is_across {
            return Ok(Ui::new(
                Kind::Grid(format!("repeat({columns},1fr)"), 0.0, 0.0),
                mods,
                inside,
            ));
        }
        let gap = number(view, "dividerHeight").map_or(0.0, dp);
        Ok(if is_across {
            Ui::row(mods, gap, inside)
        } else {
            Ui::column(mods, gap, inside)
        })
    }

    // ---- bars ----

    fn items(menu: &Val) -> Vec<Val> {
        let all = menu
            .part("items")
            .and_then(|all| all.items())
            .unwrap_or_default();
        all.into_iter()
            .filter(|one| flag(one, "isVisible") != Some(false))
            .collect()
    }

    fn toolbar_ui(&mut self, on: &Val, view: &Val, mut mods: Vec<Mod>) -> Result<Ui, Leave> {
        self.back_mods(on, view, &mut mods);
        mods.push(Mod::AtLeast(None, Some(56.0)));
        mods.push(Mod::Padding([4.0, 0.0, 4.0, 0.0]));
        let ink = self.color("onSurface");
        let ink = self.tint(view, "titleTextColor").unwrap_or(ink);
        let mut parts = Vec::new();
        let round_icon = |run: &mut Self, from: &Val, what: Option<Val>| {
            let icon = run.icon(from, 24.0, Some(ink));
            let mut mods = vec![Mod::Width(48.0, false), Mod::Height(48.0, false)];
            mods.extend(what.map(click));
            Ui::centered(mods, vec![icon])
        };
        if let Some(icon) = view
            .part("navigationIcon")
            .filter(|icon| !icon.is_nothing())
        {
            let what = view
                .part("onNavigationClick")
                .map(|_| touch("back", vec![("view", on.clone())]));
            parts.push(round_icon(self, &icon, what));
        }
        let mut names = Vec::new();
        for (part, size) in [("title", 22.0), ("subtitle", 14.0)] {
            let text = view
                .part(part)
                .map(|text| self.words_of(&text))
                .unwrap_or_default();
            if !text.is_empty() {
                let css = format!("font-size:{size}px;color:{};", ink.css());
                names.push(words(escape(&text), css, Some(1), true));
            }
        }
        let mut middle = Ui::column(
            vec![Mod::Weight(1.0, true), Mod::Padding([12.0, 0.0, 0.0, 0.0])],
            0.0,
            names,
        );
        middle.children.extend(self.all(view, In::Down)?);
        parts.push(middle);
        let menu = view.part("menu").unwrap_or(Val::Null);
        for item in Self::items(&menu) {
            let what = touch("menu", vec![("view", on.clone()), ("item", item.clone())]);
            if let Some(icon) = item.part("icon").filter(|icon| !icon.is_nothing()) {
                parts.push(round_icon(self, &icon, Some(what)));
            }
        }
        Ok(Ui::row(mods, 0.0, parts))
    }

    /// The bar at the bottom with the pages of the app.
    fn bar_ui(&mut self, on: &Val, view: &Val, mut mods: Vec<Mod>) -> Ui {
        let back = self.color("surfaceContainer");
        let own = view
            .part("background")
            .and_then(|back| color_for(self, &back, States::default()));
        mods.push(flat(own.unwrap_or(back), &RECT));
        mods.push(Mod::AtLeast(None, Some(80.0)));
        let menu = view.part("menu").unwrap_or(Val::Null);
        let all = Self::items(&menu);
        let now = view.part("selectedItemId");
        let mut parts = Vec::new();
        for (at, item) in all.iter().enumerate() {
            let is_on = match (&now, item.part("itemId")) {
                (Some(now), Some(id)) => now.same(&id),
                _ => at == 0,
            };
            let states = States {
                checked: is_on,
                selected: is_on,
                off: false,
            };
            let ink = self.color(if is_on {
                "onSecondaryContainer"
            } else {
                "onSurfaceVariant"
            });
            let own = view
                .part("itemIconTint")
                .and_then(|tint| color_for(self, &tint, states));
            let ink = own.unwrap_or(ink);
            let mut pill = vec![
                Mod::Width(64.0, false),
                Mod::Height(32.0, false),
                Mod::Moves,
            ];
            if is_on {
                let color = self.color("secondaryContainer");
                pill.push(flat(color, &CIRCLE));
            }
            let icon = item
                .part("icon")
                .map(|icon| self.icon(&icon, 24.0, Some(ink)));
            let title = item
                .part("title")
                .map(|title| self.words_of(&title))
                .unwrap_or_default();
            let text = self.color(if is_on {
                "onSurface"
            } else {
                "onSurfaceVariant"
            });
            let own = view
                .part("itemTextColor")
                .and_then(|tint| color_for(self, &tint, states));
            let css = format!(
                "font-size:12px;font-weight:500;color:{};",
                own.unwrap_or(text).css()
            );
            let what = touch("bar", vec![("list", on.clone()), ("item", item.clone())]);
            let line = Line {
                along: "center",
                across: "center",
                gap: 4.0,
                ..Line::new(true)
            };
            let inside = vec![
                Ui::centered(pill, icon.into_iter().collect()),
                words(escape(&title), css, Some(1), true),
            ];
            parts.push(Ui::new(
                Kind::Line(line),
                vec![Mod::Weight(1.0, true), Mod::FillHeight(1.0), click(what)],
                inside,
            ));
        }
        Ui::row(mods, 0.0, parts)
    }

    fn tabs_ui(&mut self, on: &Val, view: &Val, mut mods: Vec<Mod>) -> Ui {
        self.back_mods(on, view, &mut mods);
        let now = number(view, "selection").unwrap_or(0.0) as i64;
        let mut parts = Vec::new();
        for (at, tab) in children(view).iter().enumerate() {
            let is_on = at as i64 == now;
            let ink = self.color(if is_on { "primary" } else { "onSurfaceVariant" });
            let own = self.tint(
                view,
                if is_on {
                    "tabSelectedTextColor"
                } else {
                    "tabTextColor"
                },
            );
            let ink = own.unwrap_or(ink);
            let mut inside = Vec::new();
            if let Some(icon) = tab.part("icon").filter(|icon| !icon.is_nothing()) {
                inside.push(self.icon(&icon, 24.0, Some(ink)));
            }
            let title = ["title", "text"].iter().find_map(|name| tab.part(name));
            let title = title.map(|title| self.words_of(&title)).unwrap_or_default();
            if !title.is_empty() {
                let css = format!("font-size:14px;font-weight:500;color:{};", ink.css());
                inside.push(words(escape(&title), css, Some(1), true));
            }
            let mut around = vec![Mod::Weight(1.0, true), Mod::Height(48.0, false)];
            let what = touch("tab", vec![("list", on.clone()), ("item", tab.clone())]);
            around.push(click(what));
            let mut both = vec![Ui::column(
                vec![Mod::Align(Some("center"), Some("center"))],
                2.0,
                inside,
            )];
            if is_on {
                let line = self.color("primary");
                let line = self.tint(view, "tabIndicatorColor").unwrap_or(line);
                both.push(Ui::space(vec![
                    Mod::Align(Some("end"), Some("center")),
                    Mod::FillWidth(1.0),
                    Mod::Height(2.0, false),
                    flat(line, &RECT),
                    Mod::Moves,
                ]));
            }
            parts.push(Ui::stack(around, both));
        }
        Ui::row(mods, 0.0, parts)
    }

    // ---- dialogs ----

    /// A dialog: how it stands on the screen, and what is in it.
    pub(crate) fn dialog_page(
        &mut self,
        on: &Val,
    ) -> Result<Option<(&'static str, Vec<Ui>)>, Leave> {
        let Some(dialog) = dialog_of(on) else {
            return Ok(None);
        };
        self.know_theme();
        let is_sheet = text_of(&dialog, "look") == "sheet";
        let content = dialog
            .part("content")
            .filter(|content| view_of(content).is_some());
        let back = self.color(if is_sheet {
            "surfaceContainerLow"
        } else {
            "surfaceContainerHigh"
        });
        let own = dialog.part("background").filter(|own| !own.is_nothing());
        let own = own.map(|own| self.look_behind(&own, States::default(), 0));
        let title = dialog
            .part("title")
            .map(|title| self.html(&title))
            .unwrap_or_default();
        let message = dialog
            .part("message")
            .map(|text| self.html(&text))
            .unwrap_or_default();
        let (on_surface, grey) = (
            self.color("onSurface").css(),
            self.color("onSurfaceVariant").css(),
        );
        let mut parts = Vec::new();
        let sides = |top: f64, bottom: f64| Mod::Padding([24.0, top, 24.0, bottom]);
        let head = dialog.part("head").filter(|head| !head.is_nothing());
        if let Some(head) = &head {
            parts.extend(self.view_ui(head, In::Down, false)?);
        } else if !title.is_empty() {
            let css = format!("font-size:24px;line-height:32px;color:{on_surface};");
            parts.push(Ui::stack(
                vec![sides(24.0, 0.0)],
                vec![words(title.clone(), css, None, false)],
            ));
        }
        if !message.is_empty() {
            let css = format!("font-size:14px;line-height:20px;color:{grey};");
            let top = match (&head, title.is_empty()) {
                (Some(_), _) => 8.0,
                (None, true) => 24.0,
                (None, false) => 16.0,
            };
            let own = match dialog.part("words") {
                Some(own) => self.view_ui(&own, In::Down, false)?,
                None => Some(words(message, css, None, false)),
            };
            parts.push(Ui::stack(vec![sides(top, 0.0)], own.into_iter().collect()));
        }
        // A view that is the whole dialog brings its own look.
        let is_bare = parts.is_empty() && content.is_some() && buttons(&dialog).is_empty();
        if let Some(content) = &content {
            parts.extend(self.view_ui(content, In::Down, false)?);
        }
        self.dialog_items(on, &dialog, &mut parts)?;
        let mut row = vec![Ui::space(vec![Mod::Weight(1.0, true)])];
        for (text, work, which) in buttons(&dialog) {
            let what = vec![
                ("dialog", on.clone()),
                ("work", work),
                ("number", Val::Int(which)),
            ];
            // The app has asked for this button, and may have painted it.
            if let Some(own) = dialog.part(&format!("button {which}")) {
                super::set(&own, "touch", touch("button", what));
                continue;
            }
            let html = self.html(&text);
            let color = self.color("primary");
            let mods = vec![
                Mod::Height(40.0, false),
                Mod::Clip(CIRCLE),
                click(touch("button", what)),
                Mod::Padding([12.0, 0.0, 12.0, 0.0]),
            ];
            let css = format!("font-size:14px;font-weight:500;color:{};", color.css());
            let button = Ui::centered(mods, vec![words(html, css, Some(1), false)]);
            // The third one stands at the other side.
            if which == -3 {
                row.insert(0, button);
            } else {
                row.push(button);
            }
        }
        if let Some(bar) = dialog.part("bar") {
            parts.extend(self.view_ui(&bar, In::Down, false)?);
        } else if row.len() > 1 {
            row.sort_by_key(|_| 0);
            parts.push(Ui::row(
                vec![Mod::FillWidth(1.0), sides(24.0, 24.0)],
                8.0,
                row,
            ));
        }
        let shape = if is_sheet {
            Shape::Round([
                super::super::modifier::Corner::Dp(28.0),
                super::super::modifier::Corner::Dp(28.0),
                super::super::modifier::Corner::Dp(0.0),
                super::super::modifier::Corner::Dp(0.0),
            ])
        } else {
            round(28.0)
        };
        let mut mods = vec![Mod::FillWidth(1.0)];
        if !is_sheet {
            mods.push(Mod::AtMost(Some(560.0), None));
        }
        mods.push(Mod::Clip(shape.clone()));
        let is_painted = content
            .as_ref()
            .and_then(view_of)
            .is_some_and(|view| view.part("background").is_some());
        let has_own = own.is_some();
        match own {
            Some(mut look) => {
                if let Some(shape) = look.shape {
                    mods.pop();
                    mods.push(Mod::Clip(shape));
                }
                // The room beside it lies outside of what is cut off.
                if matches!(look.mods.first(), Some(Mod::Padding(_))) {
                    mods.insert(mods.len() - 1, look.mods.remove(0));
                }
                mods.extend(look.mods);
            }
            None if is_bare && is_painted => {}
            None => mods.push(flat(back, &shape)),
        }
        mods.push(Mod::Scroll(true));
        let gravity = number(&dialog, "gravity").map_or(0, |n| n as i64);
        let is_low = places(gravity).0 == Some("end");
        let look = match (is_sheet, has_own, is_low) {
            (true, ..) => "sheet",
            (_, true, true) => "dialog own low",
            (_, true, false) => "dialog own",
            (_, false, true) => "dialog low",
            _ => "dialog",
        };
        Ok(Some((look, vec![Ui::column(mods, 0.0, parts)])))
    }

    fn dialog_items(&mut self, on: &Val, dialog: &Val, parts: &mut Vec<Ui>) -> Result<(), Leave> {
        let choice = text_of(dialog, "choice");
        let color = self.color("onSurface").css();
        let css = format!("font-size:16px;color:{color};");
        let items = dialog
            .part("items")
            .and_then(|all| all.items())
            .unwrap_or_default();
        for (at, item) in items.iter().enumerate() {
            let what = vec![("dialog", on.clone()), ("number", Val::Int(at as i64))];
            let what = touch("item", what);
            let mut inside = Vec::new();
            let chosen = dialog.part("chosen");
            if choice == "setSingleChoiceItems" {
                let is_on = chosen.and_then(|one| one.int()) == Some(at as i64);
                let all = vec![("selected", Val::Bool(is_on)), ("onClick", what.clone())];
                inside.extend(self.material_part("RadioButton", all));
            } else if choice == "setMultiChoiceItems" {
                let is_on = chosen.and_then(|all| all.items()?.get(at).cloned());
                let is_on = Val::Bool(is_on.is_some_and(|one| one.is_true()));
                let all = vec![("checked", is_on), ("onCheckedChange", what.clone())];
                inside.extend(self.material_part("Checkbox", all));
            }
            let html = self.html(item);
            inside.push(words(html, css.clone(), None, false));
            let mods = vec![
                Mod::FillWidth(1.0),
                Mod::AtLeast(None, Some(48.0)),
                click(what),
                Mod::Padding([24.0, 0.0, 24.0, 0.0]),
            ];
            parts.push(Ui::row(mods, 8.0, inside));
        }
        let menu = dialog.part("menu").unwrap_or(Val::Null);
        for item in Self::items(&menu) {
            let title = item.part("title").unwrap_or(Val::Null);
            let html = self.html(&title);
            let what = touch("menu", vec![("dialog", on.clone()), ("item", item)]);
            let mods = vec![
                Mod::FillWidth(1.0),
                Mod::AtLeast(None, Some(48.0)),
                click(what),
                Mod::Padding([24.0, 0.0, 24.0, 0.0]),
            ];
            parts.push(Ui::row(
                mods,
                8.0,
                vec![words(html, css.clone(), Some(1), true)],
            ));
        }
        Ok(())
    }

    // ---- touches ----

    /// Something of a view was touched. `told`: what the page says with it.
    pub(crate) fn touched(&mut self, what: &Val, told: &Args) -> Result<(), Leave> {
        let part = |name: &str| what.part(name).unwrap_or(Val::Null);
        let on = part("view");
        let kind = part("what").shown().to_string();
        if matches!(&*kind, "row" | "bar" | "tab" | "spinner") {
            return self.part_touched(what);
        }
        if on.is_nothing() {
            return self.dialog_touched(what);
        }
        let Some(view) = view_of(&on) else {
            return Ok(());
        };
        match &*kind {
            "click" => {
                if super::is_kind(&super::kind(&view), "Checkable") {
                    let is_choice = super::kind(&view) == "RadioButton";
                    let now = is_choice || !flag(&view, "isChecked").unwrap_or(false);
                    if super::kind(&view) != "Chip" || flag(&view, "isCheckable") != Some(false) {
                        self.view_set(&on, "isChecked", Val::Bool(now))?;
                    }
                }
                if let Some(who) = view.part("onClick") {
                    self.tell(&who, "onClick", Args::of(vec![on.clone()]))?;
                }
                if let Some(name) = view.part("onClickName") {
                    if let Some(screen) = self.views.screen.clone() {
                        self.tell(&screen, &name.shown(), Args::of(vec![on]))?;
                    }
                }
            }
            "long" => {
                if let Some(who) = view.part("onLongClick") {
                    self.tell(&who, "onLongClick", Args::of(vec![on]))?;
                }
            }
            "text" => {
                let text = told.first();
                super::set(&view, "text", text.clone());
                let zero = || Val::Int(0);
                let long = Val::Int(text.shown().chars().count() as i64);
                if let Some(who) = view.part("onTextChanged") {
                    let args = Args::of(vec![text.clone(), zero(), zero(), long.clone()]);
                    self.tell(&who, "onTextChanged", args)?;
                }
                if let Some(who) = view.part("afterTextChanged") {
                    if matches!(who, Val::Object(_)) {
                        let args = Args::of(vec![text.clone(), zero(), zero(), long]);
                        self.tell(&who, "onTextChanged", args)?;
                    }
                    self.tell(&who, "afterTextChanged", Args::of(vec![text]))?;
                }
            }
            "seek" => {
                let number = |value: Val| value.float().unwrap_or(0.0);
                let (from, to) = (number(part("from")), number(part("to")));
                let now = from + (to - from) * told.first().float().unwrap_or(0.0);
                let is_whole = view.part("onSeekBarChange").is_some()
                    || text_of(&view, "is a view") == "SeekBar";
                let now = if is_whole {
                    Val::Int(now.round() as i64)
                } else {
                    Val::Float(now)
                };
                super::set(&view, "progress", now.clone());
                for (name, function) in [
                    ("onSeekBarChange", "onProgressChanged"),
                    ("onChange", "onValueChange"),
                ] {
                    if let Some(who) = view.part(name) {
                        let args = Args::of(vec![on.clone(), now.clone(), Val::Bool(true)]);
                        self.tell(&who, function, args)?;
                        if name == "onSeekBarChange" {
                            self.tell(&who, "onStopTrackingTouch", Args::of(vec![on.clone()]))?;
                        }
                    }
                }
            }
            "done" => {
                if let Some(who) = view.part("onEditorAction") {
                    self.tell(
                        &who,
                        "onEditorAction",
                        Args::of(vec![
                            on,
                            Val::Lib("EditorInfo.IME_ACTION_DONE".into()),
                            Val::Null,
                        ]),
                    )?;
                }
            }
            "back" => {
                if let Some(who) = view.part("onNavigationClick") {
                    self.tell(&who, "onClick", Args::of(vec![on]))?;
                }
            }
            "menu" => self.menu_touched(&view, &part("item"))?,
            _ => {}
        }
        Ok(())
    }
}

/// The buttons of a dialog: their words, what they do, and which ones they are.
pub(super) fn buttons(dialog: &Val) -> Vec<(Val, Val, i64)> {
    let all = dialog
        .part("buttons")
        .and_then(|all| all.items())
        .unwrap_or_default();
    let one = |one: &Val| {
        let one = one.items()?;
        Some((
            one.first()?.clone(),
            one.get(1)?.clone(),
            one.get(2)?.int()?,
        ))
    };
    let mut all: Vec<_> = all.iter().filter_map(one).collect();
    // The one that says yes comes last.
    all.sort_by_key(|(.., which)| *which);
    all
}

/// How a sheet stands that comes up from below. `false`: it is hidden.
fn sheet_mods(behavior: &Val, mods: &mut Vec<Mod>) -> bool {
    let state = number(behavior, "state").unwrap_or(4.0);
    if state == 5.0 {
        return false;
    }
    mods.retain(|one| !matches!(one, Mod::Align(..)));
    mods.insert(0, Mod::Align(Some("end"), Some("start")));
    mods.insert(1, Mod::Appears);
    if let Some(most) = number(behavior, "maxHeight").filter(|most| *most > 0.0) {
        mods.push(Mod::AtMost(None, Some(dp(most))));
    }
    let peek = number(behavior, "peekHeight").unwrap_or(-1.0);
    if state == 4.0 && peek > 0.0 {
        mods.push(Mod::AtMost(None, Some(dp(peek))));
    }
    if state == 4.0 && peek == 0.0 {
        return false;
    }
    true
}

/// Turned, moved, larger, smaller or faint.
fn turned(view: &Val, mods: &mut Vec<Mod>) {
    let of = |name: &str, or: f64| number(view, name).unwrap_or(or);
    let (x, y) = (dp(of("translationX", 0.0)), dp(of("translationY", 0.0)));
    if x != 0.0 || y != 0.0 {
        mods.push(Mod::Offset(x, y));
    }
    let (x, y) = (of("scaleX", 1.0), of("scaleY", 1.0));
    if x != 1.0 || y != 1.0 {
        mods.push(Mod::Scale(x, y));
    }
    if of("rotation", 0.0) != 0.0 {
        mods.push(Mod::Rotate(of("rotation", 0.0)));
    }
    let alpha = of("alpha", 1.0);
    if alpha < 1.0 {
        mods.push(Mod::Alpha(alpha.max(0.0)));
    }
    let _ = DENSITY;
}
