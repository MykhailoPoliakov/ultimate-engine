//! User interface functionality for Ultimate Engine.
//!
//! The UI is a client of the engine core: it owns an [`App`], asks the renderer
//! to draw the current world, and presents the result inside a viewport window.

use eframe::{egui, wgpu};
use ultimate_engine_core::api::App;
use ultimate_engine_core::api::basic::{Mesh3, SceneId, Transform3};
use ultimate_engine_render::{OrbitCamera, Renderer};

pub struct EditorApp {
    app: App,
    scene: SceneId,
    renderer: Renderer,
    camera: OrbitCamera,
    texture_id: Option<(u64, egui::TextureId)>,
}

impl EditorApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let render_state = cc
            .wgpu_render_state
            .as_ref()
            .expect("eframe must use the wgpu backend");
        let mut app = App::new();
        let world = app.world_mut();
        let cube = world
            .add_object("Cube", Mesh3::cube())
            .expect("fresh world has free object ids");
        let scene = world
            .add_scene("Main")
            .expect("fresh world has free scene ids");
        world
            .place_object(scene, cube, Transform3::identity())
            .expect("cube and scene were just created");
        Self {
            app,
            scene,
            renderer: Renderer::new(&render_state.device),
            camera: OrbitCamera::default(),
            texture_id: None,
        }
    }

    fn viewport(&mut self, ui: &mut egui::Ui, frame: &eframe::Frame) {
        let render_state = frame
            .wgpu_render_state()
            .expect("eframe must use the wgpu backend");
        let available = ui.available_size();
        let (rect, response) = ui.allocate_exact_size(available, egui::Sense::click_and_drag());

        if response.dragged_by(egui::PointerButton::Secondary) {
            const SENSITIVITY: f32 = 0.01;
            let delta = response.drag_delta();
            self.camera
                .orbit(-delta.x * SENSITIVITY, delta.y * SENSITIVITY);
        }
        if response.hovered() {
            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
            self.camera.zoom((-scroll * 0.002).exp());
        }

        let pixels_per_point = ui.ctx().pixels_per_point();
        let size = (
            (rect.width() * pixels_per_point) as u32,
            (rect.height() * pixels_per_point) as u32,
        );
        self.renderer.render(
            &render_state.device,
            &render_state.queue,
            self.app.world(),
            self.scene,
            &self.camera,
            size,
        );

        let generation = self.renderer.target_generation();
        if self.texture_id.is_none_or(|(g, _)| g != generation) {
            let view = self
                .renderer
                .target_view()
                .expect("rendered above");
            let mut renderer = render_state.renderer.write();
            if let Some((_, old)) = self.texture_id.take() {
                renderer.free_texture(&old);
            }
            let id = renderer.register_native_texture(
                &render_state.device,
                view,
                wgpu::FilterMode::Linear,
            );
            self.texture_id = Some((generation, id));
        }
        if let Some((_, id)) = self.texture_id {
            ui.painter().image(
                id,
                rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        }
    }
}

impl eframe::App for EditorApp {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| self.viewport(ui, frame));
    }
}

/// Opens the editor window and blocks until it is closed.
pub fn run() -> eframe::Result {
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        viewport: egui::ViewportBuilder::default().with_title("Ultimate Engine"),
        ..Default::default()
    };
    eframe::run_native(
        "Ultimate Engine",
        options,
        Box::new(|cc| Ok(Box::new(EditorApp::new(cc)))),
    )
}
