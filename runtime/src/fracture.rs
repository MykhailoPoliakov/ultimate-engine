//! Shattering: a convex shape split into Voronoi cells.

use glam::Vec3;
use ultimate_engine_core::Aabb;
use ultimate_engine_core::geometry::PolyMesh;

/// A convex solid as a list of outward, counter-clockwise faces.
pub type Solid = Vec<Vec<Vec3>>;

pub fn cuboid(half: Vec3) -> Solid {
    let h = half;
    let p = |x: f32, y: f32, z: f32| Vec3::new(x * h.x, y * h.y, z * h.z);
    vec![
        vec![
            p(1.0, -1.0, -1.0),
            p(1.0, 1.0, -1.0),
            p(1.0, 1.0, 1.0),
            p(1.0, -1.0, 1.0),
        ],
        vec![
            p(-1.0, -1.0, 1.0),
            p(-1.0, 1.0, 1.0),
            p(-1.0, 1.0, -1.0),
            p(-1.0, -1.0, -1.0),
        ],
        vec![
            p(-1.0, 1.0, -1.0),
            p(-1.0, 1.0, 1.0),
            p(1.0, 1.0, 1.0),
            p(1.0, 1.0, -1.0),
        ],
        vec![
            p(-1.0, -1.0, 1.0),
            p(-1.0, -1.0, -1.0),
            p(1.0, -1.0, -1.0),
            p(1.0, -1.0, 1.0),
        ],
        vec![
            p(-1.0, -1.0, 1.0),
            p(1.0, -1.0, 1.0),
            p(1.0, 1.0, 1.0),
            p(-1.0, 1.0, 1.0),
        ],
        vec![
            p(1.0, -1.0, -1.0),
            p(-1.0, -1.0, -1.0),
            p(-1.0, 1.0, -1.0),
            p(1.0, 1.0, -1.0),
        ],
    ]
}

/// The half of `solid` where `normal · p <= offset`.
fn clip(solid: &Solid, normal: Vec3, offset: f32) -> Solid {
    let side = |p: Vec3| normal.dot(p) - offset;
    let mut out = Solid::new();
    let mut cut: Vec<Vec3> = Vec::new();
    for face in solid {
        let mut kept = Vec::with_capacity(face.len() + 2);
        for (k, &a) in face.iter().enumerate() {
            let b = face[(k + 1) % face.len()];
            let (da, db) = (side(a), side(b));
            if da <= 0.0 {
                kept.push(a);
            }
            if (da < 0.0 && db > 0.0) || (da > 0.0 && db < 0.0) {
                let p = a.lerp(b, da / (da - db));
                kept.push(p);
                cut.push(p);
            } else if da == 0.0 {
                cut.push(a);
            }
        }
        if kept.len() >= 3 {
            out.push(kept);
        }
    }
    // Close the hole with a face through the cut points, ordered around it.
    let mut unique: Vec<Vec3> = Vec::new();
    for p in cut {
        if !unique.iter().any(|q| q.distance_squared(p) < 1e-10) {
            unique.push(p);
        }
    }
    if unique.len() >= 3 && !out.is_empty() {
        let center = unique.iter().sum::<Vec3>() / unique.len() as f32;
        let u = (unique[0] - center).normalize_or(normal.any_orthonormal_vector());
        let v = normal.cross(u);
        let angle = |p: Vec3| (p - center).dot(v).atan2((p - center).dot(u));
        unique.sort_by(|&a, &b| angle(a).total_cmp(&angle(b)));
        out.push(unique);
    }
    out
}

/// Volume and centre of mass.
pub fn measure(solid: &Solid) -> (f32, Vec3) {
    let mut volume = 0.0;
    let mut center = Vec3::ZERO;
    for face in solid {
        for i in 1..face.len() - 1 {
            let (a, b, c) = (face[0], face[i], face[i + 1]);
            let v = a.dot(b.cross(c)) / 6.0;
            volume += v;
            center += (a + b + c) / 4.0 * v;
        }
    }
    let center = if volume.abs() > 1e-12 {
        center / volume
    } else {
        Vec3::ZERO
    };
    (volume, center)
}

/// Splits a solid into about `pieces` chunks, smaller near `impact`.
pub fn shatter(solid: &Solid, pieces: usize, impact: Vec3, mut seed: u64) -> Vec<Solid> {
    let bounds = Aabb::from_points(solid.iter().flatten().copied());
    let inside = |p: Vec3| {
        solid.iter().all(|face| {
            let n = (face[1] - face[0]).cross(face[2] - face[0]);
            n.dot(p - face[0]) <= 1e-6
        })
    };
    let mut random = move || {
        seed ^= seed >> 12;
        seed ^= seed << 25;
        seed ^= seed >> 27;
        (seed.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 40) as f32 / (1u64 << 24) as f32
    };
    let nearest = impact.clamp(bounds.min, bounds.max);
    let mut seeds: Vec<Vec3> = Vec::new();
    for attempt in 0..pieces * 20 {
        if seeds.len() == pieces {
            break;
        }
        let mut p = bounds.min + bounds.size() * Vec3::new(random(), random(), random());
        // Every third seed crowds the point of impact.
        if attempt % 3 == 0 {
            p = nearest.lerp(p, 0.35);
        }
        if inside(p) {
            seeds.push(p);
        }
    }
    seeds
        .iter()
        .enumerate()
        .filter_map(|(i, &s)| {
            let mut cell = solid.clone();
            for (j, &t) in seeds.iter().enumerate() {
                if i == j {
                    continue;
                }
                let Some(normal) = (t - s).try_normalize() else {
                    continue;
                };
                cell = clip(&cell, normal, normal.dot((s + t) * 0.5));
                if cell.is_empty() {
                    return None;
                }
            }
            (measure(&cell).0 > 1e-7).then_some(cell)
        })
        .collect()
}

/// An editable mesh of the solid, moved so that `origin` is at zero.
pub fn mesh(solid: &Solid, origin: Vec3) -> PolyMesh {
    let mut mesh = PolyMesh::default();
    for face in solid {
        let indices = face
            .iter()
            .map(|&p| {
                let p = p - origin;
                mesh.positions
                    .iter()
                    .position(|q| q.distance_squared(p) < 1e-10)
                    .map_or_else(|| mesh.push_vertex(p), |i| i as u32)
            })
            .collect::<Vec<_>>();
        mesh.faces.push(indices);
    }
    mesh
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pieces_fill_the_original_exactly() {
        let solid = cuboid(Vec3::new(1.0, 0.5, 0.25));
        assert!((measure(&solid).0 - 1.0).abs() < 1e-5);
        let pieces = shatter(&solid, 16, Vec3::new(0.9, 0.0, 0.0), 7);
        assert!(pieces.len() > 10, "{}", pieces.len());
        let total: f32 = pieces.iter().map(|p| measure(p).0).sum();
        assert!((total - 1.0).abs() < 1e-3, "total {total}");
        for piece in &pieces {
            mesh(piece, Vec3::ZERO).validate().unwrap();
        }
    }
}
