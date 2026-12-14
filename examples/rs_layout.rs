//! M2 example: a hand-built node tree styled by a real CSS string,
//! laid out by Taffy, painted through the M1 wgpu pipeline.
//!
//! The tree is built by hand at M2 (the `component!` macro builds it
//! at M8) but uses the exact node/style/layout/paint types the macro
//! will emit — that is the point of the M2 node-tree design.
//!
//! Honest stub note: the "Counter" component exists only because
//! `component!` is a stub until M8 — this window shows
//! CSS+layout+paint output, not a component. Text nodes render since
//! M3 in the `rs-text` example; this example stays rects-only by
//! design (the M2 regression check; hover has no effect until M6
//! wires pointer state).

use std::sync::Arc;

use rs::layout::{NodeArena, NodeKind, compute_layout, compute_styles, paint_snapshot};
use rs::style::parse_stylesheet;

const CSS: &str = r#"
.card {
    display: flex;
    gap: 12px;
    padding: 16px;
    width: 400px;
    background: #302f4e;
    border-radius: 12px;
    border: 2px solid #4f46e5;
}
.item {
    width: 100px;
    height: 40px;
    background: #4f46e5;
    border-radius: 8px;
}
.item:hover { background: #818cf8; }
"#;

fn scene(
    w: f32,
    h: f32,
    engine: &mut rs::render::text::TextEngine,
) -> Vec<rs::render::display_list::DrawCmd> {
    let mut arena = NodeArena::new();
    let root = arena.create(NodeKind::element("div").with_classes(&["card"]), None);
    for _ in 0..3 {
        arena.create(NodeKind::element("div").with_classes(&["item"]), Some(root));
    }
    let (rules, warnings, _kf) = parse_stylesheet(CSS, "rs_layout.css");
    for warning in &warnings {
        eprintln!("{warning}");
    }
    let styles = compute_styles(&arena, &rules);
    // Lay out at the card's natural size, then translate every rect so
    // the card is centred in the window. (A real centering wrapper is
    // M6+ territory; the layout test asserts untranslated geometry.)
    let laid = compute_layout(&arena, &styles, engine, (w, h));
    let (ox, oy) = (
        ((w - laid.root_size.0) / 2.0).max(0.0),
        ((h - laid.root_size.1) / 2.0).max(0.0),
    );
    let mut cmds = paint_snapshot(&arena, &styles, &laid.rects, engine);
    for cmd in &mut cmds {
        match cmd {
            rs::render::display_list::DrawCmd::RoundedRect { x, y, .. }
            | rs::render::display_list::DrawCmd::TextRun { x, y, .. } => {
                *x += ox;
                *y += oy;
            }
        }
    }
    cmds
}

fn main() {
    eprintln!(
        "RuSS M2: rs-layout — CSS + Taffy + paint snapshot (text arrives M3, component! is a stub until M8)."
    );
    rs::prelude::component! {
    Counter
        state count = 0;
        view { box.card { text { count } } }
        style { .card { display: flex; } }
    }
    rs::run_with_scene(Counter, Arc::new(scene));
}
