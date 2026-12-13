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

// Location 0: unit-quad corner (vertex buffer, constant across
// frames — never rebuilt). Locations 1..9: one RectInstance row.
struct VsIn {
    @location(0) corner: vec2<f32>,
    @location(1) center: vec2<f32>,
    @location(2) half_size: vec2<f32>,
    @location(3) radius: f32,
    @location(4) border_width: f32,
    @location(5) fill: vec4<f32>,
    @location(6) border_color: vec4<f32>,
    @location(7) m0: vec4<f32>,
    @location(8) ef: vec2<f32>,
    @location(9) clipch: vec4<f32>,
    @location(10) clipr: vec2<f32>,
};

struct VsOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) local_pos: vec2<f32>,
    @location(1) center: vec2<f32>,
    @location(2) half_size: vec2<f32>,
    @location(3) radius: f32,
    @location(4) border_width: f32,
    @location(5) fill: vec4<f32>,
    @location(6) border_color: vec4<f32>,
    @location(7) clip_r: vec4<f32>,
    @location(8) aa: f32,
    @location(9) clip_on: f32,
    @location(10) world_pos: vec2<f32>,
};

@vertex
fn vs(v: VsIn) -> VsOut {
    var o: VsOut;
    // m packs [a,b,c,d, e,f, clip_r, clip_on] + clip_c/half in m1.
    let local = v.center + v.corner * (v.half_size + vec2<f32>(2.0));
    let rel = local - v.center;
    let w2 = v.center + vec2<f32>(
        v.m0.x * rel.x + v.m0.z * rel.y,
        v.m0.y * rel.x + v.m0.w * rel.y,
    ) + v.ef;
    let phys = w2 * u.scale;
    let ndc = vec2<f32>(
        2.0 * phys.x / u.surface_size.x - 1.0,
        1.0 - 2.0 * phys.y / u.surface_size.y,
    );
    o.clip = vec4<f32>(ndc, 0.0, 1.0);
    // Fragments interpolate in LOCAL (untransformed) space: the SDF
    // is exact under any affine, and the AA fringe only needs the
    // matrix's max singular value (1 local unit -> that many world
    // units -> times scale = physical px per local unit).
    o.local_pos = local;
    // (world pos recomputed in vs from w2 below)
    let ms = max(
        sqrt(v.m0.x * v.m0.x + v.m0.y * v.m0.y),
        sqrt(v.m0.z * v.m0.z + v.m0.w * v.m0.w),
    );
    o.aa = 1.0 / max(u.scale * ms, 1e-4);
    o.center = v.center;
    o.half_size = v.half_size;
    o.radius = v.radius;
    o.border_width = v.border_width;
    o.fill = v.fill;
    o.border_color = v.border_color;
    o.clip_r = vec4<f32>(v.clipch.xy, v.clipch.zw);
    o.world_pos = w2;
    o.clip_on = v.clipr.y;
    return o;
}

// Rounded-box SDF (iq): negative inside, 0 at the edge, positive outside.
fn sd_round_box(p: vec2<f32>, b: vec2<f32>, r: f32) -> f32 {
    let q = abs(p) - b + vec2<f32>(r);
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

@fragment
fn fs(v: VsOut) -> @location(0) vec4<f32> {
    let p = v.local_pos - v.center;
    let d = sd_round_box(p, v.half_size, v.radius);
    // ~1 physical pixel of AA fringe in local units (includes the
    // composite matrix's scale: a 0.5x-scaled rect gets 2x fringe in
    // local units, which is exactly 1 physical px on screen).
    let aa = v.aa;
    // Clip is a WORLD-space rect (overflow:hidden chain, transforms
    // included at composition): outside it, coverage is 0.
    if (v.clip_on > 0.5) {
        let cp = abs(v.world_pos - v.clip_r.xy) - v.clip_r.zw;
        if (max(cp.x, cp.y) > 0.0) {
            return vec4<f32>(0.0);
        }
    }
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
    /// Constant unit quad (M7): created once, uploaded once, never
    /// rebuilt. Composite-only frames touch only `instance_buffer`.
    quad_buffer: wgpu::Buffer,
    /// Persistent instance rows, kept between frames (grow-only).
    instance_buffer: wgpu::Buffer,
    instance_capacity: usize,
}

/// Instance attribute layout for `RectInstance` (112 B rows):
/// center@0, half_size@8, radius@16, border_width@20, fill@24,
/// border_color@40, m@56..80, clip_c@80, clip_h@88, clip_r@96,
/// clip_on@100 (see `RectInstance`).
const INSTANCE_ATTRS: &[wgpu::VertexAttribute] = &[
    wgpu::VertexAttribute {
        offset: 0,
        shader_location: 1,
        format: wgpu::VertexFormat::Float32x2,
    },
    wgpu::VertexAttribute {
        offset: 8,
        shader_location: 2,
        format: wgpu::VertexFormat::Float32x2,
    },
    wgpu::VertexAttribute {
        offset: 16,
        shader_location: 3,
        format: wgpu::VertexFormat::Float32,
    },
    wgpu::VertexAttribute {
        offset: 20,
        shader_location: 4,
        format: wgpu::VertexFormat::Float32,
    },
    wgpu::VertexAttribute {
        offset: 24,
        shader_location: 5,
        format: wgpu::VertexFormat::Float32x4,
    },
    wgpu::VertexAttribute {
        offset: 40,
        shader_location: 6,
        format: wgpu::VertexFormat::Float32x4,
    },
    // m = (a,b,c,d,@56) contiguous; then (e,f)@72 as loc8 vec2;
    // clip_c/clip_h contiguous @80..96 as loc9 vec4; clip_r/on @96.
    wgpu::VertexAttribute {
        offset: 56,
        shader_location: 7,
        format: wgpu::VertexFormat::Float32x4,
    },
    wgpu::VertexAttribute {
        offset: 72,
        shader_location: 8,
        format: wgpu::VertexFormat::Float32x2,
    },
    wgpu::VertexAttribute {
        offset: 80,
        shader_location: 9,
        format: wgpu::VertexFormat::Float32x4,
    },
    wgpu::VertexAttribute {
        offset: 96,
        shader_location: 10,
        format: wgpu::VertexFormat::Float32x2,
    },
];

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
        let quad_layout = wgpu::VertexBufferLayout {
            array_stride: 8,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &[wgpu::VertexAttribute {
                offset: 0,
                shader_location: 0,
                format: wgpu::VertexFormat::Float32x2,
            }],
        };
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("rs-rect-pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                buffers: &[
                    quad_layout,
                    wgpu::VertexBufferLayout {
                        array_stride: std::mem::size_of::<crate::display_list::RectInstance>()
                            as u64,
                        step_mode: wgpu::VertexStepMode::Instance,
                        attributes: INSTANCE_ATTRS,
                    },
                ],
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
        // Constant unit quad: uploaded once at construction, never
        // touched again (the "zero vertex rebuilds" half of M7).
        let quad_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("rs-rect-quad"),
            contents: bytemuck::bytes_of(&[
                [-1.0f32, -1.0],
                [1.0, -1.0],
                [-1.0, 1.0],
                [-1.0, 1.0],
                [1.0, -1.0],
                [1.0, 1.0],
            ]),
            usage: wgpu::BufferUsages::VERTEX,
        });
        let instance_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("rs-rect-instances"),
            size: 64 * 1024,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            pipeline,
            uniform_buffer,
            bind_group,
            quad_buffer,
            instance_buffer,
            instance_capacity: 64 * 1024,
        }
    }

    /// Draw `instances`, uploading ONLY the changed row range
    /// `[first, first+rows.len())` starting at `first` of `rows`.
    /// `first`/`rows` come from the renderer's row diff, so a
    /// composite-only frame (1000 animated nodes) uploads exactly
    /// the changed rows — the unit quad is never rebuilt.
    /// `rebuilds` bumps when the instance buffer must grow.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_instanced(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        pass: &mut wgpu::RenderPass<'_>,
        instances: &[crate::display_list::RectInstance],
        first: usize,
        rows: &[crate::display_list::RectInstance],
        total: u32,
        surface_size: [f32; 2],
        scale: f32,
        counters: &mut crate::instrumentation::Counters,
    ) {
        if total == 0 {
            return;
        }
        let needed = total as usize * std::mem::size_of::<crate::display_list::RectInstance>();
        if needed > self.instance_capacity {
            let mut cap = self.instance_capacity.max(64 * 1024);
            while cap < needed {
                cap *= 2;
            }
            self.instance_buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("rs-rect-instances"),
                size: cap as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.instance_capacity = cap;
            counters.inc_vertex_rebuild();
            // Growth invalidates the whole buffer: re-upload present rows.
            queue.write_buffer(&self.instance_buffer, 0, bytemuck::cast_slice(instances));
            counters.note_upload(size_of_val(instances) as u64);
        } else if !rows.is_empty() {
            let offset = first * size_of::<crate::display_list::RectInstance>();
            queue.write_buffer(
                &self.instance_buffer,
                offset as u64,
                bytemuck::cast_slice(rows),
            );
            counters.note_upload(size_of_val(rows) as u64);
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
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.bind_group, &[]);
        pass.set_vertex_buffer(0, self.quad_buffer.slice(..));
        pass.set_vertex_buffer(1, self.instance_buffer.slice(..));
        pass.draw(0..6, 0..total);
    }
}
