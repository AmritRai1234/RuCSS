//! RuSS — a CSS-first native UI framework in Rust.
//!
//! No browser, no DOM, no JavaScript engine. UI is written in Rust, styled
//! with a CSS subset, laid out with Taffy, and drawn on the GPU via wgpu.
//! State, view and style live together in one `component!` macro.
//!
//! This crate is the public face of the workspace (spec §4): it re-exports
//! the prelude and the sub-crates so user code only needs `rs::prelude::*`.
//!
//! Milestone status: M0 provides [`run`] placeholder wiring in
//! `rs-platform` (window + wgpu clear). Component types arrive in M8.

pub mod prelude {
    //! The `use rs::prelude::*;` surface from spec §3.
    //!
    //! M0: the spec's example calls `styleforge::run(Counter)`, but there is
    //! no `component!` macro or component type until M8, so [`Component`]
    //! is a minimal trait and [`run`] takes any component. Both grow with
    //! the milestones; the namespace (`rs::run`, `rs::prelude`) is final.
    pub use crate::component::Component;
    pub use rs_macro::component;
    pub use rs_reactive::{Effect, Memo, Signal, batch};
}

pub mod component {
    //! Minimal component contract used by [`crate::run`].

    /// A RuSS component. Implemented by `component!` expansions from M8 on.
    pub trait Component {
        /// Short human-readable name, shown as the window title.
        const NAME: &'static str = "RuSS";
    }
}

/// Run a RuSS application: open a window and enter the event loop.
///
/// Spec §3 shows `styleforge::run(Counter);` — with the `rs` naming rule
/// that becomes `rs::run(Counter);`. Grows real rendering/control flow as
/// milestones land; M0 opens the window and clears it.
/// Run with an explicit scene builder (M1 seam; the node tree replaces
/// this at M2). `scene_fn` gets the window's logical size and returns
/// the display list to paint; the renderer draws only when it changes.
pub fn run_with_scene<C: component::Component>(component: C, scene_fn: rs_platform::SceneFn) {
    struct Named<C>(C);
    impl<C: component::Component> rs_platform::ComponentName for Named<C> {
        const NAME: &'static str = C::NAME;
    }
    let Named(inner) = Named(component);
    rs_platform::run_with_scene(Named(inner), scene_fn);
}

/// [`run_with_scene`] plus the M4 hot-reload wake seam: `setup` runs
/// before the loop starts (store a proxy-send closure from the
/// [`rs_platform::WakeSlot`] into your watcher thread there) and
/// `on_wake` runs on the loop thread per wake (drain watcher queues,
/// restyle by diff, then call the supplied `request_redraw`). No
/// polling: the loop blocks in `ControlFlow::Wait` between wakes.
pub fn run_with_scene_wake<C: component::Component>(
    component: C,
    scene_fn: rs_platform::SceneFn,
    setup: Option<rs_platform::WakeSetup>,
    on_wake: Option<rs_platform::WakeHandler>,
) {
    struct Named<C>(C);
    impl<C: component::Component> rs_platform::ComponentName for Named<C> {
        const NAME: &'static str = C::NAME;
    }
    let Named(inner) = Named(component);
    rs_platform::run_with_scene_wake(Named(inner), scene_fn, setup, on_wake);
}

/// M6 interactive session entry: like [`run_with_scene`], but the
/// caller supplies a fully-built `Pipeline` (arena + holes +
/// handlers) and the platform drives input, blink timing and the
/// CSS cursor through the same dispatch the tests inject into.
pub fn run_interactive<C: component::Component>(component: C, session: rs_platform::Session) {
    struct Named<C>(C);
    impl<C: component::Component> rs_platform::ComponentName for Named<C> {
        const NAME: &'static str = C::NAME;
    }
    let Named(inner) = Named(component);
    rs_platform::run_interactive(Named(inner), session);
}

pub fn run<C: component::Component>(component: C) {
    // Bridge to rs-platform without a cycle (rs-platform must not depend
    // on rs): wrap the user's component in a local newtype that carries
    // the NAME across, then hand rs-platform an owned value.
    struct Named<C>(C);
    impl<C: component::Component> rs_platform::ComponentName for Named<C> {
        const NAME: &'static str = C::NAME;
    }
    let Named(inner) = Named(component);
    rs_platform::run(Named(inner));
}

// Sub-crate re-exports (spec §4 layout: the public crate re-exports).
/// Dev runtime (hot reload watcher + error overlay). Present only
/// under the `hot-reload` feature (M4): release builds never link
/// `rs-dev` or its `notify` dependency.
#[cfg(feature = "hot-reload")]
pub use rs_dev as dev;
pub use rs_layout as layout;
pub use rs_platform as platform;
pub use rs_reactive as reactive;
pub use rs_render as render;
pub use rs_runtime as runtime;
pub use rs_style as style;
