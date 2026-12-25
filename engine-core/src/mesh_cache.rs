//! Shared cache of tessellated assets, used by rendering, picking and physics.

use std::collections::HashMap;
use std::sync::Arc;

use crate::geometry::{Quality, TriMesh};
use crate::id::AssetId;
use crate::world::{Asset, World};

#[derive(Default)]
pub struct MeshCache {
    meshes: HashMap<(AssetId, u64, u8), Arc<TriMesh>>,
}

impl MeshCache {
    pub const DEFAULT_LOD: u8 = 2;

    /// Cache key for an asset at a level of detail.
    pub fn key(asset: &Asset, lod: u8) -> (AssetId, u64, u8) {
        let lod = if asset.geometry.is_adaptive() {
            lod.min(3)
        } else {
            0
        };
        (asset.id, asset.revision(), lod)
    }

    pub fn get(&mut self, asset: &Asset, lod: u8) -> Arc<TriMesh> {
        let key = Self::key(asset, lod);
        self.meshes
            .entry(key)
            .or_insert_with(|| {
                // Fall back to coarser detail if modifiers explode at this level.
                let mesh = (0..=key.2)
                    .rev()
                    .find_map(|level| {
                        let quality = if asset.geometry.is_adaptive() {
                            Quality::from_lod(level)
                        } else {
                            Quality::MEDIUM
                        };
                        asset.build(quality).ok()
                    })
                    .unwrap_or_default();
                Arc::new(mesh.to_trimesh(asset.smooth_angle))
            })
            .clone()
    }

    /// Drops entries for assets that changed or disappeared.
    pub fn prune(&mut self, world: &World) {
        self.meshes.retain(|(id, revision, _), _| {
            world.asset(*id).is_some_and(|a| a.revision() == *revision)
        });
    }

    pub fn len(&self) -> usize {
        self.meshes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.meshes.is_empty()
    }
}
