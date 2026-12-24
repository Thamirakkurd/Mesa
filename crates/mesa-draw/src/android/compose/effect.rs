//! The functions of Compose that show nothing: remembering, effects, states, animations.

use std::rc::Rc;

use super::super::modifier::Mod;
use super::super::run::{set_part, Leave, Ran, Run};
use super::super::scope::Scope;
use super::super::value::{changed, Args, Val};
use super::navigate::nav_member;
use super::number_of;
use super::ui::Ui;

impl Run {
    /// `name(…)`, if it is a function of Compose.
    pub(crate) fn compose_call(
        &mut self,
        name: &str,
        args: &Args,
        scope: &Rc<Scope>,
    ) -> Result<Option<Val>, Leave> {
        let first = args.first();
        let work = args.last();
        let keys = || {
            let mut keys = args.values();
            keys.pop();
            keys
        };
        // A thing with a state, which is the same one in every drawing.
        let known = match name {
            "remember" | "rememberSaveable" | "rememberSerializable" | "retain" => {
                let mut keys = Vec::new();
                for (name, value) in &args.all[..args.len().saturating_sub(1)] {
                    let skipped = [
                        "saver",
                        "stateSaver",
                        "key",
                        "serializer",
                        "stateSerializer",
                        "configuration",
                    ];
                    if !name.as_deref().is_some_and(|name| skipped.contains(&name)) {
                        keys.push(value.clone());
                    }
                }
                let want = self.take_want();
                self.remember("remember", &keys, |run| {
                    run.set_want(want);
                    run.call(&work, Args::default())
                })?
            }
            "rememberUpdatedState" => {
                let state = self.remember("updated", &[], |_| Ok(Val::state(Val::Null)))?;
                self.set_value(&state, first);
                state
            }
            "rememberCoroutineScope" => self.remember("scope", &[], |run| {
                let owner = Val::Int(run.next_number() as i64);
                Ok(Val::thing("CoroutineScope", vec![("owner", owner)]))
            })?,
            "LaunchedEffect" => {
                self.effect(
                    &keys(),
                    work,
                    Some(Val::thing("CoroutineScope", Vec::new())),
                );
                Val::Unit
            }
            "DisposableEffect"
            | "LifecycleEventEffect"
            | "LifecycleResumeEffect"
            | "LifecycleStartEffect" => {
                self.effect(
                    &keys(),
                    work,
                    Some(Val::thing("DisposableEffectScope", Vec::new())),
                );
                Val::Unit
            }
            "onDispose" | "onPauseOrDispose" => Val::Unit,
            "SideEffect" => {
                self.put_off(work, None);
                Val::Unit
            }
            "produceState" => {
                let state = self.remember("produce", &[], |_| {
                    Ok(Val::state(args.named("initialValue").val("initialValue")))
                })?;
                let mut keys = keys();
                if !keys.is_empty() {
                    keys.remove(0);
                }
                self.effect(&keys, work, Some(state.clone()));
                state
            }
            "key" => {
                let content = work;
                let mut name = String::from("key");
                for key in keys() {
                    name.push_str(&self.written(&key));
                }
                return self
                    .group(number_of(name), |run| run.call(&content, Args::default()))
                    .map(Some);
            }
            "CompositionLocalProvider" => {
                let mut values = Vec::new();
                for (_, value) in &args.all[..args.len().saturating_sub(1)] {
                    let all = value.items().unwrap_or_else(|| vec![value.clone()]);
                    for value in all {
                        if let (Some(key), Some(value)) = (value.part("key"), value.part("value")) {
                            values.push((local_name(&key), value));
                        }
                    }
                }
                let is_direction = |(name, _): &&(Rc<str>, Val)| **name == *"LocalLayoutDirection";
                let turned = values
                    .iter()
                    .find(is_direction)
                    .map(|(_, to)| to.word() == "Rtl");
                let first = self.ui.out.last().map_or(0, Vec::len);
                let done = self.with_locals(values, |run| run.call(&work, Args::default()));
                if let (Some(turned), Some(out)) = (turned, self.ui.out.last_mut()) {
                    for ui in out.iter_mut().skip(first) {
                        ui.mods.insert(0, Mod::Direction(turned));
                    }
                }
                return done.map(Some);
            }
            "compositionLocalOf"
            | "staticCompositionLocalOf"
            | "compositionLocalWithComputedDefaultOf" => {
                let number = Val::Int(self.next_number() as i64);
                Val::thing("Local", vec![("number", number), ("first", work)])
            }
            "setContent" => {
                self.ui.root = Some(work);
                Val::Unit
            }
            "BackHandler" | "PredictiveBackHandler" => {
                if args.named("enabled onBack").is("enabled", true) {
                    self.ui.back.push(work);
                }
                Val::Unit
            }
            "isSystemInDarkTheme" => Val::Bool(self.dark),
            "stringResource"
            | "pluralStringResource"
            | "stringArrayResource"
            | "colorResource"
            | "dimensionResource"
            | "integerResource"
            | "booleanResource"
            | "getString"
            | "getColor" => self.resource(name, args).unwrap_or_else(|| Val::text("")),
            "viewModel" | "hiltViewModel" | "koinViewModel" | "getViewModel" | "viewModels"
            | "activityViewModels" | "koinInject" | "inject" | "get" | "koinNavViewModel"
            | "mavericksViewModel" | "injectLazy" => {
                let ty = args.types.first().cloned().or_else(|| self.take_want());
                let class = ty
                    .as_ref()
                    .and_then(|ty| self.program.class(&ty.name, args.file));
                let class = class.cloned();
                let given = args.named("viewModelStoreOwner key factory");
                let key = given.val("key");
                if args.trailing && !matches!(name, "viewModels" | "activityViewModels") {
                    // The app says itself how to make it. Hilt helps it with a factory.
                    let mut with = Args::default();
                    if let (Some(class), "hiltViewModel") = (class, name) {
                        let of = vec![("of", Val::Class(class))];
                        with = Args::of(vec![Val::thing("ModelMaker", of)]);
                    }
                    return self
                        .remember("model", &[key], |run| run.call(&work, with))
                        .map(Some);
                }
                let maker = given.get("factory").cloned().filter(|maker| match maker {
                    Val::Object(object) => self.function_of(object, "create", 1).is_some(),
                    maker => maker.is_thing("ModelMaker"),
                });
                if let (Some(maker), Some(class)) = (maker, class) {
                    let with = Args::of(vec![Val::Class(class)]);
                    return self
                        .remember("model", &[key], |run| {
                            run.method(&maker, "create", with, &Scope::new(0, None))
                        })
                        .map(Some);
                }
                match ty {
                    Some(ty) => self.instance_of(&ty.name, args.file),
                    None => return Ok(None),
                }
            }
            "viewModelFactory" => {
                let maker = Val::thing("ModelMaker", vec![("make", Val::list(Vec::new()))]);
                self.call_on(&work, Some(maker.clone()), Args::default())?;
                maker
            }
            "MutableInteractionSource" => Val::thing("InteractionSource", Vec::new()),
            "FocusRequester" => Val::thing("FocusRequester", Vec::new()),
            _ => match self.animation(name, args)? {
                Some(value) => value,
                None => match self.kept_state(name, args)? {
                    Some(value) => value,
                    None => return self.compose_part(name, args, scope),
                },
            },
        };
        Ok(Some(known))
    }

    fn animation(&mut self, name: &str, args: &Args) -> Result<Option<Val>, Leave> {
        if name.starts_with("animate") && name.ends_with("AsState") {
            // It is there at once. The page itself moves to it.
            self.moves_now();
            let target = args.named("targetValue animationSpec visibilityThreshold label");
            return Ok(Some(Val::state(target.val("targetValue"))));
        }
        Ok(Some(match name {
            "updateTransition" | "rememberTransition" => {
                self.moves_now();
                let target = args.named("targetState label").val("targetState");
                Val::thing(
                    "Transition",
                    vec![("targetState", target.clone()), ("currentState", target)],
                )
            }
            // It has got where it wants to be at once.
            "MutableTransitionState" | "SeekableTransitionState" => {
                Val::thing(name, vec![("targetState", args.first())])
            }
            "rememberInfiniteTransition" => Val::thing("InfiniteTransition", Vec::new()),
            "Animatable" => {
                self.moves_now();
                let value = args.named("initialValue typeConverter").val("initialValue");
                Val::thing(
                    "Animatable",
                    vec![("value", value.clone()), ("targetValue", value)],
                )
            }
            _ => return Ok(None),
        }))
    }

    /// `rememberPagerState(…)` and its likes.
    fn kept_state(&mut self, name: &str, args: &Args) -> Result<Option<Val>, Leave> {
        let value = match name {
            "rememberCarouselState" => {
                let given = args.named("initialItem itemCount");
                let count = given
                    .get("itemCount")
                    .cloned()
                    .unwrap_or_else(|| args.last());
                Val::thing("CarouselState", vec![("itemCount", count)])
            }
            "rememberPagerState" => {
                let given = args.named("initialPage initialPageOffsetFraction pageCount");
                let first = given.get("initialPage").cloned().unwrap_or(Val::Int(0));
                let state = self.remember("pager", &[], |_| {
                    Ok(Val::thing(
                        "PagerState",
                        vec![
                            ("currentPage", first),
                            ("currentPageOffsetFraction", Val::Float(0.0)),
                        ],
                    ))
                })?;
                // The count can be another one each time.
                if let Val::Thing(thing) = &state {
                    let count = given.val("pageCount");
                    let count = if count.is_function() {
                        self.call(&count, Args::default())?
                    } else {
                        count
                    };
                    set_part(thing, "pageCount", count);
                }
                state
            }
            "rememberLazyListState"
            | "rememberLazyGridState"
            | "rememberScrollState"
            | "rememberLazyStaggeredGridState"
            | "LazyListState"
            | "ScrollState"
            | "rememberTopAppBarState" => {
                let make = |_: &mut Self| {
                    Ok(Val::thing(
                        "ScrollState",
                        vec![
                            ("value", Val::Int(0)),
                            ("maxValue", Val::Int(1000)),
                            ("firstVisibleItemIndex", Val::Int(0)),
                            ("firstVisibleItemScrollOffset", Val::Int(0)),
                            ("collapsedFraction", Val::Float(0.0)),
                            ("heightOffset", Val::Float(0.0)),
                            ("contentOffset", Val::Float(0.0)),
                        ],
                    ))
                };
                self.remember(name, &[], make)?
            }
            "rememberDrawerState" | "DrawerState" => {
                let first = args.first().word() == "Open";
                self.remember("drawer", &[], |_| {
                    Ok(Val::thing("DrawerState", vec![("open", Val::Bool(first))]))
                })?
            }
            "rememberModalBottomSheetState"
            | "rememberStandardBottomSheetState"
            | "rememberBottomSheetScaffoldState"
            | "rememberBottomSheetState" => self.remember("sheet", &[], |_| {
                let snackbars = Val::thing("SnackbarHostState", Vec::new());
                Ok(Val::thing(
                    "SheetState",
                    vec![("open", Val::Bool(false)), ("snackbarHostState", snackbars)],
                ))
            })?,
            "rememberScaffoldState" => self.remember("scaffold", &[], |_| {
                let drawer = Val::thing("DrawerState", vec![("open", Val::Bool(false))]);
                let snackbars = Val::thing("SnackbarHostState", Vec::new());
                Ok(Val::thing(
                    "ScaffoldState",
                    vec![("drawerState", drawer), ("snackbarHostState", snackbars)],
                ))
            })?,
            "SnackbarHostState" => Val::thing("SnackbarHostState", Vec::new()),
            "rememberTextFieldState" | "TextFieldState" => {
                let first = args
                    .named("initialText")
                    .text("initialText")
                    .unwrap_or_default();
                let make = |_: &mut Self| {
                    Ok(Val::thing(
                        "TextFieldState",
                        vec![("text", Val::text(first))],
                    ))
                };
                if self.ui.drawing {
                    self.remember("field", &[], make)?
                } else {
                    make(self)?
                }
            }
            "rememberDecoratedNavEntries" | "rememberSceneState" => {
                return self.entry_call(name, args);
            }
            "rememberSearchBarState" | "rememberContainedSearchBarState" => {
                self.remember("search", &[], |_| {
                    let now = Val::Lib("SearchBarValue.Collapsed".into());
                    let fields = vec![("currentValue", now)];
                    Ok(Val::thing("SearchBarState", fields))
                })?
            }
            _ if name.starts_with("remember") && name.ends_with("PaneScaffoldNavigator") => self
                .remember("panes", &[], |_| {
                    let stack = vec![("stack", Val::list(Vec::new()))];
                    Ok(Val::thing("PaneNavigator", stack))
                })?,
            "rememberNavBackStack" => {
                let keys = args.values();
                self.remember("back stack", &[], |_| Ok(Val::list(keys)))?
            }
            "rememberNavController" | "rememberNavHostController" => {
                self.remember("nav", &[], |_| {
                    Ok(Val::thing(
                        "NavController",
                        vec![("stack", Val::list(Vec::new())), ("routes", Val::Null)],
                    ))
                })?
            }
            _ if name.starts_with("remember") && !args.last().is_function() => {
                // Something of a library that is there and can be asked nothing.
                let kind = name.trim_start_matches("remember");
                self.remember(name, &[], |_| {
                    Ok(super::super::library::thing_of(kind, args))
                })?
            }
            _ => return Ok(None),
        };
        Ok(Some(value))
    }

    /// What such things can do.
    pub(crate) fn compose_method(
        &mut self,
        on: &Val,
        name: &str,
        args: &Args,
        scope: &Rc<Scope>,
    ) -> Result<Option<Val>, Leave> {
        if let Val::Modifier(before) = on {
            return self.modify(before, name, args, scope);
        }
        let Val::Thing(thing) = on else {
            return Ok(None);
        };
        let first = args.first();
        let kind = thing.kind.clone();
        Ok(Some(match (&*kind, name) {
            ("Local", "provides" | "providesDefault") => {
                Val::thing("Provided", vec![("key", on.clone()), ("value", first)])
            }
            ("PagerState", "animateScrollToPage" | "scrollToPage" | "requestScrollToPage") => {
                let count = on.part("pageCount").and_then(|n| n.int()).unwrap_or(1);
                let page = args.named("page").val("page").int().unwrap_or(0);
                set_part(
                    thing,
                    "currentPage",
                    Val::Int(page.clamp(0, (count - 1).max(0))),
                );
                Val::Unit
            }
            ("DrawerState" | "SheetState", "open" | "show" | "expand") => {
                set_part(thing, "open", Val::Bool(true));
                Val::Unit
            }
            ("DrawerState" | "SheetState", "close" | "hide" | "partialExpand") => {
                set_part(thing, "open", Val::Bool(false));
                Val::Unit
            }
            ("SnackbarHostState", "showSnackbar") => {
                let text = args.named("message actionLabel").val("message");
                let text = self.written(&text);
                if !matches!(&*text, "" | "null") {
                    changed();
                    self.ui.toast = Some((text, self.clock + 4000));
                }
                Val::Lib("SnackbarResult.Dismissed".into())
            }
            ("Animatable", "animateTo" | "snapTo" | "animateDecay") => {
                if name != "animateDecay" {
                    set_part(thing, "value", first.clone());
                    set_part(thing, "targetValue", first);
                }
                Val::Unit
            }
            ("Transition", _) if name.starts_with("animate") => {
                let target = on.part("targetState").unwrap_or(Val::Null);
                return self
                    .call(&args.last(), Args::of(vec![target]))
                    .map(|value| Some(Val::state(value)));
            }
            ("Transition", "AnimatedVisibility" | "AnimatedContent" | "Crossfade") => {
                let mut args = args.clone();
                let target = on.part("targetState").unwrap_or(Val::Null);
                args.all.insert(0, (Some("targetState".into()), target));
                return self.compose_part(name, &args, scope);
            }
            ("InfiniteTransition", _) if name.starts_with("animate") => {
                let given = args.named("initialValue targetValue animationSpec label");
                Val::state(given.val("initialValue"))
            }
            ("InteractionSource", _) if name.starts_with("collectIs") => {
                Val::state(Val::Bool(false))
            }
            ("Job", "cancel" | "cancelAndJoin") => {
                if let Some(number) = on.part("number").and_then(|n| n.int()) {
                    self.stop_work(number as u64);
                }
                Val::Unit
            }
            ("Deferred", "await" | "getCompleted") => {
                let work = on.part("work").unwrap_or(Val::Null);
                return self.call(&work, Args::default()).map(Some);
            }
            ("Thread", "start" | "run") => {
                self.put_off(on.part("work").unwrap_or(Val::Null), None);
                Val::Unit
            }
            ("Result", _) => return self.result_method(on, name, args),
            ("TextStyle" | "SpanStyle", "merge" | "plus") => self.merged(on, &first),
            ("TextStyle" | "SpanStyle", "toSpanStyle" | "toParagraphStyle" | "toTextStyle") => {
                on.clone()
            }
            ("Paddings", "add" | "union" | "exclude" | "only") => {
                super::super::library::edges_with(on, name, &first)
            }
            ("Paddings", "asPaddingValues") => on.clone(),
            ("Paddings", _) => return Ok(padding_method(on, name)),
            ("PaneNavigator", _) => return Ok(super::entries::pane_method(on, name, args)),
            ("ModelMaker", "initializer" | "addInitializer") => {
                if let Some(Val::List(all)) = on.part("make") {
                    let of = args.types.first().map_or("", |ty| &ty.name);
                    let pair = vec![Val::text(of), args.last()];
                    all.borrow_mut().push(Val::list(pair));
                }
                Val::Unit
            }
            // `initializer { PostModel(store) }`, or what Hilt makes with some values of the app.
            ("ModelMaker", _) => match (on.part("of"), on.part("make")) {
                (Some(Val::Class(class)), _) => self.instance_with(&class, args.values()),
                (_, Some(all)) => {
                    let all: Vec<Vec<Val>> = all
                        .items()
                        .unwrap_or_default()
                        .iter()
                        .filter_map(Val::items)
                        .collect();
                    let wanted = match &first {
                        Val::Class(class) => class.name.clone(),
                        _ => "".into(),
                    };
                    let one = all
                        .iter()
                        .find(|one| one[0].shown() == *wanted)
                        .or(all.first());
                    let Some(make) = one.map(|one| one[1].clone()) else {
                        return Ok(None);
                    };
                    return self
                        .call_on(&make, Some(on.clone()), Args::default())
                        .map(Some);
                }
                _ => return Ok(None),
            },
            ("SearchBarState", "animateToExpanded" | "animateToCollapsed" | "snapTo") => {
                let is_open = name == "animateToExpanded";
                let now = if is_open { "Expanded" } else { "Collapsed" };
                set_part(
                    thing,
                    "currentValue",
                    Val::Lib(format!("SearchBarValue.{now}").into()),
                );
                Val::Unit
            }
            ("Lazy list", _) => return self.lazy_method(on, name, args),
            _ => {
                if let Some(value) = self.nav_method(on, name, args)? {
                    return Ok(Some(value));
                }
                if let Some(value) = self.paint_method(on, name, args)? {
                    return Ok(Some(value));
                }
                return self.words_method(on, name, args);
            }
        }))
    }

    /// `runCatching { … }.onSuccess { … }`
    fn result_method(&mut self, on: &Val, name: &str, args: &Args) -> Result<Option<Val>, Leave> {
        let work = args.last();
        let (value, error) = (on.part("value"), on.part("error"));
        Ok(Some(match (name, value, error) {
            ("getOrNull", value, _) => value.unwrap_or(Val::Null),
            ("exceptionOrNull", _, error) => error.unwrap_or(Val::Null),
            ("getOrDefault", value, _) => value.unwrap_or(work),
            ("getOrElse", None, Some(error)) => {
                return self.call(&work, Args::of(vec![error])).map(Some)
            }
            ("getOrThrow", None, Some(error)) => return Err(Leave::Throw(error)),
            ("getOrElse" | "getOrThrow", value, _) => value.unwrap_or(Val::Null),
            ("onSuccess", Some(value), _) => {
                self.call(&work, Args::of(vec![value]))?;
                on.clone()
            }
            ("onFailure", _, Some(error)) => {
                self.call(&work, Args::of(vec![error]))?;
                on.clone()
            }
            ("fold", value, error) => {
                let given = args.named("onSuccess onFailure");
                let (work, value) = match (value, error) {
                    (Some(value), _) => (given.val("onSuccess"), value),
                    (_, error) => (given.val("onFailure"), error.unwrap_or(Val::Null)),
                };
                return self.call(&work, Args::of(vec![value])).map(Some);
            }
            ("map", Some(value), _) => {
                let value = self.call(&work, Args::of(vec![value]))?;
                Val::thing("Result", vec![("value", value)])
            }
            ("map" | "onSuccess" | "onFailure", ..) => on.clone(),
            _ => return Ok(None),
        }))
    }

    pub(crate) fn compose_member(&mut self, on: &Val, name: &str) -> Result<Option<Val>, Leave> {
        let Val::Thing(thing) = on else {
            return Ok(None);
        };
        let is_open = || on.part("open").unwrap_or(Val::Bool(false));
        Ok(Some(match (&*thing.kind, name) {
            ("Local", "current") => {
                let key = local_name(on);
                if let Some(value) = self.ui.locals.get(&key).and_then(|all| all.last()) {
                    return Ok(Some(value.clone()));
                }
                // The value it has where nobody provides one stays the same.
                if let Some(value) = on.part("made") {
                    return Ok(Some(value));
                }
                let first = on.part("first").unwrap_or(Val::Null);
                let value = self.call(&first, Args::default())?;
                set_part(thing, "made", value.clone());
                value
            }
            ("PaneNavigator", _) => return Ok(super::entries::pane_member(on, name)),
            ("AnimatedContentScope" | "AnimatedVisibilityScope", "transition") => {
                let here = Val::Lib("EnterExitState.Visible".into());
                let fields = vec![("targetState", here.clone()), ("currentState", here)];
                Val::thing("Transition", fields)
            }
            ("NavEntry", "lifecycle") => Val::Lib("NavEntry.lifecycle".into()),
            ("MutableTransitionState" | "SeekableTransitionState", "currentState") => {
                on.part("targetState").unwrap_or(Val::Null)
            }
            ("MutableTransitionState", "isIdle") => Val::Bool(true),
            ("PagerState", "targetPage" | "settledPage") => {
                on.part("currentPage").unwrap_or(Val::Int(0))
            }
            ("DrawerState" | "SheetState", "isOpen" | "isVisible") => is_open(),
            ("DrawerState" | "SheetState", "isClosed") => Val::Bool(!is_open().is_true()),
            ("DrawerState" | "SheetState", "currentValue" | "targetValue") => {
                let value = if is_open().is_true() {
                    "Open"
                } else {
                    "Closed"
                };
                Val::Lib(format!("DrawerValue.{value}").into())
            }
            ("SheetState", "bottomSheetState") => on.clone(),
            ("ScrollState" | "PagerState", "layoutInfo") => Val::thing(
                "LayoutInfo",
                vec![
                    ("visibleItemsInfo", Val::list(Vec::new())),
                    ("totalItemsCount", Val::Int(0)),
                    ("viewportEndOffset", Val::Int(0)),
                    ("viewportStartOffset", Val::Int(0)),
                ],
            ),
            ("ScrollState" | "PagerState", "canScrollForward") => Val::Bool(true),
            ("ScrollState" | "PagerState", "interactionSource") => {
                Val::thing("InteractionSource", Vec::new())
            }
            ("Job", "isActive") => {
                let number = on.part("number").and_then(|n| n.int()).unwrap_or(0) as u64;
                Val::Bool(self.later.iter().any(|work| work.number == number))
            }
            ("CoroutineScope", "isActive") => Val::Bool(true),
            ("Result", "isSuccess") => Val::Bool(on.part("error").is_none()),
            ("Result", "isFailure") => Val::Bool(on.part("error").is_some()),
            ("Size" | "DpSize" | "IntSize", "minDimension" | "maxDimension") => {
                let part = |name: &str| on.part(name).and_then(|n| n.float()).unwrap_or(0.0);
                let (w, h) = (part("width"), part("height"));
                Val::Float(if name.starts_with("min") {
                    w.min(h)
                } else {
                    w.max(h)
                })
            }
            ("Size" | "Rect", "center") | ("DrawScope", "center") => {
                let of = on.part("size").unwrap_or_else(|| on.clone());
                let part = |name: &str| of.part(name).and_then(|n| n.float()).unwrap_or(0.0);
                let left = part("left");
                let top = part("top");
                let (w, h) = if of.is_thing("Rect") {
                    (part("right") - left, part("bottom") - top)
                } else {
                    (part("width"), part("height"))
                };
                offset(left + w / 2.0, top + h / 2.0)
            }
            ("Rect", "width" | "height" | "size") => {
                let part = |name: &str| on.part(name).and_then(|n| n.float()).unwrap_or(0.0);
                let (w, h) = (part("right") - part("left"), part("bottom") - part("top"));
                match name {
                    "width" => Val::Float(w),
                    "height" => Val::Float(h),
                    _ => size(w, h),
                }
            }
            ("DrawScope", "drawContext" | "canvas") => on.clone(),
            ("TextStyle" | "SpanStyle", "fontSize" | "lineHeight" | "letterSpacing") => {
                Val::Sp(f64::NAN)
            }
            ("TextStyle" | "SpanStyle", "color") => Val::Color(super::super::color::Color::NONE),
            ("Annotated", "length") => {
                let text = on.part("text").map(|text| text.shown()).unwrap_or_default();
                Val::Int(text.chars().count() as i64)
            }
            _ => return Ok(nav_member(on, name)),
        }))
    }

    /// Something for the app to show when it is asked for a part of the screen.
    pub(super) fn drawn(&mut self, ui: Ui, args: &Args) -> Ran {
        self.show(ui, args);
        Ok(Val::Unit)
    }
}

/// The name under which the value of a local is kept.
fn local_name(key: &Val) -> crate::kotlin::ast::Name {
    match key {
        Val::Lib(name) => name.clone(),
        _ => {
            let number = key.part("number").and_then(|n| n.int()).unwrap_or(0);
            format!("local {number}").into()
        }
    }
}

pub(super) fn offset(x: f64, y: f64) -> Val {
    Val::thing("Offset", vec![("x", Val::Float(x)), ("y", Val::Float(y))])
}

pub(super) fn size(w: f64, h: f64) -> Val {
    Val::thing(
        "Size",
        vec![("width", Val::Float(w)), ("height", Val::Float(h))],
    )
}

fn padding_method(on: &Val, name: &str) -> Option<Val> {
    let part = |name: &str| on.part(name).unwrap_or(Val::Dp(0.0));
    Some(match name {
        "calculateTopPadding" => part("top"),
        "calculateBottomPadding" => part("bottom"),
        "calculateStartPadding" | "calculateLeftPadding" => part("start"),
        "calculateEndPadding" | "calculateRightPadding" => part("end"),
        _ => return None,
    })
}
