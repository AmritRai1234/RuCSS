//! Template instantiation (M8.1): one builder turns a
//! [`Template`] + [`HoleSet`] into arena nodes, reactive effects
//! and event wiring. This is the ONLY mount path: the `component!`
//! macro (M8.2) emits `Template`/`HoleSet` values and calls
//! `Pipeline::mount_component`; M9 hot swap reuses the same
//! builder to re-instantiate a swapped template. Hand-constructed
//! templates in tests exercise exactly the code generated code
//! will run — the builder is a pure function of its inputs
//! (template + holes + ctx cells), with no hidden global state.
//!
//! ## Borrow discipline (M8.1, load-bearing)
//!
//! Every shared cell (`arena`, `input`, the sinks) is an
//! `Rc<RefCell<…>>`. **No `RefCell` borrow is held while a user
//! closure runs** — hole closures are evaluated first, the borrow
//! is taken to apply the result, then dropped. Handlers run inside
//! `Pipeline::dispatch`, which necessarily holds the arena+input
//! borrows across the bubble; a handler that mounts/unmounts
//! therefore QUEUES the structural work on the ctx cells
//! (`pending_mounts`/`pending_removals`, gated by the `dispatching`
//! flag) and `dispatch` applies the queues after the bubble
//! finishes. Reactive scope disposal is arena-free and always
//! immediate, so leak counters are exact at every instant.
//!
//! ## Scopes
//!
//! `mount_component` roots the component in a fresh
//! `rs_reactive::scope()`. Every `if` branch and every `for` row
//! gets its own scope, entered via `ScopeGuard::enter()/leave()`
//! around its mount (the driver effects that (re)mount them live
//! in the parent scope). Disposing a `Mounted` disposes its scope
//! tree — every subscription its effects held is gone at once.

use std::cell::{Cell, RefCell};
use std::hash::Hash;
use std::rc::Rc;

use rs_reactive::{Effect, ScopeGuard};

use crate::input::{Event, InputDispatcher};
use crate::node::{NodeArena, NodeId, NodeKind};

/// Dev-only provenance for a compiled template (M8.2, design
/// §7): (file, per-block line/col ranges, `line_mapped` false
/// when the macro's span guard fired). Present only under the
/// `hot-reload` feature — release expansions carry no paths.
#[cfg(feature = "hot-reload")]
#[derive(Clone, Debug)]
pub struct DevMeta {
    pub file: String,
    pub name: String,
    /// `(block_name, start_line, start_col, end_line, end_col)`
    /// per declaration block (1-based lines, 0-based cols).
    pub blocks: Vec<(String, u32, u32, u32, u32)>,
    pub line_mapped: bool,
}

/// A compiled component template (design §3): static shape as
/// data, dynamic parts as numbered per-kind holes into
/// [`HoleSet`]. Emitted by the macro, constructible by hand.
pub struct Template {
    #[cfg(feature = "hot-reload")]
    pub dev: Option<DevMeta>,
    pub root: TemplateNode,
    /// Raw (unscoped) stylesheet text; scoped at mount.
    pub style: &'static str,
    /// Stable scope id (`rs-<name>-<16 hex>`, see
    /// `rs_style::scope_id_for`); also the scope class stamped on
    /// every element this template creates.
    pub scope_id: &'static str,
}

#[derive(Clone, Debug)]
pub enum AttrVal {
    Static(&'static str),
    Hole(usize),
}

#[derive(Clone, Debug)]
pub struct TextTpl {
    /// `Some(i)` → `HoleSet.texts[i]`; `None` → the literal.
    pub hole: Option<usize>,
    pub literal: &'static str,
}

#[derive(Clone, Debug)]
pub struct ElementTpl {
    pub tag: &'static str,
    pub id: Option<&'static str>,
    /// Static `.class` list, in source order.
    pub classes: &'static [&'static str],
    /// `.name(cond)` → (`name`, `HoleSet.cond_classes` index).
    pub cond_classes: Vec<(&'static str, usize)>,
    /// `class(expr)` full-list hole, if any.
    pub class_hole: Option<usize>,
    /// Attribute sources, in source order.
    pub attrs: Vec<(&'static str, AttrVal)>,
    /// `on_click(…)` etc → (`"click"`, `HoleSet.events` index).
    pub events: Vec<(&'static str, usize)>,
    /// `value(expr)` on `input`: index into `HoleSet.values`
    /// (M8.2). The builder registers the two-way field binding.
    pub value_hole: Option<usize>,
    pub children: Vec<TemplateNode>,
}

impl ElementTpl {
    /// Bare element (test/hand construction convenience).
    pub fn new(tag: &'static str) -> Self {
        Self {
            tag,
            id: None,
            classes: &[],
            cond_classes: Vec::new(),
            class_hole: None,
            attrs: Vec::new(),
            events: Vec::new(),
            value_hole: None,
            children: Vec::new(),
        }
    }

    pub fn with_classes(mut self, classes: &'static [&'static str]) -> Self {
        self.classes = classes;
        self
    }

    pub fn with_children(mut self, children: Vec<TemplateNode>) -> Self {
        self.children = children;
        self
    }
}

#[derive(Clone, Debug)]
pub enum TemplateNode {
    Element(ElementTpl),
    Text(TextTpl),
    /// `HoleSet.ifs[id]` mounts a branch of its choosing under
    /// `ctx` + parent; the builder owns scope/index bookkeeping
    /// around that factory (design §6).
    If {
        id: usize,
    },
    /// `HoleSet.fors[id]` likewise for a list.
    For {
        id: usize,
    },
    /// `HoleSet.components[id]` mounts a child component.
    Component {
        id: usize,
    },
    /// The children slot: mounts `MountCtx.children` (the
    /// creator's fragment) under this component's scope class.
    Children,
}

/// Hole closure types (aliases keep `clippy::type_complexity`
/// honest and give M8.2's generated code short names).
pub type TextHole = Rc<dyn Fn() -> String>;
pub type CondHole = Rc<dyn Fn() -> bool>;
pub type ClassListHole = Rc<dyn Fn() -> Vec<String>>;
pub type AttrHole = Rc<dyn Fn() -> String>;
pub type EventHole = Rc<dyn Fn(&mut Event)>;
/// Branch/row/component factory: mounts one fragment under the
/// given (already positioned) ctx.
pub type FactoryHole = Rc<dyn Fn(&mut MountCtx, Option<NodeId>) -> Mounted>;

/// Post-dispatch mount closures queued by handlers (M8.1):
pub(crate) type PendingMount = Box<dyn FnOnce()>;

/// List/key/reuse closures used by the keyed `for` diff (kept as
/// aliases so `clippy::type_complexity` stays green).
pub type ListHole<T> = Rc<dyn Fn() -> Vec<T>>;
pub type KeyOf<T, K> = Rc<dyn Fn(&T, usize) -> K>;
pub type Reuse<T> = Rc<dyn Fn(&T, &T) -> bool>;

/// Per-kind hole closures (design §3/D3). Numbering is
/// deterministic (pre-order walk, §3) and pinned by M8.2 insta
/// snapshots; the builder only indexes.
#[derive(Default)]
pub struct HoleSet {
    pub texts: Vec<TextHole>,
    pub cond_classes: Vec<CondHole>,
    pub class_lists: Vec<ClassListHole>,
    pub attrs: Vec<AttrHole>,
    pub events: Vec<EventHole>,
    /// Two-way input signals by index (`ElementTpl.value_hole`).
    pub values: Vec<rs_reactive::Signal<String>>,
    pub if_conds: Vec<CondHole>,
    /// `ifs[i]` / `fors[i]` / `components[i]`: factories mounting
    /// one fragment under the given ctx (parent may be `None` for
    /// the root). They receive the ctx *positioned* at the slot
    /// (parent + insert index recorded in `MountCtx.at`) and
    /// return the fragment's `Mounted`. The runtime (not the
    /// generated factory) creates the branch/row scope and the
    /// driver effect — factories stay pure shape+hole wiring.
    pub ifs: Vec<FactoryHole>,
    pub fors: Vec<FactoryHole>,
    pub components: Vec<FactoryHole>,
}

/// The shared cells the builder works through (built once per
/// pipeline from its own fields — see `Pipeline::new`). Cloning a
/// `MountCtx` clones these `Rc`s; there is no other shared state.
#[derive(Clone)]
pub struct CtxCells {
    pub arena: Rc<RefCell<NodeArena>>,
    pub input: Rc<RefCell<InputDispatcher>>,
    pub text_sink: Rc<RefCell<std::collections::HashSet<NodeId>>>,
    pub restyle_needed: Rc<RefCell<bool>>,
    pub structural_sink: Rc<Cell<bool>>,
    pub new_nodes_sink: Rc<RefCell<Vec<NodeId>>>,
    pub pending_removals: Rc<RefCell<Vec<NodeId>>>,
    pub pending_mounts: Rc<RefCell<Vec<PendingMount>>>,
    pub dispatching: Rc<Cell<bool>>,
    pub dom_moves: Rc<Cell<u64>>,
    /// Scoped styles queued by nested component mounts (M8.2):
    /// `(scope_id, css, filename)`. `Pipeline` drains this after
    /// any mount (the builder cannot call `&mut Pipeline`).
    pub scoped_sink: Rc<RefCell<Vec<(String, String, String)>>>,
}

impl CtxCells {
    pub fn register_scoped(&self, scope_id: &str, css: &str, filename: &str) {
        let mut q = self.scoped_sink.borrow_mut();
        if q.iter().any(|(id, _, _)| id == scope_id) {
            return;
        }
        q.push((scope_id.to_string(), css.to_string(), filename.to_string()));
    }

    /// Pre-wiring placeholder used inside `Pipeline::new` before
    /// the real cells are cloned in (the placeholder's cells are
    /// dropped unused).
    pub fn empty() -> Self {
        Self {
            arena: Rc::new(RefCell::new(NodeArena::new())),
            input: Rc::new(RefCell::new(InputDispatcher::new())),
            text_sink: Rc::new(RefCell::new(std::collections::HashSet::new())),
            restyle_needed: Rc::new(RefCell::new(false)),
            structural_sink: Rc::new(Cell::new(false)),
            new_nodes_sink: Rc::new(RefCell::new(Vec::new())),
            pending_removals: Rc::new(RefCell::new(Vec::new())),
            pending_mounts: Rc::new(RefCell::new(Vec::new())),
            dispatching: Rc::new(Cell::new(false)),
            dom_moves: Rc::new(Cell::new(0)),
            scoped_sink: Rc::new(RefCell::new(Vec::new())),
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[allow(clippy::type_complexity)]
    pub fn from_pipeline(
        arena: &Rc<RefCell<NodeArena>>,
        input: &Rc<RefCell<InputDispatcher>>,
        text_sink: &Rc<RefCell<std::collections::HashSet<NodeId>>>,
        restyle_needed: &Rc<RefCell<bool>>,
        structural_sink: &Rc<Cell<bool>>,
        new_nodes_sink: &Rc<RefCell<Vec<NodeId>>>,
        pending_removals: &Rc<RefCell<Vec<NodeId>>>,
        pending_mounts: &Rc<RefCell<Vec<PendingMount>>>,
        dispatching: &Rc<Cell<bool>>,
        dom_moves: &Rc<Cell<u64>>,
        #[allow(clippy::type_complexity)] scoped_sink: &Rc<RefCell<Vec<(String, String, String)>>>,
    ) -> Self {
        Self {
            arena: arena.clone(),
            input: input.clone(),
            text_sink: text_sink.clone(),
            restyle_needed: restyle_needed.clone(),
            structural_sink: structural_sink.clone(),
            new_nodes_sink: new_nodes_sink.clone(),
            pending_removals: pending_removals.clone(),
            pending_mounts: pending_mounts.clone(),
            dispatching: dispatching.clone(),
            dom_moves: dom_moves.clone(),
            scoped_sink: scoped_sink.clone(),
        }
    }
}

/// Apply work queued during dispatch (mounts first, then
/// removals — a handler may mount then unmount; removing a
/// just-mounted root is still well-defined). Called by
/// `Pipeline::dispatch` with all cell borrows dropped. Also
/// called by `frame()` defensively (queues are empty outside
/// dispatch).
pub fn apply_pending(cells: &CtxCells) {
    loop {
        let mounts: Vec<Box<dyn FnOnce()>> = cells.pending_mounts.borrow_mut().drain(..).collect();
        if mounts.is_empty() {
            break;
        }
        for m in mounts {
            m();
        }
    }
    let removals: Vec<NodeId> = cells.pending_removals.borrow_mut().drain(..).collect();
    if !removals.is_empty() {
        let mut a = cells.arena.borrow_mut();
        for id in removals {
            a.remove(id);
        }
        drop(a);
        cells.structural_sink.set(true);
    }
}

/// A mounted fragment: the arena nodes it created plus the
/// reactive scope its effects registered in. Disposal is
/// synchronous for the scope (subscriptions vanish immediately —
/// leak counters assert on this) and, outside dispatch, for the
/// arena subtree; during dispatch the arena removal is deferred
/// to `apply_pending` (the dispatch holds the arena borrow; a
/// handler unmounting its own element must not touch it
/// mid-bubble). Fragment disposal removes every root in
/// `roots`; `root` is the first (the element tests address).
pub struct Mounted {
    /// First root node (element tests hit-test/rect this id).
    pub root: Option<NodeId>,
    /// All fragment roots, in document order.
    pub roots: Vec<NodeId>,
    scope: Option<ScopeGuard>,
    children: Vec<Mounted>,
    cells: Option<CtxCells>,
    disposed: Rc<Cell<bool>>,
    /// Branch/row teardown hook (if/for drivers): runs BEFORE
    /// scope disposal so nested mounts tear down inside-out.
    on_dispose: Option<Box<dyn FnOnce()>>,
}

impl Mounted {
    pub fn empty(cells: CtxCells) -> Self {
        Self {
            root: None,
            roots: Vec::new(),
            scope: None,
            children: Vec::new(),
            cells: Some(cells),
            disposed: Rc::new(Cell::new(false)),
            on_dispose: None,
        }
    }

    pub fn with_scope(mut self, scope: ScopeGuard) -> Self {
        self.scope = Some(scope);
        self
    }

    pub fn is_disposed(&self) -> bool {
        self.disposed.get()
    }

    /// Tear down: nested mounts first, then the on-dispose hook,
    /// then this fragment's scope (every subscription it held),
    /// then arena removal (deferred while dispatching). Safe to
    /// call twice; the second call is a no-op. Consuming taking
    /// ownership is the normal path; `dispose_ref` exists for the
    /// if/for drivers' shared-state slots.
    pub fn dispose(mut self) {
        self.dispose_inner();
    }

    /// Shared-state variant used by drivers that keep a
    /// `Rc<RefCell<Option<Mounted>>>`.
    pub fn dispose_ref(&mut self) {
        self.dispose_inner();
    }

    fn dispose_inner(&mut self) {
        if self.disposed.replace(true) {
            return;
        }
        let children: Vec<Mounted> = std::mem::take(&mut self.children);
        for mut child in children {
            child.dispose_inner();
        }
        let roots = std::mem::take(&mut self.roots);
        self.root = None;
        if let Some(hook) = self.on_dispose.take() {
            hook();
        }
        // Scope disposal is reactive-only (no arena borrow) and
        // always immediate — even mid-dispatch.
        if let Some(mut scope) = self.scope.take() {
            scope.dispose();
        }
        // Arena removal: deferred while dispatching (the arena
        // cell is borrowed by the dispatch itself).
        if let Some(cells) = &self.cells {
            if cells.dispatching.get() {
                cells.pending_removals.borrow_mut().extend(roots);
            } else if !roots.is_empty() {
                {
                    let mut a = cells.arena.borrow_mut();
                    for id in roots {
                        a.remove(id);
                    }
                }
                cells.structural_sink.set(true);
            }
        }
    }
}

impl Drop for Mounted {
    fn drop(&mut self) {
        self.dispose_inner();
    }
}

/// Builder context: the cells + the hole set + where the next
/// fragment mounts (parent + child index) + the scope class to
/// stamp. Cloneable (all `Rc`s) so effects (if/for drivers, text
/// holes) can hold one without borrowing the pipeline.
#[derive(Clone)]
pub struct MountCtx {
    pub cells: CtxCells,
    pub holes: Rc<HoleSet>,
    /// Parent for the next mount (`None` = arena root).
    pub parent: Option<NodeId>,
    /// Recorded child index in `parent` for the next mount.
    pub at: usize,
    /// Scope class stamped on every element created under this
    /// ctx (the owning component's id). `None` before any
    /// component roots the ctx (tests mounting bare fragments).
    pub scope_class: Option<String>,
    /// The creator's children fragment (set by a component mount
    /// for its `Children` slot — mounted under the *creator's*
    /// scope class, design §3/D6).
    pub children: Option<FactoryHole>,
}

impl MountCtx {
    pub fn new(cells: CtxCells, holes: Rc<HoleSet>) -> Self {
        Self {
            cells,
            holes,
            parent: None,
            at: usize::MAX,
            scope_class: None,
            children: None,
        }
    }

    /// Ctx positioned to mount at `(parent, at)`.
    pub fn positioned(&self, parent: Option<NodeId>, at: usize) -> Self {
        let mut ctx = self.clone();
        ctx.parent = parent;
        ctx.at = at;
        ctx
    }

    /// Run `f` with `scope` entered (effects created inside
    /// register there), restoring the previous scope after —
    /// even on the nested-mount path. The scope is taken by
    /// `&mut` because `enter` needs it; callers keep the guard in
    /// the `Mounted` they build.
    pub fn with_scope<R>(&self, scope: &mut ScopeGuard, f: impl FnOnce(&mut MountCtx) -> R) -> R {
        let prev = scope.enter();
        let mut ctx = self.clone();
        let out = f(&mut ctx);
        scope.leave(prev);
        out
    }

    /// Run `f` with a different scope class stamped.
    pub fn with_scope_class<R>(
        &self,
        class: Option<String>,
        f: impl FnOnce(&mut MountCtx) -> R,
    ) -> R {
        let mut ctx = self.clone();
        ctx.scope_class = class;
        f(&mut ctx)
    }

    /// Mount a whole component template under `parent` (the
    /// pipeline entry for `mount_component` and nested component
    /// uses alike). Adds the parent scope class to the ROOT
    /// element only (Vue-style root rule, D6) — implemented by
    /// prepending the parent class for the root element's own
    /// class computation.
    pub fn mount(&mut self, tpl: &Template, parent: Option<NodeId>) -> Mounted {
        let parent_class = self.scope_class.clone();
        self.mount_component_inner(tpl, parent, parent_class)
    }

    /// Queue this template's scoped styles for the pipeline to
    /// apply after the current mount (M8.2 nested components:
    /// factories see only `MountCtx`, never `&mut Pipeline`).
    /// No-op for empty styles; duplicates are filtered
    /// pipeline-side.
    pub fn register_styles(&self, tpl: &Template) {
        if !tpl.style.trim().is_empty() {
            self.cells
                .register_scoped(tpl.scope_id, tpl.style, tpl.scope_id);
        }
    }

    fn mount_component_inner(
        &mut self,
        tpl: &Template,
        parent: Option<NodeId>,
        parent_class: Option<String>,
    ) -> Mounted {
        // NOTE: scoped-style registration for nested components
        // is explicit (`register_styles`, called by generated
        // component factories, M8.2) — queueing here would change
        // long-standing `MountCtx::mount` semantics for direct
        // ctx users (tests), which never registered styles.
        // Capture the outer scope BEFORE scope() steals current;
        // leave() must restore it (enter()'s own token would be
        // this scope's id — restoring that would leak the scope
        // as "current" past the mount).
        let outer = rs_reactive::current_scope_id();
        let mut root_scope = rs_reactive::scope();
        root_scope.enter();
        let mut ctx = self.clone();
        ctx.parent = parent;
        ctx.at = usize::MAX;
        ctx.scope_class = Some(tpl.scope_id.to_string());
        let mut mounted = ctx.mount_node(&tpl.root, parent_class.as_deref());
        root_scope.leave(outer);
        mounted.scope = Some(root_scope);
        mounted
    }

    /// Mount a fragment (sequence of template nodes) under
    /// `parent`, appending in order. Returns one `Mounted` per
    /// node (dispose them individually or aggregate).
    pub fn mount_fragment(
        &mut self,
        nodes: &[TemplateNode],
        parent: Option<NodeId>,
    ) -> Vec<Mounted> {
        // Keep the ctx cursor: when positioned at an index (an
        // `if` branch), items insert there in order; when the
        // cursor is MAX they append. `parent` repositions only
        // the parent (cursor carried over).
        let mut sub = self.clone();
        sub.parent = parent;
        nodes.iter().map(|n| sub.mount_node(n, None)).collect()
    }

    /// Mount one template node; `root_parent_class` is set only
    /// for a component root element (D6 root rule).
    pub fn mount_node(&mut self, node: &TemplateNode, root_parent_class: Option<&str>) -> Mounted {
        match node {
            TemplateNode::Element(el) => self.mount_element(el, root_parent_class),
            TemplateNode::Text(t) => self.mount_text(t),
            TemplateNode::If { id } => self.mount_if(*id),
            TemplateNode::For { id } => self.mount_for(*id),
            TemplateNode::Component { id } => {
                let f = self.holes.components[*id].clone();
                let mut sub = self.clone();
                f(&mut sub, self.parent)
            }
            TemplateNode::Children => match &self.children {
                Some(f) => {
                    let f = f.clone();
                    let mut sub = self.clone();
                    sub.children = None;
                    f(&mut sub, self.parent)
                }
                None => Mounted::empty(self.cells.clone()),
            },
        }
    }

    /// Insert one node at the ctx cursor. A finite cursor means
    /// "insert at `at`, then advance" — sequential siblings under
    /// one positioned ctx land in source order (this is what
    /// makes an `if` branch at a recorded index, and a fragment
    /// mounted at that index, keep their slots). `usize::MAX`
    /// appends (fresh rows/components).
    fn insert_node(&mut self, kind: NodeKind, bump_moves: bool) -> NodeId {
        let _ = bump_moves;
        let mut a = self.cells.arena.borrow_mut();
        let id = if self.at == usize::MAX {
            a.create(kind, self.parent)
        } else {
            a.insert_child(kind, self.parent, self.at)
        };
        drop(a);
        self.cells.new_nodes_sink.borrow_mut().push(id);
        self.cells.structural_sink.set(true);
        if self.at != usize::MAX {
            self.at += 1;
        }
        id
    }

    fn mount_text(&mut self, t: &TextTpl) -> Mounted {
        let initial = match t.hole {
            // Evaluate the hole closure BEFORE any borrow
            // (borrow discipline).
            Some(i) => (self.holes.texts[i])(),
            None => t.literal.to_string(),
        };
        let id = self.insert_node(NodeKind::Text(initial), false);
        if let Some(i) = t.hole {
            let hole = self.holes.texts[i].clone();
            let arena = self.cells.arena.clone();
            let sink = self.cells.text_sink.clone();
            let cells = self.cells.clone();
            let _ = Effect::new(move || {
                let text = hole();
                if cells.dispatching.get() {
                    // Deferred (borrow discipline): the dispatch
                    // holds the arena borrow across the bubble;
                    // a handler's signal write flushes this effect
                    // mid-bubble, so queue the arena write for
                    // `apply_pending` after dispatch completes.
                    let arena2 = arena.clone();
                    let sink2 = sink.clone();
                    cells.pending_mounts.borrow_mut().push(Box::new(move || {
                        let mut a = arena2.borrow_mut();
                        if a.set_text(id, text) {
                            sink2.borrow_mut().insert(id);
                        }
                    }));
                    return;
                }
                let mut a = arena.borrow_mut();
                if a.set_text(id, text) {
                    sink.borrow_mut().insert(id);
                }
            });
        }
        Mounted {
            root: Some(id),
            roots: vec![id],
            scope: None,
            children: Vec::new(),
            cells: Some(self.cells.clone()),
            disposed: Rc::new(Cell::new(false)),
            on_dispose: None,
        }
    }

    /// Current child count of the ctx parent = the index the
    /// next-mounted fragment occupies (recorded for `if`).
    fn current_index(&self) -> usize {
        match self.parent {
            Some(p) => self
                .cells
                .arena
                .borrow()
                .get(p)
                .map_or(usize::MAX, |n| n.children.len()),
            None => usize::MAX,
        }
    }

    fn mount_element(&mut self, el: &ElementTpl, root_parent_class: Option<&str>) -> Mounted {
        // --- evaluate every dynamic part BEFORE any cell borrow
        // (borrow discipline: no borrow across a user closure).
        let mut classes: Vec<String> = el.classes.iter().map(|c| c.to_string()).collect();
        if let Some(pc) = root_parent_class {
            classes.push(pc.to_string());
        }
        if let Some(sc) = &self.scope_class {
            classes.push(sc.clone());
        }
        let cond_holes: Vec<(String, usize)> = el
            .cond_classes
            .iter()
            .map(|(n, i)| (n.to_string(), *i))
            .collect();
        for (name, i) in &cond_holes {
            if (self.holes.cond_classes[*i])() {
                classes.push(name.clone());
            }
        }
        let class_hole = el.class_hole;
        if let Some(ci) = class_hole {
            classes.extend((self.holes.class_lists[ci])());
        }
        let mut attr_vals: Vec<(String, String)> = Vec::new();
        let mut attr_holes: Vec<(String, usize)> = Vec::new();
        for (name, val) in &el.attrs {
            match val {
                AttrVal::Static(v) => attr_vals.push((name.to_string(), v.to_string())),
                AttrVal::Hole(i) => {
                    attr_vals.push((name.to_string(), (self.holes.attrs[*i])()));
                    attr_holes.push((name.to_string(), *i));
                }
            }
        }
        // --- create the node.
        let mut kind = NodeKind::element(el.tag);
        if let Some(id) = el.id {
            kind = kind.with_id(id);
        }
        let refs: Vec<&str> = classes.iter().map(String::as_str).collect();
        kind = kind.with_classes(&refs);
        let id = self.insert_node(kind, false);
        {
            let mut a = self.cells.arena.borrow_mut();
            if let Some(n) = a.get_mut(id) {
                for (name, value) in &attr_vals {
                    n.set_attr(name.clone(), value.clone());
                }
            }
        }
        // `input` elements get an (empty) text child so
        // `Pipeline::bind_field` finds one (M6); two-way `value`
        // binding from a hole lands with the macro (M8.2) — see
        // decisions.md M8.1 notes.
        if el.tag == "input" && el.children.is_empty() {
            let mut a = self.cells.arena.borrow_mut();
            let tid = a.create(NodeKind::Text(String::new()), Some(id));
            drop(a);
            self.cells.new_nodes_sink.borrow_mut().push(tid);
        }
        // Two-way `value(expr)` (M8.2): the builder registers the
        // field binding itself (it holds both cells); plumbing a
        // Pipeline handle into generated glue would be fragile.
        if let Some(vi) = el.value_hole {
            let signal = self.holes.values.get(vi).copied();
            let arena_ref = self.cells.arena.borrow();
            let mut inp = self.cells.input.borrow_mut();
            let _ = inp.register_field(&arena_ref, id, signal);
        }
        // --- class effects (cond classes + class hole share one
        // effect: recompute the full dynamic suffix).
        if !cond_holes.is_empty() || class_hole.is_some() {
            let base = classes.clone();
            // `base` already includes the initial cond/class-hole
            // evaluation; the effect recomputes from the static
            // prefix instead (store prefix length).
            let prefix_len = el.classes.len()
                + usize::from(root_parent_class.is_some())
                + usize::from(self.scope_class.is_some());
            let prefix: Vec<String> = base[..prefix_len].to_vec();
            let arena = self.cells.arena.clone();
            let restyle = self.cells.restyle_needed.clone();
            let holes = self.holes.clone();
            let cells = self.cells.clone();
            let _ = Effect::new(move || {
                let mut next = prefix.clone();
                for (name, i) in &cond_holes {
                    if (holes.cond_classes[*i])() {
                        next.push(name.clone());
                    }
                }
                if let Some(ci) = class_hole {
                    next.extend(holes.class_lists[ci]());
                }
                if cells.dispatching.get() {
                    // Deferred: applied post-dispatch by
                    // `apply_pending` (the dispatch holds the
                    // arena borrow — see module docs).
                    let arena2 = arena.clone();
                    let restyle2 = restyle.clone();
                    cells.pending_mounts.borrow_mut().push(Box::new(move || {
                        let refs: Vec<&str> = next.iter().map(String::as_str).collect();
                        let mut a = arena2.borrow_mut();
                        if a.set_classes(id, &refs) {
                            *restyle2.borrow_mut() = true;
                        }
                    }));
                    return;
                }
                let refs: Vec<&str> = next.iter().map(String::as_str).collect();
                let mut a = arena.borrow_mut();
                if a.set_classes(id, &refs) {
                    *restyle.borrow_mut() = true;
                }
            });
        }
        // --- attr-hole effects.
        for (name, i) in attr_holes {
            let hole = self.holes.attrs[i].clone();
            let arena = self.cells.arena.clone();
            let restyle = self.cells.restyle_needed.clone();
            let cells = self.cells.clone();
            let name = name.clone();
            let _ = Effect::new(move || {
                let value = hole();
                if cells.dispatching.get() {
                    // Deferred like the class/text effects (see
                    // mount_text): applied post-dispatch.
                    let arena2 = arena.clone();
                    let restyle2 = restyle.clone();
                    let name2 = name.clone();
                    cells.pending_mounts.borrow_mut().push(Box::new(move || {
                        let mut a = arena2.borrow_mut();
                        if let Some(n) = a.get_mut(id)
                            && n.attr(&name2) != Some(value.as_str())
                        {
                            n.set_attr(name2, value);
                            *restyle2.borrow_mut() = true;
                        }
                    }));
                    return;
                }
                let mut a = arena.borrow_mut();
                if let Some(n) = a.get_mut(id)
                    && n.attr(&name) != Some(value.as_str())
                {
                    n.set_attr(name.clone(), value);
                    *restyle.borrow_mut() = true;
                }
            });
        }
        // --- event wiring (registration stores the Rc; no user
        // closure runs under the input borrow).
        if !el.events.is_empty() {
            let mut inp = self.cells.input.borrow_mut();
            for (name, i) in &el.events {
                let h = self.holes.events[*i].clone();
                match *name {
                    "click" => inp.on_click(id, move |ev| h(ev)),
                    "pointermove" | "pointer_move" => inp.on_pointer_move(id, move |ev| h(ev)),
                    "pointerpress" | "pointer_press" => inp.on_pointer_press(id, move |ev| h(ev)),
                    "pointerrelease" | "pointer_release" => {
                        inp.on_pointer_release(id, move |ev| h(ev))
                    }
                    "keydown" | "key_down" | "key" => inp.on_key(id, move |ev| h(ev)),
                    "input" => inp.on_input(id, move |ev| h(ev)),
                    other => panic!(
                        "mount_element: unknown event kind {other:?} \
                         (the macro validates handler names)"
                    ),
                }
            }
        }
        // --- children under this element (same scope class).
        let mut child_ctx = self.positioned(Some(id), usize::MAX);
        let mut children: Vec<Mounted> = Vec::new();
        for child in &el.children {
            children.push(child_ctx.mount_node(child, None));
        }
        Mounted {
            root: Some(id),
            roots: vec![id],
            scope: None,
            children,
            cells: Some(self.cells.clone()),
            disposed: Rc::new(Cell::new(false)),
            on_dispose: None,
        }
    }

    fn mount_if(&mut self, id: usize) -> Mounted {
        let factory = self.holes.ifs[id].clone();
        let cond = self.holes.if_conds[id].clone();
        let parent = self.parent;
        let at = self.current_index();
        let cells = self.cells.clone();
        let state: Rc<RefCell<IfState>> = Rc::new(RefCell::new(IfState {
            taken: None,
            mounted: None,
            ctx: self.clone(),
        }));
        // Initial mount in a fresh branch scope (effects created
        // by the factory register there via enter/leave). Done
        // before the driver effect exists, with the cond read
        // untracked so an enclosing effect cannot subscribe.
        let taken0 = rs_reactive::untracked(|| cond());
        let m0 = if_mount_branch(&self.clone(), &factory, parent, at, &cells);
        {
            let mut st = state.borrow_mut();
            st.taken = Some(taken0);
            st.mounted = Some(m0);
        }
        let first_root = state
            .borrow()
            .mounted
            .as_ref()
            .and_then(|m| m.roots.first().copied());
        // Driver effect in the PARENT scope (current scope now —
        // the branch scope was left above).
        let dstate = state.clone();
        let dfactory = factory.clone();
        let dcond = cond.clone();
        let dcells = cells.clone();
        let _ = Effect::new(move || {
            let taken = dcond();
            let already = {
                let st = dstate.borrow();
                st.mounted.is_some() && st.taken == Some(taken)
            };
            if already {
                return;
            }
            if dcells.dispatching.get() {
                // Mid-dispatch (handler wrote the cond signal):
                // arena work is deferred to `apply_pending`
                // after the bubble completes. Scope disposal
                // still happens there (immediately at apply).
                let (s2, f2, c2) = (dstate.clone(), dfactory.clone(), dcond.clone());
                dcells.pending_mounts.borrow_mut().push(Box::new(move || {
                    let t = rs_reactive::untracked(|| c2());
                    if_apply(&s2, &f2, t, parent, at);
                }));
                return;
            }
            if_apply(&dstate, &dfactory, taken, parent, at);
        });
        let mut container = Mounted::empty(cells);
        container.root = first_root;
        let hook_state = state.clone();
        container.on_dispose = Some(Box::new(move || {
            let old = hook_state.borrow_mut().mounted.take();
            if let Some(old) = old {
                old.dispose();
            }
        }));
        container
    }

    fn mount_for(&mut self, id: usize) -> Mounted {
        let factory = self.holes.fors[id].clone();
        let mut sub = self.clone();
        factory(&mut sub, self.parent)
    }

    /// Keyed list mount (design §6/D7): `factory` receives each
    /// item; identity across diffs comes from `key_of`. The
    /// macro-generated `HoleSet.fors` factory calls this with
    /// its captured list/key expressions — the diff engine is
    /// runtime code, erased once, not per-component codegen.
    pub fn mount_for_keyed<T, K, F>(
        &mut self,
        list: impl Fn() -> Vec<T> + 'static,
        key_of: impl Fn(&T) -> K + 'static,
        row: F,
    ) -> Mounted
    where
        T: Clone + 'static,
        K: Eq + Hash + Clone + 'static,
        F: Fn(&mut MountCtx, &T) -> Mounted + 'static,
    {
        self.mount_for_impl(list, move |t, _i| key_of(t), Rc::new(|_, _| true), row)
    }

    /// Unkeyed (index) list mount: rows reuse by index; an item
    /// that changed (`PartialEq`) at an index disposes + remounts
    /// that row (the documented index-key caveat — row state at
    /// an index does not follow the item).
    pub fn mount_for_indexed<T, F>(
        &mut self,
        list: impl Fn() -> Vec<T> + 'static,
        row: F,
    ) -> Mounted
    where
        T: Clone + PartialEq + 'static,
        F: Fn(&mut MountCtx, &T) -> Mounted + 'static,
    {
        self.mount_for_impl(list, move |_t, i| i, Rc::new(|a: &T, b: &T| a == b), row)
    }

    fn mount_for_impl<T, K, F>(
        &mut self,
        list: impl Fn() -> Vec<T> + 'static,
        key_of: impl Fn(&T, usize) -> K + 'static,
        reuse: Reuse<T>,
        row: F,
    ) -> Mounted
    where
        T: Clone + 'static,
        K: Eq + Hash + Clone + 'static,
        F: Fn(&mut MountCtx, &T) -> Mounted + 'static,
    {
        let cells = self.cells.clone();
        let list_rc: ListHole<T> = Rc::new(list);
        let key_rc: KeyOf<T, K> = Rc::new(key_of);
        let row_rc: Rc<F> = Rc::new(row);
        let state: Rc<RefCell<ForState<T, K>>> = Rc::new(RefCell::new(ForState {
            rows: Vec::new(),
            ctx: self.clone(),
        }));
        // Driver effect in the parent scope; its immediate first
        // run mounts the initial rows.
        let (st, l2, k2, r2, rw2, cl2) = (
            state.clone(),
            list_rc.clone(),
            key_rc.clone(),
            reuse.clone(),
            row_rc.clone(),
            cells.clone(),
        );
        let _ = Effect::new(move || {
            if cl2.dispatching.get() {
                let (s3, l3, k3, r3, rw3, cl3) = (
                    st.clone(),
                    l2.clone(),
                    k2.clone(),
                    r2.clone(),
                    rw2.clone(),
                    cl2.clone(),
                );
                cl2.pending_mounts.borrow_mut().push(Box::new(move || {
                    let items = rs_reactive::untracked(|| l3());
                    rs_reactive::untracked(|| for_diff_apply(&s3, items, &k3, &r3, &rw3, &cl3));
                }));
                return;
            }
            let items = l2();
            rs_reactive::untracked(|| for_diff_apply(&st, items, &k2, &r2, &rw2, &cl2));
        });
        let mut container = Mounted::empty(cells);
        {
            let st = state.borrow();
            container.root = st
                .rows
                .first()
                .and_then(|r| r.mounted.roots.first().copied());
        }
        let hook_state = state.clone();
        container.on_dispose = Some(Box::new(move || {
            let rows: Vec<ForRow<T, K>> = std::mem::take(&mut hook_state.borrow_mut().rows);
            for row in rows {
                row.mounted.dispose();
            }
        }));
        container
    }

    /// Queue a mount to run after the current dispatch completes
    /// (or immediately when not dispatching). This is the
    /// handler-safe mount path (borrow discipline): a handler
    /// that mounts nodes calls this instead of touching the
    /// arena mid-bubble.
    pub fn queue_mount(&self, f: impl FnOnce(&mut MountCtx) + 'static) {
        if self.cells.dispatching.get() {
            let mut ctx = self.clone();
            self.cells
                .pending_mounts
                .borrow_mut()
                .push(Box::new(move || f(&mut ctx)));
        } else {
            let mut ctx = self.clone();
            f(&mut ctx);
        }
    }
}

struct IfState {
    taken: Option<bool>,
    mounted: Option<Mounted>,
    ctx: MountCtx,
}

struct ForRow<T, K> {
    key: K,
    item: T,
    mounted: Mounted,
}

struct ForState<T, K> {
    rows: Vec<ForRow<T, K>>,
    ctx: MountCtx,
}

/// Mount one `if` branch in a fresh scope; returns a wrapper
/// whose scope is the branch's, with the factory's mount as its
/// single child (so a component root scope inside survives the
/// wrapper's disposal order).
fn if_mount_branch(
    ctx: &MountCtx,
    factory: &FactoryHole,
    parent: Option<NodeId>,
    at: usize,
    cells: &CtxCells,
) -> Mounted {
    let prev = rs_reactive::current_scope_id();
    let mut guard = rs_reactive::scope();
    guard.enter();
    let mut sub = ctx.positioned(parent, at);
    // The factory reads the cond to pick a branch; untracked so
    // the pick never subscribes the factory's caller.
    let inner = rs_reactive::untracked(|| factory(&mut sub, parent));
    guard.leave(prev);
    let mut wrapper = Mounted::empty(cells.clone()).with_scope(guard);
    wrapper.root = inner.root;
    wrapper.roots = inner.roots.clone();
    wrapper.children = vec![inner];
    wrapper
}

/// Apply an `if` driver decision (not dispatching): dispose the
/// old branch (scope immediate; arena deferred by `Mounted`
/// itself if a dispatch is somehow active), mount the new one
/// at the recorded index in a fresh scope.
fn if_apply(
    state: &Rc<RefCell<IfState>>,
    factory: &FactoryHole,
    taken: bool,
    parent: Option<NodeId>,
    at: usize,
) {
    let old = {
        let mut st = state.borrow_mut();
        if st.mounted.is_some() && st.taken == Some(taken) {
            return;
        }
        st.taken = Some(taken);
        st.mounted.take()
    };
    if let Some(old) = old {
        old.dispose();
    }
    let (ctx, cells) = {
        let st = state.borrow();
        (st.ctx.clone(), st.ctx.cells.clone())
    };
    let m = if_mount_branch(&ctx, factory, parent, at, &cells);
    state.borrow_mut().mounted = Some(m);
    cells.structural_sink.set(true);
}

/// Aggregate fragment mounts into one `Mounted` (children own
/// their disposals; roots are the concatenation).
pub fn aggregate(mounteds: Vec<Mounted>, cells: CtxCells) -> Mounted {
    let mut out = Mounted::empty(cells);
    for m in &mounteds {
        out.roots.extend(m.roots.iter().copied());
    }
    out.root = out.roots.first().copied();
    out.children = mounteds;
    out
}

/// Longest increasing subsequence (patience sorting, O(n log n)
/// with reconstruction). Returns per-position flags marking the
/// positions in `seq` that form one LIS — the stable rows a
/// keyed diff never touches.
fn lis_positions(seq: &[usize]) -> Vec<bool> {
    let n = seq.len();
    let mut stable = vec![false; n];
    if n == 0 {
        return stable;
    }
    // tails[k] = index into seq of the smallest possible tail of
    // an increasing subsequence of length k+1.
    let mut tails: Vec<usize> = Vec::new();
    let mut prev: Vec<Option<usize>> = vec![None; n];
    for (i, &x) in seq.iter().enumerate() {
        let pos = tails.partition_point(|&j| seq[j] < x);
        prev[i] = if pos == 0 { None } else { Some(tails[pos - 1]) };
        if pos == tails.len() {
            tails.push(i);
        } else {
            tails[pos] = i;
        }
    }
    let mut cur = tails.last().copied();
    while let Some(i) = cur {
        stable[i] = true;
        cur = prev[i];
    }
    stable
}

/// The keyed-diff engine (design §6): reuse rows by key, dispose
/// removed rows, mount fresh rows, then fix arena order moving
/// only non-LIS matched rows (each counted in `dom_moves`).
/// Runs outside dispatch (the driver defers mid-dispatch).
fn for_diff_apply<T, K, F>(
    state: &Rc<RefCell<ForState<T, K>>>,
    items: Vec<T>,
    key_of: &KeyOf<T, K>,
    reuse: &Reuse<T>,
    row: &Rc<F>,
    cells: &CtxCells,
) where
    T: Clone + 'static,
    K: Eq + Hash + Clone + 'static,
    F: Fn(&mut MountCtx, &T) -> Mounted + 'static,
{
    // Keys first (user closure, no state borrow held).
    let keys: Vec<K> = items
        .iter()
        .enumerate()
        .map(|(i, t)| key_of(t, i))
        .collect();
    if cfg!(debug_assertions) {
        let mut seen: std::collections::HashSet<&K> = std::collections::HashSet::new();
        for k in &keys {
            if !seen.insert(k) {
                eprintln!(
                    "RuSS warning: duplicate key in `for` list; \
                     later duplicates mount fresh rows (no panic)"
                );
                break;
            }
        }
    }
    let base_ctx = state.borrow().ctx.clone();
    let parent = base_ctx.parent;
    let old_rows: Vec<Option<ForRow<T, K>>> = {
        let mut st = state.borrow_mut();
        std::mem::take(&mut st.rows)
            .into_iter()
            .map(Some)
            .collect::<Vec<_>>()
    };
    // Plan: dest[ni] = Some(old index) for reuse, None for fresh.
    let mut used = vec![false; old_rows.len()];
    let mut dest: Vec<Option<usize>> = vec![None; items.len()];
    for (ni, item) in items.iter().enumerate() {
        for (oi, old) in old_rows.iter().enumerate() {
            if used[oi] {
                continue;
            }
            let Some(old) = old else { continue };
            if old.key == keys[ni] && reuse(&old.item, item) {
                dest[ni] = Some(oi);
                used[oi] = true;
                break;
            }
        }
    }
    // Dispose removed rows (no state borrow held; scope disposal
    // immediate, arena removal deferred only if dispatching —
    // the driver guarantees we are not).
    let mut removed: Vec<Mounted> = Vec::new();
    let mut old_rows = old_rows;
    for (oi, slot) in old_rows.iter_mut().enumerate() {
        if !used[oi]
            && let Some(row) = slot.take()
        {
            removed.push(row.mounted);
        }
    }
    for m in removed {
        m.dispose();
    }
    // LIS over matched old indices, in new order.
    let seq: Vec<usize> = dest.iter().filter_map(|d| *d).collect();
    let stable_flags = lis_positions(&seq);
    let mut stable_by_new: std::collections::HashMap<usize, bool> =
        std::collections::HashMap::new();
    let mut si = 0usize;
    for (ni, d) in dest.iter().enumerate() {
        if d.is_some() {
            stable_by_new.insert(ni, stable_flags[si]);
            si += 1;
        }
    }
    // Build the new row list.
    let mut new_rows: Vec<ForRow<T, K>> = Vec::with_capacity(items.len());
    for (ni, item) in items.iter().enumerate() {
        match dest[ni] {
            Some(oi) => {
                let mut old = old_rows[oi].take().expect("planned reuse");
                old.item = item.clone();
                new_rows.push(old);
            }
            None => {
                let mounted = mount_row_scope(&base_ctx, row, item);
                new_rows.push(ForRow {
                    key: keys[ni].clone(),
                    item: item.clone(),
                    mounted,
                });
            }
        }
    }
    // Arena order fix: stable matched roots never move; every
    // other root is reparented into its slot left-to-right
    // (fresh mounts were appended, so their reparent is an
    // insertion, not counted as a DOM move).
    if let Some(p) = parent {
        let mut mirror: Vec<NodeId> = {
            let a = cells.arena.borrow();
            a.get(p).map_or_else(Vec::new, |n| n.children.clone())
        };
        // Block start = first of our roots currently present.
        let mut cursor = mirror.len();
        'scan: for cand in &mirror {
            if new_rows.iter().any(|r| r.mounted.roots.contains(cand)) {
                cursor = mirror
                    .iter()
                    .position(|x| x == cand)
                    .unwrap_or(mirror.len());
                break 'scan;
            }
        }
        let mut any_move = false;
        {
            let mut a = cells.arena.borrow_mut();
            for (ni, row) in new_rows.iter().enumerate() {
                let stable = dest[ni].is_some() && stable_by_new.get(&ni).copied().unwrap_or(false);
                for root in &row.mounted.roots {
                    let Some(cur) = mirror.iter().position(|x| x == root) else {
                        continue;
                    };
                    if stable {
                        cursor = cur + 1;
                        continue;
                    }
                    if cur == cursor {
                        cursor += 1;
                        continue;
                    }
                    mirror.remove(cur);
                    mirror.insert(cursor, *root);
                    a.reparent(*root, p, cursor);
                    if dest[ni].is_some() {
                        cells.dom_moves.set(cells.dom_moves.get() + 1);
                    }
                    any_move = true;
                    cursor += 1;
                }
            }
        }
        if any_move {
            cells.structural_sink.set(true);
        }
    }
    state.borrow_mut().rows = new_rows;
}

/// Mount one row in its own scope (wrapper pattern, as `if`).
fn mount_row_scope<T, F>(ctx: &MountCtx, row: &Rc<F>, item: &T) -> Mounted
where
    F: Fn(&mut MountCtx, &T) -> Mounted + 'static,
{
    let prev = rs_reactive::current_scope_id();
    let mut guard = rs_reactive::scope();
    guard.enter();
    let mut sub = ctx.clone();
    sub.at = usize::MAX; // fresh rows append; the diff repositions
    // Untracked: the for-driver effect (which calls the diff
    // that mounts this row) must subscribe only to the LIST
    // signal, never to signals the row's holes read at mount.
    let inner = rs_reactive::untracked(|| row(&mut sub, item));
    guard.leave(prev);
    let mut wrapper = Mounted::empty(ctx.cells.clone()).with_scope(guard);
    wrapper.root = inner.root;
    wrapper.roots = inner.roots.clone();
    wrapper.children = vec![inner];
    wrapper
}
