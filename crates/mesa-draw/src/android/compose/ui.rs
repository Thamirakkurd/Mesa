//! What is on the screen, before it is written as a page.

use super::super::modifier::{Mod, Tell};
use super::super::value::Val;

/// How things stand along a line, and across it. The words are those of CSS.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    /// `true`: from top to bottom.
    pub down: bool,
    pub along: &'static str,
    pub across: &'static str,
    pub gap: f64,
    /// Begin a new line where there is no more room, with this gap between the lines.
    pub wraps: Option<f64>,
    pub turned: bool,
}

impl Line {
    pub fn new(down: bool) -> Self {
        Self {
            down,
            along: "start",
            across: "start",
            gap: 0.0,
            wraps: None,
            turned: false,
        }
    }
}

#[derive(Clone)]
pub enum Kind {
    /// On top of each other, at a place down and across.
    Stack(&'static str, &'static str),
    Line(Line),
    /// The columns as CSS says it, and the gaps down and across.
    Grid(String, f64, f64),
    /// Words as markup, with their styles.
    Words {
        html: String,
        css: String,
        /// How many lines at most, and whether dots stand for the rest.
        most: Option<i64>,
        dots: bool,
        wraps: bool,
    },
    /// A picture: its address, how it fits, and whether it is only a stand-in.
    Picture(String, &'static str),
    /// The inside of an `svg` element, its size, how it fits, and one color for all of it.
    Lines(String, (f64, f64), &'static str, Option<String>),
    /// A sign of a font: the font, the sign, the color, and whether it turns round where the
    /// page goes from right to left.
    Sign(&'static str, char, String, bool),
    /// Painted by the app itself.
    Canvas(Val),
    /// A field for words.
    Field(Box<Field>),
    /// Finished markup.
    Markup(String),
    /// Pages to swipe through. `true`: from top to bottom.
    Pager {
        down: bool,
        page: i64,
        state: Val,
        gap: f64,
    },
}

#[derive(Clone)]
pub struct Field {
    pub value: String,
    pub css: String,
    pub one_line: bool,
    pub kind: &'static str,
    pub off: bool,
    pub action: Option<(Val, Tell)>,
    /// What the button of the keyboard does.
    pub done: Option<Val>,
    pub lines: i64,
}

#[derive(Clone)]
pub struct Ui {
    pub kind: Kind,
    pub mods: Vec<Mod>,
    pub children: Vec<Ui>,
    /// The file and the line that draw it.
    pub place: (u32, u32),
    /// It takes all the room across and down that there is.
    pub wants: (bool, bool),
    /// There is an end to the room across and down.
    pub ends: (bool, bool),
}

impl Ui {
    pub fn new(kind: Kind, mods: Vec<Mod>, children: Vec<Ui>) -> Self {
        Self {
            kind,
            mods,
            children,
            place: (u32::MAX, 0),
            wants: (false, false),
            ends: (true, true),
        }
    }

    pub fn stack(mods: Vec<Mod>, children: Vec<Ui>) -> Self {
        Self::new(Kind::Stack("start", "start"), mods, children)
    }

    pub fn centered(mods: Vec<Mod>, children: Vec<Ui>) -> Self {
        Self::new(Kind::Stack("center", "center"), mods, children)
    }

    pub fn row(mods: Vec<Mod>, gap: f64, children: Vec<Ui>) -> Self {
        let line = Line {
            across: "center",
            gap,
            ..Line::new(false)
        };
        Self::new(Kind::Line(line), mods, children)
    }

    pub fn column(mods: Vec<Mod>, gap: f64, children: Vec<Ui>) -> Self {
        let line = Line {
            gap,
            ..Line::new(true)
        };
        Self::new(Kind::Line(line), mods, children)
    }

    pub fn space(mods: Vec<Mod>) -> Self {
        Self::stack(mods, Vec::new())
    }

    /// With something said before everything else.
    pub fn with(mut self, first: Vec<Mod>) -> Self {
        let rest = std::mem::replace(&mut self.mods, first);
        self.mods.extend(rest);
        self
    }
}

/// How much room there is across and down. `None`: as much as is needed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Room {
    pub w: Option<f64>,
    pub h: Option<f64>,
}

impl Room {
    /// What is left of it inside of something with these modifiers.
    /// What one share of the free room in a line is, if parts of it share the room.
    pub fn shares(&self, line: &Line, children: &[Ui]) -> Option<(bool, f64)> {
        let whole = if line.down { self.h } else { self.w }?;
        let mut taken = line.gap * children.len().saturating_sub(1) as f64;
        let mut shares = 0.0;
        for one in children.iter().flat_map(|child| &child.mods) {
            match one {
                Mod::Weight(share, true) => shares += share,
                Mod::Width(w, _) if !line.down => taken += w,
                Mod::Height(h, _) if line.down => taken += h,
                _ => {}
            }
        }
        (shares > 0.0).then(|| (line.down, (whole - taken).max(0.0) / shares))
    }

    /// The room of one part of a line in which parts share the room.
    pub fn shared(mut self, (down, one): (bool, f64), child: &Ui) -> Self {
        let share = child.mods.iter().find_map(|what| match what {
            Mod::Weight(share, true) => Some(share * one),
            _ => None,
        });
        if share.is_some() {
            *(if down { &mut self.h } else { &mut self.w }) = share;
        }
        self
    }

    pub fn within(mut self, mods: &[Mod]) -> Self {
        for one in mods {
            match one {
                Mod::Padding([start, top, end, bottom]) => {
                    self.w = self.w.map(|w| (w - start - end).max(0.0));
                    self.h = self.h.map(|h| (h - top - bottom).max(0.0));
                }
                Mod::Width(w, _) => self.w = Some(self.w.map_or(*w, |have| have.min(*w))),
                Mod::Height(h, _) => self.h = Some(self.h.map_or(*h, |have| have.min(*h))),
                Mod::AtMost(w, h) => {
                    if let Some(w) = w {
                        self.w = Some(self.w.map_or(*w, |have| have.min(*w)));
                    }
                    if let Some(h) = h {
                        self.h = Some(self.h.map_or(*h, |have| have.min(*h)));
                    }
                }
                Mod::FillWidth(part) => self.w = self.w.map(|w| w * part),
                Mod::FillHeight(part) => self.h = self.h.map(|h| h * part),
                Mod::Aspect(ratio) => match (self.w, self.h) {
                    (Some(w), Some(h)) if w / ratio > h => self.w = Some(h * ratio),
                    (Some(w), _) => self.h = Some(w / ratio),
                    (None, Some(h)) => self.w = Some(h * ratio),
                    (None, None) => {}
                },
                Mod::Scroll(true) => self.h = None,
                Mod::Scroll(false) => self.w = None,
                _ => {}
            }
        }
        self
    }
}
