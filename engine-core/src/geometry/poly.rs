//! Polygon meshes (editable) and triangle meshes (runtime).

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::math::{Aabb, Mat4, Vec3};

/// Editable polygon mesh. Faces are counter-clockwise seen from outside.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PolyMesh {
    pub positions: Vec<Vec3>,
    pub faces: Vec<Vec<u32>>,
}

/// GPU and physics ready triangles.
#[derive(Clone, Debug, Default)]
pub struct TriMesh {
    pub positions: Vec<Vec3>,
    pub normals: Vec<Vec3>,
    pub indices: Vec<u32>,
    /// Polygon outlines, for wireframe display.
    pub edges: Vec<[Vec3; 2]>,
    pub bounds: Option<Aabb>,
}

impl TriMesh {
    pub fn triangle_count(&self) -> usize {
        self.indices.len() / 3
    }

    pub fn bounds(&self) -> Aabb {
        self.bounds.unwrap_or(Aabb::EMPTY)
    }

    pub fn triangles(&self) -> impl Iterator<Item = [Vec3; 3]> + '_ {
        self.indices
            .as_chunks::<3>()
            .0
            .iter()
            .map(|t| t.map(|i| self.positions[i as usize]))
    }
}

impl PolyMesh {
    pub fn validate(&self) -> Result<(), String> {
        if let Some(p) = self.positions.iter().find(|p| !p.is_finite()) {
            return Err(format!("mesh has a non-finite position {p}"));
        }
        let count = self.positions.len() as u32;
        for face in &self.faces {
            if face.len() < 3 {
                return Err("mesh faces need at least three vertices".into());
            }
            if let Some(i) = face.iter().find(|&&i| i >= count) {
                return Err(format!(
                    "face index {i} is out of range for {count} vertices"
                ));
            }
        }
        Ok(())
    }

    pub fn bounds(&self) -> Aabb {
        Aabb::from_points(self.positions.iter().copied())
    }

    pub fn push_vertex(&mut self, p: Vec3) -> u32 {
        self.positions.push(p);
        self.positions.len() as u32 - 1
    }

    pub fn append(&mut self, other: &PolyMesh) {
        let base = self.positions.len() as u32;
        self.positions.extend_from_slice(&other.positions);
        self.faces.extend(
            other
                .faces
                .iter()
                .map(|f| f.iter().map(|i| i + base).collect()),
        );
    }

    /// Transforms positions, keeping faces outward when the matrix mirrors.
    pub fn transform(&mut self, m: Mat4) {
        for p in &mut self.positions {
            *p = m.transform_point3(*p);
        }
        if m.determinant() < 0.0 {
            self.faces.iter_mut().for_each(|f| f.reverse());
        }
    }

    pub fn face_centroid(&self, face: &[u32]) -> Vec3 {
        face.iter()
            .map(|&i| self.positions[i as usize])
            .sum::<Vec3>()
            / face.len() as f32
    }

    /// Newell normal; its length is twice the face area.
    pub fn face_normal_area(&self, face: &[u32]) -> Vec3 {
        let mut n = Vec3::ZERO;
        for (k, &i) in face.iter().enumerate() {
            let a = self.positions[i as usize];
            let b = self.positions[face[(k + 1) % face.len()] as usize];
            n.x += (a.y - b.y) * (a.z + b.z);
            n.y += (a.z - b.z) * (a.x + b.x);
            n.z += (a.x - b.x) * (a.y + b.y);
        }
        n
    }

    /// Unique undirected edges.
    pub fn edges(&self) -> Vec<[u32; 2]> {
        let mut seen = std::collections::HashSet::new();
        let mut edges = Vec::new();
        for f in &self.faces {
            for (k, &a) in f.iter().enumerate() {
                let b = f[(k + 1) % f.len()];
                let key = if a < b { (a, b) } else { (b, a) };
                if a != b && seen.insert(key) {
                    edges.push([a, b]);
                }
            }
        }
        edges
    }

    /// Ear clipping, so concave caps triangulate correctly.
    pub fn triangulate_face(&self, face: &[u32]) -> Vec<[u32; 3]> {
        if face.len() == 3 {
            return vec![[face[0], face[1], face[2]]];
        }
        let normal = self.face_normal_area(face);
        let p = |i: u32| self.positions[i as usize];
        let mut ring: Vec<u32> = face.to_vec();
        let mut out = Vec::with_capacity(face.len() - 2);
        while ring.len() > 3 {
            let n = ring.len();
            let ear = (0..n).find(|&i| {
                let (ia, ib, ic) = (ring[(i + n - 1) % n], ring[i], ring[(i + 1) % n]);
                let (a, b, c) = (p(ia), p(ib), p(ic));
                if (b - a).cross(c - a).dot(normal) <= 0.0 {
                    return false;
                }
                !ring.iter().any(|&other| {
                    if other == ia || other == ib || other == ic {
                        return false;
                    }
                    let q = p(other);
                    (b - a).cross(q - a).dot(normal) >= 0.0
                        && (c - b).cross(q - b).dot(normal) >= 0.0
                        && (a - c).cross(q - c).dot(normal) >= 0.0
                })
            });
            // Degenerate polygons fall back to fanning from the first vertex.
            let i = ear.unwrap_or(1);
            out.push([ring[(i + n - 1) % n], ring[i], ring[(i + 1) % n]]);
            ring.remove(i);
        }
        out.push([ring[0], ring[1], ring[2]]);
        out
    }

    /// Triangulates and computes normals, smoothing across edges flatter than
    /// `smooth_angle` degrees.
    pub fn to_trimesh(&self, smooth_angle: f32) -> TriMesh {
        let area: Vec<Vec3> = self
            .faces
            .iter()
            .map(|f| self.face_normal_area(f))
            .collect();
        let unit: Vec<Vec3> = area.iter().map(|n| n.normalize_or_zero()).collect();
        let mut adjacent: Vec<Vec<u32>> = vec![Vec::new(); self.positions.len()];
        for (fi, f) in self.faces.iter().enumerate() {
            for &v in f {
                adjacent[v as usize].push(fi as u32);
            }
        }
        let threshold = smooth_angle.clamp(0.0, 180.0).to_radians().cos() - 1e-4;
        let mut mesh = TriMesh::default();
        let mut lookup: HashMap<(u32, [i16; 3]), u32> = HashMap::new();
        for (fi, face) in self.faces.iter().enumerate() {
            let mut corner: HashMap<u32, u32> = HashMap::with_capacity(face.len());
            for &v in face {
                let normal = adjacent[v as usize]
                    .iter()
                    .filter(|&&g| g as usize == fi || unit[fi].dot(unit[g as usize]) >= threshold)
                    .map(|&g| area[g as usize])
                    .sum::<Vec3>()
                    .normalize_or(unit[fi]);
                let key = (v, (normal * 1000.0).round().as_i16vec3().to_array());
                let index = *lookup.entry(key).or_insert_with(|| {
                    mesh.positions.push(self.positions[v as usize]);
                    mesh.normals.push(normal);
                    mesh.positions.len() as u32 - 1
                });
                corner.insert(v, index);
            }
            for tri in self.triangulate_face(face) {
                mesh.indices.extend(tri.map(|v| corner[&v]));
            }
        }
        mesh.edges = self
            .edges()
            .into_iter()
            .map(|e| e.map(|i| self.positions[i as usize]))
            .collect();
        mesh.bounds = Some(self.bounds());
        mesh
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concave_face_triangulates_without_covering_the_notch() {
        // An arrow head shaped quad in the XY plane.
        let mesh = PolyMesh {
            positions: vec![
                Vec3::new(0.0, 0.0, 0.0),
                Vec3::new(2.0, 1.0, 0.0),
                Vec3::new(0.0, 2.0, 0.0),
                Vec3::new(1.0, 1.0, 0.0),
            ],
            faces: vec![vec![0, 1, 2, 3]],
        };
        let area: f32 = mesh
            .triangulate_face(&mesh.faces[0])
            .iter()
            .map(|t| {
                let [a, b, c] = t.map(|i| mesh.positions[i as usize]);
                (b - a).cross(c - a).z * 0.5
            })
            .sum();
        assert!((area - 1.0).abs() < 1e-5, "area was {area}");
    }
}
