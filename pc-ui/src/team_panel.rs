//! The Team tab: share this project, join someone's, and see who is here.

use eframe::egui::{self, Color32, RichText};
use ultimate_engine_collab::protocol::DEFAULT_PORT;
use ultimate_engine_collab::{Peer, Role};

use crate::editor::Editor;
use crate::team::{Status, TeamSession, split_invite};

/// What the app should do; dialogs and confirmations belong there.
#[derive(Clone, Debug, PartialEq)]
pub enum TeamRequest {
    Share {
        port: u16,
        local_only: bool,
        name: String,
    },
    Join {
        address: String,
        name: String,
        key: String,
    },
    Leave,
}

pub struct TeamForm {
    address: String,
    name: String,
    key: String,
    port: u16,
    local_only: bool,
}

impl Default for TeamForm {
    fn default() -> Self {
        let variable = |names: &[&str]| names.iter().find_map(|n| std::env::var(n).ok());
        Self {
            address: String::new(),
            name: variable(&["UE_TEAM_NAME", "USERNAME", "USER"]).unwrap_or_default(),
            key: variable(&["UE_TEAM_KEY"]).unwrap_or_default(),
            port: DEFAULT_PORT,
            local_only: false,
        }
    }
}

pub fn color(peer: &Peer) -> Color32 {
    let [r, g, b] = peer.color;
    Color32::from_rgb(r, g, b)
}

/// A coloured status dot; the default fonts lack a filled circle glyph.
fn dot(ui: &mut egui::Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), 4.5, color);
}

/// The names of the nodes a teammate has selected, briefly.
fn selection_text(editor: &Editor, peer: &Peer) -> String {
    let Some(scene) = peer.scene.and_then(|s| editor.world().scene(s)) else {
        return String::new();
    };
    let names: Vec<&str> = peer
        .selection
        .iter()
        .filter_map(|&id| scene.get(id).map(|n| n.name.as_str()))
        .collect();
    if names.is_empty() {
        return String::new();
    }
    let more = names.len().saturating_sub(4);
    let mut text = format!(
        "selected {}",
        names.iter().take(4).copied().collect::<Vec<_>>().join(", ")
    );
    if more > 0 {
        text += &format!(" +{more}");
    }
    if peer.scene != Some(editor.scene_id()) {
        text += &format!(" in {}", scene.name);
    }
    text
}

impl TeamForm {
    pub fn show(&mut self, ui: &mut egui::Ui, editor: &Editor) -> Option<TeamRequest> {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| match &editor.team {
                Some(team) => Self::session(ui, editor, team),
                None => self.connect(ui),
            })
            .inner
    }

    fn connect(&mut self, ui: &mut egui::Ui) -> Option<TeamRequest> {
        let mut request = None;
        let name_ok = !self.name.trim().is_empty();
        ui.horizontal(|ui| {
            ui.label("Your name");
            ui.add(egui::TextEdit::singleline(&mut self.name).desired_width(160.0));
        });
        ui.columns(2, |columns| {
            let ui = &mut columns[0];
            ui.strong("Share this project");
            ui.weak("Teammates edit it live with you; it saves as you work.");
            ui.horizontal(|ui| {
                ui.label("Port");
                ui.add(egui::DragValue::new(&mut self.port).range(1..=65535));
                ui.checkbox(&mut self.local_only, "only this computer")
                    .on_hover_text("For AI agents and tools on this machine");
            });
            if ui
                .add_enabled(name_ok, egui::Button::new("👥 Share"))
                .clicked()
            {
                request = Some(TeamRequest::Share {
                    port: self.port,
                    local_only: self.local_only,
                    name: self.name.trim().to_owned(),
                });
            }

            let ui = &mut columns[1];
            ui.strong("Join a team");
            egui::Grid::new("join").num_columns(2).show(ui, |ui| {
                ui.label("Invite or address");
                ui.add(
                    egui::TextEdit::singleline(&mut self.address)
                        .hint_text("ws://192.168.1.5:7878#key"),
                );
                ui.end_row();
                ui.label("Key");
                ui.add(
                    egui::TextEdit::singleline(&mut self.key)
                        .password(true)
                        .hint_text("not needed with an invite"),
                );
                ui.end_row();
            });
            let (address, invited) = split_invite(&self.address);
            let key = invited.unwrap_or(self.key.trim());
            let ready = name_ok && !address.is_empty() && !key.is_empty();
            if ui.add_enabled(ready, egui::Button::new("Join")).clicked() {
                request = Some(TeamRequest::Join {
                    address: address.to_owned(),
                    name: self.name.trim().to_owned(),
                    key: key.to_owned(),
                });
            }
        });
        request
    }

    fn session(ui: &mut egui::Ui, editor: &Editor, team: &TeamSession) -> Option<TeamRequest> {
        let mut request = None;
        ui.horizontal(|ui| {
            let (shade, text) = match &team.status {
                Status::Connecting => (Color32::YELLOW, "connecting…".to_owned()),
                Status::Online if team.hosting() => (
                    Color32::from_rgb(90, 200, 120),
                    "sharing this project".into(),
                ),
                Status::Online => (
                    Color32::from_rgb(90, 200, 120),
                    format!("connected to {}", team.url()),
                ),
                Status::Reconnecting(reason) => (
                    Color32::from_rgb(240, 120, 90),
                    format!("reconnecting ({reason}); your work is kept"),
                ),
            };
            dot(ui, shade);
            ui.label(text);
            if team.role == Role::View {
                ui.weak("view only");
            }
            let label = if team.hosting() {
                "Stop sharing"
            } else {
                "Leave"
            };
            if ui.button(label).clicked() {
                request = Some(TeamRequest::Leave);
            }
        });
        if let Some(invite) = &team.invite {
            ui.horizontal(|ui| {
                ui.label("Invite");
                let shown = invite.split('#').next().unwrap_or_default();
                ui.monospace(format!("{shown}#…"));
                if ui.button("📋 Copy invite").clicked() {
                    ui.ctx().copy_text(invite.clone());
                }
                ui.weak("contains the owner key; send it only to people who may edit");
            });
        }
        ui.separator();
        for peer in &team.peers {
            ui.horizontal(|ui| {
                dot(ui, color(peer));
                let mut name = RichText::new(&peer.name);
                if peer.id == team.me {
                    name = name.strong();
                }
                ui.label(name);
                if peer.id == team.me {
                    ui.weak("(you)");
                }
                if peer.role == Role::View {
                    ui.weak("view only");
                }
                ui.weak(selection_text(editor, peer));
            });
        }
        request
    }
}
