//! Pages with names: `NavHost`, `composable("home") { … }`, `navigate("home")`.

use std::rc::Rc;

use super::super::modifier::Mod;
use super::super::run::{set_part, Leave, Run};
use super::super::scope::Scope;
use super::super::value::{Args, Val};
use super::layout::mods_of;
use super::number_of;
use super::ui::Ui;

/// The name of a page: `"home"`, `Home`, or the class of what is given to it.
fn route_of(value: &Val) -> String {
    match value {
        Val::Object(object) => object.class.name.to_string(),
        Val::Class(class) => class.name.to_string(),
        other => other.shown(),
    }
}

/// What `details/5?tab=1` gives to `details/{id}?tab={tab}`. `None`: it is another page.
fn matched(pattern: &str, route: &str) -> Option<Vec<(Val, Val)>> {
    let (path, asked) = pattern.split_once('?').unwrap_or((pattern, ""));
    let (real, given) = route.split_once('?').unwrap_or((route, ""));
    let (names, words): (Vec<&str>, Vec<&str>) =
        (path.split('/').collect(), real.split('/').collect());
    if names.len() != words.len() {
        return None;
    }
    let mut found = Vec::new();
    for (name, word) in names.iter().zip(&words) {
        match name
            .strip_prefix('{')
            .and_then(|name| name.strip_suffix('}'))
        {
            Some(name) => found.push((Val::text(name), Val::text(word))),
            None if name != word => return None,
            None => {}
        }
    }
    for pair in asked.split('&').filter(|pair| !pair.is_empty()) {
        let (key, name) = pair.split_once('=').unwrap_or((pair, pair));
        let name = name.trim_matches(['{', '}']);
        let value = given
            .split('&')
            .find_map(|pair| pair.strip_prefix(key)?.strip_prefix('='));
        found.push((Val::text(name), value.map_or(Val::Null, Val::text)));
    }
    Some(found)
}

fn entry_of(route: &Val) -> Val {
    Val::thing("NavEntry", vec![("given", route.clone())])
}

/// The page that is open now.
fn top(controller: &Val) -> Option<Val> {
    let stack = controller.part("stack")?.items()?;
    stack.last().cloned().or_else(|| controller.part("start"))
}

impl Run {
    pub(super) fn nav_call(
        &mut self,
        name: &str,
        args: &Args,
        _scope: &Rc<Scope>,
    ) -> Result<Option<Val>, Leave> {
        if !matches!(
            name,
            "NavHost" | "AnimatedNavHost" | "ModalBottomSheetLayout"
        ) {
            return Ok(None);
        }
        let given = args.named(
            "navController startDestination modifier contentAlignment route enterTransition \
             exitTransition popEnterTransition popExitTransition typeMap builder",
        );
        let controller = given.val("navController");
        let Val::Thing(thing) = &controller else {
            return Ok(None);
        };
        let start = entry_of(&given.val("startDestination"));
        if controller.part("start").is_none() {
            set_part(thing, "start", start.clone());
        }
        let graph = Val::thing("NavGraphBuilder", vec![("routes", Val::list(Vec::new()))]);
        self.call_on(&given.val("builder"), Some(graph.clone()), Args::default())?;
        let routes = graph
            .part("routes")
            .and_then(|all| all.items())
            .unwrap_or_default();
        let mut now = top(&controller).unwrap_or(start);
        let mut mods = mods_of(&given);
        let mut dialogs = Vec::new();
        // The name of a part of the graph means the page with which that part starts.
        for _ in 0..4 {
            let route = route_of(&now.part("given").unwrap_or(Val::Null));
            let found = routes.iter().find_map(|one| {
                let found = matched(&one.part("route")?.shown(), &route)?;
                Some((one.clone(), found))
            });
            let Some((found, words)) = found else {
                self.miss(&format!("page {route}"));
                break;
            };
            if let Some(first) = found.part("start") {
                now = entry_of(&first);
                continue;
            }
            if let Val::Thing(entry) = &now {
                set_part(entry, "arguments", Val::map(words));
                set_part(entry, "destination", found.clone());
            }
            if found.part("above").is_some_and(|above| above.is_true()) {
                // A dialog stands on top of the page before it.
                let stack = controller
                    .part("stack")
                    .and_then(|all| all.items())
                    .unwrap_or_default();
                dialogs.push((found, now));
                let before = stack
                    .len()
                    .checked_sub(2)
                    .and_then(|at| stack.get(at))
                    .cloned();
                now = before
                    .or_else(|| controller.part("start"))
                    .unwrap_or(Val::Null);
                continue;
            }
            mods.insert(0, Mod::Appears);
            let content = found.part("content").unwrap_or(Val::Null);
            let this = Val::thing("AnimatedContentScope", Vec::new());
            let children = self.group(number_of(route), |run| {
                run.inside(&mods, &content, Some(this), vec![now.clone()])
            })?;
            self.show(Ui::stack(mods.clone(), children), args);
            break;
        }
        for (found, entry) in dialogs {
            let content = found.part("content").unwrap_or(Val::Null);
            let children = self.inside(&[], &content, None, vec![entry])?;
            let back = Val::Reference(Rc::new((Some(controller.clone()), "popBackStack".into())));
            self.above("dialog", children, Some(back), None);
        }
        let stack = controller.part("stack").and_then(|all| all.items());
        if stack.is_some_and(|all| all.len() > 1) {
            let back = Val::Reference(Rc::new((Some(controller), "popBackStack".into())));
            self.ui.back.insert(0, back);
        }
        Ok(Some(Val::Unit))
    }

    pub(super) fn nav_method(
        &mut self,
        on: &Val,
        name: &str,
        args: &Args,
    ) -> Result<Option<Val>, Leave> {
        let Val::Thing(thing) = on else {
            return Ok(None);
        };
        Ok(Some(match (&*thing.kind, name) {
            ("EntryProviderScope", _) => return Ok(self.entry_method(on, name, args)),
            ("NavEntry", "Content") => {
                let given = Args::of(vec![on.part("given").unwrap_or(Val::Null)]);
                return self
                    .call(&on.part("content").unwrap_or(Val::Null), given)
                    .map(Some);
            }
            (
                "NavGraphBuilder",
                "composable" | "dialog" | "navigation" | "bottomSheet" | "animatedComposable",
            ) => {
                let typed = args.types.first().map(|ty| Val::Text(ty.name.clone()));
                let given = args.named(if name == "navigation" {
                    "startDestination route builder"
                } else {
                    "route arguments deepLinks enterTransition exitTransition content"
                });
                let route = typed
                    .or_else(|| given.get("route").cloned())
                    .unwrap_or(Val::Null);
                let mut fields = vec![("route", route)];
                if name == "navigation" {
                    fields.push(("start", given.val("startDestination")));
                    self.call_on(&args.last(), Some(on.clone()), Args::default())?;
                } else {
                    fields.push(("content", args.last()));
                    let above = matches!(name, "dialog" | "bottomSheet");
                    fields.push(("above", Val::Bool(above)));
                }
                if let Some(Val::List(all)) = on.part("routes") {
                    all.borrow_mut().push(Val::thing("NavDestination", fields));
                }
                Val::Unit
            }
            ("NavOptions", "popUpTo") => {
                let given = args.named("route popUpToBuilder");
                set_part(thing, "popUpTo", given.val("route"));
                let work = args.last();
                if work.is_function() {
                    self.call_on(&work, Some(on.clone()), Args::default())?;
                }
                Val::Unit
            }
            ("NavController", "navigate") => {
                let options = Val::thing(
                    "NavOptions",
                    vec![
                        ("popUpTo", Val::Null),
                        ("inclusive", Val::Bool(false)),
                        ("saveState", Val::Bool(false)),
                        ("launchSingleTop", Val::Bool(false)),
                        ("restoreState", Val::Bool(false)),
                    ],
                );
                let work = args.last();
                if work.is_function() {
                    self.call_on(&work, Some(options.clone()), Args::default())?;
                }
                let new = entry_of(&args.first());
                let Some(Val::List(stack)) = on.part("stack") else {
                    return Ok(Some(Val::Unit));
                };
                let mut stack = stack.borrow_mut();
                if stack.is_empty() {
                    stack.extend(on.part("start"));
                }
                let is = |value: &Val| {
                    options.part("launchSingleTop").is_some_and(|v| v.is_true()) && {
                        let now = value.part("given").unwrap_or(Val::Null);
                        route_of(&now) == route_of(&args.first())
                    }
                };
                if let Some(to) = options
                    .part("popUpTo")
                    .filter(|to| !matches!(to, Val::Null))
                {
                    let to = route_of(&to);
                    let place = stack
                        .iter()
                        .rposition(|one| route_of(&one.part("given").unwrap_or(Val::Null)) == to);
                    // `graph.findStartDestination().id` and `0` mean the first page.
                    let keep = options.part("inclusive").is_none_or(|all| !all.is_true());
                    stack.truncate(place.unwrap_or(0) + usize::from(keep));
                }
                if !stack.last().is_some_and(is) {
                    stack.push(new);
                }
                Val::Unit
            }
            ("NavController", "popBackStack" | "navigateUp") => {
                let Some(Val::List(stack)) = on.part("stack") else {
                    return Ok(Some(Val::Bool(false)));
                };
                let mut stack = stack.borrow_mut();
                let can = stack.len() > 1;
                if can {
                    let to = args.first();
                    if matches!(to, Val::Null | Val::Unit) {
                        stack.pop();
                    } else {
                        let to = route_of(&to);
                        let place = stack.iter().rposition(|one| {
                            route_of(&one.part("given").unwrap_or(Val::Null)) == to
                        });
                        let keep = usize::from(!args.at(1).is_true());
                        stack.truncate((place.unwrap_or(0) + keep).max(1));
                    }
                }
                Val::Bool(can)
            }
            ("NavController", "currentBackStackEntryAsState") => {
                let now = self.nav_member(on, "currentBackStackEntry")?;
                Val::state(now.unwrap_or(Val::Null))
            }
            ("NavEntry", "toRoute") => on.part("given").unwrap_or(Val::Null),
            ("NavDestination", "hasRoute") => {
                let wanted = match args.types.first() {
                    Some(ty) => ty.name.to_string(),
                    None => route_of(&args.first()),
                };
                Val::Bool(
                    on.part("route")
                        .is_some_and(|route| route.shown() == wanted),
                )
            }
            _ => return Ok(None),
        }))
    }

    pub(super) fn nav_member(&mut self, on: &Val, name: &str) -> Result<Option<Val>, Leave> {
        let Val::Thing(thing) = on else {
            return Ok(None);
        };
        Ok(Some(match (&*thing.kind, name) {
            ("NavController", "currentBackStackEntry") => {
                let Some(now) = top(on) else {
                    return Ok(Some(Val::Null));
                };
                if let (Val::Thing(entry), None) = (&now, now.part("destination")) {
                    let route = route_of(&now.part("given").unwrap_or(Val::Null));
                    let to = Val::thing("NavDestination", vec![("route", Val::text(route))]);
                    set_part(entry, "destination", to);
                }
                now
            }
            ("NavController", "currentDestination") => {
                let now = self
                    .nav_member(on, "currentBackStackEntry")?
                    .unwrap_or(Val::Null);
                now.part("destination").unwrap_or(Val::Null)
            }
            ("NavController", "previousBackStackEntry") => {
                let stack = on
                    .part("stack")
                    .and_then(|all| all.items())
                    .unwrap_or_default();
                let before = stack
                    .len()
                    .checked_sub(2)
                    .and_then(|at| stack.get(at))
                    .cloned();
                before.unwrap_or(Val::Null)
            }
            ("NavController", "graph") => on.clone(),
            ("NavController", "startDestinationId" | "startDestinationRoute" | "id") => {
                let start = on.part("start").and_then(|start| start.part("given"));
                start.unwrap_or(Val::Null)
            }
            ("NavEntry", "savedStateHandle") => on.part("arguments").unwrap_or(Val::Null),
            ("NavDestination", "hierarchy") => Val::list(vec![on.clone()]),
            ("NavDestination", "id") => on.part("route").unwrap_or(Val::Null),
            _ => return Ok(None),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_with_words_in_their_names() {
        let found = matched("item/{id}?tab={tab}", "item/5?tab=info").expect("the page");
        let shown: Vec<String> = found
            .iter()
            .map(|(name, value)| format!("{}={}", name.shown(), value.shown()))
            .collect();
        assert_eq!(shown, ["id=5", "tab=info"]);
        assert!(matched("home", "item/5").is_none());
        assert!(matched("item/{id}", "item/5").is_some());
    }
}
