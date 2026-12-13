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

/// Fragment cache key: everything that determines a node's
/// *local* paint content, deliberately excluding position.
/// A moved box (parent reflow) must cost zero fragment rebuilds —
/// position is applied at composition (design note, M5).
#[derive(PartialEq)]
enum FragKey {
    /// No visible paint (transparent, no border / no text).
    Empty,
    /// Element box fill+border at local (0,0).
    Box {
        width: f32,
        height: f32,
        radius: f32,
        fill: [f32; 4],
        border_color: [f32; 4],
        border_width: f32,
    },
    /// Text run at local content origin. `key` is the cheap
    /// (text, style, width) fingerprint compared BEFORE shaping —
    /// see `text_frag_key`.
    Text {
        key: TextFragKey,
        glyphs: Vec<rs_render::text::PlacedGlyph>,
        color: [f32; 4],
        inset_x: f32,
        inset_y: f32,
    },
}

/// Cheap fingerprint of everything that determines a text
/// fragment's local content. Comparing this first means unchanged
/// text nodes never reach the shaping engine during paint — the
/// bounded-LRU thrash (999 texts > 512 entries) can't happen here.
#[derive(Clone, PartialEq)]
struct TextFragKey {
    text: String,
    style: rs_render::text::TextStyle,
    align: rs_render::text::TextAlign,
    content_w_bits: u32,
    color: [f32; 4],
    inset_x: f32,
    inset_y: f32,
}

/// Per-node paint cache (M5): fragments stored in LOCAL
/// coordinates, keyed by content+style+size. `paint` composes the
/// display list by translating each fragment to the node's laid-out
/// position. `fragments_rebuilt` counts cache misses — the spec
/// §13 "what did NOT update" evidence: moving a parent rebuilds
/// zero descendant fragments.
#[derive(Default)]
pub struct PaintCache {
    /// (node, 0=text | 1=box): a node can emit both (a `*` rule can
    /// give a text node a background), so slots are per-kind.
    frags: HashMap<(NodeId, u8), FragKey>,
    fragments_rebuilt: u64,
}

impl PaintCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Fragment rebuilds so far (cache misses, including first paint).
    pub fn fragments_rebuilt(&self) -> u64 {
        self.fragments_rebuilt
    }

    /// Forget fragments for nodes that no longer exist.
    pub fn retain_alive(&mut self, arena: &NodeArena) {
        self.frags.retain(|(id, _), _| arena.get(*id).is_some());
    }

    /// Compose the full display list from cached local fragments,
    /// rebuilding only fragments whose key changed. Same output
    /// order as [`paint_snapshot`]: per node, text first, then box.
    pub fn paint(
        &mut self,
        arena: &NodeArena,
        styles: &HashMap<NodeId, ComputedStyle>,
        rects: &HashMap<NodeId, Rect>,
        engine: &mut TextEngine,
    ) -> Vec<DrawCmd> {
        let mut out = Vec::with_capacity(self.frags.len());
        for id in arena.preorder() {
            let Some(rect) = rects.get(&id) else { continue };
            let Some(style) = styles.get(&id) else {
                continue;
            };
            let Some(node) = arena.get(id) else { continue };
            // Text fragment (local origin at content-box inset).
            if matches!(node.kind, NodeKind::Text(_))
                && let Some(cheap) = text_cheap_key(node, style, rect)
            {
                let cached = matches!(
                    self.frags.get(&(id, 0)),
                    Some(FragKey::Text { key, .. }) if *key == cheap
                );
                let frag = if cached {
                    self.frags.get(&(id, 0)).expect("checked above")
                } else {
                    let key = text_frag_key(node, &cheap, engine);
                    self.frag(id, 0, key)
                };
                if let FragKey::Text {
                    glyphs,
                    color,
                    inset_x,
                    inset_y,
                    ..
                } = frag
                {
                    out.push(DrawCmd::TextRun {
                        x: rect.x + inset_x,
                        y: rect.y + inset_y,
                        glyphs: glyphs.clone(),
                        color: *color,
                    });
                }
            }
            // Box fragment (local origin at the box corner).
            if rect.width > 0.0
                && rect.height > 0.0
                && (style.background[3] > 0.0
                    || style.border_width[0] > 0.0
                    || style.border_width[1] > 0.0
                    || style.border_width[2] > 0.0
                    || style.border_width[3] > 0.0)
            {
                let key = box_frag_key(style, rect);
                if let FragKey::Box {
                    width,
                    height,
                    radius,
                    fill,
                    border_color,
                    border_width,
                } = self.frag(id, 1, key)
                {
                    out.push(DrawCmd::RoundedRect {
                        x: rect.x,
                        y: rect.y,
                        width: *width,
                        height: *height,
                        style: RoundedRect {
                            radius: *radius,
                            fill: *fill,
                            border_color: *border_color,
                            border_width: *border_width,
                        },
                    });
                }
            }
        }
        out
    }

    fn frag(&mut self, id: NodeId, slot: u8, key: FragKey) -> &FragKey {
        let slot_key = (id, slot);
        let hit = matches!(self.frags.get(&slot_key), Some(old) if old == &key);
        if !hit {
            self.fragments_rebuilt += 1;
            self.frags.insert(slot_key, key);
        }
        self.frags.get(&slot_key).expect("fragment just inserted")
    }
}

fn box_frag_key(style: &ComputedStyle, rect: &Rect) -> FragKey {
    let has_bg = style.background[3] > 0.0;
    let border_w = style.border_width[0]
        .max(style.border_width[1])
        .max(style.border_width[2])
        .max(style.border_width[3]);
    if !has_bg && border_w <= 0.0 {
        return FragKey::Empty;
    }
    let alpha = style.opacity.clamp(0.0, 1.0);
    let mut fill = style.background;
    fill[3] *= alpha;
    let mut border_color = style.border_color;
    border_color[3] *= alpha;
    FragKey::Box {
        width: rect.width,
        height: rect.height,
        radius: style.border_radius[0],
        fill,
        border_color,
        border_width: if border_w > 0.0 { border_w } else { 0.0 },
    }
}

/// Cheap (text, style, align, width, color) fingerprint for a
/// text node — `None` when the node paints nothing. Computed
/// without touching the shaping engine.
fn text_cheap_key(node: &Node, style: &ComputedStyle, rect: &Rect) -> Option<TextFragKey> {
    let NodeKind::Text(text) = &node.kind else {
        return None;
    };
    if text.is_empty() || rect.width <= 0.0 || rect.height <= 0.0 {
        return None;
    }
    let inset_x = length_of(&style.padding[3], rect.width) + style.border_width[3].max(0.0);
    let inset_y = length_of(&style.padding[0], rect.width) + style.border_width[0].max(0.0);
    let content_w = (rect.width - inset_x).max(0.0);
    if content_w <= 0.0 {
        return None;
    }
    let alpha = style.opacity.clamp(0.0, 1.0);
    let mut color = style.color;
    color[3] *= alpha;
    if color[3] <= 0.0 {
        return None;
    }
    Some(TextFragKey {
        text: text.clone(),
        style: text_style_of(style),
        align: align_of(style.text_align),
        content_w_bits: content_w.to_bits(),
        color,
        inset_x,
        inset_y,
    })
}

/// Build the full text fragment from a verified cheap key:
/// shapes exactly this node (the only path that calls the engine).
fn text_frag_key(node: &Node, cheap: &TextFragKey, engine: &mut TextEngine) -> FragKey {
    if !matches!(node.kind, NodeKind::Text(_)) {
        return FragKey::Empty;
    }
    let content_w = f32::from_bits(cheap.content_w_bits);
    let shaped = engine.shape(&cheap.text, cheap.style, cheap.align, content_w);
    if shaped.glyphs.is_empty() {
        return FragKey::Empty;
    }
    FragKey::Text {
        key: cheap.clone(),
        glyphs: shaped.glyphs,
        color: cheap.color,
        inset_x: cheap.inset_x,
        inset_y: cheap.inset_y,
    }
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
    fn cache_output_matches_snapshot() {
        // M5: PaintCache composition must produce the same display
        // list as paint_snapshot for the same inputs (order, styles,
        // glyph placement) — and a second pass rebuilds nothing.
        let mut a = NodeArena::new();
        let root = a.create(NodeKind::element("div").with_classes(&["card"]), None);
        let _label = a.create(NodeKind::Text("Hello world".to_string()), Some(root));
        let _btn = a.create(
            NodeKind::element("button").with_classes(&["btn"]),
            Some(root),
        );
        let css = ".card{display:flex;gap:12px;padding:16px;width:400px;background:#302f4e;border-radius:8px;color:#ffffff} .btn{width:100px;height:40px;background:#4f46e5}";
        let (rules, w) = parse_stylesheet(css, "p.css");
        assert!(w.is_empty(), "{w:?}");
        let styles = compute_styles(&a, &rules);
        let mut engine = TextEngine::new();
        let laid = compute_layout(&a, &styles, &mut engine, (800.0, 600.0));
        // Snapshot with a fresh engine so both shape independently.
        let mut engine_snap = TextEngine::new();
        let want = paint_snapshot(&a, &styles, &laid.rects, &mut engine_snap);
        let mut cache = PaintCache::new();
        let got = cache.paint(&a, &styles, &laid.rects, &mut engine);
        assert_eq!(got.len(), want.len(), "same command count");
        for (g, wn) in got.iter().zip(&want) {
            assert_eq!(g, wn, "cache output must equal snapshot output");
        }
        let rebuilt = cache.fragments_rebuilt();
        let got2 = cache.paint(&a, &styles, &laid.rects, &mut engine);
        assert_eq!(got2, want);
        assert_eq!(
            cache.fragments_rebuilt(),
            rebuilt,
            "second paint of unchanged tree rebuilds zero fragments"
        );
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
