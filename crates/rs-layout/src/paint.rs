//! Paint snapshot (M2 half of spec §9): walk laid-out boxes in tree
//! order and emit rounded-rect display commands from computed style
//! (background fill + border). Text painting is M3; shadows/gradients
//! ride along later behind the same `DrawCmd` shape. This is the
//! integration point the runnable M2 example drives through the real
//! wgpu pipeline (no hand-built scene anymore).

use std::collections::HashMap;

use rs_render::display_list::{DrawCmd, RoundedRect};
use rs_style::computed::ComputedStyle;

use crate::Rect;
use crate::node::{NodeArena, NodeId};

/// Build display commands for every node that has a rect, a
/// non-transparent background, or a visible border. Order is
/// preorder (parents paint below children — spec §9 z-order).
pub fn paint_snapshot(
    arena: &NodeArena,
    styles: &HashMap<NodeId, ComputedStyle>,
    rects: &HashMap<NodeId, Rect>,
) -> Vec<DrawCmd> {
    let mut out = Vec::new();
    for id in arena.preorder() {
        let Some(rect) = rects.get(&id) else { continue };
        let Some(style) = styles.get(&id) else {
            continue;
        };
        if rect.width <= 0.0 || rect.height <= 0.0 {
            continue;
        }
        let has_bg = style.background[3] > 0.0;
        let border_w = style.border_width[0]
            .max(style.border_width[1])
            .max(style.border_width[2])
            .max(style.border_width[3]);
        if !has_bg && border_w <= 0.0 {
            continue;
        }
        let alpha = style.opacity.clamp(0.0, 1.0);
        let mut fill = style.background;
        fill[3] *= alpha;
        let mut border_color = style.border_color;
        border_color[3] *= alpha;
        out.push(DrawCmd::RoundedRect {
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: rect.height,
            style: RoundedRect {
                radius: style.border_radius[0],
                fill,
                border_color,
                border_width: if border_w > 0.0 { border_w } else { 0.0 },
            },
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cascade::compute_styles;
    use crate::layout::compute_layout;
    use crate::node::NodeKind;
    use rs_style::parse::parse_stylesheet;

    #[test]
    fn snapshot_paints_card_and_items_in_order() {
        let mut a = NodeArena::new();
        let root = a.create(NodeKind::element("div").with_classes(&["card"]), None);
        let _item = a.create(NodeKind::element("div").with_classes(&["item"]), Some(root));
        let css = ".card{display:flex;gap:12px;padding:16px;width:400px;background:#302f4e;border-radius:8px} .item{width:100px;height:40px;background:#4f46e5}";
        let (rules, w) = parse_stylesheet(css, "p.css");
        assert!(w.is_empty(), "{w:?}");
        let styles = compute_styles(&a, &rules);
        let laid = compute_layout(&a, &styles, (800.0, 600.0));
        let cmds = paint_snapshot(&a, &styles, &laid.rects);
        assert_eq!(cmds.len(), 2, "card + item: {cmds:?}");
        match cmds[0] {
            DrawCmd::RoundedRect { width, style, .. } => {
                assert!((width - 400.0).abs() < 0.5);
                assert_eq!(style.radius, 8.0);
                assert!(style.fill[3] > 0.99);
            }
        }
    }
}
