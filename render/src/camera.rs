//! Viewpoints.

use std::f32::consts::FRAC_PI_2;

use glam::camera::rh;
use glam::{Mat4, Vec2, Vec3};
use ultimate_engine_core::{Aabb, NodeId, NodeKind, Ray, Scene};

/// A resolved camera ready for rendering and picking.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub eye: Vec3,
    pub target: Vec3,
    pub up: Vec3,
    /// Vertical field of view in degrees.
    pub fov: f32,
    pub near: f32,
    pub far: f32,
    /// Lens radius for depth of field; 0 for a pinhole.
    pub aperture: f32,
    /// Distance in focus; 0 focuses on the middle of the view.
    pub focus: f32,
}

impl View {
    pub fn look_at(eye: Vec3, target: Vec3, fov: f32) -> Self {
        let distance = eye.distance(target).max(0.01);
        let direction = (target - eye).normalize_or(Vec3::NEG_Z);
        let up = if direction.y.abs() > 0.999 {
            Vec3::NEG_Z
        } else {
            Vec3::Y
        };
        Self {
            eye,
            target,
            up,
            fov,
            near: (distance * 0.01).clamp(0.01, 1.0),
            far: (distance * 20.0).max(500.0),
            aperture: 0.0,
            focus: 0.0,
        }
    }

    /// The view through a camera node.
    pub fn from_node(scene: &Scene, id: NodeId) -> Option<Self> {
        let node = scene.get(id)?;
        let NodeKind::Camera(camera) = node.kind else {
            return None;
        };
        let matrix = scene.world_matrix(id);
        let eye = matrix.w_axis.truncate();
        let forward = matrix
            .transform_vector3(Vec3::NEG_Z)
            .normalize_or(Vec3::NEG_Z);
        let mut view = Self::look_at(eye, eye + forward * 10.0, camera.fov);
        view.up = matrix.transform_vector3(Vec3::Y).normalize_or(view.up);
        view.aperture = camera.aperture;
        view.focus = camera.focus;
        Some(view)
    }

    /// The first visible camera in the scene.
    pub fn scene_camera(scene: &Scene) -> Option<Self> {
        scene
            .nodes()
            .find(|n| matches!(n.kind, NodeKind::Camera(_)) && scene.is_visible(n.id))
            .and_then(|n| Self::from_node(scene, n.id))
    }

    pub fn view_projection(&self, aspect: f32) -> Mat4 {
        let view = rh::view::look_at_mat4(self.eye, self.target, self.up);
        let fov = self.fov.clamp(1.0, 170.0).to_radians();
        rh::proj::directx::perspective(fov, aspect.max(1e-3), self.near, self.far) * view
    }

    /// Ray through a point in normalised device coordinates (-1..1, +y up).
    pub fn ray(&self, ndc: Vec2, aspect: f32) -> Ray {
        let inverse = self.view_projection(aspect).inverse();
        let far = inverse.project_point3(ndc.extend(1.0));
        Ray::new(self.eye, far - self.eye)
    }

    /// Normalised device coordinates of a point in front of the camera.
    pub fn project(&self, point: Vec3, aspect: f32) -> Option<Vec2> {
        let clip = self.view_projection(aspect) * point.extend(1.0);
        (clip.w > 1e-5).then(|| clip.truncate().truncate() / clip.w)
    }
}

/// Camera orbiting a target point; angles are in radians.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OrbitCamera {
    pub yaw: f32,
    pub pitch: f32,
    pub distance: f32,
    pub target: Vec3,
    pub fov: f32,
}

impl Default for OrbitCamera {
    fn default() -> Self {
        Self {
            yaw: 0.7,
            pitch: 0.5,
            distance: 8.0,
            target: Vec3::new(0.0, 0.5, 0.0),
            fov: 45.0,
        }
    }
}

impl OrbitCamera {
    const MAX_PITCH: f32 = 1.55;

    pub fn orbit(&mut self, delta_yaw: f32, delta_pitch: f32) {
        self.yaw += delta_yaw;
        self.pitch = (self.pitch + delta_pitch).clamp(-Self::MAX_PITCH, Self::MAX_PITCH);
    }

    pub fn zoom(&mut self, factor: f32) {
        self.distance = (self.distance * factor).clamp(0.05, 2000.0);
    }

    /// Moves the target across the screen plane; inputs are fractions of the
    /// viewport height.
    pub fn pan(&mut self, right: f32, up: f32) {
        let forward = -self.offset().normalize_or(Vec3::Z);
        let x = forward.cross(Vec3::Y).normalize_or(Vec3::X);
        let y = x.cross(forward);
        let scale = 2.0 * self.distance * (self.fov.to_radians() * 0.5).tan();
        self.target += (x * right + y * up) * scale;
    }

    fn offset(&self) -> Vec3 {
        Vec3::new(
            self.yaw.sin() * self.pitch.cos(),
            self.pitch.sin(),
            self.yaw.cos() * self.pitch.cos(),
        ) * self.distance
    }

    pub fn view(&self) -> View {
        View::look_at(self.target + self.offset(), self.target, self.fov)
    }

    /// Centres the box and backs away until every corner fits.
    pub fn frame(&mut self, bounds: Aabb, aspect: f32) {
        if bounds.is_empty() {
            return;
        }
        self.target = bounds.center();
        let half = (self.fov.to_radians() * 0.5).min(FRAC_PI_2 - 0.01);
        let (tan_y, tan_x) = (half.tan(), half.tan() * aspect.max(1e-3));
        let forward = -self.offset().normalize_or(Vec3::Z);
        let right = forward.cross(Vec3::Y).normalize_or(Vec3::X);
        let up = right.cross(forward);
        let distance = bounds
            .corners()
            .into_iter()
            .map(|corner| {
                let p = corner - self.target;
                let across = (p.dot(right).abs() / tan_x).max(p.dot(up).abs() / tan_y);
                across - p.dot(forward)
            })
            .fold(0.0f32, f32::max);
        self.distance = (distance * 1.08).max(0.5);
    }

    /// Named viewpoints used by the editor and AI previews.
    pub fn preset(name: &str) -> Option<Self> {
        let (yaw, pitch): (f32, f32) = match name {
            "iso" => (45.0, 30.0),
            "persp" => (35.0, 22.0),
            "front" => (0.0, 0.0),
            "back" => (180.0, 0.0),
            "right" => (90.0, 0.0),
            "left" => (-90.0, 0.0),
            "top" => (0.0, 89.0),
            _ => return None,
        };
        Some(Self {
            yaw: yaw.to_radians(),
            pitch: pitch.to_radians(),
            ..Self::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framing_keeps_every_corner_on_screen() {
        let bounds = Aabb::new(Vec3::new(-4.0, 0.0, -1.0), Vec3::new(2.0, 3.0, 5.0));
        for name in ["iso", "front", "top", "left"] {
            let mut camera = OrbitCamera::preset(name).unwrap();
            for aspect in [0.5, 1.0, 1.8] {
                camera.frame(bounds, aspect);
                let view = camera.view();
                for corner in bounds.corners() {
                    let p = view.project(corner, aspect).unwrap();
                    assert!(p.abs().max_element() <= 1.0, "{name} {aspect} {p}");
                }
            }
        }
    }

    #[test]
    fn a_ray_through_a_projected_point_passes_through_it() {
        let view = OrbitCamera::default().view();
        let point = Vec3::new(1.0, 0.3, -2.0);
        let ndc = view.project(point, 1.6).unwrap();
        let ray = view.ray(ndc, 1.6);
        let closest = ray.at((point - ray.origin).dot(ray.direction));
        assert!(closest.distance(point) < 1e-3);
    }
}
