//! RuSS dev runtime (spec §11) — compiled only under the `hot-reload`
//! feature of the public `rs` crate; release builds ship no dev code.
//!
//! **Milestone note:** scaffolded at M0. CSS file watching is M4, macro
//! template hot reload is M9. The three tiers are fixed by the spec:
//! style edits re-parse+restyle (<50 ms, no compile), view-structure edits
//! re-parse+diff+patch (<100 ms, holes/state kept), Rust-expression edits
//! fall back to an incremental rebuild+restart with state restore.

/// Placeholder watcher handle; real `notify`-based watcher lands at M4.
#[derive(Clone, Copy, Debug, Default)]
pub struct Watcher {
    _debounce_ms: u32,
}
