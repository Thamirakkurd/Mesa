//! The apps in which Mesa neither looks nor touches anything.

use dioxus::prelude::*;
use mesa_proto::{ClientBody, PhoneApp};

use crate::bridge;
use crate::model::AppModel;
use crate::ui::kit::parts::{FieldLabel, Group, Row, RowEnd};

/// The way to the page, with what is locked now.
#[component]
pub(super) fn LockedLink(app: Signal<AppModel>, open: EventHandler<()>) -> Element {
    use_effect(|| bridge::send_body(ClientBody::ListPhoneApps));
    rsx! {
        Row {
            label: "Locked apps".to_owned(),
            sub: summary(&app.read().assistant.phone_apps),
            end: RowEnd::Chevron,
            on_tap: move |()| open.call(()),
        }
    }
}

/// "4 apps: banks, payment and passwords".
fn summary(apps: &[PhoneApp]) -> String {
    let locked: Vec<&PhoneApp> = apps.iter().filter(|app| app.locked).collect();
    let kinds = [
        ("Bank", "banks"),
        ("Payment", "payment"),
        ("Passwords", "passwords"),
        ("", "others"),
    ];
    let kinds = kinds
        .iter()
        .filter(|(kind, _)| locked.iter().any(|app| app.kind == *kind));
    let names: Vec<&str> = kinds.map(|(_, name)| *name).collect();
    match (locked.as_slice(), names.as_slice()) {
        ([], _) | (_, []) => "None. Mesa may look and tap in every app.".to_owned(),
        ([only], _) => only.name.clone(),
        (all, [name]) => format!("{} apps: {name}", all.len()),
        (all, [names @ .., last]) => {
            format!("{} apps: {} and {last}", all.len(), names.join(", "))
        }
    }
}

#[component]
pub(super) fn LockedApps(app: Signal<AppModel>) -> Element {
    let mut words = use_signal(String::new);
    let model = app.read();
    let (locked, others): (Vec<&PhoneApp>, Vec<&PhoneApp>) = model
        .assistant
        .phone_apps
        .iter()
        .partition(|app| app.locked);
    let needle = words.read().trim().to_lowercase();
    let mut found = others
        .into_iter()
        .filter(|app| app.name.to_lowercase().contains(&needle))
        .peekable();
    rsx! {
        p { class: "assistant-caption",
            "Mesa can open these apps for you. It never looks, taps or types in them."
        }
        if !locked.is_empty() {
            Group {
                for one in locked {
                    LockRow { key: "{one.package}", one: one.clone() }
                }
            }
        }
        FieldLabel { text: "All other apps".to_owned() }
        input {
            class: "menu-filter",
            r#type: "search",
            aria_label: "Search apps",
            placeholder: "Search",
            value: "{words}",
            oninput: move |event| words.set(event.value()),
        }
        if found.peek().is_none() {
            p { class: "assistant-caption", role: "status", "No app has this name." }
        } else {
            Group {
                for one in found {
                    LockRow { key: "{one.package}", one: one.clone() }
                }
            }
        }
    }
}

/// One app with its own icon and a switch. On means locked.
#[component]
fn LockRow(one: PhoneApp) -> Element {
    let state = if one.locked {
        "kit-switch on"
    } else {
        "kit-switch"
    };
    let (package, locked) = (one.package.clone(), one.locked);
    rsx! {
        button {
            class: "kit-row",
            r#type: "button",
            role: "switch",
            aria_checked: one.locked.to_string(),
            onclick: move |_| {
                bridge::send_body(ClientBody::LockApp {
                    package: package.clone(),
                    locked: !locked,
                });
            },
            img { class: "app-icon", src: "/app-icon/{one.package}", alt: "", loading: "lazy" }
            span { class: "kit-row-text",
                span { class: "kit-row-label", dir: "auto", "{one.name}" }
                if !one.kind.is_empty() {
                    span { class: "kit-row-sub", "{one.kind}" }
                }
            }
            span { class: "{state}", span { class: "kit-switch-knob" } }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str, kind: &str, locked: bool) -> PhoneApp {
        PhoneApp {
            package: format!("com.example.{name}"),
            name: name.to_owned(),
            kind: kind.to_owned(),
            locked,
        }
    }

    #[test]
    fn the_link_says_what_is_locked() {
        let maps = app("Maps", "", false);
        assert!(summary(&[maps.clone()]).starts_with("None."));
        let fib = app("FIB", "Bank", true);
        assert_eq!(summary(&[fib.clone(), maps.clone()]), "FIB");
        let pay = app("FastPay", "Payment", true);
        let keys = app("Bitwarden", "Passwords", true);
        assert_eq!(
            summary(&[fib.clone(), pay.clone(), keys, maps]),
            "3 apps: banks, payment and passwords"
        );
        assert_eq!(summary(&[pay.clone(), pay]), "2 apps: payment");
    }
}
