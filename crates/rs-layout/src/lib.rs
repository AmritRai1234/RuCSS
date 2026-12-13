//! Compatibility shim (M8.0): the implementation moved to
//! `rs-runtime` verbatim; this crate only re-exports it so every
//! existing `rs_layout::…` path and test compiles unchanged.
//! **Scheduled for deletion before M10** (design note D2).

pub use rs_runtime::*;
