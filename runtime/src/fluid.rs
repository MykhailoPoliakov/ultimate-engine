//! Liquids: position based fluids (Macklin and Müller 2013) pushed out of and
//! pushing back on the rigid world, shown as a smooth surface.

use std::collections::HashMap;
use std::f32::consts::PI;

use glam::{IVec3, Vec3};
use rapier3d::prelude::{PhysicsWorld, RigidBodyHandle};
use rayon::prelude::*;
use ultimate_engine_core::geometry::PolyMesh;
use ultimate_engine_core::{Aabb, AssetId, NodeId};

use crate::contact::Obstacles;

pub const PARTICLE_LIMIT: usize = 3000;
const SUBSTEPS: u32 = 3;
const ITERATIONS: u32 = 3;
const DENSITY: f32 = 1000.0;
/// Cells per axis of the surface grid at most.
const GRID_LIMIT: i32 = 96;

/// An impulse a particle gave a rigid body.
pub struct Push {
    body: RigidBodyHandle,
    impulse: Vec3,
    point: Vec3,
}

pub fn push(physics: &mut PhysicsWorld, pushes: Vec<Push>) {
    for p in pushes {
        if let Some(body) = physics.bodies.get_mut(p.body)
            && body.is_dynamic()
        {
            // A light object cannot be thrown around by one particle.
            let limit = body.mass() * 0.05;
            body.apply_impulse_at_point(p.impulse.clamp_length_max(limit), p.point, true);
        }
    }
}

pub struct Fluid {
    pub node: NodeId,
    pub asset: AssetId,
    positions: Vec<Vec3>,
    velocities: Vec<Vec3>,
    spacing: f32,
    /// Kernel radius.
    h: f32,
    rest: f32,
}

fn poly6(r2: f32, h: f32) -> f32 {
    let d = h * h - r2;
    if d <= 0.0 {
        return 0.0;
    }
    315.0 / (64.0 * PI * h.powi(9)) * d * d * d
}

fn spiky_gradient(offset: Vec3, h: f32) -> Vec3 {
    let r = offset.length();
    if r >= h || r < 1e-6 {
        return Vec3::ZERO;
    }
    offset * (-45.0 / (PI * h.powi(6)) * (h - r) * (h - r) / r)
}

fn neighbours(positions: &[Vec3], h: f32) -> Vec<Vec<u32>> {
    let cell = |p: Vec3| (p / h).floor().as_ivec3();
    let mut grid: HashMap<IVec3, Vec<u32>> = HashMap::new();
    for (i, &p) in positions.iter().enumerate() {
        grid.entry(cell(p)).or_default().push(i as u32);
    }
    positions
        .par_iter()
        .enumerate()
        .map(|(i, &p)| {
            let c = cell(p);
            let mut near = Vec::with_capacity(32);
            for x in -1..=1 {
                for y in -1..=1 {
                    for z in -1..=1 {
                        if let Some(list) = grid.get(&(c + IVec3::new(x, y, z))) {
                            near.extend(list.iter().copied().filter(|&j| {
                                j as usize != i && positions[j as usize].distance_squared(p) < h * h
                            }));
                        }
                    }
                }
            }
            near
        })
        .collect()
}

impl Fluid {
    /// Fills `bounds` with particles wherever `inside` says the shape is.
    pub fn new(
        node: NodeId,
        asset: AssetId,
        bounds: Aabb,
        inside: impl Fn(Vec3) -> bool,
    ) -> Result<Self, String> {
        let size = bounds.size();
        let volume = size.x * size.y * size.z;
        if bounds.is_empty() || volume <= 0.0 {
            return Err("liquid needs a shape with volume".into());
        }
        let spacing = (volume / (PARTICLE_LIMIT as f32 * 0.8)).cbrt().max(0.05);
        let count = (size / spacing).floor().as_ivec3().max(IVec3::ONE);
        let start = bounds.center() - (count - IVec3::ONE).as_vec3() * spacing * 0.5;
        let mut positions = Vec::new();
        for y in 0..count.y {
            for x in 0..count.x {
                for z in 0..count.z {
                    // A slight stagger keeps columns from stacking exactly.
                    let jitter = Vec3::new(
                        ((x * 7 + y * 3 + z) % 5) as f32 - 2.0,
                        0.0,
                        ((x + y * 5 + z * 3) % 5) as f32 - 2.0,
                    ) * (spacing * 0.01);
                    let p = start + IVec3::new(x, y, z).as_vec3() * spacing + jitter;
                    if inside(p) && positions.len() < PARTICLE_LIMIT {
                        positions.push(p);
                    }
                }
            }
        }
        if positions.is_empty() {
            return Err("the shape is too small for liquid".into());
        }
        let h = spacing * 2.0;
        // Density of an endless lattice at this spacing.
        let mut rest = 0.0;
        for x in -2..=2 {
            for y in -2..=2 {
                for z in -2..=2 {
                    let r2 = IVec3::new(x, y, z).as_vec3().length_squared() * spacing * spacing;
                    rest += poly6(r2, h);
                }
            }
        }
        Ok(Self {
            node,
            asset,
            velocities: vec![Vec3::ZERO; positions.len()],
            positions,
            spacing,
            h,
            rest,
        })
    }

    pub fn positions(&self) -> &[Vec3] {
        &self.positions
    }

    fn particle_mass(&self) -> f32 {
        DENSITY * self.spacing.powi(3)
    }

    /// How far around obstacles particles look for them.
    pub fn reach(&self) -> f32 {
        self.spacing
    }

    /// Moves the liquid against a snapshot of the rigid world and returns the
    /// pushes it gave back, for [`push`].
    pub fn step(&mut self, obstacles: &Obstacles, gravity: Vec3, dt: f32, floor: f32) -> Vec<Push> {
        let dt = dt / SUBSTEPS as f32;
        let mut pushes = Vec::new();
        for _ in 0..SUBSTEPS {
            self.substep(obstacles, gravity, dt, &mut pushes);
        }
        // Liquid that escaped the scene is gone.
        let kept: Vec<usize> = (0..self.positions.len())
            .filter(|&i| self.positions[i].y > floor)
            .collect();
        if kept.len() < self.positions.len() {
            self.positions = kept.iter().map(|&i| self.positions[i]).collect();
            self.velocities = kept.iter().map(|&i| self.velocities[i]).collect();
        }
        pushes
    }

    fn substep(&mut self, obstacles: &Obstacles, gravity: Vec3, dt: f32, pushes: &mut Vec<Push>) {
        let previous = self.positions.clone();
        for (p, v) in self.positions.iter_mut().zip(&mut self.velocities) {
            *v += gravity * dt;
            *p += *v * dt;
        }
        let h = self.h;
        let near = neighbours(&self.positions, h);
        let radius = self.spacing * 0.5;
        let rest = self.rest;
        let mass = self.particle_mass();
        let reference = poly6((0.2 * h).powi(2), h);
        let epsilon = 0.1 / (h * h);
        for iteration in 0..ITERATIONS {
            let lambdas: Vec<f32> = self
                .positions
                .par_iter()
                .zip(&near)
                .map(|(&p, list)| {
                    let mut density = poly6(0.0, h);
                    let mut own = Vec3::ZERO;
                    let mut others = 0.0;
                    for &j in list {
                        let offset = p - self.positions[j as usize];
                        density += poly6(offset.length_squared(), h);
                        let g = spiky_gradient(offset, h) / rest;
                        own += g;
                        others += g.length_squared();
                    }
                    let constraint = (density / rest - 1.0).max(-0.02);
                    -constraint / (own.length_squared() + others + epsilon)
                })
                .collect();
            let moves: Vec<Vec3> = self
                .positions
                .par_iter()
                .enumerate()
                .map(|(i, &p)| {
                    let mut delta = Vec3::ZERO;
                    for &j in &near[i] {
                        let offset = p - self.positions[j as usize];
                        let ratio = poly6(offset.length_squared(), h) / reference;
                        let repel = -0.0005 * h * h * ratio.powi(4);
                        delta +=
                            spiky_gradient(offset, h) * (lambdas[i] + lambdas[j as usize] + repel);
                    }
                    (delta / rest).clamp_length_max(radius)
                })
                .collect();
            let corrected: Vec<(Vec3, Option<Push>)> = moves
                .into_par_iter()
                .enumerate()
                .map(|(i, delta)| {
                    let p = self.positions[i] + delta;
                    let Some(hit) = obstacles.push_out(p, radius, u128::MAX) else {
                        return (p, None);
                    };
                    let back = hit.body.filter(|_| iteration == 0).map(|body| Push {
                        body,
                        impulse: (p - hit.point) * (mass / dt),
                        point: hit.point,
                    });
                    (hit.point, back)
                })
                .collect();
            for (i, (p, back)) in corrected.into_iter().enumerate() {
                self.positions[i] = p;
                pushes.extend(back);
            }
        }
        for i in 0..self.positions.len() {
            let v = (self.positions[i] - previous[i]) / dt;
            self.velocities[i] = v.clamp_length_max(self.h / dt * 0.5);
        }
        // XSPH viscosity: neighbours move together.
        let smoothed: Vec<Vec3> = self
            .velocities
            .par_iter()
            .enumerate()
            .map(|(i, &v)| {
                let p = self.positions[i];
                let drift: Vec3 = near[i]
                    .iter()
                    .map(|&j| {
                        let w = poly6(p.distance_squared(self.positions[j as usize]), h);
                        (self.velocities[j as usize] - v) * (w / rest)
                    })
                    .sum();
                v + drift * 0.05
            })
            .collect();
        self.velocities = smoothed;
    }

    /// The liquid's skin, extracted from the particles with surface nets.
    pub fn surface(&self) -> PolyMesh {
        let mut mesh = PolyMesh::default();
        if self.positions.is_empty() {
            return mesh;
        }
        let reach = self.spacing * 1.3;
        let bounds = Aabb::from_points(self.positions.iter().copied());
        let extent = bounds.size() + reach * 2.0;
        let cell = (self.spacing * 0.7).max(extent.max_element() / (GRID_LIMIT - 3) as f32);
        let origin = bounds.min - reach - Vec3::splat(cell);
        let n = ((extent / cell).ceil().as_ivec3() + 3).min(IVec3::splat(GRID_LIMIT));
        let index = |c: IVec3| (c.x + n.x * (c.y + n.y * c.z)) as usize;
        let mut density = vec![0.0f32; (n.x * n.y * n.z) as usize];
        let r = (reach / cell).ceil() as i32;
        for &p in &self.positions {
            let c = ((p - origin) / cell).round().as_ivec3();
            for z in (c.z - r).max(0)..=(c.z + r).min(n.z - 1) {
                for y in (c.y - r).max(0)..=(c.y + r).min(n.y - 1) {
                    for x in (c.x - r).max(0)..=(c.x + r).min(n.x - 1) {
                        let q = origin + IVec3::new(x, y, z).as_vec3() * cell;
                        let w = 1.0 - q.distance_squared(p) / (reach * reach);
                        if w > 0.0 {
                            density[index(IVec3::new(x, y, z))] += w * w * w;
                        }
                    }
                }
            }
        }
        const ISO: f32 = 0.5;
        let corner = |i: usize| IVec3::new((i & 1) as i32, (i >> 1 & 1) as i32, (i >> 2) as i32);
        let mut vertex = vec![u32::MAX; density.len()];
        for z in 0..n.z - 1 {
            for y in 0..n.y - 1 {
                for x in 0..n.x - 1 {
                    let base = IVec3::new(x, y, z);
                    let values: [f32; 8] =
                        std::array::from_fn(|i| density[index(base + corner(i))]);
                    let inside = values.iter().filter(|&&v| v >= ISO).count();
                    if inside == 0 || inside == 8 {
                        continue;
                    }
                    let mut sum = Vec3::ZERO;
                    let mut crossings = 0.0;
                    for i in 0..8 {
                        for bit in [1, 2, 4] {
                            let j = i | bit;
                            if i & bit != 0 || (values[i] >= ISO) == (values[j] >= ISO) {
                                continue;
                            }
                            let t = (ISO - values[i]) / (values[j] - values[i]);
                            sum += corner(i).as_vec3().lerp(corner(j).as_vec3(), t);
                            crossings += 1.0;
                        }
                    }
                    let p = origin + (base.as_vec3() + sum / crossings) * cell;
                    vertex[index(base)] = mesh.push_vertex(p);
                }
            }
        }
        // Each grid edge crossing the surface joins the four cells around it.
        for axis in 0..3 {
            let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
            let unit = |a: usize| {
                let mut p = IVec3::ZERO;
                p[a] = 1;
                p
            };
            for z in 0..n.z - 1 {
                for y in 0..n.y - 1 {
                    for x in 0..n.x - 1 {
                        let at = IVec3::new(x, y, z);
                        if at[u] == 0 || at[v] == 0 {
                            continue;
                        }
                        let inside = density[index(at)] >= ISO;
                        if inside == (density[index(at + unit(axis))] >= ISO) {
                            continue;
                        }
                        let quad = [at - unit(u) - unit(v), at - unit(v), at, at - unit(u)]
                            .map(|c| vertex[index(c)]);
                        if quad.contains(&u32::MAX) {
                            continue;
                        }
                        let mut face = quad.to_vec();
                        if !inside {
                            face.reverse();
                        }
                        mesh.faces.push(face);
                    }
                }
            }
        }
        smooth(&mut mesh, 2);
        mesh
    }
}

/// Moves each vertex towards its neighbours, evening out the lumps left by
/// single particles.
fn smooth(mesh: &mut PolyMesh, passes: u32) {
    for _ in 0..passes {
        let mut sum = vec![(Vec3::ZERO, 0.0); mesh.positions.len()];
        for face in &mesh.faces {
            for (k, &a) in face.iter().enumerate() {
                let b = face[(k + 1) % face.len()];
                sum[a as usize].0 += mesh.positions[b as usize];
                sum[a as usize].1 += 1.0;
            }
        }
        for (p, (total, count)) in mesh.positions.iter_mut().zip(sum) {
            if count > 0.0 {
                *p = p.lerp(total / count, 0.6);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn surfaces_are_closed_and_face_outwards() {
        let bounds = Aabb::new(Vec3::ZERO, Vec3::splat(0.5));
        let fluid = Fluid::new(NodeId(1), AssetId::new(), bounds, |_| true).unwrap();
        let mesh = fluid.surface();
        let mut uses: HashMap<(u32, u32), i32> = HashMap::new();
        let mut volume = 0.0;
        for face in &mesh.faces {
            for (k, &a) in face.iter().enumerate() {
                let b = face[(k + 1) % face.len()];
                *uses.entry((a.min(b), a.max(b))).or_default() += if a < b { 1 } else { -1 };
            }
            let [a, b, c, d] = [0, 1, 2, 3].map(|i| mesh.positions[face[i] as usize]);
            volume += a.dot(b.cross(c)) / 6.0 + a.dot(c.cross(d)) / 6.0;
        }
        assert!(uses.values().all(|&n| n == 0), "open surface");
        // Outward faces give a positive volume, close to what was filled.
        assert!(volume > 0.1 && volume < 0.3, "volume {volume}");
    }
}
