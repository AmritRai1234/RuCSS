//! M6 example: input and interaction states through `Pipeline` +
//! `Session` (`cargo run --example rs-form`). The whole M6 surface
//! in one window:
//!
//! - hover / press / release restyle through CSS only
//!   (`.btn:hover`, `.btn:active`, `input.field:focus`);
//! - Tab / Shift-Tab focus in DOM order, skipping the disabled
//!   button; keyboard focus shows the `:focus-visible` amber ring,
//!   mouse focus does not; Enter/Space activate the focused button;
//! - a disabled button that never takes events (`cursor: not-allowed`);
//! - a text field: click to place the caret, type, Backspace/Delete,
//!   arrows, Home/End, grapheme-aware deletion (emoji/accented
//!   clusters go whole), shift-arrows + click-drag selection, and a
//!   blinking caret on a 500 ms timer wake (0% idle CPU otherwise);
//! - CSS `cursor:` applied through winit (pointer / text /
//!   not-allowed / default by target).
//!
//! The counter button bumps a `Signal<i32>` whose text hole live-
//! updates the count label (one write = one reshape, M5 numbers).
//! `component!` is still the stub until M8, so the tree is
//! hand-built like the other examples.

use rs::layout::input::MouseButton;
use rs::layout::{NodeArena, NodeKind, Pipeline};
use rs::platform::Session;
use rs::prelude::*;

component! {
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

const CSS: &str = r#"
.root { display: flex; flex-direction: column; gap: 12px; padding: 20px;
        width: 360px; background: #14151f; color: #e5e7eb; }
.title { font-size: 20px; color: #ffffff; }
.count { font-size: 16px; color: #a5b4fc; }
.btn { background: #4f46e5; color: #ffffff; padding: 10px; cursor: pointer; }
.btn:hover { background: #6366f1; }
.btn:disabled { background: #3f3f46; color: #71717a; cursor: not-allowed; }
.btn:focus-visible { border-color: #f59e0b; border-width: 2px; }
.btn:focus { background: #4338ca; }
.btn:active { background: #3730a3; }
input.field { background: #1e1f2e; color: #ffffff; padding: 8px;
              width: 280px; cursor: text; border-color: #2e2f45; border-width: 1px; }
input.field:focus { border-color: #f59e0b; border-width: 2px; }
.hint { font-size: 12px; color: #8b8fa3; }
"#;

fn main() {
    // Reactive runtime must be installed on this thread before any
    // Signal/Effect exists (deferred flush: the pipeline flushes
    // once per frame, never mid-handler per write).
    let _guard = rs::reactive::install_runtime();
    rs::reactive::set_defer_flush(true);

    let mut a = NodeArena::new();
    let root = a.create(NodeKind::element("div").with_classes(&["root"]), None);
    let title = a.create(
        NodeKind::element("div").with_classes(&["title"]),
        Some(root),
    );
    a.create(NodeKind::Text("Form input (M6)".into()), Some(title));

    let count_label = a.create(
        NodeKind::element("div").with_classes(&["count"]),
        Some(root),
    );
    let count_text = a.create(NodeKind::Text("0".into()), Some(count_label));

    let btn = a.create(
        NodeKind::element("button").with_classes(&["btn"]),
        Some(root),
    );
    a.create(NodeKind::Text("Add one".into()), Some(btn));

    let btn2 = a.create(
        NodeKind::element("button").with_classes(&["btn"]),
        Some(root),
    );
    a.create(NodeKind::Text("Disabled".into()), Some(btn2));
    if let Some(n) = a.get_mut(btn2) {
        n.interaction.disabled = true;
    }

    let field = a.create(
        NodeKind::element("input").with_classes(&["field"]),
        Some(root),
    );
    let field_text = a.create(NodeKind::Text("type here".into()), Some(field));

    let hint = a.create(NodeKind::element("div").with_classes(&["hint"]), Some(root));
    a.create(
        NodeKind::Text(
            "Tab moves focus; Enter/Space press. Click the field and type —\n\
             emoji and accented letters delete as one cluster."
                .into(),
        ),
        Some(hint),
    );

    let (rules, warnings, _kf) = rs::style::parse_stylesheet(CSS, "rs-form.css");
    for w in &warnings {
        eprintln!("rs-form css warning: {w}");
    }
    let mut pipe = Pipeline::new(a, rules);

    // Counter signal + its text hole (M5 bind_text).
    let count = Signal::new(0i32);
    let _count_hole = pipe.bind_text(count_text, count);
    let _ = count_label;

    // Text field two-way binding (typing writes the signal).
    let name = Signal::new("type here".to_string());
    pipe.bind_field(field, name.clone());

    // Handlers run inside ONE reactive batch per event phase
    // (input.rs bubble) — the signal write flushes at frame().
    let c = count;
    pipe.input.borrow_mut().on_click(btn, move |_ev| {
        c.update(|n| *n += 1);
    });
    pipe.input.borrow_mut().on_click(btn2, |_ev| {
        eprintln!("rs-form: disabled button fired (bug)");
    });
    let n = name.clone();
    pipe.input.borrow_mut().on_input(field, move |ev| {
        let _ = ev;
        eprintln!("rs-form: field now {:?}", n.peek());
    });
    // Pointer press diagnostics on the primary button (hover/press
    // feel is the M6 visual check — keep the log one-liner honest).
    pipe.input.borrow_mut().on_pointer_press(btn, |_ev| {
        let _ = MouseButton::Left;
        eprintln!("rs-form: button pressed");
    });

    let _ = field_text;
    let session = Session::new(pipe);
    eprintln!(
        "RuSS M6: rs-form — hover/press/focus/caret via Pipeline+Session (real component! lands at M8)."
    );
    rs::run_interactive(Counter, session);
}
