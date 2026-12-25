//! Bottom tab for keyframe animation: playback, scrubbing and a lane of keys per
//! animated node.

use eframe::egui::{self, Align2, Color32, CursorIcon, DragValue, FontId, Rect, Sense, Stroke};
use ultimate_engine_core::animation::{self, Animation, Playback};
use ultimate_engine_core::{Behavior, NodeId};

use crate::editor::Editor;

const LABEL_WIDTH: f32 = 140.0;
const ROW: f32 = 18.0;
/// Pointer distance in pixels that snaps to a key.
const SNAP: f32 = 6.0;
const KEY: Color32 = Color32::from_rgb(240, 190, 60);
const PLAYHEAD: Color32 = Color32::from_rgb(90, 160, 255);

#[derive(Default)]
pub struct Timeline {
    pub playhead: f32,
    pub playing: bool,
}

fn hundredths(t: f32) -> f32 {
    (t * 100.0).round() / 100.0
}

/// Seconds shown across the track: the clip plus room to extend it.
fn span(duration: f32) -> f32 {
    (duration * 1.25).max(4.0).ceil()
}

/// The time under the pointer, snapped to a nearby key.
fn time_at(x: f32, track: Rect, length: f32, keys: impl Iterator<Item = f32>) -> f32 {
    let scale = track.width() / length;
    let time = ((x - track.left()) / scale).clamp(0.0, length);
    keys.map(|k| (k, (k - time).abs() * scale))
        .filter(|(_, distance)| *distance <= SNAP)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map_or_else(|| hundredths(time), |(k, _)| k)
}

fn x_of(time: f32, track: Rect, length: f32) -> f32 {
    track.left() + time / length * track.width()
}

impl Timeline {
    /// Advances playback; call once per frame while the tab is open.
    pub fn advance(&mut self, ctx: &egui::Context, editor: &Editor) {
        if !self.playing {
            return;
        }
        let duration = animation::scene_duration(editor.scene());
        if duration <= 0.0 {
            self.playing = false;
            return;
        }
        // One full ping-pong of the longest clip, so every mode plays out.
        self.playhead = (self.playhead + ctx.input(|i| i.stable_dt).min(0.1)) % (2.0 * duration);
        ctx.request_repaint();
    }

    pub fn stop(&mut self) {
        if self.playing {
            self.playing = false;
            self.playhead = hundredths(self.playhead);
        }
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, editor: &mut Editor) {
        ui.horizontal(|ui| {
            if ui
                .button(if self.playing { "⏸" } else { "▶" })
                .on_hover_text("Preview the animations")
                .clicked()
            {
                if self.playing {
                    self.stop();
                } else {
                    self.playing = true;
                }
            }
            if ui.button("⏮").clicked() {
                self.playing = false;
                self.playhead = 0.0;
            }
            if ui
                .add(
                    DragValue::new(&mut self.playhead)
                        .speed(0.02)
                        .range(0.0..=3600.0)
                        .max_decimals(2)
                        .suffix(" s"),
                )
                .changed()
            {
                self.playing = false;
            }
            ui.separator();
            let selected = !editor.selection.is_empty();
            if ui
                .add_enabled(selected, egui::Button::new("⏺ Add key"))
                .on_hover_text("Key the selection at the playhead (K in the viewport)")
                .clicked()
            {
                self.stop();
                editor.add_key(self.playhead);
            }
            if ui
                .add_enabled(selected, egui::Button::new("✖ Delete key"))
                .clicked()
            {
                self.stop();
                editor.delete_keys(self.playhead);
            }
            let primary = editor.primary().and_then(|id| {
                let node = editor.node(id)?;
                Some((id, animation::of(&node.behaviors)?.clone()))
            });
            if let Some((id, mut a)) = primary {
                ui.separator();
                for mode in [Playback::Loop, Playback::Once, Playback::PingPong] {
                    ui.selectable_value(&mut a.playback, mode, mode.name());
                }
                ui.checkbox(&mut a.linear, "linear");
                set_animation(editor, id, a);
            }
        });
    }

    pub fn show(&mut self, ui: &mut egui::Ui, editor: &mut Editor) {
        self.toolbar(ui, editor);
        let lanes: Vec<(NodeId, String, Animation)> = editor
            .scene()
            .nodes()
            .filter_map(|n| {
                let a = animation::of(&n.behaviors)?;
                Some((n.id, n.name.clone(), a.clone()))
            })
            .collect();
        let length = span(animation::scene_duration(editor.scene())).max(self.playhead.ceil());
        let times: Vec<f32> = lanes
            .iter()
            .flat_map(|(_, _, a)| a.keys.iter().map(|k| k.time))
            .collect();
        let mut scrubbed = None;

        let width = ui.available_width();
        let (ruler, response) =
            ui.allocate_exact_size(egui::vec2(width, ROW), Sense::click_and_drag());
        let track = ruler.with_min_x(ruler.left() + LABEL_WIDTH);
        if let Some(p) = response.interact_pointer_pos() {
            scrubbed = Some(time_at(p.x, track, length, times.iter().copied()));
        }
        response.on_hover_cursor(CursorIcon::ResizeHorizontal);
        let step = [0.5, 1.0, 2.0, 5.0, 10.0, 30.0, 60.0]
            .into_iter()
            .find(|s| track.width() / length * s >= 40.0)
            .unwrap_or(300.0);
        let painter = ui.painter_at(ruler);
        let weak = ui.visuals().weak_text_color();
        let mut tick = 0.0;
        while tick <= length {
            let x = x_of(tick, track, length);
            painter.vline(
                x,
                ruler.bottom() - 5.0..=ruler.bottom(),
                Stroke::new(1.0_f32, weak),
            );
            painter.text(
                egui::pos2(x + 2.0, ruler.top()),
                Align2::LEFT_TOP,
                format!("{tick}s"),
                FontId::proportional(10.5),
                weak,
            );
            tick += step;
        }

        egui::ScrollArea::vertical()
            .id_salt("lanes")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if lanes.is_empty() {
                    ui.weak(
                        "No animations yet. Select an object, then ⏺ Add key at two times \
                         and move it in between.",
                    );
                }
                for (id, name, a) in &lanes {
                    let (row, response) =
                        ui.allocate_exact_size(egui::vec2(width, ROW), Sense::click_and_drag());
                    let track = row.with_min_x(row.left() + LABEL_WIDTH);
                    let selected = editor.selection.contains(id);
                    let painter = ui.painter_at(row);
                    if selected {
                        painter.rect_filled(
                            row,
                            2.0,
                            ui.visuals().selection.bg_fill.gamma_multiply(0.35),
                        );
                    }
                    painter.text(
                        row.left_center() + egui::vec2(4.0, 0.0),
                        Align2::LEFT_CENTER,
                        name,
                        FontId::proportional(12.0),
                        ui.visuals().text_color(),
                    );
                    for key in &a.keys {
                        let c = egui::pos2(x_of(key.time, track, length), row.center().y);
                        let r = 5.0;
                        let diamond = [(0.0, -r), (r, 0.0), (0.0, r), (-r, 0.0)]
                            .map(|(x, y)| c + egui::vec2(x, y));
                        painter.add(egui::Shape::convex_polygon(
                            diamond.to_vec(),
                            KEY,
                            Stroke::NONE,
                        ));
                    }
                    painter.vline(
                        x_of(self.playhead, track, length),
                        row.y_range(),
                        Stroke::new(1.5_f32, PLAYHEAD),
                    );
                    if let Some(p) = response.interact_pointer_pos() {
                        if response.clicked() || response.drag_started() {
                            editor.selection = vec![*id];
                        }
                        if p.x >= track.left() {
                            let keys = a.keys.iter().map(|k| k.time);
                            scrubbed = Some(time_at(p.x, track, length, keys));
                        }
                    }
                }
            });

        if let Some(time) = scrubbed {
            self.playing = false;
            self.playhead = time;
        }
        ui.painter_at(ruler).vline(
            x_of(self.playhead, track, length),
            ruler.y_range(),
            Stroke::new(2.0_f32, PLAYHEAD),
        );
    }
}

fn set_animation(editor: &mut Editor, id: NodeId, animation: Animation) {
    editor.update_node(id, "animation", |node| {
        for behavior in &mut node.behaviors {
            if let Behavior::Animate(a) = behavior {
                *a = animation;
                break;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrubbing_snaps_to_keys() {
        let track = Rect::from_min_max(egui::pos2(100.0, 0.0), egui::pos2(500.0, 10.0));
        assert_eq!(time_at(203.0, track, 4.0, [1.005].into_iter()), 1.005);
        assert_eq!(time_at(300.0, track, 4.0, [1.0].into_iter()), 2.0);
        assert_eq!(time_at(0.0, track, 4.0, std::iter::empty()), 0.0);
    }
}
