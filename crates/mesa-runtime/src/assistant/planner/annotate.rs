//! Overlay drawings: numbered badges and the model's own annotations.

use mesa_core::assistant::draw::{degrees, DrawCmd, DrawKind, Place, Point};
use mesa_core::assistant::ElementNode;
use mesa_proto::AssistantDrawItem;

/// Build visible numbered `#N` overlay badges matching Set-of-Mark boxes.
pub(super) fn som_overlay_items(
    elements: &[ElementNode],
    width: i32,
    height: i32,
) -> Vec<AssistantDrawItem> {
    let boxes = mesa_core::assistant::som::build_som_boxes(
        elements,
        width,
        height,
        mesa_core::assistant::som::DEFAULT_MAX_SOM_BOXES,
    );
    if boxes.is_empty() {
        return Vec::new();
    }
    let mut items = Vec::with_capacity(boxes.len() + 1);
    items.push(AssistantDrawItem {
        kind: "clear".to_owned(),
        ..AssistantDrawItem::default()
    });
    for b in boxes {
        items.push(AssistantDrawItem {
            id: format!("som-{}", b.index),
            kind: "step".to_owned(),
            points: vec![(b.cx, b.cy)],
            step: b.index,
            color: "#00bcd4".to_owned(),
            keep: true,
            ..AssistantDrawItem::default()
        });
    }
    items
}

/// What the phone paints for a command. `at` is the control that it stands at.
pub(super) fn draw_item(cmd: &DrawCmd, at: Option<&ElementNode>) -> AssistantDrawItem {
    let id = match &cmd.kind {
        DrawKind::Erase { id } => Some(id.clone()),
        _ => cmd.id.clone(),
    };
    let points = match (&cmd.place, at) {
        (Place::Points(points), _) => points.clone(),
        (_, Some(control)) => around(&cmd.kind, control),
        _ => Vec::new(),
    };
    let text = match (&cmd.kind, points[..].as_ref()) {
        // Models guess an angle. Mesa has the points.
        (DrawKind::Angle, &[a, corner, b]) if cmd.text.is_empty() => {
            format!("{:.0}°", degrees(a, corner, b))
        }
        _ => cmd.text.clone(),
    };
    AssistantDrawItem {
        id: id.unwrap_or_else(|| format!("draw-{}", mesa_core::now_ms())),
        kind: cmd.kind.name().to_owned(),
        points,
        step: match cmd.kind {
            DrawKind::Step { n } => n,
            _ => 0,
        },
        text,
        color: cmd.color.clone(),
        keep: cmd.keep,
    }
}

/// The points of a shape that stands at a control.
fn around(kind: &DrawKind, control: &ElementNode) -> Vec<Point> {
    /// Between the control and what is drawn.
    const GAP: i32 = 12;
    /// Length of an arrow.
    const ARROW: i32 = 280;
    let (x, y) = (control.cx, control.cy);
    let (half_width, half_height) = (control.width / 2 + GAP, control.height / 2 + GAP);
    let top = y - half_height;
    match kind {
        DrawKind::Box => vec![(x - half_width, top), (x + half_width, y + half_height)],
        DrawKind::Circle => vec![(x, y), (x + half_width.max(half_height), y)],
        // From above, where there is room for it.
        DrawKind::Arrow if top > ARROW => vec![(x, top - ARROW), (x, top)],
        DrawKind::Arrow => vec![(x, y + half_height + ARROW), (x, y + half_height)],
        _ => vec![(x - half_width, top)],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd(kind: DrawKind, place: Place) -> DrawCmd {
        DrawCmd {
            id: None,
            kind,
            place,
            text: String::new(),
            color: "red".to_owned(),
            keep: false,
        }
    }

    #[test]
    fn a_shape_stands_around_its_control() {
        let send = ElementNode {
            cx: 500,
            cy: 1000,
            width: 200,
            height: 100,
            ..ElementNode::default()
        };
        let draw = |kind| draw_item(&cmd(kind, Place::Element(1)), Some(&send)).points;
        assert_eq!(draw(DrawKind::Box), [(388, 938), (612, 1062)]);
        assert_eq!(draw(DrawKind::Circle), [(500, 1000), (612, 1000)]);
        assert_eq!(draw(DrawKind::Arrow), [(500, 658), (500, 938)]);
        assert_eq!(draw(DrawKind::Label), [(388, 938)]);
    }

    #[test]
    fn an_angle_is_measured_by_mesa() {
        let corner = Place::Points(vec![(0, 100), (0, 0), (100, 0)]);
        assert_eq!(draw_item(&cmd(DrawKind::Angle, corner), None).text, "90°");
    }
}
