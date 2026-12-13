//! Computed-style value types shared by the style engine, layout and
//! paint (spec §8 categories: layout / paint / composite).
//!
//! Colors are stored as linear RGBA (converted once from sRGB at parse
//! time — the GPU pipeline expects linear; see M1 `display_list`).

/// A CSS length in logical pixels, after unit resolution. Percentages
/// stay symbolic until layout knows the containing block.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Length {
    Px(f32),
    Percent(f32),
    /// `auto` (context-dependent: margin auto, width auto, …).
    #[default]
    Auto,
}

impl Length {
    pub const AUTO: Length = Length::Auto;

    pub fn px(v: f32) -> Self {
        Length::Px(v)
    }

    pub fn is_auto(self) -> bool {
        matches!(self, Length::Auto)
    }

    /// Resolve against a definite basis (containing-block size in px).
    /// `Auto` and unresolvable percentages fall back to `auto_value`.
    pub fn resolve(self, basis: Option<f32>, auto_value: f32) -> f32 {
        match self {
            Length::Px(v) => v,
            Length::Percent(p) => basis.map_or(auto_value, |b| b * p / 100.0),
            Length::Auto => auto_value,
        }
    }
}

/// sRGB → linear conversion (single source; renderer's M1 helper is the
/// same formula — this is the canonical one for the style engine).
pub fn srgb_to_linear(c: u8) -> f32 {
    let c = c as f32 / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

pub fn srgb(r: u8, g: u8, b: u8) -> [f32; 3] {
    [srgb_to_linear(r), srgb_to_linear(g), srgb_to_linear(b)]
}

/// Category of a property for dirty propagation (spec §6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PropertyCategory {
    /// Affects layout (width, padding, gap, display, …).
    Layout,
    /// Affects paint only (background, color, border-color, shadow, …).
    Paint,
    /// Composite-only (transform, opacity): no restyle/layout per frame.
    Composite,
    /// Not a rendered property we interpret (custom properties excepted).
    Other,
}
