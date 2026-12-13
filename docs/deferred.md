# RuSS deferred features

Everything the spec (§14) puts out of v1, plus anything cut mid-build.
Never silently drop a feature (spec §1) — if it is not built, it is listed
here with the milestone that will revisit it.

## From spec §14 (not in v1)

- Accessibility tree (AccessKit) and screen-reader support.
- IME and complex text input.
- Mobile (iOS, Android) and web (wgpu on WebGPU) targets.
- `@media` and container queries.
- Rust function hot-patching (spec §11 calls this a stretch goal;
  evaluate Dioxus Subsecond-style patching after M9).
- Visual inspector (element tree, computed styles, live editing).
- Package system for sharing components.
- Multi-window support.
- Drag and drop.

## Build-order deferrals (planned, see spec §12)

- `component!` real expansion — stub at M0, real at M8 (§7/§12 M8).
- Reactive primitives behaviour — placeholders at M0, real at M5 (§6).
- Text shaping — M3 (§9). (CSS parser/matcher landed at M2.)
- CSS file hot reload — M4 (§11). Macro hot reload — M9 (§11).
- UI kit + demo app — M10 (§12).

## M2 approximations (recorded, not silent)

- Selector-list specificity uses the **max over the list**, not the
  matching selector's specificity (parcel_selectors'
  `matches_selector_list` returns only a bool). Differs only for
  grouped selectors like `.a, #b { }` matched via `.a`. Revisit when
  M6 needs precise `:hover` restyle; fix is tracking the winning
  selector during matching.
- `@media`/`@supports`/`@layer` rule bodies are skipped at M2
  (parser accepts and ignores them); nested style rules flatten one
  level only.
- Per-corner `border-radius` parses but paint uses corner `[0]` only;
  `DrawCmd::RoundedRect` grows per-corner radii when the shader does.
- Taffy tree is rebuilt per `compute_layout` call at M2; the
  persistent tree + `mark_dirty` incremental path lands with M5/M6
  dirty propagation.
- `transition`, `transform`/`scale`, `box-shadow` are carried raw in
  `ComputedStyle` and not yet painted/animated (M7). Grid *placement*
  properties map to Taffy defaults; explicit grid tracks arrive with
  the layout pass that needs them.
