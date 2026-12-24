//! Grouped-row parts shared by every sheet, pop-up and menu: field labels,
//! soft groups, rows, switches, steppers, segmented controls and effort dots.
//!
//! These replace the old `menu-group` / `level-pill` styling. A sheet is
//! built from a [`FieldLabel`] above a [`Group`] of rows, never from boxed
//! cards or pill rows.

use dioxus::prelude::*;

use crate::ui::kit::icons::{Icon, IconName};
use crate::ui::kit::Tile;

/// What sits at the trailing edge of a row.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum RowEnd {
    #[default]
    None,
    /// A `›` that says the row opens another page.
    Chevron,
    /// A check that marks the current choice.
    Check,
}

/// How a row is drawn.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum RowTone {
    #[default]
    Normal,
    /// Destructive actions: red text.
    Danger,
    /// Not usable yet; the sub-line says why.
    Dim,
}

impl RowTone {
    fn class(self) -> &'static str {
        match self {
            Self::Normal => "kit-row",
            Self::Danger => "kit-row danger",
            Self::Dim => "kit-row dim",
        }
    }
}

/// Small words above a [`Group`].
#[component]
pub fn FieldLabel(text: String) -> Element {
    rsx! { div { class: "kit-label", "{text}" } }
}

/// Rows that belong together: close to each other, round on the outside.
#[component]
pub fn Group(#[props(default)] class: String, children: Element) -> Element {
    rsx! { div { class: "kit-group {class}", {children} } }
}

/// A one-line explanation under a [`Group`].
#[component]
pub fn GroupNote(text: String) -> Element {
    rsx! { p { class: "kit-note", "{text}" } }
}

/// A row: optional icon, label, optional sub-line and value, trailing mark.
#[component]
pub fn Row(
    #[props(default)] icon: Option<IconName>,
    label: String,
    #[props(default)] sub: String,
    #[props(default)] value: String,
    #[props(default)] end: RowEnd,
    #[props(default)] tone: RowTone,
    on_tap: EventHandler<()>,
) -> Element {
    let disabled = tone == RowTone::Dim;
    rsx! {
        button {
            class: "{tone.class()}",
            r#type: "button",
            disabled,
            onclick: move |_| on_tap.call(()),
            if let Some(icon) = icon {
                Tile { icon }
            }
            span { class: "kit-row-text",
                span { class: "kit-row-label", "{label}" }
                if !sub.is_empty() {
                    span { class: "kit-row-sub", "{sub}" }
                }
            }
            if !value.is_empty() {
                span { class: "kit-row-value", "{value}" }
            }
            {row_end(end)}
        }
    }
}

fn row_end(end: RowEnd) -> Element {
    match end {
        RowEnd::None => rsx! {},
        RowEnd::Chevron => rsx! {
            span { class: "kit-row-end", Icon { name: IconName::ChevronRight, size: 16 } }
        },
        RowEnd::Check => rsx! {
            span { class: "kit-row-end check", Icon { name: IconName::Check, size: 18 } }
        },
    }
}

/// A row with a small button at its end.
#[component]
pub fn ActionRow(
    label: &'static str,
    sub: String,
    action: &'static str,
    disabled: bool,
    on_tap: EventHandler<()>,
) -> Element {
    rsx! {
        div { class: "kit-row static",
            div { class: "kit-row-text",
                span { class: "kit-row-label", "{label}" }
                span { class: "kit-row-sub", "{sub}" }
            }
            button {
                r#type: "button",
                class: "btn ghost",
                disabled,
                onclick: move |_| on_tap.call(()),
                "{action}"
            }
        }
    }
}

/// A row with a switch at the trailing edge.
#[component]
pub fn SwitchRow(
    label: String,
    #[props(default)] sub: String,
    on: bool,
    on_toggle: EventHandler<()>,
) -> Element {
    let state = if on { "kit-switch on" } else { "kit-switch" };
    rsx! {
        button {
            class: "kit-row",
            r#type: "button",
            role: "switch",
            aria_checked: on.to_string(),
            onclick: move |_| on_toggle.call(()),
            span { class: "kit-row-text",
                span { class: "kit-row-label", "{label}" }
                if !sub.is_empty() {
                    span { class: "kit-row-sub", "{sub}" }
                }
            }
            span { class: "{state}", span { class: "kit-switch-knob" } }
        }
    }
}

/// A row with a − value + stepper at the trailing edge.
#[component]
pub fn StepRow(
    label: String,
    #[props(default)] sub: String,
    value: u32,
    can_decrease: bool,
    can_increase: bool,
    on_decrease: EventHandler<()>,
    on_increase: EventHandler<()>,
) -> Element {
    rsx! {
        div { class: "kit-row static",
            span { class: "kit-row-text",
                span { class: "kit-row-label", "{label}" }
                if !sub.is_empty() {
                    span { class: "kit-row-sub", "{sub}" }
                }
            }
            span { class: "kit-step",
                button {
                    class: "kit-step-btn",
                    r#type: "button",
                    title: "Decrease",
                    disabled: !can_decrease,
                    onclick: move |_| on_decrease.call(()),
                    "−"
                }
                span { class: "kit-step-value", "{value}" }
                button {
                    class: "kit-step-btn",
                    r#type: "button",
                    title: "Increase",
                    disabled: !can_increase,
                    onclick: move |_| on_increase.call(()),
                    "+"
                }
            }
        }
    }
}

/// A track with one pill that slides under the selected option.
#[component]
pub fn Segmented(
    options: Vec<String>,
    selected: usize,
    label: String,
    on_select: EventHandler<usize>,
) -> Element {
    let count = options.len().max(1);
    let index = selected.min(count - 1);
    rsx! {
        div {
            class: "kit-seg",
            role: "tablist",
            aria_label: "{label}",
            style: "--choices: {count}; --choice: {index};",
            for (index, text) in options.into_iter().enumerate() {
                button {
                    key: "{index}",
                    class: if index == selected { "kit-seg-btn on" } else { "kit-seg-btn" },
                    r#type: "button",
                    role: "tab",
                    aria_selected: (index == selected).to_string(),
                    onclick: move |_| on_select.call(index),
                    "{text}"
                }
            }
        }
    }
}

/// One dot for each level, the current one solid; tapping a dot picks that level.
#[component]
pub fn EffortDots(count: usize, current: usize, on_pick: EventHandler<usize>) -> Element {
    rsx! {
        span { class: "kit-dots", role: "radiogroup", aria_label: "Effort",
            for index in 0..count {
                button {
                    key: "{index}",
                    class: if index == current { "kit-dot on" } else { "kit-dot" },
                    r#type: "button",
                    role: "radio",
                    aria_checked: (index == current).to_string(),
                    onclick: move |_| on_pick.call(index),
                }
            }
        }
    }
}

/// Back leads on nested pages. The trailing close button exits the whole sheet.
#[component]
pub fn PageHead(
    title: String,
    back: bool,
    confirm: bool,
    on_close: EventHandler<()>,
    on_dismiss: EventHandler<()>,
    on_confirm: EventHandler<()>,
) -> Element {
    rsx! {
        div { class: "sheet-head",
            button {
                class: if back { "icon-btn sheet-close sheet-back" } else { "icon-btn sheet-close" },
                aria_label: if back { "Back" } else { "Close" },
                r#type: "button",
                title: if back { "Back" } else { "Close" },
                onclick: move |_| on_close.call(()),
                Icon {
                    name: if back { IconName::Back } else { IconName::Close },
                    size: 24,
                }
            }
            span { class: "sheet-title", "{title}" }
            if confirm {
                button {
                    class: "icon-btn sheet-confirm solid",
                    r#type: "button",
                    title: "Apply",
                    onclick: move |_| on_confirm.call(()),
                    Icon { name: IconName::Check, size: 20 }
                }
            } else if back {
                button {
                    class: "icon-btn sheet-dismiss",
                    r#type: "button",
                    aria_label: "Close",
                    onclick: move |_| on_dismiss.call(()),
                    Icon { name: IconName::Close, size: 22 }
                }
            } else {
                span { class: "sheet-head-gap" }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{RowEnd, RowTone};

    #[test]
    fn tone_picks_the_matching_class() {
        assert_eq!(RowTone::Normal.class(), "kit-row");
        assert_eq!(RowTone::Danger.class(), "kit-row danger");
        assert_eq!(RowTone::Dim.class(), "kit-row dim");
    }

    #[test]
    fn row_end_defaults_to_nothing() {
        assert_eq!(RowEnd::default(), RowEnd::None);
        assert_eq!(RowTone::default(), RowTone::Normal);
    }
}
