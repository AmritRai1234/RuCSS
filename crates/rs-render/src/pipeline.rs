//! Custom wgpu pipeline for SDF rounded rectangles (M1 decision, see
//! `docs/decisions.md` "Vello vs custom wgpu").
//!
//! One render pipeline, one fragment shader: for each pixel, evaluate
//! the signed distance to the rounded rect in *logical* space, smoothstep
//! the edge over ~1 physical pixel, and pick fill vs border color by
//! distance to the inner edge. Anti-aliasing is therefore resolution-
//! independent — the same display list is crisp at scale 1.0 and 2.0.
//!
//! Blending is standard alpha-over with premultiplied output NOT used:
//! vertices carry straight (non-premultiplied) colors and the standard
//! `SrcAlpha / OneMinusSrcAlpha` blend does the compositing, matching
//! how CSS colors composite.

use wgpu::util::DeviceExt;

/// WGSL for the rounded-rect pipeline. Keep in sync with `Vertex` in
/// `display_list.rs` and the `Uniforms` binding below.
const SHADER: &str = r#"
struct Uniforms {
    // Physical TARGET size in pixels. Positions arrive in PHYSICAL px
    // (scaled at compile time); fragment SDF math stays logical because
    // center/half_size/radius are passed through unscaled.
    surface_size: vec2<f32>,
    // Logical->physical scale, used only to convert the SDF gradient
    // width (1 physical px) back into logical units for a constant-
    // width AA fringe at any DPI.
    scale: f32,
    _pad: f32,
};

@group(0) @binding(0) var<uniform> u: Uniforms;

struct VsIn {
    @location(0) pos: vec2<f32>,
    @location(1) center: vec2<f32>,
    @location(2) half_size: vec2<f32>,
    @location(3) radius: f32,
    @location(4) border_width: f32,
    @location(5) fill: vec4<f32>,
    @location(6) border_color: vec4<f32>,
};

struct VsOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) logical_pos: vec2<f32>,
    @location(1) center: vec2<f32>,
    @location(2) half_size: vec2<f32>,
    @location(3) radius: f32,
    @location(4) border_width: f32,
    @location(5) fill: vec4<f32>,
    @location(6) border_color: vec4<f32>,
};

@vertex
fn vs(v: VsIn) -> VsOut {
    var o: VsOut;
    // physical px -> NDC. Surface size is physical, positions physical.
    let ndc = vec2<f32>(
        2.0 * v.pos.x / u.surface_size.x - 1.0,
        1.0 - 2.0 * v.pos.y / u.surface_size.y,
    );
    o.clip = vec4<f32>(ndc, 0.0, 1.0);
    // Logical position for the SDF: undo the compile-time scaling.
    o.logical_pos = v.pos / u.scale;
    o.center = v.center;
    o.half_size = v.half_size;
    o.radius = v.radius;
    o.border_width = v.border_width;
    o.fill = v.fill;
    o.border_color = v.border_color;
    return o;
}

// Rounded-box SDF (iq): negative inside, 0 at the edge, positive outside.
fn sd_round_box(p: vec2<f32>, b: vec2<f32>, r: f32) -> f32 {
    let q = abs(p) - b + vec2<f32>(r);
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

@fragment
fn fs(v: VsOut) -> @location(0) vec4<f32> {
    let p = v.logical_pos - v.center;
    let d = sd_round_box(p, v.half_size, v.radius);
    // ~1 physical pixel of AA fringe, expressed in logical units.
    let aa = 1.0 / u.scale;
    let coverage = 1.0 - smoothstep(-aa, aa, d);
    if (coverage <= 0.0) {
        return vec4<f32>(0.0);
    }
    // Border band: inside the outer edge, outside (edge - border_width).
    // fill_cov is 1 deep inside (inner_d << 0) and 0 in the band near the
    // outer edge (inner_d > 0) — so we mix FROM border TO fill by it.
    // (This was inverted until M3.1: the pixel harness caught interior
    // probes returning the border color and band probes the fill color.)
    let inner_d = d + v.border_width;
    let fill_cov = 1.0 - smoothstep(-aa, aa, inner_d);
    let col = mix(v.border_color, v.fill, fill_cov);
    return vec4<f32>(col.rgb, col.a * coverage);
}
"#;

/// Uniform buffer contents (physical surface size + scale factor).
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
struct Uniforms {
    surface_size: [f32; 2],
    scale: f32,
    _pad: f32,
}

/// The compiled rounded-rect pipeline plus its uniform/scratch buffers.
pub struct RectPipeline {
    pipeline: wgpu::RenderPipeline,
    uniform_buffer: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    vertex_buffer: wgpu::Buffer,
    capacity: usize,
}

impl RectPipeline {
    /// Build the pipeline for `format` (the surface's chosen format).
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("rs-rect-shader"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let uniform_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("rs-rect-uniforms"),
            contents: bytemuck::bytes_of(&Uniforms {
                surface_size: [1.0, 1.0],
                scale: 1.0,
                _pad: 0.0,
            }),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("rs-rect-bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("rs-rect-bg"),
            layout: &bind_group_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buffer.as_entire_binding(),
            }],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("rs-rect-layout"),
            bind_group_layouts: &[&bind_group_layout],
            push_constant_ranges: &[],
        });
        let vertex_layout = wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<crate::display_list::Vertex>() as u64,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &[
                wgpu::VertexAttribute {
                    offset: 0,
                    shader_location: 0,
                    format: wgpu::VertexFormat::Float32x2,
                },
                wgpu::VertexAttribute {
                    offset: 8,
                    shader_location: 1,
                    format: wgpu::VertexFormat::Float32x2,
                },
                wgpu::VertexAttribute {
                    offset: 16,
                    shader_location: 2,
                    format: wgpu::VertexFormat::Float32x2,
                },
                wgpu::VertexAttribute {
                    offset: 24,
                    shader_location: 3,
                    format: wgpu::VertexFormat::Float32,
                },
                wgpu::VertexAttribute {
                    offset: 28,
                    shader_location: 4,
                    format: wgpu::VertexFormat::Float32,
                },
                wgpu::VertexAttribute {
                    offset: 32,
                    shader_location: 5,
                    format: wgpu::VertexFormat::Float32x4,
                },
                wgpu::VertexAttribute {
                    offset: 48,
                    shader_location: 6,
                    format: wgpu::VertexFormat::Float32x4,
                },
            ],
        };
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("rs-rect-pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                buffers: &[vertex_layout],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                polygon_mode: wgpu::PolygonMode::Fill,
                unclipped_depth: false,
                conservative: false,
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState {
                count: 1,
                mask: !0,
                alpha_to_coverage_enabled: false,
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            multiview: None,
            cache: None,
        });
        let vertex_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("rs-rect-vertices"),
            size: 64 * 1024,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            pipeline,
            uniform_buffer,
            bind_group,
            vertex_buffer,
            capacity: 64 * 1024,
        }
    }

    /// Upload `vertices` (already scaled positions in physical px) and
    /// draw them. Grows the scratch buffer geometrically when needed.
    pub fn draw(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        pass: &mut wgpu::RenderPass<'_>,
        vertices: &[crate::display_list::Vertex],
        surface_size: [f32; 2],
        scale: f32,
    ) {
        if vertices.is_empty() {
            return;
        }
        let needed = std::mem::size_of_val(vertices);
        if needed > self.capacity {
            let mut cap = self.capacity.max(64 * 1024);
            while cap < needed {
                cap *= 2;
            }
            self.vertex_buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("rs-rect-vertices"),
                size: cap as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.capacity = cap;
        }
        queue.write_buffer(
            &self.uniform_buffer,
            0,
            bytemuck::bytes_of(&Uniforms {
                surface_size,
                scale,
                _pad: 0.0,
            }),
        );
        queue.write_buffer(&self.vertex_buffer, 0, bytemuck::cast_slice(vertices));
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.bind_group, &[]);
        pass.set_vertex_buffer(0, self.vertex_buffer.slice(..));
        pass.draw(0..vertices.len() as u32, 0..1);
    }
}
