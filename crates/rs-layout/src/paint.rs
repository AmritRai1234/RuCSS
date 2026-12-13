//! Paint snapshot (spec §9): walk laid-out boxes in tree order and
//! emit display commands — rounded rects from computed style
//! (background fill + border) and, since M3, `TextRun` commands for
//! text nodes. Text is shaped here at the node's laid-out content
//! width (the exact width layout measured at, so paint and layout
//! agree bit-for-bit); the renderer rasterizes those glyphs at
//! physical size into its atlas. Shadows/gradients ride along later
//! behind the same `DrawCmd` shape. This is the integration point
//! the runnable examples drive through the real wgpu pipeline.

use std::collections::HashMap;

use rs_render::display_list::{DrawCmd, RoundedRect};
use rs_render::text::TextEngine;
use rs_style::computed::ComputedStyle;

use crate::Rect;
use crate::layout::{align_of, text_style_of};
use crate::node::{Node, NodeArena, NodeId, NodeKind};

/// Build display commands for every node that has a rect, a
/// non-transparent background, or a visible border. Order is
/// preorder (parents paint below children — spec §9 z-order).
///
/// `engine` shapes text runs (M3): a text node's glyphs are shaped
/// at its laid-out width, so a layout pass followed by paint with
/// the same engine produces zero extra shaping runs for unchanged
/// text (the cache key includes the width).
pub fn paint_snapshot(
    arena: &NodeArena,
    styles: &HashMap<NodeId, ComputedStyle>,
    rects: &HashMap<NodeId, Rect>,
    engine: &mut TextEngine,
) -> Vec<DrawCmd> {
    let mut out = Vec::new();
    for id in arena.preorder() {
        let Some(rect) = rects.get(&id) else { continue };
        let Some(style) = styles.get(&id) else {
            continue;
        };
        if let Some(node) = arena.get(id) {
            emit_text(node, style, rect, engine, &mut out);
        }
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

/// Emit one `TextRun` for a text node at its content-box origin:
/// laid-out rect minus left/top padding+border. Padding percentages
/// resolve against parent width in CSS — approximating with the
/// node's own width here (padding on text nodes is rare; layout
/// itself resolves percentages correctly inside Taffy).
fn emit_text(
    node: &Node,
    style: &ComputedStyle,
    rect: &Rect,
    engine: &mut TextEngine,
    out: &mut Vec<DrawCmd>,
) {
    let NodeKind::Text(text) = &node.kind else {
        return;
    };
    if text.is_empty() || rect.width <= 0.0 || rect.height <= 0.0 {
        return;
    }
    let inset_x = length_of(&style.padding[3], rect.width) + style.border_width[3].max(0.0);
    let inset_y = length_of(&style.padding[0], rect.width) + style.border_width[0].max(0.0);
    let content_w = (rect.width - inset_x).max(0.0);
    if content_w <= 0.0 {
        return;
    }
    let shaped = engine.shape(
        text,
        text_style_of(style),
        align_of(style.text_align),
        content_w,
    );
    if shaped.glyphs.is_empty() {
        return;
    }
    let alpha = style.opacity.clamp(0.0, 1.0);
    let mut color = style.color;
    color[3] *= alpha;
    if color[3] <= 0.0 {
        return;
    }
    out.push(DrawCmd::TextRun {
        x: rect.x + inset_x,
        y: rect.y + inset_y,
        glyphs: shaped.glyphs,
        color,
    });
}

fn length_of(l: &rs_style::values::Length, basis: f32) -> f32 {
    match l {
        rs_style::values::Length::Px(v) => *v,
        rs_style::values::Length::Percent(p) => basis * p / 100.0,
        rs_style::values::Length::Auto => 0.0,
    }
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
        let mut engine = TextEngine::new();
        let laid = compute_layout(&a, &styles, &mut engine, (800.0, 600.0));
        let cmds = paint_snapshot(&a, &styles, &laid.rects, &mut engine);
        assert_eq!(cmds.len(), 2, "card + item: {cmds:?}");
        match &cmds[0] {
            DrawCmd::RoundedRect { width, style, .. } => {
                assert!((width - 400.0).abs() < 0.5);
                assert_eq!(style.radius, 8.0);
                assert!(style.fill[3] > 0.99);
            }
            other => panic!("expected card rect first, got {other:?}"),
        }
    }

    #[test]
    fn text_node_emits_text_run_after_parent_rect() {
        let mut a = NodeArena::new();
        let root = a.create(NodeKind::element("div").with_classes(&["card"]), None);
        let _label = a.create(NodeKind::Text("Hello".to_string()), Some(root));
        // color inherits into the text node from .card (M2 cascade).
        let css = ".card{width:200px;color:#ffffff;background:#22223a}";
        let (rules, w) = parse_stylesheet(css, "p.css");
        assert!(w.is_empty(), "{w:?}");
        let styles = compute_styles(&a, &rules);
        let mut engine = TextEngine::new();
        let laid = compute_layout(&a, &styles, &mut engine, (800.0, 600.0));
        let cmds = paint_snapshot(&a, &styles, &laid.rects, &mut engine);
        assert_eq!(cmds.len(), 2, "card rect + text run: {cmds:?}");
        match &cmds[1] {
            DrawCmd::TextRun { glyphs, color, .. } => {
                assert!(!glyphs.is_empty());
                assert!(
                    color[0] > 0.99 && color[3] > 0.99,
                    "inherited white: {color:?}"
                );
            }
            other => panic!("expected text run, got {other:?}"),
        }
    }
}
