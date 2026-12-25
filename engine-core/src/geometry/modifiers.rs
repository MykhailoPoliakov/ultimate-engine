//! Non-destructive mesh operations, applied in order to a generated mesh.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use super::PolyMesh;
use crate::math::{Mat4, Vec3};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Axis {
    X,
    Y,
    Z,
}

impl Axis {
    pub fn index(self) -> usize {
        self as usize
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum Modifier {
    /// Catmull-Clark subdivision surface.
    Subdivide {
        levels: u8,
    },
    /// Adds a copy mirrored through the plane at the origin.
    Mirror {
        axis: Axis,
    },
    Array {
        count: u32,
        offset: Vec3,
    },
    /// Rotates around Y, growing from bottom to top.
    Twist {
        degrees: f32,
    },
    /// Scales X and Z towards `factor` at the top.
    Taper {
        factor: f32,
    },
    /// Displaces vertices along their normals with value noise.
    Noise {
        strength: f32,
        scale: f32,
        #[serde(default)]
        seed: u32,
    },
    /// Pulls out the faces that look towards `direction`.
    Extrude {
        direction: Vec3,
        distance: f32,
    },
    /// Shrinks faces looking towards `direction` by a 0..1 fraction.
    Inset {
        direction: Vec3,
        amount: f32,
    },
}

impl Modifier {
    pub fn validate(&self) -> Result<(), String> {
        let ok = match *self {
            Modifier::Subdivide { levels } => levels <= 5,
            Modifier::Mirror { .. } => true,
            Modifier::Array { count, offset } => (1..=512).contains(&count) && offset.is_finite(),
            Modifier::Twist { degrees } => degrees.is_finite(),
            Modifier::Taper { factor } => factor.is_finite() && factor >= 0.0,
            Modifier::Noise {
                strength, scale, ..
            } => strength.is_finite() && scale.is_finite() && scale > 0.0,
            Modifier::Extrude {
                direction,
                distance,
            } => direction.is_finite() && direction != Vec3::ZERO && distance.is_finite(),
            Modifier::Inset { direction, amount } => {
                direction.is_finite() && direction != Vec3::ZERO && (0.0..1.0).contains(&amount)
            }
        };
        ok.then_some(())
            .ok_or_else(|| format!("invalid modifier {self:?}"))
    }

    /// `selection` carries the faces produced by the previous extrude or inset,
    /// so chains such as inset then extrude act on the inner face only.
    pub fn apply(&self, mesh: PolyMesh, selection: &mut Vec<usize>) -> PolyMesh {
        let previous = std::mem::take(selection);
        match *self {
            Modifier::Subdivide { levels } => (0..levels).fold(mesh, |m, _| catmull_clark(&m)),
            Modifier::Mirror { axis } => mirror(mesh, axis),
            Modifier::Array { count, offset } => {
                let mut out = PolyMesh::default();
                for i in 0..count {
                    let mut copy = mesh.clone();
                    copy.transform(Mat4::from_translation(offset * i as f32));
                    out.append(&copy);
                }
                out
            }
            Modifier::Twist { degrees } => deform(add_cuts(mesh), |p, t| {
                let a = degrees.to_radians() * t;
                let (s, c) = a.sin_cos();
                Vec3::new(p.x * c + p.z * s, p.y, -p.x * s + p.z * c)
            }),
            Modifier::Taper { factor } => deform(add_cuts(mesh), |p, t| {
                let k = 1.0 + (factor - 1.0) * t;
                Vec3::new(p.x * k, p.y, p.z * k)
            }),
            Modifier::Noise {
                strength,
                scale,
                seed,
            } => noise(mesh, strength, scale, seed),
            Modifier::Extrude {
                direction,
                distance,
            } => {
                *selection = facing(&mesh, direction.normalize(), &previous);
                extrude_faces(mesh, selection, direction.normalize() * distance)
            }
            Modifier::Inset { direction, amount } => {
                *selection = facing(&mesh, direction.normalize(), &previous);
                inset_faces(mesh, selection, amount)
            }
        }
    }
}

/// Adds edge loops so bending operations have vertices to move.
fn add_cuts(mut mesh: PolyMesh) -> PolyMesh {
    let height = mesh.bounds().size().y;
    for _ in 0..3 {
        let coarse = mesh.faces.iter().any(|f| {
            f.iter().enumerate().any(|(k, &a)| {
                let b = f[(k + 1) % f.len()];
                (mesh.positions[a as usize].y - mesh.positions[b as usize].y).abs() > height / 7.0
            })
        });
        if !coarse || mesh.faces.len() > 5000 {
            break;
        }
        mesh = subdivide(&mesh, false);
    }
    mesh
}

/// Applies `f(position, height_fraction)` to every vertex.
fn deform(mut mesh: PolyMesh, f: impl Fn(Vec3, f32) -> Vec3) -> PolyMesh {
    let b = mesh.bounds();
    let height = b.size().y.max(1e-6);
    for p in &mut mesh.positions {
        let t = (p.y - b.min.y) / height;
        *p = f(*p, t);
    }
    mesh
}

fn mirror(mesh: PolyMesh, axis: Axis) -> PolyMesh {
    let a = axis.index();
    let mut out = mesh.clone();
    let mut remap = vec![0u32; mesh.positions.len()];
    for (i, &p) in mesh.positions.iter().enumerate() {
        remap[i] = if p[a].abs() < 1e-5 {
            i as u32
        } else {
            let mut q = p;
            q[a] = -q[a];
            out.push_vertex(q)
        };
    }
    for face in &mesh.faces {
        let mirrored: Vec<u32> = face.iter().rev().map(|&i| remap[i as usize]).collect();
        // Faces lying on the mirror plane would duplicate themselves.
        if face.iter().any(|&i| remap[i as usize] != i) {
            out.faces.push(mirrored);
        }
    }
    out
}

fn edge_key(a: u32, b: u32) -> (u32, u32) {
    if a < b { (a, b) } else { (b, a) }
}

pub fn catmull_clark(mesh: &PolyMesh) -> PolyMesh {
    subdivide(mesh, true)
}

/// Splits every face into quads; `smooth` moves points as Catmull-Clark does.
fn subdivide(mesh: &PolyMesh, smooth: bool) -> PolyMesh {
    let face_points: Vec<Vec3> = mesh.faces.iter().map(|f| mesh.face_centroid(f)).collect();
    let mut edge_faces: HashMap<(u32, u32), Vec<usize>> = HashMap::new();
    let mut edge_order = Vec::new();
    for (fi, f) in mesh.faces.iter().enumerate() {
        for (k, &a) in f.iter().enumerate() {
            let key = edge_key(a, f[(k + 1) % f.len()]);
            edge_faces
                .entry(key)
                .or_insert_with(|| {
                    edge_order.push(key);
                    Vec::new()
                })
                .push(fi);
        }
    }

    let n = mesh.positions.len();
    let mut face_sum = vec![Vec3::ZERO; n];
    let mut face_count = vec![0u32; n];
    for (fi, f) in mesh.faces.iter().enumerate() {
        for &v in f {
            face_sum[v as usize] += face_points[fi];
            face_count[v as usize] += 1;
        }
    }
    let mut mid_sum = vec![Vec3::ZERO; n];
    let mut edge_count = vec![0u32; n];
    let mut boundary_sum = vec![Vec3::ZERO; n];
    let mut boundary_count = vec![0u32; n];
    for &(a, b) in &edge_order {
        let (pa, pb) = (mesh.positions[a as usize], mesh.positions[b as usize]);
        let mid = (pa + pb) * 0.5;
        for v in [a, b] {
            mid_sum[v as usize] += mid;
            edge_count[v as usize] += 1;
        }
        if edge_faces[&(a, b)].len() == 1 {
            boundary_sum[a as usize] += pb;
            boundary_sum[b as usize] += pa;
            boundary_count[a as usize] += 1;
            boundary_count[b as usize] += 1;
        }
    }

    let mut out = PolyMesh::default();
    for (v, &p) in mesh.positions.iter().enumerate() {
        let moved = if !smooth {
            p
        } else if boundary_count[v] == 2 {
            p * 0.75 + boundary_sum[v] * 0.125
        } else if boundary_count[v] > 0 || face_count[v] == 0 {
            p
        } else {
            let k = face_count[v] as f32;
            let f = face_sum[v] / k;
            let r = mid_sum[v] / edge_count[v] as f32;
            (f + r * 2.0 + p * (k - 3.0)) / k
        };
        out.push_vertex(moved);
    }
    let mut edge_vertex = HashMap::with_capacity(edge_order.len());
    for &(a, b) in &edge_order {
        let faces = &edge_faces[&(a, b)];
        let (pa, pb) = (mesh.positions[a as usize], mesh.positions[b as usize]);
        let point = if smooth && faces.len() == 2 {
            (pa + pb + face_points[faces[0]] + face_points[faces[1]]) * 0.25
        } else {
            (pa + pb) * 0.5
        };
        edge_vertex.insert((a, b), out.push_vertex(point));
    }
    for (fi, f) in mesh.faces.iter().enumerate() {
        let center = out.push_vertex(face_points[fi]);
        for k in 0..f.len() {
            let previous = f[(k + f.len() - 1) % f.len()];
            let v = f[k];
            let next = f[(k + 1) % f.len()];
            out.faces.push(vec![
                v,
                edge_vertex[&edge_key(v, next)],
                center,
                edge_vertex[&edge_key(previous, v)],
            ]);
        }
    }
    out
}

fn hash(x: i32, y: i32, z: i32, seed: u32) -> f32 {
    let mut h = seed
        .wrapping_add((x as u32).wrapping_mul(0x8da6_b343))
        .wrapping_add((y as u32).wrapping_mul(0xd816_3841))
        .wrapping_add((z as u32).wrapping_mul(0xcb1a_b31f));
    h = (h ^ (h >> 15)).wrapping_mul(0x2c1b_3c6d);
    h = (h ^ (h >> 12)).wrapping_mul(0x297a_2d39);
    ((h ^ (h >> 15)) as f32 / u32::MAX as f32) * 2.0 - 1.0
}

/// Smooth value noise in -1..1.
pub fn value_noise(p: Vec3, seed: u32) -> f32 {
    let base = p.floor();
    let f = p - base;
    let w = f * f * (Vec3::splat(3.0) - 2.0 * f);
    let [x, y, z] = base.as_ivec3().to_array();
    let lerp = |a: f32, b: f32, t: f32| a + (b - a) * t;
    let layer = |dz: i32| {
        lerp(
            lerp(hash(x, y, z + dz, seed), hash(x + 1, y, z + dz, seed), w.x),
            lerp(
                hash(x, y + 1, z + dz, seed),
                hash(x + 1, y + 1, z + dz, seed),
                w.x,
            ),
            w.y,
        )
    };
    lerp(layer(0), layer(1), w.z)
}

fn noise(mut mesh: PolyMesh, strength: f32, scale: f32, seed: u32) -> PolyMesh {
    let mut normals = vec![Vec3::ZERO; mesh.positions.len()];
    for f in &mesh.faces {
        let n = mesh.face_normal_area(f);
        for &v in f {
            normals[v as usize] += n;
        }
    }
    for (p, n) in mesh.positions.iter_mut().zip(normals) {
        let q = *p / scale;
        let value = value_noise(q, seed) * 0.7 + value_noise(q * 2.3, seed ^ 0x5555) * 0.3;
        *p += n.normalize_or_zero() * value * strength;
    }
    mesh
}

/// Faces looking along `direction`, restricted to `preferred` when any of those do.
fn facing(mesh: &PolyMesh, direction: Vec3, preferred: &[usize]) -> Vec<usize> {
    let looks = |i: usize| {
        mesh.faces
            .get(i)
            .is_some_and(|f| mesh.face_normal_area(f).normalize_or_zero().dot(direction) > 0.9)
    };
    let selected: Vec<usize> = preferred.iter().copied().filter(|&i| looks(i)).collect();
    if selected.is_empty() {
        (0..mesh.faces.len()).filter(|&i| looks(i)).collect()
    } else {
        selected
    }
}

fn extrude_faces(mut mesh: PolyMesh, selected: &[usize], offset: Vec3) -> PolyMesh {
    let mut directed = HashSet::new();
    for &i in selected {
        let f = &mesh.faces[i];
        for k in 0..f.len() {
            directed.insert((f[k], f[(k + 1) % f.len()]));
        }
    }
    let mut moved: HashMap<u32, u32> = HashMap::new();
    let mut sides = Vec::new();
    for &i in selected {
        let face = mesh.faces[i].clone();
        let lifted: Vec<u32> = face
            .iter()
            .map(|&v| {
                *moved.entry(v).or_insert_with(|| {
                    let p = mesh.positions[v as usize] + offset;
                    mesh.push_vertex(p)
                })
            })
            .collect();
        for k in 0..face.len() {
            let j = (k + 1) % face.len();
            // Only the rim of the selected region gets walls.
            if !directed.contains(&(face[j], face[k])) {
                sides.push(vec![face[k], face[j], lifted[j], lifted[k]]);
            }
        }
        mesh.faces[i] = lifted;
    }
    mesh.faces.extend(sides);
    mesh
}

fn inset_faces(mut mesh: PolyMesh, selected: &[usize], amount: f32) -> PolyMesh {
    for &i in selected {
        let face = mesh.faces[i].clone();
        let center = mesh.face_centroid(&face);
        let inner: Vec<u32> = face
            .iter()
            .map(|&v| {
                let p = mesh.positions[v as usize].lerp(center, amount);
                mesh.push_vertex(p)
            })
            .collect();
        for k in 0..face.len() {
            let j = (k + 1) % face.len();
            mesh.faces.push(vec![face[k], face[j], inner[j], inner[k]]);
        }
        mesh.faces[i] = inner;
    }
    mesh
}
