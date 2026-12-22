//! Floating four-icon tab bar: Chat · Files · Terminal · Menu.
//!
//! A single pill slides behind the open tab, which also shows its name (CSS keyed off
//! `data-active`). Long-pressing Chat opens the recent-sessions popover.

use dioxus::prelude::*;
use mesa_proto::UpdateStage;

use crate::model::AppModel;
use crate::ui::kit::icons::{Icon, IconName};
use crate::ui::kit::Press;
use crate::ui::shell::nav::{MenuRoute, Nav, Popup, View};

/// Position of a tab in the bar, left to right.
fn tab_index(view: View) -> usize {
    match view {
        View::Chat => 0,
        View::Files => 1,
        View::Terminal => 2,
        View::Menu => 3,
    }
}

#[component]
pub fn TabBar(app: Signal<AppModel>) -> Element {
    let nav = use_context::<Nav>();
    let current = (nav.view)();
    let index = tab_index(current);
    let (generating, approval) = {
        let model = app.read();
        (
            model.is_generating(),
            !model.permission_queue.is_empty() && model.permission_minimized,
        )
    };
    let has_update = matches!(
        app.read().update.stage,
        UpdateStage::Available | UpdateStage::Ready
    );
    let chat_dot = if approval {
        "info"
    } else if generating && current != View::Chat {
        "accent"
    } else {
        ""
    };
    let review_action = app.read().assistant.confirm.is_some();
    let menu_dot = if review_action {
        "info"
    } else if has_update {
        "accent"
    } else {
        ""
    };
    rsx! {
        nav {
            class: "tabbar",
            role: "tablist",
            "data-active": "{index}",
            span { class: "tab-strip" }
            TabItem {
                app,
                target: View::Chat,
                icon: IconName::Chat,
                name: "Chat",
                label: "Chat".to_owned(),
                dot: chat_dot.to_owned(),
            }
            TabItem {
                app,
                target: View::Files,
                icon: IconName::Folder,
                name: "Files",
                label: "Files".to_owned(),
                dot: String::new(),
            }
            TabItem {
                app,
                target: View::Terminal,
                icon: IconName::Terminal,
                name: "Terminal",
                label: "Terminal".to_owned(),
                dot: String::new(),
            }
            TabItem {
                app,
                target: View::Menu,
                icon: IconName::Menu,
                name: "Menu",
                label: if review_action {
                    "Menu, assistant action waiting".to_owned()
                } else {
                    "Menu".to_owned()
                },
                dot: menu_dot.to_owned(),
            }
        }
    }
}

/// One tab button. `dot` is `""`, `"accent"` or `"info"`.
#[component]
fn TabItem(
    app: Signal<AppModel>,
    target: View,
    icon: IconName,
    name: &'static str,
    label: String,
    dot: String,
) -> Element {
    let nav = use_context::<Nav>();
    let class = if (nav.view)() == target {
        "tab on"
    } else {
        "tab"
    };
    rsx! {
        Press {
            class: class.to_owned(),
            label: label.clone(),
            on_tap: move |_| {
                if target == View::Menu && (nav.view)() == View::Menu {
                    let mut route = nav.route;
                    route.set(vec![MenuRoute::Home]);
                }
                nav.select(app, target);
            },
            on_long: move |_| {
                if target == View::Chat {
                    let mut popup = nav.popup;
                    popup.set(Popup::Sessions);
                }
            },
            Icon { name: icon, size: 24 }
            span { class: "tab-label", aria_hidden: "true", "{name}" }
            if !dot.is_empty() {
                span { class: "tab-dot {dot}" }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::tab_index;
    use crate::ui::shell::nav::View;

    #[test]
    fn tabs_are_ordered_left_to_right() {
        let order = [View::Chat, View::Files, View::Terminal, View::Menu];
        for (expected, view) in order.into_iter().enumerate() {
            assert_eq!(tab_index(view), expected);
        }
    }
}
