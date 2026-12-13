# CSS-First Rust UI Framework: Build Specification

*Working name: **Styleforge** (placeholder, rename freely). A spec to hand to an AI coding assistant.*

## 1. Instructions for the AI builder

You are building a native UI framework in Rust. Read this whole document before writing code. Work **milestone by milestone** (Section 12). Do not skip ahead. After each milestone, make sure everything compiles, tests pass, and the milestone's acceptance criteria are met before starting the next.

Rules:

- Keep dependencies to the ones listed unless you have a strong reason. Explain any addition.
- Prefer small, readable modules over clever abstractions.
- Every milestone must end with a runnable example in `examples/`.
- When a design choice is unclear, choose the simplest option, write a short note in `docs/decisions.md`, and continue.
- Never silently drop features. If something is deferred, list it in `docs/deferred.md`.

## 2. Vision

A UI framework with **no browser, no DOM, no JavaScript engine**. UI is written in Rust, styled with a **CSS subset**, laid out with a Rust layout engine, and drawn directly on the **GPU via wgpu**.

The core idea: **CSS stays simple and does the look, layout, states and animation. Rust does the logic.** Both live in **one file, one macro**.

### Goals

1. One `component!` macro that holds state, view, and style together.
2. Real CSS syntax for styling, parsed at runtime in dev (for hot reload) and at compile time in release.
3. **Instant hot reload** for style and view edits, with state preserved.
4. **Fine-grained reactivity**: a component part updates only when a value it depends on changes. Otherwise nothing happens.
5. GPU-accelerated rendering. If nothing changed, no frame is drawn.
6. Small, fast, low memory.

### Non-goals (for v1)

- Full CSS compatibility (no floats, no tables, no `@media` print, no `!important` wars).
- Web targets or HTML output.
- Accessibility tree and IME (planned later, see Section 14).
- Mobile (desktop first: Windows, macOS, Linux).

## 3. The developer experience (target API)

This is the exact syntax the framework must support. It is the primary acceptance test.

```rust
use styleforge::prelude::*;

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
    styleforge::run(Counter);
}
```

The macro defines a component. The component name comes from an optional header, for example `component! Counter { ... }`, or from the enclosing module or file name. Pick one approach and document it.

### Macro blocks

| Block | Purpose |
| --- | --- |
| `state name = expr;` | Declares a reactive signal. Reading it inside `view` creates a subscription. |
| `memo name = expr;` | Derived value, recomputed only when its dependencies change. |
| `fn name(...) { ... }` | Normal Rust helper functions that can read and write state. |
| `view { ... }` | The element tree. |
| `style { ... }` | Scoped CSS. |

### View syntax

- `tag.class1.class2 { children }`: element with classes.
- `tag.class attr(value) { ... }`: attributes and event handlers in call-like form, e.g. `on_click(|| ...)`.
- `text { expr }` or `text { "literal" }`: text node. An expression creates a reactive hole.
- Built-in tags for v1: `box`, `text`, `button`, `input`, `image`, `scroll`.
- Control flow: `if cond { ... } else { ... }` and `for item in list { ... }` inside `view`. These must be reactive too.
- Child components are used by name: `Counter {}`, `Card(title: "Hi") { ... }`.

## 4. Architecture overview

```
component! macro (proc-macro crate)
   │  splits into: template (static) + holes (dynamic Rust) + style text
   ▼
Runtime
   ├─ Reactive core ........ signals, memos, effects
   ├─ Node tree ............ element/text nodes, built once from the template
   ├─ Style engine ......... parse CSS, match selectors, compute styles
   ├─ Layout ............... Taffy (flexbox, grid, block)
   ├─ Paint ................ build a display list from laid-out nodes
   └─ Renderer ............. wgpu (and/or Vello) draws the display list
   ▲
Platform layer (winit): window, input events, frame scheduling
   │
Dev tools (dev builds only): file watcher, template swapper, error overlay
```

### Cargo workspace layout

```
styleforge/
├─ crates/
│  ├─ styleforge/           # public crate, re-exports the prelude
│  ├─ styleforge-macro/     # proc-macro: component!
│  ├─ styleforge-reactive/  # signals, memos, effects
│  ├─ styleforge-style/     # CSS parse, selector match, computed style
│  ├─ styleforge-layout/    # Taffy integration, dirty tracking
│  ├─ styleforge-render/    # display list, wgpu renderer, text
│  ├─ styleforge-platform/  # winit window, input, event loop
│  └─ styleforge-dev/       # hot reload watcher (dev feature only)
├─ examples/
├─ docs/
│  ├─ decisions.md
│  └─ deferred.md
└─ Cargo.toml
```

## 5. Recommended dependencies

| Need | Crate | Notes |
| --- | --- | --- |
| Window and input | `winit` | Event loop, mouse, keyboard. |
| GPU | `wgpu` | Rendering backend. |
| 2D vector rendering | `vello` (optional) | Use if it speeds up shapes, rounded rects, and paths. Otherwise draw quads with a custom wgpu pipeline. |
| Layout | `taffy` | Flexbox, grid, block. Supports dirty marking and caching. |
| CSS parsing | `lightningcss` or `cssparser` | Use a real tokenizer and parser. Do not hand-roll the CSS grammar. |
| Macro parsing | `syn`, `quote`, `proc-macro2` | For `component!`. |
| Text shaping and layout | `cosmic-text` or `parley` | Fonts, wrapping, shaping. |
| File watching (dev) | `notify` | Hot reload. |
| Color | `palette` or custom | Parse and interpolate colors. |
| Errors | `thiserror`, `miette` | Good dev error messages. |

## 6. Reactive core (fine-grained reactivity)

**Principle: a component only updates the parts that depend on a changed value. If nothing changed, nothing is recomputed, laid out, or drawn.**

### Primitives

- `Signal<T>`: holds a value. `get()` inside an effect subscribes. `set()` notifies subscribers **only if the value changed** (require `T: PartialEq`, or provide `set_always`).
- `Memo<T>`: derived signal. Recomputes only when dependencies change, and only notifies if its result changed.
- `Effect`: a closure that re-runs when any signal it read changes. Used internally for holes.
- `batch(|| { ... })`: groups several writes into one update pass.

### Rules

1. Automatic dependency tracking: reading a signal inside an effect or memo subscribes to it. Re-tracking happens on every run (dependencies can change).
2. Updates are **synchronous within a batch** and **flushed once per frame** at most.
3. No glitches: a memo must never be observed in a stale state. Use a topological or dirty-then-clean marking scheme.
4. Effects and memos are owned by a scope. Dropping the component disposes its scope and all subscriptions (no leaks).
5. Signals are `Copy` handles (indices into an arena) so closures like `|| count += 1` are easy to write. Provide `AddAssign` and similar sugar for numeric signals, so `count += 1` compiles inside handlers.

### What the macro generates for holes

```rust
// view: text { count }
let node = ctx.create_text();
ctx.effect(move || node.set_text(count.get().to_string()));
```

Static parts are created **once**. There is no virtual DOM and no whole-tree diff.

### Dirty propagation through the pipeline

| Stage | Re-runs when |
| --- | --- |
| Hole effect | its signals change |
| Style matching | a node's classes, attributes, interaction state (hover, active, focus), or the stylesheet changed |
| Layout | a node is marked layout-dirty (size-affecting style or content change). Taffy recomputes only dirty subtrees |
| Paint (display list) | any node is paint-dirty (color, transform, opacity) |
| GPU frame | at least one node is paint-dirty or an animation is running. **Otherwise skip the frame entirely** |

Categorize style properties as **layout-affecting** (width, padding, gap, ...), **paint-only** (background, color, border-color, shadow), or **composite-only** (transform, opacity). Composite-only changes must not trigger layout or style re-raster. This is what keeps animations cheap.

## 7. The `component!` macro

### Compile-time responsibilities

1. Parse the macro body with `syn`.
2. Produce a **static template**: a tree of elements, classes, attributes, literal text, and **numbered holes**.
3. Produce the **holes** as real compiled Rust closures (event handlers, reactive expressions, control-flow conditions).
4. Capture the `style { ... }` text verbatim.
5. **Scope CSS**: add a unique component id to selectors so `.card` in one component cannot collide with `.card` in another. Apply the same id to the component's elements.
6. Emit good compile errors with correct spans (unknown tag, missing brace, bad handler).

### Example of the split

```
template: box.card > [ text(HOLE 0), button.primary(on_click = HOLE 1) > "Add" ]
holes:    0 = count            (reactive text)
          1 = || count += 1    (compiled Rust)
style:    raw CSS string, scoped with id
```

### Dev vs release expansion

- **Release** (default): the template is built directly in code. CSS is parsed at compile time (or at startup once) into a compact in-memory form. No file watching and no hot reload code is included.
- **Dev** (`hot-reload` feature): the macro also records the **source file path** and the **byte range** of the `view` and `style` blocks, and registers the component with the dev runtime so those blocks can be re-read and re-parsed while the app runs.

## 8. CSS support (the subset)

The style engine must support real CSS syntax. Scope the property list tightly for v1, then grow it.

### Selectors

Type, class, id, descendant (` `), child (`>`), adjacent (`+`), `:hover`, `:active`, `:focus`, `:disabled`, `:first-child`, `:last-child`, `:not()`. Compute specificity correctly and follow the normal cascade (source order breaks ties). Skip `!important` in v1.

### Layout properties

`display` (`flex`, `grid`, `block`, `none`), `flex-direction`, `flex-wrap`, `flex-grow`, `flex-shrink`, `flex-basis`, `justify-content`, `align-items`, `align-self`, `gap`, `grid-template-columns`, `grid-template-rows`, `width`, `height`, `min-*`, `max-*`, `margin`, `padding`, `position` (`relative`, `absolute`), `top/right/bottom/left`, `overflow` (`visible`, `hidden`, `scroll`).

### Paint properties

`background` (color, linear-gradient), `color`, `opacity`, `border` (width, color, style solid), `border-radius`, `box-shadow`, `font-family`, `font-size`, `font-weight`, `line-height`, `text-align`, `letter-spacing`.

### Composite properties

`transform` (translate, scale, rotate), `scale`, `rotate`, `translate`, `opacity`.

### Units and values

`px`, `%`, `rem`, `em`, `vw`, `vh`, `fr`, `auto`, hex and `rgb()`/`hsl()` colors, `calc()`, `var(--name)`, `clamp()`, `min()`, `max()`.

### Variables

Custom properties (`--brand: #4f46e5;`) with inheritance. A theme is just variables on a root element. Changing a variable updates only the nodes that use it.

### Animation

- `transition: property duration easing delay` with `ease`, `linear`, `ease-in`, `ease-out`, `ease-in-out`, `cubic-bezier()`.
- `@keyframes` and `animation` (name, duration, easing, iteration-count, direction).
- Interpolate colors, lengths, numbers, and transforms.
- Animations of composite properties run on a fast path with no layout and no restyle per frame.

### Framework-specific additions (small, optional, behind a clear prefix)

Keep new syntax minimal. If a feature is needed that CSS lacks, prefer a normal-looking property first. Candidates for later:

```css
.list { gap: 8px; }
.item { @enter { opacity: 0; translate: 0 8px; } }  /* mount animation */
.item { @exit  { opacity: 0; } }                     /* unmount animation */
```

Do not add loops or arbitrary logic to CSS. Logic stays in Rust.

### Unknown or unsupported properties

Ignore them and print a clear dev warning with file, line, and the property name. Never crash on bad CSS.

## 9. Layout, text, and rendering

### Layout

- Map the computed style to `taffy::Style`. Build a Taffy tree that mirrors the node tree.
- Use Taffy's dirty marking. When a node's layout-affecting style or content changes, mark only that node. Never rebuild the tree for a value change.
- Text nodes supply a **measure function** to Taffy using the text engine (wrapping depends on available width).

### Text

- Use `cosmic-text` (or `parley`) for shaping, wrapping, and fallback fonts.
- Cache shaped text per node. Invalidate only when text, font properties, or width constraints change.
- Glyph rendering through a glyph atlas on the GPU.

### Paint and display list

- After layout, walk the tree and build a **display list** (rounded rects, borders, shadows, gradients, text runs, images, clip regions, transforms).
- Cache display list chunks per node subtree. Rebuild only for paint-dirty nodes.

### GPU rendering

- `wgpu` surface per window, with correct resize and scale-factor (HiDPI) handling.
- Anti-aliased rounded rectangles (SDF in the fragment shader is fine), borders, soft shadows, linear gradients, clipping, and transforms.
- Batch draws and minimize pipeline switches.
- **Frame scheduling:** render only on demand. Request a redraw when something is dirty or an animation is active. Otherwise let the event loop sleep.

## 10. Events and input

- Hit testing against laid-out and transformed boxes, respecting z-order, `overflow: hidden`, and `pointer-events: none`.
- Events: `on_click`, `on_press`, `on_release`, `on_hover_enter`, `on_hover_leave`, `on_key`, `on_input` (for `input`), `on_scroll`, `on_focus`, `on_blur`.
- Interaction state (`hovered`, `active`, `focused`) is stored as per-node signals so `:hover` restyles **only the one node**.
- Keyboard focus order and `Tab` navigation.
- Handlers are plain Rust closures that can capture and mutate state signals.

## 11. Hot reload

The user wants changes to appear **right away**, with component state preserved.

### Tiers

| You edit | What happens | Target latency |
| --- | --- | --- |
| `style { ... }` | Re-parse CSS, re-match only affected nodes, restyle, relayout if needed | under 50 ms, no compile |
| `view { ... }` structure, classes, literal text | Re-parse the block, diff old and new template, patch only changed nodes | under 100 ms, no compile |
| Rust expressions (handlers, holes, `state` initializers) | Incremental `cargo` rebuild and restart with state restore, or hot-patch if available | seconds |

### Mechanism

1. The dev runtime watches source files with `notify` (debounce around 30 ms).
2. On change, re-read the file and locate the component by its recorded id.
3. Parse **only the changed block** with `syn` (view) or the CSS parser (style).
4. If the new template has the **same hole count and hole order**, swap the template and keep all compiled holes and state.
5. If holes changed (added, removed, reordered, different expressions), fall back to tier 3 and say so in the overlay.
6. Patch the node tree by **diffing the old and new templates** (keyed by position and tag), updating only what differs.
7. Mark affected nodes dirty and let the normal pipeline run.

### State preservation

- State is stored by **component id + state name** (e.g. `Counter::count`), not by position. It survives template swaps and CSS edits.
- For tier 3, optionally serialize state of simple types (numbers, strings, bools) before restart and restore after.

### Error overlay

- If a save contains a CSS or view syntax error, **keep the last good version running** and draw an overlay with the error message, file, line and column, and a short snippet.
- The overlay disappears automatically when the file is fixed.

### Optional later: Rust hot-patching

Evaluate Dioxus **Subsecond**-style function hot-patching for tier 3. This is a stretch goal. Put it in `docs/deferred.md` unless it is easy.

## 12. Milestones and acceptance criteria

Complete in order. Each milestone ships an example in `examples/` and passes `cargo test`.

### M0: Workspace and window

- Cargo workspace with the crates in Section 4.
- A `winit` window opens, a `wgpu` surface clears to a solid color, resize works, HiDPI works.
- **Accept:** `cargo run --example window` shows a colored window that resizes without crashing.

### M1: Drawing primitives

- Display list with rounded rectangles, borders, and solid fills.
- Render on demand (no continuous redraw when idle).
- **Accept:** example draws a card with a rounded border. CPU use near zero when idle.

### M2: Style engine and layout

- Parse CSS from a plain file. Match selectors with specificity and cascade.
- Build a node tree **by hand in Rust** (no macro yet), map styles to Taffy, lay out, and paint.
- **Accept:** a flex layout with padding, gap, and background colors matches an equivalent browser layout (compare visually with an HTML reference page).

### M3: Text

- Text nodes with font size, weight, color, wrapping, and measure functions in layout.
- **Accept:** wrapped paragraph reflows correctly when the window is resized.

### M4: CSS file hot reload

- File watcher on the CSS file only. Restyle and relayout on save, and keep the last good style on parse errors with an overlay.
- **Accept:** edit a color or padding in the CSS file and see it change in under 100 ms without restarting.

### M5: Reactive core

- Signals, memos, effects, batching, scopes, and disposal. Full unit tests including glitch-freedom and no-leak tests.
- Dirty flags flow into style, layout, and paint stages. Skip frames when clean.
- **Accept:** a hand-built counter updates only its text node. Add instrumentation counters (restyle count, relayout count, frame count) and assert in a test that clicking once restyles and relayouts only the affected nodes.

### M6: Input and interaction states

- Hit testing, click, hover, active, focus, keyboard, and `button` and `input` elements.
- `:hover`, `:active`, and `:focus` restyle only the target node.
- **Accept:** hovering and pressing a button changes its look through CSS only.

### M7: Transitions and animations

- `transition` and `@keyframes` with the interpolation rules in Section 8.
- Composite-only fast path for `transform` and `opacity`.
- **Accept:** `.primary:active { scale: 0.96; }` animates smoothly at the display refresh rate and triggers no relayout (verify with the instrumentation counters).

### M8: The `component!` macro (release mode)

- Parse `state`, `memo`, `fn`, `view`, and `style`. Generate template, holes, and scoped CSS.
- Support `if` and `for` in `view` with reactive updates.
- **Accept:** the exact Counter example from Section 3 compiles and runs. A second component using the same class names does not clash.

### M9: Macro hot reload

- Dev feature: record paths and ranges, watch, re-parse, template swap, node diff, state preserved.
- Tier 3 fallback with a clear message.
- **Accept:** with the Counter running and `count` at 7, edit `padding`, move the button, and change `"Add"` to `"Increment"`. All three apply live and `count` is still 7.

### M10: UI kit and polish

- Components: Button (variants), Input, Checkbox, Switch, Slider, Select, Tabs, Modal, Tooltip, List, Scroll area.
- Theming through CSS variables with a light and dark theme example.
- A demo app showcasing the kit.
- Documentation site or `README` with a getting-started guide.
- **Accept:** the demo app runs on Windows, macOS, and Linux.

## 13. Quality bar

### Performance targets (release build, mid-range laptop)

- Cold start to first frame: under 150 ms for the demo.
- Idle: 0% CPU and no GPU frames when nothing changes.
- A state change that affects one text node: under 1 ms from signal write to display list update.
- 60 fps (or the display rate) with 1,000 animated composite-only nodes.
- Memory: under 50 MB for the demo app.

### Testing

- Unit tests for the reactive core, CSS cascade and specificity, selector matching, value interpolation, and template diffing.
- Layout tests compared against known-good outputs.
- Snapshot tests of display lists (not pixels) for stable regression checks.
- Macro tests with `trybuild` for compile-fail cases and good error messages.
- Instrumentation counters exposed in dev builds so tests can assert **what did not update**.

### Developer-facing quality

- Clear compile errors from the macro with correct spans.
- Clear runtime warnings for unsupported CSS.
- `cargo doc` builds with no warnings. Every public item is documented.

## 14. Later (not in v1, record in `docs/deferred.md`)

- Accessibility tree (AccessKit) and screen reader support.
- IME and complex text input.
- Mobile (iOS, Android) and web (wgpu on WebGPU).
- `@media` and container queries.
- Rust function hot-patching.
- Visual inspector (element tree, computed styles, live editing).
- Package system for sharing components.
- Multi-window support.
- Drag and drop.

## 15. Key design decisions (already made)

1. **CSS is the styling language.** It is parsed from real CSS syntax with a real parser, so existing CSS knowledge transfers.
2. **Rust is the logic language.** CSS never gains loops, functions, or data access.
3. **One macro, one file per component.** State, view, and style live together.
4. **Fine-grained reactivity, not a virtual DOM.** Static parts are built once. Only dependent holes update.
5. **Skip work by default.** No change means no restyle, no layout, no paint, and no frame.
6. **Scoped styles.** Class names never leak between components.
7. **Keep the last good version on errors**, and show an overlay instead of crashing.
8. **Layout via Taffy, rendering via wgpu**, so the framework does not reinvent either.

## 16. Open questions for the builder to resolve and document

Write your answer to each in `docs/decisions.md`.

1. How is the component name declared (header in the macro, or derived from the file)?
2. Use Vello for 2D rendering, or a custom wgpu quad and SDF pipeline? Benchmark both briefly at M1.
3. How are props passed to child components, and how is children content (slots) expressed?
4. How are global or shared state handled (context, or an injected store)?
5. Keyed lists in `for`: how are keys declared, and how does list diffing preserve node state?
6. How are assets (fonts, images) loaded and hot reloaded?

## 17. Definition of done for v1

- All milestones M0 to M10 meet their acceptance criteria.
- The Counter example from Section 3 runs unchanged.
- Editing `style` or `view` in the macro updates the running app almost instantly with state preserved.
- A test proves that changing one signal updates only its dependent nodes and no others.
- The demo app runs on all three desktop platforms.
- Docs explain the syntax, supported CSS, and how hot reload works.
