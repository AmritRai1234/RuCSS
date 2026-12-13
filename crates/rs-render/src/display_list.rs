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

/// 2D affine transform (CSS `transform` composite, M7): maps
/// `(x, y) -> (a*x + c*y + e, b*x + d*y + f)` in logical px.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Affine2 {
    pub a: f32,
    pub b: f32,
    pub c: f32,
    pub d: f32,
    pub e: f32,
    pub f: f32,
}

impl Affine2 {
    pub const IDENTITY: Self = Self {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };
    /// `self * other` (apply `other` first, then `self`).
    #[allow(clippy::should_implement_trait)]
    pub fn mul(self, o: Self) -> Self {
        Self {
            a: self.a * o.a + self.c * o.b,
            b: self.b * o.a + self.d * o.b,
            c: self.a * o.c + self.c * o.d,
            d: self.b * o.c + self.d * o.d,
            e: self.a * o.e + self.c * o.f + self.e,
            f: self.b * o.e + self.d * o.f + self.f,
        }
    }
    pub fn apply(&self, x: f32, y: f32) -> (f32, f32) {
        (
            self.a * x + self.c * y + self.e,
            self.b * x + self.d * y + self.f,
        )
    }
    pub fn det(&self) -> f32 {
        self.a * self.d - self.b * self.c
    }
    pub fn inverse(&self) -> Option<Self> {
        let det = self.det();
        if det.abs() < 1e-12 {
            return None;
        }
        let inv = 1.0 / det;
        Some(Self {
            a: self.d * inv,
            b: -self.b * inv,
            c: -self.c * inv,
            d: self.a * inv,
            e: (self.c * self.f - self.d * self.e) * inv,
            f: (self.b * self.e - self.a * self.f) * inv,
        })
    }
    /// ~max singular value: maps 1 logical unit to at most this many
    /// output units, so 1/max ~ 1 device px of AA fringe in local units.
    pub fn max_scale(&self) -> f32 {
        ((self.a * self.a + self.b * self.b).max(self.c * self.c + self.d * self.d)).sqrt()
    }
    pub fn is_identity(&self) -> bool {
        *self == Self::IDENTITY
    }
}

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
        /// Composite transform (M7 fast path): identity for static
        /// nodes. Carried per-command so a transform-only change is a
        /// changed *instance row* on the GPU, never a vertex rebuild.
        /// Maps LAYOUT coords (absolute px) to world coords.
        matrix: Affine2,
        /// World-space clip rect (overflow:hidden ancestors), or
        /// None. Applied at composition, never part of a chunk key.
        clip: Option<(f32, f32, f32, f32)>,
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
        /// Composite transform (M7); identity for static runs.
        matrix: Affine2,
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

/// One instanced rect row (M7): everything about one rounded rect
/// that the fragment shader needs, in a single 128 B GPU row.
/// The unit quad (vertex buffer) never changes; a composite-only
/// animation frame rewrites only changed rows of this buffer.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct RectInstance {
    pub center: [f32; 2],
    pub half_size: [f32; 2],
    pub radius: f32,
    pub border_width: f32,
    pub fill: [f32; 4],
    pub border_color: [f32; 4],
    /// Affine [a,b,c,d,e,f]: world = center + M * (local - center).
    /// The vertex quad is emitted in LOCAL (untransformed) coords, so
    /// the SDF never needs an inverse: the fragment position arrives
    /// in local space by construction and the AA fringe only needs
    /// the matrix's max singular value to stay ~1 physical px.
    pub m: [f32; 6],
    /// Clip: center2, half2, radius, on/off stored as f32 flags.
    pub clip_c: [f32; 2],
    pub clip_h: [f32; 2],
    pub clip_r: f32,
    pub clip_on: f32,
    pub _pad: [f32; 2],
}

/// Compile rect commands into instance rows (text runs skipped:
/// they go through the atlas pipeline with baked matrices).
pub fn compile_instances(cmds: &[DrawCmd]) -> Vec<RectInstance> {
    cmds.iter()
        .filter_map(|cmd| match cmd {
            DrawCmd::RoundedRect {
                x,
                y,
                width,
                height,
                style,
                matrix,
                clip,
            } => {
                // Paint emits rects at their LAYOUT position with a
                // transform about the rect's own center (CSS default
                // origin 50%/50%). Re-base: world = center + M*(p-center),
                // M = matrix's linear part. The vertex quad below is in
                // LOCAL space, so SDF/AA need no inverse matrix.
                let center = [x + width * 0.5, y + height * 0.5];
                let (img_cx, img_cy) = matrix.apply(center[0], center[1]);
                let m = [
                    matrix.a,
                    matrix.b,
                    matrix.c,
                    matrix.d,
                    img_cx - center[0],
                    img_cy - center[1],
                ];
                Some(RectInstance {
                    center,
                    half_size: [width * 0.5, height * 0.5],
                    radius: style.radius,
                    border_width: style.border_width,
                    fill: style.fill,
                    border_color: style.border_color,
                    m,
                    clip_c: clip.map_or([0.0, 0.0], |c| [c.0 + c.2 * 0.5, c.1 + c.3 * 0.5]),
                    clip_h: clip.map_or([0.0, 0.0], |c| [c.2 * 0.5, c.3 * 0.5]),
                    clip_r: 0.0,
                    clip_on: if clip.is_some() { 1.0 } else { 0.0 },
                    _pad: [0.0, 0.0],
                })
            }
            DrawCmd::TextRun { .. } => None,
        })
        .collect()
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
            ..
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
            matrix: Affine2::IDENTITY,
            clip: None,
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
    fn instances_skip_text_and_carry_transform() {
        let cmd = DrawCmd::RoundedRect {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 40.0,
            style: RoundedRect {
                radius: 4.0,
                fill: [1.0, 0.0, 0.0, 1.0],
                border_color: [0.0; 4],
                border_width: 0.0,
            },
            matrix: Affine2 {
                a: 0.5,
                b: 0.0,
                c: 0.0,
                d: 0.5,
                e: 10.0,
                f: 20.0,
            },
            clip: None,
        };
        let inst = compile_instances(&[cmd]);
        assert_eq!(inst.len(), 1);
        assert_eq!(inst[0].center, [50.0, 20.0]);
        // scale 0.5 about center + (10,20): image of center = (35,30) -> e,f = (-15,10)
        assert_eq!(inst[0].m, [0.5, 0.0, 0.0, 0.5, -15.0, 10.0]);
        assert_eq!(std::mem::size_of::<RectInstance>(), 112);
    }

    #[test]
    fn bounds_matches_rect() {
        assert_eq!(rr().bounds(), (10.0, 20.0, 100.0, 50.0));
    }
}
