//! Where exactly to press a control.
//!
//! The middle of a card often belongs to something else: a button inside the card, or one
//! that floats above it. Pressing there opens the wrong thing.

use super::{compact, ElementNode};

/// Points tried across and down a control.
const COLUMNS: i32 = 9;
const ROWS: i32 = 9;
/// Android also takes a touch slightly beside a small button.
const MARGIN: i32 = 12;

impl ElementNode {
    fn takes_touch(&self) -> bool {
        self.clickable || self.is_text_input() || compact::is_switch(&self.role)
    }

    /// Whether this point is on it, or no more than `margin` beside it.
    fn covers(&self, x: i32, y: i32, margin: i32) -> bool {
        (self.cx - x).abs() * 2 <= self.width + 2 * margin
            && (self.cy - y).abs() * 2 <= self.height + 2 * margin
    }

    fn encloses(&self, other: &Self) -> bool {
        (self.cx - other.cx).abs() * 2 <= self.width - other.width
            && (self.cy - other.cy).abs() * 2 <= self.height - other.height
    }
}

/// The point closest to the middle of `target` that no other control takes. `page` lists
/// controls in the order they are drawn, so only later ones can lie on top.
pub fn aim(target: &ElementNode, page: &[ElementNode]) -> (i32, i32) {
    let middle = (target.cx, target.cy);
    let above: Vec<&ElementNode> = page
        .iter()
        .filter(|el| el.index > target.index && el.takes_touch() && !el.encloses(target))
        .collect();
    let free = |(x, y): (i32, i32), margin: i32| !above.iter().any(|el| el.covers(x, y, margin));
    if free(middle, 0) {
        return middle;
    }
    let step = |size: i32, at: i32, of: i32| size * (2 * at + 1) / (2 * of) - size / 2;
    let points = || {
        (0..ROWS).flat_map(|row| {
            (0..COLUMNS).map(move |column| {
                (
                    target.cx + step(target.width, column, COLUMNS),
                    target.cy + step(target.height, row, ROWS),
                )
            })
        })
    };
    let distance = |(x, y): &(i32, i32)| {
        let (x, y) = (i64::from(x - middle.0), i64::from(y - middle.1));
        x * x + y * y
    };
    let nearest = |margin| {
        points()
            .filter(|point| free(*point, margin))
            .min_by_key(distance)
    };
    nearest(MARGIN).or_else(|| nearest(0)).unwrap_or(middle)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(index: u32, name: &str, bounds: (i32, i32, i32, i32)) -> ElementNode {
        let (left, top, right, bottom) = bounds;
        ElementNode {
            index,
            text: name.to_owned(),
            clickable: true,
            enabled: true,
            cx: (left + right) / 2,
            cy: (top + bottom) / 2,
            width: right - left,
            height: bottom - top,
            ..ElementNode::default()
        }
    }

    #[test]
    fn a_card_is_pressed_beside_the_buttons_inside_it() {
        let card = node(1, "7:30 AM Alarm", (40, 400, 1040, 1100));
        let page = [
            card.clone(),
            node(2, "Vibrate", (40, 640, 1040, 720)),
            node(3, "Google Assistant Routine", (40, 720, 1040, 840)),
            node(4, "Delete", (40, 900, 400, 1020)),
        ];
        let (x, y) = aim(&card, &page);
        assert!(card.covers(x, y, 0));
        assert!(!page[1..].iter().any(|el| el.covers(x, y, 0)), "{x} {y}");
    }

    #[test]
    fn the_middle_is_used_whenever_it_is_free() {
        let row = node(5, "Storage", (0, 500, 1080, 640));
        let page = [
            node(1, "list", (0, 200, 1080, 2000)),
            row.clone(),
            node(6, "More", (980, 520, 1060, 620)),
            // A page that covers everything cannot be avoided.
            node(9, "root", (0, 0, 1080, 2400)),
        ];
        assert_eq!(aim(&row, &page), (540, 570));
    }

    #[test]
    fn plain_text_inside_a_button_does_not_take_the_touch() {
        let button = node(1, "Send", (100, 100, 300, 200));
        let words = ElementNode {
            clickable: false,
            ..node(2, "Send", (150, 120, 250, 180))
        };
        assert_eq!(aim(&button, &[button.clone(), words]), (200, 150));
    }

    #[test]
    fn a_button_that_is_covered_completely_is_still_pressed() {
        let row = node(1, "Row", (0, 100, 1000, 200));
        let inner = node(2, "Title", (0, 100, 990, 200));
        assert_eq!(aim(&row, &[row.clone(), inner]), (500, 150));
    }
}
