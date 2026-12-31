//! Particle emitters: a pool of small balls sprayed from a node, bouncing off
//! solid things.

use glam::{Quat, Vec3};
use rapier3d::prelude::PhysicsWorld;
use ultimate_engine_core::{Emitter, NodeId};

use crate::contact::Obstacles;

#[derive(Clone, Copy, Default)]
struct Particle {
    position: Vec3,
    velocity: Vec3,
    /// Seconds left; dead at 0.
    left: f32,
}

pub struct Spray {
    pub source: NodeId,
    settings: Emitter,
    /// Scene nodes that show the particles, one each.
    pub pool: Vec<NodeId>,
    particles: Vec<Particle>,
    carry: f32,
    next: usize,
    seed: u64,
}

impl Spray {
    pub fn new(source: NodeId, settings: Emitter, pool: Vec<NodeId>) -> Self {
        Self {
            source,
            settings,
            particles: vec![Particle::default(); pool.len()],
            pool,
            carry: 0.0,
            next: 0,
            seed: source.0.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1,
        }
    }

    fn random(&mut self) -> f32 {
        // xorshift64*, so every run of a scene is the same.
        self.seed ^= self.seed >> 12;
        self.seed ^= self.seed << 25;
        self.seed ^= self.seed >> 27;
        (self.seed.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 40) as f32 / (1u64 << 24) as f32
    }

    fn launch(&mut self, origin: Vec3, rotation: Quat) {
        if self.pool.is_empty() {
            return;
        }
        let spread = self.settings.spread.to_radians();
        let z = 1.0 - self.random() * (1.0 - spread.cos());
        let phi = self.random() * std::f32::consts::TAU;
        let r = (1.0 - z * z).max(0.0).sqrt();
        let direction = rotation * Vec3::new(r * phi.cos(), z, r * phi.sin());
        let speed = self.settings.speed * (0.8 + 0.4 * self.random());
        self.particles[self.next] = Particle {
            position: origin,
            velocity: direction * speed,
            left: self.settings.life * (0.8 + 0.2 * self.random()),
        };
        self.next = (self.next + 1) % self.pool.len();
    }

    /// Advances every particle; `origin` is `None` once the source is gone.
    pub fn step(
        &mut self,
        physics: &PhysicsWorld,
        source: Option<(Vec3, Quat)>,
        wind: Vec3,
        dt: f32,
    ) {
        if let Some((origin, rotation)) = source {
            self.carry += self.settings.rate * dt;
            while self.carry >= 1.0 {
                self.carry -= 1.0;
                self.launch(origin, rotation);
            }
        }
        let size = self.settings.size;
        let gravity = physics.gravity * self.settings.weight;
        // Light particles drift with the wind.
        let drag = (1.0 - self.settings.weight.abs()).clamp(0.05, 1.0);
        let obstacles = Obstacles::new(physics, size * 2.0);
        let skip = u128::from(self.source.0);
        for particle in &mut self.particles {
            if particle.left <= 0.0 {
                continue;
            }
            particle.left -= dt;
            particle.velocity += gravity * dt;
            particle.velocity += (wind - particle.velocity) * (drag * dt);
            particle.position += particle.velocity * dt;
            if let Some(hit) = obstacles.push_out(particle.position, size, skip) {
                particle.position = hit.point;
                let into = particle.velocity.dot(hit.normal);
                if into < 0.0 {
                    particle.velocity -= hit.normal * into * 1.4;
                    particle.velocity *= 0.85;
                }
            }
        }
    }

    /// Where each pooled node goes, or `None` when its particle is dead.
    pub fn states(&self) -> impl Iterator<Item = (NodeId, Option<(Vec3, f32)>)> + '_ {
        self.pool.iter().zip(&self.particles).map(|(&node, p)| {
            let shrink = (p.left / (self.settings.life * 0.3)).clamp(0.0, 1.0);
            (node, (p.left > 0.0).then_some((p.position, shrink)))
        })
    }

    pub fn alive(&self) -> usize {
        self.particles.iter().filter(|p| p.left > 0.0).count()
    }
}
