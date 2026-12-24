//! Views from the layout files of the app.

use super::super::library::number::DENSITY;
use super::super::resources::size;
use super::super::run::{Leave, Ran, Run};
use super::super::value::{Args, Val};
use super::super::xml::Tag;
use super::{constant, new_params, set, set_field, view_of};

/// `center_vertical|end` as the number that the code uses for it.
fn gravity(text: &str) -> i64 {
    text.split('|')
        .filter_map(|word| constant("Gravity", &word.trim().to_uppercase()))
        .fold(0, |all, one| all | one)
}

/// `textNumber|textPassword` as a number.
fn input_type(text: &str) -> i64 {
    let one = |word: &str| match word.trim() {
        "number" => 2,
        "numberDecimal" => 0x2002,
        "numberSigned" => 0x1002,
        "numberPassword" => 0x12,
        "phone" => 3,
        "textPassword" | "textWebPassword" => 0x81,
        "textVisiblePassword" => 0x91,
        "textEmailAddress" => 0x21,
        "textUri" => 0x11,
        "textMultiLine" => 0x2_0001,
        _ => 1,
    };
    text.split('|').map(one).fold(0, |all, one| all | one)
}

impl Run {
    /// The views of a layout file. `into`: the view that they belong to. If they are not to be
    /// added to it, it only says what the sizes in the file mean.
    pub(super) fn inflated(&mut self, layout: &Val, into: Option<&Val>, is_added: bool) -> Ran {
        let Val::Lib(path) = layout else {
            return Ok(Val::Null);
        };
        let name = path.rsplit('.').next().unwrap_or("").to_owned();
        let resources = self.resources.clone();
        let Some(mut tag) = resources.tag("layout", &name) else {
            return Ok(self.miss(path));
        };
        self.know_theme();
        self.views.is_used = true;
        // `<layout><data/><LinearLayout/></layout>`
        if &*tag.name == "layout" {
            if let Some(inner) = tag.children.iter().find(|one| &*one.name != "data") {
                tag = std::rc::Rc::new(inner.clone());
            }
        }
        if &*tag.name == "merge" {
            if let Some(into) = into {
                self.inflate_children(&tag, into, 0)?;
                return Ok(into.clone());
            }
        }
        let made = self.inflate_tag(&tag, 0)?;
        if let (Some(into), true) = (into, is_added) {
            self.add_view(into, &Args::of(vec![made]));
            return Ok(into.clone());
        }
        Ok(made)
    }

    fn inflate_children(&mut self, tag: &Tag, into: &Val, deep: usize) -> Result<(), Leave> {
        for child in &tag.children {
            if matches!(&*child.name, "requestFocus" | "tag" | "data") {
                continue;
            }
            if &*child.name == "include" {
                let layout = child.get("layout").and_then(|name| name.rsplit('/').next());
                let layout = Val::Lib(format!("R.layout.{}", layout.unwrap_or("")).into());
                let made = self.inflated(&layout, None, false)?;
                if view_of(&made).is_some() {
                    // What `<include>` itself says counts more.
                    for (name, value) in &child.attributes {
                        self.attribute(&made, name, value)?;
                    }
                    self.add_view(into, &Args::of(vec![made]));
                }
                continue;
            }
            let made = self.inflate_tag(child, deep + 1)?;
            self.add_view(into, &Args::of(vec![made]));
        }
        Ok(())
    }

    fn inflate_tag(&mut self, tag: &Tag, deep: usize) -> Ran {
        if deep > 60 {
            return Err(Leave::Stop);
        }
        let name = if &*tag.name == "view" {
            tag.get("class").unwrap_or("View").to_owned()
        } else {
            tag.name.to_string()
        };
        let short = name.rsplit('.').next().unwrap_or(&name).to_owned();
        let program = self.program.clone();
        let own = name
            .contains('.')
            .then(|| program.class(&short, 0))
            .flatten();
        let made = match own {
            Some(class) => {
                let args = Args::of(vec![Val::Lib("Context".into()), Val::Null]);
                self.make(class, args, None)?
            }
            None => match self.new_view(&short) {
                Some(view) => view,
                None => {
                    self.miss(&format!("<{short}>"));
                    self.new_view("FrameLayout").unwrap_or(Val::Null)
                }
            },
        };
        let Some(view) = view_of(&made) else {
            return Ok(made);
        };
        set(
            &view,
            "layoutParams",
            new_params(&Args::of(vec![Val::Int(-2), Val::Int(-2)])),
        );
        let mut style = tag.get("style").map(str::to_owned);
        if let Some(name) = style.as_deref().and_then(|style| style.strip_prefix('?')) {
            let name = name.rsplit(['/', ':']).next().unwrap_or(name).to_owned();
            style = self.views.theme.get(&name).cloned().or(Some(name));
        }
        if let Some(style) = style {
            self.styled(&view, &style)?;
        }
        for (name, value) in &tag.attributes {
            self.attribute(&made, name, value)?;
        }
        if &*tag.name == "fragment" || short == "FragmentContainerView" {
            if let Some(class) = tag.get("name").and_then(|name| name.rsplit('.').next()) {
                self.fragment_tag(&made, class, tag.get("navGraph"))?;
            }
        }
        self.inflate_children(tag, &made, deep)?;
        Ok(made)
    }

    /// What a style says about a view.
    fn styled(&mut self, view: &Val, style: &str) -> Result<(), Leave> {
        let is = |word: &str| style.contains(word);
        let is_button = is("Button") || is("button");
        if is_button && (is("Outlined") || is("outlined")) {
            set(view, "variant", Val::text("outlined"));
        } else if is_button && (is("TextButton") || is("Borderless") || is("borderless")) {
            set(view, "variant", Val::text("text"));
        } else if is_button && (is("Tonal") || is("tonal")) {
            set(view, "variant", Val::text("tonal"));
        } else if is("CardView") && (is("Outlined") || is("outlined")) {
            set(view, "variant", Val::text("outlined"));
        }
        if is("ProgressBar") {
            set(
                view,
                "isRound",
                Val::Bool(!is("Horizontal") && !is("Linear")),
            );
            if is("Small") {
                set(view, "isSmall", Val::Bool(true));
            }
        }
        self.text_look(view, style);
        let resources = self.resources.clone();
        for (name, value) in resources.style(style, self.dark) {
            self.attribute(view, &name, &value)?;
        }
        Ok(())
    }

    /// The sizes behind `TextAppearance.Material3.TitleLarge` and its likes.
    fn text_look(&mut self, view: &Val, style: &str) {
        if !style.contains("TextAppearance") && !style.contains("textAppearance") {
            return;
        }
        let sizes = [
            ("DisplayLarge", 57.0, false),
            ("DisplayMedium", 45.0, false),
            ("DisplaySmall", 36.0, false),
            ("HeadlineLarge", 32.0, false),
            ("HeadlineMedium", 28.0, false),
            ("HeadlineSmall", 24.0, false),
            ("TitleLarge", 22.0, false),
            ("TitleMedium", 16.0, true),
            ("TitleSmall", 14.0, true),
            ("BodyLarge", 16.0, false),
            ("BodyMedium", 14.0, false),
            ("BodySmall", 12.0, false),
            ("LabelLarge", 14.0, true),
            ("LabelMedium", 12.0, true),
            ("LabelSmall", 11.0, true),
            ("Headline1", 96.0, false),
            ("Headline2", 60.0, false),
            ("Headline3", 48.0, false),
            ("Headline4", 34.0, false),
            ("Headline5", 24.0, false),
            ("Headline6", 20.0, true),
            ("Subtitle1", 16.0, false),
            ("Subtitle2", 14.0, true),
            ("Body1", 16.0, false),
            ("Body2", 14.0, false),
            ("Caption", 12.0, false),
            ("Large", 22.0, false),
            ("Medium", 18.0, false),
            ("Small", 14.0, false),
        ];
        if let Some((_, size, is_medium)) = sizes.iter().find(|(name, ..)| style.ends_with(name)) {
            set(view, "textSize", Val::Float(*size));
            if *is_medium {
                set(view, "textFontWeight", Val::Int(500));
            }
        }
    }

    /// Something in the file about a size, in pixels.
    fn px(&mut self, text: &str) -> Option<f64> {
        let mut text = text.to_owned();
        for _ in 0..4 {
            if let Some(name) = text.strip_prefix("@dimen/") {
                return Some(self.resources.dimen(name)? * DENSITY);
            }
            let Some(name) = text.strip_prefix('?') else {
                break;
            };
            let name = name.rsplit(['/', ':']).next().unwrap_or(name).to_owned();
            match name.as_str() {
                "actionBarSize" => return Some(64.0 * DENSITY),
                "listPreferredItemHeight" => return Some(64.0 * DENSITY),
                _ => text = self.views.theme.get(&name)?.clone(),
            }
        }
        Some(size(&text)? * DENSITY)
    }

    /// Words in the file, or the name of some.
    fn file_words(&self, text: &str) -> String {
        match text
            .strip_prefix("@string/")
            .or(text.strip_prefix("@android:string/"))
        {
            Some("ok") => "OK".to_owned(),
            Some("cancel") => "Cancel".to_owned(),
            Some(name) => self
                .resources
                .string(name)
                .unwrap_or_else(|| name.replace('_', " ")),
            None => super::super::resources::plain(text),
        }
    }

    /// One attribute of a tag, such as `android:layout_width="match_parent"`.
    pub(super) fn attribute(&mut self, on: &Val, name: &str, value: &str) -> Result<(), Leave> {
        let Some(view) = view_of(on) else {
            return Ok(());
        };
        let put = |name: &str, value: Val| set(&view, name, value);
        if let Some(rest) = name.strip_prefix("layout_") {
            let params = self.view_member(on, "layoutParams")?.unwrap_or(Val::Null);
            let size = match value {
                "match_parent" | "fill_parent" => Some(-1.0),
                "wrap_content" => Some(-2.0),
                other => self.px(other),
            };
            let px = |n: Option<f64>| Val::Float(n.unwrap_or(0.0));
            let all: &[&str] = match rest {
                "width" => {
                    set_field(&params, "width", px(size));
                    &[]
                }
                "height" => {
                    set_field(&params, "height", px(size));
                    &[]
                }
                "weight" => {
                    set_field(&params, "weight", Val::Float(value.parse().unwrap_or(0.0)));
                    &[]
                }
                "gravity" => {
                    set_field(&params, "gravity", Val::Int(gravity(value)));
                    &[]
                }
                "margin" => &["marginStart", "topMargin", "marginEnd", "bottomMargin"],
                "marginHorizontal" => &["marginStart", "marginEnd"],
                "marginVertical" => &["topMargin", "bottomMargin"],
                "marginStart" | "marginLeft" => &["marginStart"],
                "marginEnd" | "marginRight" => &["marginEnd"],
                "marginTop" => &["topMargin"],
                "marginBottom" => &["bottomMargin"],
                "behavior" => {
                    if value.contains("ottom") || value.contains("BottomSheet") {
                        put("behavior", super::dialog::new_behavior(on));
                    }
                    &[]
                }
                // Where it stands among the others: `layout_below`, `layout_constraintTop_toTopOf`.
                rest => {
                    let to = if value == "parent" {
                        value
                    } else {
                        value.rsplit('/').next().unwrap_or(value)
                    };
                    set_field(&params, rest, Val::text(to));
                    &[]
                }
            };
            for side in all {
                set_field(&params, side, px(size));
            }
            return Ok(());
        }
        let number = |text: &str| text.trim_end_matches("sp").parse::<f64>().ok();
        match name {
            "id" => put(
                "id",
                Val::Lib(format!("R.id.{}", value.rsplit('/').next().unwrap_or("")).into()),
            ),
            "text" | "hint" | "title" | "subtitle" | "contentDescription" | "textOn"
            | "textOff" => {
                let words = self.file_words(value);
                put(name, Val::text(words));
            }
            "orientation" => put(name, Val::Int(i64::from(value == "vertical"))),
            "gravity" => put(name, Val::Int(gravity(value))),
            "foregroundGravity" => {}
            "padding" => {
                let px = Val::Float(self.px(value).unwrap_or(0.0));
                for side in ["paddingStart", "paddingTop", "paddingEnd", "paddingBottom"] {
                    put(side, px.clone());
                }
            }
            "paddingHorizontal" | "paddingVertical" => {
                let px = Val::Float(self.px(value).unwrap_or(0.0));
                let sides = if name == "paddingHorizontal" {
                    ["paddingStart", "paddingEnd"]
                } else {
                    ["paddingTop", "paddingBottom"]
                };
                sides.iter().for_each(|side| put(side, px.clone()));
            }
            "paddingLeft" => put("paddingStart", Val::Float(self.px(value).unwrap_or(0.0))),
            "paddingRight" => put("paddingEnd", Val::Float(self.px(value).unwrap_or(0.0))),
            "paddingStart" | "paddingEnd" | "paddingTop" | "paddingBottom" | "elevation"
            | "minWidth" | "minHeight" | "maxWidth" | "maxHeight" | "translationX"
            | "translationY" | "translationZ" | "drawablePadding" | "cornerRadius"
            | "strokeWidth" | "iconSize" | "iconPadding" | "lineSpacingExtra" | "lineHeight"
            | "dividerHeight" | "columnWidth" | "insetTop" | "insetBottom" | "cardCornerRadius"
            | "cardElevation" | "fabCustomSize" | "chipCornerRadius" | "chipStrokeWidth"
            | "indicatorSize" | "trackThickness" => {
                let to = match name {
                    "drawablePadding" => "compoundDrawablePadding",
                    "cardCornerRadius" => "radius",
                    other => other,
                };
                put(to, Val::Float(self.px(value).unwrap_or(0.0)));
            }
            "textSize" => put(
                name,
                Val::Float(self.px(value).unwrap_or(14.0 * DENSITY) / DENSITY),
            ),
            "textStyle" => {
                let style =
                    i64::from(value.contains("bold")) + 2 * i64::from(value.contains("italic"));
                put(name, Val::Int(style));
            }
            "fontFamily" | "typeface" => {
                let family = match value.strip_prefix("@font/") {
                    Some(font) => ("font", Val::Lib(format!("R.font.{font}").into())),
                    None => ("family", Val::text(value)),
                };
                put("typeface", Val::thing("Typeface", vec![family]));
            }
            "textFontWeight" | "maxLines" | "minLines" | "lines" | "max" | "min"
            | "columnCount" | "rowCount" | "spanCount" | "maxLength" | "ems" | "valueFrom"
            | "valueTo" => {
                put(
                    name,
                    number(value).map_or(Val::Null, |n| Val::Int(n as i64)),
                );
            }
            "progress" | "value" => put("progress", Val::Float(number(value).unwrap_or(0.0))),
            "alpha"
            | "letterSpacing"
            | "lineSpacingMultiplier"
            | "scaleX"
            | "scaleY"
            | "rotation"
            | "weightSum"
            | "shadowDx"
            | "shadowDy"
            | "shadowRadius" => {
                put(name, Val::Float(number(value).unwrap_or(0.0)));
            }
            "visibility" => {
                let n = match value {
                    "gone" => 8,
                    "invisible" => 4,
                    _ => 0,
                };
                put(name, Val::Int(n));
            }
            "src" | "srcCompat" => {
                if view.part("drawable").is_none() || name == "srcCompat" {
                    put("drawable", drawable_name(value));
                }
            }
            "background" | "foreground" | "icon" | "navigationIcon" | "logo" | "chipIcon"
            | "button" | "thumb" | "progressDrawable" => put(name, drawable_name(value)),
            "drawableStart"
            | "drawableEnd"
            | "drawableTop"
            | "drawableBottom"
            | "drawableStartCompat"
            | "drawableEndCompat"
            | "drawableTopCompat"
            | "drawableBottomCompat" => put(name.trim_end_matches("Compat"), drawable_name(value)),
            "drawableLeft" | "drawableLeftCompat" => put("drawableStart", drawable_name(value)),
            "drawableRight" | "drawableRightCompat" => put("drawableEnd", drawable_name(value)),
            "tint" => put("imageTintList", Val::text(value)),
            "drawableTint" => put("compoundDrawableTintList", Val::text(value)),
            "textColor"
            | "backgroundTint"
            | "iconTint"
            | "strokeColor"
            | "cardBackgroundColor"
            | "textColorHint"
            | "progressTint"
            | "indicatorColor"
            | "trackColor"
            | "thumbTint"
            | "trackTint"
            | "buttonTint"
            | "chipBackgroundColor"
            | "chipStrokeColor"
            | "tabTextColor"
            | "tabSelectedTextColor"
            | "tabIndicatorColor"
            | "itemIconTint"
            | "itemTextColor"
            | "shadowColor"
            | "titleTextColor"
            | "subtitleTextColor" => {
                let to = match name {
                    "backgroundTint" => "backgroundTintList",
                    "textColorHint" => "hintTextColor",
                    "progressTint" | "indicatorColor" => "progressTintList",
                    other => other,
                };
                put(to, Val::text(value));
            }
            "scaleType" => put(name, Val::Lib(format!("ScaleType.{}", scale(value)).into())),
            "ellipsize" => put(
                name,
                Val::Lib(format!("TruncateAt.{}", value.to_uppercase()).into()),
            ),
            "inputType" => put(name, Val::Int(input_type(value))),
            "singleLine" => put("isSingleLine", Val::Bool(value == "true")),
            "textAllCaps" => put("isAllCaps", Val::Bool(value == "true")),
            "checked" | "enabled" | "clickable" | "focusable" | "selected" | "activated"
            | "indeterminate" | "singleSelection" | "fillViewport" | "baselineAligned" => {
                let mut letters = name.chars();
                let first = letters
                    .next()
                    .map(|c| c.to_ascii_uppercase())
                    .unwrap_or('X');
                let to = if name == "indeterminate" {
                    "isIndeterminate".to_owned()
                } else {
                    format!("is{first}{}", letters.as_str())
                };
                put(&to, Val::Bool(value == "true"));
            }
            "includeFontPadding" | "adjustViewBounds" | "clipToPadding" | "clipChildren"
            | "clipToOutline" => put(name, Val::Bool(value == "true")),
            "textAlignment" => {
                let n = match value {
                    "center" => 4,
                    "textEnd" | "viewEnd" => 6,
                    "textStart" | "viewStart" => 5,
                    _ => 1,
                };
                put(name, Val::Int(n));
            }
            "textAppearance" => {
                let style = match value.strip_prefix('?') {
                    Some(name) => {
                        let name = name.rsplit(['/', ':']).next().unwrap_or(name).to_owned();
                        self.views.theme.get(&name).cloned().unwrap_or(name)
                    }
                    None => value.to_owned(),
                };
                self.styled(&view, &style)?;
            }
            "theme" => {}
            "onClick" => {
                // The name of a function of the screen.
                put("onClickName", Val::text(value));
            }
            "menu" => {
                let name = value.rsplit('/').next().unwrap_or("");
                let menu = self.menu_of(&Val::Lib(format!("R.menu.{name}").into()));
                put("menu", menu);
            }
            "headerLayout" => {
                let layout =
                    Val::Lib(format!("R.layout.{}", value.rsplit('/').next().unwrap_or("")).into());
                self.inflated(&layout, Some(on), true)?;
            }
            "entries" => {
                let name = value.rsplit('/').next().unwrap_or("");
                let all = self
                    .resources
                    .array(name)
                    .into_iter()
                    .map(Val::text)
                    .collect();
                put(
                    "adapter",
                    Val::thing("ArrayAdapter", vec![("items", Val::list(all))]),
                );
            }
            "listitem" => put("example", Val::text(value.rsplit('/').next().unwrap_or(""))),
            "layoutManager" => {
                let name = value.rsplit('.').next().unwrap_or(value);
                put("layoutManager", Val::thing(name, Vec::new()));
            }
            "behavior_peekHeight" | "behavior_hideable" | "behavior_skipCollapsed" => {
                let behavior = view
                    .part("behavior")
                    .unwrap_or_else(|| super::dialog::new_behavior(on));
                let rest = name.trim_start_matches("behavior_");
                let value = match value {
                    "true" => Val::Bool(true),
                    "false" => Val::Bool(false),
                    other => self.px(other).map_or(Val::Int(-1), Val::Float),
                };
                let part = if rest == "peekHeight" {
                    "peekHeight"
                } else {
                    "isHideable"
                };
                set_field(&behavior, part, value);
                put("behavior", behavior);
            }
            _ => {}
        }
        Ok(())
    }

    /// Read the theme of the app: its colors, and what else it says.
    pub(super) fn know_theme(&mut self) {
        if !self.views.theme.is_empty() {
            return;
        }
        let resources = self.resources.clone();
        let Some(name) = resources.theme.clone() else {
            self.views.theme.insert("theme".to_owned(), String::new());
            return;
        };
        for (part, value) in resources.style(&name, self.dark) {
            self.views.theme.entry(part).or_insert(value);
        }
        self.views.theme.insert("theme".to_owned(), name);
        let names = [
            ("colorPrimary", "primary"),
            ("colorOnPrimary", "onPrimary"),
            ("colorPrimaryContainer", "primaryContainer"),
            ("colorOnPrimaryContainer", "onPrimaryContainer"),
            ("colorSecondary", "secondary"),
            ("colorOnSecondary", "onSecondary"),
            ("colorSecondaryContainer", "secondaryContainer"),
            ("colorOnSecondaryContainer", "onSecondaryContainer"),
            ("colorTertiary", "tertiary"),
            ("colorError", "error"),
            ("colorBackground", "background"),
            ("windowBackground", "background"),
            ("colorSurface", "surface"),
            ("colorOnSurface", "onSurface"),
            ("colorOnBackground", "onSurface"),
            ("textColorPrimary", "onSurface"),
            ("colorSurfaceVariant", "surfaceVariant"),
            ("colorOnSurfaceVariant", "onSurfaceVariant"),
            ("colorOutline", "outline"),
            ("colorOutlineVariant", "outlineVariant"),
            ("colorSurfaceContainer", "surfaceContainer"),
            ("colorSurfaceContainerLow", "surfaceContainerLow"),
            ("colorSurfaceContainerHigh", "surfaceContainerHigh"),
            ("colorSurfaceContainerHighest", "surfaceContainerHighest"),
        ];
        for (from, to) in names {
            let Some(value) = self.views.theme.get(from).cloned() else {
                continue;
            };
            if let Some(color) = self.color_text(&value, super::drawable::States::default()) {
                self.views.colors.insert(to, color);
            }
        }
    }
}

/// `@drawable/name`, `@color/name`, `#fff`: as what the code would say.
fn drawable_name(text: &str) -> Val {
    if text == "@null" {
        return Val::Null;
    }
    match text.strip_prefix('@').and_then(|text| text.split_once('/')) {
        Some((kind, name)) if !text.starts_with("@android") => {
            Val::Lib(format!("R.{}.{name}", kind.trim_start_matches('+')).into())
        }
        _ => Val::text(text),
    }
}

/// `centerCrop` as `CENTER_CROP`.
fn scale(text: &str) -> String {
    crate::examples::snake(text).to_uppercase()
}
