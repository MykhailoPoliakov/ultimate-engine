//! User interface functionality for Ultimate Engine.
//!
//! The UI is a client of the engine core: it owns an engine app, asks the renderer
//! to draw the current world, and presents the result inside a viewport window.

use eframe::{egui, wgpu};
mod editor_state;

use editor_state::EditorState;
use ultimate_engine_core::api::basic::Vector3;
use ultimate_engine_render::{OrbitCamera, Renderer};

pub struct EditorApp {
    editor: EditorState,
    renderer: Renderer,
    camera: OrbitCamera,
    texture_id: Option<(u64, egui::TextureId)>,
    error: Option<String>,
}

impl EditorApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let render_state = cc
            .wgpu_render_state
            .as_ref()
            .expect("eframe must use the wgpu backend");
        Self {
            editor: EditorState::new().expect("create initial world"),
            renderer: Renderer::new(&render_state.device),
            camera: OrbitCamera::default(),
            texture_id: None,
            error: None,
        }
    }

    fn hierarchy(&mut self, ui: &mut egui::Ui) {
        ui.heading("Scene");
        if ui.button("Add cube").clicked() {
            match self.editor.add_cube() {
                Ok(()) => self.error = None,
                Err(error) => self.error = Some(error.to_string()),
            }
        }
        if let Some(error) = &self.error {
            ui.colored_label(egui::Color32::LIGHT_RED, error);
        }
        ui.separator();
        let world = self.editor.app.world();
        let scene = world
            .get_scene(self.editor.scene)
            .expect("editor scene exists");
        ui.label(scene.name());
        egui::ScrollArea::vertical().show(ui, |ui| {
            for placement in scene.placements() {
                let object = world
                    .get_object(placement.object())
                    .expect("placement object exists");
                let label = format!("{} ({})", object.name(), placement.id().get());
                if ui
                    .selectable_label(self.editor.selected == Some(placement.id()), label)
                    .clicked()
                {
                    self.editor.selected = Some(placement.id());
                }
            }
        });
    }

    fn inspector(&mut self, ui: &mut egui::Ui) {
        ui.heading("Inspector");
        let Some(id) = self.editor.selected else {
            ui.label("Select an object in the scene.");
            return;
        };
        let world = self.editor.app.world_mut();
        let scene = world
            .get_scene_mut(self.editor.scene)
            .expect("editor scene exists");
        let Some(placement) = scene.placement_mut(id) else {
            self.editor.selected = None;
            ui.label("The selected placement no longer exists.");
            return;
        };
        ui.label(format!("Placement {}", id.get()));
        ui.separator();
        let transform = placement.transform_mut();
        ui.label("Position");
        ui.horizontal(|ui| {
            ui.add(
                egui::DragValue::new(&mut transform.position.x)
                    .speed(0.05)
                    .prefix("X "),
            );
            ui.add(
                egui::DragValue::new(&mut transform.position.y)
                    .speed(0.05)
                    .prefix("Y "),
            );
            ui.add(
                egui::DragValue::new(&mut transform.position.z)
                    .speed(0.05)
                    .prefix("Z "),
            );
        });
        ui.label("Rotation (degrees)");
        let mut degrees = Vector3::new(
            transform.rotation.x.to_degrees(),
            transform.rotation.y.to_degrees(),
            transform.rotation.z.to_degrees(),
        );
        ui.horizontal(|ui| {
            if ui
                .add(egui::DragValue::new(&mut degrees.x).speed(0.5).prefix("X "))
                .changed()
            {
                transform.rotation.x = degrees.x.to_radians();
            }
            if ui
                .add(egui::DragValue::new(&mut degrees.y).speed(0.5).prefix("Y "))
                .changed()
            {
                transform.rotation.y = degrees.y.to_radians();
            }
            if ui
                .add(egui::DragValue::new(&mut degrees.z).speed(0.5).prefix("Z "))
                .changed()
            {
                transform.rotation.z = degrees.z.to_radians();
            }
        });
        ui.label("Scale");
        ui.horizontal(|ui| {
            ui.add(
                egui::DragValue::new(&mut transform.scale.x)
                    .speed(0.01)
                    .prefix("X "),
            );
            ui.add(
                egui::DragValue::new(&mut transform.scale.y)
                    .speed(0.01)
                    .prefix("Y "),
            );
            ui.add(
                egui::DragValue::new(&mut transform.scale.z)
                    .speed(0.01)
                    .prefix("Z "),
            );
        });
        ui.separator();
        if ui.button("Remove from scene").clicked() {
            self.editor.remove_selected();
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
            self.editor.app.world(),
            self.editor.scene,
            &self.camera,
            size,
        );

        let generation = self.renderer.target_generation();
        if self.texture_id.is_none_or(|(g, _)| g != generation) {
            let view = self.renderer.target_view().expect("rendered above");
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
        egui::SidePanel::left("scene_hierarchy")
            .default_width(190.0)
            .resizable(true)
            .show(ctx, |ui| self.hierarchy(ui));
        egui::SidePanel::right("inspector")
            .default_width(260.0)
            .resizable(true)
            .show(ctx, |ui| self.inspector(ui));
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
