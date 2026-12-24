//! What Kotlin and Android bring along, as far as an interface needs it.

pub mod flow;
mod kept;
pub mod list;
pub mod number;
pub mod pattern;
pub mod text;
pub mod time;

use std::rc::Rc;

use super::color::Color;
use super::run::{failure, Leave, Pause, Ran, Run};
use super::scope::Scope;
use super::value::{changed, Args, From, Val};
use super::views;

/// Things of libraries that are made with their parts, and how those are called.
const MADE_OF: [(&str, &str); 36] = [
    ("Pair", "first second"),
    ("Triple", "first second third"),
    ("Offset", "x y"),
    ("PointF", "x y"),
    ("Point", "x y"),
    ("IntOffset", "x y"),
    ("DpOffset", "x y"),
    ("Size", "width height"),
    ("IntSize", "width height"),
    ("DpSize", "width height"),
    ("CornerRadius", "x y"),
    ("Rect", "left top right bottom"),
    ("RoundRect", "left top right bottom cornerRadius"),
    ("BorderStroke", "width brush"),
    ("Shadow", "color offset blurRadius"),
    ("Stroke", "width miter cap join pathEffect"),
    ("TextRange", "start end"),
    ("TextFieldValue", "text selection composition"),
    ("FontWeight", "weight"),
    ("DateFormat", "pattern"),
    ("SimpleDateFormat", "pattern locale"),
    ("IndexedValue", "index value"),
    ("TransformOrigin", "pivotFractionX pivotFractionY"),
    (
        "KeyboardOptions",
        "capitalization autoCorrect keyboardType imeAction",
    ),
    (
        "KeyboardActions",
        "onDone onGo onNext onPrevious onSearch onSend",
    ),
    (
        "DialogProperties",
        "dismissOnBackPress dismissOnClickOutside securePolicy",
    ),
    ("GridItemSpan", "currentLineSpan"),
    (
        "ParagraphStyle",
        "textAlign textDirection lineHeight textIndent",
    ),
    ("LocaleList", "locales"),
    ("ColorPainter", "color"),
    ("BitmapPainter", "image"),
    ("SolidColor", "value"),
    ("TextStyle", TEXT_STYLE),
    ("SpanStyle", TEXT_STYLE),
    ("Regex", "pattern option"),
    ("Date", "ms"),
];
const TEXT_STYLE: &str = "color fontSize fontWeight fontStyle fontSynthesis fontFamily \
    fontFeatureSettings letterSpacing baselineShift textGeometricTransform localeList background \
    textDecoration shadow drawStyle textAlign textDirection lineHeight textIndent platformStyle \
    lineHeightStyle lineBreak hyphens textMotion";

/// Something of a library that nobody here knows more about: its name and what it was given.
pub fn thing_of(kind: &str, args: &Args) -> Val {
    let names: Vec<String> = (0..args.len()).map(|at| at.to_string()).collect();
    let fields = args.all.iter().zip(&names).map(|((name, value), place)| {
        let name = name.as_deref().unwrap_or(place);
        (name, value.clone())
    });
    Val::thing(kind, fields.collect())
}

/// The part of such a thing, by its name or by its place.
pub fn given(value: &Val, name: &str, place: usize) -> Option<Val> {
    let found = value.part(name).or_else(|| value.part(&place.to_string()));
    found.filter(|value| !value.is_nothing())
}

impl Run {
    pub(super) fn library_name(&mut self, name: &str) -> Option<Val> {
        Some(match name {
            "Modifier" => Val::modifier(Vec::new()),
            "Unit" => Val::Unit,
            "PI" => Val::Float(std::f64::consts::PI),
            "E" => Val::Float(std::f64::consts::E),
            "EmptyCoroutineContext" | "GlobalScope" => scope_thing(),
            _ => return None,
        })
    }

    /// `path.name`, where `path` is a name of a library.
    pub(super) fn lib_member(&mut self, path: &str, name: &str) -> Val {
        let last = path.rsplit('.').next().unwrap_or("");
        let two = |kind: &str, x: f64, y: f64| {
            let (a, b) = if kind.ends_with("Size") {
                ("width", "height")
            } else {
                ("x", "y")
            };
            Val::thing(kind, vec![(a, Val::Float(x)), (b, Val::Float(y))])
        };
        if name.ends_with(char::is_uppercase) {
            if let Some(n) = views::constant(path, name) {
                return Val::Int(n);
            }
        }
        match (last, name) {
            ("Color", _) if name.ends_with(char::is_uppercase) && Color::known(name).is_some() => {
                return Val::Int(Color::known(name).map_or(0, Color::argb));
            }
            ("displayMetrics", _) => {
                let (w, h) = self.ui.screen;
                match name {
                    "density" | "scaledDensity" => return Val::Float(number::DENSITY),
                    "densityDpi" => return Val::Int(480),
                    "widthPixels" => return Val::Int((w * number::DENSITY) as i64),
                    "heightPixels" => return Val::Int((h * number::DENSITY) as i64),
                    _ => {}
                }
            }
            ("configuration", "uiMode") => return Val::Int(if self.dark { 0x21 } else { 0x11 }),
            ("Build", "MANUFACTURER" | "BRAND") => return Val::text("Android"),
            ("Build", "MODEL" | "DEVICE" | "PRODUCT") => return Val::text("Phone"),
            ("configuration", "orientation") => return Val::Int(1),
            ("configuration", "fontScale") => return Val::Float(1.0),
            ("configuration", "layoutDirection") => return Val::Int(0),
            ("Color", _) => {
                if let Some(color) = Color::known(name) {
                    return Val::Color(color);
                }
            }
            (_, "current") if last.starts_with("Local") => return self.local(last),
            (_, "applicationContext" | "application") => {
                if let Some(app) = self.application() {
                    return app;
                }
            }
            ("lifecycle", "currentState") => return Val::Lib("Lifecycle.State.RESUMED".into()),
            ("MaterialTheme", _) => return self.theme(name),
            ("Dp", "Hairline") => return Val::Dp(1.0),
            ("Dp", "Unspecified") => return Val::Dp(f64::NAN),
            ("Dp", "Infinity") => return Val::Dp(f64::INFINITY),
            ("TextUnit", "Unspecified") => return Val::Sp(f64::NAN),
            ("Offset" | "Size" | "IntOffset" | "IntSize" | "DpSize" | "DpOffset", "Zero") => {
                return two(last, 0.0, 0.0);
            }
            ("Offset" | "Size", "Infinite") => return two(last, f64::INFINITY, f64::INFINITY),
            ("Offset" | "Size", "Unspecified") => return two(last, f64::NAN, f64::NAN),
            ("Rect", "Zero") => {
                let zero = |name| (name, Val::Float(0.0));
                return Val::thing(
                    "Rect",
                    vec![zero("left"), zero("top"), zero("right"), zero("bottom")],
                );
            }
            ("CornerRadius", "Zero") => return two("CornerRadius", 0.0, 0.0),
            ("Int", "MAX_VALUE") => return Val::Int(i64::from(i32::MAX)),
            ("Int", "MIN_VALUE") => return Val::Int(i64::from(i32::MIN)),
            ("Long", "MAX_VALUE") => return Val::Int(i64::MAX),
            ("Long", "MIN_VALUE") => return Val::Int(i64::MIN),
            ("Float" | "Double", "MAX_VALUE") => return Val::Float(f64::from(f32::MAX)),
            ("Float" | "Double", "MIN_VALUE") => return Val::Float(f64::from(f32::MIN_POSITIVE)),
            ("Float" | "Double", "POSITIVE_INFINITY") => return Val::Float(f64::INFINITY),
            ("Float" | "Double", "NaN") => return Val::Float(f64::NAN),
            ("Math", "PI") => return Val::Float(std::f64::consts::PI),
            ("VERSION", "SDK_INT") => return Val::Int(36),
            ("VERSION_CODES", code) => return Val::Int(sdk(code)),
            ("BuildConfig", "DEBUG") => return Val::Bool(false),
            ("BuildConfig", "VERSION_NAME") => return Val::text(&self.resources.version),
            ("BuildConfig", "VERSION_CODE") => return Val::Int(1),
            ("TextStyle", "Default") => return Val::thing("TextStyle", Vec::new()),
            ("Duration", "ZERO") => return Val::Int(0),
            ("LocalTime", "MIN" | "MIDNIGHT") => return time::time(0),
            ("LocalTime", "MAX") => return time::time(86_399_999),
            ("LocalTime", "NOON") => return time::time(43_200_000),
            ("LocalDate" | "LocalDateTime" | "OffsetDateTime" | "Instant", "MIN" | "EPOCH") => {
                return time::time(0);
            }
            ("LocalDate" | "LocalDateTime" | "OffsetDateTime" | "Instant", "MAX") => {
                return time::time(4_102_444_800_000);
            }
            _ => {}
        }
        if let Some(value) = super::compose::default_of(last, name) {
            return value;
        }
        if path.is_empty() {
            return Val::Lib(name.into());
        }
        Val::Lib(format!("{path}.{name}").into())
    }

    /// `path.name(…)`, where `path` is a name of a library.
    pub(super) fn lib_method(
        &mut self,
        path: &str,
        name: &str,
        args: Args,
        scope: &Rc<Scope>,
    ) -> Ran {
        let is_package = !path.is_empty()
            && path
                .split('.')
                .all(|word| word.starts_with(char::is_lowercase));
        // `com.app.util.combine(…)`, and `kotlinx.coroutines.flow.combine(…)`, and
        // `android.widget.ScrollView(…)`
        if is_package {
            return if self.program.has_package(path) {
                self.call_outer(name, args, scope)
            } else {
                self.library_call(name, args, scope)
            };
        }
        if let Some(value) = self.view_lib_method(path, name, &args)? {
            return Ok(value);
        }
        if let Some(value) = self.kept_call(name, &args) {
            return Ok(value);
        }
        let last = path.rsplit('.').next().unwrap_or("");
        let first = args.first();
        let now = self.now_ms + self.ahead_min * 60_000;
        Ok(match (last, name) {
            ("Math" | "math", _) => number::call(name, &args).unwrap_or(Val::Float(0.0)),
            ("System", "currentTimeMillis") => Val::Int(self.now_ms),
            ("System", "nanoTime") => Val::Int(self.clock as i64 * 1_000_000),
            ("SystemClock", "elapsedRealtime" | "uptimeMillis") => Val::Int(self.clock as i64),
            // What a library in machine code does cannot be known. Apps have a way without it.
            ("System", "loadLibrary" | "load") => {
                return Err(Leave::Throw(failure("UnsatisfiedLinkError", Val::Null)));
            }
            (
                "LocalDate" | "LocalDateTime" | "LocalTime" | "ZonedDateTime" | "OffsetDateTime"
                | "Instant" | "System" | "Clock",
                "now",
            ) => time::time(now),
            ("Calendar", "getInstance") => time::time(now),
            ("LocalDate" | "LocalDateTime" | "OffsetDateTime" | "ZonedDateTime", "of") => {
                time::of(&args)
            }
            (
                "LocalDate" | "LocalDateTime" | "LocalTime" | "OffsetDateTime" | "ZonedDateTime"
                | "Instant",
                "parse",
            ) => match time::read(&first.shown()) {
                Some(value) => value,
                None => return Err(Leave::Throw(failure("DateTimeParseException", first))),
            },
            ("Duration", _) if name.starts_with("of") => {
                Val::Int(first.int().unwrap_or(0) * time::long(&name[2..]))
            }
            ("Duration" | "ChronoUnit", "between") => {
                let ms = |value: &Val| time::ms_of(value).unwrap_or(0);
                Val::Int(ms(&args.at(1)) - ms(&first))
            }
            ("DAYS" | "HOURS" | "MINUTES" | "SECONDS" | "WEEKS" | "MILLIS", "between")
                if path.contains("ChronoUnit") =>
            {
                let ms = |value: &Val| time::ms_of(value).unwrap_or(0);
                let unit = format!("{}{}", &last[..1], last[1..].to_lowercase());
                Val::Int((ms(&args.at(1)) - ms(&first)) / time::long(&unit).max(1))
            }
            ("LocalTime", "of") => {
                let n = |at: usize| args.at(at).int().unwrap_or(0);
                time::time(n(0) * 3_600_000 + n(1) * 60_000 + n(2) * 1000)
            }
            ("Instant", "ofEpochMilli" | "fromEpochMilliseconds") => {
                time::time(first.int().unwrap_or(0) + self.ahead_min * 60_000)
            }
            ("Instant", "ofEpochSecond") => {
                time::time(first.int().unwrap_or(0) * 1000 + self.ahead_min * 60_000)
            }
            ("DateTimeFormatter", "ofPattern") | ("DateFormat", "getBestDateTimePattern") => {
                Val::thing("DateFormat", vec![("pattern", first)])
            }
            ("DateTimeFormatter", "ofLocalizedDate") => {
                Val::thing("DateFormat", vec![("pattern", Val::text("d MMM yyyy"))])
            }
            ("String", "format") => {
                let mut all = args.values();
                if !matches!(all.first(), Some(Val::Text(_))) && !all.is_empty() {
                    all.remove(0);
                }
                let look = all.first().map(Val::shown).unwrap_or_default();
                Val::text(number::format(&look, all.get(1..).unwrap_or_default()))
            }
            ("UUID", "randomUUID") => {
                let number = self.next_number();
                Val::text(format!("00000000-0000-4000-8000-{number:012}"))
            }
            ("Integer" | "Long", "toHexString") => {
                Val::text(format!("{:x}", first.int().unwrap_or(0)))
            }
            ("Color", "parseColor") => {
                let color = Color::from_hex(&first.shown());
                Val::Int(color.map_or(0, Color::argb))
            }
            ("Color", "rgb" | "argb") => {
                let n = |at: usize| args.at(at).int().unwrap_or(0) & 0xff;
                Val::Int(if name == "rgb" {
                    0xff << 24 | n(0) << 16 | n(1) << 8 | n(2)
                } else {
                    n(0) << 24 | n(1) << 16 | n(2) << 8 | n(3)
                })
            }
            ("Color", "hsl" | "hsv") => {
                let n = |at: usize| args.at(at).float().unwrap_or(0.0);
                let a = args.at(3).float().unwrap_or(1.0);
                Val::Color(if name == "hsl" {
                    Color::hsl(n(0), n(1), n(2), a)
                } else {
                    Color::hsv(n(0), n(1), n(2), a)
                })
            }
            ("Random" | "Default", "nextInt" | "nextLong") => {
                // Always the same, so that a page looks the same when it is drawn again.
                let (from, to) = match args.len() {
                    0 => (0, 100),
                    1 => (0, first.int().unwrap_or(1)),
                    _ => (first.int().unwrap_or(0), args.at(1).int().unwrap_or(1)),
                };
                let at = self.next_number() as i64 * 7919;
                Val::Int(from + at.rem_euclid((to - from).max(1)))
            }
            ("Random" | "Default", "nextFloat" | "nextDouble") => {
                Val::Float((self.next_number() * 7919 % 1000) as f64 / 1000.0)
            }
            ("Random" | "Default", "nextBoolean") => {
                Val::Bool(self.next_number().is_multiple_of(2))
            }
            ("Log" | "Timber", _) => Val::Unit,
            ("Uri", "parse") => first,
            ("Uri", "encode" | "decode") => first,
            ("Toast", "makeText") => Val::thing("Toast", vec![("text", args.at(1))]),
            (
                "ConcurrentHashMap" | "Collections",
                "newKeySet" | "newSetFromMap" | "synchronizedSet",
            ) => Val::set(first.items().unwrap_or_default()),
            ("Collections", "synchronizedList" | "synchronizedMap" | "unmodifiableList") => first,
            ("Collections" | "Arrays", _) => {
                return self.library_call(
                    match name {
                        "asList" => "listOf",
                        other => other,
                    },
                    args,
                    scope,
                );
            }
            (_, "provides") => Val::thing(
                "Provided",
                vec![("key", Val::Lib(last.into())), ("value", first)],
            ),
            (_, "getDefault") => Val::Lib(last.into()),
            (_, "getSystemService") => return Ok(system_service(&args)),
            // Here the app may do everything that it asks for.
            (_, "checkSelfPermission" | "checkPermission") => Val::Int(0),
            (_, "isProviderEnabled" | "isLocationEnabled") => Val::Bool(true),
            (_, "shouldShowRequestPermissionRationale") => Val::Bool(false),
            ("Looper", _) => Val::Lib("Looper".into()),
            ("ValueAnimator", "areAnimatorsEnabled") => Val::Bool(true),
            ("RESUMED", "isAtLeast") => Val::Bool(true),
            (
                _,
                "getString" | "getText" | "getColor" | "getDimension" | "getDrawable"
                | "getQuantityString",
            ) => {
                return Ok(self.resource(name, &args).unwrap_or(Val::Null));
            }
            // The bars of the phone are not in the drawing.
            (_, "asPaddingValues") => super::compose::no_paddings(),
            _ if path.contains("WindowInsets") && name.starts_with("get") => Val::Int(0),
            // Only what the app adds itself to the bars of the phone is there.
            _ if path.contains("WindowInsets") => {
                let zero = super::compose::no_paddings();
                return match name {
                    "add" | "union" => Ok(edges_with(&zero, name, &first)),
                    _ => Ok(zero),
                };
            }
            _ => {
                if let Some(value) = self.compose_lib(last, name, &args)? {
                    return Ok(value);
                }
                let is_made = name.starts_with(char::is_uppercase);
                if is_made || last.ends_with("Defaults") {
                    return Ok(thing_of(name, &args));
                }
                if let Some(value) = self.any_method(&Val::Lib(path.into()), name, &args)? {
                    return Ok(value);
                }
                let what = format!("{path}.{name}()");
                self.miss(&what)
            }
        })
    }

    pub(super) fn library_member(
        &mut self,
        on: &Val,
        name: &str,
        scope: &Rc<Scope>,
    ) -> Result<Option<Val>, Leave> {
        if let (Val::Reference(reference), "isInitialized") = (on, name) {
            // `lateinit var view: View` has nothing yet, or something.
            let held = match &reference.0 {
                Some(of) => self.own_member(of, &reference.1, scope)?,
                None => None,
            };
            let is_there = held.is_some_and(|held| match held {
                Val::Text(text) => !text.is_empty(),
                held => !held.is_nothing(),
            });
            return Ok(Some(Val::Bool(is_there)));
        }
        if let Val::Thing(_) | Val::Object(_) = on {
            if let Some(value) = self.outside_member(on, name)? {
                return Ok(Some(value));
            }
        }
        Ok(match on {
            Val::State(_) if name == "value" || name.ends_with("Value") => {
                return self.value_of(on).map(Some)
            }
            Val::Text(_) | Val::List(_) | Val::Set(_) | Val::Map(_) => {
                list::list_member(on, name, scope)
            }
            Val::Int(_) | Val::Float(_) | Val::Dp(_) | Val::Sp(_) => number::member(on, name),
            Val::Char(c) if name == "code" => Some(Val::Int(i64::from(u32::from(*c)))),
            Val::Color(color) => Some(match name {
                "red" => Val::Float(color.r),
                "green" => Val::Float(color.g),
                "blue" => Val::Float(color.b),
                "alpha" => Val::Float(color.a),
                "value" => Val::Int(color.argb()),
                "isSpecified" => Val::Bool(!color.none),
                "isUnspecified" => Val::Bool(color.none),
                _ => return Ok(None),
            }),
            Val::Thing(thing) => {
                if let Some(part) = on.part(name) {
                    return Ok(Some(part));
                }
                if let Some(value) = time::member(on, name).filter(|_| &*thing.kind == "Time") {
                    return Ok(Some(value));
                }
                if &*thing.kind == "Range" {
                    return Ok(list::list_member(on, name, scope));
                }
                if &*thing.kind == "Network" {
                    let is_asked = name.starts_with("is");
                    let on_wifi = !matches!(name, "isActiveNetworkMetered" | "isRoaming");
                    return Ok(Some(if is_asked {
                        Val::Bool(on_wifi)
                    } else {
                        on.clone()
                    }));
                }
                if &*thing.kind == "Lazy" && name == "value" {
                    return self.value_of(on).map(Some);
                }
                if let Some(value) = self.compose_member(on, name)? {
                    return Ok(Some(value));
                }
                None
            }
            // What a class of the app has from the class of Android that it builds on.
            Val::Object(object) => match name {
                "viewModelScope" | "lifecycleScope" | "coroutineScope" => Some(scope_thing()),
                "applicationContext" if self.application().is_some() => self.application(),
                "applicationContext" | "baseContext" | "context" | "resources" | "window"
                | "assets" => {
                    let known = object.class.above.iter().any(|above| {
                        let class = self.program.class(&above.ty.name, object.class.file);
                        class.is_none()
                    });
                    known.then(|| Val::Lib("Context".into()))
                }
                "hashCode" => Some(Val::Int(0)),
                _ => None,
            },
            Val::Class(_) if name == "java" || name == "kotlin" => Some(on.clone()),
            Val::Lib(path) if path.ends_with("Context") && name == "resources" => Some(on.clone()),
            _ => None,
        })
    }

    pub(super) fn library_method(
        &mut self,
        on: &Val,
        name: &str,
        args: &Args,
        scope: &Rc<Scope>,
    ) -> Result<Option<Val>, Leave> {
        if matches!(name, "getSharedPreferences" | "getPreferences") {
            return Ok(self.kept_call(name, args));
        }
        if let Some(value) = self.kept_method(on, name, args)? {
            return Ok(Some(value));
        }
        if let (Val::Thing(thing), true) = (on, on.is_thing("Atomic")) {
            let before = on.part("value").unwrap_or(Val::Null);
            let sum = |n: i64| Val::Int(before.int().unwrap_or(0) + n);
            let by = args.first().int().unwrap_or(0);
            let (after, gives) = match name {
                "get" => return Ok(Some(before)),
                "set" | "lazySet" => (args.first(), Val::Unit),
                "getAndSet" => (args.first(), before.clone()),
                "incrementAndGet" => (sum(1), sum(1)),
                "decrementAndGet" => (sum(-1), sum(-1)),
                "getAndIncrement" => (sum(1), before.clone()),
                "getAndDecrement" => (sum(-1), before.clone()),
                "addAndGet" => (sum(by), sum(by)),
                "getAndAdd" => (sum(by), before.clone()),
                "compareAndSet" => {
                    let is_so = before.same(&args.first());
                    (
                        if is_so { args.at(1) } else { before.clone() },
                        Val::Bool(is_so),
                    )
                }
                "updateAndGet" => {
                    let after = self.call(&args.first(), Args::of(vec![before.clone()]))?;
                    (after.clone(), after)
                }
                _ => return Ok(None),
            };
            super::run::set_part(thing, "value", after);
            return Ok(Some(gives));
        }
        // `dialog.window?.let { … }` is the same for everything there is.
        let is_block = matches!(
            name,
            "let" | "also" | "apply" | "run" | "takeIf" | "takeUnless"
        ) && args.last().is_function();
        if let (Val::Thing(_) | Val::Object(_), false) = (on, is_block) {
            if let Some(value) = self.outside_method(on, name, args)? {
                return Ok(Some(value));
            }
        }
        let known = match on {
            Val::Text(text) => {
                let text = text.clone();
                self.text_method(&text, name, args)?
            }
            Val::Map(all) => {
                let all = all.clone();
                self.map_method(on, &all, name, args)?
            }
            Val::List(_) | Val::Set(_) => {
                let items = on.items().unwrap_or_default();
                self.list_method(on, items, name, args)?
            }
            Val::Char(c) => match (name, args.len()) {
                ("isDigit", 0) => Some(Val::Bool(c.is_ascii_digit())),
                ("isLetter", 0) => Some(Val::Bool(c.is_alphabetic())),
                ("isLetterOrDigit", 0) => Some(Val::Bool(c.is_alphanumeric())),
                ("isWhitespace", 0) => Some(Val::Bool(c.is_whitespace())),
                ("isUpperCase", 0) => Some(Val::Bool(c.is_uppercase())),
                ("isLowerCase", 0) => Some(Val::Bool(c.is_lowercase())),
                ("uppercaseChar" | "uppercase" | "toUpperCase" | "titlecase", _) => {
                    Some(Val::text(c.to_uppercase().collect::<String>()))
                }
                ("lowercaseChar" | "lowercase" | "toLowerCase", _) => {
                    Some(Val::text(c.to_lowercase().collect::<String>()))
                }
                ("digitToInt", 0) => Some(Val::Int(c.to_digit(10).map_or(0, i64::from))),
                _ => None,
            },
            Val::Int(_) | Val::Float(_) | Val::Dp(_) | Val::Sp(_) => number::method(on, name, args),
            Val::Bool(b) => match name {
                "not" => Some(Val::Bool(!b)),
                "and" => Some(Val::Bool(*b && args.first().is_true())),
                "or" => Some(Val::Bool(*b || args.first().is_true())),
                "xor" => Some(Val::Bool(*b != args.first().is_true())),
                _ => None,
            },
            Val::Color(color) => color_method(*color, name, args),
            Val::State(_) => self.flow_method(on, name, args)?,
            Val::Thing(thing) if &*thing.kind == "Range" => {
                let items = on.items().unwrap_or_default();
                self.list_method(on, items, name, args)?
            }
            Val::Thing(thing) if &*thing.kind == "Time" => time::method(on, name, args),
            Val::Thing(thing) if &*thing.kind == "Regex" => self.pattern_method(on, name, args)?,
            Val::Thing(thing) if &*thing.kind == "Network" => Some(match name {
                "hasCapability" => Val::Bool(true),
                "hasTransport" => Val::Bool(args.first().word() == "TRANSPORT_WIFI"),
                "getActiveNetwork"
                | "getNetworkCapabilities"
                | "getActiveNetworkInfo"
                | "getNetworkInfo" => on.clone(),
                _ => Val::Unit,
            }),
            Val::Thing(thing) if thing.kind.ends_with("DateFormat") && name == "format" => {
                let ms = time::ms_of(&args.first());
                let look = on
                    .part("pattern")
                    .map(|look| look.shown())
                    .unwrap_or_default();
                // A number is the time in the world, everything else is a clock on the wall.
                let ahead = match args.first() {
                    Val::Int(_) => self.ahead_min * 60_000,
                    _ => 0,
                };
                ms.map(|ms| Val::text(time::written(ms + ahead, &look)))
            }
            Val::Thing(thing) if &*thing.kind == "Comparator" => match name {
                "reversed" => {
                    let steps = on
                        .part("steps")
                        .and_then(|all| all.items())
                        .unwrap_or_default();
                    let turned = steps.iter().map(|step| {
                        let down = step.part("second").is_some_and(|down| down.is_true());
                        let work = step.part("first").unwrap_or(Val::Null);
                        Val::pair(work, Val::Bool(!down))
                    });
                    let steps = Val::list(turned.collect());
                    Some(Val::thing("Comparator", vec![("steps", steps)]))
                }
                _ => self.comparator(on, name, args),
            },
            Val::Thing(thing) if &*thing.kind == "Builder" => {
                let text = on.part("text").map(|text| text.shown()).unwrap_or_default();
                match name {
                    "append" | "appendLine" => {
                        let mut more = String::new();
                        for value in args.values() {
                            more.push_str(&self.written(&value));
                        }
                        if name == "appendLine" {
                            more.push('\n');
                        }
                        super::run::set_part(thing, "text", Val::text(text + &more));
                        Some(on.clone())
                    }
                    "toString" => Some(Val::text(text)),
                    "clear" => {
                        super::run::set_part(thing, "text", Val::text(""));
                        Some(on.clone())
                    }
                    _ => self.text_method(&text, name, args)?,
                }
            }
            Val::Null => match name {
                "isNullOrEmpty" | "isNullOrBlank" => Some(Val::Bool(true)),
                "orEmpty" => Some(Val::text("")),
                "toString" => Some(Val::text("null")),
                _ => None,
            },
            Val::Unknown(_) => match name {
                "isNullOrEmpty" | "isNullOrBlank" => Some(Val::Bool(true)),
                "collectAsState" | "collectAsStateWithLifecycle" | "observeAsState" => {
                    let first = args.named("initial initialValue").get("initial").cloned();
                    Some(Val::state(first.unwrap_or(Val::Null)))
                }
                "stateIn" => Some(Val::state(args.at(2))),
                // `prefs.data.map { it[KEY] ?: true }`: what there is without anything stored.
                "map" if args.first().is_function() => Some(Val::state_from(From::Others(
                    vec![on.clone()],
                    args.first(),
                ))),
                _ => None,
            },
            _ => None,
        };
        if known.is_some() {
            return Ok(known);
        }
        if let Some(value) = self.compose_method(on, name, args, scope)? {
            return Ok(Some(value));
        }
        self.any_method(on, name, args)
    }

    /// What can be done with every value.
    fn any_method(&mut self, on: &Val, name: &str, args: &Args) -> Result<Option<Val>, Leave> {
        let work = args.last();
        Ok(Some(match (name, args.len()) {
            ("let", 1) => return self.call(&work, Args::of(vec![on.clone()])).map(Some),
            ("run", 1) => {
                return self
                    .call_on(&work, Some(on.clone()), Args::default())
                    .map(Some)
            }
            ("also" | "apply", 1) => {
                if name == "also" {
                    self.call(&work, Args::of(vec![on.clone()]))?;
                } else {
                    self.call_on(&work, Some(on.clone()), Args::of(vec![on.clone()]))?;
                }
                on.clone()
            }
            ("takeIf" | "takeUnless", 1) => {
                let fits = self.call(&work, Args::of(vec![on.clone()]))?.is_true();
                if fits == (name == "takeIf") {
                    on.clone()
                } else {
                    Val::Null
                }
            }
            ("to", 1) => Val::pair(on.clone(), work),
            ("toString", 0) => Val::text(self.written(on)),
            ("equals", 1) => Val::Bool(on.same(&work)),
            ("hashCode", 0) => Val::Int(on.shown().len() as i64),
            // Work on another thread, or a little later.
            ("post" | "execute" | "submit" | "runOnUiThread" | "enqueue", 1)
                if work.is_function() =>
            {
                let number = self.put_off(work, None);
                Val::thing("Job", vec![("number", Val::Int(number as i64))])
            }
            ("postDelayed", 2) => {
                let ms = args.at(1).int().unwrap_or(0).max(0) as u64;
                self.put_off_with(args.first(), None, Args::default(), None, ms);
                Val::Bool(true)
            }
            ("launch" | "launchWhenStarted" | "launchWhenResumed", _) if work.is_function() => {
                self.launch(work, on.part("owner"))
            }
            ("async", _) if work.is_function() => Val::thing("Deferred", vec![("work", work)]),
            ("getSystemService", _) => system_service(args),
            ("getApplication" | "androidApplication" | "requireApplication", 0) => {
                return Ok(self.application().or(Some(Val::Lib("Context".into()))));
            }
            (
                "getString"
                | "getColor"
                | "getDimension"
                | "getDimensionPixelSize"
                | "getDrawable"
                | "getQuantityString"
                | "getStringArray"
                | "getText",
                1..,
            ) if args.first().word() != "" => {
                return Ok(self.resource(name, args));
            }
            ("show", 0) if on.is_thing("Toast") => {
                let text = on.part("text").unwrap_or(Val::Null);
                changed();
                self.ui.toast = Some((self.written(&text), self.clock + 3000));
                Val::Unit
            }
            ("copy", _) => match on {
                Val::Thing(thing) => {
                    let kind = thing.kind.clone();
                    let copy = Val::thing(&kind, Vec::new());
                    if let Val::Thing(new) = &copy {
                        *new.fields.borrow_mut() = thing.fields.borrow().clone();
                        for (at, (name, value)) in args.all.iter().enumerate() {
                            let place = thing.fields.borrow().get(at).map(|(name, _)| name.clone());
                            if let Some(name) = name.clone().or(place) {
                                super::run::set_part(new, &name, value.clone());
                            }
                        }
                    }
                    copy
                }
                _ => return Ok(None),
            },
            _ => return Ok(None),
        }))
    }

    fn launch(&mut self, work: Val, owner: Option<Val>) -> Val {
        let owner = owner.and_then(|owner| owner.int()).map(|n| n as u64);
        let owner = owner.or(self.ui.working);
        let number = self.put_off_with(work, Some(scope_thing()), Args::default(), owner, 0);
        Val::thing("Job", vec![("number", Val::Int(number as i64))])
    }

    /// `getString(R.string.name, …)` and its likes.
    pub(super) fn resource(&mut self, name: &str, args: &Args) -> Option<Val> {
        let Val::Lib(path) = args.first() else {
            return None;
        };
        let mut words = path.rsplit('.');
        let (key, kind) = (words.next()?, words.next()?);
        let resources = self.resources.clone();
        Some(match kind {
            "string" => {
                let text = resources
                    .string(key)
                    .unwrap_or_else(|| key.replace('_', " "));
                let more = args.values();
                if more.len() > 1 {
                    let more = &more[1..];
                    // `stringResource(id, *all)` or a list
                    return Some(Val::text(number::format(&text, more)));
                }
                Val::text(text.replace("%%", "%"))
            }
            "plurals" => {
                let count = args.at(1).int().unwrap_or(0);
                let text = resources.plural(key, count).unwrap_or_default();
                let more = args.values();
                Val::text(number::format(&text, more.get(2..).unwrap_or_default()))
            }
            "array" => {
                let all = resources.array(key);
                Val::list(all.iter().map(Val::text).collect())
            }
            "color" => {
                let color = resources.color(key, self.dark)?;
                if name == "colorResource" {
                    Val::Color(color)
                } else {
                    Val::Int(color.argb())
                }
            }
            "dimen" => Val::Dp(resources.dimen(key)?),
            "integer" => Val::Int(resources.integer(key)?),
            "bool" => Val::Bool(resources.bool(key)?),
            _ => args.first(),
        })
    }

    /// `name(…)`, if it is no function of the app.
    pub(super) fn library_call(&mut self, name: &str, args: Args, scope: &Rc<Scope>) -> Ran {
        if let Some(value) = number::call(name, &args) {
            return Ok(value);
        }
        if name.starts_with(char::is_uppercase) {
            if let Some(value) = self.view_call(name, &args)? {
                return Ok(value);
            }
        }
        if let Some(value) = self.plain_call(name, &args)? {
            return Ok(value);
        }
        if let Some(value) = self.compose_call(name, &args, scope)? {
            return Ok(value);
        }
        if let Some((_, parts)) = MADE_OF.iter().find(|(known, _)| *known == name) {
            let given = args.named(parts);
            let parts = parts.split(' ').filter(|part| !part.is_empty());
            let fields = parts.filter_map(|part| Some((part, given.get(part)?.clone())));
            return Ok(Val::thing(name, fields.collect()));
        }
        if super::run::is_error(name) {
            return Ok(failure(name, args.first()));
        }
        let work = args.last();
        if name.starts_with(char::is_uppercase) {
            // A part of a library that nobody knows here: at least what is in it can be seen.
            if self.ui.drawing && work.is_function() && (args.trailing || args.has("content")) {
                self.miss(&format!("{name} {{}}"));
                return self.unknown_part(&args);
            }
            return Ok(thing_of(name, &args));
        }
        if args.trailing && work.is_function() {
            return self.call(&work, Args::default());
        }
        let what = format!("{name}()");
        Ok(self.miss(&what))
    }

    fn plain_call(&mut self, name: &str, args: &Args) -> Result<Option<Val>, Leave> {
        if let Some(value) = self.kept_call(name, args) {
            return Ok(Some(value));
        }
        let first = args.first();
        let work = args.last();
        Ok(Some(match (name, args.len()) {
            (
                "listOf" | "mutableListOf" | "arrayListOf" | "arrayOf" | "intArrayOf"
                | "floatArrayOf" | "doubleArrayOf" | "longArrayOf" | "booleanArrayOf"
                | "mutableStateListOf" | "persistentListOf" | "immutableListOf" | "sequenceOf"
                | "emptyArray" | "emptyList" | "emptySequence" | "charArrayOf",
                _,
            ) => Val::list(args.values()),
            ("listOfNotNull", _) => {
                let all = args.values().into_iter();
                Val::list(all.filter(|value| !value.is_nothing()).collect())
            }
            (
                "setOf" | "mutableSetOf" | "hashSetOf" | "linkedSetOf" | "emptySet"
                | "persistentSetOf" | "mutableStateSetOf" | "sortedSetOf",
                _,
            ) => Val::set(args.values()),
            (
                "mapOf" | "mutableMapOf" | "hashMapOf" | "linkedMapOf" | "emptyMap"
                | "mutableStateMapOf" | "persistentMapOf" | "sortedMapOf",
                _,
            ) => {
                let pair = |value: Val| {
                    let part = |name: &str| value.part(name).unwrap_or(Val::Null);
                    (part("first"), part("second"))
                };
                Val::map(args.values().into_iter().map(pair).collect())
            }
            ("ArrayList" | "LinkedList" | "ArrayDeque" | "CopyOnWriteArrayList", 0 | 1) => {
                Val::list(first.items().unwrap_or_default())
            }
            ("CopyOnWriteArraySet" | "HashSet" | "LinkedHashSet" | "TreeSet", 0 | 1) => {
                Val::set(first.items().unwrap_or_default())
            }
            ("arrayOfNulls", 1) => {
                let count = usize::try_from(first.int().unwrap_or(0))
                    .unwrap_or(0)
                    .min(10_000);
                Val::list(vec![Val::Null; count])
            }
            ("AtomicInteger" | "AtomicLong" | "AtomicBoolean" | "AtomicReference", _) => {
                let first = match (name, &first) {
                    ("AtomicInteger" | "AtomicLong", Val::Null) => Val::Int(0),
                    ("AtomicBoolean", Val::Null) => Val::Bool(false),
                    _ => first,
                };
                Val::thing("Atomic", vec![("value", first)])
            }
            ("JSONObject", 0 | 1) => Val::map(Vec::new()),
            ("JSONArray", 0 | 1) => Val::list(
                first
                    .items()
                    .filter(|_| !matches!(first, Val::Text(_)))
                    .unwrap_or_default(),
            ),
            ("HashMap" | "LinkedHashMap" | "ConcurrentHashMap" | "TreeMap" | "WeakHashMap", _) => {
                let all = first.items().unwrap_or_default();
                let part = |value: &Val, name: &str| value.part(name).unwrap_or(Val::Null);
                let pairs = all.iter().map(|one| (part(one, "key"), part(one, "value")));
                Val::map(pairs.collect())
            }
            ("List" | "MutableList" | "Array", 2) => return self.list_of(&first, &work).map(Some),
            ("IntArray" | "FloatArray" | "LongArray" | "BooleanArray" | "DoubleArray", _) => {
                let work = args.at(1);
                let list = self.list_of(&first, &work)?;
                if let (Val::List(all), false) = (&list, work.is_function()) {
                    let zero = match name {
                        "FloatArray" | "DoubleArray" => Val::Float(0.0),
                        "BooleanArray" => Val::Bool(false),
                        _ => Val::Int(0),
                    };
                    all.borrow_mut().fill(zero);
                }
                list
            }
            ("buildList", _) => return self.built(Val::list(Vec::new()), &work).map(Some),
            ("buildSet", _) => return self.built(Val::set(Vec::new()), &work).map(Some),
            ("buildMap", _) | ("metadata", 1) if work.is_function() => {
                return self.built(Val::map(Vec::new()), &work).map(Some)
            }
            ("buildString", _) => {
                let builder = Val::thing("Builder", vec![("text", Val::text(""))]);
                let built = self.built(builder, &work)?;
                built.part("text").unwrap_or(Val::Null)
            }
            ("StringBuilder" | "StringBuffer", _) => {
                let text = match &first {
                    Val::Text(_) => first.clone(),
                    _ => Val::text(""),
                };
                Val::thing("Builder", vec![("text", text)])
            }
            ("String", 1) => Val::text(match first.items() {
                Some(letters) => letters.iter().map(Val::shown).collect(),
                None => first.shown(),
            }),
            ("repeat", 2) => {
                for at in 0..first.int().unwrap_or(0).min(10_000) {
                    self.call(&work, Args::of(vec![Val::Int(at)]))?;
                }
                Val::Unit
            }
            ("lazy", _) => Val::thing("Lazy", vec![("work", work)]),
            ("with", 2) => {
                let args = Args::of(vec![first.clone()]);
                return self.call_on(&work, Some(first), args).map(Some);
            }
            (
                "run" | "synchronized" | "runBlocking" | "coroutineScope" | "supervisorScope"
                | "withContext" | "withTimeout" | "withTimeoutOrNull" | "trace"
                | "runInTransaction",
                1..,
            ) if work.is_function() => {
                return self.call_on(&work, None, Args::default()).map(Some);
            }
            ("runCatching", 1) => match self.call(&work, Args::default()) {
                Ok(value) => Val::thing("Result", vec![("value", value)]),
                Err(Leave::Throw(thrown)) => Val::thing("Result", vec![("error", thrown)]),
                Err(leave) => return Err(leave),
            },
            ("require" | "check" | "assert", _) if !first.is_true() => {
                return Err(Leave::Throw(failure("IllegalStateException", Val::Null)));
            }
            ("require" | "check" | "assert" | "println" | "print", _) => Val::Unit,
            ("requireNotNull" | "checkNotNull", _) => first,
            ("error" | "TODO", _) => {
                return Err(Leave::Throw(failure("IllegalStateException", first)));
            }
            ("delay" | "awaitCancellation", _) => {
                let ms = if name == "delay" {
                    first.int().unwrap_or(0).max(0) as u64
                } else {
                    u64::from(u32::MAX)
                };
                return Err(Leave::Pause(Box::new(Pause {
                    ms,
                    rest: Vec::new(),
                })));
            }
            ("yield" | "ensureActive", 0) => Val::Unit,
            ("launch", _) if work.is_function() => self.launch(work, None),
            ("async", _) if work.is_function() => Val::thing("Deferred", vec![("work", work)]),
            ("CoroutineScope" | "MainScope", _) => scope_thing(),
            ("Handler", _) => Val::thing("Handler", Vec::new()),
            ("Thread" | "Runnable", 1) => Val::thing("Thread", vec![("work", work)]),
            ("compareValues", 2) => Val::Int(first.order(&work) as i64),
            ("compareBy" | "compareByDescending", _) => {
                return Ok(self.comparator(&Val::Null, name, args));
            }
            ("naturalOrder" | "reverseOrder", 0) => {
                let step = Val::pair(Val::Unit, Val::Bool(name == "reverseOrder"));
                Val::thing("Comparator", vec![("steps", Val::list(vec![step]))])
            }
            ("generateSequence", 2) => {
                let mut all = Vec::new();
                let mut at = first;
                while !at.is_nothing() && all.len() < 1000 {
                    all.push(at.clone());
                    at = self.call(&work, Args::of(vec![at]))?;
                }
                Val::list(all)
            }
            ("Random", _) => Val::Lib("Random".into()),
            ("getSystemService", _) => system_service(args),
            _ => return self.flow_call(name, args),
        }))
    }
}

/// Of all that the phone could do, the drawing only says that there is a network.
fn system_service(args: &Args) -> Val {
    let of_location =
        |one: &Val| matches!(one, Val::Lib(path) if path.to_lowercase().contains("location"));
    if args.values().iter().any(of_location) {
        return Val::Lib("LocationManager".into());
    }
    let mut asked = args
        .types
        .iter()
        .map(|ty| ty.name.to_string())
        .collect::<String>();
    for value in args.values() {
        match value {
            Val::Lib(path) => asked.push_str(&path),
            other => asked.push_str(&other.shown()),
        }
    }
    if asked.to_lowercase().contains("connectivity") {
        return Val::thing("Network", Vec::new());
    }
    Val::Null
}

/// `WindowInsets.statusBars.add(WindowInsets(top = 56.dp))`
pub fn edges_with(on: &Val, name: &str, other: &Val) -> Val {
    let sides = |of: &Val| {
        ["start", "top", "end", "bottom"]
            .map(|side| of.part(side).and_then(|part| part.float()).unwrap_or(0.0))
    };
    let (mut all, more) = (sides(on), sides(other));
    for (one, more) in all.iter_mut().zip(more) {
        match name {
            "add" => *one += more,
            "union" => *one = one.max(more),
            "exclude" => *one = (*one - more).max(0.0),
            _ => {}
        }
    }
    super::compose::paddings_of(all)
}

fn scope_thing() -> Val {
    Val::thing("CoroutineScope", Vec::new())
}

fn color_method(color: Color, name: &str, args: &Args) -> Option<Val> {
    Some(match name {
        "copy" => {
            let given = args.named("alpha red green blue");
            let part = |name: &str, or: f64| given.float(name).unwrap_or(or);
            if color.none && given.get("red").is_none() {
                return Some(Val::Color(color));
            }
            Val::Color(Color::new(
                part("red", color.r),
                part("green", color.g),
                part("blue", color.b),
                part("alpha", color.a),
            ))
        }
        "compositeOver" => match args.first() {
            Val::Color(below) => Val::Color(color.over(below)),
            _ => Val::Color(color),
        },
        "luminance" => Val::Float(color.luminance()),
        "toArgb" => Val::Int(color.argb()),
        "takeOrElse" if !color.none => Val::Color(color),
        _ => return None,
    })
}

/// The number of a version of Android by its letter.
fn sdk(code: &str) -> i64 {
    match code {
        "O" => 26,
        "O_MR1" => 27,
        "P" => 28,
        "Q" => 29,
        "R" => 30,
        "S" => 31,
        "S_V2" => 32,
        "TIRAMISU" => 33,
        "UPSIDE_DOWN_CAKE" => 34,
        "VANILLA_ICE_CREAM" => 35,
        "BAKLAVA" => 36,
        _ => 21,
    }
}
