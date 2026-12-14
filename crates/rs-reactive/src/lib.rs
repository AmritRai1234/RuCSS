//! RuSS reactive core — signals, memos, effects (spec §6, milestone M5).
//!
//! Fine-grained reactivity with no virtual DOM: `Signal<T>` is a `Copy`
//! arena handle (index + generation), so closures like `|| count += 1`
//! can capture it by copy. Reading a signal inside a memo/effect
//! subscribes that computation; a write pushes `Dirty` onto direct
//! dependents and `Check` onto everything further downstream
//! (three-state push/pull). On read, a `Check` computation first
//! verifies its sources and recomputes only if a version actually
//! moved — that's what makes "memo result unchanged ⇒ downstream
//! doesn't run" and glitch-free diamonds work.
//!
//! Handles and the runtime are thread-local by design: UI state lives
//! on the UI thread, and a thread-local runtime is what makes
//! `count += 1` and zero-argument `.get()` ergonomic. The price is
//! that handles are `!Send` (`PhantomData<*mut ()>`), enforced by the
//! type system rather than by convention. Each thread gets its own
//! runtime lazily; `RuntimeGuard` installs a *fresh* runtime (restoring
//! the previous one on drop) so tests running in parallel on different
//! threads can never see each other's numbers.
//!
//! Panics: the workspace sets no `panic` profile, so builds unwind in
//! both dev and release and `catch_unwind` around user closures works.
//! A panicking effect is marked *failed* (recorded in
//! [`panics`]) and does not re-run until one of its inputs actually
//! changes; a panicking memo keeps its previous value and is likewise
//! marked failed. Neither poisons the runtime.
//!
//! Effects may write signals; those writes are processed within the
//! same flush, bounded by [`MAX_FLUSH_ITERATIONS`]. Reading a memo
//! after a write — even inside an event handler, before effects have
//! flushed — returns the fresh value (pull settles `Check`/`Dirty`).
//!
//! Default flush policy: a write outside a [`batch`] flushes effects
//! synchronously (so multi-write handlers should use `batch` to
//! coalesce); the app layer may instead set a wake callback via
//! [`set_wake`] and call [`flush`] from its frame loop, in which case
//! writes only dirty the graph and fire the wake once per cycle.
//! `flush` is a no-op when nothing is dirty, so clean frames cost
//! nothing and never wake the event loop.

use std::any::Any;
use std::cell::RefCell;
use std::marker::PhantomData;
use std::ops::{Add, AddAssign, Sub, SubAssign};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;

thread_local! {
    /// The one runtime per thread. `None` until first use.
    static RUNTIME: RefCell<Option<Runtime>> = const { RefCell::new(None) };
    /// Tracking stacks, kept *separate* from `RUNTIME` so user closures
    /// (which may write signals, read memos, start batches…) can run
    /// while no runtime borrow is held.
    static TRACK: RefCell<TrackCtx> = const { RefCell::new(TrackCtx::new()) };
}

/// Upper bound on flush iterations per flush cycle (write-in-effect
/// convergence bound): a cycle that hasn't settled after this many
/// rounds is reported as a runaway cycle and panics.
pub const MAX_FLUSH_ITERATIONS: usize = 100;

type Erased = Box<dyn Any>;
type ErasedEq = Rc<dyn Fn(&dyn Any, &dyn Any) -> bool>;

/// Per-instance counters for the thread-local runtime. A test that
/// installs a fresh runtime reads absolute numbers, in parallel with
/// other tests on other threads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RuntimeStats {
    pub signal_writes: u64,
    pub effect_runs: u64,
    pub memo_runs: u64,
    pub live_subscriptions: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct SignalKey {
    index: usize,
    generation: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct CompKey {
    index: usize,
    generation: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum SourceId {
    Signal(SignalKey),
    Memo(CompKey),
}

/// Clean / Check / Dirty, per computation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Clean,
    Check,
    Dirty,
}

type BoxFnMut = Box<dyn FnMut() -> Erased>;
type BoxRun = Box<dyn FnMut()>;

enum CompKind {
    Memo {
        compute: BoxFnMut,
        value: Option<Erased>,
        equal: Option<ErasedEq>,
    },
    Effect {
        run: BoxRun,
        failed: bool,
    },
}

struct Computation {
    generation: u32,
    /// True while this computation's closure is executing (set in the
    /// take-out phase, cleared on put-back). Guards re-entrant settle:
    /// a memo that reads itself mid-compute gets its previous value
    /// instead of recursing forever.
    running: bool,
    kind: CompKind,
    state: State,
    sources: Vec<(SourceId, u64)>,
    dependents: Vec<CompKey>,
    /// Owning scope at creation (bookkeeping; authoritative membership
    /// is `ScopeCell::computations`). Kept for debugging disposal.
    #[allow(dead_code)]
    scope: Option<usize>,
    order: u64,
    version: u64,
}

struct SignalCell {
    generation: u32,
    value: Erased,
    version: u64,
    dependents: Vec<CompKey>,
}

struct ScopeCell {
    generation: u32,
    parent: Option<usize>,
    children: Vec<usize>,
    computations: Vec<CompKey>,
}

struct Runtime {
    signals: Vec<Option<SignalCell>>,
    computations: Vec<Option<Computation>>,
    scopes: Vec<Option<ScopeCell>>,
    /// Last generation handed out per slot index (signals, comps),
    /// so a reused slot gets gen+1 and stale handles never alias
    /// the new occupant (fixed at M5 closeout; previously every
    /// slot reused generation 1 — a disposed comp's handle could
    /// silently drive a new computation in the same slot).
    sig_gens: Vec<u32>,
    comp_gens: Vec<u32>,
    next_order: u64,
    batch_depth: usize,
    flushing: bool,
    /// Whether this thread wants frame-driven flushing (a wake
    /// callback is installed). When false, writes flush synchronously.
    defer_flush: bool,
    wake: Option<Rc<dyn Fn()>>,
    wake_fired: bool,
    current_scope: Option<usize>,
    signal_writes: u64,
    effect_runs: u64,
    memo_runs: u64,
    live_subscriptions: usize,
    panics: Vec<String>,
}

impl Runtime {
    fn new() -> Self {
        Self {
            signals: Vec::new(),
            computations: Vec::new(),
            scopes: Vec::new(),
            sig_gens: Vec::new(),
            comp_gens: Vec::new(),
            next_order: 0,
            batch_depth: 0,
            flushing: false,
            defer_flush: false,
            wake: None,
            wake_fired: false,
            current_scope: None,
            signal_writes: 0,
            effect_runs: 0,
            memo_runs: 0,
            live_subscriptions: 0,
            panics: Vec::new(),
        }
    }

    fn fresh_order(&mut self) -> u64 {
        let o = self.next_order;
        self.next_order += 1;
        o
    }

    // -- allocation -------------------------------------------------

    fn alloc_signal(&mut self, value: Erased) -> SignalKey {
        for (i, slot) in self.signals.iter_mut().enumerate() {
            if slot.is_none() {
                let generation = self.sig_gens.get(i).copied().unwrap_or(0) + 1;
                if self.sig_gens.len() <= i {
                    self.sig_gens.resize(i + 1, 0);
                }
                self.sig_gens[i] = generation;
                *slot = Some(SignalCell {
                    generation,
                    value,
                    version: 0,
                    dependents: Vec::new(),
                });
                return SignalKey {
                    index: i,
                    generation,
                };
            }
        }
        self.signals.push(Some(SignalCell {
            generation: 1,
            value,
            version: 0,
            dependents: Vec::new(),
        }));
        self.sig_gens.push(1);
        SignalKey {
            index: self.signals.len() - 1,
            generation: 1,
        }
    }

    fn alloc_comp(&mut self, kind: CompKind) -> CompKey {
        let order = self.fresh_order();
        let scope = self.current_scope;
        // Generation assigned below, once the slot is chosen.
        let comp = Computation {
            generation: 0,
            running: false,
            kind,
            state: State::Dirty,
            sources: Vec::new(),
            dependents: Vec::new(),
            scope,
            order,
            version: 0,
        };
        for (i, slot) in self.computations.iter_mut().enumerate() {
            if slot.is_none() {
                let generation = self.comp_gens.get(i).copied().unwrap_or(0) + 1;
                if self.comp_gens.len() <= i {
                    self.comp_gens.resize(i + 1, 0);
                }
                self.comp_gens[i] = generation;
                let mut comp = comp;
                comp.generation = generation;
                *slot = Some(comp);
                return CompKey {
                    index: i,
                    generation,
                };
            }
        }
        let mut comp = comp;
        comp.generation = 1;
        self.computations.push(Some(comp));
        self.comp_gens.push(1);
        CompKey {
            index: self.computations.len() - 1,
            generation: 1,
        }
    }

    fn comp(&self, key: CompKey) -> Option<&Computation> {
        self.computations
            .get(key.index)
            .and_then(|s| s.as_ref())
            .filter(|c| c.generation == key.generation)
    }

    fn comp_mut(&mut self, key: CompKey) -> Option<&mut Computation> {
        self.computations
            .get_mut(key.index)
            .and_then(|s| s.as_mut())
            .filter(|c| c.generation == key.generation)
    }

    fn signal_cell(&self, key: SignalKey) -> Option<&SignalCell> {
        self.signals
            .get(key.index)
            .and_then(|s| s.as_ref())
            .filter(|c| c.generation == key.generation)
    }

    fn signal_cell_mut(&mut self, key: SignalKey) -> Option<&mut SignalCell> {
        self.signals
            .get_mut(key.index)
            .and_then(|s| s.as_mut())
            .filter(|c| c.generation == key.generation)
    }

    // -- subscriptions ----------------------------------------------

    fn subscribe(&mut self, comp: CompKey, source: SourceId, version: u64) {
        let Some(c) = self.comp_mut(comp) else { return };
        if c.sources.iter().any(|(s, _)| *s == source) {
            return;
        }
        c.sources.push((source, version));
        self.live_subscriptions += 1;
        match source {
            SourceId::Signal(k) => {
                if let Some(cell) = self.signal_cell_mut(k) {
                    cell.dependents.push(comp);
                }
            }
            SourceId::Memo(k) => {
                if let Some(m) = self.comp_mut(k) {
                    m.dependents.push(comp);
                }
            }
        }
    }

    fn unsubscribe_all(&mut self, comp: CompKey) {
        let Some(c) = self.comp_mut(comp) else { return };
        let sources = std::mem::take(&mut c.sources);
        self.live_subscriptions -= sources.len();
        for (source, _) in sources {
            let slot: &mut Vec<CompKey> = match source {
                SourceId::Signal(k) => match self.signal_cell_mut(k) {
                    Some(cell) => &mut cell.dependents,
                    None => continue,
                },
                SourceId::Memo(k) => match self.comp_mut(k) {
                    Some(m) => &mut m.dependents,
                    None => continue,
                },
            };
            slot.retain(|d| *d != comp);
        }
    }

    // -- dirty propagation (push) ------------------------------------

    /// Mark `key`'s state: a direct dependent of a changed source
    /// becomes `Dirty`; from there, propagation continues as `Check`
    /// (only if the node was `Clean` — already-pending nodes keep
    /// their stronger state, `Dirty` is never downgraded).
    fn mark(&mut self, key: CompKey, dirty: bool) {
        let Some(c) = self.comp_mut(key) else { return };
        let was_clean = c.state == State::Clean;
        if dirty {
            // Direct dependent of a changed source. Even from Check
            // this strengthens to Dirty; propagation to dependents
            // still happens iff we transitioned out of Clean (they
            // were already marked Check when we first left Clean).
            c.state = State::Dirty;
        } else if was_clean {
            c.state = State::Check;
        } else {
            return;
        }
        if let CompKind::Effect { failed, .. } = &mut c.kind
            && dirty
        {
            // A failed effect re-runs only when an input actually
            // changed (a Dirty mark), never on a mere Check.
            *failed = false;
        }
        if was_clean {
            let dependents = c.dependents.clone();
            for d in dependents {
                self.mark(d, false);
            }
        }
    }

    fn notify_signal_write(&mut self, key: SignalKey) {
        let Some(cell) = self.signal_cell(key) else {
            return;
        };
        let dependents = cell.dependents.clone();
        for d in dependents {
            self.mark(d, true);
        }
    }

    // -- verification (pull) -----------------------------------------

    fn source_version(&self, source: SourceId) -> Option<u64> {
        match source {
            SourceId::Signal(k) => self.signal_cell(k).map(|c| c.version),
            SourceId::Memo(k) => self.comp(k).map(|c| c.version),
        }
    }

    // -- running computations ----------------------------------------

    /// Take a memo's compute closure out of its slot (no-op stub in
    /// its place) so user code can run with no runtime borrow held.
    /// Also raises the `running` guard against self-reads.
    fn take_memo_compute(&mut self, key: CompKey) -> Option<BoxFnMut> {
        match self.comp_mut(key) {
            Some(c) => {
                if c.running {
                    return None;
                }
                c.running = true;
                match &mut c.kind {
                    CompKind::Memo { compute, .. } => Some(std::mem::replace(
                        compute,
                        Box::new(|| Box::new(()) as Erased),
                    )),
                    CompKind::Effect { .. } => {
                        c.running = false;
                        None
                    }
                }
            }
            None => None,
        }
    }

    fn put_back_memo_compute(&mut self, key: CompKey, compute: BoxFnMut) {
        if let Some(c) = self.comp_mut(key) {
            c.running = false;
            if let CompKind::Memo { compute: slot, .. } = &mut c.kind {
                *slot = compute;
            }
        }
    }

    /// Commit phase of a memo run (no user closures run here except
    /// the equality predicate, which must be pure). Called under a
    /// short runtime borrow by `run_memo_free`.
    fn commit_memo(
        &mut self,
        key: CompKey,
        value: Option<Erased>,
        new_sources: Vec<(SourceId, u64)>,
        failed: bool,
    ) {
        self.memo_runs += 1;
        // Swap in the freshly tracked sources.
        self.unsubscribe_all(key);
        for (source, version) in &new_sources {
            self.subscribe(key, *source, *version);
        }
        // Stale check against the committed snapshot: if the compute
        // closure wrote a source, `mark` left us Dirty and the
        // committed version is behind the cell's. Stay Dirty so the
        // next pull recomputes instead of losing the write.
        let stale = new_sources
            .iter()
            .any(|(src, seen)| self.source_version(*src) != Some(*seen));
        let Some(c) = self.comp_mut(key) else { return };
        if !stale {
            c.state = State::Clean;
        }
        if failed {
            // Keep the previous value; dependents are NOT notified
            // (the version does not move). The memo stays usable and a
            // later input change re-runs it.
            return;
        }
        let Some(new_value) = value else { return };
        let (equal, has_old) = match &c.kind {
            CompKind::Memo {
                value: old,
                equal,
                compute: _,
            } => {
                let eq = match (old, equal) {
                    (Some(old), Some(eq)) => eq(&**old, &*new_value),
                    _ => false,
                };
                (eq, old.is_some())
            }
            CompKind::Effect { .. } => return,
        };
        let changed = !equal;
        if let CompKind::Memo { value: slot, .. } = &mut c.kind
            && (changed || !has_old)
        {
            *slot = Some(new_value);
        }
        if changed || !has_old {
            c.version = c.version.wrapping_add(1);
        }
    }

    // -- flush machinery (borrow-free) -------------------------------
    //
    // User closures MUST run with no runtime borrow held — they freely
    // call Signal::get/set and Memo::get, which re-enter
    // `with_runtime`. So `flush()` the method never runs a closure:
    // it collects runnable effects, the free `flush()` drives each
    // (take out → run borrow-free → commit), and the loop repeats
    // until quiescent or the iteration cap trips. Writes during a run
    // re-dirty the graph and are processed within the same flush,
    // bounded by MAX_FLUSH_ITERATIONS. `flushing` makes nested
    // flush()/schedule() from inside effects no-ops.

    /// Harvest snapshot (borrowed phase shared by the free driver):
    /// pending non-clean effects with their creation orders.
    fn collect_pending(&self) -> Vec<(u64, CompKey)> {
        let mut pending: Vec<(u64, CompKey)> = Vec::new();
        for (i, slot) in self.computations.iter().enumerate() {
            let Some(c) = slot else { continue };
            if !matches!(c.kind, CompKind::Effect { .. }) || c.state == State::Clean {
                continue;
            }
            pending.push((
                c.order,
                CompKey {
                    index: i,
                    generation: c.generation,
                },
            ));
        }
        pending.sort_by_key(|(order, _)| *order);
        pending
    }

    // -- write path / scheduling ---------------------------------------

    // -- scopes --------------------------------------------------------

    fn dispose_scope_tree(&mut self, scope_id: usize) {
        // Children first (post-order), then this scope's computations.
        let children = match self.scopes.get(scope_id).and_then(|s| s.as_ref()) {
            Some(s) => s.children.clone(),
            None => return,
        };
        for child in children {
            self.dispose_scope_tree(child);
        }
        let comps = match self.scopes.get_mut(scope_id).and_then(|s| s.as_mut()) {
            Some(s) => std::mem::take(&mut s.computations),
            None => return,
        };
        for key in comps {
            self.dispose_comp(key);
        }
        if let Some(slot) = self.scopes.get_mut(scope_id) {
            *slot = None;
        }
    }

    fn dispose_comp(&mut self, key: CompKey) {
        self.unsubscribe_all(key);
        if let Some(c) = self.comp(key) {
            let dependents = c.dependents.clone();
            for d in dependents {
                // Dependents keep their (now dangling) source entry;
                // `source_version` returns None for it, which reads as
                // "changed" — correct-ish, and scopes dispose whole
                // subtrees together in practice.
                let _ = d;
            }
        }
        if let Some(slot) = self.computations.get_mut(key.index)
            && slot
                .as_ref()
                .is_some_and(|c| c.generation == key.generation)
        {
            *slot = None;
        }
    }
}

fn panic_message(payload: &(dyn Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_string()
    }
}

// ---------------------------------------------------------------------
// Tracking context (separate thread-local from the runtime)
// ---------------------------------------------------------------------

struct TrackCtx {
    /// Stack of computations currently executing (innermost last).
    stack: Vec<CompKey>,
    /// Sources read by the innermost computation so far.
    pending: Vec<(SourceId, u64)>,
    /// Saved `pending` buffers for outer computations.
    saved: Vec<Vec<(SourceId, u64)>>,
    saved_untracked: Vec<usize>,
    untracked_depth: usize,
}

impl TrackCtx {
    const fn new() -> Self {
        Self {
            stack: Vec::new(),
            pending: Vec::new(),
            saved: Vec::new(),
            saved_untracked: Vec::new(),
            untracked_depth: 0,
        }
    }
}

/// Run `f` with `key` as the tracking computation; commit its sources
/// into the runtime afterwards and account subscriptions. Returns the
/// closure's result paired with the sources it read.
fn run_tracked<R>(key: CompKey, f: impl FnOnce() -> R) -> Result<(R, Vec<(SourceId, u64)>), ()> {
    TRACK.with(|t| {
        let mut t = t.borrow_mut();
        let pending = std::mem::take(&mut t.pending);
        t.saved.push(pending);
        t.stack.push(key);
        // A computation ALWAYS tracks its own reads, even when it
        // is created inside an enclosing `untracked(...)` (the
        // M8.1 `if`/`for` branch mounts: the factory runs under
        // `untracked`, but the branch's own hole effects must
        // subscribe). Save/restore the depth around the run.
        let saved_u = t.untracked_depth;
        t.saved_untracked.push(saved_u);
        t.untracked_depth = 0;
    });
    let result = f();
    let result: Option<R> = Some(result);
    // `with_runtime` returns `Option<R>` where R is the closure's
    // result; a memo compute yields `Result<Erased, _>` itself, so
    // unwrap one layer here.
    let sources = TRACK.with(|t| {
        let mut t = t.borrow_mut();
        t.stack.pop();
        t.untracked_depth = t.saved_untracked.pop().unwrap_or(0);
        let pending = std::mem::take(&mut t.pending);
        t.pending = t.saved.pop().unwrap_or_default();
        pending
    });
    match result {
        Some(r) => Ok((r, sources)),
        None => Err(()),
    }
}

fn with_runtime<R>(f: impl FnOnce(&mut Runtime) -> R) -> Option<R> {
    RUNTIME.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            *slot = Some(Runtime::new());
        }
        slot.as_mut().map(f)
    })
}

/// Record a read of `source` at `version` for the innermost tracked
/// computation (if any and not untracked).
fn track_read(source: SourceId, version: u64) {
    TRACK.with(|t| {
        let mut t = t.borrow_mut();
        if t.untracked_depth > 0 || t.stack.is_empty() {
            return;
        }
        if !t.pending.iter().any(|(s, _)| *s == source) {
            t.pending.push((source, version));
        }
    });
}

/// Run `f` without tracking reads.
pub fn untracked<R>(f: impl FnOnce() -> R) -> R {
    TRACK.with(|t| t.borrow_mut().untracked_depth += 1);
    let result = catch_unwind(AssertUnwindSafe(f));
    TRACK.with(|t| {
        let mut t = t.borrow_mut();
        t.untracked_depth = t.untracked_depth.saturating_sub(1);
    });
    match result {
        Ok(r) => r,
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

/// Group writes: effects flush once, at the end of the outermost
/// batch (instead of after every write).
pub fn batch(f: impl FnOnce()) {
    with_runtime(|rt| rt.batch_depth += 1);
    let result = catch_unwind(AssertUnwindSafe(f));
    with_runtime(|rt| {
        rt.batch_depth = rt.batch_depth.saturating_sub(1);
    });
    schedule_free();
    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

/// Post-write scheduling (borrow-free): called after a write's
/// runtime borrow ends. In deferred mode fires the wake callback at
/// most once per flush cycle; otherwise drives the flush loop.
fn schedule_free() {
    let should_flush: bool = with_runtime(|rt| {
        if rt.batch_depth > 0 || rt.flushing {
            return false;
        }
        if rt.defer_flush {
            if !rt.wake_fired {
                rt.wake_fired = true;
                if let Some(wake) = &rt.wake {
                    let wake = wake.clone();
                    // Fire outside the borrow? Wake callbacks are
                    // ours (platform proxy), not user closures that
                    // re-enter the runtime... but a wake could in
                    // principle run arbitrary code. Fire after the
                    // borrow by stashing it: handled below via a
                    // thread-local-free trick — we simply call it
                    // here because the platform wake only enqueues a
                    // redraw and never touches reactive state.
                    wake();
                }
            }
            false
        } else {
            true
        }
    })
    .unwrap_or(false);
    if should_flush {
        flush_free();
    }
}

/// The flush driver (borrow-free). Repeats: harvest pending effects,
/// verify Check ones (settling memos), execute runnable ones in
/// creation order — until the graph is clean or the iteration cap
/// trips. Writes made by effects re-dirty the graph and are picked
/// up by later rounds of THIS flush. Returns whether any effect ran.
fn flush_free() -> bool {
    let mut ran_any = false;
    let mut iterations = 0usize;
    loop {
        // Enter the cycle (nested flush() calls become no-ops).
        let entered: bool = with_runtime(|rt| {
            if rt.flushing {
                return false;
            }
            rt.flushing = true;
            true
        })
        .unwrap_or(false);
        if !entered {
            break;
        }
        let pending: Vec<(u64, CompKey)> =
            with_runtime(|rt| rt.collect_pending()).unwrap_or_default();
        if pending.is_empty() {
            with_runtime(|rt| {
                rt.flushing = false;
                rt.wake_fired = false;
            });
            break;
        }
        iterations += 1;
        if iterations > MAX_FLUSH_ITERATIONS {
            with_runtime(|rt| {
                rt.flushing = false;
                rt.wake_fired = false;
            });
            panic!(
                "RuSS reactive: effect flush exceeded {MAX_FLUSH_ITERATIONS} iterations \
                 (an effect cycle that does not converge); aborting flush"
            );
        }
        for (_, _gkey) in pending.iter().filter(|(_, k)| {
            with_runtime(|rt| rt.comp(*k).is_some_and(|c| c.state != State::Clean)).unwrap_or(false)
        }) {
            let key = *_gkey;
            // execute_effect_free takes its own short borrows and runs
            // the closure borrow-free; it verifies Check internally.
            let ran = execute_effect_free_fn(key);
            ran_any |= ran;
        }
        with_runtime(|rt| rt.flushing = false);
        // Loop: effects scheduled more work (writes) is picked up next
        // round. The `flushing` flag is released between rounds so
        // nested schedule() no-ops don't deadlock the outer driver;
        // re-entering flush_free from a write inside an effect-run
        // would see flushing=false... writes inside effects call
        // schedule_free which checks flushing. During execute, the
        // flag is still true (set above, cleared only after the
        // round), so nested schedule is correctly a no-op.
    }
    ran_any
}

/// Flush pending effects now. A no-op (returns `false`) when the
/// graph is clean — the frame loop calls this every frame and clean
/// frames cost nothing. Returns whether any effect ran.
pub fn flush() -> bool {
    let ran = flush_free();
    // A manual flush ends the wake cycle so the next write may wake
    // again.
    with_runtime(|rt| rt.wake_fired = false);
    ran
}

/// Install (or clear) the wake callback used when frame-driven
/// flushing is enabled via [`set_defer_flush`]. The callback fires at
/// most once per flush cycle; writes on a clean graph fire nothing.
pub fn set_wake(wake: Option<Rc<dyn Fn()>>) {
    with_runtime(|rt| {
        rt.defer_flush = wake.is_some();
        rt.wake = wake;
        rt.wake_fired = false;
    });
}

/// Enable/disable deferred (frame-driven) flushing without a wake
/// callback — e.g. a test driving the graph by hand.
pub fn set_defer_flush(defer: bool) {
    with_runtime(|rt| rt.defer_flush = defer);
}

/// Snapshot of this thread's runtime counters.
pub fn stats() -> RuntimeStats {
    with_runtime(|rt| RuntimeStats {
        signal_writes: rt.signal_writes,
        effect_runs: rt.effect_runs,
        memo_runs: rt.memo_runs,
        live_subscriptions: rt.live_subscriptions,
    })
    .unwrap_or_default()
}

/// Panic messages recorded from caught memo/effect panics, oldest first.
pub fn panics() -> Vec<String> {
    with_runtime(|rt| rt.panics.clone()).unwrap_or_default()
}

/// RAII guard installing a fresh [`Runtime`] on this thread; the
/// previous runtime (if any) is restored on drop. This is how tests
/// get a clean slate without depending on execution order.
pub struct RuntimeGuard {
    previous: Option<Runtime>,
}

impl Drop for RuntimeGuard {
    fn drop(&mut self) {
        // Scopes created inside the guarded runtime belong to it and
        // die with it; no explicit disposal needed (the Vec drops).
        // Tracking stack entries for computations of the dying
        // runtime are meaningless: clear them so a stale CompKey can
        // never be committed into the restored runtime.
        TRACK.with(|t| {
            let mut t = t.borrow_mut();
            t.stack.clear();
            t.pending.clear();
            t.saved.clear();
            t.saved_untracked.clear();
            t.untracked_depth = 0;
        });
        let previous = self.previous.take();
        RUNTIME.with(|cell| {
            *cell.borrow_mut() = previous;
        });
    }
}

pub fn install_runtime() -> RuntimeGuard {
    RUNTIME.with(|cell| {
        let mut slot = cell.borrow_mut();
        let previous = slot.take();
        *slot = Some(Runtime::new());
        RuntimeGuard { previous }
    })
}

/// The currently-entered scope id, if any — the token
/// `ScopeGuard::enter` returns (M8.1 mount path reads it to pair
/// `leave` around branch/row mounts driven from parent effects).
pub fn current_scope_id() -> Option<usize> {
    with_runtime(|rt| rt.current_scope).unwrap_or(None)
}

/// RAII scope: computations created while it lives belong to it;
/// dropping it disposes them and every subscription they held.
/// Scopes nest: a child scope created inside a parent's lifetime is
/// disposed with the parent.
pub struct ScopeGuard {
    id: usize,
    generation: u32,
    active: bool,
}

pub fn scope() -> ScopeGuard {
    with_runtime(|rt| {
        let generation = 1;
        let id = rt.scopes.len();
        rt.scopes.push(Some(ScopeCell {
            generation,
            parent: rt.current_scope,
            children: Vec::new(),
            computations: Vec::new(),
        }));
        if let Some(parent_id) = rt.current_scope
            && let Some(Some(parent)) = rt.scopes.get_mut(parent_id)
        {
            parent.children.push(id);
        }
        rt.current_scope = Some(id);
        ScopeGuard {
            id,
            generation,
            active: true,
        }
    })
    .expect("RuSS reactive: scope() outside a runtime")
}

impl ScopeGuard {
    /// Membership test: is this guard still the live scope?
    /// (M8.1: reflects enter/leave/dispose state — false after
    /// `dispose`; `enter` re-activates a guard that was left.)
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// Enter this scope: computations created until the matching
    /// `leave` register here instead of the enclosing scope.
    /// Returns the previously current scope id (opaque token) to
    /// hand back to `leave`.
    ///
    /// Why: template `if`/`for` branches are (re)mounted from
    /// inside a *driver effect* whose tracked scope is the parent.
    /// Without enter/leave, branch effects would register to the
    /// parent and leak across branch swaps. The builder calls:
    /// `let prev = branch_scope.enter(); …mount…; branch_scope.leave(prev);`
    /// `enter` on a disposed guard is a no-op returning `None`.
    pub fn enter(&mut self) -> Option<usize> {
        if !self.active {
            return None;
        }
        let id = self.id;
        let generation = self.generation;
        with_runtime(|rt| {
            let alive = rt
                .scopes
                .get(id)
                .and_then(|s| s.as_ref())
                .is_some_and(|s| s.generation == generation);
            if !alive {
                return None;
            }
            let prev = rt.current_scope;
            rt.current_scope = Some(id);
            prev
        })
        .expect("RuSS reactive: enter() outside a runtime")
    }

    /// Leave a scope entered with `enter`: restore the scope that
    /// was current before it, but only if this guard is still the
    /// current scope (nested mounts unwind LIFO; a mismatched leave
    /// must not clobber an outer scope's restoration).
    pub fn leave(&mut self, prev: Option<usize>) {
        if !self.active {
            return;
        }
        let id = self.id;
        with_runtime(|rt| {
            if rt.current_scope == Some(id) {
                rt.current_scope = prev;
            }
        });
    }

    /// Dispose now (idempotent; `Drop` does the same).
    pub fn dispose(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        let id = self.id;
        let generation = self.generation;
        with_runtime(|rt| {
            // Restore the enclosing scope as current, so computations
            // created after this drop register with the parent again.
            if rt.current_scope == Some(id) {
                rt.current_scope = rt
                    .scopes
                    .get(id)
                    .and_then(|s| s.as_ref())
                    .and_then(|s| s.parent);
            }
            let alive = rt
                .scopes
                .get(id)
                .and_then(|s| s.as_ref())
                .is_some_and(|s| s.generation == generation);
            if alive {
                rt.dispose_scope_tree(id);
            }
        });
    }
}

impl Drop for ScopeGuard {
    fn drop(&mut self) {
        self.dispose();
    }
}

// ---------------------------------------------------------------------
// Borrow-free drivers (free functions; each takes short borrows only)
// ---------------------------------------------------------------------

/// Run one memo: take closure out, run borrow-free under tracking,
/// commit. Safe to call with no borrow held (the normal case) —
/// re-entrant reads from the compute closure see the previous value
/// for the running memo itself (`running` guard) and fresh values
/// everywhere else.
fn run_memo_free(key: CompKey) {
    let taken = with_runtime(|rt| rt.take_memo_compute(key)).flatten();
    let Some(mut compute) = taken else {
        return;
    };
    let outcome = run_tracked(key, || catch_unwind(AssertUnwindSafe(&mut compute)));
    with_runtime(|rt| rt.put_back_memo_compute(key, compute));
    let (value, new_sources, failed) = match outcome {
        Ok((result, sources)) => match result {
            Ok(v) => (Some(v), sources, false),
            Err(payload) => {
                let msg = panic_message(&*payload);
                with_runtime(|rt| rt.panics.push(format!("memo panicked: {msg}")));
                (None, sources, true)
            }
        },
        Err(()) => (None, Vec::new(), true),
    };
    with_runtime(|rt| rt.commit_memo(key, value, new_sources, failed));
}

/// Settle a memo on read (no borrow held): Clean → nothing; Check →
/// verify (settling memo sources, recomputing-if-changed via
/// `run_memo_free` inside the verify); Dirty → recompute.
fn settle_memo_free(key: CompKey) {
    // Snapshot state + running under one short borrow.
    let snapshot = with_runtime(|rt| rt.comp(key).map(|c| (c.state, c.running))).flatten();
    let Some((state, running)) = snapshot else {
        return;
    };
    if running {
        return; // self-read mid-compute: previous value stands
    }
    match state {
        State::Clean => {}
        State::Dirty => run_memo_free(key),
        State::Check => {
            let _changed = verify_check_free_fn(key);
            // If a source actually changed, the memo is Dirty now:
            // recompute (pull).
            let now_dirty =
                with_runtime(|rt| rt.comp(key).is_some_and(|c| c.state == State::Dirty))
                    .unwrap_or(false);
            if now_dirty {
                run_memo_free(key);
            }
        }
    }
}

/// Borrow-free verify for one computation: snapshot its sources,
/// settle each memo source (recomputing borrow-free if needed), then
/// compare versions and settle state. Returns true iff a source
/// actually changed.
fn verify_check_free_fn(key: CompKey) -> bool {
    let snapshot: Vec<(SourceId, u64)> = with_runtime(|rt| rt.comp(key).map(|c| c.sources.clone()))
        .flatten()
        .unwrap_or_default();
    for (source, _) in &snapshot {
        if let SourceId::Memo(mk) = source {
            settle_memo_free(*mk);
        }
    }
    let mut changed = false;
    for (source, seen) in &snapshot {
        let now = with_runtime(|rt| rt.source_version(*source));
        if now != Some(Some(*seen)) {
            changed = true;
            break;
        }
    }
    with_runtime(|rt| {
        if let Some(c) = rt.comp_mut(key)
            && matches!(c.kind, CompKind::Memo { .. })
        {
            // Memos settle HERE: changed → Dirty (the caller
            // recomputes via run_memo_free); unchanged → Clean.
            // Effects settle in execute_effect_free_fn — clearing
            // an effect here would lose its pending run (the
            // flush loop re-harvests only non-Clean effects, and
            // the effect is executed from that harvest).
            c.state = if changed { State::Dirty } else { State::Clean };
        }
    });
    changed
}

/// Execute one effect borrow-free (for `Effect::new`'s first run and
/// the flush driver). Each phase takes only short borrows.
fn execute_effect_free_fn(key: CompKey) -> bool {
    // Phase 0: settle decisions.
    let state = with_runtime(|rt| rt.comp(key).map(|c| c.state)).flatten();
    let Some(state) = state else { return false };
    match state {
        State::Clean => return false,
        State::Check => {
            if !verify_check_free_fn(key) {
                // Sources verified unchanged: settle to Clean so the
                // flush loop stops harvesting this effect.
                with_runtime(|rt| {
                    if let Some(c) = rt.comp_mut(key) {
                        c.state = State::Clean;
                    }
                });
                return false;
            }
        }
        State::Dirty => {}
    }
    // Take the closure out (+ running guard); honor `failed`.
    let taken = with_runtime(|rt| {
        let c = rt.comp_mut(key)?;
        if c.running {
            return None;
        }
        match &mut c.kind {
            CompKind::Effect { failed, run } => {
                let f = *failed;
                *failed = false;
                if f {
                    c.state = State::Clean;
                    return None;
                }
                c.running = true;
                Some(std::mem::replace(run, Box::new(|| {})))
            }
            CompKind::Memo { .. } => None,
        }
    })
    .flatten();
    let Some(mut run) = taken else { return false };

    // Phase 1: run user code, no runtime borrow held.
    let outcome = run_tracked(key, || catch_unwind(AssertUnwindSafe(&mut run)));

    // Phase 2: put back + commit under a short borrow.
    with_runtime(|rt| {
        if let Some(c) = rt.comp_mut(key) {
            c.running = false;
            if let CompKind::Effect { run: slot, .. } = &mut c.kind {
                *slot = run;
            }
        }
    });
    match outcome {
        Ok((Ok(()), sources)) => {
            with_runtime(|rt| {
                rt.effect_runs += 1;
                rt.unsubscribe_all(key);
                for (source, version) in &sources {
                    rt.subscribe(key, *source, *version);
                }
                let stale = sources
                    .iter()
                    .any(|(src, seen)| rt.source_version(*src) != Some(*seen));
                if let Some(c) = rt.comp_mut(key)
                    && !stale
                    && c.state == State::Dirty
                {
                    c.state = State::Clean;
                }
            });
            true
        }
        Ok((Err(payload), sources)) => {
            let msg = panic_message(&*payload);
            with_runtime(|rt| {
                rt.effect_runs += 1;
                rt.panics.push(format!("effect panicked: {msg}"));
                rt.unsubscribe_all(key);
                for (source, version) in &sources {
                    rt.subscribe(key, *source, *version);
                }
                if let Some(c) = rt.comp_mut(key) {
                    c.state = State::Clean;
                    if let CompKind::Effect { failed, .. } = &mut c.kind {
                        *failed = true;
                    }
                }
            });
            true
        }
        Err(()) => false,
    }
}

// ---------------------------------------------------------------------
// Handles
// ---------------------------------------------------------------------

/// A `Copy`, `!Send` handle to a reactive signal (spec §6).
///
/// `get()` inside a memo/effect subscribes the running computation;
/// `peek()` reads without subscribing; `set(v)` writes and notifies
/// only dependents — and only if `v != current` (equal writes are
/// completely silent: no counters move, no effects run).
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct Signal<T> {
    key: SignalKey,
    _marker: PhantomData<*mut ()>,
    _value: PhantomData<fn() -> T>,
}

// Manual Clone+Copy (M8.2): the derived impls would wrongly
// require `T: Copy`; every field is itself Copy for all T, so
// the handle is Clone+Copy unconditionally (decisions Q1).
impl<T> Clone for Signal<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for Signal<T> {}

impl<T> Signal<T> {
    pub fn new(value: T) -> Self
    where
        T: 'static,
    {
        let key = with_runtime(|rt| rt.alloc_signal(Box::new(value)))
            .expect("RuSS reactive: Signal::new outside a runtime");
        Self {
            key,
            _marker: PhantomData,
            _value: PhantomData,
        }
    }

    /// Current value; subscribes the running computation (if any).
    pub fn get(&self) -> T
    where
        T: Clone + 'static,
    {
        let (value, version) = with_runtime(|rt| {
            let cell = rt
                .signal_cell(self.key)
                .expect("RuSS reactive: stale Signal handle (scope disposed?)");
            let value = cell
                .value
                .downcast_ref::<T>()
                .expect("RuSS reactive: Signal type mismatch")
                .clone();
            (value, cell.version)
        })
        .expect("RuSS reactive: Signal::get outside a runtime");
        track_read(SourceId::Signal(self.key), version);
        value
    }

    /// Current value without subscribing.
    pub fn peek(&self) -> T
    where
        T: Clone + 'static,
    {
        with_runtime(|rt| {
            let cell = rt
                .signal_cell(self.key)
                .expect("RuSS reactive: stale Signal handle (scope disposed?)");
            cell.value
                .downcast_ref::<T>()
                .expect("RuSS reactive: Signal type mismatch")
                .clone()
        })
        .expect("RuSS reactive: Signal::peek outside a runtime")
    }

    /// Borrow the current value as `&T` inside `f`, without
    /// cloning it (M8.2 reviewer item: reading a `Signal<String>`
    /// via `get()` clones the whole String on every read; text
    /// holes and `value(draft)` should not pay that per frame).
    ///
    /// Subscribes like [`Signal::get`] (the version is tracked
    /// before `f` runs). The closure runs while the runtime cell
    /// is borrowed, so `f` must NOT call any other reactive API
    /// (signal reads/writes, `Effect::new`, …) — that re-entry
    /// panics on the `RefCell` borrow, same as calling reactive
    /// APIs from inside a memo computation that holds state.
    /// Derived values that need owned data should return them
    /// from `f` (e.g. `|s| s.len()`, `|s| s.chars().count()`);
    /// storing the `&T` past the call is a borrow-checker error.
    pub fn with<R>(&self, f: impl FnOnce(&T) -> R) -> R
    where
        T: 'static,
    {
        let version = with_runtime(|rt| {
            let cell = rt
                .signal_cell(self.key)
                .expect("RuSS reactive: stale Signal handle (scope disposed?)");
            cell.version
        })
        .expect("RuSS reactive: Signal::with outside a runtime");
        track_read(SourceId::Signal(self.key), version);
        with_runtime(|rt| {
            let cell = rt
                .signal_cell(self.key)
                .expect("RuSS reactive: stale Signal handle (scope disposed?)");
            let value = cell
                .value
                .downcast_ref::<T>()
                .expect("RuSS reactive: Signal type mismatch");
            f(value)
        })
        .expect("RuSS reactive: Signal::with outside a runtime")
    }

    /// Write `value`. Returns `true` if the value changed (and
    /// dependents were notified), `false` for an equal write, which is
    /// a complete no-op.
    pub fn set(&self, value: T) -> bool
    where
        T: Clone + PartialEq + 'static,
    {
        if let Some(current) = self.try_peek_ref()
            && current == value
        {
            return false;
        }
        self.set_always(value);
        true
    }

    /// Write unconditionally (notifies even for equal values).
    pub fn set_always(&self, value: T)
    where
        T: 'static,
    {
        with_runtime(|rt| {
            let Some(cell) = rt.signal_cell_mut(self.key) else {
                panic!("RuSS reactive: stale Signal handle (scope disposed?)");
            };
            cell.value = Box::new(value);
            cell.version = cell.version.wrapping_add(1);
            rt.signal_writes += 1;
            rt.notify_signal_write(self.key);
        });
        schedule_free();
    }

    /// `signal.update(|v| ...)`: read-modify-write through `peek` +
    /// `set` semantics.
    pub fn update(&self, f: impl FnOnce(&mut T))
    where
        T: Clone + PartialEq + 'static,
    {
        let mut value = self.peek();
        f(&mut value);
        self.set(value);
    }

    fn try_peek_ref(&self) -> Option<T>
    where
        T: Clone + 'static,
    {
        with_runtime(|rt| {
            rt.signal_cell(self.key)
                .and_then(|c| c.value.downcast_ref::<T>().cloned())
        })
        .flatten()
    }
}

impl<T> Signal<T>
where
    T: Clone + PartialEq + 'static,
{
    /// Mutable reference access for the `+=`-family sugar: reads the
    /// current value (subscribing, like `get`) so `*count.get_mut() += 1`
    /// works, and `Signal: AddAssign` makes `count += 1` work directly
    /// on the `Copy` handle.
    pub fn get_mut(&self) -> T {
        self.get()
    }
}

impl<T> AddAssign<T> for Signal<T>
where
    T: Clone + PartialEq + Add<Output = T> + 'static,
{
    fn add_assign(&mut self, rhs: T) {
        let current = self.peek();
        self.set(current + rhs);
    }
}

impl<T> SubAssign<T> for Signal<T>
where
    T: Clone + PartialEq + Sub<Output = T> + 'static,
{
    fn sub_assign(&mut self, rhs: T) {
        let current = self.peek();
        self.set(current - rhs);
    }
}

/// A `Copy`, `!Send` handle to a memoized computation. `get()` settles
/// the memo (recomputing if a dependency actually changed) and
/// subscribes the running computation. If a recomputation produces an
/// equal value (via [`Memo::new_with`]'s equality), dependents are not
/// notified and do not re-run.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct Memo<T> {
    key: CompKey,
    _marker: PhantomData<*mut ()>,
    _value: PhantomData<fn() -> T>,
}

impl<T> Clone for Memo<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for Memo<T> {}

impl<T> Memo<T>
where
    T: Clone + PartialEq + 'static,
{
    /// A memo whose value is a signal handle's current value,
    /// created WITHOUT running a computation (`memo_runs` does
    /// not move): the memo starts Dirty, settles on first read by
    /// evaluating `read` there, and thereafter recomputes exactly
    /// when the signal changes. This is the D8 `Signal<T>` prop
    /// pass-through — one uniform handle type for the child,
    /// none of the eager `Memo::new` cost for a handle that is
    /// already reactive. (A lazy memo cannot be built with
    /// `Memo::new`: its `build` computes eagerly, so its first
    /// `run_memo_free` would count.)
    pub fn const_from_signal<S, F>(signal: S, mut read: F) -> Self
    where
        S: 'static,
        F: FnMut(&S) -> T + 'static,
    {
        let erased: BoxFnMut = Box::new(move || Box::new(read(&signal)) as Erased);
        let key = with_runtime(|rt| {
            let key = rt.alloc_comp(CompKind::Memo {
                compute: erased,
                value: None,
                equal: Some(Rc::new(|a: &dyn Any, b: &dyn Any| {
                    match (a.downcast_ref::<T>(), b.downcast_ref::<T>()) {
                        (Some(a), Some(b)) => a == b,
                        _ => false,
                    }
                })),
            });
            if let Some(scope_id) = rt.current_scope
                && let Some(Some(scope)) = rt.scopes.get_mut(scope_id)
            {
                scope.computations.push(key);
            }
            // alloc_comp starts Dirty; restated so the
            // settle-on-first-read contract is local, not
            // inherited by accident.
            key
        })
        .expect("RuSS reactive: Memo::const_from_signal outside a runtime");
        Self {
            key,
            _marker: PhantomData,
            _value: PhantomData,
        }
    }
}

impl<T> Memo<T>
where
    T: Clone + PartialEq + 'static,
{
    /// Derived value with derived-`PartialEq` change detection:
    /// a recomputation producing an equal (`==`) value keeps the old
    /// value, does not move the version, and does not notify
    /// dependents (the memo-equal short-circuit).
    pub fn new<F>(compute: F) -> Self
    where
        F: FnMut() -> T + 'static,
    {
        let eq: ErasedEq = Rc::new(|a: &dyn Any, b: &dyn Any| {
            match (a.downcast_ref::<T>(), b.downcast_ref::<T>()) {
                (Some(a), Some(b)) => a == b,
                _ => false,
            }
        });
        Self::build(compute, Some(eq))
    }

    /// Derived value with a custom equality: `equal(old, new) == true`
    /// means "unchanged" — the old value is kept, the version does not
    /// move, and downstream computations do not run.
    pub fn new_with<F, E>(compute: F, equal: E) -> Self
    where
        F: FnMut() -> T + 'static,
        E: Fn(&T, &T) -> bool + 'static,
    {
        let eq: ErasedEq = Rc::new(move |a: &dyn Any, b: &dyn Any| {
            match (a.downcast_ref::<T>(), b.downcast_ref::<T>()) {
                (Some(a), Some(b)) => equal(a, b),
                _ => false,
            }
        });
        Self::build(compute, Some(eq))
    }

    fn build<F>(mut compute: F, equal: Option<ErasedEq>) -> Self
    where
        F: FnMut() -> T + 'static,
    {
        let erased: BoxFnMut = Box::new(move || Box::new(compute()) as Erased);
        let key = with_runtime(|rt| {
            let key = rt.alloc_comp(CompKind::Memo {
                compute: erased,
                value: None,
                equal,
            });
            if let Some(scope_id) = rt.current_scope
                && let Some(Some(scope)) = rt.scopes.get_mut(scope_id)
            {
                scope.computations.push(key);
            }
            key
        })
        .expect("RuSS reactive: Memo::new outside a runtime");
        // Eager first computation (like Solid): the value exists
        // before anyone reads it, and the first read is a cache hit.
        run_memo_free(key);
        Self {
            key,
            _marker: PhantomData,
            _value: PhantomData,
        }
    }

    /// Current value, settling first. Subscribes the running
    /// computation (if any). Panics if the memo has never successfully
    /// computed (its closure panicked on the first run and there is no
    /// previous value to keep — see [`panics`]).
    pub fn get(&self) -> T
    where
        T: Clone + 'static,
    {
        settle_memo_free(self.key);
        let (value, version, has_value) = with_runtime(|rt| {
            let c = rt
                .comp(self.key)
                .expect("RuSS reactive: stale Memo handle (scope disposed?)");
            let (value, has) = match &c.kind {
                CompKind::Memo { value, .. } => match value {
                    Some(v) => (
                        Some(
                            v.downcast_ref::<T>()
                                .expect("RuSS reactive: Memo type mismatch")
                                .clone(),
                        ),
                        true,
                    ),
                    None => (None, false),
                },
                CompKind::Effect { .. } => (None, false),
            };
            (value, c.version, has)
        })
        .expect("RuSS reactive: Memo::get outside a runtime");
        if !has_value {
            panic!("RuSS reactive: memo has no value (its computation panicked — see panics())");
        }
        track_read(SourceId::Memo(self.key), version);
        value.expect("RuSS reactive: memo value vanished")
    }

    /// Current value (settling first) without subscribing.
    pub fn peek(&self) -> T
    where
        T: Clone + 'static,
    {
        untracked(|| self.get())
    }

    /// Borrow the settled value as `&T` inside `f` without
    /// cloning (the memo counterpart of [`Signal::with`]).
    /// Subscribes like [`Memo::get`]. Same re-entrancy rule:
    /// `f` runs with the runtime cell borrowed and must not
    /// call other reactive APIs.
    pub fn with<R>(&self, f: impl FnOnce(&T) -> R) -> R
    where
        T: Clone + PartialEq + 'static,
    {
        settle_memo_free(self.key);
        let (version, has_value) = with_runtime(|rt| {
            let c = rt
                .comp(self.key)
                .expect("RuSS reactive: stale Memo handle (scope disposed?)");
            let has = matches!(&c.kind, CompKind::Memo { value: Some(_), .. });
            (c.version, has)
        })
        .expect("RuSS reactive: Memo::with outside a runtime");
        if !has_value {
            panic!("RuSS reactive: memo has no value (its computation panicked — see panics())");
        }
        track_read(SourceId::Memo(self.key), version);
        with_runtime(|rt| {
            let c = rt
                .comp(self.key)
                .expect("RuSS reactive: stale Memo handle (scope disposed?)");
            match &c.kind {
                CompKind::Memo { value: Some(v), .. } => {
                    let value = v
                        .downcast_ref::<T>()
                        .expect("RuSS reactive: Memo type mismatch");
                    f(value)
                }
                _ => panic!(
                    "RuSS reactive: memo has no value (its computation panicked — see panics())"
                ),
            }
        })
        .expect("RuSS reactive: Memo::with outside a runtime")
    }
}

/// A `Copy`, `!Send` handle to a side-effecting computation. The
/// effect runs immediately on creation, re-runs (in creation order,
/// parent-before-child) whenever a value it read changes, and
/// re-tracks its dependencies on every run — a value it stopped
/// reading no longer subscribes it. Dropping the owning scope
/// disposes it. A panicking run is caught, recorded in [`panics`],
/// marked failed, and the effect does not re-run until an input
/// actually changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Effect {
    key: CompKey,
    _marker: PhantomData<*mut ()>,
}

impl Effect {
    pub fn new<F>(run: F) -> Self
    where
        F: FnMut() + 'static,
    {
        let mut boxed: BoxRun = Box::new(run);
        // Wrap so the stored closure is callable repeatedly with the
        // take-out/put-back dance in `execute_effect`.
        let key = with_runtime(|rt| {
            let key = rt.alloc_comp(CompKind::Effect {
                run: std::mem::replace(&mut boxed, Box::new(|| {})),
                failed: false,
            });
            if let Some(scope_id) = rt.current_scope
                && let Some(Some(scope)) = rt.scopes.get_mut(scope_id)
            {
                scope.computations.push(key);
            }
            key
        })
        .expect("RuSS reactive: Effect::new outside a runtime");
        let effect = Self {
            key,
            _marker: PhantomData,
        };
        // Immediate first run (spec §6: effects run once the owner is
        // created; this is also when dependencies get tracked).
        execute_effect_free_fn(effect.key);
        effect
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    fn fresh() -> RuntimeGuard {
        install_runtime()
    }

    #[test]
    fn equal_write_is_silent() {
        let _g = fresh();
        let s = Signal::new(1);
        let doubled = Memo::new(move || s.get() * 2);
        let runs = Rc::new(Cell::new(0));
        let seen = Rc::new(Cell::new(0));
        let (r2, seen2) = (runs.clone(), seen.clone());
        let _e = Effect::new(move || {
            r2.set(r2.get() + 1);
            seen2.set(doubled.get());
        });
        assert_eq!(seen.get(), 2);
        let before = stats();
        assert!(!s.set(1), "equal write must report no-change");
        let after = stats();
        assert_eq!(after.signal_writes, before.signal_writes);
        assert_eq!(after.effect_runs, before.effect_runs);
        assert_eq!(after.memo_runs, before.memo_runs);
        assert_eq!(runs.get(), 1, "effect must not re-run on equal write");
    }

    #[test]
    fn diamond_is_glitch_free_each_once() {
        let _g = fresh();
        let s = Signal::new(1);
        let a_runs = Rc::new(Cell::new(0));
        let b_runs = Rc::new(Cell::new(0));
        let a2 = a_runs.clone();
        let a = Memo::new(move || {
            a2.set(a2.get() + 1);
            s.get() + 1
        });
        let b2 = b_runs.clone();
        let b = Memo::new(move || {
            b2.set(b2.get() + 1);
            s.get() * 10
        });
        let sum = Memo::new(move || a.get() + b.get());
        let observed = Rc::new(RefCell::new(Vec::new()));
        let o2 = observed.clone();
        let _e = Effect::new(move || {
            let v = sum.get();
            o2.borrow_mut().push(v);
        });
        assert_eq!(a_runs.get(), 1);
        assert_eq!(b_runs.get(), 1);
        s.set(2);
        // Consistent diamond: sum = (2+1) + 20 = 23, exactly one new
        // effect observation, each memo recomputed exactly once.
        assert_eq!(*observed.borrow(), vec![12, 23]);
        assert_eq!(a_runs.get(), 2, "a recomputed twice total");
        assert_eq!(b_runs.get(), 2, "b recomputed twice total");
    }

    #[test]
    fn memo_equal_result_does_not_notify_downstream() {
        let _g = fresh();
        let s = Signal::new(1);
        // Parity memo: only changes when parity flips.
        let parity = Memo::new(move || s.get() % 2);
        let runs = Rc::new(Cell::new(0));
        let r2 = runs.clone();
        let _e = Effect::new(move || {
            r2.set(r2.get() + 1);
            let _ = parity.get();
        });
        assert_eq!(runs.get(), 1);
        s.set(3); // parity still 1
        assert_eq!(runs.get(), 1, "equal memo result must not re-run effect");
        s.set(4); // parity flips to 0
        assert_eq!(runs.get(), 2);
    }

    #[test]
    fn dynamic_dependencies_retrack_and_drop_stale() {
        let _g = fresh();
        let flag = Signal::new(true);
        let a = Signal::new(1);
        let b = Signal::new(10);
        let runs = Rc::new(Cell::new(0));
        let value = Rc::new(Cell::new(0));
        let (r2, v2) = (runs.clone(), value.clone());
        let _e = Effect::new(move || {
            r2.set(r2.get() + 1);
            v2.set(if flag.get() { a.get() } else { b.get() });
        });
        assert_eq!(value.get(), 1);
        flag.set(false);
        assert_eq!(value.get(), 10);
        assert_eq!(runs.get(), 2);
        // `a` is no longer read: writing it must not re-run the effect.
        a.set(99);
        assert_eq!(runs.get(), 2, "stale subscription leaked");
        b.set(11);
        assert_eq!(runs.get(), 3);
        assert_eq!(value.get(), 11);
    }

    #[test]
    fn scopes_dispose_and_subscriptions_return_to_baseline() {
        let _g = fresh();
        let s = Signal::new(0);
        let baseline = stats().live_subscriptions;
        {
            let _outer = scope();
            let outer_runs = Rc::new(Cell::new(0));
            let o2 = outer_runs.clone();
            let _inner_effect = Effect::new(move || {
                o2.set(o2.get() + 1);
                let _ = s.get();
            });
            {
                let _inner = scope();
                let m = Memo::new(move || s.get() * 2);
                let inner_runs = Rc::new(Cell::new(0));
                let i2 = inner_runs.clone();
                let _e2 = Effect::new(move || {
                    i2.set(i2.get() + 1);
                    let _ = m.get();
                });
                assert!(stats().live_subscriptions > baseline);
            }
            // Inner scope disposed: its memo+effect subscriptions gone,
            // the outer effect's subscription remains.
            assert_eq!(stats().live_subscriptions, baseline + 1);
            s.set(1);
            assert_eq!(outer_runs.get(), 2);
        }
        assert_eq!(stats().live_subscriptions, baseline, "scope leak");
        // Writing after disposal: no zombie effect runs.
        s.set(2);
        assert_eq!(stats().live_subscriptions, baseline);
    }

    #[test]
    fn scope_enter_leave_registers_to_fresh_scope_from_inside_effect() {
        // M8.1: a branch (re)mounted from inside an effect must
        // register its effects to the FRESH scope, not the
        // enclosing (driver) scope; disposing the fresh scope
        // removes every subscription it gained, driver untouched.
        let _g = fresh();
        let gate = Signal::new(false);
        let branch_sig = Signal::new(0);
        let baseline = stats().live_subscriptions;
        let runs = Rc::new(Cell::new(0));
        let stored: Rc<std::cell::RefCell<Option<ScopeGuard>>> =
            Rc::new(std::cell::RefCell::new(None));
        let r2 = runs.clone();
        let st2 = stored.clone();
        let _driver = Effect::new(move || {
            if !gate.get() {
                return;
            }
            // Mount branch: fresh guard, enter → create effects →
            // leave; guard kept alive in `stored` for disposal.
            let mut guard = scope();
            let prev = guard.enter();
            let r3 = r2.clone();
            let _e = Effect::new(move || {
                r3.set(r3.get() + 1);
                let _ = branch_sig.get();
            });
            guard.leave(prev);
            *st2.borrow_mut() = Some(guard);
        });
        gate.set(true);
        assert!(runs.get() >= 1, "branch effect ran on mount");
        assert!(
            stats().live_subscriptions > baseline + 1,
            "driver + branch subscriptions live"
        );
        // Dispose the branch scope only.
        stored.borrow_mut().take().expect("guard stored").dispose();
        assert_eq!(
            stats().live_subscriptions,
            baseline + 1,
            "only the driver (gate) subscription remains"
        );
        let before = runs.get();
        branch_sig.set(42);
        assert_eq!(runs.get(), before, "disposed branch effect must not run");
    }

    #[test]
    fn scope_enter_leave_nested_restores_lifo() {
        let _g = fresh();
        let s = Signal::new(0);
        let baseline = stats().live_subscriptions;
        let mut a = scope();
        let mut b = scope();
        // b is current (created last). Enter a, then b, leave both.
        let prev_a = a.enter();
        let _ea = Effect::new(move || {
            let _ = s.get();
        });
        let prev_b = b.enter();
        let _eb = Effect::new(move || {
            let _ = s.get();
        });
        b.leave(prev_b);
        a.leave(prev_a);
        // Both scopes still own one subscription each.
        assert_eq!(stats().live_subscriptions, baseline + 2);
        b.dispose();
        a.dispose();
        assert_eq!(stats().live_subscriptions, baseline);
    }

    #[test]
    fn stale_comp_handle_never_aliases_reused_slot() {
        // Slot reuse must bump the generation: a Memo/Effect handle
        // whose computation was disposed must not drive the new
        // computation that later occupies the same slot.
        let _g = fresh();
        let s = Signal::new(1);
        let orphan = {
            let _sc = scope();
            Memo::new(move || s.get() * 10)
        }; // scope drops here -> memo disposed, slot freed
        // peek() on a disposed memo panics with the stale-handle
        // message (it settles, which requires a live slot) — that
        // panic IS the generation guard working: the handle can
        // never silently read a new occupant.
        let stale = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = orphan.peek();
        }));
        assert!(stale.is_err(), "disposed memo handle must panic, not alias");
        // Allocate a fresh computation in the same slot via a new scope.
        let runs = Rc::new(Cell::new(0));
        let r2 = runs.clone();
        let _sc2 = scope();
        let _e = Effect::new(move || {
            r2.set(r2.get() + 1);
            let _ = s.get();
        });
        let before = runs.get();
        s.set(2);
        assert_eq!(
            runs.get(),
            before + 1,
            "only the live effect ran; the disposed memo did not resurrect"
        );
        // And after slot reuse the stale handle STILL panics (the
        // new occupant has a bumped generation) — it must not read
        // the live effect's slot.
        let stale2 = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = orphan.peek();
        }));
        assert!(
            stale2.is_err(),
            "stale handle must not alias the reused slot"
        );
    }

    #[test]
    fn batch_coalesces_to_one_flush() {
        let _g = fresh();
        let a = Signal::new(0);
        let b = Signal::new(0);
        let runs = Rc::new(Cell::new(0));
        let r2 = runs.clone();
        let _e = Effect::new(move || {
            r2.set(r2.get() + 1);
            let _ = (a.get(), b.get());
        });
        assert_eq!(runs.get(), 1);
        batch(|| {
            a.set(1);
            b.set(2);
            a.set(3);
        });
        assert_eq!(runs.get(), 2, "batch must flush exactly once");
        // Without batch, each write flushes (deferred mode off).
        a.set(4);
        assert_eq!(runs.get(), 3);
        b.set(5);
        assert_eq!(runs.get(), 4);
    }

    #[test]
    fn deferred_mode_wakes_once_per_cycle_and_clean_flush_is_free() {
        let _g = fresh();
        let wake_count = Rc::new(Cell::new(0));
        let wc = wake_count.clone();
        set_wake(Some(Rc::new(move || wc.set(wc.get() + 1))));
        let s = Signal::new(0);
        let runs = Rc::new(Cell::new(0));
        let r2 = runs.clone();
        let _e = Effect::new(move || {
            r2.set(r2.get() + 1);
            let _ = s.get();
        });
        assert_eq!(runs.get(), 1);
        s.set(1);
        s.set(2);
        s.set(3);
        assert_eq!(wake_count.get(), 1, "one wake per cycle, not per write");
        assert_eq!(runs.get(), 1, "deferred: effects wait for flush()");
        assert!(flush(), "dirty graph must flush");
        assert_eq!(runs.get(), 2);
        assert!(!flush(), "clean flush is a no-op");
        assert_eq!(runs.get(), 2);
        // A write whose value is equal wakes nothing.
        assert!(!s.set(3));
        assert_eq!(wake_count.get(), 1);
    }

    #[test]
    fn write_inside_effect_converges_in_same_flush() {
        let _g = fresh();
        let s = Signal::new(0);
        let doubled = Signal::new(0);
        let _sync = Effect::new(move || {
            doubled.set(s.get() * 2);
        });
        assert_eq!(doubled.peek(), 0);
        s.set(21);
        assert_eq!(
            doubled.peek(),
            42,
            "derived signal settled in the same flush"
        );
    }

    #[test]
    fn read_memo_after_write_in_handler_is_fresh() {
        let _g = fresh();
        set_defer_flush(true);
        let s = Signal::new(1);
        let m = Memo::new(move || s.get() * 100);
        // Handler-style read, before any flush:
        s.set(5);
        assert_eq!(m.get(), 500, "pull must settle Dirty on read");
        // And effects still flush cleanly afterwards.
        let runs = Rc::new(Cell::new(0));
        let r2 = runs.clone();
        let _e = Effect::new(move || {
            r2.set(r2.get() + 1);
            let _ = m.get();
        });
        assert_eq!(runs.get(), 1);
        flush();
    }

    #[test]
    #[should_panic(expected = "effect flush exceeded")]
    fn runaway_effect_cycle_panics_with_cap_message() {
        let _g = fresh();
        // Two effects bouncing a write back and forth forever: e1
        // reads `a` writes `b+1`, e2 reads `b` writes `a+1`. Each
        // write is a real change, so the flush never settles and the
        // iteration cap must trip with this message.
        let a = Signal::new(0);
        let b = Signal::new(0);
        let (a1, b1) = (a, b);
        let _e1 = Effect::new(move || {
            let v = a1.get();
            b1.set(v + 1);
        });
        let (a2, b2) = (a, b);
        let _e2 = Effect::new(move || {
            let v = b2.get();
            a2.set(v + 1);
        });
        // Creation runs already bounced; one more write from outside
        // keeps the cycle going until the cap trips.
        a.set(1_000_000);
    }

    #[test]
    fn effect_panic_is_caught_marked_failed_and_runtime_survives() {
        let _g = fresh();
        let gate = Signal::new(false);
        let runs = Rc::new(Cell::new(0));
        let r2 = runs.clone();
        let _e = Effect::new(move || {
            r2.set(r2.get() + 1);
            if gate.get() {
                panic!("boom");
            }
        });
        assert_eq!(runs.get(), 1);
        gate.set(true);
        assert_eq!(runs.get(), 2, "effect ran and panicked (caught)");
        assert!(
            panics().iter().any(|p| p.contains("boom")),
            "{:?}",
            panics()
        );
        // Failed: a bare flush must NOT re-run it in a loop.
        flush();
        assert_eq!(runs.get(), 2, "failed effect re-ran without input change");
        // When an input actually changes, it runs again (and now
        // succeeds because we also fix the gate… gate IS the input:
        // set it back to false).
        gate.set(false);
        assert_eq!(runs.get(), 3, "failed effect must retry on input change");
        assert_eq!(panics().len(), 1);
    }

    #[test]
    fn memo_panic_keeps_previous_value() {
        let _g = fresh();
        let s = Signal::new(2);
        let risky = Memo::new(move || {
            let v = s.get();
            if v < 0 {
                panic!("negative");
            }
            v * 10
        });
        assert_eq!(risky.get(), 20);
        s.set(-1);
        assert_eq!(risky.get(), 20, "previous value kept after panic");
        assert!(panics().iter().any(|p| p.contains("negative")));
        s.set(3);
        assert_eq!(risky.get(), 30, "memo recovers on next good input");
    }

    #[test]
    fn peek_and_untracked_do_not_subscribe() {
        let _g = fresh();
        let a = Signal::new(1);
        let b = Signal::new(2);
        let runs = Rc::new(Cell::new(0));
        let sum = Rc::new(Cell::new(0));
        let (r2, s2) = (runs.clone(), sum.clone());
        let _e = Effect::new(move || {
            r2.set(r2.get() + 1);
            let tracked = a.get();
            let untracked_val = untracked(|| b.get());
            s2.set(tracked + untracked_val);
        });
        assert_eq!(sum.get(), 3);
        b.set(20);
        assert_eq!(runs.get(), 1, "untracked read subscribed");
        a.set(10);
        assert_eq!(runs.get(), 2);
        assert_eq!(sum.get(), 30);
    }

    /// M8.2 regression test: an effect created inside `untracked` or `batch`
    /// still tracks its own reads afterwards. Before the `run_tracked`
    /// save/reset/restore fix, `untracked_depth` leaked into nested
    /// `Effect::new` runs, so branch/row effects subscribed to nothing.
    #[test]
    fn run_tracked_tracks_own_reads_inside_untracked_and_batch() {
        // Inside untracked: the effect's factory runs under untracked(),
        // but the effect itself must subscribe to its own reads.
        let _g = fresh();
        let s = Signal::new(1);
        let runs = Rc::new(Cell::new(0));
        let seen = Rc::new(Cell::new(0));
        let (r2, seen2) = (runs.clone(), seen.clone());
        untracked(|| {
            let _e = Effect::new(move || {
                r2.set(r2.get() + 1);
                seen2.set(s.get());
            });
        });
        assert_eq!(seen.get(), 1, "effect ran once at creation");
        s.set(5);
        assert_eq!(
            runs.get(),
            2,
            "effect re-subscribed and re-ran after untracked"
        );
        assert_eq!(seen.get(), 5);

        // Inside batch: same guarantee — batch groups writes but must not
        // suppress an effect's own read tracking.
        let _g2 = fresh();
        let s2 = Signal::new(10);
        let runs2 = Rc::new(Cell::new(0));
        let seen2b = Rc::new(Cell::new(0));
        let (r3, seen3) = (runs2.clone(), seen2b.clone());
        batch(|| {
            let _e = Effect::new(move || {
                r3.set(r3.get() + 1);
                seen3.set(s2.get());
            });
        });
        assert_eq!(seen2b.get(), 10, "batch effect ran once at creation");
        s2.set(20);
        assert_eq!(
            runs2.get(),
            2,
            "batch effect re-ran after its own read changed"
        );
        assert_eq!(seen2b.get(), 20);
    }

    #[test]
    fn add_assign_sugar_on_copy_handle() {
        let _g = fresh();
        let mut count = Signal::new(0);
        count += 1;
        count += 5;
        count -= 2;
        assert_eq!(count.peek(), 4);
        // The `|| count += 1` closure shape from the spec:
        let mut bump = move || count += 1;
        bump();
        assert_eq!(count.peek(), 5);
    }

    #[test]
    fn parents_flush_before_children() {
        let _g = fresh();
        let s = Signal::new(0);
        let order = Rc::new(RefCell::new(Vec::new()));
        let o_outer = order.clone();
        let order_inner_src = order.clone();
        let child_made = Rc::new(Cell::new(false));
        let made2 = child_made.clone();
        let child_holder: Rc<RefCell<Option<Effect>>> = Rc::new(RefCell::new(None));
        let holder2 = child_holder.clone();
        let _parent = Effect::new(move || {
            let _ = s.get();
            o_outer.borrow_mut().push("parent");
            // Child created during parent's first run only.
            if !made2.get() {
                made2.set(true);
                let o_inner = order_inner_src.clone();
                *holder2.borrow_mut() = Some(Effect::new(move || {
                    let _ = s.get();
                    o_inner.borrow_mut().push("child");
                }));
            }
        });
        let _keep_child_alive = child_holder;
        order.borrow_mut().clear();
        s.set(1);
        assert_eq!(*order.borrow(), vec!["parent", "child"]);
    }

    #[test]
    fn two_threads_have_disjoint_runtimes_and_counters() {
        // Each thread installs its own runtime (the test harness gives
        // every test thread a fresh one anyway; here we spawn two
        // workers and prove neither sees the other's numbers).
        let worker = || {
            let _guard = install_runtime();
            let s = Signal::new(0);
            let runs = Rc::new(Cell::new(0));
            let r2 = runs.clone();
            let _e = Effect::new(move || {
                r2.set(r2.get() + 1);
                let _ = s.get();
            });
            for i in 1..=50 {
                s.set(i);
            }
            (runs.get(), stats())
        };
        let h1 = std::thread::spawn(worker);
        let h2 = std::thread::spawn(worker);
        let (r1, st1) = h1.join().unwrap();
        let (r2, st2) = h2.join().unwrap();
        assert_eq!(r1, 51);
        assert_eq!(r2, 51);
        // Identical counts, independently owned: neither thread's
        // writes appear in the other's stats.
        assert_eq!(st1.signal_writes, 50);
        assert_eq!(st2.signal_writes, 50);
        assert_eq!(st1.effect_runs, 51);
        assert_eq!(st2.effect_runs, 51);
    }

    #[test]
    fn fresh_runtime_guard_resets_counters() {
        let _g = fresh();
        let s = Signal::new(0);
        s.set(1);
        assert_eq!(stats().signal_writes, 1);
        {
            let _inner = fresh();
            assert_eq!(stats().signal_writes, 0, "nested fresh runtime");
            let s2 = Signal::new(0);
            s2.set(9);
            assert_eq!(stats().signal_writes, 1);
        }
        assert_eq!(stats().signal_writes, 1, "outer runtime restored");
    }

    #[test]
    fn signal_with_borrows_tracks_and_sees_updates() {
        let _g = fresh();
        set_defer_flush(false);
        let s = Signal::new("hello".to_string());
        // Borrow without cloning: lengths and slices read in place.
        assert_eq!(s.with(|v| v.len()), 5);
        assert_eq!(s.with(|v| v[1..3].to_string()), "el");
        // with() subscribes like get(): an effect reading through
        // it re-runs on write, and ONLY on a real change.
        let seen = Rc::new(RefCell::new(String::new()));
        let seen2 = seen.clone();
        let s3 = s;
        let _e = Effect::new(move || {
            *seen2.borrow_mut() = s3.with(|v| v.to_uppercase());
        });
        assert_eq!(seen.borrow().as_str(), "HELLO");
        let before = stats();
        s.set("world".to_string());
        assert_eq!(seen.borrow().as_str(), "WORLD");
        assert_eq!(stats().effect_runs - before.effect_runs, 1);
        s.set("world".to_string()); // equal write: silent
        assert_eq!(stats().effect_runs - before.effect_runs, 1);
        // untracked() suppresses the subscription, as with get().
        let runs = Rc::new(Cell::new(0));
        let runs2 = runs.clone();
        let s4 = s;
        let _e2 = Effect::new(move || {
            runs2.set(runs2.get() + 1);
            let _ = untracked(|| s4.with(|v| v.len()));
        });
        s.set("again".to_string());
        assert_eq!(runs.get(), 1, "untracked with() must not subscribe");
    }

    #[test]
    fn memo_const_from_signal_is_lazy_and_tracks() {
        // D8 Signal-prop pass-through: creating the memo must
        // not run a computation; first read settles it once,
        // later writes recompute through the signal.
        let _g = fresh();
        set_defer_flush(false);
        let s = Signal::new(3i32);
        let before = stats();
        let m = Memo::const_from_signal(s, |s: &Signal<i32>| s.get());
        assert_eq!(
            stats().memo_runs,
            before.memo_runs,
            "no eager run at creation"
        );
        assert_eq!(m.get(), 3);
        assert_eq!(
            stats().memo_runs - before.memo_runs,
            1,
            "settles once on first read"
        );
        let seen = Rc::new(Cell::new(0i32));
        let seen2 = seen.clone();
        let _e = Effect::new(move || seen2.set(m.get()));
        s.set(4);
        assert_eq!(seen.get(), 4);
    }

    #[test]
    fn memo_with_borrows_and_tracks() {
        let _g = fresh();
        set_defer_flush(false);
        let s = Signal::new("abc".to_string());
        let s2 = s;
        let m = Memo::new(move || s2.get() + "d");
        assert_eq!(m.with(|v| v.len()), 4);
        let seen = Rc::new(Cell::new(0usize));
        let seen2 = seen.clone();
        let _e = Effect::new(move || {
            seen2.set(m.with(|v| v.len()));
        });
        assert_eq!(seen.get(), 4);
        s.set("longer".to_string());
        assert_eq!(seen.get(), 7);
    }
}
