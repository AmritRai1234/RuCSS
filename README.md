# RuCSS

A CSS-first native UI framework in Rust — **no browser, no DOM, no
JavaScript engine**. UI is written in Rust, styled with a CSS subset, laid
out with [Taffy](https://github.com/DioxusLabs/taffy), and drawn directly
on the GPU via [wgpu](https://wgpu.rs).

State, view and style live together in one `component!` macro:

```rust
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

fn main() {
    rs::run(Counter);
}
```

> **Naming rule:** the project is **RuSS**; every file/crate/example is
> named `rs*` (crates `rs`, `rs-macro`, `rs-reactive`, …; example
> `rs-window`). The original placeholder name "Styleforge" from the build
> specification is retired.

## Status

Built milestone-by-milestone from
[`CSS-First Rust UI Framework Build Specification.md`](CSS-First%20Rust%20UI%20Framework%20Build%20Specification.md)
(see its §12). **M0 (workspace + window), M1 (SDF drawing primitives,
instrumentation counters, HiDPI), M2 (CSS style engine + Taffy layout)
and M3 (text: bundled Inter, cosmic-text shaping, physical-size glyph
atlas) are done, plus the M3.1 follow-ups (bounded LRU shaping cache,
per-instance shaping counter, offscreen pixel-test harness, line-break
diagnosis in `decisions.md`) and M4 (CSS hot reload: directory watcher
+ debounce, event-loop wake with no polling, diff restyle — color edits
are paint-only with zero layout passes — two-level errors with an
overlay, `notify` behind the `hot-reload` feature), M4.1 (pixel-probe
suite incl. software-adapter run, CI workflow), M4.2 (text-width
"bias" traced to the Chromium harness measuring fallback fonts —
fixed and retracted), and M5 (reactive core: thread-local
Signal/Memo/Effect with glitch-free Clean/Check/Dirty marking,
persistent Taffy tree differentially fuzzed against the rebuild
reference, local-coordinate paint fragments, and a frame pipeline
whose counters prove one write = one reshape/restyle/layout-path/
fragment/frame), and M6 (input + interaction: synthetic injection
through the same dispatch as winit, hit-testing with z-order/clip/
pointer-events/disabled, coalesced hover, capture clicks, bubbling
with `stop_propagation` in one batch, Tab focus with
`:focus-visible`, grapheme-cluster text editing with caret blink on a
timer wake, CSS `cursor:` through winit — all counter-asserted in
`crates/rs-layout/tests/input.rs`), and M6.1 (incremental display
list: per-node paint chunks rebuilt only when dirty, glyph runs
shared behind `Arc`, composite changes update per-node uniforms with
zero chunk rebuilds, one compose per frame, and a persistent-Taffy
measure-stable fast path — structural cost flat at 1k/10k/100k,
release wall-clock 0.032/0.249/7.73 ms per change vs
0.52/17.6/248 ms before), and M7 (transitions + keyframes on an
injectable stepped clock: CSS easing incl. cubic-bezier/steps,
interruption from the current interpolated value, reloads snap,
composite-only flights with zero restyle/layout/reshape/fragment
rebuilds per frame, inverse-transform hit testing, a persistent
instanced GPU renderer uploading only changed instance rows —
1000 animated nodes ≈ 2.1 ms pipeline CPU/frame, 112 B/node/frame,
1 upload, 0 buffer rebuilds; text still full-recompiles per scene).
`component!`
macro above is still a stub — real expansion lands at M8. M2 parses
real CSS with lightningcss (error
recovery: unknown properties warn with file/line and styling
continues), matches selectors via parcel_selectors/Servo lineage,
cascades with specificity/order/inheritance/`var()`, and lays out with
Taffy — verified numerically against a Chromium
`getBoundingClientRect()` reference (19 cases in `tests-references/`)
in tests, not by screenshot. M3 shapes text through Taffy's measure
function with a per-constraint cache (counter-proven narrow
invalidation) and rasterizes glyphs at physical pixel size. M5's
pipeline (`crates/rs-layout/src/pipeline.rs`) wires signals to
text/class holes: an equal write changes nothing, and a changing
write reshapes/rebuilds only its own node — proven by exact-count
acceptance tests (990+ static nodes untouched) and a
signal→display-list benchmark.

| Crate | Role | Milestone |
|---|---|---|
| `rs` | Public crate, prelude + re-exports | M0 |
| `rs-macro` | `component!` proc-macro | stub → M8/M9 |
| `rs-reactive` | Signals, memos, effects (thread-local runtime) | M5 |
| `rs-style` | CSS parse, selector match, computed style | M2 |
| `rs-layout` | Taffy integration: persistent tree, chunked paint cache, dirty pipeline, input dispatch | M2→M6.1 |
| `rs-render` | Display list, wgpu renderer, text | M0 clear → M1+ |
| `rs-platform` | winit window, event loop, `Session` (owns the pipeline) | M0→M6 |
| `rs-dev` | Hot-reload watcher (dev feature only) | M4/M9 |

Design choices made along the way are recorded in
[`docs/decisions.md`](docs/decisions.md); deferred features in
[`docs/deferred.md`](docs/deferred.md).

## Run the examples

```sh
cargo run --example rs-window   # M0: solid-color window (honest stub demo)
cargo run --example rs-card     # M1: SDF rounded card + button, idle = 0% CPU
cargo run --example rs-layout   # M2: CSS string -> cascade -> Taffy -> paint
cargo run --example rs-text     # M3: styled text, wrap/reflow, sharp at 2x
cargo run --example rs-hot      # M4: edit examples/hot.css live (color=paint-only, padding=relayout, broken syntax=overlay + last good kept)
cargo run --example rs-form     # M6: hover/press/focus/caret, disabled button, text field (try Tab, typing, emoji backspace)
cargo run --example rs-motion   # M7: transitions, keyframes pulse/spinner, press-scale, group-opacity artifact
cargo test                      # workspace unit tests
cargo clippy --all-targets -- -D warnings && cargo fmt --check
```

> **App authors: keep `panic = "unwind"`** (the default). The reactive
> core catches handler/effect panics via `catch_unwind` and marks the
> effect failed; under `panic = "abort"` a handler panic kills the
> whole app. The workspace sets no panic profile (default unwind);
> CI fails if any `Cargo.toml` sets `abort` (see `docs/decisions.md`, M6).

## Design principles (spec §15)

1. **CSS is the styling language**, parsed with a real parser.
2. **Rust is the logic language** — CSS never gains loops or data access.
3. **One macro, one file per component.**
4. **Fine-grained reactivity**, not a virtual DOM: static parts are built
   once; only dependent holes update.
5. **Skip work by default**: no change ⇒ no restyle, layout, paint or frame.
6. **Scoped styles**: class names never leak between components.
7. **Keep the last good version on errors** with an overlay, never crash.
8. **Taffy for layout, wgpu for rendering.**
