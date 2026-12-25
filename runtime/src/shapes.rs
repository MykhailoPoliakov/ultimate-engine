//! Collision shapes derived from authoring geometry.

use glam::{Mat4, Quat, Vec3};
use rapier3d::math::Pose;
use rapier3d::parry::query;
use rapier3d::prelude::{ColliderBuilder, SharedShape};
use ultimate_engine_core::{
    Asset, BodyKind, Geometry, MeshCache, NodeId, Scene, World, query as spatial,
};

const MIN_HALF: f32 = 0.005;

/// A shape in a node's frame: `offset` places it, scale is already baked in.
pub struct Shape {
    pub shape: SharedShape,
    pub offset: Vec3,
}

fn points(asset: &Asset, scale: Vec3, cache: &mut MeshCache) -> (Vec<Vec3>, Vec<[u32; 3]>) {
    let mesh = cache.get(asset, 1);
    let points = mesh.positions.iter().map(|&p| p * scale).collect();
    let triangles = mesh.indices.as_chunks::<3>().0.to_vec();
    (points, triangles)
}

/// The simplest accurate shape. `movable` shapes must be convex.
pub fn shape_of(asset: &Asset, scale: Vec3, movable: bool, cache: &mut MeshCache) -> Shape {
    let s = scale.abs().max(Vec3::splat(1e-4));
    let uniform_xz = (s.x - s.z).abs() < 1e-3 * s.x;
    let uniform = uniform_xz && (s.x - s.y).abs() < 1e-3 * s.x;
    let at_origin = |shape| Shape {
        shape,
        offset: Vec3::ZERO,
    };
    let half = |v: f32| v.max(MIN_HALF);
    if asset.modifiers.is_empty() {
        match &asset.geometry {
            Geometry::Box { size, .. } => {
                let h = *size * s * 0.5;
                return at_origin(SharedShape::cuboid(half(h.x), half(h.y), half(h.z)));
            }
            Geometry::Sphere { radius } if uniform => {
                return at_origin(SharedShape::ball(half(radius * s.x)));
            }
            Geometry::Capsule { radius, height } if uniform_xz => {
                let r = radius * s.x;
                let h = (height * s.y * 0.5 - r).max(0.0);
                return at_origin(SharedShape::capsule_y(h, half(r)));
            }
            Geometry::Cylinder {
                radius,
                top_radius,
                height,
            } if uniform_xz => {
                if radius == top_radius {
                    return at_origin(SharedShape::cylinder(
                        half(height * s.y * 0.5),
                        half(radius * s.x),
                    ));
                }
                if *top_radius == 0.0 {
                    return at_origin(SharedShape::cone(
                        half(height * s.y * 0.5),
                        half(radius * s.x),
                    ));
                }
            }
            // Zero thickness surfaces get a slab just below them.
            Geometry::Plane { size, .. } => {
                let h = *size * glam::Vec2::new(s.x, s.z) * 0.5;
                return Shape {
                    shape: SharedShape::cuboid(half(h.x), 0.1, half(h.y)),
                    offset: Vec3::new(0.0, -0.1, 0.0),
                };
            }
            _ => {}
        }
    }
    let (points, triangles) = points(asset, scale, cache);
    let bounds = ultimate_engine_core::Aabb::from_points(points.iter().copied());
    let fallback = || {
        let h = bounds.size() * 0.5;
        Shape {
            shape: SharedShape::cuboid(half(h.x), half(h.y), half(h.z)),
            offset: if bounds.is_empty() {
                Vec3::ZERO
            } else {
                bounds.center()
            },
        }
    };
    if !movable
        && !triangles.is_empty()
        && let Ok(mesh) = SharedShape::trimesh(points.clone(), triangles)
    {
        return at_origin(mesh);
    }
    SharedShape::convex_hull(&points).map_or_else(fallback, at_origin)
}

pub fn collider(shape: Shape, position: Vec3, rotation: Quat) -> ColliderBuilder {
    let pose = Pose::from_parts(position + rotation * shape.offset, rotation);
    ColliderBuilder::new(shape.shape).position(pose)
}

/// Scale, rotation and translation of a node in world space.
pub fn world_parts(scene: &Scene, id: NodeId) -> (Vec3, Quat, Vec3) {
    let matrix: Mat4 = scene.world_matrix(id);
    if matrix.determinant().abs() < 1e-12 {
        return (Vec3::splat(1e-4), Quat::IDENTITY, matrix.w_axis.truncate());
    }
    matrix.to_scale_rotation_translation()
}

/// Exact interpenetration between solid meshes, deeper than `tolerance` metres.
/// Concave shapes are approximated by their convex hull.
pub fn collisions(
    world: &World,
    scene: &Scene,
    tolerance: f32,
    cache: &mut MeshCache,
) -> Vec<(NodeId, NodeId, f32)> {
    let solid = |id: NodeId| {
        !scene
            .ancestors(id)
            .any(|n| n.body.is_some_and(|b| b.kind == BodyKind::None || b.sensor))
    };
    let mut found = Vec::new();
    // Bounding boxes first, then the exact shapes.
    for pair in spatial::overlaps(world, scene, tolerance, cache) {
        if !solid(pair.a) || !solid(pair.b) {
            continue;
        }
        let mut shape = |id: NodeId| {
            let node = scene.get(id)?;
            let asset = world.asset(node.asset()?)?;
            let (scale, rotation, position) = world_parts(scene, id);
            let shape = shape_of(asset, scale, true, cache);
            let pose = Pose::from_parts(position + rotation * shape.offset, rotation);
            Some((pose, shape.shape))
        };
        let (Some((pose_a, a)), Some((pose_b, b))) = (shape(pair.a), shape(pair.b)) else {
            continue;
        };
        let depth = match query::contact(&pose_a, &*a, &pose_b, &*b, 0.0) {
            Ok(Some(contact)) => -contact.dist,
            Ok(None) => continue,
            Err(_) => pair.depth,
        };
        if depth > tolerance {
            found.push((pair.a, pair.b, depth));
        }
    }
    found.sort_by(|a, b| b.2.total_cmp(&a.2));
    found
}
