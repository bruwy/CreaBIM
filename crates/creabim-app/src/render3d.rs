//! The 3D viewport: renders the model with wgpu into an offscreen texture
//! that egui shows like an image. Any number of these can exist, which is
//! what lets one model appear in several live views at once.

use eframe::egui;
use eframe::egui_wgpu::{self, wgpu};
use glam::Mat4;
use wgpu::util::DeviceExt;

#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Vertex {
    pub pos: [f32; 3],
    pub normal: [f32; 3],
    pub color: [f32; 3],
    /// The material's roughness, metallic and opacity.
    pub surface: [f32; 3],
}

/// Roughness, metallic and opacity of a surface without a material, and
/// of lines.
pub const PLAIN: [f32; 3] = [0.8, 0.0, 1.0];

/// How the 3D view draws the model. The first four are drawn by the GPU
/// every frame; the rest are rendered (by creabim-render) when the view
/// stops moving, over the shaded view.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum RenderMode {
    /// Surfaces in their materials' colours.
    #[default]
    Shaded,
    /// The same with every edge drawn over them.
    ShadedEdges,
    /// White surfaces with their edges: a drawing in 3D.
    HiddenLine,
    /// Edges only, the hidden ones too: what is inside and behind shows.
    Wireframe,
    /// Sun and sky of the place and hour, soft shadows, ambient occlusion.
    Realtime,
    /// The same with glass and metal reflecting the scene.
    RealtimeReflections,
    /// The OSAL toon preset: flat bands, outlines, cavity, faint shadows.
    Toon,
    /// Every surface white: the massing model.
    Clay,
    /// Outlines over pale washes and two-tone shadows.
    LineWash,
    Watercolour,
    /// Pencil outlines and hatching.
    Sketch,
    /// The path tracer, refining pass by pass.
    PathTraced,
}

/// The four display buttons of the 3D view's header, each a family of
/// looks (Visuals REV02).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    /// Edges only: wireframe, hidden line.
    Line,
    /// Shaded, with or without its edges.
    Solid,
    /// A drawing style: toon, clay, line and wash, watercolour, sketch.
    Style,
    /// Lit by the sun and sky: Quick or Photoreal.
    Rendered,
}

impl Family {
    pub const ALL: [Family; 4] = [Family::Line, Family::Solid, Family::Style, Family::Rendered];

    pub fn label(self) -> &'static str {
        match self {
            Family::Line => "Line",
            Family::Solid => "Solid",
            Family::Style => "Style",
            Family::Rendered => "Rendered",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Family::Line => "Edges only: hidden line or wireframe",
            Family::Solid => "Shaded surfaces, with or without their edges",
            Family::Style => "A drawing style, the one chosen in Properties",
            Family::Rendered => "Lit by the sun and sky, by the renderer chosen in Properties",
        }
    }

    /// Its name in an action ("display:solid").
    pub fn key(self) -> &'static str {
        match self {
            Family::Line => "line",
            Family::Solid => "solid",
            Family::Style => "style",
            Family::Rendered => "rendered",
        }
    }

    pub fn of_key(key: &str) -> Option<Family> {
        Family::ALL.into_iter().find(|f| f.key() == key)
    }

    /// The look its button shows before any was picked.
    pub fn first(self) -> RenderMode {
        match self {
            Family::Line => RenderMode::HiddenLine,
            Family::Solid => RenderMode::Shaded,
            Family::Style => RenderMode::Toon,
            Family::Rendered => RenderMode::Realtime,
        }
    }
}

impl RenderMode {
    /// The drawing styles, as Properties lists them.
    pub const STYLES: [RenderMode; 5] = [
        RenderMode::Toon,
        RenderMode::Clay,
        RenderMode::LineWash,
        RenderMode::Watercolour,
        RenderMode::Sketch,
    ];

    /// The display button it belongs to.
    pub fn family(self) -> Family {
        match self {
            RenderMode::HiddenLine | RenderMode::Wireframe => Family::Line,
            RenderMode::Shaded | RenderMode::ShadedEdges => Family::Solid,
            RenderMode::Toon
            | RenderMode::Clay
            | RenderMode::LineWash
            | RenderMode::Watercolour
            | RenderMode::Sketch => Family::Style,
            RenderMode::Realtime | RenderMode::RealtimeReflections | RenderMode::PathTraced => {
                Family::Rendered
            }
        }
    }

    pub const ALL: [RenderMode; 12] = [
        RenderMode::Shaded,
        RenderMode::ShadedEdges,
        RenderMode::HiddenLine,
        RenderMode::Wireframe,
        RenderMode::Realtime,
        RenderMode::RealtimeReflections,
        RenderMode::Toon,
        RenderMode::Clay,
        RenderMode::LineWash,
        RenderMode::Watercolour,
        RenderMode::Sketch,
        RenderMode::PathTraced,
    ];

    pub fn label(self) -> &'static str {
        match self {
            RenderMode::Shaded => "Shaded",
            RenderMode::ShadedEdges => "Shaded with edges",
            RenderMode::HiddenLine => "Hidden line",
            RenderMode::Wireframe => "Wireframe",
            RenderMode::Realtime => "Quick",
            RenderMode::RealtimeReflections => "Quick with reflections",
            RenderMode::Toon => "Toon",
            RenderMode::Clay => "Clay",
            RenderMode::LineWash => "Line and wash",
            RenderMode::Watercolour => "Watercolour",
            RenderMode::Sketch => "Sketch",
            RenderMode::PathTraced => "Photoreal",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            RenderMode::Shaded => "sun",
            RenderMode::ShadedEdges => "render-edges",
            RenderMode::HiddenLine => "render-hidden-line",
            RenderMode::Wireframe => "render-wireframe",
            RenderMode::Realtime => "house",
            RenderMode::RealtimeReflections => "house",
            RenderMode::Toon => "box",
            RenderMode::Clay => "cuboid",
            RenderMode::LineWash => "pen-tool",
            RenderMode::Watercolour => "palette",
            RenderMode::Sketch => "pencil",
            RenderMode::PathTraced => "scan-eye",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            RenderMode::Shaded => "Surfaces in their materials' colours",
            RenderMode::ShadedEdges => {
                "Surfaces in colour with every edge drawn: openings and shafts read clearly"
            }
            RenderMode::HiddenLine => "White surfaces and their visible edges, like a drawing",
            RenderMode::Wireframe => {
                "Edges only, the hidden ones too: see shafts and what is inside walls and slabs"
            }
            RenderMode::Realtime => {
                "Sun and sky for the project's place and the hour, soft shadows and ambient occlusion"
            }
            RenderMode::RealtimeReflections => "Quick, with glass and metal reflecting the scene",
            RenderMode::Toon => {
                "Flat toon bands, outlines on every edge, darker corners and faint shadows (the OSAL preset)"
            }
            RenderMode::Clay => "Every surface white, with sun and occlusion: the massing model",
            RenderMode::LineWash => "Outlines over pale washes of each material, with two-tone shadows",
            RenderMode::Watercolour => "Washes that bleed and pool, on paper, over faint pencil",
            RenderMode::Sketch => "Pencil outlines and hatching by tone",
            RenderMode::PathTraced => {
                "Real light, bounced: refines pass by pass while the view stays still"
            }
        }
    }

    /// Is it rendered when the view stops, rather than drawn every frame?
    /// The renderer's mode for it if so.
    pub fn rendered(self) -> Option<creabim_render::job::Mode> {
        use creabim_render::job::Mode;
        use creabim_render::look::Look;
        Some(match self {
            RenderMode::Shaded
            | RenderMode::ShadedEdges
            | RenderMode::HiddenLine
            | RenderMode::Wireframe => return None,
            RenderMode::Realtime => Mode::Look(Look::Realtime { traced: false }),
            RenderMode::RealtimeReflections => Mode::Look(Look::Realtime { traced: true }),
            RenderMode::Toon => Mode::Look(Look::Toon),
            RenderMode::Clay => Mode::Look(Look::Clay),
            RenderMode::LineWash => Mode::Look(Look::LineWash),
            RenderMode::Watercolour => Mode::Look(Look::Watercolour),
            RenderMode::Sketch => Mode::Look(Look::Sketch),
            RenderMode::PathTraced => Mode::Path { samples: 256 },
        })
    }

    /// Are the model's edges drawn?
    pub fn edges(self) -> bool {
        matches!(
            self,
            RenderMode::ShadedEdges | RenderMode::HiddenLine | RenderMode::Wireframe
        )
    }
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Uniforms {
    view_proj: [[f32; 4]; 4],
    light: [f32; 4],
    eye: [f32; 4],
}

const COLOR_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;
const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
const SAMPLES: u32 = 4;

const SHADER: &str = r#"
struct U { view_proj: mat4x4<f32>, light: vec4<f32>, eye: vec4<f32> };
@group(0) @binding(0) var<uniform> u: U;

struct VIn {
    @location(0) pos: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) color: vec3<f32>,
    @location(3) surface: vec3<f32>,
};
struct VOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) normal: vec3<f32>,
    @location(1) color: vec3<f32>,
    @location(2) world: vec3<f32>,
    @location(3) surface: vec3<f32>,
};

@vertex fn vs_main(v: VIn) -> VOut {
    var o: VOut;
    o.clip = u.view_proj * vec4<f32>(v.pos, 1.0);
    o.normal = v.normal;
    o.color = v.color;
    o.world = v.pos;
    o.surface = v.surface;
    return o;
}

// A simple studio look: the sky-and-sun lighting the view always had for
// diffuse surfaces, plus a highlight and a reflection of a soft sky that
// grow sharper as the surface gets smoother, tinted by the colour for
// metals. Colours are given in sRGB and shaded in linear space. The
// result is encoded back to sRGB: the offscreen image reaches the screen
// through egui with its values as they are, so without this every lit
// surface showed much darker than its colour.
@fragment fn fs_shaded(i: VOut) -> @location(0) vec4<f32> {
    var n = normalize(i.normal);
    let v = normalize(u.eye.xyz - i.world);
    // two-sided: light the face that is seen
    if (dot(n, v) < 0.0) { n = -n; }
    let l = normalize(u.light.xyz);
    let rough = clamp(i.surface.x, 0.04, 1.0);
    let metal = clamp(i.surface.y, 0.0, 1.0);
    let base = pow(i.color, vec3<f32>(2.2));
    let diffuse = max(dot(n, l), 0.0);
    let sky = 0.5 + 0.5 * n.z;
    let lit = base * (1.0 - metal) * (0.30 + 0.25 * sky + 0.55 * diffuse);
    let f0 = mix(vec3<f32>(0.04), base, metal);
    let fres = pow(1.0 - max(dot(n, v), 0.0), 5.0);
    let f = f0 + (vec3<f32>(1.0) - f0) * fres * (1.0 - rough);
    let h = normalize(l + v);
    let a = rough * rough;
    let shine = clamp(2.0 / (a * a) - 2.0, 1.0, 2048.0);
    let highlight = f * pow(max(dot(n, h), 0.0), shine) * (shine + 2.0) / 8.0 * diffuse;
    let r = reflect(-v, n);
    let env = mix(vec3<f32>(0.30, 0.30, 0.32), vec3<f32>(0.95, 0.97, 1.0), 0.5 + 0.5 * r.z);
    let reflection = f * env * (1.0 - 0.6 * rough);
    let c = lit + min(highlight, vec3<f32>(4.0)) * (1.0 - 0.5 * rough) + reflection;
    return vec4<f32>(pow(max(c, vec3<f32>(0.0)), vec3<f32>(1.0 / 2.2)), clamp(i.surface.z, 0.05, 1.0));
}

@fragment fn fs_flat(i: VOut) -> @location(0) vec4<f32> {
    return vec4<f32>(pow(i.color, vec3<f32>(2.2)), 1.0);
}
"#;

struct Mesh {
    vertices: wgpu::Buffer,
    indices: Option<wgpu::Buffer>,
    count: u32,
}

struct Targets {
    size: [u32; 2],
    msaa: wgpu::TextureView,
    resolve: wgpu::TextureView,
    depth: wgpu::TextureView,
}

/// The portion of the shared face and edge vertex buffers owned by one scene item.
pub(super) type ItemSpan = (
    creabim_core::ElementId,
    std::ops::Range<u32>,
    std::ops::Range<u32>,
);

pub struct Viewport3d {
    shaded: wgpu::RenderPipeline,
    /// See-through surfaces, blended over the rest after it is drawn.
    glass: wgpu::RenderPipeline,
    lines: wgpu::RenderPipeline,
    overlay_lines: wgpu::RenderPipeline,
    /// See-through surfaces drawn only where something nearer hides them.
    behind: wgpu::RenderPipeline,
    /// The selection drawn again over itself, tinted: depth equal passes,
    /// so it lies exactly on the element (MU39: a click no longer
    /// rebuilds the whole model's buffers).
    highlight: wgpu::RenderPipeline,
    uniforms: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    triangles: Option<Mesh>,
    /// The shape that follows the pointer, apart from the rest.
    moving: Option<Mesh>,
    moving_glass: Option<Mesh>,
    moving_lines: Option<Mesh>,
    glass_mesh: Option<Mesh>,
    line_mesh: Option<Mesh>,
    overlay_mesh: Option<Mesh>,
    behind_mesh: Option<Mesh>,
    sel_mesh: Option<Mesh>,
    sel_lines: Option<Mesh>,
    sel_top: Option<Mesh>,
    targets: Option<Targets>,
    texture_id: Option<egui::TextureId>,
}

/// The 3D view's render target for a rectangle `w` × `h` points at `ppp`
/// pixels a point: never past `max`, the largest texture the graphics card
/// makes, its shape kept (the image is drawn stretched into the rectangle).
/// A window wider or taller than the card allows, or a frame laid out on a
/// screen not yet measured, asked for more, and wgpu stops the app there.
pub fn target_size(w: f32, h: f32, ppp: f32, max: u32) -> [u32; 2] {
    let (pw, ph) = ((w * ppp).max(1.0), (h * ppp).max(1.0));
    let k = (max as f32 / pw.max(ph)).min(1.0);
    [
        ((pw * k) as u32).clamp(1, max.max(1)),
        ((ph * k) as u32).clamp(1, max.max(1)),
    ]
}

impl Viewport3d {
    pub fn new(device: &wgpu::Device) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("creabim_shader"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("creabim_uniforms"),
            size: std::mem::size_of::<Uniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("creabim_bgl"),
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
            label: Some("creabim_bg"),
            layout: &bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniforms.as_entire_binding(),
            }],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("creabim_layout"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });
        let pipeline = |topology, fragment: &str, depth_compare, blend: bool| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(fragment),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vs_main"),
                    buffers: &[Some(wgpu::VertexBufferLayout {
                        array_stride: std::mem::size_of::<Vertex>() as u64,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 2 => Float32x3, 3 => Float32x3],
                    })],
                    compilation_options: Default::default(),
                },
                primitive: wgpu::PrimitiveState {
                    topology,
                    ..Default::default()
                },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH_FORMAT,
                    depth_write_enabled: Some(depth_compare != wgpu::CompareFunction::Always && !blend),
                    depth_compare: Some(depth_compare),
                    stencil: Default::default(),
                    // surfaces sit a hair behind their own edges, so edges
                    // drawn over them don't flicker
                    bias: if topology == wgpu::PrimitiveTopology::TriangleList {
                        wgpu::DepthBiasState {
                            constant: 2,
                            slope_scale: 1.5,
                            clamp: 0.0,
                        }
                    } else {
                        Default::default()
                    },
                }),
                multisample: wgpu::MultisampleState {
                    count: SAMPLES,
                    ..Default::default()
                },
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some(fragment),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: COLOR_FORMAT,
                        blend: blend.then_some(wgpu::BlendState::ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: Default::default(),
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        Self {
            shaded: pipeline(
                wgpu::PrimitiveTopology::TriangleList,
                "fs_shaded",
                wgpu::CompareFunction::Less,
                false,
            ),
            glass: pipeline(
                wgpu::PrimitiveTopology::TriangleList,
                "fs_shaded",
                wgpu::CompareFunction::Less,
                true,
            ),
            lines: pipeline(
                wgpu::PrimitiveTopology::LineList,
                "fs_flat",
                wgpu::CompareFunction::LessEqual,
                false,
            ),
            overlay_lines: pipeline(
                wgpu::PrimitiveTopology::LineList,
                "fs_flat",
                wgpu::CompareFunction::Always,
                false,
            ),
            behind: pipeline(
                wgpu::PrimitiveTopology::TriangleList,
                "fs_shaded",
                wgpu::CompareFunction::Greater,
                true,
            ),
            highlight: pipeline(
                wgpu::PrimitiveTopology::TriangleList,
                "fs_shaded",
                wgpu::CompareFunction::LessEqual,
                true,
            ),
            uniforms,
            bind_group,
            triangles: None,
            moving: None,
            moving_glass: None,
            moving_lines: None,
            glass_mesh: None,
            line_mesh: None,
            overlay_mesh: None,
            behind_mesh: None,
            sel_mesh: None,
            sel_lines: None,
            sel_top: None,
            targets: None,
            texture_id: None,
        }
    }

    /// Replace the geometry: shaded triangles (opaque ones, and see-through
    /// ones indexing the same vertices), depth-tested lines, and lines
    /// drawn on top of everything (2D drawings shown in 3D space).
    pub fn set_geometry(
        &mut self,
        device: &wgpu::Device,
        vertices: &[Vertex],
        indices: &[u32],
        see_through: &[u32],
        lines: &[Vertex],
        overlay: &[Vertex],
    ) {
        let buffer = |data: &[u8], usage| {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: None,
                contents: data,
                usage: usage | wgpu::BufferUsages::COPY_DST,
            })
        };
        // one vertex buffer for the opaque and the see-through triangles
        let shared = buffer(bytemuck::cast_slice(vertices), wgpu::BufferUsages::VERTEX);
        let tri_mesh = |indices: &[u32]| {
            (!indices.is_empty()).then(|| Mesh {
                vertices: shared.clone(),
                indices: Some(buffer(
                    bytemuck::cast_slice(indices),
                    wgpu::BufferUsages::INDEX,
                )),
                count: indices.len() as u32,
            })
        };
        self.triangles = tri_mesh(indices);
        self.glass_mesh = tri_mesh(see_through);
        let line_mesh = |v: &[Vertex]| {
            (!v.is_empty()).then(|| Mesh {
                vertices: buffer(bytemuck::cast_slice(v), wgpu::BufferUsages::VERTEX),
                indices: None,
                count: v.len() as u32,
            })
        };
        self.line_mesh = line_mesh(lines);
        self.overlay_mesh = line_mesh(overlay);
    }

    /// Degenerate only the removed primitives. The next full upload replaces
    /// these buffers as usual, including joins changed by the deletion.
    pub(super) fn clear_items(
        &self,
        rs: &egui_wgpu::RenderState,
        spans: &[ItemSpan],
        model: &creabim_core::Model,
    ) {
        let mut encoder = rs.device.create_command_encoder(&Default::default());
        let faces = self.triangles.as_ref().or(self.glass_mesh.as_ref());
        let stride = std::mem::size_of::<Vertex>() as u64;
        for (id, surface, edges) in spans {
            if model.get(*id).is_some() {
                continue;
            }
            for (mesh, range) in [(faces, surface), (self.line_mesh.as_ref(), edges)] {
                if let Some(mesh) = mesh.filter(|_| !range.is_empty()) {
                    encoder.clear_buffer(
                        &mesh.vertices,
                        stride * u64::from(range.start),
                        Some(stride * u64::from(range.end - range.start)),
                    );
                }
            }
        }
        rs.queue.submit([encoder.finish()]);
    }

    /// Replace the buffers of the shape that follows the pointer, kept
    /// apart from the rest so that a step of a move sends these only
    /// (MU86: sending the whole model's was 8 to 11 ms a step).
    pub fn set_moving(
        &mut self,
        device: &wgpu::Device,
        vertices: &[Vertex],
        indices: &[u32],
        see_through: &[u32],
        lines: &[Vertex],
    ) {
        let buffer = |data: &[u8], usage| {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: None,
                contents: data,
                usage,
            })
        };
        if vertices.is_empty() {
            self.moving = None;
            self.moving_glass = None;
        } else {
            let shared = buffer(bytemuck::cast_slice(vertices), wgpu::BufferUsages::VERTEX);
            let tri_mesh = |indices: &[u32]| {
                (!indices.is_empty()).then(|| Mesh {
                    vertices: shared.clone(),
                    indices: Some(buffer(
                        bytemuck::cast_slice(indices),
                        wgpu::BufferUsages::INDEX,
                    )),
                    count: indices.len() as u32,
                })
            };
            self.moving = tri_mesh(indices);
            self.moving_glass = tri_mesh(see_through);
        }
        self.moving_lines = (!lines.is_empty()).then(|| Mesh {
            vertices: buffer(bytemuck::cast_slice(lines), wgpu::BufferUsages::VERTEX),
            indices: None,
            count: lines.len() as u32,
        });
    }

    /// Replace the selection's highlight: its triangles (three vertices
    /// each) tinted, its edges (depth-tested) and what shows through
    /// everything (a selected cutter's outline). Small: the selection only.
    pub fn set_selection(
        &mut self,
        device: &wgpu::Device,
        triangles: &[Vertex],
        lines: &[Vertex],
        on_top: &[Vertex],
    ) {
        let mesh = |v: &[Vertex]| {
            (!v.is_empty()).then(|| Mesh {
                vertices: device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: None,
                    contents: bytemuck::cast_slice(v),
                    usage: wgpu::BufferUsages::VERTEX,
                }),
                indices: None,
                count: v.len() as u32,
            })
        };
        self.sel_mesh = mesh(triangles);
        self.sel_lines = mesh(lines);
        self.sel_top = mesh(on_top);
    }

    /// Replace the triangles (three vertices each) drawn see-through where
    /// what is in front hides them: elements inside walls and slabs.
    pub fn set_behind(&mut self, device: &wgpu::Device, vertices: &[Vertex]) {
        self.behind_mesh = (!vertices.is_empty()).then(|| Mesh {
            vertices: device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: None,
                contents: bytemuck::cast_slice(vertices),
                usage: wgpu::BufferUsages::VERTEX,
            }),
            indices: None,
            count: vertices.len() as u32,
        });
    }

    fn ensure_targets(&mut self, rs: &egui_wgpu::RenderState, size: [u32; 2]) {
        if self.targets.as_ref().is_some_and(|t| t.size == size) {
            return;
        }
        let device = &rs.device;
        let texture = |samples, format, usage| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: None,
                    size: wgpu::Extent3d {
                        width: size[0],
                        height: size[1],
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: samples,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage,
                    view_formats: &[],
                })
                .create_view(&Default::default())
        };
        let t = Targets {
            size,
            msaa: texture(
                SAMPLES,
                COLOR_FORMAT,
                wgpu::TextureUsages::RENDER_ATTACHMENT,
            ),
            resolve: texture(
                1,
                COLOR_FORMAT,
                wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            ),
            depth: texture(
                SAMPLES,
                DEPTH_FORMAT,
                wgpu::TextureUsages::RENDER_ATTACHMENT,
            ),
        };
        let mut renderer = rs.renderer.write();
        match self.texture_id {
            Some(id) => renderer.update_egui_texture_from_wgpu_texture(
                device,
                &t.resolve,
                wgpu::FilterMode::Linear,
                id,
            ),
            None => {
                self.texture_id = Some(renderer.register_native_texture(
                    device,
                    &t.resolve,
                    wgpu::FilterMode::Linear,
                ))
            }
        }
        self.targets = Some(t);
    }

    /// Render a frame and return the egui texture holding it.
    pub fn render(
        &mut self,
        rs: &egui_wgpu::RenderState,
        size: [u32; 2],
        view_proj: Mat4,
        eye: [f32; 3],
        background: [f64; 3],
    ) -> egui::TextureId {
        let size = [size[0].max(1), size[1].max(1)];
        self.ensure_targets(rs, size);
        let u = Uniforms {
            view_proj: view_proj.to_cols_array_2d(),
            light: [0.4, -0.6, 0.85, 0.0],
            eye: [eye[0], eye[1], eye[2], 1.0],
        };
        rs.queue
            .write_buffer(&self.uniforms, 0, bytemuck::bytes_of(&u));
        let t = self.targets.as_ref().expect("ensured above");
        let mut encoder = rs.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("creabim_3d"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &t.msaa,
                    resolve_target: Some(&t.resolve),
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: background[0],
                            g: background[1],
                            b: background[2],
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Discard,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &t.depth,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Discard,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_bind_group(0, &self.bind_group, &[]);
            for (pipeline, mesh) in [
                (&self.shaded, &self.triangles),
                (&self.shaded, &self.moving),
                (&self.highlight, &self.sel_mesh),
                (&self.glass, &self.glass_mesh),
                (&self.glass, &self.moving_glass),
                (&self.behind, &self.behind_mesh),
                (&self.lines, &self.line_mesh),
                (&self.lines, &self.moving_lines),
                (&self.lines, &self.sel_lines),
                (&self.overlay_lines, &self.overlay_mesh),
                (&self.overlay_lines, &self.sel_top),
            ] {
                let Some(m) = mesh else { continue };
                pass.set_pipeline(pipeline);
                pass.set_vertex_buffer(0, m.vertices.slice(..));
                match &m.indices {
                    Some(ib) => {
                        pass.set_index_buffer(ib.slice(..), wgpu::IndexFormat::Uint32);
                        pass.draw_indexed(0..m.count, 0, 0..1);
                    }
                    None => pass.draw(0..m.count, 0..1),
                }
            }
        }
        rs.queue.submit([encoder.finish()]);
        self.texture_id.expect("registered in ensure_targets")
    }
}

#[cfg(test)]
mod target_size_tests {
    use super::target_size;

    #[test]
    fn a_target_never_passes_the_cards_limit_and_keeps_its_shape() {
        // what the first frame asked for at 80 % before the start-up fix
        let [w, h] = target_size(5963.0, 12319.0, 1.0, 8192);
        assert!(w <= 8192 && h <= 8192, "{w} × {h}");
        assert_eq!(h, 8192);
        let shape = 5963.0 / 12319.0;
        assert!((w as f32 / h as f32 - shape).abs() < 0.001);
        // an ordinary view is left as it is
        assert_eq!(target_size(800.0, 600.0, 1.25, 8192), [1000, 750]);
        // nothing is ever zero across
        assert_eq!(target_size(0.0, 0.0, 1.0, 8192), [1, 1]);
    }
}
