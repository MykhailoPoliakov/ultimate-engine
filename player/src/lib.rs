//! Runs a project as a game, without the editor. The pieces for showing a
//! rendered scene and feeding keyboard input are shared with the editor.

use eframe::{egui, egui_wgpu, wgpu};
use ultimate_engine_core::{MeshCache, Scene, SceneId, World};
use ultimate_engine_render::{RenderOptions, Renderer, View};
use ultimate_engine_runtime::{Game, Input, Key};

/// Renders scenes into an egui rectangle.
pub struct Presenter {
    renderer: Renderer,
    cache: MeshCache,
    texture: Option<(u64, egui::TextureId)>,
}

impl Presenter {
    pub fn new(state: &egui_wgpu::RenderState) -> Self {
        Self {
            renderer: Renderer::new(&state.device),
            cache: MeshCache::default(),
            texture: None,
        }
    }

    /// Tessellated meshes, shared with picking and bounds queries.
    pub fn cache(&mut self) -> &mut MeshCache {
        &mut self.cache
    }

    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ui: &egui::Ui,
        state: &egui_wgpu::RenderState,
        rect: egui::Rect,
        world: &World,
        scene: &Scene,
        view: &View,
        options: &RenderOptions,
    ) {
        let scale = ui.ctx().pixels_per_point();
        let size = (
            (rect.width() * scale).round() as u32,
            (rect.height() * scale).round() as u32,
        );
        if size.0 == 0 || size.1 == 0 {
            return;
        }
        // Edited shapes leave their old meshes behind.
        self.cache.prune(world);
        self.renderer.render(
            &state.device,
            &state.queue,
            world,
            scene,
            view,
            options,
            &mut self.cache,
            size,
        );
        let generation = self.renderer.target_generation();
        if self.texture.is_none_or(|(g, _)| g != generation)
            && let Some(target) = self.renderer.target_view()
        {
            let mut egui_renderer = state.renderer.write();
            if let Some((_, old)) = self.texture.take() {
                egui_renderer.free_texture(&old);
            }
            let id = egui_renderer.register_native_texture(
                &state.device,
                target,
                wgpu::FilterMode::Linear,
            );
            self.texture = Some((generation, id));
        }
        if let Some((_, id)) = self.texture {
            let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
            ui.painter().image(id, rect, uv, egui::Color32::WHITE);
        }
    }
}

/// WASD or arrows to move, space to jump, E to act.
pub fn read_input(ctx: &egui::Context, input: &mut Input) {
    let bindings: [(Key, &[egui::Key]); 6] = [
        (Key::Left, &[egui::Key::A, egui::Key::ArrowLeft]),
        (Key::Right, &[egui::Key::D, egui::Key::ArrowRight]),
        (Key::Forward, &[egui::Key::W, egui::Key::ArrowUp]),
        (Key::Back, &[egui::Key::S, egui::Key::ArrowDown]),
        (Key::Jump, &[egui::Key::Space]),
        (Key::Action, &[egui::Key::E]),
    ];
    ctx.input(|i| {
        for (key, codes) in bindings {
            input.set(key, codes.iter().any(|&c| i.key_down(c)));
        }
    });
}

pub fn game_view(game: &Game) -> View {
    match game.camera() {
        Some((eye, target, fov)) => View::look_at(eye, target, fov),
        None => ultimate_engine_render::OrbitCamera::default().view(),
    }
}

/// Score, time and the win banner over the game.
pub fn hud(painter: &egui::Painter, rect: egui::Rect, game: &Game) {
    let status = game.status();
    let mut line = format!("time {:.1}", status.time);
    if status.collectibles > 0 {
        line = format!(
            "score {}   {}/{}   {line}",
            status.score, status.collected, status.collectibles
        );
    }
    if status.deaths > 0 {
        line += &format!("   deaths {}", status.deaths);
    }
    let shadow = |position: egui::Pos2, align, text: &str, size: f32, color| {
        let font = egui::FontId::proportional(size);
        painter.text(
            position + egui::vec2(1.5, 1.5),
            align,
            text,
            font.clone(),
            egui::Color32::from_black_alpha(200),
        );
        painter.text(position, align, text, font, color);
    };
    shadow(
        rect.left_top() + egui::vec2(12.0, 10.0),
        egui::Align2::LEFT_TOP,
        &line,
        18.0,
        egui::Color32::WHITE,
    );
    if status.won {
        shadow(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            "YOU WIN!  (R to restart)",
            34.0,
            egui::Color32::from_rgb(255, 215, 90),
        );
    }
}

struct PlayerApp {
    world: World,
    scene: SceneId,
    game: Game,
    input: Input,
    presenter: Presenter,
}

impl eframe::App for PlayerApp {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        if ctx.input(|i| i.key_pressed(egui::Key::R))
            && let Ok(game) = Game::new(&self.world, self.scene)
        {
            self.game = game;
        }
        read_input(ctx, &mut self.input);
        let elapsed = ctx.input(|i| i.stable_dt).min(0.1);
        self.game.update(self.input, elapsed);
        self.input.clear_pressed();
        let view = game_view(&self.game);
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| {
                let Some(state) = frame.wgpu_render_state() else {
                    return;
                };
                let rect = ui.available_rect_before_wrap();
                let options = RenderOptions {
                    grid: false,
                    ..RenderOptions::default()
                };
                let (world, scene) = (self.game.world(), self.game.scene());
                self.presenter
                    .show(ui, state, rect, world, scene, &view, &options);
                hud(ui.painter(), rect, &self.game);
            });
        ctx.request_repaint();
    }
}

/// Opens a window and plays the scene until it is closed.
pub fn run(world: World, scene: SceneId) -> Result<(), String> {
    let game = Game::new(&world, scene)?;
    let title = world.name.clone();
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        viewport: egui::ViewportBuilder::default()
            .with_title(&title)
            .with_inner_size([1280.0, 720.0]),
        ..Default::default()
    };
    eframe::run_native(
        &title,
        options,
        Box::new(move |cc| {
            let state = cc
                .wgpu_render_state
                .as_ref()
                .ok_or("the player needs the wgpu backend")?;
            Ok(Box::new(PlayerApp {
                presenter: Presenter::new(state),
                input: Input::default(),
                world,
                scene,
                game,
            }))
        }),
    )
    .map_err(|e| e.to_string())
}
