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
- CSS parser/matcher — M2 (§8). Text shaping — M3 (§9).
- CSS file hot reload — M4 (§11). Macro hot reload — M9 (§11).
- UI kit + demo app — M10 (§12).
