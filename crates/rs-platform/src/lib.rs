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

use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::window::{Window, WindowAttributes, WindowId};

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
        let scene = (self.scene_fn)(logical_w, logical_h, renderer.text_engine());
        renderer.redraw(&scene, self.scale_factor as f32, CLEAR);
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
