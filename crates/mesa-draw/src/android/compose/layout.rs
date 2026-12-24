//! Boxes, rows, columns, lists and pages, and everything that stands above the page.

use std::rc::Rc;

use super::super::color::Color;
use super::super::library::{given, list::size_of, thing_of};
use super::super::modifier::{Mod, Paint, RECT};
use super::super::run::{Leave, Run};
use super::super::scope::Scope;
use super::super::value::{Args, Given, Val};
use super::modify::{places, sides, sides_of};
use super::number_of;
use super::paint::{brush_call, paint_of, scale_of, shape_call};
use super::ui::{Kind, Line, Room, Ui};

/// So many things of a list are shown. Nobody scrolls further in a design.
const MOST: usize = 48;

/// Something above the page.
pub struct Above {
    /// The class that says where it stands.
    pub look: &'static str,
    pub children: Vec<Ui>,
    /// What a touch beside it does.
    pub away: Option<Val>,
    /// The number of the mark in the page that it belongs to.
    pub mark: Option<u64>,
}

/// How things stand along a line, and the gap between them.
pub fn along(value: &Val) -> (&'static str, f64) {
    let word = |value: &Val| match value.word() {
        "Bottom" | "End" | "BottomEnd" => "end",
        "Center" | "CenterVertically" | "CenterHorizontally" => "center",
        "SpaceBetween" => "space-between",
        "SpaceEvenly" => "space-evenly",
        "SpaceAround" => "space-around",
        _ => "start",
    };
    if value.is_thing("spacedBy") {
        let gap = given(value, "space", 0).and_then(|gap| gap.float());
        let to = given(value, "alignment", 1).map_or("start", |to| word(&to));
        return (to, gap.unwrap_or(0.0));
    }
    if value.is_thing("aligned") {
        return (
            given(value, "alignment", 0).map_or("start", |to| word(&to)),
            0.0,
        );
    }
    (word(value), 0.0)
}

fn line(down: bool, given: &Given) -> Line {
    let (arrangement, alignment) = if down {
        ("verticalArrangement", "horizontalAlignment")
    } else {
        ("horizontalArrangement", "verticalAlignment")
    };
    let (along, gap) = along(&given.val(arrangement));
    let (v, h) = places(&given.val(alignment));
    Line {
        along,
        gap,
        across: if down { h } else { v }.unwrap_or("start"),
        ..Line::new(down)
    }
}

pub fn mods_of(given: &Given) -> Vec<Mod> {
    match given.get("modifier") {
        Some(Val::Modifier(mods)) => mods.to_vec(),
        _ => Vec::new(),
    }
}

fn scope_of(name: &str) -> Option<Val> {
    Some(Val::thing(name, Vec::new()))
}

impl Run {
    /// What libraries of Compose have under a name: `Brush.verticalGradient(…)`.
    pub(crate) fn compose_lib(
        &mut self,
        last: &str,
        name: &str,
        args: &Args,
    ) -> Result<Option<Val>, Leave> {
        Ok(Some(match (last, name) {
            ("Brush" | "Companion", _) => return Ok(brush_call(name, args)),
            ("Arrangement", _) | ("ColorFilter", "tint") => thing_of(name, args),
            ("PathEffect", "dashPathEffect") => thing_of("dash", args),
            ("ImageVector", "vectorResource") => args.last(),
            ("ImageVector", "Builder") => {
                let names =
                    "name defaultWidth defaultHeight viewportWidth viewportHeight tintColor";
                let given = args.named(names);
                let part = |name| (name, given.val(name));
                Val::thing(
                    "Vector builder",
                    vec![
                        part("defaultWidth"),
                        part("defaultHeight"),
                        part("viewportWidth"),
                        part("viewportHeight"),
                        ("lines", Val::text("")),
                    ],
                )
            }
            ("AnnotatedString", "Builder") => Val::thing(
                "Words",
                vec![("html", Val::text("")), ("text", Val::text(""))],
            ),
            ("TabRowDefaults", _) => Val::Unit,
            ("GridItemSpan", _) => thing_of(name, args),
            ("SearchBarDefaults", "InputField") if self.ui.drawing => {
                let given = args.named("modifier");
                let mut mods = mods_of(&given);
                mods.push(Mod::AtLeast(None, Some(56.0)));
                return self.search_field(args, mods).map(Some);
            }
            _ => return Ok(None),
        }))
    }

    /// `name(…)`, if it makes something for the interface or is a part of it.
    pub(super) fn compose_part(
        &mut self,
        name: &str,
        args: &Args,
        scope: &Rc<Scope>,
    ) -> Result<Option<Val>, Leave> {
        if let Some(value) = shape_call(name, args) {
            return Ok(Some(value));
        }
        match name {
            "PaddingValues" | "WindowInsets" => {
                let [start, top, end, bottom] = sides(args);
                return Ok(Some(paddings(start, top, end, bottom)));
            }
            "Color" => return Ok(Some(Val::Color(color_call(args)))),
            "Path" => return Ok(Some(Val::thing("Path", vec![("d", Val::text(""))]))),
            "painterResource" | "imageResource" | "vectorResource" => {
                return Ok(Some(
                    args.named("resource id")
                        .get("id")
                        .cloned()
                        .unwrap_or(args.last()),
                ));
            }
            "rememberVectorPainter"
            | "rememberAsyncImagePainter"
            | "rememberImagePainter"
            | "rememberUpdatedImage" => {
                return Ok(Some(args.first()));
            }
            "movableContentOf" | "movableContentWithReceiverOf" => return Ok(Some(args.last())),
            _ => {}
        }
        if let Some(value) = self.words_call(name, args)? {
            return Ok(Some(value));
        }
        if let Some(value) = self.entry_call(name, args)? {
            return Ok(Some(value));
        }
        if let Some(value) = self.theme_call(name, args)? {
            return Ok(Some(value));
        }
        if !self.ui.drawing {
            return Ok(None);
        }
        if let Some(value) = self.foundation(name, args, scope)? {
            return Ok(Some(value));
        }
        if let Some(value) = self.nav_call(name, args, scope)? {
            return Ok(Some(value));
        }
        self.material(name, args)
    }

    fn foundation(
        &mut self,
        name: &str,
        args: &Args,
        scope: &Rc<Scope>,
    ) -> Result<Option<Val>, Leave> {
        let known = match name {
            "Column" | "Row" => {
                let down = name == "Column";
                let given = args.named(if down {
                    "modifier verticalArrangement horizontalAlignment content"
                } else {
                    "modifier horizontalArrangement verticalAlignment content"
                });
                let mods = mods_of(&given);
                let this = scope_of(if down { "ColumnScope" } else { "RowScope" });
                let children = self.inside(&mods, &given.val("content"), this, Vec::new())?;
                self.drawn(
                    Ui::new(Kind::Line(line(down, &given)), mods, children),
                    args,
                )
            }
            "FlowRow" | "FlowColumn" | "ContextualFlowRow" => {
                let down = name == "FlowColumn";
                let given = args.named(if down {
                    "modifier verticalArrangement horizontalArrangement itemHorizontalAlignment \
                     maxItemsInEachColumn maxLines overflow content"
                } else {
                    "modifier horizontalArrangement verticalArrangement itemVerticalAlignment \
                     maxItemsInEachRow maxLines overflow content"
                });
                let mods = mods_of(&given);
                let this = scope_of("FlowRowScope");
                let children = self.inside(&mods, &given.val("content"), this, Vec::new())?;
                let other = if down {
                    "horizontalArrangement"
                } else {
                    "verticalArrangement"
                };
                let line = Line {
                    wraps: Some(along(&given.val(other)).1),
                    ..line(down, &given)
                };
                self.drawn(Ui::new(Kind::Line(line), mods, children), args)
            }
            "Box" => {
                let given = args.named("modifier contentAlignment propagateMinConstraints content");
                let mods = mods_of(&given);
                let this = scope_of("BoxScope");
                let children = self.inside(&mods, &given.val("content"), this, Vec::new())?;
                let (down, across) = places(&given.val("contentAlignment"));
                let kind = Kind::Stack(down.unwrap_or("start"), across.unwrap_or("start"));
                self.drawn(Ui::new(kind, mods, children), args)
            }
            "BoxWithConstraints" => {
                let given = args.named("modifier contentAlignment propagateMinConstraints content");
                let mods = mods_of(&given);
                let Room { w, h } = self.room().within(&mods);
                let dp = |n: Option<f64>| Val::Dp(n.unwrap_or(f64::INFINITY));
                let px = |n: Option<f64>| {
                    let px = n.map(|n| n * super::super::library::number::DENSITY);
                    Val::Int(px.map_or(i64::from(i32::MAX), |px| px as i64))
                };
                let limits = Val::thing(
                    "Constraints",
                    vec![
                        ("maxWidth", px(w)),
                        ("maxHeight", px(h)),
                        ("minWidth", Val::Int(0)),
                        ("minHeight", Val::Int(0)),
                    ],
                );
                let this = Val::thing(
                    "BoxWithConstraintsScope",
                    vec![
                        ("maxWidth", dp(w)),
                        ("maxHeight", dp(h)),
                        ("minWidth", Val::Dp(0.0)),
                        ("minHeight", Val::Dp(0.0)),
                        ("constraints", limits),
                    ],
                );
                let children = self.inside(&mods, &given.val("content"), Some(this), Vec::new())?;
                let (down, across) = places(&given.val("contentAlignment"));
                let kind = Kind::Stack(down.unwrap_or("start"), across.unwrap_or("start"));
                self.drawn(Ui::new(kind, mods, children), args)
            }
            "Spacer" => {
                let mods = mods_of(&args.named("modifier"));
                self.drawn(Ui::space(mods), args)
            }
            "Canvas" => {
                let given = args.named("modifier contentDescription onDraw");
                let mods = mods_of(&given);
                self.drawn(
                    Ui::new(Kind::Canvas(given.val("onDraw")), mods, Vec::new()),
                    args,
                )
            }
            "LazyColumn" | "LazyRow" => {
                let down = name == "LazyColumn";
                let given = args.named(if down {
                    "modifier state contentPadding reverseLayout verticalArrangement \
                     horizontalAlignment flingBehavior userScrollEnabled content"
                } else {
                    "modifier state contentPadding reverseLayout horizontalArrangement \
                     verticalAlignment flingBehavior userScrollEnabled content"
                });
                let mods = lazy_mods(&given, down);
                let list = Val::thing("Lazy list", vec![("columns", Val::Int(1))]);
                let children = self.inside(&mods, &given.val("content"), Some(list), Vec::new())?;
                let line = Line {
                    turned: given.is("reverseLayout", false),
                    ..line(down, &given)
                };
                self.drawn(Ui::new(Kind::Line(line), mods, children), args)
            }
            "LazyVerticalGrid" | "LazyVerticalStaggeredGrid" => {
                let given = args.named(
                    "columns modifier state contentPadding reverseLayout verticalArrangement \
                     horizontalArrangement flingBehavior userScrollEnabled content \
                     verticalItemSpacing",
                );
                let mods = lazy_mods(&given, true);
                let room = self.room().within(&mods).w.unwrap_or(360.0);
                let across = along(&given.val("horizontalArrangement")).1;
                let down = along(&given.val("verticalArrangement")).1;
                let down = given.float("verticalItemSpacing").unwrap_or(down);
                let (columns, count) = columns_of(&given.val("columns"), room, across);
                let list = Val::thing("Lazy list", vec![("columns", Val::Int(count))]);
                let one = (room - across * (count - 1) as f64) / count as f64;
                self.ui.room.push(Room {
                    w: Some(one),
                    h: None,
                });
                let children = self.inside(&[], &content_of(args, &given), Some(list), Vec::new());
                self.ui.room.pop();
                self.drawn(
                    Ui::new(Kind::Grid(columns, down, across), mods, children?),
                    args,
                )
            }
            "LazyHorizontalGrid" | "LazyHorizontalStaggeredGrid" => {
                let given = args.named(
                    "rows modifier state contentPadding reverseLayout horizontalArrangement \
                     verticalArrangement flingBehavior userScrollEnabled content",
                );
                let mods = lazy_mods(&given, false);
                let across = along(&given.val("horizontalArrangement")).1;
                let down = along(&given.val("verticalArrangement")).1;
                let count = given
                    .get("rows")
                    .and_then(|rows| super::super::library::given(rows, "count", 0));
                let count = count.and_then(|n| n.int()).unwrap_or(2).max(1);
                let list = Val::thing("Lazy list", vec![("columns", Val::Int(count))]);
                let children = self.inside(&mods, &given.val("content"), Some(list), Vec::new())?;
                // From top to bottom first, as many as there are rows.
                let rows = format!("rows {count}");
                self.drawn(
                    Ui::new(Kind::Grid(rows, down, across), mods, children),
                    args,
                )
            }
            "HorizontalPager" | "VerticalPager" => return self.pager(name, args).map(Some),
            "HorizontalUncontainedCarousel"
            | "HorizontalMultiBrowseCarousel"
            | "HorizontalCenteredHeroCarousel" => {
                let given = args.named(match name {
                    "HorizontalUncontainedCarousel" => {
                        "state itemWidth modifier itemSpacing flingBehavior userScrollEnabled \
                         minSmallItemWidth maxSmallItemWidth contentPadding content"
                    }
                    "HorizontalMultiBrowseCarousel" => {
                        "state preferredItemWidth modifier itemSpacing flingBehavior \
                         userScrollEnabled minSmallItemWidth maxSmallItemWidth contentPadding content"
                    }
                    _ => {
                        "state modifier maxItemWidth itemSpacing flingBehavior userScrollEnabled \
                         minSmallItemWidth maxSmallItemWidth contentPadding content"
                    }
                });
                let mut mods = mods_of(&given);
                mods.push(Mod::Scroll(false));
                mods.push(Mod::Padding(sides_of(&given.val("contentPadding"))));
                let count = match given.val("state").part("itemCount") {
                    Some(count) if count.is_function() => self.call(&count, Args::default())?,
                    count => count.unwrap_or(Val::Null),
                };
                let wide = ["itemWidth", "preferredItemWidth", "maxItemWidth"];
                let wide = wide
                    .iter()
                    .find_map(|part| given.float(part))
                    .unwrap_or(280.0);
                let this = Val::thing("CarouselItemScope", Vec::new());
                let content = given.val("content");
                let mut children = Vec::new();
                for at in 0..count.int().unwrap_or(0).clamp(0, 50) {
                    let around = vec![Mod::Width(wide, true)];
                    let inside = self.group(at as u64, |run| {
                        run.inside(&around, &content, Some(this.clone()), vec![Val::Int(at)])
                    })?;
                    children.push(Ui::stack(around, inside));
                }
                let gap = given.float("itemSpacing").unwrap_or(0.0);
                self.drawn(Ui::row(mods, gap, children), args)
            }
            "Image"
            | "AsyncImage"
            | "SubcomposeAsyncImage"
            | "GlideImage"
            | "CoilImage"
            | "KamelImage"
            | "NetworkImage" => {
                let given = args.named(if name == "Image" {
                    "painter contentDescription modifier alignment contentScale alpha colorFilter \
                     imageVector bitmap"
                } else {
                    "model contentDescription modifier contentScale alignment alpha colorFilter \
                     imageLoader placeholder error fallback content"
                });
                let from = ["painter", "imageVector", "bitmap", "model"];
                let from = from.iter().find_map(|name| given.get(name)).cloned();
                let tint = given.get("colorFilter").and_then(|filter| {
                    super::super::library::given(filter, "color", 0)
                        .as_ref()
                        .and_then(paint_of)
                });
                let mut mods = mods_of(&given);
                if let Some(alpha) = given.float("alpha").filter(|alpha| *alpha < 1.0) {
                    mods.push(Mod::Alpha(alpha));
                }
                if let Some(label) = given.text("contentDescription") {
                    mods.push(Mod::Label(label));
                }
                let fit = scale_of(&given.val("contentScale"));
                let tint = tint.map(|tint| tint.color());
                let from = from.unwrap_or(Val::Null);
                let from = match (&from, given.get("placeholder").or(given.get("error"))) {
                    // Pictures from the internet are not loaded, so the app's own stand in.
                    (Val::Text(address), Some(other)) if address.starts_with("http") => {
                        other.clone()
                    }
                    _ => from,
                };
                let kind = self.picture(&from, fit, tint);
                self.drawn(Ui::new(kind, mods, Vec::new()), args)
            }
            "Icon" => {
                let given =
                    args.named("imageVector contentDescription modifier tint painter bitmap");
                let from = ["imageVector", "painter", "bitmap"];
                let from = from.iter().find_map(|name| given.get(name)).cloned();
                let tint = match given.get("tint") {
                    Some(Val::Color(color)) => *color,
                    _ => self.content_color(),
                };
                let mut mods = mods_of(&given);
                mods.push(Mod::AtLeast(None, None));
                if let Some(label) = given.text("contentDescription") {
                    mods.push(Mod::Label(label));
                }
                let tint = (!tint.none).then_some(tint);
                let kind = self.picture(&from.unwrap_or(Val::Null), "contain", tint);
                // `Color.Unspecified` leaves the colors as they are.
                let has_size = mods.iter().any(|one| {
                    matches!(
                        one,
                        Mod::Width(..) | Mod::Height(..) | Mod::FillWidth(_) | Mod::Aspect(_)
                    )
                });
                if !has_size {
                    let (w, h) = match &kind {
                        Kind::Lines(_, size, ..) => *size,
                        _ => (24.0, 24.0),
                    };
                    mods.extend([Mod::Width(w, false), Mod::Height(h, false)]);
                }
                self.drawn(Ui::new(kind, mods, Vec::new()), args)
            }
            "AnimatedVisibility" => {
                let given = args
                    .named("visible modifier enter exit label visibleState targetState content");
                let visible = match given.val("visible") {
                    _ if given.get("visibleState").is_some() => {
                        let state = given.val("visibleState");
                        self.member(&state, "targetState", scope)?.is_true()
                    }
                    Val::Closure(ask) => {
                        // `transition.AnimatedVisibility({ it })`
                        let state = args.first();
                        self.call(&Val::Closure(ask), Args::of(vec![state]))?
                            .is_true()
                    }
                    other => other.is_true() || given.get("visible").is_none(),
                };
                if !visible {
                    return Ok(Some(Val::Unit));
                }
                let mut mods = mods_of(&given);
                mods.insert(0, Mod::Appears);
                let this = scope_of("AnimatedVisibilityScope");
                let children = self.inside(&mods, &given.val("content"), this, Vec::new())?;
                // More than one thing in it stand below each other in a column.
                let ui = if children.len() > 1 {
                    Ui::column(mods, 0.0, children)
                } else {
                    Ui::stack(mods, children)
                };
                self.drawn(ui, args)
            }
            "NavDisplay" => return self.nav_display(args).map(Some),
            "SharedTransitionLayout" | "SharedTransitionScope" | "LookaheadScope" => {
                let given = args.named("modifier content");
                let mods = mods_of(&given);
                let this = Val::thing("SharedTransitionScope", Vec::new());
                let around = vec![Val::Modifier(Rc::new(Vec::new()))];
                let children = self.inside(&mods, &args.last(), Some(this), around)?;
                self.drawn(Ui::stack(mods, children), args)
            }
            "AnimatedContent" | "Crossfade" => {
                let given = args.named(
                    "targetState modifier transitionSpec contentAlignment animationSpec label \
                     contentKey content",
                );
                let target = given.val("targetState");
                let name = number_of(self.written(&target));
                let mut mods = mods_of(&given);
                mods.insert(0, Mod::Appears);
                let content = given.val("content");
                let children = self.group(name, |run| {
                    run.inside(
                        &mods,
                        &content,
                        scope_of("AnimatedContentScope"),
                        vec![target],
                    )
                })?;
                let (down, across) = places(&given.val("contentAlignment"));
                let kind = Kind::Stack(down.unwrap_or("start"), across.unwrap_or("start"));
                self.drawn(Ui::new(kind, mods, children), args)
            }
            _ if name.contains("PaneScaffold") => return self.panes(name, args).map(Some),
            "Layout" | "SubcomposeLayout" => {
                // How it places its content is worked out from sizes that only the phone knows.
                let given = args.named("content modifier measurePolicy");
                let mods = mods_of(&given);
                let children = self.inside(&mods, &given.val("content"), None, Vec::new())?;
                // Something low is a bar, with its parts side by side.
                let is_bar = mods
                    .iter()
                    .any(|one| matches!(one, Mod::Height(high, _) if *high < 100.0));
                if is_bar && children.len() > 1 {
                    let part = |child| Ui::stack(vec![Mod::Weight(1.0, true)], vec![child]);
                    let children = children.into_iter().map(part).collect();
                    return self.drawn(Ui::row(mods, 0.0, children), args).map(Some);
                }
                self.drawn(Ui::column(mods, 0.0, children), args)
            }
            "SelectionContainer" | "DisableSelection" => {
                let given = args.named("modifier content");
                let mods = mods_of(&given);
                let children = self.inside(&mods, &given.val("content"), None, Vec::new())?;
                self.drawn(Ui::stack(mods, children), args)
            }
            "AndroidView" | "AndroidViewBinding" => {
                let given = args.named("factory modifier onReset onRelease update");
                let mut mods = mods_of(&given);
                let color = Paint::Flat(Color::from_argb(0x2280_8080));
                mods.push(Mod::Paint(color, RECT));
                let words = "<span class=\"stand\">Shown by the phone itself</span>".to_owned();
                let inside = Ui::new(Kind::Markup(words), Vec::new(), Vec::new());
                self.drawn(Ui::centered(mods, vec![inside]), args)
            }
            "Dialog" => {
                let given = args.named("onDismissRequest properties content");
                let children = self.inside(&[], &given.val("content"), None, Vec::new())?;
                self.above(
                    "dialog",
                    children,
                    given.get("onDismissRequest").cloned(),
                    None,
                );
                Ok(Val::Unit)
            }
            "Popup" => {
                let given = args.named(
                    "alignment offset onDismissRequest properties popupPositionProvider content",
                );
                let mark = self.mark(args);
                let children = self.inside(&[], &given.val("content"), None, Vec::new())?;
                self.above(
                    "popup",
                    children,
                    given.get("onDismissRequest").cloned(),
                    Some(mark),
                );
                Ok(Val::Unit)
            }
            _ => return Ok(None),
        };
        known.map(Some)
    }

    /// Put a mark into the page, beside which something above it can stand.
    pub(super) fn mark(&mut self, args: &Args) -> u64 {
        let number = number_of((self.ui.way, args.line, "mark"));
        let html = format!("<i class=\"mark\" data-mark=\"{number}\"></i>");
        self.show(Ui::new(Kind::Markup(html), Vec::new(), Vec::new()), args);
        number
    }

    pub(super) fn above(
        &mut self,
        look: &'static str,
        children: Vec<Ui>,
        away: Option<Val>,
        mark: Option<u64>,
    ) {
        self.ui.above.push(Above {
            look,
            children,
            away,
            mark,
        });
    }

    fn pager(&mut self, name: &str, args: &Args) -> Result<Val, Leave> {
        let given = args.named(
            "state modifier contentPadding pageSize beyondViewportPageCount pageSpacing \
             verticalAlignment flingBehavior userScrollEnabled reverseLayout key \
             pageNestedScrollConnection snapPosition overscrollEffect pageContent",
        );
        let down = name == "VerticalPager";
        let state = given.val("state");
        let part = |name: &str| state.part(name).and_then(|n| n.int());
        let count = part("pageCount").unwrap_or(1).clamp(0, 1000);
        let page = part("currentPage").unwrap_or(0);
        let mut mods = mods_of(&given);
        mods.push(Mod::Scroll(down));
        let sides = given.get("contentPadding").map_or([0.0; 4], sides_of);
        if sides.iter().any(|n| *n > 0.0) {
            mods.push(Mod::Padding(sides));
        }
        let room = self
            .room()
            .within(&mods_of(&given))
            .within(&[Mod::Padding(sides)]);
        let content = given.val("pageContent");
        let mut children = Vec::new();
        for at in 0..count.min(60) {
            // Pages far away are empty until someone gets there.
            let near = count <= 6 || (at - page).abs() <= 2;
            let mut inside = Vec::new();
            if near {
                self.ui.room.push(room);
                let scope = scope_of("PagerScope");
                let drawn = self.group(number_of(("page", at)), |run| {
                    run.inside(&[], &content, scope, vec![Val::Int(at)])
                });
                self.ui.room.pop();
                inside = drawn?;
            }
            children.push(Ui::stack(Vec::new(), inside));
        }
        let kind = Kind::Pager {
            down,
            page,
            state,
            gap: given.float("pageSpacing").unwrap_or(0.0),
        };
        self.drawn(Ui::new(kind, mods, children), args)
    }

    /// `item { … }` and `items(all) { … }` in a list.
    pub(super) fn lazy_method(
        &mut self,
        on: &Val,
        name: &str,
        args: &Args,
    ) -> Result<Option<Val>, Leave> {
        let given = args.named(match name {
            "item" => "key span contentType content",
            "stickyHeader" => "key contentType content",
            "items" | "itemsIndexed" => "items count key span contentType itemContent",
            _ => return Ok(None),
        });
        let content = args.last();
        let columns = on.part("columns").and_then(|n| n.int()).unwrap_or(1);
        let all: Vec<Val> = match name {
            "item" | "stickyHeader" => vec![Val::Unit],
            _ => {
                let from = given.get("items").or(given.get("count"));
                match from {
                    Some(Val::Int(count)) => (0..(*count).min(MOST as i64)).map(Val::Int).collect(),
                    Some(from) if size_of(from).is_some() => from
                        .items()
                        .unwrap_or_default()
                        .into_iter()
                        .take(MOST)
                        .collect(),
                    _ => Vec::new(),
                }
            }
        };
        for (at, one) in all.into_iter().enumerate() {
            let told = match name {
                "item" | "stickyHeader" => Vec::new(),
                "itemsIndexed" => vec![Val::Int(at as i64), one],
                _ => vec![one],
            };
            let key = match given.get("key") {
                Some(key) if key.is_function() => self.call(key, Args::of(told.clone()))?,
                Some(key) => key.clone(),
                None => Val::Int(at as i64),
            };
            let span = match given.get("span") {
                Some(Val::Lib(_)) => columns,
                Some(span) if span.is_function() => {
                    let this = Val::thing(
                        "SpanScope",
                        vec![
                            ("maxLineSpan", Val::Int(columns)),
                            ("maxCurrentLineSpan", Val::Int(columns)),
                        ],
                    );
                    let said = self.call_on(span, Some(this), Args::of(told.clone()))?;
                    let said = super::super::library::given(&said, "currentLineSpan", 0);
                    said.and_then(|n| n.int()).unwrap_or(1)
                }
                _ => 1,
            };
            let key = number_of(self.written(&key));
            let mut drawn = self.group(key, |run| {
                run.inside(&[], &content, scope_of("LazyItemScope"), told)
            })?;
            let mut first = Vec::new();
            if name == "stickyHeader" {
                first.push(Mod::Sticky);
            }
            if columns > 1 && span > 1 {
                first.push(Mod::Span(span.min(columns)));
            }
            // Several things of one item stay together.
            if columns > 1 && drawn.len() > 1 {
                drawn = vec![Ui::stack(Vec::new(), drawn)];
            }
            for one in drawn {
                let mut one = one.with(first.clone());
                if columns > 1 {
                    one.mods.insert(0, Mod::FillWidth(1.0));
                }
                self.put(one);
            }
        }
        Ok(Some(Val::Unit))
    }

    /// Something that was drawn already.
    pub(super) fn put(&mut self, ui: Ui) {
        if let Some(last) = self.ui.out.last_mut() {
            last.push(ui);
        }
    }
}

/// The content of a grid is the last one, whatever it is called.
fn content_of(args: &Args, given: &Given) -> Val {
    if args.trailing {
        args.last()
    } else {
        given.val("content")
    }
}

fn lazy_mods(given: &Given, down: bool) -> Vec<Mod> {
    let mut mods = mods_of(given);
    mods.push(Mod::Scroll(down));
    if let Some(inside) = given.get("contentPadding") {
        mods.push(Mod::Padding(sides_of(inside)));
    }
    mods
}

/// The columns of a grid for CSS, and how many there are.
fn columns_of(value: &Val, room: f64, gap: f64) -> (String, i64) {
    let number = |name: &str| given(value, name, 0).and_then(|n| n.float());
    let count = match value {
        Val::Thing(thing) if &*thing.kind == "Adaptive" => {
            let least = number("minSize").unwrap_or(120.0);
            ((room + gap) / (least + gap)).floor().max(1.0) as i64
        }
        Val::Thing(thing) if &*thing.kind == "FixedSize" => {
            let size = number("size").unwrap_or(120.0);
            let count = ((room + gap) / (size + gap)).floor().max(1.0) as i64;
            return (format!("repeat({count},{size}px)"), count);
        }
        _ => number("count").unwrap_or(2.0).max(1.0) as i64,
    };
    (format!("repeat({count},minmax(0,1fr))"), count)
}

pub fn paddings(start: f64, top: f64, end: f64, bottom: f64) -> Val {
    Val::thing(
        "Paddings",
        vec![
            ("start", Val::Dp(start)),
            ("top", Val::Dp(top)),
            ("end", Val::Dp(end)),
            ("bottom", Val::Dp(bottom)),
        ],
    )
}

/// `Color(0xFF00FF00)`, `Color(0, 255, 0)`, `Color(0f, 1f, 0f)`
fn color_call(args: &Args) -> Color {
    let given = args.named("red green blue alpha colorSpace");
    match args.first() {
        Val::Color(color) => return color,
        Val::Int(argb) if args.len() == 1 => return Color::from_argb(argb),
        Val::Lib(_) | Val::Unknown(_) | Val::Null => return Color::NONE,
        _ => {}
    }
    let part = |name: &str, or: f64| match given.get(name) {
        Some(Val::Int(n)) => *n as f64 / 255.0,
        Some(other) => other.float().unwrap_or(or),
        None => or,
    };
    Color::new(
        part("red", 0.0),
        part("green", 0.0),
        part("blue", 0.0),
        part("alpha", 1.0),
    )
}
