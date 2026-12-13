//! Restyle by diff (spec §11, M4): after a stylesheet reload, recompute
//! every node's computed style and compare against the previous map.
//! Only nodes whose style actually changed get dirty flags, and only
//! in the category the changed fields belong to:
//!
//! - a `color`/`background` edit is **paint-only** — it must not cost a
//!   layout pass (the M4 acceptance test asserts
//!   `counters.layout_passes()` does not move);
//! - a `padding`/`width`/font edit is **layout** (and therefore paint);
//! - an `opacity`/`transform` edit is **composite-only**.
//!
//! Interaction state (`:hover`/`:active`/`:focus` flags on the arena
//! nodes) is never touched here, so it survives a stylesheet swap by
//! construction — `compute_styles` simply re-reads it during matching.
//!
//! Counters live on [`RestyleStats`], returned per apply, so tests can
//! assert per-instance numbers without process-global state (the
//! M3.1 shaping-counter lesson).

use std::collections::HashMap;

use rs_style::{ComputedStyle, DirtyFlags};

use crate::cascade::compute_styles;
use crate::node::{NodeArena, NodeId};

/// Outcome of one [`apply_styles`] call.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RestyleStats {
    /// Total reloads applied (this counter is cumulative across calls
    /// when threaded through [`apply_styles_with_stats`]).
    pub restyles: u64,
    /// Nodes whose computed style changed at all.
    pub changed_nodes: u64,
    /// Changed nodes that need a layout pass (layout category).
    pub layout_dirty_nodes: u64,
    /// Changed nodes needing paint but not layout.
    pub paint_only_nodes: u64,
    /// Changed nodes needing only a composite frame.
    pub composite_only_nodes: u64,
}

impl RestyleStats {
    /// True when at least one node needs a layout pass — i.e. the
    /// caller must re-run `compute_layout`. A color-only edit returns
    /// false here, which is how the demo app proves zero layout passes.
    pub fn needs_layout(self) -> bool {
        self.layout_dirty_nodes > 0
    }
}

/// Which dirty category a field-level diff falls into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    Layout,
    Paint,
    Composite,
}

/// Categorize every `ComputedStyle` field. Font properties are layout:
/// they change text metrics, which Taffy's measure function consumes.
pub fn categorize(old: &ComputedStyle, new: &ComputedStyle) -> Option<Category> {
    // --- layout-affecting ---
    if old.display != new.display
        || old.flex_direction != new.flex_direction
        || old.justify_content != new.justify_content
        || old.align_items != new.align_items
        || old.row_gap != new.row_gap
        || old.column_gap != new.column_gap
        || old.width != new.width
        || old.height != new.height
        || old.min_width != new.min_width
        || old.min_height != new.min_height
        || old.max_width != new.max_width
        || old.max_height != new.max_height
        || old.margin != new.margin
        || old.padding != new.padding
        || old.border_width != new.border_width
        || old.position != new.position
        || old.overflow_x != new.overflow_x
        || old.overflow_y != new.overflow_y
        || old.flex_grow != new.flex_grow
        || old.flex_shrink != new.flex_shrink
        || old.flex_basis != new.flex_basis
        || old.align_content != new.align_content
        || old.flex_wrap != new.flex_wrap
        || old.inset != new.inset
        || old.box_sizing_content != new.box_sizing_content
        || old.grid_template_columns != new.grid_template_columns
        || old.grid_template_rows != new.grid_template_rows
        || old.font_size != new.font_size
        || old.font_weight != new.font_weight
        || old.font_family != new.font_family
        || old.line_height != new.line_height
        || old.text_align != new.text_align
        || old.letter_spacing != new.letter_spacing
    {
        return Some(Category::Layout);
    }
    // --- paint-only ---
    if old.background != new.background
        || old.color != new.color
        || old.border_color != new.border_color
        || old.border_radius != new.border_radius
        || old.box_shadow != new.box_shadow
    {
        return Some(Category::Paint);
    }
    // --- composite-only ---
    // M6: cursor/pointer-events/z-index need a fresh hit test, not a
    // layout or paint pass — they ride the frame as composite work.
    if old.cursor != new.cursor
        || old.pointer_events != new.pointer_events
        || old.z_index != new.z_index
        || old.opacity != new.opacity
        || old.transform != new.transform
        || old.scale != new.scale
        || old.translate != new.translate
        || old.rotate != new.rotate
        || old.transition != new.transition
        // M7: animation declarations themselves are composite
        // bookkeeping — the engine (re)syncs on the frame after
        // the restyle; changing them never relayouts or repaints.
        || old.transform_origin != new.transform_origin
        || old.transition_property != new.transition_property
        || old.transition_duration != new.transition_duration
        || old.transition_timing_function != new.transition_timing_function
        || old.transition_delay != new.transition_delay
        || old.animation != new.animation
        || old.animation_name != new.animation_name
        || old.animation_duration != new.animation_duration
        || old.animation_timing_function != new.animation_timing_function
        || old.animation_delay != new.animation_delay
        || old.animation_iteration_count != new.animation_iteration_count
        || old.animation_direction != new.animation_direction
        || old.animation_fill_mode != new.animation_fill_mode
    {
        return Some(Category::Composite);
    }
    // Custom properties feed var() resolution during the cascade, so a
    // change that reaches here had no visible effect on this node.
    None
}

/// Recompute styles from `rules`, diff against `old_styles`, mark dirty
/// flags on `arena` nodes, and return the new style map plus stats.
///
/// `stats.restyles` is incremented (thread a running total through
/// successive calls); the per-node counters describe THIS call.
pub fn apply_styles_with_stats(
    arena: &mut NodeArena,
    old_styles: &HashMap<NodeId, ComputedStyle>,
    rules: &[rs_style::StyleRuleOwned],
    stats: &mut RestyleStats,
) -> HashMap<NodeId, ComputedStyle> {
    let new_styles = compute_styles(arena, rules);
    stats.restyles += 1;
    for id in arena.preorder() {
        let changed = match (old_styles.get(&id), new_styles.get(&id)) {
            (Some(old), Some(new)) => categorize(old, new),
            // Node appeared/disappeared from the map (e.g. display:none
            // flip changes which nodes get entries): treat as layout.
            (None, Some(_)) | (Some(_), None) => Some(Category::Layout),
            (None, None) => None,
        };
        let Some(category) = changed else { continue };
        stats.changed_nodes += 1;
        let Some(node) = arena.get_mut(id) else {
            continue;
        };
        match category {
            Category::Layout => {
                node.mark_layout_dirty();
                stats.layout_dirty_nodes += 1;
            }
            Category::Paint => {
                node.mark_paint_dirty();
                stats.paint_only_nodes += 1;
            }
            Category::Composite => {
                node.mark_composite_dirty();
                stats.composite_only_nodes += 1;
            }
        }
    }
    new_styles
}

/// One-shot convenience: [`apply_styles_with_stats`] with fresh stats.
pub fn apply_styles(
    arena: &mut NodeArena,
    old_styles: &HashMap<NodeId, ComputedStyle>,
    rules: &[rs_style::StyleRuleOwned],
) -> (HashMap<NodeId, ComputedStyle>, RestyleStats) {
    let mut stats = RestyleStats::default();
    let styles = apply_styles_with_stats(arena, old_styles, rules, &mut stats);
    (styles, stats)
}

/// Union dirty flags over the whole arena (for tests and the demo's
/// "anything to redraw?" check).
pub fn union_dirty(arena: &NodeArena) -> DirtyFlags {
    let mut flags = DirtyFlags::clean();
    for id in arena.preorder() {
        if let Some(node) = arena.get(id) {
            flags.layout |= node.dirty.layout;
            flags.paint |= node.dirty.paint;
            flags.composite |= node.dirty.composite;
        }
    }
    flags
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::NodeKind;
    use rs_style::parse_stylesheet;

    fn demo_tree() -> (NodeArena, NodeId, NodeId) {
        let mut arena = NodeArena::new();
        let root = arena.create(NodeKind::element("div").with_class("card"), None);
        let kid = arena.create(NodeKind::element("div").with_class("kid"), Some(root));
        (arena, root, kid)
    }

    fn styles_for(_arena: &NodeArena, css: &str) -> Vec<rs_style::StyleRuleOwned> {
        let (rules, warnings, _kf) = parse_stylesheet(css, "test.css");
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        rules
    }

    #[test]
    fn color_edit_is_paint_only_and_needs_no_layout() {
        let (mut arena, root, _kid) = demo_tree();
        let rules1 = styles_for(&arena, ".card { background-color: #112233; }");
        let old = compute_styles(&arena, &rules1);
        let rules2 = styles_for(&arena, ".card { background-color: #445566; }");
        let (_new, stats) = apply_styles(&mut arena, &old, &rules2);
        assert_eq!(stats.restyles, 1);
        assert_eq!(stats.changed_nodes, 1, "only .card changed");
        assert!(!stats.needs_layout(), "color edit must not need layout");
        assert_eq!(stats.paint_only_nodes, 1);
        let flags = arena.get(root).unwrap().dirty;
        assert!(flags.paint && !flags.layout && !flags.composite);
        assert!(union_dirty(&arena).paint);
        assert!(!union_dirty(&arena).layout);
    }

    #[test]
    fn padding_edit_is_layout_dirty() {
        let (mut arena, root, _kid) = demo_tree();
        let rules1 = styles_for(&arena, ".card { padding: 4px; }");
        let old = compute_styles(&arena, &rules1);
        let rules2 = styles_for(&arena, ".card { padding: 24px; }");
        let (_new, stats) = apply_styles(&mut arena, &old, &rules2);
        assert!(stats.needs_layout(), "padding edit must need layout");
        assert_eq!(stats.layout_dirty_nodes, 1);
        let flags = arena.get(root).unwrap().dirty;
        assert!(flags.layout && flags.paint, "layout implies paint");
    }

    #[test]
    fn opacity_edit_is_composite_only() {
        let (mut arena, root, _kid) = demo_tree();
        let rules1 = styles_for(&arena, ".card { opacity: 1; }");
        let old = compute_styles(&arena, &rules1);
        let rules2 = styles_for(&arena, ".card { opacity: 0.5; }");
        let (_new, stats) = apply_styles(&mut arena, &old, &rules2);
        assert_eq!(stats.composite_only_nodes, 1);
        assert!(!stats.needs_layout());
        let flags = arena.get(root).unwrap().dirty;
        assert!(flags.composite && !flags.layout && !flags.paint);
    }

    #[test]
    fn unchanged_stylesheet_changes_nothing() {
        let (mut arena, _root, _kid) = demo_tree();
        let rules = styles_for(&arena, ".card { background-color: #112233; padding: 8px; }");
        let old = compute_styles(&arena, &rules);
        let (_new, stats) = apply_styles(&mut arena, &old, &rules);
        assert_eq!(stats.changed_nodes, 0);
        assert!(!union_dirty(&arena).any());
    }

    #[test]
    fn interaction_state_survives_reload() {
        let (mut arena, root, _kid) = demo_tree();
        arena.get_mut(root).unwrap().interaction.hovered = true;
        arena.get_mut(root).unwrap().interaction.focused = true;
        let rules1 = styles_for(&arena, ".card { background-color: #112233; }");
        let old = compute_styles(&arena, &rules1);
        // Reload with different colors; hover/focus must be untouched
        // and the :hover rule must still match afterwards.
        let rules2 = styles_for(
            &arena,
            ".card { background-color: #112233; } .card:hover { background-color: #99aabb; }",
        );
        let new = compute_styles(&arena, &rules2);
        let hovered_bg = new.get(&root).unwrap().background;
        assert!(
            hovered_bg[0] > 0.3,
            ":hover must still match after reload, bg={hovered_bg:?}"
        );
        let (_n, _s) = apply_styles(&mut arena, &old, &rules2);
        let node = arena.get(root).unwrap();
        assert!(node.interaction.hovered && node.interaction.focused);
    }
}
