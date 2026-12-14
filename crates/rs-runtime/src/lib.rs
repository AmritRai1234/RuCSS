//! RuSS runtime crate (spec §4/§9, split out at M8.0).
//!
//! Owns the node tree, the per-frame pipeline (holes, restyle,
//! persistent Taffy layout, animation engine, incremental paint)
//! behind the single small API the `component!` codegen targets.
//! Moved verbatim from `rs-layout` at M8.0 — `rs-layout` remains
//! only as a re-export shim so existing import paths and tests
//! are unchanged byte-for-byte.

pub mod anim;
pub mod cascade;
pub mod input;
pub mod layout;
pub mod node;
pub mod paint;
pub mod pipeline;
pub mod restyle;
pub mod selector_match;
pub mod template;
pub mod tree;

pub use cascade::compute_styles;
pub use input::{Event, EventKind, InputDispatcher, InputEvent, Key, MouseButton, TextFieldState};
pub use layout::{
    LayoutResult, LayoutTextEngine, align_of, compute_layout, compute_layout_counted, text_style_of,
};
pub use node::{Node, NodeArena, NodeId, NodeKind};
pub use paint::{PaintCache, paint_snapshot};
pub use pipeline::{FrameOutcome, Pipeline};
pub use restyle::{RestyleStats, apply_styles, apply_styles_with_stats, union_dirty};
pub use rs_style::Cursor as CssCursor;
pub use template::{
    AttrVal, CtxCells, ElementTpl, HoleSet, MountCtx, Mounted, Template, TemplateNode, TextTpl,
    aggregate, apply_pending,
};
pub use tree::{LayoutTree, TreeLayout};

/// Borrowed node reference (arena + id) used by selector matching.
pub type NodeRef<'a> = (&'a NodeArena, NodeId);

/// A rectangle in physical pixels, as produced by layout and consumed by
/// hit-testing (spec §10) and paint (§9).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Half-open containment test: `x..x+width`, `y..y+height`.
    pub const fn contains(self, px: f32, py: f32) -> bool {
        px >= self.x && px < self.x + self.width && py >= self.y && py < self.y + self.height
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_contains_half_open() {
        let r = Rect::new(10.0, 20.0, 30.0, 40.0);
        assert!(r.contains(10.0, 20.0));
        assert!(r.contains(39.9, 59.9));
        assert!(!r.contains(40.0, 30.0));
        assert!(!r.contains(9.9, 30.0));
    }
}
