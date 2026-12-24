//! The parts of Material: buttons, cards, bars, fields. Sizes and colors are those of its own
//! library, which writes them down in files called tokens.

use std::rc::Rc;

use super::super::color::Color;
use super::super::modifier::{round, Corner, Mod, Paint, Shape, Tell, CIRCLE, RECT};
use super::super::run::{Leave, Run};
use super::super::value::{Args, Given, Val};
use super::layout::{mods_of, paddings};
use super::modify::{border_of, sides_of};
use super::paint::shape_of;
use super::ui::{Kind, Line, Ui};

const TOP_28: Shape = Shape::Round([
    Corner::Dp(28.0),
    Corner::Dp(28.0),
    Corner::Dp(0.0),
    Corner::Dp(0.0),
]);
const TOP_4: Shape = Shape::Round([
    Corner::Dp(4.0),
    Corner::Dp(4.0),
    Corner::Dp(0.0),
    Corner::Dp(0.0),
]);

fn flat(color: Color, shape: &Shape) -> Mod {
    Mod::Paint(Paint::Flat(color), shape.clone())
}

fn click(work: &Val) -> Mod {
    Mod::On("click", work.clone(), Tell::Nothing)
}

fn scope_of(name: &str) -> Option<Val> {
    Some(Val::thing(name, Vec::new()))
}

/// A color that the app gives itself, or one among those it gives together.
fn own_color(given: &Given, name: &str, many: &str) -> Option<Color> {
    let one = given.get(name).cloned().or_else(|| {
        let many = given.get(many)?;
        let old = match name {
            "containerColor" => "backgroundColor",
            other => other,
        };
        many.part(name).or_else(|| many.part(old))
    });
    match one {
        Some(Val::Color(color)) if !color.none => Some(color),
        _ => None,
    }
}

impl Run {
    /// Draw `content` where words and signs have this color.
    fn colored(
        &mut self,
        color: Color,
        style: Option<&str>,
        mods: &[Mod],
        content: &Val,
        this: Option<Val>,
        told: Vec<Val>,
    ) -> Result<Vec<Ui>, Leave> {
        let mut values = vec![("LocalContentColor".into(), Val::Color(color))];
        if let Some(style) = style {
            let around = self.local("LocalTextStyle");
            let own = self.type_style(style);
            values.push(("LocalTextStyle".into(), self.merged(&around, &own)));
        }
        self.with_locals(values, |run| run.inside(mods, content, this, told))
    }

    fn shape(&mut self, given: &Given, name: &str, or: &str) -> Shape {
        match given.get(name) {
            Some(shape) => shape_of(shape),
            None => {
                let own = self.theme("shapes").part(or);
                own.map_or(RECT, |shape| shape_of(&shape))
            }
        }
    }

    /// A surface: its shadow, its shape, its color, its line, and what a touch does.
    fn surface(&mut self, given: &Given, shape: &Shape, color: Color, shadow: f64) -> Vec<Mod> {
        let mut mods = mods_of(given);
        if shadow > 0.0 {
            mods.push(Mod::Shadow(shadow, shape.clone(), None));
        }
        mods.extend([Mod::Clip(shape.clone()), Mod::Solid]);
        if !color.none && color.a > 0.0 {
            mods.push(flat(color, shape));
        }
        if let Some(line) = given
            .get("border")
            .and_then(|border| border_of(border, shape))
        {
            mods.push(line);
        }
        if let Some(work) = given.get("onClick").filter(|_| given.is("enabled", true)) {
            mods.push(click(work));
        }
        if let Some(work) = given.get("onCheckedChange") {
            let on = given.is("checked", false);
            mods.push(Mod::On("click", work.clone(), Tell::Bool(!on)));
        }
        mods
    }

    pub(super) fn material(&mut self, name: &str, args: &Args) -> Result<Option<Val>, Leave> {
        let none = Color::known("Transparent").unwrap_or(Color::NONE);
        match name {
            "Surface" => {
                let given = args.named(
                    "modifier shape color contentColor tonalElevation shadowElevation border \
                     interactionSource onClick enabled selected elevation checked \
                     onCheckedChange content",
                );
                let shape = given.get("shape").map_or(RECT, shape_of);
                let color = own_color(&given, "color", "").unwrap_or_else(|| self.color("surface"));
                let on = own_color(&given, "contentColor", "");
                let on = on
                    .or_else(|| self.color_on(color))
                    .unwrap_or_else(|| self.content_color());
                let shadow = given.float("shadowElevation").or(given.float("elevation"));
                let mods = self.surface(&given, &shape, color, shadow.unwrap_or(0.0));
                let children =
                    self.colored(on, None, &mods, &given.val("content"), None, vec![])?;
                self.drawn(Ui::stack(mods, children), args).map(Some)
            }
            "Card" | "ElevatedCard" | "OutlinedCard" => {
                let given = args.named(
                    "modifier shape colors elevation border interactionSource onClick enabled \
                     backgroundColor contentColor content",
                );
                let old = self.is_old();
                let shape = self.shape(&given, "shape", "medium");
                let color = own_color(&given, "backgroundColor", "")
                    .or_else(|| own_color(&given, "containerColor", "colors"));
                let color = color.unwrap_or_else(|| {
                    self.color(match name {
                        _ if old => "surface",
                        "ElevatedCard" => "surfaceContainerLow",
                        "OutlinedCard" => "surface",
                        _ => "surfaceContainerHighest",
                    })
                });
                let on = own_color(&given, "contentColor", "colors")
                    .or_else(|| self.color_on(color))
                    .unwrap_or_else(|| self.content_color());
                let shadow = given.get("elevation").and_then(|elevation| {
                    let part = super::super::library::given(elevation, "defaultElevation", 0);
                    elevation.float().or(part.and_then(|n| n.float()))
                });
                let shadow = shadow.unwrap_or(if old || name == "ElevatedCard" {
                    1.0
                } else {
                    0.0
                });
                let mut mods = self.surface(&given, &shape, color, shadow);
                if name == "OutlinedCard" && given.get("border").is_none() {
                    let line = Paint::Flat(self.color("outlineVariant"));
                    mods.push(Mod::Border(1.0, line, shape));
                }
                let this = scope_of("ColumnScope");
                let children =
                    self.colored(on, None, &mods, &given.val("content"), this, vec![])?;
                self.drawn(Ui::column(mods, 0.0, children), args).map(Some)
            }
            "Button" | "FilledTonalButton" | "OutlinedButton" | "TextButton" | "ElevatedButton" => {
                let given = args.named(
                    "onClick modifier enabled shape colors elevation border contentPadding \
                     interactionSource content",
                );
                let old = self.is_old();
                let (color, on) = match name {
                    "Button" => (self.color("primary"), self.color("onPrimary")),
                    "FilledTonalButton" => (
                        self.color("secondaryContainer"),
                        self.color("onSecondaryContainer"),
                    ),
                    "ElevatedButton" => (self.color("surfaceContainerLow"), self.color("primary")),
                    _ => (none, self.color("primary")),
                };
                let mut color = own_color(&given, "containerColor", "colors").unwrap_or(color);
                let mut on = own_color(&given, "contentColor", "colors").unwrap_or(on);
                if !given.is("enabled", true) {
                    let grey = self.color("onSurface");
                    color = own_color(&given, "disabledContainerColor", "colors").unwrap_or(
                        if color.a > 0.0 {
                            grey.alpha(0.12)
                        } else {
                            color
                        },
                    );
                    on = own_color(&given, "disabledContentColor", "colors")
                        .unwrap_or(grey.alpha(0.38));
                }
                let shape = match given.get("shape") {
                    Some(shape) => shape_of(shape),
                    None if old => self.shape(&given, "shape", "small"),
                    None => CIRCLE,
                };
                let shadow = if name == "ElevatedButton" || (old && name == "Button") {
                    2.0
                } else {
                    0.0
                };
                let mut mods = self.surface(&given, &shape, color, shadow);
                if name == "OutlinedButton" && given.get("border").is_none() {
                    let line = Paint::Flat(self.color("outline"));
                    mods.push(Mod::Border(1.0, line, shape));
                }
                let across = match (name, old) {
                    ("TextButton", true) => 8.0,
                    ("TextButton", false) => 12.0,
                    (_, true) => 16.0,
                    _ => 24.0,
                };
                let sides = given
                    .get("contentPadding")
                    .filter(|one| one.is_thing("Paddings"));
                let sides = sides.map_or([across, 8.0, across, 8.0], sides_of);
                mods.push(Mod::AtLeast(
                    Some(58.0),
                    Some(if old { 36.0 } else { 40.0 }),
                ));
                mods.push(Mod::Padding(sides));
                let style = if old { "button" } else { "labelLarge" };
                let content = given.val("content");
                let children = self.colored(
                    on,
                    Some(style),
                    &mods,
                    &content,
                    scope_of("RowScope"),
                    vec![],
                )?;
                let line = Line {
                    along: "center",
                    across: "center",
                    ..Line::new(false)
                };
                self.drawn(Ui::new(Kind::Line(line), mods, children), args)
                    .map(Some)
            }
            "IconButton"
            | "FilledIconButton"
            | "FilledTonalIconButton"
            | "OutlinedIconButton"
            | "IconToggleButton"
            | "FilledIconToggleButton"
            | "FilledTonalIconToggleButton"
            | "OutlinedIconToggleButton" => {
                let toggles = name.contains("Toggle");
                let given = args.named(if toggles {
                    "checked onCheckedChange modifier enabled shape colors border interactionSource content"
                } else {
                    "onClick modifier enabled shape colors interactionSource border content"
                });
                let on = given.is("checked", !toggles);
                let kind = name.replace("Toggle", "");
                let (color, ink) = match &*kind {
                    "FilledIconButton" if on => (self.color("primary"), self.color("onPrimary")),
                    "FilledIconButton" => (
                        self.color("surfaceContainer"),
                        self.color("onSurfaceVariant"),
                    ),
                    "FilledTonalIconButton" if on => (
                        self.color("secondaryContainer"),
                        self.color("onSecondaryContainer"),
                    ),
                    "FilledTonalIconButton" => (
                        self.color("surfaceContainer"),
                        self.color("onSurfaceVariant"),
                    ),
                    _ if toggles && on => (none, self.color("primary")),
                    _ => (none, self.content_color()),
                };
                let color = own_color(&given, "containerColor", "colors").unwrap_or(color);
                let mut ink = own_color(&given, "contentColor", "colors").unwrap_or(ink);
                if !given.is("enabled", true) {
                    ink = ink.alpha(ink.a * 0.38);
                }
                let shape = given.get("shape").map_or(CIRCLE, shape_of);
                let mut mods = self.surface(&given, &shape, color, 0.0);
                if kind == "OutlinedIconButton" && given.get("border").is_none() {
                    mods.push(Mod::Border(1.0, Paint::Flat(self.color("outline")), shape));
                }
                let size = if self.is_old() { 48.0 } else { 40.0 };
                mods.extend([Mod::Width(size, false), Mod::Height(size, false)]);
                let children =
                    self.colored(ink, None, &mods, &given.val("content"), None, vec![])?;
                self.drawn(Ui::centered(mods, children), args).map(Some)
            }
            "FloatingActionButton"
            | "SmallFloatingActionButton"
            | "LargeFloatingActionButton"
            | "ExtendedFloatingActionButton" => {
                let extended = name.starts_with("Extended");
                let by_parts = extended && (args.has("text") || args.has("icon"));
                let given = args.named(if by_parts {
                    "text icon onClick modifier expanded shape containerColor contentColor \
                     elevation interactionSource backgroundColor"
                } else {
                    "onClick modifier shape containerColor contentColor elevation \
                     interactionSource backgroundColor content"
                });
                let old = self.is_old();
                let color = own_color(&given, "containerColor", "")
                    .or_else(|| own_color(&given, "backgroundColor", ""))
                    .unwrap_or_else(|| {
                        self.color(if old { "secondary" } else { "primaryContainer" })
                    });
                let on = own_color(&given, "contentColor", "")
                    .or_else(|| self.color_on(color))
                    .unwrap_or_else(|| self.content_color());
                let (size, corner) = match name {
                    "SmallFloatingActionButton" => (40.0, 12.0),
                    "LargeFloatingActionButton" => (96.0, 28.0),
                    _ => (56.0, 16.0),
                };
                let shape = given
                    .get("shape")
                    .map_or_else(|| if old { CIRCLE } else { round(corner) }, shape_of);
                let mut mods = self.surface(&given, &shape, color, 6.0);
                mods.push(Mod::AtLeast(Some(size), Some(size)));
                if extended {
                    let both = given.is("expanded", true);
                    let sides = if by_parts && both {
                        [16.0, 0.0, 20.0, 0.0]
                    } else {
                        [16.0, 0.0, 16.0, 0.0]
                    };
                    mods.push(Mod::Padding(sides));
                    let mut children = Vec::new();
                    if by_parts {
                        for part in ["icon", "text"] {
                            if part == "icon" || both {
                                let work = given.val(part);
                                children.extend(self.colored(
                                    on,
                                    Some("labelLarge"),
                                    &[],
                                    &work,
                                    None,
                                    vec![],
                                )?);
                            }
                        }
                    } else {
                        let work = given.val("content");
                        children = self.colored(
                            on,
                            Some("labelLarge"),
                            &mods,
                            &work,
                            scope_of("RowScope"),
                            vec![],
                        )?;
                    }
                    let line = Line {
                        along: "center",
                        across: "center",
                        gap: if by_parts { 12.0 } else { 0.0 },
                        ..Line::new(false)
                    };
                    return self
                        .drawn(Ui::new(Kind::Line(line), mods, children), args)
                        .map(Some);
                }
                let children =
                    self.colored(on, None, &mods, &given.val("content"), None, vec![])?;
                self.drawn(Ui::centered(mods, children), args).map(Some)
            }
            "HorizontalDivider" | "Divider" | "VerticalDivider" => {
                let given = args.named("modifier thickness color startIndent");
                let color = match given.get("color") {
                    Some(Val::Color(color)) if !color.none => *color,
                    _ => self.color("outlineVariant"),
                };
                let thick = given.float("thickness").unwrap_or(1.0).max(0.5);
                let mut mods = mods_of(&given);
                if name == "VerticalDivider" {
                    mods.extend([Mod::FillHeight(1.0), Mod::Width(thick, false)]);
                } else {
                    mods.extend([Mod::FillWidth(1.0), Mod::Height(thick, false)]);
                }
                mods.push(flat(color, &RECT));
                self.drawn(Ui::space(mods), args).map(Some)
            }
            "Switch" => {
                let given = args.named(
                    "checked onCheckedChange modifier thumbContent enabled colors interactionSource",
                );
                let on = given.is("checked", false);
                let part = |run: &mut Self, name: &str, or: &str| {
                    own_color(&given, name, "colors").unwrap_or_else(|| run.color(or))
                };
                let (track, thumb, line) = if on {
                    let track = part(self, "checkedTrackColor", "primary");
                    (track, part(self, "checkedThumbColor", "onPrimary"), track)
                } else {
                    (
                        part(self, "uncheckedTrackColor", "surfaceContainerHighest"),
                        part(self, "uncheckedThumbColor", "outline"),
                        part(self, "uncheckedBorderColor", "outline"),
                    )
                };
                let html = format!(
                    "<div class=\"switch{}\" style=\"background:{};--line:{};--thumb:{}\"><i></i></div>",
                    if on { " on" } else { "" },
                    track.css(),
                    line.css(),
                    thumb.css()
                );
                self.toggle(&given, html, on, args).map(Some)
            }
            "Checkbox" | "TriStateCheckbox" | "RadioButton" => {
                let given = args.named(match name {
                    "RadioButton" => {
                        "checked onClick modifier enabled colors interactionSource selected"
                    }
                    "Checkbox" => {
                        "checked onCheckedChange modifier enabled colors interactionSource"
                    }
                    _ => "state onClick modifier enabled colors interactionSource",
                });
                let on = given.is("checked", false)
                    || given.is("selected", false)
                    || given.val("state").word() == "On";
                let color = if on {
                    own_color(&given, "checkedColor", "colors")
                        .or_else(|| own_color(&given, "selectedColor", "colors"))
                        .unwrap_or_else(|| self.color("primary"))
                } else {
                    own_color(&given, "uncheckedColor", "colors")
                        .or_else(|| own_color(&given, "unselectedColor", "colors"))
                        .unwrap_or_else(|| self.color("onSurfaceVariant"))
                };
                let mark = own_color(&given, "checkmarkColor", "colors");
                let mark = mark.unwrap_or_else(|| self.color("onPrimary"));
                let kind = if name == "RadioButton" {
                    "radio"
                } else {
                    "check"
                };
                let html = format!(
                    "<div class=\"{kind}{}\" style=\"color:{};--mark:{}\"></div>",
                    if on { " on" } else { "" },
                    color.css(),
                    mark.css()
                );
                self.toggle(&given, html, on, args).map(Some)
            }
            "Slider" | "RangeSlider" => {
                let given = args.named(
                    "value onValueChange modifier enabled onValueChangeFinished colors \
                     interactionSource steps thumb track valueRange state",
                );
                let range = given.val("valueRange");
                let edge =
                    |name: &str, or: f64| range.part(name).and_then(|n| n.float()).unwrap_or(or);
                let (from, to) = (edge("start", 0.0), edge("endInclusive", 1.0));
                let value = given.val("value");
                let value = value
                    .float()
                    .or_else(|| value.part("endInclusive").and_then(|n| n.float()));
                let part = (value.unwrap_or(from) - from) / (to - from).max(1e-9);
                let color = own_color(&given, "activeTrackColor", "colors");
                let color = color.unwrap_or_else(|| self.color("primary"));
                let thumb = own_color(&given, "thumbColor", "colors").unwrap_or(color);
                let rest = own_color(&given, "inactiveTrackColor", "colors");
                let rest = rest.unwrap_or_else(|| self.color("secondaryContainer"));
                let work = given.val("onValueChange");
                let number = self.action(&work, Tell::Number(from, to));
                let html = format!(
                    "<input class=\"slider\" type=\"range\" min=\"0\" max=\"1000\" value=\"{0}\" \
                     data-on-input=\"{number}\" style=\"--part:{1}%;--color:{2};--rest:{3};--thumb:{4}\">",
                    (part * 1000.0).round(),
                    (part * 100.0).round(),
                    color.css(),
                    rest.css(),
                    thumb.css()
                );
                let mut mods = mods_of(&given);
                mods.push(Mod::FillWidth(1.0));
                let inside = Ui::new(Kind::Markup(html), vec![Mod::FillWidth(1.0)], Vec::new());
                self.drawn(Ui::stack(mods, vec![inside]), args).map(Some)
            }
            "LinearProgressIndicator" | "CircularProgressIndicator" => {
                let is_line = name.starts_with("Linear");
                let given = args.named(if is_line {
                    "progress modifier color trackColor strokeCap gapSize drawStopIndicator backgroundColor"
                } else {
                    "progress modifier color strokeWidth trackColor strokeCap gapSize backgroundColor"
                });
                // Without a progress the modifier comes first.
                let first = args.first();
                let progress = match given.get("progress") {
                    Some(work) if work.is_function() => self.call(work, Args::default())?.float(),
                    Some(value) => value.float(),
                    None => None,
                };
                let mut mods = match first {
                    Val::Modifier(mods) => mods.to_vec(),
                    _ => mods_of(&given),
                };
                let color = own_color(&given, "color", "").unwrap_or_else(|| self.color("primary"));
                let track = own_color(&given, "trackColor", "")
                    .or_else(|| own_color(&given, "backgroundColor", ""))
                    .unwrap_or_else(|| {
                        if is_line {
                            self.color("secondaryContainer")
                        } else {
                            none
                        }
                    });
                let part = progress.map(|part| (part.clamp(0.0, 1.0) * 100.0).round());
                let html = if is_line {
                    mods.extend([Mod::Width(240.0, false), Mod::Height(4.0, false)]);
                    format!(
                        "<div class=\"bar{}\" style=\"background:{};--color:{};--part:{}%\"></div>",
                        if part.is_none() { " runs" } else { "" },
                        track.css(),
                        color.css(),
                        part.unwrap_or(40.0)
                    )
                } else {
                    mods.extend([Mod::Width(40.0, false), Mod::Height(40.0, false)]);
                    let thick = given.float("strokeWidth").unwrap_or(4.0);
                    format!(
                        "<svg class=\"ring{}\" viewBox=\"0 0 40 40\" fill=\"none\" stroke-width=\"{thick}\">\
                         <circle cx=\"20\" cy=\"20\" r=\"{r}\" stroke=\"{}\"/>\
                         <circle cx=\"20\" cy=\"20\" r=\"{r}\" stroke=\"{}\" pathLength=\"100\" \
                         stroke-dasharray=\"{} 100\" stroke-linecap=\"round\"/></svg>",
                        if part.is_none() { " runs" } else { "" },
                        track.css(),
                        color.css(),
                        part.unwrap_or(30.0),
                        r = 20.0 - thick / 2.0
                    )
                };
                let fill = vec![Mod::FillWidth(1.0), Mod::FillHeight(1.0)];
                let inside = Ui::new(Kind::Markup(html), fill, Vec::new());
                self.drawn(Ui::stack(mods, vec![inside]), args).map(Some)
            }
            "Scaffold" => self.scaffold(args).map(Some),
            "NavigationSuiteScaffoldLayout" => {
                let given = args.named("navigationSuite layoutType content");
                let page = self.inside(&[], &given.val("content"), None, vec![])?;
                let mut parts = vec![Ui::stack(
                    vec![Mod::Weight(1.0, true), Mod::FillWidth(1.0)],
                    page,
                )];
                parts.extend(self.inside(&[], &given.val("navigationSuite"), None, vec![])?);
                let whole = vec![Mod::FillWidth(1.0), Mod::FillHeight(1.0)];
                self.drawn(Ui::column(whole, 0.0, parts), args).map(Some)
            }
            "ExpandedDockedSearchBar"
            | "ExpandedFullScreenSearchBar"
            | "ExpandedFullScreenContainedSearchBar" => {
                let given = args.named("state inputField modifier content");
                let now = given.val("state").part("currentValue").unwrap_or(Val::Null);
                if now.word() == "Expanded" {
                    let mut all = self.inside(&[], &given.val("inputField"), None, vec![])?;
                    all.extend(self.inside(
                        &[],
                        &given.val("content"),
                        scope_of("ColumnScope"),
                        vec![],
                    )?);
                    let close = Val::Reference(Rc::new((
                        Some(given.val("state")),
                        "animateToCollapsed".into(),
                    )));
                    self.above(
                        "dialog",
                        vec![Ui::column(Vec::new(), 0.0, all)],
                        Some(close),
                        None,
                    );
                }
                Ok(Some(Val::Unit))
            }
            "NavigationSuiteScaffold" => {
                let given = args.named(
                    "navigationSuiteItems modifier layoutType navigationSuiteColors \
                     containerColor contentColor content",
                );
                let back = self.color("background");
                let on = self.color("onBackground");
                let page = self.colored(on, None, &[], &given.val("content"), None, vec![])?;
                let bar = self.color("surfaceContainer");
                let mods = vec![
                    Mod::FillWidth(1.0),
                    flat(bar, &RECT),
                    Mod::Height(80.0, false),
                ];
                let items = given.val("navigationSuiteItems");
                let this = scope_of("NavigationSuiteScope");
                let children = self.inside(&mods, &items, this, vec![])?;
                let bar = Ui::row(mods, 8.0, children);
                let page = Ui::stack(vec![Mod::Weight(1.0, true), Mod::FillWidth(1.0)], page);
                let whole = vec![Mod::FillWidth(1.0), Mod::FillHeight(1.0), flat(back, &RECT)];
                self.drawn(Ui::column(whole, 0.0, vec![page, bar]), args)
                    .map(Some)
            }
            "TopAppBar"
            | "CenterAlignedTopAppBar"
            | "MediumTopAppBar"
            | "LargeTopAppBar"
            | "MediumFlexibleTopAppBar"
            | "LargeFlexibleTopAppBar" => self.top_bar(name, args).map(Some),
            "BottomAppBar" | "NavigationBar" | "BottomNavigation" => {
                let given = args.named(match name {
                    "BottomNavigation" => "modifier backgroundColor contentColor elevation content",
                    "BottomAppBar" => {
                        "modifier containerColor contentColor tonalElevation contentPadding \
                         windowInsets scrollBehavior actions floatingActionButton backgroundColor content"
                    }
                    _ => "modifier containerColor contentColor tonalElevation windowInsets content",
                });
                let old = self.is_old();
                let color = own_color(&given, "containerColor", "")
                    .or_else(|| own_color(&given, "backgroundColor", ""))
                    .unwrap_or_else(|| {
                        self.color(if old { "primary" } else { "surfaceContainer" })
                    });
                let on = own_color(&given, "contentColor", "")
                    .or_else(|| self.color_on(color))
                    .unwrap_or_else(|| self.content_color());
                let mut mods = mods_of(&given);
                let high = if old { 56.0 } else { 80.0 };
                mods.extend([
                    flat(color, &RECT),
                    Mod::FillWidth(1.0),
                    Mod::AtLeast(None, Some(high)),
                ]);
                if name == "BottomAppBar" {
                    mods.push(Mod::Padding([4.0, 0.0, 4.0, 0.0]));
                }
                let content = given.get("actions").or(given.get("content")).cloned();
                let content = content.unwrap_or(Val::Null);
                let mut children =
                    self.colored(on, None, &mods, &content, scope_of("RowScope"), vec![])?;
                if let Some(button) = given.get("floatingActionButton").cloned() {
                    children.push(Ui::space(vec![Mod::Weight(1.0, true)]));
                    let button = self.inside(&[], &button, None, vec![])?;
                    children.push(Ui::stack(vec![Mod::Padding([0.0, 0.0, 12.0, 0.0])], button));
                }
                let gap = if name == "NavigationBar" { 8.0 } else { 0.0 };
                self.drawn(Ui::row(mods, gap, children), args).map(Some)
            }
            "NavigationBarItem"
            | "BottomNavigationItem"
            | "NavigationRailItem"
            | "ShortNavigationBarItem" => self.bar_item(name, args).map(Some),
            "NavigationRail"
            | "PermanentDrawerSheet"
            | "ModalDrawerSheet"
            | "DismissibleDrawerSheet" => {
                let given = args.named(if name == "NavigationRail" {
                    "modifier containerColor contentColor header windowInsets content"
                } else {
                    "modifier drawerShape drawerContainerColor drawerContentColor \
                     drawerTonalElevation windowInsets content"
                });
                let color = own_color(&given, "drawerContainerColor", "")
                    .or_else(|| own_color(&given, "containerColor", ""))
                    .unwrap_or_else(|| self.color("surfaceContainerLow"));
                let mut mods = mods_of(&given);
                mods.extend([
                    flat(color, &RECT),
                    Mod::FillHeight(1.0),
                    Mod::AtMost(Some(360.0), None),
                ]);
                let on = self.color("onSurfaceVariant");
                let mut children = Vec::new();
                if let Some(header) = given.get("header").cloned() {
                    children =
                        self.colored(on, None, &mods, &header, scope_of("ColumnScope"), vec![])?;
                }
                children.extend(self.colored(
                    on,
                    None,
                    &mods,
                    &given.val("content"),
                    scope_of("ColumnScope"),
                    vec![],
                )?);
                self.drawn(Ui::column(mods, 4.0, children), args).map(Some)
            }
            "NavigationDrawerItem" => {
                let given = args.named(
                    "label selected onClick modifier icon badge shape colors interactionSource",
                );
                let on = given.is("selected", false);
                let ink = self.color(if on {
                    "onSecondaryContainer"
                } else {
                    "onSurfaceVariant"
                });
                let mut mods = mods_of(&given);
                mods.extend([
                    Mod::FillWidth(1.0),
                    Mod::AtLeast(None, Some(56.0)),
                    Mod::Clip(CIRCLE),
                ]);
                if on {
                    mods.push(flat(self.color("secondaryContainer"), &CIRCLE));
                }
                mods.push(click(&given.val("onClick")));
                mods.push(Mod::Padding([16.0, 0.0, 24.0, 0.0]));
                let mut children =
                    self.colored(ink, None, &[], &given.val("icon"), None, vec![])?;
                let label = self.colored(
                    ink,
                    Some("labelLarge"),
                    &[],
                    &given.val("label"),
                    None,
                    vec![],
                )?;
                children.push(Ui::stack(vec![Mod::Weight(1.0, true)], label));
                children.extend(self.colored(
                    ink,
                    Some("labelLarge"),
                    &[],
                    &given.val("badge"),
                    None,
                    vec![],
                )?);
                self.drawn(Ui::row(mods, 12.0, children), args).map(Some)
            }
            "ModalNavigationDrawer"
            | "DismissibleNavigationDrawer"
            | "PermanentNavigationDrawer"
            | "ModalDrawer" => {
                let given = args
                    .named("drawerContent modifier drawerState gesturesEnabled scrimColor content");
                let mods = mods_of(&given);
                let page = self.inside(&mods, &given.val("content"), None, vec![])?;
                let state = given.val("drawerState");
                if state.part("open").is_some_and(|open| open.is_true()) {
                    let inside = self.inside(&[], &given.val("drawerContent"), None, vec![])?;
                    let close = Val::Reference(Rc::new((Some(state), "close".into())));
                    self.above("drawer", inside, Some(close), None);
                }
                self.drawn(Ui::stack(mods, page), args).map(Some)
            }
            "TabRow"
            | "ScrollableTabRow"
            | "PrimaryTabRow"
            | "SecondaryTabRow"
            | "PrimaryScrollableTabRow"
            | "SecondaryScrollableTabRow" => {
                let given = args.named(
                    "selectedTabIndex modifier containerColor contentColor edgePadding indicator \
                     divider backgroundColor tabs",
                );
                let old = self.is_old();
                let color = own_color(&given, "containerColor", "")
                    .or_else(|| own_color(&given, "backgroundColor", ""))
                    .unwrap_or_else(|| self.color(if old { "primary" } else { "surface" }));
                let on = own_color(&given, "contentColor", "").unwrap_or_else(|| {
                    if old {
                        self.color("onPrimary")
                    } else {
                        self.color("primary")
                    }
                });
                let scrolls = name.contains("Scrollable");
                let mut mods = mods_of(&given);
                mods.extend([Mod::FillWidth(1.0), flat(color, &RECT)]);
                if scrolls {
                    mods.push(Mod::Scroll(false));
                    let edge = given.float("edgePadding").unwrap_or(52.0);
                    mods.push(Mod::Padding([edge, 0.0, edge, 0.0]));
                }
                let mut tabs = self.colored(on, None, &mods, &given.val("tabs"), None, vec![])?;
                let at = given
                    .get("selectedTabIndex")
                    .and_then(Val::int)
                    .unwrap_or(0) as usize;
                for (nth, tab) in tabs.iter_mut().enumerate() {
                    let mut around = vec![if scrolls {
                        Mod::AtLeast(Some(90.0), None)
                    } else {
                        Mod::Weight(1.0, true)
                    }];
                    around.push(Mod::Label(String::new()));
                    let inner = std::mem::replace(tab, Ui::space(Vec::new()));
                    let mut both = vec![inner.with(vec![Mod::FillWidth(1.0)])];
                    if nth == at {
                        let line = vec![
                            Mod::Align(Some("end"), Some("center")),
                            if name.starts_with("Primary") {
                                Mod::Width(40.0, false)
                            } else {
                                Mod::FillWidth(1.0)
                            },
                            Mod::Height(3.0, false),
                            flat(on, &RECT),
                            Mod::Moves,
                        ];
                        both.push(Ui::space(line));
                    }
                    *tab = Ui::stack(around, both);
                }
                let line = self.color("outlineVariant");
                let row = Ui::new(Kind::Line(Line::new(false)), mods, tabs);
                let under = Ui::space(vec![
                    Mod::FillWidth(1.0),
                    Mod::Height(1.0, false),
                    flat(line, &RECT),
                ]);
                let parts = if old { vec![row] } else { vec![row, under] };
                self.drawn(Ui::column(vec![Mod::FillWidth(1.0)], 0.0, parts), args)
                    .map(Some)
            }
            "Tab" | "LeadingIconTab" => {
                let given = args.named(if name == "Tab" {
                    "selected onClick modifier enabled text icon selectedContentColor \
                     unselectedContentColor interactionSource content"
                } else {
                    "selected onClick text icon modifier enabled selectedContentColor \
                     unselectedContentColor interactionSource"
                });
                let on = given.is("selected", false);
                let around = self.content_color();
                let ink = if on {
                    own_color(&given, "selectedContentColor", "").unwrap_or(around)
                } else {
                    let grey = if self.is_old() {
                        around.alpha(0.74)
                    } else {
                        self.color("onSurfaceVariant")
                    };
                    own_color(&given, "unselectedContentColor", "").unwrap_or(grey)
                };
                let mut mods = mods_of(&given);
                mods.push(click(&given.val("onClick")));
                if let Some(content) = given.get("content").cloned() {
                    let children =
                        self.colored(ink, None, &mods, &content, scope_of("ColumnScope"), vec![])?;
                    let line = Line {
                        across: "center",
                        along: "center",
                        ..Line::new(true)
                    };
                    return self
                        .drawn(Ui::new(Kind::Line(line), mods, children), args)
                        .map(Some);
                }
                let both = given.get("icon").is_some() && given.get("text").is_some();
                let high = if both && name == "Tab" { 72.0 } else { 48.0 };
                mods.extend([
                    Mod::Height(high, false),
                    Mod::Padding([16.0, 0.0, 16.0, 0.0]),
                ]);
                let mut children =
                    self.colored(ink, None, &[], &given.val("icon"), None, vec![])?;
                let style = if self.is_old() {
                    "button"
                } else {
                    "titleSmall"
                };
                children.extend(self.colored(
                    ink,
                    Some(style),
                    &[],
                    &given.val("text"),
                    None,
                    vec![],
                )?);
                let line = Line {
                    across: "center",
                    along: "center",
                    gap: if name == "Tab" { 2.0 } else { 8.0 },
                    ..Line::new(name == "Tab")
                };
                self.drawn(Ui::new(Kind::Line(line), mods, children), args)
                    .map(Some)
            }
            "ListItem" => {
                let given = args.named(
                    "headlineContent modifier overlineContent supportingContent leadingContent \
                     trailingContent colors tonalElevation shadowElevation text icon \
                     secondaryText overlineText trailing",
                );
                let pick =
                    |a: &str, b: &str| given.get(a).or(given.get(b)).cloned().unwrap_or(Val::Null);
                let color = own_color(&given, "containerColor", "colors");
                let color = color.unwrap_or_else(|| self.color("surface"));
                let (ink, grey) = (self.color("onSurface"), self.color("onSurfaceVariant"));
                let mut middle = self.colored(
                    grey,
                    Some("labelSmall"),
                    &[],
                    &pick("overlineContent", "overlineText"),
                    None,
                    vec![],
                )?;
                middle.extend(self.colored(
                    ink,
                    Some("bodyLarge"),
                    &[],
                    &pick("headlineContent", "text"),
                    None,
                    vec![],
                )?);
                let under = self.colored(
                    grey,
                    Some("bodyMedium"),
                    &[],
                    &pick("supportingContent", "secondaryText"),
                    None,
                    vec![],
                )?;
                let high = if under.is_empty() { 56.0 } else { 72.0 };
                middle.extend(under);
                let mut mods = mods_of(&given);
                mods.extend([
                    Mod::FillWidth(1.0),
                    flat(color, &RECT),
                    Mod::AtLeast(None, Some(high)),
                    Mod::Padding([16.0, 8.0, 24.0, 8.0]),
                ]);
                let mut children = self.colored(
                    grey,
                    None,
                    &[],
                    &pick("leadingContent", "icon"),
                    None,
                    vec![],
                )?;
                children.push(Ui::column(vec![Mod::Weight(1.0, true)], 0.0, middle));
                children.extend(self.colored(
                    grey,
                    Some("labelSmall"),
                    &[],
                    &pick("trailingContent", "trailing"),
                    None,
                    vec![],
                )?);
                self.drawn(Ui::row(mods, 16.0, children), args).map(Some)
            }
            "AssistChip"
            | "FilterChip"
            | "InputChip"
            | "SuggestionChip"
            | "ElevatedAssistChip"
            | "ElevatedFilterChip"
            | "ElevatedSuggestionChip"
            | "Chip" => self.chip(name, args).map(Some),
            "AlertDialog" | "BasicAlertDialog" => self.alert(args).map(Some),
            "ModalBottomSheet" | "ModalBottomSheetLayout" => {
                let given = args.named(
                    "onDismissRequest modifier sheetState sheetMaxWidth shape containerColor \
                     contentColor tonalElevation scrimColor dragHandle contentWindowInsets \
                     windowInsets properties content",
                );
                let color = own_color(&given, "containerColor", "");
                let color = color.unwrap_or_else(|| self.color("surfaceContainerLow"));
                let shape = given.get("shape").map_or(TOP_28, shape_of);
                let on = own_color(&given, "contentColor", "").or_else(|| self.color_on(color));
                let on = on.unwrap_or_else(|| self.color("onSurface"));
                let mut mods = mods_of(&given);
                mods.extend([
                    Mod::FillWidth(1.0),
                    Mod::Clip(shape.clone()),
                    flat(color, &shape),
                    Mod::Scroll(true),
                ]);
                let mut children = Vec::new();
                match given.get("dragHandle").cloned() {
                    Some(handle) => children.extend(self.inside(&mods, &handle, None, vec![])?),
                    None if args.has("dragHandle") => {}
                    None => children.push(self.handle()),
                }
                let this = scope_of("ColumnScope");
                children.extend(self.colored(
                    on,
                    None,
                    &mods,
                    &given.val("content"),
                    this,
                    vec![],
                )?);
                let away = given.get("onDismissRequest").cloned();
                self.above("sheet", vec![Ui::column(mods, 0.0, children)], away, None);
                Ok(Some(Val::Unit))
            }
            "BottomSheetScaffold" => {
                let given = args.named(
                    "sheetContent modifier scaffoldState sheetPeekHeight sheetMaxWidth sheetShape \
                     sheetContainerColor sheetContentColor sheetTonalElevation \
                     sheetShadowElevation sheetDragHandle sheetSwipeEnabled topBar snackbarHost \
                     containerColor contentColor content",
                );
                let none = paddings(0.0, 0.0, 0.0, 0.0);
                let mut page = self.inside(&[], &given.val("topBar"), None, vec![])?;
                let inside = self.inside(&[], &given.val("content"), None, vec![none])?;
                page.push(Ui::stack(
                    vec![Mod::Weight(1.0, true), Mod::FillWidth(1.0)],
                    inside,
                ));
                let color = own_color(&given, "sheetContainerColor", "");
                let color = color.unwrap_or_else(|| self.color("surfaceContainerLow"));
                let mods = vec![
                    Mod::FillWidth(1.0),
                    Mod::Height(
                        given.float("sheetPeekHeight").unwrap_or(56.0).max(24.0),
                        false,
                    ),
                    Mod::Clip(TOP_28),
                    flat(color, &TOP_28),
                ];
                let mut sheet = vec![self.handle()];
                sheet.extend(self.inside(
                    &mods,
                    &given.val("sheetContent"),
                    scope_of("ColumnScope"),
                    vec![],
                )?);
                page.push(Ui::column(mods, 0.0, sheet));
                let mut whole = mods_of(&given);
                whole.extend([Mod::FillWidth(1.0), Mod::FillHeight(1.0)]);
                self.drawn(Ui::column(whole, 0.0, page), args).map(Some)
            }
            "DropdownMenu" | "ExposedDropdownMenu" => {
                let given = args.named(
                    "expanded onDismissRequest modifier offset scrollState properties shape \
                     containerColor tonalElevation shadowElevation border content",
                );
                let mark = self.mark(args);
                if !given.is("expanded", false) {
                    return Ok(Some(Val::Unit));
                }
                let color = own_color(&given, "containerColor", "");
                let color = color.unwrap_or_else(|| self.color("surfaceContainer"));
                let shape = given.get("shape").map_or(round(4.0), shape_of);
                let mut mods = vec![
                    Mod::Shadow(3.0, shape.clone(), None),
                    Mod::Clip(shape.clone()),
                    flat(color, &shape),
                ];
                mods.extend(mods_of(&given));
                mods.extend([
                    Mod::Padding([0.0, 8.0, 0.0, 8.0]),
                    Mod::AtLeast(Some(112.0), None),
                    Mod::AtMost(Some(280.0), None),
                ]);
                let ink = self.color("onSurface");
                let this = scope_of("ColumnScope");
                let children =
                    self.colored(ink, None, &mods, &given.val("content"), this, vec![])?;
                let away = given.get("onDismissRequest").cloned();
                self.above(
                    "menu",
                    vec![Ui::column(mods, 0.0, children)],
                    away,
                    Some(mark),
                );
                Ok(Some(Val::Unit))
            }
            "DropdownMenuItem" => {
                let given = args.named(
                    "text onClick modifier leadingIcon trailingIcon enabled colors contentPadding \
                     interactionSource content",
                );
                let (ink, grey) = (self.color("onSurface"), self.color("onSurfaceVariant"));
                let mut mods = mods_of(&given);
                mods.extend([Mod::FillWidth(1.0), Mod::AtLeast(Some(112.0), Some(48.0))]);
                if given.is("enabled", true) {
                    mods.push(click(&given.val("onClick")));
                } else {
                    mods.push(Mod::Alpha(0.38));
                }
                mods.push(Mod::Padding([12.0, 0.0, 12.0, 0.0]));
                let mut children =
                    self.colored(grey, None, &[], &given.val("leadingIcon"), None, vec![])?;
                let text = given
                    .get("text")
                    .or(given.get("content"))
                    .cloned()
                    .unwrap_or(Val::Null);
                let text = self.colored(
                    ink,
                    Some("labelLarge"),
                    &[],
                    &text,
                    scope_of("RowScope"),
                    vec![],
                )?;
                children.push(Ui::row(vec![Mod::Weight(1.0, true)], 0.0, text));
                children.extend(self.colored(
                    grey,
                    None,
                    &[],
                    &given.val("trailingIcon"),
                    None,
                    vec![],
                )?);
                self.drawn(Ui::row(mods, 12.0, children), args).map(Some)
            }
            "ExposedDropdownMenuBox"
            | "PullToRefreshBox"
            | "SwipeToDismissBox"
            | "SwipeToDismiss"
            | "TooltipBox"
            | "BadgedBox"
            | "SwipeRefresh" => {
                let given = args.named(match name {
                    "ExposedDropdownMenuBox" => "expanded onExpandedChange modifier content",
                    "PullToRefreshBox" => {
                        "isRefreshing onRefresh modifier state contentAlignment indicator content"
                    }
                    "BadgedBox" => "badge modifier content",
                    "SwipeToDismissBox" | "SwipeToDismiss" => {
                        "state backgroundContent modifier enableDismissFromStartToEnd \
                         enableDismissFromEndToStart gesturesEnabled onDismiss background content \
                         dismissContent"
                    }
                    "TooltipBox" => "positionProvider tooltip state modifier focusable content",
                    _ => "state onRefresh modifier swipeEnabled content",
                });
                let mut mods = mods_of(&given);
                if let Some(work) = given.get("onExpandedChange") {
                    let on = given.is("expanded", false);
                    mods.push(Mod::On("click", work.clone(), Tell::Bool(!on)));
                }
                let content = given
                    .get("content")
                    .or(given.get("dismissContent"))
                    .cloned();
                let this = scope_of(&format!("{name}Scope"));
                let mut children =
                    self.inside(&mods, &content.unwrap_or(Val::Null), this, vec![])?;
                if let Some(badge) = given.get("badge").cloned() {
                    let badge = self.inside(&[], &badge, scope_of("BoxScope"), vec![])?;
                    let place = vec![
                        Mod::Align(Some("start"), Some("end")),
                        Mod::Offset(8.0, -4.0),
                        Mod::MatchCorner,
                    ];
                    children.push(Ui::stack(place, badge));
                }
                self.drawn(Ui::stack(mods, children), args).map(Some)
            }
            "Badge" => {
                let given =
                    args.named("modifier containerColor contentColor backgroundColor content");
                let color =
                    own_color(&given, "containerColor", "").unwrap_or_else(|| self.color("error"));
                let on =
                    own_color(&given, "contentColor", "").unwrap_or_else(|| self.color("onError"));
                let children = self.colored(
                    on,
                    Some("labelSmall"),
                    &[],
                    &given.val("content"),
                    scope_of("RowScope"),
                    vec![],
                )?;
                let mut mods = mods_of(&given);
                let size = if children.is_empty() { 6.0 } else { 16.0 };
                mods.extend([Mod::AtLeast(Some(size), Some(size)), flat(color, &CIRCLE)]);
                if !children.is_empty() {
                    mods.push(Mod::Padding([4.0, 0.0, 4.0, 0.0]));
                }
                self.drawn(Ui::centered(mods, children), args).map(Some)
            }
            "Snackbar" => {
                let given = args.named(
                    "modifier action dismissAction actionOnNewLine shape containerColor \
                     contentColor actionContentColor dismissActionContentColor backgroundColor content",
                );
                let color = own_color(&given, "containerColor", "")
                    .unwrap_or_else(|| self.color("inverseSurface"));
                let on = own_color(&given, "contentColor", "")
                    .unwrap_or_else(|| self.color("inverseOnSurface"));
                let shape = given.get("shape").map_or(round(4.0), shape_of);
                let mut mods = mods_of(&given);
                mods.extend([
                    Mod::FillWidth(1.0),
                    Mod::Clip(shape.clone()),
                    flat(color, &shape),
                    Mod::AtLeast(None, Some(48.0)),
                    Mod::Padding([16.0, 6.0, 8.0, 6.0]),
                ]);
                let text = self.colored(
                    on,
                    Some("bodyMedium"),
                    &[],
                    &given.val("content"),
                    None,
                    vec![],
                )?;
                let mut children = vec![Ui::stack(vec![Mod::Weight(1.0, true)], text)];
                let ink = self.color("inversePrimary");
                for part in ["action", "dismissAction"] {
                    children.extend(self.colored(
                        ink,
                        Some("labelLarge"),
                        &[],
                        &given.val(part),
                        None,
                        vec![],
                    )?);
                }
                self.drawn(Ui::row(mods, 8.0, children), args).map(Some)
            }
            "SnackbarHost" => Ok(Some(Val::Unit)),
            "TextField" | "OutlinedTextField" | "SecureTextField" | "OutlinedSecureTextField" => {
                self.text_field(name, args).map(Some)
            }
            "SearchBar" | "DockedSearchBar" => self.search_bar(args).map(Some),
            "SearchBarDefaults" => Ok(None),
            "SegmentedButton" => {
                let given = args.named(
                    "selected onClick shape modifier enabled colors border interactionSource icon label checked onCheckedChange",
                );
                let on = given.is("selected", false) || given.is("checked", false);
                let shape = given.get("shape").map_or(RECT, shape_of);
                let color = if on {
                    self.color("secondaryContainer")
                } else {
                    self.color("surface")
                };
                let ink = self.color(if on {
                    "onSecondaryContainer"
                } else {
                    "onSurface"
                });
                let mut mods = vec![Mod::Weight(1.0, true)];
                mods.extend(self.surface(&given, &shape, color, 0.0));
                mods.extend([
                    Mod::Border(1.0, Paint::Flat(self.color("outline")), shape),
                    Mod::AtLeast(None, Some(40.0)),
                    Mod::Padding([12.0, 8.0, 12.0, 8.0]),
                ]);
                let label = args.last();
                let label = given.get("label").cloned().unwrap_or(label);
                let children = self.colored(ink, Some("labelLarge"), &[], &label, None, vec![])?;
                self.drawn(Ui::centered(mods, children), args).map(Some)
            }
            "SingleChoiceSegmentedButtonRow" | "MultiChoiceSegmentedButtonRow" | "ButtonGroup" => {
                let given = args.named("modifier space content");
                let mods = mods_of(&given);
                let this = scope_of("SegmentedButtonRowScope");
                let children = self.inside(&mods, &given.val("content"), this, vec![])?;
                self.drawn(Ui::row(mods, -1.0, children), args).map(Some)
            }
            "DragHandle" => {
                let handle = self.handle();
                self.drawn(handle, args).map(Some)
            }
            _ => Ok(None),
        }
    }

    /// The small line with which a sheet is pulled up.
    fn handle(&mut self) -> Ui {
        let color = self.color("onSurfaceVariant").alpha(0.4);
        let line = Ui::space(vec![
            Mod::Width(32.0, false),
            Mod::Height(4.0, false),
            flat(color, &CIRCLE),
        ]);
        let around = vec![Mod::FillWidth(1.0), Mod::Padding([0.0, 22.0, 0.0, 22.0])];
        Ui::centered(around, vec![line])
    }

    /// Something that is on or off.
    fn toggle(&mut self, given: &Given, html: String, on: bool, args: &Args) -> Result<Val, Leave> {
        let mut mods = mods_of(given);
        if given.is("enabled", true) {
            if let Some(work) = given.get("onCheckedChange") {
                mods.push(Mod::On("click", work.clone(), Tell::Bool(!on)));
            }
            if let Some(work) = given.get("onClick") {
                mods.push(click(work));
            }
        } else {
            mods.push(Mod::Alpha(0.38));
        }
        let inside = Ui::new(Kind::Markup(html), Vec::new(), Vec::new());
        self.drawn(Ui::centered(mods, vec![inside]), args)
    }

    fn scaffold(&mut self, args: &Args) -> Result<Val, Leave> {
        let old = self.is_old();
        let given = args.named(if old {
            "modifier scaffoldState topBar bottomBar snackbarHost floatingActionButton \
             floatingActionButtonPosition isFloatingActionButtonDocked drawerContent \
             drawerGesturesEnabled drawerShape backgroundColor contentColor content"
        } else {
            "modifier topBar bottomBar snackbarHost floatingActionButton \
             floatingActionButtonPosition containerColor contentColor contentWindowInsets \
             content"
        });
        let color = own_color(&given, "containerColor", "")
            .or_else(|| own_color(&given, "backgroundColor", ""))
            .unwrap_or_else(|| self.color("background"));
        let on = own_color(&given, "contentColor", "").or_else(|| self.color_on(color));
        let on = on.unwrap_or_else(|| self.content_color());
        let mut mods = mods_of(&given);
        mods.extend([
            Mod::FillWidth(1.0),
            Mod::FillHeight(1.0),
            flat(color, &RECT),
        ]);
        let mut parts = self.colored(on, None, &mods, &given.val("topBar"), None, vec![])?;
        let bottom = self.colored(on, None, &mods, &given.val("bottomBar"), None, vec![])?;
        // The bars stand beside the page here, so it needs no room for them.
        let none = paddings(0.0, 0.0, 0.0, 0.0);
        let page = self.colored(on, None, &mods, &given.val("content"), None, vec![none])?;
        let mut middle = vec![Ui::stack(
            vec![Mod::FillWidth(1.0), Mod::FillHeight(1.0)],
            page,
        )];
        let button = self.colored(
            on,
            None,
            &mods,
            &given.val("floatingActionButton"),
            None,
            vec![],
        )?;
        if !button.is_empty() {
            let place = match given.val("floatingActionButtonPosition").word() {
                "Center" => "center",
                "Start" => "start",
                _ => "end",
            };
            middle.push(Ui::stack(
                vec![
                    Mod::Align(Some("end"), Some(place)),
                    Mod::Padding([16.0, 0.0, 16.0, 16.0]),
                ],
                button,
            ));
        }
        parts.push(Ui::stack(
            vec![Mod::Weight(1.0, true), Mod::FillWidth(1.0)],
            middle,
        ));
        parts.extend(bottom);
        if let Some(drawer) = given.get("drawerContent").cloned() {
            let state = given.val("scaffoldState").part("drawerState");
            let state = state.filter(|state| state.part("open").is_some_and(|open| open.is_true()));
            if let Some(state) = state {
                let inside = self.inside(&[], &drawer, scope_of("ColumnScope"), vec![])?;
                let surface = self.color("surface");
                let sheet = vec![
                    Mod::FillHeight(1.0),
                    Mod::Width(320.0, false),
                    flat(surface, &RECT),
                ];
                let close = Val::Reference(Rc::new((Some(state), "close".into())));
                self.above(
                    "drawer",
                    vec![Ui::column(sheet, 0.0, inside)],
                    Some(close),
                    None,
                );
            }
        }
        self.drawn(Ui::column(mods, 0.0, parts), args)
    }

    fn top_bar(&mut self, name: &str, args: &Args) -> Result<Val, Leave> {
        let old = self.is_old() && name == "TopAppBar";
        let given = args.named(if old {
            "title modifier navigationIcon actions backgroundColor contentColor elevation \
             contentPadding content"
        } else {
            "title modifier navigationIcon actions expandedHeight windowInsets colors \
             scrollBehavior subtitle"
        });
        let color = own_color(&given, "backgroundColor", "")
            .or_else(|| own_color(&given, "containerColor", "colors"))
            .unwrap_or_else(|| self.color(if old { "primary" } else { "surface" }));
        let ink = own_color(&given, "titleContentColor", "colors")
            .or_else(|| own_color(&given, "contentColor", ""));
        let ink = ink.unwrap_or_else(|| self.color(if old { "onPrimary" } else { "onSurface" }));
        let left = own_color(&given, "navigationIconContentColor", "colors").unwrap_or(ink);
        let right = own_color(&given, "actionIconContentColor", "colors");
        let right = right.unwrap_or_else(|| {
            if old {
                ink
            } else {
                self.color("onSurfaceVariant")
            }
        });
        let mut mods = mods_of(&given);
        mods.extend([flat(color, &RECT), Mod::FillWidth(1.0)]);
        if let Some(content) = given
            .get("content")
            .filter(|work| work.is_function())
            .cloned()
        {
            mods.extend([Mod::Height(56.0, false), Mod::Padding([4.0, 0.0, 4.0, 0.0])]);
            let children =
                self.colored(ink, None, &mods, &content, scope_of("RowScope"), vec![])?;
            return self.drawn(Ui::row(mods, 0.0, children), args);
        }
        let start = self.colored(left, None, &[], &given.val("navigationIcon"), None, vec![])?;
        let (style, below) = match name {
            "MediumTopAppBar" | "MediumFlexibleTopAppBar" => ("headlineSmall", 48.0),
            "LargeTopAppBar" | "LargeFlexibleTopAppBar" => ("headlineMedium", 88.0),
            _ if old => ("h6", 0.0),
            _ => ("titleLarge", 0.0),
        };
        let title = self.colored(ink, Some(style), &[], &given.val("title"), None, vec![])?;
        let end = self.colored(
            right,
            None,
            &[],
            &given.val("actions"),
            scope_of("RowScope"),
            vec![],
        )?;
        let inset = if start.is_empty() { 12.0 } else { 4.0 };
        let row = |parts: Vec<Ui>, high: f64| {
            let sides = Mod::Padding([4.0, 0.0, 4.0, 0.0]);
            Ui::row(
                vec![Mod::FillWidth(1.0), Mod::Height(high, false), sides],
                0.0,
                parts,
            )
        };
        let high = if old { 56.0 } else { 64.0 };
        if name.starts_with("Center") {
            let gap = Ui::space(vec![Mod::Weight(1.0, true)]);
            let mut parts = start;
            parts.push(gap);
            parts.extend(end);
            let middle = vec![
                Mod::Align(Some("center"), Some("center")),
                Mod::Padding([56.0, 0.0, 56.0, 0.0]),
            ];
            let children = vec![row(parts, high), Ui::stack(middle, title)];
            return self.drawn(Ui::stack(mods, children), args);
        }
        let mut parts = start;
        if below > 0.0 {
            parts.push(Ui::space(vec![Mod::Weight(1.0, true)]));
            parts.extend(end);
            let under = vec![
                Mod::FillWidth(1.0),
                Mod::AtLeast(None, Some(below)),
                Mod::Padding([16.0, 0.0, 16.0, if below > 60.0 { 28.0 } else { 24.0 }]),
            ];
            let title = Ui::new(Kind::Stack("end", "start"), under, title);
            return self.drawn(Ui::column(mods, 0.0, vec![row(parts, high), title]), args);
        }
        let middle = vec![Mod::Weight(1.0, true), Mod::Padding([inset, 0.0, 4.0, 0.0])];
        parts.push(Ui::stack(middle, title));
        parts.extend(end);
        self.drawn(Ui::stack(mods, vec![row(parts, high)]), args)
    }

    fn bar_item(&mut self, name: &str, args: &Args) -> Result<Val, Leave> {
        let given = args.named(
            "selected onClick icon modifier enabled label alwaysShowLabel colors \
             interactionSource selectedContentColor unselectedContentColor",
        );
        let old = name.starts_with("Bottom");
        let on = given.is("selected", false);
        let around = self.content_color();
        let ink = if old {
            let own = if on {
                "selectedContentColor"
            } else {
                "unselectedContentColor"
            };
            let or = if on { around } else { around.alpha(0.6) };
            own_color(&given, own, "").unwrap_or(or)
        } else {
            let own = if on {
                "selectedIconColor"
            } else {
                "unselectedIconColor"
            };
            own_color(&given, own, "colors").unwrap_or_else(|| {
                self.color(if on {
                    "onSecondaryContainer"
                } else {
                    "onSurfaceVariant"
                })
            })
        };
        let words = if old {
            ink
        } else {
            let own = if on {
                "selectedTextColor"
            } else {
                "unselectedTextColor"
            };
            own_color(&given, own, "colors")
                .unwrap_or_else(|| self.color(if on { "onSurface" } else { "onSurfaceVariant" }))
        };
        let icon = self.colored(ink, None, &[], &given.val("icon"), None, vec![])?;
        let mut parts = if old {
            icon
        } else {
            let pill = own_color(&given, "indicatorColor", "colors");
            let pill = pill.unwrap_or_else(|| self.color("secondaryContainer"));
            let mut mods = vec![
                Mod::Width(64.0, false),
                Mod::Height(32.0, false),
                Mod::Moves,
            ];
            if on {
                mods.push(flat(pill, &CIRCLE));
            }
            vec![Ui::centered(mods, icon)]
        };
        if given.get("label").is_some() && (on || given.is("alwaysShowLabel", true)) {
            let style = if old { "caption" } else { "labelMedium" };
            parts.extend(self.colored(
                words,
                Some(style),
                &[],
                &given.val("label"),
                None,
                vec![],
            )?);
        }
        let mut mods = if name == "NavigationRailItem" {
            Vec::new()
        } else {
            vec![Mod::Weight(1.0, true)]
        };
        mods.extend(mods_of(&given));
        if given.is("enabled", true) {
            mods.push(click(&given.val("onClick")));
        }
        mods.push(Mod::AtLeast(
            Some(48.0),
            Some(if old { 56.0 } else { 64.0 }),
        ));
        let line = Line {
            across: "center",
            along: "center",
            gap: if old { 2.0 } else { 4.0 },
            ..Line::new(true)
        };
        self.drawn(Ui::new(Kind::Line(line), mods, parts), args)
    }

    fn chip(&mut self, name: &str, args: &Args) -> Result<Val, Leave> {
        let selects = name.contains("Filter") || name.contains("Input");
        let given = args.named(if selects {
            "selected onClick label modifier enabled leadingIcon trailingIcon avatar shape \
             colors elevation border interactionSource"
        } else if name.contains("Suggestion") {
            "onClick label modifier enabled icon shape colors elevation border interactionSource"
        } else {
            "onClick label modifier enabled leadingIcon trailingIcon shape colors elevation \
             border interactionSource content"
        });
        let on = given.is("selected", false);
        let part = |given: &Given, plain: &str, chosen: &str| {
            own_color(given, if on { chosen } else { plain }, "colors")
        };
        let color = part(&given, "containerColor", "selectedContainerColor").unwrap_or_else(|| {
            if on {
                self.color("secondaryContainer")
            } else if name.starts_with("Elevated") {
                self.color("surfaceContainerLow")
            } else {
                Color::known("Transparent").unwrap_or(Color::NONE)
            }
        });
        let ink = part(&given, "labelColor", "selectedLabelColor").unwrap_or_else(|| {
            self.color(match (on, selects || name.contains("Suggestion")) {
                (true, _) => "onSecondaryContainer",
                (_, true) => "onSurfaceVariant",
                _ => "onSurface",
            })
        });
        let shape = given.get("shape").map_or(round(8.0), shape_of);
        let shadow = if name.starts_with("Elevated") {
            1.0
        } else {
            0.0
        };
        let mut mods = self.surface(&given, &shape, color, shadow);
        let has_line = args.has("border") || on || shadow > 0.0;
        if !has_line {
            let line = Paint::Flat(self.color("outlineVariant"));
            mods.push(Mod::Border(1.0, line, shape));
        }
        let icon = ["avatar", "leadingIcon", "icon"]
            .iter()
            .find_map(|name| given.get(name))
            .cloned();
        let tint = if selects { ink } else { self.color("primary") };
        let mut parts = self.colored(tint, None, &[], &icon.unwrap_or(Val::Null), None, vec![])?;
        let end = self.colored(ink, None, &[], &given.val("trailingIcon"), None, vec![])?;
        let sides = [
            if parts.is_empty() { 16.0 } else { 8.0 },
            0.0,
            if end.is_empty() { 16.0 } else { 8.0 },
            0.0,
        ];
        mods.extend([Mod::Height(32.0, false), Mod::Padding(sides)]);
        let label = given
            .get("label")
            .or(given.get("content"))
            .cloned()
            .unwrap_or(Val::Null);
        parts.extend(self.colored(
            ink,
            Some("labelLarge"),
            &[],
            &label,
            scope_of("RowScope"),
            vec![],
        )?);
        parts.extend(end);
        let line = Line {
            across: "center",
            along: "center",
            gap: 8.0,
            ..Line::new(false)
        };
        self.drawn(Ui::new(Kind::Line(line), mods, parts), args)
    }

    fn alert(&mut self, args: &Args) -> Result<Val, Leave> {
        let given = args.named(
            "onDismissRequest confirmButton modifier dismissButton icon title text shape \
             containerColor iconContentColor titleContentColor textContentColor tonalElevation \
             properties buttons content",
        );
        let away = given.get("onDismissRequest").cloned();
        if let Some(content) = given.get("content").cloned() {
            let children = self.inside(&[], &content, None, vec![])?;
            let mut mods = vec![
                Mod::AtLeast(Some(280.0), None),
                Mod::AtMost(Some(560.0), None),
            ];
            mods.extend(mods_of(&given));
            self.above("dialog", vec![Ui::stack(mods, children)], away, None);
            return Ok(Val::Unit);
        }
        let color = own_color(&given, "containerColor", "");
        let color = color.unwrap_or_else(|| self.color("surfaceContainerHigh"));
        let shape = given.get("shape").map_or(round(28.0), shape_of);
        let mut mods = mods_of(&given);
        mods.extend([
            Mod::AtLeast(Some(280.0), None),
            Mod::AtMost(Some(560.0), None),
            Mod::Clip(shape.clone()),
            flat(color, &shape),
            Mod::Padding([24.0; 4]),
        ]);
        let mut parts = Vec::new();
        let ink = self.color("secondary");
        let icon = self.colored(ink, None, &[], &given.val("icon"), None, vec![])?;
        let has_icon = !icon.is_empty();
        if has_icon {
            let mods = vec![Mod::FillWidth(1.0), Mod::Padding([0.0, 0.0, 0.0, 16.0])];
            parts.push(Ui::centered(mods, icon));
        }
        for (name, style, ink, gap) in [
            ("title", "headlineSmall", "onSurface", 16.0),
            ("text", "bodyMedium", "onSurfaceVariant", 24.0),
        ] {
            let ink = own_color(&given, &format!("{name}ContentColor"), "")
                .unwrap_or_else(|| self.color(ink));
            let style = if self.is_old() {
                if name == "title" {
                    "h6"
                } else {
                    "body2"
                }
            } else {
                style
            };
            let children = self.colored(ink, Some(style), &[], &given.val(name), None, vec![])?;
            if !children.is_empty() {
                let across = if has_icon && name == "title" {
                    "center"
                } else {
                    "start"
                };
                let mods = vec![Mod::FillWidth(1.0), Mod::Padding([0.0, 0.0, 0.0, gap])];
                parts.push(Ui::new(Kind::Stack("start", across), mods, children));
            }
        }
        let ink = self.color("primary");
        let mut buttons = Vec::new();
        for name in ["buttons", "dismissButton", "confirmButton"] {
            buttons.extend(self.colored(
                ink,
                Some("labelLarge"),
                &[],
                &given.val(name),
                None,
                vec![],
            )?);
        }
        let line = Line {
            along: "end",
            across: "center",
            gap: 8.0,
            wraps: Some(12.0),
            ..Line::new(false)
        };
        parts.push(Ui::new(
            Kind::Line(line),
            vec![Mod::FillWidth(1.0)],
            buttons,
        ));
        self.above("dialog", vec![Ui::column(mods, 0.0, parts)], away, None);
        Ok(Val::Unit)
    }

    fn text_field(&mut self, name: &str, args: &Args) -> Result<Val, Leave> {
        let is_state = args.has("state") || args.first().is_thing("TextFieldState");
        let given = args.named(if is_state {
            "state modifier enabled readOnly textStyle labelPosition label placeholder \
             leadingIcon trailingIcon prefix suffix supportingText isError inputTransformation \
             outputTransformation keyboardOptions onKeyboardAction lineLimits onTextLayout \
             scrollState shape colors contentPadding interactionSource"
        } else {
            "value onValueChange modifier enabled readOnly textStyle label placeholder \
             leadingIcon trailingIcon prefix suffix supportingText isError \
             visualTransformation keyboardOptions keyboardActions singleLine maxLines minLines \
             interactionSource shape colors"
        });
        let lined = name.starts_with("Outlined");
        let wrong = given.is("isError", false);
        let style = given.val("textStyle");
        let ink = own_color(&given, "unfocusedTextColor", "colors")
            .or_else(|| own_color(&given, "focusedTextColor", "colors"))
            .or_else(|| own_color(&given, "textColor", "colors"))
            .unwrap_or_else(|| self.color("onSurface"));
        let base = self.type_style(if self.is_old() { "body1" } else { "bodyLarge" });
        let color = Val::thing("TextStyle", vec![("color", Val::Color(ink))]);
        let looks = self.merged(&self.merged(&base, &color), &style);
        let field = self.field(&given, &looks);
        let is_empty = field.value.is_empty();
        let one_line = field.one_line;
        let grey = self.color(if wrong { "error" } else { "onSurfaceVariant" });
        let input = Ui::new(
            Kind::Field(Box::new(field)),
            vec![Mod::FillWidth(1.0)],
            Vec::new(),
        );
        // With a label, the words that stand in for the missing ones only show while typing.
        let label = given.get("label").cloned();
        let mut middle = Vec::new();
        let floats = !is_empty;
        if let Some(label) = &label {
            let style = if floats { "bodySmall" } else { "bodyLarge" };
            let label = self.colored(grey, Some(style), &[], label, None, vec![])?;
            let mut mods = vec![Mod::Moves];
            if floats && lined {
                mods.push(Mod::Offset(0.0, -8.0));
            }
            middle.push(Ui::stack(mods, label));
        }
        if label.is_none() || floats {
            let mut both = Vec::new();
            if is_empty {
                let hint = given.val("placeholder");
                let hint = self.colored(grey, Some("bodyLarge"), &[], &hint, None, vec![])?;
                both.push(Ui::stack(
                    vec![Mod::Align(Some("center"), Some("start"))],
                    hint,
                ));
            }
            both.push(input);
            let mut line = self.colored(
                grey,
                Some("bodyLarge"),
                &[],
                &given.val("prefix"),
                None,
                vec![],
            )?;
            line.push(Ui::stack(vec![Mod::Weight(1.0, true)], both));
            line.extend(self.colored(
                grey,
                Some("bodyLarge"),
                &[],
                &given.val("suffix"),
                None,
                vec![],
            )?);
            middle.push(Ui::row(vec![Mod::FillWidth(1.0)], 0.0, line));
        } else {
            // The field lies under its label, so that a touch reaches it.
            let under = input.with(vec![Mod::MatchParent]);
            let label = middle.pop().unwrap_or_else(|| Ui::space(Vec::new()));
            middle.push(Ui::stack(vec![Mod::FillWidth(1.0)], vec![label, under]));
        }
        let lead = self.colored(grey, None, &[], &given.val("leadingIcon"), None, vec![])?;
        let trail = self.colored(grey, None, &[], &given.val("trailingIcon"), None, vec![])?;
        let back = own_color(&given, "unfocusedContainerColor", "colors")
            .or_else(|| own_color(&given, "containerColor", "colors"));
        let line = own_color(
            &given,
            if lined {
                "unfocusedBorderColor"
            } else {
                "unfocusedIndicatorColor"
            },
            "colors",
        );
        let mut mods = vec![Mod::AtLeast(Some(280.0), Some(56.0))];
        let shape = given
            .get("shape")
            .map_or(if lined { round(4.0) } else { TOP_4 }, shape_of);
        let error = self.color("error");
        if lined {
            let line = line.unwrap_or_else(|| self.color("outline"));
            if let Some(back) = back {
                mods.push(flat(back, &shape));
            }
            let line = if wrong { error } else { line };
            mods.push(Mod::Border(1.0, Paint::Flat(line), shape));
        } else {
            let back = back.unwrap_or_else(|| self.color("surfaceContainerHighest"));
            mods.extend([Mod::Clip(shape.clone()), flat(back, &shape)]);
        }
        let start = if lead.is_empty() { 16.0 } else { 12.0 };
        let end = if trail.is_empty() { 16.0 } else { 12.0 };
        let top = if one_line || label.is_some() {
            8.0
        } else {
            16.0
        };
        mods.push(Mod::Padding([start, top, end, top]));
        let mut parts = lead;
        parts.push(Ui::column(vec![Mod::Weight(1.0, true)], 0.0, middle));
        parts.extend(trail);
        let mut whole = vec![Ui::row(mods, 16.0, parts).with(vec![Mod::FillWidth(1.0)])];
        if !lined {
            let line = line.unwrap_or_else(|| self.color("onSurfaceVariant"));
            let line = if wrong { error } else { line };
            whole.push(Ui::space(vec![
                Mod::FillWidth(1.0),
                Mod::Height(1.0, false),
                flat(line, &RECT),
            ]));
        }
        let under = self.colored(
            grey,
            Some("bodySmall"),
            &[],
            &given.val("supportingText"),
            None,
            vec![],
        )?;
        if !under.is_empty() {
            whole.push(Ui::stack(vec![Mod::Padding([16.0, 4.0, 16.0, 0.0])], under));
        }
        let mut around = mods_of(&given);
        around.push(Mod::Width(280.0, false));
        self.drawn(Ui::column(around, 0.0, whole), args)
    }

    fn search_bar(&mut self, args: &Args) -> Result<Val, Leave> {
        let given = args.named(
            "inputField expanded onExpandedChange modifier shape colors tonalElevation \
             shadowElevation windowInsets query onQueryChange onSearch active onActiveChange \
             enabled placeholder leadingIcon trailingIcon content",
        );
        let color = own_color(&given, "containerColor", "colors");
        let color = color.unwrap_or_else(|| self.color("surfaceContainerHigh"));
        let mut mods = mods_of(&given);
        mods.extend([
            Mod::Height(56.0, false),
            Mod::AtLeast(Some(360.0), None),
            Mod::Clip(CIRCLE),
            flat(color, &CIRCLE),
        ]);
        if let Some(input) = given.get("inputField").cloned() {
            let children = self.inside(&mods, &input, None, vec![])?;
            return self.drawn(Ui::centered(mods, children), args);
        }
        self.search_field(args, mods)
    }

    /// What is typed into a search bar, with the pictures at its sides.
    pub(super) fn search_field(&mut self, args: &Args, mut mods: Vec<Mod>) -> Result<Val, Leave> {
        let given = args.named(
            "query onQueryChange onSearch expanded onExpandedChange modifier enabled \
             placeholder leadingIcon trailingIcon textFieldState",
        );
        mods.push(Mod::Padding([4.0, 0.0, 4.0, 0.0]));
        let grey = self.color("onSurfaceVariant");
        let mut parts = self.colored(grey, None, &[], &given.val("leadingIcon"), None, vec![])?;
        let mut both = Vec::new();
        let state = given.get("textFieldState").cloned();
        let query = match &state {
            Some(state) => state.part("text").unwrap_or(Val::Null),
            None => given.val("query"),
        };
        if query.shown().is_empty() || query.is_nothing() {
            both = self.colored(
                grey,
                Some("bodyLarge"),
                &[],
                &given.val("placeholder"),
                None,
                vec![],
            )?;
        }
        let mut plain = Args::default();
        plain.all.push((Some("singleLine".into()), Val::Bool(true)));
        match state {
            Some(state) => plain.all.push((Some("state".into()), state)),
            None => plain.all.extend([
                (Some("value".into()), query),
                (Some("onValueChange".into()), given.val("onQueryChange")),
            ]),
        }
        let looks = self.type_style("bodyLarge");
        let field = self.field(&plain.named("value onValueChange singleLine state enabled readOnly keyboardOptions keyboardActions visualTransformation maxLines minLines"), &looks);
        both.push(Ui::new(
            Kind::Field(Box::new(field)),
            vec![Mod::FillWidth(1.0)],
            Vec::new(),
        ));
        parts.push(Ui::new(
            Kind::Stack("center", "start"),
            vec![Mod::Weight(1.0, true)],
            both,
        ));
        parts.extend(self.colored(grey, None, &[], &given.val("trailingIcon"), None, vec![])?);
        for (at, part) in parts.iter_mut().enumerate() {
            if at != 1 && !matches!(part.kind, Kind::Stack(..)) {
                let icon = std::mem::replace(part, Ui::space(Vec::new()));
                *part = Ui::centered(vec![Mod::AtLeast(Some(48.0), None)], vec![icon]);
            }
        }
        self.drawn(Ui::row(mods, 0.0, parts), args)
    }
}

/// `CardDefaults.cardElevation(…)` and other numbers of Material.
pub fn default_of(owner: &str, name: &str) -> Option<Val> {
    Some(match (owner, name) {
        ("ButtonDefaults", "IconSpacing") => Val::Dp(8.0),
        ("ButtonDefaults", "IconSize") => Val::Dp(18.0),
        ("ButtonDefaults", "MinHeight") => Val::Dp(40.0),
        ("ButtonDefaults", "MinWidth") => Val::Dp(58.0),
        ("ButtonDefaults", "ContentPadding") => paddings(24.0, 8.0, 24.0, 8.0),
        ("ButtonDefaults", "TextButtonContentPadding") => paddings(12.0, 8.0, 12.0, 8.0),
        ("ButtonDefaults", "ButtonWithIconContentPadding") => paddings(16.0, 8.0, 24.0, 8.0),
        ("AssistChipDefaults" | "FilterChipDefaults" | "InputChipDefaults", "IconSize") => {
            Val::Dp(18.0)
        }
        ("SwitchDefaults", "IconSize") => Val::Dp(16.0),
        ("ListItemDefaults", "Elevation") => Val::Dp(0.0),
        ("DividerDefaults", "Thickness") => Val::Dp(1.0),
        ("TopAppBarDefaults", "TopAppBarExpandedHeight") => Val::Dp(64.0),
        ("NavigationBarDefaults", "Elevation") => Val::Dp(3.0),
        ("DrawerDefaults", "MaximumDrawerWidth") => Val::Dp(360.0),
        ("ProgressIndicatorDefaults", "CircularStrokeWidth") => Val::Dp(4.0),
        _ => return None,
    })
}
