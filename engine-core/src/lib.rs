//! The foundation of Ultimate Engine.
//!
//! A [`World`] is the whole project: shared geometry [`Asset`]s, [`Material`]s and
//! [`Scene`]s that place them. All authoring changes go through [`Command`]s so
//! they can be undone, batched, scripted and, later, synchronised between users.
//!
//! This crate has no dependency on rendering, UI, physics or AI.
//!
//! Conventions: right handed, +Y up, -Z forward, metres, Euler XYZ rotations in
//! degrees, clip-space depth 0..1.

pub mod animation;
pub mod command;
pub mod geometry;
pub mod id;
pub mod interchange;
pub mod material;
pub mod math;
pub mod mesh_cache;
pub mod project;
pub mod query;
pub mod scene;
pub mod storage;
pub mod world;

pub use command::{Command, EditError, History};
pub use geometry::{Geometry, Modifier, PolyMesh, Quality, TriMesh};
pub use id::{AssetId, MaterialId, NodeId, SceneId};
pub use material::Material;
pub use math::{Aabb, Ray, Transform};
pub use mesh_cache::MeshCache;
pub use project::{Project, ProjectError};
pub use scene::{
    Behavior, Body, BodyKind, Camera, Emitter, Environment, Joint, JointKind, Light, LightKind,
    Node, NodeKind, Pin, Scene,
};
pub use storage::{Files, Format};
pub use world::{Asset, World};

pub use glam;
