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

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use rs_reactive::Signal;
use rs_render::display_list::{Affine2, DrawCmd};
use rs_render::instrumentation::Counters;
use rs_render::text::TextEngine;
use rs_style::{ComputedStyle, KeyframesRule, StyleRuleOwned};

use crate::anim::{AnimEngine, AnimValue, PropCategory};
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

/// A post-dispatch mount closure queued by a handler (M8.1):
/// applied after dispatch completes and all `RefCell` borrows are
/// dropped, so no borrow ever spans user code.
pub(crate) type PendingMount = Box<dyn FnOnce()>;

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
    ///
    /// M8.1: wrapped in `Rc<RefCell<..>>` because mount/unmount
    /// (template builder, handlers) touches the dispatcher while
    /// the pipeline itself is borrowed elsewhere (dispatch, frame
    /// tree ops). **Borrow rule (M8.1): no `RefCell` borrow — on
    /// this cell, the arena cell, or any MountCtx cell — is ever
    /// held while a user closure runs.** Handlers therefore
    /// queue structural work through the MountCtx pending queues
    /// (applied after dispatch completes) instead of touching the
    /// arena/input cells mid-bubble; scope disposal (reactive-only)
    /// is immediate and safe. `bubble` clones the handler list in
    /// a scoped block and drops the map borrow before invoking.
    pub input: Rc<RefCell<InputDispatcher>>,
    /// Template-builder structural sink (M8.1): set by mounts,
    /// unmounts and reparents; merged in `frame()` as ONE
    /// structural flag (one layout pass per frame, never one per
    /// node).
    pub(crate) structural_sink: Rc<Cell<bool>>,
    /// Nodes created since the pipeline's last style computation
    /// (M8.1 mount path): their styles are computed in `frame()`
    /// before layout, in creation (preorder) order.
    pub(crate) new_nodes_sink: Rc<RefCell<Vec<NodeId>>>,
    /// Arena removals deferred until dispatch completes (M8.1):
    /// a handler that unmounts its own element (or flips an `if`
    /// containing it) queues here; `dispatch` applies them after
    /// the bubble finishes and its cell borrows are dropped.
    pub(crate) pending_removals: Rc<RefCell<Vec<NodeId>>>,
    /// Mounts deferred until dispatch completes (M8.1): a
    /// handler that mounts nodes queues a closure here; applied
    /// after dispatch (same post-dispatch drain as removals).
    pub(crate) pending_mounts: Rc<RefCell<Vec<PendingMount>>>,

    /// True while `dispatch` is running user handlers (M8.1):
    /// mount/unmount calls through a MountCtx queue instead of
    /// touching the arena (whose cell the dispatch holds).
    pub(crate) dispatching: Rc<Cell<bool>>,
    /// Cumulative DOM moves performed by keyed `for` diffs
    /// (M8.1): the LIS minimal-move claim is asserted against
    /// this counter in tests, not assumed.
    pub(crate) dom_moves: Rc<Cell<u64>>,
    /// Scoped component styles (M8.1): (scope_id, rules, keyframes)
    /// in registration order. `rules`/`keyframes` fields stay the
    /// GLOBAL sets; effective sets are globals + scoped in
    /// registration order (`effective_rules`/`effective_keyframes`,
    /// cached and rebuilt on add/reload). Hot reload of the
    /// *global* stylesheet keeps scoped sets (`reload_styles`
    /// only swaps globals); `reload_scoped` is the M9 hot-swap
    /// seam for one component.
    scoped_rules: Vec<(String, Vec<StyleRuleOwned>, Vec<KeyframesRule>)>,
    effective_rules_cache: Rc<RefCell<Vec<StyleRuleOwned>>>,
    effective_keyframes_cache: Rc<RefCell<Vec<KeyframesRule>>>,
    /// Shared ctx cells for the template builder (built once per
    /// `mount_component` from the fields above).
    pub(crate) ctx_cells: crate::template::CtxCells,
    /// M8.2: scoped styles queued by nested component mounts
    /// (`CtxCells::register_scoped`); drained after mounts and
    /// at frame start.
    scoped_sink: Rc<RefCell<Vec<(String, String, String)>>>,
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
    // ---- M7 animation state ----
    /// Animation engine (transitions + keyframe animations).
    /// Overrides are NEVER written into `styles` — the pristine
    /// cascade map stays the diff source; layout/paint overrides
    /// patch a per-frame effective map instead.
    anim: AnimEngine,
    /// `@keyframes` rules from the current stylesheet (M7).
    keyframes: Vec<KeyframesRule>,
    /// Overrides sampled by the most recent tick (this frame's
    /// values while `frame()` composes). Consumed by paint
    /// splice (composite) and the layout/paint patch below.
    anim_overrides: HashMap<NodeId, HashMap<String, AnimValue>>,
    /// Pristine (un-overridden) computed styles. `styles` holds
    /// each frame's EFFECTIVE map (pristine + layout/paint
    /// overrides patched); every restyle diff reads/writes this
    /// one so an animated value can never masquerade as a
    /// computed change (phantom transition, broken snap).
    base_styles: HashMap<NodeId, ComputedStyle>,
    /// Nodes whose keyframe animation still needs a (re)sync once
    /// their rect is current (mount, insert, animation-declaration
    /// change, reload), mapped to the animation name they had
    /// BEFORE the change (`None` = fresh/forced sync). The engine
    /// keeps a running animation alive when the name is unchanged,
    /// so a sync triggered by layout timing alone (structural
    /// frames queue every node) never restarts a spinner.
    /// Consumed after layout in `frame()`.
    anim_sync_pending: HashMap<NodeId, Option<String>>,
}

impl Pipeline {
    /// Build a pipeline over an existing arena + stylesheet. The
    /// first `frame()` performs the initial full layout (the
    /// persistent tree starts fully dirty).
    pub fn new(arena: NodeArena, rules: Vec<StyleRuleOwned>) -> Self {
        let styles = compute_styles(&arena, &rules);
        let tree = LayoutTree::new(&arena, &styles);
        let base_styles = styles.clone();
        let mut this = Self {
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
            input: Rc::new(RefCell::new(InputDispatcher::new())),
            structural_sink: Rc::new(Cell::new(false)),
            new_nodes_sink: Rc::new(RefCell::new(Vec::new())),
            pending_removals: Rc::new(RefCell::new(Vec::new())),
            pending_mounts: Rc::new(RefCell::new(Vec::new())),
            dispatching: Rc::new(Cell::new(false)),
            dom_moves: Rc::new(Cell::new(0)),
            scoped_sink: Rc::new(RefCell::new(Vec::new())),
            scoped_rules: Vec::new(),
            effective_rules_cache: Rc::new(RefCell::new(Vec::new())),
            effective_keyframes_cache: Rc::new(RefCell::new(Vec::new())),
            ctx_cells: crate::template::CtxCells::empty(),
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
            anim: AnimEngine::new(),
            keyframes: Vec::new(),
            anim_overrides: HashMap::new(),
            base_styles,
            anim_sync_pending: HashMap::new(),
        };
        this.ctx_cells = crate::template::CtxCells::from_pipeline(
            &this.arena,
            &this.input,
            &this.text_dirty_sink,
            &this.restyle_needed,
            &this.structural_sink,
            &this.new_nodes_sink,
            &this.pending_removals,
            &this.pending_mounts,
            &this.dispatching,
            &this.dom_moves,
            &this.scoped_sink,
        );
        this.effective_rules_cache = Rc::new(RefCell::new(this.rules.clone()));
        this
    }

    /// Effective rule set = globals + per-scope sets in
    /// registration order (cached; rebuilt only on add/reload).
    fn rebuild_effective(&mut self) {
        let mut rules = self.rules.clone();
        let mut keyframes = self.keyframes.clone();
        for (_scope, srules, skf) in &self.scoped_rules {
            rules.extend(srules.iter().cloned());
            keyframes.extend(skf.iter().cloned());
        }
        *self.effective_rules_cache.borrow_mut() = rules;
        *self.effective_keyframes_cache.borrow_mut() = keyframes;
    }

    /// Snapshot of the effective rules for a cascade call.
    /// Fast path (no scoped sets): borrow `self.rules` directly.
    fn effective_rules(&self) -> std::borrow::Cow<'_, [StyleRuleOwned]> {
        if self.scoped_rules.is_empty() {
            std::borrow::Cow::Borrowed(&self.rules)
        } else {
            std::borrow::Cow::Owned(self.effective_rules_cache.borrow().clone())
        }
    }

    fn effective_keyframes(&self) -> std::borrow::Cow<'_, [KeyframesRule]> {
        if self.scoped_rules.is_empty() {
            std::borrow::Cow::Borrowed(&self.keyframes)
        } else {
            std::borrow::Cow::Owned(self.effective_keyframes_cache.borrow().clone())
        }
    }

    /// Register (or replace) one component's scoped stylesheet
    /// (M8.1): parses + scopes `css` under `scope_id` at runtime
    /// (the macro emits raw text + id only), then restyles by
    /// diff over the effective set. Hover/focus interaction state
    /// is untouched — the restyle never clears it. Returns
    /// parser warnings (line-mapped to `filename`).
    pub fn add_scoped_styles(
        &mut self,
        css: &str,
        scope_id: &str,
        filename: &str,
    ) -> Vec<rs_style::CssWarning> {
        let (rules, warnings, keyframes) = rs_style::scope_stylesheet(css, filename, scope_id);
        self.set_scoped_styles(scope_id, rules, keyframes);
        warnings
    }

    /// M9 hot-swap seam: replace one scope's rules in place
    /// (same as `add_scoped_styles` on an existing scope). Kept
    /// as its own entry point so the swap path never has to know
    /// registration order bookkeeping.
    pub fn reload_scoped(
        &mut self,
        scope_id: &str,
        css: &str,
        filename: &str,
    ) -> Vec<rs_style::CssWarning> {
        self.add_scoped_styles(css, scope_id, filename)
    }

    fn set_scoped_styles(
        &mut self,
        scope_id: &str,
        rules: Vec<StyleRuleOwned>,
        keyframes: Vec<KeyframesRule>,
    ) {
        match self
            .scoped_rules
            .iter_mut()
            .find(|(id, _, _)| id == scope_id)
        {
            Some(entry) => {
                entry.1 = rules;
                entry.2 = keyframes;
            }
            None => self
                .scoped_rules
                .push((scope_id.to_string(), rules, keyframes)),
        }
        self.rebuild_effective();
        self.restyles += 1;
        let effective: Vec<StyleRuleOwned> = self.effective_rules_cache.borrow().clone();
        let new_styles = {
            let a = self.arena.borrow();
            compute_styles(&a, &effective)
        };
        self.apply_style_diff(new_styles);
    }

    /// Shared restyle-by-diff tail (reload + scoped reload):
    /// categorizes changed nodes into the dirty sets, pushes
    /// tree styles, queues animation syncs, prunes stale
    /// entries. Interaction state (hover/focus) is never touched.
    fn apply_style_diff(&mut self, new_styles: HashMap<NodeId, ComputedStyle>) {
        let mut display_flipped = false;
        for (id, ns) in &new_styles {
            if let Some(old) = self.base_styles.get(id) {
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
        if display_flipped {
            self.mark_structural();
        }
        let changed: HashSet<NodeId> = new_styles
            .iter()
            .filter(|(id, ns)| self.base_styles.get(*id) != Some(*ns))
            .map(|(id, _)| *id)
            .collect();
        for (id, ns) in &new_styles {
            if self.styles.get(id) != Some(ns) {
                self.tree.set_style(*id, ns);
            }
        }
        for id in &changed {
            if let (Some(old), Some(ns)) = (
                self.base_styles.get(id).cloned(),
                new_styles.get(id).cloned(),
            ) {
                self.maybe_queue_anim_sync(*id, Some(&old), &ns);
            }
        }
        let stale: Vec<NodeId> = self
            .base_styles
            .keys()
            .filter(|id| !new_styles.contains_key(id))
            .copied()
            .collect();
        for id in &stale {
            self.base_styles.remove(id);
            self.styles.remove(id);
        }
        self.base_styles = new_styles.clone();
        self.refresh_effective_for_changed(&changed);
        self.styles = new_styles;
    }

    /// Apply scoped styles queued by nested component mounts
    /// (M8.2 sink). Called after every mount entry point and at
    /// frame start (effect-driven mounts queue here too).
    fn drain_scoped_sink(&mut self) {
        let queued: Vec<(String, String, String)> =
            std::mem::take(&mut *self.ctx_cells.scoped_sink.borrow_mut());
        for (scope_id, css, filename) in queued {
            // Pipeline::mount_component already registered this
            // exact scope pre-mount (same rules): skip the
            // redundant restyle-by-diff.
            if self.scoped_rules.iter().any(|(id, _, _)| id == &scope_id) {
                continue;
            }
            let (rules, _w, keyframes) = rs_style::scope_stylesheet(&css, &scope_id, &filename);
            self.set_scoped_styles(&scope_id, rules, keyframes);
        }
    }

    /// Mount a component template (M8.1): registers its scoped
    /// styles (if any text), roots it in a fresh reactive scope,
    /// and instantiates nodes/effects/event wiring through the
    /// one builder (`crate::template`). The returned `Mounted`
    /// owns the component: dropping/disposing it tears down the
    /// scope and (outside dispatch) the arena subtree.
    pub fn mount_component(
        &mut self,
        tpl: &'static crate::template::Template,
        holes: Rc<crate::template::HoleSet>,
    ) -> crate::template::Mounted {
        if !tpl.style.trim().is_empty() {
            let (rules, _w, keyframes) =
                rs_style::scope_stylesheet(tpl.style, tpl.scope_id, tpl.scope_id);
            self.set_scoped_styles(tpl.scope_id, rules, keyframes);
        }
        let mut ctx = crate::template::MountCtx::new(self.ctx_cells.clone(), holes);
        // No preset scope_class: mount() reads it as the PARENT
        // class for the root rule — the pipeline root has none.
        let mounted = ctx.mount(tpl, None);
        self.drain_scoped_sink();
        mounted
    }

    /// Mount a component template under an existing parent
    /// (siblings under a previously mounted root).
    pub fn mount_component_at(
        &mut self,
        tpl: &'static crate::template::Template,
        holes: Rc<crate::template::HoleSet>,
        parent: NodeId,
    ) -> crate::template::Mounted {
        if !tpl.style.trim().is_empty() {
            let (rules, _w, keyframes) =
                rs_style::scope_stylesheet(tpl.style, tpl.scope_id, tpl.scope_id);
            self.set_scoped_styles(tpl.scope_id, rules, keyframes);
        }
        let mut ctx = crate::template::MountCtx::new(self.ctx_cells.clone(), holes);
        let mounted = ctx.mount(tpl, Some(parent));
        self.drain_scoped_sink();
        mounted
    }

    /// A builder ctx over this pipeline's cells (tests, hand-built
    /// apps, and `component!` glue that mounts fragments under
    /// existing nodes).
    pub fn mount_ctx(&self, holes: Rc<crate::template::HoleSet>) -> crate::template::MountCtx {
        crate::template::MountCtx::new(self.ctx_cells.clone(), holes)
    }

    /// Cumulative DOM moves performed by keyed `for` diffs
    /// (M8.1): asserted directly in LIS tests.
    pub fn dom_moves(&self) -> u64 {
        self.dom_moves.get()
    }

    /// Install `@keyframes` rules (from `parse_stylesheet`'s third
    /// return) and sync keyframe animations for every styled node
    /// once rects exist (deferred to the first frame if none yet).
    pub fn set_keyframes(&mut self, keyframes: Vec<KeyframesRule>) {
        self.keyframes = keyframes;
        self.rebuild_effective();
        for id in self.base_styles.keys().copied().collect::<Vec<_>>() {
            self.anim_sync_pending.entry(id).or_insert(None);
        }
    }

    /// Manual reduced-motion flag (M7 — winit 0.30 exposes no OS
    /// setting). Turning it on stops every running animation;
    /// styles already carry end values, so the next frame shows
    /// the final state. Turning it off re-arms transitions for
    /// future changes (running keyframes re-sync on next frame).
    pub fn set_reduced_motion(&mut self, on: bool) {
        self.anim.set_reduced_motion(on);
        if on {
            // Stop the engines but keep `anim_overrides` (see
            // `reload_styles`): the next frame's tick sees the
            // overrides vanish and restores pristine values.
            // Then queue syncs so keyframe animations re-record
            // at their end state — the keyframe end is generally
            // NOT the computed value, so dropping the override
            // without re-syncing would lose it entirely.
            self.anim.stop_all();
            for id in self.base_styles.keys().copied().collect::<Vec<_>>() {
                self.anim_sync_pending.entry(id).or_insert(None);
            }
        } else {
            for id in self.base_styles.keys().copied().collect::<Vec<_>>() {
                self.anim_sync_pending.entry(id).or_insert(None);
            }
        }
    }

    /// True while any transition/keyframe animation still has
    /// unfinished work at the current clock. Finished
    /// forwards-fill keyframe animations keep applying their end
    /// values (the tick returns them every frame) but hold no
    /// frames hostage — the platform goes back to
    /// `ControlFlow::Wait` once nothing is unfinished.
    /// (the platform requests redraws at vsync while this holds,
    /// and goes back to `ControlFlow::Wait` when it clears).
    pub fn animations_active(&self) -> bool {
        self.anim.is_active_at(self.clock_ms)
    }

    /// Live animation count (transitions + keyframe animations) —
    /// the node-removal leak check.
    pub fn live_animations(&self) -> usize {
        self.anim.live_count()
    }

    /// Current interpolated value of `prop` on `node` from the
    /// last tick (tests + interruption sampling). `None` when the
    /// property is not animating.
    pub fn animated_value(&self, node: NodeId, prop: &str) -> Option<AnimValue> {
        self.anim_overrides
            .get(&node)
            .and_then(|m| m.get(prop).cloned())
    }

    /// Advance the animation clock by `dt_ms` (M7): always moves
    /// `clock_ms`, so transitions/keyframes progress even with no
    /// focused field; the caret blink phase/non-wake rules are
    /// unchanged (`advance_clock` becomes this plus the blink
    /// gate for the platform's timer path — both share
    /// `advance_time_inner`).
    pub fn advance_time(&mut self, dt_ms: u64) -> bool {
        self.advance_time_inner(dt_ms)
    }

    /// Deterministic clock set for stepped tests (M7): sets
    /// `clock_ms` absolutely and recomputes the blink phase.
    pub fn set_clock_ms(&mut self, ms: u64) {
        let dt = ms.saturating_sub(self.clock_ms);
        self.clock_ms = ms;
        let on = (self.clock_ms / 500).is_multiple_of(2);
        if on != self.caret_on {
            self.caret_on = on;
            let mut inp = self.input.borrow_mut();
            if let Some(f) = inp.focused()
                && let Some(st) = inp.field_mut(f)
            {
                st.caret_visible = on;
            }
        }
        let _ = dt;
    }

    fn advance_time_inner(&mut self, dt_ms: u64) -> bool {
        self.clock_ms += dt_ms;
        let on = (self.clock_ms / 500).is_multiple_of(2);
        if on == self.caret_on {
            return false;
        }
        self.caret_on = on;
        let mut inp = self.input.borrow_mut();
        if let Some(f) = inp.focused()
            && let Some(st) = inp.field_mut(f)
        {
            st.caret_visible = on;
        }
        if let Some(f) = inp.focused()
            && !inp.dirty_fields.contains(&f)
        {
            inp.dirty_fields.push(f);
        }
        true
    }

    /// Rect for animation endpoint capture (zeros pre-layout).
    fn rect_or_zero(&self, id: NodeId) -> crate::Rect {
        self.last_rects.get(&id).copied().unwrap_or_default()
    }

    /// Start transitions for one restyle (old -> new pristine
    /// styles), sampling any live override as the interruption
    /// source. No-op under reduced motion (engine-side).
    fn start_transitions(&mut self, id: NodeId, old: &ComputedStyle, new: &ComputedStyle) {
        let rect = self.rect_or_zero(id);
        let now = self.clock_ms;
        let current = self.anim_overrides.get(&id).cloned().unwrap_or_default();
        self.anim
            .start_transitions_for(id, old, new, rect, now, &current);
    }

    /// Queue keyframe (re)sync when the animation declaration of
    /// `old -> new` changed (name or any longhand), or the node is
    /// fresh. The actual sync runs after layout in `frame()` —
    /// endpoints need current rects.
    fn maybe_queue_anim_sync(
        &mut self,
        id: NodeId,
        old: Option<&ComputedStyle>,
        new: &ComputedStyle,
    ) {
        let changed = match old {
            None => true,
            Some(o) => {
                crate::anim::animation_name_of(o) != crate::anim::animation_name_of(new)
                    || o.animation != new.animation
                    || o.animation_name != new.animation_name
                    || o.animation_duration != new.animation_duration
                    || o.animation_timing_function != new.animation_timing_function
                    || o.animation_delay != new.animation_delay
                    || o.animation_iteration_count != new.animation_iteration_count
                    || o.animation_direction != new.animation_direction
                    || o.animation_fill_mode != new.animation_fill_mode
            }
        };
        if changed {
            // Remember the name in force before this change so
            // the engine's sync can tell "restart" (name changed)
            // from "keep running" (only timing/longhands moved,
            // or a structural frame re-queued the sync).
            let previous_name = old.and_then(crate::anim::animation_name_of);
            self.anim_sync_pending
                .entry(id)
                .or_insert_with(|| previous_name);
        }
    }

    /// Restore the effective style map to pristine (pre-override)
    /// values, then push pristine styles into the persistent tree
    /// for nodes an override had patched. Called at frame start
    /// when the previous frame's overrides landed on `styles`.
    /// Returns true if anything needed restoring (tree styles were
    /// touched — the caller treats the affected nodes as
    /// layout-dirty so the restore is itself correct).
    fn restore_base_styles(
        &mut self,
        prev_overrides: &HashMap<NodeId, HashMap<String, AnimValue>>,
    ) -> HashSet<NodeId> {
        let mut restored = HashSet::new();
        for id in prev_overrides.keys() {
            // Compare without cloning (restore runs per frame while
            // animations fly; cloning 1000 styles just to compare was
            // most of the tick cost).
            let differs = match (self.base_styles.get(id), self.styles.get(id)) {
                (Some(base), Some(cur)) => base != cur,
                (Some(_), None) => true,
                _ => false,
            };
            if differs && let Some(base) = self.base_styles.get(id).cloned() {
                self.tree.set_style(*id, &base);
                self.styles.insert(*id, base);
                restored.insert(*id);
            }
        }
        restored
    }

    /// After a restyle changed pristine styles, refresh the
    /// effective map entries for nodes that had live overrides
    /// last frame: restore pristine (so `styles` reflects the new
    /// computed values), then re-patch this frame's overrides in
    /// `apply_anim_overrides`.
    fn refresh_effective_for_changed(&mut self, changed: &HashSet<NodeId>) {
        for id in changed {
            if let Some(base) = self.base_styles.get(id).cloned() {
                self.styles.insert(*id, base);
            }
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
            matrices: self.paint.world_matrices(),
        };
        crate::input::hit_test(&a, &self.styles, &ctx, x, y)
    }

    /// Register an `input` element as a text field two-way bound to
    /// `signal` (M6). Returns the field's text child, if any.
    /// Typing writes the signal; external signal writes sync back
    /// into the text child on the next frame (caret clamped).
    pub fn bind_field(&mut self, field: NodeId, signal: Signal<String>) -> Option<NodeId> {
        let a = self.arena.borrow();
        self.input
            .borrow_mut()
            .register_field(&a, field, Some(signal))
    }

    pub fn engine(&self) -> &TextEngine {
        &self.engine
    }

    pub fn paint_cache(&self) -> &PaintCache {
        &self.paint
    }

    /// World (layout→window) matrices published by the last
    /// compose, for nodes with a non-identity effective transform
    /// (M7 hit-testing + tests). Absence = identity.
    pub fn world_matrices(&self) -> &HashMap<NodeId, Affine2> {
        self.paint.world_matrices()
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
    /// Reload with keyframes (M7): like [`Self::reload_styles`]
    /// but also replaces the `@keyframes` set. Animations re-sync
    /// against the new rules on the next frame (force — same
    /// name, new stops must restart).
    pub fn reload_styles_with_keyframes(
        &mut self,
        rules: Vec<StyleRuleOwned>,
        keyframes: Vec<KeyframesRule>,
    ) {
        self.keyframes = keyframes;
        self.reload_styles(rules);
        // Force: same name but new @keyframes stops must restart
        // (overrides any previous_name a queued entry holds).
        for id in self.base_styles.keys().copied().collect::<Vec<_>>() {
            self.anim_sync_pending.insert(id, None);
        }
    }

    pub fn reload_styles(&mut self, rules: Vec<StyleRuleOwned>) {
        // Global swap only (M8.1): scoped sets survive. The diff
        // runs over the EFFECTIVE set (globals + scoped).
        self.rules = rules;
        self.rebuild_effective();
        let effective: Vec<StyleRuleOwned> = self.effective_rules_cache.borrow().clone();
        let new_styles = {
            let mut a = self.arena.borrow_mut();
            let (ns, _stats) = crate::restyle::apply_styles(&mut a, &self.styles, &effective);
            ns
        };
        // M7 reload semantics: transitions SNAP (no animation on
        // reload — the M4 decision, kept). Running transitions are
        // dropped; keyframe animations re-sync against the new
        // rules. `anim_overrides` is deliberately NOT cleared
        // here (see the tick: vanished overrides restore pristine
        // values so the snap frame redraws end values).
        self.anim.stop_all();
        self.restyles += 1;
        self.apply_style_diff(new_styles);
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
                    .and_then(|par| self.base_styles.get(&par))
                    .cloned()
            };
            let new_style = {
                let a = self.arena.borrow();
                let eff = self.effective_rules();
                compute_style_one(&a, &eff, id, parent_style.as_ref())
            };
            let old_style = self.base_styles.get(&id).cloned();
            if old_style.as_ref() == Some(&new_style) {
                continue;
            }
            // M7: transitions start from the pristine diff
            // (interruption samples the live override inside).
            if let Some(old) = &old_style {
                self.start_transitions(id, old, &new_style);
            }
            self.maybe_queue_anim_sync(id, old_style.as_ref(), &new_style);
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
            self.styles.insert(id, new_style.clone());
            self.base_styles.insert(id, new_style);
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
        // M8.1 borrow discipline: the arena cell and the input
        // cell are held across `dispatch_with_engine` (hit tests
        // and bubble need them), so NO user handler may borrow
        // either cell while it runs. Handlers that mount/unmount
        // go through a MountCtx, which queues the arena work
        // (`pending_mounts`/`pending_removals`) and applies it
        // after this call returns — below, with all borrows
        // dropped. Scope disposal is reactive-only and immediate.
        self.dispatching.set(true);
        let changed = {
            let mut a = self.arena.borrow_mut();
            let ctx = HitContext {
                rects: &self.last_rects,
                scroll_offsets: &self.scroll_offsets,
                matrices: self.paint.world_matrices(),
            };
            let mut inp = self.input.borrow_mut();
            inp.dispatch_with_engine(&mut a, &self.styles, &ctx, ev, &mut engine, &measure)
        };
        self.dispatching.set(false);
        self.engine = engine;
        // Apply queued structural work (mounts first, then
        // removals — a handler may mount then unmount; removal
        // of a just-mounted root is still well-defined).
        crate::template::apply_pending(&self.ctx_cells);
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
        // M7: when animations are live the platform advances via
        // `advance_time` instead (blink still toggles through the
        // shared inner), so this gate only guards the pure-blink
        // timer path.
        if !self.input.borrow().blink_active() && !self.anim.is_active_at(self.clock_ms) {
            return false;
        }
        self.advance_time_inner(dt_ms)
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
        // M8.1: merged builder sinks — structural changes (mounts,
        // unmounts, reparents) collapse into ONE structural flag
        // (one layout pass this frame, never one per node), and
        // freshly created nodes get styles computed (preorder via
        // the sink's creation order == parent-before-child)
        // before layout consumes them.
        crate::template::apply_pending(&self.ctx_cells);
        self.drain_scoped_sink();
        if self.structural_sink.replace(false) {
            self.mark_structural();
        }
        self.drain_new_nodes();
        let mut interaction = self.take_pending_interaction();
        // Step 0: coalesced hover (once per frame, latest position).
        // Field-disjoint borrows (M6.1): no `styles` clone.
        {
            let mut a = self.arena.borrow_mut();
            let ctx = HitContext {
                rects: &self.last_rects,
                scroll_offsets: &self.scroll_offsets,
                matrices: self.paint.world_matrices(),
            };
            let ch = self
                .input
                .borrow_mut()
                .update_hover(&mut a, &self.styles, &ctx);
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
                let eff = self.effective_rules();
                compute_styles(&a, &eff)
            };
            let mut display_flipped = false;
            let mut any_layout = false;
            let mut changed_hole: HashSet<NodeId> = HashSet::new();
            for (id, ns) in &new_styles {
                match self.base_styles.get(id) {
                    Some(os) if os == ns => continue,
                    Some(os) => {
                        changed_hole.insert(*id);
                        // M7: a class-driven computed change is a
                        // runtime change — transitions start here
                        // (interruption samples live overrides).
                        let old_owned = os.clone();
                        // (borrow of base_styles ends via old_owned
                        // clone below — see the restructured match)
                        let _ = &old_owned;
                        if os.display != ns.display {
                            display_flipped = true;
                        }
                        match crate::restyle::categorize(&old_owned, ns) {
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
                        self.start_transitions(*id, &old_owned, ns);
                        self.maybe_queue_anim_sync(*id, Some(&old_owned), ns);
                    }
                    None => {
                        any_layout = true;
                        self.maybe_queue_anim_sync(*id, None, ns);
                    }
                }
                self.tree.set_style(*id, ns);
            }
            if display_flipped {
                self.mark_structural();
            }
            if any_layout {
                restyled = true;
            }
            // M7: keep pristine + effective maps in lockstep; the
            // effective map gets this frame's overrides re-patched
            // by the tick below.
            let stale: Vec<NodeId> = self
                .base_styles
                .keys()
                .filter(|id| !new_styles.contains_key(id))
                .copied()
                .collect();
            for id in &stale {
                self.base_styles.remove(id);
                self.styles.remove(id);
            }
            self.base_styles = new_styles.clone();
            self.refresh_effective_for_changed(&changed_hole);
            self.styles = new_styles;
        }
        // Signal->field sync (external writes into bound inputs).
        let field_changed = {
            let mut a = self.arena.borrow_mut();
            self.input.borrow_mut().sync_from_signals(&mut a)
        };
        if field_changed {
            // Precisely the synced fields' text nodes (M5 rule).
            let dirty: Vec<NodeId> = self.input.borrow().dirty_fields.clone();
            let tns: Vec<NodeId> = {
                let inp = self.input.borrow();
                dirty
                    .iter()
                    .filter_map(|id| inp.field(*id).map(|st| st.text_node))
                    .collect()
            };
            for tn in tns {
                self.note_layout_dirty(tn);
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
        // ---- M7 animation tick (before the skip-clean gate) ----
        // Sample every live transition/animation at the current
        // clock, restore last frame's patches on the effective
        // map, then re-patch: layout/paint props land in `styles`
        // (+ tree.set_style for layout ones) so the SAME layout
        // pass below consumes them; composite props ride the
        // splice via `anim_overrides`. Category dirty marks mirror
        // the restyler's: layout overrides are honestly
        // layout-dirty every frame (counters visible), paint
        // overrides rebuild chunks, composite overrides cost zero.
        let prev_overrides =
            std::mem::replace(&mut self.anim_overrides, self.anim.tick(self.clock_ms));
        // Settled-override fast path (M7): when this tick produced
        // exactly what the last frame already composed AND nothing
        // else is dirty, there is nothing to do. This is what makes
        // a finished forwards-fill keyframe animation idle: its
        // end values keep ticking (so `animated_value` still
        // reports them) but the frame costs zero — no restore, no
        // re-patch, no layout, no compose. The platform also stops
        // requesting frames (`animations_active` counts only
        // unfinished work), so in practice the tick does not even
        // run while settled.
        if self.anim_overrides == prev_overrides
            && !prev_overrides.is_empty()
            && !self.structural
            && self.dirty_layout.is_empty()
            && self.dirty_paint.is_empty()
            && self.dirty_composite.is_empty()
            && self.pending_layout.is_empty()
            && self.input.borrow().dirty_fields.is_empty()
            && !field_changed
            && !restyled
        {
            return (FrameOutcome::Clean, Vec::new());
        }
        let restored = if prev_overrides.is_empty() {
            HashSet::new()
        } else {
            // Restore pristine values the tree currently holds
            // patched styles for (see restore_base_styles).
            self.restore_base_styles(&prev_overrides)
        };
        // Restored nodes must re-layout this frame IF a layout pass
        // runs anyway; nodes whose overrides vanished (animation
        // ended, snapped by reload) also need paint so the pristine
        // value is what actually gets drawn.
        for id in &restored {
            self.dirty_paint.insert(*id);
        }
        // Composite-only overrides never touch `styles`, so
        // `restore_base_styles` above can't see them — they splice
        // into each chunk's uniform at compose from
        // `anim_overrides`/`base_styles`. But the spliced uniform
        // is refreshed only for paint-dirty nodes, and a reload that
        // changes only a composite property (e.g. `opacity`) marks
        // the node composite-dirty without paint-dirty. When the
        // override then vanishes (reload snapping the transition,
        // set_reduced_motion), nothing would refresh the uniform:
        // the last mid-flight value would stay on screen forever.
        // So a node whose prev overrides vanish — or change while
        // the node is not otherwise paint-dirty this frame — gets
        // paint-dirty here. (When SOME override remains, the tick
        // re-patch below already marks paint-dirty via its
        // categories; this covers the vanished case plus
        // mid-flight→mid-flight value changes across a reload.)
        for (id, prev_ovs) in &prev_overrides {
            if self.dirty_paint.contains(id) {
                continue;
            }
            let vanished = !self.anim_overrides.contains_key(id);
            let changed = self.anim_overrides.get(id) != Some(prev_ovs);
            if vanished || changed {
                self.dirty_paint.insert(*id);
            }
        }
        let restyled_layout_override = restored.iter().any(|id| {
            prev_overrides.get(id).is_some_and(|ovs| {
                ovs.iter()
                    .any(|(p, v)| v.category(p) == PropCategory::Layout)
            })
        });
        let mut anim_layout_ids: Vec<NodeId> = Vec::new();
        let mut anim_any = false;
        // Iterate the node ids (cheap copy), then read each
        // node's overrides by key: cloning the whole override
        // map per frame was ~1 ms at 1,000 animated nodes
        // (measured; the tick itself is ~0.2 ms).
        let anim_ids: Vec<NodeId> = self.anim_overrides.keys().copied().collect();
        for id in anim_ids {
            let Some(ovs) = self.anim_overrides.get(&id) else {
                continue;
            };
            // Categorize first: composite-only nodes (the 1000-node
            // fast path) never need a cloned effective style.
            let mut cat_layout = false;
            let mut cat_paint = false;
            let mut cat_composite = false;
            for (prop, val) in ovs.iter() {
                match val.category(prop) {
                    PropCategory::Layout => cat_layout = true,
                    PropCategory::Paint => cat_paint = true,
                    PropCategory::Composite => cat_composite = true,
                }
            }
            if !cat_layout && !cat_paint {
                // Nothing to patch into the effective style map.
                if cat_composite {
                    self.dirty_composite.insert(id);
                    self.dirty_paint.insert(id);
                }
                anim_any = true;
                continue;
            }
            let Some(base) = self.base_styles.get(&id).cloned() else {
                continue;
            };
            let mut eff = base;
            for (prop, val) in ovs.iter() {
                if matches!(
                    val.category(prop),
                    PropCategory::Layout | PropCategory::Paint
                ) {
                    crate::anim::apply_value(&mut eff, prop, val);
                }
            }
            self.styles.insert(id, eff.clone());
            if cat_layout {
                self.tree.set_style(id, &eff);
                self.dirty_layout.insert(id);
                self.dirty_paint.insert(id);
                anim_layout_ids.push(id);
            }
            if cat_paint {
                self.dirty_paint.insert(id);
            }
            if cat_composite {
                self.dirty_composite.insert(id);
                self.dirty_paint.insert(id);
            }
            anim_any = true;
        }
        let needs_layout = self.structural
            || !self.dirty_layout.is_empty()
            || restyled
            || restyled_layout_override;
        let paint_dirty = !self.dirty_paint.is_empty()
            || !self.dirty_composite.is_empty()
            || !self.input.borrow().dirty_fields.is_empty();
        if !needs_layout && !paint_dirty && !field_changed && !anim_any {
            return (FrameOutcome::Clean, Vec::new());
        }
        let _ = &anim_layout_ids;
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
        // M7: on structural frames, cancel animations of removed
        // nodes (leak check: live_animations drops with the tree)
        // and queue first-time keyframe syncs for new nodes.
        if self.structural {
            let a = self.arena.borrow();
            self.anim.retain_alive(|id| a.get(id).is_some());
            self.input
                .borrow_mut()
                .retain_alive(|id| a.get(id).is_some());
            self.anim_overrides.retain(|id, _| a.get(*id).is_some());
            // Prune style entries of removed nodes so `base_styles`
            // tracks the live tree (the stylesheet-swap path prunes
            // too, but removals must not wait for one).
            let dead: Vec<NodeId> = self
                .base_styles
                .keys()
                .filter(|id| a.get(**id).is_none())
                .copied()
                .collect();
            drop(a);
            for id in dead {
                self.base_styles.remove(&id);
                self.styles.remove(&id);
            }
            // Queue first-time syncs only for nodes the arena
            // still has: `base_styles` keeps entries for removed
            // nodes until the next stylesheet swap prunes them,
            // and syncing a dead id would resurrect its animation
            // right after `retain_alive` cancelled it.
            let a = self.arena.borrow();
            for id in self.base_styles.keys() {
                if a.get(*id).is_some() {
                    // Structural re-queues must not restart running
                    // keyframes: only fill in entries that are absent
                    // (fresh nodes get the forced-sync `None`, which
                    // is correct — there is nothing running yet).
                    self.anim_sync_pending.entry(*id).or_insert(None);
                }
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
        // M7: drain queued keyframe syncs now that rects are
        // current (mount/insert/reload/name-change). A sync that
        // starts an animation this frame marks its node
        // composite/paint/layout-dirty per category so the single
        // compose below paints frame 1 of the animation.
        if !self.anim_sync_pending.is_empty() {
            let pending: Vec<(NodeId, Option<String>)> = self.anim_sync_pending.drain().collect();
            for (id, previous_name) in pending {
                // A queued sync can outlive its node (removal
                // between queueing and drain) — never resurrect
                // animations for nodes the arena no longer has.
                if self.arena.borrow().get(id).is_none() {
                    continue;
                }
                let Some(style) = self.base_styles.get(&id).cloned() else {
                    continue;
                };
                let rect = self.rect_or_zero(id);
                let before = self.anim.live_count();
                let eff_kf: Vec<KeyframesRule> = self.effective_keyframes().into_owned();
                self.anim.sync_animation(
                    id,
                    &style,
                    &eff_kf,
                    rect,
                    self.clock_ms,
                    previous_name.as_deref(),
                );
                if self.anim.live_count() != before || self.anim_overrides.contains_key(&id) {
                    self.dirty_composite.insert(id);
                    self.dirty_paint.insert(id);
                }
            }
            // Re-tick so freshly synced animations contribute
            // their t=0 values to THIS frame's compose.
            let fresh = self.anim.tick(self.clock_ms);
            for (id, ovs) in fresh {
                self.anim_overrides.entry(id).or_default().extend(ovs);
            }
            // Layout-category keyframe props synced this frame:
            // patch effective styles + tree now (layout already
            // ran; nodes go to pending_layout for next frame —
            // except mount frames, where structural layout next
            // frame is already guaranteed by the dirty marks).
            // (Same no-clone iteration as the tick re-patch:
            // ids copied out, overrides read by key.)
            let sync_ids: Vec<NodeId> = self.anim_overrides.keys().copied().collect();
            for id in sync_ids {
                let Some(base) = self.base_styles.get(&id).cloned() else {
                    continue;
                };
                let Some(ovs) = self.anim_overrides.get(&id) else {
                    continue;
                };
                let mut eff = base;
                let mut touched = false;
                for (prop, val) in ovs {
                    if val.category(prop) == PropCategory::Layout {
                        crate::anim::apply_value(&mut eff, prop, val);
                        touched = true;
                    }
                }
                if touched {
                    self.tree.set_style(id, &eff);
                    self.pending_layout.insert(id);
                }
            }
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
                    matrices: self.paint.world_matrices(),
                };
                self.input
                    .borrow_mut()
                    .update_hover(&mut a, &self.styles, &ctx)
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
            &self.anim_overrides,
        );
        self.append_caret_overlays(&mut cmds);
        self.input.borrow_mut().dirty_fields.clear();
        self.dirty_layout.clear();
        self.dirty_composite.clear();
        self.clear_flagged(&paint_dirty_set);
        self.counters.inc_frames();
        self.counters.inc_rebuilds();
        (FrameOutcome::Drew, cmds)
    }

    /// Compute styles for nodes created by template mounts since
    /// the last frame (M8.1): preorder (creation order is
    /// parent-before-child), inheriting from the parent's current
    /// style, then publish into base/effective maps + tree.
    fn drain_new_nodes(&mut self) {
        let fresh: Vec<NodeId> = self.new_nodes_sink.borrow_mut().drain(..).collect();
        if fresh.is_empty() {
            return;
        }
        let eff: Vec<StyleRuleOwned> = self.effective_rules_cache.borrow().clone();
        // Compute under the arena borrow; publish after dropping.
        let computed: Vec<(NodeId, ComputedStyle)> = {
            let a = self.arena.borrow();
            let mut out = Vec::new();
            for id in &fresh {
                if a.get(*id).is_none() {
                    continue;
                }
                let parent_style = a
                    .get(*id)
                    .and_then(|n| n.parent)
                    .and_then(|par| self.base_styles.get(&par))
                    .cloned();
                let style = compute_style_one(&a, &eff, *id, parent_style.as_ref());
                out.push((*id, style));
            }
            out
        };
        for (id, style) in computed {
            self.maybe_queue_anim_sync(id, None, &style);
            self.tree.set_style(id, &style);
            self.base_styles.insert(id, style.clone());
            self.styles.insert(id, style);
        }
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
        let dirty = self.input.borrow().dirty_fields.clone();
        let a = self.arena.borrow();
        for id in dirty {
            let inp = self.input.borrow();
            let Some(st) = inp.field(id).cloned() else {
                continue;
            };
            drop(inp);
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
            // M7: overlays ride the field's world matrix (same
            // convention as chunk splice: layout coords + matrix),
            // so a transformed field carries its caret with it.
            let world = self
                .paint
                .world_matrices()
                .get(&id)
                .copied()
                .unwrap_or(Affine2::IDENTITY);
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
                    matrix: world,
                    clip: None,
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
                    matrix: world,
                    clip: None,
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
