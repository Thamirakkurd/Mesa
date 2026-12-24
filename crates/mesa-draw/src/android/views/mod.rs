//! The older way to make an interface: views that the code makes itself, or that stand in the
//! layout files of the app.

pub mod bitmap;
mod canvas;
mod dialog;
mod drawable;
mod inflate;
mod list;
mod method;
mod moves;
mod screen;
mod show;
mod styled;

use std::collections::HashMap;
use std::rc::Rc;

use super::color::Color;
use super::library::number::DENSITY;
use super::run::{set_part, Leave, Run};
use super::scope::Scope;
use super::value::{Args, Thing, Val};
use crate::kotlin::ast::Class;

/// What the views of an app need besides themselves.
#[derive(Default)]
pub struct Views {
    /// The dialogs and sheets that are open, the last one on top.
    pub open: Vec<Val>,
    /// The colors of the theme of the app, by the names that Material has for them.
    pub colors: HashMap<&'static str, Color>,
    /// What the theme says about everything else.
    pub theme: HashMap<String, String>,
    /// Where the app goes from page to page with a navigation graph.
    pub nav: Option<Val>,
    /// The object of the screen, for what the layout files only name.
    pub screen: Option<Val>,
    /// The screens that others lie on now.
    before: Vec<screen::Before>,
    /// Who wants to know when the user goes back.
    pub backs: Vec<Val>,
    /// The screen is made of views.
    pub is_on: bool,
    /// How wide and high the view is that paints itself now, in pixels.
    pub painted: Option<(f64, f64)>,
    /// Some view was made.
    pub is_used: bool,
}

impl Views {
    /// Whether a view, or an object that builds on one, has a part of this name.
    pub fn takes(on: &Val, name: &str) -> bool {
        method::takes(on, name)
    }
}

/// A name for each of the views that can be drawn. Others that look the same have the same one.
fn drawn_as(name: &str) -> Option<&'static str> {
    let name = name.rsplit('.').next().unwrap_or(name);
    let bare = name.strip_prefix("AppCompat").unwrap_or(name);
    Some(match bare {
        "View" | "Space" | "ViewStub" => "View",
        "TextView" | "MaterialTextView" | "CheckedTextView" | "TextClock" | "Chronometer" => {
            "TextView"
        }
        "Button" => "Button",
        "MaterialButton" | "ToggleButton" => "MaterialButton",
        "ImageView" | "ShapeableImageView" | "CircleImageView" => "ImageView",
        "ImageButton" => "ImageButton",
        "EditText"
        | "TextInputEditText"
        | "AutoCompleteTextView"
        | "MaterialAutoCompleteTextView"
        | "SearchView" => "EditText",
        "LinearLayout"
        | "LinearLayoutCompat"
        | "RadioGroup"
        | "TableLayout"
        | "TableRow"
        | "AppBarLayout"
        | "TextInputLayout"
        | "MaterialButtonToggleGroup" => "LinearLayout",
        "ChipGroup" | "FlexboxLayout" => "ChipGroup",
        "FrameLayout"
        | "CoordinatorLayout"
        | "RelativeLayout"
        | "DrawerLayout"
        | "SwipeRefreshLayout"
        | "ViewFlipper"
        | "ViewSwitcher"
        | "ViewAnimator"
        | "ViewGroup"
        | "FragmentContainerView"
        | "CollapsingToolbarLayout"
        | "MotionLayout"
        | "NavigationView" => "FrameLayout",
        "ConstraintLayout" => "ConstraintLayout",
        "GridLayout" => "GridLayout",
        "ScrollView" | "NestedScrollView" => "ScrollView",
        "HorizontalScrollView" => "HorizontalScrollView",
        "CardView" | "MaterialCardView" => "CardView",
        "CheckBox" | "MaterialCheckBox" => "CheckBox",
        "RadioButton" | "MaterialRadioButton" => "RadioButton",
        "Switch" | "SwitchCompat" | "SwitchMaterial" | "MaterialSwitch" => "Switch",
        "SeekBar" | "Slider" => "SeekBar",
        "ProgressBar"
        | "LinearProgressIndicator"
        | "CircularProgressIndicator"
        | "ContentLoadingProgressBar" => "ProgressBar",
        "RatingBar" => "RatingBar",
        "Spinner" => "Spinner",
        "RecyclerView" | "ViewPager2" | "ViewPager" => "RecyclerView",
        "ListView" | "GridView" | "ExpandableListView" => "ListView",
        "Toolbar" | "MaterialToolbar" => "Toolbar",
        "BottomNavigationView" => "BottomNavigationView",
        "NavigationRailView" => "BottomNavigationView",
        "TabLayout" => "TabLayout",
        "Chip" => "Chip",
        "FloatingActionButton" => "FloatingActionButton",
        "ExtendedFloatingActionButton" => "ExtendedFloatingActionButton",
        // What only the phone can draw.
        "WebView" | "MapView" | "SurfaceView" | "TextureView" | "GLSurfaceView" | "VideoView"
        | "PlayerView" | "StyledPlayerView" | "AdView" | "PreviewView" | "ComposeView"
        | "CalendarView" | "DatePicker" | "TimePicker" => "Outside",
        "PhotoView" | "SubsamplingScaleImageView" => "ImageView",
        // Others of libraries that nobody here knows.
        _ if bare.ends_with("View") => "Outside",
        _ => return None,
    })
}

/// Whether views of this kind have others in them.
fn is_group(kind: &str) -> bool {
    matches!(
        kind,
        "LinearLayout"
            | "FrameLayout"
            | "ConstraintLayout"
            | "GridLayout"
            | "ScrollView"
            | "HorizontalScrollView"
            | "CardView"
            | "ChipGroup"
            | "RecyclerView"
            | "ListView"
            | "Toolbar"
            | "TabLayout"
            | "BottomNavigationView"
            | "Outside"
            | "Spinner"
    )
}

/// `view is TextView`: also a button is one.
pub fn is_kind(kind: &str, wanted: &str) -> bool {
    let is_text = matches!(
        kind,
        "TextView"
            | "Button"
            | "MaterialButton"
            | "EditText"
            | "CheckBox"
            | "RadioButton"
            | "Switch"
            | "Chip"
            | "ExtendedFloatingActionButton"
    );
    match wanted {
        "View" => true,
        "ViewGroup" => is_group(kind),
        "TextView" => is_text,
        "CompoundButton" => matches!(kind, "CheckBox" | "RadioButton" | "Switch" | "Chip"),
        "Button" => matches!(
            kind,
            "Button" | "MaterialButton" | "CheckBox" | "RadioButton" | "Switch"
        ),
        "ImageView" => matches!(kind, "ImageView" | "ImageButton" | "FloatingActionButton"),
        "Checkable" => matches!(kind, "CheckBox" | "RadioButton" | "Switch" | "Chip"),
        _ => drawn_as(wanted) == Some(kind),
    }
}

/// The numbers behind the names that views use, as Android has them.
pub fn constant(path: &str, name: &str) -> Option<i64> {
    Some(match name {
        "VISIBLE" => 0,
        "INVISIBLE" => 4,
        "GONE" => 8,
        "MATCH_PARENT" | "FILL_PARENT" => -1,
        "WRAP_CONTENT" => -2,
        "PERMISSION_GRANTED" => 0,
        "PERMISSION_DENIED" => -1,
        "NO_ID" | "NO_POSITION" | "INFINITE" | "BUTTON_POSITIVE" => -1,
        "BUTTON_NEGATIVE" => -2,
        "BUTTON_NEUTRAL" => -3,
        "VERTICAL" => 1,
        "HORIZONTAL" => 0,
        "LAYOUT_DIRECTION_LTR" => 0,
        "LAYOUT_DIRECTION_RTL" => 1,
        "LAYOUT_DIRECTION_INHERIT" => 2,
        "LAYOUT_DIRECTION_LOCALE" => 3,
        "TEXT_DIRECTION_INHERIT" => 0,
        "TEXT_DIRECTION_FIRST_STRONG" => 1,
        "TEXT_DIRECTION_ANY_RTL" => 2,
        "TEXT_DIRECTION_LTR" => 3,
        "TEXT_DIRECTION_RTL" => 4,
        "TEXT_DIRECTION_LOCALE" => 5,
        "TEXT_DIRECTION_FIRST_STRONG_LTR" => 6,
        "TEXT_DIRECTION_FIRST_STRONG_RTL" => 7,
        "TEXT_ALIGNMENT_GRAVITY" => 1,
        "TEXT_ALIGNMENT_TEXT_START" => 2,
        "TEXT_ALIGNMENT_TEXT_END" => 3,
        "TEXT_ALIGNMENT_CENTER" => 4,
        "TEXT_ALIGNMENT_VIEW_START" => 5,
        "TEXT_ALIGNMENT_VIEW_END" => 6,
        "ACTION_DOWN" => 0,
        "ACTION_UP" => 1,
        "ACTION_MOVE" => 2,
        "ACTION_CANCEL" => 3,
        "STATE_DRAGGING" => 1,
        "STATE_SETTLING" => 2,
        "STATE_EXPANDED" => 3,
        "STATE_COLLAPSED" => 4,
        "STATE_HIDDEN" => 5,
        "STATE_HALF_EXPANDED" => 6,
        "UI_MODE_NIGHT_MASK" => 0x30,
        "UI_MODE_NIGHT_YES" => 0x20,
        "UI_MODE_NIGHT_NO" => 0x10,
        "ORIENTATION_PORTRAIT" => 1,
        "ORIENTATION_LANDSCAPE" => 2,
        "COMPLEX_UNIT_PX" => 0,
        "COMPLEX_UNIT_DIP" => 1,
        "COMPLEX_UNIT_SP" => 2,
        "ANTI_ALIAS_FLAG" => 1,
        "UNDERLINE_TEXT_FLAG" => 8,
        "STRIKE_THRU_TEXT_FLAG" => 16,
        "FAKE_BOLD_TEXT_FLAG" => 32,
        "TYPE_CLASS_TEXT" => 1,
        "TYPE_CLASS_NUMBER" => 2,
        "TYPE_CLASS_PHONE" => 3,
        "TYPE_NUMBER_FLAG_SIGNED" => 0x1000,
        "TYPE_NUMBER_FLAG_DECIMAL" => 0x2000,
        "TYPE_TEXT_VARIATION_URI" => 0x10,
        "TYPE_TEXT_VARIATION_EMAIL_ADDRESS" => 0x20,
        "TYPE_TEXT_VARIATION_PASSWORD" => 0x80,
        "TYPE_TEXT_VARIATION_VISIBLE_PASSWORD" => 0x90,
        "TYPE_TEXT_FLAG_CAP_CHARACTERS" => 0x1000,
        "TYPE_TEXT_FLAG_CAP_WORDS" => 0x2000,
        "TYPE_TEXT_FLAG_CAP_SENTENCES" => 0x4000,
        "TYPE_TEXT_FLAG_MULTI_LINE" => 0x2_0000,
        "TYPE_TEXT_FLAG_NO_SUGGESTIONS" => 0x8_0000,
        _ if path.ends_with("Gravity") || path.ends_with("GravityCompat") => match name {
            "CENTER" => 0x11,
            "CENTER_HORIZONTAL" => 1,
            "CENTER_VERTICAL" => 0x10,
            "LEFT" => 3,
            "RIGHT" => 5,
            "START" => 0x80_0003,
            "END" => 0x80_0005,
            "TOP" => 0x30,
            "BOTTOM" => 0x50,
            "FILL" => 0x77,
            "FILL_HORIZONTAL" => 7,
            "FILL_VERTICAL" => 0x70,
            "NO_GRAVITY" => 0,
            _ => return None,
        },
        _ if path.ends_with("Typeface") => match name {
            "NORMAL" => 0,
            "BOLD" => 1,
            "ITALIC" => 2,
            "BOLD_ITALIC" => 3,
            _ => return None,
        },
        _ if path.ends_with("GradientDrawable") => match name {
            "RECTANGLE" | "LINEAR_GRADIENT" => 0,
            "OVAL" | "RADIAL_GRADIENT" => 1,
            "LINE" | "SWEEP_GRADIENT" => 2,
            "RING" => 3,
            _ => return None,
        },
        _ => return None,
    })
}

/// Pixels as the units of the page.
fn dp(px: f64) -> f64 {
    px / DENSITY
}

/// A number of a view.
fn number(view: &Val, name: &str) -> Option<f64> {
    view.part(name).and_then(|value| value.float())
}

fn flag(view: &Val, name: &str) -> Option<bool> {
    match view.part(name) {
        Some(Val::Bool(b)) => Some(b),
        _ => None,
    }
}

/// A view as the thing that holds its parts. For a class of the app that builds on a view, that
/// is one of its fields.
pub fn view_of(value: &Val) -> Option<Val> {
    match value {
        Val::Thing(thing) if is_view(thing) => Some(value.clone()),
        Val::Object(object) => object.field("a view").map(|field| field.value),
        _ => None,
    }
}

fn is_view(thing: &Thing) -> bool {
    thing
        .fields
        .borrow()
        .first()
        .is_some_and(|(name, _)| &**name == "is a view")
}

fn same_view(a: &Val, b: &Val) -> bool {
    match (view_of(a), view_of(b)) {
        (Some(Val::Thing(a)), Some(Val::Thing(b))) => Rc::ptr_eq(&a, &b),
        _ => false,
    }
}

fn set(view: &Val, name: &str, value: Val) {
    if let Some(Val::Thing(thing)) = view_of(view) {
        set_part(&thing, name, value);
    }
}

/// The views in a view.
fn children(view: &Val) -> Vec<Val> {
    match view_of(view).and_then(|view| view.part("children")) {
        Some(Val::List(all)) => all.borrow().clone(),
        _ => Vec::new(),
    }
}

fn kind(view: &Val) -> String {
    match view_of(view) {
        Some(Val::Thing(thing)) => thing.kind.to_string(),
        _ => String::new(),
    }
}

/// The name of an id: `title` for `R.id.title`.
fn id_name(id: &Val) -> String {
    match id {
        Val::Lib(path) => path.rsplit('.').next().unwrap_or("").to_owned(),
        Val::Null | Val::Unknown(_) => String::new(),
        other => other.shown().to_string(),
    }
}

impl Run {
    /// A new view. `name` is the name of its class.
    pub(super) fn new_view(&mut self, name: &str) -> Option<Val> {
        let kind = drawn_as(name)?;
        let mut parts = vec![("is a view", Val::Text(name.into()))];
        if is_group(kind) {
            parts.push(("children", Val::list(Vec::new())));
        }
        let view = Val::thing(kind, parts);
        // What the class says about itself without being asked.
        match name.rsplit('.').next().unwrap_or(name) {
            "RadioGroup" | "TableLayout" | "AppBarLayout" | "TextInputLayout" => {
                set(&view, "orientation", Val::Int(1));
            }
            "ViewPager2" | "ViewPager" => set(&view, "pages", Val::Bool(true)),
            "CircularProgressIndicator" => set(&view, "isRound", Val::Bool(true)),
            "LinearProgressIndicator" => set(&view, "isRound", Val::Bool(false)),
            _ => {}
        }
        Some(view)
    }

    /// What a class of the app gets when it builds on `above`, which is of a library.
    pub(super) fn outside_part(&mut self, above: &str, args: &Args) -> Option<(&'static str, Val)> {
        if let Some(view) = self.new_view(above) {
            return Some(("a view", view));
        }
        Some(match above.rsplit('.').next().unwrap_or(above) {
            "ViewHolder" => ("itemView", args.first()),
            "Dialog" | "AlertDialog" | "AppCompatDialog" | "ComponentDialog" => {
                ("a dialog", dialog::new_dialog("dialog"))
            }
            "BottomSheetDialog" => ("a dialog", dialog::new_dialog("sheet")),
            "Fragment" | "PreferenceFragmentCompat" | "ListFragment" => (
                "a fragment",
                Val::thing("Fragment", vec![("layout", args.first())]),
            ),
            "DialogFragment" | "AppCompatDialogFragment" | "BottomSheetDialogFragment" => {
                let look = if above.contains("Sheet") {
                    "sheet"
                } else {
                    "dialog"
                };
                let parts = vec![("layout", args.first()), ("look", Val::text(look))];
                ("a fragment", Val::thing("Fragment", parts))
            }
            _ => return None,
        })
    }

    /// `TextView(context)` and everything else that is made by calling its name.
    pub(super) fn view_call(&mut self, name: &str, args: &Args) -> Result<Option<Val>, Leave> {
        if self.ui.drawing {
            return Ok(None);
        }
        if let Some(view) = self.new_view(name) {
            screen::stand(&view, args);
            self.views.is_used = true;
            let style = args.at(2);
            match style.word() {
                "materialButtonOutlinedStyle" => set(&view, "variant", Val::text("outlined")),
                "borderlessButtonStyle" => set(&view, "variant", Val::text("text")),
                "materialButtonTonalStyle" => set(&view, "variant", Val::text("tonal")),
                "progressBarStyleHorizontal" => set(&view, "isRound", Val::Bool(false)),
                "progressBarStyleSmall" => set(&view, "isSmall", Val::Bool(true)),
                _ => {}
            }
            return Ok(Some(view));
        }
        if let Some(value) = self.screen_call(name, args) {
            return Ok(Some(value));
        }
        if name.ends_with("LayoutParams") {
            return Ok(Some(new_params(args)));
        }
        if let Some(value) = bitmap::call("", name, args).or_else(|| canvas::call(name, args)) {
            return Ok(Some(value));
        }
        if let Some(value) = Self::dialog_call(name, args) {
            return Ok(Some(value));
        }
        if let Some(value) = Self::move_call(name) {
            return Ok(Some(value));
        }
        if let Some(value) = self.list_call(name, args) {
            return Ok(Some(value));
        }
        if let Some(value) = styled::call(name, args) {
            return Ok(Some(value));
        }
        drawable::call(name, args).map_or(Ok(None), |value| Ok(Some(value)))
    }

    /// `LinearLayout.LayoutParams(…)`, `LayoutInflater.from(…)`
    pub(super) fn view_lib_method(
        &mut self,
        path: &str,
        name: &str,
        args: &Args,
    ) -> Result<Option<Val>, Leave> {
        let last = path.rsplit('.').next().unwrap_or("");
        if let Some(value) = bitmap::call(last, name, args) {
            return Ok(Some(value));
        }
        Ok(Some(match (last, name) {
            (_, "LayoutParams" | "MarginLayoutParams") => new_params(args),
            ("View", "generateViewId") => Val::Int(0x100_0000 + self.next_number() as i64),
            ("View", "inflate") => {
                return self
                    .inflated(&args.at(1), Some(&args.at(2)), true)
                    .map(Some)
            }
            (_, "inflate") if self.is_layout(&args.first()) => {
                let around = args.at(1);
                let into = (!around.is_nothing()).then_some(&around);
                let is_added = into.is_some() && !matches!(args.at(2), Val::Bool(false));
                return self.inflated(&args.first(), into, is_added).map(Some);
            }
            ("BackDispatcher", "addCallback") => {
                self.views.backs.push(args.last());
                Val::Unit
            }
            ("Navigation" | "NavHostFragment", "findNavController") => {
                self.views.nav.clone().unwrap_or(Val::Null)
            }
            ("NavigationUI", "setupWithNavController") => {
                self.follow_pages(&args.first());
                Val::Unit
            }
            ("ViewCompat", "setOnApplyWindowInsetsListener") => {
                self.tell_edges(&args.at(1), &args.first());
                Val::Unit
            }
            ("ActivityResultContracts", _) => {
                Val::thing("Contract", vec![("name", Val::text(name))])
            }
            ("LayoutInflater", "from") => Val::Lib("LayoutInflater".into()),
            (
                "ContextCompat" | "ResourcesCompat" | "AppCompatResources",
                "getColor" | "getColorStateList",
            )
            | (
                "ContextCompat" | "ResourcesCompat" | "AppCompatResources",
                "getDrawable" | "getFont",
            ) => {
                let what = args.values().into_iter().find(|value| {
                    matches!(value, Val::Lib(path) if path.contains("color.") || path.contains("drawable.")
                        || path.contains("mipmap.") || path.contains("font."))
                });
                match (what, name) {
                    (Some(what), "getColor" | "getColorStateList") => self.int_color(&what),
                    (Some(what), "getFont") => Val::thing("Typeface", vec![("font", what)]),
                    (Some(what), _) => what,
                    _ => return Ok(None),
                }
            }
            ("ColorStateList", "valueOf") => args.first(),
            ("Typeface" | "TypefaceCompat", "create") => styled::typeface(args),
            ("ColorUtils", _) => return Ok(drawable::color_utils(name, args)),
            ("Color", "red" | "green" | "blue" | "alpha") if args.len() == 1 => {
                let argb = drawable::argb(&args.first()).unwrap_or(0);
                let by = match name {
                    "alpha" => 24,
                    "red" => 16,
                    "green" => 8,
                    _ => 0,
                };
                Val::Int((argb >> by) & 0xff)
            }
            ("TypedValue", "applyDimension") => {
                let n = args.at(1).float().unwrap_or(0.0);
                Val::Float(if args.first().int() == Some(0) {
                    n
                } else {
                    n * DENSITY
                })
            }
            ("BottomSheetBehavior", "from") => dialog::behavior(&args.first()),
            ("Html" | "HtmlCompat", "fromHtml") => styled::from_html(&args.first().shown()),
            ("Snackbar", "make") => {
                let text = args.named("view text duration").val("text");
                let text = self.words_of(&text);
                Val::thing("Snackbar", vec![("text", Val::text(text))])
            }
            ("AlertDialog" | "MaterialAlertDialogBuilder", "Builder") => {
                return Ok(Self::dialog_call("Builder", args));
            }
            ("ObjectAnimator" | "ValueAnimator", _) => return Ok(self.move_make(last, name, args)),
            ("DataBindingUtil", "setContentView") => {
                let root = self.inflated(&args.at(1), None, false)?;
                self.show_view(root.clone());
                Val::thing("Binding", vec![("root", root)])
            }
            _ if last.ends_with("Binding") && matches!(name, "inflate" | "bind") => {
                return self.binding(last, name, args);
            }
            _ => return Ok(None),
        }))
    }

    /// `ActivityMainBinding.inflate(layoutInflater)`: the views of `activity_main` by their names.
    fn binding(&mut self, class: &str, name: &str, args: &Args) -> Result<Option<Val>, Leave> {
        if name == "bind" {
            return Ok(Some(Val::thing("Binding", vec![("root", args.first())])));
        }
        let file = crate::examples::snake(class.trim_end_matches("Binding"));
        let around = args.at(1);
        let into = (!around.is_nothing()).then_some(&around);
        let is_added = into.is_some() && !matches!(args.at(2), Val::Bool(false));
        let layout = Val::Lib(format!("R.layout.{file}").into());
        let root = self.inflated(&layout, into, is_added)?;
        Ok(Some(Val::thing("Binding", vec![("root", root)])))
    }

    /// Something of a binding: `binding.titleText` is the view `title_text`.
    pub(super) fn binding_member(&mut self, on: &Val, name: &str) -> Option<Val> {
        let root = on.part("root")?;
        if name == "root" {
            return Some(root);
        }
        let wanted = name.to_lowercase();
        let fits = |view: &Val| {
            let id = view.part("id").map(|id| id_name(&id)).unwrap_or_default();
            id.replace('_', "").to_lowercase() == wanted
        };
        find(&root, &fits)
    }

    fn is_layout(&self, value: &Val) -> bool {
        matches!(value, Val::Lib(path) if path.contains("layout."))
    }

    /// Make a view the whole screen.
    pub(super) fn show_view(&mut self, view: Val) {
        self.views.is_on = true;
        self.ui.root = Some(view);
    }

    /// `setContentView(R.layout.activity_main)`, `setContentView(view)`
    pub(super) fn set_content(&mut self, on: Option<&Val>, args: &Args) -> Ran2 {
        let what = args.first();
        let view = if self.is_layout(&what) {
            self.inflated(&what, None, false)?
        } else {
            what
        };
        if view_of(&view).is_none() {
            return Ok(());
        }
        let dialog = on.and_then(dialog::dialog_of);
        match dialog {
            Some(dialog) => set_field(&dialog, "content", view),
            None => self.show_view(view),
        }
        Ok(())
    }

    /// Tell `who` that something happened to `view`: a function, or an object with one.
    fn tell(&mut self, who: &Val, function: &str, args: Args) -> Result<Val, Leave> {
        match who {
            Val::Object(_) => self.method(who, function, args, &Scope::new(0, None)),
            who if who.is_function() => {
                // `setOnClickListener { … }` may leave out what it is given.
                self.call(who, args)
            }
            _ => Ok(Val::Unit),
        }
    }

    /// Whether the class of an object builds on a view, and so may draw itself.
    fn draws_itself(&self, view: &Val) -> bool {
        match view {
            Val::Object(object) => self
                .line_of(&object.class)
                .iter()
                .any(|class: &Rc<Class>| class.functions.iter().any(|one| &*one.name == "onDraw")),
            _ => false,
        }
    }
}

type Ran2 = Result<(), Leave>;

fn set_field(thing: &Val, name: &str, value: Val) {
    if let Val::Thing(thing) = thing {
        set_part(thing, name, value);
    }
}

/// The first view for which `fits` says yes, from the outside in.
fn find(view: &Val, fits: &dyn Fn(&Val) -> bool) -> Option<Val> {
    let thing = view_of(view)?;
    if fits(&thing) {
        return Some(view.clone());
    }
    children(view).iter().find_map(|child| find(child, fits))
}

/// `LayoutParams(width, height, weight or gravity)`, or a copy of others.
fn new_params(args: &Args) -> Val {
    let params = Val::thing("LayoutParams", Vec::new());
    let given = args.named("width height weight gravity");
    if let (Val::Thing(from), Val::Thing(to)) = (args.first(), &params) {
        to.fields.borrow_mut().clone_from(&from.fields.borrow());
        return params;
    }
    set_field(
        &params,
        "width",
        given.get("width").cloned().unwrap_or(Val::Int(-2)),
    );
    set_field(
        &params,
        "height",
        given.get("height").cloned().unwrap_or(Val::Int(-2)),
    );
    match args.all.get(2) {
        // A weight has a point, a gravity is whole.
        Some((None, third @ Val::Int(_))) => set_field(&params, "gravity", third.clone()),
        Some((None, third)) => set_field(&params, "weight", third.clone()),
        Some((Some(name), third)) => set_field(&params, name, third.clone()),
        None => {}
    }
    params
}
