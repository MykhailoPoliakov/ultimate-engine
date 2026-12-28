//! A shell over a project, in either format. Directories and files behave as
//! usual; a `.scene` file can additionally be entered like a directory, where
//! its node hierarchy appears as folders.
//!
//! Every change is validated by loading the whole project, so the shell cannot
//! leave behind something the engine would refuse to open.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use ultimate_engine_core::id::{MaterialId, SceneId};
use ultimate_engine_core::math::Mat4;
use ultimate_engine_core::project::{self, MANIFEST};
use ultimate_engine_core::storage::{self, Files, check_path};
use ultimate_engine_core::{
    AssetId, Command, Node, NodeId, NodeKind, Project, Scene, Transform, World,
};

type Result<T, E = String> = std::result::Result<T, E>;

/// Where a path points.
#[derive(Debug, PartialEq)]
enum Location {
    /// `""` for the root, otherwise ending in `/`.
    Dir(String),
    File(String),
    /// Inside a scene file; `None` is the scene itself.
    Node(String, Option<NodeId>),
}

pub struct Shell {
    root: PathBuf,
    /// Path segments below the project root.
    cwd: Vec<String>,
}

pub const HELP: &str = "\
files   ls [-l] [path]   tree [path]   cd <path>   pwd   cat <path>
        cp <from> <to>   mv <from> <to>   rm [-r] <path>   mkdir <path>
        write <file> <text>   edit <file>   find <text>   grep <text> [path]
disk    add <disk-file> [path]   extract <path> [disk-file]
project info   do <scene statement>   help   exit
A .scene file opens like a folder: its nodes are entries you can cat, mv
(rename or reparent), cp, rm and mkdir (new group).";

fn text(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Splits a command line, honouring single and double quotes.
pub fn split(line: &str) -> Result<Vec<String>> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    for c in line.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => word.get_or_insert_default().push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            None if c.is_whitespace() => words.extend(word.take()),
            None => word.get_or_insert_default().push(c),
        }
    }
    if quote.is_some() {
        return Err("unterminated quote".into());
    }
    words.extend(word);
    Ok(words)
}

fn is_dir(files: &Files, dir: &str) -> bool {
    dir.is_empty()
        || files
            .range(dir.to_owned()..)
            .next()
            .is_some_and(|(k, _)| k.starts_with(dir))
}

/// Immediate children of a directory as `(name, is_dir, size)`.
fn entries(files: &Files, dir: &str) -> Vec<(String, bool, usize)> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for (path, content) in files.range(dir.to_owned()..) {
        let Some(rest) = path.strip_prefix(dir) else {
            break;
        };
        match rest.split_once('/') {
            Some((name, _)) => {
                if seen.insert(name.to_owned()) {
                    out.push((name.to_owned(), true, 0));
                }
            }
            None if !rest.is_empty() => out.push((rest.to_owned(), false, content.len())),
            None => {}
        }
    }
    out
}

/// The scene stored in a file, as currently loaded in the world.
fn scene_in<'a>(world: &'a World, files: &Files, path: &str) -> Result<&'a Scene> {
    let value: Value =
        serde_json::from_slice(files.get(path).ok_or("no such file")?).map_err(text)?;
    let id: SceneId = serde_json::from_value(value["id"].clone()).map_err(text)?;
    world
        .scene(id)
        .ok_or_else(|| format!("{path} is not listed in {MANIFEST}"))
}

fn children(scene: &Scene, parent: Option<NodeId>) -> Vec<&Node> {
    scene.nodes().filter(|n| n.parent == parent).collect()
}

/// A sibling unique label for a node.
fn label(siblings: &[&Node], node: &Node) -> String {
    if siblings.iter().filter(|n| n.name == node.name).count() > 1 {
        format!("{}{}", node.name, node.id)
    } else {
        node.name.clone()
    }
}

fn find_child<'a>(scene: &'a Scene, parent: Option<NodeId>, name: &str) -> Option<&'a Node> {
    let siblings = children(scene, parent);
    siblings
        .iter()
        .find(|n| label(&siblings, n) == name)
        .or_else(|| siblings.iter().find(|n| n.name == name))
        .copied()
}

impl Shell {
    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        if !Project::exists(&root) {
            return Err(format!("no project at {}", root.display()));
        }
        Ok(Self {
            root,
            cwd: Vec::new(),
        })
    }

    pub fn prompt(&self) -> String {
        let name = self
            .root
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        format!("{name}:/{}> ", self.cwd.join("/"))
    }

    fn files(&self) -> Result<Files> {
        storage::read(&self.root, None).map_err(text)
    }

    fn segments(&self, path: &str) -> Vec<String> {
        let mut out = if path.starts_with('/') {
            Vec::new()
        } else {
            self.cwd.clone()
        };
        for part in path.split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    out.pop();
                }
                _ => out.push(part.to_owned()),
            }
        }
        out
    }

    /// Resolves an existing path.
    fn locate(&self, files: &Files, world: Option<&World>, path: &str) -> Result<Location> {
        let parts = self.segments(path);
        let missing = || format!("no such file or directory: {path}");
        for i in 0..parts.len() {
            let file = parts[..=i].join("/");
            if !files.contains_key(&file) {
                continue;
            }
            let rest = &parts[i + 1..];
            if file.ends_with(".scene") && !rest.is_empty() {
                let world =
                    world.ok_or("the project does not load, so scenes cannot be entered")?;
                let scene = scene_in(world, files, &file)?;
                let mut node = None;
                for name in rest {
                    node = Some(find_child(scene, node, name).ok_or_else(missing)?.id);
                }
                return Ok(Location::Node(file, node));
            }
            return if rest.is_empty() {
                Ok(Location::File(file))
            } else {
                Err(missing())
            };
        }
        let mut dir = parts.join("/");
        if !dir.is_empty() {
            dir.push('/');
        }
        is_dir(files, &dir)
            .then_some(Location::Dir(dir))
            .ok_or_else(missing)
    }

    /// The containing location and final name of a path to be created.
    fn parent_of(
        &self,
        files: &Files,
        world: Option<&World>,
        path: &str,
    ) -> Result<(Location, String)> {
        let mut parts = self.segments(path);
        let name = parts.pop().ok_or("the root already exists")?;
        let parent = self.locate(files, world, &format!("/{}", parts.join("/")))?;
        // A scene file used as a parent means "inside the scene".
        let parent = match parent {
            Location::File(f) if f.ends_with(".scene") => Location::Node(f, None),
            other => other,
        };
        Ok((parent, name))
    }

    /// Validates the new tree and writes it.
    fn commit(&self, old: &Files, mut new: Files) -> Result<()> {
        sync_manifest(&mut new)?;
        // A project that is already broken may be repaired step by step.
        match (
            project::world_from_files(&new),
            project::world_from_files(old),
        ) {
            (Err(e), Ok(_)) => Err(format!("refused, it would break the project: {e}")),
            _ => storage::write(&self.root, old, &new).map_err(text),
        }
    }

    /// Applies an edit to one scene and stores that scene back in its file.
    fn edit_scene(
        &self,
        files: &Files,
        world: &mut World,
        path: &str,
        command: impl FnOnce(&Scene) -> Result<Command>,
    ) -> Result<()> {
        let scene = scene_in(world, files, path)?;
        let id = scene.id;
        let command = command(scene)?;
        world.apply(command).map_err(text)?;
        let mut new = files.clone();
        let bytes =
            serde_json::to_vec_pretty(world.scene(id).ok_or("scene vanished")?).map_err(text)?;
        new.insert(path.to_owned(), bytes);
        self.commit(files, new)
    }

    /// Runs one command line and returns what to print.
    pub fn run(&mut self, line: &str) -> Result<String> {
        self.execute(&split(line)?)
    }

    /// Like [`Shell::run`] for already separated words.
    pub fn execute(&mut self, words: &[String]) -> Result<String> {
        let Some((command, args)) = words.split_first() else {
            return Ok(String::new());
        };
        let flags: Vec<&str> = args
            .iter()
            .filter(|a| a.len() > 1 && a.starts_with('-'))
            .map(String::as_str)
            .collect();
        let args: Vec<&str> = args
            .iter()
            .filter(|a| !(a.len() > 1 && a.starts_with('-')))
            .map(String::as_str)
            .collect();
        let arg = |i: usize, what: &str| {
            args.get(i)
                .copied()
                .ok_or_else(|| format!("{command}: missing {what}"))
        };
        let files = self.files()?;
        let loaded = project::world_from_files(&files);
        let world = loaded.as_ref().ok();
        let path = args.first().copied().unwrap_or(".");

        Ok(match command.as_str() {
            "help" => HELP.to_owned(),
            "do" => {
                let words: Vec<String> = words[1..].to_vec();
                crate::engine::run_script(
                    &self.root.to_string_lossy(),
                    &crate::engine::statement(&words),
                    &crate::engine::Options::default(),
                )?
            }
            "pwd" => format!("/{}", self.cwd.join("/")),
            "cd" => {
                let target = if args.is_empty() { "/" } else { path };
                match self.locate(&files, world, target)? {
                    Location::File(f) if !f.ends_with(".scene") => {
                        return Err(format!("{target} is not a directory"));
                    }
                    _ => self.cwd = self.segments(target),
                }
                String::new()
            }
            "ls" => self.list(&files, world, path, flags.contains(&"-l"))?,
            "tree" => {
                let mut out = Vec::new();
                self.tree(&files, world, path, "", &mut out)?;
                out.join("\n")
            }
            "cat" => self.cat(&files, world, arg(0, "path")?)?,
            "info" => info(&files, &loaded),
            "find" => {
                let needle = arg(0, "text")?;
                let mut found: Vec<String> = files
                    .keys()
                    .filter(|k| k.contains(needle))
                    .map(|k| format!("/{k}"))
                    .collect();
                for (file, _) in files.iter().filter(|(k, _)| k.ends_with(".scene")) {
                    let Some(world) = world else { break };
                    let Ok(scene) = scene_in(world, &files, file) else {
                        continue;
                    };
                    for node in scene.nodes().filter(|n| n.name.contains(needle)) {
                        let mut names: Vec<&str> =
                            scene.ancestors(node.id).map(|n| n.name.as_str()).collect();
                        names.reverse();
                        found.push(format!("/{file}/{}", names.join("/")));
                    }
                }
                found.join("\n")
            }
            "grep" => {
                let needle = arg(0, "text")?;
                let below = match self.locate(&files, world, args.get(1).copied().unwrap_or("."))? {
                    Location::Dir(d) => d,
                    Location::File(f) => f,
                    Location::Node(..) => return Err("grep works on files".into()),
                };
                files
                    .iter()
                    .filter(|(k, _)| k.starts_with(&below))
                    .filter_map(|(k, v)| Some((k, std::str::from_utf8(v).ok()?)))
                    .flat_map(|(k, v)| {
                        v.lines()
                            .enumerate()
                            .filter(|(_, l)| l.contains(needle))
                            .map(move |(n, l)| format!("/{k}:{}: {}", n + 1, l.trim()))
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            }
            "write" => {
                let target = arg(0, "file")?;
                let mut content = args[1..].join(" ");
                content.push('\n');
                self.put(&files, target, content.into_bytes())?;
                String::new()
            }
            "add" => {
                let source = arg(0, "disk file")?;
                let name = Path::new(source)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .ok_or("not a file name")?;
                let bytes = std::fs::read(source).map_err(|e| format!("{source}: {e}"))?;
                let mut target = args.get(1).copied().unwrap_or(name).to_owned();
                if let Ok(Location::Dir(_)) = self.locate(&files, world, &target) {
                    target = format!("{target}/{name}");
                }
                self.put(&files, &target, bytes)?;
                format!("added {target}")
            }
            "extract" => {
                let source = arg(0, "path")?;
                let content = match self.locate(&files, world, source)? {
                    Location::File(f) => files[&f].clone(),
                    _ => return Err("extract takes a file; use `ult unpack` for everything".into()),
                };
                let name = source.rsplit('/').next().unwrap_or(source);
                let target = args.get(1).copied().unwrap_or(name);
                if Path::new(target).exists() && !flags.contains(&"-f") {
                    return Err(format!("{target} exists, use -f to replace it"));
                }
                std::fs::write(target, content).map_err(|e| format!("{target}: {e}"))?;
                format!("wrote {target}")
            }
            "edit" => self.edit(&files, world, arg(0, "file")?)?,
            "mkdir" => {
                let target = arg(0, "path")?;
                if self.locate(&files, world, target).is_ok() {
                    return Err(format!("{target} already exists"));
                }
                match self.parent_of(&files, world, target)? {
                    (Location::Dir(dir), name) => {
                        let dir = format!("{dir}{name}/");
                        check_path(&dir).map_err(text)?;
                        let mut new = files.clone();
                        new.insert(dir, Vec::new());
                        self.commit(&files, new)?;
                    }
                    (Location::Node(file, parent), name) => {
                        let mut world = loaded.map_err(text)?;
                        self.edit_scene(&files, &mut world, &file, |scene| {
                            let mut node = Node::new(scene.next_id(), name, NodeKind::Empty);
                            node.parent = parent;
                            Ok(Command::PutNode {
                                scene: scene.id,
                                node: Box::new(node),
                            })
                        })?;
                    }
                    (Location::File(f), _) => return Err(format!("{f} is not a directory")),
                }
                String::new()
            }
            "rm" => {
                let target = arg(0, "path")?;
                let recursive = flags.iter().any(|f| f.contains('r'));
                match self.locate(&files, world, target)? {
                    Location::File(f) => {
                        if f == MANIFEST {
                            return Err("the manifest cannot be removed".into());
                        }
                        let mut new = files.clone();
                        new.remove(&f);
                        self.commit(&files, new)?;
                    }
                    Location::Dir(d) => {
                        if d.is_empty() {
                            return Err("cannot remove the project root".into());
                        }
                        if !recursive && files.keys().any(|k| k.starts_with(&d) && *k != d) {
                            return Err(format!("{target} is not empty, use rm -r"));
                        }
                        let mut new = files.clone();
                        new.retain(|k, _| !k.starts_with(&d));
                        self.commit(&files, new)?;
                    }
                    Location::Node(file, Some(id)) => {
                        let mut world = loaded.map_err(text)?;
                        self.edit_scene(&files, &mut world, &file, |scene| {
                            if !recursive && scene.children(id).next().is_some() {
                                return Err(format!("{target} has children, use rm -r"));
                            }
                            Ok(Command::RemoveNode {
                                scene: scene.id,
                                id,
                            })
                        })?;
                    }
                    Location::Node(file, None) => {
                        let mut new = files.clone();
                        new.remove(&file);
                        self.commit(&files, new)?;
                    }
                }
                String::new()
            }
            "mv" | "cp" => {
                let (from, to) = (arg(0, "source")?, arg(1, "destination")?);
                let moving = command == "mv";
                match self.locate(&files, world, from)? {
                    Location::Node(file, Some(id)) => {
                        let world = loaded.map_err(text)?;
                        self.transfer_node(&files, world, &file, id, to, moving)?;
                    }
                    source => self.transfer(&files, world, source, to, moving)?,
                }
                String::new()
            }
            other => return Err(format!("unknown command '{other}', try help")),
        })
    }

    fn list(&self, files: &Files, world: Option<&World>, path: &str, long: bool) -> Result<String> {
        let location = match self.locate(files, world, path)? {
            Location::File(f) if f.ends_with(".scene") && world.is_some() => {
                Location::Node(f, None)
            }
            other => other,
        };
        Ok(match location {
            Location::File(f) => {
                if long {
                    format!("{:>9}  {f}", files[&f].len())
                } else {
                    f
                }
            }
            Location::Dir(d) => entries(files, &d)
                .into_iter()
                .map(|(name, dir, size)| {
                    let slash = if dir { "/" } else { "" };
                    if long {
                        let size = if dir { "-".into() } else { size.to_string() };
                        format!("{size:>9}  {name}{slash}")
                    } else {
                        format!("{name}{slash}")
                    }
                })
                .collect::<Vec<_>>()
                .join("\n"),
            Location::Node(file, parent) => {
                let world = world.ok_or("the project does not load")?;
                let scene = scene_in(world, files, &file)?;
                let siblings = children(scene, parent);
                siblings
                    .iter()
                    .map(|node| {
                        let dir = scene.children(node.id).next().is_some();
                        let slash = if dir { "/" } else { "" };
                        let name = label(&siblings, node);
                        if long {
                            format!("{:>9}  {name}{slash}", node_kind(world, node))
                        } else {
                            format!("{name}{slash}")
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            }
        })
    }

    fn tree(
        &self,
        files: &Files,
        world: Option<&World>,
        path: &str,
        indent: &str,
        out: &mut Vec<String>,
    ) -> Result<()> {
        for name in self.list(files, world, path, false)?.lines() {
            out.push(format!("{indent}{name}"));
            let child = format!(
                "{}/{}",
                path.trim_end_matches('/'),
                name.trim_end_matches('/')
            );
            let child = if path == "." {
                name.trim_end_matches('/').to_owned()
            } else {
                child
            };
            if name.ends_with('/') || (name.ends_with(".scene") && world.is_some()) {
                self.tree(files, world, &child, &format!("{indent}  "), out)?;
            }
            if out.len() > 5000 {
                return Err("too large to show; list a subfolder".into());
            }
        }
        Ok(())
    }

    fn cat(&self, files: &Files, world: Option<&World>, path: &str) -> Result<String> {
        Ok(match self.locate(files, world, path)? {
            Location::File(f) => match std::str::from_utf8(&files[&f]) {
                Ok(text) => text.trim_end().to_owned(),
                Err(_) => format!("binary file, {} bytes (use extract)", files[&f].len()),
            },
            Location::Node(file, Some(id)) => {
                let world = world.ok_or("the project does not load")?;
                let scene = scene_in(world, files, &file)?;
                let node = scene.get(id).ok_or("no such node")?;
                let mut value = json!({ "node": node });
                if let Some(asset) = node.asset().and_then(|a| world.asset(a)) {
                    value["asset"] = serde_json::to_value(asset).map_err(text)?;
                }
                if let Some(material) = node.material.and_then(|m| world.material(m)) {
                    value["material"] = serde_json::to_value(material).map_err(text)?;
                }
                serde_json::to_string_pretty(&value).map_err(text)?
            }
            _ => return Err(format!("{path} is a directory")),
        })
    }

    /// Creates or replaces a file.
    fn put(&self, files: &Files, path: &str, content: Vec<u8>) -> Result<()> {
        let target = self.segments(path).join("/");
        check_path(&target).map_err(text)?;
        if is_dir(files, &format!("{target}/")) {
            return Err(format!("{path} is a directory"));
        }
        let mut new = files.clone();
        new.insert(target, content);
        self.commit(files, new)
    }

    fn edit(&self, files: &Files, world: Option<&World>, path: &str) -> Result<String> {
        let content = match self.locate(files, world, path) {
            Ok(Location::File(f)) => files[&f].clone(),
            Ok(_) => return Err(format!("{path} is not a file")),
            Err(_) => Vec::new(),
        };
        let name = path.rsplit('/').next().unwrap_or("file");
        let temporary = std::env::temp_dir().join(format!("ult-{}-{name}", std::process::id()));
        std::fs::write(&temporary, &content).map_err(text)?;
        let editor = std::env::var("EDITOR")
            .unwrap_or_else(|_| if cfg!(windows) { "notepad" } else { "vi" }.to_owned());
        let status = std::process::Command::new(&editor)
            .arg(&temporary)
            .status()
            .map_err(|e| format!("cannot start {editor}: {e}"));
        let edited = std::fs::read(&temporary).map_err(text);
        let _ = std::fs::remove_file(&temporary);
        if !status?.success() {
            return Err("editor failed, nothing changed".into());
        }
        let edited = edited?;
        if edited == content {
            return Ok("unchanged".into());
        }
        self.put(files, path, edited)?;
        Ok(format!("saved {path}"))
    }

    fn transfer(
        &self,
        files: &Files,
        world: Option<&World>,
        source: Location,
        to: &str,
        moving: bool,
    ) -> Result<()> {
        let prefix = match &source {
            Location::File(f) | Location::Node(f, None) => f.clone(),
            Location::Dir(d) => d.clone(),
            Location::Node(..) => unreachable!("handled by transfer_node"),
        };
        if prefix.is_empty() || prefix == MANIFEST {
            return Err("that cannot be moved or copied".into());
        }
        let is_folder = prefix.ends_with('/');
        let source_name = prefix
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or("");
        let mut target = self.segments(to).join("/");
        // Copying into an existing directory keeps the name.
        if is_dir(files, &format!("{target}/")) || target.is_empty() {
            target = format!("{}/{source_name}", target)
                .trim_start_matches('/')
                .to_owned();
        }
        check_path(&target).map_err(text)?;
        if is_folder && format!("{target}/").starts_with(&prefix) {
            return Err("cannot put a directory inside itself".into());
        }
        if files.contains_key(&target) {
            return Err(format!("{to} already exists"));
        }
        let moved: Vec<(String, Vec<u8>)> = files
            .iter()
            .filter(|(k, _)| {
                if is_folder {
                    k.starts_with(&prefix)
                } else {
                    **k == prefix
                }
            })
            .map(|(k, v)| {
                let new_key = if is_folder {
                    format!("{target}/{}", &k[prefix.len()..])
                } else {
                    target.clone()
                };
                (new_key, v.clone())
            })
            .collect();
        let mut new = files.clone();
        if moving {
            new.retain(|k, _| {
                if is_folder {
                    !k.starts_with(&prefix)
                } else {
                    *k != prefix
                }
            });
        }
        for (path, content) in moved {
            let content = relabel(&path, content, moving, world)?;
            new.insert(path, content);
        }
        self.commit(files, new)
    }

    fn transfer_node(
        &self,
        files: &Files,
        mut world: World,
        file: &str,
        id: NodeId,
        to: &str,
        moving: bool,
    ) -> Result<()> {
        let existing = self.locate(files, Some(&world), to);
        let (target_file, parent, name) = match existing {
            Ok(Location::Node(f, parent)) => (f, parent, None),
            Ok(Location::File(f)) if f.ends_with(".scene") => (f, None, None),
            Ok(_) => return Err(format!("{to} is not a place for a node")),
            Err(_) => match self.parent_of(files, Some(&world), to)? {
                (Location::Node(f, parent), name) => (f, parent, Some(name)),
                _ => return Err("nodes can only move within their scene".into()),
            },
        };
        if target_file != file {
            return Err("nodes can only move within their scene".into());
        }
        self.edit_scene(files, &mut world, file, |scene| {
            let mut node = scene.get(id).ok_or("no such node")?.clone();
            if moving {
                // Keep the node where it is in the world when reparenting.
                if parent != node.parent {
                    let above = parent.map_or(Mat4::IDENTITY, |p| scene.world_matrix(p));
                    node.transform =
                        Transform::from_matrix(above.inverse() * scene.world_matrix(id));
                }
                node.parent = parent;
                if let Some(name) = name {
                    node.name = name;
                }
                Ok(Command::PutNode {
                    scene: scene.id,
                    node: Box::new(node),
                })
            } else {
                let mut commands = Vec::new();
                let mut ids = std::collections::HashMap::new();
                for (old, next) in scene.subtree(id).into_iter().zip(scene.next_id().0..) {
                    let mut copy = scene.get(old).ok_or("no such node")?.clone();
                    let new_id = NodeId(next);
                    ids.insert(old, new_id);
                    copy.id = new_id;
                    if old == id {
                        copy.parent = parent;
                        copy.name = name
                            .clone()
                            .unwrap_or_else(|| scene.unique_name(&copy.name));
                    } else {
                        copy.parent = copy.parent.and_then(|p| ids.get(&p).copied());
                    }
                    commands.push(Command::PutNode {
                        scene: scene.id,
                        node: Box::new(copy),
                    });
                }
                Ok(Command::Batch { commands })
            }
        })
    }
}

/// Keeps copied and renamed resources consistent: a copy gets a new identity and
/// both take their name from the new file name.
fn relabel(path: &str, content: Vec<u8>, moving: bool, world: Option<&World>) -> Result<Vec<u8>> {
    let kind = [".scene", ".model", ".mat"]
        .iter()
        .find(|k| path.ends_with(*k));
    let Some(kind) = kind else {
        return Ok(content);
    };
    let Ok(mut value) = serde_json::from_slice::<Value>(&content) else {
        return Ok(content);
    };
    let stem = path.rsplit('/').next().unwrap_or(path);
    let stem = stem.strip_suffix(kind).unwrap_or(stem);
    let stem = match stem.rsplit_once('-') {
        Some((name, short)) if short.len() == 8 && short.chars().all(|c| c.is_ascii_hexdigit()) => {
            name
        }
        _ => stem,
    };
    if !moving {
        value["id"] = match *kind {
            ".scene" => serde_json::to_value(SceneId::new()),
            ".model" => serde_json::to_value(AssetId::new()),
            _ => serde_json::to_value(MaterialId::new()),
        }
        .map_err(text)?;
    }
    let taken = world.is_some_and(|w| match *kind {
        ".scene" => w.scene_named(stem).is_some(),
        ".mat" => w.material_named(stem).is_some(),
        _ => false,
    });
    // Moving between folders keeps the name; renaming changes it.
    if !taken {
        value["name"] = Value::String(stem.to_owned());
    }
    serde_json::to_vec_pretty(&value).map_err(text)
}

/// Lists exactly the resource files that exist.
fn sync_manifest(files: &mut Files) -> Result<()> {
    let Some(bytes) = files.get(MANIFEST) else {
        return Ok(());
    };
    let Ok(mut manifest) = serde_json::from_slice::<Value>(bytes) else {
        return Ok(());
    };
    let mut changed = false;
    for (key, folder, extension) in [
        ("scenes", "Scenes/", ".scene"),
        ("assets", "Assets/Models/", ".model"),
        ("materials", "Assets/Materials/", ".mat"),
    ] {
        let listed: Vec<String> = serde_json::from_value(manifest[key].clone()).unwrap_or_default();
        let mut updated: Vec<String> = listed
            .iter()
            .filter(|p| files.contains_key(*p))
            .cloned()
            .collect();
        updated.extend(
            files
                .keys()
                .filter(|k| k.starts_with(folder) && k.ends_with(extension))
                .filter(|k| !listed.contains(k))
                .cloned(),
        );
        if updated != listed {
            manifest[key] = json!(updated);
            changed = true;
        }
    }
    // A removed default scene falls back to the first remaining one.
    if changed {
        let ids: Vec<Value> = manifest["scenes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| files.get(p.as_str()?))
            .filter_map(|b| serde_json::from_slice::<Value>(b).ok())
            .map(|v| v["id"].clone())
            .collect();
        if !ids.contains(&manifest["default_scene"]) {
            manifest["default_scene"] = ids.first().cloned().unwrap_or(Value::Null);
        }
        files.insert(
            MANIFEST.to_owned(),
            serde_json::to_vec_pretty(&manifest).map_err(text)?,
        );
    }
    Ok(())
}

fn node_kind<'a>(world: &'a World, node: &Node) -> &'a str {
    match node.kind {
        NodeKind::Empty => "group",
        NodeKind::Light(_) => "light",
        NodeKind::Camera(_) => "camera",
        NodeKind::Mesh { asset } => world.asset(asset).map_or("mesh", |a| a.geometry.kind()),
    }
}

fn info(files: &Files, loaded: &Result<World, project::ProjectError>) -> String {
    let size: usize = files.values().map(Vec::len).sum();
    match loaded {
        Err(e) => format!("this project does not load: {e}"),
        Ok(world) => {
            let scenes: Vec<String> = world
                .scenes()
                .map(|s| format!("{} ({} nodes)", s.name, s.len()))
                .collect();
            format!(
                "project   {}\nscenes    {}\nobjects   {}\nmaterials {}\ncode      {}\nfiles     {} ({size} bytes)",
                world.name,
                scenes.join(", "),
                world.assets().count(),
                world.materials().count(),
                world.sources().count(),
                files.len(),
            )
        }
    }
}
