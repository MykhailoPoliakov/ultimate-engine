//! The 3D view: camera navigation, picking, gizmo dragging and play mode.

use eframe::egui::{self, Key, PointerButton};
use eframe::egui_wgpu::RenderState;
use glam::{Mat4, Vec2, Vec3};
use ultimate_engine_core::query::node_bounds;
use ultimate_engine_core::{Aabb, Command, NodeId, Scene, Transform};
use ultimate_engine_player::{Presenter, game_view, hud, read_input};
use ultimate_engine_render::{
    OrbitCamera, OverlayVertex, RenderMode, RenderOptions, TraceSettings, View,
};
use ultimate_engine_runtime::{DebugLine, Game, Input};

use crate::editor::Editor;
use crate::gizmo::{self, Tool};
use crate::pathview::{PathView, TARGET_SAMPLES};
use crate::team_panel;

const ORBIT: f32 = 0.008;
const SNAP_DISTANCE: f32 = 0.25;
const SNAP_ANGLE: f32 = 15.0;
const SELECTED: egui::Color32 = egui::Color32::from_rgb(255, 170, 40);

/// A node being dragged, as it was when the drag began.
struct Dragged {
    id: NodeId,
    world: Mat4,
    parent_inverse: Mat4,
    local: Transform,
}

struct Drag {
    axis: usize,
    origin: Vec3,
    /// Distance along the axis, or angle, where the drag started.
    start: f32,
    nodes: Vec<Dragged>,
}

pub struct Viewport {
    pub camera: OrbitCamera,
    pub tool: Tool,
    pub mode: RenderMode,
    pub grid: bool,
    /// Show the path traced picture instead of the real time one.
    pub path_traced: bool,
    /// Outline colliders, joints and contacts.
    pub show_physics: bool,
    physics: Option<(u64, Scene, Vec<DebugLine>)>,
    pub trace: TraceSettings,
    pathview: PathView,
    presenter: Presenter,
    drag: Option<Drag>,
    hovered: Option<usize>,
    input: Input,
}

fn snap(value: f32, step: f32, enabled: bool) -> f32 {
    if enabled {
        (value / step).round() * step
    } else {
        value
    }
}

fn vertices(lines: &[DebugLine]) -> Vec<OverlayVertex> {
    lines
        .iter()
        .flat_map(|line| {
            [line.a, line.b].map(|p| OverlayVertex {
                position: p.to_array(),
                color: line.color,
            })
        })
        .collect()
}

fn screen(view: &View, rect: egui::Rect, point: Vec3) -> Option<egui::Pos2> {
    let size = Vec2::new(rect.width().max(1.0), rect.height().max(1.0));
    gizmo::to_screen(view, size, point).map(|s| rect.min + egui::vec2(s.x, s.y))
}

/// The edges of a box, drawn over the picture.
fn outline(
    painter: &egui::Painter,
    view: &View,
    rect: egui::Rect,
    bounds: Aabb,
    color: egui::Color32,
) {
    if bounds.is_empty() {
        return;
    }
    let (a, b) = (bounds.min, bounds.max);
    let corner = |i: usize| {
        Vec3::new(
            if i & 1 == 0 { a.x } else { b.x },
            if i & 2 == 0 { a.y } else { b.y },
            if i & 4 == 0 { a.z } else { b.z },
        )
    };
    for i in 0..8 {
        for bit in [1, 2, 4] {
            if i & bit == 0
                && let (Some(from), Some(to)) = (
                    screen(view, rect, corner(i)),
                    screen(view, rect, corner(i | bit)),
                )
            {
                painter.line_segment([from, to], egui::Stroke::new(1.5_f32, color));
            }
        }
    }
}

/// The gizmo handles as flat triangles; their colours are linear.
fn overlay_triangles(
    painter: &egui::Painter,
    view: &View,
    rect: egui::Rect,
    vertices: &[OverlayVertex],
) {
    let mut mesh = egui::Mesh::default();
    for triangle in vertices.as_chunks::<3>().0 {
        let points: Vec<egui::Pos2> = triangle
            .iter()
            .filter_map(|v| screen(view, rect, Vec3::from_array(v.position)))
            .collect();
        if points.len() < 3 {
            continue;
        }
        let first = mesh.vertices.len() as u32;
        for (v, p) in triangle.iter().zip(points) {
            let [r, g, b, a] = v.color;
            mesh.colored_vertex(p, egui::Rgba::from_rgba_unmultiplied(r, g, b, a).into());
        }
        mesh.add_triangle(first, first + 1, first + 2);
    }
    painter.add(mesh);
}

impl Viewport {
    pub fn new(state: &RenderState) -> Self {
        Self {
            camera: OrbitCamera::default(),
            tool: Tool::Move,
            mode: RenderMode::Shaded,
            grid: true,
            path_traced: false,
            show_physics: false,
            physics: None,
            trace: TraceSettings::default(),
            pathview: PathView::default(),
            presenter: Presenter::new(state),
            drag: None,
            hovered: None,
            input: Input::default(),
        }
    }

    /// Frames the selection, or the whole scene.
    pub fn focus(&mut self, editor: &Editor) {
        let bounds = editor.focus_bounds(self.presenter.cache());
        self.camera.frame(bounds, 1.4);
    }

    fn navigate(&mut self, ui: &egui::Ui, response: &egui::Response, rect: egui::Rect) {
        let delta = response.drag_delta();
        let shift = ui.input(|i| i.modifiers.shift);
        let pan = response.dragged_by(PointerButton::Middle)
            || (shift && response.dragged_by(PointerButton::Secondary));
        if pan {
            self.camera
                .pan(-delta.x / rect.height(), delta.y / rect.height());
        } else if response.dragged_by(PointerButton::Secondary) {
            self.camera.orbit(-delta.x * ORBIT, delta.y * ORBIT);
        }
        if response.hovered() {
            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
            self.camera.zoom((-scroll * 0.0015).exp());
        }
    }

    /// Keys that act on the viewport while the pointer is over it.
    fn keys(&mut self, ui: &egui::Ui, editor: &mut Editor) {
        if ui.ctx().wants_keyboard_input() {
            return;
        }
        let pressed = |key| ui.input(|i| i.key_pressed(key) && !i.modifiers.command);
        for (key, tool) in [
            (Key::Q, Tool::Select),
            (Key::W, Tool::Move),
            (Key::E, Tool::Rotate),
            (Key::R, Tool::Scale),
        ] {
            if pressed(key) {
                self.tool = tool;
            }
        }
        for (key, name) in [
            (Key::Num1, "front"),
            (Key::Num3, "right"),
            (Key::Num7, "top"),
        ] {
            if pressed(key)
                && let Some(preset) = OrbitCamera::preset(name)
            {
                self.camera.yaw = preset.yaw;
                self.camera.pitch = preset.pitch;
            }
        }
        if pressed(Key::F) {
            self.focus(editor);
        }
        if pressed(Key::K) {
            match editor.preview {
                Some(time) => editor.add_key(time),
                None => editor.info("open the Timeline tab to set keys"),
            }
        }
        if pressed(Key::X) {
            editor.delete_selection();
        }
        if pressed(Key::Escape) {
            editor.selection.clear();
        }
    }

    fn gizmo_origin(&self, editor: &Editor) -> Option<Vec3> {
        editor
            .primary()
            .filter(|&id| !editor.read_only(id))
            .map(|id| editor.view_scene().world_position(id))
    }

    fn begin_drag(
        &mut self,
        editor: &Editor,
        view: &View,
        viewport: Vec2,
        pointer: Vec2,
        axis: usize,
    ) {
        let Some(origin) = self.gizmo_origin(editor) else {
            return;
        };
        let direction = gizmo::axis(axis);
        let ndc = pointer / viewport * Vec2::new(2.0, -2.0) + Vec2::new(-1.0, 1.0);
        let start = if self.tool == Tool::Rotate {
            gizmo::angle_around(origin, direction, view, viewport, pointer)
        } else {
            gizmo::along_axis(origin, direction, view.ray(ndc, viewport.x / viewport.y))
        };
        let Some(start) = start else { return };
        let scene = editor.view_scene();
        let nodes = editor
            .selected_roots()
            .into_iter()
            .filter(|&id| !editor.read_only(id))
            .filter_map(|id| {
                let node = scene.get(id)?;
                let parent = node
                    .parent
                    .map_or(Mat4::IDENTITY, |p| scene.world_matrix(p));
                Some(Dragged {
                    id,
                    world: scene.world_matrix(id),
                    parent_inverse: parent.inverse(),
                    local: node.transform,
                })
            })
            .collect();
        self.drag = Some(Drag {
            axis,
            origin,
            start,
            nodes,
        });
    }

    fn drag_gizmo(
        &mut self,
        editor: &mut Editor,
        view: &View,
        viewport: Vec2,
        pointer: Vec2,
        snapping: bool,
    ) {
        let Some(drag) = &self.drag else { return };
        let axis = gizmo::axis(drag.axis);
        let ndc = pointer / viewport * Vec2::new(2.0, -2.0) + Vec2::new(-1.0, 1.0);
        let value = if self.tool == Tool::Rotate {
            gizmo::angle_around(drag.origin, axis, view, viewport, pointer)
        } else {
            gizmo::along_axis(drag.origin, axis, view.ray(ndc, viewport.x / viewport.y))
        };
        let Some(value) = value else { return };

        let mut commands = Vec::new();
        for dragged in &drag.nodes {
            let mut transform = dragged.local;
            let changed = match self.tool {
                Tool::Move => {
                    let distance = snap(value - drag.start, SNAP_DISTANCE, snapping);
                    let moved = Mat4::from_translation(axis * distance) * dragged.world;
                    transform.position = (dragged.parent_inverse * moved).w_axis.truncate();
                    [true, false, false]
                }
                Tool::Rotate => {
                    let degrees = snap((value - drag.start).to_degrees(), SNAP_ANGLE, snapping);
                    let other = dragged.local.rotation * (Vec3::ONE - axis);
                    // Keep tidy angles when only this axis is involved.
                    if dragged.parent_inverse.abs_diff_eq(Mat4::IDENTITY, 1e-5)
                        && other.length() < 1e-4
                        && dragged.world.w_axis.truncate().distance(drag.origin) < 1e-4
                    {
                        transform.rotation = dragged.local.rotation + axis * degrees;
                    } else {
                        let turn = Mat4::from_translation(drag.origin)
                            * Mat4::from_axis_angle(axis, degrees.to_radians())
                            * Mat4::from_translation(-drag.origin);
                        transform =
                            Transform::from_matrix(dragged.parent_inverse * turn * dragged.world);
                    }
                    let moved = !transform.position.abs_diff_eq(dragged.local.position, 1e-4);
                    [moved, true, false]
                }
                Tool::Scale => {
                    if drag.start.abs() < 1e-4 {
                        continue;
                    }
                    let factor = snap(value / drag.start, 0.1, snapping).max(0.01);
                    transform.scale[drag.axis] = dragged.local.scale[drag.axis] * factor;
                    [false, false, true]
                }
                Tool::Select => continue,
            };
            commands.extend(editor.transform_command(dragged.id, transform, changed));
        }
        let result = editor.apply_merged("gizmo", "transform", Command::Batch { commands });
        editor.report(result);
    }

    pub fn show(&mut self, ui: &mut egui::Ui, editor: &mut Editor, state: &RenderState) {
        let rect = ui.available_rect_before_wrap();
        let response = ui.allocate_rect(rect, egui::Sense::click_and_drag());
        let viewport = Vec2::new(rect.width().max(1.0), rect.height().max(1.0));
        if editor.game.is_some() {
            self.play(ui, editor, state, rect);
            return;
        }
        self.navigate(ui, &response, rect);
        if response.hovered() {
            self.keys(ui, editor);
        }

        let view = self.camera.view();
        let local = |p: egui::Pos2| Vec2::new(p.x - rect.left(), p.y - rect.top());
        let pointer = response.interact_pointer_pos().or(response.hover_pos());
        let snapping = ui.input(|i| i.modifiers.command);

        if self.drag.is_none() {
            self.hovered = response
                .hover_pos()
                .zip(self.gizmo_origin(editor))
                .and_then(|(p, origin)| gizmo::pick(self.tool, origin, &view, viewport, local(p)));
        }
        if response.drag_started_by(PointerButton::Primary) {
            // Use the press position: the pointer has already moved a little.
            let press = ui.input(|i| i.pointer.press_origin());
            if let (Some(press), Some(origin)) = (press, self.gizmo_origin(editor))
                && let Some(axis) = gizmo::pick(self.tool, origin, &view, viewport, local(press))
            {
                self.begin_drag(editor, &view, viewport, local(press), axis);
            }
        }
        if self.drag.is_some() {
            if let Some(p) = pointer {
                self.drag_gizmo(editor, &view, viewport, local(p), snapping);
            }
            if !ui.input(|i| i.pointer.primary_down()) {
                self.drag = None;
                editor.end_drag();
            }
        }
        if response.clicked_by(PointerButton::Primary)
            && self.hovered.is_none()
            && let Some(p) = pointer
        {
            let ndc = local(p) / viewport * Vec2::new(2.0, -2.0) + Vec2::new(-1.0, 1.0);
            let additive = ui.input(|i| i.modifiers.shift || i.modifiers.command);
            editor.pick(
                view.ray(ndc, viewport.x / viewport.y),
                self.presenter.cache(),
                additive,
            );
        }

        let overlay = self.gizmo_origin(editor).map_or_else(Vec::new, |origin| {
            let active = self.drag.as_ref().map(|d| d.axis).or(self.hovered);
            gizmo::draw(self.tool, origin, &view, active)
        });
        if self.path_traced {
            self.show_traced(ui, editor, state, &view, rect, &overlay);
            if self.show_physics {
                let painter = ui.painter_at(rect);
                for line in self.physics_lines(editor) {
                    if let (Some(a), Some(b)) =
                        (screen(&view, rect, line.a), screen(&view, rect, line.b))
                    {
                        let [r, g, bl, al] = line.color;
                        let color = egui::Rgba::from_rgba_unmultiplied(r, g, bl, al);
                        painter.line_segment([a, b], egui::Stroke::new(1.0_f32, color));
                    }
                }
            }
        } else {
            let xray = if self.show_physics {
                vertices(self.physics_lines(editor))
            } else {
                Vec::new()
            };
            let options = RenderOptions {
                mode: self.mode,
                grid: self.grid,
                shadows: true,
                helpers: true,
                selection: &editor.selection,
                overlay: &overlay,
                xray: &xray,
            };
            self.presenter.show(
                ui,
                state,
                rect,
                editor.world(),
                &editor.view_scene(),
                &view,
                &options,
            );
        }
        self.teammates(ui, editor, &view, rect);
        let hint = if editor.scene().is_empty() {
            "Empty scene. Use Add, or type `table` in the console."
        } else {
            "LMB select · RMB orbit · MMB pan · wheel zoom · F focus · Q W E R tools"
        };
        ui.painter().text(
            rect.left_bottom() + egui::vec2(8.0, -6.0),
            egui::Align2::LEFT_BOTTOM,
            hint,
            egui::FontId::proportional(11.5),
            egui::Color32::from_white_alpha(130),
        );
    }

    /// Colliders and joints of the edited scene, rebuilt when it changes.
    fn physics_lines(&mut self, editor: &Editor) -> &[DebugLine] {
        let scene = editor.scene();
        let stale = self.physics.as_ref().is_none_or(|(generation, shown, _)| {
            *generation != editor.generation || shown != scene
        });
        if stale {
            let lines = Game::new(editor.world(), editor.scene_id())
                .map(|game| game.debug_lines())
                .unwrap_or_default();
            self.physics = Some((editor.generation, scene.clone(), lines));
        }
        self.physics.as_ref().map_or(&[], |(_, _, lines)| lines)
    }

    /// The path traced picture, with the selection and handles drawn over it.
    fn show_traced(
        &mut self,
        ui: &egui::Ui,
        editor: &mut Editor,
        state: &RenderState,
        view: &View,
        rect: egui::Rect,
        handles: &[OverlayVertex],
    ) {
        let scene = editor.view_scene();
        let shown = self.pathview.show(
            ui,
            state,
            rect,
            editor.generation,
            editor.world(),
            &scene,
            view,
            &self.trace,
            self.presenter.cache(),
        );
        let painter = ui.painter_at(rect);
        if let Err(error) = shown {
            painter.rect_filled(rect, 0.0, egui::Color32::from_rgb(19, 20, 25));
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                error,
                egui::FontId::proportional(14.0),
                egui::Color32::LIGHT_RED,
            );
            return;
        }
        for &id in editor.selection.iter().take(64) {
            let bounds = node_bounds(editor.world(), &scene, id, self.presenter.cache());
            outline(&painter, view, rect, bounds, SELECTED);
        }
        overlay_triangles(&painter, view, rect, handles);
        painter.text(
            rect.right_top() + egui::vec2(-10.0, 8.0),
            egui::Align2::RIGHT_TOP,
            format!(
                "path traced · {}/{TARGET_SAMPLES} samples",
                self.pathview.samples()
            ),
            egui::FontId::proportional(12.0),
            egui::Color32::from_white_alpha(170),
        );
    }

    /// Boxes around what teammates have selected, with their names.
    fn teammates(&mut self, ui: &egui::Ui, editor: &Editor, view: &View, rect: egui::Rect) {
        let Some(team) = &editor.team else { return };
        let scene = editor.view_scene();
        let painter = ui.painter_at(rect);
        let others = team
            .peers
            .iter()
            .filter(|p| p.id != team.me && p.scene == Some(scene.id));
        for peer in others {
            let color = team_panel::color(peer);
            for &id in peer.selection.iter().take(64) {
                let bounds = node_bounds(editor.world(), &scene, id, self.presenter.cache());
                outline(&painter, view, rect, bounds, color);
                if bounds.is_empty() {
                    continue;
                }
                let (a, b) = (bounds.min, bounds.max);
                let top = Vec3::new((a.x + b.x) * 0.5, b.y, (a.z + b.z) * 0.5);
                if let Some(at) = screen(view, rect, top) {
                    painter.text(
                        at + egui::vec2(0.0, -6.0),
                        egui::Align2::CENTER_BOTTOM,
                        &peer.name,
                        egui::FontId::proportional(12.0),
                        color,
                    );
                }
            }
        }
    }

    fn play(
        &mut self,
        ui: &mut egui::Ui,
        editor: &mut Editor,
        state: &RenderState,
        rect: egui::Rect,
    ) {
        if ui.input(|i| i.key_pressed(Key::Escape)) {
            editor.stop();
            return;
        }
        if !ui.ctx().wants_keyboard_input() {
            read_input(ui.ctx(), &mut self.input);
        }
        let elapsed = ui.input(|i| i.stable_dt).min(0.1);
        let Some(game) = editor.game.as_mut() else {
            return;
        };
        game.update(self.input, elapsed);
        self.input.clear_pressed();
        let view = game_view(game);
        let xray = if self.show_physics {
            vertices(&game.debug_lines())
        } else {
            Vec::new()
        };
        let options = RenderOptions {
            grid: false,
            xray: &xray,
            ..RenderOptions::default()
        };
        self.presenter
            .show(ui, state, rect, game.world(), game.scene(), &view, &options);
        hud(ui.painter(), rect, game);
        ui.painter().rect_stroke(
            rect,
            0.0,
            egui::Stroke::new(2.0_f32, egui::Color32::from_rgb(90, 200, 120)),
            egui::StrokeKind::Inside,
        );
        ui.painter().text(
            rect.right_top() + egui::vec2(-10.0, 10.0),
            egui::Align2::RIGHT_TOP,
            "PLAYING · WASD move · space jump · Esc stop",
            egui::FontId::proportional(13.0),
            egui::Color32::WHITE,
        );
        ui.ctx().request_repaint();
    }
}
