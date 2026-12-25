use glam::{Mat4, Vec3};

/// Camera orbiting a target point; angles are in radians.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OrbitCamera {
    pub yaw: f32,
    pub pitch: f32,
    pub distance: f32,
    pub target: Vec3,
}

impl OrbitCamera {
    const MAX_PITCH: f32 = 1.5;

    pub fn orbit(&mut self, delta_yaw: f32, delta_pitch: f32) {
        self.yaw += delta_yaw;
        self.pitch = (self.pitch + delta_pitch).clamp(-Self::MAX_PITCH, Self::MAX_PITCH);
    }

    pub fn zoom(&mut self, factor: f32) {
        self.distance = (self.distance * factor).clamp(0.5, 100.0);
    }

    pub fn view_projection(&self, aspect: f32) -> Mat4 {
        let offset = Vec3::new(
            self.yaw.sin() * self.pitch.cos(),
            self.pitch.sin(),
            self.yaw.cos() * self.pitch.cos(),
        ) * self.distance;
        let view = Mat4::look_at_rh(self.target + offset, self.target, Vec3::Y);
        Mat4::perspective_rh(45f32.to_radians(), aspect, 0.1, 1000.0) * view
    }
}

impl Default for OrbitCamera {
    fn default() -> Self {
        Self {
            yaw: 0.6,
            pitch: 0.4,
            distance: 3.5,
            target: Vec3::ZERO,
        }
    }
}
