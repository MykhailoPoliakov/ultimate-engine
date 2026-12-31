//! Exchange with other tools: binary glTF 2.0 (`.glb`) and Wavefront OBJ.
//! glTF exports keep the node tree, shared meshes, materials, cameras, lights
//! and keyframe animations; imports become ordinary mesh assets added in one
//! undoable command.

use std::collections::HashMap;

use glam::{Mat4, Quat, Vec3};
use serde_json::{Value, json};

use crate::animation::{self, Keyframe, Playback};
use crate::command::Command;
use crate::geometry::{Geometry, PolyMesh, Quality};
use crate::id::{NodeId, SceneId};
use crate::material::{Material, to_hex};
use crate::math::{Transform, degrees_from_quat};
use crate::scene::{Camera, Light, LightKind, Node, NodeKind, Scene};
use crate::world::{Asset, World};

const MAX_IMPORT_NODES: usize = 10_000;
/// Animation samples per second in exported files.
const SAMPLE_RATE: f32 = 30.0;

fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

/// The formats recognised by file extension.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelFormat {
    Glb,
    Obj,
}

impl ModelFormat {
    pub fn of(path: &std::path::Path) -> Option<Self> {
        let extension = path.extension()?.to_str()?.to_ascii_lowercase();
        match extension.as_str() {
            "glb" => Some(Self::Glb),
            "obj" => Some(Self::Obj),
            _ => None,
        }
    }
}

/// A scene encoded for another program.
pub fn export(world: &World, scene: &Scene, format: ModelFormat) -> Result<Vec<u8>, String> {
    match format {
        ModelFormat::Glb => export_glb(world, scene),
        ModelFormat::Obj => Ok(export_obj(world, scene).into_bytes()),
    }
}

/// Visible meshes as OBJ objects in world space, keeping quads.
pub fn export_obj(world: &World, scene: &Scene) -> String {
    let mut out = String::from("# Ultimate Engine\n");
    let mut offset = 1usize;
    for node in scene.nodes().filter(|n| scene.is_visible(n.id)) {
        let Some(asset) = node.asset().and_then(|a| world.asset(a)) else {
            continue;
        };
        let Ok(mut mesh) = asset.build(Quality::MEDIUM) else {
            continue;
        };
        mesh.transform(scene.world_matrix(node.id));
        out += &format!("o {}\n", node.name.replace(char::is_whitespace, "_"));
        for p in &mesh.positions {
            out += &format!("v {} {} {}\n", p.x, p.y, p.z);
        }
        for face in &mesh.faces {
            out += "f";
            for &i in face {
                out += &format!(" {}", i as usize + offset);
            }
            out.push('\n');
        }
        offset += mesh.positions.len();
    }
    out
}

/// Named meshes of an OBJ file.
pub fn parse_obj(text: &str) -> Result<Vec<(String, PolyMesh)>, String> {
    let mut positions = Vec::new();
    let mut objects: Vec<(String, Vec<Vec<u32>>)> = vec![("model".into(), Vec::new())];
    for (number, line) in text.lines().enumerate() {
        let fail = |what: &str| format!("line {}: {what}", number + 1);
        let mut words = line.split_whitespace();
        match words.next() {
            Some("v") => {
                let mut read = || {
                    words
                        .next()
                        .and_then(|w| w.parse::<f32>().ok())
                        .filter(|v| v.is_finite())
                        .ok_or_else(|| fail("bad vertex"))
                };
                positions.push(Vec3::new(read()?, read()?, read()?));
            }
            Some("o" | "g") => {
                let name = words.collect::<Vec<_>>().join("_");
                let name = if name.is_empty() {
                    "model".into()
                } else {
                    name
                };
                objects.push((name, Vec::new()));
            }
            Some("f") => {
                let face = words
                    .map(|w| {
                        let index: i64 = w
                            .split('/')
                            .next()
                            .and_then(|i| i.parse().ok())
                            .ok_or_else(|| fail("bad face"))?;
                        // Negative indices count back from the latest vertex.
                        let index = if index < 0 {
                            positions.len() as i64 + index
                        } else {
                            index - 1
                        };
                        u32::try_from(index)
                            .ok()
                            .filter(|&i| (i as usize) < positions.len())
                            .ok_or_else(|| fail("face index out of range"))
                    })
                    .collect::<Result<Vec<u32>, _>>()?;
                if face.len() >= 3
                    && let Some((_, faces)) = objects.last_mut()
                {
                    faces.push(face);
                }
            }
            _ => {}
        }
    }
    let meshes: Vec<(String, PolyMesh)> = objects
        .into_iter()
        .filter(|(_, faces)| !faces.is_empty())
        .map(|(name, faces)| {
            // Keep only the vertices this object uses.
            let mut mesh = PolyMesh::default();
            let mut remap = HashMap::new();
            for face in faces {
                let face = face
                    .into_iter()
                    .map(|i| {
                        *remap
                            .entry(i)
                            .or_insert_with(|| mesh.push_vertex(positions[i as usize]))
                    })
                    .collect();
                mesh.faces.push(face);
            }
            (name, mesh)
        })
        .collect();
    if meshes.is_empty() {
        return Err("the OBJ file has no faces".into());
    }
    Ok(meshes)
}

#[derive(Default)]
struct Buffer {
    bytes: Vec<u8>,
    views: Vec<Value>,
    accessors: Vec<Value>,
}

impl Buffer {
    /// Appends binary data; `target` is the GPU buffer kind, if any.
    fn push(&mut self, data: &[u8], target: Option<u32>, mut accessor: Value) -> usize {
        while !self.bytes.len().is_multiple_of(4) {
            self.bytes.push(0);
        }
        let mut view = json!({
            "buffer": 0,
            "byteOffset": self.bytes.len(),
            "byteLength": data.len()
        });
        if let Some(target) = target {
            view["target"] = json!(target);
        }
        self.views.push(view);
        self.bytes.extend_from_slice(data);
        accessor["bufferView"] = json!(self.views.len() - 1);
        self.accessors.push(accessor);
        self.accessors.len() - 1
    }
}

fn floats(values: impl Iterator<Item = Vec3>) -> Vec<u8> {
    values
        .flat_map(|v| v.to_array())
        .flat_map(f32::to_le_bytes)
        .collect()
}

/// Sampled channels of one animated node. Sampling keeps turns beyond 180
/// degrees and easing, which quaternion keys alone would lose.
fn gltf_animation(
    buffer: &mut Buffer,
    node: &Node,
    index: usize,
    correction: Quat,
    samplers: &mut Vec<Value>,
    channels: &mut Vec<Value>,
) {
    let Some(animation) = animation::of(&node.behaviors) else {
        return;
    };
    let ping_pong = animation.playback == Playback::PingPong;
    let length = animation.duration() * if ping_pong { 2.0 } else { 1.0 };
    let steps = (length * SAMPLE_RATE).ceil().clamp(1.0, 18_000.0) as u32;
    let mut times: Vec<f32> = (0..=steps)
        .map(|i| length * i as f32 / steps as f32)
        .collect();
    for key in &animation.keys {
        times.push(key.time);
        if ping_pong {
            times.push(length - key.time);
        }
    }
    times.sort_by(f32::total_cmp);
    times.dedup_by(|a, b| (*a - *b).abs() < 1e-4);
    let poses: Vec<Transform> = times
        .iter()
        .map(|&t| animation.sample(t, node.transform))
        .collect();

    let input = buffer.push(
        &times
            .iter()
            .flat_map(|t| t.to_le_bytes())
            .collect::<Vec<u8>>(),
        None,
        json!({
            "componentType": 5126, "count": times.len(), "type": "SCALAR",
            "min": [times[0]], "max": [times[times.len() - 1]]
        }),
    );
    let mut add = |path: &str, data: Vec<u8>, kind: &str| {
        let output = buffer.push(
            &data,
            None,
            json!({ "componentType": 5126, "count": poses.len(), "type": kind }),
        );
        samplers.push(json!({ "input": input, "output": output }));
        channels.push(json!({
            "sampler": samplers.len() - 1,
            "target": { "node": index, "path": path }
        }));
    };
    let keyed =
        |get: fn(&Keyframe) -> Option<Vec3>| animation.keys.iter().any(|k| get(k).is_some());
    if keyed(|k| k.position) {
        add(
            "translation",
            floats(poses.iter().map(|p| p.position)),
            "VEC3",
        );
    }
    if keyed(|k| k.rotation) {
        let mut previous = Quat::IDENTITY;
        let data = poses
            .iter()
            .flat_map(|p| {
                let mut q = p.quat() * correction;
                if q.dot(previous) < 0.0 {
                    q = -q;
                }
                previous = q;
                q.to_array()
            })
            .flat_map(f32::to_le_bytes)
            .collect();
        add("rotation", data, "VEC4");
    }
    if keyed(|k| k.scale) {
        add("scale", floats(poses.iter().map(|p| p.scale)), "VEC3");
    }
}

/// The scene as a self contained binary glTF.
pub fn export_glb(world: &World, scene: &Scene) -> Result<Vec<u8>, String> {
    let mut buffer = Buffer::default();
    let mut meshes = Vec::new();
    let mut materials = Vec::new();
    let mut used = std::collections::BTreeSet::new();
    let mut material_index: HashMap<Option<crate::id::MaterialId>, usize> = HashMap::new();
    let mut mesh_index = HashMap::new();
    let mut cameras = Vec::new();
    let mut lights = Vec::new();
    let mut nodes = Vec::new();
    let mut samplers = Vec::new();
    let mut channels = Vec::new();

    let order: Vec<NodeId> = scene
        .roots()
        .flat_map(|r| scene.subtree(r.id))
        .filter(|&id| scene.is_visible(id))
        .collect();
    let index_of: HashMap<NodeId, usize> =
        order.iter().enumerate().map(|(i, &id)| (id, i)).collect();

    for &id in &order {
        let node = scene.get(id).ok_or("node vanished")?;
        let t = node.transform;
        let mut rotation = t.quat();
        // Ours shine along -Y, glTF lights along -Z.
        let correction = if matches!(node.kind, NodeKind::Light(_)) {
            Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2)
        } else {
            Quat::IDENTITY
        };
        let mut out = json!({ "name": node.name });
        match node.kind {
            NodeKind::Mesh { asset } => {
                let Some(asset) = world.asset(asset) else {
                    continue;
                };
                let material = *material_index.entry(node.material).or_insert_with(|| {
                    let material = node
                        .material
                        .and_then(|m| world.material(m))
                        .cloned()
                        .unwrap_or_else(|| Material::preset("default").expect("built in"));
                    let [r, g, b] = material.color.map(srgb_to_linear);
                    let glow = [r, g, b].map(|c| c * material.emissive.min(1.0));
                    let mut extensions = serde_json::Map::new();
                    if material.transmission > 0.0 {
                        extensions.insert(
                            "KHR_materials_transmission".into(),
                            json!({ "transmissionFactor": material.transmission }),
                        );
                        extensions.insert(
                            "KHR_materials_ior".into(),
                            json!({ "ior": material.ior }),
                        );
                    }
                    if material.coat > 0.0 {
                        extensions.insert(
                            "KHR_materials_clearcoat".into(),
                            json!({ "clearcoatFactor": material.coat, "clearcoatRoughnessFactor": 0.03 }),
                        );
                    }
                    if material.emissive > 1.0 {
                        extensions.insert(
                            "KHR_materials_emissive_strength".into(),
                            json!({ "emissiveStrength": material.emissive }),
                        );
                    }
                    let mut out = json!({
                        "name": material.name,
                        "pbrMetallicRoughness": {
                            "baseColorFactor": [r, g, b, 1.0],
                            "metallicFactor": material.metallic,
                            "roughnessFactor": material.roughness
                        },
                        "emissiveFactor": glow,
                        "doubleSided": true
                    });
                    if !extensions.is_empty() {
                        used.extend(extensions.keys().cloned());
                        out["extensions"] = Value::Object(extensions);
                    }
                    materials.push(out);
                    materials.len() - 1
                });
                let key = (asset.id, material);
                let index = match mesh_index.get(&key) {
                    Some(&i) => i,
                    None => {
                        let mesh = asset.build(Quality::MEDIUM)?.to_trimesh(asset.smooth_angle);
                        if mesh.indices.is_empty() {
                            continue;
                        }
                        let bounds = mesh.bounds();
                        let positions = buffer.push(
                            &floats(mesh.positions.iter().copied()),
                            Some(34962),
                            json!({
                                "componentType": 5126, "count": mesh.positions.len(), "type": "VEC3",
                                "min": bounds.min.to_array(), "max": bounds.max.to_array()
                            }),
                        );
                        let normals = buffer.push(
                            &floats(mesh.normals.iter().copied()),
                            Some(34962),
                            json!({ "componentType": 5126, "count": mesh.normals.len(), "type": "VEC3" }),
                        );
                        let indices: Vec<u8> =
                            mesh.indices.iter().flat_map(|i| i.to_le_bytes()).collect();
                        let indices = buffer.push(
                            &indices,
                            Some(34963),
                            json!({ "componentType": 5125, "count": mesh.indices.len(), "type": "SCALAR" }),
                        );
                        meshes.push(json!({
                            "name": asset.name,
                            "primitives": [{
                                "attributes": { "POSITION": positions, "NORMAL": normals },
                                "indices": indices,
                                "material": material
                            }]
                        }));
                        mesh_index.insert(key, meshes.len() - 1);
                        meshes.len() - 1
                    }
                };
                out["mesh"] = json!(index);
            }
            NodeKind::Camera(camera) => {
                cameras.push(json!({
                    "type": "perspective",
                    "perspective": { "yfov": camera.fov.to_radians(), "znear": 0.05 }
                }));
                out["camera"] = json!(cameras.len() - 1);
            }
            NodeKind::Light(light) => {
                let color = light.color.map(srgb_to_linear);
                let mut entry = json!({
                    "type": if light.kind == LightKind::Sun { "directional" } else { "point" },
                    "color": color,
                    "intensity": light.intensity
                });
                if light.kind == LightKind::Point {
                    entry["range"] = json!(light.range);
                }
                lights.push(entry);
                out["extensions"] = json!({ "KHR_lights_punctual": { "light": lights.len() - 1 } });
            }
            NodeKind::Empty => {}
        }
        rotation *= correction;
        out["translation"] = json!(t.position.to_array());
        out["rotation"] = json!(rotation.to_array());
        out["scale"] = json!(t.scale.to_array());
        let children: Vec<usize> = scene
            .children(id)
            .filter_map(|c| index_of.get(&c.id).copied())
            .collect();
        if !children.is_empty() {
            out["children"] = json!(children);
        }
        gltf_animation(
            &mut buffer,
            node,
            nodes.len(),
            correction,
            &mut samplers,
            &mut channels,
        );
        nodes.push(out);
    }
    let roots: Vec<usize> = scene
        .roots()
        .filter_map(|r| index_of.get(&r.id).copied())
        .collect();

    let mut document = json!({
        "asset": { "version": "2.0", "generator": "Ultimate Engine" },
        "scene": 0,
        "scenes": [{ "name": scene.name, "nodes": roots }],
        "nodes": nodes,
    });
    for (key, list) in [
        ("meshes", meshes),
        ("materials", materials),
        ("cameras", cameras),
        ("accessors", std::mem::take(&mut buffer.accessors)),
        ("bufferViews", std::mem::take(&mut buffer.views)),
    ] {
        if !list.is_empty() {
            document[key] = Value::Array(list);
        }
    }
    if !lights.is_empty() {
        used.insert("KHR_lights_punctual".to_owned());
        document["extensions"] = json!({ "KHR_lights_punctual": { "lights": lights } });
    }
    if !used.is_empty() {
        document["extensionsUsed"] = json!(used);
    }
    if !channels.is_empty() {
        document["animations"] =
            json!([{ "name": scene.name, "samplers": samplers, "channels": channels }]);
    }
    if !buffer.bytes.is_empty() {
        while !buffer.bytes.len().is_multiple_of(4) {
            buffer.bytes.push(0);
        }
        document["buffers"] = json!([{ "byteLength": buffer.bytes.len() }]);
    }

    let mut text = serde_json::to_vec(&document).map_err(|e| e.to_string())?;
    while !text.len().is_multiple_of(4) {
        text.push(b' ');
    }
    let binary = if buffer.bytes.is_empty() {
        0
    } else {
        8 + buffer.bytes.len()
    };
    let total = u32::try_from(12 + 8 + text.len() + binary).map_err(|_| "scene too large")?;
    let mut glb = Vec::with_capacity(total as usize);
    glb.extend_from_slice(b"glTF");
    glb.extend_from_slice(&2u32.to_le_bytes());
    glb.extend_from_slice(&total.to_le_bytes());
    glb.extend_from_slice(&(text.len() as u32).to_le_bytes());
    glb.extend_from_slice(b"JSON");
    glb.extend_from_slice(&text);
    if binary > 0 {
        glb.extend_from_slice(&(buffer.bytes.len() as u32).to_le_bytes());
        glb.extend_from_slice(b"BIN\0");
        glb.extend_from_slice(&buffer.bytes);
    }
    Ok(glb)
}

/// One node read from a model file.
struct Imported {
    name: String,
    parent: Option<usize>,
    transform: Transform,
    mesh: Option<(PolyMesh, Option<Material>)>,
    kind: Option<NodeKind>,
}

fn chunks(bytes: &[u8]) -> Result<(Value, &[u8]), String> {
    let read = |at: usize| {
        bytes
            .get(at..at + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
            .ok_or("truncated GLB")
    };
    if bytes.get(..4) != Some(b"glTF") || read(4)? != 2 {
        return Err("not a binary glTF 2.0 file (.glb)".into());
    }
    let json_length = read(12)?;
    let text = bytes.get(20..20 + json_length).ok_or("truncated GLB")?;
    let document = serde_json::from_slice(text).map_err(|e| e.to_string())?;
    let at = 20 + json_length;
    let binary = if at + 8 <= bytes.len() {
        let length = read(at)?;
        bytes.get(at + 8..at + 8 + length).ok_or("truncated GLB")?
    } else {
        &[]
    };
    Ok((document, binary))
}

fn index(value: &Value) -> Option<usize> {
    value.as_u64().map(|v| v as usize)
}

/// Raw element bytes of an accessor, one slice per element.
fn elements<'a>(
    document: &Value,
    binary: &'a [u8],
    accessor: usize,
    components: usize,
) -> Result<(u64, Vec<&'a [u8]>), String> {
    let accessor = &document["accessors"][accessor];
    let view = &document["bufferViews"]
        [index(&accessor["bufferView"]).ok_or("sparse or empty accessor")?];
    if index(&view["buffer"]) != Some(0) {
        return Err("only the embedded buffer is supported".into());
    }
    let kind = accessor["componentType"]
        .as_u64()
        .ok_or("accessor without type")?;
    let size = match kind {
        5120 | 5121 => 1,
        5122 | 5123 => 2,
        5125 | 5126 => 4,
        _ => return Err("unknown component type".into()),
    };
    let count = index(&accessor["count"]).ok_or("accessor without count")?;
    let element = size * components;
    let stride = index(&view["byteStride"]).unwrap_or(element);
    let start = index(&view["byteOffset"])
        .unwrap_or(0)
        .saturating_add(index(&accessor["byteOffset"]).unwrap_or(0));
    if count > 3 * crate::geometry::MAX_FACES {
        return Err("mesh is too large".into());
    }
    let slices = (0..count)
        .map(|i| {
            i.checked_mul(stride)
                .and_then(|offset| start.checked_add(offset))
                .and_then(|at| binary.get(at..at.checked_add(element)?))
                .ok_or("accessor out of range".to_owned())
        })
        .collect::<Result<_, _>>()?;
    Ok((kind, slices))
}

fn read_vec3(bytes: &[u8]) -> Vec3 {
    let f = |i: usize| f32::from_le_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]);
    Vec3::new(f(0), f(4), f(8))
}

/// All triangle primitives of a glTF mesh, welded by position.
fn gltf_mesh(
    document: &Value,
    binary: &[u8],
    mesh: usize,
) -> Result<(PolyMesh, Option<Material>), String> {
    let mut out = PolyMesh::default();
    let mut welded: HashMap<[u32; 3], u32> = HashMap::new();
    let mut material = None;
    let primitives = document["meshes"][mesh]["primitives"]
        .as_array()
        .ok_or("mesh without primitives")?;
    for primitive in primitives {
        if primitive["mode"].as_u64().unwrap_or(4) != 4 {
            continue;
        }
        let position =
            index(&primitive["attributes"]["POSITION"]).ok_or("primitive without positions")?;
        let (kind, points) = elements(document, binary, position, 3)?;
        if kind != 5126 {
            return Err("positions must be floats".into());
        }
        let remap: Vec<u32> = points
            .iter()
            .map(|b| {
                let p = read_vec3(b);
                let key = p.to_array().map(f32::to_bits);
                *welded.entry(key).or_insert_with(|| out.push_vertex(p))
            })
            .collect();
        let indices: Vec<usize> = match index(&primitive["indices"]) {
            Some(accessor) => {
                let (kind, values) = elements(document, binary, accessor, 1)?;
                if !matches!(kind, 5121 | 5123 | 5125) {
                    return Err("indices must be unsigned integers".into());
                }
                values
                    .iter()
                    .map(|b| match b.len() {
                        1 => usize::from(b[0]),
                        2 => usize::from(u16::from_le_bytes([b[0], b[1]])),
                        _ => u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize,
                    })
                    .collect()
            }
            None => (0..remap.len()).collect(),
        };
        for triangle in indices.as_chunks::<3>().0 {
            let face: Option<Vec<u32>> = triangle.iter().map(|&i| remap.get(i).copied()).collect();
            let face = face.ok_or("index out of range")?;
            if face[0] != face[1] && face[1] != face[2] && face[0] != face[2] {
                out.faces.push(face);
            }
        }
        if material.is_none() {
            material =
                index(&primitive["material"]).map(|m| gltf_material(&document["materials"][m]));
        }
    }
    if out.faces.len() > crate::geometry::MAX_FACES {
        return Err("mesh is too large".into());
    }
    Ok((out, material))
}

fn number_or(value: &Value, default: f32) -> f32 {
    value.as_f64().map_or(default, |v| v as f32)
}

fn color_of(value: &Value) -> [f32; 3] {
    [0, 1, 2].map(|i| linear_to_srgb(number_or(&value[i], 1.0)))
}

fn gltf_material(value: &Value) -> Material {
    let pbr = &value["pbrMetallicRoughness"];
    let color = color_of(&pbr["baseColorFactor"]);
    let name = value["name"]
        .as_str()
        .map_or_else(|| format!("color_{}", &to_hex(color)[1..]), str::to_owned);
    let mut material = Material::new(name, color);
    material.metallic = number_or(&pbr["metallicFactor"], 1.0).clamp(0.0, 1.0);
    material.roughness = number_or(&pbr["roughnessFactor"], 1.0).clamp(0.0, 1.0);
    let glows = value["emissiveFactor"]
        .as_array()
        .is_some_and(|e| e.iter().any(|c| number_or(c, 0.0) > 0.0));
    material.emissive = if glows { 1.0 } else { 0.0 };
    let extension = |name: &str, key: &str| value["extensions"][name][key].as_f64();
    if let Some(strength) = extension("KHR_materials_emissive_strength", "emissiveStrength")
        && glows
    {
        material.emissive = (strength as f32).clamp(0.0, 1000.0);
    }
    if let Some(t) = extension("KHR_materials_transmission", "transmissionFactor") {
        material.transmission = (t as f32).clamp(0.0, 1.0);
    }
    if let Some(ior) = extension("KHR_materials_ior", "ior") {
        material.ior = (ior as f32).clamp(1.0, 4.0);
    }
    if let Some(coat) = extension("KHR_materials_clearcoat", "clearcoatFactor") {
        material.coat = (coat as f32).clamp(0.0, 1.0);
    }
    material
}

fn triple(value: &Value, default: Vec3) -> Vec3 {
    Vec3::new(
        number_or(&value[0], default.x),
        number_or(&value[1], default.y),
        number_or(&value[2], default.z),
    )
}

fn parse_glb(bytes: &[u8]) -> Result<Vec<Imported>, String> {
    let (document, binary) = chunks(bytes)?;
    let empty = Vec::new();
    let nodes = document["nodes"].as_array().unwrap_or(&empty);
    if nodes.len() > MAX_IMPORT_NODES {
        return Err("too many nodes".into());
    }
    let mut parents = vec![None; nodes.len()];
    for (i, node) in nodes.iter().enumerate() {
        for child in node["children"].as_array().unwrap_or(&empty) {
            if let Some(slot) = index(child).and_then(|c| parents.get_mut(c)) {
                *slot = Some(i);
            }
        }
    }
    let mut cache: HashMap<usize, (PolyMesh, Option<Material>)> = HashMap::new();
    let mut out = Vec::with_capacity(nodes.len());
    for (i, node) in nodes.iter().enumerate() {
        let transform = match node["matrix"].as_array() {
            Some(m) if m.len() == 16 => {
                let mut columns = [0.0; 16];
                for (slot, v) in columns.iter_mut().zip(m) {
                    *slot = number_or(v, 0.0);
                }
                Transform::from_matrix(Mat4::from_cols_array(&columns))
            }
            _ => {
                let q = &node["rotation"];
                let rotation = Quat::from_xyzw(
                    number_or(&q[0], 0.0),
                    number_or(&q[1], 0.0),
                    number_or(&q[2], 0.0),
                    number_or(&q[3], 1.0),
                )
                .normalize();
                Transform {
                    position: triple(&node["translation"], Vec3::ZERO),
                    rotation: degrees_from_quat(rotation),
                    scale: triple(&node["scale"], Vec3::ONE),
                }
            }
        };
        let mesh = match index(&node["mesh"]) {
            Some(m) => Some(match cache.get(&m) {
                Some(found) => found.clone(),
                None => {
                    let parsed = gltf_mesh(&document, binary, m)?;
                    cache.insert(m, parsed.clone());
                    parsed
                }
            }),
            None => None,
        };
        let light = index(&node["extensions"]["KHR_lights_punctual"]["light"]).map(|l| {
            let source = &document["extensions"]["KHR_lights_punctual"]["lights"][l];
            let mut light = if source["type"] == "point" {
                Light::point()
            } else {
                Light::sun()
            };
            light.color = color_of(&source["color"]);
            light.intensity = number_or(&source["intensity"], light.intensity).min(1000.0);
            light.range = number_or(&source["range"], light.range);
            light
        });
        let camera = index(&node["camera"]).map(|c| Camera {
            fov: number_or(&document["cameras"][c]["perspective"]["yfov"], 0.8).to_degrees(),
            ..Camera::default()
        });
        let mut transform = transform;
        if light.is_some() {
            let turn = transform.quat() * Quat::from_rotation_x(std::f32::consts::FRAC_PI_2);
            transform.rotation = degrees_from_quat(turn);
        }
        out.push(Imported {
            name: node["name"]
                .as_str()
                .map_or_else(|| format!("node_{i}"), str::to_owned),
            parent: parents[i],
            transform,
            mesh,
            kind: light.map(NodeKind::Light).or(camera.map(NodeKind::Camera)),
        });
    }
    Ok(out)
}

/// Reads a model file as one undoable command that adds it to `scene` under a
/// new group called `name`. Returns the command and the group's id.
pub fn import(
    world: &World,
    scene: SceneId,
    name: &str,
    format: ModelFormat,
    bytes: &[u8],
) -> Result<(Command, NodeId), String> {
    let nodes = match format {
        ModelFormat::Glb => parse_glb(bytes)?,
        ModelFormat::Obj => {
            let text = std::str::from_utf8(bytes).map_err(|_| "OBJ files must be text")?;
            parse_obj(text)?
                .into_iter()
                .map(|(name, mesh)| Imported {
                    name,
                    parent: None,
                    transform: Transform::default(),
                    mesh: Some((mesh, None)),
                    kind: None,
                })
                .collect()
        }
    };
    let target = world.scene(scene).ok_or("unknown scene")?;
    let clean = |n: &str| {
        let n = n.replace(['/', '\\', '#'], "_");
        if n.trim().is_empty() {
            "part".to_owned()
        } else {
            n
        }
    };
    let mut taken: std::collections::HashSet<String> =
        target.nodes().map(|n| n.name.clone()).collect();
    let mut unique = |base: String| {
        let found = std::iter::once(base.clone())
            .chain((2..).map(|i| format!("{base}_{i}")))
            .find(|n| !taken.contains(n))
            .expect("unbounded names");
        taken.insert(found.clone());
        found
    };

    let mut commands = Vec::new();
    let root = target.next_id();
    let group = Node::new(root, unique(clean(name)), NodeKind::Empty);
    commands.push(Command::PutNode {
        scene,
        node: Box::new(group),
    });

    // Ids are assigned first so children can precede parents in the file.
    let id_of = |i: usize| NodeId(root.0 + 1 + i as u64);
    let mut assets: Vec<(PolyMesh, crate::id::AssetId)> = Vec::new();
    let mut materials: Vec<Material> = Vec::new();
    let mut placed = Vec::with_capacity(nodes.len());
    for (i, imported) in nodes.iter().enumerate() {
        let mut node = Node::new(id_of(i), unique(clean(&imported.name)), NodeKind::Empty);
        node.transform = imported.transform;
        node.parent = Some(imported.parent.map_or(root, id_of));
        if let Some(kind) = &imported.kind {
            node.kind = kind.clone();
        }
        if let Some((mesh, material)) = &imported.mesh
            && !mesh.faces.is_empty()
        {
            let asset = match assets.iter().find(|(m, _)| m == mesh) {
                Some((_, id)) => *id,
                None => {
                    let asset =
                        Asset::new(clean(&imported.name), Geometry::Mesh { mesh: mesh.clone() });
                    let id = asset.id;
                    assets.push((mesh.clone(), id));
                    commands.push(Command::PutAsset {
                        asset: Box::new(asset),
                    });
                    id
                }
            };
            node.kind = NodeKind::Mesh { asset };
            if let Some(material) = material {
                let same = |m: &&Material| m.name == material.name && m.color == material.color;
                let id = match materials.iter().find(same) {
                    Some(m) => m.id,
                    None => {
                        let mut material = material.clone();
                        if world.material_named(&material.name).is_some()
                            || materials.iter().any(|m| m.name == material.name)
                        {
                            material.name = format!("{}_{}", material.name, material.id.short());
                        }
                        let id = material.id;
                        materials.push(material.clone());
                        commands.push(Command::PutMaterial {
                            material: Box::new(material),
                        });
                        id
                    }
                };
                node.material = Some(id);
            }
        }
        placed.push(node);
    }
    // Parents have to exist before their children.
    let mut done = std::collections::HashSet::from([root]);
    while !placed.is_empty() {
        let before = placed.len();
        placed.retain(|node| {
            let ready = node.parent.is_none_or(|p| done.contains(&p));
            if ready {
                done.insert(node.id);
                commands.push(Command::PutNode {
                    scene,
                    node: Box::new(node.clone()),
                });
            }
            !ready
        });
        if placed.len() == before {
            return Err("the model's node tree has a cycle".into());
        }
    }
    Ok((Command::Batch { commands }, root))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::Aabb;
    use crate::mesh_cache::MeshCache;
    use crate::query::scene_bounds;

    fn sample() -> World {
        let mut world = World::new("x");
        let scene = world.default_scene().unwrap();
        let asset = Asset::new(
            "crate",
            Geometry::Box {
                size: Vec3::ONE,
                bevel: 0.0,
            },
        );
        let red = Material::preset("red").unwrap();
        let (asset_id, red_id) = (asset.id, red.id);
        let mut commands = vec![
            Command::PutAsset {
                asset: Box::new(asset),
            },
            Command::PutMaterial {
                material: Box::new(red),
            },
        ];
        for (id, x, parent) in [(1, 0.0, None), (2, 2.0, Some(NodeId(1)))] {
            let mut node = Node::new(
                NodeId(id),
                format!("c{id}"),
                NodeKind::Mesh { asset: asset_id },
            );
            node.material = Some(red_id);
            node.parent = parent;
            node.transform.position = Vec3::new(x, 0.5, 0.0);
            commands.push(Command::PutNode {
                scene,
                node: Box::new(node),
            });
        }
        let mut sun = Node::new(NodeId(3), "sun", NodeKind::Light(Light::sun()));
        sun.transform.rotation = Vec3::new(30.0, 0.0, 10.0);
        commands.push(Command::PutNode {
            scene,
            node: Box::new(sun),
        });
        world.apply(Command::Batch { commands }).unwrap();
        world
    }

    fn round_trip(format: ModelFormat) -> (World, Aabb, Aabb) {
        let source = sample();
        let scene = source.default_scene().unwrap();
        let bytes = export(&source, source.scene(scene).unwrap(), format).unwrap();
        let mut world = World::new("y");
        let target = world.default_scene().unwrap();
        let (command, _) = import(&world, target, "model", format, &bytes).unwrap();
        world.apply(command).unwrap();
        let before = scene_bounds(
            &source,
            source.scene(scene).unwrap(),
            &mut MeshCache::default(),
        );
        let after = scene_bounds(
            &world,
            world.scene(target).unwrap(),
            &mut MeshCache::default(),
        );
        (world, before, after)
    }

    #[test]
    fn glb_keeps_hierarchy_materials_instances_and_lights() {
        let (world, before, after) = round_trip(ModelFormat::Glb);
        assert!(before.min.abs_diff_eq(after.min, 1e-4) && before.max.abs_diff_eq(after.max, 1e-4));
        assert_eq!(world.assets().count(), 1, "instances stay shared");
        let scene = world.scene(world.default_scene().unwrap()).unwrap();
        let child = scene.find("c2").unwrap();
        assert_eq!(scene.get(child.parent.unwrap()).unwrap().name, "c1");
        let color = world.material(child.material.unwrap()).unwrap().color;
        assert!((color[0] - Material::preset("red").unwrap().color[0]).abs() < 0.01);
        let sun = scene.find("sun").unwrap();
        assert!(matches!(
            sun.kind,
            NodeKind::Light(Light {
                kind: LightKind::Sun,
                ..
            })
        ));
        assert!(
            sun.transform
                .rotation
                .abs_diff_eq(Vec3::new(30.0, 0.0, 10.0), 0.05)
        );
    }

    #[test]
    fn glb_animations_sample_full_turns_and_ping_pong() {
        let mut world = sample();
        let scene = world.default_scene().unwrap();
        let mut node = world.scene(scene).unwrap().find("c1").unwrap().clone();
        let turn = |time, y| Keyframe {
            time,
            rotation: Some(Vec3::new(0.0, y, 0.0)),
            ..Keyframe::default()
        };
        node.behaviors
            .push(crate::scene::Behavior::Animate(animation::Animation {
                keys: vec![turn(0.0, 0.0), turn(1.0, 360.0)],
                playback: Playback::PingPong,
                linear: true,
            }));
        world
            .apply(Command::PutNode {
                scene,
                node: Box::new(node),
            })
            .unwrap();
        let bytes = export_glb(&world, world.scene(scene).unwrap()).unwrap();
        let (document, binary) = chunks(&bytes).unwrap();
        let animation = &document["animations"][0];
        assert_eq!(animation["channels"].as_array().unwrap().len(), 1);
        let input = index(&animation["samplers"][0]["input"]).unwrap();
        let output = index(&animation["samplers"][0]["output"]).unwrap();
        assert_eq!(document["accessors"][input]["max"][0], 2.0);
        let (_, quats) = elements(&document, binary, output, 4).unwrap();
        let w = |i: usize| f32::from_le_bytes(quats[i][12..16].try_into().unwrap());
        // Halfway through the turn the quaternion is at 180 degrees, and it
        // never jumps between samples.
        assert!(w(quats.len() / 4).abs() < 0.01);
        assert!(w(quats.len() / 2) < -0.99, "a full turn flips the sign");
        import(&world, scene, "copy", ModelFormat::Glb, &bytes).unwrap();
    }

    #[test]
    fn obj_round_trips_geometry() {
        let (world, before, after) = round_trip(ModelFormat::Obj);
        assert!(before.min.abs_diff_eq(after.min, 1e-4) && before.max.abs_diff_eq(after.max, 1e-4));
        let asset = world.assets().next().unwrap();
        let Geometry::Mesh { mesh } = &asset.geometry else {
            panic!("not a mesh")
        };
        assert_eq!(
            (mesh.positions.len(), mesh.faces.len()),
            (8, 6),
            "quads are kept"
        );
    }

    #[test]
    fn hostile_files_are_rejected() {
        assert!(parse_obj("v 0 0 0\nf 1 2 3").is_err());
        assert!(parse_obj("v a b c").is_err());
        assert!(parse_glb(b"glTF").is_err());
        assert!(parse_glb(b"glTF\x02\0\0\0\xff\xff\xff\xff\xff\xff\xff\xff").is_err());
    }
}
