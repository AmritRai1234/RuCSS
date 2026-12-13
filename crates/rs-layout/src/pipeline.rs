//! Per-frame pipeline with hole wiring (spec §6/§11, M5).
//!
//! One [`Pipeline`] owns the persistent layout tree, paint cache,
//! styles and text engine, and turns reactive writes into exactly
//! the stage work they require:
//!
//! ```text
//! signal write ──(hole effect)──▶ arena text/class change
//!              ──▶ node dirty flags + tree.mark_dirty
//!              ──▶ frame(): flush effects, restyle iff class
//!                  holes changed classes, layout iff dirty,
//!                  compose paint, frame iff anything ran
//! ```
//!
//! Hole effects live here: [`Pipeline::bind_text`] /
//! [`Pipeline::bind_classes`] read a signal inside an
//! `rs_reactive::Effect`, write the result into the arena and mark
//! the node dirty (layout category for both — text metrics and
//! classes both feed Taffy). Equal signal writes never reach the
//! effect at all (the signal suppresses them), and an effect run
//! that produces the same text/classes marks nothing.
//!
//! `frame()` is the skip-clean gate: with no pending effects and no
//! dirty flags it does no restyle, no layout pass and no paint
//! compose, and reports [`FrameOutcome::Clean`] — the caller must
//! not present a frame. Counters are per-instance (the M5 rule):
//! layout passes / frames / display-list rebuilds live on the
//! caller-owned [`Counters`]; `restyles`, `last_layout_visited`
//! and the engine's `shaping_runs` are read directly.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use rs_reactive::Signal;
use rs_render::display_list::DrawCmd;
use rs_render::instrumentation::Counters;
use rs_render::text::TextEngine;
use rs_style::{ComputedStyle, StyleRuleOwned};

use crate::cascade::compute_styles;
use crate::node::{NodeArena, NodeId};
use crate::paint::PaintCache;
use crate::tree::LayoutTree;

/// What one `frame()` did. `Clean` = present nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameOutcome {
    Clean,
    Drew,
}

/// The M5 frame pipeline.
pub struct Pipeline {
    arena: Rc<RefCell<NodeArena>>,
    /// Set by class holes; consumed (and reset) by `frame()`.
    restyle_needed: Rc<RefCell<bool>>,
    rules: Vec<StyleRuleOwned>,
    styles: HashMap<NodeId, ComputedStyle>,
    tree: LayoutTree,
    paint: PaintCache,
    engine: TextEngine,
    last_rects: HashMap<NodeId, crate::Rect>,
    structural: bool,
    pub counters: Counters,
    pub restyles: u64,
    /// Arena nodes on the dirty path of the most recent layout pass.
    pub last_layout_visited: usize,
}

impl Pipeline {
    /// Build a pipeline over an existing arena + stylesheet. The
    /// first `frame()` performs the initial full layout (the
    /// persistent tree starts fully dirty).
    pub fn new(arena: NodeArena, rules: Vec<StyleRuleOwned>) -> Self {
        let styles = compute_styles(&arena, &rules);
        let tree = LayoutTree::new(&arena, &styles);
        Self {
            arena: Rc::new(RefCell::new(arena)),
            restyle_needed: Rc::new(RefCell::new(false)),
            rules,
            styles,
            tree,
            paint: PaintCache::new(),
            engine: TextEngine::new(),
            last_rects: HashMap::new(),
            structural: true,
            counters: Counters::new(),
            restyles: 0,
            last_layout_visited: 0,
        }
    }

    /// Shared arena handle — the same cell the pipeline reads.
    /// Bindings and event handlers write through it.
    pub fn arena(&self) -> Rc<RefCell<NodeArena>> {
        self.arena.clone()
    }

    pub fn styles(&self) -> &HashMap<NodeId, ComputedStyle> {
        &self.styles
    }

    pub fn engine(&self) -> &TextEngine {
        &self.engine
    }

    pub fn paint_cache(&self) -> &PaintCache {
        &self.paint
    }

    /// Announce a structural change (insert / remove / reparent /
    /// display flip): the next `frame()` syncs the persistent tree
    /// and runs a layout pass over the affected path.
    pub fn mark_structural(&mut self) {
        self.structural = true;
    }

    /// Bind a text hole: mirrors the signal's string form into the
    /// node's text, layout-dirtying it only when the text changes.
    pub fn bind_text<T>(&self, node: NodeId, signal: Signal<T>) -> rs_reactive::Effect
    where
        T: Clone + PartialEq + ToString + 'static,
    {
        let arena = self.arena.clone();
        rs_reactive::Effect::new(move || {
            let text = signal.get().to_string();
            let mut a = arena.borrow_mut();
            if a.set_text(node, text)
                && let Some(n) = a.get_mut(node)
            {
                n.mark_layout_dirty();
            }
        })
    }

    /// Bind a class hole: mirrors the signal's class list onto the
    /// element. A real change marks the node layout-dirty and asks
    /// the next `frame()` to restyle.
    pub fn bind_classes<T>(&self, node: NodeId, signal: Signal<T>) -> rs_reactive::Effect
    where
        T: Clone + PartialEq + Into<Vec<String>> + 'static,
    {
        let arena = self.arena.clone();
        let restyle_needed = self.restyle_needed.clone();
        rs_reactive::Effect::new(move || {
            let classes: Vec<String> = signal.get().into();
            let refs: Vec<&str> = classes.iter().map(String::as_str).collect();
            let mut a = arena.borrow_mut();
            if a.set_classes(node, &refs) {
                if let Some(n) = a.get_mut(node) {
                    n.mark_layout_dirty();
                }
                *restyle_needed.borrow_mut() = true;
            }
        })
    }

    /// Swap the stylesheet (hot reload path): restyle by diff —
    /// only changed nodes are marked, in their category — then push
    /// the new styles into the persistent tree. Layout panels of
    /// changed nodes are marked dirty in the tree; paint-only
    /// changes cost zero layout passes.
    pub fn reload_styles(&mut self, rules: Vec<StyleRuleOwned>) {
        // Diff + arena dirty flags via the M4 restyler.
        let old = self.styles.clone();
        let new_styles = {
            let mut a = self.arena.borrow_mut();
            let (ns, _stats) = crate::restyle::apply_styles(&mut a, &old, &rules);
            ns
        };
        self.rules = rules;
        self.restyles += 1;
        // Structural flips (display:none toggles) need a tree sync.
        let display_flipped = new_styles
            .iter()
            .any(|(id, ns)| old.get(id).is_some_and(|os| os.display != ns.display));
        if display_flipped {
            self.structural = true;
        }
        for (id, ns) in &new_styles {
            if old.get(id).is_none_or(|os| os != ns) {
                self.tree.set_style(*id, ns);
            }
        }
        self.styles = new_styles;
    }

    /// One frame. Flushes pending reactive effects, restyles iff
    /// class holes asked, layouts iff the tree or arena says so,
    /// composes paint, and counts a frame iff anything ran.
    /// `Clean` guarantees: no restyle, no layout pass, no paint
    /// compose, no counters moved.
    pub fn frame(&mut self, available: (f32, f32)) -> (FrameOutcome, Vec<DrawCmd>) {
        rs_reactive::flush();
        let mut restyled = false;
        let want_restyle = self.restyle_needed.replace(false);
        if want_restyle {
            self.restyles += 1;
            restyled = true;
            let old = self.styles.clone();
            let new_styles = {
                let a = self.arena.borrow();
                compute_styles(&a, &self.rules)
            };
            let display_flipped = new_styles
                .iter()
                .any(|(id, ns)| old.get(id).is_some_and(|os| os.display != ns.display));
            if display_flipped {
                self.structural = true;
            }
            for (id, ns) in &new_styles {
                if old.get(id).is_none_or(|os| os != ns) {
                    self.tree.set_style(*id, ns);
                }
            }
            self.styles = new_styles;
        }
        // Class holes mark arena nodes layout-dirty, and the tree
        // must hear about changed text/styles too. restyle above
        // pushed styles via set_style (which dirties the tree);
        // text edits dirtied the arena — propagate: any
        // layout-dirty arena node marks its tree node.
        let layout_dirty_nodes: Vec<NodeId> = {
            let a = self.arena.borrow();
            a.preorder()
                .into_iter()
                .filter(|id| a.get(*id).is_some_and(|n| n.dirty.layout))
                .collect()
        };
        for id in &layout_dirty_nodes {
            self.tree.mark_dirty(*id);
        }
        let needs_layout = self.structural || !layout_dirty_nodes.is_empty() || restyled;
        let paint_dirty = self.any_dirty();
        if !needs_layout && !paint_dirty {
            return (FrameOutcome::Clean, Vec::new());
        }
        let cmds = if needs_layout {
            if self.structural {
                self.tree.sync_structure(&self.arena.borrow(), &self.styles);
                self.structural = false;
            }
            let laid = self.tree.compute(
                &self.arena.borrow(),
                &self.styles,
                &mut self.engine,
                available,
            );
            self.last_layout_visited = laid.nodes_visited;
            self.counters.inc_layout_pass();
            self.last_rects = laid.rects.clone();

            self.paint.paint(
                &self.arena.borrow(),
                &self.styles,
                &laid.rects,
                &mut self.engine,
            )
        } else {
            // Paint/composite-only: cached rects, zero layout.
            self.paint.paint(
                &self.arena.borrow(),
                &self.styles,
                &self.last_rects,
                &mut self.engine,
            )
        };
        self.clear_dirty();
        self.counters.inc_frames();
        self.counters.inc_rebuilds();
        (FrameOutcome::Drew, cmds)
    }

    fn any_dirty(&self) -> bool {
        let a = self.arena.borrow();
        a.preorder()
            .iter()
            .any(|id| a.get(*id).is_some_and(|n| n.dirty.any()))
    }

    fn clear_dirty(&mut self) {
        let mut a = self.arena.borrow_mut();
        for id in a.preorder() {
            if let Some(n) = a.get_mut(id) {
                n.clear_dirty();
            }
        }
    }
}
