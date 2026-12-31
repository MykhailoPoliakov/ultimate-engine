//! Rendering without a window, for previews, exports and AI inspection.

use ultimate_engine_core::{MeshCache, Scene, World};

use crate::{PathTracer, RenderOptions, Renderer, TraceSettings, View};

/// Tightly packed 8 bit sRGB pixels.
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Image {
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * self.width + x) * 4) as usize;
        [
            self.rgba[i],
            self.rgba[i + 1],
            self.rgba[i + 2],
            self.rgba[i + 3],
        ]
    }

    pub fn png(&self) -> Result<Vec<u8>, String> {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, self.width, self.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
        let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
        writer
            .write_image_data(&self.rgba)
            .map_err(|e| e.to_string())?;
        writer.finish().map_err(|e| e.to_string())?;
        Ok(bytes)
    }
}

/// An animated PNG that loops forever, at `fps` frames a second.
pub fn animated_png(frames: &[Image], fps: u16) -> Result<Vec<u8>, String> {
    let first = frames.first().ok_or("no frames")?;
    let (width, height) = (first.width, first.height);
    if frames
        .iter()
        .any(|f| (f.width, f.height) != (width, height))
    {
        return Err("frames differ in size".into());
    }
    let count = u32::try_from(frames.len()).map_err(|_| "too many frames")?;
    let error = |e: png::EncodingError| e.to_string();
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
    encoder.set_animated(count, 0).map_err(error)?;
    encoder.set_frame_delay(1, fps.max(1)).map_err(error)?;
    let mut writer = encoder.write_header().map_err(error)?;
    for frame in frames {
        writer.write_image_data(&frame.rgba).map_err(error)?;
    }
    writer.finish().map_err(error)?;
    Ok(bytes)
}

/// A Radiance `.hdr` file keeping the full brightness range.
pub fn hdr_file(width: u32, height: u32, pixels: &[[f32; 3]]) -> Vec<u8> {
    let mut bytes =
        format!("#?RADIANCE\nFORMAT=32-bit_rle_rgbe\n\n-Y {height} +X {width}\n").into_bytes();
    for &[r, g, b] in pixels {
        let v = r.max(g).max(b);
        if v.is_nan() || v <= 1e-32 {
            bytes.extend_from_slice(&[0; 4]);
            continue;
        }
        // v = m * 2^e with m in [0.5, 1).
        let e = v.log2().floor() as i32 + 1;
        let scale = 256.0 / 2f32.powi(e);
        let channel = |c: f32| (c.max(0.0) * scale).min(255.0) as u8;
        bytes.extend_from_slice(&[
            channel(r),
            channel(g),
            channel(b),
            (e + 128).clamp(0, 255) as u8,
        ]);
    }
    bytes
}

/// An offscreen GPU context with its own renderer and mesh cache.
pub struct Headless {
    device: wgpu::Device,
    queue: wgpu::Queue,
    renderer: Renderer,
    cache: MeshCache,
    tracer: Option<PathTracer>,
}

impl Headless {
    pub fn new() -> Result<Self, String> {
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor::default());
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            ..Default::default()
        }))
        .map_err(|e| format!("no GPU adapter: {e}"))?;
        // Path tracing large scenes needs larger buffers than the defaults.
        let limits = adapter.limits();
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            required_limits: wgpu::Limits {
                max_storage_buffer_binding_size: limits.max_storage_buffer_binding_size,
                max_buffer_size: limits.max_buffer_size,
                ..wgpu::Limits::default()
            },
            ..Default::default()
        }))
        .map_err(|e| format!("cannot open GPU: {e}"))?;
        let renderer = Renderer::new(&device);
        Ok(Self {
            device,
            queue,
            renderer,
            cache: MeshCache::default(),
            tracer: None,
        })
    }

    pub fn capture(
        &mut self,
        world: &World,
        scene: &Scene,
        view: &View,
        options: &RenderOptions,
        width: u32,
        height: u32,
    ) -> Result<Image, String> {
        let (width, height) = (width.clamp(16, 4096), height.clamp(16, 4096));
        self.cache.prune(world);
        self.renderer.render(
            &self.device,
            &self.queue,
            world,
            scene,
            view,
            options,
            &mut self.cache,
            (width, height),
        );
        let texture = self
            .renderer
            .target_texture()
            .ok_or("nothing was rendered")?;
        self.read_texture(texture, width, height)
    }

    /// Path traces a picture. Several `moments` of one shutter time give motion
    /// blur; they share the samples. `progress` gets samples done and wanted,
    /// and returns false to cancel.
    #[allow(clippy::too_many_arguments)]
    pub fn trace(
        &mut self,
        world: &World,
        moments: &[(&Scene, View)],
        settings: &TraceSettings,
        width: u32,
        height: u32,
        samples: u32,
        mut progress: impl FnMut(u32, u32) -> bool,
    ) -> Result<Image, String> {
        let (width, height) = (width.clamp(16, 8192), height.clamp(16, 8192));
        let samples = samples.clamp(1, 1 << 20);
        let mut tracer = self
            .tracer
            .take()
            .unwrap_or_else(|| PathTracer::new(&self.device));
        let parts = (moments.len() as u32).clamp(1, samples);
        let result = self.accumulate(
            &mut tracer,
            world,
            moments,
            parts,
            settings,
            (width, height),
            samples,
            &mut progress,
        );
        if result.is_ok() {
            tracer.develop(&self.device, &self.queue, settings);
        }
        self.tracer = Some(tracer);
        result?;
        let texture = self
            .tracer
            .as_ref()
            .and_then(PathTracer::output_texture)
            .ok_or("nothing was rendered")?;
        self.read_texture(texture, width, height)
    }

    #[allow(clippy::too_many_arguments)]
    fn accumulate(
        &mut self,
        tracer: &mut PathTracer,
        world: &World,
        moments: &[(&Scene, View)],
        parts: u32,
        settings: &TraceSettings,
        size: (u32, u32),
        samples: u32,
        progress: &mut impl FnMut(u32, u32) -> bool,
    ) -> Result<(), String> {
        let mut done = 0;
        for part in 0..parts {
            // Spread the moments evenly over the shutter time.
            let index = (part as usize * moments.len()) / parts as usize;
            let (scene, view) = moments.get(index).ok_or("nothing to render")?;
            tracer.load(
                &self.device,
                &self.queue,
                world,
                scene,
                view,
                settings,
                &mut self.cache,
                size,
            )?;
            if part == 0 {
                tracer.reset(&self.device, &self.queue);
            }
            let share = (samples * (part + 1) / parts) - done;
            let step = share.div_ceil(20).max(1);
            let mut left = share;
            while left > 0 {
                let count = left.min(step);
                left -= count;
                tracer.sample(&self.device, &self.queue, count);
                self.device
                    .poll(wgpu::PollType::Wait)
                    .map_err(|e| e.to_string())?;
                done += count;
                if !progress(done, samples) {
                    return Err("render cancelled".into());
                }
            }
        }
        Ok(())
    }

    /// Linear radiance of the last path traced picture, row by row.
    pub fn traced_hdr(&self) -> Result<Vec<[f32; 3]>, String> {
        let tracer = self.tracer.as_ref().ok_or("nothing was path traced")?;
        let buffer = tracer.hdr_buffer().ok_or("nothing was path traced")?;
        let (w, h) = tracer.size().ok_or("nothing was path traced")?;
        let bytes = u64::from(w) * u64::from(h) * 16;
        let staging = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback"),
            size: bytes,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = self.device.create_command_encoder(&Default::default());
        encoder.copy_buffer_to_buffer(buffer, 0, &staging, 0, bytes);
        self.queue.submit([encoder.finish()]);
        let data = self.map(&staging)?;
        let floats: &[f32] = bytemuck::cast_slice(&data);
        Ok(floats
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| [c[0], c[1], c[2]])
            .collect())
    }

    fn map(&self, buffer: &wgpu::Buffer) -> Result<Vec<u8>, String> {
        let slice = buffer.slice(..);
        let (sender, receiver) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = sender.send(result);
        });
        self.device
            .poll(wgpu::PollType::Wait)
            .map_err(|e| e.to_string())?;
        receiver
            .recv()
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
        let data = slice.get_mapped_range().to_vec();
        buffer.unmap();
        Ok(data)
    }

    fn read_texture(
        &self,
        texture: &wgpu::Texture,
        width: u32,
        height: u32,
    ) -> Result<Image, String> {
        let row = width * 4;
        let padded = row.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback"),
            size: u64::from(padded) * u64::from(height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        self.queue.submit([encoder.finish()]);
        let rgba = self
            .map(&buffer)?
            .chunks(padded as usize)
            .flat_map(|line| line[..row as usize].to_vec())
            .collect();
        Ok(Image {
            width,
            height,
            rgba,
        })
    }
}
