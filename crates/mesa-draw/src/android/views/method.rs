//! What can be asked of a view, and what can be done to it.

use std::rc::Rc;

use super::super::library::number::DENSITY;
use super::super::run::{set_part, Leave, Run};
use super::super::value::{Args, Val};
use super::{
    children, drawable, find, flag, id_name, is_kind, new_params, number, same_view, set, view_of,
};

/// What views have. Everything else that is said in `view.apply { … }` belongs to those around.
const PARTS: [&str; 121] = [
    "text",
    "hint",
    "textSize",
    "textColor",
    "textStyle",
    "typeface",
    "gravity",
    "maxLines",
    "minLines",
    "lines",
    "isSingleLine",
    "ellipsize",
    "letterSpacing",
    "lineSpacingExtra",
    "lineSpacingMultiplier",
    "includeFontPadding",
    "isAllCaps",
    "inputType",
    "imeOptions",
    "textAlignment",
    "textDirection",
    "hintTextColor",
    "highlightColor",
    "linkTextColor",
    "movementMethod",
    "transformationMethod",
    "paintFlags",
    "fontFeatureSettings",
    "compoundDrawablePadding",
    "compoundDrawableTintList",
    "drawableStart",
    "drawableEnd",
    "drawableTop",
    "drawableBottom",
    "background",
    "backgroundTintList",
    "foreground",
    "visibility",
    "isVisible",
    "isGone",
    "isInvisible",
    "alpha",
    "elevation",
    "translationX",
    "translationY",
    "translationZ",
    "scaleX",
    "scaleY",
    "rotation",
    "rotationX",
    "rotationY",
    "pivotX",
    "pivotY",
    "isEnabled",
    "isSelected",
    "isActivated",
    "isChecked",
    "isClickable",
    "isLongClickable",
    "isFocusable",
    "isFocusableInTouchMode",
    "isPressed",
    "tag",
    "id",
    "layoutParams",
    "minimumWidth",
    "minimumHeight",
    "minWidth",
    "minHeight",
    "maxWidth",
    "maxHeight",
    "contentDescription",
    "clipToOutline",
    "clipToPadding",
    "clipChildren",
    "outlineProvider",
    "outlineSpotShadowColor",
    "outlineAmbientShadowColor",
    "stateListAnimator",
    "layoutDirection",
    "overScrollMode",
    "importantForAccessibility",
    "keepScreenOn",
    "orientation",
    "weightSum",
    "isBaselineAligned",
    "showDividers",
    "dividerDrawable",
    "layoutTransition",
    "scaleType",
    "imageTintList",
    "imageMatrix",
    "drawable",
    "adjustViewBounds",
    "icon",
    "iconTint",
    "iconSize",
    "iconPadding",
    "iconGravity",
    "cornerRadius",
    "strokeWidth",
    "strokeColor",
    "rippleColor",
    "insetTop",
    "insetBottom",
    "radius",
    "cardElevation",
    "cardBackgroundColor",
    "progress",
    "max",
    "min",
    "value",
    "valueFrom",
    "valueTo",
    "isIndeterminate",
    "progressTintList",
    "adapter",
    "layoutManager",
    "itemAnimator",
    "currentItem",
    "title",
];

fn is_part(name: &str) -> bool {
    PARTS.contains(&name)
        || matches!(
            name,
            "subtitle"
                | "navigationIcon"
                | "menu"
                | "selectedItemId"
                | "columnCount"
                | "rowCount"
                | "isFillViewport"
                | "isVerticalScrollBarEnabled"
                | "isHorizontalScrollBarEnabled"
                | "useCompatPadding"
                | "shapeAppearanceModel"
                | "trackTintList"
                | "thumbTintList"
                | "buttonTintList"
                | "progressDrawable"
                | "indicatorSize"
                | "trackThickness"
                | "dividerHeight"
                | "divider"
                | "numColumns"
                | "isNestedScrollingEnabled"
                | "behavior"
                | "isCheckable"
                | "chipBackgroundColor"
                | "chipStrokeColor"
                | "chipStrokeWidth"
                | "chipIcon"
                | "isSingleSelection"
                | "breakStrategy"
                | "hyphenationFrequency"
                | "isHapticFeedbackEnabled"
                | "isSoundEffectsEnabled"
                | "secondaryProgress"
                | "autoLinkMask"
                | "privateImeOptions"
                | "filters"
                | "error"
                | "logo"
        )
}

/// Whether `name = …` within `view.apply { … }` is meant for the view.
pub(crate) fn takes(view: &Val, name: &str) -> bool {
    view_of(view).is_some_and(|view| is_part(name) || view.part(name).is_some())
}

/// `Text` as `text`, for what `setText` sets.
fn small(name: &str) -> String {
    let mut letters = name.chars();
    let first = letters
        .next()
        .map(|c| c.to_lowercase().to_string())
        .unwrap_or_default();
    first + letters.as_str()
}

impl Run {
    /// `view.name`
    pub(crate) fn view_member(&mut self, on: &Val, name: &str) -> Result<Option<Val>, Leave> {
        let Some(view) = view_of(on) else {
            return Ok(None);
        };
        let bool = |b: bool| Ok(Some(Val::Bool(b)));
        let known = match name {
            "is a view" => return Ok(None),
            "context" | "resources" => Some(Val::Lib("Context".into())),
            "childCount" => Some(Val::Int(children(&view).len() as i64)),
            "children" => Some(Val::list(children(&view))),
            "visibility" => Some(view.part(name).unwrap_or(Val::Int(0))),
            "isVisible" => return bool(number(&view, "visibility").unwrap_or(0.0) == 0.0),
            "isInvisible" => return bool(number(&view, "visibility") == Some(4.0)),
            "isGone" => return bool(number(&view, "visibility") == Some(8.0)),
            "isShown" | "isAttachedToWindow" | "isLaidOut" => {
                return bool(number(&view, "visibility").unwrap_or(0.0) == 0.0);
            }
            "layoutParams" => {
                if view.part(name).is_none_or(|params| params.is_nothing()) {
                    set(
                        &view,
                        name,
                        new_params(&Args::of(vec![Val::Int(-1), Val::Int(-2)])),
                    );
                }
                view.part(name)
            }
            "width" | "measuredWidth" | "height" | "measuredHeight" | "right" | "bottom" => {
                let is_wide = matches!(name, "width" | "measuredWidth" | "right");
                Some(Val::Int(self.size_of(&view, is_wide) as i64))
            }
            "left" | "top" | "x" | "y" | "scrollX" | "scrollY" => {
                Some(view.part(name).unwrap_or(Val::Int(0)))
            }
            "text" | "editableText" => Some(view.part("text").unwrap_or_else(|| Val::text(""))),
            "textSize" => {
                let size = number(&view, name).unwrap_or(14.0);
                Some(Val::Float(size * DENSITY))
            }
            "currentTextColor" | "textColors" => {
                view.part("textColor").or(Some(Val::Int(0xff00_0000)))
            }
            "alpha" | "scaleX" | "scaleY" => Some(view.part(name).unwrap_or(Val::Float(1.0))),
            "translationX" | "translationY" | "translationZ" | "rotation" | "rotationX"
            | "rotationY" | "elevation" => Some(view.part(name).unwrap_or(Val::Float(0.0))),
            "isEnabled" | "isClickable" | "isFocusable" => {
                return bool(flag(&view, name).unwrap_or(true));
            }
            "isSelected" | "isActivated" | "isChecked" | "isPressed" | "isFocused" => {
                return bool(flag(&view, name).unwrap_or(false));
            }
            "paddingStart" | "paddingLeft" => view.part("paddingStart").or(Some(Val::Int(0))),
            "paddingEnd" | "paddingRight" => view.part("paddingEnd").or(Some(Val::Int(0))),
            "paddingTop" | "paddingBottom" | "progress" | "lineSpacingExtra" => {
                view.part(name).or(Some(Val::Int(0)))
            }
            "max" => view.part(name).or(Some(Val::Int(100))),
            "value" => view.part("progress").or(Some(Val::Float(0.0))),
            "lineCount" => Some(Val::Int(1)),
            "id" => view.part(name).or(Some(Val::Int(-1))),
            "menu" => {
                if view.part(name).is_none() {
                    set(&view, name, super::dialog::new_menu());
                }
                view.part(name)
            }
            "paint" => {
                if view.part(name).is_none() {
                    set(&view, name, Val::thing("Paint", vec![("of", Val::Null)]));
                }
                view.part(name)
            }
            "currentItem" => view.part(name).or(Some(Val::Int(0))),
            "selectedItemPosition" | "checkedItemPosition" => {
                view.part("selection").or(Some(Val::Int(0)))
            }
            "checkedRadioButtonId" | "checkedButtonId" | "checkedChipId" => {
                let one = children(&view)
                    .into_iter()
                    .find(|one| view_of(one).and_then(|one| flag(&one, "isChecked")) == Some(true));
                let id = one.and_then(|one| view_of(&one)?.part("id"));
                Some(id.unwrap_or(Val::Int(-1)))
            }
            "rootView" | "decorView" => self.ui.root.clone().or(Some(view.clone())),
            "viewTreeObserver" => Some(Val::thing("Observer", vec![("of", on.clone())])),
            "tabCount" | "itemDecorationCount" => Some(Val::Int(children(&view).len() as i64)),
            _ => view.part(name),
        };
        Ok(known.or_else(|| is_part(name).then_some(Val::Null)))
    }

    /// About how wide or high a view is, in pixels.
    pub(super) fn size_of(&self, view: &Val, is_wide: bool) -> f64 {
        if let Some((w, h)) = self.views.painted {
            return if is_wide { w } else { h };
        }
        let screen = self.ui.screen;
        let whole = if is_wide { screen.0 } else { screen.1 } * DENSITY;
        let name = if is_wide { "width" } else { "height" };
        let own = view
            .part("layoutParams")
            .and_then(|params| number(&params, name));
        match own {
            Some(n) if n > 0.0 => n,
            Some(-1.0) => {
                let around = view
                    .part("parent")
                    .filter(|around| view_of(around).is_some());
                around
                    .and_then(|around| view_of(&around))
                    .map_or(whole, |around| self.size_of(&around, is_wide))
            }
            _ if is_wide => whole / 2.0,
            _ => 48.0 * DENSITY,
        }
    }

    /// `view.name = value`
    pub(crate) fn view_set(&mut self, on: &Val, name: &str, value: Val) -> Result<bool, Leave> {
        let Some(view) = view_of(on) else {
            return Ok(false);
        };
        match name {
            "isVisible" | "isGone" | "isInvisible" => {
                let is_shown = value.is_true() == (name == "isVisible");
                let hidden = if name == "isInvisible" { 4 } else { 8 };
                set(
                    &view,
                    "visibility",
                    Val::Int(if is_shown { 0 } else { hidden }),
                );
            }
            "text" => {
                let text = match &value {
                    Val::Lib(path) if path.contains("string.") => self
                        .resource("getString", &Args::of(vec![value.clone()]))
                        .unwrap_or(value),
                    Val::Null => Val::text(""),
                    _ => value,
                };
                set(&view, "text", text);
            }
            "isChecked" => {
                let before = flag(&view, name).unwrap_or(false);
                set(&view, name, value.clone());
                if before != value.is_true() {
                    self.checked(on, &view, value)?;
                }
            }
            "adapter" => {
                set(&view, name, value.clone());
                set(&view, "holders", Val::Null);
                if let Val::Object(object) = &value {
                    if self
                        .function_of(object, "onAttachedToRecyclerView", 1)
                        .is_some()
                    {
                        self.tell(
                            &value,
                            "onAttachedToRecyclerView",
                            Args::of(vec![on.clone()]),
                        )?;
                    }
                }
            }
            "typeface" => set(&view, name, value),
            "paddingLeft" => set(&view, "paddingStart", value),
            "paddingRight" => set(&view, "paddingEnd", value),
            "checkedId" => self.check(on, &value)?,
            "progress" | "value" => {
                set(&view, "progress", value.clone());
                if name == "progress" {
                    // The app is told, as if nobody had touched it.
                    if let Some(who) = view.part("onSeekBarChange") {
                        let args = Args::of(vec![on.clone(), value, Val::Bool(false)]);
                        self.tell(&who, "onProgressChanged", args)?;
                    }
                }
            }
            "currentItem" => {
                set(&view, name, value.clone());
                if let Some(who) = view.part("onPageChange") {
                    self.tell(&who, "onPageSelected", Args::of(vec![value]))?;
                }
            }
            _ => set(&view, name, value),
        }
        Ok(true)
    }

    /// One of several that belong together is checked now, and none of the others.
    fn check(&mut self, group: &Val, id: &Val) -> Result<(), Leave> {
        for child in children(group) {
            let Some(view) = view_of(&child) else {
                continue;
            };
            let is_it = view.part("id").is_some_and(|own| own.same(id));
            self.view_set(&child, "isChecked", Val::Bool(is_it))?;
        }
        Ok(())
    }

    /// Tell the app that something was checked or is not any longer.
    fn checked(&mut self, on: &Val, view: &Val, now: Val) -> Result<(), Leave> {
        let is_on = now.is_true();
        if let Some(who) = view.part("onCheckedChange") {
            self.tell(&who, "onCheckedChanged", Args::of(vec![on.clone(), now]))?;
        }
        let Some(group) = view.part("parent").and_then(|group| view_of(&group)) else {
            return Ok(());
        };
        let is_choice = matches!(group.part("is a view"), Some(Val::Text(name))
            if matches!(&*name, "RadioGroup" | "ChipGroup" | "MaterialButtonToggleGroup"));
        if !is_choice || !is_on {
            return Ok(());
        }
        let is_single = group
            .part("is a view")
            .is_some_and(|name| name.shown() == *"RadioGroup")
            || flag(&group, "isSingleSelection") == Some(true);
        if is_single {
            for other in children(&group) {
                if !same_view(&other, on) {
                    if let Some(other) = view_of(&other) {
                        set(&other, "isChecked", Val::Bool(false));
                    }
                }
            }
        }
        if let Some(who) = group.part("onCheckedChange") {
            let id = view.part("id").unwrap_or(Val::Int(-1));
            self.tell(&who, "onCheckedChanged", Args::of(vec![group.clone(), id]))?;
        }
        Ok(())
    }

    /// `view.name(…)`
    pub(crate) fn view_method(
        &mut self,
        on: &Val,
        name: &str,
        args: &Args,
    ) -> Result<Option<Val>, Leave> {
        let Some(view) = view_of(on) else {
            return Ok(None);
        };
        let first = args.first();
        let px = |at: usize| Val::Int(args.at(at).int().unwrap_or(0));
        Ok(Some(match name {
            "addView" | "addHeaderView" | "addFooterView" => {
                self.add_view(on, args);
                Val::Unit
            }
            "removeView" | "removeViewInLayout" => {
                if let Some(Val::List(all)) = view.part("children") {
                    all.borrow_mut().retain(|one| !same_view(one, &first));
                }
                set(&first, "parent", Val::Null);
                Val::Unit
            }
            "removeAllViews" | "removeAllViewsInLayout" | "removeAllTabs" => {
                for child in children(&view) {
                    set(&child, "parent", Val::Null);
                }
                set(&view, "children", Val::list(Vec::new()));
                Val::Unit
            }
            "removeViewAt" => {
                if let (Some(Val::List(all)), Some(at)) = (view.part("children"), first.int()) {
                    let mut all = all.borrow_mut();
                    if (at as usize) < all.len() {
                        let gone = all.remove(at as usize);
                        set(&gone, "parent", Val::Null);
                    }
                }
                Val::Unit
            }
            "getChildAt" | "get" if first.int().is_some() => {
                let at = first.int().unwrap_or(-1);
                usize::try_from(at)
                    .ok()
                    .and_then(|at| children(&view).get(at).cloned())
                    .unwrap_or(Val::Null)
            }
            "indexOfChild" => {
                let at = children(&view)
                    .iter()
                    .position(|one| same_view(one, &first));
                Val::Int(at.map_or(-1, |at| at as i64))
            }
            "bringToFront" => {
                if let Some(around) = view.part("parent").and_then(|around| view_of(&around)) {
                    if let Some(Val::List(all)) = around.part("children") {
                        let mut all = all.borrow_mut();
                        if let Some(at) = all.iter().position(|one| same_view(one, on)) {
                            let one = all.remove(at);
                            all.push(one);
                        }
                    }
                }
                Val::Unit
            }
            "findViewById" | "requireViewById" => self.find_by_id(on, &first).unwrap_or(Val::Null),
            "findViewWithTag" => {
                let has = |view: &Val| view.part("tag").is_some_and(|tag| tag.same(&first));
                find(on, &has).unwrap_or(Val::Null)
            }
            "findViewHolderForAdapterPosition" | "findViewByPosition" | "getFocusedChild" => {
                Val::Null
            }
            "setTag" => {
                set(&view, "tag", args.last());
                Val::Unit
            }
            "getTag" => view.part("tag").unwrap_or(Val::Null),
            "performClick" | "callOnClick" => {
                if let Some(who) = view.part("onClick") {
                    self.tell(&who, "onClick", Args::of(vec![on.clone()]))?;
                }
                Val::Bool(true)
            }
            "performLongClick" => {
                if let Some(who) = view.part("onLongClick") {
                    self.tell(&who, "onLongClick", Args::of(vec![on.clone()]))?;
                }
                Val::Bool(true)
            }
            "toggle" if args.len() == 0 && is_kind(&super::kind(&view), "Checkable") => {
                let now = !flag(&view, "isChecked").unwrap_or(false);
                self.view_set(on, "isChecked", Val::Bool(now))?;
                Val::Unit
            }
            "check" if view.part("children").is_some() && args.len() == 1 => {
                self.check(on, &first)?;
                Val::Unit
            }
            "clearCheck" => {
                self.check(on, &Val::Null)?;
                Val::Unit
            }
            "setPadding" | "setPaddingRelative" | "setContentPadding" => {
                for (at, side) in ["paddingStart", "paddingTop", "paddingEnd", "paddingBottom"]
                    .iter()
                    .enumerate()
                {
                    set(&view, side, px(at));
                }
                Val::Unit
            }
            "updatePadding" | "updatePaddingRelative" => {
                let given = args.named(if name == "updatePadding" {
                    "left top right bottom"
                } else {
                    "start top end bottom"
                });
                for (from, to) in [
                    ("left", "paddingStart"),
                    ("start", "paddingStart"),
                    ("top", "paddingTop"),
                    ("right", "paddingEnd"),
                    ("end", "paddingEnd"),
                    ("bottom", "paddingBottom"),
                ] {
                    if let Some(value) = given.get(from) {
                        set(&view, to, value.clone());
                    }
                }
                Val::Unit
            }
            "updateLayoutParams" => {
                let params = self.view_member(on, "layoutParams")?.unwrap_or(Val::Null);
                self.call_on(&first, Some(params.clone()), Args::of(vec![params]))?;
                Val::Unit
            }
            "post" | "postOnAnimation"
                if first.is_function() || matches!(first, Val::Object(_)) =>
            {
                self.put_off(first, None);
                Val::Bool(true)
            }
            "postDelayed" | "postOnAnimationDelayed" => {
                let (work, ms) = if first.int().is_some() {
                    (args.at(1), first.int())
                } else {
                    (first, args.at(1).int())
                };
                let ms = ms.unwrap_or(0).max(0) as u64;
                self.put_off_with(work, None, Args::default(), None, ms);
                Val::Bool(true)
            }
            "doOnLayout" | "doOnPreDraw" | "doOnNextLayout" | "doOnAttach" => {
                self.put_off_with(first, None, Args::of(vec![on.clone()]), None, 0);
                Val::Unit
            }
            "animate" => Val::thing("ViewPropertyAnimator", vec![("of", on.clone())]),
            "setTextSize" => {
                let size = match args.len() {
                    1 => first.float(),
                    _ => args.at(1).float().map(|n| {
                        if first.int() == Some(0) {
                            n / DENSITY
                        } else {
                            n
                        }
                    }),
                };
                set(&view, "textSize", Val::Float(size.unwrap_or(14.0)));
                Val::Unit
            }
            "setTypeface" => {
                if !first.is_nothing() {
                    set(&view, "typeface", first);
                }
                if args.len() > 1 {
                    set(&view, "textStyle", args.at(1));
                }
                Val::Unit
            }
            "append" if is_kind(&super::kind(&view), "TextView") => {
                let before = view.part("text").unwrap_or_else(|| Val::text(""));
                let words = self.words_of(&before) + &self.words_of(&first);
                set(&view, "text", Val::text(words));
                Val::Unit
            }
            "setBackgroundColor"
            | "setBackgroundResource"
            | "setBackgroundDrawable"
            | "setCardBackgroundColor" => {
                let is_button = super::kind(&view) == "MaterialButton";
                let to = if is_button && name == "setBackgroundColor" {
                    "backgroundTintList"
                } else {
                    "background"
                };
                set(&view, to, first);
                Val::Unit
            }
            "setImageResource" | "setImageDrawable" | "setImageBitmap" | "setImageIcon"
            | "setImageURI" | "load"
                if is_kind(&super::kind(&view), "ImageView") =>
            {
                set(&view, "drawable", first);
                Val::Unit
            }
            "setColorFilter" => {
                set(&view, "imageTintList", first);
                Val::Unit
            }
            "clearColorFilter" => {
                set(&view, "imageTintList", Val::Null);
                Val::Unit
            }
            "setIconResource" => {
                set(&view, "icon", first);
                Val::Unit
            }
            "setCompoundDrawables"
            | "setCompoundDrawablesWithIntrinsicBounds"
            | "setCompoundDrawablesRelative"
            | "setCompoundDrawablesRelativeWithIntrinsicBounds" => {
                for (at, side) in [
                    "drawableStart",
                    "drawableTop",
                    "drawableEnd",
                    "drawableBottom",
                ]
                .iter()
                .enumerate()
                {
                    let one = args.at(at);
                    let is_none = one.int() == Some(0) || one.is_nothing();
                    set(&view, side, if is_none { Val::Null } else { one });
                }
                Val::Unit
            }
            "setLineSpacing" => {
                set(&view, "lineSpacingExtra", first);
                set(&view, "lineSpacingMultiplier", args.at(1));
                Val::Unit
            }
            "setAdapter" => {
                self.view_set(on, "adapter", first)?;
                Val::Unit
            }
            "addTextChangedListener"
            | "doAfterTextChanged"
            | "doOnTextChanged"
            | "doBeforeTextChanged" => {
                let given = args.named(match name {
                    "addTextChangedListener" => {
                        "watcher beforeTextChanged onTextChanged afterTextChanged"
                    }
                    _ => "action",
                });
                let who = given.get("watcher").or(given.get("action"));
                match (who, name) {
                    (Some(who), "doOnTextChanged") => set(&view, "onTextChanged", who.clone()),
                    (Some(who), _) => set(&view, "afterTextChanged", who.clone()),
                    (None, _) => {
                        for part in ["onTextChanged", "afterTextChanged"] {
                            if let Some(who) = given.get(part) {
                                set(&view, part, who.clone());
                            }
                        }
                    }
                }
                first
            }
            "registerOnPageChangeCallback" | "addOnPageChangeListener" => {
                set(&view, "onPageChange", first);
                Val::Unit
            }
            "addOnTabSelectedListener" => {
                set(&view, "onTabSelected", first);
                Val::Unit
            }
            "addOnButtonCheckedListener" => {
                set(&view, "onButtonChecked", first);
                Val::Unit
            }
            "addOnScrollListener"
            | "addItemDecoration"
            | "addOnChangeListener"
            | "addOnLayoutChangeListener"
            | "addOnAttachStateChangeListener"
            | "setHasFixedSize"
            | "requestLayout"
            | "invalidate"
            | "postInvalidate"
            | "forceLayout"
            | "requestFocus"
            | "clearFocus"
            | "measure"
            | "layout"
            | "setSelection"
            | "smoothScrollTo"
            | "scrollTo"
            | "fullScroll"
            | "smoothScrollBy"
            | "scrollBy"
            | "smoothScrollToPosition"
            | "scrollToPosition"
            | "startAnimation"
            | "clearAnimation"
            | "performHapticFeedback"
            | "selectAll"
            | "setMeasuredDimension"
            | "requestApplyInsets"
            | "setLayerType"
            | "removeCallbacks"
            | "sendAccessibilityEvent"
            | "announceForAccessibility"
            | "removeTextChangedListener"
            | "hideSoftInput"
            | "removeOnScrollListener" => Val::Unit,
            "setOnApplyWindowInsetsListener" => {
                self.tell_edges(&first, on);
                Val::Unit
            }
            "openDrawer" | "closeDrawer" | "closeDrawers" => {
                set(&view, "isDrawerOpen", Val::Bool(name == "openDrawer"));
                Val::Unit
            }
            "isDrawerOpen" => Val::Bool(flag(&view, "isDrawerOpen") == Some(true)),
            "setupWithNavController" => {
                self.follow_pages(on);
                Val::Unit
            }
            "findNavController" => self.views.nav.clone().unwrap_or(Val::Null),
            "getChildAdapterPosition" | "getChildLayoutPosition" => {
                let at = children(&view)
                    .iter()
                    .position(|one| same_view(one, &first));
                Val::Int(at.map_or(0, |at| at as i64))
            }
            "newTab" => super::dialog::new_item(),
            "addTab" => {
                let at = children(&view).len();
                if let Some(Val::List(all)) = view.part("children") {
                    if let Val::Thing(tab) = &first {
                        set_part(tab, "position", Val::Int(at as i64));
                        set_part(tab, "of", on.clone());
                    }
                    all.borrow_mut().push(first);
                }
                if args.at(1).is_true() {
                    set(&view, "selection", Val::Int(at as i64));
                }
                Val::Unit
            }
            "getTabAt" => {
                let at = first.int().unwrap_or(-1);
                usize::try_from(at)
                    .ok()
                    .and_then(|at| children(&view).get(at).cloned())
                    .unwrap_or(Val::Null)
            }
            "selectTab" => {
                let at = first.part("position").unwrap_or(Val::Int(0));
                set(&view, "selection", at);
                Val::Unit
            }
            "inflateMenu" => {
                let menu = self.menu_of(&first);
                set(&view, "menu", menu);
                Val::Unit
            }
            _ => {
                if let Some(what) = name
                    .strip_prefix("setOn")
                    .and_then(|rest| rest.strip_suffix("Listener"))
                {
                    set(&view, &format!("on{what}"), args.last());
                    return Ok(Some(Val::Unit));
                }
                if let (Some(rest), 1) = (name.strip_prefix("set"), args.len()) {
                    // `setChecked(true)` sets `isChecked`.
                    let parts = [small(rest), format!("is{rest}")];
                    if let Some(part) = parts.iter().find(|part| is_part(part)) {
                        self.view_set(on, part, first)?;
                        return Ok(Some(Val::Unit));
                    }
                }
                if let (Some(rest), 0) = (name.strip_prefix("get"), args.len()) {
                    return self.view_member(on, &small(rest));
                }
                if name.starts_with("is") && args.len() == 0 {
                    return self.view_member(on, name);
                }
                // `view.block()`, where `block` is a function in one of its parts.
                if let Some(work) = view.part(name).filter(Val::is_function) {
                    return self.call(&work, args.clone()).map(Some);
                }
                return Ok(None);
            }
        }))
    }

    /// The bars of the phone are not in the drawing, so they take no room.
    pub(super) fn tell_edges(&mut self, who: &Val, view: &Val) {
        let args = Args::of(vec![view.clone(), Val::thing("Insets", Vec::new())]);
        let work = match who {
            Val::Object(_) => {
                Val::Reference(Rc::new((Some(who.clone()), "onApplyWindowInsets".into())))
            }
            _ => who.clone(),
        };
        self.put_off_with(work, None, args, None, 0);
    }

    pub(crate) fn find_by_id(&self, root: &Val, id: &Val) -> Option<Val> {
        let wanted = id_name(id);
        let has = |view: &Val| {
            view.part("id").is_some_and(|own| match (&own, id) {
                (Val::Int(a), Val::Int(b)) => a == b,
                _ => id_name(&own) == wanted,
            })
        };
        find(root, &has)
    }

    /// `addView(child, index, params)`, and everything that can be left out.
    pub(super) fn add_view(&mut self, on: &Val, args: &Args) {
        let child = args.first();
        let Some(new) = view_of(&child) else {
            return;
        };
        let numbers: Vec<i64> = args.values().iter().skip(1).filter_map(Val::int).collect();
        let params = args
            .values()
            .into_iter()
            .skip(1)
            .find(|value| value.is_thing("LayoutParams"));
        if let Some(params) = params {
            set(&new, "layoutParams", params);
        }
        let mut place = None;
        match numbers[..] {
            [at] => place = usize::try_from(at).ok(),
            [w, h] => {
                set(
                    &new,
                    "layoutParams",
                    new_params(&Args::of(vec![Val::Int(w), Val::Int(h)])),
                );
            }
            _ => {}
        }
        if let Some(before) = new.part("parent").and_then(|around| view_of(&around)) {
            if let Some(Val::List(all)) = before.part("children") {
                all.borrow_mut().retain(|one| !same_view(one, &child));
            }
        }
        let Some(view) = view_of(on) else {
            return;
        };
        if view.part("children").is_none() {
            set(&view, "children", Val::list(Vec::new()));
        }
        set(&new, "parent", on.clone());
        if let Some(Val::List(all)) = view.part("children") {
            let mut all = all.borrow_mut();
            let place = place.unwrap_or(all.len()).min(all.len());
            all.insert(place, child);
        }
    }

    /// The parts of `LayoutParams`, whose sides have two names each.
    pub(crate) fn params_member(&self, on: &Val, name: &str) -> Option<Val> {
        let zero = || Some(Val::Int(0));
        match name {
            "leftMargin" | "marginStart" => on.part("marginStart").or_else(zero),
            "rightMargin" | "marginEnd" => on.part("marginEnd").or_else(zero),
            "topMargin" | "bottomMargin" => on.part(name).or_else(zero),
            "weight" => on.part(name).or(Some(Val::Float(0.0))),
            "gravity" => on.part(name).or(Some(Val::Int(-1))),
            _ => on.part(name),
        }
    }

    pub(crate) fn params_set(&self, on: &Val, name: &str, value: Val) {
        let name = match name {
            "leftMargin" => "marginStart",
            "rightMargin" => "marginEnd",
            other => other,
        };
        if let Val::Thing(thing) = on {
            set_part(thing, name, value);
        }
    }

    pub(crate) fn params_method(&self, on: &Val, name: &str, args: &Args) -> Option<Val> {
        match name {
            "setMargins" | "setMarginsRelative" => {
                for (at, side) in ["marginStart", "topMargin", "marginEnd", "bottomMargin"]
                    .iter()
                    .enumerate()
                {
                    self.params_set(on, side, args.at(at));
                }
            }
            "updateMargins" | "updateMarginsRelative" => {
                let given = args.named(if name == "updateMargins" {
                    "left top right bottom"
                } else {
                    "start top end bottom"
                });
                for (from, to) in [
                    ("left", "marginStart"),
                    ("start", "marginStart"),
                    ("top", "topMargin"),
                    ("right", "marginEnd"),
                    ("end", "marginEnd"),
                    ("bottom", "bottomMargin"),
                ] {
                    if let Some(value) = given.get(from) {
                        self.params_set(on, to, value.clone());
                    }
                }
            }
            "addRule" => self.params_set(
                on,
                args.first().word(),
                args.values().get(1).cloned().unwrap_or(Val::Bool(true)),
            ),
            "setMarginStart" => self.params_set(on, "marginStart", args.first()),
            "setMarginEnd" => self.params_set(on, "marginEnd", args.first()),
            _ => return None,
        }
        Some(Val::Unit)
    }

    /// `R.color.name` as a number, as the code of an app wants it.
    pub(super) fn int_color(&mut self, what: &Val) -> Val {
        let color = drawable::color_in(self, what);
        color.map_or(Val::Int(0), |color| Val::Int(color.argb()))
    }

    /// Any text as words.
    pub(super) fn words_of(&mut self, text: &Val) -> String {
        match text {
            Val::Lib(path) if path.contains("string.") => {
                let found = self.resource("getString", &Args::of(vec![text.clone()]));
                found
                    .map(|text| text.shown().to_string())
                    .unwrap_or_default()
            }
            Val::Thing(_) => text
                .part("text")
                .map(|text| text.shown().to_string())
                .unwrap_or_default(),
            Val::Null | Val::Unknown(_) => String::new(),
            other => self.written(other).to_string(),
        }
    }
}
