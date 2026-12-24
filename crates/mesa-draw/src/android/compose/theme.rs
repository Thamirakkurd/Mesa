//! Material's colors, letters and shapes, and the values that everything below can ask for.

use super::super::color::Color;
use super::super::library::thing_of;
use super::super::run::{Leave, Run};
use super::super::value::{Args, Val};
use super::modify::density;

/// The colors of Material 3 by itself: their names, light and dark.
const COLORS: [(&str, i64, i64); 36] = [
    ("primary", 0x67_50a4, 0xd0_bcff),
    ("onPrimary", 0xff_ffff, 0x38_1e72),
    ("primaryContainer", 0xea_ddff, 0x4f_378b),
    ("onPrimaryContainer", 0x4f_378b, 0xea_ddff),
    ("inversePrimary", 0xd0_bcff, 0x67_50a4),
    ("secondary", 0x62_5b71, 0xcc_c2dc),
    ("onSecondary", 0xff_ffff, 0x33_2d41),
    ("secondaryContainer", 0xe8_def8, 0x4a_4458),
    ("onSecondaryContainer", 0x4a_4458, 0xe8_def8),
    ("tertiary", 0x7d_5260, 0xef_b8c8),
    ("onTertiary", 0xff_ffff, 0x49_2532),
    ("tertiaryContainer", 0xff_d8e4, 0x63_3b48),
    ("onTertiaryContainer", 0x63_3b48, 0xff_d8e4),
    ("background", 0xfe_f7ff, 0x14_1218),
    ("onBackground", 0x1d_1b20, 0xe6_e0e9),
    ("surface", 0xfe_f7ff, 0x14_1218),
    ("onSurface", 0x1d_1b20, 0xe6_e0e9),
    ("surfaceVariant", 0xe7_e0ec, 0x49_454f),
    ("onSurfaceVariant", 0x49_454f, 0xca_c4d0),
    ("surfaceTint", 0x67_50a4, 0xd0_bcff),
    ("inverseSurface", 0x32_2f35, 0xe6_e0e9),
    ("inverseOnSurface", 0xf5_eff7, 0x32_2f35),
    ("error", 0xb3_261e, 0xf2_b8b5),
    ("onError", 0xff_ffff, 0x60_1410),
    ("errorContainer", 0xf9_dedc, 0x8c_1d18),
    ("onErrorContainer", 0x8c_1d18, 0xf9_dedc),
    ("outline", 0x79_747e, 0x93_8f99),
    ("outlineVariant", 0xca_c4d0, 0x49_454f),
    ("scrim", 0x00_0000, 0x00_0000),
    ("surfaceBright", 0xfe_f7ff, 0x3b_383e),
    ("surfaceContainer", 0xf3_edf7, 0x21_1f26),
    ("surfaceContainerHigh", 0xec_e6f0, 0x2b_2930),
    ("surfaceContainerHighest", 0xe6_e0e9, 0x36_343b),
    ("surfaceContainerLow", 0xf7_f2fa, 0x1d_1b20),
    ("surfaceContainerLowest", 0xff_ffff, 0x0f_0d13),
    ("surfaceDim", 0xde_d8e1, 0x14_1218),
];

/// Those of Material 2.
const OLD_COLORS: [(&str, i64, i64); 12] = [
    ("primary", 0x62_00ee, 0xbb_86fc),
    ("primaryVariant", 0x37_00b3, 0x37_00b3),
    ("secondary", 0x03_dac6, 0x03_dac6),
    ("secondaryVariant", 0x01_8786, 0x03_dac6),
    ("background", 0xff_ffff, 0x12_1212),
    ("surface", 0xff_ffff, 0x12_1212),
    ("error", 0xb0_0020, 0xcf_6679),
    ("onPrimary", 0xff_ffff, 0x00_0000),
    ("onSecondary", 0x00_0000, 0x00_0000),
    ("onBackground", 0x00_0000, 0xff_ffff),
    ("onSurface", 0x00_0000, 0xff_ffff),
    ("onError", 0xff_ffff, 0x00_0000),
];

/// Size, height of a line, weight and gap between the letters.
const LETTERS: [(&str, f64, f64, i64, f64); 15] = [
    ("displayLarge", 57.0, 64.0, 400, -0.2),
    ("displayMedium", 45.0, 52.0, 400, 0.0),
    ("displaySmall", 36.0, 44.0, 400, 0.0),
    ("headlineLarge", 32.0, 40.0, 400, 0.0),
    ("headlineMedium", 28.0, 36.0, 400, 0.0),
    ("headlineSmall", 24.0, 32.0, 400, 0.0),
    ("titleLarge", 22.0, 28.0, 400, 0.0),
    ("titleMedium", 16.0, 24.0, 500, 0.2),
    ("titleSmall", 14.0, 20.0, 500, 0.1),
    ("bodyLarge", 16.0, 24.0, 400, 0.5),
    ("bodyMedium", 14.0, 20.0, 400, 0.2),
    ("bodySmall", 12.0, 16.0, 400, 0.4),
    ("labelLarge", 14.0, 20.0, 500, 0.1),
    ("labelMedium", 12.0, 16.0, 500, 0.5),
    ("labelSmall", 11.0, 16.0, 500, 0.5),
];
const OLD_LETTERS: [(&str, f64, f64, i64, f64); 13] = [
    ("h1", 96.0, 112.0, 300, -1.5),
    ("h2", 60.0, 72.0, 300, -0.5),
    ("h3", 48.0, 56.0, 400, 0.0),
    ("h4", 34.0, 40.0, 400, 0.25),
    ("h5", 24.0, 28.0, 400, 0.0),
    ("h6", 20.0, 24.0, 500, 0.15),
    ("subtitle1", 16.0, 24.0, 400, 0.15),
    ("subtitle2", 14.0, 20.0, 500, 0.1),
    ("body1", 16.0, 24.0, 400, 0.5),
    ("body2", 14.0, 20.0, 400, 0.25),
    ("button", 14.0, 20.0, 500, 1.25),
    ("caption", 12.0, 16.0, 400, 0.4),
    ("overline", 10.0, 16.0, 400, 1.5),
];

const SHAPES: [(&str, f64); 7] = [
    ("extraSmall", 4.0),
    ("small", 8.0),
    ("medium", 12.0),
    ("large", 16.0),
    ("extraLarge", 28.0),
    ("largeIncreased", 20.0),
    ("extraLargeIncreased", 32.0),
];

fn rgb(color: i64) -> Val {
    Val::Color(Color::from_argb(0xff00_0000 | color))
}

pub fn round_thing(dp: f64) -> Val {
    let corner = Val::Dp(dp);
    Val::thing(
        "Round",
        vec![
            ("topStart", corner.clone()),
            ("topEnd", corner.clone()),
            ("bottomEnd", corner.clone()),
            ("bottomStart", corner),
        ],
    )
}

fn colors_with(all: &[(&'static str, i64, i64)], dark: bool, args: &Args) -> Val {
    let given = |name: &str| {
        let found = args
            .all
            .iter()
            .find(|(known, _)| known.as_deref() == Some(name));
        found
            .map(|(_, value)| value.clone())
            .filter(|value| matches!(value, Val::Color(_)))
    };
    let mut fields: Vec<(&str, Val)> = all
        .iter()
        .enumerate()
        .map(|(at, (name, light, deep))| {
            let by_place = args.all.get(at).filter(|(name, _)| name.is_none());
            let own = given(name).or_else(|| by_place.map(|(_, value)| value.clone()));
            (
                *name,
                own.unwrap_or_else(|| rgb(if dark { *deep } else { *light })),
            )
        })
        .collect();
    fields.push(("isLight", Val::Bool(!dark)));
    Val::thing("Colors", fields)
}

impl Run {
    pub(super) fn is_old(&self) -> bool {
        self.ui.locals.get("Old").is_some_and(|all| !all.is_empty())
    }

    /// `MaterialTheme.colorScheme` and its likes.
    pub(crate) fn theme(&mut self, name: &str) -> Val {
        let known = self.ui.locals.get(name).and_then(|all| all.last()).cloned();
        match (known, name) {
            (Some(known), _) => known,
            (None, "colorScheme") => colors_with(&COLORS, false, &Args::default()),
            (None, "colors") => colors_with(&OLD_COLORS, false, &Args::default()),
            (None, "typography") => self.letters(&Args::default()),
            (None, "shapes") => shapes(&Args::default()),
            _ => Val::Lib(format!("MaterialTheme.{name}").into()),
        }
    }

    fn letters(&self, args: &Args) -> Val {
        let all = LETTERS.iter().chain(&OLD_LETTERS);
        let family = args
            .named("defaultFontFamily")
            .get("defaultFontFamily")
            .cloned();
        let family = family.filter(|_| args.has("defaultFontFamily"));
        let fields = all.map(|(name, size, high, weight, gap)| {
            let own = args
                .all
                .iter()
                .find(|(known, _)| known.as_deref() == Some(*name));
            if let Some((_, own @ Val::Thing(_))) = own {
                return (*name, own.clone());
            }
            let mut looks = vec![
                ("fontSize", Val::Sp(*size)),
                ("lineHeight", Val::Sp(*high)),
                (
                    "fontWeight",
                    Val::thing("FontWeight", vec![("weight", Val::Int(*weight))]),
                ),
                ("letterSpacing", Val::Sp(*gap)),
            ];
            if let Some(family) = &family {
                looks.push(("fontFamily", family.clone()));
            }
            (*name, Val::thing("TextStyle", looks))
        });
        Val::thing("Typography", fields.collect())
    }

    /// A color of the theme by its name.
    pub(crate) fn color(&mut self, name: &str) -> Color {
        if let Some(own) = self.views.colors.get(name) {
            return *own;
        }
        let old = self.is_old();
        let colors = self.theme(if old { "colors" } else { "colorScheme" });
        let found = colors.part(name).or_else(|| {
            // Material 2 has fewer of them.
            let near = match name {
                "surfaceContainer"
                | "surfaceContainerLow"
                | "surfaceContainerHigh"
                | "surfaceContainerHighest" => "surface",
                "onSurfaceVariant" => "onSurface",
                "secondaryContainer" | "primaryContainer" => "primary",
                "onSecondaryContainer" | "onPrimaryContainer" => "onPrimary",
                "outline" | "outlineVariant" => "onSurface",
                _ => return None,
            };
            colors.part(near)
        });
        match found {
            Some(Val::Color(color)) if old && name.starts_with("outline") => color.alpha(0.12),
            Some(Val::Color(color)) => color,
            _ => Color::NONE,
        }
    }

    pub(super) fn type_style(&mut self, name: &str) -> Val {
        self.theme("typography").part(name).unwrap_or(Val::Null)
    }

    /// The color of what stands on a surface.
    pub(super) fn content_color(&mut self) -> Color {
        match self.local("LocalContentColor") {
            Val::Color(color) => color,
            _ => Color::from_argb(0xff00_0000),
        }
    }

    /// The color for what stands on `below`, if that is a color of the theme.
    pub(super) fn color_on(&mut self, below: Color) -> Option<Color> {
        let old = self.is_old();
        let colors = self.theme(if old { "colors" } else { "colorScheme" });
        let pairs = [
            ("primary", "onPrimary"),
            ("secondary", "onSecondary"),
            ("tertiary", "onTertiary"),
            ("background", "onBackground"),
            ("error", "onError"),
            ("primaryContainer", "onPrimaryContainer"),
            ("secondaryContainer", "onSecondaryContainer"),
            ("tertiaryContainer", "onTertiaryContainer"),
            ("errorContainer", "onErrorContainer"),
            ("inverseSurface", "inverseOnSurface"),
            ("surface", "onSurface"),
            ("surfaceVariant", "onSurfaceVariant"),
            ("surfaceContainer", "onSurface"),
            ("surfaceContainerHigh", "onSurface"),
            ("surfaceContainerHighest", "onSurface"),
            ("surfaceContainerLow", "onSurface"),
            ("surfaceContainerLowest", "onSurface"),
            ("primaryVariant", "onPrimary"),
        ];
        let is =
            |name: &str| matches!(colors.part(name), Some(Val::Color(color)) if color == below);
        let (_, on) = pairs.iter().find(|(name, _)| is(name))?;
        match colors.part(on) {
            Some(Val::Color(color)) => Some(color),
            _ => None,
        }
    }

    /// Values of Compose itself.
    pub(super) fn known_local(&mut self, name: &str) -> Val {
        let (w, h) = self.ui.screen;
        match name {
            "LocalContentColor" => Val::Color(Color::from_argb(0xff00_0000)),
            "LocalTextStyle" => Val::thing("TextStyle", vec![("fontSize", Val::Sp(14.0))]),
            "LocalDensity" => density(),
            "LocalConfiguration" => Val::thing(
                "Configuration",
                vec![
                    ("screenWidthDp", Val::Int(w as i64)),
                    ("screenHeightDp", Val::Int(h as i64)),
                    ("smallestScreenWidthDp", Val::Int(w.min(h) as i64)),
                    (
                        "orientation",
                        Val::Lib("Configuration.ORIENTATION_PORTRAIT".into()),
                    ),
                    ("fontScale", Val::Float(1.0)),
                    ("uiMode", Val::Int(if self.dark { 0x21 } else { 0x11 })),
                ],
            ),
            "LocalWindowInfo" => {
                let px = super::super::library::number::DENSITY;
                let size = super::effect::size(w * px, h * px);
                Val::thing("WindowInfo", vec![("containerSize", size)])
            }
            "LocalLayoutDirection" => Val::Lib("LayoutDirection.Ltr".into()),
            "LocalInspectionMode" => Val::Bool(false),
            "LocalContentAlpha" => Val::Float(1.0),
            "LocalContext" | "LocalActivity" => Val::Lib("Context".into()),
            _ => Val::Lib(name.into()),
        }
    }

    pub(super) fn theme_call(&mut self, name: &str, args: &Args) -> Result<Option<Val>, Leave> {
        let dark = self.dark;
        Ok(Some(match name {
            "lightColorScheme" | "expressiveLightColorScheme" => colors_with(&COLORS, false, args),
            "darkColorScheme" => colors_with(&COLORS, true, args),
            "dynamicLightColorScheme" | "dynamicDarkColorScheme" => {
                colors_with(&COLORS, name.contains("Dark"), &Args::default())
            }
            "lightColors" => colors_with(&OLD_COLORS, false, args),
            "darkColors" => colors_with(&OLD_COLORS, true, args),
            "ColorScheme" => colors_with(&COLORS, dark, args),
            "Colors" => colors_with(&OLD_COLORS, dark, args),
            "Typography" => self.letters(args),
            "Shapes" => shapes(args),
            "FontFamily" | "Font" => thing_of(name, args),
            "contentColorFor" => {
                let Val::Color(below) = args.first() else {
                    return Ok(Some(Val::Color(self.content_color())));
                };
                let on = self.color_on(below);
                Val::Color(on.unwrap_or_else(|| self.content_color()))
            }
            "surfaceColorAtElevation" => Val::Color(self.color("surfaceContainer")),
            "lerp" => match (args.first(), args.at(1)) {
                (Val::Color(a), Val::Color(b)) => {
                    Val::Color(a.mix(b, args.at(2).float().unwrap_or(0.0)))
                }
                (a, _) => a,
            },
            "MaterialTheme" | "MaterialExpressiveTheme" => {
                let old = args.has("colors") || args.first().part("primaryVariant").is_some();
                let given = args.named(if old {
                    "colors typography shapes content"
                } else {
                    "colorScheme motionScheme shapes typography content"
                });
                // `MaterialTheme(colors, typography, shapes) { … }` by place can be either.
                let find = |kind: &str| {
                    let mut all = args.all.iter().map(|(_, value)| value);
                    all.find(|value| value.is_thing(kind)).cloned()
                };
                let mut values = Vec::new();
                if let Some(colors) = find("Colors") {
                    let name = if old { "colors" } else { "colorScheme" };
                    values.push((name.into(), colors));
                }
                let letters = find("Typography").unwrap_or_else(|| self.theme("typography"));
                let body = letters.part(if old { "body1" } else { "bodyLarge" });
                values.push(("typography".into(), letters));
                if let Some(shapes) = find("Shapes") {
                    values.push(("shapes".into(), shapes));
                }
                if let Some(body) = body {
                    let around = self.known_local("LocalTextStyle");
                    let body = self.merged(&around, &body);
                    values.push(("LocalTextStyle".into(), body));
                }
                if old {
                    values.push(("Old".into(), Val::Bool(true)));
                }
                let content = given.val("content");
                return self
                    .with_locals(values, |run| run.call(&content, Args::default()))
                    .map(Some);
            }
            "ProvideTextStyle" => {
                let around = self.local("LocalTextStyle");
                let style = self.merged(&around, &args.first());
                let content = args.last();
                let values = vec![("LocalTextStyle".into(), style)];
                return self
                    .with_locals(values, |run| run.call(&content, Args::default()))
                    .map(Some);
            }
            "calculateWindowSizeClass" | "currentWindowAdaptiveInfo" => {
                let compact = |kind: &str| Val::Lib(format!("{kind}.Compact").into());
                let class = Val::thing(
                    "WindowSizeClass",
                    vec![
                        ("widthSizeClass", compact("WindowWidthSizeClass")),
                        (
                            "heightSizeClass",
                            Val::Lib("WindowHeightSizeClass.Medium".into()),
                        ),
                        (
                            "windowWidthSizeClass",
                            Val::Lib("WindowWidthSizeClass.COMPACT".into()),
                        ),
                        (
                            "windowHeightSizeClass",
                            Val::Lib("WindowHeightSizeClass.MEDIUM".into()),
                        ),
                    ],
                );
                if name == "calculateWindowSizeClass" {
                    class
                } else {
                    Val::thing("WindowAdaptiveInfo", vec![("windowSizeClass", class)])
                }
            }
            _ => return Ok(None),
        }))
    }
}

fn shapes(args: &Args) -> Val {
    let given = args.named("extraSmall small medium large extraLarge");
    let fields = SHAPES.iter().map(|(name, dp)| {
        let own = given.get(name).cloned();
        (*name, own.unwrap_or_else(|| round_thing(*dp)))
    });
    Val::thing("Shapes", fields.collect())
}
