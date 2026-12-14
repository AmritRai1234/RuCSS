//! Input events, hit testing and dispatch (spec §10, M6).
//!
//! Both real winit events (translated in `rs-platform`) and tests
//! (synthetic injection) enter through the one [`InputDispatcher`]
//! here, so every behavior is headlessly testable with counters:
//!
//! - **Coordinates.** Events arrive in LOGICAL pixels. winit gives
//!   physical pixels; the platform divides by the scale factor
//!   (`physical_to_logical`) before dispatch — the 2x test pins this.
//! - **Hit testing** walks last-to-first (later siblings paint on
//!   top), respecting `z-index` order, `overflow: hidden` clipping,
//!   `display: none`, `pointer-events: none` and disabled subtrees.
//!   Layout rects are absolute (accumulated), so composition is
//!   "look up each ancestor's rect", exactly as paint composes.
//!   Transforms (M7) and scroll offsets hook in via [`HitContext`]:
//!   a node's local point is computed by inverse-transforming the
//!   window point and adding its scroll offset — today both are the
//!   identity, so the hooks are exercised but inert.
//! - **Propagation** bubbles target → root. A handler may call
//!   `stop_propagation()` (checked between handlers); all handlers
//!   for one event run inside ONE `rs_reactive::batch`, so signal
//!   writes flush once, after which the pipeline restyles/layouts/
//!   paints exactly what changed (hover/active/focus included).
//! - **Move coalescing.** [`InputDispatcher::pointer_move`] only
//!   records the latest position; hit testing happens once per
//!   frame ([`Pipeline::frame`](crate::Pipeline::frame) step 0). A
//!   move that does not change the hover target restyles nothing
//!   and draws no frame.
//! - **Click semantics.** A click is press+release on the SAME
//!   target; while pressed, the target captures the pointer
//!   (releasing outside dispatches the release but no click).
//!   Leaving the window clears hover. Hover is re-evaluated after
//!   every layout change, so an element sliding under a stationary
//!   cursor still gains `:hover`.
//! - **Focus.** Tab/Shift-Tab walk DOM order (preorder) skipping
//!   disabled and `display: none` nodes; buttons and inputs are
//!   focusable. Keyboard focus sets `focus_visible`; mouse focus
//!   clears it, so `:focus-visible` rings only follow the keyboard.
//!   Enter/Space activate a focused button; clicking empty space
//!   blurs.
//! - **Text fields.** An `input` element with a text child is a
//!   narrow text field (see [`TextFieldState`]): grapheme-cluster
//!   editing via `unicode-segmentation`, caret placement by click
//!   or drag, shift-selection, a blinking caret driven by the
//!   platform timer wake. Copy/paste and IME are deferred (M6
//!   scope note in `docs/deferred.md`).

use std::collections::HashMap;
use std::rc::Rc;

use rs_reactive::Signal;
use rs_style::{Cursor, Overflow, PointerEvents};
use unicode_segmentation::UnicodeSegmentation;

use crate::Rect;
use crate::node::{NodeArena, NodeId, NodeKind};

/// Convert a winit physical-pixel coordinate to logical pixels.
/// Pure function so the 2x conversion is testable without a window;
/// the platform applies it to every pointer/keyboard-coordinate
/// event using the window's scale factor.
pub fn physical_to_logical(physical: f64, scale_factor: f64) -> f32 {
    let sf = if scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    };
    (physical / sf) as f32
}

/// Mouse buttons RuSS dispatch understands (M6 scope).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
}

/// Keyboard keys RuSS dispatch understands (M6 scope). `Character`
/// carries an inserted grapheme cluster (key text input); named
/// editing/navigation keys are variants so dispatch never parses
/// strings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Key {
    Character(String),
    Backspace,
    Delete,
    ArrowLeft,
    ArrowRight,
    ArrowUp,
    ArrowDown,
    Home,
    End,
    Enter,
    /// `Space` keycap (activates buttons; inserts a space in fields).
    Space,
    Tab,
    Escape,
    Shift,
}

/// One input event, in logical pixels / RuSS key terms. The
/// platform translates winit events into these; tests construct
/// them directly. This is the synthetic injection API surface.
#[derive(Clone, Debug, PartialEq)]
pub enum InputEvent {
    /// Pointer moved (logical px). Coalesced by the dispatcher:
    /// only the latest position is hit-tested, once per frame.
    PointerMove {
        x: f32,
        y: f32,
    },
    PointerPress {
        x: f32,
        y: f32,
        button: MouseButton,
    },
    PointerRelease {
        x: f32,
        y: f32,
        button: MouseButton,
    },
    /// The pointer left the window: hover (and hover-only restyle)
    /// clears, like CSS `:hover` ending.
    PointerLeave,
    KeyDown {
        key: Key,
        shift: bool,
    },
    /// Text committed (IME composition lands here later; M6 treats
    /// committed text as inserts). Distinct from `KeyDown` so the
    /// platform can route winit `Ime::Commit` through the same path.
    TextInput(String),
}

impl InputEvent {
    /// The event's pointer position, if any.
    pub fn position(&self) -> Option<(f32, f32)> {
        match self {
            InputEvent::PointerMove { x, y }
            | InputEvent::PointerPress { x, y, .. }
            | InputEvent::PointerRelease { x, y, .. } => Some((*x, *y)),
            _ => None,
        }
    }
}

/// An event being dispatched: handlers read the target/position and
/// may `stop_propagation()` to keep ancestor handlers from running.
#[derive(Clone, Debug)]
pub struct Event {
    pub kind: EventKind,
    /// Hit-test target the event was dispatched to (bubbling starts
    /// here). For keyboard events: the focused node.
    pub target: Option<NodeId>,
    /// Logical pointer position for pointer events.
    pub x: f32,
    pub y: f32,
    pub button: MouseButton,
    pub key: Option<Key>,
    shift: bool,
    stopped: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventKind {
    PointerMove,
    PointerPress,
    PointerRelease,
    Click,
    KeyDown,
    TextInput,
    /// A text field's content changed (the `on_input` hook).
    Input,
}

impl Event {
    pub fn new(kind: EventKind) -> Self {
        Self {
            kind,
            target: None,
            x: 0.0,
            y: 0.0,
            button: MouseButton::Left,
            key: None,
            shift: false,
            stopped: false,
        }
    }

    /// Stop further bubbling: no ancestor handler runs for this
    /// event. (Handlers on the same node still all run.)
    pub fn stop_propagation(&mut self) {
        self.stopped = true;
    }

    pub fn propagation_stopped(&self) -> bool {
        self.stopped
    }

    pub fn shift(&self) -> bool {
        self.shift
    }
}

/// A registered handler: receives the event (mutable, for
/// `stop_propagation`). Handlers run inside one reactive batch per
/// dispatched event; reads/writes of signals follow the usual
/// rules, and `Event` is `&mut` so handlers can stop propagation.
pub type EventHandler = Rc<dyn Fn(&mut Event)>;

/// Per-node handler registrations.
#[derive(Default)]
struct HandlerSlots {
    move_: Vec<EventHandler>,
    press: Vec<EventHandler>,
    release: Vec<EventHandler>,
    click: Vec<EventHandler>,
    key: Vec<EventHandler>,
    input: Vec<EventHandler>,
}

/// Editable state for an `input` element (M6 narrow scope).
///
/// Caret and selection are grapheme-cluster indices into the text
/// child's content. `anchor` is the selection's fixed end;
/// selection is `min(anchor, caret)..max(anchor, caret)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextFieldState {
    /// Caret position, grapheme index 0..=len.
    pub caret: usize,
    /// Selection anchor (grapheme index); equals caret when there
    /// is no selection.
    pub anchor: usize,
    /// Caret blink phase: true = caret drawn. Toggled by the
    /// platform timer wake (~2 fps while focused; stops blurred).
    pub caret_visible: bool,
    /// Text child node id (the `Text` leaf holding the value).
    pub text_node: NodeId,
    /// Two-way binding: commits to the field write the signal;
    /// signal writes (outside typing) move the caret to the end.
    pub signal: Option<Signal<String>>,
}

impl TextFieldState {
    /// Selected grapheme range `(start, end)`, empty when collapsed.
    pub fn selection(&self) -> (usize, usize) {
        (self.anchor.min(self.caret), self.anchor.max(self.caret))
    }

    pub fn has_selection(&self) -> bool {
        let (a, b) = self.selection();
        a != b
    }
}

/// What hit testing needs beyond the arena: laid-out rects (from the
/// last layout pass) and the per-tree scroll offsets. Scroll is
/// always (0,0) today — actual scrolling is a later milestone —
/// but the hook is here so hit testing never needs a rewrite when
/// scroll containers land: a scrolled node's content shifts by
/// `-offset`, its clip rect does not.
/// Grapheme-width measurer threaded through dispatch: given a
/// text-field node and a grapheme (or prefix), return its advance
/// in logical px. The pipeline supplies engine-backed shaping;
/// tests can use a fixed-width fake.
pub type GraphemeMeasurer<'a> = &'a mut dyn FnMut(NodeId, &str) -> f32;

/// Engine-backed measurer used by `dispatch_with_engine` (the
/// pipeline path): shapes through the caller's `TextEngine`.
/// Everything caret placement needs besides the dispatcher and
/// arena (bundled to keep the call signatures readable).
pub struct CaretPlacement<'a> {
    pub styles: &'a HashMap<NodeId, rs_style::ComputedStyle>,
    pub ctx: &'a HitContext<'a>,
    pub id: NodeId,
    pub x: f32,
    pub y: f32,
    pub extend: bool,
    pub measure: GraphemeMeasurer<'a>,
}

pub type EngineMeasurer = dyn Fn(
    &mut rs_render::text::TextEngine,
    &HashMap<NodeId, rs_style::ComputedStyle>,
    NodeId,
    &str,
) -> f32;

pub struct HitContext<'a> {
    pub rects: &'a HashMap<NodeId, Rect>,
    /// Node -> scroll offset of its *content* (logical px).
    pub scroll_offsets: &'a HashMap<NodeId, (f32, f32)>,
    /// Node -> world matrix (layout coords -> window coords) for
    /// transformed nodes (M7). Absence = identity. The pipeline
    /// fills this from the paint cache's last compose.
    pub matrices: &'a HashMap<NodeId, rs_render::display_list::Affine2>,
}

/// Inverse-transform hook for M7 transforms: map a window point
/// into a node's local space. Identity today (no transforms
/// painted yet); M7 replaces the body, not the call sites.
fn to_local(
    rect: Rect,
    scroll: (f32, f32),
    matrix: Option<rs_render::display_list::Affine2>,
    x: f32,
    y: f32,
) -> (f32, f32) {
    // M7: undo the node's world transform first (a point over the
    // scaled/rotated visual maps back into layout space), then the
    // rect origin + scroll offset as before. A singular matrix
    // (scale 0) has no inverse: the node is unhittable.
    let (wx, wy) = match matrix {
        Some(m) => match m.inverse() {
            Some(inv) => inv.apply(x, y),
            None => return (f32::NAN, f32::NAN),
        },
        None => (x, y),
    };
    (wx - rect.x + scroll.0, wy - rect.y + scroll.1)
}

fn aabb_of(rect: Rect, matrix: Option<rs_render::display_list::Affine2>) -> Rect {
    let Some(m) = matrix else { return rect };
    let corners = [
        (rect.x, rect.y),
        (rect.x + rect.width, rect.y),
        (rect.x, rect.y + rect.height),
        (rect.x + rect.width, rect.y + rect.height),
    ];
    let (mut min_x, mut min_y) = (f32::INFINITY, f32::INFINITY);
    let (mut max_x, mut max_y) = (f32::NEG_INFINITY, f32::NEG_INFINITY);
    for (cx, cy) in corners {
        let (wx, wy) = m.apply(cx, cy);
        min_x = min_x.min(wx);
        max_x = max_x.max(wx);
        min_y = min_y.min(wy);
        max_y = max_y.max(wy);
    }
    Rect::new(
        min_x,
        min_y,
        (max_x - min_x).max(0.0),
        (max_y - min_y).max(0.0),
    )
}

/// Hit-test `(x, y)` (logical window px) against the tree.
///
/// Returns the deepest element under the point, walking
/// back-to-front (later siblings on top, ties by `z-index`), so a
/// child wins over its parent and a later sibling over an earlier
/// one. Skips:
/// - nodes not laid out (`display: none` subtrees have no rects),
/// - `pointer-events: none` (the node AND its subtree — CSS makes
///   `none` inherited, and children would need `auto` to opt back
///   in; RuSS inherits the computed value, so a `none` subtree is
///   fully inert — documented simplification),
/// - disabled nodes and their subtrees (a disabled button's label
///   must not become the hover target),
/// - anything outside an `overflow: hidden` ancestor's rect (the
///   clip stack is threaded through the recursion), and outside
///   the rect itself.
///
/// Text nodes are never targets (events go to elements); the
/// element ancestor of a text leaf is what hit testing returns
/// when the point is over the text.
pub fn hit_test(
    arena: &NodeArena,
    styles: &HashMap<NodeId, rs_style::ComputedStyle>,
    ctx: &HitContext<'_>,
    x: f32,
    y: f32,
) -> Option<NodeId> {
    let root = arena.root()?;
    hit_node(arena, styles, ctx, root, x, y, None)
}

fn hit_node(
    arena: &NodeArena,
    styles: &HashMap<NodeId, rs_style::ComputedStyle>,
    ctx: &HitContext<'_>,
    id: NodeId,
    x: f32,
    y: f32,
    clip: Option<Rect>,
) -> Option<NodeId> {
    let node = arena.get(id)?;
    let rect = ctx.rects.get(&id).copied()?;
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return None;
    }
    let style = styles.get(&id)?;
    if style.display == rs_style::Display::None {
        return None;
    }
    if node.interaction.disabled {
        return None;
    }
    if style.pointer_events == PointerEvents::None {
        return None;
    }
    // Above us, an overflow:hidden ancestor clips its whole subtree.
    if let Some(c) = clip
        && !c.contains(x, y)
    {
        return None;
    }
    let scroll = ctx.scroll_offsets.get(&id).copied().unwrap_or((0.0, 0.0));
    let matrix = ctx.matrices.get(&id).copied();
    let (lx, ly) = to_local(rect, scroll, matrix, x, y);
    // This node's own clip for its children (M7: the clip rect is
    // the node's rect transformed into window space — for
    // axis-aligned layouts that is the rect itself).
    let child_clip = if style.overflow_x == Overflow::Hidden || style.overflow_y == Overflow::Hidden
    {
        let own = aabb_of(rect, matrix);
        Some(match clip {
            Some(c) => intersect(c, own),
            None => own,
        })
    } else {
        clip
    };
    // Children back-to-front: highest (z_index, document order) first.
    let mut kids: Vec<(i32, usize, NodeId)> = node
        .children
        .iter()
        .enumerate()
        .filter_map(|(i, c)| {
            let child = arena.get(*c)?;
            if !child.kind.is_element() {
                return None;
            }
            let z = styles.get(c).map_or(0, |s| s.z_index);
            Some((z, i, *c))
        })
        .collect();
    kids.sort_by_key(|(z, i, _)| (*z, *i));
    for (_, _, child) in kids.iter().rev() {
        if let Some(hit) = hit_node(arena, styles, ctx, *child, x, y, child_clip) {
            return Some(hit);
        }
    }
    if lx >= 0.0 && lx < rect.width && ly >= 0.0 && ly < rect.height {
        Some(id)
    } else {
        None
    }
}

fn intersect(a: Rect, b: Rect) -> Rect {
    let x = a.x.max(b.x);
    let y = a.y.max(b.y);
    let r = (a.x + a.width).min(b.x + b.width);
    let bo = (a.y + a.height).min(b.y + b.height);
    Rect::new(x, y, (r - x).max(0.0), (bo - y).max(0.0))
}

/// Is `id` focusable? Buttons and inputs (and any element carrying
/// a `tabindex` attribute ≥ 0) that are not disabled.
pub fn is_focusable(arena: &NodeArena, id: NodeId) -> bool {
    let Some(node) = arena.get(id) else {
        return false;
    };
    if node.interaction.disabled {
        return false;
    }
    match node.kind.tag() {
        Some("button") | Some("input") => true,
        _ => node
            .attr("tabindex")
            .and_then(|v| v.parse::<i32>().ok())
            .is_some_and(|n| n >= 0),
    }
}

/// Is `id` a text field? An `input` element with a text child.
pub fn is_text_field(arena: &NodeArena, id: NodeId) -> bool {
    text_child_of(arena, id).is_some()
}

pub fn text_child_of(arena: &NodeArena, id: NodeId) -> Option<NodeId> {
    let node = arena.get(id)?;
    if node.kind.tag() != Some("input") {
        return None;
    }
    node.children.iter().copied().find(|c| {
        arena
            .get(*c)
            .is_some_and(|n| matches!(n.kind, NodeKind::Text(_)))
    })
}

/// The input dispatcher: owns handlers, pointer-capture/hover/focus
/// mirrors, and text-field states. The pipeline owns one of these
/// and calls [`dispatch`](Self::dispatch) for winit-translated
/// events and from synthetic injection alike; state changes are
/// mirrored into the arena's `InteractionState` and reported back
/// so the pipeline can restyle exactly the affected nodes.
#[derive(Default)]
pub struct InputDispatcher {
    handlers: HashMap<NodeId, HandlerSlots>,
    fields: HashMap<NodeId, TextFieldState>,
    /// Latest pointer position (logical px); `None` = outside the
    /// window. Moves only update this — hit testing is per-frame.
    pointer: Option<(f32, f32)>,
    /// Current hover target (mirrors `interaction.hovered` flags).
    hover: Option<NodeId>,
    /// Pointer capture: node that received the press, until release.
    capture: Option<NodeId>,
    /// Focused node (mirrors `interaction.focused` flags).
    focused: Option<NodeId>,
    /// Whether the last focus was keyboard-driven.
    focus_keyboard: bool,
    /// Shift key currently held (from key events).
    shift_held: bool,
    /// Pointer currently down (for caret drag-selection).
    pointer_down: bool,
    /// Fields whose text/selection changed since the last frame —
    /// the pipeline repaints their carets/overlays from this.
    pub dirty_fields: Vec<NodeId>,
    /// Counters (per-dispatcher, like every RuSS counter):
    /// hit tests performed, events dispatched per kind are in tests.
    pub hit_tests: u64,
}

impl InputDispatcher {
    pub fn new() -> Self {
        Self::default()
    }

    // --- handler registration (macro-facing API, M8) ---

    pub fn on_pointer_move(&mut self, id: NodeId, f: impl Fn(&mut Event) + 'static) {
        self.handlers.entry(id).or_default().move_.push(Rc::new(f));
    }

    pub fn on_pointer_press(&mut self, id: NodeId, f: impl Fn(&mut Event) + 'static) {
        self.handlers.entry(id).or_default().press.push(Rc::new(f));
    }

    pub fn on_pointer_release(&mut self, id: NodeId, f: impl Fn(&mut Event) + 'static) {
        self.handlers
            .entry(id)
            .or_default()
            .release
            .push(Rc::new(f));
    }

    pub fn on_click(&mut self, id: NodeId, f: impl Fn(&mut Event) + 'static) {
        self.handlers.entry(id).or_default().click.push(Rc::new(f));
    }

    pub fn on_key(&mut self, id: NodeId, f: impl Fn(&mut Event) + 'static) {
        self.handlers.entry(id).or_default().key.push(Rc::new(f));
    }

    /// `on_input`: fired after a text field's content changes.
    pub fn on_input(&mut self, id: NodeId, f: impl Fn(&mut Event) + 'static) {
        self.handlers.entry(id).or_default().input.push(Rc::new(f));
    }

    /// Register a text field (two-way bound to `signal` when given).
    /// Creates the state if absent; the text child must already
    /// exist in the arena.
    pub fn register_field(
        &mut self,
        arena: &NodeArena,
        id: NodeId,
        signal: Option<Signal<String>>,
    ) -> Option<NodeId> {
        let text_node = text_child_of(arena, id)?;
        let len = arena
            .get(text_node)
            .map(|n| match &n.kind {
                NodeKind::Text(t) => t.graphemes(true).count(),
                _ => 0,
            })
            .unwrap_or(0);
        self.fields.insert(
            id,
            TextFieldState {
                caret: len,
                anchor: len,
                caret_visible: true,
                text_node,
                signal,
            },
        );
        Some(text_node)
    }

    pub fn field(&self, id: NodeId) -> Option<&TextFieldState> {
        self.fields.get(&id)
    }

    pub fn field_mut(&mut self, id: NodeId) -> Option<&mut TextFieldState> {
        self.fields.get_mut(&id)
    }

    /// All registered fields (pipeline syncs signal→text here).
    pub fn fields(&self) -> &HashMap<NodeId, TextFieldState> {
        &self.fields
    }

    pub fn hover_target(&self) -> Option<NodeId> {
        self.hover
    }

    pub fn focused(&self) -> Option<NodeId> {
        self.focused
    }

    pub fn pointer_position(&self) -> Option<(f32, f32)> {
        self.pointer
    }

    /// True while a blink timer should be running: a field is
    /// focused. The platform wakes every 500 ms in that case and
    /// nowhere else, so a blurred field costs zero wakes.
    pub fn blink_active(&self) -> bool {
        self.focused.is_some_and(|f| self.fields.contains_key(&f))
    }

    /// Advance the caret blink. Returns true when a repaint is due
    /// (the visibility actually flipped).
    pub fn blink_tick(&mut self) -> bool {
        let Some(f) = self.focused else { return false };
        let Some(st) = self.fields.get_mut(&f) else {
            return false;
        };
        st.caret_visible = !st.caret_visible;
        if !self.dirty_fields.contains(&f) {
            self.dirty_fields.push(f);
        }
        true
    }

    /// Record a pointer move WITHOUT hit testing (coalescing): the
    /// pipeline hit-tests once per frame from this position.
    pub fn pointer_move(&mut self, x: f32, y: f32) {
        self.pointer = Some((x, y));
    }

    /// Hit-test the current pointer position and update hover
    /// flags. Returns the set of nodes whose state changed (old
    /// target loses `:hover`, new gains it) — exactly the nodes a
    /// restyle can affect via `:hover`, plus ancestors whose
    /// descendant-`:hover` rules may match (handled by the
    /// pipeline's candidate walk). `changed` is empty when the
    /// hover target did not move: zero restyles, zero frames.
    pub fn update_hover(
        &mut self,
        arena: &mut NodeArena,
        styles: &HashMap<NodeId, rs_style::ComputedStyle>,
        ctx: &HitContext<'_>,
    ) -> Vec<NodeId> {
        self.hit_tests += 1;
        let new_hover = match self.pointer {
            Some((x, y)) if self.capture.is_none() => hit_test(arena, styles, ctx, x, y),
            // While captured, hover stays on the capture target
            // (CSS: the pressed element keeps :active; hover
            // follows the pointer elsewhere only after release).
            _ => self.hover,
        };
        self.set_hover(arena, new_hover)
    }

    fn set_hover(&mut self, arena: &mut NodeArena, new_hover: Option<NodeId>) -> Vec<NodeId> {
        if self.hover == new_hover {
            return Vec::new();
        }
        let mut changed = Vec::new();
        if let Some(old) = self.hover.take()
            && let Some(n) = arena.get_mut(old)
        {
            n.interaction.hovered = false;
            changed.push(old);
        }
        if let Some(nw) = new_hover
            && let Some(n) = arena.get_mut(nw)
        {
            n.interaction.hovered = true;
            changed.push(nw);
        }
        self.hover = new_hover;
        changed
    }

    /// Ancestors of `id` (inclusive) — the bubbling path and the
    /// "state change can affect these subtrees" walk.
    fn path_to_root(arena: &NodeArena, mut id: NodeId) -> Vec<NodeId> {
        let mut path = Vec::new();
        loop {
            path.push(id);
            match arena.get(id).and_then(|n| n.parent) {
                Some(p) => id = p,
                None => break,
            }
        }
        path
    }

    /// Dispatch one event through hit testing / focus / editing and
    /// bubbling handlers. Returns the nodes whose interaction state
    /// changed (pipeline restyles exactly the candidates derived
    /// from these). Handler signal writes happen inside one batch;
    /// the caller (pipeline `frame`) flushes and frames afterward.
    pub fn dispatch(
        &mut self,
        arena: &mut NodeArena,
        styles: &HashMap<NodeId, rs_style::ComputedStyle>,
        ctx: &HitContext<'_>,
        ev: InputEvent,
        measure: GraphemeMeasurer<'_>,
    ) -> Vec<NodeId> {
        let mut changed: Vec<NodeId> = Vec::new();
        match ev {
            InputEvent::PointerMove { x, y } => {
                self.pointer = Some((x, y));
                // Coalesced: hit testing (and any hover restyle)
                // happens once per frame in update_hover. But a
                // captured drag over a text field places/extends
                // the caret immediately, and pointermove handlers
                // on a captured target fire now.
                if self.capture.is_some() {
                    self.hit_tests += 1;
                    let target = self.capture;
                    if let Some(t) = target
                        && is_text_field(arena, t)
                    {
                        self.place_caret_drag(
                            arena,
                            CaretPlacement {
                                styles,
                                ctx,
                                id: t,
                                x,
                                y,
                                extend: true,
                                measure,
                            },
                        );
                        self.mark_field_dirty(t);
                    }
                    self.bubble(
                        arena,
                        target,
                        Event {
                            kind: EventKind::PointerMove,
                            x,
                            y,
                            ..Event::new(EventKind::PointerMove)
                        },
                    );
                }
            }
            InputEvent::PointerPress { x, y, button } => {
                self.pointer = Some((x, y));
                self.pointer_down = true;
                self.hit_tests += 1;
                let target = hit_test(arena, styles, ctx, x, y);
                changed.extend(self.set_hover(arena, target));
                if let Some(t) = target {
                    self.capture = Some(t);
                    if let Some(n) = arena.get_mut(t) {
                        n.interaction.active = true;
                    }
                    changed.push(t);
                    // Mouse focus: focusable target takes focus
                    // WITHOUT focus_visible (mouse modality).
                    if is_focusable(arena, t) {
                        changed.extend(self.set_focus(arena, Some(t), false));
                    } else {
                        changed.extend(self.set_focus(arena, None, false));
                    }
                    // Click inside a text field places the caret.
                    if is_text_field(arena, t) {
                        self.place_caret(
                            arena,
                            CaretPlacement {
                                styles,
                                ctx,
                                id: t,
                                x,
                                y,
                                extend: false,
                                measure,
                            },
                        );
                        self.mark_field_dirty(t);
                    }
                    self.bubble(
                        arena,
                        Some(t),
                        Event {
                            kind: EventKind::PointerPress,
                            target: Some(t),
                            x,
                            y,
                            button,
                            ..Event::new(EventKind::PointerPress)
                        },
                    );
                } else {
                    // Clicking empty space blurs (M6).
                    changed.extend(self.set_focus(arena, None, false));
                }
            }
            InputEvent::PointerRelease { x, y, button } => {
                self.pointer = Some((x, y));
                self.pointer_down = false;
                self.hit_tests += 1;
                let hit = hit_test(arena, styles, ctx, x, y);
                let capture = self.capture.take();
                // Release goes to the capture target (pointer
                // capture semantics); click only if press and
                // release are on the same node.
                let rel_target = capture.or(hit);
                if let Some(t) = capture
                    && let Some(n) = arena.get_mut(t)
                {
                    n.interaction.active = false;
                    changed.push(t);
                }
                if let Some(t) = rel_target {
                    self.bubble(
                        arena,
                        Some(t),
                        Event {
                            kind: EventKind::PointerRelease,
                            target: Some(t),
                            x,
                            y,
                            button,
                            ..Event::new(EventKind::PointerRelease)
                        },
                    );
                }
                if let Some(t) = capture.filter(|c| Some(*c) == hit) {
                    self.bubble(
                        arena,
                        Some(t),
                        Event {
                            kind: EventKind::Click,
                            target: Some(t),
                            x,
                            y,
                            button,
                            ..Event::new(EventKind::Click)
                        },
                    );
                }
                // Hover follows the pointer again after capture ends.
                changed.extend(self.set_hover(arena, hit));
            }
            InputEvent::PointerLeave => {
                self.pointer = None;
                changed.extend(self.set_hover(arena, None));
            }
            InputEvent::KeyDown { key, shift } => {
                self.shift_held = shift;
                changed.extend(self.key_down(arena, styles, ctx, key, shift));
            }
            InputEvent::TextInput(text) => {
                if let Some(f) = self.focused
                    && is_text_field(arena, f)
                {
                    self.insert_text(arena, f, &text);
                    self.mark_field_dirty(f);
                }
            }
        }
        changed
    }

    /// Dispatch with an engine-backed grapheme measurer (pipeline
    /// path). Same code as [`dispatch`](Self::dispatch), with the
    /// measurer closure receiving the engine explicitly so the
    /// pipeline can satisfy the borrow checker by taking its engine
    /// out for the duration.
    #[allow(clippy::too_many_arguments)]
    pub fn dispatch_with_engine(
        &mut self,
        arena: &mut NodeArena,
        styles: &HashMap<NodeId, rs_style::ComputedStyle>,
        ctx: &HitContext<'_>,
        ev: InputEvent,
        engine: &mut rs_render::text::TextEngine,
        measure: &EngineMeasurer,
    ) -> Vec<NodeId> {
        let mut m = |id: NodeId, g: &str| measure(engine, styles, id, g);
        self.dispatch(arena, styles, ctx, ev, &mut m)
    }

    /// Keyboard handling: Tab navigation, button activation, text
    /// editing. Returns nodes whose state changed.
    fn key_down(
        &mut self,
        arena: &mut NodeArena,
        styles: &HashMap<NodeId, rs_style::ComputedStyle>,
        ctx: &HitContext<'_>,
        key: Key,
        shift: bool,
    ) -> Vec<NodeId> {
        let mut changed = Vec::new();
        match key {
            Key::Tab => {
                let next = self.tab_target(arena, styles, shift);
                changed.extend(self.set_focus(arena, next, true));
                return changed;
            }
            Key::Shift => return changed,
            _ => {}
        }
        let Some(f) = self.focused else {
            return changed;
        };
        if arena.get(f).is_none() {
            self.focused = None;
            return changed;
        }
        let tag = arena.get(f).and_then(|n| n.kind.tag()).map(str::to_string);
        // Handlers see every keydown (bubbling from the focused node).
        self.bubble(
            arena,
            Some(f),
            Event {
                kind: EventKind::KeyDown,
                target: Some(f),
                key: Some(key.clone()),
                shift,
                ..Event::new(EventKind::KeyDown)
            },
        );
        match (tag.as_deref(), &key) {
            (Some("button"), Key::Enter) | (Some("button"), Key::Space) => {
                // Button activation: a click on the focused button.
                self.bubble(
                    arena,
                    Some(f),
                    Event {
                        kind: EventKind::Click,
                        target: Some(f),
                        ..Event::new(EventKind::Click)
                    },
                );
            }
            (Some("input"), _) => {
                self.edit_key(arena, f, &key, shift);
                self.mark_field_dirty(f);
                let _ = ctx;
            }
            _ => {}
        }
        changed
    }

    /// Next focusable node in DOM order (preorder), wrapping,
    /// skipping disabled and display:none subtrees.
    fn tab_target(
        &self,
        arena: &NodeArena,
        styles: &HashMap<NodeId, rs_style::ComputedStyle>,
        backwards: bool,
    ) -> Option<NodeId> {
        let order: Vec<NodeId> = arena
            .preorder()
            .into_iter()
            .filter(|id| {
                let visible = styles
                    .get(id)
                    .is_some_and(|s| s.display != rs_style::Display::None);
                visible && is_focusable(arena, *id)
            })
            .collect();
        if order.is_empty() {
            return None;
        }
        match self
            .focused
            .and_then(|f| order.iter().position(|ias| *ias == f))
        {
            Some(i) => {
                let n = order.len();
                let j = if backwards {
                    (i + n - 1) % n
                } else {
                    (i + 1) % n
                };
                Some(order[j])
            }
            None => {
                if backwards {
                    order.last().copied()
                } else {
                    order.first().copied()
                }
            }
        }
    }

    /// Set focus (clearing the old node), tracking keyboard modality
    /// for `:focus-visible`. Returns changed nodes.
    fn set_focus(
        &mut self,
        arena: &mut NodeArena,
        new_focus: Option<NodeId>,
        keyboard: bool,
    ) -> Vec<NodeId> {
        let mut changed = Vec::new();
        if self.focused == new_focus && new_focus.is_some() {
            // Re-focusing the same node still updates modality
            // (click after tab clears the ring).
            self.focus_keyboard = keyboard;
            if let Some(f) = new_focus
                && let Some(n) = arena.get_mut(f)
            {
                n.interaction.focus_visible = keyboard;
            }
            return changed;
        }
        if let Some(old) = self.focused.take()
            && let Some(n) = arena.get_mut(old)
        {
            n.interaction.focused = false;
            n.interaction.focus_visible = false;
            changed.push(old);
        }
        self.focused = new_focus;
        self.focus_keyboard = keyboard;
        if let Some(nw) = new_focus
            && let Some(n) = arena.get_mut(nw)
        {
            n.interaction.focused = true;
            n.interaction.focus_visible = keyboard;
            changed.push(nw);
        }
        changed
    }

    /// Run handlers from `target` up to the root (bubbling), inside
    /// ONE reactive batch, honoring `stop_propagation` between
    /// ancestors. Returns the path visited (for tests/debugging).
    fn bubble(&mut self, arena: &NodeArena, target: Option<NodeId>, mut ev: Event) -> Vec<NodeId> {
        let Some(t) = target else {
            return Vec::new();
        };
        if ev.target.is_none() {
            ev.target = Some(t);
        }
        let path = Self::path_to_root(arena, t);
        // M8.1 borrow discipline: the handler list for each node
        // is cloned in a block that ENDS before any user closure
        // runs — no `self.handlers` borrow is ever held across a
        // handler invocation. (Handlers still cannot borrow the
        // dispatcher cell mid-dispatch — `Pipeline::dispatch`
        // holds it; mount/unmount goes through the MountCtx
        // queues instead. Re-entrant registration works because
        // the list is a clone.)
        rs_reactive::batch(|| {
            for id in &path {
                let list: Vec<EventHandler> = {
                    let Some(slots) = self.handlers.get(id) else {
                        continue;
                    };
                    match ev.kind {
                        EventKind::PointerMove => slots.move_.clone(),
                        EventKind::PointerPress => slots.press.clone(),
                        EventKind::PointerRelease => slots.release.clone(),
                        EventKind::Click => slots.click.clone(),
                        EventKind::KeyDown => slots.key.clone(),
                        EventKind::Input => slots.input.clone(),
                        EventKind::TextInput => slots.key.clone(),
                    }
                };
                for h in list {
                    h(&mut ev);
                }
                if ev.stopped {
                    break;
                }
            }
        });
        path
    }

    fn mark_field_dirty(&mut self, id: NodeId) {
        if !self.dirty_fields.contains(&id) {
            self.dirty_fields.push(id);
        }
    }

    // --- text field editing (grapheme clusters) ---

    fn field_value(arena: &NodeArena, st: &TextFieldState) -> String {
        match arena.get(st.text_node).map(|n| &n.kind) {
            Some(NodeKind::Text(t)) => t.clone(),
            _ => String::new(),
        }
    }

    /// Apply an edit: write the text child, clamp caret/anchor,
    /// write the bound signal, and fire `on_input` (bubbling).
    fn commit_edit(&mut self, arena: &mut NodeArena, id: NodeId, new_text: String) {
        let (text_node, signal) = match self.fields.get(&id) {
            Some(st) => (st.text_node, st.signal.clone()),
            None => return,
        };
        arena.set_text(text_node, new_text.clone());
        if let Some(st) = self.fields.get_mut(&id) {
            let len = new_text.graphemes(true).count();
            st.caret = st.caret.min(len);
            st.anchor = st.anchor.min(len);
            st.caret_visible = true;
        }
        if let Some(sig) = signal {
            // Signal<String> handle: equal writes are suppressed by
            // the reactive core automatically.
            sig.set(new_text);
        }
        self.bubble(
            arena,
            Some(id),
            Event {
                kind: EventKind::Input,
                target: Some(id),
                ..Event::new(EventKind::Input)
            },
        );
        self.mark_field_dirty(id);
    }

    /// Insert `text` at the caret, replacing any selection.
    pub fn insert_text(&mut self, arena: &mut NodeArena, id: NodeId, text: &str) {
        let Some(st) = self.fields.get(&id) else {
            return;
        };
        let value = Self::field_value(arena, st);
        let (s, e) = st.selection();
        let chars: Vec<&str> = value.graphemes(true).collect();
        let mut out = String::new();
        out.push_str(&chars[..s].concat());
        out.push_str(text);
        out.push_str(&chars[e.min(chars.len())..].concat());
        let inserted = text.graphemes(true).count();
        if let Some(st2) = self.fields.get_mut(&id) {
            st2.caret = s + inserted;
            st2.anchor = st2.caret;
        }
        self.commit_edit(arena, id, out);
    }

    fn delete_range(&mut self, arena: &mut NodeArena, id: NodeId, s: usize, e: usize) {
        let Some(st) = self.fields.get(&id) else {
            return;
        };
        let value = Self::field_value(arena, st);
        let chars: Vec<&str> = value.graphemes(true).collect();
        let mut out = String::new();
        out.push_str(&chars[..s.min(chars.len())].concat());
        out.push_str(&chars[e.min(chars.len())..].concat());
        if let Some(st2) = self.fields.get_mut(&id) {
            st2.caret = s;
            st2.anchor = s;
        }
        self.commit_edit(arena, id, out);
    }

    fn edit_key(&mut self, arena: &mut NodeArena, id: NodeId, key: &Key, shift: bool) {
        let Some(st) = self.fields.get(&id) else {
            return;
        };
        let value = Self::field_value(arena, st);
        let len = value.graphemes(true).count();
        let (sel_s, sel_e) = st.selection();
        match key {
            Key::Character(text) => self.insert_text(arena, id, text),
            Key::Space => self.insert_text(arena, id, " "),
            Key::Backspace => {
                if sel_s != sel_e {
                    self.delete_range(arena, id, sel_s, sel_e);
                } else if st.caret > 0 {
                    self.delete_range(arena, id, st.caret - 1, st.caret);
                }
            }
            Key::Delete => {
                if sel_s != sel_e {
                    self.delete_range(arena, id, sel_s, sel_e);
                } else if st.caret < len {
                    self.delete_range(arena, id, st.caret, st.caret + 1);
                }
            }
            Key::ArrowLeft => {
                let st2 = self.fields.get_mut(&id).expect("checked");
                if shift {
                    st2.caret = st2.caret.saturating_sub(1);
                } else if sel_s != sel_e {
                    st2.caret = sel_s;
                    st2.anchor = sel_s;
                } else {
                    st2.caret = st2.caret.saturating_sub(1);
                    st2.anchor = st2.caret;
                }
            }
            Key::ArrowRight => {
                let st2 = self.fields.get_mut(&id).expect("checked");
                if shift {
                    st2.caret = (st2.caret + 1).min(len);
                } else if sel_s != sel_e {
                    st2.caret = sel_e;
                    st2.anchor = sel_e;
                } else {
                    st2.caret = (st2.caret + 1).min(len);
                    st2.anchor = st2.caret;
                }
            }
            Key::Home => {
                let st2 = self.fields.get_mut(&id).expect("checked");
                st2.caret = 0;
                if !shift {
                    st2.anchor = 0;
                }
            }
            Key::End => {
                let st2 = self.fields.get_mut(&id).expect("checked");
                st2.caret = len;
                if !shift {
                    st2.anchor = len;
                }
            }
            // Up/Down/Enter/Escape in a single-line field: arrows
            // collapse to home/end (browser single-line behavior is
            // close enough for M6); Enter/Escape are handler-only.
            Key::ArrowUp => {
                let st2 = self.fields.get_mut(&id).expect("checked");
                st2.caret = 0;
                if !shift {
                    st2.anchor = 0;
                }
            }
            Key::ArrowDown => {
                let st2 = self.fields.get_mut(&id).expect("checked");
                st2.caret = len;
                if !shift {
                    st2.anchor = len;
                }
            }
            _ => {}
        }
    }

    /// Grapheme index nearest to logical x inside a field. The
    /// pipeline supplies the shaped glyph advances through `measure`
    /// (a closure over its TextEngine) so this module stays free of
    /// shaping; tests pass a fixed-width measurer.
    pub fn caret_index_at(
        arena: &NodeArena,
        st: &TextFieldState,
        content_x0: f32,
        x: f32,
        measure: &mut dyn FnMut(&str) -> f32,
    ) -> usize {
        let value = match arena.get(st.text_node).map(|n| &n.kind) {
            Some(NodeKind::Text(t)) => t.clone(),
            _ => String::new(),
        };
        let rel = (x - content_x0).max(0.0);
        let mut acc = 0.0f32;
        for (i, g) in value.graphemes(true).enumerate() {
            let w = measure(g);
            if rel < acc + w / 2.0 {
                return i;
            }
            acc += w;
        }
        value.graphemes(true).count()
    }

    /// Place the caret with a click (mouse). Content x0 is
    /// rect.x + padding-left + border-left, the same inset paint
    /// uses; `measure(id, grapheme)` returns advances (see
    /// [`GraphemeMeasurer`]).
    pub fn place_caret(&mut self, arena: &NodeArena, req: CaretPlacement<'_>) {
        let id = req.id;
        let Some(st) = self.fields.get(&id) else {
            return;
        };
        let Some(rect) = req.ctx.rects.get(&id).copied() else {
            return;
        };
        let inset = req.styles.get(&id).map_or(0.0, |s| {
            s.padding[3].resolve(Some(rect.width), 0.0) + s.border_width[3].max(0.0)
        });
        let content_x0 = rect.x + inset;
        let idx = {
            let mut m2 = |g: &str| (req.measure)(id, g);
            Self::caret_index_at(arena, st, content_x0, req.x, &mut m2)
        };
        let st2 = self.fields.get_mut(&id).expect("checked");
        st2.caret = idx;
        if !req.extend {
            st2.anchor = idx;
        }
        st2.caret_visible = true;
    }

    fn place_caret_drag(&mut self, arena: &NodeArena, req: CaretPlacement<'_>) {
        // Drag extends the selection from the anchor.
        self.place_caret(
            arena,
            CaretPlacement {
                extend: true,
                ..req
            },
        );
    }

    /// Sync signal→field: when the bound signal changed outside
    /// typing (compare against the text child), mirror it in, with
    /// the caret clamped (or moved to end when the value shrank
    /// past it). Returns true if any text child changed (layout
    /// dirty work for the pipeline).
    pub fn sync_from_signals(&mut self, arena: &mut NodeArena) -> bool {
        let mut changed = false;
        let ids: Vec<NodeId> = self.fields.keys().copied().collect();
        for id in ids {
            let (text_node, sig) = match self.fields.get(&id) {
                Some(st) => (st.text_node, st.signal.clone()),
                None => continue,
            };
            let Some(sig) = sig else { continue };
            let want = sig.peek();
            let current = match arena.get(text_node).map(|n| &n.kind) {
                Some(NodeKind::Text(t)) => t.clone(),
                _ => continue,
            };
            if want != current {
                arena.set_text(text_node, want.clone());
                if let Some(st) = self.fields.get_mut(&id) {
                    let len = want.graphemes(true).count();
                    if st.caret > len {
                        st.caret = len;
                    }
                    if st.anchor > len {
                        st.anchor = len;
                    }
                }
                changed = true;
                self.mark_field_dirty(id);
            }
        }
        changed
    }

    /// Prune handler/field/hover/capture/focus entries for nodes
    /// the arena no longer has (M8.1 structural-frame prune,
    /// alongside the animation retain). Keeps handler maps from
    /// outliving their subtrees across mount/unmount churn.
    pub fn retain_alive(&mut self, alive: impl Fn(NodeId) -> bool) {
        self.handlers.retain(|id, _| alive(*id));
        self.fields.retain(|id, _| alive(*id));
        if self.hover.is_some_and(|id| !alive(id)) {
            self.hover = None;
        }
        if self.capture.is_some_and(|id| !alive(id)) {
            self.capture = None;
        }
        if self.focused.is_some_and(|id| !alive(id)) {
            self.focused = None;
        }
        self.dirty_fields.retain(|id| alive(*id));
    }

    /// The cursor the platform should show: hovered node's computed
    /// cursor, with `auto`-ish defaulting: text fields → text,
    /// buttons → default (CSS would say pointer only if authored).
    pub fn cursor_for_hover(
        &self,
        arena: &NodeArena,
        styles: &HashMap<NodeId, rs_style::ComputedStyle>,
    ) -> Cursor {
        let Some(h) = self.hover else {
            return Cursor::Default;
        };
        if let Some(s) = styles.get(&h)
            && s.cursor != Cursor::Default
        {
            return s.cursor;
        }
        if is_text_field(arena, h) {
            Cursor::Text
        } else {
            Cursor::Default
        }
    }
}
