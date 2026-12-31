//! `key=value` options of a statement and their conversion to engine data.

use glam::{Vec2, Vec3};
use ultimate_engine_core::geometry::{Axis, SdfKind, SdfShape};
use ultimate_engine_core::material::parse_hex;
use ultimate_engine_core::{
    Behavior, Body, BodyKind, Geometry, Joint, JointKind, Material, Modifier, Pin, Transform,
};

use crate::syntax::{Scope, Token};

/// Bare words that act as switches.
pub const FLAGS: [&str; 8] = [
    "player", "collect", "hazard", "goal", "sensor", "hidden", "visible", "keep",
];
/// Values taken literally, without `$` or `{}` expansion.
const LITERAL: [&str; 2] = ["script", "desc"];

#[derive(Clone, Debug, Default)]
pub struct Args {
    pub positional: Vec<String>,
    /// `key=value` pairs in order; keys may repeat.
    options: Vec<(String, String)>,
    /// `-key` removals.
    pub removals: Vec<String>,
}

fn key_of(token: &Token) -> Option<(&str, &str)> {
    let (key, value) = token.text.split_once('=')?;
    let plain = !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    plain.then_some((key, value))
}

impl Args {
    /// Parses the words after the verb.
    pub fn parse(tokens: &[Token], scope: &mut Scope) -> Result<Self, String> {
        let mut args = Self::default();
        for token in tokens {
            if let Some((key, value)) = key_of(token) {
                let value = if LITERAL.contains(&key) {
                    value.to_owned()
                } else {
                    scope.expand(value)?
                };
                args.options.push((key.to_owned(), value));
                continue;
            }
            let text = scope.expand(&token.text)?;
            if !token.quoted && !args.positional.is_empty() && FLAGS.contains(&text.as_str()) {
                args.options.push((text, String::new()));
            } else if !token.quoted
                && !args.positional.is_empty()
                && text.len() > 1
                && text.starts_with('-')
                && text[1..].chars().all(|c| c.is_ascii_alphabetic())
            {
                args.removals.push(text[1..].to_owned());
            } else {
                args.positional.push(text);
            }
        }
        Ok(args)
    }

    pub fn name(&self) -> Option<&str> {
        self.positional.first().map(String::as_str)
    }

    /// Removes and returns the last value given for `key`.
    pub fn take(&mut self, key: &str) -> Option<String> {
        let mut found = None;
        self.options.retain(|(k, v)| {
            if k == key {
                found = Some(v.clone());
                false
            } else {
                true
            }
        });
        found
    }

    /// Removes every option whose key passes `wanted`, keeping their order.
    pub fn drain(&mut self, wanted: impl Fn(&str) -> bool) -> Vec<(String, String)> {
        let (taken, kept) = std::mem::take(&mut self.options)
            .into_iter()
            .partition(|(k, _)| wanted(k));
        self.options = kept;
        taken
    }

    pub fn flag(&mut self, key: &str) -> bool {
        self.take(key).is_some_and(|v| v != "false" && v != "0")
    }

    pub fn has(&self, key: &str) -> bool {
        self.options.iter().any(|(k, _)| k == key)
    }

    /// The remaining options, for diagnostics and forwarding.
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.options.iter().map(|(k, _)| k.as_str())
    }

    /// Fails if anything was not understood.
    pub fn finish(&self, verb: &str, known: &[&str]) -> Result<(), String> {
        let Some(key) = self
            .keys()
            .next()
            .or(self.removals.first().map(String::as_str))
        else {
            return Ok(());
        };
        let hint = closest(key, known.iter().copied())
            .map_or_else(String::new, |k| format!("; did you mean '{k}'?"));
        Err(format!("{verb}: unknown option '{key}'{hint}"))
    }

    /// Fails on options that neither the statement nor nodes understand.
    pub fn finish_except(&self, verb: &str, known: &[&str]) -> Result<(), String> {
        let unknown = self.keys().find(|k| !known.contains(k));
        match unknown {
            None => Ok(()),
            Some(key) => {
                let hint = closest(key, known.iter().copied())
                    .map_or_else(String::new, |k| format!("; did you mean '{k}'?"));
                Err(format!("{verb}: unknown option '{key}'{hint}"))
            }
        }
    }

    pub fn without_positional(&self) -> Self {
        Self {
            positional: Vec::new(),
            ..self.clone()
        }
    }

    pub fn float(&mut self, key: &str, scope: &mut Scope) -> Result<Option<f32>, String> {
        self.take(key).map(|v| float(&v, key, scope)).transpose()
    }

    pub fn vec3(&mut self, key: &str, scope: &mut Scope) -> Result<Option<Vec3>, String> {
        self.take(key).map(|v| vec3(&v, key, scope)).transpose()
    }
}

/// The nearest known word within a small edit distance.
pub fn closest<'a>(word: &str, known: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let distance = |a: &str, b: &str| {
        let b: Vec<char> = b.chars().collect();
        let mut row: Vec<usize> = (0..=b.len()).collect();
        for (i, x) in a.chars().enumerate() {
            let mut diagonal = row[0];
            row[0] = i + 1;
            for j in 0..b.len() {
                let cost = diagonal + usize::from(x != b[j]);
                diagonal = row[j + 1];
                row[j + 1] = cost.min(row[j] + 1).min(row[j + 1] + 1);
            }
        }
        row[b.len()]
    };
    known
        .map(|k| (distance(word, k), k))
        .filter(|&(d, k)| d <= 2 && d < k.len())
        .min_by_key(|&(d, _)| d)
        .map(|(_, k)| k)
}

pub fn float(text: &str, key: &str, scope: &mut Scope) -> Result<f32, String> {
    scope.eval(text).map_err(|e| format!("{key}: {e}"))
}

/// Splits on commas that are not inside parentheses.
pub fn components(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut depth, mut start) = (0i32, 0);
    for (i, c) in text.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(&text[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&text[start..]);
    parts
}

fn floats(text: &str, key: &str, scope: &mut Scope) -> Result<Vec<f32>, String> {
    components(text)
        .into_iter()
        .map(|c| float(c, key, scope))
        .collect()
}

/// `x,y,z`, or one number for all three.
pub fn vec3(text: &str, key: &str, scope: &mut Scope) -> Result<Vec3, String> {
    match floats(text, key, scope)?.as_slice() {
        [v] => Ok(Vec3::splat(*v)),
        [x, y, z] => Ok(Vec3::new(*x, *y, *z)),
        other => Err(format!("{key}: expected x,y,z, got {} values", other.len())),
    }
}

fn vec2(text: &str, key: &str, scope: &mut Scope) -> Result<Vec2, String> {
    match floats(text, key, scope)?.as_slice() {
        [v] => Ok(Vec2::splat(*v)),
        [x, y] => Ok(Vec2::new(*x, *y)),
        other => Err(format!("{key}: expected x,y, got {} values", other.len())),
    }
}

/// Point lists are separated by `|`, `;` or spaces (inside quotes).
fn list(text: &str) -> impl Iterator<Item = &str> {
    text.split(['|', ';', ' ']).filter(|p| !p.is_empty())
}

fn points3(text: &str, key: &str, scope: &mut Scope) -> Result<Vec<Vec3>, String> {
    list(text).map(|p| vec3(p, key, scope)).collect()
}

fn points2(text: &str, key: &str, scope: &mut Scope) -> Result<Vec<Vec2>, String> {
    list(text).map(|p| vec2(p, key, scope)).collect()
}

pub const KINDS: [&str; 14] = [
    "box", "sphere", "cylinder", "cone", "capsule", "torus", "plane", "wedge", "lathe", "extrude",
    "tube", "bezier", "blob", "mesh",
];

pub const GEOMETRY_KEYS: [&str; 17] = [
    "size", "w", "h", "d", "bevel", "r", "top", "t", "seg", "profile", "points", "path", "shapes",
    "smooth", "res", "bulge", "r2",
];

fn blob_shape(text: &str, scope: &mut Scope) -> Result<SdfShape, String> {
    let (subtract, text) = text
        .strip_prefix('-')
        .map_or((false, text), |rest| (true, rest));
    let mut parts = text.split(':');
    let kind = match parts.next() {
        Some("sphere") => SdfKind::Sphere,
        Some("box") => SdfKind::Box,
        _ => return Err("shapes are sphere:x,y,z:r or box:x,y,z:w,h,d".into()),
    };
    let center = vec3(parts.next().ok_or("shape needs a centre")?, "shapes", scope)?;
    let size = vec3(parts.next().ok_or("shape needs a size")?, "shapes", scope)?;
    Ok(SdfShape {
        kind,
        center,
        size,
        subtract,
    })
}

/// Builds a shape of `kind`, taking unspecified parameters from `base`.
pub fn geometry(
    kind: &str,
    args: &mut Args,
    base: Option<&Geometry>,
    scope: &mut Scope,
) -> Result<Geometry, String> {
    let w = args.float("w", scope)?;
    let d = args.float("d", scope)?;
    let h = args.float("h", scope)?;
    let r = args.float("r", scope)?;
    let box_size = |args: &mut Args, scope: &mut Scope, current: Vec3| -> Result<Vec3, String> {
        let mut size = args.vec3("size", scope)?.unwrap_or(current);
        size.x = w.unwrap_or(size.x);
        size.y = h.unwrap_or(size.y);
        size.z = d.unwrap_or(size.z);
        Ok(size)
    };
    let wrong = || format!("this is not a {kind}");
    Ok(match kind {
        "box" => {
            let (size, bevel) = match base {
                Some(Geometry::Box { size, bevel }) => (*size, *bevel),
                _ => (Vec3::ONE, 0.0),
            };
            Geometry::Box {
                size: box_size(args, scope, size)?,
                bevel: args.float("bevel", scope)?.unwrap_or(bevel),
            }
        }
        "wedge" => {
            let size = match base {
                Some(Geometry::Wedge { size }) => *size,
                _ => Vec3::ONE,
            };
            Geometry::Wedge {
                size: box_size(args, scope, size)?,
            }
        }
        "sphere" => {
            let radius = match base {
                Some(Geometry::Sphere { radius }) => *radius,
                _ => 0.5,
            };
            Geometry::Sphere {
                radius: r.unwrap_or(radius),
            }
        }
        "cylinder" | "cone" => {
            let (radius, top, height) = match base {
                Some(Geometry::Cylinder {
                    radius,
                    top_radius,
                    height,
                }) => (*radius, *top_radius, *height),
                _ if kind == "cone" => (0.5, 0.0, 1.0),
                _ => (0.5, 0.5, 1.0),
            };
            let new_radius = r.unwrap_or(radius);
            // A plain cylinder stays one when only its radius changes.
            let follows = radius == top;
            let top = match args.take("top").or_else(|| args.take("r2")) {
                Some(v) => float(&v, "top", scope)?,
                None if follows => new_radius,
                None => top,
            };
            Geometry::Cylinder {
                radius: new_radius,
                top_radius: top,
                height: h.unwrap_or(height),
            }
        }
        "capsule" => {
            let (radius, height) = match base {
                Some(Geometry::Capsule { radius, height }) => (*radius, *height),
                _ => (0.3, 1.2),
            };
            Geometry::Capsule {
                radius: r.unwrap_or(radius),
                height: h.unwrap_or(height),
            }
        }
        "torus" => {
            let (radius, tube) = match base {
                Some(Geometry::Torus { radius, tube }) => (*radius, *tube),
                _ => (0.5, 0.15),
            };
            Geometry::Torus {
                radius: r.unwrap_or(radius),
                tube: args.float("t", scope)?.unwrap_or(tube),
            }
        }
        "plane" => {
            let (size, segments) = match base {
                Some(Geometry::Plane { size, segments }) => (*size, *segments),
                _ => (Vec2::splat(10.0), 1),
            };
            let mut size = match args.take("size") {
                Some(v) => vec2(&v, "size", scope)?,
                None => size,
            };
            size.x = w.unwrap_or(size.x);
            size.y = d.unwrap_or(size.y);
            let segments = args
                .float("seg", scope)?
                .map_or(segments, |s| s.clamp(1.0, 256.0) as u32);
            Geometry::Plane { size, segments }
        }
        "lathe" => {
            let profile = match (args.take("profile"), base) {
                (Some(v), _) => points2(&v, "profile", scope)?,
                (None, Some(Geometry::Lathe { profile })) => profile.clone(),
                _ => return Err("lathe needs profile=r,y|r,y|...".into()),
            };
            Geometry::Lathe { profile }
        }
        "extrude" => {
            let (outline, height) = match base {
                Some(Geometry::Extrude { outline, height }) => (outline.clone(), *height),
                _ => (Vec::new(), 1.0),
            };
            let outline = match args.take("points") {
                Some(v) => points2(&v, "points", scope)?,
                None => outline,
            };
            if outline.is_empty() {
                return Err("extrude needs points=x,z|x,z|x,z".into());
            }
            Geometry::Extrude {
                outline,
                height: h.unwrap_or(height),
            }
        }
        "tube" => {
            let (path, radius) = match base {
                Some(Geometry::Tube { path, radius }) => (path.clone(), *radius),
                _ => (Vec::new(), 0.1),
            };
            let path = match args.take("path") {
                Some(v) => points3(&v, "path", scope)?,
                None => path,
            };
            if path.is_empty() {
                return Err("tube needs path=x,y,z|x,y,z".into());
            }
            Geometry::Tube {
                path,
                radius: r.unwrap_or(radius),
            }
        }
        "bezier" => {
            let points = match args.take("points") {
                Some(v) => points3(&v, "points", scope)?,
                None => {
                    let size = match args.take("size") {
                        Some(v) => Some(vec2(&v, "size", scope)?),
                        None => None,
                    };
                    let bulge = args.float("bulge", scope)?;
                    match base {
                        Some(Geometry::Bezier { points }) if size.is_none() && bulge.is_none() => {
                            points.clone()
                        }
                        _ => patch(size.unwrap_or(Vec2::splat(2.0)), bulge.unwrap_or(0.5)),
                    }
                }
            };
            Geometry::Bezier { points }
        }
        "blob" => {
            let (shapes, smooth, resolution) = match base {
                Some(Geometry::Blob {
                    shapes,
                    smooth,
                    resolution,
                }) => (shapes.clone(), *smooth, *resolution),
                _ => (Vec::new(), 0.25, 48),
            };
            let shapes = match args.take("shapes") {
                Some(v) => list(&v)
                    .map(|s| blob_shape(s, scope))
                    .collect::<Result<_, _>>()?,
                None => shapes,
            };
            if shapes.is_empty() {
                return Err("blob needs shapes=sphere:x,y,z:r|...".into());
            }
            Geometry::Blob {
                shapes,
                smooth: args.float("smooth", scope)?.unwrap_or(smooth),
                resolution: args
                    .float("res", scope)?
                    .map_or(resolution, |v| v.clamp(4.0, 96.0) as u32),
            }
        }
        "mesh" => base.cloned().ok_or_else(wrong)?,
        _ => return Err(wrong()),
    })
}

/// A patch whose four middle control points are raised by `bulge`.
fn patch(size: Vec2, bulge: f32) -> Vec<Vec3> {
    (0..16)
        .map(|i| {
            let (row, column) = (i / 4, i % 4);
            let inner = (1..=2).contains(&row) && (1..=2).contains(&column);
            Vec3::new(
                (row as f32 / 3.0 - 0.5) * size.x,
                if inner { bulge } else { 0.0 },
                (column as f32 / 3.0 - 0.5) * size.y,
            )
        })
        .collect()
}

pub const MODIFIER_KEYS: [&str; 7] = [
    "subdiv", "mirror", "array", "twist", "taper", "noise", "inset",
];

fn direction(text: &str, scope: &mut Scope) -> Result<Vec3, String> {
    Ok(match text {
        "top" => Vec3::Y,
        "bottom" => Vec3::NEG_Y,
        "right" => Vec3::X,
        "left" => Vec3::NEG_X,
        "front" => Vec3::Z,
        "back" => Vec3::NEG_Z,
        other => vec3(other, "direction", scope)?,
    })
}

fn modifier_name(m: &Modifier) -> &'static str {
    match m {
        Modifier::Subdivide { .. } => "subdiv",
        Modifier::Mirror { .. } => "mirror",
        Modifier::Array { .. } => "array",
        Modifier::Twist { .. } => "twist",
        Modifier::Taper { .. } => "taper",
        Modifier::Noise { .. } => "noise",
        Modifier::Extrude { .. } => "extrude",
        Modifier::Inset { .. } => "inset",
    }
}

/// Applies modifier options on top of an existing stack; a new option
/// replaces modifiers of its kind, `none` or `-name` removes them.
pub fn modifiers(
    args: &mut Args,
    current: &[Modifier],
    scope: &mut Scope,
) -> Result<Vec<Modifier>, String> {
    let mut stack: Vec<Modifier> = current.to_vec();
    let removals = std::mem::take(&mut args.removals);
    for removal in removals {
        let before = stack.len();
        stack.retain(|m| modifier_name(m) != removal);
        if stack.len() == before {
            args.removals.push(removal);
        }
    }
    let ordered = args.drain(|k| MODIFIER_KEYS.contains(&k) || k == "extrude");
    stack.retain(|m| !ordered.iter().any(|(k, _)| k == modifier_name(m)));
    for (key, value) in ordered {
        if value == "none" {
            continue;
        }
        let number = |text: &str, scope: &mut Scope| float(text, &key, scope);
        match key.as_str() {
            "subdiv" => stack.push(Modifier::Subdivide {
                levels: number(&value, scope)?.clamp(0.0, 5.0) as u8,
            }),
            "mirror" => {
                for c in value.chars() {
                    let axis = match c {
                        'x' => Axis::X,
                        'y' => Axis::Y,
                        'z' => Axis::Z,
                        _ => return Err("mirror takes axes such as x or xz".into()),
                    };
                    stack.push(Modifier::Mirror { axis });
                }
            }
            "array" => {
                let (count, offset) = value.split_once(':').ok_or("array=count:dx,dy,dz")?;
                stack.push(Modifier::Array {
                    count: number(count, scope)?.clamp(1.0, 512.0) as u32,
                    offset: vec3(offset, "array", scope)?,
                });
            }
            "twist" => stack.push(Modifier::Twist {
                degrees: number(&value, scope)?,
            }),
            "taper" => stack.push(Modifier::Taper {
                factor: number(&value, scope)?,
            }),
            "noise" => {
                let v = floats(&value, "noise", scope)?;
                stack.push(Modifier::Noise {
                    strength: v[0],
                    scale: v.get(1).copied().unwrap_or(1.0),
                    seed: v.get(2).map_or(0, |&s| s as u32),
                });
            }
            "extrude" | "inset" => {
                let (side, amount) = value
                    .split_once(':')
                    .ok_or_else(|| format!("{key}=side:amount, e.g. {key}=top:0.2"))?;
                let direction = direction(side, scope)?;
                let amount = number(amount, scope)?;
                stack.push(if key == "extrude" {
                    Modifier::Extrude {
                        direction,
                        distance: amount,
                    }
                } else {
                    Modifier::Inset { direction, amount }
                });
            }
            _ => {}
        }
    }
    Ok(stack)
}

pub const MATERIAL_KEYS: [&str; 9] = [
    "mat", "color", "rough", "metal", "glow", "checker", "glass", "ior", "coat",
];

/// Surface settings given on a statement.
#[derive(Debug, Default, Clone)]
pub struct Surface {
    pub base: Option<String>,
    pub color: Option<[f32; 3]>,
    /// Set when the colour was given as a preset name.
    pub color_name: Option<String>,
    pub roughness: Option<f32>,
    pub metallic: Option<f32>,
    pub emissive: Option<f32>,
    pub checker: Option<f32>,
    pub transmission: Option<f32>,
    pub ior: Option<f32>,
    pub coat: Option<f32>,
}

impl Surface {
    pub fn take(args: &mut Args, scope: &mut Scope) -> Result<Self, String> {
        let mut base = args.take("mat");
        // `mat=#rrggbb` works too, so generator colour parameters take either.
        let text = args
            .take("color")
            .or_else(|| base.take_if(|b| b.starts_with('#')));
        let color = text.as_deref().map(color).transpose()?;
        Ok(Self {
            base,
            color,
            color_name: text.filter(|t| Material::preset(t).is_some()),
            roughness: args.float("rough", scope)?,
            metallic: args.float("metal", scope)?,
            emissive: args.float("glow", scope)?,
            checker: args.float("checker", scope)?,
            transmission: args.float("glass", scope)?,
            ior: args.float("ior", scope)?,
            coat: args.float("coat", scope)?,
        })
    }

    pub fn is_empty(&self) -> bool {
        self.base.is_none() && !self.overrides()
    }

    /// Settings other than the colour.
    pub fn tweaks(&self) -> bool {
        [
            self.roughness,
            self.metallic,
            self.emissive,
            self.checker,
            self.transmission,
            self.ior,
            self.coat,
        ]
        .iter()
        .any(Option::is_some)
    }

    pub fn overrides(&self) -> bool {
        self.color.is_some() || self.tweaks()
    }

    pub fn apply(&self, material: &mut Material) {
        material.color = self.color.unwrap_or(material.color);
        material.roughness = self.roughness.unwrap_or(material.roughness);
        material.metallic = self.metallic.unwrap_or(material.metallic);
        material.emissive = self.emissive.unwrap_or(material.emissive);
        material.checker = self.checker.unwrap_or(material.checker);
        material.transmission = self.transmission.unwrap_or(material.transmission);
        material.ior = self.ior.unwrap_or(material.ior);
        material.coat = self.coat.unwrap_or(material.coat);
    }
}

/// `#rrggbb` or the name of a preset.
pub fn color(text: &str) -> Result<[f32; 3], String> {
    parse_hex(text)
        .or_else(|| Material::preset(text).map(|m| m.color))
        .ok_or_else(|| format!("'{text}' is not a colour (use #rrggbb or a preset name)"))
}

pub const BEHAVIOR_KEYS: [&str; 29] = [
    "spin", "move", "period", "player", "jump", "speed", "follow", "offset", "chase", "patrol",
    "collect", "hazard", "goal", "lookat", "script", "joint", "to", "anchor", "axis", "limits",
    "motor", "length", "spring", "damping", "emit", "life", "spread", "particle", "weight",
];

/// `joint=hinge to=frame anchor=-0.5,0,0 axis=y limits=0,90 motor=45`
fn joint(
    args: &mut Args,
    current: Option<&Behavior>,
    scope: &mut Scope,
) -> Result<Option<Behavior>, String> {
    let given = [
        "joint", "to", "anchor", "axis", "limits", "motor", "length", "spring", "damping",
    ]
    .iter()
    .any(|k| args.has(k));
    if !given {
        return Ok(None);
    }
    let mut joint = match current {
        Some(Behavior::Joint(j)) => j.clone(),
        _ if args.has("joint") => Joint::default(),
        _ => {
            return Err(
                "to=, anchor=, axis=, ... need joint=hinge|slider|ball|fixed|rope|spring".into(),
            );
        }
    };
    if let Some(kind) = args.take("joint").filter(|k| !k.is_empty()) {
        joint.joint = JointKind::parse(&kind).ok_or_else(|| {
            format!("joint={kind}? use hinge, slider, ball, fixed, rope or spring")
        })?;
    }
    if let Some(to) = args.take("to") {
        joint.to = if to == "world" { String::new() } else { to };
    }
    if let Some(anchor) = args.vec3("anchor", scope)? {
        joint.anchor = anchor;
    }
    if let Some(axis) = args.take("axis") {
        joint.axis = match axis.as_str() {
            "x" => Vec3::X,
            "y" => Vec3::Y,
            "z" => Vec3::Z,
            other => vec3(other, "axis", scope)?,
        };
    }
    if let Some(limits) = args.take("limits") {
        joint.limits = match floats(&limits, "limits", scope)?.as_slice() {
            [] => None,
            [low, high] => Some([low.min(*high), low.max(*high)]),
            _ => return Err("limits=low,high (degrees for hinges, metres for sliders)".into()),
        };
    }
    joint.motor = args.float("motor", scope)?.unwrap_or(joint.motor);
    joint.length = args.float("length", scope)?.unwrap_or(joint.length);
    joint.stiffness = args.float("spring", scope)?.unwrap_or(joint.stiffness);
    joint.damping = args.float("damping", scope)?.unwrap_or(joint.damping);
    Ok(Some(Behavior::Joint(joint)))
}

/// `emit=40 life=2 speed=3 spread=20 particle=0.05`
fn emitter(
    args: &mut Args,
    current: Option<&Behavior>,
    scope: &mut Scope,
) -> Result<Option<Behavior>, String> {
    let old = match current {
        Some(Behavior::Emit(e)) => Some(*e),
        _ => None,
    };
    let keys = ["emit", "life", "spread", "particle", "weight"];
    if !keys.iter().any(|k| args.has(k)) && !(old.is_some() && args.has("speed")) {
        return Ok(None);
    }
    let mut emitter = old.unwrap_or_default();
    if let Some(rate) = args.take("emit").filter(|v| !v.is_empty()) {
        emitter.rate = float(&rate, "emit", scope)?;
    } else if old.is_none() && !args.has("life") {
        return Err("spread= and particle= need emit=per_second".into());
    }
    emitter.life = args.float("life", scope)?.unwrap_or(emitter.life);
    emitter.speed = args.float("speed", scope)?.unwrap_or(emitter.speed);
    emitter.spread = args.float("spread", scope)?.unwrap_or(emitter.spread);
    emitter.size = args.float("particle", scope)?.unwrap_or(emitter.size);
    emitter.weight = args.float("weight", scope)?.unwrap_or(emitter.weight);
    Ok(Some(Behavior::Emit(emitter)))
}

/// Adds, updates and removes gameplay behaviors.
pub fn behaviors(
    args: &mut Args,
    current: &mut Vec<Behavior>,
    scope: &mut Scope,
) -> Result<(), String> {
    let removals = std::mem::take(&mut args.removals);
    for removal in removals {
        let before = current.len();
        current.retain(|b| b.kind() != removal);
        if current.len() == before {
            args.removals.push(removal);
        }
    }
    let put = |behavior: Behavior, current: &mut Vec<Behavior>| {
        current.retain(|b| b.kind() != behavior.kind());
        current.push(behavior);
    };
    let existing =
        |current: &[Behavior], kind: &str| current.iter().find(|b| b.kind() == kind).cloned();

    if let Some(v) = args.take("spin") {
        let parts = floats(&v, "spin", scope)?;
        let speed = match parts.as_slice() {
            [y] => Vec3::new(0.0, *y, 0.0),
            [x, y, z] => Vec3::new(*x, *y, *z),
            _ => return Err("spin=deg_per_second or x,y,z".into()),
        };
        put(Behavior::Spin { speed }, current);
    }
    let (offset, period) = (args.take("move"), args.float("period", scope)?);
    if offset.is_some() || (period.is_some() && existing(current, "move").is_some()) {
        let (old_offset, old_period) = match existing(current, "move") {
            Some(Behavior::Move { offset, period }) => (offset, period),
            _ => (Vec3::Y, 4.0),
        };
        put(
            Behavior::Move {
                offset: offset.map_or(Ok(old_offset), |v| vec3(&v, "move", scope))?,
                period: period.unwrap_or(old_period),
            },
            current,
        );
    }

    if let Some(behavior) = joint(args, existing(current, "joint").as_ref(), scope)? {
        put(behavior, current);
    }
    // Before the movers, which would otherwise claim `speed=`.
    if let Some(behavior) = emitter(args, existing(current, "emit").as_ref(), scope)? {
        put(behavior, current);
    }

    let player = args.take("player");
    let jump = args.float("jump", scope)?;
    let speed = args.float("speed", scope)?;
    let mut speed_used = false;
    if player.is_some()
        || jump.is_some()
        || (speed.is_some() && existing(current, "player").is_some())
    {
        let (mut old_speed, old_jump) = match existing(current, "player") {
            Some(Behavior::Player { speed, jump }) => (speed, jump),
            _ => (5.0, 1.5),
        };
        if let Some(v) = player.filter(|v| !v.is_empty()) {
            old_speed = float(&v, "player", scope)?;
        }
        speed_used = speed.is_some();
        put(
            Behavior::Player {
                speed: speed.unwrap_or(old_speed),
                jump: jump.unwrap_or(old_jump),
            },
            current,
        );
    }

    let offset = args.vec3("offset", scope)?;
    let follow = args.take("follow");
    if follow.is_some() || (offset.is_some() && existing(current, "follow").is_some()) {
        let (old_target, old_offset) = match existing(current, "follow") {
            Some(Behavior::Follow { target, offset }) => (target, offset),
            _ => (String::new(), Vec3::new(0.0, 4.0, 8.0)),
        };
        put(
            Behavior::Follow {
                target: follow.unwrap_or(old_target),
                offset: offset.unwrap_or(old_offset),
            },
            current,
        );
    }

    let chase = args.take("chase");
    if chase.is_some() || (!speed_used && speed.is_some() && existing(current, "chase").is_some()) {
        let (old_target, old_speed) = match existing(current, "chase") {
            Some(Behavior::Chase { target, speed }) => (target, speed),
            _ => (String::new(), 2.0),
        };
        speed_used |= speed.is_some();
        put(
            Behavior::Chase {
                target: chase.unwrap_or(old_target),
                speed: speed.unwrap_or(old_speed),
            },
            current,
        );
    }
    let patrol = args.take("patrol");
    if patrol.is_some() || (!speed_used && speed.is_some() && existing(current, "patrol").is_some())
    {
        let (old_points, old_speed) = match existing(current, "patrol") {
            Some(Behavior::Patrol { points, speed }) => (points, speed),
            _ => (Vec::new(), 2.0),
        };
        speed_used |= speed.is_some();
        put(
            Behavior::Patrol {
                points: patrol.map_or(Ok(old_points), |v| points3(&v, "patrol", scope))?,
                speed: speed.unwrap_or(old_speed),
            },
            current,
        );
    }
    if speed.is_some() && !speed_used {
        return Err("speed= needs player, chase or patrol".into());
    }

    if let Some(v) = args.take("collect") {
        let points = if v.is_empty() {
            1
        } else {
            float(&v, "collect", scope)?.max(0.0) as u32
        };
        put(Behavior::Collect { points }, current);
    }
    if args.flag("hazard") {
        put(Behavior::Hazard, current);
    }
    if args.flag("goal") {
        put(Behavior::Goal, current);
    }
    if let Some(target) = args.take("lookat") {
        put(Behavior::LookAt { target }, current);
    }
    if let Some(source) = args.take("script") {
        put(Behavior::Script { source }, current);
    }
    Ok(())
}

pub const BODY_KEYS: [&str; 9] = [
    "body",
    "mass",
    "bounce",
    "friction",
    "sensor",
    "stiffness",
    "pin",
    "tear",
    "breaks",
];

pub fn body(
    args: &mut Args,
    current: Option<Body>,
    scope: &mut Scope,
) -> Result<Option<Body>, String> {
    if !BODY_KEYS.iter().any(|k| args.has(k)) {
        return Ok(current);
    }
    let mut body = current.unwrap_or_default();
    if let Some(kind) = args.take("body") {
        body.kind = match kind.as_str() {
            "static" => BodyKind::Static,
            "dynamic" => BodyKind::Dynamic,
            "kinematic" => BodyKind::Kinematic,
            "none" => BodyKind::None,
            "cloth" => BodyKind::Cloth,
            "soft" | "jelly" => BodyKind::Soft,
            "rope" => BodyKind::Rope,
            "fluid" | "water" | "liquid" => BodyKind::Fluid,
            "auto" => return Ok(None),
            other => {
                return Err(format!(
                    "body={other}? use static, dynamic, kinematic, cloth, soft, rope, fluid or none"
                ));
            }
        };
    }
    body.mass = args.float("mass", scope)?.unwrap_or(body.mass);
    body.bounce = args.float("bounce", scope)?.unwrap_or(body.bounce);
    body.friction = args.float("friction", scope)?.unwrap_or(body.friction);
    if let Some(v) = args.take("sensor") {
        body.sensor = v != "false" && v != "0";
    }
    body.stiffness = args.float("stiffness", scope)?.unwrap_or(body.stiffness);
    if let Some(pin) = args.take("pin") {
        body.pin = match pin.as_str() {
            "none" => Pin::None,
            "" | "top" => Pin::Top,
            "corners" => Pin::Corners,
            "edges" => Pin::Edges,
            "ends" => Pin::Ends,
            "left" => Pin::Left,
            other => {
                return Err(format!(
                    "pin={other}? use top, left, corners, edges, ends or none"
                ));
            }
        };
    }
    body.tear = args.float("tear", scope)?.unwrap_or(body.tear);
    body.breaks = args.float("breaks", scope)?.unwrap_or(body.breaks);
    body.validate()?;
    Ok(Some(body))
}

pub const TRANSFORM_KEYS: [&str; 3] = ["at", "rot", "scale"];

pub fn transform(
    args: &mut Args,
    current: &mut Transform,
    scope: &mut Scope,
) -> Result<(), String> {
    if let Some(p) = args.vec3("at", scope)? {
        current.position = p;
    }
    if let Some(v) = args.take("rot") {
        let parts = floats(&v, "rot", scope)?;
        current.rotation = match parts.as_slice() {
            // One number turns around the vertical axis, the common case.
            [y] => Vec3::new(0.0, *y, 0.0),
            [x, y, z] => Vec3::new(*x, *y, *z),
            _ => return Err("rot=degrees or x,y,z".into()),
        };
    }
    if let Some(s) = args.vec3("scale", scope)? {
        current.scale = s;
    }
    Ok(())
}
