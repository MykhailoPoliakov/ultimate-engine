//! Authoring geometry. A [`Geometry`] keeps its parameters (control points,
//! radii, profiles) and is only turned into triangles on demand, at whatever
//! detail the caller needs.

pub mod curves;
pub mod modifiers;
mod poly;
pub mod primitives;
pub mod sdf;

use serde::{Deserialize, Serialize};

pub use modifiers::{Axis, Modifier};
pub use poly::{PolyMesh, TriMesh};
pub use sdf::{SdfKind, SdfShape};

use crate::math::{Vec2, Vec3};

/// Upper bound on faces produced by any asset, to keep hostile input harmless.
pub const MAX_FACES: usize = 500_000;

/// Tessellation detail: segments used around a full circle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Quality {
    pub segments: u32,
}

impl Quality {
    pub const DRAFT: Self = Self { segments: 12 };
    pub const LOW: Self = Self { segments: 20 };
    pub const MEDIUM: Self = Self { segments: 36 };
    pub const HIGH: Self = Self { segments: 64 };

    /// Level of detail 0 (coarsest) to 3.
    pub fn from_lod(lod: u8) -> Self {
        match lod {
            0 => Self::DRAFT,
            1 => Self::LOW,
            2 => Self::MEDIUM,
            _ => Self::HIGH,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Geometry {
    Box {
        size: Vec3,
        #[serde(default)]
        bevel: f32,
    },
    Sphere {
        radius: f32,
    },
    /// A truncated cone when the radii differ, a cone when `top_radius` is 0.
    Cylinder {
        radius: f32,
        top_radius: f32,
        height: f32,
    },
    Capsule {
        radius: f32,
        height: f32,
    },
    Torus {
        radius: f32,
        tube: f32,
    },
    Plane {
        size: Vec2,
        #[serde(default = "one")]
        segments: u32,
    },
    Wedge {
        size: Vec3,
    },
    /// `(radius, height)` outline spun around Y.
    Lathe {
        profile: Vec<Vec2>,
    },
    /// `(x, z)` outline raised to `height`.
    Extrude {
        outline: Vec<Vec2>,
        height: f32,
    },
    Tube {
        path: Vec<Vec3>,
        radius: f32,
    },
    /// Bicubic patch with 16 row-major control points.
    Bezier {
        points: Vec<Vec3>,
    },
    Blob {
        shapes: Vec<SdfShape>,
        smooth: f32,
        resolution: u32,
    },
    Mesh {
        mesh: PolyMesh,
    },
}

fn one() -> u32 {
    1
}

impl Geometry {
    pub fn kind(&self) -> &'static str {
        match self {
            Geometry::Box { .. } => "box",
            Geometry::Sphere { .. } => "sphere",
            Geometry::Cylinder { top_radius, .. } if *top_radius == 0.0 => "cone",
            Geometry::Cylinder { .. } => "cylinder",
            Geometry::Capsule { .. } => "capsule",
            Geometry::Torus { .. } => "torus",
            Geometry::Plane { .. } => "plane",
            Geometry::Wedge { .. } => "wedge",
            Geometry::Lathe { .. } => "lathe",
            Geometry::Extrude { .. } => "extrude",
            Geometry::Tube { .. } => "tube",
            Geometry::Bezier { .. } => "bezier",
            Geometry::Blob { .. } => "blob",
            Geometry::Mesh { .. } => "mesh",
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        let positive = |v: f32| v.is_finite() && v > 0.0 && v <= 1e5;
        let size3 = |v: Vec3| positive(v.x) && positive(v.y) && positive(v.z);
        let finite2 = |v: &[Vec2]| v.iter().all(|p| p.is_finite());
        let ok = match self {
            Geometry::Box { size, bevel } => size3(*size) && bevel.is_finite() && *bevel >= 0.0,
            Geometry::Wedge { size } => size3(*size),
            Geometry::Sphere { radius } => positive(*radius),
            Geometry::Cylinder {
                radius,
                top_radius,
                height,
            } => {
                positive(*radius)
                    && positive(*height)
                    && (*top_radius == 0.0 || positive(*top_radius))
            }
            Geometry::Capsule { radius, height } => positive(*radius) && positive(*height),
            Geometry::Torus { radius, tube } => positive(*radius) && positive(*tube),
            Geometry::Plane { size, segments } => {
                positive(size.x) && positive(size.y) && (1..=256).contains(segments)
            }
            Geometry::Lathe { profile } => {
                (2..=256).contains(&profile.len())
                    && finite2(profile)
                    && profile.iter().all(|p| p.x >= 0.0)
            }
            Geometry::Extrude { outline, height } => {
                (3..=512).contains(&outline.len()) && finite2(outline) && positive(*height)
            }
            Geometry::Tube { path, radius } => {
                (2..=256).contains(&path.len())
                    && path.iter().all(|p| p.is_finite())
                    && positive(*radius)
            }
            Geometry::Bezier { points } => {
                points.len() == 16 && points.iter().all(|p| p.is_finite())
            }
            Geometry::Blob {
                shapes,
                smooth,
                resolution,
            } => {
                (1..=64).contains(&shapes.len())
                    && shapes.iter().all(|s| s.center.is_finite() && size3(s.size))
                    && smooth.is_finite()
                    && *smooth >= 0.0
                    && (4..=96).contains(resolution)
            }
            Geometry::Mesh { mesh } => {
                mesh.validate()?;
                mesh.faces.len() <= MAX_FACES
            }
        };
        ok.then_some(())
            .ok_or_else(|| format!("invalid {} parameters", self.kind()))
    }

    pub fn tessellate(&self, quality: Quality) -> PolyMesh {
        let s = quality.segments;
        match self {
            Geometry::Box { size, bevel } if *bevel > 0.0 => {
                primitives::rounded_cuboid(*size, *bevel, s)
            }
            Geometry::Box { size, .. } => primitives::cuboid(*size),
            Geometry::Sphere { radius } => primitives::sphere(*radius, s),
            Geometry::Cylinder {
                radius,
                top_radius,
                height,
            } => primitives::cylinder(*radius, *top_radius, *height, s),
            Geometry::Capsule { radius, height } => primitives::capsule(*radius, *height, s),
            Geometry::Torus { radius, tube } => primitives::torus(*radius, *tube, s),
            Geometry::Plane { size, segments } => primitives::plane(*size, *segments),
            Geometry::Wedge { size } => primitives::wedge(*size),
            Geometry::Lathe { profile } => curves::lathe(profile, s),
            Geometry::Extrude { outline, height } => curves::extrude(outline, *height),
            Geometry::Tube { path, radius } => curves::tube(path, *radius, s),
            Geometry::Bezier { points } => curves::bezier_patch(points, s),
            Geometry::Blob {
                shapes,
                smooth,
                resolution,
            } => {
                // Coarser levels of detail use a coarser grid.
                let res = (*resolution * s / Quality::MEDIUM.segments).clamp(8, *resolution);
                sdf::polygonize(shapes, *smooth, res)
            }
            Geometry::Mesh { mesh } => mesh.clone(),
        }
    }

    /// Whether detail changes with [`Quality`].
    pub fn is_adaptive(&self) -> bool {
        !matches!(
            self,
            Geometry::Plane { .. }
                | Geometry::Wedge { .. }
                | Geometry::Extrude { .. }
                | Geometry::Mesh { .. }
                | Geometry::Box { bevel: 0.0, .. }
        )
    }
}

/// Tessellates and applies the modifier stack.
pub fn build(
    geometry: &Geometry,
    modifiers: &[Modifier],
    quality: Quality,
) -> Result<PolyMesh, String> {
    let mut mesh = geometry.tessellate(quality);
    let mut selection = Vec::new();
    for modifier in modifiers {
        // Check growth before doing the work, not after.
        let growth = match modifier {
            Modifier::Subdivide { levels } => 4usize.saturating_pow(u32::from(*levels)),
            Modifier::Array { count, .. } => *count as usize,
            Modifier::Mirror { .. } => 2,
            _ => 1,
        };
        if mesh.faces.len().saturating_mul(growth) > MAX_FACES {
            return Err(format!("modifiers would exceed {MAX_FACES} faces"));
        }
        mesh = modifier.apply(mesh, &mut selection);
    }
    Ok(mesh)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::Aabb;

    fn shapes() -> Vec<Geometry> {
        vec![
            Geometry::Box {
                size: Vec3::ONE,
                bevel: 0.0,
            },
            Geometry::Box {
                size: Vec3::new(1.0, 2.0, 3.0),
                bevel: 0.2,
            },
            Geometry::Sphere { radius: 1.0 },
            Geometry::Cylinder {
                radius: 1.0,
                top_radius: 0.5,
                height: 2.0,
            },
            Geometry::Cylinder {
                radius: 1.0,
                top_radius: 0.0,
                height: 2.0,
            },
            Geometry::Capsule {
                radius: 0.5,
                height: 2.0,
            },
            Geometry::Torus {
                radius: 1.0,
                tube: 0.3,
            },
            Geometry::Wedge { size: Vec3::ONE },
            Geometry::Lathe {
                profile: vec![
                    Vec2::new(0.0, 1.0),
                    Vec2::new(1.0, 1.0),
                    Vec2::new(1.0, 0.0),
                    Vec2::new(0.0, 0.0),
                ],
            },
            Geometry::Extrude {
                outline: vec![
                    Vec2::ZERO,
                    Vec2::new(2.0, 0.0),
                    Vec2::new(2.0, 1.0),
                    Vec2::new(1.0, 1.0),
                    Vec2::new(1.0, 2.0),
                    Vec2::new(0.0, 2.0),
                ],
                height: 1.0,
            },
            Geometry::Tube {
                path: vec![Vec3::ZERO, Vec3::Y, Vec3::new(1.0, 2.0, 0.0)],
                radius: 0.2,
            },
            Geometry::Blob {
                shapes: vec![SdfShape {
                    kind: SdfKind::Sphere,
                    center: Vec3::ZERO,
                    size: Vec3::ONE,
                    subtract: false,
                }],
                smooth: 0.2,
                resolution: 24,
            },
        ]
    }

    /// Signed volume is positive only when faces point outward, and a closed
    /// surface uses every edge exactly twice in opposite directions.
    #[test]
    fn solids_are_closed_and_face_outward() {
        for g in shapes() {
            let mesh = g.tessellate(Quality::MEDIUM);
            mesh.validate().unwrap();
            let volume: f32 = mesh
                .faces
                .iter()
                .flat_map(|f| mesh.triangulate_face(f))
                .map(|t| {
                    let [a, b, c] = t.map(|i| mesh.positions[i as usize]);
                    a.dot(b.cross(c)) / 6.0
                })
                .sum();
            assert!(volume > 0.0, "{} volume {volume}", g.kind());
            let mut edges = std::collections::HashMap::new();
            for f in &mesh.faces {
                for (k, &a) in f.iter().enumerate() {
                    let b = f[(k + 1) % f.len()];
                    *edges.entry((a, b)).or_insert(0) += 1;
                }
            }
            for (&(a, b), &n) in &edges {
                assert_eq!(n, 1, "{}: edge {a}->{b} used {n} times", g.kind());
                assert!(edges.contains_key(&(b, a)), "{}: open edge", g.kind());
            }
        }
    }

    #[test]
    fn subdividing_a_cube_shrinks_it_towards_a_ball() {
        let cube = Geometry::Box {
            size: Vec3::splat(2.0),
            bevel: 0.0,
        };
        let smooth = build(&cube, &[Modifier::Subdivide { levels: 2 }], Quality::MEDIUM).unwrap();
        assert_eq!(smooth.faces.len(), 96);
        let bounds = smooth.bounds();
        assert!(bounds.max.x < 1.0 && bounds.max.x > 0.6);
    }

    #[test]
    fn mirror_array_and_extrude_grow_the_mesh() {
        let cube = Geometry::Box {
            size: Vec3::ONE,
            bevel: 0.0,
        };
        let bounds =
            |mods: &[Modifier]| -> Aabb { build(&cube, mods, Quality::LOW).unwrap().bounds() };
        let array = bounds(&[Modifier::Array {
            count: 3,
            offset: Vec3::X * 2.0,
        }]);
        assert_eq!(array.max.x, 4.5);
        let extruded = bounds(&[Modifier::Extrude {
            direction: Vec3::Y,
            distance: 1.0,
        }]);
        assert_eq!(extruded.max.y, 1.5);
        assert_eq!(extruded.min.y, -0.5);
    }

    #[test]
    fn inset_then_extrude_raises_only_the_inner_face() {
        let cube = Geometry::Box {
            size: Vec3::ONE,
            bevel: 0.0,
        };
        let mods = [
            Modifier::Inset {
                direction: Vec3::Y,
                amount: 0.5,
            },
            Modifier::Extrude {
                direction: Vec3::Y,
                distance: 1.0,
            },
        ];
        let mesh = build(&cube, &mods, Quality::LOW).unwrap();
        let top: Vec<_> = mesh.positions.iter().filter(|p| p.y > 1.0).collect();
        assert_eq!(top.len(), 4);
        assert!(top.iter().all(|p| p.x.abs() <= 0.25 + 1e-4), "{top:?}");
    }

    #[test]
    fn twisting_a_plain_box_adds_the_loops_it_needs() {
        let column = Geometry::Box {
            size: Vec3::new(1.0, 3.0, 1.0),
            bevel: 0.0,
        };
        let mesh = build(&column, &[Modifier::Twist { degrees: 90.0 }], Quality::LOW).unwrap();
        assert!(mesh.positions.iter().any(|p| p.y.abs() < 1e-4));
        assert!(mesh.faces.len() >= 6 * 64);
    }

    #[test]
    fn runaway_subdivision_is_rejected() {
        let sphere = Geometry::Sphere { radius: 1.0 };
        let result = build(&sphere, &[Modifier::Subdivide { levels: 5 }], Quality::HIGH);
        assert!(result.is_err());
    }

    #[test]
    fn auto_smoothing_keeps_box_edges_sharp_and_spheres_round() {
        let cube = Geometry::Box {
            size: Vec3::ONE,
            bevel: 0.0,
        };
        let mesh = cube.tessellate(Quality::LOW).to_trimesh(35.0);
        assert_eq!(mesh.positions.len(), 24);
        let ball = Geometry::Sphere { radius: 1.0 };
        let mesh = ball.tessellate(Quality::MEDIUM).to_trimesh(35.0);
        for (p, n) in mesh.positions.iter().zip(&mesh.normals) {
            assert!(p.normalize().dot(*n) > 0.98);
        }
    }
}
