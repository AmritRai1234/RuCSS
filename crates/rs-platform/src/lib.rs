//! RuSS platform layer (spec §4): winit window, input events and frame
//! scheduling.
//!
//! M0: window + solid clear. **M1 (here):** the app builds a display list
//! (logical px) each frame-request and the renderer draws it only when
//! dirty — see `rs-render`. HiDPI: the window's scale factor is tracked
//! on create/resize/`ScaleFactorChanged` and passed to the renderer;
//! scenes stay in logical pixels at every DPI.
//!
//! The scene source is a closure slot (`scene_fn`) so examples and tests
//! can supply scenes without this crate depending on the public `rs`
//! crate. At M2 the real node tree/style/layout replaces the closure.
//!
//! M3: the closure now receives `&mut rs_render::text::TextEngine` — the
//! renderer's own engine — so layout measurement, paint shaping and
//! glyph rasterization share ONE shaping cache across frames. Scene
//! closures stay `Fn` (not `FnMut`): the engine travels as a parameter,
//! not captured state, and the renderer's dirty check still decides
//! whether a frame is drawn at all.

//! M4: [`run_with_scene_wake`] also takes a thread-safe "wake" slot.
//! The caller stores an `EventLoopProxy` send closure there (typically
//! from a `CssWatcher` in `rs-dev`, called from its own thread) so the
//! event loop wakes for hot reloads WITHOUT polling — `ControlFlow`
//! stays `Wait` and idle CPU remains 0%. The App additionally supports
//! a caller-supplied `on_wake` callback invoked on the loop thread
//! when a wake arrives, which is where the app drains the watcher
//! channel, restyles by diff, and requests the redraw. rs-platform
//! itself knows nothing about files or notify.

use std::sync::{Arc, OnceLock};

use std::time::{Duration, Instant};

use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, Ime, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key as WinitKey, ModifiersState, NamedKey};
use winit::window::CursorIcon;
use winit::window::{Window, WindowAttributes, WindowId};

use rs_layout::input::{InputEvent, Key as RuKey, MouseButton as RuButton, physical_to_logical};
use rs_layout::{FrameOutcome, Pipeline};

use rs_render::{DrawCmd, Renderer};

/// Window background (the spec §3 canvas this milestone paints on).
const CLEAR: wgpu::Color = wgpu::Color {
    r: 0x11 as f64 / 255.0,
    g: 0x12 as f64 / 255.0,
    b: 0x1a as f64 / 255.0,
    a: 1.0,
};

/// Builds the current scene in logical pixels. Called on every
/// `RedrawRequested`; the renderer itself decides whether anything
/// actually needs drawing (dirty check), so calling often is cheap.
///
/// The `&mut TextEngine` is the renderer's engine (M3): layout/paint
/// must shape text through it so the shaping cache — and the
/// `shaping_runs` counter behind the narrow-invalidation test —
/// stays coherent across frames.
pub type SceneFn =
    Arc<dyn Fn(f32, f32, &mut rs_render::text::TextEngine) -> Vec<DrawCmd> + Send + Sync>;

/// Placeholder user event for wakeups. The payload is unit: whoever
/// wakes the loop (a watcher thread via `EventLoopProxy`) guarantees
/// work is queued elsewhere (e.g. a channel the app drains in
/// `on_wake`). One variant is enough because winit delivers wakes in
/// order and the app drains all pending work per wake.
#[derive(Clone, Copy, Debug)]
pub struct WakeEvent;

/// Shared wake slot: the app component stores a closure here (from
/// [`run_with_scene_wake`]'s setup callback) that sends a
/// [`WakeEvent`] through the event loop's proxy. Watcher threads hold
/// a clone and call it; the send never blocks the caller.
pub type WakeSlot = Arc<OnceLock<Arc<dyn Fn() + Send + Sync>>>;

/// Setup callback run before the loop starts: receives the
/// [`WakeSlot`] so the app can hand a clone of the stored send
/// closure to a watcher thread.
pub type WakeSetup = Arc<dyn Fn(&WakeSlot) + Send + Sync>;

/// Wake handler run ON THE LOOP THREAD per wake. Receives a
/// `request_redraw` closure: drain app queues (watcher channel),
/// restyle by diff, then call it to repaint.
pub type WakeHandler = Arc<dyn Fn(&dyn Fn()) + Send + Sync>;

struct App {
    title: String,
    window: Option<Arc<Window>>,
    renderer: Option<Renderer>,
    scene_fn: SceneFn,
    /// Current logical→physical scale factor (HiDPI).
    scale_factor: f64,
    /// Optional wake handler: drains app-side queues (watcher channel)
    /// on the loop thread and requests a redraw. Invoked from
    /// `user_event` only — never polled.
    on_wake: Option<WakeHandler>,
    /// M6: interactive session (pipeline + input dispatch) when the
    /// app runs through [`run_interactive`]. `None` for scene-fn apps.
    session: Option<Session>,
    /// M6: last-blink-tick instant + whether the loop timeout is armed.
    last_blink: Instant,
    blink_armed: bool,
    /// M7: last animation-clock step (real elapsed time fed into
    /// the pipeline's injectable clock while animations are live).
    last_anim_step: Instant,
    /// Current winit modifiers (shift→selection extension).
    modifiers: ModifiersState,
}

/// M6 interactive session: owns the frame pipeline (arena, Taffy,
/// paint cache, input dispatcher). The platform feeds it
/// winit-translated [`InputEvent`]s through the SAME dispatch path
/// synthetic tests use, then presents the display list the pipeline
/// returns. Deliberately NOT `Send`: winit handlers run on the loop
/// thread and the pipeline's arena/handlers are thread-local-scoped
/// by design (M5).
pub struct Session {
    pub pipeline: Pipeline,
}

impl Session {
    pub fn new(pipeline: Pipeline) -> Self {
        Self { pipeline }
    }
}

/// Map a RuSS computed cursor to winit's icon.
fn cursor_icon(c: rs_layout::CssCursor) -> CursorIcon {
    match c {
        rs_layout::CssCursor::Pointer => CursorIcon::Pointer,
        rs_layout::CssCursor::Text => CursorIcon::Text,
        rs_layout::CssCursor::NotAllowed => CursorIcon::NotAllowed,
        rs_layout::CssCursor::Default => CursorIcon::Default,
    }
}

/// Translate a winit logical key into RuSS's narrow key set.
/// Unmapped keys return `None` (handlers still see them via the
/// platform's keydown path only when mapped — M6 scope).
fn translate_key(key: &WinitKey) -> Option<RuKey> {
    Some(match key {
        WinitKey::Named(NamedKey::Enter) => RuKey::Enter,
        WinitKey::Named(NamedKey::Space) => RuKey::Space,
        WinitKey::Named(NamedKey::Tab) => RuKey::Tab,
        WinitKey::Named(NamedKey::Backspace) => RuKey::Backspace,
        WinitKey::Named(NamedKey::Delete) => RuKey::Delete,
        WinitKey::Named(NamedKey::ArrowLeft) => RuKey::ArrowLeft,
        WinitKey::Named(NamedKey::ArrowRight) => RuKey::ArrowRight,
        WinitKey::Named(NamedKey::ArrowUp) => RuKey::ArrowUp,
        WinitKey::Named(NamedKey::ArrowDown) => RuKey::ArrowDown,
        WinitKey::Named(NamedKey::Home) => RuKey::Home,
        WinitKey::Named(NamedKey::End) => RuKey::End,
        WinitKey::Named(NamedKey::Escape) => RuKey::Escape,
        WinitKey::Named(NamedKey::Shift) => RuKey::Shift,
        WinitKey::Character(text) => RuKey::Character(text.to_string()),
        _ => return None,
    })
}

impl App {
    fn with_wake(title: String, scene_fn: SceneFn, on_wake: Option<WakeHandler>) -> Self {
        Self {
            title,
            window: None,
            renderer: None,
            scene_fn,
            scale_factor: 1.0,
            on_wake,
            session: None,
            last_blink: Instant::now(),
            last_anim_step: Instant::now(),
            blink_armed: false,
            modifiers: ModifiersState::empty(),
        }
    }

    fn draw(&mut self) {
        let Some(window) = self.window.clone() else {
            return;
        };
        let size = window.inner_size();
        let logical_w = size.width as f32 / self.scale_factor as f32;
        let logical_h = size.height as f32 / self.scale_factor as f32;
        let Some(renderer) = self.renderer.as_mut() else {
            return;
        };
        if let Some(session) = self.session.as_mut() {
            let (outcome, scene) = session.pipeline.frame((logical_w, logical_h));
            if matches!(outcome, FrameOutcome::Drew) {
                renderer.redraw(&scene, self.scale_factor as f32, CLEAR);
            }
            // CSS cursor (M6): hovered node's computed cursor.
            let cursor = {
                let pipe = &session.pipeline;
                let a = pipe.arena_ref();
                pipe.input.borrow().cursor_for_hover(&a, pipe.styles())
            };
            window.set_cursor(cursor_icon(cursor));
            // M7: while animations are live, keep drawing at
            // vsync (winit paces RedrawRequested — no busy loop,
            // and the loop returns to Wait the moment the last
            // animation finishes).
            if session.pipeline.animations_active() {
                window.request_redraw();
            }
            return;
        }
        let scene = (self.scene_fn)(logical_w, logical_h, renderer.text_engine());
        renderer.redraw(&scene, self.scale_factor as f32, CLEAR);
    }
}

impl App {
    fn pointer_logical(&self, window: &Window) -> (f32, f32) {
        let _ = window;
        // MouseInput carries no position in winit; the last
        // CursorMoved position is authoritative (dispatch recorded
        // it). Fall back to (0,0) before any move.
        self.session
            .as_ref()
            .and_then(|s| s.pipeline.input.borrow().pointer_position())
            .unwrap_or((0.0, 0.0))
    }

    /// Feed one translated event into the session pipeline (same
    /// dispatch path synthetic tests use) and arm/disarm the caret
    /// blink timer to match focus. Never polls: the loop stays in
    /// Wait except while a field is focused (WaitUntil next blink).
    fn feed(&mut self, ev: InputEvent) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let _ = session.pipeline.dispatch(ev);
        self.blink_armed = session.pipeline.input.borrow().blink_active();
    }

    /// Loop wake scheduling (M6 blink + M7 animations): the loop
    /// sleeps (`Wait`, 0% idle CPU) unless a caret is blinking or
    /// an animation is live.
    ///
    /// * Blink: advance the pipeline clock 500 ms at the deadline
    ///   (existing M6 behavior, unchanged when no animation runs).
    /// * Animations: step the pipeline clock by real elapsed time
    ///   (capped at 100 ms so a stall can't fast-forward an
    ///   animation), request a redraw, and wake again at the next
    ///   vsync-ish deadline (16 ms). The earliest of the two
    ///   deadlines wins.
    fn maybe_blink(&mut self, event_loop: &ActiveEventLoop) {
        let animating = self
            .session
            .as_ref()
            .is_some_and(|s| s.pipeline.animations_active());
        let mut deadline: Option<Instant> = None;
        if self.blink_armed {
            if self.last_blink.elapsed() >= Duration::from_millis(500) {
                self.last_blink = Instant::now();
                if let Some(session) = self.session.as_mut()
                    && session.pipeline.advance_clock(500)
                    && let Some(w) = self.window.clone()
                {
                    w.request_redraw();
                }
            }
            deadline = Some(self.last_blink + Duration::from_millis(500));
        }
        if animating {
            let now = Instant::now();
            let dt = now.duration_since(self.last_anim_step);
            self.last_anim_step = now;
            let capped = dt.min(Duration::from_millis(100));
            if let Some(session) = self.session.as_mut() {
                session.pipeline.advance_time(capped.as_millis() as u64);
            }
            if let Some(w) = self.window.clone() {
                w.request_redraw();
            }
            let next = now + Duration::from_millis(16);
            deadline = Some(deadline.map_or(next, |d| d.min(next)));
        } else {
            self.last_anim_step = Instant::now();
        }
        match deadline {
            Some(d) => event_loop.set_control_flow(ControlFlow::WaitUntil(d)),
            None => event_loop.set_control_flow(ControlFlow::Wait),
        }
    }
}

impl ApplicationHandler<WakeEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return; // already created; guard against duplicate Resumed
        }
        let attrs = WindowAttributes::default()
            .with_title(self.title.clone())
            .with_inner_size(LogicalSize::new(960.0, 600.0));
        let window = match event_loop.create_window(attrs) {
            Ok(w) => Arc::new(w),
            Err(e) => {
                eprintln!("rs: failed to create window: {e}");
                event_loop.exit();
                return;
            }
        };
        self.scale_factor = window.scale_factor();
        let size = window.inner_size();
        match Renderer::new(Arc::clone(&window)) {
            Ok(mut renderer) => {
                renderer.resize(size.width, size.height);
                self.renderer = Some(renderer);
            }
            Err(e) => {
                eprintln!("rs: failed to create renderer: {e}");
                event_loop.exit();
                return;
            }
        }
        self.window = Some(window);
        if let Some(w) = &self.window {
            w.request_redraw();
        }
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, _event: WakeEvent) {
        // A watcher thread woke us (hot reload). The app drains its
        // queue and restyles; we then redraw if a window exists.
        // This is the ONLY path that runs app work without a window
        // event — the loop itself still blocks in ControlFlow::Wait.
        if let Some(on_wake) = &self.on_wake {
            let window = self.window.clone();
            let request_redraw = move || {
                if let Some(w) = &window {
                    w.request_redraw();
                }
            };
            on_wake(&request_redraw);
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.maybe_blink(event_loop);
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        let Some(window) = self.window.clone() else {
            return;
        };
        if window.id() != window_id {
            return;
        }
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(size) => {
                if let Some(renderer) = &mut self.renderer {
                    renderer.resize(size.width, size.height);
                }
                window.request_redraw();
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                self.scale_factor = scale_factor;
                if let Some(renderer) = &mut self.renderer {
                    renderer.mark_dirty();
                }
                window.request_redraw();
            }
            WindowEvent::RedrawRequested => self.draw(),
            WindowEvent::CursorMoved { position, .. } => {
                let sf = self.scale_factor;
                let (x, y) = (
                    physical_to_logical(position.x, sf),
                    physical_to_logical(position.y, sf),
                );
                self.feed(InputEvent::PointerMove { x, y });
                window.request_redraw();
            }
            WindowEvent::CursorLeft { .. } => {
                self.feed(InputEvent::PointerLeave);
                window.request_redraw();
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let (x, y) = self.pointer_logical(&window);
                let button = match button {
                    winit::event::MouseButton::Left => RuButton::Left,
                    winit::event::MouseButton::Middle => RuButton::Middle,
                    _ => RuButton::Right,
                };
                let ev = match state {
                    ElementState::Pressed => InputEvent::PointerPress { x, y, button },
                    ElementState::Released => InputEvent::PointerRelease { x, y, button },
                };
                self.feed(ev);
                window.request_redraw();
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if event.state == ElementState::Pressed
                    && let Some(key) = translate_key(&event.logical_key)
                {
                    let shift = self.modifiers.contains(ModifiersState::SHIFT);
                    self.feed(InputEvent::KeyDown { key, shift });
                    window.request_redraw();
                }
            }
            WindowEvent::ModifiersChanged(m) => {
                self.modifiers = m.state();
            }
            WindowEvent::Ime(Ime::Commit(text)) => {
                self.feed(InputEvent::TextInput(text));
                window.request_redraw();
            }
            _ => {}
        }
    }
}

/// Anything with a stable display name can be run.
///
/// The public `rs` crate blanket-implements this for every
/// `rs::prelude::Component`, so `rs-platform` never depends on `rs`
/// (which would be a cycle: `rs` -> `rs-platform`).
pub trait ComponentName {
    const NAME: &'static str;
}

/// Enter the RuSS event loop for `component`, drawing `scene_fn` scenes.
///
/// `scene_fn` receives the window's logical size and returns the display
/// list to paint. Until the node tree lands (M2), examples supply
/// hand-built scenes through this seam.
pub fn run_with_scene<C: ComponentName>(component: C, scene_fn: SceneFn) {
    run_with_scene_wake(component, scene_fn, None, None);
}

/// Like [`run_with_scene`], plus the M4 hot-reload wake seam.
///
/// `setup` (if any) runs BEFORE the loop starts and receives a
/// [`WakeSlot`]: store a send closure in it (the real proxy send is
/// installed by this function once the event loop exists, so callers
/// can capture the slot into a watcher thread before then).
/// `on_wake` runs on the loop thread per wake and gets a
/// `request_redraw` closure — drain queues there, restyle, then call
/// it. No polling anywhere: `ControlFlow::Wait` is preserved.
pub fn run_with_scene_wake<C: ComponentName>(
    component: C,
    scene_fn: SceneFn,
    setup: Option<WakeSetup>,
    on_wake: Option<WakeHandler>,
) {
    let title = format!("RuSS — {}", C::NAME);
    let _ = component;
    let event_loop = match EventLoop::<WakeEvent>::with_user_event().build() {
        Ok(el) => el,
        Err(e) => {
            eprintln!("rs: failed to create event loop: {e}");
            return;
        }
    };
    event_loop.set_control_flow(winit::event_loop::ControlFlow::Wait);
    // The wake slot: callers (watcher setup) fill it with a closure
    // that sends WakeEvent through this loop's proxy. We install the
    // real sender into the slot here — before setup runs — so the
    // closure is callable from any thread immediately afterwards.
    let slot: WakeSlot = Arc::new(OnceLock::new());
    let proxy = event_loop.create_proxy();
    let _ = slot.set(Arc::new(move || {
        let _ = proxy.send_event(WakeEvent);
    }) as Arc<dyn Fn() + Send + Sync>);
    if let Some(setup) = &setup {
        setup(&slot);
    }
    let mut app = App::with_wake(title, scene_fn, on_wake);
    if let Err(e) = event_loop.run_app(&mut app) {
        eprintln!("rs: event loop error: {e}");
    }
}

/// Enter the event loop driving an interactive [`Session`]
/// (M6): a real [`Pipeline`] with input dispatch, caret blink
/// timer and CSS cursor application. Scene-fn apps use
/// [`run_with_scene`]; interactive apps build a pipeline (tree +
/// stylesheet + handlers) once and hand it here.
pub fn run_interactive<C: ComponentName>(component: C, session: Session) {
    let title = format!("RuSS — {}", C::NAME);
    let _ = component;
    let event_loop = match EventLoop::<WakeEvent>::with_user_event().build() {
        Ok(el) => el,
        Err(e) => {
            eprintln!("rs: failed to create event loop: {e}");
            return;
        }
    };
    event_loop.set_control_flow(ControlFlow::Wait);
    let mut app = App::with_wake(title, Arc::new(|_, _, _| Vec::new()), None);
    app.session = Some(session);
    if let Err(e) = event_loop.run_app(&mut app) {
        eprintln!("rs: event loop error: {e}");
    }
}

/// Enter the RuSS event loop for `component` with an empty scene
/// (M0 behaviour: window + background clear only).
pub fn run<C: ComponentName>(component: C) {
    run_with_scene(component, Arc::new(|_, _, _| Vec::new()));
}

/// Bridge the reactive runtime's deferred-flush wake to the winit
/// event loop (spec §6/§11, M5): signal writes that need a frame
/// fire the callback at most once per flush cycle; the callback
/// posts a [`WakeEvent`] through the loop proxy, so the loop stays
/// in `ControlFlow::Wait` (idle = 0% CPU) and no write ever wakes a
/// clean graph. Call with the `WakeSlot` captured in `WakeSetup`:
///
/// ```ignore
/// let slot = setup_slot.clone();
/// rs_reactive::set_wake(Some(std::rc::Rc::new(move || {
///     if let Some(send) = slot.get() { send(); }
/// })));
/// ```
///
/// The stored send closure itself is the platform's
/// `EventLoopProxy<WakeEvent>` sender installed by
/// [`run_with_scene_wake`]; nothing here spawns threads or polls.
pub fn bind_reactive_wake(slot: &WakeSlot) {
    let slot = slot.clone();
    rs_reactive::set_wake(Some(std::rc::Rc::new(move || {
        if let Some(send) = slot.get() {
            send();
        }
    })));
}

/// M6.1 smaller item 4 (platform half): every CSS cursor value
/// maps to a distinct winit icon. The input tests assert the
/// resolved `CssCursor` headlessly; this pins the mapping the
/// window actually receives.
#[cfg(test)]
mod tests {
    use super::cursor_icon;
    use rs_layout::CssCursor;
    use winit::window::CursorIcon;

    #[test]
    fn css_cursor_maps_to_winit_icon() {
        assert_eq!(cursor_icon(CssCursor::Default), CursorIcon::Default);
        assert_eq!(cursor_icon(CssCursor::Pointer), CursorIcon::Pointer);
        assert_eq!(cursor_icon(CssCursor::Text), CursorIcon::Text);
        assert_eq!(cursor_icon(CssCursor::NotAllowed), CursorIcon::NotAllowed);
    }
}
