//! M3 example: real text nodes through the full pipeline — CSS font
//! properties (size/weight/line-height/letter-spacing/align/color),
//! Taffy measure via cosmic-text shaping of the bundled Inter,
//! paint as `TextRun`s, glyphs rasterized at physical size into the
//! GPU atlas.
//!
//! The window shows: a card with a heading, a wrapped paragraph,
//! and a button label. Resize the window: the paragraph reflows
//! (reshape only at the new width — see `docs/decisions.md` M3).
//! The `component!` invocation is still the honest M0 stub until
//! M8; the tree here is hand-built exactly as the macro will build
//! it. Run it and eyeball text sharpness at your display's scale
//! factor (>1x looks blurry if physical-size rasterization regresses).

use std::sync::Arc;

use rs::layout::{NodeArena, NodeKind, compute_layout, compute_styles, paint_snapshot};
use rs::style::parse_stylesheet;

const CSS: &str = r#"
.card {
    width: 420px;
    padding: 24px;
    background: #232946;
    border-radius: 16px;
    color: #fffffe;
}
.heading {
    font-size: 28px;
    font-weight: 700;
    line-height: 34px;
    letter-spacing: 0.5px;
    margin-bottom: 10px;
}
.body {
    font-size: 16px;
    line-height: 24px;
    color: #b8c1ec;
    margin-bottom: 16px;
}
.button {
    font-size: 15px;
    font-weight: 700;
    background: #eebbc3;
    color: #232946;
    border-radius: 999px;
    padding: 8px 20px;
    text-align: center;
}
"#;

fn scene(
    w: f32,
    h: f32,
    engine: &mut rs::render::text::TextEngine,
) -> Vec<rs::render::display_list::DrawCmd> {
    let mut arena = NodeArena::new();
    let card = arena.create(NodeKind::element("div").with_classes(&["card"]), None);
    let heading = arena.create(
        NodeKind::element("div").with_classes(&["heading"]),
        Some(card),
    );
    arena.create(
        NodeKind::Text("Text, shaped on the GPU".to_string()),
        Some(heading),
    );
    let body = arena.create(NodeKind::element("div").with_classes(&["body"]), Some(card));
    arena.create(
        NodeKind::Text(
            "This paragraph wraps at the card's width. Resize the window and it reflows — \
             shaping results are cached per text, font and width, so only the changed \
             constraint reshapes. Glyphs rasterize at physical pixel size: sharp at 2x."
                .to_string(),
        ),
        Some(body),
    );
    let button = arena.create(
        NodeKind::element("div").with_classes(&["button"]),
        Some(card),
    );
    arena.create(NodeKind::Text("Add".to_string()), Some(button));

    let (rules, warnings, _kf) = parse_stylesheet(CSS, "rs_text.css");
    for warning in &warnings {
        eprintln!("{warning}");
    }
    let styles = compute_styles(&arena, &rules);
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
        "RuSS M3: rs-text — bundled Inter (OFL), cosmic-text measure+paint, physical-size glyph atlas. component! real impl is M8."
    );
    rs::prelude::component! {
    Counter
        state count = 0;
        view { box.card { text { count } } }
        style { .card { display: block; } }
    }
    rs::run_with_scene(Counter, Arc::new(scene));
}
