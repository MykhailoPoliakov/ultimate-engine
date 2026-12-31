//! Physics checks on the GPU. Each skips when there is no adapter.

use glam::Vec3;
use ultimate_engine_core::{
    Asset, Command, Environment, Geometry, Light, Material, Node, NodeId, NodeKind, Transform,
    World,
};

use crate::{Headless, TraceSettings, View};

struct Studio {
    world: World,
    next: u64,
}

impl Studio {
    /// A black world: no sky light at all.
    fn dark() -> Self {
        let mut world = World::new("studio");
        let scene = world.default_scene().unwrap();
        world
            .apply(Command::SetSceneInfo {
                scene,
                name: "main".into(),
                environment: Environment {
                    sky_top: [0.0; 3],
                    sky_horizon: [0.0; 3],
                    ambient: 0.0,
                    ..Environment::default()
                },
            })
            .unwrap();
        Self { world, next: 1 }
    }

    fn node(&mut self, kind: NodeKind, material: Option<Material>, transform: Transform) {
        let scene = self.world.default_scene().unwrap();
        let mut node = Node::new(NodeId(self.next), format!("n{}", self.next), kind);
        self.next += 1;
        node.transform = transform;
        if let Some(material) = material {
            node.material = Some(material.id);
            self.world
                .apply(Command::PutMaterial {
                    material: Box::new(material),
                })
                .unwrap();
        }
        self.world
            .apply(Command::PutNode {
                scene,
                node: Box::new(node),
            })
            .unwrap();
    }

    fn mesh(&mut self, geometry: Geometry, material: Material, position: Vec3) {
        let asset = Asset::new("shape", geometry);
        let kind = NodeKind::Mesh { asset: asset.id };
        self.world
            .apply(Command::PutAsset {
                asset: Box::new(asset),
            })
            .unwrap();
        self.node(kind, Some(material), Transform::from_position(position));
    }

    fn light(&mut self, light: Light, position: Vec3) {
        self.node(
            NodeKind::Light(light),
            None,
            Transform::from_position(position),
        );
    }

    /// Mean linear radiance of every pixel, and the raw pixels.
    fn render(
        &self,
        gpu: &mut Headless,
        view: View,
        settings: TraceSettings,
        size: u32,
        samples: u32,
    ) -> Vec<[f32; 3]> {
        let scene = self
            .world
            .scene(self.world.default_scene().unwrap())
            .unwrap();
        gpu.trace(
            &self.world,
            &[(scene, view)],
            &settings,
            size,
            size,
            samples,
            |_, _| true,
        )
        .unwrap();
        gpu.traced_hdr().unwrap()
    }
}

fn matte(color: f32) -> Material {
    let mut m = Material::new(format!("matte_{color}"), [color; 3]);
    m.roughness = 1.0;
    // No specular reflection at normal incidence.
    m.ior = 1.0;
    m
}

fn mean(pixels: &[[f32; 3]]) -> f32 {
    pixels
        .iter()
        .map(|p| (p[0] + p[1] + p[2]) / 3.0)
        .sum::<f32>()
        / pixels.len() as f32
}

fn centre(pixels: &[[f32; 3]], size: u32) -> f32 {
    let mut values = Vec::new();
    for y in size / 2 - 2..size / 2 + 2 {
        for x in size / 2 - 2..size / 2 + 2 {
            values.push(pixels[(y * size + x) as usize]);
        }
    }
    mean(&values)
}

fn exact() -> TraceSettings {
    TraceSettings {
        denoise: false,
        clamp: 0.0,
        caustics: true,
        ..TraceSettings::default()
    }
}

macro_rules! gpu {
    () => {
        match Headless::new() {
            Ok(gpu) => gpu,
            Err(e) => {
                eprintln!("skipping: {e}");
                return;
            }
        }
    };
}

/// In a uniform white environment a white object must vanish: it reflects
/// exactly as much light as it receives.
#[test]
fn white_furnace_keeps_energy_for_every_material() {
    let mut gpu = gpu!();
    let settings = TraceSettings {
        uniform_sky: Some([1.0; 3]),
        bounces: 16,
        ..exact()
    };
    let surface = |name: &str, metallic: f32, roughness: f32, transmission: f32, coat: f32| {
        let mut m = Material::new(name, [1.0; 3]);
        m.metallic = metallic;
        m.roughness = roughness;
        m.transmission = transmission;
        m.coat = coat;
        m
    };
    let view = View::look_at(Vec3::new(0.0, 0.0, 4.0), Vec3::ZERO, 30.0);
    for (material, tolerance) in [
        (surface("plastic", 0.0, 0.5, 0.0, 0.0), 0.04),
        (surface("chalk", 0.0, 1.0, 0.0, 0.0), 0.04),
        (surface("mirror", 1.0, 0.0, 0.0, 0.0), 0.02),
        (surface("rough_metal", 1.0, 0.8, 0.0, 0.0), 0.08),
        (surface("lacquer", 0.0, 0.6, 0.0, 1.0), 0.06),
        (surface("glass", 0.0, 0.0, 1.0, 0.0), 0.03),
    ] {
        let name = material.name.clone();
        let mut studio = Studio::dark();
        studio.mesh(Geometry::Sphere { radius: 1.0 }, material, Vec3::ZERO);
        let pixels = studio.render(&mut gpu, view, settings, 32, 256);
        let value = centre(&pixels, 32);
        assert!(
            (value - 1.0).abs() < tolerance,
            "{name}: {value} instead of 1"
        );
    }
}

#[test]
fn point_and_sun_light_match_the_formulas() {
    let mut gpu = gpu!();
    let view = View::look_at(Vec3::new(0.0, 6.0, 0.0), Vec3::ZERO, 20.0);
    // Linear 0.5 written as sRGB.
    let grey = matte(0.735_357);
    let floor = Geometry::Plane {
        size: glam::Vec2::splat(20.0),
        segments: 1,
    };

    let mut studio = Studio::dark();
    studio.mesh(floor.clone(), grey.clone(), Vec3::ZERO);
    let mut light = Light::point();
    light.color = [1.0; 3];
    light.intensity = 4.0;
    light.range = 0.0;
    light.size = Some(0.0);
    studio.light(light, Vec3::new(0.0, 2.0, 0.0));
    let value = centre(&studio.render(&mut gpu, view, exact(), 32, 64), 32);
    // albedo / pi * (intensity * pi) / distance²
    assert!((value - 0.5).abs() < 0.03, "point light gave {value}");

    let mut studio = Studio::dark();
    studio.mesh(floor, grey, Vec3::ZERO);
    let mut sun = Light::sun();
    sun.color = [1.0; 3];
    sun.intensity = 2.0;
    studio.light(sun, Vec3::new(0.0, 3.0, 0.0));
    let value = centre(&studio.render(&mut gpu, view, exact(), 32, 64), 32);
    let expected = 0.5 / std::f32::consts::PI * 2.0;
    assert!(
        (value - expected).abs() < 0.02,
        "sun gave {value}, not {expected}"
    );
}

/// Sampling lights directly and hitting them by chance are two estimates of the
/// same integral, so they must agree.
#[test]
fn light_sampling_agrees_with_brute_force() {
    let mut gpu = gpu!();
    let mut studio = Studio::dark();
    let floor = Geometry::Plane {
        size: glam::Vec2::splat(8.0),
        segments: 1,
    };
    let mut glossy = Material::new("glossy", [0.8; 3]);
    glossy.roughness = 0.3;
    studio.mesh(floor, glossy, Vec3::ZERO);
    studio.mesh(Geometry::Sphere { radius: 0.5 }, matte(0.8), Vec3::Y * 0.5);
    let mut glow = Material::new("glow", [1.0, 0.8, 0.6]);
    glow.emissive = 4.0;
    let panel = Geometry::Box {
        size: Vec3::new(1.5, 0.05, 1.0),
        bevel: 0.0,
    };
    studio.mesh(panel, glow, Vec3::new(-1.5, 2.0, 0.0));
    let mut lamp = Light::point();
    lamp.size = Some(0.4);
    lamp.range = 0.0;
    lamp.intensity = 3.0;
    studio.light(lamp, Vec3::new(1.5, 1.5, 0.5));
    let mut sun = Light::sun();
    sun.size = Some(30.0);
    sun.intensity = 1.0;
    studio.light(sun, Vec3::new(0.0, 4.0, 0.0));

    let view = View::look_at(Vec3::new(0.0, 3.0, 4.5), Vec3::new(0.0, 0.3, 0.0), 45.0);
    let guided = mean(&studio.render(&mut gpu, view, exact(), 32, 1024));
    let brute = mean(&studio.render(
        &mut gpu,
        view,
        TraceSettings {
            next_event: false,
            ..exact()
        },
        32,
        8192,
    ));
    assert!(guided > 0.05, "the scene is lit: {guided}");
    assert!(
        (guided - brute).abs() / brute < 0.03,
        "guided {guided} against brute force {brute}"
    );
}

#[test]
fn denoising_brings_a_noisy_picture_closer_to_the_truth() {
    let mut gpu = gpu!();
    let mut studio = Studio::dark();
    let mut white = Material::new("white", [0.8; 3]);
    white.roughness = 0.8;
    let floor = Geometry::Plane {
        size: glam::Vec2::splat(8.0),
        segments: 1,
    };
    studio.mesh(floor, white.clone(), Vec3::ZERO);
    studio.mesh(Geometry::Sphere { radius: 0.7 }, white, Vec3::Y * 0.7);
    let mut lamp = Light::point();
    lamp.size = Some(0.6);
    lamp.intensity = 6.0;
    studio.light(lamp, Vec3::new(1.5, 2.5, 1.0));
    let view = View::look_at(Vec3::new(0.0, 2.5, 4.0), Vec3::new(0.0, 0.4, 0.0), 45.0);
    let error = |a: &[[f32; 3]], b: &[[f32; 3]]| {
        a.iter()
            .zip(b)
            .map(|(x, y)| (x[0] - y[0]).powi(2).min(1.0))
            .sum::<f32>()
    };
    let reference = studio.render(&mut gpu, view, exact(), 64, 2048);
    let noisy = studio.render(&mut gpu, view, exact(), 64, 4);
    let settings = TraceSettings {
        denoise: true,
        ..exact()
    };
    let clean = studio.render(&mut gpu, view, settings, 64, 4);
    let (before, after) = (error(&noisy, &reference), error(&clean, &reference));
    assert!(after < before * 0.5, "denoised {after}, noisy {before}");
    // Converged pictures are left alone.
    let settled = studio.render(&mut gpu, view, settings, 64, 2048);
    assert!(error(&settled, &reference) < before * 0.05);
}
