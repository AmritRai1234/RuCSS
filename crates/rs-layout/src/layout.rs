//! Computed style → Taffy tree → absolute rectangles (spec §9).
//!
//! The Taffy tree mirrors the arena but is *derived*: it is rebuilt
//! when structure changes and only `mark_dirty`-ed per node when a
//! layout-affecting computed value changes (spec §9: "Taffy dirty
//! marking only affected node"). Rectangles returned here are
//! absolute (parent offsets accumulated) because Taffy reports
//! parent-relative locations and paint/hit-testing want absolutes.

use std::collections::HashMap;

use rs_render::instrumentation::Counters;
use rs_style::computed::{
    AlignContent as CssAlignContent, AlignItems as CssAlignItems, ComputedStyle,
    Display as CssDisplay, FlexDirection as CssFlexDirection, FlexWrap as CssFlexWrap, GridTrack,
    JustifyContent as CssJustifyContent, Overflow as CssOverflow, Position as CssPosition,
};
use rs_style::values::Length;
use taffy::TaffyTree;
use taffy::geometry::Point;
use taffy::geometry::Rect as TaffyRect;
use taffy::prelude::*;

use rs_render::text::{TextAlign as RenderTextAlign, TextEngine, TextStyle};

use crate::Rect;
use crate::node::{NodeArena, NodeId, NodeKind};

// Re-exported so callers (examples/tests) that already depend on
// rs-layout do not need a direct rs-render dep just to build a scene.
pub use rs_render::text::TextEngine as LayoutTextEngine;

/// Overall layout result (rebuild path): absolute rect per laid-out
/// node. `compute_layout` builds a fresh Taffy tree per call and is
/// kept as the *reference* implementation — `tree::LayoutTree` is
/// the persistent path, differentially fuzzed against this one.
pub struct LayoutResult {
    pub rects: HashMap<NodeId, Rect>,
    pub root_size: (f32, f32),
}

fn dim(l: Length) -> Dimension {
    match l {
        Length::Px(v) => length(v),
        Length::Percent(p) => percent(p / 100.0),
        Length::Auto => auto(),
    }
}

fn len_pct(l: Length) -> LengthPercentage {
    match l {
        Length::Px(v) => length(v),
        Length::Percent(p) => percent(p / 100.0),
        Length::Auto => length(0.0),
    }
}

fn len_pct_auto(l: Length) -> LengthPercentageAuto {
    match l {
        Length::Px(v) => length(v),
        Length::Percent(p) => percent(p / 100.0),
        Length::Auto => auto(),
    }
}

fn trbl(values: [Length; 4]) -> TaffyRect<LengthPercentage> {
    TaffyRect {
        top: len_pct(values[0]),
        right: len_pct(values[1]),
        bottom: len_pct(values[2]),
        left: len_pct(values[3]),
    }
}

fn trbl_auto(values: [Length; 4]) -> TaffyRect<LengthPercentageAuto> {
    TaffyRect {
        top: len_pct_auto(values[0]),
        right: len_pct_auto(values[1]),
        bottom: len_pct_auto(values[2]),
        left: len_pct_auto(values[3]),
    }
}

/// Map one computed style to a Taffy style. RuSS boxes are
/// border-box sizing (the M2 browser reference uses
/// `box-sizing: border-box`, and it is the least surprising default
/// for a UI toolkit: width includes padding/border).
pub(crate) fn to_taffy_style(s: &ComputedStyle) -> Style {
    let display = match s.display {
        CssDisplay::Flex => taffy::style::Display::Flex,
        CssDisplay::Grid => taffy::style::Display::Grid,
        CssDisplay::None => taffy::style::Display::None,
        CssDisplay::Block => taffy::style::Display::Block,
    };
    let mut style = Style {
        display,
        box_sizing: if s.box_sizing_content {
            BoxSizing::ContentBox
        } else {
            BoxSizing::BorderBox
        },
        flex_direction: match s.flex_direction {
            CssFlexDirection::Row => taffy::FlexDirection::Row,
            CssFlexDirection::RowReverse => taffy::FlexDirection::RowReverse,
            CssFlexDirection::Column => taffy::FlexDirection::Column,
            CssFlexDirection::ColumnReverse => taffy::FlexDirection::ColumnReverse,
        },
        justify_content: match s.justify_content {
            CssJustifyContent::Normal => taffy::JustifyContent::NORMAL,
            CssJustifyContent::FlexStart => taffy::JustifyContent::FLEX_START,
            CssJustifyContent::FlexEnd => taffy::JustifyContent::FLEX_END,
            CssJustifyContent::Center => taffy::JustifyContent::CENTER,
            CssJustifyContent::SpaceBetween => taffy::JustifyContent::SPACE_BETWEEN,
            CssJustifyContent::SpaceAround => taffy::JustifyContent::SPACE_AROUND,
            CssJustifyContent::SpaceEvenly => taffy::JustifyContent::SPACE_EVENLY,
            CssJustifyContent::Stretch => taffy::JustifyContent::STRETCH,
        },
        align_items: match s.align_items {
            CssAlignItems::Normal => taffy::AlignItems::NORMAL,
            CssAlignItems::Stretch => taffy::AlignItems::STRETCH,
            CssAlignItems::FlexStart => taffy::AlignItems::FLEX_START,
            CssAlignItems::FlexEnd => taffy::AlignItems::FLEX_END,
            CssAlignItems::Center => taffy::AlignItems::CENTER,
            CssAlignItems::Baseline => taffy::AlignItems::BASELINE,
        },
        position: match s.position {
            CssPosition::Static => taffy::style::Position::Static,
            CssPosition::Relative => taffy::style::Position::Relative,
            CssPosition::Absolute => taffy::style::Position::Absolute,
        },
        overflow: Point {
            x: match s.overflow_x {
                CssOverflow::Visible => taffy::style::Overflow::Visible,
                CssOverflow::Hidden => taffy::style::Overflow::Hidden,
                CssOverflow::Scroll => taffy::style::Overflow::Scroll,
            },
            y: match s.overflow_y {
                CssOverflow::Visible => taffy::style::Overflow::Visible,
                CssOverflow::Hidden => taffy::style::Overflow::Hidden,
                CssOverflow::Scroll => taffy::style::Overflow::Scroll,
            },
        },
        gap: Size {
            width: length(s.column_gap),
            height: length(s.row_gap),
        },
        size: Size {
            width: dim(s.width),
            height: dim(s.height),
        },
        min_size: Size {
            width: len_pct_auto(s.min_width),
            height: len_pct_auto(s.min_height),
        },
        // `none` max parses as Length::Auto in our value model;
        // Taffy Auto max-size = unbounded, which matches.
        max_size: Size {
            width: len_pct_auto(s.max_width),
            height: len_pct_auto(s.max_height),
        },
        margin: trbl_auto(s.margin),
        padding: trbl(s.padding),
        border: TaffyRect {
            top: length(s.border_width[0]),
            right: length(s.border_width[1]),
            bottom: length(s.border_width[2]),
            left: length(s.border_width[3]),
        },
        flex_grow: s.flex_grow,
        flex_shrink: s.flex_shrink,
        flex_basis: dim(s.flex_basis),
        flex_wrap: match s.flex_wrap {
            CssFlexWrap::NoWrap => taffy::FlexWrap::NoWrap,
            CssFlexWrap::Wrap => taffy::FlexWrap::Wrap,
            CssFlexWrap::WrapReverse => taffy::FlexWrap::WrapReverse,
        },
        align_content: match s.align_content {
            CssAlignContent::Normal => taffy::AlignContent::NORMAL,
            CssAlignContent::Stretch => taffy::AlignContent::STRETCH,
            CssAlignContent::FlexStart => taffy::AlignContent::FLEX_START,
            CssAlignContent::FlexEnd => taffy::AlignContent::FLEX_END,
            CssAlignContent::Center => taffy::AlignContent::CENTER,
            CssAlignContent::SpaceBetween => taffy::AlignContent::SPACE_BETWEEN,
            CssAlignContent::SpaceAround => taffy::AlignContent::SPACE_AROUND,
            CssAlignContent::SpaceEvenly => taffy::AlignContent::SPACE_EVENLY,
            CssAlignContent::Baseline => taffy::AlignContent::NORMAL,
        },
        inset: TaffyRect {
            top: len_pct_auto(s.inset[0]),
            right: len_pct_auto(s.inset[1]),
            bottom: len_pct_auto(s.inset[2]),
            left: len_pct_auto(s.inset[3]),
        },
        grid_template_columns: s
            .grid_template_columns
            .iter()
            .map(|t| taffy::GridTemplateComponent::Single(taffy_track(t)))
            .collect(),
        grid_template_rows: s
            .grid_template_rows
            .iter()
            .map(|t| taffy::GridTemplateComponent::Single(taffy_track(t)))
            .collect(),
        ..Default::default()
    };
    // CSS `margin: auto` centering in flex/block: Taffy handles
    // LengthPercentageAuto::Auto margins; nothing extra needed.
    let _ = &mut style;
    style
}

/// Computed (CSS) font properties → render `TextStyle`. `line_height`
/// in computed style is a MULTIPLIER (see rs-style); the renderer's
/// `TextStyle::line_height` is absolute px, so multiply here.
pub fn text_style_of(cs: &ComputedStyle) -> TextStyle {
    TextStyle {
        font_size: cs.font_size,
        font_weight: cs.font_weight,
        line_height: cs.font_size * cs.line_height,
        letter_spacing: cs.letter_spacing,
    }
}

/// rs-style text-align → renderer text-align. J (`justify`) maps to
/// Start for now (cosmic Align::Justified is a later refinement).
pub fn align_of(a: rs_style::computed::TextAlign) -> RenderTextAlign {
    use rs_style::computed::TextAlign as Css;
    match a {
        Css::Start | Css::Left => RenderTextAlign::Start,
        Css::Center => RenderTextAlign::Center,
        Css::End | Css::Right => RenderTextAlign::End,
    }
}

fn taffy_track(t: &GridTrack) -> taffy::TrackSizingFunction {
    use taffy::prelude::{
        FromFr, FromLength, FromPercent, TaffyAuto, TaffyMaxContent, TaffyMinContent,
    };
    match t {
        GridTrack::Fixed(Length::Px(v)) => taffy::TrackSizingFunction::from_length(*v),
        GridTrack::Fixed(Length::Percent(p)) => taffy::TrackSizingFunction::from_percent(p / 100.0),
        GridTrack::Fixed(Length::Auto) => taffy::TrackSizingFunction::AUTO,
        GridTrack::Fraction(f) => taffy::TrackSizingFunction::from_fr(*f),
        GridTrack::Auto => taffy::TrackSizingFunction::AUTO,
        GridTrack::MinContent => taffy::TrackSizingFunction::MIN_CONTENT,
        GridTrack::MaxContent => taffy::TrackSizingFunction::MAX_CONTENT,
        GridTrack::MinMax(lo, hi) => taffy::TrackSizingFunction {
            min: min_track(lo),
            max: max_track(hi),
        },
    }
}

fn min_track(t: &GridTrack) -> taffy::MinTrackSizingFunction {
    use taffy::prelude::{FromLength, FromPercent, TaffyAuto, TaffyMinContent};
    match t {
        GridTrack::Fixed(Length::Px(v)) => taffy::MinTrackSizingFunction::from_length(*v),
        GridTrack::Fixed(Length::Percent(p)) => {
            taffy::MinTrackSizingFunction::from_percent(p / 100.0)
        }
        GridTrack::MinContent => taffy::MinTrackSizingFunction::MIN_CONTENT,
        _ => taffy::MinTrackSizingFunction::AUTO,
    }
}

fn max_track(t: &GridTrack) -> taffy::MaxTrackSizingFunction {
    use taffy::prelude::{FromFr, FromLength, FromPercent, TaffyAuto, TaffyMaxContent};
    match t {
        GridTrack::Fixed(Length::Px(v)) => taffy::MaxTrackSizingFunction::from_length(*v),
        GridTrack::Fixed(Length::Percent(p)) => {
            taffy::MaxTrackSizingFunction::from_percent(p / 100.0)
        }
        GridTrack::Fraction(f) => taffy::MaxTrackSizingFunction::from_fr(*f),
        GridTrack::MaxContent => taffy::MaxTrackSizingFunction::MAX_CONTENT,
        _ => taffy::MaxTrackSizingFunction::AUTO,
    }
}

/// Build a Taffy tree from the arena + computed styles and lay it
/// out in a definite `available` size (the window/root box).
/// `display: none` subtrees contribute no box. Text leaves are
/// measured by `engine` (see module docs); element leaves with no
/// children measure as zero content, as before.
pub fn compute_layout(
    arena: &NodeArena,
    styles: &HashMap<NodeId, ComputedStyle>,
    engine: &mut TextEngine,
    available: (f32, f32),
) -> LayoutResult {
    compute_layout_counted(arena, styles, engine, available, &mut Counters::new())
}

/// [`compute_layout`] with an explicit per-instance counter (M5):
/// increments `counters.layout_passes` once per call, along the
/// same always-on instrumentation path as before — but the
/// counter now belongs to the caller, so tests assert absolute
/// numbers in parallel instead of deltas against a global.
pub fn compute_layout_counted(
    arena: &NodeArena,
    styles: &HashMap<NodeId, ComputedStyle>,
    engine: &mut TextEngine,
    available: (f32, f32),
    counters: &mut Counters,
) -> LayoutResult {
    counters.inc_layout_pass();
    // NodeContext = arena NodeId for text leaves, so the measure
    // closure can find the node's text + computed style.
    let mut tree: TaffyTree<NodeId> = TaffyTree::new();
    // Rounding is OFF here: layout works in logical px and Taffy
    // rounds in its own units, which would snap to logical pixels —
    // wrong on a 2x display. Production rounding happens at paint /
    // upload time where the physical scale factor is known (M3:
    // glyphs rasterize at physical size; M1's SDF already draws in
    // physical space). Boundary tests tolerate sub-pixel fractions.
    tree.disable_rounding();
    let mut map: HashMap<NodeId, taffy::NodeId> = HashMap::new(); // arena -> taffy

    fn build(
        arena: &NodeArena,
        styles: &HashMap<NodeId, ComputedStyle>,
        tree: &mut TaffyTree<NodeId>,
        map: &mut HashMap<NodeId, taffy::NodeId>,
        id: NodeId,
    ) -> Option<taffy::NodeId> {
        let node = arena.get(id)?;
        let style = styles.get(&id).cloned().unwrap_or_default();
        if style.display == CssDisplay::None {
            return None;
        }
        if matches!(node.kind, NodeKind::Text(_)) {
            // Text leaf: carries its own computed style (width /
            // height / margins / padding on the text node itself are
            // meaningful) + arena id as context for the measure fn.
            let leaf = tree
                .new_leaf_with_context(to_taffy_style(&style), id)
                .ok()?;
            map.insert(id, leaf);
            return Some(leaf);
        }
        let mut child_ids = Vec::new();
        for child in &node.children {
            if let Some(t) = build(arena, styles, tree, map, *child) {
                child_ids.push(t);
            }
        }
        let t = tree
            .new_with_children(to_taffy_style(&style), &child_ids)
            .ok()?;
        map.insert(id, t);
        Some(t)
    }

    let root_id = match arena.root() {
        Some(r) => r,
        None => {
            return LayoutResult {
                rects: HashMap::new(),
                root_size: available,
            };
        }
    };
    // A display:none root has no box at all (and neither does its
    // subtree): the empty result. The persistent LayoutTree mirrors
    // this (sync_structure tears down on a none root), and paint
    // skips nodes without rects either way.
    if styles
        .get(&root_id)
        .is_some_and(|st| st.display == CssDisplay::None)
    {
        return LayoutResult {
            rects: HashMap::new(),
            root_size: (0.0, 0.0),
        };
    }
    let taffy_root = match build(arena, styles, &mut tree, &mut map, root_id) {
        Some(t) => t,
        None => {
            return LayoutResult {
                rects: HashMap::new(),
                root_size: available,
            };
        }
    };
    // Block roots get an anonymous canvas wrapper, mirroring how a
    // browser lays the root element out inside <body>: Taffy treats
    // the tree root as a BFC root with margin collapsing disabled at
    // its edges, so without the wrapper a block root's last child's
    // bottom margin (and its own top margin collapsing with its
    // first child) could not collapse out of the root box the way
    // Chromium collapses them through <body> (CSS2 §8.3.1). The
    // canvas absorbs those escaped margins; the arena root's rect
    // is unaffected except for now being CSS-correct. Non-block
    // roots (flex/grid) have no margin collapsing to fix and are
    // laid out directly as before. The wrapper is not in `map`, so
    // it never appears in `rects`.
    let taffy_root = if styles
        .get(&root_id)
        .is_none_or(|s| s.display == CssDisplay::Block)
    {
        match tree.new_with_children(
            Style {
                display: taffy::style::Display::Block,
                ..Default::default()
            },
            &[taffy_root],
        ) {
            Ok(w) => w,
            Err(_) => taffy_root,
        }
    } else {
        taffy_root
    };

    let known = Size {
        width: AvailableSpace::Definite(available.0),
        height: AvailableSpace::Definite(available.1),
    };
    // Measure closure: Taffy calls this for leaf nodes with a node
    // context (our text leaves). Text is shaped at the content-box
    // width Taffy gives us (available minus padding/border, or a
    // known width); `compute_leaf_layout` then adds padding/border
    // back and clamps — so the closure returns CONTENT size only.
    // (M5 replaces this rebuild-per-call tree with a persistent one
    // + mark_dirty — deadline from the m2.1 review.)
    let engine_ref = engine;
    let _ = tree.compute_layout_with_measure(taffy_root, known, move |input, _tid, ctx, style| {
        let arena_id = ctx.copied();
        let Some(arena_id) = arena_id else {
            // Element leaf (no context): zero content, style still
            // applies (padding/border/explicit size) via the leaf fn.
            return taffy::compute_leaf_layout(input, style, |_, _| 0.0, |_, _| Size::ZERO);
        };
        let Some(node) = arena.get(arena_id) else {
            return taffy::compute_leaf_layout(input, style, |_, _| 0.0, |_, _| Size::ZERO);
        };
        let NodeKind::Text(text) = &node.kind else {
            return taffy::compute_leaf_layout(input, style, |_, _| 0.0, |_, _| Size::ZERO);
        };
        let cs_ref = styles.get(&arena_id);
        let cs_owned;
        let cs = match cs_ref {
            Some(s) => s,
            None => {
                cs_owned = ComputedStyle::default();
                &cs_owned
            }
        };
        let width = input
            .known_dimensions
            .width
            .or(match input.available_space.width {
                AvailableSpace::Definite(w) => Some(w),
                AvailableSpace::MinContent | AvailableSpace::MaxContent => None,
            });
        let available_width = width.map_or(f32::INFINITY, |w| w.max(0.0));
        let text_style = text_style_of(cs);
        let shaped = engine_ref.shape(text, text_style, align_of(cs.text_align), available_width);
        taffy::compute_leaf_layout(
            input,
            style,
            |_, _| 0.0,
            |known, _avail| {
                known.unwrap_or(Size {
                    width: shaped.width,
                    height: shaped.height,
                })
            },
        )
    });

    // Invert map and accumulate absolute offsets (Taffy locations
    // are parent-relative).
    let mut arena_of: HashMap<taffy::NodeId, NodeId> = HashMap::new();
    for (a, t) in &map {
        arena_of.insert(*t, *a);
    }
    let mut rects: HashMap<NodeId, Rect> = HashMap::new();
    fn accumulate(
        tree: &TaffyTree<NodeId>,
        arena_of: &HashMap<taffy::NodeId, NodeId>,
        t: taffy::NodeId,
        origin_x: f32,
        origin_y: f32,
        rects: &mut HashMap<NodeId, Rect>,
    ) {
        let layout = match tree.layout(t) {
            Ok(l) => l,
            Err(_) => return,
        };
        let abs = Rect::new(
            origin_x + layout.location.x,
            origin_y + layout.location.y,
            layout.size.width,
            layout.size.height,
        );
        if let Some(a) = arena_of.get(&t) {
            rects.insert(*a, abs);
        }
        let children = tree.children(t).unwrap_or_default();
        for c in children {
            accumulate(tree, arena_of, c, abs.x, abs.y, rects);
        }
    }
    accumulate(&tree, &arena_of, taffy_root, 0.0, 0.0, &mut rects);

    let root_size = rects
        .get(&root_id)
        .map_or(available, |r| (r.width, r.height));
    LayoutResult { rects, root_size }
}

/// Re-mark layout-dirty nodes on a *persistent* Taffy tree. M2
/// builds fresh trees per `compute_layout` call; this helper is the
/// documented incremental path (M5/M6) and is exercised by tests via
/// `TaffyTree::mark_dirty` semantics on a hand-built tree.
pub fn mark_dirty(tree: &mut TaffyTree<NodeId>, node: taffy::NodeId) {
    let _ = tree.mark_dirty(node);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cascade::compute_styles;
    use crate::node::NodeKind;
    use rs_style::parse::parse_stylesheet;

    fn reference_layout() -> (
        NodeArena,
        std::collections::HashMap<NodeId, ComputedStyle>,
        NodeId,
        Vec<NodeId>,
    ) {
        // The Chromium reference (M2 instructions): flex row card.
        // .card{display:flex;gap:12px;padding:16px;width:400px}
        // .item{width:100px;height:40px}  in a 400-wide definite box.
        let mut a = NodeArena::new();
        let root = a.create(NodeKind::element("div").with_classes(&["card"]), None);
        let mut items = Vec::new();
        for _ in 0..3 {
            items.push(a.create(NodeKind::element("div").with_classes(&["item"]), Some(root)));
        }
        let css =
            ".card{display:flex;gap:12px;padding:16px;width:400px} .item{width:100px;height:40px}";
        let (rules, warnings, _kf) = parse_stylesheet(css, "ref.css");
        assert!(warnings.is_empty(), "{warnings:?}");
        let styles = compute_styles(&a, &rules);
        (a, styles, root, items)
    }

    /// Chromium headless reference (getBoundingClientRect, read on
    /// the builder machine): root {0,0,400,72}, items at
    /// (16,16,100,40), (128,16,100,40), (240,16,100,40).
    #[test]
    fn layout_matches_chromium_reference() {
        let (a, styles, root, items) = reference_layout();
        let out = compute_layout(&a, &styles, &mut TextEngine::new(), (800.0, 600.0));
        let near = |v: f32, expect: f32| (v - expect).abs() < 0.5;
        let r = out.rects[&root];
        assert!(near(r.x, 0.0) && near(r.y, 0.0), "root pos {r:?}");
        assert!(near(r.width, 400.0), "root width {}", r.width);
        assert!(near(r.height, 72.0), "root height {}", r.height);
        let expect_x = [16.0, 128.0, 240.0];
        for (item, ex) in items.iter().zip(expect_x) {
            let ir = out.rects[item];
            assert!(near(ir.x, ex), "item x {} != {ex}", ir.x);
            assert!(near(ir.y, 16.0), "item y {}", ir.y);
            assert!(near(ir.width, 100.0), "item w {}", ir.width);
            assert!(near(ir.height, 40.0), "item h {}", ir.height);
        }
    }

    #[test]
    fn column_flex_and_justify_center() {
        let mut a = NodeArena::new();
        let root = a.create(NodeKind::element("div").with_classes(&["col"]), None);
        let kid = a.create(NodeKind::element("div").with_classes(&["kid"]), Some(root));
        let css = ".col{display:flex;flex-direction:column;justify-content:center;width:200px;height:200px} .kid{width:50px;height:50px}";
        let (rules, w, _kf) = parse_stylesheet(css, "t.css");
        assert!(w.is_empty(), "{w:?}");
        let styles = compute_styles(&a, &rules);
        let out = compute_layout(&a, &styles, &mut TextEngine::new(), (800.0, 600.0));
        let kr = out.rects[&kid];
        assert!((kr.y - 75.0).abs() < 0.5, "centered y {}", kr.y);
        assert!((kr.x).abs() < 0.5, "x {}", kr.x);
    }

    #[test]
    fn empty_arena_is_safe() {
        let a = NodeArena::new();
        let out = compute_layout(&a, &HashMap::new(), &mut TextEngine::new(), (10.0, 10.0));
        assert!(out.rects.is_empty());
    }
}
