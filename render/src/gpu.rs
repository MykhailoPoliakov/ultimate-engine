//! GPU pipelines and buffers.

use crate::{DEPTH_FORMAT, SAMPLES, TARGET_FORMAT};

pub const INSTANCE_SIZE: u64 = 96;

pub struct Pipelines {
    pub mesh: wgpu::RenderPipeline,
    pub shadow: wgpu::RenderPipeline,
    pub sky: wgpu::RenderPipeline,
    pub grid: wgpu::RenderPipeline,
    pub lines: wgpu::RenderPipeline,
    pub overlay: wgpu::RenderPipeline,
    pub xray: wgpu::RenderPipeline,
    pub globals_layout: wgpu::BindGroupLayout,
    pub shadow_layout: wgpu::BindGroupLayout,
}

struct Spec<'a> {
    label: &'a str,
    layout: &'a wgpu::PipelineLayout,
    vertex: &'a str,
    fragment: Option<&'a str>,
    buffers: &'a [wgpu::VertexBufferLayout<'a>],
    topology: wgpu::PrimitiveTopology,
    depth_write: bool,
    depth_compare: wgpu::CompareFunction,
    blend: bool,
    samples: u32,
    /// Fragment alpha sets how many samples a surface covers.
    coverage: bool,
    bias: wgpu::DepthBiasState,
}

fn build(device: &wgpu::Device, shader: &wgpu::ShaderModule, spec: Spec) -> wgpu::RenderPipeline {
    let target = [Some(wgpu::ColorTargetState {
        format: TARGET_FORMAT,
        blend: spec.blend.then_some(wgpu::BlendState::ALPHA_BLENDING),
        // Coverage must not leave the picture itself see through.
        write_mask: if spec.coverage {
            wgpu::ColorWrites::COLOR
        } else {
            wgpu::ColorWrites::ALL
        },
    })];
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(spec.label),
        layout: Some(spec.layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some(spec.vertex),
            compilation_options: Default::default(),
            buffers: spec.buffers,
        },
        fragment: spec.fragment.map(|entry| wgpu::FragmentState {
            module: shader,
            entry_point: Some(entry),
            compilation_options: Default::default(),
            targets: &target,
        }),
        // Nothing is culled so mirrored and single sided geometry stay visible.
        primitive: wgpu::PrimitiveState {
            topology: spec.topology,
            ..Default::default()
        },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: DEPTH_FORMAT,
            depth_write_enabled: spec.depth_write,
            depth_compare: spec.depth_compare,
            stencil: Default::default(),
            bias: spec.bias,
        }),
        multisample: wgpu::MultisampleState {
            count: spec.samples,
            alpha_to_coverage_enabled: spec.coverage,
            ..Default::default()
        },
        multiview: None,
        cache: None,
    })
}

impl Pipelines {
    pub fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::include_wgsl!("shaders/scene.wgsl"));
        let globals_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("globals"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let shadow_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("shadow"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Comparison),
                    count: None,
                },
            ],
        });
        let layout = |label, groups: &[&wgpu::BindGroupLayout]| {
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: groups,
                push_constant_ranges: &[],
            })
        };
        let plain = layout("plain", &[&globals_layout]);
        let lit = layout("lit", &[&globals_layout, &shadow_layout]);

        let vertex_attributes = wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3];
        let instance_attributes = wgpu::vertex_attr_array![
            2 => Float32x4, 3 => Float32x4, 4 => Float32x4, 5 => Float32x4,
            6 => Float32x4, 7 => Float32x4
        ];
        let mesh_buffers = [
            wgpu::VertexBufferLayout {
                array_stride: 24,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &vertex_attributes,
            },
            wgpu::VertexBufferLayout {
                array_stride: INSTANCE_SIZE,
                step_mode: wgpu::VertexStepMode::Instance,
                attributes: &instance_attributes,
            },
        ];
        let line_attributes = wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x4];
        let line_buffers = [wgpu::VertexBufferLayout {
            array_stride: 28,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &line_attributes,
        }];

        use wgpu::CompareFunction::{Always, Less, LessEqual};
        use wgpu::PrimitiveTopology::{LineList, TriangleList};
        let spec = |label, layout, vertex, fragment, buffers| Spec {
            label,
            layout,
            vertex,
            fragment,
            buffers,
            topology: TriangleList,
            depth_write: true,
            depth_compare: Less,
            blend: false,
            samples: SAMPLES,
            coverage: false,
            bias: Default::default(),
        };
        let mesh = build(
            device,
            &shader,
            Spec {
                // Glass lets the background through by covering fewer samples.
                coverage: true,
                ..spec("mesh", &lit, "vs_main", Some("fs_main"), &mesh_buffers)
            },
        );
        let shadow = build(
            device,
            &shader,
            Spec {
                samples: 1,
                bias: wgpu::DepthBiasState {
                    constant: 2,
                    slope_scale: 2.0,
                    clamp: 0.0,
                },
                ..spec("shadow", &plain, "vs_shadow", None, &mesh_buffers)
            },
        );
        let sky = build(
            device,
            &shader,
            Spec {
                depth_write: false,
                depth_compare: Always,
                ..spec("sky", &plain, "vs_sky", Some("fs_sky"), &[])
            },
        );
        let grid = build(
            device,
            &shader,
            Spec {
                depth_write: false,
                blend: true,
                ..spec("grid", &plain, "vs_grid", Some("fs_grid"), &[])
            },
        );
        let lines = build(
            device,
            &shader,
            Spec {
                topology: LineList,
                depth_write: false,
                depth_compare: LessEqual,
                blend: true,
                ..spec("lines", &plain, "vs_line", Some("fs_line"), &line_buffers)
            },
        );
        let overlay = build(
            device,
            &shader,
            Spec {
                depth_write: false,
                depth_compare: Always,
                blend: true,
                ..spec("overlay", &plain, "vs_line", Some("fs_line"), &line_buffers)
            },
        );
        let xray = build(
            device,
            &shader,
            Spec {
                topology: LineList,
                depth_write: false,
                depth_compare: Always,
                blend: true,
                ..spec("xray", &plain, "vs_line", Some("fs_line"), &line_buffers)
            },
        );
        Self {
            mesh,
            shadow,
            sky,
            grid,
            lines,
            overlay,
            xray,
            globals_layout,
            shadow_layout,
        }
    }
}

/// A buffer that is recreated only when its contents outgrow it.
pub struct GrowBuffer {
    buffer: Option<wgpu::Buffer>,
    usage: wgpu::BufferUsages,
    label: &'static str,
}

impl GrowBuffer {
    pub fn new(label: &'static str, usage: wgpu::BufferUsages) -> Self {
        Self {
            buffer: None,
            usage: usage | wgpu::BufferUsages::COPY_DST,
            label,
        }
    }

    pub fn write(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let needed = bytes.len() as u64;
        if self.buffer.as_ref().is_none_or(|b| b.size() < needed) {
            self.buffer = Some(device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(self.label),
                size: needed.next_power_of_two().max(1024),
                usage: self.usage,
                mapped_at_creation: false,
            }));
        }
        if let Some(buffer) = &self.buffer {
            queue.write_buffer(buffer, 0, bytes);
        }
    }

    pub fn get(&self) -> Option<&wgpu::Buffer> {
        self.buffer.as_ref()
    }
}
