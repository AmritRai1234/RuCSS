//! M0 acceptance example (spec §12): `cargo run --example rs-window`
//! shows a colored window that resizes (HiDPI included) without crashing.
//!
//! The spec names this example `window`; per the `rs` file-naming rule it
//! is `rs_window.rs` / `--example rs-window`.

use rs::prelude::*;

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

fn main() {
    // Honest stub notice (M0): this window only clears to a solid color.
    // It does NOT render Counter's view — the real `component!` expansion
    // (template + holes + scoped CSS) lands at M8; drawing primitives
    // land at M1 (see examples/rs_card.rs).
    eprintln!(
        "RuSS M0: rs-window — solid clear only; component! is a stub until M8, drawing primitives arrive at M1."
    );
    rs::run(Counter);
}
