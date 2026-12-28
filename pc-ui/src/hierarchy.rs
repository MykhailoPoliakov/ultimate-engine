//! Left panel: scene hierarchy, assets, materials and code files.

use eframe::egui::{self, Color32, RichText};
use glam::Vec3;
use ultimate_engine_core::{Behavior, LightKind, Material, Node, NodeId, NodeKind};

use crate::editor::Editor;
use crate::team_panel;
use crate::viewport::Viewport;

#[derive(Default)]
pub struct Hierarchy {
    renaming: Option<(NodeId, String)>,
    filter: String,
}

/// What a click in a panel asks the app to do next.
pub enum Request {
    OpenCode(String),
    NewScript,
}

pub fn icon(node: &Node) -> &'static str {
    let has = |test: fn(&Behavior) -> bool| node.behaviors.iter().any(test);
    if has(|b| matches!(b, Behavior::Player { .. })) {
        return "🎮";
    }
    if has(|b| matches!(b, Behavior::Collect { .. })) {
        return "⭐";
    }
    match node.kind {
        NodeKind::Empty => "📁",
        NodeKind::Mesh { .. } => "📦",
        NodeKind::Light(l) if l.kind == LightKind::Sun => "☀",
        NodeKind::Light(_) => "💡",
        NodeKind::Camera(_) => "🎥",
    }
}

pub fn swatch(ui: &mut egui::Ui, color: [f32; 3]) -> egui::Response {
    let [r, g, b] = color.map(|c| (c * 255.0).round() as u8);
    let (rect, response) = ui.allocate_exact_size(egui::vec2(12.0, 12.0), egui::Sense::click());
    ui.painter()
        .rect_filled(rect, 3.0, Color32::from_rgb(r, g, b));
    response
}

impl Hierarchy {
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        editor: &mut Editor,
        viewport: &mut Viewport,
    ) -> Option<Request> {
        self.scene_picker(ui, editor);
        ui.add(
            egui::TextEdit::singleline(&mut self.filter)
                .hint_text("🔍 filter")
                .desired_width(f32::INFINITY),
        );
        let mut request = None;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if self.filter.is_empty() {
                    let roots: Vec<NodeId> = editor.scene().roots().map(|n| n.id).collect();
                    for id in roots {
                        self.node(ui, editor, viewport, id);
                    }
                } else {
                    let needle = self.filter.to_lowercase();
                    let found: Vec<NodeId> = editor
                        .scene()
                        .nodes()
                        .filter(|n| {
                            n.name.to_lowercase().contains(&needle)
                                || n.tags.iter().any(|t| t.to_lowercase().contains(&needle))
                        })
                        .map(|n| n.id)
                        .collect();
                    for id in found {
                        self.row(ui, editor, viewport, id);
                    }
                }
                // Dropping below the list moves a node to the top level.
                let rest = ui.allocate_response(
                    egui::vec2(ui.available_width(), 28.0),
                    egui::Sense::click(),
                );
                if let Some(dragged) = rest.dnd_release_payload::<NodeId>() {
                    editor.reparent(*dragged, None);
                }
                if rest.clicked() {
                    editor.selection.clear();
                }
                ui.separator();
                request = self.library(ui, editor);
            });
        request
    }

    fn scene_picker(&mut self, ui: &mut egui::Ui, editor: &mut Editor) {
        ui.horizontal(|ui| {
            let current = editor.scene().name.clone();
            egui::ComboBox::from_id_salt("scene")
                .selected_text(format!("🌍 {current}"))
                .width(ui.available_width() - 34.0)
                .show_ui(ui, |ui| {
                    let scenes: Vec<_> = editor
                        .world()
                        .scenes()
                        .map(|s| (s.id, s.name.clone()))
                        .collect();
                    for (id, name) in scenes {
                        if ui.selectable_label(id == editor.scene_id(), name).clicked() {
                            editor.session.scene = id;
                            editor.selection.clear();
                        }
                    }
                });
            if ui.button("➕").on_hover_text("New scene").clicked() {
                editor.add_scene();
            }
        });
    }

    fn node(
        &mut self,
        ui: &mut egui::Ui,
        editor: &mut Editor,
        viewport: &mut Viewport,
        id: NodeId,
    ) {
        let children: Vec<NodeId> = editor.scene().children(id).map(|n| n.id).collect();
        if children.is_empty() {
            ui.horizontal(|ui| {
                ui.add_space(18.0);
                self.row(ui, editor, viewport, id);
            });
            return;
        }
        // Keep the branch holding the selection open.
        let holds_selection = editor
            .selection
            .iter()
            .any(|&s| s != id && editor.scene().ancestors(s).any(|a| a.id == id));
        let widget = egui::Id::new(("node", editor.scene_id(), id));
        let mut state = egui::collapsing_header::CollapsingState::load_with_default_open(
            ui.ctx(),
            widget,
            false,
        );
        if holds_selection {
            state.set_open(true);
        }
        state
            .show_header(ui, |ui| self.row(ui, editor, viewport, id))
            .body(|ui| {
                for child in children {
                    self.node(ui, editor, viewport, child);
                }
            });
    }

    fn row(&mut self, ui: &mut egui::Ui, editor: &mut Editor, viewport: &mut Viewport, id: NodeId) {
        let Some(node) = editor.node(id) else { return };
        let (name, symbol, visible) = (node.name.clone(), icon(node), node.visible);
        if let Some((renaming, text)) = &mut self.renaming
            && *renaming == id
        {
            let edit = ui.text_edit_singleline(text);
            edit.request_focus();
            let done = ui.input(|i| i.key_pressed(egui::Key::Enter));
            let cancel = ui.input(|i| i.key_pressed(egui::Key::Escape));
            if done || cancel || edit.clicked_elsewhere() {
                let text = text.clone();
                if !cancel {
                    editor.rename(id, &text);
                }
                self.renaming = None;
            }
            return;
        }
        ui.horizontal(|ui| {
            let mut label = RichText::new(format!("{symbol} {name}"));
            if !visible {
                label = label.weak().strikethrough();
            }
            let selected = editor.selection.contains(&id);
            let response = ui
                .selectable_label(selected, label)
                .interact(egui::Sense::click_and_drag());
            response.dnd_set_drag_payload(id);
            if response.dnd_hover_payload::<NodeId>().is_some() {
                ui.painter().rect_stroke(
                    response.rect,
                    3.0,
                    ui.visuals().selection.stroke,
                    egui::StrokeKind::Outside,
                );
            }
            if let Some(dragged) = response.dnd_release_payload::<NodeId>()
                && *dragged != id
            {
                editor.reparent(*dragged, Some(id));
            }
            if response.clicked() {
                let additive = ui.input(|i| i.modifiers.command || i.modifiers.shift);
                editor.select(id, additive);
            }
            if response.double_clicked() {
                self.renaming = Some((id, name.clone()));
            }
            response.context_menu(|ui| {
                if !editor.selection.contains(&id) {
                    editor.select(id, false);
                }
                if ui.button("Rename").clicked() {
                    self.renaming = Some((id, name.clone()));
                    ui.close();
                }
                if ui.button("Focus  (F)").clicked() {
                    viewport.focus(editor);
                    ui.close();
                }
                if ui.button("Duplicate  (Ctrl+D)").clicked() {
                    editor.duplicate_selection();
                    ui.close();
                }
                if ui.button("Group  (Ctrl+G)").clicked() {
                    editor.group_selection();
                    ui.close();
                }
                if ui.button("Move to top level").clicked() {
                    editor.reparent(id, None);
                    ui.close();
                }
                if ui.button("🗑 Delete  (Del)").clicked() {
                    editor.delete_selection();
                    ui.close();
                }
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let eye = if visible { "👁" } else { "–" };
                if ui
                    .add(egui::Button::new(RichText::new(eye).weak().small()).frame(false))
                    .on_hover_text("Show or hide")
                    .clicked()
                {
                    editor.update_node(id, "visibility", |n| n.visible = !n.visible);
                }
                if let Some(peer) = editor.holder(id) {
                    ui.label(RichText::new("🔒").color(team_panel::color(peer)).small())
                        .on_hover_text(format!("{} is editing this", peer.name));
                }
            });
        });
    }

    fn library(&mut self, ui: &mut egui::Ui, editor: &mut Editor) -> Option<Request> {
        let mut request = None;
        egui::CollapsingHeader::new("Objects").show(ui, |ui| {
            let assets: Vec<_> = editor.world().assets().cloned().collect();
            for asset in assets {
                ui.horizontal(|ui| {
                    if ui
                        .small_button("➕")
                        .on_hover_text("Place another instance")
                        .clicked()
                    {
                        editor.add_asset_instance(&asset, Vec3::ZERO);
                    }
                    let users = editor.world().asset_users(asset.id);
                    ui.label(format!("{} ({})", asset.name, asset.geometry.kind()));
                    ui.weak(format!("×{users}"));
                });
            }
        });
        egui::CollapsingHeader::new("Materials").show(ui, |ui| {
            let materials: Vec<Material> = editor.world().materials().cloned().collect();
            for material in materials {
                ui.horizontal(|ui| {
                    let clicked = swatch(ui, material.color).clicked()
                        | ui.selectable_label(false, &material.name)
                            .on_hover_text("Apply to selection")
                            .clicked();
                    if clicked {
                        let selection = editor.selection.clone();
                        editor.assign_material(&selection, &material);
                    }
                });
            }
        });
        egui::CollapsingHeader::new("Code").show(ui, |ui| {
            let files: Vec<String> = editor
                .world()
                .sources()
                .map(|(p, _)| p.to_owned())
                .collect();
            for path in files {
                if ui.selectable_label(false, format!("📄 {path}")).clicked() {
                    request = Some(Request::OpenCode(path));
                }
            }
            if ui.button("➕ New script").clicked() {
                request = Some(Request::NewScript);
            }
        });
        request
    }
}
