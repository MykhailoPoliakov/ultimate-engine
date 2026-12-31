//! A Model Context Protocol server over stdio, so any MCP client can build
//! scenes and games. Four small tools keep the standing token cost low; the
//! language itself is learned on demand through `help`.

use std::io::{BufRead, Write};
use std::path::{Component, Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use ultimate_engine_collab::Remote;
use ultimate_engine_core::{Project, World};
use ultimate_engine_render::{RenderMode, TraceSettings};
use ultimate_engine_script::Session;

use crate::preview::{Preview, Shot};

const PROTOCOL: &str = "2025-06-18";
const INSTRUCTIONS: &str = "Build 3D scenes and games with `run` (a compact line based language; \
start with `help`, list generators with `defs`). Use `ls`, `info`, `summary`, `collisions` and \
`sim` inside `run` to inspect cheaply; use `view` only when you need to see it. Changes to an \
opened project are saved automatically.";

pub struct Server {
    session: Session,
    project: Option<Project>,
    /// Set while working on a team server instead of a local project.
    team: Option<Box<Remote>>,
    /// Projects may only be opened and saved below this folder.
    root: PathBuf,
    preview: Preview,
}

fn tools() -> Value {
    json!([
        {
            "name": "run",
            "description": "Run engine script: create/edit the scene or query it. Atomic, undoable. 'help' explains.",
            "inputSchema": {
                "type": "object",
                "properties": { "script": { "type": "string" } },
                "required": ["script"]
            }
        },
        {
            "name": "view",
            "description": "Render the scene to an image.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "from": { "enum": ["iso", "persp", "front", "back", "left", "right", "top", "camera"] },
                    "mode": { "enum": ["shaded", "path", "ids", "wire", "normals", "physics"], "description": "ids colours each object and names the colours; path is photorealistic (slower); physics outlines colliders and joints" },
                    "target": { "type": "string", "description": "node or tag to frame" },
                    "size": { "type": "integer", "description": "width in pixels, default 512" },
                    "time": { "type": "number", "description": "seconds into the animations" },
                    "sim": { "type": "number", "description": "play physics this many seconds first" },
                    "samples": { "type": "integer", "description": "path mode quality, default 64" }
                }
            }
        },
        {
            "name": "open",
            "description": "Open a project (folder or .ult), creating it if missing.",
            "inputSchema": {
                "type": "object",
                "properties": { "path": { "type": "string" } },
                "required": ["path"]
            }
        },
        {
            "name": "save",
            "description": "Save to the open project, or to a new path.",
            "inputSchema": {
                "type": "object",
                "properties": { "path": { "type": "string" } }
            }
        }
    ])
}

fn text(message: impl Into<String>) -> Value {
    json!({ "type": "text", "text": message.into() })
}

impl Server {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            session: Session::new(World::new("untitled")),
            project: None,
            team: None,
            root: root.into(),
            preview: Preview::default(),
        }
    }

    /// Works on a team server's project: edits are shared live.
    pub fn join(&mut self, address: &str, name: &str, key: &str) -> Result<(), String> {
        let (remote, world) = Remote::join(address, name, key)?;
        self.session = Session::new(world);
        self.project = None;
        self.team = Some(Box::new(remote));
        Ok(())
    }

    /// Picks up what teammates did since the last call.
    fn catch_up(&mut self) -> Result<(), String> {
        if let Some(team) = &mut self.team {
            team.refresh(&mut self.session.world)?;
            team.forget_stale(&mut self.session.history);
            self.session.refresh();
        }
        Ok(())
    }

    pub fn session(&self) -> &Session {
        &self.session
    }

    fn inside(&self, path: &str) -> Result<PathBuf, String> {
        let relative = Path::new(path);
        let plain = !path.is_empty()
            && relative
                .components()
                .all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
        if !plain {
            return Err(format!(
                "use a relative path inside {}",
                self.root.display()
            ));
        }
        Ok(self.root.join(relative))
    }

    /// Opens `path`, or starts a new project there.
    pub fn open(&mut self, path: PathBuf) -> Result<String, String> {
        if Project::exists(&path) {
            let (project, world) = Project::open(&path).map_err(|e| e.to_string())?;
            self.session = Session::new(world);
            self.project = Some(project);
            Ok(format!(
                "opened {}\n{}",
                path.display(),
                self.session
                    .run("summary")
                    .map_err(|e| e.to_string())?
                    .text()
            ))
        } else {
            let name = path
                .file_stem()
                .and_then(|n| n.to_str())
                .unwrap_or("untitled");
            self.session = Session::new(World::new(name));
            let mut project = Project::new(&path);
            project
                .save(&self.session.world, false)
                .map_err(|e| e.to_string())?;
            self.project = Some(project);
            Ok(format!("created {}", path.display()))
        }
    }

    fn save(&mut self) -> Result<(), String> {
        if let Some(team) = &mut self.team {
            let result = team.commit(&mut self.session.world);
            team.forget_stale(&mut self.session.history);
            self.session.refresh();
            return result;
        }
        match &mut self.project {
            Some(project) => project
                .save(&self.session.world, false)
                .map_err(|e| format!("not saved: {e}; `open` again to reload")),
            None => Ok(()),
        }
    }

    fn call(&mut self, name: &str, arguments: &Value) -> Result<Vec<Value>, String> {
        self.catch_up()?;
        let string = |key: &str| arguments.get(key).and_then(Value::as_str);
        match name {
            "run" => {
                let script = string("script").ok_or("run needs a script")?;
                let changes = self.session.history.changes();
                let report = self.session.run(script).map_err(|e| e.to_string())?;
                let mut out = report.text();
                if self.session.history.changes() != changes
                    && let Err(error) = self.save()
                {
                    out = format!("{out}\n{error}");
                }
                Ok(vec![text(out)])
            }
            "view" => {
                let width = arguments
                    .get("size")
                    .and_then(Value::as_u64)
                    .unwrap_or(512)
                    .clamp(64, 1600) as u32;
                let traced = string("mode") == Some("path");
                let physics = string("mode") == Some("physics");
                let mode = match string("mode") {
                    Some("path" | "physics") | None => RenderMode::Shaded,
                    Some(m) => RenderMode::parse(m)
                        .ok_or("mode is shaded, path, ids, wire, normals or physics")?,
                };
                let number = |key: &str| arguments.get(key).and_then(Value::as_f64);
                let samples = arguments
                    .get("samples")
                    .and_then(Value::as_u64)
                    .unwrap_or(64)
                    .clamp(1, 4096) as u32;
                let shot = Shot {
                    from: string("from").unwrap_or("iso").to_owned(),
                    mode,
                    target: string("target").map(str::to_owned),
                    width,
                    height: width * 3 / 4,
                    time: number("time").map(|t| t as f32),
                    trace: traced.then(|| (samples, TraceSettings::default())),
                    sim: number("sim").map(|t| t as f32),
                    physics,
                };
                let (image, legend) = self.preview.capture(&self.session, &shot)?;
                let mut content = vec![json!({
                    "type": "image",
                    "data": STANDARD.encode(image.png()?),
                    "mimeType": "image/png"
                })];
                if !legend.is_empty() {
                    content.push(text(legend));
                }
                Ok(content)
            }
            "open" if self.team.is_some() => {
                Err("this session works on a team server; the project is already open".into())
            }
            "open" => {
                let path = self.inside(string("path").ok_or("open needs a path")?)?;
                Ok(vec![text(self.open(path)?)])
            }
            "save" if self.team.is_some() => {
                self.save()?;
                Ok(vec![text("the team server saves automatically")])
            }
            "save" => {
                match string("path") {
                    Some(path) => {
                        let path = self.inside(path)?;
                        let source = self.project.as_ref().map(|p| p.root().to_path_buf());
                        let project =
                            Project::save_as(&self.session.world, source.as_deref(), &path, false)
                                .map_err(|e| e.to_string())?;
                        self.project = Some(project);
                    }
                    None if self.project.is_none() => {
                        return Err("nothing is open; give a path".into());
                    }
                    None => self.save()?,
                }
                Ok(vec![text("saved")])
            }
            other => Err(format!("unknown tool {other}")),
        }
    }

    /// Handles one JSON-RPC message; notifications get no answer.
    pub fn handle(&mut self, message: &str) -> Option<String> {
        let reply = |id: Value, body: Value| {
            let mut out = json!({ "jsonrpc": "2.0", "id": id });
            if let (Some(out), Some(body)) = (out.as_object_mut(), body.as_object()) {
                out.extend(body.clone());
            }
            Some(out.to_string())
        };
        let failure =
            |code: i32, message: &str| json!({ "error": { "code": code, "message": message } });
        let Ok(request) = serde_json::from_str::<Value>(message) else {
            return reply(Value::Null, failure(-32700, "parse error"));
        };
        let id = request.get("id").cloned();
        let Some(method) = request.get("method").and_then(Value::as_str) else {
            // Responses from the client need nothing from us.
            return None;
        };
        let id = id?;
        let params = request.get("params").cloned().unwrap_or(Value::Null);
        let body = match method {
            "initialize" => json!({ "result": {
                "protocolVersion": params.get("protocolVersion").and_then(Value::as_str).unwrap_or(PROTOCOL),
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "ultimate-engine", "version": env!("CARGO_PKG_VERSION") },
                "instructions": INSTRUCTIONS
            }}),
            "ping" => json!({ "result": {} }),
            "tools/list" => json!({ "result": { "tools": tools() } }),
            "tools/call" => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let arguments = params.get("arguments").cloned().unwrap_or(json!({}));
                let (content, is_error) = match self.call(name, &arguments) {
                    Ok(content) => (content, false),
                    // Tool failures are results, so the model can read and fix them.
                    Err(error) => (vec![text(error)], true),
                };
                json!({ "result": { "content": content, "isError": is_error } })
            }
            _ => failure(-32601, "method not found"),
        };
        reply(id, body)
    }

    /// Serves newline delimited messages until the input closes.
    pub fn serve(&mut self, input: impl BufRead, mut output: impl Write) -> std::io::Result<()> {
        for line in input.lines() {
            let line = line?;
            let line = line.trim_start_matches('\u{feff}').trim();
            if line.is_empty() {
                continue;
            }
            if let Some(response) = self.handle(line) {
                writeln!(output, "{response}")?;
                output.flush()?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(server: &mut Server, id: u32, name: &str, arguments: Value) -> Value {
        let request = json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": {"name": name, "arguments": arguments}});
        serde_json::from_str(&server.handle(&request.to_string()).unwrap()).unwrap()
    }

    #[test]
    fn a_client_can_build_inspect_and_persist_a_scene() {
        let root =
            std::env::temp_dir().join(format!("ue-mcp-{}", ultimate_engine_core::SceneId::new()));
        std::fs::create_dir_all(&root).unwrap();
        let mut server = Server::new(&root);
        let mut output = Vec::new();
        let input = concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
            "\nnot json\n",
            r#"{"jsonrpc":"2.0","id":3,"method":"nope"}"#,
            "\n",
        );
        server.serve(input.as_bytes(), &mut output).unwrap();
        let replies: Vec<Value> = String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(replies.len(), 4);
        assert_eq!(replies[0]["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(replies[1]["result"]["tools"].as_array().unwrap().len(), 4);
        assert_eq!(replies[2]["error"]["code"], -32700);
        assert_eq!(replies[3]["error"]["code"], -32601);

        call(&mut server, 4, "open", json!({"path": "game.ult"}));
        let done = call(&mut server, 5, "run", json!({"script": "table t"}));
        assert_eq!(done["result"]["isError"], false);
        let bad = call(&mut server, 6, "run", json!({"script": "tabel t"}));
        assert_eq!(bad["result"]["isError"], true);
        let escape = call(&mut server, 7, "open", json!({"path": "../x.ult"}));
        assert_eq!(escape["result"]["isError"], true);
        // Changes were saved without being asked.
        let (_, world) = Project::open(root.join("game.ult")).unwrap();
        assert_eq!(world.scenes().next().unwrap().len(), 6);

        let picture = call(&mut server, 8, "view", json!({"mode": "ids", "size": 128}));
        let content = &picture["result"]["content"];
        if picture["result"]["isError"] == false {
            assert!(content[0]["data"].as_str().unwrap().starts_with("iVBOR"));
            assert_eq!(content[1]["text"], "red=t");
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
