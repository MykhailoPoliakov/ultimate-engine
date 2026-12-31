//! A progressive path tracer: unbiased light transport on the GPU, with
//! denoising and tonemapping. Each call to [`PathTracer::sample`] refines the
//! same picture until [`PathTracer::reset`].

mod bvh;
mod lut;
mod scene;
#[cfg(test)]
mod tests;

use bytemuck::{Pod, Zeroable};
use glam::Vec3;
use ultimate_engine_core::{MeshCache, Ray, Scene, World, query};
use wgpu::util::DeviceExt;

use crate::View;
use scene::{BlasCache, linear3};

/// Bytes the largest per pixel buffer uses.
const PIXEL_BYTES: u64 = 32;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tonemap {
    /// Clip to the displayable range.
    Linear,
    /// The same curve as the real time viewport.
    #[default]
    Aces,
    /// Softer highlights that keep bright colours.
    Agx,
}

impl Tonemap {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "linear" | "none" => Some(Self::Linear),
            "aces" => Some(Self::Aces),
            "agx" => Some(Self::Agx),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TraceSettings {
    /// How many times light may bounce.
    pub bounces: u32,
    pub denoise: bool,
    /// In stops.
    pub exposure: f32,
    pub tonemap: Tonemap,
    /// Strength of the glow around bright parts.
    pub bloom: f32,
    /// Limits single paths to avoid fireflies; 0 keeps everything.
    pub clamp: f32,
    /// Physical light through glass instead of simple tinted shadows.
    /// Noisier, but focuses light into caustics.
    pub caustics: bool,
    pub seed: u32,
    /// Sample lights directly; off only to check the estimator.
    pub next_event: bool,
    /// A constant white-furnace style sky instead of the scene's.
    pub uniform_sky: Option<[f32; 3]>,
}

impl Default for TraceSettings {
    fn default() -> Self {
        Self {
            bounces: 8,
            denoise: true,
            exposure: 0.0,
            tonemap: Tonemap::Aces,
            bloom: 0.0,
            clamp: 20.0,
            caustics: false,
            seed: 0,
            next_event: true,
            uniform_sky: None,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Params {
    eye: [f32; 4],
    right: [f32; 4],
    up: [f32; 4],
    forward: [f32; 4],
    sky_top: [f32; 4],
    sky_horizon: [f32; 4],
    sun_direction: [f32; 4],
    sun_irradiance: [f32; 4],
    fog_min: [f32; 4],
    fog_max: [f32; 4],
    size: [u32; 4],
    counts: [u32; 4],
    misc: [f32; 4],
    lut: [[f32; 4]; 128],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Post {
    size: [u32; 4],
    settings: [f32; 4],
    blur: [i32; 4],
}

struct Image {
    size: (u32, u32),
    accum: wgpu::Buffer,
    aux: wgpu::Buffer,
    ping: wgpu::Buffer,
    pong: wgpu::Buffer,
    hdr: wgpu::Buffer,
    glow: [wgpu::Buffer; 2],
    output: wgpu::Texture,
    output_view: wgpu::TextureView,
}

struct Pipelines {
    trace: wgpu::ComputePipeline,
    prepare: wgpu::ComputePipeline,
    filter: wgpu::ComputePipeline,
    compose: wgpu::ComputePipeline,
    bright: wgpu::ComputePipeline,
    blur: wgpu::ComputePipeline,
    resolve: wgpu::ComputePipeline,
}

fn pipeline(
    device: &wgpu::Device,
    module: &wgpu::ShaderModule,
    entry: &str,
) -> wgpu::ComputePipeline {
    device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some(entry),
        layout: None,
        module,
        entry_point: Some(entry),
        compilation_options: Default::default(),
        cache: None,
    })
}

fn storage(device: &wgpu::Device, label: &str, size: u64) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: size.max(64),
        usage: wgpu::BufferUsages::STORAGE
            | wgpu::BufferUsages::COPY_DST
            | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    })
}

fn filled<T: Pod + Zeroable>(device: &wgpu::Device, label: &str, data: &[T]) -> wgpu::Buffer {
    let empty = [T::zeroed()];
    let data = if data.is_empty() { &empty[..] } else { data };
    device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some(label),
        contents: bytemuck::cast_slice(data),
        usage: wgpu::BufferUsages::STORAGE,
    })
}

fn buffer(b: &wgpu::Buffer) -> wgpu::BindingResource<'_> {
    b.as_entire_binding()
}

impl Image {
    fn new(device: &wgpu::Device, size: (u32, u32)) -> Self {
        let pixels = u64::from(size.0) * u64::from(size.1);
        let quarter = u64::from(size.0.div_ceil(4)) * u64::from(size.1.div_ceil(4));
        let output = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("traced"),
            size: wgpu::Extent3d {
                width: size.0,
                height: size.1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::STORAGE_BINDING
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        Self {
            size,
            accum: storage(device, "accum", pixels * 16),
            aux: storage(device, "aux", pixels * PIXEL_BYTES),
            ping: storage(device, "ping", pixels * 16),
            pong: storage(device, "pong", pixels * 16),
            hdr: storage(device, "hdr", pixels * 16),
            glow: [
                storage(device, "glow a", quarter * 16),
                storage(device, "glow b", quarter * 16),
            ],
            output_view: output.create_view(&Default::default()),
            output,
        }
    }
}

pub struct PathTracer {
    pipelines: Pipelines,
    lut: [[f32; 4]; 128],
    params: wgpu::Buffer,
    meshes: BlasCache,
    scene: Option<[wgpu::Buffer; 6]>,
    image: Option<Image>,
    group: Option<wgpu::BindGroup>,
    samples: u32,
}

impl PathTracer {
    pub fn new(device: &wgpu::Device) -> Self {
        let trace = device.create_shader_module(wgpu::include_wgsl!("trace.wgsl"));
        let post = device.create_shader_module(wgpu::include_wgsl!("post.wgsl"));
        Self {
            pipelines: Pipelines {
                trace: pipeline(device, &trace, "main"),
                prepare: pipeline(device, &post, "prepare"),
                filter: pipeline(device, &post, "filter_step"),
                compose: pipeline(device, &post, "compose"),
                bright: pipeline(device, &post, "bright"),
                blur: pipeline(device, &post, "blur"),
                resolve: pipeline(device, &post, "resolve"),
            },
            lut: lut::ggx_albedo(),
            params: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("trace params"),
                size: size_of::<Params>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            meshes: BlasCache::default(),
            scene: None,
            image: None,
            group: None,
            samples: 0,
        }
    }

    /// The largest picture this GPU can hold.
    pub fn max_pixels(device: &wgpu::Device) -> u64 {
        let limits = device.limits();
        u64::from(limits.max_storage_buffer_binding_size).min(limits.max_buffer_size) / PIXEL_BYTES
    }

    /// Samples per pixel accumulated so far.
    pub fn samples(&self) -> u32 {
        self.samples
    }

    pub fn size(&self) -> Option<(u32, u32)> {
        self.image.as_ref().map(|i| i.size)
    }

    /// Gamma encoded picture from the last [`PathTracer::develop`].
    pub fn output_texture(&self) -> Option<&wgpu::Texture> {
        self.image.as_ref().map(|i| &i.output)
    }

    pub fn output_view(&self) -> Option<&wgpu::TextureView> {
        self.image.as_ref().map(|i| &i.output_view)
    }

    /// Linear radiance from the last [`PathTracer::develop`], 4 floats a pixel.
    pub fn hdr_buffer(&self) -> Option<&wgpu::Buffer> {
        self.image.as_ref().map(|i| &i.hdr)
    }

    /// Uploads the scene and camera. Accumulated samples are kept, so a moving
    /// scene blurs; call [`PathTracer::reset`] to start a new picture. A new
    /// size always starts afresh.
    #[allow(clippy::too_many_arguments)]
    pub fn load(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        world: &World,
        scene: &Scene,
        view: &View,
        settings: &TraceSettings,
        cache: &mut MeshCache,
        size: (u32, u32),
    ) -> Result<(), String> {
        let size = (size.0.max(1), size.1.max(1));
        if u64::from(size.0) * u64::from(size.1) > Self::max_pixels(device) {
            return Err(format!("{}x{} is too large for this GPU", size.0, size.1));
        }
        cache.prune(world);
        let packed = self.meshes.pack(world, scene, cache)?;
        let limit = u64::from(device.limits().max_storage_buffer_binding_size);
        let largest = [
            size_of_val(packed.nodes.as_slice()),
            size_of_val(packed.triangles.as_slice()),
            size_of_val(packed.emitters.as_slice()),
        ];
        if largest.iter().any(|&s| s as u64 > limit) {
            return Err("the scene is too large for this GPU".into());
        }

        if self.image.as_ref().is_none_or(|i| i.size != size) {
            self.image = Some(Image::new(device, size));
            self.samples = 0;
        }
        let params = self.params(world, scene, view, settings, cache, &packed, size);
        queue.write_buffer(&self.params, 0, bytemuck::bytes_of(&params));
        let buffers = [
            filled(device, "bvh", &packed.nodes),
            filled(device, "triangles", &packed.triangles),
            filled(device, "instances", &packed.instances),
            filled(device, "materials", &packed.materials),
            filled(device, "lights", &packed.lights),
            filled(device, "emitters", &packed.emitters),
        ];
        let image = self.image.as_ref().expect("created above");
        let resources = [
            &self.params,
            &buffers[0],
            &buffers[1],
            &buffers[2],
            &buffers[3],
            &buffers[4],
            &buffers[5],
            &image.accum,
            &image.aux,
        ];
        let entries: Vec<wgpu::BindGroupEntry> = resources
            .iter()
            .enumerate()
            .map(|(i, buffer)| wgpu::BindGroupEntry {
                binding: i as u32,
                resource: buffer.as_entire_binding(),
            })
            .collect();
        self.group = Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("trace"),
            layout: &self.pipelines.trace.get_bind_group_layout(0),
            entries: &entries,
        }));
        self.scene = Some(buffers);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn params(
        &self,
        world: &World,
        scene: &Scene,
        view: &View,
        settings: &TraceSettings,
        cache: &mut MeshCache,
        packed: &scene::Packed,
        size: (u32, u32),
    ) -> Params {
        let env = &scene.environment;
        let forward = (view.target - view.eye).normalize_or(Vec3::NEG_Z);
        let right = forward.cross(view.up).normalize_or(Vec3::X);
        let up = right.cross(forward);
        let tan = (view.fov.clamp(1.0, 170.0).to_radians() * 0.5).tan();
        let aspect = size.0 as f32 / size.1 as f32;
        let mut focus = view.focus;
        if view.aperture > 0.0 && focus <= 0.0 {
            // Focus on whatever is in the middle of the picture.
            focus = query::raycast(world, scene, Ray::new(view.eye, forward), cache)
                .map_or_else(|| view.eye.distance(view.target), |h| h.distance);
        }
        let vec = |v: Vec3, w: f32| [v.x, v.y, v.z, w];
        let rgb = |c: [f32; 3], w: f32| [c[0], c[1], c[2], w];
        // The furnace sky lights everything evenly; a sun would spoil it.
        let sun = packed.sun.filter(|_| settings.uniform_sky.is_none());
        let bounds = if packed.bounds.is_empty() {
            (Vec3::splat(-1.0), Vec3::splat(1.0))
        } else {
            // Fog fills the scene and a margin around it.
            let margin = Vec3::splat(packed.bounds.radius() * 0.25 + 0.5);
            (packed.bounds.min - margin, packed.bounds.max + margin)
        };
        let flags = u32::from(settings.caustics)
            | u32::from(settings.next_event) << 1
            | u32::from(settings.uniform_sky.is_some()) << 2;
        let horizon = settings
            .uniform_sky
            .unwrap_or_else(|| linear3(env.sky_horizon));
        Params {
            eye: vec(view.eye, view.aperture.max(0.0)),
            right: vec(right, focus),
            up: vec(up, tan),
            forward: vec(forward, aspect),
            sky_top: rgb(linear3(env.sky_top), env.ambient.max(0.0) / 0.55),
            sky_horizon: rgb(horizon, 1.0),
            sun_direction: sun.map_or([0.0, 1.0, 0.0, 1.0], |s| vec(s.direction, s.cos_angle)),
            sun_irradiance: sun.map_or([0.0; 4], |s| rgb(s.irradiance, 1.0)),
            fog_min: vec(bounds.0, env.fog.max(0.0)),
            fog_max: vec(bounds.1, 0.35),
            // The last one is the number of light kinds; see `direct`.
            size: [size.0, size.1, settings.seed, 3],
            counts: [
                packed.lights.len() as u32,
                packed.emitters.len() as u32,
                packed.instances.len() as u32,
                settings.bounces.min(32),
            ],
            misc: [settings.clamp, packed.emitter_weight, flags as f32, 0.0],
            lut: self.lut,
        }
    }

    /// Forgets every sample.
    pub fn reset(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        self.samples = 0;
        if let Some(image) = &self.image {
            let mut encoder = device.create_command_encoder(&Default::default());
            encoder.clear_buffer(&image.accum, 0, None);
            encoder.clear_buffer(&image.aux, 0, None);
            queue.submit([encoder.finish()]);
        }
    }

    /// Queues `count` more samples per pixel. Large counts are split so the
    /// system stays responsive.
    pub fn sample(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, count: u32) {
        let (Some(image), Some(group)) = (&self.image, &self.group) else {
            return;
        };
        let (width, height) = image.size;
        let per_submit = (2_000_000 / (u64::from(width) * u64::from(height))).clamp(1, 64) as u32;
        let mut left = count;
        while left > 0 {
            let batch = left.min(per_submit);
            left -= batch;
            let mut encoder = device.create_command_encoder(&Default::default());
            {
                let mut pass = encoder.begin_compute_pass(&Default::default());
                pass.set_pipeline(&self.pipelines.trace);
                pass.set_bind_group(0, group, &[]);
                for _ in 0..batch {
                    pass.dispatch_workgroups(width.div_ceil(8), height.div_ceil(8), 1);
                }
            }
            queue.submit([encoder.finish()]);
            if left > 0 {
                // Waiting keeps the queue short, so the GPU is never stalled.
                let _ = device.poll(wgpu::PollType::Wait);
            }
        }
        self.samples += count;
    }

    /// Denoises and tonemaps the samples into the output picture.
    pub fn develop(&self, device: &wgpu::Device, queue: &wgpu::Queue, settings: &TraceSettings) {
        let Some(image) = &self.image else { return };
        let (width, height) = image.size;
        let quarter = (width.div_ceil(4), height.div_ceil(4));
        let tonemap = match settings.tonemap {
            Tonemap::Linear => 0.0,
            Tonemap::Aces => 1.0,
            Tonemap::Agx => 2.0,
        };
        let uniform = |step: u32, blur: [i32; 2]| {
            let post = Post {
                size: [width, height, step, u32::from(settings.denoise)],
                settings: [settings.exposure, tonemap, settings.bloom.max(0.0), 0.0],
                blur: [blur[0], blur[1], quarter.0 as i32, quarter.1 as i32],
            };
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("post"),
                contents: bytemuck::bytes_of(&post),
                usage: wgpu::BufferUsages::UNIFORM,
            })
        };
        let group = |pipeline: &wgpu::ComputePipeline, bound: &[(u32, wgpu::BindingResource)]| {
            let entries: Vec<wgpu::BindGroupEntry> = bound
                .iter()
                .map(|(binding, resource)| wgpu::BindGroupEntry {
                    binding: *binding,
                    resource: resource.clone(),
                })
                .collect();
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("post"),
                layout: &pipeline.get_bind_group_layout(0),
                entries: &entries,
            })
        };
        let mut encoder = device.create_command_encoder(&Default::default());
        let mut run =
            |pipeline: &wgpu::ComputePipeline, bind: wgpu::BindGroup, size: (u32, u32)| {
                let mut pass = encoder.begin_compute_pass(&Default::default());
                pass.set_pipeline(pipeline);
                pass.set_bind_group(0, &bind, &[]);
                pass.dispatch_workgroups(size.0.div_ceil(8), size.1.div_ceil(8), 1);
            };
        let p = &self.pipelines;
        let full = image.size;

        let mut denoised = &image.ping;
        if settings.denoise {
            let params = uniform(0, [0, 0]);
            let bind = group(
                &p.prepare,
                &[
                    (0, buffer(&params)),
                    (1, buffer(&image.accum)),
                    (2, buffer(&image.aux)),
                    (4, buffer(&image.ping)),
                ],
            );
            run(&p.prepare, bind, full);
            let mut other = &image.pong;
            for level in 0..5 {
                let params = uniform(1 << level, [0, 0]);
                let bind = group(
                    &p.filter,
                    &[
                        (0, buffer(&params)),
                        (1, buffer(&image.accum)),
                        (2, buffer(&image.aux)),
                        (3, buffer(denoised)),
                        (4, buffer(other)),
                    ],
                );
                run(&p.filter, bind, full);
                std::mem::swap(&mut denoised, &mut other);
            }
        }
        let params = uniform(0, [0, 0]);
        let bind = group(
            &p.compose,
            &[
                (0, buffer(&params)),
                (1, buffer(&image.accum)),
                (2, buffer(&image.aux)),
                (3, buffer(denoised)),
                (4, buffer(&image.hdr)),
            ],
        );
        run(&p.compose, bind, full);
        if settings.bloom > 0.0 {
            let bind = group(
                &p.bright,
                &[
                    (0, buffer(&params)),
                    (3, buffer(&image.hdr)),
                    (4, buffer(&image.glow[0])),
                ],
            );
            run(&p.bright, bind, quarter);
            for (direction, from, to) in [([1, 0], 0, 1), ([0, 1], 1, 0)] {
                let params = uniform(0, direction);
                let bind = group(
                    &p.blur,
                    &[
                        (0, buffer(&params)),
                        (3, buffer(&image.glow[from])),
                        (4, buffer(&image.glow[to])),
                    ],
                );
                run(&p.blur, bind, quarter);
            }
        }
        let bind = group(
            &p.resolve,
            &[
                (0, buffer(&params)),
                (3, buffer(&image.hdr)),
                (5, buffer(&image.glow[0])),
                (6, wgpu::BindingResource::TextureView(&image.output_view)),
            ],
        );
        run(&p.resolve, bind, full);
        queue.submit([encoder.finish()]);
    }
}
