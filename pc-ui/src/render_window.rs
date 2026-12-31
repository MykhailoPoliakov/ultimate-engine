//! The Render window (F12): a final path traced picture, traced on a
//! background thread with its own GPU device so the editor stays responsive.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::Instant;

use eframe::egui;
use ultimate_engine_render::{Headless, Image, Tonemap, TraceSettings, View, hdr_file};

use crate::editor::Editor;
use crate::viewport::Viewport;

const SIZES: [(&str, u32, u32); 5] = [
    ("720p · 1280×720", 1280, 720),
    ("1080p · 1920×1080", 1920, 1080),
    ("1440p · 2560×1440", 2560, 1440),
    ("4K · 3840×2160", 3840, 2160),
    ("Square · 1080×1080", 1080, 1080),
];

enum Message {
    Progress(u32, u32),
    Finished(Result<(Image, Vec<[f32; 3]>), String>),
}

struct Job {
    receiver: Receiver<Message>,
    cancel: Arc<AtomicBool>,
    done: u32,
    total: u32,
    started: Instant,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

struct Finished {
    image: Image,
    hdr: Vec<[f32; 3]>,
    texture: egui::TextureHandle,
    seconds: f32,
}

pub struct RenderWindow {
    pub open: bool,
    size: usize,
    samples: u32,
    settings: TraceSettings,
    through_camera: bool,
    job: Option<Job>,
    finished: Option<Finished>,
    error: Option<String>,
}

impl Default for RenderWindow {
    fn default() -> Self {
        Self {
            open: false,
            size: 1,
            samples: 128,
            settings: TraceSettings::default(),
            through_camera: true,
            job: None,
            finished: None,
            error: None,
        }
    }
}

fn save(finished: &Finished, path: &Path) -> Result<(), String> {
    let bytes = if path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("hdr"))
    {
        hdr_file(finished.image.width, finished.image.height, &finished.hdr)
    } else {
        finished.image.png()?
    };
    std::fs::write(path, bytes).map_err(|e| format!("{}: {e}", path.display()))
}

impl RenderWindow {
    fn start(&mut self, ctx: &egui::Context, editor: &Editor, viewport: &Viewport) {
        let scene = editor.view_scene().into_owned();
        let view = self
            .through_camera
            .then(|| View::scene_camera(&scene))
            .flatten()
            .unwrap_or_else(|| viewport.camera.view());
        let world = editor.world().clone();
        let (_, width, height) = SIZES[self.size];
        let (settings, samples) = (self.settings, self.samples);
        let (sender, receiver) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let (stop, ctx) = (cancel.clone(), ctx.clone());
        thread::spawn(move || {
            let result = Headless::new().and_then(|mut gpu| {
                let image = gpu.trace(
                    &world,
                    &[(&scene, view)],
                    &settings,
                    width,
                    height,
                    samples,
                    |done, total| {
                        let _ = sender.send(Message::Progress(done, total));
                        ctx.request_repaint();
                        !stop.load(Ordering::Relaxed)
                    },
                )?;
                Ok((image, gpu.traced_hdr()?))
            });
            let _ = sender.send(Message::Finished(result));
            ctx.request_repaint();
        });
        self.error = None;
        self.job = Some(Job {
            receiver,
            cancel,
            done: 0,
            total: samples,
            started: Instant::now(),
        });
    }

    fn poll(&mut self, ctx: &egui::Context) {
        let Some(job) = &mut self.job else { return };
        let mut finished = None;
        while let Ok(message) = job.receiver.try_recv() {
            match message {
                Message::Progress(done, total) => (job.done, job.total) = (done, total),
                Message::Finished(result) => finished = Some(result),
            }
        }
        let Some(result) = finished else { return };
        let seconds = job.started.elapsed().as_secs_f32();
        self.job = None;
        match result {
            Ok((image, hdr)) => {
                let pixels = egui::ColorImage::from_rgba_unmultiplied(
                    [image.width as usize, image.height as usize],
                    &image.rgba,
                );
                let texture = ctx.load_texture("render", pixels, egui::TextureOptions::LINEAR);
                self.finished = Some(Finished {
                    image,
                    hdr,
                    texture,
                    seconds,
                });
            }
            Err(error) => self.error = Some(error),
        }
    }

    pub fn show(&mut self, ctx: &egui::Context, editor: &mut Editor, viewport: &Viewport) {
        self.poll(ctx);
        if !self.open {
            self.job = None;
            return;
        }
        let mut open = true;
        egui::Window::new("Render")
            .open(&mut open)
            .collapsible(false)
            .default_width(660.0)
            .show(ctx, |ui| self.contents(ui, editor, viewport));
        self.open = open;
    }

    fn contents(&mut self, ui: &mut egui::Ui, editor: &mut Editor, viewport: &Viewport) {
        let busy = self.job.is_some();
        ui.add_enabled_ui(!busy, |ui| {
            egui::Grid::new("render settings")
                .num_columns(2)
                .show(ui, |ui| {
                    ui.label("Size");
                    egui::ComboBox::from_id_salt("render size")
                        .selected_text(SIZES[self.size].0)
                        .show_ui(ui, |ui| {
                            for (i, (name, _, _)) in SIZES.iter().enumerate() {
                                ui.selectable_value(&mut self.size, i, *name);
                            }
                        });
                    ui.end_row();
                    ui.label("Samples");
                    ui.add(egui::Slider::new(&mut self.samples, 8..=4096).logarithmic(true));
                    ui.end_row();
                    ui.label("Exposure");
                    ui.add(
                        egui::Slider::new(&mut self.settings.exposure, -4.0..=4.0).suffix(" EV"),
                    );
                    ui.end_row();
                    ui.label("Tone");
                    ui.horizontal(|ui| {
                        for (tonemap, name) in [
                            (Tonemap::Aces, "ACES"),
                            (Tonemap::Agx, "AgX"),
                            (Tonemap::Linear, "Linear"),
                        ] {
                            ui.selectable_value(&mut self.settings.tonemap, tonemap, name);
                        }
                    });
                    ui.end_row();
                    ui.label("Bloom");
                    ui.add(egui::Slider::new(&mut self.settings.bloom, 0.0..=1.0));
                    ui.end_row();
                    ui.label("Quality");
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut self.settings.denoise, "Denoise");
                        ui.checkbox(&mut self.settings.caustics, "Caustics")
                            .on_hover_text("light focused through glass; needs many more samples");
                    });
                    ui.end_row();
                    ui.label("Camera");
                    let has_camera = View::scene_camera(&editor.view_scene()).is_some();
                    ui.add_enabled(
                        has_camera,
                        egui::Checkbox::new(&mut self.through_camera, "scene camera"),
                    )
                    .on_disabled_hover_text("the scene has no camera; the viewport's view is used");
                    ui.end_row();
                });
        });
        ui.separator();
        match &self.job {
            Some(job) => {
                let part = job.done as f32 / job.total.max(1) as f32;
                let text = format!(
                    "{}/{} samples · {:.0}s",
                    job.done,
                    job.total,
                    job.started.elapsed().as_secs_f32()
                );
                ui.add(egui::ProgressBar::new(part).text(text));
                if ui.button("Cancel").clicked() {
                    self.job = None;
                }
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(250));
            }
            None => {
                ui.horizontal(|ui| {
                    if ui.button(egui::RichText::new("Render").strong()).clicked() {
                        self.start(ui.ctx(), editor, viewport);
                    }
                    if let Some(finished) = &self.finished {
                        if ui.button("Save…").clicked()
                            && let Some(path) = rfd::FileDialog::new()
                                .set_file_name(format!("{}.png", editor.scene().name))
                                .add_filter("PNG", &["png"])
                                .add_filter("Radiance HDR", &["hdr"])
                                .save_file()
                        {
                            match save(finished, &path) {
                                Ok(()) => editor.info(format!("saved {}", path.display())),
                                Err(error) => editor.error(error),
                            }
                        }
                        ui.weak(format!(
                            "{}×{} in {:.1}s",
                            finished.image.width, finished.image.height, finished.seconds
                        ));
                    }
                });
            }
        }
        if let Some(error) = &self.error {
            ui.colored_label(egui::Color32::LIGHT_RED, error);
        }
        if let Some(finished) = &self.finished {
            let size = finished.texture.size_vec2();
            let width = ui.available_width().min(960.0);
            ui.image(egui::load::SizedTexture::new(
                finished.texture.id(),
                size * (width / size.x),
            ));
        }
    }
}
