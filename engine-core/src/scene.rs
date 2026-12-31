//! Scenes place shared assets in space and give them behaviour and meaning.

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::animation::Animation;
use crate::id::{AssetId, MaterialId, NodeId, SceneId};
use crate::material::rgb;
use crate::math::{Mat4, Transform, Vec3};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LightKind {
    /// Parallel light shining along the node's -Y axis.
    Sun,
    Point,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Light {
    pub kind: LightKind,
    pub color: [f32; 3],
    pub intensity: f32,
    /// Reach of a point light in metres.
    pub range: f32,
    /// Softness of shadows: a point light's radius in metres, or a sun's
    /// angular diameter in degrees. See [`Light::size`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<f32>,
}

impl Light {
    pub fn sun() -> Self {
        Self {
            kind: LightKind::Sun,
            color: rgb(0xfff5e6),
            intensity: 3.0,
            range: 0.0,
            size: None,
        }
    }

    pub fn point() -> Self {
        Self {
            kind: LightKind::Point,
            color: rgb(0xffd9a6),
            intensity: 6.0,
            range: 10.0,
            size: None,
        }
    }

    /// The chosen size, or a natural one for the kind of light.
    pub fn size(&self) -> f32 {
        self.size.unwrap_or(match self.kind {
            LightKind::Sun => 0.53,
            LightKind::Point => 0.1,
        })
    }
}

/// Looks along the node's -Z axis.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Camera {
    /// Vertical field of view in degrees.
    pub fov: f32,
    /// Lens radius in metres for depth of field; 0 keeps everything sharp.
    #[serde(default)]
    pub aperture: f32,
    /// Distance in focus; 0 focuses on whatever is in the middle of the view.
    #[serde(default)]
    pub focus: f32,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            fov: 45.0,
            aperture: 0.0,
            focus: 0.0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum NodeKind {
    /// A grouping node.
    Empty,
    Mesh {
        asset: AssetId,
    },
    Light(Light),
    Camera(Camera),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BodyKind {
    #[default]
    Static,
    Dynamic,
    /// Moved by behaviours, pushes dynamic bodies.
    Kinematic,
    /// No collision at all.
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Body {
    pub kind: BodyKind,
    /// Kilograms; 0 derives it from the shape.
    pub mass: f32,
    pub bounce: f32,
    pub friction: f32,
    /// Detects overlaps without blocking.
    pub sensor: bool,
}

impl Default for Body {
    fn default() -> Self {
        Self {
            kind: BodyKind::Static,
            mass: 0.0,
            bounce: 0.1,
            friction: 0.7,
            sensor: false,
        }
    }
}

/// Declarative gameplay. Executed by the runtime, stored with the scene.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Behavior {
    /// Degrees per second around each local axis.
    Spin {
        speed: Vec3,
    },
    /// Oscillates by `offset` and back once per `period` seconds.
    Move {
        offset: Vec3,
        period: f32,
    },
    /// Keyboard controlled character.
    Player {
        speed: f32,
        jump: f32,
    },
    /// Keeps a fixed offset from the named node; cameras also look at it.
    Follow {
        target: String,
        offset: Vec3,
    },
    Chase {
        target: String,
        speed: f32,
    },
    /// Loops through world space points, starting from the node's position.
    Patrol {
        points: Vec<Vec3>,
        speed: f32,
    },
    /// Disappears and scores when the player touches it.
    Collect {
        points: u32,
    },
    /// Sends the player back to the start.
    Hazard,
    /// Wins the game when touched.
    Goal,
    /// Lua source defining `update(self, dt)`, or `@Source/...` for a file.
    Script {
        source: String,
    },
    /// Turns to face the named node.
    LookAt {
        target: String,
    },
    /// Keyframed local transform.
    Animate(Animation),
}

impl Behavior {
    pub fn validate(&self) -> Result<(), String> {
        let ok = match self {
            Behavior::Spin { speed } => speed.is_finite(),
            Behavior::Move { offset, period } => {
                offset.is_finite() && period.is_finite() && *period > 0.0
            }
            Behavior::Player { speed, jump } => speed.is_finite() && jump.is_finite(),
            Behavior::Follow { offset, .. } => offset.is_finite(),
            Behavior::Chase { speed, .. } => speed.is_finite(),
            Behavior::Patrol { points, speed } => {
                !points.is_empty()
                    && points.len() <= 64
                    && points.iter().all(|p| p.is_finite())
                    && speed.is_finite()
            }
            Behavior::Script { source } => source.len() <= 64 * 1024,
            Behavior::Animate(animation) => return animation.validate(),
            Behavior::Collect { .. }
            | Behavior::Hazard
            | Behavior::Goal
            | Behavior::LookAt { .. } => true,
        };
        ok.then_some(())
            .ok_or_else(|| "invalid behavior parameters".to_owned())
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Behavior::Spin { .. } => "spin",
            Behavior::Move { .. } => "move",
            Behavior::Player { .. } => "player",
            Behavior::Follow { .. } => "follow",
            Behavior::Chase { .. } => "chase",
            Behavior::Patrol { .. } => "patrol",
            Behavior::Collect { .. } => "collect",
            Behavior::Hazard => "hazard",
            Behavior::Goal => "goal",
            Behavior::Script { .. } => "script",
            Behavior::LookAt { .. } => "lookat",
            Behavior::Animate(_) => "animate",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Node {
    pub id: NodeId,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<NodeId>,
    #[serde(default)]
    pub transform: Transform,
    pub kind: NodeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub material: Option<MaterialId>,
    #[serde(default = "yes")]
    pub visible: bool,
    /// Semantic labels such as `chair` or `enemy`, for search and AI.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// `None` means meshes are solid static geometry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<Body>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub behaviors: Vec<Behavior>,
}

fn yes() -> bool {
    true
}

impl Node {
    pub fn new(id: NodeId, name: impl Into<String>, kind: NodeKind) -> Self {
        Self {
            id,
            name: name.into(),
            parent: None,
            transform: Transform::default(),
            kind,
            material: None,
            visible: true,
            tags: Vec::new(),
            description: String::new(),
            body: None,
            behaviors: Vec::new(),
        }
    }

    pub fn asset(&self) -> Option<AssetId> {
        match self.kind {
            NodeKind::Mesh { asset } => Some(asset),
            _ => None,
        }
    }

    pub fn behavior(&self, kind: &str) -> Option<&Behavior> {
        self.behaviors.iter().find(|b| b.kind() == kind)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Environment {
    pub sky_top: [f32; 3],
    pub sky_horizon: [f32; 3],
    /// Strength of light coming from the sky.
    pub ambient: f32,
    /// Downward acceleration in m/s².
    pub gravity: f32,
    /// Haze per metre inside the scene, seen by the path tracer.
    pub fog: f32,
}

impl Default for Environment {
    fn default() -> Self {
        Self {
            sky_top: rgb(0x21293d),
            sky_horizon: rgb(0x5c667a),
            ambient: 0.55,
            gravity: 9.81,
            fog: 0.0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Scene {
    pub id: SceneId,
    pub name: String,
    #[serde(default)]
    pub environment: Environment,
    #[serde(with = "node_list")]
    pub(crate) nodes: IndexMap<NodeId, Node>,
    pub(crate) next_node: u64,
    /// Ids this copy of the project may hand out, see [`World::set_id_block`].
    ///
    /// [`World::set_id_block`]: crate::world::World::set_id_block
    #[serde(skip)]
    pub(crate) block: Option<IdBlock>,
}

/// A reserved range of node ids, so people working together never collide.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct IdBlock {
    pub start: u64,
    pub end: u64,
    pub next: u64,
}

impl IdBlock {
    pub fn used(&mut self, id: u64) {
        if (self.start..self.end).contains(&id) {
            self.next = self.next.max(id + 1);
        }
    }
}

/// Nodes are stored as a list so scene files stay readable and ordered.
mod node_list {
    use super::*;
    use serde::{Deserializer, Serializer};

    pub fn serialize<S: Serializer>(
        nodes: &IndexMap<NodeId, Node>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(nodes.values())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<IndexMap<NodeId, Node>, D::Error> {
        let list = Vec::<Node>::deserialize(deserializer)?;
        let mut nodes = IndexMap::with_capacity(list.len());
        for node in list {
            let id = node.id;
            if nodes.insert(id, node).is_some() {
                return Err(serde::de::Error::custom(format!("duplicate node {id}")));
            }
        }
        Ok(nodes)
    }
}

impl Scene {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            id: SceneId::new(),
            name: name.into(),
            environment: Environment::default(),
            nodes: IndexMap::new(),
            next_node: 1,
            block: None,
        }
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// The id the next new node should use.
    pub fn next_id(&self) -> NodeId {
        NodeId(self.block.map_or(self.next_node, |b| b.next))
    }

    pub(crate) fn reserve(&mut self, start: u64, end: u64) {
        let next = self
            .nodes
            .keys()
            .map(|id| id.0)
            .filter(|id| (start..end).contains(id))
            .max()
            .map_or(start, |id| id + 1);
        self.block = Some(IdBlock { start, end, next });
    }

    pub fn nodes(&self) -> impl Iterator<Item = &Node> {
        self.nodes.values()
    }

    pub fn get(&self, id: NodeId) -> Option<&Node> {
        self.nodes.get(&id)
    }

    /// Direct access that bypasses undo history; meant for simulation.
    pub fn get_mut(&mut self, id: NodeId) -> Option<&mut Node> {
        self.nodes.get_mut(&id)
    }

    pub fn find(&self, name: &str) -> Option<&Node> {
        self.nodes.values().find(|n| n.name == name)
    }

    pub fn roots(&self) -> impl Iterator<Item = &Node> {
        self.nodes.values().filter(|n| n.parent.is_none())
    }

    pub fn children(&self, id: NodeId) -> impl Iterator<Item = &Node> {
        self.nodes.values().filter(move |n| n.parent == Some(id))
    }

    /// `id` followed by everything below it, parents before children.
    pub fn subtree(&self, id: NodeId) -> Vec<NodeId> {
        if !self.nodes.contains_key(&id) {
            return Vec::new();
        }
        let mut out = vec![id];
        let mut next = 0;
        while next < out.len() {
            let parent = out[next];
            out.extend(self.children(parent).map(|n| n.id));
            next += 1;
        }
        out
    }

    /// The node and its ancestors, closest first.
    pub fn ancestors(&self, id: NodeId) -> impl Iterator<Item = &Node> {
        std::iter::successors(self.get(id), |n| n.parent.and_then(|p| self.get(p)))
            // A corrupt file could contain a parent cycle.
            .take(self.nodes.len())
    }

    pub fn world_matrix(&self, id: NodeId) -> Mat4 {
        self.ancestors(id)
            .fold(Mat4::IDENTITY, |m, n| n.transform.matrix() * m)
    }

    pub fn world_position(&self, id: NodeId) -> Vec3 {
        self.world_matrix(id).w_axis.truncate()
    }

    pub fn is_visible(&self, id: NodeId) -> bool {
        self.ancestors(id).all(|n| n.visible)
    }

    /// `base`, or `base_2`, `base_3`... if taken.
    pub fn unique_name(&self, base: &str) -> String {
        if self.find(base).is_none() {
            return base.to_owned();
        }
        let stem = base
            .rsplit_once('_')
            .filter(|(_, n)| n.parse::<u64>().is_ok())
            .map_or(base, |(stem, _)| stem);
        (2u64..)
            .map(|i| format!("{stem}_{i}"))
            .find(|name| self.find(name).is_none())
            .expect("unbounded range")
    }
}
