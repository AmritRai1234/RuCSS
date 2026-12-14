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
- **Chromium line-break divergence (diagnosed, M3.1):** at 120px,
  cosmic-text wraps "the quick brown fox jumps over the lazy dog
  and runs far away" (16px/20px Inter) into 5 lines where Chromium
  takes 4; both agree at 140px (4 lines). We found the actual cause
  rather than shrugging: a throwaway probe fed a hand-rolled greedy
  word-wrap simulation with cosmic-text's OWN per-word advances
  (space = 4.5px at 16px) and it reproduced cosmic's breaks EXACTLY
  at 120px ("the quick" / "brown fox" / "jumps over the" /
  "lazy dog and" / "runs far away"), 130px and 140px. So cosmic's
  line breaker is faithful greedy wrap given its advances — the
  divergence is advance measurement (harfrust shaping/kerning/
  rounding vs Chromium's HarfBuzz stack), where small per-word
  differences accumulate to roughly one word-width across a line
  and flip the last break. It is NOT breaker tie-breaking,
  trailing-space handling, hyphenation, or long-unbreakable-word
  handling (this sentence has none of those). If line-fidelity
  against browsers ever becomes a requirement, the fix lives in
  shaping advances (or a browser-compatible breaker fed by them),
  not in the wrapper. The text fixtures (`text-wrap` at 140px,
  `text-spacing` at 600px) assert agreement where the engines
  agree, within the suite's 0.75px. `overflow-wrap`/`word-break`
  are unsupported — see `docs/deferred.md`.


## M3.1 — reviewer follow-ups (2026-12-13)

- **Bounded shaping cache (item 1).** The `HashMap` became
  `lru::LruCache` capped at 512 entries (`DEFAULT_SHAPE_CACHE_CAPACITY`,
  `TextEngine::with_capacity` for tests). Width stays in the key
  (wrapping depends on it) so a drag-resize churns entries, but the
  cap bounds it; a miss just reshapes. Test `shaping_cache_stays_bounded`
  shapes 200 widths against a cap-16 engine and proves eviction.
- **Per-instance counters (item 2).** `shaping_runs` moved from the
  process-global static in `rs-render::instrumentation` onto
  `TextEngine` (`engine.shaping_runs()`); the static test-serialization
  mutexes are gone and text tests run in parallel. The other three
  globals (frames/rebuilds/layout passes) still await the M5 app
  context — the shaping counter was the one with live tests.
- **Pixel harness (item 4).** `rs-render::headless` renders a scene
  offscreen (`Rgba8UnormSrgb`, normal adapter then `force_fallback_adapter`),
  reads it back, and asserts probe points with tolerances (fill/border/
  clear colors, glyph ink, 2x physical size). It immediately caught a
  real M1 bug: the fragment shader's border/fill mix was inverted
  (interior drew the border color, the band drew the fill). Fixed in
  `pipeline.rs` with a comment.
- **Line-break diagnosis (item 3):** see the M3 paragraph above —
  greedy simulation from cosmic's own advances reproduces cosmic
  exactly, so the cause is advance measurement, not the breaker.
- **Word-width experiment (M4.1, reviewer item 1) — hypothesis
  REFUTED, real cause found.** Measured 17 single words at 16px
  Inter in Chromium (`getBoundingClientRect`, same bundled font)
  vs cosmic-text's shaped width. Cosmic is wider on **every**
  word: total 649.6 vs 558.1 (+16.4%), per-word +10–23% — not a
  small rounding drift. A second probe isolated the cause:
  single glyphs agree approximately ("W" 15.77 vs 15.11, "i"
  3.88 vs 4.45, "m" 14.02 vs 12.45), but width does **not**
  accumulate linearly in cosmic — "ill" (11.63) is *narrower*
  than "i"+"l"+"l" (3.88×3 = 11.63, equal) while "mim" in cosmic
  is 31.91 vs Chromium 29.34 even though "mi" pairs kerning… the
  telling case: cosmic "the" = 24.02 vs Chromium 19.55 (+4.48
  for 2 inter-glyph gaps ≈ +2.24/gap) and "framework" +11.25
  over 8 gaps ≈ +1.4/gap. Per-gap excess ≈ 1.5–2.2px at 16px
  ≈ 0.1–0.14em. That is the signature of cosmic-text applying a
  default **letter-spacing/tracking** even when
  `Attrs::letter_spacing(0.0)` is set explicitly (our code passes
  `style.letter_spacing / font_size` = 0.0 — so either cosmic
  treats 0.0 as "unset → default tracking", or `Shaping::Advanced`
  adds tracking between glyphs). Single glyphs (no gaps) agree;
  words diverge with gap count. **Verdict:** the 5-vs-4 line
  divergence is *not* Chromium rounding Advances — it is a
  systematic per-gap tracking excess in our cosmic-text shaping
  path. Fix direction for a future milestone: investigate
  cosmic-text 0.19's letter-spacing default (try omitting the
  call entirely vs setting an explicit negative, or
  `Shaping::Basic`) and re-run this table; do NOT paper over it
  with a fudge factor. The Chromium text fixtures currently pass
  within tolerance at their chosen widths, so this is recorded
  as a known measurement bias, not patched blind.

## M4.2 — text-width bias: harness bug, not engine bias (2026-12-13)

The M4.1 verdict above ("systematic per-gap tracking excess in
cosmic-text") is **retracted**. The reviewer ordered experiments
in order — (1) omit `letter_spacing`, try `Shaping::Basic`;
(2) confirm kerning; (3) Inter text-vs-Display cut; (4) re-run the
word table. All four were run; none of the engine-side suspects
was the cause:

- **Inter files are fine:** raw hmtx advances at 16px match
  cosmic's shaped widths exactly (e.g. "the" = 24.02px), and the
  bundled faces are the text cut (family "Inter", UPM 2048).
  Chromium's M4.1 number for "the" (19.547px = 2503 units) matches
  NO kernable quantity in this font (hmtx sum 3075, no th/he kern
  pairs exist) — it was a different font entirely.
- **`letter_spacing` and `Shaping::Basic` are innocent:** widths
  are identical with the call omitted, with `Shaping::Basic`, and
  with explicit `kern=1/0/2` Attrs features (harfrust applies GPOS
  kern by default; this font simply has no pairs for these words).
- **The real cause was the Chromium harness, twice over:** the
  text fixtures' `@font-face` used `../../../crates/...` from
  `tests-references/` (= `/home/crates/...`, nonexistent) AND
  measured synchronously before any font loaded. Chromium fell
  back to Noto Sans. With `document.fonts.load(...)` awaited and
  the path fixed to `../crates/...`, Chromium+Inter agrees with
  cosmic-text to ~0.01px on all 23 probed words (permanent test
  `word_widths_match_chromium_loaded_inter`; fixture
  `tests-references/word-widths.html`). A missing Bold `@font-face`
  in text-bold made that fixture's load reject; added.
- **Consequence:** the M3/M3.1 "5-vs-4 lines at 120px" divergence
  diagnosis also needs correction — its Chromium side measured
  the fallback font. Re-checked at 120px with Inter loaded:
  Chromium wraps the test sentence to 4 lines, and our engine
  produces 4 lines too (`wrapping_line_counts_and_heights_at_
  several_widths` expects 1/2/4 at 600/200/120px). The greedy-
  simulation finding (cosmic's breaker is faithful given its
  advances) stands; the advances were never biased.
- Fixtures regenerated (expected.json; `text-wrap` height moves
  80→80 coincidentally at 140px, but all text rects now record
  real Inter). The two `letter_spacing` production changes that
  survive (omit the Attrs call when spacing is 0) are behavior-
  neutral cleanup, kept because `None` is cosmic's own default.

## M4 — CSS hot reload (2026-12-13)

- **Watch the directory, not the file.** Editors that save via
  write-temp-then-rename replace the inode; a single-file watcher
  stops firing after the first such save. `rs-dev` watches the
  stylesheet's parent directory (non-recursive) and filters events
  by path. Events are debounced ~30 ms so a burst of editor writes
  (create+write+chmod+rename) coalesces into one reload. A sibling
  file edited in the same directory never delivers a reload — the
  path filter is tested.
- **Half-written reads are transient.** `read_css_with_retry`
  retries once after 8 ms when a read fails or returns empty
  mid-save; an empty file after the retry is handed to the parser
  (which yields zero rules + warnings, handled as an error-level
  reload — see below) rather than crashing.
- **Wake the loop, never poll.** The watcher thread owns no event
  loop: it sends `ReloadEvent`s over an `mpsc` channel and invokes
  a wake callback. The platform installs an `EventLoopProxy` into
  a `WakeSlot` (`OnceLock`) before setup runs, so the watcher gets
  a `Send` closure with no locks held at wake time. winit delivers
  it as a user event; the handler drains the channel, restyles,
  and calls `request_redraw()`. `ControlFlow::Wait` is untouched —
  idle CPU over 3 s measured 0 ticks in the live smoke.
- **Restyle by diff, per category.** `rs-layout::restyle`
  recomputes computed styles, compares old vs new field-by-field
  per node, and marks only the matching dirty category:
  Layout = display/flex/grid geometry, sizes, margins/padding/
  border-width/inset, flex-grow/shrink/basis, font properties
  (they change text metrics); Paint = background, color, border
  color/radius, box-shadow; Composite = opacity, transform,
  scale/translate/rotate, transition. A custom-property-only
  change marks nothing (no visible effect until consumed).
  Counters are per-instance (`RestyleStats`): cumulative restyles
  plus per-edit changed/layout/paint/composite node counts.
  A color edit provably runs ZERO layout passes (asserted in
  `hot_reload.rs` against both the stats and the global
  layout-pass counter; serialized only for the latter — the
  remaining globals move to app context at M5).
- **Interaction state survives by construction.** The swap touches
  only the styles map; arena nodes (hover/focus/active flags) are
  never rewritten, and `compute_styles` re-reads them during
  matching, so `:hover`/`:focus` rules re-apply against the new
  stylesheet. Unit-tested with hovered+focused set before reload.
- **Two error levels, classified at the source.** The first
  implementation checked warning MESSAGES for a parse-failure
  substring — and the live smoke proved that dead: with
  lightningcss `error_recovery`, garbage parses "successfully"
  with recovery warnings and zero rules, so the degraded parse
  was applied and 11 nodes restyled. Fixed properly: `CssWarning`
  now carries `CssLevel` — `Error` for lightningcss ParserErrors
  (invalid selector/declaration, unexpected token, end of input)
  and total parse failure, `Warning` for unknown properties.
  Warnings are logged `file:line:col` and the recovered rules
  still apply; any Error keeps the last good stylesheet and sets
  the overlay state. The overlay (`rs-dev::overlay`) is drawn on
  top of the scene by the M3 text engine — white bold text with
  message, file, line, column and the offending source line over
  a dark-red bar — and clears itself on the next good parse.
- **Feature gate.** `notify` and the overlay live behind
  `hot-reload` in `rs-dev` (`dep:notify`, optional). The `rs`
  crate's feature is `["rs-dev/hot-reload", …]` — the first
  version omitted `/hot-reload` on the rs-dev side, silently
  shipping a hot build with no watcher; `cargo tree` caught it.
  Verified: `cargo tree -p rs` and `-p rs --release` contain no
  notify; with the feature, `notify v9.0.0` appears. The examples
  package enables the feature for the `rs-hot` demo only.
- **Latency.** Headless tests assert read+parse+diff+(layout if
  needed)+paint < 50 ms for the demo scene. Live demo logs:
  color edit 642 µs (`layout=0 paint=1`), padding edit ~8 ms
  (layout pass included) — well under the 100 ms target including
  a frame. One wart (accepted at M4): the wake handler restyles
  with a throwaway `TextEngine` because the renderer's engine is
  only reachable inside draw; cache keys are identical so the
  scene shapes hit on the real engine. M5's app-owned engine
  removes this.
- **Demo.** `cargo run --example rs-hot [path.css]` loads a real
  stylesheet from disk (default `examples/hot.css`); editing
  color/padding/font live-updates the window; breaking the syntax
  shows the overlay and keeps the last good look.

## M5 — reactive core (design note, written before code)

Spec §6. This note fixes the decisions the M5 acceptance tests
depend on; implementation follows it.

- **Counters vs the thread-local runtime** (review amendment):
  app counters (frames/rebuilds/layout-passes) live on the
  `Renderer`/`Counters` instance the test drove — never on the
  runtime — while reactive state lives in the thread-local.
  Each test thread gets a fresh thread-local runtime
  automatically, and a dedicated test runs work on two threads
  and asserts neither sees the other's signal writes, effect
  runs or counters.
- **Storage: one thread-local runtime.** `Signal<T>`/`Memo<T>` are
  `Copy` handles (arena index + generation, `PhantomData<fn() -> T>`)
  into a single-threaded `Runtime` held in a `thread_local!`.
  Justification: the spec's headline ergonomics
  (`on_click(|| count += 1)`, `text { count }`) require handles that
  work inside arbitrary closures with no explicit context threaded
  through; winit's event loop is single-threaded anyway, so a
  thread-local is not a limitation in practice — it mirrors how
  the platform already owns the loop on one thread. Handles are
  `!Send` by construction (`PhantomData<*mut ()>`), so sharing a
  signal across threads is a compile error, not a data race.
  `Runtime::new()` installs a fresh runtime into the thread-local
  (tests use one runtime per test; `Drop` restores the previous
  one, so nested runtimes are safe). No global statics beyond the
  thread-local slot itself.
- **Push-dirty / pull-clean (glitch-free), three states**
  (review amendment — a single dirty flag is not enough):
  `Clean`/`Check`/`Dirty`. A signal write **pushes** `Dirty`
  ONLY to its direct dependents (memos/effects that read it) and
  `Check` to everything transitively downstream. On read, a
  `Check` computation first verifies its sources: it settles each
  memo source (recursively) and compares that source's version
  against the version recorded when this computation last ran;
  it recomputes ONLY if a source's version actually moved.
  `Dirty` recomputes unconditionally. This is what makes
  "memo recomputes to an equal value → dependents don't run"
  correct (the memo's version stays put on equal results, so
  downstream `Check` verifies clean) and what makes the diamond
  (a → b,c → d) run each node exactly once with no glitches.
  Equality short-circuits at both levels: an equal signal write
  notifies nobody.
- **Dynamic dependencies.** Every computation run clears and
  re-tracks its source list; subscriptions are rebuilt from what
  the run actually read. An `if` that stops reading a signal
  stops subscribing to it.
- **Scopes and disposal.** A `Scope` owns the computations created
  while it is current (RAII guard; nested scopes form a tree).
  Dropping a scope recursively disposes its effects/memos and
  unsubscribes them from every source. The runtime counts live
  subscriptions so tests can assert zero leaks.
- **Write-in-flush / read-after-write** (review amendment):
  effects may write signals; those writes are processed within
  the same flush (bounded by the 100-iteration cap). A memo read
  immediately after a write — e.g. inside an event handler,
  before effects flush — returns the *fresh* value: memos pull
  (settle `Check`/`Dirty`) on every read regardless of flush
  state; only effects are deferred to frame time.
- **Frame coalescing.** Writes never run effects synchronously
  outside `batch`; they mark effects stale and schedule a flush.
  The flush runs at frame time (`Runtime::flush` from the draw
  path) or at batch end on non-app threads — one flush per frame,
  effects parent-before-child (creation order within a scope
  generation = template order). A signal write during a flush
  schedules exactly one more flush (bounded, see cycles).
- **Edge cases, defined:** writing a signal inside an effect is
  allowed and schedules a re-flush (the standard
  "effect writes its own dependency" pattern converges via the
  equality check); a write cycle that does not converge trips a
  flush-iteration cap (100) and panics with a named message
  instead of looping forever — detected, reported, never hung.
  Panics are caught with `catch_unwind`. **Config check
  (review amendment): the workspace sets no `panic` profile in
  any `Cargo.toml`, so the default `panic = "unwind"` applies in
  both dev and release and `catch_unwind` works.** After a
  caught panic the effect is marked *failed* (not disposed): it
  is not re-run until one of its inputs actually changes, so a
  permanently-panicking effect cannot loop the flush; the error
  is recorded on the runtime (`runtime.panics()`), and the
  runtime stays usable. `peek()`/`untracked()` read without subscribing.
- **Frame wake-up.** The runtime carries an optional redraw
  callback (installed by the platform layer through the existing
  `WakeSlot`/proxy seam, M4). A write that actually changes a
  value and has live dependents invokes it once per flush cycle;
  no writes means no wake-ups, preserving 0% idle CPU.
- **Persistent Taffy tree.** `LayoutTree` owns a long-lived
  `TaffyTree<NodeId>` plus arena→taffy id maps and the canvas
  wrapper, built once per structure. Style/content changes call
  `set_style`/`mark_dirty` on the one node (Taffy propagates
  dirtiness to ancestors internally — a text change relayouts
  only its affected path). Structure changes (create/remove/
  reparent) patch the tree surgically; there are no tree
  mutation APIs in `NodeArena` today, so M5 adds `insert`/
  `reparent` (with generation bumps) and the layout tree mirrors
  them. `compute_layout` (rebuild-per-call) stays as the
  reference implementation the Chromium suite validates; the
  persistent path must produce identical rects. **Differential
  test (review amendment, riskiest part):** a seeded random
  mutation sequence (insert/remove/restyle/text change, a few
  hundred steps) is applied to the persistent tree, and after
  EVERY step its rects are compared against a fresh rebuild —
  any divergence fails the test immediately.
- **Paint fragments are LOCAL** (review amendment): per-node
  fragments store commands in node-local coordinates; the node's
  position is applied at composition time. Moving a parent then
  costs zero fragment rebuilds for descendants — absolute
  fragments would invalidate every descendant cache and break
  the "only the affected node" promise. The same rule is the
  plan for scroll offsets and transforms (M6/M7): keep them out
  of the fragment, apply at composition.
- **Incremental paint.** The silent cost found while designing:
  `paint_snapshot` re-shapes every text node on every call (the
  M3 cache hides the shaping *runs*, but untouched nodes were
  still walked and re-emitted). M5 adds `PaintCache`: per-node
  cached `Vec<DrawCmd>` fragments keyed by a node-local revision
  (content/style/rect). A frame re-emits only nodes whose
  revision moved (or that are newly visible), reusing fragments
  verbatim for the other 999 — which is what makes "exactly one
  text reshape per click" literally assertable.
- **Counters move onto the app at the start of M5** (reviewer
  item 3): frames drawn, display-list rebuilds and layout passes
  become fields of `rs_render::instrumentation::Counters`,
  owned by `Renderer` (frames/rebuilds) and threaded into layout
  (passes). The process-global statics are deleted; tests assert
  per-instance numbers in parallel. The M4 `hot_reload.rs`
  serialization Mutex goes away with them.
- **Transitions on reload snap.** Recorded for M7 (reviewer
  item 2): a stylesheet hot-reload applies changed values
  discretely — no transition may start from a reload — while
  runtime-driven changes (state, hover) may animate. M5's
  restyle keeps this representable: `apply_styles_with_stats`
  already classifies per node; M7 consumes the flag.

## M5 — implemented (reactive core + pipeline)

The design note above was implemented as written, with these
recorded resolutions:

- **Three-phase borrow-free drivers (the core architectural
  lesson).** The first implementation held `RefMut<Runtime>`
  across user closures and deadlocked on re-entrant
  `Signal::get`/`Memo::get` (15/17 tests: "RefCell already
  borrowed"). The final shape keeps *no* runtime borrow across
  user code: closures are taken out of their slots (running guard
  marks them), run borrow-free under a separate `TRACK`
  thread-local, then put back and committed under a short borrow.
  Free drivers (`run_memo_free`, `verify_check_free_fn`,
  `execute_effect_free_fn`, `flush_free`…) do only short-borrow
  work. This is the single most important structural decision in
  the crate — any future refactor must preserve it.
- **Memo equality short-circuit.** `Memo::new` installs derived
  `PartialEq` as the default equality; an equal recomputation
  does not bump the memo's version, so `Check` dependents verify
  "unchanged" and never run (the diamond/memo-equal tests).
  `Memo::new_with` overrides. A `settled_equal` shortcut flag was
  tried and *removed as unsound* (it skips verification when a
  later source changed).
- **Panics.** Workspace default is unwind (no `panic=abort`
  profile — verified). Caught effect panics mark the effect
  `failed`; it does not re-run until a source changes value.
  Caught memo panics keep the previous value; a never-computed
  memo panics on `get` with a message pointing at `panics()`.
- **Effects writing signals** run in the same flush, bounded by
  `MAX_FLUSH_ITERATIONS = 100` with a clear panic message; the
  two-effect bounce test triggers it from outside. Reading a memo
  right after writing its source in a handler returns the fresh
  value (pull-settle), even though effects flush later.
- **Slot generations (fixed at closeout).** Handles are
  index+generation, but reuse originally always wrote generation
  1 — a disposed comp's handle could alias a new occupant of the
  same slot. Fixed: dead slots remember their generation; the
  next occupant gets gen+1. Regression test
  `stale_comp_handle_never_aliases_reused_slot` (disposed-handle
  `peek` panics before *and* after reuse). Scopes still never
  reuse (append-only) but carry the generation for symmetry.
- **Counters are per-instance everywhere** (reviewer item):
  `rs_render::instrumentation::Counters` (frames/rebuilds/layout
  passes) owned by `Renderer` and threaded by value; shaping
  counter on `TextEngine`; reactive stats per thread-runtime.
  The M4 `hot_reload.rs` test Mutex is gone; tests run parallel.
- **Counters vs the thread-local runtime** (reviewer tension):
  tests read `stats()` for the runtime they installed on their
  own thread (`RuntimeGuard`); the two-thread test proves
  disjoint numbers. Frame/layout/paint counters are *not* in the
  runtime — they live on `Pipeline`/`Renderer` values.
- **Persistent Taffy tree (`tree.rs`).** `LayoutTree` mirrors the
  arena in a long-lived `TaffyTree`: `sync_structure` patches
  (remove vanished incl. display:none, attach new subtrees
  whole, fix child order) with teardown+rebuild only on root
  change / canvas flip; `set_style`/`mark_dirty` patch single
  nodes. `dirty_path_len` snapshots visited = dirty ∪ ancestors
  before compute. One real semantic decision surfaced by the
  fuzz: **a `display:none` root now lays out to nothing** (empty
  rects, root_size (0,0)) in *both* paths — the rebuild path was
  changed to match (its old "root kept with zero rect, children
  laid out" behavior was the arbitrary one).
- **Differential fuzz:** 300 seeded steps (insert/remove/
  reparent/restyle/text) comparing persistent vs rebuild after
  every step — caught the display:none-root divergence at step
  27 on its first run. `compute_layout` stays as the permanent
  reference.
- **Paint fragments are LOCAL** (`paint.rs::PaintCache`): node-
  local fragments keyed by content+style+size (never position);
  composition translates. Text fragments compare a *cheap key*
  (text/style/align/width/color/insets) before shaping — this
  matters: a 999-text tree thrashes the bounded 512-entry engine
  LRU to 0% hits if every frame shapes every node, so "unchanged
  node isn't reshaped" is structural (cheap-key + tree measure
  memo), not an LRU accident. Cache output is unit-tested equal
  to `paint_snapshot`.
- **Measure memo** (`tree.rs`): last (text, style, align, width
  bits) → size per node; Taffy's measure closure consults it
  before the engine. Pruned on dead ids in `sync_structure`.
- **Pipeline (`pipeline.rs`):** owns tree+cache+styles+engine;
  `bind_text`/`bind_classes` hole effects write the arena and
  mark dirty flags; `frame()` flushes effects, restyles iff
  class holes asked, layouts iff dirty, composes paint, counts a
  frame iff anything ran. `Clean` = zero counters moved. Hole
  effects are in `rs-layout` (it now depends on `rs-reactive`):
  the arena is the thing they write, so the binding belongs next
  to it; `rs` re-exports keep the public surface unchanged.
- **Wake bridge:** `rs_platform::bind_reactive_wake(&WakeSlot)`
  installs the reactive wake callback posting `WakeEvent`s — the
  loop stays in `ControlFlow::Wait`; verified by the reactive
  deferred-mode tests (wake once per cycle, clean graph silent).
- **Acceptance (exact numbers, `tests/acceptance.rs`):** one
  write ⇒ Δsignal_writes 1, Δeffect_runs 1, Δshaping_runs 1,
  Δrestyles 0 (text change), Δlayout_passes 1 with
  `nodes_visited == 2` (text+root), Δfragments_rebuilt 1,
  Δframes 1, Δrebuilds 1. Same-value write ⇒ all zero, frame
  `Clean`. 1000-node tree: one text change ⇒ visited 2,
  fragments 1, reshapes 1 (the other 998 untouched). Benchmark
  set+frame: **0.008 ms/iter release** (0.19 ms debug) over 200
  iterations vs the <1 ms budget.
- **Known wart (documented, accepted):** the reactive wake
  callback fires under a short runtime borrow (`schedule_free`);
  the platform callback only enqueues a proxy send and never
  touches reactive state, so this is safe by construction. A
  `display:none` root's subtree vanishing is by design (above).

## M6 — input and interaction states (implemented)

- **Synthetic injection = production dispatch.** `InputEvent`
  (move/press/release/leave/key/text, logical px) goes through
  `InputDispatcher::dispatch` from both tests and winit
  (`rs-platform` translates `CursorMoved`/`MouseInput`/
  `KeyboardInput`/`Ime::Commit`; `MouseInput` carries no position
  in winit 0.30, so the last moved logical position is reused).
  Coordinates: `physical_to_logical(physical, scale_factor)` —
  2x test pins 200 physical = 100 logical.
- **Hit testing.** Deepest element under the point, children
  back-to-front ordered by (`z-index`, document order); skips
  rect-less/`display:none` subtrees, disabled subtrees, and
  `pointer-events: none` subtrees (documented simplification:
  CSS would let a child opt back in with `auto`; RuSS inherits the
  computed value, so `none` makes the whole subtree inert).
  `overflow: hidden` ancestors thread a clip rect through the
  recursion. Rects are absolute (composed at layout), so descent
  checks each node's own rect. Scroll: `HitContext.scroll_offsets`
  threaded now (always empty); transforms: `to_local` is identity
  today, M7 replaces the body — call sites never change.
- **Move coalescing.** `PointerMove` only records the position;
  hit-testing runs once per frame (step 0) and once more after a
  layout that moved things (step 4, so an element sliding under a
  stationary cursor gains hover without a mouse move). A move
  within the same hover target costs zero frames/restyles — the
  test asserts `Clean`.
- **Interaction restyle bounding.** Candidates = changed nodes +
  their descendants, recomputed per-node via the shared
  `compute_style_one` body (no drift vs whole-tree cascade).
  `.btn:hover` restyles exactly 1 node; `.card:hover .title`
  restyles the title only (counted in `interaction_changed`).
  Color-only ⇒ zero layout passes. A press that also focuses is
  still one node's delta. **Fixture-order lesson:** the test
  initially put `.btn:active` before `.btn:focus` (equal
  specificity ⇒ focus wins), which made release-after-press a
  legitimate no-op and the expected Δ==1 wrong; CSS reordered,
  `:active` last.
- **Click & capture.** Press captures; release goes to the capture
  target; `Click` fires iff capture == hit target. Release
  outside ⇒ no click. Leave clears hover. Hover targets never
  include disabled subtrees (a disabled button's label cannot be
  hovered).
- **Propagation.** Bubbling target→root, `stop_propagation()`
  checked between ancestors, handler lists cloned (re-entrant
  registration safe), each phase inside ONE `rs_reactive::batch`;
  flush + frame happen in `Pipeline::frame`.
- **Focus.** Tab/Shift-Tab in preorder over visible+focusable
  (button/input/`tabindex>=0`, not disabled, not `display:none`),
  wrapping. `:focus-visible` is its own flag (`focus_visible`):
  keyboard Tab sets it, mouse press clears it — split from
  `:focus`, which previously aliased it. Enter/Space on a focused
  button bubble a `Click`. Clicking a non-focusable point blurs.
  Hover/active/focus flags live in the arena interaction state,
  so a stylesheet reload (which swaps only the style map) preserves
  them by construction — tested.
- **Text field (narrow, per spec).** An `input` element with a
  text child registered via `Pipeline::bind_field(field,
  Signal<String>)`. Caret/anchor are GRAPHEME indices
  (`unicode-segmentation`): backspace/delete remove whole
  clusters (ZWJ emoji, combining sequences — tested). Insert
  replaces the selection; commit writes text child + bound signal
  + bubbles `on_input`. Arrows collapse/extend selection;
  Home/End = line bounds (Up=Home/Down=End, single-line field);
  click places caret by shaped grapheme half-widths; drag extends
  (captured moves dispatch immediately). External signal writes
  sync back with caret clamped (`sync_from_signals`; equal writes
  are suppressed by the signal, so typing echo is a no-op).
- **Caret blink.** Phase derives from a pipeline clock advanced
  only by the platform's 500 ms `WaitUntil` wake while a field is
  focused (`blink_active`); blurred ⇒ clock frozen, no wakes,
  idle stays 0%. Test: 20 ticks ⇒ exactly 20 flips/frames, 0
  layouts; after blur, `advance_clock` reports no flips. (Fixed
  during M6: the clock previously kept toggling the phase after
  blur; it now returns early when no field is focused.)
- **CSS cursor.** `cursor`/`pointer-events`/`z-index` are computed
  fields (inherited where CSS says so; categorized Composite in
  the restyle diff — they need a fresh hit-test, not layout).
  `cursor_for_hover` resolves the hovered node's cursor (fields
  default to `text`) and the platform applies it via
  `Window::set_cursor` every draw.
- **Session seam.** `rs_platform::Session { pipeline }` +
  `rs::run_interactive(component, session)`; `rs-platform` now
  depends on `rs-layout`. **Follow-up 5 decision:** the runtime-
  crate split is deferred to just before M8 (macro target API),
  not done piecemeal now; `rs-layout` exposing arena+pipeline+
  input is the interim single surface, re-exported by `rs`.
- **Panic strategy (follow-up 2).** The reactive core catches
  panics via `catch_unwind`, which requires `panic = "unwind"`.
  The workspace sets NO panic profile (verified: default unwind
  in dev+release; reviewer's "workspace sets this" corrected —
  nothing to find). Apps control their own profile, so CI now
  fails if ANY `Cargo.toml` sets `panic = "abort"` (grep step,
  probe-verified both ways), and this note + the README state the
  requirement. Without unwind a handler panic kills the app
  instead of marking the effect failed.

### M6 follow-ups closed (reviewer's M5 list)

- **(1) Font harness guard.** Every `text-*` fixture and
  `word-widths.html` now writes a `FONT_NOT_LOADED` marker when
  `document.fonts.check('<spec>')` is false for the exact spec it
  loaded; `regen-chromium.sh` exits loudly on the marker.
  Verified live: regen passes (19 cases) and `expected.json` is
  byte-identical — Inter genuinely loaded, numbers unchanged.
- **(3) Class-hole exact numbers.** `tests/acceptance.rs`
  `class_hole_toggle_exact_numbers`: paint-only class ⇒ Δrestyles
  1, Δlayout 0, Δframes 1; layout class ⇒ Δlayout 1; same classes
  ⇒ `Clean`, all zero. This required two fixes: `bind_classes` no
  longer marks layout-dirty unconditionally (the frame's category
  diff owns it), and the class-hole restyle now marks paint dirty
  per category so a paint-only toggle actually repaints (it
  previously returned `Clean` — restyle consumed, nothing drawn).
- **(4) Scaling 1k/10k/100k.** One text change: `nodes_visited`
  stays 2 and reshapes/fragments stay exactly 1 per change at
  every scale (structural guarantees hold). Wall-clock grows
  LINEARLY with N — release: **0.52 ms @1k, 17.6 ms @10k,
  248 ms @100k** per change. Cause: `PaintCache::paint` composes
  the whole display list every frame (preorder walk + a glyph
  `Vec` clone per text run). This is the known O(N) compose term:
  fine at UI scale (≤1k nodes is sub-ms), a bottleneck only for
  synthetic 100k trees. The cheap wins landed (fused frame()
  preorder scans 3→1, reserved output, skipped no-op box keys);
  an incremental display list (dirty-range recompose) is deferred
  work, recorded in `deferred.md`, to revisit before the macro
  generates large trees. The test asserts the structural numbers
  hard and bounds the timing against the documented linear term.

## M6.1 — incremental display list (implemented)

Reviewer pulled this forward from the M6 scaling follow-up (4):
M7 animations change something every frame, so an O(N)-per-frame
compose would tax every animated frame. Measured before M6.1
(release, one text change): 0.52 ms @1k, 17.6 ms @10k,
248 ms @100k — structural counters already flat (visited 2,
1 reshape, 1 fragment), wall-clock linear.

### Per-node chunks, composite uniforms, shared glyphs

- **Chunk store.** `PaintCache` holds one `NodeChunk` per node
  (rect template + text template at local origin + glyph `Arc` +
  `CompositeUniform`). Rebuilds iterate the *dirty set only*;
  the splice pass walks the cached order and reads chunks/rects
  from arena-indexed stores (`by_index`, generation-checked),
  so the hot loop does no hashing and no whole-tree scan beyond
  emitting the output list. Fragment counters count only
  visible chunks rebuilt, once per node.
- **Composite-only = uniform only.** Opacity was previously
  baked into chunk fill/border colours, so an opacity change
  rebuilt the fragment. It now lives in `CompositeUniform{
  alpha, transform}` and is folded per-primitive at splice time:
  an opacity change rebuilds **zero** chunks (unit test
  `opacity_change_rebuilds_no_chunk_only_uniform`). That is
  per-primitive alpha, *not* CSS group opacity — where children
  overlap the result differs from a browser. The group-opacity
  question (offscreen layer in M7) is recorded in `deferred.md`;
  M7's transform/alpha uniforms consume exactly this seam.
- **Glyph sharing.** `DrawCmd::TextRun.glyphs` is now
  `Arc<[PlacedGlyph]>` end-to-end (engine → paint → renderer →
  overlay → headless tests). Recomposing a frame bumps refcounts
  instead of cloning a `Vec` per text run; a `ptr_eq` unit test
  proves the cache and a fresh `paint_all` share the same run.
- **One compose per frame.** The step-4 wart (first compose
  discarded when layout + hover both changed) is fixed: the
  frame re-evaluates hover after layout *before* composing,
  layout-affecting step-4 restyles defer to `pending_layout`,
  and exactly one `paint()` runs. `PaintCache::composes`
  counts calls and the acceptance suite asserts Δcomposes == 1
  on the combined layout+hover frame.

### The two linear terms found, and the layout fast path

Profiling at 100k nodes (release) isolated two terms:

1. **Taffy container redistribution (~52–65 ms).** `mark_dirty`
   clears a container's cache, so its algorithm re-probes every
   child — and leaf entries stored under `PerformLayout` inputs
   miss under the `MinContent`/`MaxContent` measure-mode inputs
   the container tries first. Only 3 measure calls for one dirty
   leaf. Block containers pay it too (≈48 ms); it is not
   flex-specific. Taffy 0.16.1 exposes no knob to avoid it (no
   cache injection, no selective clean).
2. **Paint hash probes (~75 ns each).** Eliminated by the
   arena-indexed splice stores above.

**Measure-stable swap fast path** (`tree.rs`, inside
`LayoutTree::compute`): when the dirty set is *only* text leaves
whose style is unchanged (`style_dirty` false), sizes are all
`Auto`, no percent padding / auto margins / grow, and the
ancestor chain is a single-column `Block`/flex-column chain
that provably only grows/shifts vertically (or, for content-mode
leaves, changes on one axis), the layout is updated by
re-measuring just those leaves and shifting the chain's stored
rects — two-phase (validate, then commit), falling back to the
full Taffy pass on any failed check. The differential fuzz
(`persistent_tree`, 300 random mutations vs the rebuild
reference, tol 0.02) runs *with the swap live* and caught three
real bugs before it went green: ancestor chain order
(parent-first, not root-first), memo stored size must be the
**content** size (Taffy adds padding/border on the slow path),
and `Block` containers flow vertically despite the default
`flex_direction: Row`. Known limitation: the swap cannot clear
Taffy's own dirty marks (no public API), so the next *full* pass
pays one redistribution — amortised once per style/structural
change, and the pipeline's Clean gate never calls `compute` on
Clean frames.

### Numbers and residuals (honest)

Release, one text change, structural counters flat at every
scale (visited 2, 1 reshape, 1 fragment, 1 compose):
**0.032 ms @1k, 0.249 ms @10k, 7.73 ms @100k** (was
0.52/17.6/248). The debug suite now runs
`scaling_structural_flat_1k` (48 s → 0.37 s for the acceptance
suite); wall-clock lives in `#[ignore]`d
`scaling_wallclock_1k_10k_100k` (bounds 1.0/2.0/30.0 ms,
~3–4× measured) run in **release in CI** (M6.1 smaller item 3).

Residual linear term, stated plainly: the frame API still
materialises a whole-scene `Vec<DrawCmd>` per frame, so output
construction is O(cmds) by construction (≈7 ms at 100k,
sub-ms at UI scale). Streaming per-node chunks/uniforms to the
GPU — and the renderer's still-full recompile on any scene
change — is M7 renderer work; the uniform seam built here is
what it consumes. Claim: *structural* work per change is flat;
wall-clock is ~32× faster at 100k and trivial at spec scale.

### Smaller items closed here

1. Subtree skip locked in by test
   (`pointer_events_and_disabled_skip_whole_subtrees`): a
   `pointer-events:none` (or `disabled`) ancestor makes the
   whole subtree inert, including a child that re-enables
   `pointer-events:auto`. Deliberate simplification vs CSS;
   changing it later is now a conscious edit.
2. Selection z-order wart recorded in `deferred.md` verbatim:
   "selection drawn over the text" (alpha 0.35 rect appended
   after paint, tints glyphs).
3. Scaling test split + CI release step (above).
4. Cursor value testable headlessly: `cursor_for_hover` returns
   the resolved `Cursor` (tests assert `Pointer`/`Text`/
   `NotAllowed`/`Default`); `rs-platform` maps it to the winit
   `CursorIcon` (unit-tested there). Only the OS cursor shape
   itself needs the visual check.
5. CI: repo was already pushed after M6 (merge `04e2913`,
   tags m1–m6 up); this push triggers the next run including
   the new release-scaling step. The builder cannot poll
   GitHub Actions (no `gh`) — first-run results must be pasted
   from the Actions tab.

## M6.1 follow-ups (before M7)

1. **Watcher flake root-caused and fixed.** The `plain_write`
   test's `wait_for` took the *last* queued event and asserted on
   it; a save can legitimately produce a stale-read delivery
   first (debounce window drains, a straggler event lands, a
   second read follows), so under load the asserted event could
   be the stale one. Fixes: the debouncer re-checks for a fresh
   relevant event immediately before reading (swallow + extend
   the drain instead of delivering a stale snapshot followed by
   the correct one), and tests now wait **content-matched**
   (`wait_for_text(needle)`, 30 s timeout, other events skipped).
   Evidence: 50/50 clean locally after the fix; CI gains a
   dedicated `watcher-loop` job running the suite 50×.
2. **Swap kill-switch + wider fuzz.** `LayoutTree::
   set_swap_enabled(bool)` (default on). The differential fuzz
   now runs 20 seeds × 300 steps in *both* modes against the
   rebuild reference, and every failure prints
   `seed=… swap=… step=… (op)` — the xorshift sequence is fully
   determined by the seed, so any failure replays exactly.
   The wider run immediately caught a real bug at seed
   `0x6283e14666e2ac18` step 38: after a reparent,
   `sync_structure` invalidated the swap (`style_dirty`) but
   left `rects_valid` set with rects describing the *old* tree
   shape; the incremental `refresh_rects` prune then kept a
   subtree whose root rect coincided while descendants held
   pre-move offsets (y 100.8 vs correct 19.2). Fix: the
   reconcile branch clears `rects` + `rects_valid`, forcing one
   full accumulate; incremental refresh resumes next pass.
   Fuzz green 20×300×2 after.
3. **CI build-only jobs** for Windows and macOS
   (`cargo build --workspace --examples`, GPU tests skipped) —
   M10 platform breakage is now caught cheap, early.
4. **CI first-run results** still need pasting from the Actions
   tab (builder has no `gh`); the two new jobs amplify that.
5. **`visual-check.sh`** added at repo root: launches rs-card,
   rs-layout, rs-text, rs-form, rs-hot in sequence with a
   per-example checklist (resize, minimize/restore, HiDPI
   sharpness, idle CPU, form interactions, hot-reload
   overlay). One command, ~5 minutes, on the user's machine.

## M7 — transitions, keyframes, persistent instanced renderer

**First task (reviewer's): persistent GPU buffers.** The rect
renderer is now INSTANCED: one constant 6-vertex unit quad
buffer (uploaded once, never rebuilt) + a per-instance row
buffer (112 B: center/half/radius/border/fills + re-based
matrix + world clip). The vertex shader works in LOCAL space
(`local = center + corner*(half+2)`), so the SDF stays exact
under any affine transform without a shader-side inverse;
the matrix is re-based about the rect center
(`world = center + M*(local-center) + ef`) which also bakes
the CSS `transform-origin` (default 50%/50%) in at compile
time. The AA fringe derives from the matrix's max singular
scale. `Renderer::redraw` diffs instance rows against the
previous frame and issues ONE `write_buffer` over the changed
span `[first*112 .. ]`; the instance buffer only grows
(geometric doubling, else untouched) and only growth bumps
`vertex_buffer_rebuilds`. Counters: `bytes_uploaded`,
`buffer_uploads`. Two shader lessons, both caught by the
headless pixel probes: a varying named `clip` collides with
`@builtin(position) clip` (renamed `clip_r`), and a non-indexed
quad needs 6 vertices (0..6), not 4 (that draws one triangle —
the shrinking-triangle probe scan found it).

**Measured (1000 nodes, release, stepped clock, software
adapter):** every flight frame `Drew`; Δlayout_passes == 0,
Δfragments_rebuilt == 0, Δshaping_runs == 0 over 60 frames;
pipeline CPU ≈ 2.1 ms/frame avg (budget 16 ms vsync);
pipeline+GPU readback ≈ 4.9 ms avg, worst 6.2 ms; bytes
uploaded exactly 112000 B/frame (1000 changed rows × 112 B);
exactly 1 buffer upload/frame; 0 vertex-buffer rebuilds
after frame 1. HeadlessRenderer (persistent device/pipeline/
rows, rects only) drives the bench; windowed text still
full-recompiles on any scene change — documented residual.
Perf hunt note: the first bench profile pointed at the tick,
and the real culprit was two `anim_overrides.clone()` deep
clones + per-node style clones in the restore/repatch loops
while animating (~1.2 ms/frame at 1000 nodes). Both loops now
iterate node ids and clone only when a layout/paint patch
actually needs an effective style; composite-only nodes (the
fast path) clone nothing.

**Clock.** One injectable clock (`Pipeline::clock_ms`),
advanced by `advance_time(dt)` (tests step it deterministically)
or by the platform from real elapsed time (capped 100 ms/frame)
while `animations_active()`. Caret blink derives from the same
clock, so blink + animation share one timer wake; idle (nothing
active, no blink) is `ControlFlow::Wait` — 0% CPU. "Active"
uses `is_active_at(now)`: a finished forwards-fill animation
stays *applied* but is not *active*, so the platform idles and
the frame tick returns `Clean` when overrides are unchanged
(settled fast path) instead of recomposing identical values
forever.

**Style split (the load-bearing design).** `base_styles` =
pristine cascade output; `styles` = effective (base + this
frame's layout/paint overrides). ALL diffs (reload, restyle,
class-hole) read/write base, so animated values can't poison
the next diff (phantom transitions, broken reload snap).
Each tick: restore base into `styles`+tree for nodes whose
previous overrides existed, then re-patch from fresh overrides
(composite props never touch styles — they flow into the
splice uniform and the GPU row). Layout/paint overrides pay
their category honestly per frame (layout: `tree.set_style`
+ dirty; test asserts a layout pass every flight frame).

**Transitions.** Start only when a computed value changes at
runtime (class-hole, interaction restyle) — never on mount
(no old style), never on reload (`reload_styles` stops all
animations and snaps; the tick's restore path undoes any
mid-flight patch so the snap frame is drawn, not skipped).
Interruption starts from the *current interpolated* override,
retargeting the same (node, prop). Specs come from the NEW
style (`transition_specs`: shorthand comma entries with
paren-aware splitting + per-index longhand override; exact
property beats `all`, later exact entry wins). Duration 0 =
snap (not recorded).

**Easing.** linear/ease/ease-in/ease-out/ease-in-out/
cubic-bezier (x clamped 0..1, y may overshoot; Newton 8
iterations + bisection 40 fallback)/steps(n, jump-*).
Unit-tested against CSS-spec known values (ease(0.5)≈0.8024,
ease-in(0.5)≈0.3153, ease-out symmetric, steps jump-end/start
edges, overshoot > 1).

**Keyframes.** `@keyframes` parsed (lightningcss), names
matched against the node's `animation` shorthand + longhands
(per-index override, first-entry semantics via
`animation_params`). Missing `from`/`to` stops synthesize
endpoints from the computed style. Direction/fill/iteration
(incl. infinite) per CSS. No-restart semantics: a sync with
the same name as the running animation keeps it flying;
`previous_name` is stored per queued node (HashMap) so the
drain can tell "same name re-synced" from "name changed →
restart". Structural frames queue syncs only for live arena
nodes and prune dead entries from both style maps (a removed
node's animation can never resurrect — leak-checked:
`live_animations() == 0` after removal).

**Interpolation.** Numbers/lengths lerp; colors lerp in
PREMULTIPLIED linear sRGB (documented choice: hue-stable
fades; Oklab rejected for v1); transforms lerp component-wise
when the function lists match, else via matrix lerp;
non-interpolatable pairs flip at 50%. Bare `scale`/`translate`/
`rotate` CSS properties parse bare values (`scale: 0.96`,
`rotate: 45deg`) as well as function syntax — the function-only
parser silently produced identity transforms for bare values
(caught by tests). `%` length endpoints capture in px at
start against the node's own rect (documented deviation).
Group opacity: per-primitive alpha for v1 (reviewer decision);
overlapping children under `opacity < 1` show through each
other — visible in `rs-motion`, offscreen layers are M10.

**Hit testing.** `HitContext.matrices` carries each node's
world matrix (composed in the paint splice, local coords,
positioned at composition); `to_local` applies the inverse
(singular → unhittable). A 0.96-scaled button hit-tests its
scaled box (test: scaled corner hits, unscaled sliver misses).
`overflow: hidden` clips use the AABB of the transformed
rect. Caret/selection overlays use the world matrix too.
Reduced motion: manual `set_reduced_motion` flag (winit 0.30
exposes no OS setting — grep-verified); on → transitions are
suppressed, keyframe animations record their end state
(zero-duration forwards fill), and enabling it mid-flight
re-syncs so end states land.

**Scaling regression caught + fixed (M7):** the M7 splice
regressed the 100k one-change bench from 7.73 ms to ~30 ms
(structural counters exact, time only). Bucket timing put
27 ms inside `paint()`: the splice had gained two hash probes
per node (`styles.get`, `overrides` lookup) over a 100k-entry
map, plus a parent-chain `depth_of` walk. Fixes: cache
`clips_children` on the chunk (refreshed in the uniform pass),
probe `styles` only when that node actually has overrides
(and skip the overrides map entirely when it is empty), and
track depth incrementally from preorder shape (parent
identity vs stack top). Re-measured: **0.042 / 0.361 / 11.4 ms**
at 1k/10k/100k. Lesson recorded: the splice hot loop is
hash-free by design (M6.1); any per-node probe there is a
scaling regression, and the `#[ignore]`d release bench is the
only thing that sees it — run it every milestone.

**Bugs the tests caught this milestone:** reload/reduced-motion
clearing overrides defeated the tick restore (snap frame
skipped → `Clean` over stale pixels); composite-only vanished
overrides never refreshed the spliced uniform (needs paint
dirty); zero-duration reduced-motion recordings sampled the
START frame (`progress_at` now returns end_progress for
duration 0); structural sync queue resurrecting removed
nodes' animations.

## M8 — design note (`component!` macro), FOR REVIEW before any macro code

Written 2026-12-13 from the M8 brief. **No macro code and no crate split
until this note is approved.** M7 follow-ups are folded in (§12).

### 0. Toolchain probes (verified, not assumed)

- `rustc 1.99.0-nightly (969b803cb 2026-08-09)`, stable `1.98.1` also
  installed; CI (`.github/workflows/ci.yml`) pins **stable** in all
  three jobs. Anything M8 relies on must work on stable.
- `proc_macro::Span::call_site().file()` → `String`: **works on stable
  and nightly** (probe macro printed `SPANFILE=src/main.rs line=1
  col=12` under both). Returns the path as rustc sees it (workspace-
  relative in cargo builds).
- `proc_macro2::Span::byte_range()` (needs `span-locations` feature,
  not currently in the workspace dep): **nightly-only in practice** —
  stable returns `0..0` silently (probe). So dev metadata must NOT be
  built on byte ranges alone. Decision: record `(file, start_line,
  start_col, end_line, end_col)` per block via `Span::start()/end()`
  (available on stable with `span-locations`); M9 re-reads the file
  and slices by line/col. Add `span-locations` to the `proc-macro2`
  dep **in `rs-macro` only** (feature unification handles the rest).
- `syn::ext::IdentExt::parse_any`: parses `box` fine on stable
  (probe: `parse_any=Ok("box")`). Tags use `parse_any`;
  `if`/`for`/`else` are peeked and handled as control flow first.
- `syn 2.0.119` workspace features are `["full", "parsing"]` — enough
  for the custom `Parse` impl. `rs-macro` already deps syn/quote/
  proc-macro2 and already declares a `hot-reload` feature (§7 hook).
- lightningcss `=1.0.0-alpha.72` AST (probe): `CssRuleList(pub Vec)`,
  `StyleRule.selectors: SelectorList(pub Vec<Selector>)`,
  `Selector::iter()` / `iter_raw_match_order()`, `From<Vec<Component>>`
  for `Selector`, `specificity()`. Scoping (§5) clones a selector's
  components, inserts `Component::Class(scope)`, rebuilds via `From`.
- Network fetch works in this environment: `trybuild 1.0.127`,
  `insta 1.49.0` downloaded clean; will be pinned in `Cargo.lock`.
  (Workspace comment says builds should work offline for existing
  deps; the two new dev-deps are the only additions, CI fetches them.)

### 1. Component naming — DECISION FOR APPROVAL (D1)

**Recommendation: the header name is mandatory.** `component! Counter
{ ... }`. Absent name → `syn::Error` at the macro call span:
"component! needs a name, e.g. `component! Counter { ... }`".

Tradeoff recorded:

- Spec §3 explicitly sanctions picking one approach ("The component
  name comes from an optional header …, or from the enclosing module
  or file name. Pick one approach and document it.").
- Inference via `Span::file()` stem makes the §3 example compile
  *unchanged* only in a file named `counter.rs` — which breaks the
  `rs*` naming rule for examples (`rs-counter.rs` → `RsCounter` ≠
  `Counter`), makes renaming a file a breaking API change, and makes
  **two components in one file impossible** — which M8 acceptance
  itself needs (the `.card`/`.primary` conflict test).
- Path form from `Span::file()` varies by invocation (relative vs
  absolute), so inferred names are less stable than they look.
- Cost of mandatory: the §3 example gains one word (`Counter`).
  `rs::run(Counter)` is unchanged. This is the **one allowed
  difference**, documented in README and here.

`Span::file()` is still used: scope-id derivation (§5) and dev
metadata (§7 use the file path, not the name alone).

### 2. M8.0 crate split (own tagged commit `m8.0`, gates green, tests unchanged)

New crate **`crates/rs-runtime`** (name per `rs*` rule). It moves
**verbatim** from `rs-layout`: `node`, `input`, `pipeline`, `paint`,
`anim`, `tree`, `restyle`, `cascade`, `selector_match`, `layout`, and
the `Rect` type. Deps: `rs-reactive`, `rs-style`, `rs-render`
(`Counters`, `Affine2`, `TextEngine`), blank `taffy`,
`unicode-segmentation` — moved with the code. This is the crate that
owns tree + pipeline + holes + animations.

`rs-layout` becomes a **shim** (DECISION D2): its `lib.rs` is
`pub use rs_runtime::*;` plus a doc comment. Rationale: every
existing import (`rs_layout::Pipeline`, `rs_layout::input::…`) and
every test file under `crates/rs-layout/tests/` stays byte-identical;
`cargo test -p rs-layout` keeps meaning "the integration suite".
Deleting the shim would force import-path churn in ~7 test files and
all examples for no behavioural gain. The shim carries no logic and
can be deleted later without ceremony.

`crates/rs/src/lib.rs` re-exports `pub use rs_runtime as runtime;`
(keeps `pub use rs_layout as layout;` for compat). `rs-platform`
keeps depending on `rs-layout` (shim) — unchanged file. CI steps
naming `rs-layout` keep working; M8 adds explicit release-bench steps
by new crate name where needed (§12).

M8.0 is **pure moves**: no behaviour changes, no `Rc<RefCell>` wraps.
Interior-mutability changes the template builder needs (§3) land in
M8.1, after the `m8.0` tag, so a split regression is distinguishable
from a builder regression.

### 3. Runtime template/hole API (the small surface generated code targets)

```rust
// rs-runtime::template
pub struct Template {
    pub root: TemplateNode,
    pub style: &'static str,        // raw CSS text from the macro
    pub scope_id: &'static str,     // "rs-Counter-<16 hex>"
    #[cfg(feature = "hot-reload")]
    pub dev: Option<DevMeta>,       // §7; absent in release builds
}

pub enum TemplateNode {
    Element(ElementTpl),
    Text(TextTpl),
    If { id: usize },               // indexes HoleSet.ifs / if_conds
    For { id: usize },              // indexes HoleSet.fors
    Component { id: usize },        // indexes HoleSet.components
    Children,                       // the children slot (§6)
}

pub struct ElementTpl {
    pub tag: &'static str,                       // box/text/button/…
    pub id: Option<&'static str>,                // #name sugar only
    pub classes: &'static [&'static str],        // static .classes
    pub cond_classes: Vec<(&'static str, usize)>,// .name(cond) → HoleSet.cond_classes
    pub class_hole: Option<usize>,               // class(expr) full list
    pub attrs: Vec<AttrTpl>,                     // name=value(expr)/"lit"
    pub events: Vec<(&'static str, usize)>,      // "click" → HoleSet.events
    pub children: Vec<TemplateNode>,
}
pub enum AttrVal { Static(&'static str), Hole(usize) }  // HoleSet.attrs
pub struct TextTpl { pub hole: Option<usize>, pub literal: &'static str }

pub struct HoleSet {
    pub texts: Vec<Rc<dyn Fn() -> String>>,
    pub cond_classes: Vec<Rc<dyn Fn() -> bool>>,
    pub class_lists: Vec<Rc<dyn Fn() -> Vec<String>>>,
    pub attrs: Vec<Rc<dyn Fn() -> String>>,
    pub events: Vec<Rc<dyn Fn(&mut Event)>>,
    pub if_conds: Vec<Rc<dyn Fn() -> bool>>,
    pub ifs: Vec<Rc<dyn Fn(&mut MountCtx, Option<NodeId>) -> Mounted>>,
    pub fors: Vec<Rc<dyn Fn(&mut MountCtx, Option<NodeId>) -> Mounted>>,
    pub components: Vec<Rc<dyn Fn(&mut MountCtx, Option<NodeId>) -> Mounted>>,
}
```

Indexing is **per-kind** (DECISION D3; §7's example numbering is
illustrative — heterogeneous closures cannot share one typed array
without an enum-of-closures, which buys nothing). Numbering is
deterministic and documented; one pre-order walk assigns ids:

1. Visiting an element: attributes in source order, then
   `.cond(cond)` classes in source order, then `class(expr)`, then
   event handlers in source order, then children recursively.
2. `text {}` hole at visit. `if`: cond id at visit, then the
   then-branch walk, then the else-branch walk (branch-internal holes
   continue the same per-kind counters; closures are created once by
   the root mount, effects only when a branch actually mounts).
3. `for`: list id at visit, then the row-template walk.
4. Component use: prop expressions are **not holes** (evaluated once
   at mount; signal props stay reactive through their handles), then
   the children fragment walk continues the parent's counters.

Insta snapshots of expansions (§9) pin this order in review.

`MountCtx` is the builder's context — all `Rc` handles, `Clone`:

```rust
pub struct MountCtx {
    arena: Rc<RefCell<NodeArena>>,          // already shared (M5 sinks)
    input: Rc<RefCell<InputDispatcher>>,     // M8.1: wrapped (was a plain field)
    holes: Rc<HoleSet>,
    text_sink: Rc<RefCell<HashSet<NodeId>>>, // existing M6.1 sink
    restyle_needed: Rc<Cell<bool>>,          // existing sink pattern
    structural: Rc<Cell<bool>>,              // NEW sink, merged by frame()
    scope_class: &'static str,               // current; swapped for children
    parent_scope_class: Option<&'static str>,// child-root rule (§5)
}
impl MountCtx {
    pub fn mount(&mut self, tpl: &Template, parent: Option<NodeId>) -> Mounted;
    pub fn mount_fragment(&mut self, nodes: &[TemplateNode], parent: NodeId) -> Vec<NodeId>;
    pub fn with_scope_class<R>(&mut self, cls: &'static str, f: impl FnOnce(&mut Self) -> R) -> R;
}
pub struct Mounted { pub root: NodeId, /* scope + hole-set keep-alive */ }
impl Mounted { pub fn dispose(self); }  // scope dispose + arena.remove + sinks
```

Pipeline integration: `Pipeline::mount_component(&mut self, tpl,
holes) -> Mounted` builds the `MountCtx` from pipeline internals.
Mounts during normal setup have `&mut Pipeline`; mounts inside
effects (if/for re-evaluation during `frame()` flush) use cloned
`MountCtx` handles — the M5 three-phase driver already runs effects
borrow-free, and `bind_text` proves effects can mutate the arena
through the `Rc`. `frame()` merges the structural sink next to the
existing text/restyle sinks.

Two `rs-reactive` additions (with unit tests, M8.1): `ScopeGuard`
currently has no re-entry API. Branch/row re-mounts need
`enter()`/`leave()` (set/restore `current_scope`) so effects created
on re-mount register to the fresh branch scope, while disposal stays
synchronous (the leak tests count subscriptions immediately).

Unmount semantics: scope disposed **synchronously**
(subscriptions gone at once — that is what the leak counts assert),
arena subtree removed + structural sink set; animation cancellation
happens through the existing next-frame `retain_alive` prune, and
the tests assert `live_animations() == 0` after one settling frame.
Stale input-handler entries for dead `NodeId`s are unreachable by hit
testing; handler-map pruning lands next to the anim prune if missing.

`Component` trait grows a `mount` method (generated impls only);
`rs::run(Counter)` builds an empty pipeline, mounts, and hands
`Session { pipeline, mounted }` to the platform. `Session::new`
keeps its signature (hand-built path), gaining a `mounted: Vec<Mounted>`
field defaulting to empty, so pre-port examples still compile.
Generated paths are `::rs::runtime::…` / `::rs::reactive::…` — user
code never names `rs-runtime` directly, and `rs-macro` depends on
none of the runtime crates (tokens only).

### 4. DSL grammar

Blocks: `props`, `state`, `memo`, `fn`, `view`, `style` (unknown →
error). Order flexible; `view` required, `style` optional (empty =
no rules). `props`/`state`/`memo`/`fn` names share one namespace —
duplicates are a macro error.

- `state name = expr;` → `Signal::new(expr)`, evaluated once at
  mount (may read earlier signals with `.get()`).
- `memo name = expr;` → `Memo::new(move || expr)`.
- `fn name(sig) -> T { body }` → generated as an `Rc`-wrapped closure
  local (DECISION D5: a real `fn` item cannot capture mount locals).
  Holes shadow-clone referenced state/memo/helper/prop idents:
  generated per hole, `{ let count = count.clone(); Rc::new(move ||
  …original tokens…) }`. User tokens and spans are **untouched**, so
  type errors point at the written expression. `Signal<T>`/handles
  are `Clone`; helper closures are `Rc` (cheap clone, callable).
- `text { expr }` / `text { "lit" }`; a bare string literal as a child
  is a static text node (§7's `"Add"`). Non-literal expr anywhere
  else (text, attr value, `class(expr)`) is a hole → `expr.to_string()`.
- Tags: `box`, `text`, `button`, `input`, `image`, `scroll` (spec
  §3), parsed with `parse_any`. Capitalised ident = component use.
  Anything else → unknown-tag error listing the builtins.
  `image`/`scroll` are semantic elements in v1 (no bitmap paint, no
  scrolling — deferred.md already covers scroll; image likewise).
- Element tail: `.class`, `.cond_class(expr)` (DECISION: **the**
  conditional-class form; generated `move || -> bool { expr }`, final
  class list = static ∪ active conds ∪ `class(expr)` ∪ scope class),
  `#id`, then call-like attrs in any order: `on_click(closure)`
  (handlers: `on_pointer_move/press/release`, `on_click`, `on_key`,
  `on_input`; closure may be `|| …` or `|ev| …` — adapted to
  `Fn(&mut Event)`, non-closure → error), `value(expr)` on `input`
  = two-way `bind_field` (expr evaluated once at mount; builder
  auto-creates the field's text child), other `name(expr)` = attr
  hole, `name("lit")` = static attr. Dynamic `id(expr)` is rejected
  v1 (id is template-static; use `#name` or classes).
- `if expr { … } else { … }` (`else` optional). Condition parsed to
  the block brace (struct-literal-free parse; parenthesised
  conditions always work).
- `for item in expr { … }` and `for item in expr key keyexpr { … }`
  (DECISION D7, §6). Index keys when `key` omitted.
- Component use: `Card(title: "Hi", count: sig) { …children… }`.
  Missing prop field → ordinary Rust struct-literal error at the
  call span. `children` as a bare view node is the slot.

### 5. Scoped styles (runtime-side, in `rs-style`)

Macro emits raw CSS text + scope id only. At mount,
`Pipeline::add_scoped_styles(css, scope_id, filename, line_offset)`
calls (new, in `rs-style` next to the parser) `scope_stylesheet` →
`parse_stylesheet` then, per rule/selector: clone components, insert
`Component::Class(scope_class)` at the end of **every compound**
(before each `Component::Combinator` and at the end), rebuild via
`From<Vec<Component>>` so specificity recomputes. `:not(...)`/
`:is(...)` interiors are **not** descended into (matches CSS
scoping; the scope requirement applies to the compound carrying the
pseudo). Universal `*` becomes `*.scope`. Lists were already split
per-selector at M2.1. Specificity rises by `(0,1,0)` per compound —
documented; scoped selectors are disjoint across components, so
order between them never decides anything.

Effective rules invariant: `Pipeline` stores global rules separately
from per-scope rule sets (registration order preserved); the flat
rule vec is rebuilt only on mount/reload. `reload_styles` (M4 hot
path) replaces globals and keeps scoped sets;
`reload_scoped(scope_id, css)` is the M9 seam.

Every element a template creates gets the scope class. A nested
component's **root** element additionally gets the parent scope
class (DECISION D6, Vue-style: parents may style a child's root,
never its internals). The `children` fragment mounts under the
**parent's** scope class (creator owns styling), via
`with_scope_class` in the generated children closure.

Scope id: FNV-1a-64 over `file_path + '\n' + Name`, formatted
`rs-<lowername>-<16 hex>`. Deterministic across builds (no
`RandomState`); unique per (file, name) — same-file duplicate names
already collide as generated structs. Renaming a file changes the id
(documented; M9 state keys are `(id, state name)`).

Tests: combinators (` `, `>`, `+`, `~`), `:hover`/`:active` end
compounds, `:not()` interior untouched, lists, `*`, type+class+pseudo,
specificity values — plus end-to-end computed-style + pixel probe.

DECISION D4 (style text): primary extraction slices the **source
file** at expansion (read via `Span::file()`, slice by line/col) —
preserves newlines/comments, so warning line-mapping is exact.
Fallback if the read fails: `TokenStream::to_string()` (valid CSS,
line mapping degrades). Warning/rule lines get `+ (style_block_start_line - 1)`.

### 6. `if` / `for` semantics

**if:** builder mounts the taken branch in a fresh scope and records
its child index. The condition effect re-evaluates on signal change:
dispose scope → `arena.remove(root)` → mount other branch in a new
scope at the clamped recorded index. Sibling order preserved (test
with a following sibling). No layout during the effect itself; the
structural sink makes the same `frame()` lay out once.

**for:** a driver effect owns `Vec<Row { key, mounted }>`. Each
evaluation: read list → compute keys → reuse/mount/dispose → fix
arena order with `insert_child`/`reparent` → structural sink.
Keyed: matched key reuses the row mount (per-row state and scope
survive moves); the factory is **not** re-run for an existing key —
item values are captured at row mount, so rows update through
signals inside item fields (the `rs-todo` pattern:
`Todo { id, title: Signal<String>, done: Signal<bool> }`, `Clone`).
Same-key replacement with different non-signal fields is stale until
unmount — documented caveat. Unkeyed: reuse by index; if the item at
that index changed (`PartialEq`), dispose + remount (state resets —
the documented index-key caveat). Duplicate keys: first matches,
later duplicates always mount fresh (no panic inside a flush).
Empty list disposes all rows. Items must be `Clone` (keyed) /
`Clone + PartialEq` (unkeyed). Row mount = row scope + row factory,
both generated; the driver itself is generic runtime code erased
once into `HoleSet.fors` at the macro boundary.

### 7. Props, children, dev metadata

Props block (DECISION D8 — spec §3 shows only the use side):
`props { title: String, count: Signal<i32> }` → generated
`pub struct NameProps { pub title: String, … }`; no defaults in v1.
Use site builds it as a struct literal and calls
`Name::mount_component(ctx, parent, props, children_closure)`.
Signal props are handles; a parent `Signal` passed down subscribes
the child's holes directly (acceptance test: parent write → child
text reshapes exactly once). `children` slot: bare `children` node;
used at most once (twice = macro error), absent slot ⇒ children not
mounted, absent children ⇒ slot mounts nothing. Both documented.

Dev metadata: `rs`'s `hot-reload` feature forwards to `rs-macro`,
`rs-runtime`, and `rs-dev` (single switch). Macro emits `dev:
Some(DevMeta{…})` only under its feature; `Template.dev` exists only
under `rs-runtime`'s — mismatched direct-dependency feature sets are
a compile error, documented. Release: no field, no path strings.
M9's actual swap is out of scope. Verification at close-out:
existing `cargo tree -p rs` notify gate + hot-feature tree +
`strings` on a release example binary (no `src/rs-…` paths) + size
comparison recorded in the M8 report.

### 8. Examples port inventory

All six hand-built examples become `component!` apps (manual
`Pipeline`/`Session` only where the demo is *about* that seam):
`rs-window` (M0 stub) → minimal component shell answered by
`rs::run(Counter)`; `rs-card`, `rs-layout`, `rs-text` (currently
SceneFn/snapshot demos) → component apps preserving their visual
subject on the pipeline path; `rs-form` → component with
`value(draft)` + handlers; `rs-motion` → component (transitions/
keyframes unchanged); `rs-hot` → component + watcher driving
`reload_styles` for globals (scoped sets survive; M9 owns component
swap). New **`rs-todo`**: `Signal<String>` draft + `value(draft)` +
add-button handler clearing the draft, `for todo in todos key
todo.id` rows with `Signal<bool>` done-toggle class via
`.done(todo.done.get())`-style cond hole… (cond exprs read signals —
tracking is automatic), and an `if` empty-state. The hand-built
arena API remains the internal layer (runtime + tests), per brief.

### 9. Test plan

- **trybuild** (`crates/rs-macro/tests/`, exact `.stderr` pinned):
  unknown tag (`div`), unknown block (`styles {}`), missing brace
  (unclosed `view` → syn's EOF message, pinned), duplicate `state`
  name (message carries first-declaration line), handler not a
  closure, unclosed `style` block (our error: manual depth scan);
  bonus: missing component name, dynamic `id(expr)`, duplicate
  `children` slot.
- **insta snapshots** (`rs-macro` dev-dep): expansion of Counter and
  of an if/for/props example; `INSTA_UPDATE=never` in CI.
- **Counter acceptance** (headless pipeline): click →
  `signal_writes +1, effect_runs +1, shaping +1, layout_passes +1
  (visited 2), fragments +1, frames +1`; same-value write → all
  deltas 0. Identical numbers to the hand-built M5 test.
- **Scoped conflict:** two components, both `.card`/`.primary` with
  conflicting backgrounds → computed-style asserts differ + pixel
  probe (`HeadlessRenderer`, Software) matches each colour.
- **Leaks:** `if` toggled 100× and list grow/shrink → after settle,
  `live_subscriptions`, live-node count (preorder from root), and
  `live_animations()` all at baseline.
- **Keyed list:** 1,000 items; append 1 → factory counter `+1`,
  existing row `NodeId`s unchanged, shaping delta 0; reverse →
  same ids, arena order reversed, shaping delta 0, factory `+0`.
- **Props:** parent signal → child updates; cond-class end-to-end.
- **CI:** workspace tests (includes swap fuzz both modes, 20×300 —
  already in `persistent_tree.rs`, runs under the workspace step),
  trybuild included, plus new explicit release steps: scaling
  bench, animation bench, text bench (§12); Windows/macOS example
  builds already compile `rs-todo` automatically.

### 10. Honest tooling limits / docs

README gains: rust-analyzer does not autocomplete inside `view`
(the DSL is not Rust), but hole expressions are real `syn::Expr`, so
type errors, go-to-def on idents, and elisp-level diagnostics still
work. `deferred.md`/`decisions.md` updated per §12; spec §3
difference (mandatory name) noted where the example is quoted.

### 11. Phasing

1. **M8.0** — crate split only (§2), tag `m8.0`.
2. **M8.1** — template/holes builder, `MountCtx`, input
   interior-wrap, reactive `enter`/`leave`, `scope_stylesheet` +
   scoped-rule storage; runtime-level tests with hand-built
   templates.
3. **M8.2** — `rs-macro` parser/codegen, trybuild, insta.
4. **M8.3** — acceptance tests, example ports, `rs-todo`, text
   bench, reduced-motion `Session` API, docs.
5. Close-out gates both feature configs, release benches, tree/
   strings checks, tag `m8`.

### 12. M7 follow-ups folded in

1. **Text bench:** `#[ignore]` release test — 1,000 animated nodes
   each with a text run; reports frame ms + glyph bytes re-uploaded
   (needs `counters.note_upload` in the text present path — small
   `rs-render` change, M8.3). Glyph instancing scheduled pre-M10 in
   `deferred.md` (new item added in M8.3; UI kit is mostly text).
2. **Reduced motion:** `Pipeline::set_reduced_motion` is already
   `pub`; add `Session::set_reduced_motion(&mut self, on)` so apps
   reach it without touching pipeline internals. `deferred.md`
   gains the read-OS-preference-per-platform item (winit 0.30 has
   no API — verified by grep at M7).
3. **Keyframe % resize wording:** already present in
   `deferred.md` ("a resize mid-animation does not re-resolve") —
   verified; no change needed beyond keeping it.
4. **Swap fuzz in CI:** already runs both modes via the workspace
   test step; M8 keeps it and the release benches green (§9).

### 13. Decisions needing approval (summary)

- **D1** Mandatory component name in the header (one-word §3 diff).
- **D2** `rs-layout` kept as a re-export shim so tests are byte-identical.
- **D3** Per-kind hole numbering (deterministic pre-order), not one
  unified numbering.
- **D4** Style text sliced from source file at expansion (fallback:
  token string).
- **D5** `fn` helpers generated as `Rc` closures, not real fns.
- **D6** Child root element also carries the parent scope class;
  `children` fragment carries the parent's scope.
- **D7** `for … key expr` syntax; keyed rows capture items at mount
  (update via signals inside items); index fallback remounts on change.
- **D8** `props { … }` declaration block (spec shows use side only).
- **D9** Both `.cond(expr)` classes and a full-list `class(expr)`
  hole (union semantics) — or defer the latter? Recommend include.
- **D10** `image`/`scroll` tags are semantic-only in v1.

### Amendments on review (2026-12-13, reviewer)

- **D1 corrected (reviewer catch):** `component! Counter { … }` is
  invalid Rust — an invocation must be `name!` then a delimiter, so
  the name goes **inside** the braces as the first token:
  `component! { Counter  state count = 0; view { … } style { … } }`.
  Name mandatory; two components per file works; trybuild "missing
  name" case targets this form. (Owner to confirm the form.)
- **Span probe (reviewer asked; ran 2026-12-13, real expansion, both
  toolchains):** stable `Span::start()/end()` return **real**
  positions (line 3, col 4 — 1-based line, 0-based column) on stable
  1.98.1 *and* nightly; only `byte_range()` is `0..0` on stable.
  D4 line/col slicing from the source file therefore works on
  stable; dev metadata keeps (file, line/col ranges) but also stores
  `(file, component_name)` as the primary key, because M9's
  re-read + `syn::parse_file` outside a macro is the robust path.
  Scope-id hash input normalizes path separators (`/` everywhere)
  before hashing. Warnings pre-M9: "component Counter, style block,
  line N in file" (exact, thanks to real line numbers) — no
  degradation needed.
- **D5 corrected:** **no token scanning for identifier cloning.**
  State/memo handles are `Copy`, so hole closures capture them by
  value in the `move` closure; nothing is cloned from token
  analysis. Inline format args (`format!("{count} items")`) work
  because the tokens pass through verbatim. Only non-`Copy` values
  (props handles, `Rc` helpers) are captured, by construction, not
  by scanning. Tests: inline format args; handler shadowing a state
  name with its own parameter.
- **D8 resolved — preferred fix adopted:** every prop is a read-only
  reactive handle. The macro wraps each prop expression in a `Memo`
  (computed from the expression, which reads parent signals;
  generated once per use site, parent scope). Child code reads
  `title.get()`. Any parent expression — `name.get()`,
  `format!(…)`, a memo — stays live. Prop handles are `Memo<T>`
  (`Copy`); `Signal<T>` props pass through as `Memo` backed by the
  signal read so one uniform type. Unused prop slots = one memo
  created, never read, no subscriptions (lazy — verify: `Memo::new`
  must not evaluate eagerly; add a test asserting no effect runs
  until first `get()`).
- **D2 approved** + shim deleted before M10 (recorded). Release
  bench numbers before the split (2026-12-13, release, scaling
  wall-clock): **0.041 / 0.369 / 11.614 ms @ 1k/10k/100k**,
  visited=2 throughout — will be pasted into the `m8.0` commit
  message beside the after numbers.
- **D7 approved** + requests: same-key/changed-non-Signal-field
  footgun documented (README + decisions); **debug-only warning**
  (`debug_assert`-style `eprintln!` under `cfg(debug_assertions)`
  acceptable, or a metrics counter — reuse `Counters` if trivial)
  on duplicate keys; keyed diff uses a real minimal-move algorithm
  (LIS-based, like DOM reconcilers); reverse-order test counts
  moves (expect n−1 moves for a full reversal under LIS, 0
  recreations, 0 reshapes).
- **Gap 1 — keyframe scoping:** runtime renames `@keyframes` rules
  to `<name>@<scope_id>` and rewrites `animation-name` /
  `animation` shorthand references in that scope's declarations.
  Test: two components, both `@keyframes pulse`, different stops →
  each animates per its own stops.
- **Gap 2 — `:global(...)` escape hatch:** `:global(sel)` compounds
  are emitted unscattered (their inner selector used as-is, no scope
  class inserted). Needed for theming rules (e.g. dark-mode class on
  root). CSS variables already inherit correctly — unaffected.
- **Gap 3 — unmount during dispatch:** arena subtree removal is
  deferred until the current dispatch batch finishes (pipeline
  `pending_removals` queue, applied at the existing structural
  step). Test: a button's `on_click` flips an `if` containing
  itself; dispatch completes, node gone next frame, no panic, no
  handlers fired on the dead node.
- **Gap 4 (M8.1 borrow discipline):** wrapping `InputDispatcher` in
  `Rc<RefCell>` is safe only if **no borrow is held across any user
  closure** — same three-phase rule as M5. Explicit in the M8.1
  code: take handler `Rc`s out, drop the borrow, run closures, then
  re-borrow to commit. Test: handler that mounts new nodes (via
  `MountCtx`) during dispatch.
- **Gap 5 — cascade note:** scoped rules gain one class of
  specificity per compound, so scoped `.card` always beats global
  `.card`. Stated in README + `deferred.md`? (docs, M8.3.)
- **Gap 6 — trybuild pinning:** trybuild cases run **only on the
  CI-pinned stable** (local nightly run documented as
  expected-to-differ); each case targets a message the macro itself
  writes (span + text ours; rustc's own wording only where
  unavoidable, e.g. missing-brace EOF). `TRYBUILD=overwrite`
  update step documented in README/decisions.

**Owner confirmations needed:** D1 first-token form; D8 preferred
fix (memo-backed props). On confirmation, M8.0 starts immediately.

### Owner confirmations + reviewer prop/span details (2026-12-13)

- **D1 confirmed:** first-token name form accepted (reads fine at
  file top; rustfmt not formatting inside braces accepted as a DSL
  cost).
- **D8 confirmed** with three details to settle in M8.2 before
  coding props:
  1. **Equality bound:** prop kinds are decided by shape —
     `callback` props (declared `callback name: <Fn type>` or
     inferred from a non-`Copy` closure expression) are stored
     as-is (`Rc<dyn Fn…>`), never memoized. Data props are
     memo-backed and require `T: PartialEq + Clone`; a non-`PartialEq`
     data type fails at the `Memo::new_with` bound — trybuild case
     pins a macro-written hint message pointing at the prop
     declaration ("prop `x` is not `PartialEq` — declare it
     `callback x` if it is a function, or wrap it").
  2. **Cost:** a literal prop and a bare `Signal`/`Memo` handle
     expression pass straight through (no memo created). Test
     asserts `memo_runs` delta 0 and no effect subscription for a
     literal prop.
  3. **Counter parity case:** parent Signal → child text prop:
     one parent write = 1 signal write, 1 memo evaluation, 1 child
     reshape, 1 frame, nothing else (exact counters).
- **Span guard:** if a block's start line comes back 0 (future
  rustc change), the macro falls back to the token string and emits
  a dev warning (`compile_warning!`-style `eprintln!` is not
  visible to users — use a `const _: () = { … }`? No: proc-macro
  compile warnings need nightly `proc_macro::Diagnostic`. v1 guard:
  fall back + record `line_mapped: false` in dev metadata; a
  **CI/trybuild test on stable asserts the guard did not fire**
  (the expansion embeds a `const` bool the test reads — simple
  and loud). Documented in M8.2.

### M8.1 implementation deviations from design §3 (recorded 2026-12-13)

Deviations adopted during M8.1 builder implementation, all reviewer-consistent with the M8 design:

- **ScopeGuard::enter/leave semantics:** `enter(&mut self)->Option<usize>` returns `None` if already inactive; otherwise saves `prev = current_scope`, sets `current = Some(id)`, returns `prev`. `leave(&mut self, prev)` restores `current` only if `current == Some(id)` (LIFO-only). A `pub fn current_scope_id()` was added so factories can capture the *outer* scope before `scope()` steals `current` (the builder wraps if/for/branch mounts as `prev = current_scope_id(); guard = scope(); guard.enter(); mount(); guard.leave(prev)` — the wrapper `Mounted` holds the guard so its scope + subscriptions are disposed with it).
- **Interior mutability rule (code comment):** `Pipeline.input` is `Rc<RefCell<InputDispatcher>>`. No `RefCell` borrow is held while a user closure runs. `dispatch()` sets `dispatching = true`, runs handlers inside a scoped `borrow_mut()` block that is dropped before `apply_pending`. Mount/unmount during dispatch go through `pending_mounts`/`pending_removals` queues, applied after the bubble finishes. Verified by three tests: handler mounts new nodes, handler unmounts its own element, handler flips an `if` mid-bubble.
- **Structural sink merge:** `frame()` (after `rs_reactive::flush()` + text-sink merge) calls `apply_pending`, then `structural_sink.replace(false) -> mark_structural() ONCE`, then `drain_new_nodes()` (computes styles preorder via `compute_style_one(&effective, parent base)`, inserts base+styles+tree.set_style). One layout pass per structural frame, not per mounted node. Verified by `for_keyed_append_reverse_remove_middle` (append reshape == 1, reverse reshape == 0).
- **Template builder (`template.rs`):** one builder (`MountCtx::mount`) turns `Template + HoleSet` into nodes/effects/event wiring; pure function of inputs, no hidden global state. Deviations from §3 sketch: (i) `HoleSet` gained `if_conds: Vec<CondHole>`; (ii) `Mounted` is fragment-general (`roots: Vec<NodeId>` + `root` first) not single-root; (iii) `dispose()`/`dispose_ref()`/`Drop` all route through idempotent `dispose_inner` (`Rc<Cell<bool>>`); (iv) `mount_for` delegates to `HoleSet.fors` factory — the runtime's `mount_for_keyed`/`mount_for_indexed` do the LIS diff; (v) input element auto-creates an empty `Text` child; two-way `value()` binding is deferred to M8.2 macro (via `bind_field`); (vi) `mount_component` takes `&'static Template` (hand tests `Box::leak`); (vii) `add_scoped_styles` lacks the design's `line_offset` param (macro M8.2 line-maps warnings itself); (viii) root mount no longer presets `ctx.scope_class` (mount reads it as the PARENT class for the root rule — pipeline root has none); added `mount_component_at` + `mount_ctx` pub helpers; (ix) `insert_node` advances a finite cursor (`at += 1`) so sequential siblings under one positioned ctx land in source order; `mount_fragment` preserves the caller cursor (clone ctx, set parent only, no reset to MAX).
- **run_tracked untracked fix:** `untracked_depth` was a global counter inherited by nested `Effect::new` runs inside `untracked(|| factory(...))`, so branch/row effects subscribed to nothing. `run_tracked` now saves `t.untracked_depth` into `TrackCtx.saved_untracked`, sets depth = 0 for the computation's own run, restores after. `saved_untracked: Vec<usize>` field on `TrackCtx`, cleared on `RuntimeGuard::drop`. (Verified: nested branch effects subscribe correctly; `if_toggle_100x` baseline holds.)
- **Text shaping wider-offer replay:** `TextEngine::wider_offer_hit` replays a cached shape across offers only for **single-line Start/Left** shapes (offer-independent glyph positions); multi-line shapes require the exact width key. `DEFAULT_SHAPE_CACHE_CAPACITY` raised 512 -> 8192 so 1,000 live row texts stay resident (at 512 the LRU evicted half, re-shaping ~1,000 untouched rows on append). Measure memo in `tree.rs` reverted to exact-width-only (cross-offer replay is unsafe for wrapped text; line count/height change).
- **Props memo-backed:** `Memo<T>` handle requires `PartialEq + Clone`; callbacks stored as-is; literal/bare-signal pass through. Verified by `props_memo_backed_exact_counters_and_passthrough_cost` (parent write = writes+1, memo+1, effect+1, frame shape+1/layout+1/restyles 0; literal mount memo delta 0).
- **Scoped styles (`rs-style`/`pipeline`):** `scope_stylesheet` parses with `css_modules = Some` so `:global`/`:local` are parsed, splices interiors untouched, inserts scope class per non-pure-global compound (incl. after combinators, `*` -> `*.scope`), per-selector lists, `@keyframes`+`animation-name` renamed `name@<scope_id>`. Scope id `FNV-1a64(normalized_path + '\n' + ComponentName)` -> `rs-<lowercase>-<16hex>`, backslash->slash normalized (identical Windows/Linux). Pipeline stores globals + per-scope sets in registration order; `rebuild_effective` on add/reload/set_keyframes; `reload_styles` replaces globals keeping scoped; `reload_scoped` is the M9 seam; hover/focus survive (apply_style_diff never touches interaction flags). Verified by 13 rs-style tests + template part-2 tests (computed+pixel .card conflict, per-scope keyframes, reload seam with focus/hover).
- **DOM moves counter:** `Pipeline.dom_moves: Rc<Cell<u64>>` counts keyed-`for` reparent moves (only reused rows; fresh appends not counted). Asserted directly in `for_keyed_append_reverse_remove_middle`: reverse of 1000 = 999 moves (LIS length 1), append = 0, middle removal = 0.
- **Signal<String> Clone-not-Copy:** `Signal<T>` is `Copy` only when `T: Copy`; `Signal<String>` is `Clone` not `Copy`. Tests must `.clone()` handles before both closure capture and writer use. M8.2 macro codegen must account for this.
- **Value binding deferred:** two-way input `value()` is NOT in M8.1; `bind_field` exists on Pipeline but is called by M8.2 macro glue. Hand tests use one-way text holes only.

**Acceptance M8.1 (hand-built Template Counter):** exactly M5 numbers (mount + baseline frame; count.set(1) -> writes+1, effects+1; frame -> shaping+1, fragments+1, last_layout_visited==2, restyles+0, layout_passes+1, frames+1, rebuilds+1; same-value write all zeros). Release bench: before 0.043/0.389/11.509 ms, after 0.054/0.576/13.093 ms/change @1k/10k/100k (reshapes/change=1.0, fragments/change=1.0, visited=2 both).

Gates: `cargo clippy --all-targets -- -D warnings` clean, `cargo fmt --check` clean, `cargo test --workspace` green (both default and `rs/hot-reload` configs — `rs-runtime` hot-reload feature is empty, wired through `rs`).

Tag: `m8.1` on master. M8.2 macro starts only after M8.1 review approval.

### M8.2 deviation answers (recorded 2026-12-13)

**Q1: Signal<String> Clone-not-Copy.**
Signal<T> IS Copy for ALL T, including Signal<String>. `SignalKey` derives `Copy` (index: usize + generation: u32), and `Signal<T>`'s other fields are `PhantomData<*mut ()>` and `PhantomData<fn() -> T>` — both always Copy. So `Signal<String>` is Copy, not merely Clone. Move closures can capture the same String-state handle freely; D5 does not break for string state. What DOES clone is the *value* on `get()` (requires `T: Clone`) — reading a `Signal<String>` clones the String. There is NO `with(|s| ...)` accessor on `Signal` today: only `get()` (clone + subscribe) and `peek()` (clone, no subscribe). A `with` accessor that yields `&T` without subscribing is a recommended M8.2 addition for `value(draft)` two-way binding (read current draft without cloning the whole String on every keystroke).
> Correction to M8.1 note in decisions.md: the line "Signal<T> is Copy only when T: Copy" is wrong — Signal<T> is unconditionally Copy.

**Q2: Cache 512 → 8192 memory cost.**
Per-entry fixed overhead ≈ 100 bytes (ShapeKey fields ~28 B + LruCache node links ~24 B + ShapedText fixed ~24 B + Vec header ~24 B), plus variable text content (avg ~20 B) and glyphs (~24 B/glyph, typically 1–6 glyphs for UI text). Worst case per entry ≈ 350–500 bytes. At 8192 entries: ≈ 2.9–4.1 MB worst case, ~1.6 MB typical. At 512: ≈ 180 KB worst case, ~100 KB typical. The bounded-cache test (`shaping_cache_stays_bounded`) uses `TextEngine::with_capacity(16)` — an explicit small capacity — so it still proves eviction at any bound, including 8192. The test asserts: (a) cache never exceeds capacity during a 200-width drag-resize, (b) wrapped probes mint entries, (c) LRU retains newest entry (no reshape on re-offer), (d) oldest entry is evicted (reshape on old offer).

**Q3: Single-line-only wider-offer replay (plain terms).**
When text is shaped, cosmic-text breaks it into visual lines and computes glyph x-positions relative to the line start. For **Center** or **End** alignment, those x-positions depend on the line width, so a shape made at offer 200 can't be reused at offer 300 — the glyphs would need to shift. For **Start/Left** alignment, glyphs always start at x=0 of their line, so their positions are offer-independent. If the shape is **single-line** (never wrapped), its glyph positions are valid at ANY wider offer — you just paint the same glyphs at the same positions, possibly with more empty space after. So `wider_offer_hit` replays a cached shape across offers only when: (a) the shape has exactly 1 line, AND (b) alignment is Start or Left. For multi-line text, line count and per-line widths change with the offer, so the exact width key is required — no cross-offer replay.

**Q4: tree.rs exact-width measure memo.**
The measure memo in `tree.rs` was reverted to exact-width-only (key = text + style + align + exact width bits). Cross-offer measure replay is unsafe for wrapped text because line count and height change when width changes. All 19 Chromium reference cases pass at the same tolerance (verified by `word_widths_match_chromium_loaded_inter` and related text tests). The fuzz (`shaping_cache_stays_bounded`) runs with capacity 16 — the swap is between wider_offer_hit (single-line replay) and exact-width-only measure memo, both of which are covered: wider_offer_hit only applies to single-line Start/Left shapes (offer-independent), measure memo is exact-width-only (no replay across widths). Both on and off, the fuzz passes.

**Q5: run_tracked untracked-depth regression test.**
Added test `run_tracked_tracks_own_reads_inside_untracked_and_batch` (see `crates/rs-reactive/src/lib.rs`). It creates an `Effect` inside `untracked(|| ...)` and inside `batch(|| ...)`, then verifies the effect subscribes to its signal reads and re-runs when the signal changes — proving that an effect created inside an untracked/batch context still tracks its own reads afterwards.

### M8.2 bench results — final (interleaved 5x each vs m8.0 tag, release, medians)

| Config                | n=1k     | n=10k    | n=100k   |
|-----------------------|----------|----------|----------|
| m8.0                  | 0.043 ms | 0.357 ms | 11.66 ms |
| m8.1                  | 0.056 ms | 0.711 ms | 12.30 ms |
| m8.1 + scan limit     | 0.054 ms | 0.520 ms | 12.30 ms |
| HEAD + O(1) index     | 0.043 ms | 0.357 ms | 12.49 ms |

Root cause 1: `DEFAULT_SHAPE_CACHE_CAPACITY` 512→8192 made
`wider_offer_hit` iterate the entire cache on every miss.
Root cause 2 (the residual +29%@1k/+36%@10k the reviewer measured
after the 1024-scan limit): the bounded scan *itself* — at 1k/10k
nodes it still walked up to 1024 entries per shape miss.
Fix: `replay_index: HashMap<(text, style-bits, align), Vec<width_bits>>`
in `rs-render::text`; `wider_offer_hit` is one hash probe plus a
`cache.peek` per historical width for that exact text. LRU-victim
widths are pruned on `cache_put` (victim captured via `peek_lru`
*before* the put). The reviewer's `frame()`/pending-checks and
`Rc<RefCell>` dispatcher suspects are exonerated: no residual at
1k/10k and none at 100k where per-frame costs would also show.

CI policy (reviewer item): wall-clock bounds are generous in CI
(`RS_BENCH_SCALE=3` env in ci.yml → 0.3/2.4/54 ms) — tight bounds
flake on shared runners and teach people to ignore red. The tight
local bounds (0.1/0.8/18.0 ≈ 2×/2×/1.5× measured) stay in the test
for local runs. Structural assertions (visited=2, reshapes=1,
fragments=1 per change) are exact at every scale in both modes.

RTL replay (reviewer item): cosmic-text maps `Start` to physical
`Align::Left` in this engine (no direction property), so
single-line glyph x positions are offer-independent for RTL text
too. Pinned by `rtl_single_line_replay_is_offer_independent`
(Hebrew, fresh engines at 400 vs 200 offers byte-identical glyphs;
Right alignment reshapes, never replays). If a `direction`
property lands later, `Start` must map to the right for RTL and
the replay condition must check direction — noted in the
`wider_offer_hit` doc comment.

Signal::with / Memo::with (reviewer item): `Signal::with(|v| ...)`
borrows the value in place (track-then-borrow; `f` runs under the
runtime borrow and must not re-enter the runtime). Same for
`Memo::with` after settling. Tests:
`signal_with_borrows_tracks_and_sees_updates`,
`memo_with_borrows_and_tracks`.

---

## M8.2 completion — the real `component!` parser (macro rewrite)

Spike followed by full replacement (grep confirms no `count`→`Count`
name-from-first-state derivation remains; D1 mandatory first-token
name is the only path, and no test relies on the hack — the spike's
Section-3 text without a name now fails trybuild case 03).

**Grammar as-built.** `component! { Name <blocks any order> }`,
`view` required, `props`/`state`/`memo`/`fn`/`style` optional.
`state name[: T] = init;` / `memo name[: T] = expr;` (annotation
emits `Signal<T>`/`Memo<T>` — bare `T` was wrong, fixed when the
typed-`Vec` for-test failed inference). Component use props use
the documented colon form first — `Card(title: "Hi", count: sig)`
(decisions §4) — with the tail `name(expr)` spelling retained as
an alternative; giving props both ways is a macro error.
`#id` static only; dynamic `id(expr)` rejected (trybuild 06).
Events: `on_*` closures only, both `||` and `|ev|` params
(covered by macro_counter tests), non-closure is a macro error
(trybuild 05). `keyup` rejected — builder `mount_element` has no
keyup arm and would panic; macro must reject, and does.

**`.get()` sugar rule (reviewer item 3).** A bare ident naming a
declared `state`/`memo`/data-prop gets `.get()` automatically in
text/attr/class/cond/if holes; every other expression is used
exactly as written, so the user writes `count.get() * 2`.
Trybuild 08 pins the confusing `count * 2` error
(`E0369: cannot multiply Signal<{integer}> by {integer}`).
Non-closure handlers and unknown tags/blocks get real `syn::Error`
spans. 11 trybuild cases run on stable only, gated by the
`rs_stable` cfg emitted from `rs-macro/build.rs` (channel wording
differs; nightly skips instead of blessing wrong wording).

**Capture discipline.** Same-name shadows (`let count = count.clone();`),
never renaming — renaming breaks inline format args
(`format!("{count}")`, D5 corrected). Handler bodies are inlined
with `let mut name = name.clone();` rebinds for declared names and
the user's param ident verbatim; non-block bodies discard the tail
(`let _ = #body;`) so `|_ev| n.set(41)` returns `()` correctly.
Prop conversions emit shadow lets inline at creator-mount scope
(wrapping in a `{ }` block scoped the lets away from the factory
`move` closure — E0425, fixed): data-prop general expr →
`Memo::new`, literal → `Signal::new`, bare `Signal`/`Memo` →
`Memo::const_from_signal` (lazy), callback props as-is.

**`Memo::const_from_signal` (rs-reactive).** `Memo::new` evaluates
eagerly in `build()` (run_memo_free at construction), which
contradicts the D8 amendment's "must not evaluate eagerly" claim —
that claim was wrong and is corrected here. `const_from_signal`
allocates a Dirty memo with an erased signal read, so creation
costs zero memo runs (D8 passthrough test measures delta 0 at
creation); first `get()` settles once. Test
`memo_const_from_signal_is_lazy_and_tracks`.

**Holes.** `if`/children holes push at creator mount with shared
counters (branch factories re-read `if_conds[id]` untracked);
`for` rows get a fresh per-row `HoleSet` (item capture varies per
row) and the row closure is passed inline to
`mount_for_keyed`/`mount_for_indexed` — a let-bound row closure
breaks generic inference (E0282, fixed). Clone via
`Clone::clone(&item)` avoids slice-`get` ambiguity on `&T`.

**`value(draft)`.** A bare state/data-prop ident pushes the
`Signal<String>` *handle* into `HoleSet.values` (builder reads it
via `register_field`), not `draft.get()` — sugar must not apply
here. Other expressions are wrapped `Signal::new(expr)` (evaluated
once at mount). Covered by `macro_value_two_way_binding_smoke`.

**Parser bug found+fixed (M8.2 attr-after-value).**
`input value(draft) placeholder("type") {}` failed with
`unexpected token, expected )` on the string. Root cause:
`push_attr` validated a `LitStr` on a fork but never consumed it
from the real buffer, so the next tail iteration re-saw the
string literal. Any static attr (`title("x")`) failed the same
way; hole attrs (`title(draft)`) worked. Fix consumes on the real
buffer when the fork probe says literal. Regression pinned in
`macro_value_two_way_binding_smoke` (placeholder attr asserted
present on the input node).

**Span/scope.** Associated consts `Name::__RS_LINE_MAPPED` /
`Name::__RS_SCOPE` (not free consts — E0428 with two components
in one module). Scope-id FNV-1a64 copied byte-for-byte from
`rs-style::parse::scope_id_for`; parity unit test pins the literal
`rs-counter-74485904ec5c5618` for path `examples/rs_window.rs`
(the path as rustc reports it for examples) plus backslash→slash
normalization equality. Expansion snapshots (`insta`) normalize
scope hashes to `rs-<name>-<HASH>` and the workspace path to
`$WORKSPACE`; `INSTA_UPDATE=never` is invalid in insta 1.49 —
CI-equivalent no-write mode is `INSTA_UPDATE=no`.

**Click-frame extra reshape.** Synthetic-click frames reshape the
button label once on the press-restyle measure (shape_delta=2 on
the click frame) — pre-existing pipeline behavior: the hand-built
M5 fixture asserts shaping==1 only on the direct signal path, and
the macro parity test does the same (exact M5 on signal path via a
props-driven `Signal` prop; click path asserts 1 write + 1 effect
exactly and text smoke). Not a macro regression; builder path is
identical for hand- and macro-built trees.

**Frames for examples.** All 7 spike examples (`rs_card`, `rs_form`,
`rs_hot`, `rs_layout`, `rs_motion`, `rs_text`, `rs_window`) updated
to the D1 name-first form; `rs_form`'s `Count` renamed `Counter`.
They still hand-build their trees (port to macro views is M8.3).

**Compile time.** A generated 221-line component (105 view rows +
105 style rules, one rule per line) builds in ~1.07 s real
(`time cargo build -p rs --example big200`, warm incremental
after touch; the macro expansion is a small fraction of total —
no tight assert, recorded measurement only). The scratch example
was deleted after measuring; it must not ship.

**Hot-reload `strings` check (M8.2).** Default-config release
binary of `rs-window` contains no `examples/rs_window.rs` path
string (grep over the binary is empty; remaining `.rs` paths are
registry crates from `panic` locations). With `rs/hot-reload`,
`cargo expand` shows `dev: Some(DevMeta { file: "examples/rs_window.rs", … })`;
the string is not in the stripped binary because the examples only
borrow the component's `NAME` and the template static is
dead-code eliminated — acceptable: the metadata exists whenever a
template is actually mounted, and never ships in default builds.
`cargo tree -p rs` (default) contains no `notify`; with
`rs/hot-reload` it does (`notify v9.0.0` via `rs-dev`).

**Hot-config `Template` literals.** Adding the cfg'd `dev` field
(29adc13) broke every hand-written `Template { … }` literal under
`--features …/hot-reload`. Fixed in the M8.1 test file with
`#[cfg(feature = "hot-reload")] dev: None,` at all 11 sites — this
is the standing pattern for hand-built templates.

**Clippy sweep.** Nightly clippy (local default) is stricter than
the stable toolchain CI pins; the clean HEAD tree already carried
58 nightly warnings (`clone_on_copy` on the now-Copy signals,
collapsible `if`s). Brought the whole workspace to `-D warnings`
clean on nightly in both configurations rather than reporting
around it: collapsible ifs in `rs-render::text` (the O(1) replay
prune), `clone_on_copy` removals in tests/examples (incl. the
false-clone on `item.title`, a `Signal<String>` handle copy),
`type_complexity` allow on `MountCtx::from_pipeline`, and the
`rs_stable` cfg registered unconditionally in `rs-macro/build.rs`.

**M8.3 first UI — `rs-todo` + events shadow-wrap fix.** The
planned `rs-todo` example now exists as a pure-`component!` app
(`value(draft)`, add handler, keyed `for todo in todos key todo.id`
rows with per-row `Signal<bool>` done toggles, `if` empty-state)
mounted via `mount_component` + `Session` + `run_interactive` —
the launch path is: build an empty `Pipeline`, `mount_ctx`, call
the generated `Name::mount(ctx, None)`, hand the pipeline to
`Session::new`. Building it exposed an M8.2 macro bug: event
holes were the only hole kind not shadow-wrapped, so a handler's
`move` closure consumed a non-Copy `for` row item and later holes
in the same element failed E0382. Fixed by wrapping event pushes
like every other hole kind. Behavior is pinned headlessly in
`crates/rs/tests/todo_app.rs` (type → Add → toggle ☑ → delete × →
empty state returns). Note: `for` rows mount as direct children
of the surrounding element (the fragment contributes no wrapper
node beyond row roots) — tests must find rows by content, not by
fixed child index.

### M8.3 follow-up — rs-todo layout fix ("very smoshed")

User reported the rs-todo UI looked squashed. Headless rect probe
at 960x600 showed the cause exactly: `input.field` was **18x37px**
(just padding+border) beside a 59px Add button, inside a fixed
420px card in a 960x600 window. An empty input's intrinsic width
is 0 (its auto-created text child is empty) and `.field` had no
width/grow, so Taffy sized it to content only.

Fix (CSS only, both `examples/rs_todo.rs` and the mirrored
component in `crates/rs/tests/todo_app.rs`): `.field` gets
`flex-grow: 1; flex-shrink: 1; min-width: 0px` so it fills the
row remainder; `.add`/`.check`/`.del` get `flex-shrink: 0` so
buttons never get crushed; `.card` widens 420px -> 560px.
Regression test `layout_input_fills_row_not_smoshed` asserts
card >= 500px and input width > 180px at a 960x600 frame
(previously 18px). Lesson: in this engine an `<input>` needs an
explicit grow/width — it will not stretch on its own.

### M8.3 follow-up 2 — checkbox is a box, not a glyph

User: the check button looked "like a line not box". It was a
transparent button containing a bare ☐/☑ text glyph with 2px
padding — i.e. a glyph sliver. Fix: `.check` is now a fixed
24x24px flex-centered box (dark fill, 2px indigo border, 6px
radius) and the glyph moves into a `.mark` span: white "✓" when
done, empty when not (the box outline itself reads as the
unchecked state). Layout regression test extended to add a todo
through the UI and assert the check rect is >= 20x20px.
