//! RuSS reactive core — signals, memos, effects (spec §6).
//!
//! **Milestone M0/M5 note:** this crate is scaffolded for the workspace
//! (M0) but the reactive primitives themselves are M5. The types below are
//! compile-time placeholders with the spec §6 shapes so downstream crates
//! can name them; they deliberately do nothing yet.
//!
//! Design fixed by the spec, to implement at M5:
//! - `Signal<T>`: `get()` inside an effect subscribes; `set()` notifies
//!   only if the value changed (`T: PartialEq`, or `set_always`).
//! - `Memo<T>`: recomputes only when dependencies change; notifies only
//!   if its result changed. No glitches (topological / dirty-then-clean).
//! - `Effect`: re-runs when any signal it read changes; re-tracks on run.
//! - `batch(|| ...)`: synchronous within a batch, flushed once per frame.
//! - Signals are `Copy` handles (indices into an arena) so closures like
//!   `|| count += 1` are easy; numeric sugar via `AddAssign` etc.
//! - Effects/memos are owned by a scope; dropping a component disposes
//!   its scope and all subscriptions (no leaks).

/// Placeholder — real arena-backed handle lands at M5 (spec §6).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Signal<T> {
    _value: Option<T>,
}

/// Placeholder — real derived signal lands at M5 (spec §6).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Memo<T> {
    _value: Option<T>,
}

/// Placeholder — real effect/scope machinery lands at M5 (spec §6).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Effect {
    _id: u64,
}

/// Placeholder — real batching lands at M5 (spec §6).
pub fn batch(_f: impl FnOnce()) {
    // M5: group writes into a single update pass.
}
