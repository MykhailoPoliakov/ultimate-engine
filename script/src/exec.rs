//! Executes statements against a world as one undoable transaction.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;

use glam::{Mat4, Quat, Vec3};
use ultimate_engine_core::animation::{self, Keyframe, Playback};
use ultimate_engine_core::material::to_hex;
use ultimate_engine_core::math::degrees_from_quat;
use ultimate_engine_core::world::DEFAULT_SMOOTH_ANGLE;
use ultimate_engine_core::{
    Asset, AssetId, Behavior, Camera, Command, History, Light, LightKind, Material, MaterialId,
    MeshCache, Node, NodeId, NodeKind, Scene, SceneId, Transform, World,
};

use crate::args::{self, Args, Surface, closest};
use crate::syntax::{Scope, Token, number, tokenize};

const MAX_STATEMENTS: u32 = 50_000;
const MAX_NODES: usize = 20_000;
const MAX_DEPTH: u32 = 16;
const PRELUDE: &str = include_str!("prelude.ues");

pub const VERBS: &[&str] = &[
    "box",
    "sphere",
    "cylinder",
    "cone",
    "capsule",
    "torus",
    "plane",
    "wedge",
    "lathe",
    "extrude",
    "tube",
    "bezier",
    "blob",
    "light",
    "camera",
    "group",
    "set",
    "key",
    "move",
    "rotate",
    "resize",
    "delete",
    "dup",
    "copy",
    "ring",
    "parent",
    "rename",
    "mat",
    "env",
    "scene",
    "project",
    "scatter",
    "grid",
    "for",
    "def",
    "let",
    "seed",
    "code",
    "ls",
    "info",
    "find",
    "summary",
    "bounds",
    "collisions",
    "raycast",
    "mats",
    "scenes",
    "defs",
    "sources",
    "sim",
    "settle",
    "stats",
    "undo",
    "redo",
    "help",
    "export",
];

#[derive(Debug, Clone, PartialEq)]
pub struct ScriptError {
    pub line: usize,
    pub message: String,
}

impl fmt::Display for ScriptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for ScriptError {}

#[derive(Debug, Clone)]
pub(crate) struct Statement {
    pub line: usize,
    pub tokens: Vec<Token>,
    pub body: Vec<Statement>,
    /// Verbatim lines of a `code` block.
    pub code: Option<String>,
}

impl Statement {
    pub fn verb(&self) -> &str {
        self.tokens.first().map_or("", |t| t.text.as_str())
    }
}

/// Splits a script into statements, nesting `def`, `for` and `code` blocks.
pub(crate) fn parse(source: &str) -> Result<Vec<Statement>, ScriptError> {
    let mut lines = source.lines().enumerate().map(|(i, l)| (i + 1, l));
    block(&mut lines, None, 0)
}

fn block<'a>(
    lines: &mut impl Iterator<Item = (usize, &'a str)>,
    opened: Option<usize>,
    depth: usize,
) -> Result<Vec<Statement>, ScriptError> {
    let mut statements = Vec::new();
    while let Some((line, text)) = lines.next() {
        let tokens = tokenize(text).map_err(|message| ScriptError { line, message })?;
        let Some(verb) = tokens.first().map(|t| t.text.clone()) else {
            continue;
        };
        let mut statement = Statement {
            line,
            tokens,
            body: Vec::new(),
            code: None,
        };
        match verb.as_str() {
            "end" if opened.is_some() => return Ok(statements),
            "end" => {
                return Err(ScriptError {
                    line,
                    message: "'end' without 'def' or 'for'".into(),
                });
            }
            "def" | "for" => {
                if depth > 16 {
                    return Err(ScriptError {
                        line,
                        message: "blocks are nested too deeply".into(),
                    });
                }
                statement.body = block(lines, Some(line), depth + 1)?;
            }
            "code" => {
                let mut code = String::new();
                loop {
                    let Some((_, text)) = lines.next() else {
                        return Err(ScriptError {
                            line,
                            message: "'code' block needs 'endcode'".into(),
                        });
                    };
                    if text.trim() == "endcode" {
                        break;
                    }
                    code.push_str(text);
                    code.push('\n');
                }
                statement.code = Some(code);
            }
            _ => {}
        }
        statements.push(statement);
    }
    match opened {
        Some(line) => Err(ScriptError {
            line,
            message: "block is missing 'end'".into(),
        }),
        None => Ok(statements),
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Definition {
    pub params: Vec<(String, String)>,
    pub body: Arc<Vec<Statement>>,
}

fn definition(statement: &Statement) -> Result<(String, Definition), String> {
    let name = statement
        .tokens
        .get(1)
        .map(|t| t.text.clone())
        .ok_or("def needs a name")?;
    if VERBS.contains(&name.as_str()) {
        return Err(format!("'{name}' is already a command"));
    }
    let params = statement.tokens[2..]
        .iter()
        .map(|t| {
            t.text
                .split_once('=')
                .map(|(k, v)| (k.to_owned(), v.to_owned()))
                .ok_or_else(|| format!("def parameters need defaults: {}=1", t.text))
        })
        .collect::<Result<_, _>>()?;
    Ok((
        name,
        Definition {
            params,
            body: Arc::new(statement.body.clone()),
        },
    ))
}

/// Top level `def` blocks of a source file.
fn definitions_in(source: &str) -> BTreeMap<String, Definition> {
    parse(source)
        .unwrap_or_default()
        .iter()
        .filter(|s| s.verb() == "def")
        .filter_map(|s| definition(s).ok())
        .collect()
}

/// What a script did.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Report {
    /// Answers to queries, in order.
    pub output: Vec<String>,
    /// Names of new top level things.
    pub created: Vec<String>,
    pub nodes_created: usize,
    pub changed: usize,
    pub removed: usize,
}

impl Report {
    /// Compact text for consoles and AI agents.
    pub fn text(&self) -> String {
        let mut lines = self.output.clone();
        let mut summary = Vec::new();
        if self.nodes_created > 0 {
            let mut names = self.created.iter().take(8).cloned().collect::<Vec<_>>();
            if self.created.len() > 8 {
                names.push(format!("+{} more", self.created.len() - 8));
            }
            summary.push(format!(
                "+{} nodes: {}",
                self.nodes_created,
                names.join(", ")
            ));
        }
        if self.changed > 0 {
            summary.push(format!("~{} changed", self.changed));
        }
        if self.removed > 0 {
            summary.push(format!("-{} removed", self.removed));
        }
        if !summary.is_empty() {
            lines.push(format!("ok {}", summary.join("; ")));
        } else if lines.is_empty() {
            lines.push("ok".to_owned());
        }
        lines.join("\n")
    }
}

/// Bookkeeping for one script.
#[derive(Default)]
pub(crate) struct Run {
    pub inverses: Vec<Command>,
    pub report: Report,
    pub scope: Scope,
    /// Parent for new nodes inside a `def` instance.
    group: Option<NodeId>,
    statements: u32,
    depth: u32,
    /// Assets that may no longer be used.
    orphans: BTreeSet<AssetId>,
}

/// An editing session on a world: the scripting front door for consoles,
/// tools and AI agents.
pub struct Session {
    pub world: World,
    pub history: History,
    pub scene: SceneId,
    pub(crate) cache: MeshCache,
    definitions: BTreeMap<String, Definition>,
    prelude: BTreeMap<String, Definition>,
}

impl Session {
    pub fn new(mut world: World) -> Self {
        let scene = world.default_scene().unwrap_or_else(|| {
            let scene = Scene::new("main");
            let id = scene.id;
            world
                .apply(Command::AddScene {
                    scene: Box::new(scene),
                    index: None,
                })
                .expect("an empty scene is valid");
            id
        });
        Self {
            world,
            history: History::default(),
            scene,
            cache: MeshCache::default(),
            definitions: BTreeMap::new(),
            prelude: definitions_in(PRELUDE),
        }
    }

    pub fn current_scene(&self) -> &Scene {
        self.world
            .scene(self.scene)
            .expect("the session scene is kept valid")
    }

    /// Keeps the current scene valid after external edits or undo.
    pub fn refresh(&mut self) {
        if self.world.scene(self.scene).is_none()
            && let Some(scene) = self.world.default_scene()
        {
            self.scene = scene;
        }
    }

    /// Every reusable generator, by name with its parameters.
    pub fn generators(&self) -> Vec<(String, Vec<(String, String)>)> {
        let mut all = self.prelude.clone();
        for (_, text) in self.world.sources().filter(|(p, _)| p.ends_with(".ues")) {
            all.extend(definitions_in(text));
        }
        all.extend(self.definitions.clone());
        all.into_iter().map(|(n, d)| (n, d.params)).collect()
    }

    fn lookup(&self, name: &str) -> Option<Definition> {
        if let Some(d) = self.definitions.get(name) {
            return Some(d.clone());
        }
        self.world
            .sources()
            .filter(|(p, _)| p.ends_with(".ues"))
            .find_map(|(_, text)| definitions_in(text).remove(name))
            .or_else(|| self.prelude.get(name).cloned())
    }

    /// Runs a script. Either every statement applies or nothing changes.
    pub fn run(&mut self, source: &str) -> Result<Report, ScriptError> {
        let statements = parse(source)?;
        if !statements.is_empty()
            && statements
                .iter()
                .all(|s| matches!(s.verb(), "undo" | "redo"))
        {
            return self.step_history(&statements);
        }
        let mut run = Run::default();
        self.cache.prune(&self.world);
        let (scene, definitions) = (self.scene, self.definitions.clone());
        for statement in &statements {
            if let Err(error) = self.execute(&mut run, statement) {
                self.world.revert(run.inverses);
                self.scene = scene;
                self.definitions = definitions;
                return Err(error);
            }
        }
        self.collect_garbage(&mut run);
        let label = source
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with('#'))
            .unwrap_or("script");
        let label: String = label.chars().take(40).collect();
        self.history.record(label, run.inverses);
        Ok(run.report)
    }

    fn step_history(&mut self, statements: &[Statement]) -> Result<Report, ScriptError> {
        let mut report = Report::default();
        for s in statements {
            let fail = |message: String| ScriptError {
                line: s.line,
                message,
            };
            let count = match s.tokens.get(1) {
                Some(t) => t
                    .text
                    .parse::<u32>()
                    .map_err(|_| fail("undo [count]".into()))?,
                None => 1,
            };
            for _ in 0..count.min(500) {
                let step = if s.verb() == "undo" {
                    self.history.undo(&mut self.world)
                } else {
                    self.history.redo(&mut self.world)
                };
                match step.map_err(|e| fail(e.to_string()))? {
                    Some(label) => report.output.push(format!("{}: {label}", s.verb())),
                    None => {
                        report.output.push(format!("nothing to {}", s.verb()));
                        break;
                    }
                }
            }
        }
        self.refresh();
        Ok(report)
    }

    fn collect_garbage(&mut self, run: &mut Run) {
        for id in std::mem::take(&mut run.orphans) {
            if self.world.asset(id).is_some()
                && self.world.asset_users(id) == 0
                && let Ok(inverse) = self.world.apply(Command::RemoveAsset { id })
            {
                run.inverses.push(inverse);
            }
        }
    }

    fn apply(&mut self, run: &mut Run, command: Command) -> Result<(), String> {
        let inverse = self.world.apply(command).map_err(|e| e.to_string())?;
        run.inverses.push(inverse);
        Ok(())
    }

    fn put(&mut self, run: &mut Run, node: Node) -> Result<(), String> {
        let scene = self.scene;
        self.apply(
            run,
            Command::PutNode {
                scene,
                node: Box::new(node),
            },
        )
    }

    fn execute(&mut self, run: &mut Run, statement: &Statement) -> Result<(), ScriptError> {
        let fail = |message: String| ScriptError {
            line: statement.line,
            message,
        };
        run.statements += 1;
        if run.statements > MAX_STATEMENTS {
            return Err(fail("too many statements (runaway loop?)".into()));
        }
        match statement.verb() {
            "for" => self.for_loop(run, statement),
            "def" => {
                let (name, def) = definition(statement).map_err(fail)?;
                self.definitions.insert(name, def);
                Ok(())
            }
            _ => self.statement(run, statement).map_err(fail),
        }
    }

    fn for_loop(&mut self, run: &mut Run, statement: &Statement) -> Result<(), ScriptError> {
        let fail = |message: String| ScriptError {
            line: statement.line,
            message,
        };
        let [_, variable, range] = statement.tokens.as_slice() else {
            return Err(fail("use: for i 8, for i 2..6 or for c red,blue".into()));
        };
        let range = run.scope.expand(&range.text).map_err(fail)?;
        let values: Vec<String> = if let Some((a, b)) = range.split_once("..") {
            loop_range(run, a, b).map_err(fail)?
        } else {
            match args::components(&range).as_slice() {
                [count] => loop_range(run, "0", count).map_err(fail)?,
                // A list: numbers and expressions are evaluated, words kept.
                items => items
                    .iter()
                    .map(|v| run.scope.eval(v).map_or_else(|_| (*v).to_owned(), number))
                    .collect(),
            }
        };
        let previous = run.scope.variables.get(&variable.text).cloned();
        for value in values {
            run.scope.variables.insert(variable.text.clone(), value);
            for inner in &statement.body {
                self.execute(run, inner)?;
            }
        }
        match previous {
            Some(v) => run.scope.variables.insert(variable.text.clone(), v),
            None => run.scope.variables.remove(&variable.text),
        };
        Ok(())
    }

    fn statement(&mut self, run: &mut Run, statement: &Statement) -> Result<(), String> {
        let verb = statement.verb();
        let rest = &statement.tokens[1..];
        match verb {
            "let" => {
                let [name, value @ ..] = rest else {
                    return Err("use: let name value".into());
                };
                if value.is_empty() {
                    return Err("use: let name value".into());
                }
                let joined: Vec<&str> = value.iter().map(|t| t.text.as_str()).collect();
                let expanded = run.scope.expand(&joined.join(" "))?;
                let stored = run.scope.eval(&expanded).map_or(expanded, number);
                run.scope
                    .variables
                    .insert(name.text.trim_start_matches('$').to_owned(), stored);
                return Ok(());
            }
            "seed" => {
                let value = rest.first().ok_or("use: seed number")?;
                let value = run.scope.expand(&value.text)?;
                run.scope.seed = run.scope.eval(&value)? as u64;
                return Ok(());
            }
            "code" => {
                let path = rest.first().ok_or("use: code Source/Scripts/name.lua")?;
                let path = path.text.clone();
                let text = statement.code.clone().unwrap_or_default();
                return self.apply(run, Command::PutSource { path, text });
            }
            "undo" | "redo" => return Err("undo and redo must be run on their own".into()),
            _ => {}
        }
        let args = Args::parse(rest, &mut run.scope)?;
        match verb {
            v if args::KINDS.contains(&v) && v != "mesh" => self.shape(run, v, args),
            "light" => self.light(run, args),
            "camera" => self.camera(run, args),
            "group" => self.group(run, args),
            "set" => self.set(run, args),
            "key" => self.key(run, args),
            "move" | "rotate" | "resize" => self.nudge(run, verb, args),
            "delete" => self.delete(run, args),
            "dup" => self.dup(run, args),
            "copy" => self.copy(run, args),
            "ring" => self.ring(run, args),
            "parent" => {
                args.finish("parent", &[])?;
                let [child, parent] = args.positional.as_slice() else {
                    return Err("use: parent child parent|none".into());
                };
                let parent = match parent.as_str() {
                    "none" => None,
                    p => Some(self.one(run, p)?),
                };
                for id in self.resolve(run, child)? {
                    self.reparent(run, id, parent)?;
                    run.report.changed += 1;
                }
                Ok(())
            }
            "rename" => {
                args.finish("rename", &[])?;
                let [target, new] = args.positional.as_slice() else {
                    return Err("use: rename old new".into());
                };
                let id = self.one(run, target)?;
                let scene = self.current_scene();
                let mut node = scene.get(id).ok_or("node vanished")?.clone();
                node.name = if node.name == *new {
                    new.clone()
                } else {
                    scene.unique_name(new)
                };
                run.report.changed += 1;
                self.put(run, node)
            }
            "mat" => self.define_material(run, args),
            "env" => self.environment(run, args),
            "settle" => self.settle(run, args),
            "scene" => self.switch_scene(run, args),
            "project" => {
                args.finish("project", &[])?;
                let name = args.positional.join(" ");
                if name.is_empty() {
                    return Err("use: project \"My game\"".into());
                }
                self.apply(run, Command::SetWorldName { name })
            }
            "scatter" | "grid" => self.populate(run, verb, args),
            "ls" | "info" | "find" | "summary" | "bounds" | "collisions" | "raycast" | "mats"
            | "scenes" | "defs" | "sources" | "sim" | "stats" | "export" | "help" => {
                let answer = self.query(verb, args, &mut run.scope)?;
                run.report.output.push(answer);
                Ok(())
            }
            other => match self.lookup(other) {
                Some(def) => self.instantiate(run, other, &def, args).map(drop),
                None => {
                    let generators = self.generators();
                    let known = VERBS
                        .iter()
                        .copied()
                        .chain(generators.iter().map(|(n, _)| n.as_str()));
                    let hint = closest(other, known)
                        .map_or_else(|| "; see help".into(), |k| format!("; did you mean '{k}'?"));
                    Err(format!("unknown command '{other}'{hint}"))
                }
            },
        }
    }

    // ---- creation --------------------------------------------------------

    /// Options every node understands.
    fn common(&mut self, run: &mut Run, node: &mut Node, args: &mut Args) -> Result<(), String> {
        if let Some(parent) = args.take("parent") {
            node.parent = match parent.as_str() {
                "none" => None,
                p => Some(self.one(run, p)?),
            };
        }
        args::transform(args, &mut node.transform, &mut run.scope)?;
        if let Some(tags) = args.take("tag").or_else(|| args.take("tags")) {
            node.tags = tags
                .split(',')
                .filter(|t| !t.is_empty())
                .map(str::to_owned)
                .collect();
        }
        if let Some(description) = args.take("desc") {
            node.description = description;
        }
        if args.flag("hidden") {
            node.visible = false;
        }
        if args.flag("visible") {
            node.visible = true;
        }
        node.body = args::body(args, node.body, &mut run.scope)?;
        args::behaviors(args, &mut node.behaviors, &mut run.scope)?;
        let surface = Surface::take(args, &mut run.scope)?;
        node.material = self.material(run, &surface, node.material)?;
        Ok(())
    }

    fn known_keys() -> Vec<&'static str> {
        let mut known = vec![
            "parent", "tag", "desc", "hidden", "visible", "angle", "extrude",
        ];
        known.extend(args::TRANSFORM_KEYS);
        known.extend(args::GEOMETRY_KEYS);
        known.extend(args::MODIFIER_KEYS);
        known.extend(args::MATERIAL_KEYS);
        known.extend(args::BODY_KEYS);
        known.extend(args::BEHAVIOR_KEYS);
        known
    }

    /// Creates a node named after the statement, finishing its options.
    fn create(
        &mut self,
        run: &mut Run,
        verb: &str,
        kind: NodeKind,
        mut args: Args,
    ) -> Result<NodeId, String> {
        if self.current_scene().len() >= MAX_NODES {
            return Err(format!("scenes are limited to {MAX_NODES} nodes"));
        }
        let scene = self.current_scene();
        let name = scene.unique_name(args.name().unwrap_or(verb));
        let mut node = Node::new(scene.next_id(), name, kind);
        node.parent = run.group;
        self.common(run, &mut node, &mut args)?;
        if args.positional.len() > 1 && verb != "group" {
            return Err(format!(
                "{verb}: unexpected '{}' (options look like key=value)",
                args.positional[1]
            ));
        }
        args.finish(verb, &Self::known_keys())?;
        let id = node.id;
        if run.depth == 0 {
            run.report.created.push(node.name.clone());
        }
        run.report.nodes_created += 1;
        self.put(run, node)?;
        Ok(id)
    }

    /// Finds or creates the shared asset for a shape.
    fn asset(&mut self, run: &mut Run, mut asset: Asset) -> Result<AssetId, String> {
        if let Some(existing) =
            self.world
                .find_shape(&asset.geometry, &asset.modifiers, asset.smooth_angle)
        {
            return Ok(existing.id);
        }
        asset.name = asset.name.trim().to_owned();
        let id = asset.id;
        self.apply(
            run,
            Command::PutAsset {
                asset: Box::new(asset),
            },
        )?;
        Ok(id)
    }

    fn shape(&mut self, run: &mut Run, verb: &str, mut args: Args) -> Result<(), String> {
        let geometry = args::geometry(verb, &mut args, None, &mut run.scope)?;
        let modifiers = args::modifiers(&mut args, &[], &mut run.scope)?;
        let name = args.name().unwrap_or(verb).to_owned();
        let mut asset = Asset::new(name, geometry);
        asset.modifiers = modifiers;
        asset.smooth_angle = args
            .float("angle", &mut run.scope)?
            .unwrap_or(DEFAULT_SMOOTH_ANGLE);
        let asset = self.asset(run, asset)?;
        self.create(run, verb, NodeKind::Mesh { asset }, args)?;
        Ok(())
    }

    fn material(
        &mut self,
        run: &mut Run,
        surface: &Surface,
        current: Option<MaterialId>,
    ) -> Result<Option<MaterialId>, String> {
        if surface.is_empty() {
            return Ok(current);
        }
        // `color=red` on its own means the red preset, not a repainted default.
        let preset_color = surface
            .color_name
            .as_deref()
            .filter(|_| surface.base.is_none() && !surface.tweaks());
        let surface = &match preset_color {
            Some(name) => Surface {
                base: Some(name.to_owned()),
                color: None,
                ..surface.clone()
            },
            None => surface.clone(),
        };
        let base = match &surface.base {
            Some(name) => match self.world.material_named(name) {
                Some(m) => m.clone(),
                None => Material::preset(name).ok_or_else(|| {
                    let known: Vec<String> = self
                        .world
                        .materials()
                        .map(|m| m.name.clone())
                        .chain(Material::preset_names().map(str::to_owned))
                        .collect();
                    let hint = closest(name, known.iter().map(String::as_str))
                        .map_or_else(String::new, |k| format!("; did you mean '{k}'?"));
                    format!("unknown material '{name}'{hint}")
                })?,
            },
            None => current
                .and_then(|id| self.world.material(id))
                .cloned()
                .unwrap_or_else(|| Material::preset("default").expect("built in preset")),
        };
        let mut wanted = base.clone();
        surface.apply(&mut wanted);
        let same = |m: &Material| {
            Material {
                id: wanted.id,
                name: wanted.name.clone(),
                ..m.clone()
            } == wanted
        };
        // Reuse an identical material rather than piling up copies.
        let existing = self
            .world
            .material(base.id)
            .filter(|m| same(m))
            .or_else(|| {
                surface
                    .overrides()
                    .then(|| self.world.materials().find(|m| same(m)))
                    .flatten()
            });
        if let Some(existing) = existing {
            return Ok(Some(existing.id));
        }
        if surface.overrides() {
            let hex = to_hex(wanted.color).replace('#', "color_");
            let stem = if base.name == "default" || base.name.starts_with("color_") {
                hex
            } else {
                format!("{}_{}", base.name, &hex["color_".len()..])
            };
            wanted.name = std::iter::once(stem.clone())
                .chain((2..).map(|i| format!("{stem}_{i}")))
                .find(|n| self.world.material_named(n).is_none())
                .expect("unbounded names");
            wanted.id = MaterialId::new();
        }
        let id = wanted.id;
        self.apply(
            run,
            Command::PutMaterial {
                material: Box::new(wanted),
            },
        )?;
        Ok(Some(id))
    }

    /// Applies surface settings to every mesh below a node.
    fn paint(&mut self, run: &mut Run, id: NodeId, surface: &Surface) -> Result<(), String> {
        for id in self.current_scene().subtree(id).into_iter().skip(1) {
            let mut node = self.current_scene().get(id).ok_or("node vanished")?.clone();
            if node.asset().is_some() {
                node.material = self.material(run, surface, node.material)?;
                self.put(run, node)?;
            }
        }
        Ok(())
    }

    fn define_material(&mut self, run: &mut Run, mut args: Args) -> Result<(), String> {
        let name = args
            .name()
            .ok_or("use: mat name color=#rrggbb rough=0.5")?
            .to_owned();
        let surface = Surface::take(&mut args, &mut run.scope)?;
        args.finish("mat", &args::MATERIAL_KEYS)?;
        let base = surface.base.clone().unwrap_or_else(|| name.clone());
        let existing = self.world.material_named(&name).cloned();
        let is_new = existing.is_none();
        let mut material = existing.unwrap_or_else(|| {
            let mut m = self
                .world
                .material_named(&base)
                .cloned()
                .or_else(|| Material::preset(&base))
                .unwrap_or_else(|| Material::preset("default").expect("built in preset"));
            m.id = MaterialId::new();
            m.name = name.clone();
            m
        });
        surface.apply(&mut material);
        if !is_new {
            run.report.changed += 1;
        }
        self.apply(
            run,
            Command::PutMaterial {
                material: Box::new(material),
            },
        )
    }

    fn light_options(
        &mut self,
        run: &mut Run,
        light: &mut Light,
        transform: &mut Transform,
        args: &mut Args,
    ) -> Result<(), String> {
        if let Some(kind) = args.take("type") {
            let fresh = match kind.as_str() {
                "sun" => Light::sun(),
                "point" => Light::point(),
                other => return Err(format!("light type={other}? use sun or point")),
            };
            if fresh.kind != light.kind {
                *light = fresh;
            }
        }
        if let Some(c) = args.take("color") {
            light.color = args::color(&c)?;
        }
        light.intensity = args
            .float("power", &mut run.scope)?
            .unwrap_or(light.intensity);
        light.range = args.float("range", &mut run.scope)?.unwrap_or(light.range);
        if let Some(size) = args.float("size", &mut run.scope)? {
            light.size = Some(size);
        }
        if let Some(direction) = args.vec3("dir", &mut run.scope)? {
            let direction = direction.try_normalize().ok_or("dir must not be zero")?;
            // A light shines along its -Y axis.
            transform.rotation = degrees_from_quat(Quat::from_rotation_arc(Vec3::NEG_Y, direction));
        }
        Ok(())
    }

    fn light(&mut self, run: &mut Run, mut args: Args) -> Result<(), String> {
        let positional = args.has("at");
        let mut light = if positional {
            Light::point()
        } else {
            Light::sun()
        };
        let mut transform = Transform::default();
        if light.kind == LightKind::Sun {
            transform.rotation = Vec3::new(-40.0, 0.0, -25.0);
        }
        self.light_options(run, &mut light, &mut transform, &mut args)?;
        let turned = args.has("rot");
        let id = self.create(run, "light", NodeKind::Light(light), args)?;
        if !turned {
            let mut node = self.current_scene().get(id).ok_or("node vanished")?.clone();
            node.transform.rotation = transform.rotation;
            self.put(run, node)?;
        }
        Ok(())
    }

    /// A point given as coordinates or as the name of a node.
    fn target_point(&mut self, run: &mut Run, value: &str) -> Result<Vec3, String> {
        if args::components(value).len() == 3 {
            return args::vec3(value, "look", &mut run.scope);
        }
        let id = self.one(run, value)?;
        let scene = self.world.scene(self.scene).ok_or("no scene")?;
        let bounds =
            ultimate_engine_core::query::node_bounds(&self.world, scene, id, &mut self.cache);
        Ok(bounds.center())
    }

    fn aim(&mut self, run: &mut Run, id: NodeId, look: &str) -> Result<(), String> {
        let target = self.target_point(run, look)?;
        let scene = self.current_scene();
        let mut node = scene.get(id).ok_or("node vanished")?.clone();
        let eye = scene.world_position(id);
        let parent = node
            .parent
            .map_or(Mat4::IDENTITY, |p| scene.world_matrix(p));
        let forward = parent
            .inverse()
            .transform_vector3(target - eye)
            .try_normalize()
            .ok_or("camera cannot look at its own position")?;
        let yaw = (-forward.x).atan2(-forward.z);
        let pitch = forward.y.clamp(-1.0, 1.0).asin();
        let turn = Quat::from_rotation_y(yaw) * Quat::from_rotation_x(pitch);
        node.transform.rotation = degrees_from_quat(turn);
        self.put(run, node)
    }

    fn camera(&mut self, run: &mut Run, mut args: Args) -> Result<(), String> {
        let mut camera = Camera::default();
        camera_options(&mut camera, &mut args, &mut run.scope)?;
        let look = args.take("look");
        if !args.has("at") && !args.has("follow") {
            return Err("camera needs at=x,y,z (and usually look=)".into());
        }
        let id = self.create(run, "camera", NodeKind::Camera(camera), args)?;
        if let Some(look) = look {
            self.aim(run, id, &look)?;
        }
        Ok(())
    }

    fn group(&mut self, run: &mut Run, mut args: Args) -> Result<(), String> {
        let children: Vec<String> = args.positional.iter().skip(1).cloned().collect();
        args.positional.truncate(1);
        let mut members = Vec::new();
        for child in &children {
            members.extend(self.resolve(run, child)?);
        }
        let id = self.create(run, "group", NodeKind::Empty, args)?;
        for member in members {
            self.reparent(run, member, Some(id))?;
        }
        Ok(())
    }

    // ---- targets ---------------------------------------------------------

    /// Nodes matching a name, `a.b` path, `*` pattern, `tag:x` or `all`.
    pub(crate) fn find_nodes(&self, pattern: &str, within: Option<NodeId>) -> Vec<NodeId> {
        let scene = self.current_scene();
        // Inside a generator instance, `leg` also means its `leg_7`.
        if let Some(group) = within {
            let local: Vec<NodeId> = scene
                .subtree(group)
                .into_iter()
                .skip(1)
                .filter(|&id| scene.get(id).is_some_and(|n| same_part(pattern, &n.name)))
                .collect();
            if !local.is_empty() {
                return local;
            }
        }
        let pool = scene.nodes();
        if pattern == "all" || pattern == "*" {
            return pool.map(|n| n.id).collect();
        }
        if let Some(tag) = pattern.strip_prefix("tag:") {
            return pool
                .filter(|n| n.tags.iter().any(|t| t == tag))
                .map(|n| n.id)
                .collect();
        }
        if pattern.contains('*') {
            return pool
                .filter(|n| glob(pattern, &n.name))
                .map(|n| n.id)
                .collect();
        }
        let exact: Vec<NodeId> = pool.filter(|n| n.name == pattern).map(|n| n.id).collect();
        if !exact.is_empty() || !pattern.contains('.') {
            return exact;
        }
        // `chair1.seat` is the seat inside chair1, even if renamed seat_2.
        let mut parts = pattern.split('.');
        let first = parts.next().unwrap_or("");
        let mut found: Vec<NodeId> = scene
            .nodes()
            .filter(|n| n.name == first)
            .map(|n| n.id)
            .collect();
        for part in parts {
            found = found
                .iter()
                .flat_map(|&id| scene.subtree(id).into_iter().skip(1))
                .filter(|&id| scene.get(id).is_some_and(|n| same_part(part, &n.name)))
                .collect();
        }
        found
    }

    fn resolve(&self, run: &Run, pattern: &str) -> Result<Vec<NodeId>, String> {
        let found = self.find_nodes(pattern, run.group);
        if found.is_empty() && pattern != "all" && pattern != "*" {
            let names = self.current_scene().nodes().map(|n| n.name.as_str());
            let hint = closest(pattern, names)
                .map_or_else(String::new, |k| format!("; did you mean '{k}'?"));
            return Err(format!("no node '{pattern}'{hint}"));
        }
        Ok(found)
    }

    fn one(&self, run: &Run, pattern: &str) -> Result<NodeId, String> {
        match self.resolve(run, pattern)?.as_slice() {
            [id] => Ok(*id),
            many => Err(format!("'{pattern}' matches {} nodes", many.len())),
        }
    }

    /// Targets named before the first non-target word, e.g. `set a b c color=red`.
    fn targets(&self, run: &Run, args: &Args, verb: &str) -> Result<Vec<NodeId>, String> {
        if args.positional.is_empty() {
            return Err(format!("{verb} needs a target"));
        }
        let mut ids = Vec::new();
        for pattern in &args.positional {
            ids.extend(self.resolve(run, pattern)?);
        }
        let mut seen = BTreeSet::new();
        ids.retain(|id| seen.insert(*id));
        Ok(ids)
    }

    /// Moves a node under a new parent without moving it in the world.
    fn reparent(
        &mut self,
        run: &mut Run,
        id: NodeId,
        parent: Option<NodeId>,
    ) -> Result<(), String> {
        let scene = self.current_scene();
        let mut node = scene.get(id).ok_or("node vanished")?.clone();
        if parent == Some(id) || node.parent == parent {
            return Ok(());
        }
        let above = parent.map_or(Mat4::IDENTITY, |p| scene.world_matrix(p));
        if above.determinant().abs() > 1e-12 {
            node.transform = Transform::from_matrix(above.inverse() * scene.world_matrix(id));
        }
        node.parent = parent;
        self.put(run, node)
    }

    // ---- editing ---------------------------------------------------------

    fn set(&mut self, run: &mut Run, args: Args) -> Result<(), String> {
        let targets = self.targets(run, &args, "set")?;
        for id in targets {
            let mut args = args.clone();
            args.positional.clear();
            let mut node = self.current_scene().get(id).ok_or("node vanished")?.clone();
            match &mut node.kind {
                NodeKind::Light(light) => {
                    self.light_options(run, light, &mut node.transform, &mut args)?;
                }
                NodeKind::Camera(camera) => {
                    camera_options(camera, &mut args, &mut run.scope)?;
                }
                NodeKind::Mesh { asset } => {
                    let wants_shape = args.keys().any(|k| {
                        args::GEOMETRY_KEYS.contains(&k)
                            || args::MODIFIER_KEYS.contains(&k)
                            || k == "extrude"
                            || k == "angle"
                    }) || args
                        .removals
                        .iter()
                        .any(|r| args::MODIFIER_KEYS.contains(&r.as_str()));
                    if wants_shape {
                        let old = self.world.asset(*asset).ok_or("asset vanished")?.clone();
                        let kind = match old.geometry.kind() {
                            "cone" => "cylinder",
                            kind => kind,
                        };
                        let geometry =
                            args::geometry(kind, &mut args, Some(&old.geometry), &mut run.scope)?;
                        let mut new = Asset::new(old.name.clone(), geometry);
                        new.modifiers = args::modifiers(&mut args, &old.modifiers, &mut run.scope)?;
                        new.smooth_angle = args
                            .float("angle", &mut run.scope)?
                            .unwrap_or(old.smooth_angle);
                        run.orphans.insert(*asset);
                        *asset = self.asset(run, new)?;
                    }
                }
                NodeKind::Empty => {
                    // Painting a group paints everything in it.
                    let surface = Surface::take(&mut args, &mut run.scope)?;
                    if !surface.is_empty() {
                        self.paint(run, id, &surface)?;
                    }
                }
            }
            let look = args.take("look");
            self.common(run, &mut node, &mut args)?;
            args.finish("set", &Self::known_keys())?;
            run.report.changed += 1;
            self.put(run, node)?;
            if let Some(look) = look {
                self.aim(run, id, &look)?;
            }
        }
        Ok(())
    }

    /// Adds, replaces or deletes keyframes.
    fn key(&mut self, run: &mut Run, mut args: Args) -> Result<(), String> {
        let (mut playback, mut linear, mut delete) = (None, None, false);
        let mut first = true;
        args.positional.retain(|word| {
            if std::mem::take(&mut first) {
                return true;
            }
            match word.as_str() {
                "loop" => playback = Some(Playback::Loop),
                "once" => playback = Some(Playback::Once),
                "pingpong" => playback = Some(Playback::PingPong),
                "linear" => linear = Some(true),
                "smooth" => linear = Some(false),
                "delete" => delete = true,
                _ => return true,
            }
            false
        });
        let time = args
            .positional
            .last()
            .cloned()
            .and_then(|t| args::float(&t, "time", &mut run.scope).ok());
        if let Some(time) = time {
            if time < 0.0 {
                return Err("key times start at 0".into());
            }
            args.positional.pop();
        }
        let channels = [args.has("at"), args.has("rot"), args.has("scale")];
        let mut given = Transform::default();
        args::transform(&mut args, &mut given, &mut run.scope)?;
        args.finish("key", &args::TRANSFORM_KEYS)?;
        let needs_time = delete || channels.contains(&true);
        if time.is_none() && (needs_time || playback.is_none() && linear.is_none()) {
            return Err("use: key target time [at=] [rot=] [scale=] [loop|once|pingpong]".into());
        }

        for id in self.targets(run, &args, "key")? {
            let mut node = self.current_scene().get(id).ok_or("node vanished")?.clone();
            let mut animation = animation::of(&node.behaviors).cloned().unwrap_or_default();
            match time {
                Some(time) if delete => {
                    if !animation.remove_key(time) {
                        return Err(format!("{} has no key at {}", node.name, number(time)));
                    }
                }
                Some(time) => {
                    // Without explicit channels the current transform is keyed.
                    let all = !channels.contains(&true);
                    let pick = |index: usize, value: Vec3, current: Vec3| {
                        if all {
                            Some(current)
                        } else {
                            channels[index].then_some(value)
                        }
                    };
                    let current = node.transform;
                    animation.set_key(Keyframe {
                        time,
                        position: pick(0, given.position, current.position),
                        rotation: pick(1, given.rotation, current.rotation),
                        scale: pick(2, given.scale, current.scale),
                    });
                }
                None if animation.keys.is_empty() => {
                    return Err(format!("{} has no keys yet", node.name));
                }
                None => {}
            }
            animation.playback = playback.unwrap_or(animation.playback);
            animation.linear = linear.unwrap_or(animation.linear);
            node.behaviors.retain(|b| b.kind() != "animate");
            if !animation.keys.is_empty() {
                node.behaviors.push(Behavior::Animate(animation));
            }
            run.report.changed += 1;
            self.put(run, node)?;
        }
        Ok(())
    }

    fn nudge(&mut self, run: &mut Run, verb: &str, mut args: Args) -> Result<(), String> {
        args.finish(verb, &[])?;
        let amount = args
            .positional
            .pop()
            .ok_or_else(|| format!("use: {verb} target amount"))?;
        let targets = self.targets(run, &args, verb)?;
        for id in targets {
            let amount = args::vec3(&amount, verb, &mut run.scope)?;
            let mut node = self.current_scene().get(id).ok_or("node vanished")?.clone();
            match verb {
                "move" => node.transform.position += amount,
                "rotate" => node.transform.rotation += amount,
                _ => node.transform.scale *= amount,
            }
            run.report.changed += 1;
            self.put(run, node)?;
        }
        Ok(())
    }

    fn delete(&mut self, run: &mut Run, args: Args) -> Result<(), String> {
        args.finish("delete", &[])?;
        for id in self.targets(run, &args, "delete")? {
            let scene = self.current_scene();
            let subtree = scene.subtree(id);
            if subtree.is_empty() {
                continue;
            }
            run.orphans.extend(
                subtree
                    .iter()
                    .filter_map(|&n| scene.get(n).and_then(Node::asset)),
            );
            run.report.removed += subtree.len();
            let scene = self.scene;
            self.apply(run, Command::RemoveNode { scene, id })?;
        }
        Ok(())
    }

    /// Copies a node and its children; returns the new root.
    fn duplicate(
        &mut self,
        run: &mut Run,
        id: NodeId,
        name: Option<&str>,
    ) -> Result<NodeId, String> {
        let scene = self.current_scene();
        let subtree = scene.subtree(id);
        if scene.len() + subtree.len() > MAX_NODES {
            return Err(format!("scenes are limited to {MAX_NODES} nodes"));
        }
        let mut ids = BTreeMap::new();
        let mut root = id;
        for old in subtree {
            let scene = self.current_scene();
            let mut node = scene.get(old).ok_or("node vanished")?.clone();
            node.id = scene.next_id();
            node.name = scene.unique_name(match name {
                Some(n) if old == id => n,
                _ => &node.name,
            });
            if old == id {
                root = node.id;
                if run.depth == 0 {
                    run.report.created.push(node.name.clone());
                }
            } else {
                node.parent = node.parent.and_then(|p| ids.get(&p).copied());
            }
            ids.insert(old, node.id);
            run.report.nodes_created += 1;
            self.put(run, node)?;
        }
        Ok(root)
    }

    fn dup(&mut self, run: &mut Run, mut args: Args) -> Result<(), String> {
        let target = args
            .name()
            .ok_or("use: dup target [name] at=x,y,z")?
            .to_owned();
        let name = args.positional.get(1).cloned();
        let by = args.vec3("by", &mut run.scope)?;
        for id in self.resolve(run, &target)? {
            let mut options = args.clone();
            let copy = self.duplicate(run, id, name.as_deref())?;
            let mut node = self
                .current_scene()
                .get(copy)
                .ok_or("node vanished")?
                .clone();
            node.transform.position += by.unwrap_or(Vec3::ZERO);
            self.common(run, &mut node, &mut options)?;
            options.positional.clear();
            options.finish("dup", &Self::known_keys())?;
            self.put(run, node)?;
        }
        Ok(())
    }

    fn copy(&mut self, run: &mut Run, mut args: Args) -> Result<(), String> {
        let count = args
            .float("n", &mut run.scope)?
            .unwrap_or(1.0)
            .clamp(0.0, 1000.0) as u32;
        let step = args
            .vec3("step", &mut run.scope)?
            .ok_or("use: copy target n=3 step=dx,dy,dz")?;
        args.finish("copy", &["n", "step"])?;
        for id in self.targets(run, &args, "copy")? {
            for i in 1..=count {
                let copy = self.duplicate(run, id, None)?;
                let mut node = self
                    .current_scene()
                    .get(copy)
                    .ok_or("node vanished")?
                    .clone();
                node.transform.position += step * i as f32;
                self.put(run, node)?;
            }
        }
        Ok(())
    }

    fn ring(&mut self, run: &mut Run, mut args: Args) -> Result<(), String> {
        let count = args
            .float("n", &mut run.scope)?
            .ok_or("use: ring target n=6 r=2")?;
        let count = count.clamp(1.0, 1000.0) as u32;
        let radius = args
            .float("r", &mut run.scope)?
            .ok_or("ring needs r=radius")?;
        let center = args.vec3("at", &mut run.scope)?.unwrap_or(Vec3::ZERO);
        let phase = args.float("start", &mut run.scope)?.unwrap_or(0.0);
        // `face` turns each copy's +Z towards the centre.
        let face = args.positional.len() > 1 && args.positional.last().is_some_and(|p| p == "face");
        if face {
            args.positional.pop();
        }
        args.finish("ring", &["n", "r", "at", "start", "face"])?;
        let id = self.one(run, args.name().ok_or("ring needs a target")?)?;
        for i in 0..count {
            let target = if i == 0 {
                id
            } else {
                self.duplicate(run, id, None)?
            };
            let angle = (phase + 360.0 * i as f32 / count as f32).to_radians();
            let mut node = self
                .current_scene()
                .get(target)
                .ok_or("node vanished")?
                .clone();
            let height = node.transform.position.y;
            node.transform.position = Vec3::new(
                center.x + radius * angle.cos(),
                height + center.y,
                center.z + radius * angle.sin(),
            );
            if face {
                node.transform.rotation.y = (-angle.cos()).atan2(-angle.sin()).to_degrees();
            }
            self.put(run, node)?;
        }
        run.report.changed += 1;
        Ok(())
    }

    fn environment(&mut self, run: &mut Run, mut args: Args) -> Result<(), String> {
        let scene = self.current_scene();
        let (name, mut env) = (scene.name.clone(), scene.environment);
        if let Some(c) = args.take("sky") {
            env.sky_top = args::color(&c)?;
        }
        if let Some(c) = args.take("horizon") {
            env.sky_horizon = args::color(&c)?;
        }
        env.ambient = args
            .float("ambient", &mut run.scope)?
            .unwrap_or(env.ambient);
        env.gravity = args
            .float("gravity", &mut run.scope)?
            .unwrap_or(env.gravity);
        env.fog = args.float("fog", &mut run.scope)?.unwrap_or(env.fog);
        if let Some(wind) = args.vec3("wind", &mut run.scope)? {
            env.wind = wind.to_array();
        }
        args.finish(
            "env",
            &["sky", "horizon", "ambient", "gravity", "fog", "wind"],
        )?;
        let scene = self.scene;
        self.apply(
            run,
            Command::SetSceneInfo {
                scene,
                name,
                environment: env,
            },
        )
    }

    /// `settle [seconds] [targets...]`: lets physics move and drape things, then
    /// keeps the result as the model, like Blender's apply.
    fn settle(&mut self, run: &mut Run, args: Args) -> Result<(), String> {
        args.finish("settle", &[])?;
        let mut words = args.positional.as_slice();
        let mut seconds = 3.0;
        if let Some(first) = words.first()
            && let Ok(value) = run.scope.eval(first)
            && self.find_nodes(first, None).is_empty()
        {
            seconds = value;
            words = &words[1..];
        }
        if !(0.0..=60.0).contains(&seconds) {
            return Err("settle takes up to 60 seconds".into());
        }
        let mut only = Vec::new();
        for pattern in words {
            only.extend(self.resolve(run, pattern)?);
        }
        let commands = ultimate_engine_runtime::settle(&self.world, self.scene, seconds, &only)?;
        let mut moved = 0;
        for command in commands {
            if let Command::PutNode { node, .. } = &command {
                if let Some(old) = self.current_scene().get(node.id)
                    && let Some(asset) = old.asset()
                    && node.asset() != Some(asset)
                {
                    run.orphans.insert(asset);
                }
                moved += 1;
            }
            self.apply(run, command)?;
        }
        run.report.changed += moved;
        if moved == 0 {
            run.report
                .output
                .push("nothing moved: only dynamic and soft bodies settle".into());
        }
        Ok(())
    }

    fn switch_scene(&mut self, run: &mut Run, args: Args) -> Result<(), String> {
        args.finish("scene", &[])?;
        let name = args.name().ok_or("use: scene name")?;
        self.scene = match self.world.scene_named(name) {
            Some(scene) => scene.id,
            None => {
                let scene = Scene::new(name);
                let id = scene.id;
                self.apply(
                    run,
                    Command::AddScene {
                        scene: Box::new(scene),
                        index: None,
                    },
                )?;
                id
            }
        };
        Ok(())
    }

    // ---- generators ------------------------------------------------------

    fn instantiate(
        &mut self,
        run: &mut Run,
        generator: &str,
        def: &Definition,
        mut args: Args,
    ) -> Result<NodeId, String> {
        if run.depth >= MAX_DEPTH {
            return Err("generators are nested too deeply".into());
        }
        let mut bound = Vec::with_capacity(def.params.len());
        for (name, default) in &def.params {
            let value = match args.take(name) {
                Some(value) => value,
                None => run.scope.expand(default)?,
            };
            let value = run.scope.eval(&value).map_or(value, number);
            bound.push((name.clone(), value));
        }
        let mut known: Vec<&str> = def.params.iter().map(|(n, _)| n.as_str()).collect();
        known.extend(Self::known_keys());
        args.finish_except(generator, &known)?;
        // Material options the generator has no parameter for paint all of it.
        let surface = Surface::take(&mut args, &mut run.scope)?;
        let group = self.create(run, generator, NodeKind::Empty, args)?;

        let variables = run.scope.variables.clone();
        let parent = run.group.replace(group);
        run.scope.variables.extend(bound);
        run.depth += 1;
        let result = def
            .body
            .iter()
            .try_for_each(|statement| self.execute(run, statement));
        run.depth -= 1;
        run.group = parent;
        run.scope.variables = variables;
        result.map_err(|e| format!("in {generator} (line {}): {}", e.line, e.message))?;
        if !surface.is_empty() {
            self.paint(run, group, &surface)?;
        }
        Ok(group)
    }

    fn populate(&mut self, run: &mut Run, verb: &str, mut args: Args) -> Result<(), String> {
        let usage = if verb == "scatter" {
            "use: scatter name generator_or_node n=20 area=x,z"
        } else {
            "use: grid name generator_or_node count=x,z spacing=2"
        };
        let [name, source] = args.positional.as_slice() else {
            return Err(usage.into());
        };
        let (name, source) = (name.clone(), source.clone());
        let center = args.vec3("at", &mut run.scope)?.unwrap_or(Vec3::ZERO);
        let mut spots = Vec::new();
        if verb == "scatter" {
            let count = args
                .float("n", &mut run.scope)?
                .ok_or(usage)?
                .clamp(0.0, 2000.0) as u32;
            let area = args.take("area").ok_or(usage)?;
            let area = args::components(&area);
            let width = args::float(area[0], "area", &mut run.scope)?;
            let depth = match area.get(1) {
                Some(d) => args::float(d, "area", &mut run.scope)?,
                None => width,
            };
            if let Some(seed) = args.float("seed", &mut run.scope)? {
                run.scope.seed = seed as u64;
            }
            for _ in 0..count {
                let x = (run.scope.random() - 0.5) * width;
                let z = (run.scope.random() - 0.5) * depth;
                let yaw = (run.scope.random() * 360.0).round();
                spots.push((Vec3::new(x, 0.0, z), yaw));
            }
        } else {
            let count = args.take("count").ok_or(usage)?;
            let count = args::components(&count);
            let columns = args::float(count[0], "count", &mut run.scope)?.clamp(1.0, 100.0) as u32;
            let rows = match count.get(1) {
                Some(r) => args::float(r, "count", &mut run.scope)?.clamp(1.0, 100.0) as u32,
                None => 1,
            };
            let spacing = args.float("spacing", &mut run.scope)?.unwrap_or(2.0);
            for row in 0..rows {
                for column in 0..columns {
                    let x = (column as f32 - (columns - 1) as f32 * 0.5) * spacing;
                    let z = (row as f32 - (rows - 1) as f32 * 0.5) * spacing;
                    spots.push((Vec3::new(x, 0.0, z), 0.0));
                }
            }
        }

        let definition = self.lookup(&source);
        let template = match definition {
            Some(_) => None,
            None => Some(self.one(run, &source)?),
        };
        let mut group_args = Args::default();
        group_args.positional.push(name);
        let group = self.create(run, verb, NodeKind::Empty, group_args)?;
        let mut node = self
            .current_scene()
            .get(group)
            .ok_or("node vanished")?
            .clone();
        node.transform.position = center;
        self.put(run, node)?;

        let outer = run.group.replace(group);
        run.depth += 1;
        for (position, yaw) in spots {
            let member = match (&definition, template) {
                (Some(def), _) => self.instantiate(run, &source, def, args.without_positional())?,
                (None, Some(template)) => {
                    let copy = self.duplicate(run, template, None)?;
                    let mut node = self
                        .current_scene()
                        .get(copy)
                        .ok_or("node vanished")?
                        .clone();
                    node.parent = Some(group);
                    self.put(run, node)?;
                    copy
                }
                (None, None) => unreachable!("either a generator or a node"),
            };
            let mut node = self
                .current_scene()
                .get(member)
                .ok_or("node vanished")?
                .clone();
            node.transform.position = position + Vec3::Y * node.transform.position.y;
            node.transform.rotation.y += yaw;
            self.put(run, node)?;
        }
        run.depth -= 1;
        run.group = outer;
        Ok(())
    }
}

/// Matches a pattern, or the name with a `_2` style suffix.
fn camera_options(camera: &mut Camera, args: &mut Args, scope: &mut Scope) -> Result<(), String> {
    camera.fov = args.float("fov", scope)?.unwrap_or(camera.fov);
    camera.aperture = args.float("aperture", scope)?.unwrap_or(camera.aperture);
    camera.focus = args.float("focus", scope)?.unwrap_or(camera.focus);
    Ok(())
}

fn loop_range(run: &mut Run, from: &str, to: &str) -> Result<Vec<String>, String> {
    let from = run.scope.eval(from)? as i64;
    let to = run.scope.eval(to)? as i64;
    if to.saturating_sub(from) > 10_000 {
        return Err("loops are limited to 10000 iterations".into());
    }
    Ok((from..to).map(|i| i.to_string()).collect())
}

fn same_part(pattern: &str, name: &str) -> bool {
    glob(pattern, name)
        || name
            .strip_prefix(pattern)
            .and_then(|s| s.strip_prefix('_'))
            .is_some_and(|s| s.parse::<u32>().is_ok())
}

/// `*` matches any run of characters.
fn glob(pattern: &str, name: &str) -> bool {
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or("");
    let Some(mut rest) = name.strip_prefix(first) else {
        return false;
    };
    let mut parts = parts.peekable();
    if parts.peek().is_none() {
        return rest.is_empty();
    }
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            return rest.ends_with(part);
        }
        match rest.find(part) {
            Some(i) => rest = &rest[i + part.len()..],
            None => return false,
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::glob;

    #[test]
    fn wildcard_matching() {
        assert!(glob("leg*", "leg_4"));
        assert!(glob("*_top", "table_top"));
        assert!(glob("a*c*e", "abcde"));
        assert!(!glob("a*c", "abd"));
        assert!(!glob("leg", "leg_2"));
    }
}
