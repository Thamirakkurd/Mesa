//! The screens of an app, how it goes from one to another, and who is asked about what.

use std::rc::Rc;

use super::super::run::{set_part, Leave, Run};
use super::super::scope::Scope;
use super::super::value::{changed, Args, Object, Val};
use super::dialog::dialog_of;
use super::{bitmap, canvas, drawable, method, set_field, view_of};
use crate::kotlin::ast::Class;

/// A screen that another one lies on now.
pub struct Before {
    root: Option<Val>,
    screen: Option<Val>,
    open: Vec<Val>,
    is_on: bool,
}

fn put(object: &Rc<Object>, name: &str, value: Val) {
    if !object.set(name, value.clone()) {
        object.add(&name.into(), value, false);
    }
}

fn has_part(on: &Val, name: &str) -> bool {
    matches!(on, Val::Object(object) if object.field(name).is_some())
}

impl Run {
    /// Make a screen of the app and let it say what it shows. `false`: it shows nothing.
    pub(crate) fn open_screen(&mut self, class: &Rc<Class>, intent: Option<Val>) -> bool {
        self.ui.root = None;
        self.views.is_on = false;
        self.views.screen = None;
        let Ok(screen) = self.make(class, Args::default(), None) else {
            return false;
        };
        if let Val::Object(object) = &screen {
            let intent = intent
                .unwrap_or_else(|| Val::thing("Intent", vec![("extras", Val::map(Vec::new()))]));
            put(object, "intent", intent);
        }
        self.views.screen = Some(screen.clone());
        let scope = Scope::new(class.file, None);
        // `class MainActivity : AppCompatActivity(R.layout.activity_main)`
        let layout = class.above.iter().find_map(|above| above.args.first());
        if let Some(layout) = layout.and_then(|layout| self.eval(&layout.value, &scope).ok()) {
            if let Err(leave) = self.set_content(None, &Args::of(vec![layout])) {
                self.note(&leave, &class.name);
            }
        }
        for name in ["attachBaseContext", "onCreate", "onStart", "onResume"] {
            let count = usize::from(matches!(name, "attachBaseContext" | "onCreate"));
            let Val::Object(object) = &screen else { break };
            // Compose does everything in `onCreate`.
            let is_late = matches!(name, "onStart" | "onResume");
            if is_late && !self.views.is_on || self.function_of(object, name, count).is_none() {
                continue;
            }
            let args = Args::of(vec![Val::Null; count]);
            if let Err(leave) = self.method(&screen, name, args, &scope) {
                self.note(&leave, &class.name);
            }
        }
        if self.views.is_on {
            self.screen_menu(&screen, &scope);
        }
        self.ui.root.is_some()
    }

    /// `onCreateOptionsMenu`: its items go into the bar at the top.
    fn screen_menu(&mut self, screen: &Val, scope: &Rc<Scope>) {
        let Val::Object(object) = screen else { return };
        if self.function_of(object, "onCreateOptionsMenu", 1).is_none() {
            return;
        }
        let menu = super::dialog::new_menu();
        let _ = self.method(
            screen,
            "onCreateOptionsMenu",
            Args::of(vec![menu.clone()]),
            scope,
        );
        let is_bar = |view: &Val| matches!(view, Val::Thing(thing) if &*thing.kind == "Toolbar");
        let root = self.ui.root.clone().unwrap_or(Val::Null);
        if let Some(bar) = super::find(&root, &is_bar) {
            super::set(&bar, "menu", menu);
            let told = Val::Reference(Rc::new((
                Some(screen.clone()),
                "onOptionsItemSelected".into(),
            )));
            super::set(&bar, "onItem", told);
        }
    }

    /// `startActivity(Intent(this, DetailActivity::class.java))`
    fn go_screen(&mut self, intent: &Val) -> bool {
        let Some(Val::Class(class)) = intent.part("class") else {
            return false;
        };
        let before = Before {
            root: self.ui.root.take(),
            screen: self.views.screen.take(),
            open: std::mem::take(&mut self.views.open),
            is_on: self.views.is_on,
        };
        changed();
        self.views.before.push(before);
        if !self.open_screen(&class, Some(intent.clone())) {
            return self.end_screen();
        }
        true
    }

    /// Back to the screen below. `false`: there is none.
    pub(crate) fn end_screen(&mut self) -> bool {
        let Some(before) = self.views.before.pop() else {
            return false;
        };
        self.ui.root = before.root;
        changed();
        self.views.screen = before.screen;
        self.views.open = before.open;
        self.views.is_on = before.is_on;
        true
    }

    /// Going back. `false`: the app has nothing to do then.
    pub(crate) fn screen_back(&mut self) -> bool {
        self.fresh(true);
        if matches!(self.views_back(), Ok(true)) {
            return true;
        }
        let scope = Scope::new(0, None);
        for who in self.views.backs.clone().into_iter().rev() {
            let is_on = matches!(&who, Val::Object(object)
                if object.field("isEnabled").is_none_or(|field| field.value.is_true()));
            if is_on {
                return self
                    .method(&who, "handleOnBackPressed", Args::default(), &scope)
                    .is_ok();
            }
        }
        if let Some(screen) = self.views.screen.clone() {
            let answers = matches!(&screen, Val::Object(object)
                if self.function_of(object, "onBackPressed", 0).is_some());
            if answers {
                return self
                    .method(&screen, "onBackPressed", Args::default(), &scope)
                    .is_ok();
            }
        }
        self.end_screen()
    }

    /// `on.name`, if views have something to say about it.
    pub(crate) fn outside_member(&mut self, on: &Val, name: &str) -> Result<Option<Val>, Leave> {
        if view_of(on).is_some() {
            return self.view_member(on, name);
        }
        if dialog_of(on).is_some() {
            return Ok(self.dialog_member(on, name));
        }
        if let Val::Thing(thing) = on {
            return Ok(match &*thing.kind {
                "LayoutParams" => self.params_member(on, name),
                "Binding" => self.binding_member(on, name),
                "Rect" => canvas::rect_member(on, name),
                "Insets" => match name {
                    "isConsumed" => Some(Val::Bool(false)),
                    _ if name.starts_with("systemWindow") || name.starts_with("stable") => {
                        Some(Val::Int(0))
                    }
                    _ => None,
                },
                "Window" => match name {
                    "decorView" => self.ui.root.clone(),
                    _ => None,
                },
                "ValueAnimator" | "AnimatorSet" => self.move_member(on, name),
                "Spannable" if name == "length" => {
                    let text = on
                        .part("text")
                        .map(|text| text.shown().chars().count())
                        .unwrap_or(0);
                    Some(Val::Int(text as i64))
                }
                "Intent" => match name {
                    "extras" => on.part("extras"),
                    "data" | "action" | "type" => Some(on.part(name).unwrap_or(Val::Null)),
                    _ => None,
                },
                "Fragments" => match name {
                    "fragments" => Some(Val::list(Vec::new())),
                    "backStackEntryCount" => Some(Val::Int(0)),
                    _ => None,
                },
                "Navigator" => match name {
                    "graph" | "currentDestination" | "navController" => Some(on.clone()),
                    _ => None,
                },
                _ => None,
            });
        }
        if !self.views.is_used && !has_part(on, "a fragment") {
            return Ok(None);
        }
        let Val::Object(object) = on else {
            return Ok(None);
        };
        // A holder of a row, an adapter, a screen, a fragment.
        Ok(match name {
            "adapterPosition"
            | "bindingAdapterPosition"
            | "layoutPosition"
            | "absoluteAdapterPosition"
                if object.field("itemView").is_some() =>
            {
                Some(Val::Int(0))
            }
            "supportFragmentManager"
            | "childFragmentManager"
            | "parentFragmentManager"
            | "fragmentManager" => Some(Val::thing("Fragments", Vec::new())),
            "layoutInflater" => Some(Val::Lib("LayoutInflater".into())),
            "activity" if has_part(on, "a fragment") => self.views.screen.clone(),
            "viewLifecycleOwner" => Some(Val::Lib("LocalLifecycleOwner".into())),
            "isFinishing" | "isDestroyed" | "isChangingConfigurations" => Some(Val::Bool(false)),
            "onBackPressedDispatcher" => Some(Val::Lib("BackDispatcher".into())),
            "arguments" if has_part(on, "a fragment") => Some(Val::Null),
            _ => None,
        })
    }

    /// `on.name = value`. `false`: that is not for views.
    pub(crate) fn outside_set(&mut self, on: &Val, name: &str, value: &Val) -> Result<bool, Leave> {
        if view_of(on).is_some() {
            return self.view_set(on, name, value.clone());
        }
        let Val::Thing(thing) = on else {
            return Ok(false);
        };
        match &*thing.kind {
            "LayoutParams" => self.params_set(on, name, value.clone()),
            "BottomSheetBehavior" if name == "state" => self.behavior_state(on, value.clone())?,
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// Whether `name = value` inside of `on.apply { … }` is meant for it.
    pub(crate) fn outside_takes(on: &Val, name: &str) -> bool {
        if view_of(on).is_some() {
            return method::takes(on, name);
        }
        match on {
            Val::Thing(thing) => match &*thing.kind {
                "LayoutParams" => {
                    name.ends_with("argin")
                        || name.starts_with("margin")
                        || matches!(
                            name,
                            "width" | "height" | "weight" | "gravity" | "behavior" | "flexGrow"
                        )
                }
                "ValueAnimator" | "AnimatorSet" | "Animation" => matches!(
                    name,
                    "duration"
                        | "interpolator"
                        | "startDelay"
                        | "repeatCount"
                        | "repeatMode"
                        | "currentPlayTime"
                ),
                "Paint" => matches!(
                    name,
                    "color"
                        | "style"
                        | "strokeWidth"
                        | "textSize"
                        | "textAlign"
                        | "typeface"
                        | "alpha"
                        | "strokeCap"
                        | "strokeJoin"
                        | "shader"
                        | "isAntiAlias"
                        | "pathEffect"
                        | "colorFilter"
                        | "isFakeBoldText"
                        | "letterSpacing"
                        | "xfermode"
                        | "maskFilter"
                ),
                _ => on.part(name).is_some(),
            },
            _ => true,
        }
    }

    /// `on.name(…)`, if views have something to say about it.
    pub(crate) fn outside_method(
        &mut self,
        on: &Val,
        name: &str,
        args: &Args,
    ) -> Result<Option<Val>, Leave> {
        if view_of(on).is_some() {
            return self.view_method(on, name, args);
        }
        if dialog_of(on).is_some() {
            return self.dialog_method(on, name, args);
        }
        if let Val::Thing(thing) = on {
            return match &*thing.kind {
                "LayoutParams" => Ok(self.params_method(on, name, args)),
                "GradientDrawable" | "LayerDrawable" | "StateListDrawable" | "ColorStateList" => {
                    if name == "getColorForState" || name == "getDefaultColor" {
                        return Ok(Some(self.int_color(on)));
                    }
                    Ok(drawable::method(on, name, args))
                }
                "Insets" => Ok(Some(match name {
                    "getInsets" | "getInsetsIgnoringVisibility" => {
                        let zero = || Val::Int(0);
                        Val::thing(
                            "Rect",
                            vec![
                                ("left", zero()),
                                ("top", zero()),
                                ("right", zero()),
                                ("bottom", zero()),
                            ],
                        )
                    }
                    "isVisible" | "hasInsets" => Val::Bool(false),
                    _ => on.clone(),
                })),
                "Launcher" if name == "launch" => {
                    let asked = on
                        .part("name")
                        .map(|name| name.shown().to_string())
                        .unwrap_or_default();
                    let work = on.part("work").unwrap_or(Val::Null);
                    // The app may do everything here. There are no files or pictures to choose.
                    let told = match &*asked {
                        "RequestPermission" => Val::Bool(true),
                        "RequestMultiplePermissions" => {
                            let all = args.first().items().unwrap_or_default();
                            Val::map(all.into_iter().map(|one| (one, Val::Bool(true))).collect())
                        }
                        _ => return Ok(Some(Val::Unit)),
                    };
                    self.put_off_with(work, None, Args::of(vec![told]), None, 0);
                    Ok(Some(Val::Unit))
                }
                "Window" => {
                    let what = match name {
                        "setBackgroundDrawable" | "setBackgroundDrawableResource" => "background",
                        "setGravity" => "gravity",
                        _ => return Ok(Some(Val::Unit)),
                    };
                    if let Some(dialog) = on.part("of") {
                        set_field(&dialog, what, args.first());
                    }
                    Ok(Some(Val::Unit))
                }
                "Bitmap" => Ok(bitmap::method(on, name)),
                "Canvas" => self.canvas_method(on, name, args),
                "Paint" => Ok(self.paint_tool(on, name, args)),
                "Rect" => Ok(canvas::rect_method(on, name, args)),
                "Menu" | "MenuItem" => Ok(self.menu_method(on, name, args)),
                "BottomSheetBehavior" => self.behavior_method(on, name, args),
                "ViewPropertyAnimator" | "ValueAnimator" | "AnimatorSet" | "Animation" => {
                    self.move_method(on, name, args)
                }
                "Spannable" => Ok(self.styled_method(on, name, args)),
                "Fragments" => self.fragment_method(on, name, args),
                "Navigator" => self.nav_view_method(on, name, args),
                "TabLayoutMediator" if name == "attach" => self.tabs_done(on).map(Some),
                "Snackbar" => match name {
                    "show" => {
                        let text = on.part("text").map(|text| text.shown().to_string());
                        changed();
                        self.ui.toast = Some((text.unwrap_or_default(), self.clock + 4000));
                        Ok(Some(Val::Unit))
                    }
                    _ => Ok(Some(on.clone())),
                },
                "Observer" => {
                    let work = args.last();
                    if name.starts_with("addOn")
                        && (work.is_function() || matches!(work, Val::Object(_)))
                    {
                        let function = if name.contains("PreDraw") {
                            "onPreDraw"
                        } else {
                            "onGlobalLayout"
                        };
                        let work = match &work {
                            Val::Object(_) => {
                                Val::Reference(Rc::new((Some(work.clone()), function.into())))
                            }
                            _ => work,
                        };
                        self.put_off(work, None);
                    }
                    Ok(Some(Val::Unit))
                }
                "Intent" => Ok(intent_method(on, name, args)),
                _ => Ok(None),
            };
        }
        let Val::Object(object) = on else {
            return Ok(None);
        };
        // Said without a name before it, a function of the app comes first. So only what is
        // surely meant for a screen, a fragment or an adapter is answered here.
        Ok(Some(match name {
            "setContentView" => {
                self.set_content(None, args)?;
                Val::Unit
            }
            "findViewById" | "requireViewById" => {
                let root = object
                    .field("view")
                    .map(|field| field.value)
                    .or(self.ui.root.clone());
                self.find_by_id(&root.unwrap_or(Val::Null), &args.first())
                    .unwrap_or(Val::Null)
            }
            "registerForActivityResult" => {
                let name = args.first().part("name").unwrap_or(Val::Null);
                Val::thing("Launcher", vec![("name", name), ("work", args.last())])
            }
            "findNavController" | "supportNavigateUpTo" => {
                self.views.nav.clone().unwrap_or(Val::Null)
            }
            "requireContext" | "requireActivity" | "getActivity" | "getContext"
                if has_part(on, "a fragment") =>
            {
                self.views
                    .screen
                    .clone()
                    .unwrap_or(Val::Lib("Context".into()))
            }
            "requireView" if has_part(on, "a fragment") => {
                object.field("view").map_or(Val::Null, |field| field.value)
            }
            "setSupportActionBar" | "invalidateOptionsMenu" | "registerForContextMenu" => Val::Unit,
            "startActivity" => {
                self.go_screen(&args.first());
                Val::Unit
            }
            "finish" | "finishAfterTransition" => {
                self.end_screen();
                Val::Unit
            }
            "show" if has_part(on, "a fragment") => {
                self.show_fragment(on)?;
                Val::Unit
            }
            "dismiss" | "dismissAllowingStateLoss" if has_part(on, "a fragment") => {
                if let Some(dialog) = object.field("dialog") {
                    self.close_dialog(&dialog.value)?;
                }
                Val::Unit
            }
            _ => return Ok(self.adapter_method(on, name, args)),
        }))
    }

    /// `MyDialogFragment().show(manager, "tag")`
    fn show_fragment(&mut self, fragment: &Val) -> Result<(), Leave> {
        let Val::Object(object) = fragment else {
            return Ok(());
        };
        let look = object
            .field("a fragment")
            .and_then(|field| field.value.part("look"));
        let made = if self.function_of(object, "onCreateDialog", 1).is_some() {
            self.method(
                fragment,
                "onCreateDialog",
                Args::of(vec![Val::Null]),
                &Scope::new(0, None),
            )?
        } else {
            let look = look.map_or_else(|| "dialog".to_owned(), |look| look.shown().to_string());
            let dialog = super::dialog::new_dialog(&look);
            if let Some(view) = self.fragment_view(fragment)? {
                set_field(&dialog, "content", view);
            }
            dialog
        };
        put(object, "dialog", made.clone());
        self.dialog_method(&made, "show", &Args::default())?;
        Ok(())
    }

    /// What is called without anything before it: `setContentView(…)` in a function outside.
    pub(crate) fn screen_call(&mut self, name: &str, args: &Args) -> Option<Val> {
        Some(match (name, args.len()) {
            ("Intent", _) => {
                let class = args
                    .values()
                    .into_iter()
                    .find(|value| matches!(value, Val::Class(_)));
                let action = args
                    .values()
                    .into_iter()
                    .find(|value| matches!(value, Val::Lib(_) | Val::Text(_)));
                let fields = vec![
                    ("class", class.unwrap_or(Val::Null)),
                    ("action", action.unwrap_or(Val::Null)),
                    ("extras", Val::map(Vec::new())),
                ];
                Val::thing("Intent", fields)
            }
            _ => return None,
        })
    }
}

/// `intent.putExtra("id", 5)`, `intent.getIntExtra("id", 0)`
fn intent_method(on: &Val, name: &str, args: &Args) -> Option<Val> {
    let Some(Val::Map(all)) = on.part("extras") else {
        return None;
    };
    Some(match name {
        "putExtra" => {
            all.borrow_mut().push((args.first(), args.at(1)));
            on.clone()
        }
        "hasExtra" => Val::Bool(all.borrow().iter().any(|(key, _)| key.same(&args.first()))),
        "putExtras" | "addFlags" | "setFlags" | "setType" | "setData" | "setPackage"
        | "setAction" | "addCategory" => on.clone(),
        _ if name.starts_with("get") && name.ends_with("Extra") => {
            let all = all.borrow();
            let found = all.iter().rev().find(|(key, _)| key.same(&args.first()));
            found.map_or_else(|| args.at(1), |(_, value)| value.clone())
        }
        _ => return None,
    })
}

/// Say that a view was made at this place of the code.
pub(super) fn stand(view: &Val, args: &Args) {
    if let (Some(Val::Thing(thing)), true) = (view_of(view), args.line > 0) {
        let at = vec![
            Val::Int(i64::from(args.file)),
            Val::Int(i64::from(args.line)),
        ];
        set_part(&thing, "at", Val::list(at));
    }
}
