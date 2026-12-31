//! Outlines of what physics sees: colliders, joints, soft body elements and
//! contacts.

use glam::Vec3;
use rapier3d::pipeline::{
    DebugColor, DebugRenderBackend, DebugRenderMode, DebugRenderObject, DebugRenderPipeline,
    DebugRenderStyle,
};
use rapier3d::prelude::PhysicsWorld;

const LIMIT: usize = 60_000;

/// A segment with a linear RGBA colour.
#[derive(Clone, Copy, Debug)]
pub struct DebugLine {
    pub a: Vec3,
    pub b: Vec3,
    pub color: [f32; 4],
}

struct Collect(Vec<DebugLine>);

impl DebugRenderBackend for Collect {
    fn draw_line(&mut self, object: DebugRenderObject, a: Vec3, b: Vec3, _: DebugColor) {
        if self.0.len() >= LIMIT {
            return;
        }
        let color = match object {
            DebugRenderObject::Collider(_, c) if c.is_sensor() => [0.9, 0.8, 0.05, 1.0],
            DebugRenderObject::Collider(_, c) if c.parent().is_none() => [0.2, 0.55, 0.3, 1.0],
            DebugRenderObject::Collider(..) => [0.95, 0.45, 0.08, 1.0],
            DebugRenderObject::ImpulseJoint(..) | DebugRenderObject::MultibodyJoint(..) => {
                [0.85, 0.1, 0.75, 1.0]
            }
            DebugRenderObject::ContactPair(..) => [1.0, 0.05, 0.05, 1.0],
            DebugRenderObject::SoftBody(..) => [0.05, 0.7, 0.9, 1.0],
            _ => return,
        };
        self.0.push(DebugLine { a, b, color });
    }
}

pub fn lines(physics: &PhysicsWorld) -> Vec<DebugLine> {
    let mode = DebugRenderMode::COLLIDER_SHAPES
        | DebugRenderMode::IMPULSE_JOINTS
        | DebugRenderMode::CONTACTS
        | DebugRenderMode::SOFT_BODIES;
    let style = DebugRenderStyle {
        contact_normal_length: 0.06,
        ..DebugRenderStyle::default()
    };
    let mut pipeline = DebugRenderPipeline::new(style, mode);
    let mut collect = Collect(Vec::new());
    physics.debug_render(&mut pipeline, &mut collect);
    collect.0
}
