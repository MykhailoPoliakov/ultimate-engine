//! Rendering functionality for Ultimate Engine.
//!
//! The renderer is window-agnostic: it reads a scene of a [`World3`] and draws it
//! into an offscreen texture that any front end can present.

mod camera;
mod mesh;

pub use camera::OrbitCamera;

use std::collections::{BTreeMap, HashMap};

use glam::{EulerRot, Mat4, Quat, Vec3};
use ultimate_engine_core::api::basic::{ObjectId, SceneId, Transform3, World3};
use wgpu::util::DeviceExt;

use mesh::{Vertex, flat_shaded_vertices};

pub const TARGET_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;
const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
const MAX_TARGET_SIZE: u32 = 8192;

struct Target {
    size: (u32, u32),
    color_view: wgpu::TextureView,
    depth_view: wgpu::TextureView,
}

impl Target {
    fn new(device: &wgpu::Device, (width, height): (u32, u32)) -> Self {
        let create = |label, format, usage| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d {
                        width,
                        height,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage,
                    view_formats: &[],
                })
                .create_view(&wgpu::TextureViewDescriptor::default())
        };
        Self {
            size: (width, height),
            color_view: create(
                "render color",
                TARGET_FORMAT,
                wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            ),
            depth_view: create(
                "render depth",
                DEPTH_FORMAT,
                wgpu::TextureUsages::RENDER_ATTACHMENT,
            ),
        }
    }
}

/// Draws a scene of a [`World3`] into an offscreen texture.
pub struct Renderer {
    pipeline: wgpu::RenderPipeline,
    camera_buf: wgpu::Buffer,
    camera_bind_group: wgpu::BindGroup,
    meshes: HashMap<ObjectId, GpuMesh>,
    target: Option<Target>,
    target_generation: u64,
}

/// GPU copy of an object's mesh plus the per-placement model matrices.
struct GpuMesh {
    revision: u64,
    vertex_buf: wgpu::Buffer,
    vertex_count: u32,
    instance_buf: wgpu::Buffer,
    instance_capacity: usize,
    instance_count: u32,
}

fn model_matrix(t: &Transform3) -> Mat4 {
    Mat4::from_scale_rotation_translation(
        Vec3::new(t.scale.x, t.scale.y, t.scale.z),
        Quat::from_euler(EulerRot::XYZ, t.rotation.x, t.rotation.y, t.rotation.z),
        Vec3::new(t.position.x, t.position.y, t.position.z),
    )
}

fn create_instance_buffer(device: &wgpu::Device, capacity: usize) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("instances"),
        size: (capacity * size_of::<[f32; 16]>()) as u64,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

impl Renderer {
    pub fn new(device: &wgpu::Device) -> Self {
        let camera_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("camera"),
            size: size_of::<[f32; 16]>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("camera layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let camera_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("camera bind group"),
            layout: &bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: camera_buf.as_entire_binding(),
            }],
        });

        let shader = device.create_shader_module(wgpu::include_wgsl!("mesh.wgsl"));
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("mesh pipeline layout"),
            bind_group_layouts: &[&bgl],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("mesh pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[
                    wgpu::VertexBufferLayout {
                        array_stride: size_of::<Vertex>() as u64,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3],
                    },
                    wgpu::VertexBufferLayout {
                        array_stride: size_of::<[f32; 16]>() as u64,
                        step_mode: wgpu::VertexStepMode::Instance,
                        attributes: &wgpu::vertex_attr_array![
                            2 => Float32x4, 3 => Float32x4, 4 => Float32x4, 5 => Float32x4
                        ],
                    },
                ],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(TARGET_FORMAT.into())],
            }),
            primitive: wgpu::PrimitiveState {
                cull_mode: Some(wgpu::Face::Back),
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: true,
                depth_compare: wgpu::CompareFunction::Less,
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });

        Self {
            pipeline,
            camera_buf,
            camera_bind_group,
            meshes: HashMap::new(),
            target: None,
            target_generation: 0,
        }
    }

    /// The texture holding the most recent frame, if one has been rendered.
    pub fn target_view(&self) -> Option<&wgpu::TextureView> {
        self.target.as_ref().map(|t| &t.color_view)
    }

    /// Increments whenever the target texture is recreated (e.g. on resize),
    /// so presenters know to rebind it.
    pub fn target_generation(&self) -> u64 {
        self.target_generation
    }

    /// Renders the placements of `scene` into the offscreen target, resizing the
    /// target to `size` pixels if needed. An unknown scene renders as empty.
    pub fn render(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        world: &World3,
        scene: SceneId,
        camera: &OrbitCamera,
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
        queue.write_buffer(
            &self.camera_buf,
            0,
            bytemuck::bytes_of(&camera.view_projection(aspect).to_cols_array()),
        );

        self.meshes.retain(|id, _| world.get_object(*id).is_some());
        let mut instances: BTreeMap<ObjectId, Vec<[f32; 16]>> = BTreeMap::new();
        if let Some(scene) = world.get_scene(scene) {
            for placement in scene.placements() {
                instances
                    .entry(placement.object())
                    .or_default()
                    .push(model_matrix(placement.transform()).to_cols_array());
            }
        }
        for (&id, matrices) in &instances {
            let Some(object) = world.get_object(id) else {
                continue;
            };
            let gpu = match self.meshes.get_mut(&id) {
                Some(gpu) if gpu.revision == object.revision() => gpu,
                _ => {
                    let vertices = flat_shaded_vertices(object.mesh());
                    let gpu = GpuMesh {
                        revision: object.revision(),
                        vertex_buf: device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                            label: Some("mesh vertices"),
                            contents: bytemuck::cast_slice(&vertices),
                            usage: wgpu::BufferUsages::VERTEX,
                        }),
                        vertex_count: vertices.len() as u32,
                        instance_buf: create_instance_buffer(device, 1),
                        instance_capacity: 1,
                        instance_count: 0,
                    };
                    self.meshes.insert(id, gpu);
                    self.meshes.get_mut(&id).expect("just inserted")
                }
            };
            if matrices.len() > gpu.instance_capacity {
                gpu.instance_capacity = matrices.len().next_power_of_two();
                gpu.instance_buf = create_instance_buffer(device, gpu.instance_capacity);
            }
            queue.write_buffer(&gpu.instance_buf, 0, bytemuck::cast_slice(matrices));
            gpu.instance_count = matrices.len() as u32;
        }

        let target = self.target.as_ref().expect("target created above");
        let mut encoder = device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("render") });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("main pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target.color_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.05,
                            g: 0.05,
                            b: 0.08,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &target.depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.camera_bind_group, &[]);
            for id in instances.keys() {
                let Some(gpu) = self.meshes.get(id) else {
                    continue;
                };
                pass.set_vertex_buffer(0, gpu.vertex_buf.slice(..));
                pass.set_vertex_buffer(1, gpu.instance_buf.slice(..));
                pass.draw(0..gpu.vertex_count, 0..gpu.instance_count);
            }
        }
        queue.submit([encoder.finish()]);
    }
}
