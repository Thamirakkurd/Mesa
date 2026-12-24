//! Pages as a list the app keeps itself: `NavDisplay(backStack) { entry<Home> { … } }`.

use std::rc::Rc;

use super::super::modifier::Mod;
use super::super::run::{Leave, Ran, Run};
use super::super::value::{changed, Args, Val};
use super::layout::mods_of;
use super::number_of;
use super::ui::Ui;

/// All that a list of pages holds.
fn all(of: &Val) -> Vec<Val> {
    of.items().unwrap_or_default()
}

fn entry(key: Val, content: Val, metadata: Val) -> Val {
    let fields = vec![
        ("contentKey", key.clone()),
        ("given", key),
        ("content", content),
        ("metadata", metadata),
    ];
    Val::thing("NavEntry", fields)
}

impl Run {
    /// The functions that need no place on the screen.
    pub(super) fn entry_call(&mut self, name: &str, args: &Args) -> Result<Option<Val>, Leave> {
        Ok(Some(match name {
            "entryProvider" => {
                let provider = Val::thing(
                    "EntryProviderScope",
                    vec![("entries", Val::list(Vec::new()))],
                );
                self.call_on(&args.last(), Some(provider.clone()), Args::default())?;
                provider
            }
            "NavEntry" => {
                let given = args.named("key contentKey metadata content");
                entry(given.val("key"), args.last(), given.val("metadata"))
            }
            "rememberDecoratedNavEntries" => {
                let given = args.named("backStack entryDecorators entryProvider");
                let mut entries = Vec::new();
                for key in all(&given.val("backStack")) {
                    entries.push(self.entry_of(&given.val("entryProvider"), key)?);
                }
                // What is given can also be entries already.
                if given.get("entryProvider").is_none() {
                    entries = all(&args.first());
                }
                Val::list(entries)
            }
            "rememberSceneState" => {
                let entries = all(&args.named("entries sceneStrategies").val("entries"));
                let before = entries.len().saturating_sub(1);
                let scene = |entries: &[Val], before: &[Val]| {
                    let key = entries.last().and_then(|one| one.part("contentKey"));
                    let fields = vec![
                        ("key", key.unwrap_or(Val::Null)),
                        ("entries", Val::list(entries.to_vec())),
                        ("previousEntries", Val::list(before.to_vec())),
                    ];
                    Val::thing("Scene", fields)
                };
                let earlier = (0..before).map(|at| scene(&entries[at..=at], &entries[..at]));
                let fields = vec![
                    (
                        "currentScene",
                        scene(&entries[before..], &entries[..before]),
                    ),
                    ("previousScenes", Val::list(earlier.collect())),
                    ("entries", Val::list(entries.clone())),
                ];
                Val::thing("SceneState", fields)
            }
            _ => return Ok(None),
        }))
    }

    /// `entry<Home> { … }` among the pages.
    pub(super) fn entry_method(&mut self, on: &Val, name: &str, args: &Args) -> Option<Val> {
        if !matches!(name, "entry" | "addEntryProvider") {
            return None;
        }
        let given = args.named("key contentKey metadata content");
        let of = match args.types.first() {
            Some(ty) if given.get("key").is_none_or(Val::is_function) => Val::Text(ty.name.clone()),
            _ => given.val("key"),
        };
        let fields = vec![
            ("of", of),
            ("content", args.last()),
            ("metadata", given.val("metadata")),
        ];
        if let Some(Val::List(entries)) = on.part("entries") {
            entries.borrow_mut().push(Val::thing("Entry", fields));
        }
        Some(Val::Unit)
    }

    /// The page for a key.
    pub(crate) fn entry_of(&mut self, provider: &Val, key: Val) -> Ran {
        let Some(entries) = provider.part("entries") else {
            return self.call(provider, Args::of(vec![key]));
        };
        for one in all(&entries) {
            let is_it = match one.part("of") {
                Some(Val::Text(name)) => match &key {
                    Val::Object(object) => {
                        let line = self.line_of(&object.class);
                        line.iter().any(|class| class.name == name)
                    }
                    other => other.shown() == *name,
                },
                Some(of) => of.same(&key),
                None => false,
            };
            if is_it {
                let part = |name| one.part(name).unwrap_or(Val::Null);
                return Ok(entry(key, part("content"), part("metadata")));
            }
        }
        self.miss(&format!("page {}", key.shown()));
        Ok(entry(key, Val::Null, Val::Null))
    }

    /// `NavDisplay(…)`: the last page of the list, or the ones that the app puts together.
    pub(super) fn nav_display(&mut self, args: &Args) -> Ran {
        let given = args.named(
            "backStack modifier contentAlignment onBack entryDecorators sceneStrategy \
             sharedTransitionScope sizeTransform transitionSpec popTransitionSpec \
             predictivePopTransitionSpec entryProvider entries sceneState",
        );
        let stack = given.val("backStack");
        let entries = given.get("entries").or(match &stack {
            Val::Thing(_) => Some(&stack),
            _ => given.get("sceneState"),
        });
        let entries = match entries {
            Some(state @ Val::Thing(_)) => all(&state.part("entries").unwrap_or(Val::Null)),
            Some(entries) => all(entries),
            None => {
                let last = all(&stack).pop();
                let before = all(&stack).len().saturating_sub(1);
                let mut entries = vec![Val::Null; before];
                if let Some(key) = last {
                    entries.push(self.entry_of(&given.val("entryProvider"), key)?);
                }
                entries
            }
        };
        let mut mods = mods_of(&given);
        if let Some(now) = entries.last() {
            mods.insert(0, Mod::Appears);
            let key = now.part("given").unwrap_or(Val::Null);
            let content = now.part("content").unwrap_or(Val::Null);
            let children = self.group(number_of(key.shown()), |run| {
                run.inside(&mods, &content, None, vec![key.clone()])
            })?;
            self.show(Ui::stack(mods.clone(), children), args);
        }
        if entries.len() > 1 {
            let remove =
                || Val::Reference(Rc::new((Some(stack.clone()), "removeLastOrNull".into())));
            let back = given.get("onBack").cloned().unwrap_or_else(remove);
            self.ui.back.insert(0, back);
        }
        Ok(Val::Unit)
    }

    /// A list and what belongs to one of it: on a phone there is only one of both.
    pub(super) fn panes(&mut self, name: &str, args: &Args) -> Ran {
        let (first, second) = if name.contains("Supporting") {
            ("mainPane", "supportingPane")
        } else {
            ("listPane", "detailPane")
        };
        let given = args.named(match (name.starts_with("Navigable"), first) {
            (true, "mainPane") => "navigator mainPane supportingPane modifier extraPane",
            (true, _) => "navigator listPane detailPane modifier extraPane",
            (_, "mainPane") => "directive value mainPane supportingPane modifier extraPane",
            _ => "directive value listPane detailPane modifier extraPane",
        });
        let navigator = ["navigator", "value", "directive"].iter().find_map(|part| {
            given
                .get(part)
                .filter(|value| value.is_thing("PaneNavigator"))
                .cloned()
        });
        let now = navigator
            .as_ref()
            .and_then(|on| all(&on.part("stack")?).pop());
        let role = now.and_then(|now| now.part("pane")).unwrap_or(Val::Null);
        let shown = match role.word() {
            "Detail" | "Supporting" | "Secondary" => second,
            "Extra" | "Tertiary" => "extraPane",
            _ => first,
        };
        let mods = mods_of(&given);
        let this = Val::thing("ThreePaneScaffoldPaneScope", Vec::new());
        let children = self.group(number_of(shown), |run| {
            run.inside(&mods, &given.val(shown), Some(this), Vec::new())
        })?;
        self.show(Ui::stack(mods, children), args);
        if let (Some(navigator), true) = (navigator, shown != first) {
            let back = Val::Reference(Rc::new((Some(navigator), "navigateBack".into())));
            self.ui.back.insert(0, back);
        }
        Ok(Val::Unit)
    }
}

/// `navigator.navigateTo(ListDetailPaneScaffoldRole.Detail, id)`
pub fn pane_method(on: &Val, name: &str, args: &Args) -> Option<Val> {
    let Some(Val::List(stack)) = on.part("stack") else {
        return None;
    };
    Some(match name {
        "navigateTo" => {
            let given = args.named("pane contentKey content");
            let key = given.get("contentKey").or(given.get("content")).cloned();
            let key = key.unwrap_or(Val::Null);
            let fields = vec![
                ("pane", given.val("pane")),
                ("contentKey", key.clone()),
                ("content", key),
            ];
            changed();
            stack
                .borrow_mut()
                .push(Val::thing("PaneDestination", fields));
            Val::Unit
        }
        "navigateBack" => {
            changed();
            Val::Bool(stack.borrow_mut().pop().is_some())
        }
        "canNavigateBack" => Val::Bool(!stack.borrow().is_empty()),
        _ => return None,
    })
}

pub fn pane_member(on: &Val, name: &str) -> Option<Val> {
    Some(match name {
        "currentDestination" => all(&on.part("stack")?).pop().unwrap_or(Val::Null),
        "scaffoldValue" | "scaffoldDirective" | "scaffoldState" => on.clone(),
        _ => return None,
    })
}
