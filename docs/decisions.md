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

## M1: one recorded unsafe exception

- Workspace default is now `unsafe_code = warn` (was `forbid`); the one
  exception is `rs-render`'s manual `bytemuck::Zeroable` impl for its
  all-`f32` `repr(C)` vertex struct, allowed crate-locally in
  `rs-render` and justified at the impl site. Chosen over enabling
  bytemuck's derive feature to keep the dependency surface smaller.
  Any further unsafe requires a new entry here.

## Spec §16 open questions — status

1. **Component naming** (macro header vs file name): *open, decide at M8.*
2. **Vello vs custom wgpu pipeline**: **decided at M1 — custom wgpu SDF**
   (see above; no benchmark run, Vello available later behind `DrawCmd`
   if arbitrary paths are needed).
3. **Props/slots syntax**: *open, decide at M8.*
4. **Global/shared state**: *open, decide at M5/M8.*
5. **Keyed lists**: *open, decide at M8.*
6. **Assets loading/hot reload**: *open, decide at M3/M4.*
