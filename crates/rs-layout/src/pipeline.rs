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
//! `rs_reactive::Effect` and write the result into the arena (text
//! marks its node layout-dirty — text metrics feed Taffy; classes
//! ask for a restyle and the frame's diff categorizes the change,
//! so a paint-only class toggle costs no layout pass). Equal
//! signal writes never reach the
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

use crate::cascade::{compute_style_one, compute_styles};
use crate::input::{HitContext, InputDispatcher, InputEvent};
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
    /// M6: synthetic/winit input dispatch + text fields.
    pub input: InputDispatcher,
    /// M6: scroll offsets hook for hit testing (always empty until
    /// scrolling lands; threaded so hit testing never rewrites).
    pub scroll_offsets: HashMap<NodeId, (f32, f32)>,
    /// M6: caret blink clock (ms). Advanced only by `advance_clock`,
    /// which the platform calls on its 500 ms timer wake; tests
    /// drive it directly. Blink phase derives from this clock, so
    /// a focused field redraws at ~1 fps toggle (2 frames/s worst
    /// case counting the redraw right after a toggle) and a blurred
    /// field never wakes.
    clock_ms: u64,
    caret_on: bool,
    /// M6: nodes whose computed style changed due to interaction
    /// state in the last interaction restyle (cumulative). The
    /// acceptance counters assert on deltas of this.
    pub interaction_changed: u64,
    /// Interaction-changed nodes recorded by `dispatch`, consumed
    /// (restyled) by the next `frame`.
    pending_interaction: Vec<NodeId>,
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
            input: InputDispatcher::new(),
            scroll_offsets: HashMap::new(),
            clock_ms: 0,
            caret_on: true,
            interaction_changed: 0,
            pending_interaction: Vec::new(),
            last_layout_visited: 0,
        }
    }

    /// Shared arena handle — the same cell the pipeline reads.
    /// Bindings and event handlers write through it.
    pub fn arena(&self) -> Rc<RefCell<NodeArena>> {
        self.arena.clone()
    }

    /// Borrow the arena (platform cursor lookup reads hover styles).
    pub fn arena_ref(&self) -> std::cell::Ref<'_, NodeArena> {
        self.arena.borrow()
    }

    pub fn styles(&self) -> &HashMap<NodeId, ComputedStyle> {
        &self.styles
    }

    /// Laid-out rect of a node from the last layout pass (logical
    /// px), or zeros if it has none (display:none / not yet laid
    /// out). Test + platform convenience over `last_rects`.
    pub fn rect_of(&self, id: NodeId) -> (f32, f32, f32, f32) {
        self.last_rects
            .get(&id)
            .map_or((0.0, 0.0, 0.0, 0.0), |r| (r.x, r.y, r.width, r.height))
    }

    /// Hit-test a logical point against the last layout (same code
    /// path `frame` uses for coalesced hover).
    pub fn hit_at(&self, x: f32, y: f32) -> Option<NodeId> {
        let a = self.arena.borrow();
        let ctx = HitContext {
            rects: &self.last_rects,
            scroll_offsets: &self.scroll_offsets,
        };
        crate::input::hit_test(&a, &self.styles, &ctx, x, y)
    }

    /// Register an `input` element as a text field two-way bound to
    /// `signal` (M6). Returns the field's text child, if any.
    /// Typing writes the signal; external signal writes sync back
    /// into the text child on the next frame (caret clamped).
    pub fn bind_field(&mut self, field: NodeId, signal: Signal<String>) -> Option<NodeId> {
        let a = self.arena.borrow();
        self.input.register_field(&a, field, Some(signal))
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
                // No dirty mark here: the frame's restyle diff owns
                // categorization (M6 follow-up to the M5 class hole —
                // a paint-only class toggle must cost ZERO layout
                // passes, which an unconditional layout mark would
                // defeat). `restyle_needed` drives that diff.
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

    /// Restyle exactly the nodes in `changed` whose computed style
    /// actually differs now (interaction flags already flipped in the
    /// arena), plus descendants when a changed node is an ancestor
    /// of others (`.card:hover .title`). Returns (changed_count,
    /// needs_layout). Per-node cascade brings the inherited parent
    /// style from the *current* map, which is refreshed for every
    /// changed node before descendants are examined, so a parent's
    /// new inherited values reach children in the same pass.
    ///
    /// Bounding (the M6 instruction's "decide how affected nodes are
    /// found, and bound it"): candidates = changed nodes +
    /// descendants of any changed node. That is the tightest sound
    /// bound without a selector index: a state flip on node X can
    /// only change styles of X itself (its own pseudo-classes) and
    /// nodes whose selectors mention X as an ancestor/sibling —
    /// descendants are the reachable set for the common
    /// ancestor-hover pattern; siblings share the same parent walk
    /// when the parent itself is the changed node. `.btn:hover`
    /// alone candidates exactly the button. Whole-tree recompute
    /// stays in `compute_styles` for stylesheet swaps (M4).
    fn restyle_changed(&mut self, changed: &[NodeId]) -> (usize, bool) {
        if changed.is_empty() {
            return (0, false);
        }
        self.restyles += 1;
        // Candidate set: changed nodes + their descendants.
        let mut cand: Vec<NodeId> = Vec::new();
        {
            let a = self.arena.borrow();
            for id in changed {
                cand.push(*id);
                let Some(node) = a.get(*id) else { continue };
                let mut stack: Vec<NodeId> = node.children.clone();
                while let Some(c) = stack.pop() {
                    cand.push(c);
                    if let Some(cn) = a.get(c) {
                        stack.extend(cn.children.iter().copied());
                    }
                }
            }
        }
        cand.sort();
        cand.dedup();
        let mut changed_count = 0usize;
        let mut needs_layout = false;
        // Arena preorder so parents refresh before children inherit.
        let order = {
            let a = self.arena.borrow();
            let pos: HashMap<NodeId, usize> = a
                .preorder()
                .iter()
                .enumerate()
                .map(|(i, id)| (*id, i))
                .collect();
            let mut v = cand;
            v.sort_by_key(|id| pos.get(id).copied().unwrap_or(usize::MAX));
            v
        };
        for id in order {
            let parent_style = {
                let a = self.arena.borrow();
                a.get(id)
                    .and_then(|n| n.parent)
                    .and_then(|par| self.styles.get(&par))
                    .cloned()
            };
            let new_style = {
                let a = self.arena.borrow();
                compute_style_one(&a, &self.rules, id, parent_style.as_ref())
            };
            let old_style = self.styles.get(&id).cloned();
            if old_style.as_ref() == Some(&new_style) {
                continue;
            }
            changed_count += 1;
            match (old_style.as_ref(), &new_style) {
                (Some(old), _) => {
                    let cat = crate::restyle::categorize(old, &new_style);
                    let mut a = self.arena.borrow_mut();
                    if let Some(n) = a.get_mut(id) {
                        match cat {
                            Some(crate::restyle::Category::Layout) => {
                                n.mark_layout_dirty();
                                needs_layout = true;
                            }
                            Some(crate::restyle::Category::Paint) => n.mark_paint_dirty(),
                            Some(crate::restyle::Category::Composite) => n.mark_composite_dirty(),
                            None => {}
                        }
                    }
                }
                (None, _) => {
                    needs_layout = true;
                    let mut a = self.arena.borrow_mut();
                    if let Some(n) = a.get_mut(id) {
                        n.mark_layout_dirty();
                    }
                }
            }
            self.tree.set_style(id, &new_style);
            self.styles.insert(id, new_style);
        }
        (changed_count, needs_layout)
    }

    /// Inject one synthetic/winit-translated event through the same
    /// dispatch the platform uses (M6). Pointer moves only record
    /// the position (coalesced; hit-tested in `frame`). Other
    /// events dispatch immediately. Returns the nodes whose
    /// interaction state changed (the frame restyles exactly those
    /// plus their descendants). Call `frame` afterwards to flush,
    /// restyle, layout and paint.
    pub fn dispatch(&mut self, ev: InputEvent) -> Vec<NodeId> {
        // Grapheme measurer over our own engine. Field-disjoint
        // borrows: the closure captures &styles/&arena-borrow and
        // &mut engine is impossible while &mut arena is held, so we
        // take the engine out for the dispatch and put it back.
        let mut engine = std::mem::replace(&mut self.engine, TextEngine::new());
        let measure = |engine: &mut TextEngine,
                       styles: &HashMap<NodeId, ComputedStyle>,
                       id: NodeId,
                       g: &str|
         -> f32 {
            let st = styles
                .get(&id)
                .map_or(rs_render::text::TextStyle::default(), |s| {
                    crate::layout::text_style_of(s)
                });
            let shaped = engine.shape(g, st, rs_render::text::TextAlign::Start, f32::INFINITY);
            shaped.width
        };
        let styles = self.styles.clone();
        let mut a = self.arena.borrow_mut();
        let ctx = HitContext {
            rects: &self.last_rects,
            scroll_offsets: &self.scroll_offsets,
        };
        let changed =
            self.input
                .dispatch_with_engine(&mut a, &styles, &ctx, ev, &mut engine, &measure);
        drop(a);
        self.engine = engine;
        self.pending_interaction.extend(changed.iter().copied());
        changed
    }

    /// Advance the caret-blink clock by `dt_ms` (platform timer wake
    /// calls this; tests drive it directly). The caret toggles every
    /// 500 ms while a field is focused — at most ~2 redraws/second,
    /// and zero wakes (hence 0% idle CPU) once blurred. Returns true
    /// when the caret phase flipped and a frame is due.
    pub fn advance_clock(&mut self, dt_ms: u64) -> bool {
        // No focused field => no blink, no wake. The platform only
        // calls this from its timer while `input.blink_active()`,
        // and the clock does not advance while blurred, so a
        // refocused field resumes mid-phase instead of jumping.
        if !self.input.blink_active() {
            return false;
        }
        self.clock_ms += dt_ms;
        let on = (self.clock_ms / 500).is_multiple_of(2);
        if on == self.caret_on {
            return false;
        }
        self.caret_on = on;
        if let Some(f) = self.input.focused()
            && let Some(st) = self.input.field_mut(f)
        {
            st.caret_visible = on;
        }
        if let Some(f) = self.input.focused()
            && !self.input.dirty_fields.contains(&f)
        {
            self.input.dirty_fields.push(f);
        }
        true
    }

    /// One frame. Order (M6): flush reactive effects → coalesced
    /// hover hit-test → interaction restyle (bounded candidates) →
    /// class-hole restyle → signal→field sync → layout iff dirty →
    /// paint (+ caret/selection overlay) → re-evaluate hover once
    /// if layout moved things under a stationary pointer.
    /// `Clean` guarantees: no restyle, no layout pass, no paint
    /// compose, no counters moved.
    pub fn frame(&mut self, available: (f32, f32)) -> (FrameOutcome, Vec<DrawCmd>) {
        rs_reactive::flush();
        let mut interaction = self.take_pending_interaction();
        // Step 0: coalesced hover (once per frame, latest position).
        {
            let mut a = self.arena.borrow_mut();
            let ctx = HitContext {
                rects: &self.last_rects,
                scroll_offsets: &self.scroll_offsets,
            };
            let ch = self.input.update_hover(&mut a, &self.styles.clone(), &ctx);
            interaction.extend(ch);
        }
        let mut restyled = false;
        if !interaction.is_empty() {
            let (n, needs_layout) = self.restyle_changed(&interaction);
            self.interaction_changed += n as u64;
            if needs_layout {
                restyled = true;
            }
        }
        let want_restyle = self.restyle_needed.replace(false);
        if want_restyle {
            // Exactly ONE restyle per frame that consumes a class
            // hole (M5 follow-up 3 acceptance). Categorize per
            // changed node: layout runs IFF some changed property
            // is layout-affecting (display flips also structural).
            self.restyles += 1;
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
            let mut any_layout = display_flipped;
            let mut changed_ids: Vec<NodeId> = Vec::new();
            for (id, ns) in &new_styles {
                let Some(os) = old.get(id) else { continue };
                if os != ns {
                    match crate::restyle::categorize(os, ns) {
                        Some(crate::restyle::Category::Layout) => any_layout = true,
                        Some(crate::restyle::Category::Paint)
                        | Some(crate::restyle::Category::Composite)
                        | None => changed_ids.push(*id),
                    }
                    self.tree.set_style(*id, ns);
                }
            }
            // Mark non-layout changes dirty so the paint-only path
            // below actually repaints (layout-category nodes get
            // their layout dirty from the tree.set_style above via
            // the propagation scan once restyled=>needs_layout).
            {
                let mut a = self.arena.borrow_mut();
                for id in &changed_ids {
                    if let Some(n) = a.get_mut(*id) {
                        n.mark_paint_dirty();
                    }
                }
            }
            if any_layout {
                restyled = true;
            }
            self.styles = new_styles;
        }
        // Signal→field sync (external writes into bound inputs).
        let field_changed = {
            let mut a = self.arena.borrow_mut();
            self.input.sync_from_signals(&mut a)
        };
        if field_changed {
            // Precisely the synced fields' text nodes (NOT the
            // whole tree — the M5 acceptance discipline applies to
            // field sync too).
            let mut a = self.arena.borrow_mut();
            for id in self.input.dirty_fields.clone() {
                if let Some(st) = self.input.field(id)
                    && let Some(n) = a.get_mut(st.text_node)
                {
                    n.mark_layout_dirty();
                }
            }
        }
        // One preorder pass: collect layout-dirty nodes for the
        // tree and note any dirty node (M6 scaling follow-up: the
        // frame used to walk the tree three times here).
        let mut layout_dirty_nodes: Vec<NodeId> = Vec::new();
        let mut any_dirty = false;
        {
            let a = self.arena.borrow();
            for id in a.preorder() {
                if let Some(n) = a.get(id) {
                    if n.dirty.layout {
                        layout_dirty_nodes.push(id);
                    }
                    if n.dirty.any() {
                        any_dirty = true;
                    }
                }
            }
        }
        for id in &layout_dirty_nodes {
            self.tree.mark_dirty(*id);
        }
        let needs_layout = self.structural || !layout_dirty_nodes.is_empty() || restyled;
        let paint_dirty = any_dirty || !self.input.dirty_fields.is_empty();
        if !needs_layout && !paint_dirty && !field_changed {
            return (FrameOutcome::Clean, Vec::new());
        }
        let mut laid = false;
        let mut cmds = if needs_layout {
            laid = true;
            if self.structural {
                self.tree.sync_structure(&self.arena.borrow(), &self.styles);
                self.structural = false;
            }
            let laid_out = self.tree.compute(
                &self.arena.borrow(),
                &self.styles,
                &mut self.engine,
                available,
            );
            self.last_layout_visited = laid_out.nodes_visited;
            self.counters.inc_layout_pass();
            self.last_rects = laid_out.rects.clone();
            self.paint.paint(
                &self.arena.borrow(),
                &self.styles,
                &laid_out.rects,
                &mut self.engine,
            )
        } else {
            self.paint.paint(
                &self.arena.borrow(),
                &self.styles,
                &self.last_rects,
                &mut self.engine,
            )
        };
        // Caret/selection overlay for dirty fields.
        self.append_caret_overlays(&mut cmds);
        self.input.dirty_fields.clear();
        self.clear_dirty();
        // Step 4: layout may have slid an element under a stationary
        // pointer — re-evaluate hover once. If it changed, restyle
        // and repaint in THIS frame (no extra frame, no extra
        // layout pass unless the restyle itself is layout-affecting,
        // in which case deferred pipelines handle it next frame;
        // the common color-only hover costs paint only).
        if laid {
            let mut a = self.arena.borrow_mut();
            let ctx = HitContext {
                rects: &self.last_rects,
                scroll_offsets: &self.scroll_offsets,
            };
            let ch = self.input.update_hover(&mut a, &self.styles.clone(), &ctx);
            drop(a);
            if !ch.is_empty() {
                let (n, needs_layout2) = self.restyle_changed(&ch);
                self.interaction_changed += n as u64;
                if !needs_layout2 {
                    cmds = self.paint.paint(
                        &self.arena.borrow(),
                        &self.styles,
                        &self.last_rects,
                        &mut self.engine,
                    );
                    self.append_caret_overlays(&mut cmds);
                    self.clear_dirty();
                }
                // needs_layout2: left dirty for the next frame()
                // (rare: hover rule changes padding).
            }
        }
        self.counters.inc_frames();
        self.counters.inc_rebuilds();
        (FrameOutcome::Drew, cmds)
    }

    /// Pending interaction-changed nodes recorded by `dispatch`
    /// (press/release/key paths). Hover updates fold in during
    /// `frame` step 0. Returns and clears the list.
    fn take_pending_interaction(&mut self) -> Vec<NodeId> {
        std::mem::take(&mut self.pending_interaction)
    }

    /// Caret + selection overlay for dirty fields: selection is a
    /// translucent rect behind the text (emitted BEFORE the field's
    /// text run in z-order is impossible post-hoc — the pipeline
    /// appends overlays after paint, so selection draws OVER glyphs
    /// with alpha 0.35, which reads correctly), caret is a 2px bar
    /// while `caret_visible`.
    fn append_caret_overlays(&mut self, cmds: &mut Vec<DrawCmd>) {
        use rs_render::display_list::RoundedRect;
        let dirty = self.input.dirty_fields.clone();
        let a = self.arena.borrow();
        for id in dirty {
            let Some(st) = self.input.field(id) else {
                continue;
            };
            let Some(rect) = self.last_rects.get(&id) else {
                continue;
            };
            let Some(style) = self.styles.get(&id) else {
                continue;
            };
            let text_style = crate::layout::text_style_of(style);
            let inset_x =
                style.padding[3].resolve(Some(rect.width), 0.0) + style.border_width[3].max(0.0);
            let inset_y =
                style.padding[0].resolve(Some(rect.width), 0.0) + style.border_width[0].max(0.0);
            let value = match a.get(st.text_node).map(|n| &n.kind) {
                Some(crate::node::NodeKind::Text(t)) => t.clone(),
                _ => continue,
            };
            let graphemes: Vec<&str> =
                unicode_segmentation::UnicodeSegmentation::graphemes(value.as_str(), true)
                    .collect();
            let (s, e) = st.selection();
            // Measure via the pipeline engine (cache-warm): the
            // prefix shape is a hit after the first frame.
            let engine = &mut self.engine;
            let mut measure_from = |upto: usize| -> f32 {
                let prefix: String = graphemes[..upto.min(graphemes.len())].concat();
                engine
                    .shape(
                        &prefix,
                        text_style,
                        rs_render::text::TextAlign::Start,
                        f32::INFINITY,
                    )
                    .width
            };
            if s != e {
                let x0 = rect.x + inset_x + measure_from(s);
                let x1 = rect.x + inset_x + measure_from(e);
                let h = text_style.line_height;
                cmds.push(DrawCmd::RoundedRect {
                    x: x0,
                    y: rect.y + inset_y,
                    width: (x1 - x0).max(1.0),
                    height: h,
                    style: RoundedRect {
                        radius: 0.0,
                        fill: [0.25, 0.45, 0.95, 0.35],
                        border_color: [0.0, 0.0, 0.0, 0.0],
                        border_width: 0.0,
                    },
                });
            }
            if st.caret_visible {
                let cx = rect.x + inset_x + measure_from(st.caret);
                cmds.push(DrawCmd::RoundedRect {
                    x: cx,
                    y: rect.y + inset_y,
                    width: 2.0,
                    height: text_style.line_height,
                    style: RoundedRect {
                        radius: 0.0,
                        fill: [1.0, 1.0, 1.0, 1.0],
                        border_color: [0.0, 0.0, 0.0, 0.0],
                        border_width: 0.0,
                    },
                });
            }
        }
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
