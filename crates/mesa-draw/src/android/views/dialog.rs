//! Dialogs, sheets, menus and everything else that comes on top of a screen of views.

use std::rc::Rc;

use super::super::library::number::DENSITY;
use super::super::run::{set_part, Leave, Run};
use super::super::scope::Scope;
use super::super::value::{changed, Args, Val};
use super::super::xml::Tag;
use super::{set, set_field, view_of};

/// `look`: how it stands on the screen, `dialog` or `sheet`.
pub fn new_dialog(look: &str) -> Val {
    Val::thing(
        "AlertDialog",
        vec![
            ("look", Val::text(look)),
            ("buttons", Val::list(Vec::new())),
        ],
    )
}

/// The dialog behind a value: it itself, or that of a class of the app.
pub fn dialog_of(value: &Val) -> Option<Val> {
    match value {
        Val::Thing(thing) if &*thing.kind == "AlertDialog" => Some(value.clone()),
        Val::Object(object) => object.field("a dialog").map(|field| field.value),
        _ => None,
    }
}

pub fn new_menu() -> Val {
    Val::thing("Menu", vec![("items", Val::list(Vec::new()))])
}

/// One item of a menu, or one tab.
pub fn new_item() -> Val {
    Val::thing(
        "MenuItem",
        vec![("title", Val::Null), ("isVisible", Val::Bool(true))],
    )
}

/// `BottomSheetBehavior` of a view, one for each.
pub fn new_behavior(view: &Val) -> Val {
    Val::thing(
        "BottomSheetBehavior",
        vec![
            ("state", Val::Int(4)),
            ("peekHeight", Val::Int(-1)),
            ("isHideable", Val::Bool(false)),
            ("maxHeight", Val::Int(-1)),
            ("isDraggable", Val::Bool(true)),
            ("isFitToContents", Val::Bool(true)),
            ("skipCollapsed", Val::Bool(false)),
            ("halfExpandedRatio", Val::Float(0.5)),
            ("expandedOffset", Val::Int(0)),
            ("tells", Val::list(Vec::new())),
            ("of", view.clone()),
        ],
    )
}

/// `BottomSheetBehavior.from(view)`
pub fn behavior(view: &Val) -> Val {
    let Some(thing) = view_of(view) else {
        return Val::Null;
    };
    if let Some(known) = thing.part("behavior").filter(|known| !known.is_nothing()) {
        return known;
    }
    let made = new_behavior(view);
    set(view, "behavior", made.clone());
    made
}

impl Run {
    /// `AlertDialog.Builder(context)`, `BottomSheetDialog(context)`, `PopupMenu(context, view)`
    pub(super) fn dialog_call(name: &str, args: &Args) -> Option<Val> {
        Some(match name {
            "Builder" | "MaterialAlertDialogBuilder" | "AlertDialog" | "Dialog" => {
                new_dialog("dialog")
            }
            "BottomSheetDialog" => new_dialog("sheet"),
            "PopupMenu" => {
                let dialog = new_dialog("sheet");
                set_field(&dialog, "menu", new_menu());
                dialog
            }
            "PopupWindow" => {
                let dialog = new_dialog("dialog");
                set_field(&dialog, "content", args.first());
                dialog
            }
            _ => return None,
        })
    }

    /// Whatever is done to a dialog. Those that build one give it back.
    pub(crate) fn dialog_method(
        &mut self,
        on: &Val,
        name: &str,
        args: &Args,
    ) -> Result<Option<Val>, Leave> {
        let Some(dialog) = dialog_of(on) else {
            return Ok(None);
        };
        let first = args.first();
        let put = |name: &str, value: Val| set_field(&dialog, name, value);
        let button = |which: i64, args: &Args| {
            let work = if args.len() > 1 {
                args.at(1)
            } else {
                Val::Null
            };
            let one = Val::list(vec![args.first(), work, Val::Int(which)]);
            if let Some(Val::List(all)) = dialog.part("buttons") {
                let mut all = all.borrow_mut();
                all.retain(|one| one.items().and_then(|one| one.get(2)?.int()) != Some(which));
                all.push(one);
            }
        };
        Ok(Some(match name {
            "setTitle" | "setMessage" | "setIcon" | "setCancelable" => {
                put(&name[3..].to_lowercase(), first);
                on.clone()
            }
            "setCustomTitle" => {
                put("head", first);
                on.clone()
            }
            "setView" => {
                let view = if self.is_layout(&first) {
                    self.inflated(&first, None, false)?
                } else {
                    first
                };
                put("content", view);
                on.clone()
            }
            "setContentView" => {
                self.set_content(Some(on), args)?;
                Val::Unit
            }
            "setPositiveButton" => {
                button(-1, args);
                on.clone()
            }
            "setNegativeButton" => {
                button(-2, args);
                on.clone()
            }
            "setNeutralButton" => {
                button(-3, args);
                on.clone()
            }
            "setItems" | "setSingleChoiceItems" | "setMultiChoiceItems" => {
                let items = match &first {
                    Val::Lib(path) if path.contains("array.") => {
                        let name = path.rsplit('.').next().unwrap_or("");
                        Val::list(
                            self.resources
                                .array(name)
                                .into_iter()
                                .map(Val::text)
                                .collect(),
                        )
                    }
                    _ => first,
                };
                put("items", items);
                put("choice", Val::text(name));
                put("onItem", args.last());
                if args.len() > 2 {
                    put("chosen", args.at(1));
                }
                on.clone()
            }
            "setOnDismissListener" | "setOnCancelListener" | "setOnShowListener" => {
                let to = name
                    .trim_start_matches("setOn")
                    .trim_end_matches("Listener");
                put(&format!("on{to}"), first);
                on.clone()
            }
            "create" => on.clone(),
            "show" | "showAsDropDown" | "showAtLocation" => {
                self.open_dialog(on, &dialog)?;
                on.clone()
            }
            "dismiss" | "cancel" | "hide" => {
                self.close_dialog(on)?;
                Val::Unit
            }
            "isShowing" => Val::Bool(self.is_open(on)),
            // The words of the dialog as a view, so that the app can change it.
            "findViewById" | "requireViewById" if first.word() == "message" => {
                let text = dialog.part("message").unwrap_or(Val::Null);
                if text.is_nothing() {
                    return Ok(Some(Val::Null));
                }
                if let Some(known) = dialog.part("words") {
                    return Ok(Some(known));
                }
                let made = self.new_view("TextView").unwrap_or(Val::Null);
                set(&made, "text", text);
                put("words", made.clone());
                made
            }
            "findViewById" | "requireViewById" => {
                let content = dialog.part("content").unwrap_or(Val::Null);
                self.find_by_id(&content, &first).unwrap_or(Val::Null)
            }
            "getButton" => {
                let which = first.int().unwrap_or(-1);
                self.dialog_button(&dialog, which)
            }
            "inflate" => {
                let menu = self.menu_of(&first);
                put("menu", menu);
                Val::Unit
            }
            "setOnMenuItemClickListener" => {
                put("onItem", first);
                Val::Unit
            }
            "setBackgroundInsetStart"
            | "setBackground"
            | "setWindowAnimations"
            | "setOnKeyListener"
            | "requestWindowFeature"
            | "setCanceledOnTouchOutside"
            | "setElevation"
            | "setFocusable"
            | "setOutsideTouchable"
            | "setAnimationStyle"
            | "setAdapter"
            | "setBackgroundDrawable"
            | "setCheckable" => on.clone(),
            _ => return Ok(None),
        }))
    }

    pub(crate) fn dialog_member(&mut self, on: &Val, name: &str) -> Option<Val> {
        let dialog = dialog_of(on)?;
        Some(match name {
            "isShowing" => Val::Bool(self.is_open(on)),
            "window" => Val::thing("Window", vec![("of", dialog)]),
            "context" => Val::Lib("Context".into()),
            "menu" => dialog.part("menu")?,
            "behavior" => {
                if let Some(known) = dialog.part("behavior") {
                    return Some(known);
                }
                let made = new_behavior(&Val::Null);
                set_field(&dialog, "behavior", made.clone());
                made
            }
            _ => return None,
        })
    }

    fn is_open(&self, on: &Val) -> bool {
        self.views.open.iter().any(|one| same(one, on))
    }

    /// A button of a dialog as a view, so that the app can change it and the bar it stands in.
    fn dialog_button(&mut self, dialog: &Val, which: i64) -> Val {
        let name = |which: i64| format!("button {which}");
        if dialog.part("bar").is_none() {
            let bar = self.new_view("LinearLayout").unwrap_or(Val::Null);
            for side in ["paddingStart", "paddingTop", "paddingEnd", "paddingBottom"] {
                set(&bar, side, Val::Int((24.0 * DENSITY) as i64));
            }
            set(&bar, "gravity", Val::Int(0x10));
            let known = super::show::buttons(dialog);
            let size = |wide: i64, share: f64| {
                let all = [Val::Int(wide), Val::Int(-2), Val::Float(share)];
                super::new_params(&Args::of(all.to_vec()))
            };
            for which in [-3, 0, -2, -1] {
                if which == 0 {
                    let gap = self.new_view("View").unwrap_or(Val::Null);
                    self.add_view(&bar, &Args::of(vec![gap, size(0, 1.0)]));
                    continue;
                }
                let made = self.new_view("MaterialButton").unwrap_or(Val::Null);
                set(&made, "variant", Val::text("text"));
                match known.iter().find(|(.., one)| *one == which) {
                    Some((text, ..)) => set(&made, "text", text.clone()),
                    None => set(&made, "visibility", Val::Int(8)),
                }
                self.add_view(&bar, &Args::of(vec![made.clone(), size(-2, 0.0)]));
                set_field(dialog, &name(which), made);
            }
            set_field(dialog, "bar", bar);
        }
        dialog.part(&name(which)).unwrap_or(Val::Null)
    }

    fn open_dialog(&mut self, on: &Val, dialog: &Val) -> Result<(), Leave> {
        if !self.is_open(on) {
            // What a dialog of the app does when it is made.
            if let Val::Object(object) = on {
                if self.function_of(object, "onCreate", 1).is_some()
                    && dialog.part("made").is_none()
                {
                    set_field(dialog, "made", Val::Bool(true));
                    self.method(
                        on,
                        "onCreate",
                        Args::of(vec![Val::Null]),
                        &Scope::new(0, None),
                    )?;
                }
            }
            changed();
            self.views.open.push(on.clone());
        }
        if let Some(who) = dialog.part("onShow") {
            self.tell(&who, "onShow", Args::of(vec![on.clone()]))?;
        }
        Ok(())
    }

    pub(super) fn close_dialog(&mut self, on: &Val) -> Result<(), Leave> {
        let was_open = self.is_open(on);
        changed();
        self.views.open.retain(|one| !same(one, on));
        let who = dialog_of(on).and_then(|dialog| dialog.part("onDismiss"));
        if let (Some(who), true) = (who, was_open) {
            self.tell(&who, "onDismiss", Args::of(vec![on.clone()]))?;
        }
        Ok(())
    }

    /// Touches of a dialog: a button, an item, or beside it.
    pub(crate) fn dialog_touched(&mut self, what: &Val) -> Result<(), Leave> {
        let part = |name: &str| what.part(name).unwrap_or(Val::Null);
        let on = part("dialog");
        let Some(dialog) = dialog_of(&on) else {
            return Ok(());
        };
        let number = part("number");
        match &*part("what").shown() {
            "button" => {
                let who = part("work");
                let own = dialog.part(&format!("button {}", number.shown()));
                let own = own.and_then(|own| own.part("onClick"));
                // A listener of the button itself keeps the dialog open.
                if let Some(own) = own {
                    self.tell(&own, "onClick", Args::of(vec![Val::Null]))?;
                    return Ok(());
                }
                self.tell(&who, "onClick", Args::of(vec![on.clone(), number]))?;
                self.close_dialog(&on)?;
            }
            "item" => {
                let who = dialog.part("onItem").unwrap_or(Val::Null);
                if who.is_thing("Choice") {
                    self.close_dialog(&on)?;
                    return self.chosen(&who, number);
                }
                match &*dialog.part("choice").unwrap_or(Val::Null).shown() {
                    "setSingleChoiceItems" => {
                        set_field(&dialog, "chosen", number.clone());
                        self.tell(&who, "onClick", Args::of(vec![on, number]))?;
                    }
                    "setMultiChoiceItems" => {
                        let at = usize::try_from(number.int().unwrap_or(0)).unwrap_or(0);
                        let mut now = false;
                        if let Some(Val::List(all)) = dialog.part("chosen") {
                            if let Some(one) = all.borrow_mut().get_mut(at) {
                                now = !one.is_true();
                                *one = Val::Bool(now);
                            }
                        }
                        self.tell(&who, "onClick", Args::of(vec![on, number, Val::Bool(now)]))?;
                    }
                    _ => {
                        self.close_dialog(&on)?;
                        self.tell(&who, "onClick", Args::of(vec![on, number]))?;
                    }
                }
            }
            "menu" => {
                self.close_dialog(&on)?;
                self.menu_touched(&dialog, &part("item"))?;
            }
            _ => {
                if dialog.part("cancelable").is_none_or(|yes| yes.is_true()) {
                    if let Some(who) = dialog.part("onCancel") {
                        self.tell(&who, "onCancel", Args::of(vec![on.clone()]))?;
                    }
                    self.close_dialog(&on)?;
                }
            }
        }
        Ok(())
    }

    /// An item of a menu was touched. `of`: what the menu belongs to.
    pub(super) fn menu_touched(&mut self, of: &Val, item: &Val) -> Result<(), Leave> {
        if let Some(own) = item.part("onMenuItemClick") {
            self.tell(&own, "onMenuItemClick", Args::of(vec![item.clone()]))?;
            return Ok(());
        }
        let names = [
            ("onItem", "onMenuItemClick"),
            ("onMenuItemClick", "onMenuItemClick"),
            ("onItemSelected", "onNavigationItemSelected"),
            ("onNavigationItemSelected", "onNavigationItemSelected"),
        ];
        for (part, function) in names {
            if let Some(who) = of.part(part) {
                self.tell(&who, function, Args::of(vec![item.clone()]))?;
                return Ok(());
            }
        }
        Ok(())
    }

    // ---- menus ----

    /// The items of a menu file.
    pub(super) fn menu_of(&mut self, menu: &Val) -> Val {
        let made = new_menu();
        let Val::Lib(path) = menu else {
            return made;
        };
        let name = path.rsplit('.').next().unwrap_or("").to_owned();
        let resources = self.resources.clone();
        if let Some(tag) = resources.tag("menu", &name) {
            self.menu_items(&tag, &made);
        }
        made
    }

    fn menu_items(&mut self, tag: &Tag, menu: &Val) {
        for one in &tag.children {
            if &*one.name == "group" {
                self.menu_items(one, menu);
                continue;
            }
            let item = new_item();
            let title = one.get("title").unwrap_or("");
            let title = match title.strip_prefix("@string/") {
                Some(name) => self.resources.string(name).unwrap_or_default(),
                None => title.to_owned(),
            };
            set_field(&item, "title", Val::text(title));
            if let Some(id) = one.get("id") {
                let id = format!("R.id.{}", id.rsplit('/').next().unwrap_or(""));
                set_field(&item, "itemId", Val::Lib(id.into()));
            }
            if let Some((_, icon)) = one.get("icon").and_then(|icon| icon.split_once('/')) {
                set_field(&item, "icon", Val::Lib(format!("R.drawable.{icon}").into()));
            }
            if one
                .get("showAsAction")
                .is_some_and(|how| how.contains("always") || how.contains("ifRoom"))
            {
                set_field(&item, "isAction", Val::Bool(true));
            }
            if one.get("visible") == Some("false") {
                set_field(&item, "isVisible", Val::Bool(false));
            }
            if let Some(Val::List(all)) = menu.part("items") {
                all.borrow_mut().push(item);
            }
            for inner in one.children.iter().filter(|inner| &*inner.name == "menu") {
                self.menu_items(inner, menu);
            }
        }
    }

    pub(crate) fn menu_method(&mut self, on: &Val, name: &str, args: &Args) -> Option<Val> {
        let Val::Thing(thing) = on else {
            return None;
        };
        let items = || {
            on.part("items")
                .and_then(|all| all.items())
                .unwrap_or_default()
        };
        Some(match (&*thing.kind, name) {
            ("Menu", "add") => {
                let item = new_item();
                let (id, title) = if args.len() >= 4 {
                    (args.at(1), args.at(3))
                } else {
                    (Val::Int(0), args.first())
                };
                let title = self.words_of(&title);
                set_field(&item, "title", Val::text(title));
                set_field(&item, "itemId", id);
                if let Some(Val::List(all)) = on.part("items") {
                    all.borrow_mut().push(item.clone());
                }
                item
            }
            ("Menu", "findItem") => {
                let id = args.first();
                let has = |one: &&Val| one.part("itemId").is_some_and(|own| own.same(&id));
                items().iter().find(has).cloned().unwrap_or(Val::Null)
            }
            ("Menu", "getItem" | "get") => {
                let at = usize::try_from(args.first().int().unwrap_or(0)).unwrap_or(0);
                items().get(at).cloned().unwrap_or(Val::Null)
            }
            ("Menu", "size") => Val::Int(items().len() as i64),
            ("Menu", "clear") => {
                set_part(thing, "items", Val::list(Vec::new()));
                Val::Unit
            }
            ("Menu", "setGroupCheckable" | "setGroupVisible") => Val::Unit,
            ("MenuItem", "select") => {
                if let Some(around) = on.part("of") {
                    set(
                        &around,
                        "selection",
                        on.part("position").unwrap_or(Val::Int(0)),
                    );
                }
                Val::Unit
            }
            ("MenuItem", _) => {
                let rest = name.strip_prefix("set")?;
                let part = match rest {
                    "OnMenuItemClickListener" => "onMenuItemClick".to_owned(),
                    "Text" => "title".to_owned(),
                    "Visible" | "Enabled" | "Checked" | "Checkable" => format!("is{rest}"),
                    "ShowAsAction" => return Some(on.clone()),
                    _ => rest.to_lowercase(),
                };
                let value = match part.as_str() {
                    "title" => {
                        let words = self.words_of(&args.first());
                        Val::text(words)
                    }
                    _ => args.first(),
                };
                set_part(thing, &part, value);
                on.clone()
            }
            _ => return None,
        })
    }

    // ---- sheets that belong to the screen ----

    pub(crate) fn behavior_method(
        &mut self,
        on: &Val,
        name: &str,
        args: &Args,
    ) -> Result<Option<Val>, Leave> {
        let Val::Thing(thing) = on else {
            return Ok(None);
        };
        Ok(Some(match name {
            "addBottomSheetCallback" | "setBottomSheetCallback" => {
                if let Some(Val::List(all)) = on.part("tells") {
                    all.borrow_mut().push(args.first());
                }
                Val::Unit
            }
            "removeBottomSheetCallback" => Val::Unit,
            "setState" => {
                self.behavior_state(on, args.first())?;
                Val::Unit
            }
            "setPeekHeight" => {
                set_part(thing, "peekHeight", args.first());
                Val::Unit
            }
            "setHideable" => {
                set_part(thing, "isHideable", args.first());
                Val::Unit
            }
            _ => return Ok(None),
        }))
    }

    /// The sheet goes to another place, and those who follow it are told.
    pub(crate) fn behavior_state(&mut self, on: &Val, state: Val) -> Result<(), Leave> {
        let before = on.part("state");
        set_field(on, "state", state.clone());
        if before.is_some_and(|before| before.same(&state)) {
            return Ok(());
        }
        let view = on.part("of").unwrap_or(Val::Null);
        for who in on
            .part("tells")
            .and_then(|all| all.items())
            .unwrap_or_default()
        {
            self.tell(
                &who,
                "onStateChanged",
                Args::of(vec![view.clone(), state.clone()]),
            )?;
        }
        Ok(())
    }
}

/// Whether two values are one and the same dialog.
fn same(a: &Val, b: &Val) -> bool {
    match (dialog_of(a), dialog_of(b)) {
        (Some(Val::Thing(a)), Some(Val::Thing(b))) => Rc::ptr_eq(&a, &b),
        _ => false,
    }
}
