//! Puts the parts of a list row back together.
//!
//! Android draws one row as several nodes: a box that takes the touch and has no name,
//! the title, a line below it, and a switch that has no name either. Listed one by one,
//! nobody can tell what the switch is for or that it is off. Here such a row becomes one
//! element that reads like the row: `Airplane mode`, a switch, off.

use super::ui_tree::UiElement;

/// A box with more labels than this is a page, not a row.
const MAX_LABELS: usize = 6;

type Bounds = (i32, i32, i32, i32);

fn area(bounds: Bounds) -> i64 {
    let (left, top, right, bottom) = bounds;
    i64::from(right - left) * i64::from(bottom - top)
}

fn holds(outer: Bounds, point: (i32, i32)) -> bool {
    let (left, top, right, bottom) = outer;
    (left..right).contains(&point.0) && (top..bottom).contains(&point.1)
}

/// Text or a picture that belongs to something else.
fn is_label(element: &UiElement) -> bool {
    !element.clickable
        && !element.long_clickable
        && !element.scrollable
        && !element.checkable
        && !element.class_name.ends_with("EditText")
        && !element.label().is_empty()
}

/// Whether this switch says nothing about what it is for.
fn is_nameless(element: &UiElement) -> bool {
    let label = element.label().to_lowercase();
    ["", "on", "off"].contains(&label.as_str())
}

/// The class of something that is on or off, so that it is known to be.
fn switch_class(class: &str) -> &str {
    let lower = class.to_ascii_lowercase();
    let known = [
        "switch",
        "checkbox",
        "togglebutton",
        "radiobutton",
        "checkedtext",
    ];
    if known.iter().any(|kind| lower.contains(kind)) {
        class
    } else {
        "android.widget.CheckBox"
    }
}

/// Whether `ancestor` is a real tree ancestor of `node`.
fn is_ancestor(parents: &[Option<usize>], ancestor: usize, node: usize) -> bool {
    let mut cur = parents.get(node).copied().flatten();
    let mut steps = 0usize;
    while let Some(parent) = cur {
        if parent == ancestor {
            return true;
        }
        steps += 1;
        if steps >= parents.len() {
            break;
        }
        cur = parents.get(parent).copied().flatten();
    }
    false
}

/// Multiple icon-only (`content-desc`, no `text`) items side-by-side belong to a
/// floating action bar / toolbar (e.g. More / Typed note / Recordings), not a single row.
fn is_horizontal_icon_bar(elements: &[UiElement], pictures: &[usize]) -> bool {
    if pictures.len() < 2 {
        return false;
    }
    let mut ranges: Vec<(i32, i32)> = pictures
        .iter()
        .map(|&idx| (elements[idx].bounds.0, elements[idx].bounds.2))
        .collect();
    ranges.sort_by_key(|(left, _)| *left);
    ranges.windows(2).any(|pair| pair[0].1 <= pair[1].0)
}

/// Join the rows of one screen of this height.
#[cfg(test)]
pub(super) fn join(elements: Vec<UiElement>, height: i32) -> Vec<UiElement> {
    join_with_parents(elements, height, None)
}

/// Join the rows of one screen, restricting ownership to true tree ancestors
/// whenever parent indices are available so floating overlay controls are never
/// swallowed by an underlying list row.
pub(super) fn join_with_parents(
    elements: Vec<UiElement>,
    height: i32,
    parents: Option<Vec<Option<usize>>>,
) -> Vec<UiElement> {
    // A box around a box of the same size is the same row twice.
    let twice: Vec<Bounds> = elements
        .iter()
        .filter(|element| element.clickable && element.label().is_empty())
        .map(|element| element.bounds)
        .collect();
    let mut met: Vec<Bounds> = Vec::new();
    let mut keep = Vec::with_capacity(elements.len());
    for element in &elements {
        let bounds = element.bounds;
        let nameless = element.clickable && !element.checkable && element.label().is_empty();
        let retained = if !nameless || twice.iter().filter(|other| **other == bounds).count() < 2 {
            true
        } else {
            let first = !met.contains(&bounds);
            met.push(bounds);
            first
        };
        keep.push(retained);
    }
    let mut remap: Vec<Option<usize>> = vec![None; elements.len()];
    let mut kept_elements = Vec::with_capacity(elements.len());
    for (old_idx, element) in elements.into_iter().enumerate() {
        if keep[old_idx] {
            remap[old_idx] = Some(kept_elements.len());
            kept_elements.push(element);
        }
    }
    let parents = parents
        .filter(|p| p.len() == remap.len())
        .map(|old_parents| {
            let mut next = Vec::with_capacity(kept_elements.len());
            for (old_idx, &old_parent) in old_parents.iter().enumerate() {
                if !keep[old_idx] {
                    continue;
                }
                let mut cur = old_parent;
                let mut steps = 0usize;
                let mapped = loop {
                    match cur {
                        Some(p) if p < old_parents.len() => {
                            if let Some(new_p) = remap[p] {
                                break Some(new_p);
                            }
                            steps += 1;
                            if steps >= old_parents.len() {
                                break None;
                            }
                            cur = old_parents[p];
                        }
                        _ => break None,
                    }
                };
                next.push(mapped);
            }
            next
        });
    let mut elements = kept_elements;
    let mut gone = vec![false; elements.len()];
    // What each element sits in: the smallest box around it that takes a touch.
    let owners: Vec<Option<usize>> = elements
        .iter()
        .enumerate()
        .map(|(at, element)| {
            let point = element.center()?;
            let size = area(element.bounds);
            let around = |(other, row): &(usize, &UiElement)| {
                let (_, top, _, bottom) = row.bounds;
                let same_tree = parents
                    .as_deref()
                    .is_none_or(|tree| is_ancestor(tree, *other, at));
                *other != at
                    && same_tree
                    && row.clickable
                    && !row.scrollable
                    && row.has_valid_bounds()
                    && (bottom - top).saturating_mul(4) < height
                    && holds(row.bounds, point)
                    && (area(row.bounds), at) > (size, *other)
            };
            let rows = elements.iter().enumerate().filter(around);
            rows.min_by_key(|(_, row)| area(row.bounds))
                .map(|(row, _)| row)
        })
        .collect();
    let labels_of = |elements: &[UiElement], row: usize| -> Vec<usize> {
        let inside = |at: &usize| owners[*at] == Some(row) && is_label(&elements[*at]);
        (0..elements.len()).filter(inside).collect()
    };

    for at in 0..elements.len() {
        if !elements[at].checkable {
            continue;
        }
        elements[at].class_name = switch_class(&elements[at].class_name).to_owned();
        if !is_nameless(&elements[at]) {
            continue;
        }
        let row = owners[at];
        if let (Some(row), false) = (row, elements[at].clickable) {
            // Touching the row is the way to press the switch.
            let (checked, class) = (elements[at].checked, elements[at].class_name.clone());
            let joined = &mut elements[row];
            joined.checkable = true;
            joined.checked = checked;
            joined.class_name = class;
            gone[at] = true;
            continue;
        }
        if !labels_of(&elements, at).is_empty() {
            // It is the row itself, and gets its name below.
            continue;
        }
        let title = match row {
            Some(row) => labels_of(&elements, row).first().copied(),
            None => beside(&elements, at),
        };
        if let Some(title) = title {
            elements[at].text = elements[title].label().to_owned();
        }
    }

    for row in 0..elements.len() {
        let element = &elements[row];
        let nameless = if element.checkable {
            is_nameless(element)
        } else {
            element.label().is_empty()
        };
        if gone[row] || !element.clickable || !nameless {
            continue;
        }
        let labels = labels_of(&elements, row);
        let Some(middle) = element.center().filter(|_| labels.len() <= MAX_LABELS) else {
            continue;
        };
        // A touch in the middle must reach the row, not a button on it.
        let covered = |(at, other): (usize, &UiElement)| {
            owners[at] == Some(row) && other.clickable && holds(other.bounds, middle)
        };
        if labels.is_empty() || elements.iter().enumerate().any(covered) {
            continue;
        }
        // Pictures such as "Profile photo" come last.
        let (texts, pictures): (Vec<usize>, Vec<usize>) = labels
            .into_iter()
            .partition(|label| !elements[*label].text.trim().is_empty());
        // A horizontal bar of distinct icon actions must stay separate controls.
        if texts.is_empty() && is_horizontal_icon_bar(&elements, &pictures) {
            continue;
        }
        let mut words: Vec<String> = Vec::new();
        for label in texts.into_iter().chain(pictures) {
            let word = elements[label].label().to_owned();
            if !words.contains(&word) {
                words.push(word);
            }
            gone[label] = true;
        }
        elements[row].text = words.join(", ");
    }
    let mut gone = gone.into_iter();
    elements.retain(|_| !gone.next().unwrap_or_default());
    elements
}

/// The label on the same line as a switch that stands alone.
fn beside(elements: &[UiElement], switch: usize) -> Option<usize> {
    let (left, top, _, bottom) = elements[switch].bounds;
    (0..elements.len())
        .filter(|at| is_label(&elements[*at]))
        .filter(|at| {
            let middle = elements[*at].center();
            middle.is_some_and(|(_, y)| (top..bottom).contains(&y))
        })
        .min_by_key(|at| (elements[*at].bounds.2 - left).abs())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(class: &str, text: &str, bounds: Bounds) -> UiElement {
        UiElement {
            text: text.to_owned(),
            class_name: format!("android.widget.{class}"),
            enabled: true,
            bounds,
            ..UiElement::default()
        }
    }

    fn row(bounds: Bounds) -> UiElement {
        UiElement {
            clickable: true,
            ..node("LinearLayout", "", bounds)
        }
    }

    fn switch(checked: bool, bounds: Bounds) -> UiElement {
        UiElement {
            checkable: true,
            checked,
            ..node("Switch", "", bounds)
        }
    }

    fn read(elements: Vec<UiElement>) -> Vec<(String, String, bool)> {
        join(elements, 2400)
            .into_iter()
            .map(|el| {
                let class = el.class_name.rsplit('.').next().unwrap().to_owned();
                (class, el.text, el.checked)
            })
            .collect()
    }

    fn item(class: &str, text: &str, checked: bool) -> (String, String, bool) {
        (class.to_owned(), text.to_owned(), checked)
    }

    /// Exactly how Android's own settings app reports its rows.
    #[test]
    fn a_settings_page_reads_like_it_looks() {
        let page = vec![
            row((0, 640, 1080, 790)),
            node("TextView", "Internet", (190, 650, 360, 710)),
            node("TextView", "AndroidWifi", (190, 710, 380, 760)),
            row((0, 1020, 1080, 1150)),
            node("TextView", "Airplane mode", (190, 1050, 530, 1120)),
            switch(false, (900, 1040, 1040, 1130)),
        ];
        assert_eq!(
            read(page),
            [
                item("LinearLayout", "Internet, AndroidWifi", false),
                item("Switch", "Airplane mode", false),
            ]
        );
    }

    #[test]
    fn a_switch_with_its_own_touch_keeps_apart_from_its_row() {
        let mut own = switch(true, (900, 640, 1040, 790));
        own.clickable = true;
        let page = vec![
            row((0, 640, 1080, 790)),
            node("TextView", "Wi-Fi", (190, 650, 360, 710)),
            node("TextView", "Home", (190, 710, 380, 760)),
            own,
        ];
        assert_eq!(
            read(page),
            [
                item("LinearLayout", "Wi-Fi, Home", false),
                item("Switch", "Wi-Fi", true),
            ]
        );
    }

    #[test]
    fn a_switch_outside_any_row_takes_the_label_beside_it() {
        let mut own = switch(true, (900, 640, 1040, 790));
        own.clickable = true;
        own.text = "ON".to_owned();
        let page = vec![
            node("TextView", "Elsewhere", (0, 100, 500, 200)),
            node("TextView", "Vibrate", (0, 680, 500, 740)),
            own,
        ];
        assert_eq!(read(page)[2], item("Switch", "Vibrate", true));
    }

    #[test]
    fn a_row_that_is_a_switch_itself_is_named() {
        let mut whole = switch(true, (0, 640, 1080, 790));
        whole.clickable = true;
        whole.class_name = "android.view.View".to_owned();
        let page = vec![whole, node("TextView", "Dark theme", (40, 680, 500, 740))];
        assert_eq!(read(page), [item("CheckBox", "Dark theme", true)]);
    }

    #[test]
    fn pages_and_named_buttons_stay_as_they_are() {
        let mut page = vec![row((0, 0, 1080, 2400))];
        page.push(node("TextView", "Chat", (0, 2300, 300, 2380)));
        let mut named = row((0, 100, 1080, 220));
        named.content_desc = "Open profile".to_owned();
        page.push(named);
        page.push(node("TextView", "Omar", (40, 130, 200, 190)));
        assert_eq!(join(page.clone(), 2400), page);
        // Without the size of the screen, nothing is guessed.
        let rows = vec![
            row((0, 640, 1080, 790)),
            node("TextView", "Internet", (190, 650, 360, 710)),
        ];
        assert_eq!(join(rows.clone(), 0), rows);
    }

    /// The large switch on top of a settings page: a box, a box and a frame.
    #[test]
    fn a_box_in_a_box_is_one_row() {
        let page = vec![
            row((0, 816, 1080, 1097)),
            row((0, 816, 1080, 1097)),
            node("TextView", "Use Dark theme", (116, 921, 785, 992)),
            switch(true, (848, 893, 985, 1019)),
        ];
        assert_eq!(read(page), [item("Switch", "Use Dark theme", true)]);
    }

    #[test]
    fn a_button_in_the_middle_keeps_the_row_apart() {
        let mut button = row((400, 640, 700, 790));
        button.text = "Pay".to_owned();
        let page = vec![
            row((0, 640, 1080, 790)),
            node("TextView", "45 dollars", (40, 680, 300, 740)),
            button,
        ];
        assert_eq!(join(page.clone(), 2400), page);
    }

    #[test]
    fn floating_overlay_actions_are_not_swallowed_by_list_row_behind_them() {
        let icon = |desc: &str, bounds: Bounds| {
            let mut el = node("ImageView", "", bounds);
            el.content_desc = desc.to_owned();
            el
        };
        // List row behind the floating pill, plus sibling overlay controls at y=2500..2744.
        let page = vec![
            row((40, 2500, 1240, 2744)),
            node("TextView", "Old note", (80, 2530, 800, 2600)),
            node("TextView", "1 attachment", (80, 2610, 400, 2680)),
            icon("More", (360, 2540, 480, 2700)),
            icon("Typed note", (540, 2520, 740, 2720)),
            icon("Recordings", (800, 2540, 920, 2700)),
        ];
        let parents = vec![None, Some(0), Some(0), None, None, None];
        let joined = join_with_parents(page, 2800, Some(parents));
        let labels: Vec<&str> = joined.iter().map(|el| el.label()).collect();
        assert_eq!(
            labels,
            ["Old note, 1 attachment", "More", "Typed note", "Recordings"]
        );
    }

    #[test]
    fn horizontal_icon_bar_keeps_individual_icons_separate() {
        let icon = |desc: &str, bounds: Bounds| {
            let mut el = node("ImageView", "", bounds);
            el.content_desc = desc.to_owned();
            el
        };
        let page = vec![
            row((320, 2500, 960, 2740)),
            icon("More", (360, 2540, 480, 2700)),
            icon("Typed note", (540, 2520, 740, 2720)),
            icon("Recordings", (800, 2540, 920, 2700)),
        ];
        let parents = vec![None, Some(0), Some(0), Some(0)];
        let joined = join_with_parents(page, 2800, Some(parents));
        let labels: Vec<&str> = joined
            .iter()
            .filter(|el| !el.label().is_empty())
            .map(|el| el.label())
            .collect();
        assert_eq!(labels, ["More", "Typed note", "Recordings"]);
    }
}
