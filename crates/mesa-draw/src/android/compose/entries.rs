//! Pages as a list the app keeps itself: `NavDisplay(backStack) { entry<Home> { … } }`.

use std::rc::Rc;

use super::super::modifier::Mod;
use super::super::run::{Leave, Ran, Run};
use super::super::value::{Args, Val};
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
                let provider =
                    Val::thing("EntryProviderScope", vec![("entries", Val::list(Vec::new()))]);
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
                    ("currentScene", scene(&entries[before..], &entries[..before])),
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
             predictivePopTransitionSpec entryProvider",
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
            let remove = || Val::Reference(Rc::new((Some(stack.clone()), "removeLastOrNull".into())));
            let back = given.get("onBack").cloned().unwrap_or_else(remove);
            self.ui.back.insert(0, back);
        }
        Ok(Val::Unit)
    }
}
