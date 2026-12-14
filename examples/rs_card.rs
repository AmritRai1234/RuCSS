//! M1 acceptance example (spec §12): `cargo run --example rs-card`
//! draws a card with a rounded border, rendered on demand (idle CPU ≈ 0).
//!
//! The card is centered in the window and re-centers on resize. Borders
//! and radii are authored in logical pixels; try it on a HiDPI display —
//! the SDF edges stay crisp at any scale factor (M1 HiDPI instruction).
//!
//! This is a hand-built display list (no node tree until M2, no
//! `component!` expansion until M8) — it demonstrates the renderer, not
//! the component system. `rs-window` remains the honest M0 stub demo.

use std::sync::Arc;

use rs::prelude::*;
use rs::render::{DrawCmd, RoundedRect};

component! {
    Counter
    state count = 0;
    view {
        box.card {
            text { count }
            button.primary on_click(|| count += 1) { "Add" }
        }
    }
    style {
        .card { display: flex; gap: 12px; padding: 16px; }
        .primary { background: #4f46e5; transition: background 150ms; }
        .primary:hover { background: #6366f1; }
        .primary:active { scale: 0.96; }
    }
}

/// sRGB hex → linear RGBA (the pipeline composites in linear space).
fn srgb(hex: (u8, u8, u8)) -> [f32; 4] {
    let lin = |c: u8| {
        let c = c as f32 / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    [lin(hex.0), lin(hex.1), lin(hex.2), 1.0]
}

fn card_scene(w: f32, h: f32, _engine: &mut rs::render::text::TextEngine) -> Vec<DrawCmd> {
    // Card: 320x180 logical px, centered, 16px radius, 2px border.
    let cw = 320.0f32;
    let ch = 180.0f32;
    let x = ((w - cw) / 2.0).max(0.0);
    let y = ((h - ch) / 2.0).max(0.0);

    // Button inside the card: bottom-right, spec §3 accent colors.
    let bw = 120.0f32;
    let bh = 40.0f32;
    let bx = x + cw - bw - 16.0;
    let by = y + ch - bh - 16.0;

    vec![
        DrawCmd::RoundedRect {
            x,
            y,
            width: cw,
            height: ch,
            style: RoundedRect {
                radius: 16.0,
                fill: srgb((0x1e, 0x1f, 0x2e)),
                border_color: srgb((0x4f, 0x46, 0xe5)),
                border_width: 2.0,
            },
            matrix: rs::render::Affine2::IDENTITY,
            clip: None,
        },
        DrawCmd::RoundedRect {
            x: bx,
            y: by,
            width: bw,
            height: bh,
            style: RoundedRect {
                radius: 10.0,
                fill: srgb((0x4f, 0x46, 0xe5)),
                border_color: [0.0, 0.0, 0.0, 0.0],
                border_width: 0.0,
            },
            matrix: rs::render::Affine2::IDENTITY,
            clip: None,
        },
    ]
}

fn main() {
    eprintln!(
        "RuSS M1: rs-card — SDF rounded card + button (hand-built display list; component! stub until M8)."
    );
    rs::run_with_scene(Counter, Arc::new(card_scene));
}
