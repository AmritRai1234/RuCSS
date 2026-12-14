//! RuSS style engine (spec §8).
//!
//! M2: CSS parsing is lightningcss (`parse.rs`); computed values live
//! in `computed.rs`; the selector matcher + cascade live in
//! `rs-layout` next to the node tree they match against (see
//! `rs-layout/src/selector_match.rs` for the dependency rationale).
//! Property categories fixed by the spec and used by dirty
//! propagation (§6): layout-affecting vs paint-only vs
//! composite-only (transform/opacity never trigger layout).

pub mod computed;
pub mod parse;
pub mod values;

pub use computed::{ComputedStyle, Cursor, Display, Overflow, PointerEvents, Position};
pub use parse::{
    CssLevel, CssWarning, KeyframesRule, StyleRuleOwned, parse_stylesheet, scope_id_for,
    scope_stylesheet,
};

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
