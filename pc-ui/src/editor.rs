//! Editor state and actions, independent of any drawing so they can be tested.
//! Every change goes through the session's history and can be undone.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use glam::{Mat4, Vec3};
use ultimate_engine_core::animation::{self, Keyframe};
use ultimate_engine_core::interchange::{self, ModelFormat};
use ultimate_engine_core::project::ProjectError;
use ultimate_engine_core::query::{node_bounds, raycast};
use ultimate_engine_core::{
    Aabb, Asset, AssetId, Behavior, Command, Geometry, Material, MaterialId, MeshCache, Modifier,
    Node, NodeId, NodeKind, Project, Ray, Scene, SceneId, Transform, World,
};
use ultimate_engine_runtime::Game;
use ultimate_engine_script::Session;

use crate::team::TeamSession;

const LOG_LIMIT: usize = 500;

/// `name`, or `name_2`, `name_3`... not yet in `taken`, which it joins.
fn fresh_name(name: &str, taken: &mut HashSet<String>) -> String {
    let stem = name
        .rsplit_once('_')
        .filter(|(_, n)| n.parse::<u64>().is_ok())
        .map_or(name, |(stem, _)| stem);
    let fresh = (2u64..)
        .map(|i| format!("{stem}_{i}"))
        .find(|n| !taken.contains(n))
        .expect("unbounded names");
    taken.insert(fresh.clone());
    fresh
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Input,
    Info,
    Error,
}

pub struct Editor {
    pub session: Session,
    project: Option<Project>,
    saved_changes: u64,
    pub selection: Vec<NodeId>,
    pub log: Vec<(Level, String)>,
    pub game: Option<Game>,
    /// Changes whenever a different project replaces this one.
    pub generation: u64,
    /// Playhead of the timeline while it previews animations.
    pub preview: Option<f32>,
    /// Set while working with others.
    pub team: Option<TeamSession>,
}

impl Editor {
    pub fn new(world: World) -> Self {
        Self {
            session: Session::new(world),
            project: None,
            saved_changes: 0,
            selection: Vec::new(),
            log: Vec::new(),
            game: None,
            generation: 0,
            preview: None,
            team: None,
        }
    }

    /// A new project with a little content, so the viewport is not empty.
    pub fn starter() -> Self {
        let mut editor = Self::new(World::new("untitled"));
        editor
            .session
            .run("plane floor size=12,12 color=#8a8f9a rough=0.85\nbox cube bevel=0.04 at=0,0.5,0\nlight sun type=sun at=-2,4,1 dir=-0.6,-1,0.35")
            .expect("the starter scene is valid");
        editor.saved_changes = editor.session.history.changes();
        editor
    }

    pub fn info(&mut self, text: impl Into<String>) {
        self.push_log(Level::Info, text.into());
    }

    pub fn error(&mut self, text: impl Into<String>) {
        self.push_log(Level::Error, text.into());
    }

    fn push_log(&mut self, level: Level, text: String) {
        if text.is_empty() {
            return;
        }
        if self.log.len() >= LOG_LIMIT {
            self.log.remove(0);
        }
        self.log.push((level, text));
    }

    /// Logs the error of a fallible action.
    pub fn report<T>(&mut self, result: Result<T, String>) -> Option<T> {
        match result {
            Ok(value) => Some(value),
            Err(error) => {
                self.error(error);
                None
            }
        }
    }

    pub fn world(&self) -> &World {
        &self.session.world
    }

    pub fn scene(&self) -> &Scene {
        self.session.current_scene()
    }

    pub fn scene_id(&self) -> SceneId {
        self.session.scene
    }

    pub fn node(&self, id: NodeId) -> Option<&Node> {
        self.scene().get(id)
    }

    pub fn primary(&self) -> Option<NodeId> {
        self.selection.last().copied()
    }

    /// The scene as shown: posed at the playhead while previewing.
    pub fn view_scene(&self) -> Cow<'_, Scene> {
        match self.preview {
            Some(time) => animation::posed(self.scene(), time),
            None => Cow::Borrowed(self.scene()),
        }
    }

    pub fn shown_transform(&self, node: &Node) -> Transform {
        match (self.preview, animation::of(&node.behaviors)) {
            (Some(time), Some(a)) => a.sample(time, node.transform),
            _ => node.transform,
        }
    }

    /// Whether editing this node's transform records keys at the playhead.
    pub fn keys_on_edit(&self, node: &Node) -> bool {
        self.preview.is_some() && animation::of(&node.behaviors).is_some()
    }

    /// Gives a node a new transform. While previewing an animated node this
    /// keys the changed channels (position, rotation, scale) instead of moving
    /// the rest pose.
    pub fn transform_command(
        &self,
        id: NodeId,
        transform: Transform,
        changed: [bool; 3],
    ) -> Option<Command> {
        let mut node = self.node(id)?.clone();
        match self.preview {
            Some(time) if self.keys_on_edit(&node) => {
                let key = Keyframe {
                    time,
                    position: changed[0].then_some(transform.position),
                    rotation: changed[1].then_some(transform.rotation),
                    scale: changed[2].then_some(transform.scale),
                };
                if key.is_empty() {
                    return None;
                }
                for behavior in &mut node.behaviors {
                    if let Behavior::Animate(a) = behavior {
                        a.set_key(key);
                    }
                }
            }
            _ => node.transform = transform,
        }
        Some(Command::PutNode {
            scene: self.scene_id(),
            node: Box::new(node),
        })
    }

    // ---- animation ---------------------------------------------------------

    /// Keys the shown pose of every selected node at `time`.
    pub fn add_key(&mut self, time: f32) {
        let commands: Vec<Command> = self
            .selection
            .iter()
            .filter_map(|&id| {
                let mut node = self.node(id)?.clone();
                let pose = self.shown_transform(&node);
                let key = Keyframe {
                    time,
                    position: Some(pose.position),
                    rotation: Some(pose.rotation),
                    scale: Some(pose.scale),
                };
                let mut animation = animation::of(&node.behaviors).cloned().unwrap_or_default();
                animation.set_key(key);
                node.behaviors
                    .retain(|b| !matches!(b, Behavior::Animate(_)));
                node.behaviors.push(Behavior::Animate(animation));
                Some(Command::PutNode {
                    scene: self.scene_id(),
                    node: Box::new(node),
                })
            })
            .collect();
        if commands.is_empty() {
            self.info("select an object to key");
            return;
        }
        let result = self.apply("add key", Command::Batch { commands });
        self.report(result);
    }

    /// Removes the keys at `time` from the selected nodes.
    pub fn delete_keys(&mut self, time: f32) {
        let commands: Vec<Command> = self
            .selection
            .iter()
            .filter_map(|&id| {
                let mut node = self.node(id)?.clone();
                let mut animation = animation::of(&node.behaviors)?.clone();
                if !animation.remove_key(time) {
                    return None;
                }
                node.behaviors
                    .retain(|b| !matches!(b, Behavior::Animate(_)));
                if !animation.keys.is_empty() {
                    node.behaviors.push(Behavior::Animate(animation));
                }
                Some(Command::PutNode {
                    scene: self.scene_id(),
                    node: Box::new(node),
                })
            })
            .collect();
        if !commands.is_empty() {
            let result = self.apply("delete key", Command::Batch { commands });
            self.report(result);
        }
    }

    // ---- project -----------------------------------------------------------

    pub fn path(&self) -> Option<&Path> {
        self.project.as_ref().map(Project::root)
    }

    /// Stops writing the project file, for when a team server takes over.
    pub fn release_project(&mut self) {
        self.project = None;
    }

    /// Treats the world as an unsaved copy, asking before quit if `unsaved`.
    pub fn keep_copy(&mut self, unsaved: bool) {
        self.saved_changes = if unsaved {
            u64::MAX
        } else {
            self.session.history.changes()
        };
    }

    /// Whether quitting now would lose work.
    pub fn dirty(&self) -> bool {
        match &self.team {
            // The server saves; only unconfirmed edits could be lost.
            Some(team) if team.joined() => team.unsent(self.session.history.changes()),
            _ => self.session.history.changes() != self.saved_changes,
        }
    }

    pub fn title(&self) -> String {
        let mark = if self.dirty() { "● " } else { "" };
        let place = match &self.team {
            Some(team) => format!(" (team, {} online)", team.peers.len()),
            None => self
                .path()
                .and_then(|p| p.file_name())
                .map_or_else(String::new, |n| format!(" ({})", n.to_string_lossy())),
        };
        format!("{mark}{}{place} — Ultimate Engine", self.world().name)
    }

    fn replace_world(&mut self, world: World, project: Option<Project>) {
        self.team = None;
        self.generation += 1;
        self.session = Session::new(world);
        self.project = project;
        self.saved_changes = 0;
        self.selection.clear();
        self.game = None;
    }

    pub fn new_project(&mut self) {
        let mut fresh = Self::starter();
        fresh.generation = self.generation + 1;
        let log = std::mem::take(&mut self.log);
        *self = fresh;
        self.log = log;
    }

    pub fn open(&mut self, path: PathBuf) -> Result<(), String> {
        let (project, world) = Project::open(&path).map_err(|e| e.to_string())?;
        let scene = self.session.current_scene().name.clone();
        let reload = self.path() == Some(path.as_path());
        self.replace_world(world, Some(project));
        // Keep looking at the same scene when reloading.
        if reload && let Some(found) = self.world().scene_named(&scene) {
            self.session.scene = found.id;
        }
        self.info(format!("opened {}", path.display()));
        Ok(())
    }

    /// Saves to the current location; `Ok(false)` when there is none yet.
    pub fn save(&mut self, force: bool) -> Result<bool, ProjectError> {
        if self.team.is_some() {
            self.info("the team server saves every change");
            return Ok(true);
        }
        let Some(project) = &mut self.project else {
            return Ok(false);
        };
        project.save(&self.session.world, force)?;
        self.saved_changes = self.session.history.changes();
        let message = format!("saved {}", project.root().display());
        self.info(message);
        Ok(true)
    }

    /// Saves to a new location, taking the project's other files along. In a
    /// team this writes a copy and keeps working with the team.
    pub fn save_as(&mut self, path: PathBuf, overwrite: bool) -> Result<(), String> {
        if self.team.is_some() {
            Project::save_as(&self.session.world, None, &path, overwrite)
                .map_err(|e| e.to_string())?;
            self.info(format!("saved a copy to {}", path.display()));
            return Ok(());
        }
        if self.world().name == "untitled"
            && let Some(name) = path.file_stem().and_then(|n| n.to_str())
        {
            let name = name.to_owned();
            self.apply("rename project", Command::SetWorldName { name })?;
        }
        let source = self.path().map(Path::to_path_buf);
        let project = Project::save_as(&self.session.world, source.as_deref(), &path, overwrite)
            .map_err(|e| e.to_string())?;
        self.project = Some(project);
        self.saved_changes = self.session.history.changes();
        self.info(format!("saved {}", path.display()));
        Ok(())
    }

    /// Files another program (or an AI agent) changed since loading.
    pub fn external_changes(&self) -> Vec<String> {
        self.project
            .as_ref()
            .map(Project::external_changes)
            .unwrap_or_default()
    }

    // ---- editing -----------------------------------------------------------

    pub fn apply(&mut self, label: &str, command: Command) -> Result<(), String> {
        self.session
            .history
            .execute(&mut self.session.world, label, command)
            .map_err(|e| e.to_string())
    }

    /// Like [`Editor::apply`], merging a continuous drag into one undo step.
    pub fn apply_merged(&mut self, key: &str, label: &str, command: Command) -> Result<(), String> {
        self.session
            .history
            .execute_merged(&mut self.session.world, key, label, command)
            .map_err(|e| e.to_string())
    }

    pub fn end_drag(&mut self) {
        self.session.history.end_merge();
    }

    /// Changes one node; identical results are not recorded.
    pub fn update_node(&mut self, id: NodeId, key: &str, edit: impl FnOnce(&mut Node)) {
        let Some(before) = self.node(id) else { return };
        let mut node = before.clone();
        edit(&mut node);
        if node == *before {
            return;
        }
        let command = Command::PutNode {
            scene: self.scene_id(),
            node: Box::new(node),
        };
        let result = self.apply_merged(&format!("{key}:{id}"), key, command);
        self.report(result);
    }

    /// Changes a node's shape without affecting other users of the same asset.
    pub fn update_shape(&mut self, id: NodeId, geometry: Geometry, modifiers: Vec<Modifier>) {
        let Some(node) = self.node(id).cloned() else {
            return;
        };
        let Some(asset) = node.asset().and_then(|a| self.world().asset(a)).cloned() else {
            return;
        };
        if asset.geometry == geometry && asset.modifiers == modifiers {
            return;
        }
        let shared = self.world().asset_users(asset.id) > 1;
        let mut changed = asset;
        changed.geometry = geometry;
        changed.modifiers = modifiers;
        let mut commands = Vec::new();
        if shared {
            changed.id = AssetId::new();
        }
        let new_id = changed.id;
        commands.push(Command::PutAsset {
            asset: Box::new(changed),
        });
        if shared {
            let mut node = node;
            node.kind = NodeKind::Mesh { asset: new_id };
            commands.push(Command::PutNode {
                scene: self.scene_id(),
                node: Box::new(node),
            });
        }
        let result = self.apply_merged(
            &format!("shape:{id}"),
            "edit shape",
            Command::Batch { commands },
        );
        self.report(result);
    }

    pub fn put_material(&mut self, material: Material) {
        let key = format!("material:{}", material.id);
        let result = self.apply_merged(
            &key,
            "edit material",
            Command::PutMaterial {
                material: Box::new(material),
            },
        );
        self.report(result);
    }

    /// Gives the nodes (and the meshes inside groups) a material, adding it to
    /// the project if needed.
    pub fn assign_material(&mut self, ids: &[NodeId], material: &Material) {
        let mut commands = Vec::new();
        let existing: Option<MaterialId> = self
            .world()
            .material(material.id)
            .map(|m| m.id)
            .or_else(|| self.world().material_named(&material.name).map(|m| m.id));
        let id = existing.unwrap_or(material.id);
        if existing.is_none() {
            commands.push(Command::PutMaterial {
                material: Box::new(material.clone()),
            });
        }
        let scene = self.scene();
        for &root in ids {
            for child in scene.subtree(root) {
                let Some(node) = scene.get(child) else {
                    continue;
                };
                if node.asset().is_some() && node.material != Some(id) {
                    let mut node = node.clone();
                    node.material = Some(id);
                    commands.push(Command::PutNode {
                        scene: scene.id,
                        node: Box::new(node),
                    });
                }
            }
        }
        if !commands.is_empty() {
            let result = self.apply("assign material", Command::Batch { commands });
            self.report(result);
        }
    }

    /// Runs a script; new top level objects become the selection.
    pub fn run(&mut self, script: &str) -> bool {
        self.push_log(Level::Input, script.to_owned());
        let before: std::collections::HashSet<NodeId> =
            self.scene().nodes().map(|n| n.id).collect();
        let scene = self.scene_id();
        match self.session.run(script) {
            Ok(report) => {
                self.info(report.text());
                if scene == self.scene_id() && report.nodes_created > 0 {
                    self.selection = self
                        .scene()
                        .nodes()
                        .filter(|n| !before.contains(&n.id))
                        .filter(|n| n.parent.is_none_or(|p| before.contains(&p)))
                        .map(|n| n.id)
                        .collect();
                }
                self.prune_selection();
                true
            }
            Err(error) => {
                self.error(error.to_string());
                false
            }
        }
    }

    pub fn prune_selection(&mut self) {
        self.session.refresh();
        let scene = self.session.current_scene();
        self.selection.retain(|&id| scene.get(id).is_some());
    }

    pub fn undo(&mut self) {
        let result = self
            .session
            .history
            .undo(&mut self.session.world)
            .map_err(|e| e.to_string());
        if let Some(Some(label)) = self.report(result) {
            self.info(format!("undo: {label}"));
        }
        self.prune_selection();
    }

    pub fn redo(&mut self) {
        let result = self
            .session
            .history
            .redo(&mut self.session.world)
            .map_err(|e| e.to_string());
        if let Some(Some(label)) = self.report(result) {
            self.info(format!("redo: {label}"));
        }
        self.prune_selection();
    }

    /// Selected nodes that are not inside another selected node.
    pub fn selected_roots(&self) -> Vec<NodeId> {
        let scene = self.scene();
        self.selection
            .iter()
            .copied()
            .filter(|&id| {
                !scene
                    .ancestors(id)
                    .skip(1)
                    .any(|a| self.selection.contains(&a.id))
            })
            .collect()
    }

    pub fn delete_selection(&mut self) {
        let scene = self.scene_id();
        let roots = self.selected_roots();
        if roots.is_empty() {
            return;
        }
        let removed: Vec<NodeId> = roots
            .iter()
            .flat_map(|&id| self.scene().subtree(id))
            .collect();
        // Assets used only by deleted nodes go in the same step, so undo
        // restores them too.
        let mut uses: BTreeMap<AssetId, usize> = BTreeMap::new();
        for asset in removed.iter().filter_map(|&id| self.node(id)?.asset()) {
            *uses.entry(asset).or_default() += 1;
        }
        let mut commands: Vec<Command> = roots
            .into_iter()
            .map(|id| Command::RemoveNode { scene, id })
            .collect();
        commands.extend(
            uses.into_iter()
                .filter(|&(asset, count)| self.world().asset_users(asset) == count)
                .map(|(id, _)| Command::RemoveAsset { id }),
        );
        let result = self.apply("delete", Command::Batch { commands });
        if self.report(result).is_some() {
            self.info(format!("deleted {} nodes", removed.len()));
        }
        self.prune_selection();
    }

    /// Copies the selection, offset so the copies are visible.
    pub fn duplicate_selection(&mut self) {
        let scene = self.scene();
        let mut next = scene.next_id().0;
        let mut taken: HashSet<String> = scene.nodes().map(|n| n.name.clone()).collect();
        let mut commands = Vec::new();
        let mut copies = Vec::new();
        for root in self.selected_roots() {
            let mut ids = HashMap::new();
            for old in scene.subtree(root) {
                let Some(source) = scene.get(old) else {
                    continue;
                };
                let mut node = source.clone();
                node.id = NodeId(next);
                next += 1;
                node.name = fresh_name(&source.name, &mut taken);
                ids.insert(old, node.id);
                if old == root {
                    node.transform.position += Vec3::new(0.5, 0.0, 0.5);
                    copies.push(node.id);
                } else {
                    node.parent = node.parent.and_then(|p| ids.get(&p).copied());
                }
                commands.push(Command::PutNode {
                    scene: scene.id,
                    node: Box::new(node),
                });
            }
        }
        if commands.is_empty() {
            return;
        }
        let result = self.apply("duplicate", Command::Batch { commands });
        if self.report(result).is_some() {
            self.selection = copies;
        }
    }

    pub fn group_selection(&mut self) {
        let roots = self.selected_roots();
        if roots.is_empty() {
            return;
        }
        let scene = self.scene();
        let center = roots
            .iter()
            .map(|&id| scene.world_position(id))
            .sum::<Vec3>()
            / roots.len() as f32;
        let parent = scene.get(roots[0]).and_then(|n| n.parent);
        let id = scene.next_id();
        let mut group = Node::new(id, scene.unique_name("group"), NodeKind::Empty);
        let parent_matrix = parent.map_or(Mat4::IDENTITY, |p| scene.world_matrix(p));
        group.parent = parent;
        group.transform.position = parent_matrix.inverse().transform_point3(center);
        let group_world = parent_matrix * group.transform.matrix();
        let mut commands = vec![Command::PutNode {
            scene: scene.id,
            node: Box::new(group),
        }];
        for &root in &roots {
            let Some(mut node) = scene.get(root).cloned() else {
                continue;
            };
            node.transform =
                Transform::from_matrix(group_world.inverse() * scene.world_matrix(root));
            node.parent = Some(id);
            commands.push(Command::PutNode {
                scene: scene.id,
                node: Box::new(node),
            });
        }
        let result = self.apply("group", Command::Batch { commands });
        if self.report(result).is_some() {
            self.selection = vec![id];
        }
    }

    /// Moves a node under `parent` (or to the top), keeping its world placement.
    pub fn reparent(&mut self, id: NodeId, parent: Option<NodeId>) {
        let scene = self.scene();
        let Some(mut node) = scene.get(id).cloned() else {
            return;
        };
        if node.parent == parent || parent == Some(id) {
            return;
        }
        let above = parent.map_or(Mat4::IDENTITY, |p| scene.world_matrix(p));
        if above.determinant().abs() > 1e-12 {
            node.transform = Transform::from_matrix(above.inverse() * scene.world_matrix(id));
        }
        node.parent = parent;
        let command = Command::PutNode {
            scene: scene.id,
            node: Box::new(node),
        };
        let result = self.apply("reparent", command);
        self.report(result);
    }

    pub fn rename(&mut self, id: NodeId, name: &str) {
        let name = name.trim();
        if name.is_empty() || self.node(id).is_some_and(|n| n.name == name) {
            return;
        }
        let name = self.scene().unique_name(name);
        self.update_node(id, "rename", |n| n.name = name);
        self.end_drag();
    }

    pub fn add_scene(&mut self) {
        let name = (1..)
            .map(|i| format!("scene_{i}"))
            .find(|n| self.world().scene_named(n).is_none())
            .expect("unbounded names");
        let scene = Scene::new(name);
        let id = scene.id;
        let result = self.apply(
            "add scene",
            Command::AddScene {
                scene: Box::new(scene),
                index: None,
            },
        );
        if self.report(result).is_some() {
            self.session.scene = id;
            self.selection.clear();
        }
    }

    pub fn select(&mut self, id: NodeId, additive: bool) {
        if additive {
            if let Some(i) = self.selection.iter().position(|&s| s == id) {
                self.selection.remove(i);
                return;
            }
        } else {
            self.selection.clear();
        }
        self.selection.push(id);
    }

    /// Clicking in the viewport selects the whole object first, and a part of it
    /// on the next click.
    pub fn pick(&mut self, ray: Ray, cache: &mut MeshCache, additive: bool) {
        let scene = self.view_scene();
        let hit = raycast(&self.session.world, &scene, ray, cache);
        let Some(hit) = hit else {
            if !additive {
                self.selection.clear();
            }
            return;
        };
        let chain: Vec<NodeId> = scene.ancestors(hit.node).map(|n| n.id).collect();
        drop(scene);
        let target = match self
            .primary()
            .and_then(|p| chain.iter().position(|&c| c == p))
        {
            Some(i) if !additive => chain[i.saturating_sub(1)],
            _ => chain.last().copied().unwrap_or(hit.node),
        };
        self.select(target, additive);
    }

    /// Bounds of the selection, or of everything.
    pub fn focus_bounds(&self, cache: &mut MeshCache) -> Aabb {
        let scene = self.scene();
        let ids: Vec<NodeId> = if self.selection.is_empty() {
            scene.roots().map(|n| n.id).collect()
        } else {
            self.selection.clone()
        };
        ids.iter().fold(Aabb::EMPTY, |b, &id| {
            b.union(node_bounds(self.world(), scene, id, cache))
        })
    }

    pub fn add_asset_instance(&mut self, asset: &Asset, at: Vec3) {
        let scene = self.scene();
        let id = scene.next_id();
        let mut node = Node::new(
            id,
            scene.unique_name(&asset.name),
            NodeKind::Mesh { asset: asset.id },
        );
        node.transform.position = at;
        let command = Command::PutNode {
            scene: scene.id,
            node: Box::new(node),
        };
        let result = self.apply("add instance", command);
        if self.report(result).is_some() {
            self.selection = vec![id];
        }
    }

    /// Adds a `.glb` or `.obj` model as a new group.
    pub fn import_model(&mut self, path: &Path) -> Result<(), String> {
        let format = ModelFormat::of(path).ok_or("import reads .glb or .obj")?;
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let name = path.file_stem().and_then(|n| n.to_str()).unwrap_or("model");
        let (command, root) =
            interchange::import(self.world(), self.scene_id(), name, format, &bytes)?;
        self.apply("import", command)?;
        self.selection = vec![root];
        self.info(format!("imported {}", path.display()));
        Ok(())
    }

    pub fn export_model(&mut self, path: &Path) -> Result<(), String> {
        let format = ModelFormat::of(path).ok_or("export writes .glb or .obj")?;
        let bytes = interchange::export(self.world(), self.scene(), format)?;
        std::fs::write(path, bytes).map_err(|e| format!("{}: {e}", path.display()))?;
        self.info(format!("exported {}", path.display()));
        Ok(())
    }

    // ---- playing -------------------------------------------------------------

    pub fn play(&mut self) {
        match Game::new(self.world(), self.scene_id()) {
            Ok(game) => {
                if game.player().is_none() {
                    self.info("playing without a player: add `hero me player` to control one");
                }
                self.game = Some(game);
            }
            Err(e) => self.error(e),
        }
    }

    pub fn stop(&mut self) {
        if let Some(game) = self.game.take() {
            self.info(format!("stopped: {}", game.summary()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editor() -> Editor {
        let mut e = Editor::new(World::new("test"));
        assert!(e.run("table t at=1,0,0\nbox solo at=4,0.5,0"));
        e
    }

    fn id(e: &Editor, name: &str) -> NodeId {
        e.scene().find(name).unwrap().id
    }

    #[test]
    fn duplicating_and_deleting_groups_keeps_names_unique_and_assets_tidy() {
        let mut e = editor();
        e.selection = vec![id(&e, "t")];
        e.duplicate_selection();
        let copy = e.primary().unwrap();
        assert_eq!(e.node(copy).unwrap().name, "t_2");
        let mut names: Vec<&str> = e.scene().nodes().map(|n| n.name.as_str()).collect();
        let total = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), total, "{names:?}");

        e.selection = vec![id(&e, "solo")];
        let assets = e.world().assets().count();
        e.delete_selection();
        assert_eq!(e.world().assets().count(), assets - 1);
        e.undo();
        assert_eq!(e.world().assets().count(), assets);
        assert!(e.scene().find("solo").is_some());
    }

    #[test]
    fn grouping_and_reparenting_keep_objects_in_place() {
        let mut e = editor();
        let before = e.scene().world_position(id(&e, "solo"));
        e.selection = vec![id(&e, "solo"), id(&e, "t")];
        e.group_selection();
        let group = e.primary().unwrap();
        assert_eq!(e.node(id(&e, "solo")).unwrap().parent, Some(group));
        assert!(e.scene().world_position(id(&e, "solo")).distance(before) < 1e-4);
        e.reparent(id(&e, "solo"), None);
        assert!(e.scene().world_position(id(&e, "solo")).distance(before) < 1e-4);
        e.reparent(group, Some(id(&e, "top")));
        assert_eq!(e.node(group).unwrap().parent, None, "cycles are refused");
    }

    #[test]
    fn editing_one_shared_shape_leaves_the_others() {
        let mut e = editor();
        let leg = id(&e, "leg");
        let asset = e.node(leg).unwrap().asset().unwrap();
        assert_eq!(e.world().asset_users(asset), 4);
        let bigger = Geometry::Box {
            size: Vec3::ONE,
            bevel: 0.0,
        };
        e.update_shape(leg, bigger.clone(), Vec::new());
        assert_eq!(e.world().asset_users(asset), 3);
        let new = e.node(leg).unwrap().asset().unwrap();
        assert_eq!(e.world().asset(new).unwrap().geometry, bigger);
        // Further edits update the now private asset in place.
        let count = e.world().assets().count();
        e.update_shape(leg, Geometry::Sphere { radius: 1.0 }, Vec::new());
        assert_eq!(e.world().assets().count(), count);
        e.end_drag();
        e.undo();
        assert_eq!(e.node(leg).unwrap().asset(), Some(asset));
    }

    #[test]
    fn picking_selects_the_object_then_its_part() {
        let mut e = editor();
        let mut cache = MeshCache::default();
        let down = Ray::new(Vec3::new(1.0, 5.0, 0.0), Vec3::NEG_Y);
        e.pick(down, &mut cache, false);
        assert_eq!(e.primary(), Some(id(&e, "t")));
        e.pick(down, &mut cache, false);
        assert_eq!(e.primary(), Some(id(&e, "top")));
        e.pick(
            Ray::new(Vec3::new(20.0, 5.0, 0.0), Vec3::NEG_Y),
            &mut cache,
            false,
        );
        assert!(e.selection.is_empty());
    }

    #[test]
    fn editing_while_previewing_keys_instead_of_moving_the_rest_pose() {
        let mut e = editor();
        let solo = id(&e, "solo");
        e.selection = vec![solo];
        e.add_key(0.0);
        e.add_key(2.0);
        e.preview = Some(2.0);
        let mut moved = e.node(solo).unwrap().transform;
        moved.position.y = 3.0;
        let command = e.transform_command(solo, moved, [true, false, false]);
        e.apply("move", command.unwrap()).unwrap();
        assert_eq!(e.node(solo).unwrap().transform.position.y, 0.5);
        assert_eq!(e.view_scene().world_position(solo).y, 3.0);
        e.preview = Some(1.0);
        assert_eq!(e.view_scene().world_position(solo).y, 1.75);
        e.delete_keys(2.0);
        e.delete_keys(0.0);
        assert!(animation::of(&e.node(solo).unwrap().behaviors).is_none());
    }

    #[test]
    fn saving_tracks_unsaved_changes_and_external_edits() {
        let dir = std::env::temp_dir().join(format!("ue-editor-{}", SceneId::new()));
        let mut e = editor();
        assert!(e.dirty());
        assert!(!e.save(false).unwrap(), "no location yet");
        let path = dir.join("game.ult");
        e.save_as(path.clone(), false).unwrap();
        assert!(!e.dirty());
        assert_eq!(e.world().name, "test");
        e.run("sphere s");
        assert!(e.dirty());
        assert!(e.save(false).unwrap());

        let mut other = Editor::new(World::new("other"));
        other.open(path.clone()).unwrap();
        other.run("torus ring");
        other.save(false).unwrap();
        assert!(!e.external_changes().is_empty());
        assert!(e.save(false).is_err());
        e.open(path).unwrap();
        assert!(e.scene().find("ring").is_some());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn playing_does_not_touch_the_project() {
        let mut e = Editor::new(World::new("g"));
        e.run("plane floor\nhero me player at=0,1,0");
        let changes = e.session.history.changes();
        e.play();
        let game = e.game.as_mut().unwrap();
        for _ in 0..60 {
            game.tick(&Default::default());
        }
        e.stop();
        assert_eq!(e.session.history.changes(), changes);
        assert_eq!(e.node(id(&e, "me")).unwrap().transform.position, Vec3::Y);
    }
}
