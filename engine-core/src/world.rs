//! The project: shared assets, materials and the scenes that use them.

use std::sync::atomic::{AtomicU64, Ordering};

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::geometry::{self, Geometry, Modifier, PolyMesh, Quality};
use crate::id::{AssetId, MaterialId, SceneId};
use crate::material::Material;
use crate::scene::Scene;

pub const DEFAULT_SMOOTH_ANGLE: f32 = 35.0;

/// A reusable model: parametric geometry plus its modifier stack.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Asset {
    pub id: AssetId,
    pub name: String,
    pub geometry: Geometry,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modifiers: Vec<Modifier>,
    /// Edges flatter than this many degrees are shaded smoothly.
    #[serde(default = "default_smooth_angle")]
    pub smooth_angle: f32,
    /// Changes whenever the asset does, so derived data can be cached.
    #[serde(skip)]
    pub(crate) revision: u64,
}

fn default_smooth_angle() -> f32 {
    DEFAULT_SMOOTH_ANGLE
}

/// Process-wide so revisions never repeat, even across undo or reloads.
pub(crate) fn next_revision() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl Asset {
    pub fn new(name: impl Into<String>, geometry: Geometry) -> Self {
        Self {
            id: AssetId::new(),
            name: name.into(),
            geometry,
            modifiers: Vec::new(),
            smooth_angle: DEFAULT_SMOOTH_ANGLE,
            revision: next_revision(),
        }
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn build(&self, quality: Quality) -> Result<PolyMesh, String> {
        geometry::build(&self.geometry, &self.modifiers, quality)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.name.trim().is_empty() {
            return Err("assets need a name".into());
        }
        self.geometry.validate()?;
        if self.modifiers.len() > 32 {
            return Err("too many modifiers".into());
        }
        for m in &self.modifiers {
            m.validate()?;
        }
        if !(0.0..=180.0).contains(&self.smooth_angle) {
            return Err("smooth angle must be between 0 and 180".into());
        }
        // The draft build is cheap and proves the modifier stack is bounded.
        self.build(Quality::DRAFT).map(drop)
    }
}

/// The whole project.
#[derive(Clone, Debug)]
pub struct World {
    pub name: String,
    pub(crate) default_scene: Option<SceneId>,
    pub(crate) assets: IndexMap<AssetId, Asset>,
    pub(crate) materials: IndexMap<MaterialId, Material>,
    pub(crate) scenes: IndexMap<SceneId, Scene>,
    /// Code that belongs to the project, keyed by path below `Source/`.
    pub(crate) sources: IndexMap<String, String>,
    pub(crate) id_block: Option<(u64, u64)>,
}

impl World {
    /// An empty project without scenes.
    pub fn empty(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            default_scene: None,
            assets: IndexMap::new(),
            materials: IndexMap::new(),
            scenes: IndexMap::new(),
            sources: IndexMap::new(),
            id_block: None,
        }
    }

    /// New nodes get ids from `start..start + len` in every scene. Used by
    /// team members so their new objects never share an id.
    pub fn set_id_block(&mut self, start: u64, len: u64) {
        let end = start.saturating_add(len);
        self.id_block = Some((start, end));
        for scene in self.scenes.values_mut() {
            scene.reserve(start, end);
        }
    }

    /// Keeps handing out ids from the same block as `other`.
    pub fn clone_id_block(&mut self, other: &World) {
        if let Some((start, end)) = other.id_block {
            self.set_id_block(start, end - start);
        }
    }

    /// A new project with one empty scene called `main`.
    pub fn new(name: impl Into<String>) -> Self {
        let mut world = Self::empty(name);
        let scene = Scene::new("main");
        world.default_scene = Some(scene.id);
        world.scenes.insert(scene.id, scene);
        world
    }

    pub fn default_scene(&self) -> Option<SceneId> {
        self.default_scene
            .filter(|id| self.scenes.contains_key(id))
            .or_else(|| self.scenes.keys().next().copied())
    }

    pub fn asset(&self, id: AssetId) -> Option<&Asset> {
        self.assets.get(&id)
    }

    pub fn assets(&self) -> impl Iterator<Item = &Asset> {
        self.assets.values()
    }

    /// Replaces a shape without recording how to undo it, for simulations
    /// that reshape their own copy of the project every step.
    pub fn set_geometry(&mut self, id: AssetId, geometry: Geometry) {
        if let Some(asset) = self.assets.get_mut(&id) {
            asset.geometry = geometry;
            asset.revision = next_revision();
        }
    }

    /// An existing asset with the same shape, so identical models are shared.
    pub fn find_shape(
        &self,
        geometry: &Geometry,
        modifiers: &[Modifier],
        smooth_angle: f32,
    ) -> Option<&Asset> {
        self.assets.values().find(|a| {
            a.smooth_angle == smooth_angle && a.geometry == *geometry && a.modifiers == modifiers
        })
    }

    pub fn material(&self, id: MaterialId) -> Option<&Material> {
        self.materials.get(&id)
    }

    pub fn materials(&self) -> impl Iterator<Item = &Material> {
        self.materials.values()
    }

    pub fn material_named(&self, name: &str) -> Option<&Material> {
        self.materials.values().find(|m| m.name == name)
    }

    pub fn scene(&self, id: SceneId) -> Option<&Scene> {
        self.scenes.get(&id)
    }

    /// Direct access that bypasses undo history; meant for simulation.
    pub fn scene_mut(&mut self, id: SceneId) -> Option<&mut Scene> {
        self.scenes.get_mut(&id)
    }

    pub fn scenes(&self) -> impl Iterator<Item = &Scene> {
        self.scenes.values()
    }

    pub fn scene_named(&self, name: &str) -> Option<&Scene> {
        self.scenes.values().find(|s| s.name == name)
    }

    /// A code file such as `Source/Scripts/enemy.lua`.
    pub fn source(&self, path: &str) -> Option<&str> {
        self.sources.get(path).map(String::as_str)
    }

    pub fn sources(&self) -> impl Iterator<Item = (&str, &str)> {
        self.sources.iter().map(|(p, t)| (p.as_str(), t.as_str()))
    }

    /// How many nodes across all scenes use an asset.
    pub fn asset_users(&self, id: AssetId) -> usize {
        self.scenes
            .values()
            .flat_map(Scene::nodes)
            .filter(|n| n.asset() == Some(id))
            .count()
    }

    pub fn material_users(&self, id: MaterialId) -> usize {
        self.scenes
            .values()
            .flat_map(Scene::nodes)
            .filter(|n| n.material == Some(id))
            .count()
    }
}
