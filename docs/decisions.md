# RuSS design decisions

Answers to spec §16 open questions, plus smaller choices made while
building. Append a dated entry per decision; never rewrite history
superseded decisions get a "Superseded by" note instead.

## Naming (user instruction, 2026-12-13)

- Project name: **RuSS** (was the spec placeholder "Styleforge").
- Every file, crate, example and module is named `rs*`:
  `rs`, `rs-macro`, `rs-reactive`, `rs-style`, `rs-layout`, `rs-render`,
  `rs-platform`, `rs-dev`; example `rs-window` (`examples/rs_window.rs`).
- Public API reads `use rs::prelude::*;` and `rs::run(Counter);`.

## Dependencies (spec §1, §5)

Added beyond the spec's table, with reasons:

- **`pollster` 0.4** — one-line `block_on` for wgpu 27's async
  `request_adapter`/`request_device` at startup. Tiny, ubiquitous.
- Versions pinned to what is already in the local cargo registry cache
  (`winit 0.30`, `wgpu 27`, `syn 2`, `quote 1`, `proc-macro2 1`,
  `thiserror 2`) so the workspace builds offline. Revisit when going
  online/multi-platform (M10 acceptance includes Windows/macOS).

## M0 scaffolding choices

- Edition **2024**, `unsafe_code = forbid` workspace-wide (spec's memory
  model is safe Rust; any future unsafe needs a recorded exception here).
- Every spec-§4 crate exists from M0, with placeholder types carrying the
  spec-fixed shapes; behaviour lands in its own milestone (§12).
- `rs-dev` is an optional dependency of `rs`, enabled only by the
  `hot-reload` feature (spec §7: release builds contain no dev code).
- `rs-platform` does not depend on `rs` (would cycle). The public crate
  bridges via a local newtype carrying the component `NAME`;
  `rs::prelude::Component` is the user-facing trait.
- Render-on-demand from day one: `ControlFlow::Wait`, redraw requested
  on create/resize only; idle windows draw no frames (spec §9).

## M1: Vello vs custom wgpu pipeline (spec §16.2) — decided

**Decision: custom wgpu pipeline with SDF rounded rectangles.** No
benchmark was run (Vello is not in the local registry cache); this is a
reasoned choice, revisited only if arbitrary vector paths are needed.

- UI primitives (rounded rects, borders, shadows, gradients) are simple
  shapes an SDF fragment shader handles well; one pipeline, no extra
  dependency tree, fast startup (spec §13 target <150 ms cold).
- Vello's advantage is general path rasterization (fine art, icons,
  complex clips). If M3 text or later features need that, Vello can be
  adopted behind the same display-list interface — `DrawCmd` entries
  become path commands and the pipeline swaps without touching layout
  or components.
- Cost accepted: shadows/gradients need their own shader work (M2+)
  instead of coming free with a path rasterizer.

## M1: one recorded unsafe exception — SUPERSEDED (reviewer decision, applied pre-M2)

-~~ Workspace default was briefly `unsafe_code = warn` for a manual
  `bytemuck::Zeroable` impl in `rs-render`. ~~ **Superseded:** the
  bytemuck *derive* (`features = ["derive"]`, `#[derive(Pod, Zeroable)]`)
  does the same job with no hand-written unsafe, so the workspace is
  back to `unsafe_code = "forbid"` everywhere and the manual impl +
  crate-local allow are gone. Final state: no unsafe exceptions. Any
  future unsafe requires a new entry here *and* a derivation attempt
  first (reviewer's slippery-slope point).

## Spec §16 open questions — status

1. **Component naming** (macro header vs file name): *open, decide at M8.*
2. **Vello vs custom wgpu pipeline**: **decided at M1 — custom wgpu SDF**
   (see above; no benchmark run, Vello available later behind `DrawCmd`
   if arbitrary paths are needed).
3. **Props/slots syntax**: *open, decide at M8.*
4. **Global/shared state**: *open, decide at M5/M8.*
5. **Keyed lists**: *open, decide at M8.*
6. **Assets loading/hot reload**: *open, decide at M3/M4.*

## M2: CSS parser, selector matcher, layout (2026-12-13)

Versions fetched **current from crates.io** (reviewer instruction — not
the local cache): `taffy 0.16.1`, `lightningcss 1.0.0-alpha.72`,
`parcel_selectors 0.28.3`, `static-self 0.1.2`. `Cargo.lock` is now
committed (`.gitignore` line removed): this workspace ships runnable
examples, so reproducible builds beat library convention.

- **No hand-rolled grammar.** lightningcss parses (with error recovery);
  parcel_selectors — servo `selectors` lineage, and the crate
  lightningcss itself parses selectors into — does specificity,
  combinators and structural pseudo-classes. An earlier `selectors
  0.43` + `cssparser` workspace entry was removed unused: using the
  parser's own selector types avoids a parallel impl mismatch.
- **lightningcss's `Selectors` type is private upstream**
  (`mod private`). Workaround: `rs-layout::selector_match::ElemRef` is
  generic over `Impl` with the associated-type equalities to
  lightningcss's public types as bounds; inference unifies `Impl` with
  the private type at the `matches_selector_list` call site.
- **`OpaqueElement::new` needs no unsafe from us**: its signature is
  safe upstream (the transmute is inside parcel_selectors) and tokens
  are only equality-compared in a match pass. So M2 needed **no**
  unsafe exception — `forbid` holds. (An earlier module doc claiming
  the constructor was unsafe was wrong and corrected.)
- **Dependency placement**: `rs-style` = parse + `ComputedStyle` +
  `var()` resolution + warnings. `rs-layout` = node arena, the
  `Element` adapter, cascade *ordering*, Taffy mapping, paint snapshot
  (it needs the arena and `rs-render`'s `DrawCmd`). Putting the
  `Element` impl in `rs-style` would cycle.
- **Cascade**: key `(important, specificity, rule order, decl index)`
  ascending. Custom properties apply first onto the inherited map,
  then regular declarations resolve `var()` against that snapshot;
  unresolved `var()` = unset (inherited/initial stands), self-reference
  terminates via depth cap 16. Specificity = max over the selector
  list (approximation vs matching-selector specificity — parcel's bool
  matcher doesn't report the winner; see deferred.md).
  `!important` is honored by the cascade even though v1 authoring
  avoids it (spec §8): the parser records the flag, so honoring it is
  the cheap correct behavior.
- **`box-sizing: border-box` everywhere** in the Taffy mapping
  (matches the Chromium reference and the least-surprising UI default).
- **Numeric layout verification**: an HTML reference page was measured
  in headless Chromium via `getBoundingClientRect()` (root 400x72;
  items at x=16/128/240, y=16, 100x40); the Rust test asserts the same
  rectangles within 0.5px (Taffy rounding disabled). Screenshots stay
  blocked on this machine (compositor lacks capture protocol).
- `lightningcss` is an alpha (`1.0.0-alpha` pin) — accepted; our usage
  is parse + owned rules + serialization, all stable surface. Revisit
  pin at M10.

## m2.1 review fixes (2026-12-13)

- **Selector-list specificity (the one required fix).** Parse now
  splits every selector list into one rule per selector sharing the
  source order, so a rule's specificity is its single (matching)
  selector's. `.a, #b { color: red }` matched via `.a` no longer
  borrows `#b`'s id specificity. Regression test in `cascade.rs`
  covers both orders and the id-matched case.
- **`box-sizing: border-box` is an intentional RuSS default** (not
  an accident of the Taffy mapping): real CSS defaults to
  `content-box`, but a UI toolkit's least-surprising default is that
  `width` includes padding+border. The Chromium reference HTML sets
  `* { box-sizing: border-box }` explicitly so comparisons are fair.
- **Exact pins for pre-release deps**: `lightningcss = "=1.0.0-alpha.72"`,
  `static-self = "=0.1.2"` — alpha APIs change between releases;
  `Cargo.lock` is committed as the second line of defense.
- **`disable_rounding` is a logical-space/test setting.** Taffy
  rounding snaps in whatever units layout uses (logical px here),
  which is wrong at 2x. Layout stays unrounded in logical px;
  physical snapping happens where the scale factor is known —
  M1's SDF rasterizes in physical space, M3 glyphs rasterize at
  physical size. Re-check if any future path paints logical-space
  bitmaps.
- **Layout-pass counter added now** (`rs_render::instrumentation::layout_passes`),
  ahead of the M5 persistent-Taffy-tree work, so M5 tests can assert
  "one node changed ⇒ ≤1 pass over the affected subtree" rather
  than retrofitting measurement.
- Tags: `m1` added retroactively at `6562895`; every milestone now
  has a rollback point.

## M3 — text (2026-12-13)

- **Bundled font: Inter 4.1 statics** (Regular/Medium/Bold) from the
  official rsms/inter release, embedded via `include_bytes!` with the
  SIL OFL 1.1 license (`crates/rs-render/assets/fonts/OFL-LICENSE.txt`).
  Static faces (not the variable font) make weight mapping
  deterministic: 400 → Regular, 500–699 → Medium, 700+ → Bold.
  System fonts are deliberately *excluded*: cosmic-text 0.19's
  `FontSystem::new_with_fonts` also calls `db.load_system_fonts()`,
  which would make shaping machine-dependent — so the `FontSystem`
  is built from a hand-made `fontdb::Database` loaded with only the
  three bundled faces. System fallback is deferred (see
  `docs/deferred.md`).
- **cosmic-text 0.19.0**, fetched current from crates.io (sparse
  index), not from the local cache. It re-exports its fontdb 0.23 as
  `cosmic_text::fontdb`; there is intentionally **no direct fontdb
  dependency** (a second fontdb version's `ID`/`Source` types don't
  match). Shaping is logical-px and cache-keyed by
  (text, size, weight, line-height, letter-spacing, align, width);
  the `shaping_runs()` instrumentation counter increments only on a
  cache miss, so tests can prove an unchanged node is not reshaped
  and a resize reshapes only at the new width.
- **Two cosmic-text facts found numerically:** (a) `Attrs::letter_spacing`
  is in EM units (1.0 ≈ +font_size px/glyph) while CSS is px — we
  convert (value / font_size) when building attrs; (b) `layout_runs`
  `line_y` is a baseline measured from the buffer top, so glyph
  origins are re-based by the first run's `line_y - line_height` to
  get CSS line-box coordinates (height = lines × line-height).
- **Physical-size rasterization + one-atlas repack policy.** Glyphs
  rasterize at `font_size × scale` (logical raster scaled up would
  be blurry at 2x) into a single 2048² R8_unorm atlas, shelf-packed,
  one texture live at a time. Only when a *new* glyph at the current
  scale overflows does everything repack (and the text vertex cache
  rebuilds, like a scene change). Scale changes repack too — the
  shaping cache is logical-px keyed, so a scale change never
  reshapes. `PlacedGlyph` carries cosmic's opaque `fontdb::ID`
  verbatim (0.23's slotmap ID has no public inner to reduce to).
- **Rounding (m2.1 item 4) resolved:** logical-space Taffy rounding
  stays off permanently — snapping in logical px is wrong at 2x.
  Physical correctness comes from drawing in physical px: rects are
  scaled at compile (M1) and glyphs rasterize at physical size (M3).
- **Taffy measure wiring:** text leaves carry the arena `NodeId` as
  Taffy context and their own computed style; the measure closure
  shapes at the available width and delegates to
  `taffy::compute_leaf_layout`, which applies padding/border and
  min/max clamping around the *content* size we return. One
  `TextEngine` (the renderer's) is shared by layout, paint and
  raster through the platform `SceneFn`, so all three hit the same
  shaping cache.
- **Chromium line-break divergence (accepted):** at 120px,
  cosmic-text wraps "the quick brown fox jumps over the lazy dog
  and runs far away" (16px/20px Inter) into 5 lines where Chromium
  takes 4; both agree at 140px (4 lines). Different shaping engines
  legitimately break lines differently at the margin; the text
  fixtures (`text-wrap` at 140px, `text-spacing` at 600px) assert
  agreement where the engines agree, within the suite's 0.75px.
