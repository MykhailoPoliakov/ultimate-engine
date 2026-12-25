//! Parametric shapes, all centred on the origin.

use std::collections::HashMap;
use std::f32::consts::{PI, TAU};

use super::PolyMesh;
use crate::math::{Vec2, Vec3};

/// Spins a profile of `(radius, y)` points around the Y axis. A profile that
/// runs counter-clockwise around the solid gives outward faces.
pub fn revolve(profile: &[Vec2], segments: u32, closed: bool) -> PolyMesh {
    let segments = segments.max(3);
    let mut mesh = PolyMesh::default();
    let rings: Vec<Vec<u32>> = profile
        .iter()
        .map(|p| {
            if p.x.abs() < 1e-5 {
                let pole = mesh.push_vertex(Vec3::new(0.0, p.y, 0.0));
                vec![pole; segments as usize]
            } else {
                (0..segments)
                    .map(|j| {
                        let a = TAU * j as f32 / segments as f32;
                        mesh.push_vertex(Vec3::new(p.x * a.cos(), p.y, -p.x * a.sin()))
                    })
                    .collect()
            }
        })
        .collect();
    let spans = if closed {
        rings.len()
    } else {
        rings.len().saturating_sub(1)
    };
    for i in 0..spans {
        let (low, high) = (&rings[i], &rings[(i + 1) % rings.len()]);
        for j in 0..segments as usize {
            let k = (j + 1) % segments as usize;
            let mut face = vec![low[j], low[k], high[k], high[j]];
            face.dedup();
            if face.first() == face.last() {
                face.pop();
            }
            if face.len() >= 3 {
                mesh.faces.push(face);
            }
        }
    }
    mesh
}

pub fn cuboid(size: Vec3) -> PolyMesh {
    let h = size * 0.5;
    let p = |x: f32, y: f32, z: f32| Vec3::new(x * h.x, y * h.y, z * h.z);
    PolyMesh {
        positions: vec![
            p(-1., -1., -1.),
            p(1., -1., -1.),
            p(1., 1., -1.),
            p(-1., 1., -1.),
            p(-1., -1., 1.),
            p(1., -1., 1.),
            p(1., 1., 1.),
            p(-1., 1., 1.),
        ],
        faces: vec![
            vec![4, 5, 6, 7], // +Z
            vec![1, 0, 3, 2], // -Z
            vec![5, 1, 2, 6], // +X
            vec![0, 4, 7, 3], // -X
            vec![3, 7, 6, 2], // +Y
            vec![0, 1, 5, 4], // -Y
        ],
    }
}

/// Box with rounded edges of radius `bevel`.
pub fn rounded_cuboid(size: Vec3, bevel: f32, segments: u32) -> PolyMesh {
    let half = size * 0.5;
    let r = bevel.min(half.min_element());
    if r <= 1e-5 {
        return cuboid(size);
    }
    let core = half - Vec3::splat(r);
    let steps = (segments / 8).max(2);
    let axis_values = |h: f32| {
        let mut v: Vec<f32> = (0..=steps)
            .map(|i| -h + r * i as f32 / steps as f32)
            .chain((0..=steps).map(|i| h - r + r * i as f32 / steps as f32))
            .collect();
        v.dedup_by(|a, b| (*a - *b).abs() < 1e-5);
        v
    };
    let values = [
        axis_values(half.x),
        axis_values(half.y),
        axis_values(half.z),
    ];
    let mut mesh = PolyMesh::default();
    let mut welded: HashMap<[i32; 3], u32> = HashMap::new();
    for axis in 0..3 {
        let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
        for side in [-1.0f32, 1.0] {
            let grid: Vec<Vec<u32>> = values[u]
                .iter()
                .map(|&a| {
                    values[v]
                        .iter()
                        .map(|&b| {
                            let mut p = Vec3::ZERO;
                            p[axis] = side * half[axis];
                            p[u] = a;
                            p[v] = b;
                            let inner = p.clamp(-core, core);
                            let q = inner + (p - inner).normalize_or_zero() * r;
                            let key = (q * 10_000.0).round().as_ivec3().to_array();
                            *welded.entry(key).or_insert_with(|| mesh.push_vertex(q))
                        })
                        .collect()
                })
                .collect();
            for i in 0..grid.len() - 1 {
                for j in 0..grid[i].len() - 1 {
                    let mut face = vec![
                        grid[i][j],
                        grid[i + 1][j],
                        grid[i + 1][j + 1],
                        grid[i][j + 1],
                    ];
                    if side < 0.0 {
                        face.reverse();
                    }
                    face.dedup();
                    if face.first() == face.last() {
                        face.pop();
                    }
                    if face.len() >= 3 {
                        mesh.faces.push(face);
                    }
                }
            }
        }
    }
    mesh
}

fn arc(center: Vec2, radius: f32, from: f32, to: f32, steps: u32) -> impl Iterator<Item = Vec2> {
    (0..=steps).map(move |i| {
        let a = from + (to - from) * i as f32 / steps as f32;
        center + Vec2::new(a.cos(), a.sin()) * radius
    })
}

pub fn sphere(radius: f32, segments: u32) -> PolyMesh {
    let mut profile: Vec<Vec2> = arc(
        Vec2::ZERO,
        radius,
        -PI / 2.0,
        PI / 2.0,
        (segments / 2).max(2),
    )
    .collect();
    profile[0].x = 0.0;
    if let Some(last) = profile.last_mut() {
        last.x = 0.0;
    }
    revolve(&profile, segments, false)
}

/// Cylinder, truncated cone or cone (`top_radius == 0`). Caps are single
/// polygons so they can be inset and extruded.
pub fn cylinder(radius: f32, top_radius: f32, height: f32, segments: u32) -> PolyMesh {
    let h = height * 0.5;
    let segments = segments.max(3);
    let side = [Vec2::new(radius, -h), Vec2::new(top_radius, h)];
    let mut mesh = revolve(&side, segments, false);
    mesh.faces.push((0..segments).rev().collect());
    if top_radius > 0.0 {
        mesh.faces.push((segments..2 * segments).collect());
    }
    mesh
}

/// `height` is the total length including both caps.
pub fn capsule(radius: f32, height: f32, segments: u32) -> PolyMesh {
    let h = (height * 0.5 - radius).max(0.0);
    let steps = (segments / 4).max(2);
    let mut profile: Vec<Vec2> = arc(Vec2::new(0.0, -h), radius, -PI / 2.0, 0.0, steps)
        .chain(arc(Vec2::new(0.0, h), radius, 0.0, PI / 2.0, steps))
        .collect();
    profile[0].x = 0.0;
    if let Some(last) = profile.last_mut() {
        last.x = 0.0;
    }
    profile.dedup_by(|a, b| a.distance(*b) < 1e-5);
    revolve(&profile, segments, false)
}

/// Ring in the XZ plane: `radius` to the tube centre, `tube` thickness radius.
pub fn torus(radius: f32, tube: f32, segments: u32) -> PolyMesh {
    let steps = (segments / 2).max(3);
    let profile: Vec<Vec2> = (0..steps)
        .map(|i| {
            let a = TAU * i as f32 / steps as f32;
            Vec2::new(radius + tube * a.cos(), tube * a.sin())
        })
        .collect();
    revolve(&profile, segments, true)
}

/// Flat grid in the XZ plane facing up.
pub fn plane(size: Vec2, segments: u32) -> PolyMesh {
    let n = segments.max(1);
    let mut mesh = PolyMesh::default();
    for i in 0..=n {
        for j in 0..=n {
            let x = (i as f32 / n as f32 - 0.5) * size.x;
            let z = (j as f32 / n as f32 - 0.5) * size.y;
            mesh.push_vertex(Vec3::new(x, 0.0, z));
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

/// Ramp rising towards +X.
pub fn wedge(size: Vec3) -> PolyMesh {
    let h = size * 0.5;
    let p = |x: f32, y: f32, z: f32| Vec3::new(x * h.x, y * h.y, z * h.z);
    PolyMesh {
        positions: vec![
            p(-1., -1., -1.),
            p(1., -1., -1.),
            p(1., -1., 1.),
            p(-1., -1., 1.),
            p(1., 1., -1.),
            p(1., 1., 1.),
        ],
        faces: vec![
            vec![0, 1, 2, 3],
            vec![1, 4, 5, 2],
            vec![0, 3, 5, 4],
            vec![3, 2, 5],
            vec![0, 4, 1],
        ],
    }
}
