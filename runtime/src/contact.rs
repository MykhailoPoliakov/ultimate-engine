//! Pushing loose particles (liquid, sparks) out of the rigid world.

use glam::Vec3;
use rapier3d::math::Pose;
use rapier3d::prelude::{PhysicsWorld, RigidBodyHandle, SharedShape};
use ultimate_engine_core::Aabb;

struct Obstacle {
    bounds: Aabb,
    pose: Pose,
    shape: SharedShape,
    body: Option<RigidBodyHandle>,
    owner: u128,
}

/// Solid rigid colliders as they are now. Owns its copies (shapes are shared),
/// so particles can move while the rigid world steps.
pub struct Obstacles {
    list: Vec<Obstacle>,
}

pub struct Hit {
    /// Where the particle should be instead.
    pub point: Vec3,
    pub normal: Vec3,
    pub body: Option<RigidBodyHandle>,
}

impl Obstacles {
    pub fn new(physics: &PhysicsWorld, margin: f32) -> Self {
        let list = physics
            .colliders
            .iter()
            .filter(|(_, c)| {
                !c.is_sensor()
                    && c.shape().as_composite_shape().is_none_or(|_| {
                        // Soft bodies collide through meshes that move with them.
                        c.parent()
                            .and_then(|b| physics.bodies.get(b))
                            .is_none_or(|b| !b.is_soft_frame())
                    })
            })
            .map(|(_, c)| {
                let aabb = c.compute_aabb();
                Obstacle {
                    bounds: Aabb::new(aabb.mins - Vec3::splat(margin), aabb.maxs + margin),
                    pose: *c.position(),
                    shape: c.shared_shape().clone(),
                    body: c.parent(),
                    owner: c.user_data,
                }
            })
            .collect();
        Self { list }
    }

    /// The deepest correction needed to keep a ball of `radius` at `p` clear,
    /// ignoring colliders belonging to `skip`.
    pub fn push_out(&self, p: Vec3, radius: f32, skip: u128) -> Option<Hit> {
        let mut found: Option<(f32, Hit)> = None;
        for o in &self.list {
            let b = o.bounds;
            if o.owner == skip || p.cmplt(b.min).any() || p.cmpgt(b.max).any() {
                continue;
            }
            let local = o.pose.inverse_transform_point(p);
            let projection = o.shape.project_local_point(local, false);
            let surface = o.pose.transform_point(projection.point);
            let away = if projection.is_inside {
                surface - p
            } else {
                p - surface
            };
            let distance = away.length();
            let depth = if projection.is_inside {
                distance + radius
            } else {
                radius - distance
            };
            if depth <= 0.0 || found.as_ref().is_some_and(|(d, _)| *d >= depth) {
                continue;
            }
            let normal = away.try_normalize().unwrap_or(Vec3::Y);
            found = Some((
                depth,
                Hit {
                    point: surface + normal * radius,
                    normal,
                    body: o.body,
                },
            ));
        }
        found.map(|(_, hit)| hit)
    }
}
