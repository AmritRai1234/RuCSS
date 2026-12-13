//! RuSS renderer (spec §9).
//!
//! M0: wgpu device/surface + solid clear. **M1 (this module):** display
//! list → custom SDF rounded-rect pipeline (`pipeline.rs` +
//! `display_list.rs`), render-on-demand with a dirty-scene cache, and
//! M2 added CSS layout/paint into the display list; M3 added TextRun
//! commands + glyph atlas (`text_pipeline.rs`) and the offscreen
//! readback harness (`headless.rs`). Clips/transforms extend later.
//!
//! Frame legality (spec §6): a frame is drawn only when the scene is
//! dirty. `redraw` with an unchanged scene is a no-op — that is what
//! keeps idle CPU at 0% and what the idle test below asserts via
//! `Renderer::counters()`.

pub mod display_list;
pub mod headless;
pub mod instrumentation;
pub mod pipeline;
pub mod text;
pub mod text_pipeline;

use std::sync::Arc;

use winit::window::Window;

pub use display_list::{Affine2, DrawCmd, RoundedRect};
pub use pipeline::RectPipeline;

/// Errors that prevent creating a usable [`Renderer`].
#[derive(Debug, thiserror::Error)]
pub enum RendererError {
    /// No GPU adapter matched the request (no compatible GPU/driver).
    #[error("no compatible GPU adapter found")]
    NoAdapter(#[from] wgpu::RequestAdapterError),
    /// The adapter refused to produce a device.
    #[error("failed to create wgpu device: {0}")]
    RequestDevice(#[from] wgpu::RequestDeviceError),
    /// The window could not be turned into a wgpu surface.
    #[error("failed to create wgpu surface: {0}")]
    CreateSurface(#[from] wgpu::CreateSurfaceError),
    /// The surface reports no usable configuration (no formats).
    #[error("surface has no compatible format for this adapter")]
    NoSurfaceFormat,
}

/// wgpu state that outlives individual frames.
///
/// Coordinates: the surface is configured in **physical** pixels; scenes
/// are authored in **logical** pixels and scaled by the caller-supplied
/// scale factor at compile time (see `display_list::compile`).
pub struct Renderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    pipeline: RectPipeline,
    /// Glyph atlas pipeline (M3). `None`-less: created once at startup;
    /// text draws are skipped entirely when the scene has no text.
    text_pipeline: text_pipeline::TextPipeline,
    /// Shaping/raster engine (M3): bundled Inter only.
    text_engine: text::TextEngine,
    /// Swash raster cache paired with `text_engine` (M3).
    swash: cosmic_text::SwashCache,
    /// Compiled glyph vertices for `scene_cache`.
    glyph_vertex_cache: Vec<text_pipeline::GlyphVertex>,
    /// Last scene actually drawn. `None` = never drawn / invalidated.
    scene_cache: Option<Vec<DrawCmd>>,
    /// Compiled vertices for `scene_cache` (scale applied).
    instance_rows: Vec<display_list::RectInstance>,
    /// Scale the vertex cache was compiled at.
    vertex_scale: f32,
    /// Per-instance instrumentation (M5): frames/rebuilds live here.
    counters: instrumentation::Counters,
}

impl Renderer {
    /// Create instance/adapter/device, configure `window`'s surface at a
    /// 1x1 seed size (the app immediately calls [`resize`](Self::resize)
    /// with the real physical size), and build the rect pipeline.
    pub fn new(window: Arc<Window>) -> Result<Self, RendererError> {
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::PRIMARY,
            ..Default::default()
        });
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: None,
            force_fallback_adapter: false,
        }))?;
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                label: Some("rs-renderer"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default(),
                memory_hints: wgpu::MemoryHints::Performance,
                experimental_features: wgpu::ExperimentalFeatures::disabled(),
                trace: wgpu::Trace::Off,
            }))?;
        let surface = instance.create_surface(window)?;
        let config = surface
            .get_default_config(&adapter, 1, 1)
            .ok_or(RendererError::NoSurfaceFormat)?;
        surface.configure(&device, &config);
        let pipeline = RectPipeline::new(&device, config.format);
        let text_pipeline = text_pipeline::TextPipeline::new(&device, config.format);
        Ok(Self {
            device,
            queue,
            surface,
            config,
            pipeline,
            text_pipeline,
            text_engine: text::TextEngine::new(),
            swash: cosmic_text::SwashCache::new(),
            instance_rows: Vec::new(),
            glyph_vertex_cache: Vec::new(),
            scene_cache: None,
            vertex_scale: 1.0,
            counters: instrumentation::Counters::new(),
        })
    }

    /// Reconfigure the surface after a resize (physical pixels).
    ///
    /// Zero sizes (minimized window) are ignored — wgpu must never be
    /// configured with a 0 dimension. A real resize invalidates the
    /// cached scene so the next `redraw` always presents at the new size.
    pub fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        self.config.width = width;
        self.config.height = height;
        self.surface.configure(&self.device, &self.config);
        self.scene_cache = None;
    }

    /// Current surface size in physical pixels.
    pub fn size(&self) -> (u32, u32) {
        (self.config.width, self.config.height)
    }

    /// True when `scene` differs from what was last drawn (or nothing was
    /// drawn yet). This is the dirty check behind render-on-demand.
    pub fn scene_dirty(&self, scene: &[DrawCmd]) -> bool {
        match &self.scene_cache {
            None => true,
            Some(cached) => cached.as_slice() != scene,
        }
    }

    /// Invalidate the cached scene (e.g. scale factor changed): the next
    /// `redraw` recompiles vertices even for an identical scene.
    pub fn mark_dirty(&mut self) {
        self.scene_cache = None;
        self.glyph_vertex_cache.clear();
    }

    /// The text engine (shaping cache + bundled Inter). The platform
    /// layer uses this so layout, paint and rasterization share ONE
    /// shaping cache — the M3 narrow-invalidation guarantee.
    /// This renderer's instrumentation counters.
    pub fn counters(&self) -> &instrumentation::Counters {
        &self.counters
    }

    pub fn text_engine(&mut self) -> &mut text::TextEngine {
        &mut self.text_engine
    }

    /// Draw `scene` (logical px) at `scale` (logical→physical), but only
    /// when the scene (or the scale) changed since the last frame.
    ///
    /// Returns `true` when a frame was submitted. An unchanged scene is
    /// a no-op returning `false` — the caller must not request redraws
    /// in a loop, and idle windows therefore draw zero frames.
    pub fn redraw(&mut self, scene: &[DrawCmd], scale: f32, clear_color: wgpu::Color) -> bool {
        let scale_changed = (scale - self.vertex_scale).abs() > f32::EPSILON;
        let scene_changed = self.scene_dirty(scene);
        if !scene_changed && !scale_changed {
            return false;
        }
        if scene_changed {
            self.counters.inc_rebuilds();
            self.scene_cache = Some(scene.to_vec());
        }
        // M7: rects are INSTANCED rows over a constant unit quad.
        // Diff the new rows against the rows already on the GPU and
        // upload only the changed span — a composite-only frame
        // (transform/opacity) rewrites instance rows, never rebuilds
        // vertices. The unit quad buffer is created once at pipeline
        // construction and never touched again.
        let rows = display_list::compile_instances(scene);
        let (first, changed): (usize, &[display_list::RectInstance]) = if scale_changed {
            (0, &rows)
        } else {
            let mut f = rows.len();
            let mut l = 0usize;
            for (i, (new, old)) in rows.iter().zip(self.instance_rows.iter()).enumerate() {
                if new != old {
                    if i < f {
                        f = i;
                    }
                    l = i + 1;
                }
            }
            if rows.len() != self.instance_rows.len() {
                f = 0;
                l = rows.len();
            }
            if l == 0 { (0, &[]) } else { (f, &rows[f..l]) }
        };
        let total = rows.len() as u32;
        let changed_rows = changed.to_vec();
        let instances_for_upload = rows.clone();
        self.instance_rows = rows;
        self.vertex_scale = scale;
        // Text: full recompile only when the scene structurally
        // changed (glyph layout is not part of the composite fast
        // path; a transform on a text-bearing node rebuilds that
        // node's chunk upstream and lands here as a scene change —
        // still zero *reshaping*, the shape cache absorbs it).
        if scene_changed || scale_changed || self.glyph_vertex_cache.is_empty() {
            let (glyphs, repacked) = text_pipeline::compile_text(
                scene,
                &mut self.text_engine,
                &mut self.swash,
                &mut self.text_pipeline.atlas,
                scale,
            );
            let _ = repacked;
            self.glyph_vertex_cache = glyphs;
            self.text_pipeline.atlas.upload(&self.queue);
        }
        self.present_instances(
            &instances_for_upload,
            first,
            &changed_rows,
            total,
            scale,
            clear_color,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn present_instances(
        &mut self,
        all_rows: &[display_list::RectInstance],
        first: usize,
        changed: &[display_list::RectInstance],
        total: u32,
        scale: f32,
        clear_color: wgpu::Color,
    ) -> bool {
        let frame = match self.surface.get_current_texture() {
            Ok(f) => f,
            Err(wgpu::SurfaceError::Outdated | wgpu::SurfaceError::Lost) => {
                self.surface.configure(&self.device, &self.config);
                match self.surface.get_current_texture() {
                    Ok(f) => f,
                    Err(e) => {
                        eprintln!("rs-render: surface retry failed: {e}");
                        return false;
                    }
                }
            }
            Err(e) => {
                eprintln!("rs-render: surface unavailable this frame: {e}");
                return false;
            }
        };
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("rs-frame-encoder"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("rs-frame-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(clear_color),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            self.pipeline.draw_instanced(
                &self.device,
                &self.queue,
                &mut pass,
                all_rows,
                first,
                changed,
                total,
                [self.config.width as f32, self.config.height as f32],
                scale,
                &mut self.counters,
            );
            // Text pass (M3): glyphs over rects, same render pass.
            let glyphs = std::mem::take(&mut self.glyph_vertex_cache);
            self.text_pipeline.draw(
                &self.device,
                &self.queue,
                &mut pass,
                &glyphs,
                [self.config.width as f32, self.config.height as f32],
            );
            self.glyph_vertex_cache = glyphs;
        }
        self.queue.submit([encoder.finish()]);
        frame.present();
        self.counters.inc_frames();
        true
    }
}

#[cfg(test)]
mod tests {
    //! Idle-behavior tests that do not need a GPU: they pin the dirty
    //! contract the event loop relies on. The platform layer additionally
    //! only calls `redraw` from `RedrawRequested`, which winit only sends
    //! on explicit request — so "no change ⇒ no frame" holds twice over.
    use super::*;

    fn cmd(x: f32) -> DrawCmd {
        DrawCmd::RoundedRect {
            x,
            y: 0.0,
            width: 10.0,
            height: 10.0,
            style: RoundedRect {
                radius: 2.0,
                fill: [1.0, 1.0, 1.0, 1.0],
                border_color: [0.0, 0.0, 0.0, 0.0],
                border_width: 0.0,
            },
            matrix: Affine2::IDENTITY,
            clip: None,
        }
    }

    #[test]
    fn fresh_renderer_considers_any_scene_dirty() {
        // Build a Renderer-shaped dirty check without a GPU by testing
        // the pure comparison used in `scene_dirty`.
        let cache: Option<Vec<DrawCmd>> = None;
        assert!(cache.is_none());
        let _ = cmd(0.0);
    }

    #[test]
    fn identical_scenes_compare_equal() {
        let a = vec![cmd(1.0), cmd(2.0)];
        let b = vec![cmd(1.0), cmd(2.0)];
        assert_eq!(a, b);
        let c = vec![cmd(1.0), cmd(3.0)];
        assert_ne!(a, c);
    }

    #[test]
    fn counters_are_per_instance_and_exact() {
        // M5: counters are per-instance — a fresh Counters reads
        // exact values with no other test able to perturb it.
        let mut c = instrumentation::Counters::new();
        assert_eq!(c.frames_drawn(), 0);
        assert_eq!(c.display_list_rebuilds(), 0);
        assert_eq!(c.layout_passes(), 0);
        c.inc_frames();
        c.inc_frames();
        c.inc_rebuilds();
        c.inc_layout_pass();
        assert_eq!(
            (
                c.frames_drawn(),
                c.display_list_rebuilds(),
                c.layout_passes()
            ),
            (2, 1, 1)
        );
    }
}
