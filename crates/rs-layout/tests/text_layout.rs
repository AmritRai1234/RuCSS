//! M3 numeric text tests: wrapping at several widths, resize
//! reflow, narrow invalidation (the `shaping_runs` counter must not
//! move for unchanged text), and the CSS font properties
//! (font-size/weight, line-height, letter-spacing, text-align,
//! color+inheritance) — all through the real cascade → Taffy measure
//! → paint path with the bundled Inter.
use std::collections::HashMap;
use std::sync::Mutex;

use rs_layout::{
    LayoutTextEngine, NodeArena, NodeId, NodeKind, compute_layout, compute_styles, paint_snapshot,
};
use rs_render::instrumentation::shaping_runs;
use rs_style::parse::parse_stylesheet;

// shaping_runs is process-global; serialize every test in this
// binary that shapes text so deltas are honest.
static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

const SENTENCE: &str = "the quick brown fox jumps over the lazy dog";

/// Root (block) containing one text leaf. Font properties are set on
/// the root and inherit into the text node (the CSS model).
fn block_with_text(
    css: &str,
    text: &str,
) -> (
    NodeArena,
    HashMap<NodeId, rs_style::computed::ComputedStyle>,
    NodeId,
    NodeId,
) {
    let mut a = NodeArena::new();
    let root = a.create(NodeKind::element("div").with_classes(&["case"]), None);
    let label = a.create(NodeKind::Text(text.to_string()), Some(root));
    let (rules, w) = parse_stylesheet(css, "text.css");
    assert!(w.is_empty(), "{w:?}");
    let styles = compute_styles(&a, &rules);
    (a, styles, root, label)
}

#[test]
fn wrapping_line_counts_and_heights_at_several_widths() {
    let _s = serial();
    // One line at 600px, two at 200px, more at 120px. line-height
    // 19.2px (= 1.2 * 16px) so height = lines * 19.2 exactly.
    for (width, expect_lines) in [(600.0, 1usize), (200.0, 2), (120.0, 4)] {
        let (a, styles, _root, label) = block_with_text(
            ".case{font-size:16px;line-height:19.2px;color:#ffffff}",
            SENTENCE,
        );
        let mut engine = LayoutTextEngine::new();
        let laid = compute_layout(&a, &styles, &mut engine, (width, 600.0));
        let r = laid.rects[&label];
        let lines = (r.height / 19.2).round() as usize;
        assert_eq!(lines, expect_lines, "width {width}: rect {r:?}");
        assert!(
            (r.height - expect_lines as f32 * 19.2).abs() < 0.2,
            "height {}",
            r.height
        );
        assert!(
            (r.width - width).abs() < 0.5,
            "block text stretches: {}",
            r.width
        );
    }
}

#[test]
fn resize_reflow_reshapes_only_at_new_width() {
    let _s = serial();
    let (a, styles, _root, label) = block_with_text(
        ".case{font-size:16px;line-height:19.2px;color:#ffffff}",
        SENTENCE,
    );
    let mut engine = LayoutTextEngine::new();
    let wide = compute_layout(&a, &styles, &mut engine, (600.0, 600.0));
    let after_wide = shaping_runs();
    // Identical re-layout: cache hits only, counter must not move.
    let _again = compute_layout(&a, &styles, &mut engine, (600.0, 600.0));
    assert_eq!(
        shaping_runs(),
        after_wide,
        "unchanged text must not reshape"
    );
    // Resize: new constraint, new shape, taller block.
    let narrow = compute_layout(&a, &styles, &mut engine, (120.0, 600.0));
    assert!(shaping_runs() > after_wide, "new width must reshape");
    assert!(
        narrow.rects[&label].height > wide.rects[&label].height,
        "reflow grows height: {} vs {}",
        narrow.rects[&label].height,
        wide.rects[&label].height
    );
    // And the new width is now cached too.
    let after_narrow = shaping_runs();
    let _n2 = compute_layout(&a, &styles, &mut engine, (120.0, 600.0));
    assert_eq!(shaping_runs(), after_narrow);
}

#[test]
fn font_weight_and_letter_spacing_widen_text() {
    let _s = serial();
    let mut a = NodeArena::new();
    let root = a.create(NodeKind::element("div").with_classes(&["row"]), None);
    let plain = a.create(
        NodeKind::element("div").with_classes(&["plain"]),
        Some(root),
    );
    let plain_t = a.create(NodeKind::Text("Hello world".to_string()), Some(plain));
    let bold = a.create(NodeKind::element("div").with_classes(&["bold"]), Some(root));
    let bold_t = a.create(NodeKind::Text("Hello world".to_string()), Some(bold));
    let spaced = a.create(
        NodeKind::element("div").with_classes(&["spaced"]),
        Some(root),
    );
    let spaced_t = a.create(NodeKind::Text("Hello world".to_string()), Some(spaced));
    let css = ".row{display:flex} \
               .plain{font-size:16px} \
               .bold{font-size:16px;font-weight:700} \
               .spaced{font-size:16px;letter-spacing:3px}";
    let (rules, w) = parse_stylesheet(css, "w.css");
    assert!(w.is_empty(), "{w:?}");
    let styles = compute_styles(&a, &rules);
    let mut engine = LayoutTextEngine::new();
    let laid = compute_layout(&a, &styles, &mut engine, (800.0, 600.0));
    let w_plain = laid.rects[&plain_t].width;
    let w_bold = laid.rects[&bold_t].width;
    let w_spaced = laid.rects[&spaced_t].width;
    assert!(w_bold > w_plain + 0.5, "bold {w_bold} > plain {w_plain}");
    assert!(
        w_spaced > w_plain + 10.0,
        "letter-spacing {w_spaced} >> plain {w_plain}"
    );
}

#[test]
fn line_height_multiplier_scales_block_height() {
    let _s = serial();
    for (mult, expect_h) in [(1.0f32, 16.0f32), (2.0, 32.0)] {
        let (a, styles, _root, label) = block_with_text(
            &format!(".case{{font-size:16px;line-height:{mult};color:#ffffff}}"),
            "one line",
        );
        let mut engine = LayoutTextEngine::new();
        let laid = compute_layout(&a, &styles, &mut engine, (600.0, 600.0));
        let h = laid.rects[&label].height;
        assert!(
            (h - expect_h).abs() < 0.2,
            "line-height {mult}: height {h} != {expect_h}"
        );
    }
}

#[test]
fn text_align_offsets_first_glyph_and_color_inherits() {
    let _s = serial();
    let first_x = |align: &str| -> (f32, [f32; 4]) {
        let (a, styles, _root, _label) = block_with_text(
            &format!(".case{{width:300px;text-align:{align};color:#ff0044}}"),
            "Hi",
        );
        let mut engine = LayoutTextEngine::new();
        let laid = compute_layout(&a, &styles, &mut engine, (800.0, 600.0));
        let cmds = paint_snapshot(&a, &styles, &laid.rects, &mut engine);
        let run = cmds.iter().find_map(|c| match c {
            rs_render::DrawCmd::TextRun { glyphs, color, .. } => Some((glyphs[0].x, *color)),
            _ => None,
        });
        run.expect("text run painted")
    };
    let (x_start, color) = first_x("left");
    let (x_center, _) = first_x("center");
    let (x_end, _) = first_x("right");
    assert!(x_start.abs() < 0.5, "left aligns at 0: {x_start}");
    assert!(
        x_center > x_start + 50.0 && x_center < x_end,
        "center {x_center} between {x_start}..{x_end}"
    );
    assert!(x_end > 200.0, "right near box edge: {x_end}");
    // Inherited crimson reaches the text run (linearized srgb).
    assert!(
        color[0] > 0.99 && color[1] < 0.01 && color[2] < 0.1,
        "color {color:?}"
    );
}
