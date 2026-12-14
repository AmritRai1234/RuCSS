//! M7 example: transitions & animations (`cargo run --example
//! rs-motion`). Everything animates through the same per-frame
//! pipeline — the composite fast path means transform/opacity
//! flights cost zero restyles, zero layouts, zero reshapes and
//! zero display-list fragment rebuilds per frame (tests assert
//! the counters; this demo is the visual half):
//!
//! - hover the card: it lifts (translate + shadow) while its
//!   background shifts — `transition` on several properties at
//!   once, eased `cubic-bezier`;
//! - hover the button and press it: `.btn:active { scale: 0.96 }`
//!   transitions smoothly and hit-testing follows the scaled box
//!   (the scaled corner is still the button; the unscaled corner
//!   sliver is not);
//! - the badge PULSES forever (`@keyframes pulse`, alternate);
//! - the spinner rotates forever (`@keyframes spin`, linear,
//!   infinite) — reduced motion jumps it to its end frame;
//! - the GROW box animates `width` — a layout-affecting,
//!   deliberately expensive animation (one layout pass per
//!   frame, counters in the tests say so honestly);
//! - the bottom block is the documented GROUP-OPACITY ARTIFACT:
//!   `opacity: 0.5` on a parent blends each child independently
//!   (per-primitive alpha, v1), so the two overlapping children
//!   show through each other. Real group opacity needs an
//!   offscreen layer — on the M10 list (docs/deferred.md).
//!
//! `component!` is still the stub until M8, so the tree is
//! hand-built like the other examples; the class-hole toggle on
//! the button exercises the same path a `bind_classes` hole
//! would in M8.

use rs::layout::{NodeArena, NodeId, NodeKind, Pipeline};
use rs::platform::Session;
use rs::prelude::*;
use rs::style::parse_stylesheet;

component! {
    Counter
    state count = 0;
    view {
        box.card {
            text { count }
            button.primary on_click(|| count += 1) { "Press me" }
        }
    }
    style {
        .card { display: flex; gap: 12px; padding: 16px; }
        .primary { background: #4f46e5; transition: background 150ms; }
        .primary:hover { background: #6366f1; }
        .primary:active { scale: 0.96; }
    }
}

const CSS: &str = r#"
.root { display: flex; flex-direction: column; gap: 14px; padding: 20px;
        width: 380px; background: #14151f; color: #e5e7eb; }
.title { font-size: 20px; color: #ffffff; }
.hint { font-size: 12px; color: #8b8fa3; }
.card { background: #1e1f2e; padding: 14px; border-radius: 10px; cursor: pointer;
        transition: background 250ms ease, translate 250ms ease; }
.card:hover { background: #2a2c44; translate: 0px -3px; }
.btn { background: #4f46e5; color: #ffffff; padding: 10px; cursor: pointer;
       transition: scale 120ms ease-out, background 150ms; }
.btn:hover { background: #6366f1; }
.btn:active { background: #3730a3; scale: 0.96; }
.row { display: flex; flex-direction: row; gap: 14px; align-items: flex-start; }
.badge { background: #f59e0b; color: #111111; padding: 8px; border-radius: 8px;
         animation: pulse 900ms ease-in-out infinite alternate; }
@keyframes pulse { from { scale: 1; } to { scale: 1.18; } }
.spinwrap { padding: 6px; }
.spinner { width: 26px; height: 26px; background: #38bdf8; border-radius: 6px;
           animation: spin 1200ms linear infinite; }
@keyframes spin { from { rotate: 0deg; } to { rotate: 360deg; } }
.grow { background: #22c55e; height: 22px; border-radius: 6px; width: 60px;
        transition: width 900ms ease-in-out; }
.grow:hover { width: 220px; }
.group { background: #000000; padding: 10px; }
.gtitle { font-size: 12px; color: #8b8fa3; }
.ghost { opacity: 0.5; position: relative; width: 180px; height: 46px;
         background: #3b3f66; }
.ga { width: 110px; height: 36px; background: #ef4444; }
.gb { width: 110px; height: 36px; background: #3b82f6; margin-left: 55px; margin-top: -18px; }
"#;

fn el<'a>(
    arena: &mut NodeArena,
    tag: &'a str,
    classes: &[&'a str],
    parent: Option<NodeId>,
) -> NodeId {
    arena.create(NodeKind::element(tag).with_classes(classes), parent)
}

fn txt(arena: &mut NodeArena, s: &str, parent: NodeId) {
    arena.create(NodeKind::Text(s.to_string()), Some(parent));
}

fn main() {
    let mut a = NodeArena::new();
    let root = el(&mut a, "div", &["root"], None);
    let title = el(&mut a, "div", &["title"], Some(root));
    txt(&mut a, "M7 motion", title);

    let card = el(&mut a, "div", &["card"], Some(root));
    txt(&mut a, "hover: lifts + brightens", card);

    let btn = el(&mut a, "button", &["btn"], Some(root));
    txt(&mut a, "press: scale 0.96", btn);

    let row = el(&mut a, "div", &["row"], Some(root));
    let badge = el(&mut a, "div", &["badge"], Some(row));
    txt(&mut a, "PULSE", badge);
    let spinwrap = el(&mut a, "div", &["spinwrap"], Some(row));
    el(&mut a, "div", &["spinner"], Some(spinwrap));
    let grow = el(&mut a, "div", &["grow"], Some(row));

    let hint = el(&mut a, "div", &["hint"], Some(root));
    txt(
        &mut a,
        "hover GROW: width is layout (slow path, honestly)",
        hint,
    );

    let group = el(&mut a, "div", &["group"], Some(root));
    let gtitle = el(&mut a, "div", &["gtitle"], Some(group));
    txt(
        &mut a,
        "group opacity artifact (per-primitive alpha, v1):",
        gtitle,
    );
    let ghost = el(&mut a, "div", &["ghost"], Some(group));
    el(&mut a, "div", &["ga"], Some(ghost));
    el(&mut a, "div", &["gb"], Some(ghost));

    let (rules, warnings, keyframes) = parse_stylesheet(CSS, "rs-motion.css");
    for w in &warnings {
        eprintln!("rs-motion css: {w:?}");
    }
    let mut pipe = Pipeline::new(a, rules);
    pipe.set_keyframes(keyframes);
    // Reduced motion is a manual flag in v1 (winit exposes no OS
    // setting): flip this to `true` to see animations jump to
    // their end frames instead of flying.
    pipe.set_reduced_motion(false);
    let _ = (btn, grow, card);

    let session = Session::new(pipe);
    eprintln!(
        "RuSS M7: rs-motion — transitions, keyframes, composite fast path (real component! lands at M8)."
    );
    rs::run_interactive(Counter, session);
}
