//! Draws a scene into an offscreen texture that any front end can present.
//! The renderer is window agnostic; [`Headless`] adds a standalone GPU context.

mod camera;
mod gpu;
mod headless;
pub mod trace;

pub use camera::{OrbitCamera, View};
pub use headless::{Headless, Image, animated_png, hdr_file};
pub use trace::{PathTracer, Tonemap, TraceSettings};

use std::collections::{BTreeMap, HashMap};

use bytemuck::{Pod, Zeroable};
use glam::camera::rh;
use glam::{Mat4, Vec3};
use ultimate_engine_core::material::rgb;
use ultimate_engine_core::{
    Aabb, AssetId, LightKind, Material, MeshCache, NodeId, NodeKind, Scene, TriMesh, World,
};
use wgpu::util::DeviceExt;

use gpu::{GrowBuffer, Pipelines};

pub const TARGET_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;
const DISPLAY_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
const SAMPLES: u32 = 4;
const SHADOW_SIZE: u32 = 2048;
const MAX_TARGET_SIZE: u32 = 8192;
const MAX_POINT_LIGHTS: usize = 16;

/// Colours used by [`RenderMode::Ids`], with names a vision model can report.
pub const ID_COLORS: [(&str, u32); 12] = [
    ("red", 0xe6194b),
    ("green", 0x3cb44b),
    ("yellow", 0xffe119),
    ("blue", 0x4363d8),
    ("orange", 0xf58231),
    ("purple", 0x911eb4),
    ("cyan", 0x42d4f4),
    ("pink", 0xf032e6),
    ("lime", 0xbfef45),
    ("brown", 0x9a6324),
    ("white", 0xf0f0f0),
    ("navy", 0x000075),
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RenderMode {
    #[default]
    Shaded,
    Wireframe,
    Normals,
    /// Flat colour per top level object, see [`id_legend`].
    Ids,
}

impl RenderMode {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "shaded" => Some(Self::Shaded),
            "wire" | "wireframe" => Some(Self::Wireframe),
            "normals" => Some(Self::Normals),
            "ids" => Some(Self::Ids),
            _ => None,
        }
    }
}

/// Coloured vertex for editor overlays such as gizmos.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct OverlayVertex {
    pub position: [f32; 3],
    pub color: [f32; 4],
}

#[derive(Clone, Copy, Debug)]
pub struct RenderOptions<'a> {
    pub mode: RenderMode,
    pub grid: bool,
    pub shadows: bool,
    /// Icons for lights and cameras.
    pub helpers: bool,
    pub selection: &'a [NodeId],
    /// Triangles drawn on top of everything.
    pub overlay: &'a [OverlayVertex],
    /// Pairs of points drawn as lines through everything, for debugging.
    pub xray: &'a [OverlayVertex],
}

impl Default for RenderOptions<'_> {
    fn default() -> Self {
        Self {
            mode: RenderMode::Shaded,
            grid: true,
            shadows: true,
            helpers: false,
            selection: &[],
            overlay: &[],
            xray: &[],
        }
    }
}

fn root_of(scene: &Scene, id: NodeId) -> NodeId {
    scene.ancestors(id).last().map_or(id, |n| n.id)
}

fn id_color_index(scene: &Scene, roots: &[NodeId], id: NodeId) -> usize {
    let root = root_of(scene, id);
    roots.iter().position(|&r| r == root).unwrap_or(0) % ID_COLORS.len()
}

fn mesh_roots(scene: &Scene) -> Vec<NodeId> {
    scene
        .roots()
        .filter(|r| {
            scene.subtree(r.id).iter().any(|&id| {
                scene.is_visible(id) && scene.get(id).is_some_and(|n| n.asset().is_some())
            })
        })
        .map(|n| n.id)
        .collect()
}

/// Which colour each top level object gets in [`RenderMode::Ids`].
pub fn id_legend(scene: &Scene) -> Vec<(&'static str, NodeId)> {
    mesh_roots(scene)
        .into_iter()
        .enumerate()
        .map(|(i, id)| (ID_COLORS[i % ID_COLORS.len()].0, id))
        .collect()
}

fn linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn linear3(c: [f32; 3]) -> [f32; 3] {
    c.map(linear)
}

#[repr(C)]
#[derive(Clone, Copy, Default, Pod, Zeroable)]
struct PointLight {
    position_range: [f32; 4],
    color: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Default, Pod, Zeroable)]
struct Globals {
    view_proj: [f32; 16],
    inverse_view_proj: [f32; 16],
    light_view_proj: [f32; 16],
    eye: [f32; 4],
    sun_direction: [f32; 4],
    sun_color: [f32; 4],
    sky_top: [f32; 4],
    sky_horizon: [f32; 4],
    point_count: [u32; 4],
    points: [PointLight; MAX_POINT_LIGHTS],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Instance {
    model: [f32; 16],
    color: [f32; 4],
    params: [f32; 4],
}

struct GpuMesh {
    vertices: wgpu::Buffer,
    indices: wgpu::Buffer,
    index_count: u32,
}

impl GpuMesh {
    fn new(device: &wgpu::Device, mesh: &TriMesh) -> Self {
        let data: Vec<[f32; 6]> = mesh
            .positions
            .iter()
            .zip(&mesh.normals)
            .map(|(p, n)| [p.x, p.y, p.z, n.x, n.y, n.z])
            .collect();
        Self {
            vertices: device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("mesh vertices"),
                contents: bytemuck::cast_slice(&data),
                usage: wgpu::BufferUsages::VERTEX,
            }),
            indices: device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("mesh indices"),
                contents: bytemuck::cast_slice(&mesh.indices),
                usage: wgpu::BufferUsages::INDEX,
            }),
            index_count: mesh.indices.len() as u32,
        }
    }
}

struct Target {
    size: (u32, u32),
    color: wgpu::Texture,
    /// Rendering view: the GPU encodes linear colour to sRGB.
    color_view: wgpu::TextureView,
    /// The encoded bytes as they are, which is what UI toolkits expect.
    display_view: wgpu::TextureView,
    multisampled: wgpu::TextureView,
    depth: wgpu::TextureView,
}

fn texture(
    device: &wgpu::Device,
    (width, height): (u32, u32),
    format: wgpu::TextureFormat,
    samples: u32,
    usage: wgpu::TextureUsages,
) -> wgpu::Texture {
    // The colour target is stored unencoded and also viewed as sRGB.
    let views: &[wgpu::TextureFormat] = if format == DISPLAY_FORMAT {
        &[TARGET_FORMAT]
    } else {
        &[]
    };
    device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: samples,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage,
        view_formats: views,
    })
}

fn view_of(texture: &wgpu::Texture) -> wgpu::TextureView {
    texture.create_view(&wgpu::TextureViewDescriptor::default())
}

impl Target {
    fn new(device: &wgpu::Device, size: (u32, u32)) -> Self {
        use wgpu::TextureUsages as Usage;
        let color = texture(
            device,
            size,
            DISPLAY_FORMAT,
            1,
            Usage::RENDER_ATTACHMENT | Usage::TEXTURE_BINDING | Usage::COPY_SRC,
        );
        let color_view = color.create_view(&wgpu::TextureViewDescriptor {
            format: Some(TARGET_FORMAT),
            ..Default::default()
        });
        let multisampled = view_of(&texture(
            device,
            size,
            TARGET_FORMAT,
            SAMPLES,
            Usage::RENDER_ATTACHMENT,
        ));
        let depth = view_of(&texture(
            device,
            size,
            DEPTH_FORMAT,
            SAMPLES,
            Usage::RENDER_ATTACHMENT,
        ));
        Self {
            size,
            color_view,
            display_view: view_of(&color),
            color,
            multisampled,
            depth,
        }
    }
}

type MeshKey = (AssetId, u64, u8);

/// Everything gathered from the scene for one frame.
#[derive(Default)]
struct Frame {
    batches: BTreeMap<MeshKey, Vec<Instance>>,
    lines: Vec<OverlayVertex>,
    bounds: Option<Aabb>,
}

fn line(out: &mut Vec<OverlayVertex>, a: Vec3, b: Vec3, color: [f32; 4]) {
    for p in [a, b] {
        out.push(OverlayVertex {
            position: p.to_array(),
            color,
        });
    }
}

/// The twelve edges of a box, given in local space and placed by `matrix`.
fn box_lines(out: &mut Vec<OverlayVertex>, b: Aabb, matrix: Mat4, color: [f32; 4]) {
    let c = b.corners().map(|p| matrix.transform_point3(p));
    for (i, j) in [
        (0, 1),
        (2, 3),
        (4, 5),
        (6, 7),
        (0, 2),
        (1, 3),
        (4, 6),
        (5, 7),
        (0, 4),
        (1, 5),
        (2, 6),
        (3, 7),
    ] {
        line(out, c[i], c[j], color);
    }
}

fn helper_lines(out: &mut Vec<OverlayVertex>, kind: &NodeKind, matrix: Mat4) {
    let p = |x: f32, y: f32, z: f32| matrix.transform_point3(Vec3::new(x, y, z));
    match kind {
        NodeKind::Light(light) => {
            let color = [1.0, 0.75, 0.1, 1.0];
            for axis in [Vec3::X, Vec3::Y, Vec3::Z] {
                let d = axis * 0.25;
                line(out, p(-d.x, -d.y, -d.z), p(d.x, d.y, d.z), color);
            }
            for i in 0..16 {
                let [a, b] = [i, i + 1].map(|k| {
                    let t = k as f32 / 16.0 * std::f32::consts::TAU;
                    p(t.cos() * 0.18, 0.0, t.sin() * 0.18)
                });
                line(out, a, b, color);
            }
            // An arrow shows where the sun shines.
            if light.kind == LightKind::Sun {
                line(out, p(0.0, 0.0, 0.0), p(0.0, -1.2, 0.0), color);
                line(out, p(0.0, -1.2, 0.0), p(0.15, -0.95, 0.0), color);
                line(out, p(0.0, -1.2, 0.0), p(-0.15, -0.95, 0.0), color);
            }
        }
        NodeKind::Camera(_) => {
            let color = [0.8, 0.85, 1.0, 1.0];
            let corners = [
                p(-0.3, -0.2, -0.5),
                p(0.3, -0.2, -0.5),
                p(0.3, 0.2, -0.5),
                p(-0.3, 0.2, -0.5),
            ];
            for i in 0..4 {
                line(out, p(0.0, 0.0, 0.0), corners[i], color);
                line(out, corners[i], corners[(i + 1) % 4], color);
            }
        }
        _ => {}
    }
}

fn gather(
    world: &World,
    scene: &Scene,
    view: &View,
    options: &RenderOptions,
    cache: &mut MeshCache,
) -> Frame {
    let mut frame = Frame::default();
    let roots = mesh_roots(scene);
    let fallback = Material::preset("default").expect("built in preset");
    let half_fov = (view.fov.to_radians() * 0.5).tan().max(1e-3);
    for node in scene.nodes().filter(|n| scene.is_visible(n.id)) {
        let matrix = scene.world_matrix(node.id);
        if options.helpers {
            helper_lines(&mut frame.lines, &node.kind, matrix);
        }
        let Some(asset) = node.asset().and_then(|a| world.asset(a)) else {
            continue;
        };
        // Pick detail from how large the object appears.
        let coarse = cache.get(asset, 1);
        let bounds = coarse.bounds().transformed(matrix);
        let size = bounds.radius() / (bounds.center().distance(view.eye).max(1e-3) * half_fov);
        let lod = match size {
            s if s > 0.5 => 3,
            s if s > 0.12 => 2,
            s if s > 0.03 => 1,
            _ => 0,
        };
        let mesh = cache.get(asset, lod);
        frame.bounds = Some(frame.bounds.unwrap_or(Aabb::EMPTY).union(bounds));
        let material = node
            .material
            .and_then(|m| world.material(m))
            .unwrap_or(&fallback);
        let mut opacity = 1.0;
        let (color, params) = match options.mode {
            RenderMode::Ids => (
                linear3(rgb(ID_COLORS[id_color_index(scene, &roots, node.id)].1)),
                [0.0; 4],
            ),
            RenderMode::Wireframe => ([0.035, 0.04, 0.05], [0.0, 1.0, 0.0, 0.0]),
            _ => {
                if options.mode == RenderMode::Shaded {
                    opacity = 1.0 - 0.75 * material.transmission * (1.0 - material.metallic);
                }
                (
                    linear3(material.color),
                    [
                        material.metallic,
                        material.roughness,
                        material.emissive,
                        material.checker,
                    ],
                )
            }
        };
        frame
            .batches
            .entry(MeshCache::key(asset, lod))
            .or_default()
            .push(Instance {
                model: matrix.to_cols_array(),
                color: [color[0], color[1], color[2], opacity],
                params,
            });
        if options.mode == RenderMode::Wireframe {
            for [a, b] in &mesh.edges {
                // Nudged towards the eye so lines are not lost in the surface.
                let nudge = |p: Vec3| {
                    let q = matrix.transform_point3(p);
                    q + (view.eye - q) * 0.002
                };
                line(
                    &mut frame.lines,
                    nudge(*a),
                    nudge(*b),
                    [0.6, 0.75, 1.0, 1.0],
                );
            }
        }
    }

    let highlight = [1.0, 0.45, 0.05, 1.0];
    for &selected in options.selection {
        let meshes: Vec<NodeId> = scene
            .subtree(selected)
            .into_iter()
            .filter(|&id| scene.get(id).is_some_and(|n| n.asset().is_some()))
            .collect();
        match meshes.as_slice() {
            [only] => {
                if let Some(asset) = scene
                    .get(*only)
                    .and_then(|n| n.asset())
                    .and_then(|a| world.asset(a))
                {
                    let b = cache.get(asset, 1).bounds();
                    let pad = b.size() * 0.01 + Vec3::splat(0.005);
                    let b = Aabb::new(b.min - pad, b.max + pad);
                    box_lines(&mut frame.lines, b, scene.world_matrix(*only), highlight);
                }
            }
            [] => {
                if let Some(node) = scene.get(selected) {
                    helper_lines(&mut frame.lines, &node.kind, scene.world_matrix(selected));
                    let p = scene.world_position(selected);
                    let b = Aabb::new(p - Vec3::splat(0.25), p + Vec3::splat(0.25));
                    box_lines(&mut frame.lines, b, Mat4::IDENTITY, highlight);
                }
            }
            _ => {
                let b = ultimate_engine_core::query::node_bounds(world, scene, selected, cache);
                box_lines(&mut frame.lines, b, Mat4::IDENTITY, highlight);
            }
        }
    }
    frame
}

fn globals(
    scene: &Scene,
    view: &View,
    options: &RenderOptions,
    frame: &Frame,
    aspect: f32,
) -> Globals {
    let env = &scene.environment;
    let view_proj = view.view_projection(aspect);
    let mut sun_direction = Vec3::new(0.45, 0.8, 0.35).normalize();
    let mut sun_color = [2.6, 2.5, 2.35];
    let mut points = [PointLight::default(); MAX_POINT_LIGHTS];
    let mut count = 0;
    let mut found_sun = false;
    for node in scene.nodes().filter(|n| scene.is_visible(n.id)) {
        let NodeKind::Light(light) = node.kind else {
            continue;
        };
        let matrix = scene.world_matrix(node.id);
        let color = linear3(light.color).map(|c| c * light.intensity);
        match light.kind {
            LightKind::Sun if !found_sun => {
                found_sun = true;
                sun_direction = matrix.transform_vector3(Vec3::Y).normalize_or(Vec3::Y);
                sun_color = color;
            }
            LightKind::Point if count < MAX_POINT_LIGHTS => {
                let p = matrix.w_axis.truncate();
                points[count] = PointLight {
                    position_range: [p.x, p.y, p.z, light.range.max(0.1)],
                    color: [color[0], color[1], color[2], 0.0],
                };
                count += 1;
            }
            _ => {}
        }
    }

    let bounds = frame.bounds.unwrap_or(Aabb::new(-Vec3::ONE, Vec3::ONE));
    let center = bounds.center();
    let radius = bounds.radius().clamp(1.0, 150.0);
    let up = if sun_direction.y.abs() > 0.99 {
        Vec3::Z
    } else {
        Vec3::Y
    };
    let light_view = rh::view::look_at_mat4(center + sun_direction * radius * 2.0, center, up);
    let light_proj =
        rh::proj::directx::orthographic(-radius, radius, -radius, radius, 0.01, radius * 4.0);

    let mode = match options.mode {
        RenderMode::Normals => 1.0,
        RenderMode::Ids | RenderMode::Wireframe => 2.0,
        RenderMode::Shaded => 0.0,
    };
    let shadows = options.shadows && options.mode == RenderMode::Shaded;
    let top = linear3(env.sky_top);
    let horizon = linear3(env.sky_horizon);
    Globals {
        view_proj: view_proj.to_cols_array(),
        inverse_view_proj: view_proj.inverse().to_cols_array(),
        light_view_proj: (light_proj * light_view).to_cols_array(),
        eye: [view.eye.x, view.eye.y, view.eye.z, mode],
        sun_direction: [
            sun_direction.x,
            sun_direction.y,
            sun_direction.z,
            f32::from(u8::from(shadows)),
        ],
        sun_color: [sun_color[0], sun_color[1], sun_color[2], 0.0],
        sky_top: [top[0], top[1], top[2], 0.0],
        sky_horizon: [horizon[0], horizon[1], horizon[2], env.ambient],
        point_count: [count as u32, 0, 0, 0],
        points,
    }
}

pub struct Renderer {
    pipelines: Pipelines,
    globals: wgpu::Buffer,
    globals_group: wgpu::BindGroup,
    shadow_group: wgpu::BindGroup,
    shadow_map: wgpu::TextureView,
    meshes: HashMap<MeshKey, GpuMesh>,
    instances: GrowBuffer,
    lines: GrowBuffer,
    overlay: GrowBuffer,
    xray: GrowBuffer,
    target: Option<Target>,
    target_generation: u64,
}

impl Renderer {
    pub fn new(device: &wgpu::Device) -> Self {
        let pipelines = Pipelines::new(device);
        let globals = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("globals"),
            size: size_of::<Globals>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let globals_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("globals"),
            layout: &pipelines.globals_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: globals.as_entire_binding(),
            }],
        });
        let shadow_map = view_of(&texture(
            device,
            (SHADOW_SIZE, SHADOW_SIZE),
            DEPTH_FORMAT,
            1,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        ));
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("shadow"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            compare: Some(wgpu::CompareFunction::LessEqual),
            ..Default::default()
        });
        let shadow_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("shadow"),
            layout: &pipelines.shadow_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&shadow_map),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
            ],
        });
        Self {
            pipelines,
            globals,
            globals_group,
            shadow_group,
            shadow_map,
            meshes: HashMap::new(),
            instances: GrowBuffer::new("instances", wgpu::BufferUsages::VERTEX),
            lines: GrowBuffer::new("lines", wgpu::BufferUsages::VERTEX),
            overlay: GrowBuffer::new("overlay", wgpu::BufferUsages::VERTEX),
            xray: GrowBuffer::new("xray", wgpu::BufferUsages::VERTEX),
            target: None,
            target_generation: 0,
        }
    }

    /// The most recent frame as gamma encoded 8 bit colour, ready to present.
    pub fn target_view(&self) -> Option<&wgpu::TextureView> {
        self.target.as_ref().map(|t| &t.display_view)
    }

    pub fn target_texture(&self) -> Option<&wgpu::Texture> {
        self.target.as_ref().map(|t| &t.color)
    }

    /// Increments whenever the target texture is recreated, so presenters know
    /// to rebind it.
    pub fn target_generation(&self) -> u64 {
        self.target_generation
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        world: &World,
        scene: &Scene,
        view: &View,
        options: &RenderOptions,
        cache: &mut MeshCache,
        size: (u32, u32),
    ) {
        let size = (
            size.0.clamp(1, MAX_TARGET_SIZE),
            size.1.clamp(1, MAX_TARGET_SIZE),
        );
        if self.target.as_ref().is_none_or(|t| t.size != size) {
            self.target = Some(Target::new(device, size));
            self.target_generation += 1;
        }
        let aspect = size.0 as f32 / size.1 as f32;
        let frame = gather(world, scene, view, options, cache);
        let globals = globals(scene, view, options, &frame, aspect);
        queue.write_buffer(&self.globals, 0, bytemuck::bytes_of(&globals));

        // Upload meshes and forget the ones no longer drawn.
        self.meshes
            .retain(|key, _| world.asset(key.0).is_some_and(|a| a.revision() == key.1));
        let mut instances: Vec<Instance> = Vec::new();
        let mut draws: Vec<(MeshKey, std::ops::Range<u32>)> = Vec::new();
        for (key, batch) in &frame.batches {
            if !self.meshes.contains_key(key) {
                let Some(asset) = world.asset(key.0) else {
                    continue;
                };
                let mesh = cache.get(asset, key.2);
                if mesh.indices.is_empty() {
                    continue;
                }
                self.meshes.insert(*key, GpuMesh::new(device, &mesh));
            }
            let start = instances.len() as u32;
            instances.extend_from_slice(batch);
            draws.push((*key, start..instances.len() as u32));
        }
        self.instances
            .write(device, queue, bytemuck::cast_slice(&instances));
        self.lines
            .write(device, queue, bytemuck::cast_slice(&frame.lines));
        self.overlay
            .write(device, queue, bytemuck::cast_slice(options.overlay));
        self.xray
            .write(device, queue, bytemuck::cast_slice(options.xray));

        let target = self.target.as_ref().expect("target created above");
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("frame"),
        });
        let draw_meshes = |pass: &mut wgpu::RenderPass<'_>| {
            let Some(instance_buffer) = self.instances.get() else {
                return;
            };
            pass.set_vertex_buffer(1, instance_buffer.slice(..));
            for (key, range) in &draws {
                let mesh = &self.meshes[key];
                pass.set_vertex_buffer(0, mesh.vertices.slice(..));
                pass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(0..mesh.index_count, 0, range.clone());
            }
        };

        {
            // Also clears the map when shadows are off.
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("shadow"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.shadow_map,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            if globals.sun_direction[3] > 0.5 {
                pass.set_pipeline(&self.pipelines.shadow);
                pass.set_bind_group(0, &self.globals_group, &[]);
                draw_meshes(&mut pass);
            }
        }
        {
            let flat = linear3([0.11, 0.115, 0.13]);
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("main"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target.multisampled,
                    resolve_target: Some(&target.color_view),
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: f64::from(flat[0]),
                            g: f64::from(flat[1]),
                            b: f64::from(flat[2]),
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Discard,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &target.depth,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Discard,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_bind_group(0, &self.globals_group, &[]);
            pass.set_bind_group(1, &self.shadow_group, &[]);
            if options.mode == RenderMode::Shaded {
                pass.set_pipeline(&self.pipelines.sky);
                pass.draw(0..3, 0..1);
            }
            pass.set_pipeline(&self.pipelines.mesh);
            draw_meshes(&mut pass);
            if options.grid {
                pass.set_pipeline(&self.pipelines.grid);
                pass.draw(0..6, 0..1);
            }
            if let (Some(buffer), false) = (self.lines.get(), frame.lines.is_empty()) {
                pass.set_pipeline(&self.pipelines.lines);
                pass.set_vertex_buffer(0, buffer.slice(..));
                pass.draw(0..frame.lines.len() as u32, 0..1);
            }
            if let (Some(buffer), false) = (self.xray.get(), options.xray.is_empty()) {
                pass.set_pipeline(&self.pipelines.xray);
                pass.set_vertex_buffer(0, buffer.slice(..));
                pass.draw(0..options.xray.len() as u32, 0..1);
            }
            if let (Some(buffer), false) = (self.overlay.get(), options.overlay.is_empty()) {
                pass.set_pipeline(&self.pipelines.overlay);
                pass.set_vertex_buffer(0, buffer.slice(..));
                pass.draw(0..options.overlay.len() as u32, 0..1);
            }
        }
        queue.submit([encoder.finish()]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ultimate_engine_core::{Asset, Command, Geometry, Node, NodeKind, Transform};

    fn red_ball_world() -> World {
        let mut world = World::new("render");
        let scene = world.default_scene().unwrap();
        let asset = Asset::new("ball", Geometry::Sphere { radius: 1.0 });
        let material = Material::preset("red").unwrap();
        let mut node = Node::new(NodeId(1), "ball", NodeKind::Mesh { asset: asset.id });
        node.material = Some(material.id);
        node.transform = Transform::from_position(Vec3::Y);
        for command in [
            Command::PutAsset {
                asset: Box::new(asset),
            },
            Command::PutMaterial {
                material: Box::new(material),
            },
            Command::PutNode {
                scene,
                node: Box::new(node),
            },
        ] {
            world.apply(command).unwrap();
        }
        world
    }

    #[test]
    fn headless_capture_shows_the_object_in_every_mode() {
        let Ok(mut gpu) = Headless::new() else {
            eprintln!("skipping: no GPU available");
            return;
        };
        let world = red_ball_world();
        let scene = world.scene(world.default_scene().unwrap()).unwrap();
        let view = View::look_at(Vec3::new(0.0, 1.0, 5.0), Vec3::Y, 45.0);
        let options = RenderOptions::default();
        let image = gpu.capture(&world, scene, &view, &options, 96, 64).unwrap();
        let [r, g, b, _] = image.pixel(48, 32);
        assert!(r > 80 && r > g * 2 && r > b * 2, "centre was {r} {g} {b}");
        assert_eq!(&image.png().unwrap()[1..4], b"PNG");

        let ids = RenderOptions {
            mode: RenderMode::Ids,
            grid: false,
            ..options
        };
        let image = gpu.capture(&world, scene, &view, &ids, 96, 64).unwrap();
        let [r, g, _, _] = image.pixel(48, 32);
        assert!(r > 100 && g < 60);
        let [r, g, b, _] = image.pixel(2, 2);
        assert!(r < 60 && g < 60 && b < 60, "background was {r} {g} {b}");

        for mode in [RenderMode::Wireframe, RenderMode::Normals] {
            let options = RenderOptions {
                mode,
                selection: &[NodeId(1)],
                helpers: true,
                ..options
            };
            gpu.capture(&world, scene, &view, &options, 64, 64).unwrap();
        }
    }
}
