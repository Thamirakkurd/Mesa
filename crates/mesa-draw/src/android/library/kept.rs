//! What an app writes down to have it again: `SharedPreferences` and `DataStore`. It is kept as
//! long as the drawing is open, so that a setting stays as it was tapped.

use super::super::run::{Leave, Run};
use super::super::value::{Args, Val};

impl Run {
    /// `context.getSharedPreferences("look", MODE_PRIVATE)`, `preferencesDataStore(name = "look")`
    pub(super) fn kept_call(&mut self, name: &str, args: &Args) -> Option<Val> {
        let named = |args: &Args| match args.named("name").get("name") {
            Some(Val::Text(text)) => text.to_string(),
            _ => String::new(),
        };
        Some(match name {
            "getSharedPreferences" | "getDefaultSharedPreferences" | "getPreferences" => {
                let key = named(args);
                let all = self.kept.entry(key).or_insert_with(|| Val::map(Vec::new()));
                Val::thing("Preferences", vec![("all", all.clone())])
            }
            "preferencesDataStore" => {
                let key = format!("store {}", named(args));
                let made = || Val::state(Val::map(Vec::new()));
                let data = self.kept.entry(key).or_insert_with(made);
                Val::thing("DataStore", vec![("data", data.clone())])
            }
            "emptyPreferences" | "mutablePreferencesOf" | "preferencesOf" => {
                let pairs = args.values().into_iter();
                Val::map(
                    pairs
                        .filter_map(|one| Some((one.part("first")?, one.part("second")?)))
                        .collect(),
                )
            }
            _ if name.ends_with("PreferencesKey") && args.len() == 1 => args.first(),
            _ => return None,
        })
    }

    /// What can be done with it.
    pub(super) fn kept_method(
        &mut self,
        on: &Val,
        name: &str,
        args: &Args,
    ) -> Result<Option<Val>, Leave> {
        if !["Preferences", "PreferencesEditor", "DataStore"]
            .iter()
            .any(|kind| on.is_thing(kind))
        {
            return Ok(None);
        }
        if on.is_thing("DataStore") {
            let (Some(Val::State(data)), "edit" | "updateData") = (on.part("data"), name) else {
                return Ok(None);
            };
            // Whoever follows it only sees that it changed if it is another map.
            let held = match data.held() {
                Val::Map(pairs) => pairs.borrow().clone(),
                _ => Vec::new(),
            };
            let next = Val::map(held);
            let given = self.call(&args.last(), Args::of(vec![next.clone()]))?;
            data.set(if name == "edit" { next.clone() } else { given });
            return Ok(Some(next));
        }
        let Some(all @ Val::Map(_)) = on.part("all") else {
            return Ok(None);
        };
        let mut ask = |name: &str, args: Vec<Val>| {
            let Val::Map(pairs) = &all else {
                return Ok(None);
            };
            self.map_method(&all, pairs, name, &Args::of(args))
        };
        if on.is_thing("Preferences") {
            return match name {
                "contains" => ask("containsKey", args.values()),
                "getAll" => Ok(Some(all.clone())),
                "edit" => {
                    let editor = Val::thing("PreferencesEditor", vec![("all", all.clone())]);
                    if args.last().is_function() {
                        self.call_on(
                            &args.last(),
                            Some(editor.clone()),
                            Args::of(vec![editor.clone()]),
                        )?;
                    }
                    Ok(Some(editor))
                }
                _ if name.starts_with("get") => match ask("get", vec![args.first()])? {
                    Some(Val::Null) | None => Ok(Some(args.at(1))),
                    held => Ok(held),
                },
                _ => Ok(Some(Val::Unit)),
            };
        }
        match name {
            "commit" => return Ok(Some(Val::Bool(true))),
            "apply" => return Ok(Some(Val::Unit)),
            "clear" | "remove" => ask(name, args.values())?,
            _ if name.starts_with("put") => ask("put", args.values())?,
            _ => return Ok(None),
        };
        Ok(Some(on.clone()))
    }
}
