//! RuSS layout layer (spec §9).
//!
//! **Milestone note:** scaffolded at M0; the Taffy tree mirroring the node
//! tree, dirty marking and text measure functions are M2/M3. Rule from the
//! spec: never rebuild the Taffy tree for a value change — mark only the
//! affected node layout-dirty.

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
