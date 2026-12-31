//! Progressive path tracing in the viewport: the picture restarts when
//! anything in it changes and refines while nothing does.

use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui_wgpu::RenderState;
use eframe::{egui, wgpu};
use ultimate_engine_core::{AssetId, Material, MeshCache, Scene, World};
use ultimate_engine_render::{PathTracer, TraceSettings, View};

/// GPU time spent tracing per frame, so the editor stays responsive.
const FRAME_BUDGET: f32 = 0.03;
/// Half resolution is used until nothing has changed for this long.
const SETTLE: Duration = Duration::from_millis(250);
pub const TARGET_SAMPLES: u32 = 1024;

/// Everything that shows in the picture.
struct Picture {
    generation: u64,
    scene: Scene,
    materials: Vec<Material>,
    assets: Vec<(AssetId, u64)>,
    view: View,
    size: (u32, u32),
    settings: TraceSettings,
}

#[derive(Default)]
pub struct PathView {
    tracer: Option<PathTracer>,
    /// Some GPU drivers take many seconds to compile the path tracer.
    compiling: Option<Receiver<PathTracer>>,
    texture: Option<((u32, u32), egui::TextureId)>,
    shown: Option<Picture>,
    changed: Option<Instant>,
    batch: u32,
}

/// Why the GPU cannot path trace here, if it cannot.
fn unsupported(state: &RenderState) -> Option<&'static str> {
    let compute = state.adapter.get_downlevel_capabilities().flags;
    if !compute.contains(wgpu::DownlevelFlags::COMPUTE_SHADERS)
        || state.device.limits().max_storage_buffers_per_shader_stage < 8
    {
        return Some("this GPU driver cannot run the path tracer (try Vulkan or DirectX 12)");
    }
    None
}

impl PathView {
    pub fn samples(&self) -> u32 {
        self.tracer.as_ref().map_or(0, PathTracer::samples)
    }

    /// Builds the tracer on another thread, keeping the editor responsive.
    fn prepare(&mut self, ctx: &egui::Context, device: &wgpu::Device) -> Result<(), String> {
        match &self.compiling {
            None => {
                let (sender, receiver) = channel();
                let (ctx, device) = (ctx.clone(), device.clone());
                thread::spawn(move || {
                    let _ = sender.send(PathTracer::new(&device));
                    ctx.request_repaint();
                });
                self.compiling = Some(receiver);
            }
            Some(receiver) => match receiver.try_recv() {
                Ok(tracer) => self.tracer = Some(tracer),
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    return Err("the path tracer could not be built on this GPU".into());
                }
            },
        }
        Ok(())
    }

    /// Traces a little more and draws the picture into `rect`.
    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ui: &egui::Ui,
        state: &RenderState,
        rect: egui::Rect,
        generation: u64,
        world: &World,
        scene: &Scene,
        view: &View,
        settings: &TraceSettings,
        cache: &mut MeshCache,
    ) -> Result<(), String> {
        if let Some(reason) = unsupported(state) {
            return Err(reason.into());
        }
        let (device, queue) = (&state.device, &state.queue);
        if self.tracer.is_none() {
            self.prepare(ui.ctx(), device)?;
        }
        let Some(tracer) = &mut self.tracer else {
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "preparing the path tracer…",
                egui::FontId::proportional(14.0),
                egui::Color32::GRAY,
            );
            return Ok(());
        };

        let scale = ui.ctx().pixels_per_point();
        let full = (
            (rect.width() * scale).round().max(1.0),
            (rect.height() * scale).round().max(1.0),
        );
        let assets: Vec<(AssetId, u64)> = world.assets().map(|a| (a.id, a.revision())).collect();
        let edited = self.shown.as_ref().is_none_or(|p| {
            p.generation != generation
                || p.view != *view
                || p.settings != *settings
                || p.assets != assets
                || p.scene != *scene
                || !p.materials.iter().eq(world.materials())
        });
        if edited && self.shown.is_some() {
            self.changed = Some(Instant::now());
        }
        let moving = self.changed.is_some_and(|t| t.elapsed() < SETTLE);
        let pixels = f64::from(full.0) * f64::from(full.1);
        let limit = PathTracer::max_pixels(device) as f64;
        let factor = (limit / pixels).sqrt().min(if moving { 0.5 } else { 1.0 }) as f32;
        let size = (
            ((full.0 * factor) as u32).max(1),
            ((full.1 * factor) as u32).max(1),
        );

        if edited || self.shown.as_ref().is_some_and(|p| p.size != size) {
            tracer.load(device, queue, world, scene, view, settings, cache, size)?;
            tracer.reset(device, queue);
            self.shown = Some(Picture {
                generation,
                scene: scene.clone(),
                materials: world.materials().cloned().collect(),
                assets,
                view: *view,
                size,
                settings: *settings,
            });
        }

        if tracer.samples() < TARGET_SAMPLES {
            let count = self.batch.clamp(1, TARGET_SAMPLES - tracer.samples());
            let start = Instant::now();
            tracer.sample(device, queue, count);
            device
                .poll(wgpu::PollType::Wait)
                .map_err(|e| e.to_string())?;
            let per_sample = start.elapsed().as_secs_f32() / count as f32;
            self.batch = (FRAME_BUDGET / per_sample.max(1e-4)).clamp(1.0, 32.0) as u32;
            tracer.develop(device, queue, settings);
            ui.ctx().request_repaint();
        }

        if self.texture.is_none_or(|(s, _)| s != size)
            && let Some(output) = tracer.output_view()
        {
            let mut renderer = state.renderer.write();
            if let Some((_, old)) = self.texture.take() {
                renderer.free_texture(&old);
            }
            let id = renderer.register_native_texture(device, output, wgpu::FilterMode::Linear);
            self.texture = Some((size, id));
        }
        if let Some((_, id)) = self.texture {
            let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
            ui.painter().image(id, rect, uv, egui::Color32::WHITE);
        }
        Ok(())
    }
}
