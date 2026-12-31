//! Turns a scene into the buffers the path tracer reads. Each mesh gets its own
//! BVH once; objects are instances of those, found through a top level BVH.

use std::collections::HashMap;
use std::sync::Arc;

use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec2, Vec3};
use ultimate_engine_core::{
    Aabb, AssetId, LightKind, Material, MaterialId, MeshCache, NodeKind, Scene, TriMesh, World,
};

use super::bvh::{self, Node};

/// Subdivision used for path traced meshes.
const DETAIL: u8 = 3;
const MAX_LIGHTS: usize = 64;

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct Triangle {
    v0: [f32; 3],
    n0: u32,
    e1: [f32; 3],
    n1: u32,
    e2: [f32; 3],
    n2: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct Instance {
    inverse: [f32; 16],
    root: u32,
    material: u32,
    pad: [u32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct Surface {
    /// Linear colour and metallic.
    base: [f32; 4],
    /// Roughness, transmission, index of refraction, emission.
    params: [f32; 4],
    /// Coat and checker tile size.
    extra: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
pub struct PointLight {
    /// Position and radius.
    position: [f32; 4],
    /// Radiant intensity and reach.
    color: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
pub struct Emitter {
    v0: [f32; 3],
    /// Cumulative probability of picking this triangle or one before it.
    cdf: f32,
    e1: [f32; 3],
    area: f32,
    e2: [f32; 3],
    material: u32,
}

#[derive(Clone, Copy, Debug)]
pub struct Sun {
    /// Towards the sun.
    pub direction: Vec3,
    pub cos_angle: f32,
    /// Irradiance on a surface facing it.
    pub irradiance: [f32; 3],
}

/// A mesh in its own space with its BVH.
pub struct Blas {
    nodes: Vec<Node>,
    triangles: Vec<Triangle>,
    bounds: Aabb,
    /// Corners in BVH order, for sampling emissive meshes.
    corners: Vec<[Vec3; 3]>,
}

pub struct Packed {
    pub nodes: Vec<Node>,
    pub triangles: Vec<Triangle>,
    pub instances: Vec<Instance>,
    pub materials: Vec<Surface>,
    pub lights: Vec<PointLight>,
    pub emitters: Vec<Emitter>,
    pub emitter_weight: f32,
    pub sun: Option<Sun>,
    pub bounds: Aabb,
}

type BlasKey = (AssetId, u64);

/// Mesh hierarchies, rebuilt only when a shape changes.
#[derive(Default)]
pub struct BlasCache {
    meshes: HashMap<BlasKey, Arc<Blas>>,
}

fn linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

pub(crate) fn linear3(c: [f32; 3]) -> [f32; 3] {
    c.map(linear)
}

fn luminance(c: [f32; 3]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

/// Octahedral encoding, two 16 bit values.
fn pack_normal(n: Vec3) -> u32 {
    let n = n / (n.x.abs() + n.y.abs() + n.z.abs()).max(1e-12);
    let mut e = Vec2::new(n.x, n.y);
    if n.z < 0.0 {
        let sign = Vec2::new(1f32.copysign(e.x), 1f32.copysign(e.y));
        e = (Vec2::ONE - Vec2::new(e.y.abs(), e.x.abs())) * sign;
    }
    let pack = |v: f32| (v.clamp(-1.0, 1.0) * 32767.0).round() as i16 as u16 as u32;
    pack(e.x) | (pack(e.y) << 16)
}

fn build_blas(mesh: &TriMesh) -> Blas {
    let corners: Vec<[usize; 3]> = mesh
        .indices
        .as_chunks::<3>()
        .0
        .iter()
        .map(|t| [t[0] as usize, t[1] as usize, t[2] as usize])
        .collect();
    let boxes: Vec<Aabb> = corners
        .iter()
        .map(|t| Aabb::from_points(t.map(|i| mesh.positions[i])))
        .collect();
    let (nodes, order) = bvh::build(&boxes);
    let ordered: Vec<[usize; 3]> = order.iter().map(|&i| corners[i as usize]).collect();
    let triangles = ordered
        .iter()
        .map(|&[a, b, c]| {
            let [p0, p1, p2] = [a, b, c].map(|i| mesh.positions[i]);
            let [n0, n1, n2] = [a, b, c].map(|i| pack_normal(mesh.normals[i]));
            Triangle {
                v0: p0.to_array(),
                n0,
                e1: (p1 - p0).to_array(),
                n1,
                e2: (p2 - p0).to_array(),
                n2,
            }
        })
        .collect();
    Blas {
        bounds: boxes.iter().fold(Aabb::EMPTY, |a, b| a.union(*b)),
        corners: ordered
            .iter()
            .map(|t| t.map(|i| mesh.positions[i]))
            .collect(),
        nodes,
        triangles,
    }
}

fn surface(material: &Material) -> Surface {
    let [r, g, b] = linear3(material.color);
    Surface {
        base: [r, g, b, material.metallic],
        params: [
            material.roughness,
            material.transmission,
            material.ior,
            material.emissive,
        ],
        extra: [material.coat, material.checker, 0.0, 0.0],
    }
}

fn lights(scene: &Scene, packed: &mut Packed) {
    for node in scene.nodes().filter(|n| scene.is_visible(n.id)) {
        let NodeKind::Light(light) = node.kind else {
            continue;
        };
        let matrix = scene.world_matrix(node.id);
        let color = linear3(light.color).map(|c| c * light.intensity);
        match light.kind {
            // Like the rasteriser, only the first sun counts.
            LightKind::Sun if packed.sun.is_none() => {
                let diameter = light.size().clamp(0.01, 90.0);
                packed.sun = Some(Sun {
                    direction: matrix.transform_vector3(Vec3::Y).normalize_or(Vec3::Y),
                    cos_angle: (diameter.to_radians() * 0.5).cos(),
                    irradiance: color,
                });
            }
            LightKind::Point if packed.lights.len() < MAX_LIGHTS => {
                let p = matrix.w_axis.truncate();
                // Matches the rasteriser a few metres from the light.
                let [r, g, b] = color.map(|c| c * std::f32::consts::PI);
                packed.lights.push(PointLight {
                    position: [p.x, p.y, p.z, light.size().max(0.0)],
                    color: [r, g, b, light.range],
                });
            }
            _ => {}
        }
    }
    if packed.sun.is_none() && packed.lights.is_empty() && packed.emitters.is_empty() {
        packed.sun = Some(Sun {
            direction: Vec3::new(0.45, 0.8, 0.35).normalize(),
            cos_angle: (0.27f32.to_radians()).cos(),
            irradiance: [2.6, 2.5, 2.35],
        });
    }
}

impl BlasCache {
    pub fn pack(
        &mut self,
        world: &World,
        scene: &Scene,
        cache: &mut MeshCache,
    ) -> Result<Packed, String> {
        self.meshes
            .retain(|key, _| world.asset(key.0).is_some_and(|a| a.revision() == key.1));
        let fallback = Material::preset("default").expect("built in preset");
        let mut materials: Vec<Surface> = Vec::new();
        let mut material_index: HashMap<Option<MaterialId>, u32> = HashMap::new();
        // Each drawn object: its mesh, placement, material and world box.
        let mut objects: Vec<(BlasKey, Mat4, u32, Aabb)> = Vec::new();
        for node in scene.nodes().filter(|n| scene.is_visible(n.id)) {
            let Some(asset) = node.asset().and_then(|a| world.asset(a)) else {
                continue;
            };
            let matrix = scene.world_matrix(node.id);
            if !matrix.is_finite() || matrix.determinant().abs() < 1e-12 {
                continue;
            }
            let key = (asset.id, asset.revision());
            let blas = match self.meshes.get(&key) {
                Some(blas) => blas.clone(),
                None => {
                    let mesh = cache.get(asset, DETAIL);
                    if mesh.indices.is_empty() {
                        continue;
                    }
                    let blas = Arc::new(build_blas(&mesh));
                    self.meshes.insert(key, blas.clone());
                    blas
                }
            };
            let material = node.material.filter(|&m| world.material(m).is_some());
            let index = *material_index.entry(material).or_insert_with(|| {
                let m = material
                    .and_then(|m| world.material(m))
                    .unwrap_or(&fallback);
                materials.push(surface(m));
                materials.len() as u32 - 1
            });
            objects.push((key, matrix, index, blas.bounds.transformed(matrix)));
        }

        let boxes: Vec<Aabb> = objects.iter().map(|o| o.3).collect();
        let (mut nodes, order) = bvh::build(&boxes);
        let mut packed = Packed {
            nodes: Vec::new(),
            triangles: Vec::new(),
            instances: Vec::new(),
            materials: Vec::new(),
            lights: Vec::new(),
            emitters: Vec::new(),
            emitter_weight: 0.0,
            sun: None,
            bounds: boxes.iter().fold(Aabb::EMPTY, |a, b| a.union(*b)),
        };
        let mut roots: HashMap<BlasKey, u32> = HashMap::new();
        let mut weights = Vec::new();
        for &i in &order {
            let (key, matrix, material, _) = objects[i as usize];
            let blas = &self.meshes[&key];
            let root = *roots.entry(key).or_insert_with(|| {
                let node_base = nodes.len() as u32;
                let triangle_base = packed.triangles.len() as u32;
                nodes.extend(blas.nodes.iter().map(|&n| Node {
                    first: n.first
                        + if n.count == 0 {
                            node_base
                        } else {
                            triangle_base
                        },
                    ..n
                }));
                packed.triangles.extend_from_slice(&blas.triangles);
                node_base
            });
            packed.instances.push(Instance {
                inverse: matrix.inverse().to_cols_array(),
                root,
                material,
                pad: [0; 2],
            });
            let m = &materials[material as usize];
            let brightness = luminance([m.base[0], m.base[1], m.base[2]]) * m.params[3];
            if brightness > 0.0 {
                for triangle in &blas.corners {
                    let [a, b, c] = triangle.map(|p| matrix.transform_point3(p));
                    let area = (b - a).cross(c - a).length() * 0.5;
                    if area <= 0.0 {
                        continue;
                    }
                    weights.push(area * brightness);
                    packed.emitters.push(Emitter {
                        v0: a.to_array(),
                        cdf: 0.0,
                        e1: (b - a).to_array(),
                        area,
                        e2: (c - a).to_array(),
                        material,
                    });
                }
            }
        }
        let total: f32 = weights.iter().sum();
        let mut sum = 0.0;
        for (emitter, weight) in packed.emitters.iter_mut().zip(weights) {
            sum += weight / total;
            emitter.cdf = sum;
        }
        packed.emitter_weight = total;
        packed.nodes = nodes;
        packed.materials = materials;
        lights(scene, &mut packed);
        if packed.triangles.len() > 8_000_000 {
            return Err("the scene is too detailed to path trace".into());
        }
        Ok(packed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normals_survive_packing() {
        for n in [
            Vec3::X,
            -Vec3::Y,
            Vec3::new(1.0, -2.0, -3.0).normalize(),
            Vec3::new(-0.3, 0.2, 0.9).normalize(),
        ] {
            let p = pack_normal(n);
            let unpack = |v: u32| v as u16 as i16 as f32 / 32767.0;
            let e = Vec2::new(unpack(p & 0xffff), unpack(p >> 16));
            let mut d = Vec3::new(e.x, e.y, 1.0 - e.x.abs() - e.y.abs());
            if d.z < 0.0 {
                let x = (1.0 - d.y.abs()) * 1f32.copysign(d.x);
                let y = (1.0 - d.x.abs()) * 1f32.copysign(d.y);
                d = Vec3::new(x, y, d.z);
            }
            assert!(d.normalize().distance(n) < 1e-3, "{n} {d}");
        }
    }
}
