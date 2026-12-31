//! Cloth, jelly and ropes: Rapier soft bodies built from scene shapes, two way
//! coupled with the rigid bodies, and written back into their meshes each step.

use std::collections::HashMap;

use glam::{Mat4, Vec3};
use rapier3d::dynamics::SpringCoefficients;
use rapier3d::prelude::{
    ColliderBuilder, PhysicsWorld, SoftBodyBuilder, SoftBodyCellModel, SoftBodyHandle,
    SoftBodyMaterial,
};
use ultimate_engine_core::geometry::PolyMesh;
use ultimate_engine_core::{
    Aabb, Asset, AssetId, Body, BodyKind, Geometry, MeshCache, NodeId, Pin,
};

/// Particles per cloth side at most.
const CLOTH_LIMIT: usize = 56;
const ROPE_LIMIT: usize = 120;

/// How a soft body becomes a mesh.
enum Look {
    /// Particles joined by the body's boundary triangles, so tears show.
    Surface,
    /// The original surface carried by the jelly's cells.
    Skin(Vec<[u32; 3]>),
    Tube {
        radius: f32,
    },
}

pub struct Deformable {
    pub node: NodeId,
    pub asset: AssetId,
    handle: SoftBodyHandle,
    look: Look,
    kind: BodyKind,
}

/// The surface of a shape in world space, with shared corners merged.
pub fn welded(asset: &Asset, world: Mat4, cache: &mut MeshCache) -> (Vec<Vec3>, Vec<[u32; 3]>) {
    let mesh = cache.get(asset, 2);
    let mut points = Vec::new();
    let mut lookup: HashMap<[i64; 3], u32> = HashMap::new();
    let remap: Vec<u32> = mesh
        .positions
        .iter()
        .map(|&p| {
            let p = world.transform_point3(p);
            let key = (p * 2000.0).round().as_i64vec3().to_array();
            *lookup.entry(key).or_insert_with(|| {
                points.push(p);
                points.len() as u32 - 1
            })
        })
        .collect();
    let triangles = mesh
        .indices
        .as_chunks::<3>()
        .0
        .iter()
        .map(|t| t.map(|i| remap[i as usize]))
        .filter(|[a, b, c]| a != b && b != c && a != c)
        .collect();
    (points, triangles)
}

fn pinned(points: &[Vec3], pin: Pin) -> Vec<u32> {
    let bounds = Aabb::from_points(points.iter().copied());
    if bounds.is_empty() {
        return Vec::new();
    }
    let size = bounds.size();
    let eps = size.max_element() * 1e-3 + 1e-4;
    let pick = |test: &dyn Fn(Vec3) -> bool| {
        (0..points.len() as u32)
            .filter(|&i| test(points[i as usize]))
            .collect::<Vec<_>>()
    };
    let flat = size.y < size.x.max(size.z) * 0.05;
    match pin {
        Pin::None => Vec::new(),
        Pin::Left => pick(&|p| p.x < bounds.min.x + eps),
        Pin::Top if flat => pick(&|p| p.z < bounds.min.z + eps),
        Pin::Top => pick(&|p| p.y > bounds.max.y - eps),
        Pin::Edges => pick(&|p| {
            let edge = |v: f32, lo: f32, hi: f32, len: f32| {
                len > eps * 10.0 && (v < lo + eps || v > hi - eps)
            };
            edge(p.x, bounds.min.x, bounds.max.x, size.x)
                || edge(p.z, bounds.min.z, bounds.max.z, size.z)
                || (!flat && edge(p.y, bounds.min.y, bounds.max.y, size.y))
        }),
        Pin::Corners => {
            let mut corners: Vec<u32> = bounds
                .corners()
                .iter()
                .filter_map(|&corner| {
                    (0..points.len() as u32).min_by(|&a, &b| {
                        points[a as usize]
                            .distance_squared(corner)
                            .total_cmp(&points[b as usize].distance_squared(corner))
                    })
                })
                .collect();
            corners.sort_unstable();
            corners.dedup();
            corners
        }
        Pin::Ends => {
            let last = points.len().saturating_sub(1) as u32;
            vec![0, last]
        }
    }
}

struct Settings {
    node: NodeId,
    friction: f32,
    tear: f32,
}

fn finish(
    mut builder: SoftBodyBuilder,
    mass: f32,
    pins: Vec<u32>,
    settings: &Settings,
    material: SoftBodyMaterial,
) -> SoftBodyBuilder {
    let count = builder.particle_positions().len().max(1);
    builder = builder
        .particle_mass(mass.max(1e-3) / count as f32)
        .pinned_particles(pins)
        .material(material)
        .can_sleep(false)
        .user_data(u128::from(settings.node.0));
    let radius = builder.particle_radius;
    builder = builder.surface_collider(
        ColliderBuilder::ball(radius)
            .density(0.0)
            .friction(settings.friction)
            .user_data(u128::from(settings.node.0)),
    );
    if settings.tear > 0.0 {
        builder = builder.tear_strain(settings.tear);
    }
    builder
}

fn softness(frequency: f32) -> SpringCoefficients<f32> {
    SpringCoefficients::new(frequency, 1.0)
}

fn cloth_material(stiffness: f32) -> SoftBodyMaterial {
    SoftBodyMaterial {
        edge_softness: softness(25.0 + 60.0 * stiffness),
        bend_softness: softness(0.5 + 30.0 * stiffness * stiffness),
        deformation_damping: 0.0,
        ..SoftBodyMaterial::default()
    }
}

/// What to build from: the node's shape as authored, in world space.
pub struct Source<'a> {
    pub node: NodeId,
    pub asset: &'a Asset,
    pub world: Mat4,
    pub body: Body,
}

pub struct Built {
    pub deformable: Deformable,
    /// The private shape that shows the body, in world space.
    pub geometry: Geometry,
}

/// Creates the soft body and the shape it is shown with.
pub fn build(
    physics: &mut PhysicsWorld,
    source: &Source,
    shown: AssetId,
    cache: &mut MeshCache,
) -> Result<Built, String> {
    let body = source.body;
    let settings = Settings {
        node: source.node,
        friction: body.friction,
        tear: body.tear,
    };
    let (builder, look) = match body.kind {
        BodyKind::Cloth => cloth(source, &settings, cache)?,
        BodyKind::Soft => jelly(source, &settings, cache)?,
        BodyKind::Rope => rope(source, &settings)?,
        _ => return Err("not a soft body".into()),
    };
    let handle = physics.insert_soft_body(builder);
    let deformable = Deformable {
        node: source.node,
        asset: shown,
        handle,
        look,
        kind: body.kind,
    };
    let geometry = deformable
        .geometry(physics)
        .ok_or("the shape has no surface")?;
    Ok(Built {
        deformable,
        geometry,
    })
}

fn cloth(
    source: &Source,
    settings: &Settings,
    cache: &mut MeshCache,
) -> Result<(SoftBodyBuilder, Look), String> {
    let body = source.body;
    let material = cloth_material(body.stiffness);
    let (builder, area) = match &source.asset.geometry {
        // Flat sheets become an even grid, which folds far better than the
        // two triangles of a plane.
        Geometry::Plane { size, .. } if source.asset.modifiers.is_empty() => {
            let corner = |x: f32, z: f32| {
                source
                    .world
                    .transform_point3(Vec3::new(size.x * x, 0.0, size.y * z))
            };
            let origin = corner(-0.5, -0.5);
            let (u, v) = (corner(0.5, -0.5) - origin, corner(-0.5, 0.5) - origin);
            let cell = (u.length().max(v.length()) / 28.0).max(0.055);
            let count = |length: f32| ((length / cell).ceil() as usize + 1).clamp(2, CLOTH_LIMIT);
            let (nu, nv) = (count(u.length()), count(v.length()));
            let builder =
                SoftBodyBuilder::cloth(origin, u / (nu - 1) as f32, v / (nv - 1) as f32, nu, nv)
                    .particle_radius((cell * 0.25).max(0.012));
            (builder, u.cross(v).length())
        }
        _ => {
            let (points, triangles) = welded(source.asset, source.world, cache);
            if points.len() > CLOTH_LIMIT * CLOTH_LIMIT {
                return Err("too many vertices for cloth; use a simpler shape".into());
            }
            let area: f32 = triangles
                .iter()
                .map(|t| {
                    let [a, b, c] = t.map(|i| points[i as usize]);
                    (b - a).cross(c - a).length() * 0.5
                })
                .sum();
            let builder = SoftBodyBuilder::trimesh(points, triangles)
                .ok_or("the shape has no surface")?
                .shape_matching(false);
            let radius = builder.particle_radius.clamp(0.012, 0.03);
            (builder.particle_radius(radius), area)
        }
    };
    let mass = if body.mass > 0.0 {
        body.mass
    } else {
        area * 0.4
    };
    let pins = pinned(builder.particle_positions(), body.pin);
    // Loose sheets fold onto themselves; hung ones rarely do, and checking
    // costs a lot.
    let folds = pins.is_empty();
    let builder = finish(builder, mass, pins, settings, material).self_contacts(folds);
    Ok((builder, Look::Surface))
}

/// Splits triangles until no edge is longer than `limit`, so a surface has
/// enough points to bend.
fn refine(points: &mut Vec<Vec3>, triangles: &mut Vec<[u32; 3]>, limit: f32) {
    for _ in 0..6 {
        let long = |a: u32, b: u32, points: &[Vec3]| {
            points[a as usize].distance(points[b as usize]) > limit
        };
        if !triangles
            .iter()
            .any(|&[a, b, c]| long(a, b, points) || long(b, c, points) || long(c, a, points))
            || triangles.len() > 4000
        {
            return;
        }
        let mut middles: HashMap<(u32, u32), u32> = HashMap::new();
        let mut middle = |a: u32, b: u32, points: &mut Vec<Vec3>| {
            *middles.entry((a.min(b), a.max(b))).or_insert_with(|| {
                points.push((points[a as usize] + points[b as usize]) * 0.5);
                points.len() as u32 - 1
            })
        };
        *triangles = triangles
            .iter()
            .flat_map(|&[a, b, c]| {
                let ab = middle(a, b, points);
                let bc = middle(b, c, points);
                let ca = middle(c, a, points);
                [[a, ab, ca], [ab, b, bc], [ca, bc, c], [ab, bc, ca]]
            })
            .collect();
    }
}

fn jelly(
    source: &Source,
    settings: &Settings,
    cache: &mut MeshCache,
) -> Result<(SoftBodyBuilder, Look), String> {
    let body = source.body;
    let (mut points, mut triangles) = welded(source.asset, source.world, cache);
    let bounds = Aabb::from_points(points.iter().copied());
    if bounds.is_empty() {
        return Err("the shape has no surface".into());
    }
    let size = bounds.size();
    let mass = if body.mass > 0.0 {
        body.mass
    } else {
        size.x * size.y * size.z * 80.0
    };
    let cell = (size.max_element() / 4.0).max(0.05);
    refine(&mut points, &mut triangles, cell * 1.2);
    let material = SoftBodyMaterial {
        young_modulus: 3.0e3 * 100f32.powf(body.stiffness),
        poisson_ratio: 0.4,
        elastic_damping_ratio: 0.3,
        ..SoftBodyMaterial::default()
    };
    let pins = |positions: &[Vec3]| match body.pin {
        Pin::None => Vec::new(),
        pin => pinned(positions, pin),
    };
    if let Some(builder) = SoftBodyBuilder::volumetric_skinned(&points, &triangles, cell) {
        // Contacts use the visible surface, not the coarser cells around it.
        let builder = builder
            .cell_model(SoftBodyCellModel::Corotational)
            .skin_collision(true)
            .particle_radius(0.02);
        let pins = pins(builder.particle_positions());
        let builder = finish(builder, mass, pins, settings, material);
        return Ok((builder, Look::Skin(triangles)));
    }
    // Open surfaces are inflated like a balloon instead.
    let builder = SoftBodyBuilder::trimesh(points, triangles)
        .ok_or("the shape has no surface")?
        .volume_preservation(true);
    let pins = pins(builder.particle_positions());
    let builder = finish(builder, mass, pins, settings, material);
    Ok((builder, Look::Surface))
}

fn rope(source: &Source, settings: &Settings) -> Result<(SoftBodyBuilder, Look), String> {
    let Geometry::Tube { path, radius } = &source.asset.geometry else {
        return Err("ropes are made from a tube".into());
    };
    let points: Vec<Vec3> = path
        .iter()
        .map(|&p| source.world.transform_point3(p))
        .collect();
    let radius = radius * source.world.x_axis.truncate().length();
    let length: f32 = points.windows(2).map(|w| w[0].distance(w[1])).sum();
    let spacing = (length / (ROPE_LIMIT - 1) as f32)
        .max(radius * 2.0)
        .max(0.02);
    let mut particles = vec![points[0]];
    for segment in points.windows(2) {
        let steps = (segment[0].distance(segment[1]) / spacing).ceil().max(1.0) as usize;
        particles.extend((1..=steps).map(|i| segment[0].lerp(segment[1], i as f32 / steps as f32)));
    }
    if particles.len() > 256 {
        return Err("the rope has too many bends".into());
    }
    let count = particles.len() as u32;
    let edges: Vec<[u32; 2]> = (1..count).map(|i| [i - 1, i]).collect();
    let bends = (2..count).map(|i| [i - 2, i]).collect();
    let builder = SoftBodyBuilder::new(particles)
        .particle_radius(radius.max(0.01))
        .wire(edges.clone())
        .edges(edges)
        .bend_edges(bends);
    let body = source.body;
    let mass = if body.mass > 0.0 {
        body.mass
    } else {
        length * 0.5
    };
    let material = SoftBodyMaterial {
        edge_softness: softness(120.0),
        bend_softness: softness(0.3 + 20.0 * body.stiffness * body.stiffness),
        ..SoftBodyMaterial::default()
    };
    let pins = pinned(builder.particle_positions(), body.pin);
    let builder = finish(builder, mass, pins, settings, material);
    Ok((builder, Look::Tube { radius }))
}

impl Deformable {
    /// Every piece left of the body; tearing splits it.
    fn pieces<'a>(
        &'a self,
        physics: &'a PhysicsWorld,
    ) -> impl Iterator<Item = &'a rapier3d::prelude::SoftBody> + 'a {
        let user = u128::from(self.node.0);
        physics
            .soft_bodies
            .iter()
            .filter(move |(h, b)| *h == self.handle || b.user_data == user)
            .map(|(_, b)| b)
    }

    /// The current shape in world space.
    pub fn geometry(&self, physics: &PhysicsWorld) -> Option<Geometry> {
        if let Look::Tube { radius } = self.look {
            let body = physics.soft_bodies.get(self.handle)?;
            return Some(Geometry::Tube {
                path: body.particle_positions().collect(),
                radius,
            });
        }
        let mut mesh = PolyMesh::default();
        for body in self.pieces(physics) {
            let base = mesh.positions.len() as u32;
            let faces: &[[u32; 3]] = match &self.look {
                Look::Skin(triangles) => {
                    let skin = body.meshes().find(|m| m.is_skinned())?;
                    mesh.positions.extend(skin.vertex_positions(body));
                    triangles
                }
                _ => {
                    mesh.positions.extend(body.particle_positions());
                    body.boundary()
                }
            };
            mesh.faces
                .extend(faces.iter().map(|f| f.map(|i| base + i).to_vec()));
        }
        mesh.faces
            .iter()
            .all(|f| f.iter().all(|&i| (i as usize) < mesh.positions.len()))
            .then_some(Geometry::Mesh { mesh })
    }

    /// Smoothing angle for the shown mesh.
    pub fn smooth_angle(&self) -> f32 {
        match self.kind {
            BodyKind::Cloth => 100.0,
            _ => 50.0,
        }
    }

    /// Drags the particles towards the wind, with a little turbulence so flags
    /// flutter.
    pub fn blow(&self, physics: &mut PhysicsWorld, wind: Vec3, time: f32, dt: f32) {
        if self.kind == BodyKind::Soft || wind == Vec3::ZERO {
            return;
        }
        let Some(body) = physics.soft_bodies.get_mut(self.handle) else {
            return;
        };
        let strength = wind.length();
        for i in 0..body.num_particles() {
            // Pinned particles would move at whatever velocity they are given.
            if body.particles()[i].is_pinned() {
                continue;
            }
            let p = body.particle_position(i);
            let gust = Vec3::new(
                (time * 3.1 + p.y * 2.3 + p.z * 1.7).sin(),
                (time * 4.3 + p.x * 2.9).sin() * 0.5,
                (time * 3.7 + p.x * 1.9 + p.y * 3.1).sin(),
            ) * (strength * 0.25);
            let v = body.particle_velocity(i);
            let push = (wind + gust - v) * (1.5 * dt).min(1.0);
            body.set_particle_velocity(i, v + push);
        }
    }
}
