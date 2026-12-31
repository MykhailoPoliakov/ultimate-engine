//! Right panel: properties of the selected node, or of the scene.

use std::ops::RangeInclusive;

use eframe::egui::{self, Color32, DragValue, RichText};
use glam::{Vec2, Vec3};
use ultimate_engine_core::animation::Playback;
use ultimate_engine_core::geometry::{Axis, SdfKind, SdfShape};
use ultimate_engine_core::{
    Behavior, Body, BodyKind, Command, Emitter, Geometry, Joint, JointKind, LightKind, Material,
    MaterialId, Modifier, Node, NodeId, NodeKind, Pin,
};

use crate::editor::Editor;
use crate::team_panel;

/// Sliders that clamp only what the user edits, so merely showing a value set
/// by a script outside the slider's range does not change it.
struct Slider;

impl Slider {
    #[allow(clippy::new_ret_no_self)]
    fn new<Num: egui::emath::Numeric>(
        value: &mut Num,
        range: RangeInclusive<Num>,
    ) -> egui::Slider<'_> {
        egui::Slider::new(value, range).clamping(egui::SliderClamping::Edits)
    }
}

fn number(ui: &mut egui::Ui, label: &str, value: &mut f32, speed: f32) -> bool {
    ui.horizontal(|ui| {
        ui.label(label);
        ui.add(DragValue::new(value).speed(speed).max_decimals(3))
            .changed()
    })
    .inner
}

fn positive(ui: &mut egui::Ui, label: &str, value: &mut f32) -> bool {
    ui.horizontal(|ui| {
        ui.label(label);
        ui.add(
            DragValue::new(value)
                .speed(0.01)
                .range(0.001..=10_000.0)
                .clamp_existing_to_range(false)
                .max_decimals(3),
        )
        .changed()
    })
    .inner
}

fn vector(ui: &mut egui::Ui, value: &mut Vec3, speed: f32) -> bool {
    let colors = [
        Color32::from_rgb(235, 90, 90),
        Color32::from_rgb(120, 200, 90),
        Color32::from_rgb(90, 140, 240),
    ];
    ui.horizontal(|ui| {
        let mut changed = false;
        for (i, (axis, color)) in ["X", "Y", "Z"].iter().zip(colors).enumerate() {
            ui.label(RichText::new(*axis).color(color).strong());
            changed |= ui
                .add(DragValue::new(&mut value[i]).speed(speed).max_decimals(3))
                .changed();
        }
        changed
    })
    .inner
}

fn color(ui: &mut egui::Ui, label: &str, value: &mut [f32; 3]) -> bool {
    ui.horizontal(|ui| {
        ui.label(label);
        let mut bytes = value.map(|c| (c * 255.0).round() as u8);
        let changed = ui.color_edit_button_srgb(&mut bytes).changed();
        if changed {
            *value = bytes.map(|c| f32::from(c) / 255.0);
        }
        changed
    })
    .inner
}

/// A text field that reports its value once editing finishes.
fn text(ui: &mut egui::Ui, key: impl std::hash::Hash, current: &str, hint: &str) -> Option<String> {
    let id = egui::Id::new(key);
    let mut buffer = ui
        .data(|d| d.get_temp::<String>(id))
        .unwrap_or_else(|| current.to_owned());
    let response = ui.add(
        egui::TextEdit::singleline(&mut buffer)
            .hint_text(hint)
            .desired_width(f32::INFINITY),
    );
    if response.has_focus() {
        ui.data_mut(|d| d.insert_temp(id, buffer));
        return None;
    }
    ui.data_mut(|d| d.remove::<String>(id));
    (response.lost_focus() && buffer != current).then_some(buffer)
}

fn section(ui: &mut egui::Ui, title: &str, content: impl FnOnce(&mut egui::Ui)) {
    egui::CollapsingHeader::new(RichText::new(title).strong())
        .default_open(true)
        .show(ui, content);
}

pub fn show(ui: &mut egui::Ui, editor: &mut Editor) {
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let Some(id) = editor.primary() else {
                scene(ui, editor);
                return;
            };
            let Some(node) = editor.node(id).cloned() else {
                return;
            };
            if let Some(peer) = editor.holder(id) {
                ui.colored_label(
                    team_panel::color(peer),
                    format!("🔒 {} is editing this", peer.name),
                );
            } else if editor.read_only(id) {
                ui.weak("🔒 you have view-only access");
            }
            if editor.read_only(id) {
                ui.disable();
            }
            header(ui, editor, &node);
            transform(ui, editor, &node);
            match &node.kind {
                NodeKind::Mesh { .. } => {
                    shape(ui, editor, &node);
                    material(ui, editor, &node);
                }
                NodeKind::Empty => material(ui, editor, &node),
                NodeKind::Light(_) => light(ui, editor, &node),
                NodeKind::Camera(_) => camera(ui, editor, &node),
            }
            physics(ui, editor, &node);
            behaviors(ui, editor, &node);
            meaning(ui, editor, &node);
        });
}

fn header(ui: &mut egui::Ui, editor: &mut Editor, node: &Node) {
    let id = node.id;
    ui.horizontal(|ui| {
        ui.label(RichText::new(crate::hierarchy::icon(node)).size(18.0));
        if let Some(name) = text(ui, ("name", id), &node.name, "name") {
            editor.rename(id, &name);
        }
    });
    if editor.selection.len() > 1 {
        ui.weak(format!(
            "{} selected; editing the last",
            editor.selection.len()
        ));
    }
}

fn transform(ui: &mut egui::Ui, editor: &mut Editor, node: &Node) {
    let shown = editor.shown_transform(node);
    let mut t = shown;
    section(ui, "Transform", |ui| {
        if let Some(time) = editor.preview.filter(|_| editor.keys_on_edit(node)) {
            ui.weak(format!("⏺ changes key the pose at {time:.2}s"));
        }
        ui.weak("Position");
        vector(ui, &mut t.position, 0.02);
        ui.weak("Rotation");
        vector(ui, &mut t.rotation, 0.5);
        ui.weak("Scale");
        vector(ui, &mut t.scale, 0.01);
    });
    let changed = [
        t.position != shown.position,
        t.rotation != shown.rotation,
        t.scale != shown.scale,
    ];
    if changed.contains(&true)
        && let Some(command) = editor.transform_command(node.id, t, changed)
    {
        let result = editor.apply_merged(&format!("transform:{}", node.id), "transform", command);
        editor.report(result);
    }
}

fn geometry_fields(ui: &mut egui::Ui, g: &mut Geometry) {
    match g {
        Geometry::Box { size, bevel } => {
            ui.weak("Size");
            vector(ui, size, 0.01);
            *size = size.max(Vec3::splat(0.001));
            ui.add(Slider::new(bevel, 0.0..=size.min_element() * 0.5).text("bevel"));
        }
        Geometry::Wedge { size } => {
            vector(ui, size, 0.01);
            *size = size.max(Vec3::splat(0.001));
        }
        Geometry::Sphere { radius } => {
            positive(ui, "radius", radius);
        }
        Geometry::Cylinder {
            radius,
            top_radius,
            height,
        } => {
            positive(ui, "radius", radius);
            number(ui, "top radius", top_radius, 0.01);
            *top_radius = top_radius.max(0.0);
            positive(ui, "height", height);
        }
        Geometry::Capsule { radius, height } => {
            positive(ui, "radius", radius);
            positive(ui, "height", height);
        }
        Geometry::Torus { radius, tube } => {
            positive(ui, "radius", radius);
            positive(ui, "thickness", tube);
        }
        Geometry::Plane { size, segments } => {
            positive(ui, "width", &mut size.x);
            positive(ui, "depth", &mut size.y);
            ui.add(Slider::new(segments, 1..=64).text("segments"));
        }
        Geometry::Lathe { profile } => points2(ui, "radius, height", profile, 2),
        Geometry::Extrude { outline, height } => {
            positive(ui, "height", height);
            points2(ui, "x, z", outline, 3);
        }
        Geometry::Tube { path, radius } => {
            positive(ui, "radius", radius);
            points3(ui, path, 2);
        }
        Geometry::Bezier { points } => {
            ui.weak("Control point heights");
            egui::Grid::new("bezier").show(ui, |ui| {
                for row in points.chunks_mut(4) {
                    for p in row {
                        ui.add(DragValue::new(&mut p.y).speed(0.02));
                    }
                    ui.end_row();
                }
            });
        }
        Geometry::Blob {
            shapes,
            smooth,
            resolution,
        } => {
            ui.add(Slider::new(smooth, 0.0..=1.0).text("blend"));
            ui.add(Slider::new(resolution, 8..=96).text("detail"));
            let mut remove = None;
            let count = shapes.len();
            for (i, s) in shapes.iter_mut().enumerate() {
                ui.push_id(i, |ui| {
                    ui.horizontal(|ui| {
                        egui::ComboBox::from_id_salt("kind")
                            .width(70.0)
                            .selected_text(match s.kind {
                                SdfKind::Sphere => "sphere",
                                SdfKind::Box => "box",
                            })
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut s.kind, SdfKind::Sphere, "sphere");
                                ui.selectable_value(&mut s.kind, SdfKind::Box, "box");
                            });
                        ui.checkbox(&mut s.subtract, "carve");
                        if count > 1 && ui.small_button("✖").clicked() {
                            remove = Some(i);
                        }
                    });
                    vector(ui, &mut s.center, 0.01);
                    vector(ui, &mut s.size, 0.01);
                    s.size = s.size.max(Vec3::splat(0.01));
                });
            }
            if let Some(i) = remove {
                shapes.remove(i);
            }
            if ui.button("➕ Add blob").clicked() && shapes.len() < 64 {
                shapes.push(SdfShape {
                    kind: SdfKind::Sphere,
                    center: Vec3::new(0.0, 0.5, 0.0),
                    size: Vec3::splat(0.35),
                    subtract: false,
                });
            }
        }
        Geometry::Mesh { mesh } => {
            ui.weak(format!(
                "{} vertices, {} faces",
                mesh.positions.len(),
                mesh.faces.len()
            ));
        }
    }
}

fn points2(ui: &mut egui::Ui, label: &str, points: &mut Vec<Vec2>, minimum: usize) {
    ui.weak(format!("Points ({label})"));
    let mut remove = None;
    let count = points.len();
    for (i, p) in points.iter_mut().enumerate() {
        ui.horizontal(|ui| {
            ui.add(DragValue::new(&mut p.x).speed(0.01));
            ui.add(DragValue::new(&mut p.y).speed(0.01));
            if count > minimum && ui.small_button("✖").clicked() {
                remove = Some(i);
            }
        });
    }
    if let Some(i) = remove {
        points.remove(i);
    }
    if ui.button("➕ Point").clicked()
        && let Some(&last) = points.last()
    {
        points.push(last + Vec2::new(0.1, 0.2));
    }
}

fn points3(ui: &mut egui::Ui, points: &mut Vec<Vec3>, minimum: usize) {
    ui.weak("Path points");
    let mut remove = None;
    let count = points.len();
    for (i, p) in points.iter_mut().enumerate() {
        ui.horizontal(|ui| {
            vector(ui, p, 0.01);
            if count > minimum && ui.small_button("✖").clicked() {
                remove = Some(i);
            }
        });
    }
    if let Some(i) = remove {
        points.remove(i);
    }
    if ui.button("➕ Point").clicked()
        && let Some(&last) = points.last()
    {
        points.push(last + Vec3::Y * 0.3);
    }
}

fn modifier_fields(ui: &mut egui::Ui, m: &mut Modifier) {
    match m {
        Modifier::Subdivide { levels } => {
            ui.add(Slider::new(levels, 0..=4).text("levels"));
        }
        Modifier::Mirror { axis } => {
            ui.horizontal(|ui| {
                ui.selectable_value(axis, Axis::X, "X");
                ui.selectable_value(axis, Axis::Y, "Y");
                ui.selectable_value(axis, Axis::Z, "Z");
            });
        }
        Modifier::Array { count, offset } => {
            ui.add(Slider::new(count, 1..=64).text("count"));
            vector(ui, offset, 0.02);
        }
        Modifier::Twist { degrees } => {
            ui.add(Slider::new(degrees, -360.0..=360.0).text("degrees"));
        }
        Modifier::Taper { factor } => {
            ui.add(Slider::new(factor, 0.0..=3.0).text("top scale"));
        }
        Modifier::Noise {
            strength,
            scale,
            seed,
        } => {
            number(ui, "strength", strength, 0.005);
            positive(ui, "scale", scale);
            ui.horizontal(|ui| {
                ui.label("seed");
                ui.add(DragValue::new(seed));
            });
        }
        Modifier::Extrude {
            direction,
            distance,
        } => {
            vector(ui, direction, 0.05);
            number(ui, "distance", distance, 0.01);
        }
        Modifier::Inset { direction, amount } => {
            vector(ui, direction, 0.05);
            ui.add(Slider::new(amount, 0.0..=0.95).text("amount"));
        }
    }
}

fn default_modifiers() -> [(&'static str, Modifier); 8] {
    [
        ("Subdivision surface", Modifier::Subdivide { levels: 2 }),
        ("Mirror", Modifier::Mirror { axis: Axis::X }),
        (
            "Array",
            Modifier::Array {
                count: 3,
                offset: Vec3::new(1.5, 0.0, 0.0),
            },
        ),
        ("Twist", Modifier::Twist { degrees: 45.0 }),
        ("Taper", Modifier::Taper { factor: 0.5 }),
        (
            "Noise",
            Modifier::Noise {
                strength: 0.1,
                scale: 0.5,
                seed: 1,
            },
        ),
        (
            "Inset faces",
            Modifier::Inset {
                direction: Vec3::Y,
                amount: 0.25,
            },
        ),
        (
            "Extrude faces",
            Modifier::Extrude {
                direction: Vec3::Y,
                distance: 0.3,
            },
        ),
    ]
}

fn shape(ui: &mut egui::Ui, editor: &mut Editor, node: &Node) {
    let Some(asset) = node.asset().and_then(|a| editor.world().asset(a)).cloned() else {
        return;
    };
    let mut geometry = asset.geometry.clone();
    let mut modifiers = asset.modifiers.clone();
    let users = editor.world().asset_users(asset.id);
    section(ui, &format!("Shape: {}", geometry.kind()), |ui| {
        if users > 1 {
            ui.weak(format!("shared by {users}; editing makes this one unique"));
        }
        geometry_fields(ui, &mut geometry);
    });
    section(ui, "Modifiers", |ui| {
        let mut remove = None;
        let mut up = None;
        for (i, m) in modifiers.iter_mut().enumerate() {
            ui.push_id(("modifier", i), |ui| {
                ui.group(|ui| {
                    ui.horizontal(|ui| {
                        let debug = format!("{m:?}");
                        let title = debug.split([' ', '{']).next().unwrap_or("Modifier");
                        ui.strong(title);
                        if ui.small_button("✖").clicked() {
                            remove = Some(i);
                        }
                        if i > 0 && ui.small_button("⬆").clicked() {
                            up = Some(i);
                        }
                    });
                    modifier_fields(ui, m);
                });
            });
        }
        if let Some(i) = up {
            modifiers.swap(i, i - 1);
        }
        if let Some(i) = remove {
            modifiers.remove(i);
        }
        ui.menu_button("➕ Add modifier", |ui| {
            for (label, modifier) in default_modifiers() {
                if ui.button(label).clicked() {
                    modifiers.push(modifier);
                    ui.close();
                }
            }
        });
    });
    editor.update_shape(node.id, geometry, modifiers);
}

fn material(ui: &mut egui::Ui, editor: &mut Editor, node: &Node) {
    let id = node.id;
    let current: Option<Material> = node
        .material
        .and_then(|m| editor.world().material(m))
        .cloned();
    section(ui, "Material", |ui| {
        let mut chosen: Option<Material> = None;
        egui::ComboBox::from_id_salt("material")
            .selected_text(current.as_ref().map_or("default", |m| &m.name))
            .width(ui.available_width() - 16.0)
            .show_ui(ui, |ui| {
                let own: Vec<Material> = editor.world().materials().cloned().collect();
                let presets = Material::preset_names()
                    .filter(|n| editor.world().material_named(n).is_none())
                    .filter_map(Material::preset);
                for m in own.into_iter().chain(presets) {
                    ui.horizontal(|ui| {
                        crate::hierarchy::swatch(ui, m.color);
                        if ui.selectable_label(false, &m.name).clicked() {
                            chosen = Some(m.clone());
                        }
                    });
                }
            });
        if let Some(m) = chosen {
            editor.assign_material(&[id], &m);
        }
        let Some(mut material) = current.clone() else {
            if node.asset().is_some() && ui.button("➕ New material").clicked() {
                let fresh = new_material(editor, [0.7, 0.72, 0.75]);
                editor.assign_material(&[id], &fresh);
            }
            return;
        };
        let users = editor.world().material_users(material.id);
        let mut changed = color(ui, "colour", &mut material.color);
        changed |= ui
            .add(Slider::new(&mut material.metallic, 0.0..=1.0).text("metallic"))
            .changed();
        changed |= ui
            .add(Slider::new(&mut material.roughness, 0.0..=1.0).text("roughness"))
            .changed();
        changed |= ui
            .add(Slider::new(&mut material.transmission, 0.0..=1.0).text("glass"))
            .on_hover_text("see through; shows in path traced pictures")
            .changed();
        if material.transmission > 0.0 {
            changed |= ui
                .add(Slider::new(&mut material.ior, 1.0..=2.5).text("IOR"))
                .on_hover_text("how much it bends light: water 1.33, glass 1.5, diamond 2.42")
                .changed();
        }
        changed |= ui
            .add(Slider::new(&mut material.coat, 0.0..=1.0).text("clear coat"))
            .changed();
        changed |= ui
            .add(Slider::new(&mut material.emissive, 0.0..=10.0).text("glow"))
            .changed();
        changed |= ui
            .add(Slider::new(&mut material.checker, 0.0..=4.0).text("checker"))
            .changed();
        if changed {
            editor.put_material(material.clone());
        }
        if users > 1 {
            ui.horizontal(|ui| {
                ui.weak(format!("shared by {users}"));
                if ui.button("Make unique").clicked() {
                    let mut unique = new_material(editor, material.color);
                    unique = Material {
                        id: unique.id,
                        name: unique.name,
                        ..material.clone()
                    };
                    editor.assign_material(&[id], &unique);
                }
            });
        }
    });
}

fn new_material(editor: &Editor, color: [f32; 3]) -> Material {
    let name = (1..)
        .map(|i| format!("material_{i}"))
        .find(|n| editor.world().material_named(n).is_none())
        .expect("unbounded names");
    Material {
        id: MaterialId::new(),
        ..Material::new(name, color)
    }
}

fn light(ui: &mut egui::Ui, editor: &mut Editor, node: &Node) {
    let NodeKind::Light(mut light) = node.kind else {
        return;
    };
    section(ui, "Light", |ui| {
        ui.horizontal(|ui| {
            ui.selectable_value(&mut light.kind, LightKind::Sun, "☀ Sun");
            ui.selectable_value(&mut light.kind, LightKind::Point, "💡 Point");
        });
        color(ui, "colour", &mut light.color);
        ui.add(Slider::new(&mut light.intensity, 0.0..=30.0).text("power"));
        let mut size = light.size();
        let softness = match light.kind {
            LightKind::Sun => Slider::new(&mut size, 0.0..=20.0).text("sun size°"),
            LightKind::Point => Slider::new(&mut size, 0.0..=2.0).text("lamp radius"),
        };
        if ui
            .add(softness)
            .on_hover_text("larger gives softer shadows (path traced)")
            .changed()
        {
            light.size = Some(size);
        }
        if light.kind == LightKind::Point {
            ui.add(Slider::new(&mut light.range, 0.5..=100.0).text("range"));
        } else {
            ui.weak("Rotate the node to aim the sun.");
        }
    });
    editor.update_node(node.id, "light", |n| n.kind = NodeKind::Light(light));
}

fn camera(ui: &mut egui::Ui, editor: &mut Editor, node: &Node) {
    let NodeKind::Camera(mut camera) = node.kind else {
        return;
    };
    section(ui, "Camera", |ui| {
        ui.add(Slider::new(&mut camera.fov, 10.0..=120.0).text("field of view"));
        ui.add(Slider::new(&mut camera.aperture, 0.0..=0.5).text("blur (aperture)"));
        if camera.aperture > 0.0 {
            ui.add(Slider::new(&mut camera.focus, 0.0..=50.0).text("focus m"))
                .on_hover_text("0 focuses on the middle of the picture");
        }
        ui.weak("Depth of field shows in Render (F12).");
    });
    editor.update_node(node.id, "camera", |n| n.kind = NodeKind::Camera(camera));
}

fn physics(ui: &mut egui::Ui, editor: &mut Editor, node: &Node) {
    let mut body = node.body;
    egui::CollapsingHeader::new(RichText::new("Physics").strong()).show(ui, |ui| {
        let label = |b: Option<BodyKind>| match b {
            None => "solid (automatic)",
            Some(BodyKind::Static) => "static",
            Some(BodyKind::Dynamic) => "dynamic",
            Some(BodyKind::Kinematic) => "kinematic",
            Some(BodyKind::None) => "no collision",
            Some(BodyKind::Cloth) => "cloth",
            Some(BodyKind::Soft) => "soft jelly",
            Some(BodyKind::Rope) => "rope (tubes)",
            Some(BodyKind::Fluid) => "liquid",
        };
        let mut kind = body.map(|b| b.kind);
        egui::ComboBox::from_id_salt("body")
            .selected_text(label(kind))
            .show_ui(ui, |ui| {
                for option in [
                    None,
                    Some(BodyKind::Static),
                    Some(BodyKind::Dynamic),
                    Some(BodyKind::Kinematic),
                    Some(BodyKind::Cloth),
                    Some(BodyKind::Soft),
                    Some(BodyKind::Rope),
                    Some(BodyKind::Fluid),
                    Some(BodyKind::None),
                ] {
                    ui.selectable_value(&mut kind, option, label(option));
                }
            });
        body = kind.map(|kind| Body {
            kind,
            ..body.unwrap_or_default()
        });
        let Some(body) = &mut body else { return };
        match body.kind {
            BodyKind::Fluid => {
                ui.weak("Fills the shape; keep it inside solid walls.");
            }
            BodyKind::None => {}
            kind => {
                number(ui, "mass (0 = auto)", &mut body.mass, 0.1);
                body.mass = body.mass.max(0.0);
                ui.add(Slider::new(&mut body.friction, 0.0..=2.0).text("friction"));
                if kind.deforms() {
                    ui.add(Slider::new(&mut body.stiffness, 0.0..=1.0).text("stiffness"));
                    ui.add(Slider::new(&mut body.tear, 0.0..=2.0).text("tears at stretch"))
                        .on_hover_text("0 never tears; 0.5 rips when stretched by half");
                    egui::ComboBox::from_label("pinned")
                        .selected_text(format!("{:?}", body.pin).to_lowercase())
                        .show_ui(ui, |ui| {
                            for pin in [
                                Pin::None,
                                Pin::Top,
                                Pin::Left,
                                Pin::Corners,
                                Pin::Edges,
                                Pin::Ends,
                            ] {
                                let name = format!("{pin:?}").to_lowercase();
                                ui.selectable_value(&mut body.pin, pin, name);
                            }
                        });
                } else {
                    ui.add(Slider::new(&mut body.bounce, 0.0..=1.0).text("bounce"));
                    ui.checkbox(&mut body.sensor, "sensor (no blocking)");
                    number(ui, "shatters above m/s (0 = never)", &mut body.breaks, 0.1);
                    body.breaks = body.breaks.max(0.0);
                }
            }
        }
    });
    editor.update_node(node.id, "physics", |n| n.body = body);
}

fn joint_fields(ui: &mut egui::Ui, editor: &Editor, me: NodeId, joint: &mut Joint) {
    egui::ComboBox::from_id_salt("joint")
        .selected_text(joint.joint.name())
        .show_ui(ui, |ui| {
            for kind in JointKind::ALL {
                ui.selectable_value(&mut joint.joint, kind, kind.name());
            }
        });
    ui.horizontal(|ui| {
        ui.label("to");
        egui::ComboBox::from_id_salt("to")
            .selected_text(if joint.to.is_empty() {
                "the world"
            } else {
                joint.to.as_str()
            })
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut joint.to, String::new(), "the world");
                for n in editor.scene().nodes().filter(|n| n.id != me) {
                    ui.selectable_value(&mut joint.to, n.name.clone(), &n.name);
                }
            });
    });
    ui.weak("anchor (from the node)");
    vector(ui, &mut joint.anchor, 0.02);
    if matches!(joint.joint, JointKind::Hinge | JointKind::Slider) {
        ui.weak("axis");
        vector(ui, &mut joint.axis, 0.05);
        if joint.axis.length_squared() < 1e-6 {
            joint.axis = Vec3::Y;
        }
        let mut limited = joint.limits.is_some();
        ui.checkbox(&mut limited, "limits");
        let mut limits = joint.limits.unwrap_or(match joint.joint {
            JointKind::Hinge => [-90.0, 90.0],
            _ => [-1.0, 1.0],
        });
        if limited {
            number(ui, "from", &mut limits[0], 0.5);
            number(ui, "to", &mut limits[1], 0.5);
            limits[1] = limits[1].max(limits[0]);
        }
        joint.limits = limited.then_some(limits);
        number(ui, "motor speed (0 = free)", &mut joint.motor, 0.5);
    }
    if matches!(joint.joint, JointKind::Rope | JointKind::Spring) {
        number(ui, "length (0 = as placed)", &mut joint.length, 0.02);
        joint.length = joint.length.max(0.0);
    }
    if joint.joint == JointKind::Spring {
        number(ui, "stiffness", &mut joint.stiffness, 1.0);
        number(ui, "damping", &mut joint.damping, 0.1);
        joint.stiffness = joint.stiffness.max(0.0);
        joint.damping = joint.damping.max(0.0);
    }
}

fn node_picker(ui: &mut egui::Ui, editor: &Editor, me: NodeId, target: &mut String) {
    egui::ComboBox::from_id_salt("target")
        .selected_text(if target.is_empty() {
            "choose a node"
        } else {
            target.as_str()
        })
        .show_ui(ui, |ui| {
            for n in editor.scene().nodes().filter(|n| n.id != me) {
                ui.selectable_value(target, n.name.clone(), &n.name);
            }
        });
}

fn behavior_fields(ui: &mut egui::Ui, editor: &Editor, node: &Node, b: &mut Behavior) {
    match b {
        Behavior::Spin { speed } => {
            ui.weak("degrees per second");
            vector(ui, speed, 1.0);
        }
        Behavior::Move { offset, period } => {
            ui.weak("moves by");
            vector(ui, offset, 0.05);
            positive(ui, "seconds per cycle", period);
        }
        Behavior::Player { speed, jump } => {
            number(ui, "speed", speed, 0.1);
            number(ui, "jump height", jump, 0.05);
        }
        Behavior::Follow { target, offset } => {
            node_picker(ui, editor, node.id, target);
            vector(ui, offset, 0.1);
        }
        Behavior::Chase { target, speed } => {
            node_picker(ui, editor, node.id, target);
            number(ui, "speed", speed, 0.1);
        }
        Behavior::LookAt { target } => node_picker(ui, editor, node.id, target),
        Behavior::Patrol { points, speed } => {
            number(ui, "speed", speed, 0.1);
            points3(ui, points, 1);
        }
        Behavior::Collect { points } => {
            ui.horizontal(|ui| {
                ui.label("points");
                ui.add(DragValue::new(points));
            });
        }
        Behavior::Hazard => {
            ui.weak("touching it sends the player back");
        }
        Behavior::Goal => {
            ui.weak("touching it wins");
        }
        Behavior::Animate(animation) => {
            ui.weak(format!(
                "{} keys over {:.2}s; edit them in the Timeline tab",
                animation.keys.len(),
                animation.duration()
            ));
            ui.horizontal(|ui| {
                for mode in [Playback::Loop, Playback::Once, Playback::PingPong] {
                    ui.selectable_value(&mut animation.playback, mode, mode.name());
                }
            });
            ui.checkbox(&mut animation.linear, "constant speed (no easing)");
        }
        Behavior::Joint(joint) => joint_fields(ui, editor, node.id, joint),
        Behavior::Emit(e) => {
            ui.add(Slider::new(&mut e.rate, 0.0..=300.0).text("per second"));
            ui.add(Slider::new(&mut e.life, 0.1..=10.0).text("life s"));
            ui.add(Slider::new(&mut e.speed, 0.0..=15.0).text("speed"));
            ui.add(Slider::new(&mut e.spread, 0.0..=180.0).text("spread°"));
            ui.add(Slider::new(&mut e.size, 0.005..=0.3).text("particle size"));
            ui.add(Slider::new(&mut e.weight, -1.0..=2.0).text("weight"))
                .on_hover_text("1 falls like water, 0 floats, below 0 rises like smoke");
            ui.weak("sprays along the node's up axis");
        }
        Behavior::Script { source } => {
            ui.add(
                egui::TextEdit::multiline(source)
                    .code_editor()
                    .desired_rows(4)
                    .desired_width(f32::INFINITY),
            );
        }
    }
}

fn behaviors(ui: &mut egui::Ui, editor: &mut Editor, node: &Node) {
    let mut list = node.behaviors.clone();
    section(ui, "Behaviors", |ui| {
        let mut remove = None;
        for (i, b) in list.iter_mut().enumerate() {
            ui.push_id(("behavior", i), |ui| {
                ui.group(|ui| {
                    ui.horizontal(|ui| {
                        ui.strong(b.kind());
                        if ui.small_button("✖").clicked() {
                            remove = Some(i);
                        }
                    });
                    behavior_fields(ui, editor, node, b);
                });
            });
        }
        if let Some(i) = remove {
            list.remove(i);
        }
        ui.menu_button("➕ Add behavior", |ui| {
            let other = editor
                .scene()
                .nodes()
                .find(|n| n.behavior("player").is_some())
                .map(|n| n.name.clone())
                .unwrap_or_default();
            let options = [
                Behavior::Player {
                    speed: 5.0,
                    jump: 1.5,
                },
                Behavior::Collect { points: 1 },
                Behavior::Hazard,
                Behavior::Goal,
                Behavior::Spin {
                    speed: Vec3::new(0.0, 90.0, 0.0),
                },
                Behavior::Move {
                    offset: Vec3::Y * 2.0,
                    period: 4.0,
                },
                Behavior::Patrol {
                    points: vec![node.transform.position + Vec3::X * 3.0],
                    speed: 2.0,
                },
                Behavior::Chase {
                    target: other.clone(),
                    speed: 2.0,
                },
                Behavior::Follow {
                    target: other.clone(),
                    offset: Vec3::new(0.0, 4.0, 8.0),
                },
                Behavior::LookAt { target: other },
                Behavior::Joint(Joint::default()),
                Behavior::Emit(Emitter::default()),
                Behavior::Script {
                    source: "function update(self, dt)\n  self.ry = self.ry + 90 * dt\nend".into(),
                },
            ];
            for option in options {
                if list.iter().all(|b| b.kind() != option.kind())
                    && ui.button(option.kind()).clicked()
                {
                    list.push(option);
                    ui.close();
                }
            }
        });
    });
    editor.update_node(node.id, "behaviors", |n| n.behaviors = list);
}

fn meaning(ui: &mut egui::Ui, editor: &mut Editor, node: &Node) {
    let id = node.id;
    egui::CollapsingHeader::new(RichText::new("Meaning (for search and AI)").strong()).show(
        ui,
        |ui| {
            ui.weak("Tags, comma separated");
            if let Some(tags) = text(ui, ("tags", id), &node.tags.join(","), "chair, wood") {
                let tags: Vec<String> = tags
                    .split(',')
                    .map(|t| t.trim().to_owned())
                    .filter(|t| !t.is_empty())
                    .collect();
                editor.update_node(id, "tags", |n| n.tags = tags);
                editor.end_drag();
            }
            ui.weak("Description");
            if let Some(description) =
                text(ui, ("description", id), &node.description, "what is it?")
            {
                editor.update_node(id, "description", |n| n.description = description);
                editor.end_drag();
            }
        },
    );
}

fn scene(ui: &mut egui::Ui, editor: &mut Editor) {
    let current = editor.scene();
    let (scene, name) = (current.id, current.name.clone());
    let mut environment = current.environment;
    ui.heading("Scene");
    ui.weak("Nothing selected. Click an object to edit it.");
    let mut new_name = None;
    ui.horizontal(|ui| {
        ui.label("name");
        new_name = text(ui, ("scene-name", scene), &name, "scene");
    });
    section(ui, "Environment", |ui| {
        color(ui, "sky", &mut environment.sky_top);
        color(ui, "horizon", &mut environment.sky_horizon);
        ui.add(Slider::new(&mut environment.ambient, 0.0..=2.0).text("ambient light"));
        ui.add(Slider::new(&mut environment.fog, 0.0..=0.5).text("fog"))
            .on_hover_text("haze with light shafts (path traced)");
        ui.add(Slider::new(&mut environment.gravity, 0.0..=30.0).text("gravity"));
        ui.weak("wind (m/s, moves cloth and particles)");
        let mut wind = Vec3::from(environment.wind);
        vector(ui, &mut wind, 0.1);
        environment.wind = wind.to_array();
    });
    if environment != editor.scene().environment || new_name.is_some() {
        let result = editor.apply_merged(
            &format!("environment:{scene}"),
            "scene settings",
            Command::SetSceneInfo {
                scene,
                name: new_name.unwrap_or(name),
                environment,
            },
        );
        editor.report(result);
    }
}
