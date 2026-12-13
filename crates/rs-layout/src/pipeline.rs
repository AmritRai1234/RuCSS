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
use std::collections::{HashMap, HashSet};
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
    // ---- M6.1 incremental display list state ----
    /// Explicit dirty sets (the frame never scans the whole tree
    /// for dirty flags any more — the M6 scaling follow-up found
    /// three O(N) preorder walks + a HashMap clone per frame).
    /// Populated at every mark site via the `note_*_dirty` helpers;
    /// text holes (effects) write into `text_dirty_sink`, merged
    /// here at frame start.
    dirty_layout: HashSet<NodeId>,
    dirty_paint: HashSet<NodeId>,
    dirty_composite: HashSet<NodeId>,
    /// Shared sink for hole effects (same Rc-cell pattern as
    /// `restyle_needed`): `bind_text` effects can't touch `&mut
    /// self`, so they record layout-dirty nodes here.
    text_dirty_sink: Rc<RefCell<HashSet<NodeId>>>,
    /// Cached preorder (paint splice order), rebuilt only on
    /// structural frames — never per frame.
    order: Vec<NodeId>,
    /// Monotonic counter bumped by `mark_structural` so the frame
    /// hook can tell "order went stale" without a scan.
    structural_gen: u64,
    order_gen: u64,
    /// Nodes left layout-dirty by a step-4 hover restyle that lands
    /// AFTER this frame's layout (deferred to the next frame, as
    /// before — but now the frame composes once, before restyle).
    pending_layout: HashSet<NodeId>,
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
            dirty_layout: HashSet::new(),
            dirty_paint: HashSet::new(),
            dirty_composite: HashSet::new(),
            text_dirty_sink: Rc::new(RefCell::new(HashSet::new())),
            order: Vec::new(),
            structural_gen: 0,
            order_gen: u64::MAX,
            pending_layout: HashSet::new(),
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
        self.structural_gen += 1;
    }

    /// Record a node as layout-dirty (implies paint-dirty).
    pub fn note_layout_dirty(&mut self, id: NodeId) {
        self.dirty_layout.insert(id);
        self.dirty_paint.insert(id);
    }

    /// Record a node as paint-dirty (chunk rebuild, zero layout).
    pub fn note_paint_dirty(&mut self, id: NodeId) {
        self.dirty_paint.insert(id);
    }

    /// Record a node as composite-dirty (uniform update only:
    /// zero chunk rebuilds — the M7 fast-path seam).
    pub fn note_composite_dirty(&mut self, id: NodeId) {
        self.dirty_composite.insert(id);
    }

    /// Bind a text hole: mirrors the signal's string form into the
    /// node's text, layout-dirtying it only when the text changes.
    pub fn bind_text<T>(&self, node: NodeId, signal: Signal<T>) -> rs_reactive::Effect
    where
        T: Clone + PartialEq + ToString + 'static,
    {
        let arena = self.arena.clone();
        let sink = self.text_dirty_sink.clone();
        rs_reactive::Effect::new(move || {
            let text = signal.get().to_string();
            let mut a = arena.borrow_mut();
            if a.set_text(node, text) {
                // M6.1: announce via the shared sink (effects hold
                // no &mut Pipeline); frame() merges it into the
                // dirty sets before gating.
                sink.borrow_mut().insert(node);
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
        // Diff + arena dirty flags via the M4 restyler. The old
        // map is borrowed immutably through the call (apply_styles
        // only reads it); the restyler marks per-node category
        // flags, which we harvest into the dirty sets right after
        // (M6.1: flags stay the restyler's interface, sets are the
        // frame's — harvesting is O(changed), via the flags the
        // restyler just set on those nodes only).
        let (new_styles, _stats) = {
            let mut a = self.arena.borrow_mut();
            crate::restyle::apply_styles(&mut a, &self.styles, &rules)
        };
        self.rules = rules;
        self.restyles += 1;
        let mut display_flipped = false;
        {
            for (id, ns) in &new_styles {
                if let Some(old) = self.styles.get(id) {
                    if old == ns {
                        continue;
                    }
                    if old.display != ns.display {
                        display_flipped = true;
                    }
                    match crate::restyle::categorize(old, ns) {
                        Some(crate::restyle::Category::Layout) => {
                            self.dirty_layout.insert(*id);
                            self.dirty_paint.insert(*id);
                        }
                        Some(crate::restyle::Category::Paint) => {
                            self.dirty_paint.insert(*id);
                        }
                        Some(crate::restyle::Category::Composite) => {
                            self.dirty_composite.insert(*id);
                            self.dirty_paint.insert(*id);
                        }
                        None => {}
                    }
                } else {
                    self.dirty_layout.insert(*id);
                    self.dirty_paint.insert(*id);
                }
            }
        }
        if display_flipped {
            self.mark_structural();
        }
        for (id, ns) in &new_styles {
            if self.styles.get(id) != Some(ns) {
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
        // Parents before children (inheritance): depth sort
        // (M6.1 — this used to build a whole-tree preorder position
        // HashMap per interaction restyle, an O(N) tax on every
        // hover at 100k nodes). Depth = parent-chain length; ties
        // keep NodeId order (stable, irrelevant for inheritance).
        let order = {
            let a = self.arena.borrow();
            let mut v = cand;
            let depth = |id: NodeId| {
                let mut d = 0usize;
                let mut cur = a.get(id).and_then(|n| n.parent);
                while let Some(par) = cur {
                    d += 1;
                    cur = a.get(par).and_then(|n| n.parent);
                }
                d
            };
            v.sort_by_key(|&id| (depth(id), id));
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
                    match cat {
                        Some(crate::restyle::Category::Layout) => {
                            self.note_layout_dirty(id);
                            needs_layout = true;
                        }
                        Some(crate::restyle::Category::Paint) => self.note_paint_dirty(id),
                        Some(crate::restyle::Category::Composite) => {
                            self.note_composite_dirty(id);
                            // Uniform refresh rides the paint pass
                            // (chunk key unchanged => zero rebuilds).
                            self.dirty_paint.insert(id);
                        }
                        None => {}
                    }
                }
                (None, _) => {
                    needs_layout = true;
                    self.note_layout_dirty(id);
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
        // M6.1: field-disjoint borrows — `&self.styles` while
        // `&mut self.input` and the arena cell are borrowed (no
        // whole-map clone per event any more).
        let mut a = self.arena.borrow_mut();
        let ctx = HitContext {
            rects: &self.last_rects,
            scroll_offsets: &self.scroll_offsets,
        };
        let changed =
            self.input
                .dispatch_with_engine(&mut a, &self.styles, &ctx, ev, &mut engine, &measure);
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
        // Merge hole-effect announcements (M6.1 dirty sets).
        {
            let sink = std::mem::take(&mut *self.text_dirty_sink.borrow_mut());
            for id in sink {
                self.dirty_layout.insert(id);
                self.dirty_paint.insert(id);
            }
        }
        let mut interaction = self.take_pending_interaction();
        // Step 0: coalesced hover (once per frame, latest position).
        // Field-disjoint borrows (M6.1): no `styles` clone.
        {
            let mut a = self.arena.borrow_mut();
            let ctx = HitContext {
                rects: &self.last_rects,
                scroll_offsets: &self.scroll_offsets,
            };
            let ch = self.input.update_hover(&mut a, &self.styles, &ctx);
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
        if self.restyle_needed.replace(false) {
            // Class hole (M5 follow-up 3): exactly ONE restyle; the
            // frame diff categorizes (paint-only classes cost zero
            // layout). M6.1: diff against &self.styles before
            // replacing — no whole-map clone.
            self.restyles += 1;
            let new_styles = {
                let a = self.arena.borrow();
                compute_styles(&a, &self.rules)
            };
            let mut display_flipped = false;
            let mut any_layout = false;
            for (id, ns) in &new_styles {
                match self.styles.get(id) {
                    Some(os) if os == ns => continue,
                    Some(os) => {
                        if os.display != ns.display {
                            display_flipped = true;
                        }
                        match crate::restyle::categorize(os, ns) {
                            Some(crate::restyle::Category::Layout) => any_layout = true,
                            Some(crate::restyle::Category::Paint) => {
                                self.dirty_paint.insert(*id);
                            }
                            Some(crate::restyle::Category::Composite) => {
                                self.dirty_composite.insert(*id);
                                self.dirty_paint.insert(*id);
                            }
                            None => {}
                        }
                    }
                    None => any_layout = true,
                }
                self.tree.set_style(*id, ns);
            }
            if display_flipped {
                self.mark_structural();
            }
            if any_layout {
                restyled = true;
            }
            self.styles = new_styles;
        }
        // Signal->field sync (external writes into bound inputs).
        let field_changed = {
            let mut a = self.arena.borrow_mut();
            self.input.sync_from_signals(&mut a)
        };
        if field_changed {
            // Precisely the synced fields' text nodes (M5 rule).
            for id in self.input.dirty_fields.clone() {
                if let Some(st) = self.input.field(id) {
                    self.note_layout_dirty(st.text_node);
                }
            }
        }
        // Deferred step-4 layout work from the previous frame.
        if !self.pending_layout.is_empty() {
            let pending: Vec<NodeId> = self.pending_layout.drain().collect();
            for id in pending {
                self.note_layout_dirty(id);
            }
        }
        // Compat: nodes dirtied via raw arena flags (direct arena
        // access by app code) are harvested on structural frames
        // only — the sets are authoritative otherwise.
        if self.structural {
            let a = self.arena.borrow();
            for id in a.preorder() {
                if let Some(n) = a.get(id) {
                    if n.dirty.layout {
                        self.dirty_layout.insert(id);
                    }
                    if n.dirty.paint {
                        self.dirty_paint.insert(id);
                    }
                    if n.dirty.composite {
                        self.dirty_composite.insert(id);
                    }
                }
            }
        }
        let needs_layout = self.structural || !self.dirty_layout.is_empty() || restyled;
        let paint_dirty = !self.dirty_paint.is_empty()
            || !self.dirty_composite.is_empty()
            || !self.input.dirty_fields.is_empty();
        if !needs_layout && !paint_dirty && !field_changed {
            return (FrameOutcome::Clean, Vec::new());
        }
        // Order cache (paint splice order): structural frames only.
        if self.structural || self.order_gen != self.structural_gen || self.order.is_empty() {
            self.order = self.arena.borrow().preorder();
            self.order_gen = self.structural_gen;
            // M6.1: the paint rebuild pass iterates the dirty set
            // only, so a structural frame must seed it with every
            // ordered id (inserts/reparents anywhere in the tree).
            // Structural frames are already O(N) (rebuild + order),
            // so this changes no complexity class.
            for &id in &self.order {
                self.dirty_paint.insert(id);
            }
        }
        let laid = needs_layout;
        if laid {
            if self.structural {
                self.tree.sync_structure(&self.arena.borrow(), &self.styles);
                self.structural = false;
            }
            for id in &self.dirty_layout {
                self.tree.mark_dirty(*id);
            }
            let laid_out = self.tree.compute(
                &self.arena.borrow(),
                &self.styles,
                &mut self.engine,
                available,
            );
            self.last_layout_visited = laid_out.nodes_visited;
            self.counters.inc_layout_pass();
            self.last_rects = laid_out.rects;
            // Chunks of moved/resized boxes are keyed by size, and
            // the splice pass applies current positions — so a
            // layout pass does NOT dirty paint for moved nodes
            // (parent_move_rebuilds_zero_fragments). Paint-dirty
            // nodes from restyles/holes are already in the set.
        }
        // Step 4 (M6.1): re-evaluate hover AFTER layout but BEFORE
        // the frame's single compose. The old code composed, then
        // threw the compose away and repainted when step-4 hover
        // changed (double compose counted in counters). Now the
        // hover restyle folds into `dirty_paint`/`dirty_composite`
        // and the ONE compose below picks it up. A layout-affecting
        // hover restyle still defers to the next frame (its nodes
        // wait in `pending_layout`) — same semantics, one compose.
        if laid {
            let ch = {
                let mut a = self.arena.borrow_mut();
                let ctx = HitContext {
                    rects: &self.last_rects,
                    scroll_offsets: &self.scroll_offsets,
                };
                self.input.update_hover(&mut a, &self.styles, &ctx)
            };
            if !ch.is_empty() {
                let (n, needs_layout2) = self.restyle_changed(&ch);
                self.interaction_changed += n as u64;
                if needs_layout2 {
                    // restyle_changed put these in dirty_layout;
                    // move them to pending so this frame's gate
                    // (already passed) isn't re-triggered and the
                    // layout runs next frame instead.
                    let deferred: Vec<NodeId> = self
                        .dirty_layout
                        .intersection(&self.dirty_paint)
                        .copied()
                        .collect();
                    for id in deferred {
                        self.dirty_layout.remove(&id);
                        self.pending_layout.insert(id);
                    }
                }
            }
        }
        // Snapshot the paint dirty union for this compose, then
        // clear the sets (flags below are cleared per set member —
        // no whole-tree walk any more).
        let mut paint_dirty_set = std::mem::take(&mut self.dirty_paint);
        paint_dirty_set.extend(self.dirty_composite.drain());
        let mut cmds = self.paint.paint(
            &self.arena.borrow(),
            &self.styles,
            &self.last_rects,
            &self.order,
            &paint_dirty_set,
            &mut self.engine,
        );
        self.append_caret_overlays(&mut cmds);
        self.input.dirty_fields.clear();
        self.dirty_layout.clear();
        self.dirty_composite.clear();
        self.clear_flagged(&paint_dirty_set);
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

    /// Clear arena dirty FLAGS for exactly the ids in `ids`
    /// (M6.1: the sets are authoritative; flags are cleared so the
    /// structural-frame compat harvest doesn't resurrect them).
    fn clear_flagged(&mut self, ids: &HashSet<NodeId>) {
        if ids.is_empty() {
            return;
        }
        let mut a = self.arena.borrow_mut();
        for &id in ids {
            if let Some(n) = a.get_mut(id) {
                n.clear_dirty();
            }
        }
    }
}
