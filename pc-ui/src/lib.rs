//! The desktop editor. It is a client of the engine: all state lives in a
//! scripting session on a core world, and the viewport shows the renderer.

mod bottom;
mod editor;
mod gizmo;
mod hierarchy;
mod inspector;
mod pathview;
mod render_window;
mod team;
mod team_panel;
mod timeline;
mod viewport;

use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, Key, KeyboardShortcut, Modifiers, RichText};
use ultimate_engine_collab::{identity, is_url};
use ultimate_engine_core::storage::EXTENSION;
use ultimate_engine_core::{Project, World};
use ultimate_engine_render::RenderMode;

pub use editor::Editor;

use bottom::Bottom;
use gizmo::Tool;
use hierarchy::{Hierarchy, Request};
use render_window::RenderWindow;
use team::split_invite;
use team_panel::TeamRequest;
use viewport::Viewport;

const EXAMPLES: [(&str, &str); 7] = [
    (
        "Physics playground",
        include_str!("../../examples/physics.ues"),
    ),
    (
        "Ray traced still life",
        include_str!("../../examples/pathtraced.ues"),
    ),
    ("Animation", include_str!("../../examples/animation.ues")),
    (
        "Dining room",
        include_str!("../../examples/dining_room.ues"),
    ),
    ("Village", include_str!("../../examples/village.ues")),
    (
        "Platformer game",
        include_str!("../../examples/platformer.ues"),
    ),
    (
        "Modelling showcase",
        include_str!("../../examples/showcase.ues"),
    ),
];

/// Actions that would discard unsaved work.
#[derive(Clone)]
enum Action {
    New,
    Open(PathBuf),
    Example(&'static str),
    Join {
        address: String,
        name: String,
        key: String,
    },
    Quit,
}

struct Watch {
    checked: Instant,
    fingerprint: u64,
    conflict: Vec<String>,
}

struct EditorApp {
    editor: Editor,
    viewport: Viewport,
    render: RenderWindow,
    hierarchy: Hierarchy,
    bottom: Bottom,
    confirm: Option<Action>,
    allow_close: bool,
    watch: Watch,
    title: String,
}

/// Changes whenever any project file is touched, without reading contents.
fn fingerprint(root: &Path) -> u64 {
    fn visit(path: &Path, hasher: &mut DefaultHasher) {
        let Ok(metadata) = path.metadata() else {
            return;
        };
        if metadata.is_dir() {
            let Ok(entries) = path.read_dir() else {
                return;
            };
            for entry in entries.flatten() {
                visit(&entry.path(), hasher);
            }
        } else {
            path.hash(hasher);
            metadata.len().hash(hasher);
            metadata.modified().ok().hash(hasher);
        }
    }
    let mut hasher = DefaultHasher::new();
    if root.is_file() {
        visit(root, &mut hasher);
    } else {
        for part in ["project.engine", "Scenes", "Assets", "Source"] {
            visit(&root.join(part), &mut hasher);
        }
    }
    hasher.finish()
}

fn theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    let panel = Color32::from_rgb(28, 30, 36);
    visuals.panel_fill = panel;
    visuals.window_fill = panel;
    visuals.extreme_bg_color = Color32::from_rgb(19, 20, 25);
    visuals.faint_bg_color = Color32::from_rgb(34, 36, 43);
    visuals.selection.bg_fill = Color32::from_rgb(52, 100, 190);
    visuals.selection.stroke.color = Color32::from_rgb(215, 230, 255);
    visuals.hyperlink_color = Color32::from_rgb(120, 170, 255);
    let rounding = egui::CornerRadius::same(5);
    for widget in [
        &mut visuals.widgets.noninteractive,
        &mut visuals.widgets.inactive,
        &mut visuals.widgets.hovered,
        &mut visuals.widgets.active,
        &mut visuals.widgets.open,
    ] {
        widget.corner_radius = rounding;
    }
    ctx.set_visuals(visuals);
    ctx.style_mut(|style| {
        style.spacing.item_spacing = egui::vec2(6.0, 4.0);
        style.spacing.button_padding = egui::vec2(7.0, 3.0);
    });
}

impl EditorApp {
    fn new(cc: &eframe::CreationContext<'_>, start: Option<PathBuf>) -> Result<Self, String> {
        theme(&cc.egui_ctx);
        let state = cc
            .wgpu_render_state
            .as_ref()
            .ok_or("the editor needs the wgpu backend")?;
        let mut app = Self {
            editor: Editor::starter(),
            viewport: Viewport::new(state),
            render: RenderWindow::default(),
            hierarchy: Hierarchy::default(),
            bottom: Bottom::default(),
            confirm: None,
            allow_close: false,
            watch: Watch {
                checked: Instant::now(),
                fingerprint: 0,
                conflict: Vec::new(),
            },
            title: String::new(),
        };
        if let Some(path) = start {
            let text = path.to_string_lossy().into_owned();
            if is_url(&text) {
                let (address, key) = split_invite(&text);
                match identity(None, key) {
                    Ok((name, key)) => {
                        let (address, ctx) = (address.to_owned(), cc.egui_ctx.clone());
                        app.editor
                            .join(&address, &name, &key, move || ctx.request_repaint());
                    }
                    Err(e) => app.editor.error(e),
                }
            } else if path.extension().is_some_and(|e| e == "ues") {
                match std::fs::read_to_string(&path) {
                    Ok(script) => app.load_script(&script),
                    Err(e) => app.editor.error(format!("{}: {e}", path.display())),
                }
            } else if Project::exists(&path) {
                app.perform(Action::Open(path), &cc.egui_ctx);
            } else {
                let result = app.editor.save_as(path, false);
                app.editor.report(result);
                app.remember_disk();
            }
        }
        app.editor
            .info("welcome: type `help` here, or use the Add menu");
        Ok(app)
    }

    /// Replaces the project with a fresh one built by a script.
    fn load_script(&mut self, script: &str) {
        let generation = self.editor.generation + 1;
        self.editor = Editor::new(World::new("untitled"));
        self.editor.generation = generation;
        if self.editor.run(script) {
            self.editor.selection.clear();
        }
        self.viewport.focus(&self.editor);
    }

    fn remember_disk(&mut self) {
        self.watch.fingerprint = self.editor.path().map_or(0, fingerprint);
        self.watch.conflict.clear();
    }

    /// Reloads when another program, such as an AI agent, changes the project.
    fn watch_disk(&mut self, ctx: &egui::Context) {
        ctx.request_repaint_after(Duration::from_secs(1));
        if self.editor.game.is_some() || self.watch.checked.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.watch.checked = Instant::now();
        let Some(path) = self.editor.path().map(Path::to_path_buf) else {
            return;
        };
        let now = fingerprint(&path);
        if now == self.watch.fingerprint {
            return;
        }
        self.watch.fingerprint = now;
        let changed = self.editor.external_changes();
        if changed.is_empty() {
            return;
        }
        if self.editor.dirty() {
            self.watch.conflict = changed;
        } else {
            let result = self.editor.open(path);
            if self.editor.report(result).is_some() {
                self.editor.info("reloaded changes made outside the editor");
                self.remember_disk();
            }
        }
    }

    /// Runs an action, asking first if it would lose changes.
    fn request(&mut self, action: Action, ctx: &egui::Context) {
        if self.editor.dirty() {
            self.confirm = Some(action);
        } else {
            self.perform(action, ctx);
        }
    }

    fn perform(&mut self, action: Action, ctx: &egui::Context) {
        match action {
            Action::New => {
                self.editor.new_project();
                self.viewport.focus(&self.editor);
            }
            Action::Open(path) => {
                let result = self.editor.open(path);
                self.editor.report(result);
                self.viewport.focus(&self.editor);
            }
            Action::Example(script) => self.load_script(script),
            Action::Join { address, name, key } => {
                self.editor.leave();
                let ctx = ctx.clone();
                self.editor
                    .join(&address, &name, &key, move || ctx.request_repaint());
            }
            Action::Quit => {
                // A host saves and stops serving.
                self.editor.leave();
                self.allow_close = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
        self.remember_disk();
    }

    fn team(&mut self, request: TeamRequest, ctx: &egui::Context) {
        match request {
            TeamRequest::Share {
                port,
                local_only,
                name,
            } => {
                if self.editor.path().is_none() && !self.save_as(true) {
                    return;
                }
                let ctx = ctx.clone();
                let result = self
                    .editor
                    .host(port, local_only, &name, move || ctx.request_repaint());
                self.editor.report(result);
                self.remember_disk();
            }
            TeamRequest::Join { address, name, key } => {
                self.request(Action::Join { address, name, key }, ctx);
            }
            TeamRequest::Leave => {
                self.editor.leave();
                self.viewport.focus(&self.editor);
                self.remember_disk();
            }
        }
    }

    /// Returns whether the project ended up saved.
    fn save(&mut self) -> bool {
        // Unconfirmed team edits can only be kept in a copy.
        if self.editor.team.is_some() && self.editor.dirty() {
            return self.save_as(true);
        }
        let saved = match self.editor.save(false) {
            Ok(true) => true,
            Ok(false) => self.save_as(true),
            Err(e) => {
                self.editor.error(e.to_string());
                self.watch.conflict = self.editor.external_changes();
                return false;
            }
        };
        if saved {
            self.remember_disk();
        }
        saved
    }

    fn save_as(&mut self, packed: bool) -> bool {
        let dialog = rfd::FileDialog::new();
        let path = if packed {
            dialog
                .set_file_name(format!("{}.{EXTENSION}", self.editor.world().name))
                .add_filter("Ultimate Engine project", &[EXTENSION])
                .save_file()
        } else {
            dialog.set_title("Choose an empty folder").pick_folder()
        };
        let Some(path) = path else { return false };
        // The file dialog asks before replacing; the folder picker does not.
        let result = self.editor.save_as(path, packed);
        let saved = self.editor.report(result).is_some();
        self.remember_disk();
        saved
    }

    fn open_dialog(&mut self, packed: bool, ctx: &egui::Context) {
        let dialog = rfd::FileDialog::new();
        let path = if packed {
            dialog
                .add_filter("Ultimate Engine project", &[EXTENSION])
                .pick_file()
        } else {
            dialog.pick_folder()
        };
        if let Some(path) = path {
            self.request(Action::Open(path), ctx);
        }
    }

    /// Where new things appear: under the middle of the view, on the floor.
    fn drop_point(&self) -> (f32, f32) {
        let t = self.viewport.camera.target;
        let round = |v: f32| (v * 4.0).round() / 4.0;
        (round(t.x), round(t.z))
    }

    fn add(&mut self, statement: &str, height: f32) {
        let (x, z) = self.drop_point();
        self.editor.run(&format!("{statement} at={x},{height},{z}"));
    }

    fn add_menu(&mut self, ui: &mut egui::Ui) {
        let shapes: [(&str, &str, f32); 8] = [
            ("📦 Box", "box", 0.5),
            ("⚪ Sphere", "sphere", 0.5),
            ("Cylinder", "cylinder", 0.5),
            ("Cone", "cone", 0.5),
            ("Capsule", "capsule", 0.6),
            ("Torus", "torus", 0.15),
            ("Plane", "plane size=4,4", 0.0),
            ("Wedge", "wedge", 0.5),
        ];
        for (label, statement, height) in shapes {
            if ui.button(label).clicked() {
                self.add(statement, height);
                ui.close();
            }
        }
        ui.menu_button("Curves and organic", |ui| {
            for (label, statement, height) in [
                (
                    "Lathe (vase)",
                    "lathe vase profile=0,0|0.3,0|0.4,0.3|0.15,0.7|0.22,0.9|0.18,0.9|0,0.75",
                    0.0,
                ),
                (
                    "Tube",
                    "tube path=0,0,0|0.3,0.5,0|-0.3,1,0|0,1.5,0 r=0.08",
                    0.0,
                ),
                (
                    "Bezier surface",
                    "bezier size=2,2 bulge=0.6",
                    0.0,
                ),
                (
                    "Extruded star",
                    "extrude star points=0,1|0.23,0.31|0.95,0.31|0.36,-0.12|0.59,-0.81|0,-0.38|-0.59,-0.81|-0.36,-0.12|-0.95,0.31|-0.23,0.31 h=0.25",
                    0.2,
                ),
                (
                    "Blob (sculpt)",
                    "blob shapes=sphere:0,0,0:0.5|sphere:0.4,0.3,0:0.3 smooth=0.25",
                    0.5,
                ),
            ] {
                if ui.button(label).clicked() {
                    self.add(statement, height);
                    ui.close();
                }
            }
        });
        ui.menu_button("Ready made", |ui| {
            let names: Vec<String> = self
                .editor
                .session
                .generators()
                .into_iter()
                .map(|(name, _)| name)
                .collect();
            for name in names {
                if ui.button(&name).clicked() {
                    self.add(&name, 0.0);
                    ui.close();
                }
            }
        });
        ui.menu_button("Physics", |ui| {
            for (label, statement, height) in [
                ("Falling box", "box body=dynamic", 2.0),
                ("Cloth", "plane cloth size=2,2 body=cloth mat=red", 1.5),
                (
                    "Curtain",
                    "plane curtain size=2,2 rot=90,0,0 body=cloth pin=top mat=blue",
                    1.8,
                ),
                (
                    "Jelly",
                    "box jelly size=0.7,0.7,0.7 bevel=0.15 body=soft mat=green",
                    1.5,
                ),
                (
                    "Cable",
                    "tube cable path=-1,0,0|0,0,0|1,0,0 r=0.04 body=rope pin=ends",
                    2.0,
                ),
                (
                    "Water",
                    "box water size=0.8,0.6,0.8 body=fluid mat=water",
                    1.0,
                ),
                (
                    "Fountain",
                    "cylinder fountain r=0.1 h=0.2 emit=120 life=1.5 speed=4 mat=water",
                    0.1,
                ),
                (
                    "Sparks",
                    "sphere sparks r=0.05 emit=60 life=0.8 speed=3 spread=60 particle=0.015 mat=glow",
                    1.0,
                ),
                (
                    "Breakable glass",
                    "box pane size=1.6,1.6,0.05 breaks=4 mat=glass",
                    0.8,
                ),
            ] {
                if ui.button(label).clicked() {
                    self.add(statement, height);
                    ui.close();
                }
            }
        });
        ui.separator();
        if ui.button("☀ Sun").clicked() {
            self.add("light sun type=sun dir=-0.4,-1,-0.5", 4.0);
            ui.close();
        }
        if ui.button("💡 Point light").clicked() {
            self.add("light lamp type=point", 2.5);
            ui.close();
        }
        if ui.button("🎥 Camera here").clicked() {
            let view = self.viewport.camera.view();
            let p = view.eye;
            let t = view.target;
            self.editor.run(&format!(
                "camera cam at={},{},{} look={},{},{}",
                p.x, p.y, p.z, t.x, t.y, t.z
            ));
            ui.close();
        }
        if ui.button("📁 Empty group").clicked() {
            self.add("group", 0.0);
            ui.close();
        }
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        egui::MenuBar::new().ui(ui, |ui| {
            let playing = self.editor.game.is_some();
            ui.add_enabled_ui(!playing, |ui| {
                ui.menu_button("File", |ui| {
                    if ui.button("New  (Ctrl+N)").clicked() {
                        self.request(Action::New, &ctx);
                        ui.close();
                    }
                    if ui.button("Open .ult…  (Ctrl+O)").clicked() {
                        ui.close();
                        self.open_dialog(true, &ctx);
                    }
                    if ui.button("Open folder…").clicked() {
                        ui.close();
                        self.open_dialog(false, &ctx);
                    }
                    ui.separator();
                    if ui.button("Save  (Ctrl+S)").clicked() {
                        ui.close();
                        self.save();
                    }
                    if ui.button("Save as .ult…").clicked() {
                        ui.close();
                        self.save_as(true);
                    }
                    if ui.button("Save as folder…").clicked() {
                        ui.close();
                        self.save_as(false);
                    }
                    ui.separator();
                    if ui.button("Import model (.glb, .obj)…").clicked() {
                        ui.close();
                        let file = rfd::FileDialog::new()
                            .add_filter("3D models", &["glb", "obj"])
                            .pick_file();
                        if let Some(file) = file {
                            let result = self.editor.import_model(&file);
                            self.editor.report(result);
                        }
                    }
                    if ui.button("Export scene (.glb, .obj)…").clicked() {
                        ui.close();
                        let file = rfd::FileDialog::new()
                            .set_file_name(format!("{}.glb", self.editor.scene().name))
                            .add_filter("glTF binary", &["glb"])
                            .add_filter("Wavefront OBJ", &["obj"])
                            .save_file();
                        if let Some(file) = file {
                            let result = self.editor.export_model(&file);
                            self.editor.report(result);
                        }
                    }
                    ui.separator();
                    ui.menu_button("Examples", |ui| {
                        for (name, script) in EXAMPLES {
                            if ui.button(name).clicked() {
                                self.request(Action::Example(script), &ctx);
                                ui.close();
                            }
                        }
                    });
                    ui.separator();
                    if ui.button("Quit").clicked() {
                        self.request(Action::Quit, &ctx);
                    }
                });
                ui.menu_button("Edit", |ui| {
                    let undo = self.editor.session.history.undo_label().map(str::to_owned);
                    let redo = self.editor.session.history.redo_label().map(str::to_owned);
                    let label = |verb: &str, what: &Option<String>| {
                        what.as_ref()
                            .map_or_else(|| verb.to_owned(), |w| format!("{verb} {w}"))
                    };
                    if ui
                        .add_enabled(undo.is_some(), egui::Button::new(label("Undo", &undo)))
                        .clicked()
                    {
                        self.editor.undo();
                        ui.close();
                    }
                    if ui
                        .add_enabled(redo.is_some(), egui::Button::new(label("Redo", &redo)))
                        .clicked()
                    {
                        self.editor.redo();
                        ui.close();
                    }
                    ui.separator();
                    if ui.button("Duplicate  (Ctrl+D)").clicked() {
                        self.editor.duplicate_selection();
                        ui.close();
                    }
                    if ui.button("Group  (Ctrl+G)").clicked() {
                        self.editor.group_selection();
                        ui.close();
                    }
                    if ui.button("Delete  (Del)").clicked() {
                        self.editor.delete_selection();
                        ui.close();
                    }
                    if ui.button("Select all  (Ctrl+A)").clicked() {
                        self.editor.selection = self.editor.scene().roots().map(|n| n.id).collect();
                        ui.close();
                    }
                });
                ui.menu_button("➕ Add", |ui| self.add_menu(ui));
                ui.separator();
                for (tool, label, hint) in [
                    (Tool::Select, "Select", "Q"),
                    (Tool::Move, "Move", "W"),
                    (Tool::Rotate, "Rotate", "E"),
                    (Tool::Scale, "Scale", "R"),
                ] {
                    ui.selectable_value(&mut self.viewport.tool, tool, label)
                        .on_hover_text(format!("{hint} · hold Ctrl to snap"));
                }
                ui.separator();
                egui::ComboBox::from_id_salt("mode")
                    .selected_text(match self.viewport.mode {
                        _ if self.viewport.path_traced => "Path traced",
                        RenderMode::Shaded => "Shaded",
                        RenderMode::Wireframe => "Wireframe",
                        RenderMode::Normals => "Normals",
                        RenderMode::Ids => "Object colours",
                    })
                    .show_ui(ui, |ui| {
                        for (mode, label) in [
                            (RenderMode::Shaded, "Shaded"),
                            (RenderMode::Wireframe, "Wireframe"),
                            (RenderMode::Normals, "Normals"),
                            (RenderMode::Ids, "Object colours"),
                        ] {
                            let chosen = !self.viewport.path_traced && self.viewport.mode == mode;
                            if ui.selectable_label(chosen, label).clicked() {
                                self.viewport.mode = mode;
                                self.viewport.path_traced = false;
                            }
                        }
                        if ui
                            .selectable_label(self.viewport.path_traced, "Path traced")
                            .on_hover_text("photorealistic ray tracing")
                            .clicked()
                        {
                            self.viewport.path_traced = true;
                        }
                    });
                if self.viewport.path_traced {
                    ui.checkbox(&mut self.viewport.trace.denoise, "Denoise");
                } else {
                    ui.checkbox(&mut self.viewport.grid, "Grid");
                }
                ui.checkbox(&mut self.viewport.show_physics, "Physics")
                    .on_hover_text("outline colliders and joints");
                if ui.button("Render").on_hover_text("F12").clicked() {
                    self.render.open = true;
                }
                ui.separator();
            });
            let button = if playing {
                egui::Button::new(RichText::new("■ Stop").strong())
                    .fill(Color32::from_rgb(150, 50, 50))
            } else {
                egui::Button::new(RichText::new("▶ Play").strong())
                    .fill(Color32::from_rgb(40, 115, 65))
            };
            if ui.add(button).on_hover_text("F5").clicked() {
                self.toggle_play(&ctx);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let scene = self.editor.scene();
                ui.weak(format!("{} nodes", scene.len()));
                if self.editor.dirty() {
                    ui.weak("unsaved ·");
                }
                if let Some(team) = &self.editor.team {
                    ui.separator();
                    for peer in team.peers.iter().rev() {
                        let initial = peer.name.chars().next().unwrap_or('?');
                        ui.label(
                            RichText::new(format!(" {} ", initial.to_uppercase()))
                                .background_color(team_panel::color(peer))
                                .color(Color32::BLACK)
                                .strong(),
                        )
                        .on_hover_text(&peer.name);
                    }
                    if !team.joined() {
                        ui.weak("joining…");
                    }
                }
            });
        });
    }

    fn toggle_play(&mut self, ctx: &egui::Context) {
        // Space and Enter must reach the game, not a focused button.
        ctx.memory_mut(|m| {
            if let Some(focused) = m.focused() {
                m.surrender_focus(focused);
            }
        });
        if self.editor.game.is_some() {
            self.editor.stop();
        } else {
            self.editor.play();
        }
    }

    fn shortcuts(&mut self, ctx: &egui::Context) {
        let command = Modifiers::COMMAND;
        let shift = Modifiers::COMMAND | Modifiers::SHIFT;
        let pressed = |modifiers, key| {
            ctx.input_mut(|i| i.consume_shortcut(&KeyboardShortcut::new(modifiers, key)))
        };
        if pressed(Modifiers::NONE, Key::F5) {
            self.toggle_play(ctx);
        }
        if self.editor.game.is_some() {
            return;
        }
        if pressed(Modifiers::NONE, Key::F12) {
            self.render.open = true;
        }
        // Shift variants first: the plain ones would also match them.
        if pressed(shift, Key::S) {
            self.save_as(true);
        }
        if pressed(command, Key::S) {
            self.save();
        }
        if pressed(command, Key::O) {
            self.open_dialog(true, ctx);
        }
        if pressed(command, Key::N) {
            self.request(Action::New, ctx);
        }
        // Text fields have their own editing shortcuts.
        if ctx.wants_keyboard_input() {
            return;
        }
        if pressed(shift, Key::Z) || pressed(command, Key::Y) {
            self.editor.redo();
        }
        if pressed(command, Key::Z) {
            self.editor.undo();
        }
        if pressed(command, Key::D) {
            self.editor.duplicate_selection();
        }
        if pressed(command, Key::G) {
            self.editor.group_selection();
        }
        if pressed(command, Key::A) {
            self.editor.selection = self.editor.scene().roots().map(|n| n.id).collect();
        }
        if pressed(Modifiers::NONE, Key::Delete) {
            self.editor.delete_selection();
        }
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        if ctx.input(|i| i.viewport().close_requested()) && !self.allow_close {
            if self.editor.dirty() {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.confirm = Some(Action::Quit);
            } else {
                // A host saves and stops serving before the window goes.
                self.editor.leave();
            }
        }
        if let Some(action) = self.confirm.clone() {
            egui::Modal::new(egui::Id::new("unsaved")).show(ctx, |ui| {
                ui.heading("Save changes?");
                ui.label("The project has unsaved changes.");
                ui.horizontal(|ui| {
                    if ui.button("Save").clicked() {
                        self.confirm = None;
                        if self.save() {
                            self.perform(action.clone(), ctx);
                        }
                    }
                    if ui.button("Discard").clicked() {
                        self.confirm = None;
                        self.perform(action.clone(), ctx);
                    }
                    if ui.button("Cancel").clicked() {
                        self.confirm = None;
                    }
                });
            });
        }
        if !self.watch.conflict.is_empty() {
            egui::Modal::new(egui::Id::new("conflict")).show(ctx, |ui| {
                ui.heading("The project changed on disk");
                ui.label("Another program edited it while you have unsaved changes.");
                for file in self.watch.conflict.iter().take(6) {
                    ui.monospace(file);
                }
                ui.horizontal(|ui| {
                    if ui.button("Load theirs (lose mine)").clicked()
                        && let Some(path) = self.editor.path().map(Path::to_path_buf)
                    {
                        self.perform(Action::Open(path), ctx);
                    }
                    if ui.button("Keep mine (overwrite)").clicked() {
                        let result = self.editor.save(true).map_err(|e| e.to_string());
                        self.editor.report(result);
                        self.remember_disk();
                    }
                    if ui.button("Decide later").clicked() {
                        self.watch.conflict.clear();
                    }
                });
            });
        }
    }
}

impl eframe::App for EditorApp {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.bottom.poll(&mut self.editor, ctx);
        self.watch_disk(ctx);
        self.shortcuts(ctx);

        let title = self.editor.title();
        if title != self.title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.title = title;
        }

        egui::TopBottomPanel::top("menu").show(ctx, |ui| self.top_bar(ui));
        let request = egui::TopBottomPanel::bottom("bottom")
            .resizable(true)
            .default_height(170.0)
            .min_height(90.0)
            .show(ctx, |ui| self.bottom.show(ui, &mut self.editor))
            .inner;
        if let Some(request) = request {
            self.team(request, ctx);
        }
        let playing = self.editor.game.is_some();
        egui::SidePanel::left("hierarchy")
            .resizable(true)
            .default_width(230.0)
            .show(ctx, |ui| {
                ui.add_enabled_ui(!playing, |ui| {
                    match self
                        .hierarchy
                        .show(ui, &mut self.editor, &mut self.viewport)
                    {
                        Some(Request::OpenCode(path)) => {
                            self.bottom.open_code(&self.editor, &path);
                        }
                        Some(Request::NewScript) => self.bottom.new_script(&self.editor),
                        None => {}
                    }
                });
            });
        egui::SidePanel::right("inspector")
            .resizable(true)
            .default_width(270.0)
            .show(ctx, |ui| {
                ui.add_enabled_ui(!playing, |ui| inspector::show(ui, &mut self.editor));
            });
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| {
                if let Some(state) = frame.wgpu_render_state() {
                    self.viewport.show(ui, &mut self.editor, state);
                }
            });
        self.dialogs(ctx);
        self.render.show(ctx, &mut self.editor, &self.viewport);

        // A finished drag or slider becomes its own undo step.
        if !ctx.input(|i| i.pointer.any_down()) {
            self.editor.end_drag();
        }
        // After this frame's edits, so they are sent right away.
        if let Some(wait) = self.editor.sync_team() {
            ctx.request_repaint_after(wait);
        }
    }
}

/// Opens the editor window, optionally with a project or `.ues` script.
pub fn run(start: Option<PathBuf>) -> eframe::Result {
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        viewport: egui::ViewportBuilder::default()
            .with_title("Ultimate Engine")
            .with_inner_size([1400.0, 860.0])
            .with_min_inner_size([800.0, 500.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Ultimate Engine",
        options,
        Box::new(move |cc| Ok(Box::new(EditorApp::new(cc, start)?))),
    )
}
