//! Persistent Taffy tree (milestone M5, spec §9).
//!
//! `compute_layout` rebuilds a fresh Taffy tree on every call —
//! simple and correct, but it means every text change re-measures
//! the world, contradicting the spec's "mark only the affected node
//! dirty" promise. [`LayoutTree`] is the long-lived mirror: built
//! once from the arena, then patched surgically —
//!
//! - style changes → `set_style` + `mark_dirty` on that one node;
//! - text changes → `mark_dirty` on the text leaf (measure re-runs
//!   only there, and only at the width Taffy asks for);
//! - insert/remove/reparent → structural patch mirroring the arena.
//!
//! The rebuild path stays as the reference implementation, and the
//! differential test (apply a few hundred seeded random mutations,
//! compare rects against a fresh rebuild after *each* step) is the
//! correctness net for the patching logic — any divergence is a bug.
//!
//! Measurement still goes through the text engine's cache, so an
//! unchanged text node at an unchanged width costs a cache hit even
//! inside a full-layout world; the persistent tree additionally
//! avoids re-running ancestors' measure functions.

use std::collections::HashMap;

use rs_style::computed::{ComputedStyle, Display as CssDisplay};
use taffy::TaffyTree;
use taffy::geometry::Size;
use taffy::prelude::*;

use rs_render::text::{TextAlign, TextEngine, TextStyle};

use crate::Rect;
use crate::layout::{align_of, text_style_of, to_taffy_style};
use crate::node::{NodeArena, NodeId, NodeKind};

/// Result of one persistent-tree layout pass.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TreeLayout {
    /// Absolute rect per live arena node that has a box.
    pub rects: HashMap<NodeId, Rect>,
    pub root_size: (f32, f32),
    /// How many arena nodes Taffy's layout actually visited this
    /// pass (nodes whose layout was recomputed because they or a
    /// descendant were dirty, plus dirty-path ancestors). The M5
    /// acceptance test asserts this stays on the changed path.
    pub nodes_visited: usize,
}

/// Long-lived Taffy mirror of a [`NodeArena`].
///
/// Ownership discipline: the tree keeps no borrows of the arena or
/// styles. Callers drive it explicitly — `new`/`sync_structure`
/// after arena mutations, `set_style` after restyles, `mark_dirty`
/// after text changes — then `compute` with the current arena,
/// styles, and engine. Keeping borrows out is what lets effects
/// (rs-reactive) own the mutation side without fighting the layout
/// borrow.
pub struct LayoutTree {
    tree: TaffyTree<NodeId>,
    /// arena id → taffy id (only nodes present in the tree)
    map: HashMap<NodeId, taffy::NodeId>,
    taffy_root: Option<taffy::NodeId>,
    /// taffy wrapper root for block roots (anonymous canvas), if any.
    canvas: Option<taffy::NodeId>,
    /// Arena root this tree was built for.
    root_id: Option<NodeId>,
    /// Nodes whose Taffy layout is dirty since the last compute,
    /// counted when a compute actually recomputes them.
    last_visited: usize,
    /// Arena ids explicitly marked layout-dirty since the last
    /// compute (text changes, style patches, structural edits).
    /// Ancestors are added by `dirty_path_len` at compute time.
    dirty_nodes: std::collections::HashSet<NodeId>,
    /// Measure memo: last (text, style, align, available-width) →
    /// measured size per arena node. Taffy's measure closure fires
    /// for clean leaves too when an ancestor is dirty, and a
    /// 999-text tree thrashes the bounded engine LRU to 0% hits —
    /// the memo makes "unchanged text node is not reshaped" a
    /// structural property instead of an LRU accident (M3/M5).
    measure_memo: HashMap<NodeId, MeasureMemo>,
}

/// Memoized measure input/output for one text node.
#[derive(Clone, PartialEq)]
struct MeasureMemo {
    text: String,
    style: TextStyle,
    align: TextAlign,
    available_width_bits: u32,
    size: (f32, f32),
}

impl LayoutTree {
    /// Build a persistent tree mirroring `arena` under `styles`.
    /// Mirrors `compute_layout`'s construction exactly (same style
    /// conversion, same display:none elision, same block-root canvas
    /// wrapper) so `compute` and a fresh rebuild agree bit-for-bit.
    pub fn new(arena: &NodeArena, styles: &HashMap<NodeId, ComputedStyle>) -> Self {
        let mut lt = Self {
            tree: TaffyTree::new(),
            map: HashMap::new(),
            taffy_root: None,
            canvas: None,
            root_id: None,
            last_visited: 0,
            dirty_nodes: std::collections::HashSet::new(),
            measure_memo: HashMap::new(),
        };
        lt.tree.disable_rounding();
        if let Some(root) = arena.root() {
            // A display:none root lays out to nothing (same as
            // compute_layout and sync_structure): leave the tree
            // empty so compute() returns the empty result.
            if !styles
                .get(&root)
                .is_some_and(|st| st.display == CssDisplay::None)
            {
                lt.build_from(arena, styles, root);
            }
        }
        lt
    }

    fn build_from(
        &mut self,
        arena: &NodeArena,
        styles: &HashMap<NodeId, ComputedStyle>,
        root: NodeId,
    ) {
        self.root_id = Some(root);
        fn build(
            arena: &NodeArena,
            styles: &HashMap<NodeId, ComputedStyle>,
            tree: &mut TaffyTree<NodeId>,
            map: &mut HashMap<NodeId, taffy::NodeId>,
            id: NodeId,
            is_root: bool,
        ) -> Option<taffy::NodeId> {
            let node = arena.get(id)?;
            let style = styles.get(&id).cloned().unwrap_or_default();
            if style.display == CssDisplay::None && !is_root {
                return None;
            }
            if matches!(node.kind, NodeKind::Text(_)) {
                let leaf = tree
                    .new_leaf_with_context(to_taffy_style(&style), id)
                    .ok()?;
                map.insert(id, leaf);
                return Some(leaf);
            }
            let mut child_ids = Vec::new();
            for child in &node.children {
                if let Some(t) = build(arena, styles, tree, map, *child, false) {
                    child_ids.push(t);
                }
            }
            let t = tree
                .new_with_children(to_taffy_style(&style), &child_ids)
                .ok()?;
            map.insert(id, t);
            Some(t)
        }
        let built = build(arena, styles, &mut self.tree, &mut self.map, root, true);
        self.taffy_root = built;
        // Block roots get the anonymous canvas wrapper (see
        // `compute_layout` docs: CSS2 §8.3.1 margin collapsing
        // through <body>).
        self.canvas = if styles
            .get(&root)
            .is_none_or(|s| s.display == CssDisplay::Block)
        {
            built.and_then(|t| {
                self.tree
                    .new_with_children(
                        Style {
                            display: taffy::style::Display::Block,
                            ..Default::default()
                        },
                        &[t],
                    )
                    .ok()
            })
        } else {
            None
        };
    }

    /// True if the block-root canvas wrapper state is stale (root
    /// display flipped block ↔ non-block) — needs a rebuild.
    fn canvas_needed(
        &self,
        _arena: &NodeArena,
        styles: &HashMap<NodeId, ComputedStyle>,
        root: NodeId,
    ) -> bool {
        let want_canvas = styles
            .get(&root)
            .is_none_or(|s| s.display == CssDisplay::Block);
        want_canvas != self.canvas.is_some()
    }

    /// The taffy node computing this tree's layout starts from.
    fn compute_root(&self) -> Option<taffy::NodeId> {
        self.canvas.or(self.taffy_root)
    }

    /// Reconcile the tree's structure with the arena's current shape:
    /// add missing subtrees, remove vanished ones, fix child order
    /// under parents whose children changed. Styles are *not* synced
    /// here (call [`Self::set_style`] per changed node) — structure
    /// and style stay separately patchable, matching the two
    /// independent mutation channels (DOM edits vs CSS restyle).
    ///
    /// Caller discipline: call this after arena insert/remove/
    /// reparent, *before* the next `compute`, with the post-mutation
    /// styles map (needed for display:none elision of new nodes).
    pub fn sync_structure(&mut self, arena: &NodeArena, styles: &HashMap<NodeId, ComputedStyle>) {
        let Some(root) = arena.root() else {
            self.teardown();
            return;
        };
        // A display:none root lays out to nothing (matches the
        // rebuild path): tear down so compute() returns empty.
        if styles
            .get(&root)
            .is_some_and(|st| st.display == CssDisplay::None)
        {
            self.teardown();
            return;
        }
        if self.root_id != Some(root)
            || self.taffy_root.is_none()
            || self.canvas_needed(arena, styles, root)
        {
            self.teardown();
            self.build_from(arena, styles, root);
            return;
        }
        // Prune memo entries for arena-dead ids (slot reuse must
        // not resurrect a stale size under a recycled NodeId).
        self.measure_memo.retain(|id, _| arena.get(*id).is_some());
        // Remove vanished nodes (arena-dead, or now display:none —
        // the tree only holds rendered boxes). Taffy removal
        // detaches from parent; each mapped node whose arena id no
        // longer resolves (or whose box is now elided) goes.
        let root = arena.root().unwrap_or(root);
        let vanished: Vec<NodeId> = self
            .map
            .keys()
            .copied()
            .filter(|id| {
                arena.get(*id).is_none()
                    || (*id != root
                        && styles
                            .get(id)
                            .is_some_and(|st| st.display == CssDisplay::None))
            })
            .collect();
        for id in vanished {
            self.remove_subtree(id);
        }
        // Walk the live arena preorder; add missing nodes top-down
        // (a new subtree is built whole, then attached), then fix
        // child lists of parents whose mapped children differ.
        for id in arena.preorder() {
            if self.map.contains_key(&id) {
                continue;
            }
            self.attach_subtree(arena, styles, id);
        }
        // Fix child order/membership for every mapped element.
        for id in arena.preorder() {
            let Some(node) = arena.get(id) else { continue };
            if !node.kind.is_element() {
                continue;
            }
            let Some(&t) = self.map.get(&id) else {
                continue;
            };
            let wanted: Vec<taffy::NodeId> = node
                .children
                .iter()
                .filter_map(|c| self.map.get(c).copied())
                .collect();
            let current = self.tree.children(t).unwrap_or_default();
            if current != wanted {
                let _ = self.tree.set_children(t, &wanted);
                let _ = self.tree.mark_dirty(t);
                self.dirty_nodes.insert(id);
            }
        }
    }

    fn attach_subtree(
        &mut self,
        arena: &NodeArena,
        styles: &HashMap<NodeId, ComputedStyle>,
        id: NodeId,
    ) {
        // Build id's whole (currently missing) subtree, then attach
        // under its arena parent at the right index.
        fn build(
            arena: &NodeArena,
            styles: &HashMap<NodeId, ComputedStyle>,
            tree: &mut TaffyTree<NodeId>,
            map: &mut HashMap<NodeId, taffy::NodeId>,
            id: NodeId,
            is_root: bool,
        ) -> Option<taffy::NodeId> {
            let node = arena.get(id)?;
            let style = styles.get(&id).cloned().unwrap_or_default();
            if style.display == CssDisplay::None && !is_root {
                return None;
            }
            if matches!(node.kind, NodeKind::Text(_)) {
                let leaf = tree
                    .new_leaf_with_context(to_taffy_style(&style), id)
                    .ok()?;
                map.insert(id, leaf);
                return Some(leaf);
            }
            let mut child_ids = Vec::new();
            for child in &node.children {
                if map.contains_key(child) {
                    if let Some(t) = map.get(child) {
                        child_ids.push(*t);
                    }
                } else if let Some(t) = build(arena, styles, tree, map, *child, false) {
                    child_ids.push(t);
                }
            }
            let t = tree
                .new_with_children(to_taffy_style(&style), &child_ids)
                .ok()?;
            map.insert(id, t);
            Some(t)
        }
        let is_root = self.root_id == Some(id);
        let Some(built) = build(arena, styles, &mut self.tree, &mut self.map, id, is_root) else {
            return;
        };
        if is_root {
            self.taffy_root = Some(built);
            return;
        }
        let Some(parent_id) = arena.get(id).and_then(|n| n.parent) else {
            return;
        };
        let Some(&parent_t) = self.map.get(&parent_id) else {
            return;
        };
        // Insert at the arena-correct index.
        let siblings = arena
            .get(parent_id)
            .map(|n| n.children.clone())
            .unwrap_or_default();
        let pos = siblings.iter().position(|c| *c == id).unwrap_or(usize::MAX);
        let mapped_before: Vec<taffy::NodeId> = siblings[..pos.min(siblings.len())]
            .iter()
            .filter_map(|c| self.map.get(c).copied())
            .filter(|t| *t != built)
            .collect();
        let insert_at = mapped_before.len();
        // If already a child (reparent case handled by set_children
        // pass), insert_child_at_index would duplicate; guard:
        let existing = self.tree.children(parent_t).unwrap_or_default();
        if !existing.contains(&built) {
            let _ = self.tree.insert_child_at_index(parent_t, insert_at, built);
        }
        let _ = self.tree.mark_dirty(parent_t);
        self.dirty_nodes.insert(parent_id);
        self.dirty_nodes.insert(id);
    }

    fn remove_subtree(&mut self, id: NodeId) {
        let Some(&t) = self.map.get(&id) else {
            return;
        };
        // Collect the whole taffy subtree first (children lists are
        // gone after removal).
        let mut subtree: Vec<taffy::NodeId> = Vec::new();
        fn collect(tree: &TaffyTree<NodeId>, t: taffy::NodeId, out: &mut Vec<taffy::NodeId>) {
            out.push(t);
            for c in tree.children(t).unwrap_or_default() {
                collect(tree, c, out);
            }
        }
        collect(&self.tree, t, &mut subtree);
        // Detach from parent, then drop from the tree.
        if let Some(parent) = self.tree.parent(t) {
            let _ = self.tree.remove_child(parent, t);
            let _ = self.tree.mark_dirty(parent);
            if let Some((pid, _)) = self.map.iter().find(|(_, tv)| **tv == parent) {
                let pid = *pid;
                self.dirty_nodes.insert(pid);
            }
        }
        let _ = self.tree.remove(t);
        // Prune every arena id mapped into the removed subtree.
        let dead: std::collections::HashSet<taffy::NodeId> = subtree.into_iter().collect();
        self.map.retain(|_, tv| !dead.contains(tv));
    }

    fn teardown(&mut self) {
        self.dirty_nodes.clear();
        self.measure_memo.clear();
        self.tree = TaffyTree::new();
        self.tree.disable_rounding();
        self.map.clear();
        self.taffy_root = None;
        self.canvas = None;
        self.root_id = None;
    }

    /// Patch one node's Taffy style (and mark it layout-dirty).
    /// No-op for nodes absent from the tree (display:none subtrees);
    /// a display-flip to/from `none` changes structure and must go
    /// through [`Self::sync_structure`].
    pub fn set_style(&mut self, id: NodeId, style: &ComputedStyle) {
        if style.display == CssDisplay::None {
            return;
        }
        if let Some(&t) = self.map.get(&id) {
            let _ = self.tree.set_style(t, to_taffy_style(style));
            let _ = self.tree.mark_dirty(t);
        }
        self.dirty_nodes.insert(id);
    }

    /// Mark one arena node (typically a text leaf whose content
    /// changed) layout-dirty.
    pub fn mark_dirty(&mut self, id: NodeId) {
        if let Some(&t) = self.map.get(&id) {
            let _ = self.tree.mark_dirty(t);
        }
        self.dirty_nodes.insert(id);
    }

    /// Number of arena nodes on a dirty path (dirty nodes plus
    /// ancestors in the taffy tree) — i.e. how many nodes the next
    /// compute will actually visit. `nodes_visited` in the result.
    fn dirty_path_len(&self) -> usize {
        if self.dirty_nodes.is_empty() {
            return 0;
        }
        let mut seen: std::collections::HashSet<taffy::NodeId> = std::collections::HashSet::new();
        for id in &self.dirty_nodes {
            let Some(mut t) = self.map.get(id).copied() else {
                continue;
            };
            loop {
                if !seen.insert(t) {
                    break;
                }
                match self.tree.parent(t) {
                    Some(p) => t = p,
                    None => break,
                }
            }
        }
        // Exclude the anonymous canvas wrapper if present (it is not
        // an arena node).
        let canvas_t = self.canvas;
        seen.retain(|t| Some(*t) != canvas_t);
        seen.len()
    }

    /// Taffy id for an arena node, if present in the tree.
    pub fn taffy_id(&self, id: NodeId) -> Option<taffy::NodeId> {
        self.map.get(&id).copied()
    }

    /// Compute layout against the current arena/styles/engine.
    /// `available` is the definite root size, same as
    /// `compute_layout`. Visits reported in
    /// [`TreeLayout::nodes_visited`].
    pub fn compute(
        &mut self,
        arena: &NodeArena,
        styles: &HashMap<NodeId, ComputedStyle>,
        engine: &mut TextEngine,
        available: (f32, f32),
    ) -> TreeLayout {
        let Some(root_t) = self.compute_root() else {
            // No taffy root: torn down (e.g. display:none root,
            // mirrored in sync_structure) — mirrors compute_layout's
            // empty result for a display:none root.
            return TreeLayout {
                rects: HashMap::new(),
                root_size: (0.0, 0.0),
                nodes_visited: 0,
            };
        };
        // Visited-this-pass = dirty nodes + their ancestors (the
        // paths Taffy must recompute). Taffy clears dirty state
        // during compute, so snapshot the set first. The tree tracks
        // dirty-marked arena ids explicitly (see `dirty_nodes`), so
        // this is exact, not an approximation of Taffy's internals.
        self.last_visited = self.dirty_path_len();
        self.dirty_nodes.clear();
        let known = Size {
            width: AvailableSpace::Definite(available.0),
            height: AvailableSpace::Definite(available.1),
        };
        // Measure closure: identical semantics to `compute_layout`'s
        // (content size only; Taffy adds padding/border). Borrow
        // discipline: the closure captures arena/styles/engine
        // immutably/mutably for the duration of this one call.
        let mut memo = std::mem::take(&mut self.measure_memo);
        let _ = self
            .tree
            .compute_layout_with_measure(root_t, known, |input, _tid, ctx, style| {
                let Some(arena_id) = ctx.copied() else {
                    return taffy::compute_leaf_layout(input, style, |_, _| 0.0, |_, _| Size::ZERO);
                };
                let Some(node) = arena.get(arena_id) else {
                    return taffy::compute_leaf_layout(input, style, |_, _| 0.0, |_, _| Size::ZERO);
                };
                let NodeKind::Text(text) = &node.kind else {
                    return taffy::compute_leaf_layout(input, style, |_, _| 0.0, |_, _| Size::ZERO);
                };
                let cs = styles.get(&arena_id).cloned().unwrap_or_default();
                let width = input
                    .known_dimensions
                    .width
                    .or(match input.available_space.width {
                        AvailableSpace::Definite(w) => Some(w),
                        AvailableSpace::MinContent | AvailableSpace::MaxContent => None,
                    });
                let available_width = width.map_or(f32::INFINITY, |w| w.max(0.0));
                let tstyle = text_style_of(&cs);
                let tal = align_of(cs.text_align);
                let width_bits = if available_width.is_finite() {
                    available_width.to_bits()
                } else {
                    u32::MAX
                };
                let hit = memo.get(&arena_id).and_then(|m| {
                    if m.text == *text
                        && m.style == tstyle
                        && m.align == tal
                        && m.available_width_bits == width_bits
                    {
                        Some(m.size)
                    } else {
                        None
                    }
                });
                let size = match hit {
                    Some(size) => size,
                    None => {
                        let shaped = engine.shape(text, tstyle, tal, available_width);
                        let size = (shaped.width, shaped.height);
                        memo.insert(
                            arena_id,
                            MeasureMemo {
                                text: text.to_string(),
                                style: tstyle,
                                align: tal,
                                available_width_bits: width_bits,
                                size,
                            },
                        );
                        size
                    }
                };
                taffy::compute_leaf_layout(
                    input,
                    style,
                    |_, _| 0.0,
                    |known, _avail| {
                        known.unwrap_or(Size {
                            width: size.0,
                            height: size.1,
                        })
                    },
                )
            });
        self.measure_memo = memo;

        // Accumulate absolute rects (visited was snapshotted before
        // the compute cleared dirty state).
        let mut rev: HashMap<taffy::NodeId, NodeId> = HashMap::with_capacity(self.map.len());
        for (a, t) in &self.map {
            rev.insert(*t, *a);
        }
        let mut rects: HashMap<NodeId, Rect> = HashMap::with_capacity(self.map.len());
        fn accumulate(
            tree: &TaffyTree<NodeId>,
            rev: &HashMap<taffy::NodeId, NodeId>,
            t: taffy::NodeId,
            ox: f32,
            oy: f32,
            rects: &mut HashMap<NodeId, Rect>,
        ) {
            let Ok(layout) = tree.layout(t) else { return };
            let abs = Rect::new(
                ox + layout.location.x,
                oy + layout.location.y,
                layout.size.width,
                layout.size.height,
            );
            if let Some(a) = rev.get(&t) {
                rects.insert(*a, abs);
            }
            for c in tree.children(t).unwrap_or_default() {
                accumulate(tree, rev, c, abs.x, abs.y, rects);
            }
        }
        accumulate(&self.tree, &rev, root_t, 0.0, 0.0, &mut rects);
        // Mirror the rebuild: root with no box (display:none root,
        // torn-down tree) reports (0, 0), not `available`.
        let root_size = self
            .root_id
            .and_then(|r| rects.get(&r))
            .map_or((0.0, 0.0), |r| (r.width, r.height));
        TreeLayout {
            rects,
            root_size,
            nodes_visited: self.last_visited,
        }
    }
}

/// [`LayoutTree::compute`] is the entry; text-style label helper
/// re-exported for paint (shares `layout::text_style_of` semantics).
pub fn layout_text_style(style: &ComputedStyle) -> TextStyle {
    text_style_of(style)
}
