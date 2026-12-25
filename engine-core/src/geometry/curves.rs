//! Shapes defined by curves: lathes, extrusions, tubes and Bézier patches.

use std::f32::consts::TAU;

use super::PolyMesh;
use super::primitives::revolve;
use crate::math::{Vec2, Vec3};

/// Signed area; positive when counter-clockwise.
pub fn signed_area(points: &[Vec2]) -> f32 {
    (0..points.len())
        .map(|i| points[i].perp_dot(points[(i + 1) % points.len()]))
        .sum::<f32>()
        * 0.5
}

/// Revolves a `(radius, height)` outline, in either direction.
pub fn lathe(profile: &[Vec2], segments: u32) -> PolyMesh {
    let mut profile = profile.to_vec();
    // Close against the axis to find which way the outline winds.
    let mut closed = profile.clone();
    if let (Some(first), Some(last)) = (profile.first(), profile.last()) {
        closed.push(Vec2::new(0.0, last.y));
        closed.push(Vec2::new(0.0, first.y));
    }
    if signed_area(&closed) < 0.0 {
        profile.reverse();
    }
    revolve(&profile, segments, false)
}

/// Pushes an `(x, z)` outline up into a prism centred on the origin.
pub fn extrude(outline: &[Vec2], height: f32) -> PolyMesh {
    let mut outline = outline.to_vec();
    // Seen from +Y the XZ plane is mirrored, so the top cap needs clockwise input.
    if signed_area(&outline) > 0.0 {
        outline.reverse();
    }
    let n = outline.len() as u32;
    let h = height * 0.5;
    let mut mesh = PolyMesh::default();
    for y in [-h, h] {
        for p in &outline {
            mesh.push_vertex(Vec3::new(p.x, y, p.y));
        }
    }
    mesh.faces.push((0..n).rev().collect());
    mesh.faces.push((n..2 * n).collect());
    for i in 0..n {
        let j = (i + 1) % n;
        mesh.faces.push(vec![i, j, j + n, i + n]);
    }
    mesh
}

fn catmull_rom(p: [Vec3; 4], t: f32) -> Vec3 {
    let [a, b, c, d] = p;
    0.5 * (2.0 * b
        + (c - a) * t
        + (2.0 * a - 5.0 * b + 4.0 * c - d) * t * t
        + (3.0 * b - a - 3.0 * c + d) * t * t * t)
}

/// Smooth curve through every control point.
pub fn sample_curve(points: &[Vec3], steps_per_span: u32) -> Vec<Vec3> {
    if points.len() < 3 {
        return points.to_vec();
    }
    let at = |i: isize| points[i.clamp(0, points.len() as isize - 1) as usize];
    let mut out = Vec::new();
    for i in 0..points.len() as isize - 1 {
        for s in 0..steps_per_span {
            let t = s as f32 / steps_per_span as f32;
            out.push(catmull_rom([at(i - 1), at(i), at(i + 1), at(i + 2)], t));
        }
    }
    out.push(points[points.len() - 1]);
    out
}

/// Sweeps a circle along a smooth path (pipes, cables, handles, branches).
pub fn tube(path: &[Vec3], radius: f32, segments: u32) -> PolyMesh {
    let mut points = sample_curve(path, (segments / 4).max(2));
    points.dedup_by(|a, b| a.distance(*b) < 1e-5);
    let mut mesh = PolyMesh::default();
    if points.len() < 2 {
        return mesh;
    }
    let sides = (segments / 2).max(5);
    let tangent = |i: usize| {
        let next = points[(i + 1).min(points.len() - 1)];
        let previous = points[i.saturating_sub(1)];
        (next - previous).normalize_or(Vec3::Y)
    };
    // Parallel transport keeps the ring from twisting along the path.
    let mut normal = tangent(0).any_orthonormal_vector();
    let mut rings = Vec::with_capacity(points.len());
    for (i, &p) in points.iter().enumerate() {
        let t = tangent(i);
        normal = (normal - t * normal.dot(t)).normalize_or(t.any_orthonormal_vector());
        let binormal = t.cross(normal);
        let ring: Vec<u32> = (0..sides)
            .map(|j| {
                let a = TAU * j as f32 / sides as f32;
                mesh.push_vertex(p + (normal * a.cos() + binormal * a.sin()) * radius)
            })
            .collect();
        rings.push(ring);
    }
    for pair in rings.windows(2) {
        for j in 0..sides as usize {
            let k = (j + 1) % sides as usize;
            mesh.faces
                .push(vec![pair[0][j], pair[0][k], pair[1][k], pair[1][j]]);
        }
    }
    mesh.faces.push(rings[0].iter().rev().copied().collect());
    mesh.faces.push(rings[rings.len() - 1].clone());
    mesh
}

fn bernstein(t: f32) -> [f32; 4] {
    let s = 1.0 - t;
    [s * s * s, 3.0 * s * s * t, 3.0 * s * t * t, t * t * t]
}

/// Point on a bicubic patch with 16 row-major control points.
pub fn bezier_point(control: &[Vec3], u: f32, v: f32) -> Vec3 {
    let (bu, bv) = (bernstein(u), bernstein(v));
    let mut p = Vec3::ZERO;
    for i in 0..4 {
        for j in 0..4 {
            p += control[i * 4 + j] * bu[i] * bv[j];
        }
    }
    p
}

pub fn bezier_patch(control: &[Vec3], segments: u32) -> PolyMesh {
    let n = (segments / 2).max(2);
    let mut mesh = PolyMesh::default();
    for i in 0..=n {
        for j in 0..=n {
            let p = bezier_point(control, i as f32 / n as f32, j as f32 / n as f32);
            mesh.push_vertex(p);
        }
    }
    let at = |i: u32, j: u32| i * (n + 1) + j;
    for i in 0..n {
        for j in 0..n {
            mesh.faces
                .push(vec![at(i, j), at(i, j + 1), at(i + 1, j + 1), at(i + 1, j)]);
        }
    }
    mesh
}
