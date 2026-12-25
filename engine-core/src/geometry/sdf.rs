//! Signed distance "blobs": smoothly merged or carved shapes for organic
//! modelling, turned into polygons with surface nets.

use serde::{Deserialize, Serialize};

use super::PolyMesh;
use crate::math::{Aabb, Vec3};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SdfKind {
    /// `size` holds ellipsoid radii.
    Sphere,
    /// `size` holds the full box size.
    Box,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SdfShape {
    pub kind: SdfKind,
    pub center: Vec3,
    pub size: Vec3,
    #[serde(default)]
    pub subtract: bool,
}

impl SdfShape {
    fn distance(&self, p: Vec3) -> f32 {
        let p = p - self.center;
        match self.kind {
            SdfKind::Sphere => {
                let r = self.size.max(Vec3::splat(1e-4));
                let k0 = (p / r).length();
                let k1 = (p / (r * r)).length();
                if k1 < 1e-8 {
                    -r.min_element()
                } else {
                    k0 * (k0 - 1.0) / k1
                }
            }
            SdfKind::Box => {
                let q = p.abs() - self.size * 0.5;
                q.max(Vec3::ZERO).length() + q.max_element().min(0.0)
            }
        }
    }

    fn bounds(&self) -> Aabb {
        let h = match self.kind {
            SdfKind::Sphere => self.size,
            SdfKind::Box => self.size * 0.5,
        };
        Aabb::new(self.center - h, self.center + h)
    }
}

fn smooth_min(a: f32, b: f32, k: f32) -> f32 {
    if k <= 0.0 {
        return a.min(b);
    }
    let h = (k - (a - b).abs()).max(0.0) / k;
    a.min(b) - h * h * k * 0.25
}

pub fn distance(shapes: &[SdfShape], smooth: f32, p: Vec3) -> f32 {
    let mut d = f32::INFINITY;
    for shape in shapes {
        let s = shape.distance(p);
        d = if shape.subtract {
            -smooth_min(-d, s, smooth)
        } else {
            smooth_min(d, s, smooth)
        };
    }
    d
}

/// Meshes the zero surface on a grid with `resolution` cells along the longest side.
pub fn polygonize(shapes: &[SdfShape], smooth: f32, resolution: u32) -> PolyMesh {
    let bounds = shapes
        .iter()
        .filter(|s| !s.subtract)
        .fold(Aabb::EMPTY, |b, s| b.union(s.bounds()));
    let mut mesh = PolyMesh::default();
    if bounds.is_empty() {
        return mesh;
    }
    let cell = (bounds.size().max_element() + smooth) / resolution.clamp(4, 96) as f32;
    if cell <= 1e-6 {
        return mesh;
    }
    let origin = bounds.min - Vec3::splat(smooth * 0.5 + cell * 1.5);
    let extent = bounds.size() + Vec3::splat(smooth + cell * 3.0);
    let n = (extent / cell)
        .ceil()
        .as_uvec3()
        .to_array()
        .map(|v| v as usize);
    let point =
        |i: usize, j: usize, k: usize| origin + Vec3::new(i as f32, j as f32, k as f32) * cell;
    let corner = |i: usize, j: usize, k: usize| (k * (n[1] + 1) + j) * (n[0] + 1) + i;
    let mut values = vec![0.0f32; (n[0] + 1) * (n[1] + 1) * (n[2] + 1)];
    for k in 0..=n[2] {
        for j in 0..=n[1] {
            for i in 0..=n[0] {
                values[corner(i, j, k)] = distance(shapes, smooth, point(i, j, k));
            }
        }
    }

    // One vertex per crossed cell, at the mean of its edge crossings.
    let cell_index = |i: usize, j: usize, k: usize| (k * n[1] + j) * n[0] + i;
    let mut vertex_of = vec![u32::MAX; n[0] * n[1] * n[2]];
    for k in 0..n[2] {
        for j in 0..n[1] {
            for i in 0..n[0] {
                let mut sum = Vec3::ZERO;
                let mut count = 0;
                for a in 0..8usize {
                    for bit in [1usize, 2, 4] {
                        if a & bit != 0 {
                            continue;
                        }
                        let b = a | bit;
                        let at = |c: usize| (i + (c & 1), j + ((c >> 1) & 1), k + ((c >> 2) & 1));
                        let (pa, pb) = (at(a), at(b));
                        let da = values[corner(pa.0, pa.1, pa.2)];
                        let db = values[corner(pb.0, pb.1, pb.2)];
                        if (da < 0.0) != (db < 0.0) {
                            let t = da / (da - db);
                            sum += point(pa.0, pa.1, pa.2).lerp(point(pb.0, pb.1, pb.2), t);
                            count += 1;
                        }
                    }
                }
                if count > 0 {
                    vertex_of[cell_index(i, j, k)] = mesh.push_vertex(sum / count as f32);
                }
            }
        }
    }

    // One quad per crossed grid edge, joining the four cells around it.
    for axis in 0..3 {
        let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
        for k in 0..n[2] {
            for j in 0..n[1] {
                for i in 0..n[0] {
                    let start = [i, j, k];
                    if start[u] == 0 || start[v] == 0 {
                        continue;
                    }
                    let mut end = start;
                    end[axis] += 1;
                    let inside_start = values[corner(start[0], start[1], start[2])] < 0.0;
                    let inside_end = values[corner(end[0], end[1], end[2])] < 0.0;
                    if inside_start == inside_end {
                        continue;
                    }
                    let quad: Vec<u32> = [(1, 1), (0, 1), (0, 0), (1, 0)]
                        .iter()
                        .map(|&(du, dv)| {
                            let mut c = start;
                            c[u] -= du;
                            c[v] -= dv;
                            vertex_of[cell_index(c[0], c[1], c[2])]
                        })
                        .collect();
                    if quad.contains(&u32::MAX) {
                        continue;
                    }
                    let mut quad = quad;
                    if !inside_start {
                        quad.reverse();
                    }
                    mesh.faces.push(quad);
                }
            }
        }
    }
    mesh
}
