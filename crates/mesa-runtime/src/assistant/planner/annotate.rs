//! Overlay drawings: numbered badges and the model's own annotations.

use mesa_core::assistant::draw::{DrawCmd, DrawKind};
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
            x: b.cx,
            y: b.cy,
            step: b.index,
            color: "#00bcd4".to_owned(),
            keep: true,
            ..AssistantDrawItem::default()
        });
    }
    items
}

/// Shared conversion from a parsed [`DrawCmd`] into the wire overlay item.
///
/// Used by both the Planner and Live tool runners so both surfaces validate,
/// anchor and format annotations identically.
pub fn draw_cmd_to_item(cmd: &DrawCmd, (x, y): (i32, i32)) -> AssistantDrawItem {
    let mut item = AssistantDrawItem {
        id: cmd
            .id
            .clone()
            .unwrap_or_else(|| format!("draw-{}", mesa_core::now_ms())),
        x,
        y,
        text: cmd.text.clone(),
        color: cmd.color.clone(),
        keep: cmd.keep,
        ..AssistantDrawItem::default()
    };
    match &cmd.kind {
        DrawKind::Box { w, h } => {
            item.kind = "box".to_owned();
            item.w = *w;
            item.h = *h;
        }
        DrawKind::Circle { r } => {
            item.kind = "circle".to_owned();
            item.r = *r;
        }
        DrawKind::Arrow { x2, y2 } => {
            item.kind = "arrow".to_owned();
            item.x2 = *x2;
            item.y2 = *y2;
        }
        DrawKind::Step { n } => {
            item.kind = "step".to_owned();
            item.step = *n;
        }
        DrawKind::Label => item.kind = "label".to_owned(),
        DrawKind::Card => item.kind = "card".to_owned(),
        DrawKind::Answer => item.kind = "answer".to_owned(),
        DrawKind::Erase { id } => {
            item.kind = "erase".to_owned();
            item.id = id.clone();
        }
        DrawKind::Clear => item.kind = "clear".to_owned(),
    }
    item
}
