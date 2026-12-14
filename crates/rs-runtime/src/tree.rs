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

use rs_style::computed::{AlignItems, ComputedStyle, Display as CssDisplay, FlexDirection};
use rs_style::values::Length;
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
    /// Persistent absolute rects (M6.1): refreshed incrementally
    /// along dirty paths instead of re-accumulated tree-wide per
    /// pass (`rects_valid` gates the fast path: any structural
    /// patch or size change falls back to the full accumulate).
    rects: HashMap<NodeId, Rect>,
    rects_valid: bool,
    rects_available: (f32, f32),
    /// Dirty ids snapshotted at compute start (M6.1): the
    /// incremental refresh needs the pre-pass set after Taffy has
    /// cleared its own dirty state.
    dirty_snapshot: std::collections::HashSet<NodeId>,
    /// M6.1 measure-stable fast path: set by `set_style` whenever a
    /// node's Taffy style actually changed, cleared by `compute`
    /// after a full pass. When it is clear AND every dirty node is
    /// a text leaf whose stored measure-memo entry has no entry
    /// (not yet measured — a fresh text measures at full cost) or
    /// whose memo TEXT differs from the node's live text while the
    /// memo's style/align/width bits still match the node's current
    /// style, then the dirty nodes' only Taffy-visible effect is
    /// their measured size. `LayoutTree::compute_stable_swap`
    /// exploits that (see its docs): it measures the dirty leaves
    /// directly and skips Taffy's container redistribution, which
    /// is O(siblings) per dirty container even when every sibling
    /// is clean (M6.1 bench: ~50 ms at 100k text siblings). Any
    /// doubt (element dirty, style dirty, memo style mismatch,
    /// missing memo) forces the full Taffy pass — the fast path is
    /// an optimization over `compute`, never a second semantics.
    style_dirty: bool,
    /// Kill switch for the measure-stable swap fast path (M6.1
    /// follow-up 2): when false, `compute` always takes the full
    /// Taffy pass. The differential fuzz runs both modes against
    /// the rebuild reference, so a swap bug shows up as a
    /// mode divergence without disabling the optimization in
    /// production. Also the escape hatch if the swap misbehaves
    /// on some tree shape in the wild.
    swap_enabled: bool,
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
            rects: HashMap::new(),
            rects_valid: false,
            rects_available: (0.0, 0.0),
            dirty_snapshot: std::collections::HashSet::new(),
            style_dirty: false,
            swap_enabled: true,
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
        // Structural reconciliation invalidates the measure-stable
        // fast path for this pass: rects no longer describe the
        // tree shape the swap assumes. (The full Taffy pass below
        // re-fills them.) It must ALSO invalidate the incremental
        // rects refresh: `refresh_rects` prunes a subtree whose
        // stored root rect matches its fresh rect, which is only
        // sound when membership is unchanged — after a reparent
        // the root rect can coincide while descendants still hold
        // pre-move offsets (M6.1 follow-up 2 fuzz, seed
        // 0x6283e14666e2ac18 step 38: child kept y=100.8 after its
        // subtree moved to y=19.2). Clearing here forces the
        // full accumulate on this pass; later passes refresh
        // incrementally again.
        self.style_dirty = true;
        self.rects_valid = false;
        self.rects.clear();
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
        // Prune arena ids mapped into the removed subtree (and
        // their persisted rects, M6.1) BEFORE dropping the mapping.
        let dead: std::collections::HashSet<taffy::NodeId> = subtree.iter().copied().collect();
        let dead_arena: Vec<NodeId> = self
            .map
            .iter()
            .filter(|(_, tv)| dead.contains(tv))
            .map(|(a, _)| *a)
            .collect();
        self.map.retain(|_, tv| !dead.contains(tv));
        for a in dead_arena {
            self.rects.remove(&a);
        }
    }

    fn teardown(&mut self) {
        self.style_dirty = true;
        self.rects.clear();
        self.rects_valid = false;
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
        // M6.1: record that a Taffy style changed — the
        // measure-stable fast path (`compute_stable_swap`) is only
        // sound when no style changed since the last full pass.
        self.style_dirty = true;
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
    /// Enable/disable the measure-stable swap fast path
    /// (default: enabled). See the `swap_enabled` field docs.
    pub fn set_swap_enabled(&mut self, on: bool) {
        self.swap_enabled = on;
    }

    /// Whether the swap fast path is active.
    pub fn swap_enabled(&self) -> bool {
        self.swap_enabled
    }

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
        // M6.1 measure-stable fast path: a text-only dirty set
        // with no style/structural change since the last full
        // pass is usually a one-node size change. The swap
        // validates before committing and returns None to fall
        // through to the full Taffy pass. NOTE: `style_dirty` is
        // cleared ONLY by the full pass below (and teardown sets
        // it) — a swap pass leaves it clear, which is correct:
        // the swap is exactly the "no style changed" case, and
        // next pass must re-evaluate the probe against the rects
        // the swap just committed.
        if self.swap_enabled
            && self.measure_stable_dirty(arena, styles, available)
            && let Some(swapped) = self.compute_stable_swap(arena, styles, engine, available)
        {
            return swapped;
        }
        self.style_dirty = false;
        self.dirty_snapshot = std::mem::take(&mut self.dirty_nodes);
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
                let tstyle = text_style_of(cs);
                let tal = align_of(cs.text_align);
                let width_bits = if available_width.is_finite() {
                    available_width.to_bits()
                } else {
                    u32::MAX
                };
                // Width-sensitive: an exact available-width match is
                // required to replay. A shape measured at a wider offer
                // re-wraps at a narrower one (different line count /
                // height), so cross-offer replay is unsafe for wrapped
                // text. (Single-line texts replay via TextEngine's
                // wider-offer hit without a shaping run.)
                // Width-sensitive: only an exact available-width match
                // replays. A shape measured at a wider offer re-wraps
                // at a narrower one (different line count / height), so
                // cross-offer replay is unsafe for wrapped text. The
                // shaping cost is still avoided by TextEngine's
                // single-line wider-offer replay (text.rs).
                let hit = memo.get(&arena_id).and_then(|m| {
                    if m.text != *text
                        || m.style != tstyle
                        || m.align != tal
                        || m.available_width_bits != width_bits
                    {
                        return None;
                    }
                    Some(m.size)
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

        // Absolute rects (M6.1): refresh the persistent map
        // incrementally when the previous pass left valid rects at
        // this `available` size — walk only the dirty path,
        // checking each off-path child against its stored rect (an
        // unchanged child prunes its subtree; moved siblings are
        // caught by the comparison). `visited` was snapshotted
        // before the compute cleared dirty state. Otherwise fall
        // back to the full accumulate below.
        let can_incremental = self.rects_valid
            && self.rects_available == available
            && self.root_id.is_some_and(|r| self.rects.contains_key(&r));
        if can_incremental {
            let dirty = std::mem::take(&mut self.dirty_snapshot);
            refresh_rects(
                &self.tree,
                &self.map,
                arena,
                self.root_id,
                &mut self.rects,
                &dirty,
            );
            self.rects_valid = true;
            self.rects_available = available;
            let root_size = self
                .root_id
                .and_then(|r| self.rects.get(&r))
                .map_or((0.0, 0.0), |r| (r.width, r.height));
            return TreeLayout {
                rects: self.rects.clone(),
                root_size,
                nodes_visited: self.last_visited,
            };
        }
        self.dirty_snapshot.clear();
        let mut rev: HashMap<taffy::NodeId, NodeId> = HashMap::with_capacity(self.map.len());
        for (a, t) in &self.map {
            rev.insert(*t, *a);
        }
        self.rects.clear();
        let rects = &mut self.rects;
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
        accumulate(&self.tree, &rev, root_t, 0.0, 0.0, rects);
        // Mirror the rebuild: root with no box (display:none root,
        // torn-down tree) reports (0, 0), not `available`.
        let root_size = self
            .root_id
            .and_then(|r| rects.get(&r))
            .map_or((0.0, 0.0), |r| (r.width, r.height));
        self.rects_valid = true;
        self.rects_available = available;
        TreeLayout {
            rects: self.rects.clone(),
            root_size,
            nodes_visited: self.last_visited,
        }
    }
}

impl LayoutTree {
    /// Measure-stable fast path probe (M6.1): true when the
    /// pending dirty set MIGHT be serviceable without a Taffy pass
    /// — every dirty id is a text leaf whose size no container
    /// distribution logic owns (auto size, no basis/min/max, no
    /// flex grow/shrink, no percentage padding, no auto margins),
    /// no Taffy style changed since the last full pass
    /// (`style_dirty` clear), persistent rects valid at
    /// `available`, and the ancestor chain is swap-safe. The
    /// first full pass after a structural edit or style change
    /// is what fills `rects_valid` (see `compute`), so this is a
    /// post-warmup fast path only.
    ///
    /// The probe is only half the soundness argument: the swap
    /// itself measures first and validates (`dw == 0` for
    /// stretched leaves, single-axis delta for content leaves,
    /// one ancestor chain), falling back to the Taffy path when
    /// a check fails. This probe removes the cases unsound
    /// regardless of measurement.
    pub fn measure_stable_dirty(
        &self,
        arena: &NodeArena,
        styles: &HashMap<NodeId, ComputedStyle>,
        available: (f32, f32),
    ) -> bool {
        if self.style_dirty || !self.rects_valid || self.rects_available != available {
            return false;
        }
        if self.dirty_nodes.is_empty() {
            return false;
        }
        self.dirty_nodes.iter().all(|&id| {
            let Some(node) = arena.get(id) else {
                return false;
            };
            if !matches!(node.kind, NodeKind::Text(_)) {
                return false;
            }
            let Some(cs) = styles.get(&id) else {
                return false;
            };
            if !matches!(cs.width, Length::Auto)
                || !matches!(cs.height, Length::Auto)
                || !matches!(cs.flex_basis, Length::Auto)
                || !matches!(cs.min_width, Length::Auto)
                || !matches!(cs.min_height, Length::Auto)
                || !matches!(cs.max_width, Length::Auto)
                || !matches!(cs.max_height, Length::Auto)
                || cs.flex_grow != 0.0
                || cs.flex_shrink != 1.0
                || cs.padding.iter().any(|p| matches!(p, Length::Percent(_)))
                || cs.margin.iter().any(|m| matches!(m, Length::Auto))
            {
                return false;
            }
            match self.measure_memo.get(&id) {
                None => true,
                Some(m) => m.style == text_style_of(cs) && m.align == align_of(cs.text_align),
            }
        })
    }

    /// Width mode of a dirty leaf under its parent this pass.
    /// `Stretched`: the container decides the leaf's width (flex
    /// cross-axis stretch in a column container, or block fill),
    /// so only the height is the leaf's own. `Content`: the leaf
    /// sizes to its measured content.
    fn measure_mode(
        &self,
        arena: &NodeArena,
        styles: &HashMap<NodeId, ComputedStyle>,
        leaf: NodeId,
    ) -> WidthMode {
        let Some(node) = arena.get(leaf) else {
            return WidthMode::Content;
        };
        let Some(parent) = node.parent else {
            return WidthMode::Content;
        };
        let Some(ps) = styles.get(&parent) else {
            return WidthMode::Content;
        };
        match ps.display {
            CssDisplay::Block => WidthMode::Stretched,
            CssDisplay::Flex => match ps.flex_direction {
                FlexDirection::Column | FlexDirection::ColumnReverse => match ps.align_items {
                    AlignItems::Stretch | AlignItems::Normal => WidthMode::Stretched,
                    _ => WidthMode::Content,
                },
                _ => WidthMode::Content,
            },
            _ => WidthMode::Content,
        }
    }

    /// Service a measure-stable dirty set without Taffy (M6.1).
    /// Phase 1 measures each dirty leaf at its memo width and
    /// validates the swap assumptions. If any leaf fails, the
    /// whole swap returns `None` — rects and memos untouched —
    /// and the caller runs the normal full path. Phase 2 commits
    /// the plans: leaf border-box = shaped size + padding/border
    /// extras (style-derived and unchanged; Taffy's leaf layout
    /// adds exactly those — percentages were excluded by the
    /// probe, so `padding_px` is exact), or the memo size for a
    /// stretched leaf whose width the container owns. Ancestors
    /// grow by the delta along the flow axis and following
    /// siblings (with subtrees) shift by it; height deltas
    /// propagate up the chain, width deltas stay local (a wider
    /// leaf in a stretched-column does not widen siblings, and
    /// in validated cases ancestors are containers whose width
    /// is already definite or stretch-owned).
    ///
    /// `nodes_visited` is the dirty-path length, matching the
    /// slow path's semantics (M5 counters).
    pub fn compute_stable_swap(
        &mut self,
        arena: &NodeArena,
        styles: &HashMap<NodeId, ComputedStyle>,
        engine: &mut TextEngine,
        available: (f32, f32),
    ) -> Option<TreeLayout> {
        debug_assert!(self.measure_stable_dirty(arena, styles, available));
        let dirty: Vec<NodeId> = self.dirty_nodes.iter().copied().collect();
        struct Planned {
            leaf: NodeId,
            text: String,
            tstyle: TextStyle,
            tal: TextAlign,
            avail_w_bits: u32,
            new_bb: (f32, f32),
            content_size: (f32, f32),
            chain: Vec<NodeId>,
        }
        let mut plans: Vec<Planned> = Vec::with_capacity(dirty.len());
        let mut prev_chain: Option<Vec<NodeId>> = None;
        // Phase 1: measure + validate. No mutation in this loop.
        for &leaf in &dirty {
            let node = arena.get(leaf)?;
            let NodeKind::Text(text) = &node.kind else {
                return None;
            };
            let cs = styles.get(&leaf)?;
            let old_rect = self.rects.get(&leaf).copied()?;
            let avail_w = self
                .measure_memo
                .get(&leaf)
                .map_or(old_rect.width, |m| f32::from_bits(m.available_width_bits));
            let tstyle = text_style_of(cs);
            let tal = align_of(cs.text_align);
            let shaped = engine.shape(text, tstyle, tal, avail_w.max(0.0));
            let new_size = (shaped.width, shaped.height);
            let extra_w = padding_px(cs.padding[1])
                + padding_px(cs.padding[3])
                + cs.border_width[1].max(0.0)
                + cs.border_width[3].max(0.0);
            let extra_h = padding_px(cs.padding[0])
                + padding_px(cs.padding[2])
                + cs.border_width[0].max(0.0)
                + cs.border_width[2].max(0.0);
            let new_bb = match self.measure_mode(arena, styles, leaf) {
                WidthMode::Stretched => {
                    // Container owns the width: the leaf was
                    // measured at the container's content width
                    // last pass and stretched to it. The memo
                    // width must still equal the stored content
                    // width (short text shapes narrower than the
                    // container — shaped.width is NOT the rect
                    // width here). If it matches, Taffy would
                    // stretch to the same width: dw == 0.
                    if (avail_w + extra_w - old_rect.width).abs() > 0.01 {
                        return None;
                    }
                    (old_rect.width, new_size.1 + extra_h)
                }
                WidthMode::Content => {
                    let nb = (new_size.0 + extra_w, new_size.1 + extra_h);
                    if nb.0 != old_rect.width && nb.1 != old_rect.height {
                        return None; // two-axis change: slow path
                    }
                    nb
                }
            };
            // Ancestor chain (immediate parent first). Only ONE chain is
            // swap-supported: a second chain means siblings were
            // dirtied together and their deltas compose through
            // shared ancestors — keep it simple, slow path.
            let mut chain: Vec<NodeId> = Vec::new();
            let mut cur = node.parent;
            while let Some(par) = cur {
                chain.push(par);
                cur = arena.get(par).and_then(|n| n.parent);
            }
            if let Some(prev) = &prev_chain {
                if *prev != chain {
                    return None;
                }
            } else {
                prev_chain = Some(chain.clone());
            }
            // Ancestor styles must all be swap-safe (the probe
            // checks leaves; the chain is where distribution
            // would bite). Definite or clamped ancestor heights
            // would absorb/clamp the delta instead of flowing it
            // — slow path. Only the child ON the chain matters
            // per level (siblings shift, they don't resize), so
            // this is O(chain), never O(children): scanning the
            // root's 100k children here cost ~7 ms at 100k.
            let mut child_on_chain = leaf;
            for &anc in &chain {
                let st = styles.get(&anc)?;
                if !swap_safe_style(st) {
                    return None;
                }
                if !matches!(st.height, Length::Auto)
                    || !matches!(st.min_height, Length::Auto)
                    || !matches!(st.max_height, Length::Auto)
                {
                    return None;
                }
                if let Some(cst) = styles.get(&child_on_chain)
                    && !matches!(cst.height, Length::Auto)
                {
                    return None;
                }
                child_on_chain = anc;
            }
            // A widened Content leaf (dw != 0) would widen
            // shrink-to-fit ancestors; the swap propagates width
            // deltas only locally, so reject when any ancestor's
            // width is auto-sized.
            let widened = match self.measure_mode(arena, styles, leaf) {
                WidthMode::Content => {
                    let nb_w = new_size.0 + extra_w;
                    (nb_w - old_rect.width) != 0.0
                }
                WidthMode::Stretched => false,
            };
            if widened {
                for &anc in &chain {
                    if let Some(st) = styles.get(&anc)
                        && matches!(st.width, Length::Auto)
                    {
                        return None;
                    }
                }
            }
            plans.push(Planned {
                leaf,
                text: text.clone(),
                tstyle,
                tal,
                avail_w_bits: avail_w.max(0.0).to_bits(),
                new_bb,
                content_size: new_size,
                chain,
            });
        }
        // Phase 2: commit.
        let visited = self.dirty_path_len();
        self.dirty_nodes.clear();
        for p in &plans {
            self.measure_memo.insert(
                p.leaf,
                MeasureMemo {
                    text: p.text.clone(),
                    style: p.tstyle,
                    align: p.tal,
                    available_width_bits: p.avail_w_bits,
                    // Memo semantics: content size (the slow
                    // path's measure closure hands this to Taffy,
                    // which adds padding/border itself).
                    size: p.content_size,
                },
            );
            let old = self.rects.get(&p.leaf).copied();
            let Some(old) = old else { continue };
            let dw = p.new_bb.0 - old.width;
            let dh = p.new_bb.1 - old.height;
            if let Some(r) = self.rects.get_mut(&p.leaf) {
                r.width = p.new_bb.0;
                r.height = p.new_bb.1;
            }
            if dw == 0.0 && dh == 0.0 {
                continue;
            }
            // Propagate along the (single) chain, leaf upward:
            // child_on_path is a direct child of each ancestor in
            // turn, so following-sibling shifting is exact.
            let mut child_on_path = p.leaf;
            for &anc in &p.chain {
                let Some(anc_style) = styles.get(&anc) else {
                    break;
                };
                // Block containers flow vertically regardless of
                // the (meaningless for block) flex_direction
                // default. Flex containers here are column-only
                // (swap_safe_style), so "not flex-row" == vertical.
                let vertical = anc_style.display == CssDisplay::Block
                    || anc_style.flex_direction == FlexDirection::Column;
                if let Some(r) = self.rects.get_mut(&anc) {
                    if vertical {
                        r.height += dh;
                    } else {
                        r.width += dw;
                    }
                }
                let shift = if vertical { (0.0, dh) } else { (dw, 0.0) };
                if shift.0 != 0.0 || shift.1 != 0.0 {
                    let Some(anc_node) = arena.get(anc) else {
                        break;
                    };
                    let mut seen = false;
                    for &sib in &anc_node.children {
                        if sib == child_on_path {
                            seen = true;
                            continue;
                        }
                        if seen {
                            shift_subtree(&mut self.rects, arena, sib, shift);
                        }
                    }
                }
                child_on_path = anc;
            }
        }
        self.last_visited = visited;
        self.dirty_snapshot.clear();
        let root_size = self
            .root_id
            .and_then(|r| self.rects.get(&r))
            .map_or((0.0, 0.0), |r| (r.width, r.height));
        Some(TreeLayout {
            rects: self.rects.clone(),
            root_size,
            nodes_visited: self.last_visited,
        })
    }
}

/// Width mode of a dirty text leaf (see [`WidthMode`]).
#[derive(Clone, Copy, PartialEq, Eq)]
enum WidthMode {
    /// Container owns the width (block fill / flex-column stretch):
    /// only the height changes.
    Stretched,
    /// Leaf sizes to its measured content.
    Content,
}

/// True when a container style makes the stable-swap's delta
/// propagation exact: vertical flow (column/block, never a
/// reverse variant), no main-axis distribution, no wrap, and no
/// cross-axis alignment that re-centres content when a sibling
/// resizes. Anything else takes the slow path.
fn swap_safe_style(s: &ComputedStyle) -> bool {
    use rs_style::computed::{AlignContent, AlignItems, FlexWrap, JustifyContent};
    if s.display == CssDisplay::Grid {
        return false;
    }
    match s.display {
        CssDisplay::Flex => match s.flex_direction {
            FlexDirection::Column => {}
            _ => return false,
        },
        CssDisplay::Block => {}
        _ => return false,
    }
    if s.flex_wrap != FlexWrap::NoWrap {
        return false;
    }
    if !matches!(
        s.justify_content,
        JustifyContent::Normal | JustifyContent::FlexStart
    ) {
        return false;
    }
    if !matches!(
        s.align_items,
        AlignItems::Normal | AlignItems::Stretch | AlignItems::FlexStart
    ) {
        return false;
    }
    if !matches!(
        s.align_content,
        AlignContent::Normal | AlignContent::Stretch | AlignContent::FlexStart
    ) {
        return false;
    }
    true
}

fn padding_px(l: Length) -> f32 {
    match l {
        Length::Px(v) => v,
        _ => 0.0,
    }
}

/// Shift a whole subtree's stored rects by `delta` (stable swap).
fn shift_subtree(
    rects: &mut HashMap<NodeId, Rect>,
    arena: &NodeArena,
    root: NodeId,
    delta: (f32, f32),
) {
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if let Some(r) = rects.get_mut(&id) {
            r.x += delta.0;
            r.y += delta.1;
        }
        if let Some(n) = arena.get(id) {
            stack.extend(n.children.iter().copied());
        }
    }
}

/// Walk from the arena root refreshing stored rects along the
/// dirty path; prune subtrees whose stored rect still matches the
/// fresh absolute position and which contain no dirty node.
fn refresh_rects(
    tree: &TaffyTree<NodeId>,
    map: &HashMap<NodeId, taffy::NodeId>,
    arena: &NodeArena,
    root: Option<NodeId>,
    rects: &mut HashMap<NodeId, Rect>,
    dirty: &std::collections::HashSet<NodeId>,
) {
    let Some(root) = root else { return };
    // Nodes on a dirty path (dirty + ancestors): always descend.
    let mut on_path: std::collections::HashSet<NodeId> = dirty.clone();
    for &id in dirty {
        let mut cur = arena.get(id).and_then(|n| n.parent);
        while let Some(par) = cur {
            if !on_path.insert(par) {
                break;
            }
            cur = arena.get(par).and_then(|n| n.parent);
        }
    }
    #[expect(
        clippy::too_many_arguments,
        reason = "visit walks the taffy tree with an accumulated origin;                   bundling the offsets would churn every recursive call site"
    )]
    fn visit(
        tree: &TaffyTree<NodeId>,
        map: &HashMap<NodeId, taffy::NodeId>,
        arena: &NodeArena,
        rects: &mut HashMap<NodeId, Rect>,
        on_path: &std::collections::HashSet<NodeId>,
        id: NodeId,
        ox: f32,
        oy: f32,
    ) {
        let Some(&tv) = map.get(&id) else {
            // Elided (display:none subtree): prune stale rects.
            let mut stack = vec![id];
            while let Some(cur) = stack.pop() {
                rects.remove(&cur);
                if let Some(n) = arena.get(cur) {
                    stack.extend(n.children.iter().copied());
                }
            }
            return;
        };
        let Ok(layout) = tree.layout(tv) else {
            return;
        };
        let abs = Rect::new(
            ox + layout.location.x,
            oy + layout.location.y,
            layout.size.width,
            layout.size.height,
        );
        let unchanged = rects.get(&id) == Some(&abs);
        if unchanged && !on_path.contains(&id) {
            return; // clean subtree: cached Taffy locs produced these rects
        }
        rects.insert(id, abs);
        if let Some(node) = arena.get(id) {
            for &c in &node.children {
                visit(tree, map, arena, rects, on_path, c, abs.x, abs.y);
            }
        }
    }
    visit(tree, map, arena, rects, &on_path, root, 0.0, 0.0);
}

/// [`LayoutTree::compute`] is the entry; text-style label helper
/// re-exported for paint (shares `layout::text_style_of` semantics).
pub fn layout_text_style(style: &ComputedStyle) -> TextStyle {
    text_style_of(style)
}
