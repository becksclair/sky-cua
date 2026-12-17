//! WGSL instanced shader and pipeline factory for bounded guided annotations.
//!
//! Kept completely separate from `EFFECT_SHADER` so cursor/click-pulse
//! conformance math and buffers remain untouched. Each primitive renders only
//! inside its tight bounding quad (`O(mark area)` pixel cost) with
//! premultiplied alpha blending.

use crate::guidance::primitives::{
    FONT_ATLAS_HEIGHT, FONT_ATLAS_WIDTH, GuidancePrimitive, GuidanceUniform,
    MAX_GUIDANCE_PRIMITIVES, build_font_atlas_rgba,
};

pub const GUIDANCE_SHADER: &str = r#"
const PRIM_POINT: u32 = 1u;
const PRIM_HALO: u32 = 2u;
const PRIM_RECT: u32 = 3u;
const PRIM_SEGMENT: u32 = 4u;
const PRIM_ARROW_HEAD: u32 = 5u;
const PRIM_PENDING_FRAME: u32 = 6u;
const PRIM_FILLED_PILL: u32 = 7u;
const PRIM_GLYPH: u32 = 8u;

struct GuidanceUniform {
    viewport: vec4<f32>,
    flags: vec4<u32>,
};

struct GuidancePrimitive {
    bounds_px: vec4<f32>,
    geom_a: vec4<f32>,
    stroke_px: f32,
    aux_px: f32,
    fill_alpha: f32,
    flags: u32,
    color: vec4<f32>,
};

struct GuidancePrimitiveBuffer {
    items: array<GuidancePrimitive, 512>,
};

struct VertexOut {
    @builtin(position) position: vec4<f32>,
    @location(0) quad_uv: vec2<f32>,
    @location(1) @interpolate(flat) instance_id: u32,
};

@group(0) @binding(0) var<uniform> gframe: GuidanceUniform;
@group(0) @binding(1) var<storage, read> primitives: GuidancePrimitiveBuffer;
@group(0) @binding(2) var font_texture: texture_2d<f32>;
@group(0) @binding(3) var font_sampler: sampler;

fn saturate(v: f32) -> f32 {
    return clamp(v, 0.0, 1.0);
}

fn premul(rgb: vec3<f32>, alpha: f32) -> vec4<f32> {
    let a = saturate(alpha);
    return vec4<f32>(rgb * a, a);
}

fn sd_rounded_box(p: vec2<f32>, half_size: vec2<f32>, radius: f32) -> f32 {
    let r = min(radius, min(half_size.x, half_size.y));
    let q = abs(p) - (half_size - vec2<f32>(r, r));
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

fn sd_segment(p: vec2<f32>, a: vec2<f32>, b: vec2<f32>) -> f32 {
    let pa = p - a;
    let ba = b - a;
    let denom = max(dot(ba, ba), 0.0001);
    let h = saturate(dot(pa, ba) / denom);
    return length(pa - ba * h);
}

fn sd_triangle(p: vec2<f32>, a: vec2<f32>, b: vec2<f32>, c: vec2<f32>) -> f32 {
    let e0 = b - a;
    let e1 = c - b;
    let e2 = a - c;
    let v0 = p - a;
    let v1 = p - b;
    let v2 = p - c;
    let pq0 = v0 - e0 * saturate(dot(v0, e0) / max(dot(e0, e0), 0.0001));
    let pq1 = v1 - e1 * saturate(dot(v1, e1) / max(dot(e1, e1), 0.0001));
    let pq2 = v2 - e2 * saturate(dot(v2, e2) / max(dot(e2, e2), 0.0001));
    let s = sign(e0.x * e2.y - e0.y * e2.x);
    let d0 = vec2<f32>(dot(pq0, pq0), s * (v0.x * e0.y - v0.y * e0.x));
    let d1 = vec2<f32>(dot(pq1, pq1), s * (v1.x * e1.y - v1.y * e1.x));
    let d2 = vec2<f32>(dot(pq2, pq2), s * (v2.x * e2.y - v2.y * e2.x));
    let d = min(min(d0, d1), d2);
    return -sqrt(d.x) * sign(d.y);
}

@vertex
fn vs_guidance(
    @builtin(vertex_index) vertex_index: u32,
    @builtin(instance_index) instance_index: u32,
) -> VertexOut {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0),
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 1.0),
        vec2<f32>(0.0, 1.0),
    );
    let uv = corners[vertex_index];
    let p = primitives.items[min(instance_index, 511u)];
    let pos_px = vec2<f32>(
        mix(p.bounds_px.x, p.bounds_px.z, uv.x),
        mix(p.bounds_px.y, p.bounds_px.w, uv.y),
    );
    let w = max(gframe.viewport.x, 1.0);
    let h = max(gframe.viewport.y, 1.0);
    let ndc = vec2<f32>((pos_px.x / w) * 2.0 - 1.0, 1.0 - (pos_px.y / h) * 2.0);
    var out: VertexOut;
    out.position = vec4<f32>(ndc, 0.0, 1.0);
    out.quad_uv = uv;
    out.instance_id = instance_index;
    return out;
}

@fragment
fn fs_guidance(in: VertexOut) -> @location(0) vec4<f32> {
    let p = primitives.items[min(in.instance_id, 511u)];
    let pixel = in.position.xy;
    let flags = p.flags;
    let kind = flags & 0xFFu;
    let animated = ((flags >> 8u) & 1u) != 0u && gframe.flags.y == 0u;
    let scale = max(f32((flags >> 16u) & 0xFFu) * 0.1, 1.0);
    let aa = max(1.0 * scale, 1.0);

    if kind == PRIM_POINT {
        let d = length(pixel - p.geom_a.xy);
        let radius = p.geom_a.z;
        let core = 1.0 - smoothstep(radius * 0.42 - aa, radius * 0.42 + aa, d);
        let ring = 1.0 - smoothstep(p.stroke_px * 0.5, p.stroke_px * 0.5 + aa, abs(d - radius));
        let alpha = max(core, ring) * p.color.a;
        let tint = mix(p.color.rgb, vec3<f32>(1.0, 1.0, 1.0), core * 0.45);
        return premul(tint, alpha);
    }

    if kind == PRIM_HALO {
        var pulse = 1.0;
        var radius_mod = 0.0;
        if animated {
            let s = 0.5 + 0.5 * sin(gframe.viewport.z * 0.0042);
            pulse = mix(0.74, 1.0, s);
            radius_mod = (s - 0.5) * 3.0 * scale;
        }
        let d = length(pixel - p.geom_a.xy);
        let radius = max(p.geom_a.z + radius_mod, 2.0);
        let stroke = max(p.stroke_px, 1.5);
        let ring = 1.0 - smoothstep(stroke * 0.5, stroke * 0.5 + aa, abs(d - radius));
        let soft = exp(-abs(d - radius) / max(stroke * 2.4, 2.0)) * 0.35;
        let inner = (1.0 - smoothstep(radius - aa, radius + aa, d)) * p.fill_alpha;
        let alpha = saturate(max(max(ring, soft), inner)) * p.color.a * pulse;
        return premul(p.color.rgb, alpha);
    }

    if kind == PRIM_RECT {
        let local = pixel - p.geom_a.xy;
        let d = sd_rounded_box(local, p.geom_a.zw, p.aux_px);
        let stroke = max(p.stroke_px, 1.5);
        let border = 1.0 - smoothstep(stroke * 0.5, stroke * 0.5 + aa, abs(d));
        let fill = (1.0 - smoothstep(-aa, aa, d)) * p.fill_alpha;
        let alpha = saturate(max(border, fill)) * p.color.a;
        return premul(p.color.rgb, alpha);
    }

    if kind == PRIM_SEGMENT {
        let d = sd_segment(pixel, p.geom_a.xy, p.geom_a.zw);
        let half_w = max(p.stroke_px * 0.5, 0.75);
        let cov = 1.0 - smoothstep(half_w - aa * 0.6, half_w + aa * 0.6, d);
        return premul(p.color.rgb, cov * p.color.a);
    }

    if kind == PRIM_ARROW_HEAD {
        let base = p.geom_a.xy;
        let tip = p.geom_a.zw;
        let delta = tip - base;
        let len = length(delta);
        if len < 0.5 {
            return vec4<f32>(0.0);
        }
        let dir = delta / len;
        let perp = vec2<f32>(-dir.y, dir.x);
        let half_w = max(p.stroke_px, 2.0);
        let left = base + perp * half_w;
        let right = base - perp * half_w;
        let d = sd_triangle(pixel, tip, left, right);
        let cov = 1.0 - smoothstep(-aa * 0.5, aa * 0.5, d);
        return premul(p.color.rgb, cov * p.color.a);
    }

    if kind == PRIM_PENDING_FRAME {
        // Distinct pending-decision feedback frame: dashed amber perimeter with
        // emphasized corner brackets; never resembles an executed click pulse.
        let local = pixel - p.geom_a.xy;
        let half_size = p.geom_a.zw;
        let d = sd_rounded_box(local, half_size, p.aux_px);
        let stroke = max(p.stroke_px, 2.0);
        let border = 1.0 - smoothstep(stroke * 0.5, stroke * 0.5 + aa, abs(d));

        let dash_period = max(14.0 * scale, 6.0);
        let perim = abs(local.x) + abs(local.y);
        let phase = select(0.0, gframe.viewport.z * 0.025 * scale, animated);
        let dash = step(0.35, fract((perim + phase) / dash_period));

        let corner_x = step(half_size.x - min(16.0 * scale, half_size.x * 0.45), abs(local.x));
        let corner_y = step(half_size.y - min(16.0 * scale, half_size.y * 0.45), abs(local.y));
        let corner_boost = corner_x * corner_y;
        let edge_mask = max(dash, corner_boost);

        let pulse = select(1.0, mix(0.78, 1.0, 0.5 + 0.5 * sin(gframe.viewport.z * 0.005)), animated);
        let fill = (1.0 - smoothstep(-aa, aa, d)) * p.fill_alpha * pulse;
        let alpha = saturate(max(border * edge_mask * pulse, fill)) * p.color.a;
        let tint = mix(p.color.rgb, vec3<f32>(1.0, 0.94, 0.72), corner_boost * border * 0.35);
        return premul(tint, alpha);
    }

    if kind == PRIM_FILLED_PILL {
        let local = pixel - p.geom_a.xy;
        let d = sd_rounded_box(local, p.geom_a.zw, p.aux_px);
        let fill = 1.0 - smoothstep(-aa * 0.5, aa * 0.5, d);
        let rim = (1.0 - smoothstep(p.stroke_px * 0.5, p.stroke_px * 0.5 + aa, abs(d))) * 0.45;
        let alpha = saturate(fill * p.color.a + rim * 0.3);
        let tint = mix(p.color.rgb, vec3<f32>(0.85, 0.94, 1.0), rim);
        return premul(tint, alpha);
    }

    if kind == PRIM_GLYPH {
        let uv = mix(p.geom_a.xy, p.geom_a.zw, in.quad_uv);
        let glyph_a = textureSampleLevel(font_texture, font_sampler, uv, 0.0).a;
        return premul(p.color.rgb, glyph_a * p.color.a);
    }

    return vec4<f32>(0.0);
}
"#;

pub fn create_guidance_bind_group_layout(device: &::wgpu::Device) -> ::wgpu::BindGroupLayout {
    device.create_bind_group_layout(&::wgpu::BindGroupLayoutDescriptor {
        label: Some("sky-cua guidance bind group layout"),
        entries: &[
            ::wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: ::wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: ::wgpu::BindingType::Buffer {
                    ty: ::wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
            ::wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: ::wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: ::wgpu::BindingType::Buffer {
                    ty: ::wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
            ::wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: ::wgpu::ShaderStages::FRAGMENT,
                ty: ::wgpu::BindingType::Texture {
                    multisampled: false,
                    view_dimension: ::wgpu::TextureViewDimension::D2,
                    sample_type: ::wgpu::TextureSampleType::Float { filterable: false },
                },
                count: None,
            },
            ::wgpu::BindGroupLayoutEntry {
                binding: 3,
                visibility: ::wgpu::ShaderStages::FRAGMENT,
                ty: ::wgpu::BindingType::Sampler(::wgpu::SamplerBindingType::NonFiltering),
                count: None,
            },
        ],
    })
}

pub fn create_guidance_pipeline(
    device: &::wgpu::Device,
    bind_group_layout: &::wgpu::BindGroupLayout,
    format: ::wgpu::TextureFormat,
) -> ::wgpu::RenderPipeline {
    let shader = device.create_shader_module(::wgpu::ShaderModuleDescriptor {
        label: Some("sky-cua guidance annotation shader"),
        source: ::wgpu::ShaderSource::Wgsl(GUIDANCE_SHADER.into()),
    });
    let pipeline_layout = device.create_pipeline_layout(&::wgpu::PipelineLayoutDescriptor {
        label: Some("sky-cua guidance pipeline layout"),
        bind_group_layouts: &[Some(bind_group_layout)],
        immediate_size: 0,
    });
    device.create_render_pipeline(&::wgpu::RenderPipelineDescriptor {
        label: Some("sky-cua guidance render pipeline"),
        layout: Some(&pipeline_layout),
        vertex: ::wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_guidance"),
            compilation_options: ::wgpu::PipelineCompilationOptions::default(),
            buffers: &[],
        },
        fragment: Some(::wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_guidance"),
            compilation_options: ::wgpu::PipelineCompilationOptions::default(),
            targets: &[Some(::wgpu::ColorTargetState {
                format,
                blend: Some(::wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                write_mask: ::wgpu::ColorWrites::ALL,
            })],
        }),
        primitive: ::wgpu::PrimitiveState {
            topology: ::wgpu::PrimitiveTopology::TriangleList,
            strip_index_format: None,
            front_face: ::wgpu::FrontFace::Ccw,
            cull_mode: None,
            polygon_mode: ::wgpu::PolygonMode::Fill,
            unclipped_depth: false,
            conservative: false,
        },
        depth_stencil: None,
        multisample: ::wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}

pub struct GuidanceGpuResources {
    pub bind_group_layout: ::wgpu::BindGroupLayout,
    pub bind_group: ::wgpu::BindGroup,
    pub uniform_buffer: ::wgpu::Buffer,
    pub primitive_buffer: ::wgpu::Buffer,
}

impl GuidanceGpuResources {
    pub fn new(device: &::wgpu::Device, queue: &::wgpu::Queue) -> Self {
        let bind_group_layout = create_guidance_bind_group_layout(device);
        let uniform_buffer = device.create_buffer(&::wgpu::BufferDescriptor {
            label: Some("sky-cua guidance uniform"),
            size: std::mem::size_of::<GuidanceUniform>() as ::wgpu::BufferAddress,
            usage: ::wgpu::BufferUsages::UNIFORM | ::wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let primitive_buffer = device.create_buffer(&::wgpu::BufferDescriptor {
            label: Some("sky-cua guidance primitives"),
            size: (std::mem::size_of::<GuidancePrimitive>() * MAX_GUIDANCE_PRIMITIVES)
                as ::wgpu::BufferAddress,
            usage: ::wgpu::BufferUsages::STORAGE | ::wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let font_rgba = build_font_atlas_rgba();
        let font_texture = device.create_texture(&::wgpu::TextureDescriptor {
            label: Some("sky-cua guidance inert font atlas"),
            size: ::wgpu::Extent3d {
                width: FONT_ATLAS_WIDTH,
                height: FONT_ATLAS_HEIGHT,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: ::wgpu::TextureDimension::D2,
            format: ::wgpu::TextureFormat::Rgba8Unorm,
            usage: ::wgpu::TextureUsages::TEXTURE_BINDING | ::wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            ::wgpu::TexelCopyTextureInfo {
                texture: &font_texture,
                mip_level: 0,
                origin: ::wgpu::Origin3d::ZERO,
                aspect: ::wgpu::TextureAspect::All,
            },
            &font_rgba,
            ::wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(FONT_ATLAS_WIDTH * 4),
                rows_per_image: Some(FONT_ATLAS_HEIGHT),
            },
            ::wgpu::Extent3d {
                width: FONT_ATLAS_WIDTH,
                height: FONT_ATLAS_HEIGHT,
                depth_or_array_layers: 1,
            },
        );
        let font_view = font_texture.create_view(&::wgpu::TextureViewDescriptor::default());
        let font_sampler = device.create_sampler(&::wgpu::SamplerDescriptor {
            label: Some("sky-cua guidance font sampler"),
            address_mode_u: ::wgpu::AddressMode::ClampToEdge,
            address_mode_v: ::wgpu::AddressMode::ClampToEdge,
            address_mode_w: ::wgpu::AddressMode::ClampToEdge,
            mag_filter: ::wgpu::FilterMode::Nearest,
            min_filter: ::wgpu::FilterMode::Nearest,
            mipmap_filter: ::wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });
        let bind_group = device.create_bind_group(&::wgpu::BindGroupDescriptor {
            label: Some("sky-cua guidance bind group"),
            layout: &bind_group_layout,
            entries: &[
                ::wgpu::BindGroupEntry {
                    binding: 0,
                    resource: uniform_buffer.as_entire_binding(),
                },
                ::wgpu::BindGroupEntry {
                    binding: 1,
                    resource: primitive_buffer.as_entire_binding(),
                },
                ::wgpu::BindGroupEntry {
                    binding: 2,
                    resource: ::wgpu::BindingResource::TextureView(&font_view),
                },
                ::wgpu::BindGroupEntry {
                    binding: 3,
                    resource: ::wgpu::BindingResource::Sampler(&font_sampler),
                },
            ],
        });
        Self {
            bind_group_layout,
            bind_group,
            uniform_buffer,
            primitive_buffer,
        }
    }
}
