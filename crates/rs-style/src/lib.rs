//! RuSS style engine (spec §8).
//!
//! **Milestone note:** scaffolded at M0; the CSS parser, selector matcher
//! and cascade are M2. Property categories fixed by the spec and used by
//! dirty propagation (§6): layout-affecting vs paint-only vs
//! composite-only (transform/opacity never trigger layout).

/// Which pipeline stages a style change must re-run (spec §6 table).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DirtyFlags {
    /// Layout-affecting property or content changed → Taffy recompute.
    pub layout: bool,
    /// Paint-only property changed → rebuild display-list chunks.
    pub paint: bool,
    /// Composite-only property changed → GPU frame, no layout/restyle.
    pub composite: bool,
}

impl DirtyFlags {
    /// Nothing changed: skip restyle, layout, paint and the GPU frame.
    pub const fn clean() -> Self {
        Self {
            layout: false,
            paint: false,
            composite: false,
        }
    }

    /// True when any stage must run (i.e. a frame may be needed).
    pub const fn any(self) -> bool {
        self.layout || self.paint || self.composite
    }
}
