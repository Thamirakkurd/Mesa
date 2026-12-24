//! Colors, and how they are mixed.

use std::fmt::Write;

/// Red, green, blue and how much covers, each from 0 to 1.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Color {
    pub r: f64,
    pub g: f64,
    pub b: f64,
    pub a: f64,
    /// `Color.Unspecified`: whoever uses it takes another one.
    pub none: bool,
}

impl Color {
    pub const NONE: Self = Self {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.0,
        none: true,
    };

    pub fn new(r: f64, g: f64, b: f64, a: f64) -> Self {
        let within = |n: f64| n.clamp(0.0, 1.0);
        Self {
            r: within(r),
            g: within(g),
            b: within(b),
            a: within(a),
            none: false,
        }
    }

    /// `0xAARRGGBB`
    pub fn from_argb(argb: i64) -> Self {
        let part = |shift: u32| ((argb >> shift) & 0xff) as f64 / 255.0;
        Self::new(part(16), part(8), part(0), part(24))
    }

    pub fn argb(self) -> i64 {
        let part = |n: f64| (n * 255.0).round() as i64;
        (part(self.a) << 24) | (part(self.r) << 16) | (part(self.g) << 8) | part(self.b)
    }

    /// `#RGB`, `#RRGGBB` or `#AARRGGBB`
    pub fn from_hex(text: &str) -> Option<Self> {
        let hex = text.trim().strip_prefix('#')?;
        let number = i64::from_str_radix(hex, 16).ok()?;
        let double = |n: i64, shift: u32| ((n >> shift) & 0xf) * 0x11;
        match hex.len() {
            3 => {
                let (r, g, b) = (double(number, 8), double(number, 4), double(number, 0));
                Some(Self::from_argb(0xff00_0000 | r << 16 | g << 8 | b))
            }
            4 => {
                let (r, g, b) = (double(number, 8), double(number, 4), double(number, 0));
                Some(Self::from_argb(
                    double(number, 12) << 24 | r << 16 | g << 8 | b,
                ))
            }
            6 => Some(Self::from_argb(0xff00_0000 | number)),
            8 => Some(Self::from_argb(number)),
            _ => None,
        }
    }

    pub fn known(name: &str) -> Option<Self> {
        let rgb = |rgb: i64| Self::from_argb(0xff00_0000 | rgb);
        Some(match name {
            "Black" | "BLACK" => rgb(0),
            "White" | "WHITE" => rgb(0xff_ffff),
            "Red" | "RED" => rgb(0xff_0000),
            "Green" | "GREEN" => rgb(0x00_ff00),
            "Blue" | "BLUE" => rgb(0x00_00ff),
            "Yellow" | "YELLOW" => rgb(0xff_ff00),
            "Cyan" | "CYAN" => rgb(0x00_ffff),
            "Magenta" | "MAGENTA" => rgb(0xff_00ff),
            "Gray" | "GRAY" => rgb(0x88_8888),
            "DarkGray" | "DKGRAY" => rgb(0x44_4444),
            "LightGray" | "LTGRAY" => rgb(0xcc_cccc),
            "Transparent" | "TRANSPARENT" => Self::from_argb(0),
            "Unspecified" => Self::NONE,
            _ => return None,
        })
    }

    pub fn alpha(self, a: f64) -> Self {
        Self {
            a: a.clamp(0.0, 1.0),
            ..self
        }
    }

    pub fn mix(self, other: Self, how_much: f64) -> Self {
        let t = how_much.clamp(0.0, 1.0);
        let between = |a: f64, b: f64| a + (b - a) * t;
        Self::new(
            between(self.r, other.r),
            between(self.g, other.g),
            between(self.b, other.b),
            between(self.a, other.a),
        )
    }

    /// This color on top of another.
    pub fn over(self, below: Self) -> Self {
        let a = self.a + below.a * (1.0 - self.a);
        if a == 0.0 {
            return below;
        }
        let part = |top: f64, low: f64| (top * self.a + low * below.a * (1.0 - self.a)) / a;
        Self::new(
            part(self.r, below.r),
            part(self.g, below.g),
            part(self.b, below.b),
            a,
        )
    }

    /// How light it is, from 0 to 1.
    pub fn luminance(self) -> f64 {
        let line = |c: f64| {
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * line(self.r) + 0.7152 * line(self.g) + 0.0722 * line(self.b)
    }

    /// Hue from 0 to 360, the others from 0 to 1.
    pub fn hsv(h: f64, s: f64, v: f64, a: f64) -> Self {
        let part = |n: f64| {
            let k = (n + h / 60.0) % 6.0;
            v - v * s * k.min(4.0 - k).clamp(0.0, 1.0)
        };
        Self::new(part(5.0), part(3.0), part(1.0), a)
    }

    pub fn hsl(h: f64, s: f64, l: f64, a: f64) -> Self {
        let v = l + s * l.min(1.0 - l);
        let s = if v == 0.0 { 0.0 } else { 2.0 * (1.0 - l / v) };
        Self::hsv(h, s, v, a)
    }

    pub fn css(self) -> String {
        let part = |n: f64| (n * 255.0).round() as u8;
        let (r, g, b) = (part(self.r), part(self.g), part(self.b));
        let mut css = format!("#{r:02x}{g:02x}{b:02x}");
        if self.a < 1.0 {
            let _ = write!(css, "{:02x}", part(self.a));
        }
        css
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_words_and_mixtures() {
        let red = Color::from_argb(0x80ff_0000);
        assert_eq!(red.css(), "#ff000080");
        assert_eq!(red.argb(), 0x80ff_0000);
        assert_eq!(
            Color::from_hex("#0F8").map(Color::css),
            Some("#00ff88".into())
        );
        let white = Color::known("White").expect("white");
        assert_eq!(red.over(white).css(), "#ff7f7f");
        assert_eq!(Color::hsv(120.0, 1.0, 1.0, 1.0).css(), "#00ff00");
        assert_eq!(Color::hsl(240.0, 1.0, 0.5, 1.0).css(), "#0000ff");
    }
}
