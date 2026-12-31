//! Joints between bodies, from the scene's `joint` behaviors.

use glam::{Quat, Vec3};
use rapier3d::math::Pose;
use rapier3d::prelude::{
    FixedJointBuilder, GenericJoint, JointAxis, PrismaticJointBuilder, RevoluteJointBuilder,
    RopeJointBuilder, SphericalJointBuilder, SpringJointBuilder,
};
use ultimate_engine_core::{Joint, JointKind};

/// Body poses at the start: `other` is the far end (`None` for the world) and
/// `this` the node that declared the joint.
pub struct Ends {
    pub other: Pose,
    pub this: Pose,
    /// Where the other end's node is, if the joint names one.
    pub other_origin: Option<Vec3>,
}

/// The constraint with `other` as its first body and `this` as its second.
pub fn build(joint: &Joint, ends: &Ends) -> GenericJoint {
    let this_rotation = ends.this.rotation;
    let hold = ends.this.translation + this_rotation * joint.anchor;
    let axis = (this_rotation * joint.axis).normalize_or(Vec3::Y);
    // The joint frame's X axis is the hinge or slider direction.
    let frame = Pose::from_parts(hold, Quat::from_rotation_arc(Vec3::X, axis));
    let frame1 = ends.other.inverse() * frame;
    let frame2 = ends.this.inverse() * frame;
    let mut data: GenericJoint = match joint.joint {
        JointKind::Fixed => FixedJointBuilder::new().build().into(),
        JointKind::Hinge => RevoluteJointBuilder::new(Vec3::X).build().into(),
        JointKind::Slider => PrismaticJointBuilder::new(Vec3::X).build().into(),
        JointKind::Ball => SphericalJointBuilder::new().build().into(),
        // Ropes and springs run between the node's centre and the far point.
        JointKind::Rope | JointKind::Spring => {
            let far = ends.other_origin.unwrap_or(hold);
            let near = ends.this.translation;
            let length = if joint.length > 0.0 {
                joint.length
            } else {
                far.distance(near).max(0.01)
            };
            let mut data: GenericJoint = if joint.joint == JointKind::Rope {
                RopeJointBuilder::new(length).build().into()
            } else {
                SpringJointBuilder::new(length, joint.stiffness, joint.damping)
                    .build()
                    .into()
            };
            data.set_local_anchor1(ends.other.inverse() * far);
            data.set_local_anchor2(Vec3::ZERO);
            data.set_contacts_enabled(true);
            return data;
        }
    };
    data.set_local_frame1(frame1);
    data.set_local_frame2(frame2);
    data.set_contacts_enabled(false);
    let (moving, unit) = match joint.joint {
        JointKind::Hinge => (Some(JointAxis::AngX), 1f32.to_radians()),
        JointKind::Slider => (Some(JointAxis::LinX), 1.0),
        _ => (None, 1.0),
    };
    if let Some(moving) = moving {
        if let Some([low, high]) = joint.limits {
            data.set_limits(moving, [low * unit, high * unit]);
        }
        if joint.motor != 0.0 {
            data.set_motor_velocity(moving, joint.motor * unit, 1.0e3);
        }
    }
    data
}
