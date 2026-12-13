//! Display list (spec §9): the paint output of layout, consumed by the
//! GPU pipeline.
//!
//! M1 contents: rounded rectangles with solid fill and border. Shadows,
//! gradients, text runs, images, clips and transforms are M2+ (§9 list);
//! the entry enum is the seam they extend — add variants, don't redesign.
//!
//! **Coordinates are logical pixels** (spec §4/§9, M1 HiDPI instruction).
//! The renderer converts to physical pixels with the window's scale
//! factor at upload time; nothing downstream of layout ever sees
//! physical pixels, so a border radius means the same thing on a 1x and
//! a 2x display (this is the classic M1 HiDPI bug, avoided by design).

use std::sync::Arc;

use bytemuck::{Pod, Zeroable};

use crate::text::PlacedGlyph;

// Zeroable/Pod via derive (not a manual unsafe impl): Vertex is repr(C)
// with only f32/[f32; N] fields, no padding-sensitive layout (offsets
// 0,8,16,24,28,32,48, size 64). This keeps the workspace at
// unsafe_code = "forbid" — see docs/decisions.md.

/// An axis-aligned rounded rectangle (logical pixels).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RoundedRect {
    /// Corner radius in logical px (all four corners; per-corner radii
    /// arrive with the CSS border-radius shorthand at M2).
    pub radius: f32,
    /// Solid fill color, linear RGBA 0..=1 (converted once from hex/sRGB
    /// at build time — the shader does no color-space math).
    pub fill: [f32; 4],
    /// Border color. Alpha 0 = no border.
    pub border_color: [f32; 4],
    /// Border width in logical px. Borders are drawn *inside* the rect
    /// (CSS `box-sizing: border-box` semantics for the painted edge).
    pub border_width: f32,
}

/// One drawable entry in a display list.
#[derive(Clone, Debug, PartialEq)]
pub enum DrawCmd {
    /// Solid-filled rounded rectangle, optionally bordered.
    RoundedRect {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        style: RoundedRect,
    },
    /// A shaped run of glyphs (M3). `(x, y)` is the text box's
    /// logical top-left; glyph pen positions are relative to it.
    /// `color` is linear RGBA (straight, like rect fills); glyph
    /// coverage comes from the atlas texture at draw time.
    TextRun {
        x: f32,
        y: f32,
        /// Shared shaped glyphs (M6.1: behind an `Arc` slice, so
        /// recomposing a frame's display list clones a refcount,
        /// not the glyph run — at 100k text nodes the old per-run
        /// `Vec` clone was a measurable O(N) term by itself).
        glyphs: Arc<[PlacedGlyph]>,
        color: [f32; 4],
    },
}

impl DrawCmd {
    /// The rect this command paints (logical px). For a text run it
    /// is the nominal box origin with zero size — hit-testing text
    /// uses the layout rect, not the display command.
    pub fn bounds(&self) -> (f32, f32, f32, f32) {
        match self {
            DrawCmd::RoundedRect {
                x,
                y,
                width,
                height,
                ..
            } => (*x, *y, *width, *height),
            DrawCmd::TextRun { x, y, .. } => (*x, *y, 0.0, 0.0),
        }
    }
}

/// GPU vertex: full-screen quad corner + position in logical px.
///
/// We emit one 6-vertex quad per command whose position *is* the rect
/// (not a unit quad scaled in-shader): the SDF in the fragment shader
/// needs the rect's own coordinate frame, and big triangles with
/// interpolation are exactly as cheap for 1-100k UI rects.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
pub struct Vertex {
    /// Position in logical pixels.
    pub pos: [f32; 2],
    /// Rect frame passed through to the fragment shader:
    /// center, half-size, corner radius, border width.
    pub center: [f32; 2],
    pub half_size: [f32; 2],
    pub radius: f32,
    pub border_width: f32,
    /// Fill color (linear RGBA 0..=1).
    pub fill: [f32; 4],
    /// Border color (linear RGBA 0..=1); alpha 0 = none.
    pub border_color: [f32; 4],
}

/// Compile a display list (logical px) into vertices.
///
/// `scale` converts logical → physical pixels for the `pos` attribute
/// ONLY. The SDF parameters (center/half-size/radius/border) stay in
/// logical units and the fragment shader reconstructs the signed
/// distance in logical space, so anti-aliasing width is resolution-
/// independent. This split is deliberate: see `pipeline.rs`.
pub fn compile(cmds: &[DrawCmd], scale: f32) -> Vec<Vertex> {
    let mut out = Vec::with_capacity(cmds.len() * 6);
    for cmd in cmds {
        // Text runs compile through the atlas pipeline, not here.
        let DrawCmd::RoundedRect {
            x,
            y,
            width,
            height,
            style,
        } = cmd
        else {
            continue;
        };
        let (x, y, width, height, style) = (*x, *y, *width, *height, *style);
        let (x0, y0) = (x, y);
        let (x1, y1) = (x + width, y + height);
        let center = [x + width * 0.5, y + height * 0.5];
        let half_size = [width * 0.5, height * 0.5];
        let corners = [
            [x0 * scale, y0 * scale],
            [x1 * scale, y0 * scale],
            [x0 * scale, y1 * scale],
            [x1 * scale, y1 * scale],
        ];
        // Two triangles: (0,1,2) (1,3,2) — order irrelevant, no culling.
        for &i in &[0usize, 1, 2, 1, 3, 2] {
            out.push(Vertex {
                pos: corners[i],
                center,
                half_size,
                radius: style.radius,
                border_width: style.border_width,
                fill: style.fill,
                border_color: style.border_color,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rr() -> DrawCmd {
        DrawCmd::RoundedRect {
            x: 10.0,
            y: 20.0,
            width: 100.0,
            height: 50.0,
            style: RoundedRect {
                radius: 8.0,
                fill: [1.0, 0.0, 0.0, 1.0],
                border_color: [0.0, 0.0, 0.0, 1.0],
                border_width: 2.0,
            },
        }
    }

    #[test]
    fn compiles_six_vertices_per_rect() {
        let v = compile(&[rr()], 1.0);
        assert_eq!(v.len(), 6);
    }

    #[test]
    fn scale_applies_to_positions_only() {
        // HiDPI regression guard: at scale 2 the positions double but the
        // SDF frame (center/half-size/radius/border) stays logical, so
        // edges stay crisp at any scale factor.
        let v = compile(&[rr()], 2.0);
        assert_eq!(v[0].pos, [20.0, 40.0]);
        assert_eq!(v[0].center, [60.0, 45.0]);
        assert_eq!(v[0].half_size, [50.0, 25.0]);
        assert_eq!(v[0].radius, 8.0);
        assert_eq!(v[0].border_width, 2.0);
    }

    #[test]
    fn bounds_matches_rect() {
        assert_eq!(rr().bounds(), (10.0, 20.0, 100.0, 50.0));
    }
}
