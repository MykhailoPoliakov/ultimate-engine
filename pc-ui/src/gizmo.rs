//! Move, rotate and scale handles drawn over the viewport. Handles keep a
//! constant size on screen and are picked in pixels.

use std::f32::consts::TAU;

use glam::{Vec2, Vec3};
use ultimate_engine_core::Ray;
use ultimate_engine_render::{OverlayVertex, View};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tool {
    #[default]
    Select,
    Move,
    Rotate,
    Scale,
}

const AXES: [Vec3; 3] = [Vec3::X, Vec3::Y, Vec3::Z];
const COLORS: [[f32; 4]; 3] = [
    [0.85, 0.1, 0.1, 1.0],
    [0.2, 0.7, 0.1, 1.0],
    [0.1, 0.25, 0.9, 1.0],
];
const HOVER: [f32; 4] = [1.0, 0.75, 0.05, 1.0];
const PICK_PIXELS: f32 = 9.0;

/// Handle length that looks about the same size from any distance.
pub fn size_at(view: &View, origin: Vec3) -> f32 {
    let distance = view.eye.distance(origin);
    distance * (view.fov.to_radians() * 0.5).tan() * 0.22
}

/// Position in pixels of a world point, from the viewport's top left.
pub fn to_screen(view: &View, viewport: Vec2, point: Vec3) -> Option<Vec2> {
    let ndc = view.project(point, viewport.x / viewport.y)?;
    Some(Vec2::new(ndc.x + 1.0, 1.0 - ndc.y) * 0.5 * viewport)
}

fn ring(origin: Vec3, axis: Vec3, radius: f32) -> impl Iterator<Item = Vec3> {
    let u = axis.any_orthonormal_vector();
    let v = axis.cross(u);
    (0..=48).map(move |i| {
        let a = TAU * i as f32 / 48.0;
        origin + (u * a.cos() + v * a.sin()) * radius
    })
}

fn segment_distance(p: Vec2, a: Vec2, b: Vec2) -> f32 {
    let ab = b - a;
    let t = ((p - a).dot(ab) / ab.length_squared().max(1e-6)).clamp(0.0, 1.0);
    p.distance(a + ab * t)
}

/// The axis under the pointer.
pub fn pick(tool: Tool, origin: Vec3, view: &View, viewport: Vec2, pointer: Vec2) -> Option<usize> {
    if tool == Tool::Select {
        return None;
    }
    let size = size_at(view, origin);
    (0..3)
        .filter_map(|i| {
            let points: Vec<Vec3> = if tool == Tool::Rotate {
                ring(origin, AXES[i], size * 0.85).collect()
            } else {
                vec![
                    origin + AXES[i] * size * 0.15,
                    origin + AXES[i] * size * 1.1,
                ]
            };
            let screen: Vec<Vec2> = points
                .iter()
                .filter_map(|&p| to_screen(view, viewport, p))
                .collect();
            let distance = screen
                .windows(2)
                .map(|w| segment_distance(pointer, w[0], w[1]))
                .fold(f32::MAX, f32::min);
            (distance <= PICK_PIXELS).then_some((i, distance))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(i, _)| i)
}

fn push(out: &mut Vec<OverlayVertex>, color: [f32; 4], points: [Vec3; 3]) {
    out.extend(points.map(|p| OverlayVertex {
        position: p.to_array(),
        color,
    }));
}

/// A thick segment that always faces the camera.
fn band(out: &mut Vec<OverlayVertex>, view: &View, a: Vec3, b: Vec3, width: f32, color: [f32; 4]) {
    let side = (b - a).cross(view.eye - a).normalize_or_zero() * width * 0.5;
    push(out, color, [a - side, b - side, b + side]);
    push(out, color, [a - side, b + side, a + side]);
}

fn cone(out: &mut Vec<OverlayVertex>, base: Vec3, tip: Vec3, radius: f32, color: [f32; 4]) {
    let axis = (tip - base).normalize_or_zero();
    let points: Vec<Vec3> = ring(base, axis, radius).step_by(4).collect();
    for w in points.windows(2) {
        push(out, color, [w[0], w[1], tip]);
        push(out, color, [w[1], w[0], base]);
    }
}

fn cube(out: &mut Vec<OverlayVertex>, center: Vec3, half: f32, color: [f32; 4]) {
    let c = |x: f32, y: f32, z: f32| center + Vec3::new(x, y, z) * half;
    for axis in 0..3 {
        for side in [-1.0f32, 1.0] {
            let corner = |a: f32, b: f32| {
                let mut p = [0.0; 3];
                p[axis] = side;
                p[(axis + 1) % 3] = a;
                p[(axis + 2) % 3] = b;
                c(p[0], p[1], p[2])
            };
            let quad = [
                corner(-1.0, -1.0),
                corner(1.0, -1.0),
                corner(1.0, 1.0),
                corner(-1.0, 1.0),
            ];
            push(out, color, [quad[0], quad[1], quad[2]]);
            push(out, color, [quad[0], quad[2], quad[3]]);
        }
    }
}

/// Triangles for the handles of `tool` at `origin`.
pub fn draw(
    tool: Tool,
    origin: Vec3,
    view: &View,
    highlighted: Option<usize>,
) -> Vec<OverlayVertex> {
    let mut out = Vec::new();
    if tool == Tool::Select {
        return out;
    }
    let size = size_at(view, origin);
    let width = size * 0.035;
    for i in 0..3 {
        let color = if highlighted == Some(i) {
            HOVER
        } else {
            COLORS[i]
        };
        match tool {
            Tool::Rotate => {
                let points: Vec<Vec3> = ring(origin, AXES[i], size * 0.85).collect();
                for w in points.windows(2) {
                    band(&mut out, view, w[0], w[1], width, color);
                }
            }
            Tool::Move => {
                let tip = origin + AXES[i] * size * 1.15;
                let base = origin + AXES[i] * size * 0.9;
                band(&mut out, view, origin, base, width, color);
                cone(&mut out, base, tip, size * 0.075, color);
            }
            Tool::Scale => {
                let end = origin + AXES[i] * size;
                band(&mut out, view, origin, end, width, color);
                cube(&mut out, end, size * 0.065, color);
            }
            Tool::Select => {}
        }
    }
    cube(&mut out, origin, size * 0.045, [0.9, 0.9, 0.9, 1.0]);
    out
}

/// How far along the axis line the point closest to the ray lies.
pub fn along_axis(origin: Vec3, axis: Vec3, ray: Ray) -> Option<f32> {
    let w = origin - ray.origin;
    let b = axis.dot(ray.direction);
    let denominator = 1.0 - b * b;
    // Looking straight down the axis gives no usable position.
    (denominator > 1e-3).then(|| (b * ray.direction.dot(w) - axis.dot(w)) / denominator)
}

/// Angle of the pointer around the handle on screen, counter clockwise when
/// seen along the axis pointing at the viewer.
pub fn angle_around(
    origin: Vec3,
    axis: Vec3,
    view: &View,
    viewport: Vec2,
    pointer: Vec2,
) -> Option<f32> {
    let center = to_screen(view, viewport, origin)?;
    let d = pointer - center;
    let sign = if axis.dot(view.eye - origin) >= 0.0 {
        1.0
    } else {
        -1.0
    };
    Some((-d.y).atan2(d.x) * sign)
}

pub fn axis(i: usize) -> Vec3 {
    AXES[i.min(2)]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view() -> View {
        View::look_at(Vec3::new(4.0, 3.0, 6.0), Vec3::ZERO, 45.0)
    }

    #[test]
    fn handles_are_picked_where_they_are_drawn() {
        let viewport = Vec2::new(800.0, 600.0);
        let size = size_at(&view(), Vec3::ZERO);
        for (i, direction) in AXES.iter().enumerate() {
            let pointer = to_screen(&view(), viewport, *direction * size * 0.8).unwrap();
            assert_eq!(
                pick(Tool::Move, Vec3::ZERO, &view(), viewport, pointer),
                Some(i)
            );
            assert_eq!(
                pick(Tool::Select, Vec3::ZERO, &view(), viewport, pointer),
                None
            );
        }
        let away = Vec2::new(5.0, 5.0);
        assert_eq!(pick(Tool::Move, Vec3::ZERO, &view(), viewport, away), None);
    }

    #[test]
    fn dragging_along_an_axis_follows_the_pointer() {
        let v = view();
        let target = Vec3::X * 2.5;
        let ray = Ray::new(v.eye, target - v.eye);
        let t = along_axis(Vec3::ZERO, Vec3::X, ray).unwrap();
        assert!((t - 2.5).abs() < 1e-4);
        assert_eq!(
            along_axis(Vec3::ZERO, Vec3::Z, Ray::new(Vec3::Z * 9.0, -Vec3::Z)),
            None
        );
    }

    #[test]
    fn rotation_turns_the_same_way_as_the_pointer() {
        let v = View::look_at(Vec3::Z * 10.0, Vec3::ZERO, 45.0);
        let viewport = Vec2::new(100.0, 100.0);
        let right = angle_around(Vec3::ZERO, Vec3::Z, &v, viewport, Vec2::new(90.0, 50.0));
        let up = angle_around(Vec3::ZERO, Vec3::Z, &v, viewport, Vec2::new(50.0, 10.0));
        assert!((up.unwrap() - right.unwrap() - TAU / 4.0).abs() < 1e-4);
    }
}
