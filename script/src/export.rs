//! Turns a scene back into a script: a compact, readable form of the project
//! that costs an AI a fraction of the tokens of the raw files.

use std::collections::{HashMap, HashSet};

use glam::Vec3;
use ultimate_engine_core::animation::{self, Animation, Playback};
use ultimate_engine_core::geometry::{Axis, SdfKind};
use ultimate_engine_core::material::to_hex;
use ultimate_engine_core::world::DEFAULT_SMOOTH_ANGLE;
use ultimate_engine_core::{
    Behavior, BodyKind, Emitter, Geometry, Joint, LightKind, Material, Modifier, Node, NodeId,
    NodeKind, Pin, Scene, World,
};

use crate::syntax::number;

pub fn vector(v: Vec3) -> String {
    format!("{},{},{}", number(v.x), number(v.y), number(v.z))
}

/// Wraps a value in quotes when the tokenizer would otherwise split it.
fn quote(text: &str) -> String {
    let plain = !text.is_empty()
        && !text.starts_with('#')
        && !text
            .chars()
            .any(|c| c.is_whitespace() || "\"'{}()$".contains(c));
    if plain {
        text.to_owned()
    } else if text.contains('"') {
        format!("'{}'", text.replace('\'', "’"))
    } else {
        format!("\"{text}\"")
    }
}

fn points(points: impl Iterator<Item = String>) -> String {
    points.collect::<Vec<_>>().join("|")
}

/// The `key=value` parameters of a shape.
pub fn geometry(g: &Geometry) -> String {
    let n = number;
    match g {
        Geometry::Box { size, bevel } => {
            let mut s = format!("size={}", vector(*size));
            if *bevel > 0.0 {
                s += &format!(" bevel={}", n(*bevel));
            }
            s
        }
        Geometry::Sphere { radius } => format!("r={}", n(*radius)),
        Geometry::Cylinder {
            radius,
            top_radius,
            height,
        } => {
            let mut s = format!("r={} h={}", n(*radius), n(*height));
            if *top_radius != 0.0 && top_radius != radius {
                s += &format!(" top={}", n(*top_radius));
            }
            s
        }
        Geometry::Capsule { radius, height } => format!("r={} h={}", n(*radius), n(*height)),
        Geometry::Torus { radius, tube } => format!("r={} t={}", n(*radius), n(*tube)),
        Geometry::Plane { size, segments } => {
            let mut s = format!("size={},{}", n(size.x), n(size.y));
            if *segments > 1 {
                s += &format!(" seg={segments}");
            }
            s
        }
        Geometry::Wedge { size } => format!("size={}", vector(*size)),
        Geometry::Lathe { profile } => format!(
            "profile={}",
            points(profile.iter().map(|p| format!("{},{}", n(p.x), n(p.y))))
        ),
        Geometry::Extrude { outline, height } => format!(
            "points={} h={}",
            points(outline.iter().map(|p| format!("{},{}", n(p.x), n(p.y)))),
            n(*height)
        ),
        Geometry::Tube { path, radius } => format!(
            "path={} r={}",
            points(path.iter().map(|p| vector(*p))),
            n(*radius)
        ),
        Geometry::Bezier { points: control } => {
            format!("points={}", points(control.iter().map(|p| vector(*p))))
        }
        Geometry::Blob {
            shapes,
            smooth,
            resolution,
        } => {
            let shapes = points(shapes.iter().map(|s| {
                let kind = match s.kind {
                    SdfKind::Sphere => "sphere",
                    SdfKind::Box => "box",
                };
                let sign = if s.subtract { "-" } else { "" };
                format!("{sign}{kind}:{}:{}", vector(s.center), vector(s.size))
            }));
            format!("shapes={shapes} smooth={} res={resolution}", n(*smooth))
        }
        Geometry::Mesh { mesh } => format!(
            "# raw mesh, {} vertices, {} faces",
            mesh.positions.len(),
            mesh.faces.len()
        ),
    }
}

pub fn modifiers(stack: &[Modifier]) -> String {
    let mut out: Vec<String> = Vec::new();
    for m in stack {
        let word = match *m {
            Modifier::Subdivide { levels } => format!("subdiv={levels}"),
            Modifier::Mirror { axis } => {
                let axis = match axis {
                    Axis::X => 'x',
                    Axis::Y => 'y',
                    Axis::Z => 'z',
                };
                // Neighbouring mirrors share one option.
                match out.last_mut() {
                    Some(last) if last.starts_with("mirror=") => {
                        last.push(axis);
                        continue;
                    }
                    _ => format!("mirror={axis}"),
                }
            }
            Modifier::Array { count, offset } => format!("array={count}:{}", vector(offset)),
            Modifier::Twist { degrees } => format!("twist={}", number(degrees)),
            Modifier::Taper { factor } => format!("taper={}", number(factor)),
            Modifier::Noise {
                strength,
                scale,
                seed,
            } => format!("noise={},{},{seed}", number(strength), number(scale)),
            Modifier::Extrude {
                direction,
                distance,
            } => format!("extrude={}:{}", vector(direction), number(distance)),
            Modifier::Inset { direction, amount } => {
                format!("inset={}:{}", vector(direction), number(amount))
            }
        };
        out.push(word);
    }
    out.join(" ")
}

fn behavior(b: &Behavior) -> String {
    let n = number;
    match b {
        Behavior::Spin { speed } => format!("spin={}", vector(*speed)),
        Behavior::Move { offset, period } => {
            format!("move={} period={}", vector(*offset), n(*period))
        }
        Behavior::Player { speed, jump } => format!("player={} jump={}", n(*speed), n(*jump)),
        Behavior::Follow { target, offset } => {
            format!("follow={} offset={}", quote(target), vector(*offset))
        }
        Behavior::Chase { target, speed } => {
            format!("chase={} speed={}", quote(target), n(*speed))
        }
        Behavior::Patrol { points: p, speed } => format!(
            "patrol={} speed={}",
            points(p.iter().map(|v| vector(*v))),
            n(*speed)
        ),
        Behavior::Collect { points } => format!("collect={points}"),
        Behavior::Hazard => "hazard".into(),
        Behavior::Goal => "goal".into(),
        Behavior::LookAt { target } => format!("lookat={}", quote(target)),
        Behavior::Script { source } => format!("script={}", quote(source)),
        // Written as `key` statements instead.
        Behavior::Animate(_) => String::new(),
        Behavior::Joint(j) => {
            let default = Joint::default();
            let mut out = format!("joint={}", j.joint.name());
            if !j.to.is_empty() {
                out += &format!(" to={}", quote(&j.to));
            }
            if j.anchor != default.anchor {
                out += &format!(" anchor={}", vector(j.anchor));
            }
            if j.axis != default.axis {
                out += &format!(" axis={}", vector(j.axis));
            }
            if let Some([low, high]) = j.limits {
                out += &format!(" limits={},{}", n(low), n(high));
            }
            for (key, value, normal) in [
                ("motor", j.motor, default.motor),
                ("length", j.length, default.length),
                ("spring", j.stiffness, default.stiffness),
                ("damping", j.damping, default.damping),
            ] {
                if value != normal {
                    out += &format!(" {key}={}", n(value));
                }
            }
            out
        }
        Behavior::Emit(e) => {
            let mut out = format!(
                "emit={} life={} speed={} spread={} particle={}",
                n(e.rate),
                n(e.life),
                n(e.speed),
                n(e.spread),
                n(e.size)
            );
            if e.weight != Emitter::default().weight {
                out += &format!(" weight={}", n(e.weight));
            }
            out
        }
    }
}

/// `key` statements recreating an animation of the node called `name`.
pub fn key_lines(name: &str, animation: &Animation) -> Vec<String> {
    animation
        .keys
        .iter()
        .enumerate()
        .map(|(i, key)| {
            let mut words = vec!["key".to_owned(), quote(name), number(key.time)];
            for (label, value) in [
                ("at", key.position),
                ("rot", key.rotation),
                ("scale", key.scale),
            ] {
                if let Some(value) = value {
                    words.push(format!("{label}={}", vector(value)));
                }
            }
            if i == 0 {
                if animation.playback != Playback::Loop {
                    words.push(animation.playback.name().into());
                }
                if animation.linear {
                    words.push("linear".into());
                }
            }
            words.join(" ")
        })
        .collect()
}

/// Physics, gameplay and meaning.
pub fn traits(node: &Node) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(body) = node.body {
        let kind = match body.kind {
            BodyKind::Static => "static",
            BodyKind::Dynamic => "dynamic",
            BodyKind::Kinematic => "kinematic",
            BodyKind::None => "none",
            BodyKind::Cloth => "cloth",
            BodyKind::Soft => "soft",
            BodyKind::Rope => "rope",
            BodyKind::Fluid => "fluid",
        };
        let default = ultimate_engine_core::Body::default();
        out.push(format!("body={kind}"));
        for (key, value, normal) in [
            ("mass", body.mass, default.mass),
            ("bounce", body.bounce, default.bounce),
            ("friction", body.friction, default.friction),
            ("stiffness", body.stiffness, default.stiffness),
            ("tear", body.tear, default.tear),
            ("breaks", body.breaks, default.breaks),
        ] {
            if value != normal {
                out.push(format!("{key}={}", number(value)));
            }
        }
        let pin = match body.pin {
            Pin::None => None,
            Pin::Top => Some("top"),
            Pin::Corners => Some("corners"),
            Pin::Edges => Some("edges"),
            Pin::Ends => Some("ends"),
            Pin::Left => Some("left"),
        };
        if let Some(pin) = pin {
            out.push(format!("pin={pin}"));
        }
        if body.sensor {
            out.push("sensor".into());
        }
    }
    out.extend(
        node.behaviors
            .iter()
            .filter(|b| !matches!(b, Behavior::Animate(_)))
            .map(behavior),
    );
    if !node.tags.is_empty() {
        out.push(format!("tag={}", quote(&node.tags.join(","))));
    }
    if !node.description.is_empty() {
        out.push(format!("desc={}", quote(&node.description)));
    }
    if !node.visible {
        out.push("hidden".into());
    }
    out
}

fn is_preset(material: &Material) -> bool {
    Material::preset(&material.name).is_some_and(|p| {
        Material {
            id: material.id,
            ..p
        } == *material
    })
}

pub fn material_line(m: &Material) -> String {
    let mut line = format!(
        "mat {} color={} rough={}",
        quote(&m.name),
        to_hex(m.color),
        number(m.roughness)
    );
    for (key, value) in [
        ("metal", m.metallic),
        ("glow", m.emissive),
        ("checker", m.checker),
        ("glass", m.transmission),
        ("coat", m.coat),
    ] {
        if value != 0.0 {
            line += &format!(" {key}={}", number(value));
        }
    }
    if m.ior != Material::new("", [0.0; 3]).ior {
        line += &format!(" ior={}", number(m.ior));
    }
    line
}

/// One statement recreating a node.
fn statement(
    world: &World,
    node: &Node,
    names: &HashMap<NodeId, String>,
    code: &mut Vec<String>,
) -> String {
    let name = quote(&names[&node.id]);
    let mut words: Vec<String> = match &node.kind {
        NodeKind::Empty => vec!["group".into(), name],
        NodeKind::Mesh { asset } => match world.asset(*asset) {
            Some(asset) => {
                if matches!(asset.geometry, Geometry::Mesh { .. }) {
                    return format!("# {name}: {}", geometry(&asset.geometry));
                }
                let mut words = vec![
                    asset.geometry.kind().to_owned(),
                    name,
                    geometry(&asset.geometry),
                ];
                if !asset.modifiers.is_empty() {
                    words.push(modifiers(&asset.modifiers));
                }
                if asset.smooth_angle != DEFAULT_SMOOTH_ANGLE {
                    words.push(format!("angle={}", number(asset.smooth_angle)));
                }
                words
            }
            None => return format!("# {name}: missing asset"),
        },
        NodeKind::Light(light) => {
            let kind = match light.kind {
                LightKind::Sun => "sun",
                LightKind::Point => "point",
            };
            let mut options = format!(
                "type={kind} color={} power={} range={}",
                to_hex(light.color),
                number(light.intensity),
                number(light.range)
            );
            if let Some(size) = light.size {
                options += &format!(" size={}", number(size));
            }
            vec!["light".into(), name, options]
        }
        NodeKind::Camera(camera) => {
            let mut words = vec!["camera".into(), name, format!("fov={}", number(camera.fov))];
            for (key, value) in [("aperture", camera.aperture), ("focus", camera.focus)] {
                if value != 0.0 {
                    words.push(format!("{key}={}", number(value)));
                }
            }
            words
        }
    };
    let t = node.transform;
    let needs_at = matches!(node.kind, NodeKind::Camera(_) | NodeKind::Light(_));
    if t.position != Vec3::ZERO || needs_at {
        words.push(format!("at={}", vector(t.position)));
    }
    if t.rotation != Vec3::ZERO || matches!(node.kind, NodeKind::Light(_)) {
        // Always three numbers: a single one would mean rotation about Y.
        words.push(format!("rot={}", vector(t.rotation)));
    }
    if t.scale != Vec3::ONE {
        words.push(format!("scale={}", vector(t.scale)));
    }
    if let Some(material) = node.material.and_then(|m| world.material(m)) {
        words.push(format!("mat={}", quote(&material.name)));
    }
    if let Some(parent) = node.parent.and_then(|p| names.get(&p)) {
        words.push(format!("parent={}", quote(parent)));
    }
    let mut node = node.clone();
    // Multi line scripts become code files.
    for behavior in &mut node.behaviors {
        if let Behavior::Script { source } = behavior
            && (source.contains('\n') || (source.contains('"') && source.contains('\'')))
        {
            let path = format!("Source/Scripts/{}.lua", names[&node.id].replace(' ', "_"));
            code.push(format!("code {path}\n{}\nendcode", source.trim_end()));
            *source = format!("@{path}");
        }
    }
    words.extend(traits(&node));
    words.join(" ")
}

fn preorder(scene: &Scene, only: Option<NodeId>) -> Vec<NodeId> {
    match only {
        Some(id) => scene.subtree(id),
        None => scene.roots().flat_map(|r| scene.subtree(r.id)).collect(),
    }
}

/// Script recreating a scene, or just the subtree of `only`.
pub fn scene(world: &World, scene: &Scene, only: Option<NodeId>) -> String {
    let order = preorder(scene, only);
    // Parents are referenced by name, so names have to be unique.
    let mut taken = HashSet::new();
    let mut names = HashMap::new();
    for &id in &order {
        let Some(node) = scene.get(id) else { continue };
        let name = std::iter::once(node.name.clone())
            .chain((2..).map(|i| format!("{}_{i}", node.name)))
            .find(|n| !taken.contains(n))
            .expect("unbounded names");
        taken.insert(name.clone());
        names.insert(id, name);
    }

    let mut lines = Vec::new();
    if only.is_none() {
        let env = scene.environment;
        if env != Default::default() {
            let fog = if env.fog != 0.0 {
                format!(" fog={}", number(env.fog))
            } else {
                String::new()
            };
            let wind = if env.wind != [0.0; 3] {
                format!(" wind={}", vector(Vec3::from(env.wind)))
            } else {
                String::new()
            };
            lines.push(format!(
                "env sky={} horizon={} ambient={} gravity={}{fog}{wind}",
                to_hex(env.sky_top),
                to_hex(env.sky_horizon),
                number(env.ambient),
                number(env.gravity)
            ));
        }
    }
    let mut seen = HashSet::new();
    lines.extend(
        order
            .iter()
            .filter_map(|&id| scene.get(id)?.material)
            .filter(|m| seen.insert(*m))
            .filter_map(|m| world.material(m))
            .filter(|m| !is_preset(m))
            .map(material_line),
    );
    let mut code = Vec::new();
    let nodes: Vec<String> = order
        .iter()
        .filter_map(|&id| scene.get(id))
        .map(|node| statement(world, node, &names, &mut code))
        .collect();
    lines.extend(code);
    lines.extend(nodes);
    for node in order.iter().filter_map(|&id| scene.get(id)) {
        // Raw meshes are only a comment above, so they cannot be keyed.
        let raw = node
            .asset()
            .and_then(|a| world.asset(a))
            .is_some_and(|a| matches!(a.geometry, Geometry::Mesh { .. }));
        if let Some(animation) = animation::of(&node.behaviors).filter(|_| !raw) {
            lines.extend(key_lines(&names[&node.id], animation));
        }
    }
    lines.join("\n")
}
