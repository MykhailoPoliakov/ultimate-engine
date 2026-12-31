//! Every authoring change is a [`Command`]: a small, serialisable value that is
//! validated, applied atomically and answered with its inverse. Undo, scripting,
//! AI tools and (later) collaboration all use this one path.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::id::{AssetId, MaterialId, NodeId, SceneId};
use crate::material::Material;
use crate::scene::{Environment, Node, NodeKind, Scene};
use crate::world::{Asset, World, next_revision};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Command {
    SetWorldName {
        name: String,
    },
    /// Inserts or replaces an asset.
    PutAsset {
        asset: Box<Asset>,
    },
    RemoveAsset {
        id: AssetId,
    },
    PutMaterial {
        material: Box<Material>,
    },
    RemoveMaterial {
        id: MaterialId,
    },
    AddScene {
        scene: Box<Scene>,
        #[serde(default)]
        index: Option<usize>,
    },
    RemoveScene {
        id: SceneId,
    },
    SetSceneInfo {
        scene: SceneId,
        name: String,
        environment: Environment,
    },
    SetDefaultScene {
        id: Option<SceneId>,
    },
    /// Creates or replaces a code file below `Source/`.
    PutSource {
        path: String,
        text: String,
    },
    RemoveSource {
        path: String,
    },
    /// Inserts or replaces a node.
    PutNode {
        scene: SceneId,
        node: Box<Node>,
    },
    /// Removes a node together with its children.
    RemoveNode {
        scene: SceneId,
        id: NodeId,
    },
    /// Puts removed nodes back at their former positions.
    RestoreNodes {
        scene: SceneId,
        nodes: Vec<(usize, Node)>,
    },
    /// Applied all-or-nothing.
    Batch {
        commands: Vec<Command>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum EditError {
    UnknownScene,
    UnknownNode(NodeId),
    UnknownAsset,
    UnknownMaterial,
    InUse(&'static str),
    Cycle,
    Invalid(String),
}

impl fmt::Display for EditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownScene => f.write_str("unknown scene"),
            Self::UnknownNode(id) => write!(f, "unknown node {id}"),
            Self::UnknownAsset => f.write_str("unknown asset"),
            Self::UnknownMaterial => f.write_str("unknown material"),
            Self::InUse(what) => write!(f, "{what} is still in use"),
            Self::Cycle => f.write_str("a node cannot be its own ancestor"),
            Self::Invalid(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for EditError {}

fn check_node(world: &World, scene: &Scene, node: &Node) -> Result<(), EditError> {
    if node.name.trim().is_empty() {
        return Err(EditError::Invalid("nodes need a name".into()));
    }
    // Names double as path segments in the `ult` shell.
    if node.name.contains(['/', '\\', '#']) {
        return Err(EditError::Invalid(format!(
            "node name '{}' cannot contain '/', '\\' or '#'",
            node.name
        )));
    }
    if !node.transform.is_finite() {
        return Err(EditError::Invalid(format!(
            "'{}' has a non-finite transform",
            node.name
        )));
    }
    if let Some(parent) = node.parent {
        if scene.get(parent).is_none() {
            return Err(EditError::UnknownNode(parent));
        }
        if parent == node.id || scene.ancestors(parent).any(|a| a.id == node.id) {
            return Err(EditError::Cycle);
        }
    }
    if node.asset().is_some_and(|a| world.asset(a).is_none()) {
        return Err(EditError::UnknownAsset);
    }
    if node.material.is_some_and(|m| world.material(m).is_none()) {
        return Err(EditError::UnknownMaterial);
    }
    for behavior in &node.behaviors {
        behavior.validate().map_err(EditError::Invalid)?;
    }
    if let Some(body) = node.body {
        body.validate().map_err(EditError::Invalid)?;
    }
    let optics = match node.kind {
        NodeKind::Light(l) => l.size.is_none_or(|s| (0.0..=1000.0).contains(&s)),
        NodeKind::Camera(c) => {
            (0.0..=10.0).contains(&c.aperture) && (0.0..=1.0e6).contains(&c.focus)
        }
        NodeKind::Empty | NodeKind::Mesh { .. } => true,
    };
    if !optics {
        return Err(EditError::Invalid(format!(
            "'{}' has a light size, aperture or focus out of range",
            node.name
        )));
    }
    Ok(())
}

impl World {
    /// Applies a command and returns the command that reverses it.
    pub fn apply(&mut self, command: Command) -> Result<Command, EditError> {
        Ok(match command {
            Command::SetWorldName { name } => Command::SetWorldName {
                name: std::mem::replace(&mut self.name, name),
            },
            Command::PutAsset { mut asset } => {
                asset.validate().map_err(EditError::Invalid)?;
                asset.revision = next_revision();
                let id = asset.id;
                match self.assets.insert(id, *asset) {
                    Some(old) => Command::PutAsset {
                        asset: Box::new(old),
                    },
                    None => Command::RemoveAsset { id },
                }
            }
            Command::RemoveAsset { id } => {
                if self.asset_users(id) > 0 {
                    return Err(EditError::InUse("asset"));
                }
                let asset = self
                    .assets
                    .shift_remove(&id)
                    .ok_or(EditError::UnknownAsset)?;
                Command::PutAsset {
                    asset: Box::new(asset),
                }
            }
            Command::PutMaterial { material } => {
                material.validate().map_err(EditError::Invalid)?;
                let id = material.id;
                match self.materials.insert(id, *material) {
                    Some(old) => Command::PutMaterial {
                        material: Box::new(old),
                    },
                    None => Command::RemoveMaterial { id },
                }
            }
            Command::RemoveMaterial { id } => {
                if self.material_users(id) > 0 {
                    return Err(EditError::InUse("material"));
                }
                let material = self
                    .materials
                    .shift_remove(&id)
                    .ok_or(EditError::UnknownMaterial)?;
                Command::PutMaterial {
                    material: Box::new(material),
                }
            }
            Command::AddScene { scene, index } => {
                if scene.name.trim().is_empty() {
                    return Err(EditError::Invalid("scenes need a name".into()));
                }
                if self.scenes.contains_key(&scene.id) {
                    return Err(EditError::Invalid("scene already exists".into()));
                }
                for node in scene.nodes() {
                    check_node(self, &scene, node)?;
                }
                let id = scene.id;
                let index = index.unwrap_or(self.scenes.len()).min(self.scenes.len());
                let mut scene = *scene;
                if let Some((start, end)) = self.id_block {
                    scene.reserve(start, end);
                }
                self.scenes.shift_insert(index, id, scene);
                Command::RemoveScene { id }
            }
            Command::RemoveScene { id } => {
                let index = self
                    .scenes
                    .get_index_of(&id)
                    .ok_or(EditError::UnknownScene)?;
                let scene = self
                    .scenes
                    .shift_remove(&id)
                    .ok_or(EditError::UnknownScene)?;
                Command::AddScene {
                    scene: Box::new(scene),
                    index: Some(index),
                }
            }
            Command::SetSceneInfo {
                scene,
                name,
                environment,
            } => {
                if name.trim().is_empty() {
                    return Err(EditError::Invalid("scenes need a name".into()));
                }
                if !(0.0..=10.0).contains(&environment.fog) {
                    return Err(EditError::Invalid("fog is 0 to 10 per metre".into()));
                }
                if !environment.wind.iter().all(|w| w.abs() <= 1000.0) {
                    return Err(EditError::Invalid("wind is at most 1000 m/s".into()));
                }
                let target = self.scenes.get_mut(&scene).ok_or(EditError::UnknownScene)?;
                Command::SetSceneInfo {
                    scene,
                    name: std::mem::replace(&mut target.name, name),
                    environment: std::mem::replace(&mut target.environment, environment),
                }
            }
            Command::SetDefaultScene { id } => {
                if id.is_some_and(|id| !self.scenes.contains_key(&id)) {
                    return Err(EditError::UnknownScene);
                }
                Command::SetDefaultScene {
                    id: std::mem::replace(&mut self.default_scene, id),
                }
            }
            Command::PutSource { path, text } => {
                crate::storage::check_path(&path).map_err(|e| EditError::Invalid(e.to_string()))?;
                if !path.starts_with("Source/") || path.ends_with('/') {
                    return Err(EditError::Invalid(format!(
                        "code files live below Source/, not '{path}'"
                    )));
                }
                match self.sources.insert(path.clone(), text) {
                    Some(old) => Command::PutSource { path, text: old },
                    None => Command::RemoveSource { path },
                }
            }
            Command::RemoveSource { path } => {
                let text = self
                    .sources
                    .shift_remove(&path)
                    .ok_or_else(|| EditError::Invalid(format!("no code file '{path}'")))?;
                Command::PutSource { path, text }
            }
            Command::PutNode { scene, node } => {
                let target = self.scenes.get(&scene).ok_or(EditError::UnknownScene)?;
                check_node(self, target, &node)?;
                let target = self.scenes.get_mut(&scene).ok_or(EditError::UnknownScene)?;
                let id = node.id;
                target.next_node = target.next_node.max(id.0.saturating_add(1));
                if let Some(block) = &mut target.block {
                    block.used(id.0);
                }
                match target.nodes.insert(id, *node) {
                    Some(old) => Command::PutNode {
                        scene,
                        node: Box::new(old),
                    },
                    None => Command::RemoveNode { scene, id },
                }
            }
            Command::RemoveNode { scene, id } => {
                let target = self.scenes.get_mut(&scene).ok_or(EditError::UnknownScene)?;
                let subtree = target.subtree(id);
                if subtree.is_empty() {
                    return Err(EditError::UnknownNode(id));
                }
                let mut removed: Vec<(usize, Node)> = subtree
                    .iter()
                    .filter_map(|id| {
                        let index = target.nodes.get_index_of(id)?;
                        Some((index, target.nodes[id].clone()))
                    })
                    .collect();
                removed.sort_by_key(|(index, _)| *index);
                for id in &subtree {
                    target.nodes.shift_remove(id);
                }
                Command::RestoreNodes {
                    scene,
                    nodes: removed,
                }
            }
            Command::RestoreNodes { scene, nodes } => {
                let mut restored = self
                    .scenes
                    .get(&scene)
                    .ok_or(EditError::UnknownScene)?
                    .clone();
                let mut ids = Vec::with_capacity(nodes.len());
                for (index, node) in nodes {
                    if restored.get(node.id).is_some() {
                        return Err(EditError::Invalid(format!("node {} exists", node.id)));
                    }
                    ids.push(node.id);
                    let index = index.min(restored.nodes.len());
                    restored.nodes.shift_insert(index, node.id, node);
                }
                for &id in &ids {
                    check_node(self, &restored, &restored.nodes[&id])?;
                }
                // The first restored node without a restored parent is the root.
                let root = ids
                    .iter()
                    .copied()
                    .find(|id| {
                        restored.nodes[id]
                            .parent
                            .is_none_or(|parent| !ids.contains(&parent))
                    })
                    .ok_or(EditError::Cycle)?;
                self.scenes.insert(scene, restored);
                Command::RemoveNode { scene, id: root }
            }
            Command::Batch { commands } => {
                let mut inverses = Vec::with_capacity(commands.len());
                for command in commands {
                    match self.apply(command) {
                        Ok(inverse) => inverses.push(inverse),
                        Err(error) => {
                            self.revert(inverses);
                            return Err(error);
                        }
                    }
                }
                inverses.reverse();
                Command::Batch { commands: inverses }
            }
        })
    }

    /// Rolls back commands that were just applied, newest first.
    pub fn revert(&mut self, inverses: Vec<Command>) {
        for inverse in inverses.into_iter().rev() {
            self.apply(inverse)
                .expect("an inverse of a just applied command is always valid");
        }
    }
}

#[derive(Clone, Debug)]
struct Entry {
    label: String,
    inverse: Command,
    merge_key: Option<String>,
}

/// Undo and redo stacks.
#[derive(Clone, Debug, Default)]
pub struct History {
    undo: Vec<Entry>,
    redo: Vec<Entry>,
    changes: u64,
}

const LIMIT: usize = 500;

impl History {
    /// Increases with every change, so views and "unsaved" markers can refresh.
    pub fn changes(&self) -> u64 {
        self.changes
    }

    pub fn execute(
        &mut self,
        world: &mut World,
        label: impl Into<String>,
        command: Command,
    ) -> Result<(), EditError> {
        let inverse = world.apply(command)?;
        self.push(label.into(), inverse, None);
        Ok(())
    }

    /// Like [`History::execute`], but consecutive edits with the same key (such as
    /// one mouse drag) become a single undo step.
    pub fn execute_merged(
        &mut self,
        world: &mut World,
        key: &str,
        label: impl Into<String>,
        command: Command,
    ) -> Result<(), EditError> {
        let inverse = world.apply(command)?;
        let merge = self.redo.is_empty()
            && self
                .undo
                .last()
                .is_some_and(|e| e.merge_key.as_deref() == Some(key));
        if merge {
            self.changes += 1;
        } else {
            self.push(label.into(), inverse, Some(key.to_owned()));
        }
        Ok(())
    }

    /// Records commands that were already applied, as one undo step.
    pub fn record(&mut self, label: impl Into<String>, mut inverses: Vec<Command>) {
        if inverses.is_empty() {
            return;
        }
        inverses.reverse();
        self.push(label.into(), Command::Batch { commands: inverses }, None);
    }

    fn push(&mut self, label: String, inverse: Command, merge_key: Option<String>) {
        self.undo.push(Entry {
            label,
            inverse,
            merge_key,
        });
        if self.undo.len() > LIMIT {
            self.undo.remove(0);
        }
        self.redo.clear();
        self.changes += 1;
    }

    /// Stops the next merged edit from joining the previous step.
    pub fn end_merge(&mut self) {
        if let Some(entry) = self.undo.last_mut() {
            entry.merge_key = None;
        }
    }

    /// Drops undo and redo steps for which `stale` holds, for example because
    /// someone else has changed what they would restore.
    pub fn forget(&mut self, stale: impl Fn(&Command) -> bool) {
        let top = self.undo.last().is_some_and(|e| stale(&e.inverse));
        self.undo.retain(|e| !stale(&e.inverse));
        self.redo.retain(|e| !stale(&e.inverse));
        if top {
            self.end_merge();
        }
    }

    pub fn undo_label(&self) -> Option<&str> {
        self.undo.last().map(|e| e.label.as_str())
    }

    pub fn redo_label(&self) -> Option<&str> {
        self.redo.last().map(|e| e.label.as_str())
    }

    /// Returns the label of the undone step, or `None` when there is nothing to undo.
    pub fn undo(&mut self, world: &mut World) -> Result<Option<String>, EditError> {
        Self::step(world, &mut self.undo, &mut self.redo, &mut self.changes)
    }

    pub fn redo(&mut self, world: &mut World) -> Result<Option<String>, EditError> {
        Self::step(world, &mut self.redo, &mut self.undo, &mut self.changes)
    }

    fn step(
        world: &mut World,
        from: &mut Vec<Entry>,
        to: &mut Vec<Entry>,
        changes: &mut u64,
    ) -> Result<Option<String>, EditError> {
        let Some(entry) = from.pop() else {
            return Ok(None);
        };
        let inverse = world.apply(entry.inverse)?;
        *changes += 1;
        to.push(Entry {
            label: entry.label.clone(),
            inverse,
            merge_key: None,
        });
        Ok(Some(entry.label))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::Geometry;
    use crate::math::{Transform, Vec3};
    use crate::scene::NodeKind;

    fn world_with_family() -> (World, SceneId, NodeId, NodeId) {
        let mut world = World::new("test");
        let scene = world.default_scene().unwrap();
        let asset = Asset::new("ball", Geometry::Sphere { radius: 1.0 });
        let mesh = NodeKind::Mesh { asset: asset.id };
        world
            .apply(Command::PutAsset {
                asset: Box::new(asset),
            })
            .unwrap();
        let parent = NodeId(1);
        let child = NodeId(2);
        for (id, name, of) in [(parent, "parent", None), (child, "child", Some(parent))] {
            let mut node = Node::new(id, name, mesh.clone());
            node.parent = of;
            world
                .apply(Command::PutNode {
                    scene,
                    node: Box::new(node),
                })
                .unwrap();
        }
        (world, scene, parent, child)
    }

    #[test]
    fn removing_a_parent_takes_children_and_undo_restores_order() {
        let (mut world, scene, parent, child) = world_with_family();
        let mut history = History::default();
        let before = world.scene(scene).unwrap().clone();
        history
            .execute(
                &mut world,
                "delete",
                Command::RemoveNode { scene, id: parent },
            )
            .unwrap();
        assert!(world.scene(scene).unwrap().is_empty());
        history.undo(&mut world).unwrap();
        assert_eq!(world.scene(scene).unwrap(), &before);
        history.redo(&mut world).unwrap();
        assert!(world.scene(scene).unwrap().get(child).is_none());
    }

    #[test]
    fn failing_batch_changes_nothing() {
        let (mut world, scene, parent, child) = world_with_family();
        let before = world.scene(scene).unwrap().clone();
        let result = world.apply(Command::Batch {
            commands: vec![
                Command::RemoveNode { scene, id: child },
                Command::RemoveNode {
                    scene,
                    id: NodeId(99),
                },
            ],
        });
        assert_eq!(result, Err(EditError::UnknownNode(NodeId(99))));
        assert_eq!(world.scene(scene).unwrap(), &before);
        assert!(world.scene(scene).unwrap().get(parent).is_some());
    }

    #[test]
    fn rejects_parent_cycles_and_removing_used_assets() {
        let (mut world, scene, parent, child) = world_with_family();
        let mut node = world.scene(scene).unwrap().get(parent).unwrap().clone();
        node.parent = Some(child);
        assert_eq!(
            world.apply(Command::PutNode {
                scene,
                node: Box::new(node)
            }),
            Err(EditError::Cycle)
        );
        let asset = world.assets().next().unwrap().id;
        assert_eq!(
            world.apply(Command::RemoveAsset { id: asset }),
            Err(EditError::InUse("asset"))
        );
    }

    #[test]
    fn merged_edits_undo_in_one_step() {
        let (mut world, scene, parent, _) = world_with_family();
        let mut history = History::default();
        for x in [1.0, 2.0, 3.0] {
            let mut node = world.scene(scene).unwrap().get(parent).unwrap().clone();
            node.transform = Transform::from_position(Vec3::X * x);
            history
                .execute_merged(
                    &mut world,
                    "drag",
                    "move",
                    Command::PutNode {
                        scene,
                        node: Box::new(node),
                    },
                )
                .unwrap();
        }
        history.undo(&mut world).unwrap();
        let node = world.scene(scene).unwrap().get(parent).unwrap();
        assert_eq!(node.transform.position, Vec3::ZERO);
        assert_eq!(history.undo(&mut world).unwrap(), None);
    }

    #[test]
    fn commands_round_trip_through_json() {
        let (world, scene, parent, _) = world_with_family();
        let node = world.scene(scene).unwrap().get(parent).unwrap().clone();
        let command = Command::Batch {
            commands: vec![Command::PutNode {
                scene,
                node: Box::new(node),
            }],
        };
        let json = serde_json::to_string(&command).unwrap();
        assert_eq!(serde_json::from_str::<Command>(&json).unwrap(), command);
    }
}
