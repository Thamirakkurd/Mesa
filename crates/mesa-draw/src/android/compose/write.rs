//! Writes what is on the screen as a page.
//!
//! Compose asks each thing for its size: so much room is there, how much of it do you take?
//! CSS works the other way round. So it is first found out what takes all the room there is.

use std::fmt::Write;

use super::super::library::number::DENSITY;
use super::super::modifier::{short, Mod, Paint, Shape, Tell};
use super::super::run::Run;
use super::super::value::Val;
use super::layout::Above;
use super::ui::{Kind, Line, Room, Ui};
use crate::run::node::escape;

/// What something stands in.
#[derive(Clone, Copy, PartialEq)]
enum In {
    Stack,
    Column,
    Row,
    Grid,
}

#[derive(Clone, Copy, PartialEq)]
enum Size {
    Open,
    Fixed(f64),
    /// A part of the room.
    Part(f64),
}

/// One element. Several modifiers fit into one, as long as their order allows it.
struct Element {
    css: String,
    attributes: String,
    class: String,
    /// Lines painted behind and in front of what is in it.
    behind: String,
    front: String,
    /// How far down the order it is: 0 for its place, 1 its size, 2 its look, 3 its inside.
    stage: u8,
    w: Size,
    h: Size,
    /// Its size is no longer open, whatever is in it.
    tight: (bool, bool),
    shape: Option<Shape>,
    paints: Vec<Paint>,
    inside: [f64; 4],
    move_to: (f64, f64),
}

impl Element {
    fn new() -> Self {
        Self {
            css: String::new(),
            attributes: String::new(),
            class: String::new(),
            behind: String::new(),
            front: String::new(),
            stage: 0,
            w: Size::Open,
            h: Size::Open,
            tight: (false, false),
            shape: None,
            paints: Vec::new(),
            inside: [0.0; 4],
            move_to: (0.0, 0.0),
        }
    }

    /// Whether it can still take this shape.
    fn takes(&self, shape: &Shape) -> bool {
        self.shape.as_ref().is_none_or(|known| known == shape)
    }
}

/// Find out what takes all the room, from the inside out.
fn settle(ui: &mut Ui, ends: (bool, bool)) {
    ui.ends = ends;
    let (mut w, mut h) = (None, None);
    let (mut across, mut down) = ends;
    let (mut free_w, mut free_h) = (false, false);
    for one in &ui.mods {
        match one {
            Mod::Width(..) => {
                w = w.or(Some(false));
                across = true;
            }
            Mod::Height(..) => {
                h = h.or(Some(false));
                down = true;
            }
            Mod::FillWidth(_) if across => w = w.or(Some(true)),
            Mod::FillHeight(_) if down => h = h.or(Some(true)),
            Mod::AtMost(most_w, most_h) => {
                across |= most_w.is_some();
                down |= most_h.is_some();
            }
            Mod::Aspect(_) => {
                if w.is_some() {
                    h = h.or(Some(false));
                    down = true;
                } else if h.is_some() {
                    w = Some(false);
                    across = true;
                }
            }
            // Each page of a pager is as big as the pager.
            Mod::Scroll(_) if matches!(ui.kind, Kind::Pager { .. }) => {}
            Mod::Scroll(true) => {
                down = false;
                free_h = true;
            }
            Mod::Scroll(false) => {
                across = false;
                free_w = true;
            }
            Mod::Intrinsic { wide: true, .. } => w = w.or(Some(false)),
            Mod::Intrinsic { .. } => h = h.or(Some(false)),
            Mod::MatchParent | Mod::MatchCorner => (w, h) = (w.or(Some(false)), h.or(Some(false))),
            _ => {}
        }
    }
    let mut wants = (false, false);
    for child in &mut ui.children {
        settle(child, (across, down));
        let apart = child
            .mods
            .iter()
            .any(|one| matches!(one, Mod::MatchParent | Mod::MatchCorner));
        if apart {
            continue;
        }
        wants.0 |= child.wants.0;
        wants.1 |= child.wants.1;
        let shares = child
            .mods
            .iter()
            .any(|one| matches!(one, Mod::Weight(_, true)));
        if let (Kind::Line(line), true) = (&ui.kind, shares) {
            wants.0 |= !line.down && across;
            wants.1 |= line.down && down;
        }
    }
    match &ui.kind {
        Kind::Grid(columns, ..) => wants.0 |= across && !columns.starts_with("rows"),
        Kind::Pager { down: false, .. } => wants.0 = across,
        Kind::Pager { .. } => wants = (true, true),
        _ => {}
    }
    // What can be scrolled is as big as what is in it, if there is room for that.
    if free_w && !matches!(ui.kind, Kind::Pager { .. }) {
        wants.0 = false;
    }
    if free_h && !matches!(ui.kind, Kind::Pager { .. }) {
        wants.1 = false;
    }
    ui.wants = (
        ends.0 && w.unwrap_or(wants.0),
        ends.1 && h.unwrap_or(wants.1),
    );
}

fn shadow_css(dp: f64, color: Option<super::super::color::Color>) -> String {
    let base = color.unwrap_or(super::super::color::Color::new(0.0, 0.0, 0.0, 1.0));
    let near = base.alpha(base.a * 0.18).css();
    let far = base.alpha(base.a * 0.14).css();
    format!(
        "box-shadow:0 {}px {}px {near},0 {}px {}px {far};",
        short(dp * 0.4),
        short(dp * 0.8 + 1.0),
        short(dp * 0.2),
        short(dp * 0.4 + 1.0)
    )
}

impl Run {
    pub(super) fn write_page(&mut self, mut shown: Vec<Ui>, above: Vec<Above>) -> String {
        let (w, h) = self.ui.screen;
        let room = Room {
            w: Some(w),
            h: Some(h),
        };
        let mut page = String::from("<div class=\"u b root\">");
        for ui in &mut shown {
            settle(ui, (true, true));
            self.write(&mut page, ui, In::Stack, room);
        }
        page.push_str("</div>");
        self.ui.away = above.last().and_then(|one| one.away.clone());
        for one in above {
            self.write_above(&mut page, one, room);
        }
        if let Some(notice) = self.notice() {
            self.write(&mut page, &notice, In::Stack, room);
        }
        page
    }

    fn write_above(&mut self, page: &mut String, one: Above, room: Room) {
        let _ = write!(page, "<div class=\"above {}\"", one.look);
        if let Some(mark) = one.mark {
            let _ = write!(page, " data-at=\"{mark}\"");
        }
        page.push_str("><div class=\"veil\"");
        if let Some(away) = &one.away {
            let number = self.action(away, Tell::Nothing);
            let _ = write!(page, " data-on-click=\"{number}\"");
        }
        page.push_str("></div><div class=\"u b on\">");
        for mut ui in one.children {
            settle(&mut ui, (true, true));
            self.write(page, &ui, In::Stack, room);
        }
        page.push_str("</div></div>");
    }

    /// Write one thing and everything in it.
    fn write(&mut self, out: &mut String, ui: &Ui, parent: In, room: Room) {
        let before = self.ui.is_turned;
        for one in &ui.mods {
            if let Mod::Direction(turned) = one {
                self.ui.is_turned = *turned;
            }
        }
        let mut elements = self.elements(ui, room);
        let mut place = self.place(ui, parent, &elements[0]);
        if let Some(file) = self.program.files.get(ui.place.0 as usize) {
            let place = format!(" data-src=\"{}:{}\"", escape(file), ui.place.1);
            elements[0].attributes.push_str(&place);
        }
        let inner = room.within(&ui.mods);
        let last = elements.len() - 1;
        // Words, pictures and fields are elements themselves, inside of what is around them.
        let holds = matches!(
            ui.kind,
            Kind::Stack(..) | Kind::Line(_) | Kind::Grid(..) | Kind::Pager { .. } | Kind::Canvas(_)
        );
        if !holds && ui.mods.is_empty() {
            self.leaf(
                out,
                ui,
                inner,
                &std::mem::take(&mut place),
                &elements[0].attributes,
            );
            return;
        }
        let mut ends = Vec::new();
        for (at, element) in elements.iter_mut().enumerate() {
            let mut css = if at == 0 {
                std::mem::take(&mut place)
            } else {
                String::new()
            };
            css.push_str(&element.css);
            let class = if at == last && holds {
                self.container(ui, &mut css, &mut element.attributes)
            } else {
                "w"
            };
            let _ = write!(out, "<div class=\"u {class}{}\"", element.class);
            if !css.is_empty() {
                let _ = write!(out, " style=\"{}\"", escape(&css));
            }
            out.push_str(&element.attributes);
            out.push('>');
            out.push_str(&element.behind);
            ends.push(std::mem::take(&mut element.front));
        }
        if holds {
            let inside = match &ui.kind {
                Kind::Line(line) if line.down => In::Column,
                Kind::Line(_) => In::Row,
                Kind::Grid(..) => In::Grid,
                Kind::Pager { .. } => In::Grid,
                _ => In::Stack,
            };
            if let Kind::Canvas(work) = &ui.kind {
                let lines = self.lines_of(work, inner);
                out.push_str(&lines);
            }
            let shares = match &ui.kind {
                Kind::Line(line) => inner.shares(line, &ui.children),
                _ => None,
            };
            for child in &ui.children {
                if let Kind::Pager { .. } = ui.kind {
                    out.push_str("<div class=\"u b page\">");
                    for one in &child.children {
                        self.write(out, one, In::Stack, inner);
                    }
                    out.push_str("</div>");
                } else {
                    let room = shares.map_or(inner, |shares| inner.shared(shares, child));
                    self.write(out, child, inside, room);
                }
            }
        } else {
            self.leaf(out, ui, inner, "", "");
        }
        for front in ends.iter().rev() {
            out.push_str(front);
            out.push_str("</div>");
        }
        self.ui.is_turned = before;
    }

    /// What a container is for CSS.
    fn container(&mut self, ui: &Ui, css: &mut String, attributes: &mut String) -> &'static str {
        match &ui.kind {
            Kind::Line(line) => {
                line_css(line, css);
                if line.down {
                    "c"
                } else {
                    "r"
                }
            }
            Kind::Grid(columns, down, across) => {
                if let Some(rows) = columns.strip_prefix("rows ") {
                    let _ = write!(
                        css,
                        "grid-template-rows:repeat({rows},minmax(0,1fr));grid-auto-flow:column;\
                         grid-auto-columns:max-content;"
                    );
                } else {
                    let _ = write!(css, "grid-template-columns:{columns};");
                }
                let _ = write!(css, "gap:{}px {}px;", short(*down), short(*across));
                "g"
            }
            Kind::Pager {
                down,
                page,
                state,
                gap,
            } => {
                let number = self.action(&Val::Unit, Tell::Page(state.clone()));
                let _ = write!(
                    attributes,
                    " data-page=\"{page}\" data-on-change=\"{number}\""
                );
                if *gap > 0.0 {
                    let _ = write!(css, "gap:{}px;", short(*gap));
                }
                if *down {
                    "pages down"
                } else {
                    "pages"
                }
            }
            Kind::Stack(down, across) => {
                if *down != "start" {
                    let _ = write!(css, "align-items:{down};");
                }
                if *across != "start" {
                    let _ = write!(css, "justify-items:{across};");
                }
                "b"
            }
            _ => "b",
        }
    }

    /// Something that holds nothing else.
    fn leaf(&mut self, out: &mut String, ui: &Ui, room: Room, place: &str, attributes: &str) {
        match &ui.kind {
            Kind::Words {
                html,
                css,
                most,
                dots,
                wraps,
            } => {
                let mut css = format!("{place}{css}");
                match most {
                    Some(1) => css.push_str("white-space:pre;overflow:hidden;"),
                    Some(most) => {
                        let _ = write!(css, "display:-webkit-box;-webkit-line-clamp:{most};");
                    }
                    None => {}
                }
                if *dots && *most == Some(1) {
                    css.push_str("text-overflow:ellipsis;");
                }
                if !wraps {
                    css.push_str("white-space:pre;");
                }
                let _ = write!(
                    out,
                    "<span class=\"u t\" style=\"{}\"{attributes}>{html}</span>",
                    escape(&css)
                );
            }
            Kind::Picture(address, fit) => {
                let known = address.starts_with("data:");
                if known {
                    let class = self.picture_class(address);
                    let _ = write!(
                        out,
                        "<div class=\"u p {class}\" style=\"{place}background-size:{};\"{attributes}></div>",
                        fit_css(fit)
                    );
                } else {
                    // A picture from the internet: something calm of the same size.
                    let turn = address.bytes().fold(7_u32, |sum, byte| {
                        sum.wrapping_mul(31).wrapping_add(u32::from(byte))
                    });
                    // Addresses that differ in one letter get colors far apart.
                    let hue = turn.wrapping_mul(137) % 360;
                    let _ = write!(
                        out,
                        "<div class=\"u p none\" style=\"{place}--hue:{hue}\"{attributes}></div>"
                    );
                }
            }
            Kind::Lines(lines, (w, h), fit, tint) => {
                let how = match *fit {
                    "cover" => "xMidYMid slice",
                    "fill" => "none",
                    _ => "xMidYMid meet",
                };
                let (class, color) = match tint {
                    Some(color) => (" tint", format!("--tint:{color};")),
                    None => ("", String::new()),
                };
                let _ = write!(
                    out,
                    "<svg class=\"u p{class}\" viewBox=\"0 0 {} {}\" preserveAspectRatio=\"{how}\" \
                     style=\"{place}{color}\"{attributes}>{lines}</svg>",
                    short(*w),
                    short(*h)
                );
            }
            Kind::Sign(font, sign, color, turns) => {
                let size = match (room.w, room.h) {
                    (Some(w), Some(h)) => w.min(h),
                    _ => 24.0,
                };
                let _ = write!(
                    out,
                    "<i class=\"u i {font}{}\" style=\"{place}color:{color};font-size:{}px\"{attributes}>&#{};</i>",
                    if *turns { " turns" } else { "" },
                    short(size),
                    u32::from(*sign)
                );
            }
            Kind::Field(field) => {
                let mut more = String::new();
                if let Some((work, tell)) = &field.action {
                    let number = self.action(work, tell.clone());
                    let _ = write!(more, " data-on-input=\"{number}\"");
                }
                if let Some(work) = &field.done {
                    let number = self.action(work, Tell::Nothing);
                    let _ = write!(more, " data-on-keydown=\"{number}\" data-done=\"1\"");
                }
                if field.off {
                    more.push_str(" readonly");
                }
                let (value, css) = (escape(&field.value), escape(&field.css));
                if field.one_line {
                    let kind = if field.kind == "password" {
                        "password"
                    } else {
                        "text"
                    };
                    let mode = if kind == "text" { field.kind } else { "text" };
                    let _ = write!(
                        out,
                        "<input class=\"u f\" type=\"{kind}\" inputmode=\"{mode}\" value=\"{value}\" \
                         style=\"{place}{css}\"{more}{attributes}>"
                    );
                } else {
                    let _ = write!(
                        out,
                        "<textarea class=\"u f\" rows=\"{}\" value=\"{value}\" \
                         style=\"{place}{css}\"{more}{attributes}>{value}</textarea>",
                        field.lines
                    );
                }
            }
            Kind::Markup(html) => out.push_str(html),
            _ => {}
        }
    }

    /// Lines that the app paints itself, over the whole place.
    fn lines_of(&mut self, work: &Val, room: Room) -> String {
        let (w, h) = (room.w.unwrap_or(100.0), room.h.unwrap_or(100.0));
        let lines = self.painted(work, w, h);
        if lines.is_empty() {
            return String::new();
        }
        format!(
            "<svg class=\"draw\" viewBox=\"0 0 {} {}\" preserveAspectRatio=\"none\">{lines}</svg>",
            short(w * DENSITY),
            short(h * DENSITY)
        )
    }

    /// The modifiers as elements in each other.
    fn elements(&mut self, ui: &Ui, room: Room) -> Vec<Element> {
        let mut all = vec![Element::new()];
        all[0].tight = ui.wants;
        for (nth, one) in ui.mods.iter().enumerate() {
            let stage = match one {
                Mod::Weight(..)
                | Mod::Align(..)
                | Mod::MatchParent
                | Mod::MatchCorner
                | Mod::Sticky
                | Mod::Span(_)
                | Mod::Direction(_)
                | Mod::Moves
                | Mod::Appears
                | Mod::Solid
                | Mod::Label(_) => 9,
                Mod::Offset(..)
                | Mod::Alpha(_)
                | Mod::Rotate(_)
                | Mod::Tilt(..)
                | Mod::Scale(..)
                | Mod::Origin(..)
                | Mod::Blur(_)
                | Mod::Order(_) => 0,
                Mod::Width(..)
                | Mod::Height(..)
                | Mod::AtLeast(..)
                | Mod::AtMost(..)
                | Mod::FillWidth(_)
                | Mod::FillHeight(_)
                | Mod::Aspect(_)
                | Mod::Intrinsic { .. }
                | Mod::WrapWidth(_)
                | Mod::WrapHeight(_) => 1,
                Mod::Paint(..)
                | Mod::Border(..)
                | Mod::Clip(_)
                | Mod::Shadow(..)
                | Mod::Glass(..)
                | Mod::On(..)
                | Mod::Scroll(_)
                | Mod::Draw(..) => 2,
                Mod::Padding(_) => 3,
            };
            let shape = match one {
                Mod::Paint(_, shape)
                | Mod::Border(_, _, shape)
                | Mod::Clip(shape)
                | Mod::Shadow(_, shape, _) => Some(shape),
                _ => None,
            };
            let now = &all[all.len() - 1];
            let fits = shape.is_none_or(|shape| now.takes(shape) || shape.is_rect());
            // Something round that is cut off square, or the other way round, needs its own.
            let wraps = matches!(one, Mod::WrapWidth(_) | Mod::WrapHeight(_));
            let earlier = stage < now.stage || (wraps && now.stage == 1);
            let is_wrap =
                wraps && matches!(ui.mods.get(nth.wrapping_sub(1)), Some(Mod::WrapWidth(_)));
            if stage != 9 && (earlier && !is_wrap || !fits) {
                let mut new = Element::new();
                new.tight = now.tight;
                all.push(new);
            }
            let inner = all.len() > 1;
            let at = all.len() - 1;
            self.say(&mut all[at], one, inner, ui, room, nth);
            if stage != 9 {
                all[at].stage = all[at].stage.max(stage);
            }
        }
        for (at, element) in all.iter_mut().enumerate() {
            finish(element, at == 0);
        }
        all
    }

    /// Say one modifier in CSS.
    fn say(&mut self, to: &mut Element, one: &Mod, inner: bool, ui: &Ui, room: Room, nth: usize) {
        let css = &mut to.css;
        match one {
            Mod::Offset(x, y) => {
                to.move_to.0 += if self.ui.is_turned { -x } else { *x };
                to.move_to.1 += y;
            }
            Mod::Alpha(a) => {
                let _ = write!(css, "opacity:{};", short(*a));
            }
            Mod::Rotate(turn) => {
                let _ = write!(css, "rotate:{}deg;", short(*turn));
            }
            Mod::Tilt(x, y) => {
                let _ = write!(
                    css,
                    "transform:perspective(800px) rotateX({}deg) rotateY({}deg);",
                    short(-x),
                    short(*y)
                );
            }
            Mod::Scale(x, y) => {
                let _ = write!(css, "scale:{} {};", short(*x), short(*y));
            }
            Mod::Origin(x, y) => {
                let _ = write!(
                    css,
                    "transform-origin:{}% {}%;",
                    short(x * 100.0),
                    short(y * 100.0)
                );
            }
            Mod::Blur(dp) => {
                let _ = write!(css, "filter:blur({}px);", short(*dp));
            }
            Mod::Order(n) => {
                let _ = write!(css, "z-index:{};", *n as i64);
            }
            Mod::Width(w, hard) => {
                if !to.tight.0 || *hard {
                    to.w = Size::Fixed(*w);
                    to.tight.0 = true;
                }
            }
            Mod::Height(h, hard) => {
                if !to.tight.1 || *hard {
                    to.h = Size::Fixed(*h);
                    to.tight.1 = true;
                }
            }
            Mod::FillWidth(part) => {
                if *part < 1.0 && !inner || to.w == Size::Open {
                    to.w = Size::Part(*part);
                }
                to.tight.0 |= ui.wants.0;
            }
            Mod::FillHeight(part) => {
                if *part < 1.0 && !inner || to.h == Size::Open {
                    to.h = Size::Part(*part);
                }
                to.tight.1 |= ui.wants.1;
            }
            Mod::AtLeast(w, h) => {
                if let Some(w) = w.filter(|_| !matches!(to.w, Size::Fixed(_))) {
                    let _ = write!(css, "min-width:{}px;", short(w));
                }
                if let Some(h) = h.filter(|_| !matches!(to.h, Size::Fixed(_))) {
                    let _ = write!(css, "min-height:{}px;", short(h));
                }
            }
            Mod::AtMost(w, h) => {
                if let Some(w) = w.filter(|_| to.w == Size::Open) {
                    let _ = write!(css, "max-width:min(100%,{}px);", short(w));
                }
                if let Some(h) = h.filter(|_| to.h == Size::Open) {
                    let _ = write!(css, "max-height:{}px;", short(h));
                }
            }
            Mod::Aspect(ratio) => {
                let _ = write!(css, "aspect-ratio:{};", short(*ratio));
                if to.tight.0 {
                    to.tight.1 = true;
                }
            }
            Mod::Intrinsic { wide, least } => {
                if *wide {
                    let how = if *least { "min-content" } else { "max-content" };
                    let _ = write!(css, "width:{how};");
                }
                // As high as what is in it: what wants to fill the height does so then.
            }
            Mod::WrapWidth(to_side) => {
                let _ = write!(css, "justify-self:{to_side};");
                to.tight.0 = false;
            }
            Mod::WrapHeight(to_side) => {
                let _ = write!(css, "align-self:{to_side};");
                to.tight.1 = false;
            }
            Mod::Paint(paint, shape) => {
                shape_in(to, shape);
                to.paints.insert(0, paint.clone());
            }
            Mod::Clip(shape) => {
                shape_in(to, shape);
                if !to.css.contains("overflow") {
                    to.css.push_str("overflow:hidden;");
                }
            }
            Mod::Border(width, paint, shape) => {
                shape_in(to, shape);
                let (width, css) = (short(width.max(0.5)), paint.css());
                let round = to.shape.as_ref().map(Shape::css).unwrap_or_default();
                match paint {
                    Paint::Flat(_) => {
                        let _ = write!(
                            to.front,
                            "<b class=\"line\" style=\"border:{width}px solid {css};{round}\"></b>"
                        );
                    }
                    _ => {
                        let _ = write!(
                            to.front,
                            "<b class=\"line many\" style=\"padding:{width}px;background:{css};{round}\"></b>"
                        );
                    }
                }
            }
            Mod::Shadow(dp, shape, color) => {
                shape_in(to, shape);
                if *dp > 0.0 {
                    to.css.push_str(&shadow_css(*dp, *color));
                }
            }
            Mod::Glass(dp, tint) => {
                let _ = write!(css, "backdrop-filter:blur({}px);", short(*dp));
                if !tint.none {
                    to.paints.push(Paint::Flat(*tint));
                }
            }
            Mod::On(event, work, tell) => {
                let number = self.action(work, tell.clone());
                if !to.attributes.contains(&format!("data-on-{event}=")) {
                    let _ = write!(to.attributes, " data-on-{event}=\"{number}\"");
                }
                match tell {
                    Tell::Pull => to.attributes.push_str(" data-pull=\"1\""),
                    _ if *event == "click" => to.class.push_str(" tap"),
                    _ => {}
                }
            }
            Mod::Scroll(down) => {
                to.css = to.css.replace("overflow:hidden;", "");
                to.css.push_str("overflow:hidden;");
                to.css.push_str(if *down {
                    "overflow-y:auto;"
                } else {
                    "overflow-x:auto;"
                });
                to.class.push_str(if *down { " down" } else { " across" });
            }
            Mod::Draw(work, behind) => {
                // Only what stood before it changes the room it has.
                let room = room.within(&ui.mods[..nth]);
                let lines = self.lines_of(work, room);
                if *behind {
                    to.behind.push_str(&lines);
                } else {
                    to.front.push_str(&lines);
                }
            }
            Mod::Padding(sides) => {
                let [start, top, end, bottom] = *sides;
                let sides = if self.ui.is_turned {
                    [end, top, start, bottom]
                } else {
                    *sides
                };
                for (have, more) in to.inside.iter_mut().zip(sides) {
                    *have += more.max(0.0);
                }
            }
            Mod::Direction(turned) => {
                let _ = write!(
                    to.attributes,
                    " dir=\"{}\"",
                    if *turned { "rtl" } else { "ltr" }
                );
            }
            Mod::Moves => to.class.push_str(" moves"),
            Mod::Solid => to.class.push_str(" solid"),
            Mod::Appears => to.class.push_str(" new"),
            Mod::Label(text) if !text.is_empty() => {
                let _ = write!(to.attributes, " aria-label=\"{}\"", escape(text));
            }
            Mod::Label(_)
            | Mod::Weight(..)
            | Mod::Align(..)
            | Mod::MatchParent
            | Mod::MatchCorner
            | Mod::Sticky
            | Mod::Span(_) => {}
        }
    }

    /// Where something stands in what is around it, and how much room it takes there.
    fn place(&self, ui: &Ui, parent: In, first: &Element) -> String {
        let mut css = String::new();
        let mut share = None;
        let (mut align_down, mut align_across) = (None, None);
        for one in &ui.mods {
            match one {
                Mod::Weight(n, fill) => share = share.or(Some((*n, *fill))),
                Mod::Align(down, across) => {
                    align_down = align_down.or(*down);
                    align_across = align_across.or(*across);
                }
                Mod::MatchParent => css.push_str("position:absolute;inset:0;"),
                Mod::MatchCorner => css.push_str("position:absolute;"),
                Mod::Sticky => css.push_str("position:sticky;top:0;z-index:2;"),
                Mod::Span(n) => {
                    let _ = write!(css, "grid-column:span {n};");
                }
                _ => {}
            }
        }
        let (wants_w, wants_h) = ui.wants;
        let along_w = parent == In::Row;
        let along_h = parent == In::Column;
        // Across the way of the line, or in a stack.
        if !along_w {
            match first.w {
                Size::Fixed(w) => {
                    let _ = write!(css, "width:{}px;", short(w));
                }
                Size::Part(part) if part < 1.0 && ui.ends.0 => {
                    let _ = write!(css, "width:{}%;", short(part * 100.0));
                }
                _ if wants_w => css.push_str("width:100%;"),
                _ => {}
            }
        }
        if !along_h {
            match first.h {
                Size::Fixed(h) => {
                    let _ = write!(css, "height:{}px;", short(h));
                }
                Size::Part(part) if part < 1.0 && ui.ends.1 => {
                    let _ = write!(css, "height:{}%;", short(part * 100.0));
                }
                _ if wants_h => css.push_str("align-self:stretch;"),
                // In a line that is as high as its highest part.
                Size::Part(_) => css.push_str("align-self:stretch;"),
                _ => {}
            }
        }
        // Along the line.
        if along_w || along_h {
            let (size, wants, name) = if along_w {
                (first.w, wants_w, "width")
            } else {
                (first.h, wants_h, "height")
            };
            let ends = if along_w { ui.ends.0 } else { ui.ends.1 };
            match (share, size) {
                (Some((n, true)), _) if ends => {
                    let _ = write!(css, "flex:{} 1 0;min-{name}:0;", short(n));
                }
                (Some(_), _) if ends => {
                    let _ = write!(css, "flex:0 1 auto;min-{name}:0;");
                }
                (_, Size::Fixed(n)) => {
                    let _ = write!(css, "flex:none;{name}:{}px;", short(n));
                }
                (_, Size::Part(part)) if part < 1.0 && ends => {
                    let _ = write!(css, "flex:0 0 {}%;min-{name}:0;", short(part * 100.0));
                }
                _ if wants => {
                    let _ = write!(css, "flex:1 1 0;min-{name}:0;");
                }
                _ if !ends => css.push_str("flex:none;"),
                _ => {
                    // Words give way where there is no room, signs and pictures do not.
                    let gives = along_w && has_words(ui)
                        || along_h && ui.mods.iter().any(|one| matches!(one, Mod::Scroll(true)));
                    if gives {
                        let _ = write!(css, "flex:0 1 auto;min-{name}:0;");
                    }
                }
            }
        }
        if let Some(down) = align_down.filter(|_| parent != In::Column) {
            let _ = write!(css, "align-self:{down};");
        }
        if let Some(across) = align_across {
            if parent == In::Column {
                let _ = write!(css, "align-self:{across};");
            } else if parent == In::Stack {
                let _ = write!(css, "justify-self:{across};");
            }
        }
        css
    }

    /// The class that shows a picture. The picture itself is among the styles, so that it goes
    /// to the page only once.
    fn picture_class(&mut self, address: &str) -> String {
        let known = self.ui.pictures.iter().position(|one| one == address);
        let at = known.unwrap_or_else(|| {
            self.ui.pictures.push(address.to_owned());
            self.ui.pictures.len() - 1
        });
        format!("pic{at}")
    }
}

fn has_words(ui: &Ui) -> bool {
    matches!(ui.kind, Kind::Words { .. }) || ui.children.iter().any(has_words)
}

fn shape_in(to: &mut Element, shape: &Shape) {
    if to.shape.is_none() && !shape.is_rect() {
        to.css.push_str(&shape.css());
        to.shape = Some(shape.clone());
    }
}

fn fit_css(fit: &str) -> &'static str {
    match fit {
        "cover" => "cover",
        "fill" => "100% 100%",
        "width" => "100% auto",
        "height" => "auto 100%",
        "none" => "auto",
        _ => "contain",
    }
}

fn line_css(line: &Line, css: &mut String) {
    let word = |word: &str| match word {
        "start" => "flex-start".to_owned(),
        "end" => "flex-end".to_owned(),
        other => other.to_owned(),
    };
    if line.along != "start" {
        let _ = write!(css, "justify-content:{};", word(line.along));
    }
    if line.across != "start" {
        let _ = write!(css, "align-items:{};", word(line.across));
    }
    if line.turned {
        css.push_str(if line.down {
            "flex-direction:column-reverse;"
        } else {
            "flex-direction:row-reverse;"
        });
    }
    if let Some(other) = line.wraps {
        let (rows, columns) = if line.down {
            (line.gap, other)
        } else {
            (other, line.gap)
        };
        let _ = write!(
            css,
            "flex-wrap:wrap;gap:{}px {}px;",
            short(rows),
            short(columns)
        );
    } else if line.gap > 0.0 {
        let _ = write!(css, "gap:{}px;", short(line.gap));
    } else if line.gap < 0.0 {
        let _ = write!(css, "--over:{}px;", short(line.gap));
    }
}

/// What can only be said when all of it is known.
fn finish(to: &mut Element, is_first: bool) {
    if to.move_to != (0.0, 0.0) {
        let (x, y) = to.move_to;
        let _ = write!(to.css, "translate:{}px {}px;", short(x), short(y));
    }
    if !to.paints.is_empty() {
        let last = to.paints.len() - 1;
        let paints = to.paints.iter().enumerate().map(|(at, paint)| match paint {
            // Only the lowest one can be a plain color.
            Paint::Flat(color) if at != last => {
                let color = color.css();
                format!("linear-gradient({color},{color})")
            }
            other => other.css(),
        });
        let paints: Vec<String> = paints.collect();
        let _ = write!(to.css, "background:{};", paints.join(","));
    }
    let [start, top, end, bottom] = to.inside.map(short);
    if [&start, &top, &end, &bottom]
        .iter()
        .any(|side| *side != "0")
    {
        if start == end && top == bottom {
            if start == top {
                let _ = write!(to.css, "padding:{start}px;");
            } else {
                let _ = write!(to.css, "padding:{top}px {start}px;");
            }
        } else {
            let _ = write!(to.css, "padding:{top}px {end}px {bottom}px {start}px;");
        }
    }
    // How big the first one is depends on what it stands in: `place` says it.
    if is_first {
        return;
    }
    // An inner element is as big as the outer one, unless that is open.
    if let Size::Fixed(w) = to.w {
        let _ = write!(to.css, "width:{}px;", short(w));
    }
    if let Size::Fixed(h) = to.h {
        let _ = write!(to.css, "height:{}px;", short(h));
    }
}
