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
    /// The mesh surface as fabric that drapes, folds and can tear.
    Cloth,
    /// The mesh as elastic jelly that wobbles and keeps its volume.
    Soft,
    /// A tube shape simulated as a rope or cable.
    Rope,
    /// The volume of the shape filled with liquid.
    Fluid,
}

impl BodyKind {
    /// Simulated as many particles rather than one rigid piece.
    pub fn deforms(self) -> bool {
        matches!(
            self,
            BodyKind::Cloth | BodyKind::Soft | BodyKind::Rope | BodyKind::Fluid
        )
    }
}

/// Which parts of a cloth or rope stay where they are.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Pin {
    #[default]
    None,
    /// The highest edge, or the far edge of a flat sheet.
    Top,
    Corners,
    /// The whole border.
    Edges,
    /// Both ends of a rope.
    Ends,
    /// The edge at the lowest x, as a flag hangs from its pole.
    Left,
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
    /// Soft things: 0 is floppy, 1 is stiff.
    pub stiffness: f32,
    pub pin: Pin,
    /// Cloth, jelly and ropes tear when stretched by more than this fraction
    /// of their length; 0 never tears.
    pub tear: f32,
    /// Rigid bodies shatter when hit faster than this, in m/s; 0 never breaks.
    pub breaks: f32,
}

impl Default for Body {
    fn default() -> Self {
        Self {
            kind: BodyKind::Static,
            mass: 0.0,
            bounce: 0.1,
            friction: 0.7,
            sensor: false,
            stiffness: 0.5,
            pin: Pin::None,
            tear: 0.0,
            breaks: 0.0,
        }
    }
}

impl Body {
    pub fn validate(&self) -> Result<(), String> {
        let fine = |v: f32, max: f32| v.is_finite() && (0.0..=max).contains(&v);
        (fine(self.mass, 1e6)
            && fine(self.bounce, 1.0)
            && fine(self.friction, 10.0)
            && fine(self.stiffness, 1.0)
            && fine(self.tear, 100.0)
            && fine(self.breaks, 1e4))
        .then_some(())
        .ok_or_else(|| "body values: bounce and stiffness 0..1, others not negative".to_owned())
    }
}

/// How two bodies are held together.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JointKind {
    /// Welded.
    Fixed,
    /// Turns about one axis, like a door.
    #[default]
    Hinge,
    /// Slides along one axis, like a drawer or piston.
    Slider,
    /// Swivels freely around a point.
    Ball,
    /// No further apart than a length.
    Rope,
    /// Pulled towards a length.
    Spring,
}

impl JointKind {
    pub const ALL: [JointKind; 6] = [
        JointKind::Hinge,
        JointKind::Slider,
        JointKind::Ball,
        JointKind::Fixed,
        JointKind::Rope,
        JointKind::Spring,
    ];

    pub fn name(self) -> &'static str {
        match self {
            JointKind::Fixed => "fixed",
            JointKind::Hinge => "hinge",
            JointKind::Slider => "slider",
            JointKind::Ball => "ball",
            JointKind::Rope => "rope",
            JointKind::Spring => "spring",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.name() == name)
    }
}

/// Connects the node's body to another node's body, or to the world.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Joint {
    pub joint: JointKind,
    /// Name of the other node; empty fixes it to the world.
    pub to: String,
    /// The pivot, relative to the node in its own axes.
    pub anchor: Vec3,
    /// Hinge and slider direction, in the node's axes.
    pub axis: Vec3,
    /// Degrees for hinges, metres for sliders.
    pub limits: Option<[f32; 2]>,
    /// Driven speed in degrees or metres per second; 0 swings freely.
    pub motor: f32,
    /// Rope and spring length; 0 keeps the starting distance.
    pub length: f32,
    pub stiffness: f32,
    pub damping: f32,
}

impl Default for Joint {
    fn default() -> Self {
        Self {
            joint: JointKind::Hinge,
            to: String::new(),
            anchor: Vec3::ZERO,
            axis: Vec3::Z,
            limits: None,
            motor: 0.0,
            length: 0.0,
            stiffness: 50.0,
            damping: 2.0,
        }
    }
}

/// Sprays copies of a small ball along the node's +Y axis.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Emitter {
    /// Particles per second.
    pub rate: f32,
    /// Seconds each particle lasts.
    pub life: f32,
    pub speed: f32,
    /// Half angle of the spray cone in degrees.
    pub spread: f32,
    /// Particle radius in metres.
    pub size: f32,
    /// How strongly gravity pulls them; 0 floats, negative rises like smoke.
    pub weight: f32,
}

impl Default for Emitter {
    fn default() -> Self {
        Self {
            rate: 30.0,
            life: 2.0,
            speed: 3.0,
            spread: 15.0,
            size: 0.04,
            weight: 1.0,
        }
    }
}

impl Emitter {
    /// The most particles alive at once.
    pub const LIMIT: usize = 500;

    pub fn capacity(&self) -> usize {
        ((self.rate * self.life).ceil() as usize + 1).min(Self::LIMIT)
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
    /// A physical connection to another body.
    Joint(Joint),
    /// A particle source.
    Emit(Emitter),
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
            Behavior::Joint(j) => {
                j.anchor.is_finite()
                    && j.axis.is_finite()
                    && j.axis.length_squared() > 1e-8
                    && j.limits
                        .is_none_or(|[a, b]| a.is_finite() && b.is_finite() && a <= b)
                    && j.motor.is_finite()
                    && j.length >= 0.0
                    && j.length.is_finite()
                    && (0.0..=1e6).contains(&j.stiffness)
                    && (0.0..=1e6).contains(&j.damping)
            }
            Behavior::Emit(e) => {
                (0.0..=1000.0).contains(&e.rate)
                    && (0.01..=60.0).contains(&e.life)
                    && e.speed.is_finite()
                    && (0.0..=180.0).contains(&e.spread)
                    && (0.001..=10.0).contains(&e.size)
                    && (-10.0..=10.0).contains(&e.weight)
            }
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
            Behavior::Joint(_) => "joint",
            Behavior::Emit(_) => "emit",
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
    /// Air speed in m/s that pushes cloth, ropes and particles.
    pub wind: [f32; 3],
}

impl Default for Environment {
    fn default() -> Self {
        Self {
            sky_top: rgb(0x21293d),
            sky_horizon: rgb(0x5c667a),
            ambient: 0.55,
            gravity: 9.81,
            fog: 0.0,
            wind: [0.0; 3],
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
