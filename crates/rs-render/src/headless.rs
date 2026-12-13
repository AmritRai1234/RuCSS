//! Headless pixel harness (M3.1 follow-up item 4).
//!
//! Renders a display list to an **offscreen texture** (no window, no
//! surface) and reads the pixels back on the CPU, so tests can assert
//! probe points — "this pixel is the card fill", "a glyph pixel is
//! non-background" — instead of relying on a human eyeballing pixels.
//! The whole point: the builder machine cannot screenshot (grim is
//! blocked by the compositor), and CI runners have no display at all.
//!
//! Adapter policy: try a normal adapter first; if none exists (true
//! headless CI), retry with `force_fallback_adapter: true` (wgpu's
//! software adapter, e.g. Mesa llvmpipe / Lavapipe). If *no* adapter
//! is available at all, [`render_to_rgba`] returns `None` and tests
//! skip rather than fail — a machine with no GPU stack at all should
//! not red the suite, but a machine *with* one (like the dev box)
//! runs the assertions for real.
//!
//! Readback: the target is `Rgba8UnormSrgb` — the same format a
//! surface would hand the pipelines. `copy_texture_to_buffer` into a
//! `MAP_READ` buffer with 256-byte-aligned rows, `map_async` +
//! `device.poll(PollType::Wait)` to completion. Probes are asserted
//! with tolerances (`assert_pixel_near`): pipelines are not obliged
//! to be bit-identical across drivers, so exact golden values would
//! be flaky by construction.

use crate::DrawCmd;
use crate::display_list;
use crate::pipeline::RectPipeline;
use crate::text::{TextAlign, TextEngine, TextStyle};
use crate::text_pipeline::{self, TextPipeline};

/// An offscreen-rendered image with a probe helper.
pub struct RenderedImage {
    pub width: u32,
    pub height: u32,
    /// Tightly packed RGBA8, row-major, top-left origin.
    pub rgba: Vec<u8>,
}

impl RenderedImage {
    /// Pixel at (x, y) as [r, g, b, a] in 0..=255.
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        assert!(
            x < self.width && y < self.height,
            "probe ({x},{y}) outside {}x{} image",
            self.width,
            self.height
        );
        let i = ((y * self.width + x) * 4) as usize;
        [
            self.rgba[i],
            self.rgba[i + 1],
            self.rgba[i + 2],
            self.rgba[i + 3],
        ]
    }

    /// Max per-channel distance from `expected` (0..=255 sRGB space).
    pub fn distance(&self, x: u32, y: u32, expected: [u8; 4]) -> i32 {
        let p = self.pixel(x, y);
        (0..4)
            .map(|c| (p[c] as i32 - expected[c] as i32).abs())
            .max()
            .unwrap_or(0)
    }
}

/// Assert the pixel at (x, y) is within `tol` per channel of `expected`.
pub fn assert_pixel_near(img: &RenderedImage, x: u32, y: u32, expected: [u8; 4], tol: i32) {
    let d = img.distance(x, y, expected);
    assert!(
        d <= tol,
        "pixel ({x},{y}) = {:?}, expected near {expected:?} (tol {tol}, got dist {d})",
        img.pixel(x, y)
    );
}

/// Render `scene` (logical px) into a `width`×`height` **physical**
/// texture at the given `scale`, read it back, and return tight RGBA8.
/// `None` when no usable adapter exists on this machine (tests skip).
pub fn render_to_rgba(
    scene: &[DrawCmd],
    width: u32,
    height: u32,
    scale: f32,
    clear: wgpu::Color,
) -> Option<RenderedImage> {
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
        backends: wgpu::Backends::PRIMARY,
        ..Default::default()
    });
    let adapter = request_headless_adapter(&instance)?;
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("rs-headless"),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::default(),
        memory_hints: wgpu::MemoryHints::Performance,
        experimental_features: wgpu::ExperimentalFeatures::disabled(),
        trace: wgpu::Trace::Off,
    }))
    .ok()?;

    let format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("rs-headless-target"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());

    let mut rect_pipeline = RectPipeline::new(&device, format);
    let vertex_cache = display_list::compile(scene, scale);

    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("rs-headless-encoder"),
    });
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("rs-headless-pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(clear),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
        });
        rect_pipeline.draw(
            &device,
            &queue,
            &mut pass,
            &vertex_cache,
            [width as f32, height as f32],
            scale,
        );
        // Text pass when the scene has glyphs (same pipelines as the
        // windowed renderer; a fresh engine/atlas per call is fine
        // for a one-frame probe).
        if scene.iter().any(|c| matches!(c, DrawCmd::TextRun { .. })) {
            let mut engine = TextEngine::new();
            let mut swash = cosmic_text::SwashCache::new();
            let mut text_pipeline = TextPipeline::new(&device, format);
            let (glyphs, _repacked) = text_pipeline::compile_text(
                scene,
                &mut engine,
                &mut swash,
                &mut text_pipeline.atlas,
                scale,
            );
            text_pipeline.atlas.upload(&queue);
            text_pipeline.draw(
                &device,
                &queue,
                &mut pass,
                &glyphs,
                [width as f32, height as f32],
            );
        }
    }

    // Copy out with 256-byte row alignment, then map + wait.
    let bytes_per_row_padded = (width * 4).div_ceil(256) * 256;
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("rs-headless-readback"),
        size: (bytes_per_row_padded * height) as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: &target,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(bytes_per_row_padded),
                rows_per_image: Some(height),
            },
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    queue.submit([encoder.finish()]);

    let (tx, rx) = std::sync::mpsc::channel();
    readback
        .slice(..)
        .map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
    // PollType::Wait blocks until the map completes (wgpu 27 API).
    let _ = device.poll(wgpu::PollType::Wait {
        submission_index: None,
        timeout: None,
    });
    rx.recv().ok()?.ok()?;

    let tight_row = (width * 4) as usize;
    let mut rgba = Vec::with_capacity(tight_row * height as usize);
    {
        let view = readback.slice(..).get_mapped_range();
        for row in 0..height as usize {
            let src = row * bytes_per_row_padded as usize;
            rgba.extend_from_slice(&view[src..src + tight_row]);
        }
    }
    readback.unmap();
    Some(RenderedImage {
        width,
        height,
        rgba,
    })
}

/// Normal adapter first, software fallback second (see module docs).
fn request_headless_adapter(instance: &wgpu::Instance) -> Option<wgpu::Adapter> {
    let normal = wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        compatible_surface: None,
        force_fallback_adapter: false,
    };
    if let Ok(a) = pollster::block_on(instance.request_adapter(&normal)) {
        return Some(a);
    }
    let fallback = wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::LowPower,
        compatible_surface: None,
        force_fallback_adapter: true,
    };
    pollster::block_on(instance.request_adapter(&fallback)).ok()
}

/// Convenience for tests: a scene with one card rect (fill + border)
/// and one text run, in logical px. Colors are linear (as `DrawCmd`
/// carries); the rendered sRGB bytes come from the `Rgba8UnormSrgb`
/// target, so probe expectations are the sRGB bytes of the authored
/// colors.
pub fn probe_scene() -> Vec<DrawCmd> {
    use crate::display_list::RoundedRect;
    use crate::text::PlacedGlyph;

    let mut engine = TextEngine::new();
    let shaped = engine.shape(
        "Hi",
        TextStyle {
            font_size: 32.0,
            font_weight: 400,
            line_height: 38.4,
            letter_spacing: 0.0,
        },
        TextAlign::Start,
        f32::INFINITY,
    );
    let glyphs: Vec<PlacedGlyph> = shaped.glyphs;
    vec![
        DrawCmd::RoundedRect {
            x: 20.0,
            y: 20.0,
            width: 160.0,
            height: 80.0,
            style: RoundedRect {
                radius: 10.0,
                fill: [0.05, 0.05, 0.15, 1.0], // linear; ~sRGB (63,63,107)
                border_color: [1.0, 0.0, 0.0, 1.0],
                border_width: 4.0,
            },
        },
        DrawCmd::TextRun {
            x: 40.0,
            y: 40.0,
            glyphs,
            color: [1.0, 1.0, 1.0, 1.0],
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn maybe_render(scene: &[DrawCmd], w: u32, h: u32, scale: f32) -> Option<RenderedImage> {
        let clear = wgpu::Color {
            r: 0.02,
            g: 0.02,
            b: 0.04,
            a: 1.0,
        };
        render_to_rgba(scene, w, h, scale, clear)
    }

    #[test]
    fn card_fill_border_and_glyph_probes() {
        let Some(img) = maybe_render(&probe_scene(), 200, 120, 1.0) else {
            eprintln!("SKIP: no wgpu adapter on this machine");
            return;
        };
        // Card center (empty area inside, below the text) is the fill.
        // Linear (0.05,0.05,0.15) ≈ sRGB (63,63,107) after the target's
        // encode; allow generous tolerance for driver variance.
        assert_pixel_near(&img, 170, 90, [63, 63, 107, 255], 32);
        // Card corner background is the clear color, not the fill.
        // Clear #11121a encodes to sRGB [39,39,56] in this target.
        assert_pixel_near(&img, 2, 2, [39, 39, 56, 255], 16);
        let corner = img.pixel(2, 2);
        assert!(
            corner[2] < 70,
            "outside pixel should be clear-ish: {corner:?}"
        );
        // Somewhere in the text box there is a bright glyph pixel
        // (white text over the dark fill) — scan the text region.
        let mut bright = 0u32;
        for y in 42..78 {
            for x in 42..95 {
                let p = img.pixel(x, y);
                if p[0] > 180 && p[1] > 180 && p[2] > 180 {
                    bright += 1;
                }
            }
        }
        assert!(bright > 5, "expected white glyph pixels, found {bright}");
    }

    #[test]
    fn border_probe_on_top_edge() {
        let Some(img) = maybe_render(&probe_scene(), 200, 120, 1.0) else {
            eprintln!("SKIP: no wgpu adapter on this machine");
            return;
        };
        // Top edge center of the card (x=100, y=20+2 within the 4px
        // border band) should be red-dominant.
        let p = img.pixel(100, 22);
        assert!(
            p[0] > 180 && p[1] < 80 && p[2] < 80,
            "border probe at (100,22) = {p:?}, expected red-dominant"
        );
    }

    #[test]
    fn renders_at_2x_physical() {
        // Same logical scene at scale 2.0 into a 400x240 physical
        // target: probes land at doubled coordinates. This is the
        // machine-checkable version of "sharp on HiDPI".
        let Some(img) = maybe_render(&probe_scene(), 400, 240, 2.0) else {
            eprintln!("SKIP: no wgpu adapter on this machine");
            return;
        };
        assert_pixel_near(&img, 340, 180, [63, 63, 107, 255], 32);
        let p = img.pixel(200, 44);
        assert!(
            p[0] > 180 && p[1] < 80,
            "2x border probe (200,44) = {p:?}, expected red-dominant"
        );
        // Text glyphs still present (bright pixels in the 2x text box).
        let mut bright = 0u32;
        for y in 84..156 {
            for x in 84..190 {
                let q = img.pixel(x, y);
                if q[0] > 180 && q[1] > 180 && q[2] > 180 {
                    bright += 1;
                }
            }
        }
        assert!(bright > 20, "2x glyph pixels: {bright}");
    }
}
