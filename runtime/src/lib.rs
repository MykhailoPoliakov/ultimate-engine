//! Plays a scene: physics, declarative gameplay behaviors and Lua scripts.
//!
//! A [`Game`] works on its own copy of the world, so playing never changes the
//! authored project. It has no window or renderer and can run headless, which
//! is how tools and AI agents playtest.

mod contact;
mod debug;
mod fluid;
mod fracture;
mod joints;
mod particles;
#[cfg(test)]
mod physics_tests;
mod shapes;
mod soft;

#[cfg(feature = "lua")]
mod script;

pub use debug::DebugLine;
pub use shapes::collisions;

use std::collections::{HashMap, HashSet, VecDeque};
use std::f32::consts::TAU;
use std::time::{Duration, Instant};

use glam::{Mat3, Mat4, Quat, Vec3};
use rapier3d::math::Pose;
use rapier3d::prelude::{
    CoefficientCombineRule, ColliderBuilder, ColliderHandle, PhysicsWorld, QueryFilter, Ray,
    RigidBodyBuilder, RigidBodyHandle,
};
use ultimate_engine_core::{
    Aabb, Asset, AssetId, Behavior, Body, BodyKind, Command, Geometry, JointKind, Material,
    MaterialId, MeshCache, Node, NodeId, NodeKind, Scene, SceneId, Transform, World, animation,
};

/// Simulation step in seconds.
pub const STEP: f32 = 1.0 / 60.0;
const EVENT_LIMIT: usize = 200;
/// Simulation time a displayed frame may take while catching up.
const FRAME_BUDGET: Duration = Duration::from_millis(12);
/// Chunks shattering may create in one game.
const FRAGMENT_LIMIT: usize = 240;
const PIECES: usize = 14;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Left,
    Right,
    Forward,
    Back,
    Jump,
    Action,
}

impl Key {
    pub const ALL: [Key; 6] = [
        Key::Left,
        Key::Right,
        Key::Forward,
        Key::Back,
        Key::Jump,
        Key::Action,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Key::Left => "left",
            Key::Right => "right",
            Key::Forward => "forward",
            Key::Back => "back",
            Key::Jump => "jump",
            Key::Action => "action",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.name() == name)
    }

    fn bit(self) -> u8 {
        1 << self as u8
    }
}

/// Keys held this frame, and keys that went down since the last step.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Input {
    held: u8,
    pressed: u8,
}

impl Input {
    pub fn set(&mut self, key: Key, down: bool) {
        if down {
            if self.held & key.bit() == 0 {
                self.pressed |= key.bit();
            }
            self.held |= key.bit();
        } else {
            self.held &= !key.bit();
        }
    }

    pub fn with(keys: &[Key]) -> Self {
        let mut input = Self::default();
        for &key in keys {
            input.set(key, true);
        }
        input
    }

    pub fn held(&self, key: Key) -> bool {
        self.held & key.bit() != 0
    }

    pub fn pressed(&self, key: Key) -> bool {
        self.pressed & key.bit() != 0
    }

    /// Forgets the edge-triggered state once it has been consumed.
    pub fn clear_pressed(&mut self) {
        self.pressed = 0;
    }

    pub fn iter(&self) -> impl Iterator<Item = (&'static str, bool)> + '_ {
        Key::ALL.into_iter().map(|k| (k.name(), self.held(k)))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Status {
    pub time: f32,
    pub score: i64,
    pub collected: u32,
    pub collectibles: u32,
    pub deaths: u32,
    pub won: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub time: f32,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Motion {
    Fixed,
    Dynamic,
    Kinematic,
}

/// Runtime state of a node that moves, collides or reacts.
struct Actor {
    node: NodeId,
    motion: Motion,
    body: Option<RigidBodyHandle>,
    colliders: Vec<ColliderHandle>,
    behaviors: Vec<Behavior>,
    start: Transform,
    start_position: Vec3,
    start_rotation: Quat,
    scale: Vec3,
    /// Distance from the origin to the lowest and widest points.
    bottom: f32,
    radius: f32,
    velocity: Vec3,
    waypoint: usize,
    /// Impact speed that shatters it; 0 never.
    breaks: f32,
    #[cfg(feature = "lua")]
    script: Option<usize>,
    alive: bool,
}

pub struct Game {
    world: World,
    scene: SceneId,
    physics: PhysicsWorld,
    actors: Vec<Actor>,
    index: HashMap<NodeId, usize>,
    player: Option<usize>,
    status: Status,
    events: VecDeque<Event>,
    accumulator: f32,
    pending_pressed: u8,
    kill_height: f32,
    cooldown: f32,
    chase_eye: Vec3,
    deformables: Vec<soft::Deformable>,
    fluids: Vec<fluid::Fluid>,
    sprays: Vec<particles::Spray>,
    /// Contacts with breakable things that already existed last step.
    touching: HashSet<(ColliderHandle, ColliderHandle)>,
    fragments: usize,
    wind: Vec3,
    #[cfg(feature = "lua")]
    scripts: Option<script::Scripts>,
}

fn has(node: &Node, test: fn(&Behavior) -> bool) -> bool {
    node.behaviors.iter().any(test)
}

fn is_trigger(b: &Behavior) -> bool {
    matches!(
        b,
        Behavior::Collect { .. } | Behavior::Hazard | Behavior::Goal
    )
}

fn is_motion(b: &Behavior) -> bool {
    matches!(
        b,
        Behavior::Spin { .. }
            | Behavior::Move { .. }
            | Behavior::Patrol { .. }
            | Behavior::Chase { .. }
            | Behavior::Follow { .. }
            | Behavior::LookAt { .. }
            | Behavior::Script { .. }
            | Behavior::Animate(_)
    )
}

/// How a node takes part in rigid physics on its own account, if at all.
fn role(node: &Node) -> Option<Motion> {
    let kind = node.body.map(|b| b.kind);
    if kind.is_some_and(BodyKind::deforms) {
        return None;
    }
    let jointed = has(node, |b| matches!(b, Behavior::Joint(_)));
    if has(node, |b| matches!(b, Behavior::Player { .. }))
        || kind == Some(BodyKind::Dynamic)
        || (jointed && kind != Some(BodyKind::Kinematic))
    {
        Some(Motion::Dynamic)
    } else if kind == Some(BodyKind::Kinematic) || has(node, is_motion) {
        Some(Motion::Kinematic)
    } else if has(node, is_trigger) || kind == Some(BodyKind::Static) {
        Some(Motion::Fixed)
    } else {
        None
    }
}

fn deforming(node: &Node) -> Option<Body> {
    node.body.filter(|b| b.kind.deforms())
}

/// Runs the physics of a scene and returns the edits that make the result part
/// of the project, like applying a simulation in Blender: rigid bodies keep
/// where they came to rest, and cloth, jelly and liquid keep their shape as
/// still models. Behaviors other than joints do not run. An empty `only`
/// keeps every node.
pub fn settle(
    world: &World,
    scene: SceneId,
    seconds: f32,
    only: &[NodeId],
) -> Result<Vec<Command>, String> {
    let mut physical = world.clone();
    let original = world.scene(scene).ok_or("unknown scene")?;
    for node in original.nodes() {
        let mut quiet = node.clone();
        quiet.behaviors.retain(|b| matches!(b, Behavior::Joint(_)));
        if let Some(body) = &mut quiet.body {
            body.breaks = 0.0;
        }
        if quiet != *node {
            physical
                .apply(Command::PutNode {
                    scene,
                    node: Box::new(quiet),
                })
                .map_err(|e| e.to_string())?;
        }
    }
    let mut game = Game::new(&physical, scene)?;
    game.run(&Input::default(), (seconds / STEP).round() as u32);
    let after = game.scene();
    let wanted = |id: NodeId| {
        only.is_empty()
            || only
                .iter()
                .any(|&o| o == id || original.ancestors(id).any(|a| a.id == o))
    };
    let mut assets = Vec::new();
    let mut materials = Vec::new();
    let mut nodes = Vec::new();
    for node in original.nodes().filter(|n| wanted(n.id)) {
        let Some(result) = after.get(node.id) else {
            continue;
        };
        if deforming(node).is_some() {
            let Some(shape) = result.asset().and_then(|a| game.world().asset(a)) else {
                continue;
            };
            if Some(shape.id) == node.asset() {
                // It could not be simulated, so it stays as it was.
                continue;
            }
            let mut asset = shape.clone();
            asset.id = AssetId::new();
            asset.name = world
                .asset(node.asset().ok_or("soft bodies are meshes")?)
                .map_or_else(|| node.name.clone(), |a| a.name.clone());
            let mut still = node.clone();
            still.kind = NodeKind::Mesh { asset: asset.id };
            still.transform = result.transform;
            if let Some(material) = result.material.filter(|_| node.material.is_none()) {
                still.material = Some(material);
                if world.material(material).is_none()
                    && let Some(m) = game.world().material(material)
                {
                    materials.push(Command::PutMaterial {
                        material: Box::new(m.clone()),
                    });
                }
            }
            // Keeps colliding as the shape it settled into, unless a liquid.
            still.body = node.body.map(|b| Body {
                kind: if b.kind == BodyKind::Fluid {
                    BodyKind::None
                } else {
                    BodyKind::Static
                },
                ..b
            });
            assets.push(Command::PutAsset {
                asset: Box::new(asset),
            });
            nodes.push(still);
        } else if role(node) == Some(Motion::Dynamic) {
            let moved = !original
                .world_matrix(node.id)
                .abs_diff_eq(after.world_matrix(node.id), 1e-4);
            if moved {
                let mut still = node.clone();
                still.transform = result.transform;
                nodes.push(still);
            }
        }
    }
    let mut commands = assets;
    commands.extend(materials);
    commands.extend(nodes.into_iter().map(|node| Command::PutNode {
        scene,
        node: Box::new(node),
    }));
    Ok(commands)
}

/// Rotation that points -Z from `from` towards `to`.
fn facing(from: Vec3, to: Vec3) -> Option<Quat> {
    let forward = (to - from).try_normalize()?;
    let right = forward.cross(Vec3::Y).try_normalize().unwrap_or(Vec3::X);
    let up = right.cross(forward);
    Some(Quat::from_mat3(&Mat3::from_cols(right, up, -forward)))
}

fn set_world(scene: &mut Scene, id: NodeId, scale: Vec3, rotation: Quat, position: Vec3) {
    let Some(node) = scene.get(id) else {
        return;
    };
    let parent = node
        .parent
        .map_or(Mat4::IDENTITY, |p| scene.world_matrix(p));
    if parent.determinant().abs() < 1e-12 {
        return;
    }
    let local = parent.inverse() * Mat4::from_scale_rotation_translation(scale, rotation, position);
    if let Some(node) = scene.get_mut(id) {
        node.transform = Transform::from_matrix(local);
    }
}

fn pose(scene: &Scene, id: NodeId) -> Pose {
    let (_, rotation, position) = shapes::world_parts(scene, id);
    Pose::from_parts(position, rotation)
}

impl Game {
    pub fn new(world: &World, scene: SceneId) -> Result<Self, String> {
        let mut world = world.clone();
        let source = world.scene(scene).ok_or("unknown scene")?;
        let gravity = source.environment.gravity;
        let wind = Vec3::from(source.environment.wind);
        // Colliders are built where animations start, so nothing jumps.
        if let std::borrow::Cow::Owned(posed) = animation::posed(source, 0.0)
            && let Some(target) = world.scene_mut(scene)
        {
            *target = posed;
        }
        let mut physics = PhysicsWorld::new();
        physics.gravity = Vec3::new(0.0, -gravity, 0.0);
        physics.integration_parameters.dt = STEP;
        let mut game = Self {
            scene,
            physics,
            actors: Vec::new(),
            index: HashMap::new(),
            player: None,
            status: Status::default(),
            events: VecDeque::new(),
            accumulator: 0.0,
            pending_pressed: 0,
            kill_height: -20.0,
            cooldown: 0.0,
            chase_eye: Vec3::ZERO,
            deformables: Vec::new(),
            fluids: Vec::new(),
            sprays: Vec::new(),
            touching: HashSet::new(),
            fragments: 0,
            wind,
            #[cfg(feature = "lua")]
            scripts: None,
            world,
        };
        game.build();
        game.load_scripts();
        Ok(game)
    }

    fn scene_ref(&self) -> &Scene {
        self.world.scene(self.scene).expect("checked in new")
    }

    fn actor(&mut self, scene: &Scene, id: NodeId, motion: Motion) -> usize {
        if let Some(&i) = self.index.get(&id) {
            return i;
        }
        let node = scene.get(id).expect("node of this scene");
        let (scale, rotation, position) = shapes::world_parts(scene, id);
        self.actors.push(Actor {
            node: id,
            motion,
            body: None,
            colliders: Vec::new(),
            behaviors: node.behaviors.clone(),
            start: node.transform,
            start_position: position,
            start_rotation: rotation,
            scale,
            bottom: 0.0,
            radius: 0.0,
            velocity: Vec3::ZERO,
            waypoint: 0,
            breaks: node.body.map_or(0.0, |b| b.breaks),
            #[cfg(feature = "lua")]
            script: None,
            alive: true,
        });
        self.index.insert(id, self.actors.len() - 1);
        self.actors.len() - 1
    }

    fn build(&mut self) {
        let scene = self.scene_ref().clone();
        let mut cache = MeshCache::default();
        let order: Vec<NodeId> = scene.roots().flat_map(|r| scene.subtree(r.id)).collect();
        for &id in &order {
            if let Some(motion) = scene.get(id).and_then(role) {
                self.actor(&scene, id, motion);
            }
        }

        // Each solid mesh belongs to the closest ancestor that takes part.
        let mut shapes_of: HashMap<usize, Vec<ColliderBuilder>> = HashMap::new();
        for &id in &order {
            let Some(node) = scene.get(id) else { continue };
            let Some(asset) = node.asset().and_then(|a| self.world.asset(a)) else {
                continue;
            };
            let disabled = scene
                .ancestors(id)
                .find_map(|n| n.body)
                .is_some_and(|b| b.kind == BodyKind::None);
            if disabled || !scene.is_visible(id) || deforming(node).is_some() {
                continue;
            }
            let asset = asset.clone();
            let owner = scene
                .ancestors(id)
                .find(|n| role(n).is_some())
                .map_or(id, |n| n.id);
            let motion = scene.get(owner).and_then(role).unwrap_or(Motion::Fixed);
            let index = self.actor(&scene, owner, motion);
            let owner_node = scene.get(owner).expect("actor node");
            let body = node.body.or(owner_node.body).unwrap_or(Body {
                kind: BodyKind::Static,
                ..Body::default()
            });
            let sensor = body.sensor || has(owner_node, is_trigger) || has(node, is_trigger);
            let is_player = has(owner_node, |b| matches!(b, Behavior::Player { .. }));
            let (scale, rotation, position) = shapes::world_parts(&scene, id);
            let actor = &self.actors[index];
            let inverse = actor.start_rotation.inverse();
            let local_position = inverse * (position - actor.start_position);
            let local_rotation = inverse * rotation;
            let movable = actor.motion != Motion::Fixed || sensor;
            let shape = shapes::shape_of(&asset, scale, movable, &mut cache);
            let bounds = shape.shape.compute_local_aabb();
            let center = (bounds.mins + bounds.maxs) * 0.5 + shape.offset;
            let half = (bounds.maxs - bounds.mins) * 0.5;
            let mut collider = shapes::collider(shape, local_position, local_rotation)
                .sensor(sensor)
                .friction(if is_player { 0.0 } else { body.friction })
                .restitution(body.bounce)
                .restitution_combine_rule(CoefficientCombineRule::Max)
                .user_data(u128::from(owner.0));
            if body.mass > 0.0 {
                collider = collider.mass(body.mass);
            }
            let actor = &mut self.actors[index];
            actor.bottom = actor.bottom.max(half.y - (local_position.y + center.y));
            actor.radius = actor.radius.max(half.x.min(half.z));
            shapes_of.entry(index).or_default().push(collider);
        }

        for index in 0..self.actors.len() {
            let actor = &mut self.actors[index];
            let is_player = actor
                .behaviors
                .iter()
                .any(|b| matches!(b, Behavior::Player { .. }));
            let mut colliders = shapes_of.remove(&index).unwrap_or_default();
            if is_player && colliders.is_empty() {
                actor.bottom = 0.5;
                actor.radius = 0.3;
                colliders.push(
                    ColliderBuilder::capsule_y(0.2, 0.3)
                        .friction(0.0)
                        .user_data(u128::from(actor.node.0)),
                );
            }
            if colliders.is_empty() {
                continue;
            }
            let builder = match actor.motion {
                Motion::Fixed => RigidBodyBuilder::fixed(),
                Motion::Kinematic => RigidBodyBuilder::kinematic_position_based(),
                Motion::Dynamic => RigidBodyBuilder::dynamic(),
            }
            .pose(Pose::from_parts(actor.start_position, actor.start_rotation));
            let builder = if is_player {
                builder.lock_rotations().ccd_enabled(true).can_sleep(false)
            } else {
                // Keeps fast things from passing through thin walls.
                builder.ccd_enabled(actor.motion == Motion::Dynamic)
            };
            // Total mass is what the author asked for, however many parts.
            let count = colliders.len() as f32;
            let explicit = scene
                .get(actor.node)
                .and_then(|n| n.body)
                .map_or(0.0, |b| b.mass);
            let body = self.physics.insert_body(builder);
            actor.body = Some(body);
            for mut collider in colliders {
                if explicit > 0.0 {
                    collider = collider.mass(explicit / count);
                }
                actor
                    .colliders
                    .push(self.physics.insert_collider(collider, Some(body)));
            }
        }

        self.player = self.actors.iter().position(|a| {
            a.behaviors
                .iter()
                .any(|b| matches!(b, Behavior::Player { .. }))
        });
        self.status.collectibles = self
            .actors
            .iter()
            .filter(|a| {
                a.behaviors
                    .iter()
                    .any(|b| matches!(b, Behavior::Collect { .. }))
            })
            .count() as u32;
        let lowest = ultimate_engine_core::query::scene_bounds(&self.world, &scene, &mut cache);
        if !lowest.is_empty() {
            self.kill_height = lowest.min.y - 15.0;
        }
        if let Some(player) = self.player {
            self.chase_eye = self.actors[player].start_position + Vec3::new(0.0, 4.5, 8.0);
        }
        for actor in &self.actors {
            for behavior in &actor.behaviors {
                if let Behavior::Chase { target, .. }
                | Behavior::Follow { target, .. }
                | Behavior::LookAt { target } = behavior
                    && scene.find(target).is_none()
                {
                    let text = format!("no node named '{target}' to {}", behavior.kind());
                    self.events.push_back(Event { time: 0.0, text });
                }
            }
        }
        self.build_joints(&scene);
        self.build_deformables(&scene, &mut cache);
        self.build_sprays(&scene);
    }

    fn build_joints(&mut self, scene: &Scene) {
        let mut joints = Vec::new();
        for (i, actor) in self.actors.iter().enumerate() {
            for behavior in &actor.behaviors {
                if let Behavior::Joint(joint) = behavior {
                    joints.push((i, joint.clone()));
                }
            }
        }
        for (i, joint) in joints {
            let Some(body) = self.actors[i].body else {
                let name = scene.get(self.actors[i].node).map_or("", |n| &n.name);
                self.log(format!("{name}: a joint needs a mesh to move"));
                continue;
            };
            let (other, other_origin) = if joint.to.is_empty() {
                // Placed at the pivot so debug views draw nothing stray.
                let actor = &self.actors[i];
                let hold = actor.start_position + actor.start_rotation * joint.anchor;
                let fixed = self
                    .physics
                    .insert_body(RigidBodyBuilder::fixed().translation(hold));
                (fixed, None)
            } else {
                let Some(target) = scene.find(&joint.to) else {
                    self.log(format!("no node named '{}' to joint", joint.to));
                    continue;
                };
                let origin = scene.world_position(target.id);
                let existing = self
                    .index
                    .get(&target.id)
                    .and_then(|&t| self.actors[t].body);
                // An empty group can hold things up: give it a fixed body.
                let handle = existing.unwrap_or_else(|| {
                    let pose = pose(scene, target.id);
                    self.physics
                        .insert_body(RigidBodyBuilder::fixed().pose(pose))
                });
                (handle, Some(origin))
            };
            if other == body {
                self.log("a joint cannot connect a body to itself".to_owned());
                continue;
            }
            let ends = joints::Ends {
                other: self
                    .physics
                    .bodies
                    .get(other)
                    .map_or(Pose::IDENTITY, |b| *b.position()),
                this: self
                    .physics
                    .bodies
                    .get(body)
                    .map_or(Pose::IDENTITY, |b| *b.position()),
                other_origin,
            };
            let data = joints::build(&joint, &ends);
            self.physics.insert_impulse_joint(other, body, data);
            if joint.joint == JointKind::Hinge
                && joint.motor != 0.0
                && let Some(b) = self.physics.bodies.get_mut(body)
            {
                b.wake_up(true);
            }
        }
    }

    /// Adds a shape of the game's own and returns its id.
    fn add_asset(&mut self, name: &str, geometry: Geometry, smooth_angle: f32) -> Option<AssetId> {
        let mut asset = Asset::new(name, geometry);
        asset.smooth_angle = smooth_angle;
        let id = asset.id;
        match self.world.apply(Command::PutAsset {
            asset: Box::new(asset),
        }) {
            Ok(_) => Some(id),
            Err(e) => {
                self.log(format!("{name}: {e}"));
                None
            }
        }
    }

    fn put_node(&mut self, node: Node) {
        let command = Command::PutNode {
            scene: self.scene,
            node: Box::new(node),
        };
        if let Err(e) = self.world.apply(command) {
            self.log(e.to_string());
        }
    }

    fn build_deformables(&mut self, scene: &Scene, cache: &mut MeshCache) {
        for node in scene.nodes().filter(|n| scene.is_visible(n.id)) {
            let Some(body) = deforming(node) else {
                continue;
            };
            let Some(asset) = node.asset().and_then(|a| self.world.asset(a)).cloned() else {
                continue;
            };
            let name = node.name.clone();
            let matrix = scene.world_matrix(node.id);
            // The shape is kept in world space from now on.
            let parent = node
                .parent
                .map_or(Mat4::IDENTITY, |p| scene.world_matrix(p));
            let mut shown = node.clone();
            shown.transform = Transform::from_matrix(parent.inverse());
            let shown_id = AssetId::new();
            let geometry = if body.kind == BodyKind::Fluid {
                let (points, _) = soft::welded(&asset, matrix, cache);
                let (scale, rotation, position) = shapes::world_parts(scene, node.id);
                let shape = shapes::shape_of(&asset, scale, true, cache);
                let pose = Pose::from_parts(position + rotation * shape.offset, rotation);
                let inside = |p: Vec3| shape.shape.contains_point(&pose, p);
                match fluid::Fluid::new(
                    node.id,
                    shown_id,
                    Aabb::from_points(points.iter().copied()),
                    inside,
                ) {
                    Ok(fluid) => {
                        let mesh = fluid.surface();
                        self.fluids.push(fluid);
                        if shown.material.is_none() {
                            shown.material = self.water();
                        }
                        Ok((Geometry::Mesh { mesh }, 180.0))
                    }
                    Err(e) => Err(e),
                }
            } else {
                let source = soft::Source {
                    node: node.id,
                    asset: &asset,
                    world: matrix,
                    body,
                };
                soft::build(&mut self.physics, &source, shown_id, cache).map(|built| {
                    let smooth = built.deformable.smooth_angle();
                    self.deformables.push(built.deformable);
                    (built.geometry, smooth)
                })
            };
            match geometry {
                Ok((geometry, smooth_angle)) => {
                    let mut own = Asset::new(&name, geometry);
                    own.id = shown_id;
                    own.smooth_angle = smooth_angle;
                    if let Err(e) = self.world.apply(Command::PutAsset {
                        asset: Box::new(own),
                    }) {
                        self.log(format!("{name}: {e}"));
                        continue;
                    }
                    shown.kind = NodeKind::Mesh { asset: shown_id };
                    self.put_node(shown);
                }
                Err(e) => self.log(format!("{name}: {e}")),
            }
        }
    }

    /// The material liquids take when the node has none.
    fn water(&mut self) -> Option<MaterialId> {
        if let Some(found) = self.world.materials().find(|m| m.name == "liquid") {
            return Some(found.id);
        }
        let mut water = Material::new("liquid", [0.62, 0.82, 0.95]);
        water.roughness = 0.02;
        water.transmission = 0.92;
        water.ior = 1.33;
        let id = water.id;
        self.world
            .apply(Command::PutMaterial {
                material: Box::new(water),
            })
            .ok()
            .map(|_| id)
    }

    fn build_sprays(&mut self, scene: &Scene) {
        for node in scene.nodes() {
            let Some(&Behavior::Emit(settings)) = node.behavior("emit") else {
                continue;
            };
            let sphere = Geometry::Sphere {
                radius: settings.size,
            };
            let Some(asset) = self.add_asset("particle", sphere, 180.0) else {
                continue;
            };
            let mut pool = Vec::new();
            for i in 0..settings.capacity() {
                let Some(current) = self.world.scene(self.scene) else {
                    break;
                };
                let id = current.next_id();
                let mut particle =
                    Node::new(id, format!("{}_p{i}", node.name), NodeKind::Mesh { asset });
                particle.material = node.material;
                particle.visible = false;
                particle.body = Some(Body {
                    kind: BodyKind::None,
                    ..Body::default()
                });
                self.put_node(particle);
                pool.push(id);
            }
            self.sprays
                .push(particles::Spray::new(node.id, settings, pool));
        }
    }

    fn load_scripts(&mut self) {
        let sources: Vec<(usize, String)> = self
            .actors
            .iter()
            .enumerate()
            .flat_map(|(i, a)| {
                a.behaviors.iter().filter_map(move |b| match b {
                    Behavior::Script { source } => Some((i, source.clone())),
                    _ => None,
                })
            })
            .collect();
        if sources.is_empty() {
            return;
        }
        #[cfg(not(feature = "lua"))]
        self.log("scripting is disabled in this build".to_owned());
        #[cfg(feature = "lua")]
        {
            let mut scripts = match script::Scripts::new() {
                Ok(s) => s,
                Err(e) => return self.log(format!("cannot start Lua: {e}")),
            };
            for (i, source) in sources {
                let name = self
                    .scene_ref()
                    .get(self.actors[i].node)
                    .map_or_else(String::new, |n| n.name.clone());
                // `@Source/...` refers to a code file of the project.
                let text = match source.strip_prefix('@') {
                    Some(path) => match self.world.source(path) {
                        Some(text) => text.to_owned(),
                        None => {
                            self.log(format!("{name}: missing script {path}"));
                            continue;
                        }
                    },
                    None => source,
                };
                match scripts.compile(&text, &name) {
                    Ok(id) => self.actors[i].script = Some(id),
                    Err(e) => self.log(format!("script error on {name}: {e}")),
                }
            }
            self.scripts = Some(scripts);
            for i in 0..self.actors.len() {
                self.run_script(i, "start", &Input::default());
            }
        }
    }

    #[cfg(feature = "lua")]
    fn run_script(&mut self, i: usize, function: &str, input: &Input) {
        let Some(script) = self.actors[i].script else {
            return;
        };
        let id = self.actors[i].node;
        let scene = self.world.scene(self.scene).expect("checked in new");
        let positions: Vec<(String, Vec3)> = scene
            .nodes()
            .filter(|n| n.visible)
            .map(|n| (n.name.clone(), scene.world_position(n.id)))
            .collect();
        let Some(node) = scene.get(id) else { return };
        let (name, mut transform) = (node.name.clone(), node.transform);
        let context = script::Context {
            input,
            time: self.status.time,
            score: self.status.score,
            positions: &positions,
        };
        let Some(scripts) = self.scripts.as_mut() else {
            return;
        };
        let result = scripts.call(script, function, &name, &mut transform, STEP, &context);
        let effects = scripts.take_effects();
        match result {
            Ok(keep) => {
                if let Some(node) = self.world.scene_mut(self.scene).and_then(|s| s.get_mut(id)) {
                    node.transform = transform;
                }
                if !keep {
                    self.remove(i);
                }
            }
            Err(e) => {
                self.actors[i].script = None;
                self.log(format!("script error on {name}: {e}"));
            }
        }
        for effect in effects {
            match effect {
                script::Effect::Log(text) => self.log(format!("{name}: {text}")),
                script::Effect::AddScore(points) => {
                    self.status.score = self.status.score.saturating_add(points);
                }
                script::Effect::Win => self.win(),
            }
        }
    }

    fn log(&mut self, text: String) {
        if self.events.len() == EVENT_LIMIT {
            self.events.pop_front();
        }
        self.events.push_back(Event {
            time: self.status.time,
            text,
        });
    }

    fn win(&mut self) {
        if !self.status.won {
            self.status.won = true;
            let text = format!("won after {:.1}s", self.status.time);
            self.log(text);
        }
    }

    fn remove(&mut self, i: usize) {
        let actor = &mut self.actors[i];
        actor.alive = false;
        let node = actor.node;
        for collider in std::mem::take(&mut actor.colliders) {
            self.physics.remove_collider(collider);
        }
        if let Some(node) = self
            .world
            .scene_mut(self.scene)
            .and_then(|s| s.get_mut(node))
        {
            node.visible = false;
        }
    }

    fn respawn_player(&mut self, reason: &str) {
        let Some(player) = self.player else { return };
        let actor = &mut self.actors[player];
        actor.velocity = Vec3::ZERO;
        let (node, start) = (actor.node, actor.start);
        if let Some(body) = actor.body.and_then(|b| self.physics.bodies.get_mut(b)) {
            body.set_position(
                Pose::from_parts(actor.start_position, actor.start_rotation),
                true,
            );
            body.set_linvel(Vec3::ZERO, true);
        }
        if let Some(node) = self
            .world
            .scene_mut(self.scene)
            .and_then(|s| s.get_mut(node))
        {
            node.transform = start;
        }
        self.status.deaths += 1;
        self.cooldown = 0.25;
        self.log(format!("respawned ({reason})"));
    }

    /// Advances by `elapsed` seconds in fixed steps. A scene too heavy to keep
    /// up plays in slow motion rather than dropping ever further behind.
    pub fn update(&mut self, input: Input, elapsed: f32) {
        self.pending_pressed |= input.pressed;
        self.accumulator = (self.accumulator + elapsed.max(0.0)).min(0.25);
        let started = Instant::now();
        let mut advanced = false;
        while self.accumulator >= STEP && (!advanced || started.elapsed() < FRAME_BUDGET) {
            self.accumulator -= STEP;
            let mut step_input = input;
            step_input.pressed = std::mem::take(&mut self.pending_pressed);
            self.advance(&step_input);
            advanced = true;
        }
        self.accumulator = self.accumulator.min(STEP);
        if advanced {
            self.reshape();
        }
    }

    /// Runs exactly one simulation step.
    pub fn tick(&mut self, input: &Input) {
        self.run(input, 1);
    }

    /// Runs `steps` steps with the same keys held, then updates the shapes of
    /// soft bodies and liquids once.
    pub fn run(&mut self, input: &Input, steps: u32) {
        let mut input = *input;
        for _ in 0..steps {
            self.advance(&input);
            input.clear_pressed();
        }
        self.reshape();
    }

    fn advance(&mut self, input: &Input) {
        self.status.time += STEP;
        self.cooldown = (self.cooldown - STEP).max(0.0);
        let before: Vec<Vec3> = {
            let scene = self.scene_ref();
            self.actors
                .iter()
                .map(|a| scene.world_position(a.node))
                .collect()
        };

        // Followers go last so they see where their targets ended up.
        for followers in [false, true] {
            for i in 0..self.actors.len() {
                if self.actors[i].alive {
                    self.behave(i, followers);
                }
            }
        }
        #[cfg(feature = "lua")]
        for i in 0..self.actors.len() {
            if self.actors[i].alive {
                self.run_script(i, "update", input);
            }
        }

        let scene = self.world.scene(self.scene).expect("checked in new");
        for (actor, before) in self.actors.iter_mut().zip(before) {
            if actor.motion != Motion::Kinematic || !actor.alive {
                continue;
            }
            actor.velocity = (scene.world_position(actor.node) - before) / STEP;
            if let Some(body) = actor.body.and_then(|b| self.physics.bodies.get_mut(b)) {
                body.set_next_kinematic_position(pose(scene, actor.node));
            }
        }
        self.drive_player(input);
        if self.wind != Vec3::ZERO {
            for deformable in &self.deformables {
                deformable.blow(&mut self.physics, self.wind, self.status.time, STEP);
            }
        }
        let speeds: HashMap<RigidBodyHandle, Vec3> = self
            .physics
            .bodies
            .iter()
            .map(|(h, b)| (h, b.linvel()))
            .collect();
        // The liquid moves against where things are now while the rigid world
        // steps, on another core.
        let obstacles = (!self.fluids.is_empty()).then(|| {
            let reach = self
                .fluids
                .iter()
                .map(fluid::Fluid::reach)
                .fold(0.0, f32::max);
            contact::Obstacles::new(&self.physics, reach)
        });
        let (gravity, floor) = (self.physics.gravity, self.kill_height);
        let (physics, fluids) = (&mut self.physics, &mut self.fluids);
        let ((), pushes) = rayon::join(
            || physics.step(),
            || {
                obstacles.as_ref().map_or_else(Vec::new, |obstacles| {
                    fluids
                        .iter_mut()
                        .flat_map(|f| f.step(obstacles, gravity, STEP, floor))
                        .collect()
                })
            },
        );
        fluid::push(&mut self.physics, pushes);

        for i in 0..self.actors.len() {
            let actor = &self.actors[i];
            if actor.motion != Motion::Dynamic || !actor.alive {
                continue;
            }
            let Some(body) = actor.body.and_then(|b| self.physics.bodies.get(b)) else {
                continue;
            };
            let (position, rotation) = (body.translation(), *body.rotation());
            let (node, scale) = (actor.node, actor.scale);
            if let Some(scene) = self.world.scene_mut(self.scene) {
                set_world(scene, node, scale, rotation, position);
            }
            if position.y < self.kill_height {
                if Some(i) == self.player {
                    self.respawn_player("fell");
                } else {
                    self.remove(i);
                }
            }
        }
        self.shatter(&speeds);
        self.spray();
        self.triggers();
        if let Some(player) = self.player {
            let target = self.scene_ref().world_position(self.actors[player].node);
            let desired = target + Vec3::new(0.0, 4.5, 8.0);
            self.chase_eye = self.chase_eye.lerp(desired, 1.0 - (-8.0 * STEP).exp());
        }
    }

    fn behave(&mut self, i: usize, followers: bool) {
        let id = self.actors[i].node;
        let time = self.status.time;
        for b in 0..self.actors[i].behaviors.len() {
            let behavior = self.actors[i].behaviors[b].clone();
            let follows = matches!(behavior, Behavior::Follow { .. } | Behavior::LookAt { .. });
            if follows != followers {
                continue;
            }
            let dynamic = self.actors[i].motion == Motion::Dynamic;
            let actor = &mut self.actors[i];
            let Some(scene) = self.world.scene_mut(self.scene) else {
                return;
            };
            let (scale, rotation, position) = shapes::world_parts(scene, id);
            let find = |scene: &Scene, name: &str| {
                scene
                    .find(name)
                    .filter(|n| n.visible)
                    .map(|n| scene.world_position(n.id))
            };
            match behavior {
                // Physics owns the pose of dynamic bodies.
                _ if dynamic => {}
                Behavior::Animate(animation) => {
                    if let Some(node) = scene.get_mut(id) {
                        node.transform = animation.sample(time, actor.start);
                    }
                }
                Behavior::Spin { speed } => {
                    if let Some(node) = scene.get_mut(id) {
                        node.transform.rotation += speed * STEP;
                    }
                }
                Behavior::Move { offset, period } => {
                    let phase = 0.5 - 0.5 * (TAU * time / period).cos();
                    let target = actor.start_position + offset * phase;
                    set_world(scene, id, scale, rotation, target);
                }
                Behavior::Patrol { points, speed } => {
                    // The loop runs through the points and back to the start.
                    let goal = points
                        .get(actor.waypoint)
                        .copied()
                        .unwrap_or(actor.start_position);
                    let step = speed.abs() * STEP;
                    let next = position.move_towards(goal, step);
                    if next.distance(goal) < 1e-3 {
                        actor.waypoint = (actor.waypoint + 1) % (points.len() + 1);
                    }
                    set_world(scene, id, scale, rotation, next);
                }
                Behavior::Chase { target, speed } => {
                    if let Some(goal) = find(scene, &target) {
                        let goal = Vec3::new(goal.x, position.y, goal.z);
                        let next = position.move_towards(goal, speed.abs() * STEP);
                        set_world(scene, id, scale, rotation, next);
                    }
                }
                Behavior::Follow { target, offset } => {
                    if let Some(goal) = find(scene, &target) {
                        let desired = goal + offset;
                        let next = if time <= STEP {
                            desired
                        } else {
                            position.lerp(desired, 1.0 - (-10.0 * STEP).exp())
                        };
                        let camera =
                            matches!(scene.get(id).map(|n| &n.kind), Some(NodeKind::Camera(_)));
                        let turn = camera.then(|| facing(next, goal)).flatten();
                        set_world(scene, id, scale, turn.unwrap_or(rotation), next);
                    }
                }
                Behavior::LookAt { target } => {
                    if let Some(turn) = find(scene, &target).and_then(|g| facing(position, g)) {
                        set_world(scene, id, scale, turn, position);
                    }
                }
                _ => {}
            }
        }
    }

    fn drive_player(&mut self, input: &Input) {
        let Some(player) = self.player else { return };
        let actor = &self.actors[player];
        let Some(handle) = actor.body else { return };
        let Some(&Behavior::Player { speed, jump }) = actor
            .behaviors
            .iter()
            .find(|b| matches!(b, Behavior::Player { .. }))
        else {
            return;
        };
        let Some(body) = self.physics.bodies.get(handle) else {
            return;
        };
        let (position, mut velocity) = (body.translation(), body.linvel());
        let axis = |plus: Key, minus: Key| {
            f32::from(u8::from(input.held(plus))) - f32::from(u8::from(input.held(minus)))
        };
        let walk = Vec3::new(
            axis(Key::Right, Key::Left),
            0.0,
            axis(Key::Back, Key::Forward),
        )
        .normalize_or_zero()
            * speed;

        // Probe under the centre and near the rim so ledges still count.
        let reach = actor.bottom + 0.08;
        let r = actor.radius * 0.8;
        let ground = [
            Vec3::ZERO,
            Vec3::X * r,
            -Vec3::X * r,
            Vec3::Z * r,
            -Vec3::Z * r,
        ]
        .into_iter()
        .find_map(|offset| {
            let ray = Ray::new(position + offset, Vec3::NEG_Y);
            let filter = QueryFilter::default()
                .exclude_rigid_body(handle)
                .exclude_sensors();
            self.physics
                .cast_ray(&ray, reach, true, filter)
                .map(|(collider, _)| collider)
        });
        // Ride along with moving platforms.
        let platform = ground
            .and_then(|c| self.physics.colliders.get(c))
            .and_then(|c| self.index.get(&NodeId(c.user_data as u64)))
            .map(|&i| &self.actors[i])
            .filter(|a| a.motion == Motion::Kinematic)
            .map_or(Vec3::ZERO, |a| a.velocity);
        velocity.x = walk.x + platform.x;
        velocity.z = walk.z + platform.z;
        let jumping = input.pressed(Key::Jump) && ground.is_some() && velocity.y < 1.0 + platform.y;
        if jumping {
            let gravity = -self.physics.gravity.y;
            velocity.y = (2.0 * gravity.max(0.0) * jump.max(0.0)).sqrt() + platform.y.max(0.0);
        }
        if let Some(body) = self.physics.bodies.get_mut(handle) {
            body.set_linvel(velocity, true);
        }
    }

    fn triggers(&mut self) {
        let Some(player) = self.player else { return };
        let mut touched = Vec::new();
        for &collider in &self.actors[player].colliders {
            for (h1, c1, _, c2, intersecting) in self.physics.intersection_pairs_with(collider) {
                if intersecting {
                    let other = if h1 == collider { c2 } else { c1 };
                    touched.push(NodeId(other.user_data as u64));
                }
            }
        }
        touched.sort_unstable();
        touched.dedup();
        for node in touched {
            let Some(&i) = self.index.get(&node) else {
                continue;
            };
            if i == player || !self.actors[i].alive {
                continue;
            }
            let name = self
                .scene_ref()
                .get(node)
                .map_or_else(String::new, |n| n.name.clone());
            for behavior in self.actors[i].behaviors.clone() {
                match behavior {
                    Behavior::Collect { points } if self.actors[i].alive => {
                        self.remove(i);
                        self.status.score += i64::from(points);
                        self.status.collected += 1;
                        self.log(format!("collected {name} (+{points})"));
                    }
                    Behavior::Hazard if self.cooldown == 0.0 => {
                        self.respawn_player(&format!("hit {name}"));
                    }
                    Behavior::Goal => self.win(),
                    _ => {}
                }
            }
        }
        // Without an explicit goal, collecting everything wins.
        let has_goal = self
            .actors
            .iter()
            .any(|a| a.behaviors.contains(&Behavior::Goal));
        if !has_goal
            && self.status.collectibles > 0
            && self.status.collected == self.status.collectibles
        {
            self.win();
        }
    }

    /// Shows the soft bodies and liquids as they are now.
    fn reshape(&mut self) {
        for deformable in &self.deformables {
            if let Some(geometry) = deformable.geometry(&self.physics) {
                self.world.set_geometry(deformable.asset, geometry);
            }
        }
        for fluid in &self.fluids {
            let mesh = fluid.surface();
            let empty = mesh.faces.is_empty();
            self.world
                .set_geometry(fluid.asset, Geometry::Mesh { mesh });
            if let Some(node) = self
                .world
                .scene_mut(self.scene)
                .and_then(|s| s.get_mut(fluid.node))
            {
                node.visible = !empty;
            }
        }
    }

    fn spray(&mut self) {
        if self.sprays.is_empty() {
            return;
        }
        let mut states = Vec::new();
        for spray in &mut self.sprays {
            let scene = self.world.scene(self.scene).expect("checked in new");
            let source = scene.is_visible(spray.source).then(|| {
                let (_, rotation, position) = shapes::world_parts(scene, spray.source);
                (position, rotation)
            });
            spray.step(&self.physics, source, self.wind, STEP);
            states.extend(spray.states());
        }
        if let Some(scene) = self.world.scene_mut(self.scene) {
            for (id, state) in states {
                let Some(node) = scene.get_mut(id) else {
                    continue;
                };
                node.visible = state.is_some();
                if let Some((position, scale)) = state {
                    node.transform.position = position;
                    node.transform.scale = Vec3::splat(scale.max(0.05));
                }
            }
        }
    }

    /// Breaks things that were just hit hard enough. `speeds` are the body
    /// velocities before the step.
    fn shatter(&mut self, speeds: &HashMap<RigidBodyHandle, Vec3>) {
        let speed_of = |body: Option<RigidBodyHandle>| {
            body.and_then(|b| speeds.get(&b).copied())
                .unwrap_or(Vec3::ZERO)
        };
        let mut now = HashSet::new();
        let mut broken = Vec::new();
        for (i, actor) in self.actors.iter().enumerate() {
            if actor.breaks <= 0.0 || !actor.alive {
                continue;
            }
            for &collider in &actor.colliders {
                for pair in self.physics.contact_pairs_with(collider) {
                    if !pair.has_any_active_contact() {
                        continue;
                    }
                    let key = (pair.collider1, pair.collider2);
                    now.insert(key);
                    if self.touching.contains(&key) {
                        continue;
                    }
                    let other = if pair.collider1 == collider {
                        pair.collider2
                    } else {
                        pair.collider1
                    };
                    let mover = self.physics.colliders.get(other).and_then(|c| c.parent());
                    let speed = (speed_of(mover) - speed_of(actor.body)).length();
                    if speed > actor.breaks && !broken.iter().any(|&(b, _, _)| b == i) {
                        let point = self
                            .physics
                            .colliders
                            .get(other)
                            .map_or(Vec3::ZERO, |c| c.translation());
                        broken.push((i, point, mover));
                    }
                }
            }
        }
        self.touching = now;
        for (i, impact, mover) in broken {
            if self.break_apart(i, impact, speeds)
                && let Some(mover) = mover
                && let Some(velocity) = speeds.get(&mover)
                && let Some(body) = self.physics.bodies.get_mut(mover)
                && body.is_dynamic()
            {
                // Whatever broke it carries on, a little slower.
                body.set_linvel(*velocity * 0.75, true);
            }
        }
    }

    /// Replaces a mesh body with its Voronoi pieces.
    fn break_apart(
        &mut self,
        i: usize,
        impact: Vec3,
        speeds: &HashMap<RigidBodyHandle, Vec3>,
    ) -> bool {
        let id = self.actors[i].node;
        let scene = self.world.scene(self.scene).expect("checked in new");
        let Some(node) = scene.get(id).cloned() else {
            return false;
        };
        let Some(asset) = node.asset().and_then(|a| self.world.asset(a)).cloned() else {
            return false;
        };
        if self.fragments + PIECES > FRAGMENT_LIMIT {
            return false;
        }
        let (scale, rotation, position) = shapes::world_parts(scene, id);
        let solid = match &asset.geometry {
            Geometry::Box { size, .. } if asset.modifiers.is_empty() => {
                fracture::cuboid(*size * scale.abs() * 0.5)
            }
            _ => {
                let mut cache = MeshCache::default();
                let points: Vec<Vec3> = cache
                    .get(&asset, 1)
                    .positions
                    .iter()
                    .map(|&p| p * scale)
                    .collect();
                let (hull, triangles) = rapier3d::parry::transformation::convex_hull(&points);
                triangles
                    .iter()
                    .map(|t| t.map(|v| hull[v as usize]).to_vec())
                    .collect()
            }
        };
        let (volume, _) = fracture::measure(&solid);
        let local = rotation.inverse() * (impact - position);
        let cells = fracture::shatter(&solid, PIECES, local, id.0 ^ 0x5851_F42D_4C95_7F2D);
        if cells.len() < 2 || volume <= 0.0 {
            return false;
        }
        let body = self.actors[i].body;
        let (linear, angular) = body
            .and_then(|b| self.physics.bodies.get(b))
            .map(|b| {
                let linear = speeds
                    .get(&body.expect("just looked up"))
                    .copied()
                    .unwrap_or(b.linvel());
                (linear, b.angvel())
            })
            .unwrap_or_default();
        let authored = node.body.unwrap_or_default();
        self.remove(i);
        if let Some(body) = self.actors[i].body.take() {
            self.physics.remove_body(body);
        }
        let count = cells.len();
        for (n, cell) in cells.into_iter().enumerate() {
            let (part, center) = fracture::measure(&cell);
            let mesh = fracture::mesh(&cell, center);
            let points = mesh.positions.clone();
            let Some(hull) = ColliderBuilder::convex_hull(&points) else {
                continue;
            };
            let name = format!("{}_piece{}", node.name, n + 1);
            let Some(shape) = self.add_asset(&name, Geometry::Mesh { mesh }, 30.0) else {
                continue;
            };
            let Some(current) = self.world.scene(self.scene) else {
                break;
            };
            let id = current.next_id();
            let at = position + rotation * center;
            let mut piece = Node::new(id, name, NodeKind::Mesh { asset: shape });
            piece.material = node.material;
            piece.body = Some(Body {
                kind: BodyKind::Dynamic,
                breaks: 0.0,
                ..authored
            });
            piece.transform = Transform::from_matrix(Mat4::from_rotation_translation(rotation, at));
            self.put_node(piece);

            let away = (at - impact).normalize_or(Vec3::Y);
            let velocity = linear + angular.cross(at - position) + away * 0.6;
            let handle = self.physics.insert_body(
                RigidBodyBuilder::dynamic()
                    .pose(Pose::from_parts(at, rotation))
                    .linvel(velocity)
                    .angvel(angular)
                    .ccd_enabled(true),
            );
            let mut hull = hull
                .friction(authored.friction)
                .restitution(authored.bounce)
                .user_data(u128::from(id.0));
            if authored.mass > 0.0 {
                hull = hull.mass(authored.mass * part / volume);
            }
            let collider = self.physics.insert_collider(hull, Some(handle));
            self.actors.push(Actor {
                node: id,
                motion: Motion::Dynamic,
                body: Some(handle),
                colliders: vec![collider],
                behaviors: Vec::new(),
                start: Transform::default(),
                start_position: at,
                start_rotation: rotation,
                scale: Vec3::ONE,
                bottom: 0.0,
                radius: 0.0,
                velocity: Vec3::ZERO,
                waypoint: 0,
                breaks: 0.0,
                #[cfg(feature = "lua")]
                script: None,
                alive: true,
            });
            self.index.insert(id, self.actors.len() - 1);
            self.fragments += 1;
        }
        self.log(format!("{} shattered into {count} pieces", node.name));
        true
    }

    /// The simulated world; node transforms and visibility change as it runs.
    pub fn world(&self) -> &World {
        &self.world
    }

    /// Outlines of colliders, joints and contacts, for debugging.
    pub fn debug_lines(&self) -> Vec<DebugLine> {
        debug::lines(&self.physics)
    }

    /// Particles of emitters alive now.
    pub fn particles(&self) -> usize {
        self.sprays.iter().map(particles::Spray::alive).sum()
    }

    /// Where the liquid is.
    pub fn liquid(&self) -> impl Iterator<Item = Vec3> + '_ {
        self.fluids
            .iter()
            .flat_map(|f| f.positions().iter().copied())
    }

    pub fn scene(&self) -> &Scene {
        self.scene_ref()
    }

    pub fn status(&self) -> Status {
        self.status
    }

    pub fn events(&self) -> impl Iterator<Item = &Event> {
        self.events.iter()
    }

    pub fn player(&self) -> Option<NodeId> {
        self.player.map(|i| self.actors[i].node)
    }

    /// Eye, target and field of view the game wants to be seen with: a
    /// following camera, else a chase view of the player, else a scene camera.
    pub fn camera(&self) -> Option<(Vec3, Vec3, f32)> {
        let scene = self.scene_ref();
        let from_node = |node: &Node| {
            let NodeKind::Camera(camera) = node.kind else {
                return None;
            };
            let matrix = scene.world_matrix(node.id);
            let eye = matrix.w_axis.truncate();
            let forward = matrix
                .transform_vector3(Vec3::NEG_Z)
                .normalize_or(Vec3::NEG_Z);
            Some((eye, eye + forward * 10.0, camera.fov))
        };
        let visible = || scene.nodes().filter(|n| scene.is_visible(n.id));
        if let Some(view) = visible()
            .filter(|n| has(n, |b| matches!(b, Behavior::Follow { .. })))
            .find_map(from_node)
        {
            return Some(view);
        }
        if let Some(player) = self.player {
            let target = scene.world_position(self.actors[player].node);
            return Some((self.chase_eye, target + Vec3::Y * 0.5, 50.0));
        }
        visible().find_map(from_node)
    }

    /// One line describing the game, for logs and AI agents.
    pub fn summary(&self) -> String {
        let s = self.status;
        let mut out = format!("t={:.1}s score={}", s.time, s.score);
        if s.collectibles > 0 {
            out += &format!(" collected={}/{}", s.collected, s.collectibles);
        }
        out += &format!(" deaths={} won={}", s.deaths, s.won);
        if let Some(id) = self.player() {
            let p = self.scene_ref().world_position(id);
            out += &format!(" player=({:.1},{:.1},{:.1})", p.x, p.y, p.z);
        }
        out
    }
}

/// Plays scripted input: each entry holds its keys for the given seconds.
pub fn playtest(game: &mut Game, plan: &[(Vec<Key>, f32)]) {
    let mut input = Input::default();
    for (keys, seconds) in plan {
        for key in Key::ALL {
            input.set(key, keys.contains(&key));
        }
        let steps = (seconds.clamp(0.0, 600.0) / STEP).round() as u32;
        game.run(&input, steps);
        input.clear_pressed();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ultimate_engine_core::animation::{Animation, Keyframe, Playback};
    use ultimate_engine_core::{Asset, Command, Geometry, Light};

    struct Builder(World, SceneId);

    impl Builder {
        fn new() -> Self {
            let world = World::new("game");
            let scene = world.default_scene().unwrap();
            Self(world, scene)
        }

        fn add(&mut self, name: &str, size: Vec3, at: Vec3, edit: impl FnOnce(&mut Node)) {
            let asset = Asset::new(name, Geometry::Box { size, bevel: 0.0 });
            let id = self.0.scene(self.1).unwrap().next_id();
            let mut node = Node::new(id, name, NodeKind::Mesh { asset: asset.id });
            node.transform.position = at;
            edit(&mut node);
            self.0
                .apply(Command::PutAsset {
                    asset: Box::new(asset),
                })
                .unwrap();
            self.0
                .apply(Command::PutNode {
                    scene: self.1,
                    node: Box::new(node),
                })
                .unwrap();
        }

        fn game(&self) -> Game {
            Game::new(&self.0, self.1).unwrap()
        }
    }

    fn player(node: &mut Node) {
        node.behaviors.push(Behavior::Player {
            speed: 4.0,
            jump: 1.5,
        });
    }

    fn with(behavior: Behavior) -> impl FnOnce(&mut Node) {
        |node| node.behaviors.push(behavior)
    }

    fn level() -> Builder {
        let mut b = Builder::new();
        b.add(
            "floor",
            Vec3::new(20.0, 1.0, 6.0),
            Vec3::new(0.0, -0.5, 0.0),
            |_| {},
        );
        b.add("hero", Vec3::ONE, Vec3::new(0.0, 1.0, 0.0), player);
        b
    }

    fn position(game: &Game, name: &str) -> Vec3 {
        let scene = game.scene();
        scene.world_position(scene.find(name).unwrap().id)
    }

    #[test]
    fn player_falls_walks_and_jumps_without_touching_the_project() {
        let b = level();
        let mut game = b.game();
        playtest(&mut game, &[(vec![], 1.0)]);
        assert!((position(&game, "hero").y - 0.5).abs() < 0.05);
        playtest(&mut game, &[(vec![Key::Right], 1.0)]);
        assert!((position(&game, "hero").x - 4.0).abs() < 0.3);
        playtest(&mut game, &[(vec![Key::Jump], 0.3)]);
        assert!(position(&game, "hero").y > 1.4);
        playtest(&mut game, &[(vec![], 1.5)]);
        assert!((position(&game, "hero").y - 0.5).abs() < 0.05);
        assert_eq!(
            b.0.scene(b.1)
                .unwrap()
                .find("hero")
                .unwrap()
                .transform
                .position
                .y,
            1.0
        );
    }

    #[test]
    fn coins_hazards_and_winning() {
        let mut b = level();
        b.add(
            "coin",
            Vec3::splat(0.5),
            Vec3::new(2.0, 0.5, 0.0),
            with(Behavior::Collect { points: 10 }),
        );
        b.add(
            "lava",
            Vec3::new(1.0, 0.4, 6.0),
            Vec3::new(-3.0, 0.2, 0.0),
            with(Behavior::Hazard),
        );
        let mut game = b.game();
        playtest(&mut game, &[(vec![], 0.5), (vec![Key::Right], 1.0)]);
        let status = game.status();
        assert_eq!((status.score, status.collected, status.won), (10, 1, true));
        assert!(!game.scene().find("coin").unwrap().visible);
        playtest(&mut game, &[(vec![Key::Left], 2.0)]);
        assert!(game.status().deaths >= 1, "{}", game.summary());
    }

    #[test]
    fn moving_platforms_patrols_followers_and_dynamic_boxes() {
        let mut b = Builder::new();
        b.add(
            "floor",
            Vec3::new(30.0, 1.0, 30.0),
            Vec3::new(0.0, -0.5, 0.0),
            |_| {},
        );
        b.add(
            "lift",
            Vec3::new(2.0, 0.2, 2.0),
            Vec3::new(5.0, 0.1, 0.0),
            with(Behavior::Move {
                offset: Vec3::Y * 3.0,
                period: 4.0,
            }),
        );
        b.add(
            "guard",
            Vec3::ONE,
            Vec3::new(-5.0, 0.5, 0.0),
            with(Behavior::Patrol {
                points: vec![Vec3::new(-5.0, 0.5, 4.0)],
                speed: 2.0,
            }),
        );
        b.add("crate", Vec3::ONE, Vec3::new(0.0, 4.0, 0.0), |n| {
            n.body = Some(Body {
                kind: BodyKind::Dynamic,
                ..Body::default()
            });
        });
        let light = b.0.scene(b.1).unwrap().next_id();
        let mut lamp = Node::new(light, "lamp", NodeKind::Light(Light::point()));
        lamp.behaviors.push(Behavior::Follow {
            target: "crate".into(),
            offset: Vec3::Y,
        });
        b.0.apply(Command::PutNode {
            scene: b.1,
            node: Box::new(lamp),
        })
        .unwrap();
        let mut game = b.game();
        playtest(&mut game, &[(vec![], 2.0)]);
        assert!((position(&game, "lift").y - 3.1).abs() < 0.05);
        assert!((position(&game, "guard").z - 4.0).abs() < 0.1);
        assert!((position(&game, "crate").y - 0.5).abs() < 0.05);
        assert!((position(&game, "lamp").y - 1.5).abs() < 0.2);
    }

    #[test]
    fn a_lift_carries_the_player_up() {
        let mut b = Builder::new();
        b.add(
            "lift",
            Vec3::new(3.0, 0.2, 3.0),
            Vec3::ZERO,
            with(Behavior::Move {
                offset: Vec3::Y * 4.0,
                period: 8.0,
            }),
        );
        b.add("hero", Vec3::ONE, Vec3::Y * 0.6, player);
        let mut game = b.game();
        playtest(&mut game, &[(vec![], 4.0)]);
        assert!(position(&game, "hero").y > 4.0, "{}", game.summary());
        assert_eq!(game.status().deaths, 0);
    }

    #[test]
    fn animated_nodes_follow_their_keys_from_the_first_tick() {
        let mut b = Builder::new();
        let key = |time, y| Keyframe {
            time,
            position: Some(Vec3::new(0.0, y, 0.0)),
            ..Keyframe::default()
        };
        b.add(
            "lift",
            Vec3::new(3.0, 0.2, 3.0),
            Vec3::ZERO,
            with(Behavior::Animate(Animation {
                keys: vec![key(0.0, 1.0), key(2.0, 5.0)],
                playback: Playback::Once,
                linear: true,
            })),
        );
        b.add("hero", Vec3::ONE, Vec3::Y * 1.7, player);
        let mut game = b.game();
        // The lift starts at its first key, under the hero.
        assert_eq!(position(&game, "lift").y, 1.0);
        playtest(&mut game, &[(vec![], 4.0)]);
        assert!((position(&game, "lift").y - 5.0).abs() < 0.01);
        assert!(position(&game, "hero").y > 5.0, "{}", game.summary());
        assert_eq!(game.status().deaths, 0);
    }

    #[test]
    fn scripts_from_project_files_run() {
        let mut b = Builder::new();
        b.0.apply(Command::PutSource {
            path: "Source/Scripts/rise.lua".into(),
            text: "function update(self, dt) self.y = self.y + 2 * dt end".into(),
        })
        .unwrap();
        b.add(
            "ball",
            Vec3::ONE,
            Vec3::ZERO,
            with(Behavior::Script {
                source: "@Source/Scripts/rise.lua".into(),
            }),
        );
        let mut game = b.game();
        playtest(&mut game, &[(vec![], 1.0)]);
        assert!((position(&game, "ball").y - 2.0).abs() < 0.05);
        assert_eq!(game.events().count(), 0, "{:?}", game.events().next());
    }

    #[test]
    fn collisions_report_exact_interpenetration() {
        let mut b = Builder::new();
        b.add("a", Vec3::ONE, Vec3::ZERO, |_| {});
        b.add("b", Vec3::ONE, Vec3::X * 0.8, |_| {});
        b.add("c", Vec3::ONE, Vec3::X * 5.0, |_| {});
        let scene = b.0.scene(b.1).unwrap();
        let found = collisions(&b.0, scene, 0.01, &mut MeshCache::default());
        assert_eq!(found.len(), 1);
        assert!((found[0].2 - 0.2).abs() < 1e-3);
    }
}
