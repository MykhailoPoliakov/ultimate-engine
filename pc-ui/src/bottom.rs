//! Bottom panel: the command console, the AI assistant, a code editor and help.

use std::sync::mpsc::{Receiver, channel};

use eframe::egui::{self, Color32, Key, RichText};
use ultimate_engine_ai::assistant::{context, extract_script, system_prompt};
use ultimate_engine_ai::{Conversation, OpenAiCompatible, Provider, Step};
use ultimate_engine_core::Command;
use ultimate_engine_script::help;

use crate::editor::{Editor, Level};
use crate::team_panel::{TeamForm, TeamRequest};
use crate::timeline::Timeline;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    Console,
    Timeline,
    Assistant,
    Code,
    Help,
    Team,
}

struct Request {
    conversation: Conversation,
    reply: Receiver<Result<String, String>>,
    /// The project the request was made about.
    generation: u64,
}

struct Code {
    path: String,
    text: String,
    saved: String,
}

pub struct Bottom {
    pub tab: Tab,
    input: String,
    history: Vec<String>,
    recall: usize,
    base_url: String,
    model: String,
    key: String,
    prompt: String,
    pasted: String,
    running: Option<Request>,
    code: Option<Code>,
    topic: &'static str,
    timeline: Timeline,
    team: TeamForm,
}

fn environment(name: &str) -> String {
    std::env::var(name).unwrap_or_default()
}

impl Default for Bottom {
    fn default() -> Self {
        Self {
            tab: Tab::Console,
            input: String::new(),
            history: Vec::new(),
            recall: 0,
            base_url: environment("UE_AI_BASE_URL"),
            model: environment("UE_AI_MODEL"),
            key: environment("UE_AI_API_KEY"),
            prompt: String::new(),
            pasted: String::new(),
            running: None,
            code: None,
            topic: "",
            timeline: Timeline::default(),
            team: TeamForm::default(),
        }
    }
}

fn call(
    conversation: &Conversation,
    provider: OpenAiCompatible,
    ctx: egui::Context,
) -> Receiver<Result<String, String>> {
    let (sender, receiver) = channel();
    let system = conversation.system.clone();
    let messages = conversation.messages.clone();
    std::thread::spawn(move || {
        let _ = sender.send(provider.complete(&system, &messages));
        ctx.request_repaint();
    });
    receiver
}

impl Bottom {
    pub fn open_code(&mut self, editor: &Editor, path: &str) {
        let text = editor.world().source(path).unwrap_or_default().to_owned();
        self.code = Some(Code {
            path: path.to_owned(),
            saved: text.clone(),
            text,
        });
        self.tab = Tab::Code;
    }

    pub fn new_script(&mut self, editor: &Editor) {
        let path = (1..)
            .map(|i| format!("Source/Scripts/script_{i}.lua"))
            .find(|p| editor.world().source(p).is_none())
            .expect("unbounded names");
        self.code = Some(Code {
            path,
            text: "function update(self, dt)\n  self.ry = self.ry + 45 * dt\nend\n".into(),
            saved: String::new(),
        });
        self.tab = Tab::Code;
    }

    fn provider(&self) -> Option<OpenAiCompatible> {
        let (url, model) = (self.base_url.trim(), self.model.trim());
        (!url.is_empty() && !model.is_empty())
            .then(|| OpenAiCompatible::new(url, model, Some(self.key.trim().to_owned())))
    }

    /// Picks up replies from the model.
    pub fn poll(&mut self, editor: &mut Editor, ctx: &egui::Context) {
        let Some(request) = &mut self.running else {
            return;
        };
        let Ok(reply) = request.reply.try_recv() else {
            return;
        };
        if request.generation != editor.generation {
            editor.info("AI reply ignored: another project is open now");
            self.running = None;
            return;
        }
        let step = match reply {
            Ok(reply) => request.conversation.handle(&mut editor.session, &reply),
            Err(error) => Step::Failed(error),
        };
        editor.prune_selection();
        match step {
            Step::Continue => match self.provider() {
                Some(provider) => {
                    if let Some(request) = &mut self.running {
                        request.reply = call(&request.conversation, provider, ctx.clone());
                    }
                }
                None => self.running = None,
            },
            Step::Done(report) => {
                let spent = request.conversation.token_estimate();
                editor.info(format!("AI: {report}  (~{spent} tokens, Ctrl+Z undoes)"));
                self.running = None;
            }
            Step::Failed(error) => {
                editor.error(format!("AI: {error}"));
                self.running = None;
            }
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, editor: &mut Editor) -> Option<TeamRequest> {
        ui.horizontal(|ui| {
            for (tab, label) in [
                (Tab::Console, "⌨ Console"),
                (Tab::Timeline, "⏱ Timeline"),
                (Tab::Assistant, "✨ AI"),
                (Tab::Team, "👥 Team"),
                (Tab::Code, "📄 Code"),
                (Tab::Help, "❓ Help"),
            ] {
                ui.selectable_value(&mut self.tab, tab, label);
            }
            if self.running.is_some() {
                ui.spinner();
                ui.label("the model is working");
                if ui.button("Cancel").clicked() {
                    self.running = None;
                    editor.info("AI request cancelled");
                }
            }
        });
        ui.separator();
        // The viewport previews animations only while the timeline is open.
        if self.tab == Tab::Timeline && editor.game.is_none() {
            self.timeline.advance(ui.ctx(), editor);
            self.timeline.show(ui, editor);
            editor.preview = Some(self.timeline.playhead);
        } else {
            self.timeline.stop();
            editor.preview = None;
        }
        match self.tab {
            Tab::Timeline => {}
            Tab::Team => return self.team.show(ui, editor),
            Tab::Console => self.console(ui, editor),
            Tab::Assistant => self.assistant(ui, editor),
            Tab::Code => self.code(ui, editor),
            Tab::Help => self.help(ui),
        }
        None
    }

    fn log(ui: &mut egui::Ui, editor: &Editor, height: f32) {
        egui::ScrollArea::vertical()
            .id_salt("log")
            .max_height(height)
            .auto_shrink([false, false])
            .stick_to_bottom(true)
            .show(ui, |ui| {
                for (level, line) in &editor.log {
                    let text = match level {
                        Level::Input => RichText::new(format!("› {line}"))
                            .color(Color32::from_rgb(120, 180, 255)),
                        Level::Info => RichText::new(line),
                        Level::Error => RichText::new(line).color(Color32::from_rgb(255, 120, 110)),
                    };
                    ui.label(text.monospace());
                }
            });
    }

    fn console(&mut self, ui: &mut egui::Ui, editor: &mut Editor) {
        Self::log(ui, editor, ui.available_height() - 30.0);
        let response = ui.add(
            egui::TextEdit::singleline(&mut self.input)
                .hint_text("table desk at=0,0,0    ·    ls    ·    help")
                .font(egui::TextStyle::Monospace)
                .desired_width(f32::INFINITY),
        );
        if response.has_focus() {
            let up = ui.input(|i| i.key_pressed(Key::ArrowUp));
            let down = ui.input(|i| i.key_pressed(Key::ArrowDown));
            if up && self.recall > 0 {
                self.recall -= 1;
                self.input = self.history[self.recall].clone();
            } else if down && self.recall < self.history.len() {
                self.recall += 1;
                self.input = self.history.get(self.recall).cloned().unwrap_or_default();
            }
        }
        if response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
            let line = std::mem::take(&mut self.input);
            if !line.trim().is_empty() {
                editor.run(&line);
                self.history.push(line);
                self.recall = self.history.len();
            }
            response.request_focus();
        }
    }

    fn assistant(&mut self, ui: &mut egui::Ui, editor: &mut Editor) {
        ui.columns(2, |columns| {
            let ui = &mut columns[0];
            ui.label("Describe what to build or change:");
            ui.add(
                egui::TextEdit::multiline(&mut self.prompt)
                    .hint_text("a cosy reading corner with a sofa, a lamp and a bookshelf")
                    .desired_rows(3)
                    .desired_width(f32::INFINITY),
            );
            let provider = self.provider();
            ui.horizontal(|ui| {
                let ready =
                    provider.is_some() && self.running.is_none() && !self.prompt.trim().is_empty();
                let send = ui.add_enabled(ready, egui::Button::new("✨ Build"));
                if (send.clicked()
                    || ready && ui.input(|i| i.modifiers.command && i.key_pressed(Key::Enter)))
                    && let Some(provider) = provider
                {
                    let conversation = Conversation::new(&mut editor.session, self.prompt.trim());
                    editor.info(format!("AI request: {}", self.prompt.trim()));
                    let reply = call(&conversation, provider, ui.ctx().clone());
                    self.running = Some(Request {
                        conversation,
                        reply,
                        generation: editor.generation,
                    });
                }
                if ui
                    .button("📋 Copy for any chat AI")
                    .on_hover_text("Copies the instructions, scene and request")
                    .clicked()
                {
                    let system = system_prompt(&editor.session);
                    let scene = context(&mut editor.session);
                    ui.ctx().copy_text(format!(
                        "{system}\n\nScene:\n{scene}\n\nRequest: {}",
                        self.prompt
                    ));
                    editor.info("copied; paste the answer on the right");
                }
            });
            egui::CollapsingHeader::new("Model connection")
                .default_open(self.provider().is_none())
                .show(ui, |ui| {
                    ui.weak("Any OpenAI compatible server, local or hosted. Not saved to disk.");
                    egui::Grid::new("provider").num_columns(2).show(ui, |ui| {
                        ui.label("URL");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.base_url)
                                .hint_text("http://localhost:11434/v1"),
                        );
                        ui.end_row();
                        ui.label("Model");
                        ui.text_edit_singleline(&mut self.model);
                        ui.end_row();
                        ui.label("API key");
                        ui.add(egui::TextEdit::singleline(&mut self.key).password(true));
                        ui.end_row();
                    });
                });

            let ui = &mut columns[1];
            ui.label("Or paste a script or chat reply:");
            egui::ScrollArea::vertical()
                .id_salt("pasted")
                .max_height(ui.available_height() - 60.0)
                .show(ui, |ui| {
                    ui.add(
                        egui::TextEdit::multiline(&mut self.pasted)
                            .code_editor()
                            .desired_rows(5)
                            .desired_width(f32::INFINITY),
                    );
                });
            if ui.button("▶ Run it").clicked()
                && let Some(script) = extract_script(&self.pasted)
                && editor.run(script)
            {
                self.pasted.clear();
            }
            if let Some((level, line)) = editor.log.last() {
                let color = if *level == Level::Error {
                    Color32::from_rgb(255, 120, 110)
                } else {
                    ui.visuals().weak_text_color()
                };
                ui.label(RichText::new(line.lines().last().unwrap_or("")).color(color));
            }
        });
    }

    fn code(&mut self, ui: &mut egui::Ui, editor: &mut Editor) {
        let Some(code) = &mut self.code else {
            ui.label("Open a file from the Code list on the left, or start one:");
            if ui.button("➕ New script").clicked() {
                self.new_script(editor);
            }
            return;
        };
        let mut save = false;
        let mut close = false;
        let stored = editor.world().source(&code.path);
        // A teammate or another tool may change the file while it is open.
        if stored.is_some_and(|s| s != code.saved) && code.text == code.saved {
            code.saved = stored.unwrap_or_default().to_owned();
            code.text = code.saved.clone();
        }
        let conflict = stored.is_some_and(|s| s != code.saved);
        let mut reload = false;
        ui.horizontal(|ui| {
            ui.strong(&code.path);
            let changed = code.text != code.saved;
            let label = if conflict {
                "Overwrite their version"
            } else {
                "Save to project"
            };
            save = ui.add_enabled(changed, egui::Button::new(label)).clicked();
            close = ui.button("Close").clicked();
            if conflict {
                ui.colored_label(Color32::from_rgb(240, 170, 80), "changed by someone else");
                reload = ui.button("Load theirs").clicked();
            } else {
                ui.weak(format!("use it with script=@{}", code.path));
            }
        });
        if reload {
            code.saved = editor
                .world()
                .source(&code.path)
                .unwrap_or_default()
                .to_owned();
            code.text = code.saved.clone();
        }
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.add(
                    egui::TextEdit::multiline(&mut code.text)
                        .code_editor()
                        .desired_rows(8)
                        .desired_width(f32::INFINITY),
                );
            });
        if save {
            let result = editor.apply(
                "edit code",
                Command::PutSource {
                    path: code.path.clone(),
                    text: code.text.clone(),
                },
            );
            if editor.report(result).is_some() {
                code.saved = code.text.clone();
            }
        }
        if close {
            self.code = None;
        }
    }

    fn help(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            for (topic, label) in [
                ("", "Start"),
                ("shapes", "Shapes"),
                ("edit", "Editing"),
                ("materials", "Materials"),
                ("game", "Games"),
                ("anim", "Animation"),
                ("lang", "Language"),
                ("query", "Queries"),
            ] {
                ui.selectable_value(&mut self.topic, topic, label);
            }
        });
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let topic = (!self.topic.is_empty()).then_some(self.topic);
                ui.label(RichText::new(help(topic)).monospace());
            });
    }
}
