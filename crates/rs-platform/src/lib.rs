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

use std::sync::Arc;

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
pub type SceneFn = Arc<dyn Fn(f32, f32) -> Vec<DrawCmd> + Send + Sync>;

struct App {
    title: String,
    window: Option<Arc<Window>>,
    renderer: Option<Renderer>,
    scene_fn: SceneFn,
    /// Current logical→physical scale factor (HiDPI).
    scale_factor: f64,
}

impl App {
    fn new(title: String, scene_fn: SceneFn) -> Self {
        Self {
            title,
            window: None,
            renderer: None,
            scene_fn,
            scale_factor: 1.0,
        }
    }

    fn draw(&mut self) {
        let Some(window) = self.window.clone() else {
            return;
        };
        let size = window.inner_size();
        let logical_w = size.width as f32 / self.scale_factor as f32;
        let logical_h = size.height as f32 / self.scale_factor as f32;
        let scene = (self.scene_fn)(logical_w, logical_h);
        if let Some(renderer) = &mut self.renderer {
            renderer.redraw(&scene, self.scale_factor as f32, CLEAR);
        }
    }
}

impl ApplicationHandler for App {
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
    let title = format!("RuSS — {}", C::NAME);
    let _ = component;
    let event_loop = match EventLoop::new() {
        Ok(el) => el,
        Err(e) => {
            eprintln!("rs: failed to create event loop: {e}");
            return;
        }
    };
    event_loop.set_control_flow(winit::event_loop::ControlFlow::Wait);
    let mut app = App::new(title, scene_fn);
    if let Err(e) = event_loop.run_app(&mut app) {
        eprintln!("rs: event loop error: {e}");
    }
}

/// Enter the RuSS event loop for `component` with an empty scene
/// (M0 behaviour: window + background clear only).
pub fn run<C: ComponentName>(component: C) {
    run_with_scene(component, Arc::new(|_, _| Vec::new()));
}
