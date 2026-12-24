//! `Modifier.padding(16.dp).background(…)`

use std::rc::Rc;

use super::super::color::Color;
use super::super::modifier::{Mod, Paint, Shape, Tell, RECT};
use super::super::run::{Leave, Run};
use super::super::scope::Scope;
use super::super::value::{Args, Val};
use super::paint::{paint_of, shape_of};

/// The four sides of a `PaddingValues`.
pub fn sides_of(value: &Val) -> [f64; 4] {
    ["start", "top", "end", "bottom"].map(|side| {
        let part = value.part(side).and_then(|part| part.float());
        part.filter(|n| n.is_finite()).unwrap_or(0.0)
    })
}

/// `padding(8.dp)`, `padding(horizontal = 8.dp)`, `padding(1.dp, 2.dp, 3.dp, 4.dp)`
pub fn sides(args: &Args) -> [f64; 4] {
    if args.len() == 1 && args.all[0].0.is_none() {
        let all = args.first();
        return match all.float() {
            Some(all) => [all; 4],
            None => sides_of(&all),
        };
    }
    let named = |name: &str| {
        let found = args
            .all
            .iter()
            .find(|(known, _)| known.as_deref() == Some(name));
        found.and_then(|(_, value)| value.float())
    };
    if let Some(all) = named("all") {
        return [all; 4];
    }
    if let Some((_, values)) = args
        .all
        .iter()
        .find(|(name, _)| name.as_deref() == Some("paddingValues"))
    {
        return sides_of(values);
    }
    let plain: Vec<f64> = args
        .all
        .iter()
        .filter(|(name, _)| name.is_none())
        .filter_map(|(_, value)| value.float())
        .collect();
    let has_two = named("horizontal").is_some() || named("vertical").is_some();
    if has_two || (plain.len() == 2 && args.len() == 2) {
        let across = named("horizontal")
            .or(plain.first().copied())
            .unwrap_or(0.0);
        let down = named("vertical")
            .or(plain
                .get(usize::from(named("horizontal").is_none()))
                .copied())
            .unwrap_or(0.0);
        return [across, down, across, down];
    }
    let side = |name: &str, other: &str, place: usize| {
        named(name)
            .or(named(other))
            .or(plain.get(place).copied())
            .unwrap_or(0.0)
    };
    [
        side("start", "left", 0),
        side("top", "top", 1),
        side("end", "right", 2),
        side("bottom", "bottom", 3),
    ]
}

/// `Alignment.CenterStart` as down and across. `None`: it says nothing about that way.
pub fn places(value: &Val) -> (Option<&'static str>, Option<&'static str>) {
    match value.word() {
        "TopStart" => (Some("start"), Some("start")),
        "TopCenter" => (Some("start"), Some("center")),
        "TopEnd" => (Some("start"), Some("end")),
        "CenterStart" => (Some("center"), Some("start")),
        "Center" => (Some("center"), Some("center")),
        "CenterEnd" => (Some("center"), Some("end")),
        "BottomStart" => (Some("end"), Some("start")),
        "BottomCenter" => (Some("end"), Some("center")),
        "BottomEnd" => (Some("end"), Some("end")),
        "Top" => (Some("start"), None),
        "CenterVertically" => (Some("center"), None),
        "Bottom" => (Some("end"), None),
        "Start" => (None, Some("start")),
        "CenterHorizontally" => (None, Some("center")),
        "End" => (None, Some("end")),
        _ => (None, None),
    }
}

impl Run {
    pub(super) fn modify(
        &mut self,
        before: &Rc<Vec<Mod>>,
        name: &str,
        args: &Args,
        _scope: &Rc<Scope>,
    ) -> Result<Option<Val>, Leave> {
        let first = args.first();
        let n = first.float().filter(|n| !n.is_nan());
        let work = args.last();
        let new: Vec<Mod> = match name {
            "then" => match &first {
                Val::Modifier(more) => more.to_vec(),
                _ => Vec::new(),
            },
            "composed" => {
                let empty = Val::modifier(Vec::new());
                match self.call_on(&work, Some(empty), Args::default())? {
                    Val::Modifier(more) => more.to_vec(),
                    _ => Vec::new(),
                }
            }
            "padding" | "absolutePadding" => vec![Mod::Padding(sides(args))],
            "paddingFromBaseline" => {
                // From the lowest line of the letters to their top is about this much.
                let given = args.named("top bottom");
                let top = given.float("top").map_or(0.0, |top| (top - 16.0).max(0.0));
                let bottom = given
                    .float("bottom")
                    .map_or(0.0, |end| (end - 4.0).max(0.0));
                vec![Mod::Padding([0.0, top, 0.0, bottom])]
            }
            "size" | "requiredSize" => {
                let hard = name == "requiredSize";
                let given = args.named("width height");
                let (w, h) = match (&first, args.len()) {
                    (Val::Thing(_), _) => {
                        let part = |name: &str| first.part(name).and_then(|n| n.float());
                        (part("width"), part("height"))
                    }
                    (_, 1) => (n, n),
                    _ => (given.float("width"), given.float("height")),
                };
                let w = w.filter(|w| w.is_finite()).map(|w| Mod::Width(w, hard));
                let h = h.filter(|h| h.is_finite()).map(|h| Mod::Height(h, hard));
                w.into_iter().chain(h).collect()
            }
            "width" | "requiredWidth" | "height" | "requiredHeight" => {
                let hard = name.starts_with("required");
                let wide = name.to_lowercase().ends_with("width");
                match (n, first.word()) {
                    (Some(n), _) if n.is_finite() && wide => vec![Mod::Width(n, hard)],
                    (Some(n), _) if n.is_finite() => vec![Mod::Height(n, hard)],
                    (_, "Min") => vec![Mod::Intrinsic { wide, least: true }],
                    (_, "Max") => vec![Mod::Intrinsic { wide, least: false }],
                    _ => Vec::new(),
                }
            }
            "sizeIn" | "requiredSizeIn" | "defaultMinSize" | "widthIn" | "heightIn"
            | "requiredWidthIn" | "requiredHeightIn" => {
                let given = args.named(match name {
                    "widthIn" | "requiredWidthIn" => "minWidth maxWidth min max",
                    "heightIn" | "requiredHeightIn" => "minHeight maxHeight min max",
                    _ => "minWidth minHeight maxWidth maxHeight",
                });
                let is_height = name.ends_with("eightIn");
                let get = |name: &str, short: &str, fits: bool| {
                    let found = given.float(name).or(given.float(short).filter(|_| fits));
                    found.filter(|n| n.is_finite())
                };
                vec![
                    Mod::AtLeast(
                        get("minWidth", "min", !is_height),
                        get("minHeight", "min", is_height),
                    ),
                    Mod::AtMost(
                        get("maxWidth", "max", !is_height),
                        get("maxHeight", "max", is_height),
                    ),
                ]
            }
            "minimumInteractiveComponentSize" => vec![Mod::AtLeast(Some(48.0), Some(48.0))],
            "fillMaxWidth" => vec![Mod::FillWidth(n.unwrap_or(1.0))],
            "fillMaxHeight" => vec![Mod::FillHeight(n.unwrap_or(1.0))],
            "fillMaxSize" => {
                let part = n.unwrap_or(1.0);
                vec![Mod::FillWidth(part), Mod::FillHeight(part)]
            }
            "fillParentMaxSize" => {
                // Of the screen, also in a list that goes on forever.
                let (w, h) = self.ui.screen;
                vec![
                    Mod::Width(w, false),
                    Mod::Height(h * n.unwrap_or(1.0), false),
                ]
            }
            "fillParentMaxWidth" => vec![Mod::Width(self.ui.screen.0 * n.unwrap_or(1.0), false)],
            "fillParentMaxHeight" => vec![Mod::Height(self.ui.screen.1 * n.unwrap_or(1.0), false)],
            "wrapContentWidth" => {
                vec![Mod::WrapWidth(places(&first).1.unwrap_or("center"))]
            }
            "wrapContentHeight" => {
                vec![Mod::WrapHeight(places(&first).0.unwrap_or("center"))]
            }
            "wrapContentSize" => {
                let (down, across) = places(&first);
                vec![
                    Mod::WrapWidth(across.unwrap_or("center")),
                    Mod::WrapHeight(down.unwrap_or("center")),
                ]
            }
            "weight" => {
                vec![Mod::Weight(
                    n.unwrap_or(1.0),
                    args.named("weight fill").is("fill", true),
                )]
            }
            "align" => {
                let (down, across) = places(&first);
                vec![Mod::Align(down, across)]
            }
            "alignByBaseline" | "alignBy" => vec![Mod::Align(Some("baseline"), None)],
            "matchParentSize" => vec![Mod::MatchParent],
            "aspectRatio" => vec![Mod::Aspect(n.unwrap_or(1.0).max(0.01))],
            "offset" | "absoluteOffset" => {
                if work.is_function() {
                    let to = self.call_on(&work, Some(density()), Args::of(vec![density()]))?;
                    let part = |name: &str| to.part(name).and_then(|n| n.float()).unwrap_or(0.0);
                    let px = super::super::library::number::DENSITY;
                    vec![Mod::Offset(part("x") / px, part("y") / px)]
                } else {
                    let given = args.named("x y");
                    vec![Mod::Offset(
                        given.float("x").unwrap_or(0.0),
                        given.float("y").unwrap_or(0.0),
                    )]
                }
            }
            "background" => {
                let given = args.named("color shape alpha brush");
                let paint = paint_of(
                    &given
                        .get("color")
                        .or(given.get("brush"))
                        .cloned()
                        .unwrap_or(Val::Null),
                );
                let shape = given.get("shape").map_or(RECT, shape_of);
                let alpha = given.float("alpha").unwrap_or(1.0);
                match paint {
                    Some(paint) if !paint.is_nothing() => {
                        vec![Mod::Paint(paint.faded(alpha), shape)]
                    }
                    _ => Vec::new(),
                }
            }
            "border" => border(args),
            "maskClip" | "clip" => vec![Mod::Clip(shape_of(&first))],
            "clipToBounds" => vec![Mod::Clip(RECT)],
            "shadow" => {
                let given = args.named("elevation shape clip ambientColor spotColor");
                let shape = given.get("shape").map_or(RECT, shape_of);
                let color = match given.val("spotColor") {
                    Val::Color(color) => Some(color),
                    _ => None,
                };
                let elevation = given.float("elevation").unwrap_or(0.0);
                let mut all = vec![Mod::Shadow(elevation, shape.clone(), color)];
                if given.is("clip", elevation > 0.0) {
                    all.push(Mod::Clip(shape));
                }
                all
            }
            "alpha" => vec![Mod::Alpha(n.unwrap_or(1.0).clamp(0.0, 1.0))],
            "rotate" => vec![Mod::Rotate(n.unwrap_or(0.0))],
            "scale" => {
                let x = n.unwrap_or(1.0);
                vec![Mod::Scale(x, args.at(1).float().unwrap_or(x))]
            }
            "graphicsLayer" => self.layer(args)?,
            "blur" => vec![Mod::Blur(n.unwrap_or(0.0))],
            "zIndex" => vec![Mod::Order(n.unwrap_or(0.0))],
            "clickable" | "combinedClickable" | "selectable" | "toggleable" | "onClick" => {
                let given = args.named(match name {
                    "combinedClickable" => {
                        "enabled onClickLabel role onLongClickLabel onLongClick onDoubleClick \
                         interactionSource indication hapticFeedbackEnabled onClick"
                    }
                    "selectable" => "selected interactionSource indication enabled role onClick",
                    "toggleable" => "value interactionSource indication enabled role onValueChange",
                    _ => "enabled onClickLabel role interactionSource indication onClick",
                });
                let mut all = Vec::new();
                if given.is("enabled", true) {
                    if let Some(work) = given.get("onClick") {
                        all.push(Mod::On("click", work.clone(), Tell::Nothing));
                    }
                    if let Some(work) = given.get("onLongClick") {
                        all.push(Mod::On("contextmenu", work.clone(), Tell::Nothing));
                    }
                    if let Some(work) = given.get("onValueChange") {
                        let is_on = given.is("value", false);
                        all.push(Mod::On("click", work.clone(), Tell::Bool(!is_on)));
                    }
                }
                all
            }
            "pointerInput" => {
                let gestures = Val::thing(
                    "Gestures",
                    vec![("onTap", Val::Null), ("onLongPress", Val::Null)],
                );
                // It waits for a finger and never ends, so what it said until then counts.
                let _ = self.call_on(&work, Some(gestures.clone()), Args::default());
                let event = |name: &str, on: &'static str| {
                    let work = gestures.part(name).filter(Val::is_function)?;
                    Some(Mod::On(
                        on,
                        work,
                        Tell::Value(super::effect::offset(0.0, 0.0)),
                    ))
                };
                let tap = event("onTap", "click").into_iter();
                tap.chain(event("onLongPress", "contextmenu")).collect()
            }
            "nestedScroll" => {
                let work = args.named("connection dispatcher").val("connection");
                match work {
                    Val::Object(_) => vec![Mod::On("change", work, Tell::Pull)],
                    _ => Vec::new(),
                }
            }
            "verticalScroll" | "horizontalScroll" => vec![Mod::Scroll(name == "verticalScroll")],
            "drawBehind" => vec![Mod::Draw(work, true)],
            "drawWithContent" => vec![Mod::Draw(work, false)],
            "drawWithCache" => vec![Mod::Draw(Val::pair(work, Val::Null), false)],
            "animateContentSize" | "animateItem" | "animateItemPlacement" | "animateEnterExit" => {
                vec![Mod::Moves]
            }
            // The glass of the "haze" library, which most apps use for it.
            "hazeEffect" | "hazeChild" => {
                let style = args.named("state style block").val("style");
                let mut color = Color::NONE;
                let tints = style.part("tint").or_else(|| style.part("tints"));
                let tint = tints.map(|tint| match tint.items() {
                    Some(all) => all.first().cloned().unwrap_or(Val::Null),
                    None => tint,
                });
                if let Some(tint) = tint {
                    let inside = tint
                        .part("color")
                        .or_else(|| tint.part("0"))
                        .unwrap_or(tint);
                    if let Val::Color(tint) = inside {
                        color = tint;
                    }
                }
                let blur = style.part("blurRadius").and_then(|n| n.float());
                vec![Mod::Glass(blur.unwrap_or(20.0), color)]
            }
            "semantics" | "clearAndSetSemantics" => {
                let about = Val::thing("Semantics", vec![("contentDescription", Val::Null)]);
                let _ = self.call_on(&work, Some(about.clone()), Args::default());
                match about.part("contentDescription") {
                    Some(Val::Text(label)) => vec![Mod::Label(label.to_string())],
                    _ => Vec::new(),
                }
            }
            // They say something about the bars of the phone, which are not in the drawing, or
            // about fingers and keys. Those that nobody knows change nothing either.
            "windowInsetsPadding" => vec![Mod::Padding(sides_of(&args.first()))],
            "windowInsetsTopHeight" => vec![Mod::Height(sides_of(&args.first())[1], false)],
            "windowInsetsBottomHeight" => vec![Mod::Height(sides_of(&args.first())[3], false)],
            _ if NOTHING_TO_SEE.contains(&name) => Vec::new(),
            _ => return Ok(None),
        };
        if new.is_empty() {
            return Ok(Some(Val::Modifier(before.clone())));
        }
        let mut all = before.to_vec();
        all.extend(new);
        Ok(Some(Val::modifier(all)))
    }

    /// `graphicsLayer(alpha = 0.5f)` or `graphicsLayer { alpha = 0.5f }`
    fn layer(&mut self, args: &Args) -> Result<Vec<Mod>, Leave> {
        let one = || Val::Float(1.0);
        let zero = || Val::Float(0.0);
        let layer = Val::thing(
            "Layer",
            vec![
                ("scaleX", one()),
                ("scaleY", one()),
                ("alpha", one()),
                ("translationX", zero()),
                ("translationY", zero()),
                ("shadowElevation", zero()),
                ("rotationX", zero()),
                ("rotationY", zero()),
                ("rotationZ", zero()),
                ("cameraDistance", zero()),
                ("transformOrigin", Val::Null),
                ("shape", Val::Null),
                ("clip", Val::Bool(false)),
                (
                    "density",
                    Val::Float(super::super::library::number::DENSITY),
                ),
                ("size", super::effect::size(0.0, 0.0)),
            ],
        );
        if let Val::Thing(thing) = &layer {
            for (name, value) in &args.all {
                if let Some(name) = name {
                    super::super::run::set_part(thing, name, value.clone());
                }
            }
        }
        let work = args.last();
        if work.is_function() {
            self.call_on(&work, Some(layer.clone()), Args::default())?;
        }
        let part = |name: &str| layer.part(name).and_then(|n| n.float()).unwrap_or(0.0);
        let px = super::super::library::number::DENSITY;
        let mut all = Vec::new();
        let (x, y) = (part("translationX") / px, part("translationY") / px);
        if x != 0.0 || y != 0.0 {
            all.push(Mod::Offset(x, y));
        }
        if let Some(origin) = layer
            .part("transformOrigin")
            .filter(|one| !one.is_nothing())
        {
            let part = |name: &str| origin.part(name).and_then(|n| n.float()).unwrap_or(0.5);
            all.push(Mod::Origin(part("pivotFractionX"), part("pivotFractionY")));
        }
        if part("scaleX") != 1.0 || part("scaleY") != 1.0 {
            all.push(Mod::Scale(part("scaleX"), part("scaleY")));
        }
        if part("rotationZ") != 0.0 {
            all.push(Mod::Rotate(part("rotationZ")));
        }
        if part("rotationX") != 0.0 || part("rotationY") != 0.0 {
            all.push(Mod::Tilt(part("rotationX"), part("rotationY")));
        }
        if part("alpha") < 1.0 {
            all.push(Mod::Alpha(part("alpha").max(0.0)));
        }
        let shape = layer.part("shape").filter(|shape| !shape.is_nothing());
        let shape = shape.as_ref().map_or(RECT, shape_of);
        if part("shadowElevation") > 0.0 {
            all.push(Mod::Shadow(
                part("shadowElevation") / px,
                shape.clone(),
                None,
            ));
        }
        if layer.part("clip").is_some_and(|clip| clip.is_true()) {
            all.push(Mod::Clip(shape));
        }
        Ok(all)
    }
}

/// `border(1.dp, Color.Red, shape)` or `border(BorderStroke(1.dp, Color.Red), shape)`
fn border(args: &Args) -> Vec<Mod> {
    let first = args.first();
    let (width, paint, shape) = if first.is_thing("BorderStroke") || args.has("border") {
        let given = args.named("border shape");
        let line = given.val("border");
        (line.part("width"), line.part("brush"), given.val("shape"))
    } else {
        let given = args.named("width color shape brush");
        let paint = given.get("color").or(given.get("brush")).cloned();
        (Some(given.val("width")), paint, given.val("shape"))
    };
    let width = width.and_then(|width| width.float()).unwrap_or(1.0);
    let shape: Shape = if shape.is_nothing() {
        RECT
    } else {
        shape_of(&shape)
    };
    match paint.as_ref().and_then(paint_of) {
        Some(paint) if width > 0.0 && !paint.is_nothing() => {
            vec![Mod::Border(width, paint, shape)]
        }
        _ => Vec::new(),
    }
}

/// The flat border of something of Material: `border = BorderStroke(…)`.
pub fn border_of(value: &Val, shape: &Shape) -> Option<Mod> {
    let width = value.part("width")?.float()?;
    let paint: Paint = paint_of(&value.part("brush")?)?;
    Some(Mod::Border(width, paint, shape.clone()))
}

/// Where sizes can be asked for in pixels.
pub fn density() -> Val {
    let px = Val::Float(super::super::library::number::DENSITY);
    Val::thing(
        "Density",
        vec![("density", px), ("fontScale", Val::Float(1.0))],
    )
}

const NOTHING_TO_SEE: [&str; 41] = [
    "statusBarsPadding",
    "navigationBarsPadding",
    "systemBarsPadding",
    "imePadding",
    "safeDrawingPadding",
    "safeContentPadding",
    "safeGesturesPadding",
    "displayCutoutPadding",
    "captionBarPadding",
    "windowInsetsStartWidth",
    "windowInsetsEndWidth",
    "consumeWindowInsets",
    "imeNestedScroll",
    "testTag",
    "focusRequester",
    "onFocusChanged",
    "onFocusEvent",
    "focusable",
    "focusProperties",
    "focusGroup",
    "onGloballyPositioned",
    "onPlaced",
    "onSizeChanged",
    "onKeyEvent",
    "onPreviewKeyEvent",
    "layoutId",
    "layout",
    "indication",
    "hoverable",
    "draggable",
    "draggable2D",
    "anchoredDraggable",
    "scrollable",
    "transformable",
    "pointerHoverIcon",
    "motionEventSpy",
    "progressSemantics",
    "hazeSource",
    "haze",
    "basicMarquee",
    "sharedElement",
];
