//! Compatibility shim (M8.0, design note D2/D2-amendment):
//! the implementation moved to `rs-runtime` verbatim; this crate
//! only re-exports it so every existing `rs_layout::…` path and
//! test compiles unchanged. This shim carries **no logic** and is
//! **removed before M10** — new code must depend on `rs-runtime`
//! (or `rs::runtime`) directly.

pub use rs_runtime::*;
