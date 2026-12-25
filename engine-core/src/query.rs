//! Spatial questions about a scene, answered from geometry rather than pixels.

use crate::id::NodeId;
use crate::math::{Aabb, Ray, Vec3};
use crate::mesh_cache::MeshCache;
use crate::scene::{Node, Scene};
use crate::world::World;

/// World space bounds of the node's own mesh, empty for other nodes.
pub fn own_bounds(world: &World, scene: &Scene, node: &Node, cache: &mut MeshCache) -> Aabb {
    node.asset()
        .and_then(|a| world.asset(a))
        .map_or(Aabb::EMPTY, |asset| {
            let mesh = cache.get(asset, MeshCache::DEFAULT_LOD);
            let matrix = scene.world_matrix(node.id);
            Aabb::from_points(mesh.positions.iter().map(|&p| matrix.transform_point3(p)))
        })
}

/// Bounds of a node and everything below it. Lights, cameras and empty groups
/// contribute their position so they can still be framed.
pub fn node_bounds(world: &World, scene: &Scene, id: NodeId, cache: &mut MeshCache) -> Aabb {
    let mut bounds = Aabb::EMPTY;
    for id in scene.subtree(id) {
        if let Some(node) = scene.get(id) {
            bounds = bounds.union(own_bounds(world, scene, node, cache));
        }
    }
    if bounds.is_empty() && scene.get(id).is_some() {
        let p = scene.world_position(id);
        bounds = Aabb::new(p, p);
    }
    bounds
}

/// Bounds of all visible meshes.
pub fn scene_bounds(world: &World, scene: &Scene, cache: &mut MeshCache) -> Aabb {
    scene
        .nodes()
        .filter(|n| scene.is_visible(n.id))
        .fold(Aabb::EMPTY, |b, n| {
            b.union(own_bounds(world, scene, n, cache))
        })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hit {
    pub node: NodeId,
    pub distance: f32,
    pub point: Vec3,
}

/// The closest visible mesh hit by the ray.
pub fn raycast(world: &World, scene: &Scene, ray: Ray, cache: &mut MeshCache) -> Option<Hit> {
    let mut best: Option<Hit> = None;
    for node in scene.nodes().filter(|n| scene.is_visible(n.id)) {
        let Some(asset) = node.asset().and_then(|a| world.asset(a)) else {
            continue;
        };
        let mesh = cache.get(asset, MeshCache::DEFAULT_LOD);
        let matrix = scene.world_matrix(node.id);
        if matrix.determinant().abs() < 1e-12 {
            continue;
        }
        // Intersect in local space; distances stay comparable through `point`.
        let inverse = matrix.inverse();
        let local = Ray {
            origin: inverse.transform_point3(ray.origin),
            direction: inverse.transform_vector3(ray.direction),
        };
        if local.hit_aabb(&mesh.bounds()).is_none() {
            continue;
        }
        for [a, b, c] in mesh.triangles() {
            if let Some(t) = local.hit_triangle(a, b, c)
                && best.is_none_or(|h| t < h.distance)
            {
                best = Some(Hit {
                    node: node.id,
                    distance: t,
                    point: ray.at(t),
                });
            }
        }
    }
    best
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Overlap {
    pub a: NodeId,
    pub b: NodeId,
    /// Penetration depth of the bounding boxes in metres.
    pub depth: f32,
}

/// Pairs of meshes whose bounding boxes interpenetrate by more than `tolerance`.
pub fn overlaps(
    world: &World,
    scene: &Scene,
    tolerance: f32,
    cache: &mut MeshCache,
) -> Vec<Overlap> {
    let boxes: Vec<(NodeId, Aabb)> = scene
        .nodes()
        .filter(|n| n.asset().is_some() && scene.is_visible(n.id))
        .map(|n| (n.id, own_bounds(world, scene, n, cache)))
        .collect();
    let related = |a: NodeId, b: NodeId| {
        scene.ancestors(a).any(|n| n.id == b) || scene.ancestors(b).any(|n| n.id == a)
    };
    let mut found = Vec::new();
    for (i, (a, box_a)) in boxes.iter().enumerate() {
        for (b, box_b) in &boxes[i + 1..] {
            if let Some(depth) = box_a.overlap(box_b)
                && depth > tolerance
                && !related(*a, *b)
            {
                found.push(Overlap {
                    a: *a,
                    b: *b,
                    depth,
                });
            }
        }
    }
    found.sort_by(|x, y| y.depth.total_cmp(&x.depth));
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::Command;
    use crate::geometry::Geometry;
    use crate::math::Transform;
    use crate::scene::NodeKind;
    use crate::world::Asset;

    fn two_cubes(gap: f32) -> World {
        let mut world = World::new("q");
        let scene = world.default_scene().unwrap();
        let asset = Asset::new(
            "cube",
            Geometry::Box {
                size: Vec3::ONE,
                bevel: 0.0,
            },
        );
        let kind = NodeKind::Mesh { asset: asset.id };
        world
            .apply(Command::PutAsset {
                asset: Box::new(asset),
            })
            .unwrap();
        for (i, x) in [0.0, gap].into_iter().enumerate() {
            let id = NodeId(i as u64 + 1);
            let mut node = Node::new(id, format!("c{i}"), kind.clone());
            node.transform = Transform::from_position(Vec3::X * x);
            world
                .apply(Command::PutNode {
                    scene,
                    node: Box::new(node),
                })
                .unwrap();
        }
        world
    }

    #[test]
    fn raycast_returns_the_nearest_surface() {
        let world = two_cubes(3.0);
        let scene = world.scene(world.default_scene().unwrap()).unwrap();
        let ray = Ray::new(Vec3::new(10.0, 0.0, 0.0), Vec3::NEG_X);
        let hit = raycast(&world, scene, ray, &mut MeshCache::default()).unwrap();
        assert_eq!(hit.node, NodeId(2));
        assert!((hit.point.x - 3.5).abs() < 1e-4);
    }

    #[test]
    fn overlaps_ignore_touching_boxes() {
        let mut cache = MeshCache::default();
        for (gap, expected) in [(0.5, 1), (1.0, 0), (2.0, 0)] {
            let world = two_cubes(gap);
            let scene = world.scene(world.default_scene().unwrap()).unwrap();
            let found = overlaps(&world, scene, 1e-3, &mut cache);
            assert_eq!(found.len(), expected, "gap {gap}");
        }
    }
}
