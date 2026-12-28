//! What differs between two copies of a project. A [`Change`] remembers the
//! value it started from, so the server can refuse to overwrite someone else's
//! newer work.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use ultimate_engine_core::{
    Asset, AssetId, Command, Environment, Material, MaterialId, Node, NodeId, Scene, SceneId, World,
};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SceneSettings {
    pub name: String,
    pub environment: Environment,
}

impl SceneSettings {
    fn of(scene: &Scene) -> Self {
        Self {
            name: scene.name.clone(),
            environment: scene.environment,
        }
    }
}

/// The piece of a project a change is about.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    Name,
    DefaultScene,
    Asset(AssetId),
    Material(MaterialId),
    Source(String),
    Scene(SceneId),
    Node(SceneId, NodeId),
}

/// `None` means "does not exist".
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "what", rename_all = "snake_case")]
pub enum Change {
    Name {
        before: String,
        after: String,
    },
    DefaultScene {
        before: Option<SceneId>,
        after: Option<SceneId>,
    },
    Asset {
        id: AssetId,
        before: Option<Box<Asset>>,
        after: Option<Box<Asset>>,
    },
    Material {
        id: MaterialId,
        before: Option<Box<Material>>,
        after: Option<Box<Material>>,
    },
    Source {
        path: String,
        before: Option<String>,
        after: Option<String>,
    },
    /// A whole scene appearing or disappearing.
    Scene {
        id: SceneId,
        before: Option<Box<Scene>>,
        after: Option<Box<Scene>>,
    },
    SceneInfo {
        id: SceneId,
        before: SceneSettings,
        after: SceneSettings,
    },
    Node {
        scene: SceneId,
        id: NodeId,
        before: Option<Box<Node>>,
        after: Option<Box<Node>>,
    },
}

/// Assets carry a local cache revision that is not part of their content.
fn same_asset(a: &Asset, b: &Asset) -> bool {
    a.id == b.id
        && a.name == b.name
        && a.geometry == b.geometry
        && a.modifiers == b.modifiers
        && a.smooth_angle == b.smooth_angle
}

fn same_scene(a: &Scene, b: &Scene) -> bool {
    a.name == b.name
        && a.environment == b.environment
        && a.len() == b.len()
        && a.nodes().all(|n| b.get(n.id) == Some(n))
}

fn same<T>(a: Option<&T>, b: Option<&T>, eq: impl Fn(&T, &T) -> bool) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => eq(a, b),
        (None, None) => true,
        _ => false,
    }
}

impl Change {
    /// Whether the content is about the thing the change names. Anything else
    /// could slip past conflict checks and locks.
    pub fn is_consistent(&self) -> bool {
        match self {
            Change::Asset {
                id, before, after, ..
            } => [before, after]
                .iter()
                .all(|v| v.as_ref().is_none_or(|a| a.id == *id)),
            Change::Material {
                id, before, after, ..
            } => [before, after]
                .iter()
                .all(|v| v.as_ref().is_none_or(|m| m.id == *id)),
            Change::Scene {
                id, before, after, ..
            } => {
                [before, after]
                    .iter()
                    .all(|v| v.as_ref().is_none_or(|s| s.id == *id))
                    && (before.is_none() || after.is_none())
            }
            Change::Node {
                id, before, after, ..
            } => [before, after]
                .iter()
                .all(|v| v.as_ref().is_none_or(|n| n.id == *id)),
            Change::Name { .. }
            | Change::DefaultScene { .. }
            | Change::Source { .. }
            | Change::SceneInfo { .. } => true,
        }
    }

    pub fn key(&self) -> Key {
        match self {
            Change::Name { .. } => Key::Name,
            Change::DefaultScene { .. } => Key::DefaultScene,
            Change::Asset { id, .. } => Key::Asset(*id),
            Change::Material { id, .. } => Key::Material(*id),
            Change::Source { path, .. } => Key::Source(path.clone()),
            Change::Scene { id, .. } | Change::SceneInfo { id, .. } => Key::Scene(*id),
            Change::Node { scene, id, .. } => Key::Node(*scene, *id),
        }
    }

    /// The command that makes the `after` value true.
    pub fn command(&self) -> Command {
        match self.clone() {
            Change::Name { after, .. } => Command::SetWorldName { name: after },
            Change::DefaultScene { after, .. } => Command::SetDefaultScene { id: after },
            Change::Asset { id, after, .. } => match after {
                Some(asset) => Command::PutAsset { asset },
                None => Command::RemoveAsset { id },
            },
            Change::Material { id, after, .. } => match after {
                Some(material) => Command::PutMaterial { material },
                None => Command::RemoveMaterial { id },
            },
            Change::Source { path, after, .. } => match after {
                Some(text) => Command::PutSource { path, text },
                None => Command::RemoveSource { path },
            },
            Change::Scene { id, after, .. } => match after {
                Some(scene) => Command::AddScene { scene, index: None },
                None => Command::RemoveScene { id },
            },
            Change::SceneInfo { id, after, .. } => Command::SetSceneInfo {
                scene: id,
                name: after.name,
                environment: after.environment,
            },
            Change::Node {
                scene, id, after, ..
            } => match after {
                Some(node) => Command::PutNode { scene, node },
                None => Command::RemoveNode { scene, id },
            },
        }
    }

    /// Whether the world holds the `before` value, or with `after` the result.
    fn holds(&self, world: &World, after: bool) -> bool {
        macro_rules! pick {
            ($old:expr, $new:expr) => {
                if after { $new } else { $old }
            };
        }
        match self {
            Change::Name { before, after: new } => world.name == *pick!(before, new),
            Change::DefaultScene { before, after: new } => {
                world.default_scene() == *pick!(before, new)
            }
            Change::Asset {
                id,
                before,
                after: new,
            } => same(world.asset(*id), pick!(before, new).as_deref(), same_asset),
            Change::Material {
                id,
                before,
                after: new,
            } => world.material(*id) == pick!(before, new).as_deref(),
            Change::Source {
                path,
                before,
                after: new,
            } => world.source(path) == pick!(before, new).as_deref(),
            Change::Scene {
                id,
                before,
                after: new,
            } => same(world.scene(*id), pick!(before, new).as_deref(), same_scene),
            Change::SceneInfo {
                id,
                before,
                after: new,
            } => world
                .scene(*id)
                .is_some_and(|s| SceneSettings::of(s) == *pick!(before, new)),
            Change::Node {
                scene,
                id,
                before,
                after: new,
            } => world
                .scene(*scene)
                .is_some_and(|s| s.get(*id) == pick!(before, new).as_deref()),
        }
    }

    /// Nobody has changed the value since this change was made.
    pub fn applies_to(&self, world: &World) -> bool {
        self.holds(world, false)
    }

    /// The world already has the new value.
    pub fn done_in(&self, world: &World) -> bool {
        self.holds(world, true)
    }
}

/// Applies changes that still fit, skipping the rest.
pub fn apply_fitting<'a>(world: &mut World, changes: impl IntoIterator<Item = &'a Change>) {
    for change in changes {
        if change.applies_to(world) {
            // A change that no longer validates is simply dropped.
            let _ = world.apply(change.command());
        }
    }
}

fn node_changes(old: &Scene, new: &Scene, out: &mut Vec<Change>) {
    let mut put: Vec<&Node> = new.nodes().filter(|n| old.get(n.id) != Some(n)).collect();
    let mut removed: Vec<&Node> = old.nodes().filter(|n| new.get(n.id).is_none()).collect();
    // Parents first, so the new tree never passes through a cycle.
    put.sort_by_cached_key(|n| new.ancestors(n.id).count());
    out.extend(put.into_iter().map(|n| Change::Node {
        scene: new.id,
        id: n.id,
        before: old.get(n.id).cloned().map(Box::new),
        after: Some(Box::new(n.clone())),
    }));
    // Children go before parents, after survivors have moved out.
    let mut depth: HashMap<NodeId, usize> = HashMap::new();
    for n in &removed {
        depth.insert(n.id, old.ancestors(n.id).count());
    }
    removed.sort_by_key(|n| std::cmp::Reverse(depth[&n.id]));
    out.extend(removed.into_iter().map(|n| Change::Node {
        scene: new.id,
        id: n.id,
        before: Some(Box::new(n.clone())),
        after: None,
    }));
}

/// The changes that turn `old` into `new`, in an order that applies cleanly.
pub fn diff(old: &World, new: &World) -> Vec<Change> {
    let mut out = Vec::new();
    for asset in new.assets() {
        let before = old.asset(asset.id);
        if !before.is_some_and(|b| same_asset(b, asset)) {
            out.push(Change::Asset {
                id: asset.id,
                before: before.cloned().map(Box::new),
                after: Some(Box::new(asset.clone())),
            });
        }
    }
    for material in new.materials() {
        let before = old.material(material.id);
        if before != Some(material) {
            out.push(Change::Material {
                id: material.id,
                before: before.cloned().map(Box::new),
                after: Some(Box::new(material.clone())),
            });
        }
    }
    for (path, text) in new.sources() {
        let before = old.source(path);
        if before != Some(text) {
            out.push(Change::Source {
                path: path.to_owned(),
                before: before.map(str::to_owned),
                after: Some(text.to_owned()),
            });
        }
    }
    for scene in new.scenes() {
        match old.scene(scene.id) {
            None => out.push(Change::Scene {
                id: scene.id,
                before: None,
                after: Some(Box::new(scene.clone())),
            }),
            Some(before) => {
                if SceneSettings::of(before) != SceneSettings::of(scene) {
                    out.push(Change::SceneInfo {
                        id: scene.id,
                        before: SceneSettings::of(before),
                        after: SceneSettings::of(scene),
                    });
                }
                node_changes(before, scene, &mut out);
            }
        }
    }
    for scene in old.scenes().filter(|s| new.scene(s.id).is_none()) {
        out.push(Change::Scene {
            id: scene.id,
            before: Some(Box::new(scene.clone())),
            after: None,
        });
    }
    if old.default_scene() != new.default_scene() {
        out.push(Change::DefaultScene {
            before: old.default_scene(),
            after: new.default_scene(),
        });
    }
    for asset in old.assets().filter(|a| new.asset(a.id).is_none()) {
        out.push(Change::Asset {
            id: asset.id,
            before: Some(Box::new(asset.clone())),
            after: None,
        });
    }
    for material in old.materials().filter(|m| new.material(m.id).is_none()) {
        out.push(Change::Material {
            id: material.id,
            before: Some(Box::new(material.clone())),
            after: None,
        });
    }
    for (path, text) in old.sources().filter(|(p, _)| new.source(p).is_none()) {
        out.push(Change::Source {
            path: path.to_owned(),
            before: Some(text.to_owned()),
            after: None,
        });
    }
    if old.name != new.name {
        out.push(Change::Name {
            before: old.name.clone(),
            after: new.name.clone(),
        });
    }
    out
}

/// Whether undoing with `command` would touch any of `keys`.
pub fn touches(command: &Command, keys: &HashSet<Key>) -> bool {
    let has = |key: Key| keys.contains(&key);
    match command {
        Command::SetWorldName { .. } => has(Key::Name),
        Command::SetDefaultScene { .. } => has(Key::DefaultScene),
        Command::PutAsset { asset } => has(Key::Asset(asset.id)),
        Command::RemoveAsset { id } => has(Key::Asset(*id)),
        Command::PutMaterial { material } => has(Key::Material(material.id)),
        Command::RemoveMaterial { id } => has(Key::Material(*id)),
        Command::PutSource { path, .. } | Command::RemoveSource { path } => {
            has(Key::Source(path.clone()))
        }
        Command::AddScene { scene, .. } => has(Key::Scene(scene.id)),
        Command::RemoveScene { id } => has(Key::Scene(*id)),
        Command::SetSceneInfo { scene, .. } => has(Key::Scene(*scene)),
        Command::PutNode { scene, node } => has(Key::Node(*scene, node.id)),
        Command::RemoveNode { scene, id } => has(Key::Node(*scene, *id)),
        Command::RestoreNodes { scene, nodes } => {
            nodes.iter().any(|(_, n)| has(Key::Node(*scene, n.id)))
        }
        Command::Batch { commands } => commands.iter().any(|c| touches(c, keys)),
    }
}

#[cfg(test)]
mod tests {
    use ultimate_engine_core::{Geometry, NodeKind, Transform, glam::Vec3};

    use super::*;

    fn put(world: &mut World, scene: SceneId, id: u64, parent: Option<u64>) {
        let mut node = Node::new(NodeId(id), format!("n{id}"), NodeKind::Empty);
        node.parent = parent.map(NodeId);
        world
            .apply(Command::PutNode {
                scene,
                node: Box::new(node),
            })
            .unwrap();
    }

    #[test]
    fn diff_replays_reparenting_removal_and_resources() {
        let mut old = World::new("a");
        let scene = old.default_scene().unwrap();
        put(&mut old, scene, 1, None);
        put(&mut old, scene, 2, Some(1));
        put(&mut old, scene, 3, Some(2));
        put(&mut old, scene, 4, Some(3));
        let mut new = old.clone();
        // Swap who is inside whom, move a child out and delete the middle.
        for (id, parent) in [(2, None), (1, Some(2)), (4, Some(1))] {
            let mut node = new.scene(scene).unwrap().get(NodeId(id)).unwrap().clone();
            node.parent = parent.map(NodeId);
            node.transform = Transform::from_position(Vec3::X * 0.1);
            new.apply(Command::PutNode {
                scene,
                node: Box::new(node),
            })
            .unwrap();
        }
        new.apply(Command::RemoveNode {
            scene,
            id: NodeId(3),
        })
        .unwrap();
        let asset = Asset::new("ball", Geometry::Sphere { radius: 1.0 });
        new.apply(Command::PutAsset {
            asset: Box::new(asset),
        })
        .unwrap();
        new.apply(Command::PutSource {
            path: "Source/a.lua".into(),
            text: "x".into(),
        })
        .unwrap();
        let mut level = Scene::new("level");
        level.environment.gravity = 1.0;
        new.apply(Command::AddScene {
            scene: Box::new(level),
            index: None,
        })
        .unwrap();
        new.name = "b".into();

        let changes = diff(&old, &new);
        let json = serde_json::to_string(&changes).unwrap();
        let changes: Vec<Change> = serde_json::from_str(&json).unwrap();
        let mut replayed = old.clone();
        for change in &changes {
            assert!(change.applies_to(&replayed), "{change:?}");
            replayed.apply(change.command()).unwrap();
        }
        assert_eq!(diff(&replayed, &new), Vec::new());
        assert!(changes.iter().all(|c| c.done_in(&new)));

        // And back again.
        for change in diff(&replayed, &old) {
            replayed.apply(change.command()).unwrap();
        }
        assert_eq!(diff(&replayed, &old), Vec::new());
    }
}
