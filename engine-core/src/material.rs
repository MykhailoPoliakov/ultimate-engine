use serde::{Deserialize, Serialize};

use crate::id::MaterialId;

/// Physically based surface. Colours are sRGB in 0..1.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Material {
    pub id: MaterialId,
    pub name: String,
    pub color: [f32; 3],
    #[serde(default)]
    pub metallic: f32,
    #[serde(default = "default_roughness")]
    pub roughness: f32,
    /// Light emitted in the surface colour.
    #[serde(default)]
    pub emissive: f32,
    /// Size of a checker tile in metres; 0 disables the pattern.
    #[serde(default)]
    pub checker: f32,
    /// How much light passes through, as in glass or water.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub transmission: f32,
    /// Index of refraction of transmissive surfaces.
    #[serde(default = "default_ior", skip_serializing_if = "is_default_ior")]
    pub ior: f32,
    /// A thin glossy layer on top, like car paint or varnish.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub coat: f32,
}

fn default_roughness() -> f32 {
    0.6
}

fn default_ior() -> f32 {
    1.5
}

fn is_zero(v: &f32) -> bool {
    *v == 0.0
}

fn is_default_ior(v: &f32) -> bool {
    *v == default_ior()
}

/// `(name, colour, metallic, roughness, emissive)`
const PRESETS: &[(&str, u32, f32, f32, f32)] = &[
    ("default", 0xb8bcc4, 0.0, 0.6, 0.0),
    ("white", 0xf2f2ee, 0.0, 0.6, 0.0),
    ("black", 0x17171a, 0.0, 0.5, 0.0),
    ("gray", 0x7d7f85, 0.0, 0.7, 0.0),
    ("red", 0xc0392b, 0.0, 0.55, 0.0),
    ("orange", 0xe67e22, 0.0, 0.55, 0.0),
    ("yellow", 0xf1c40f, 0.0, 0.55, 0.0),
    ("green", 0x3fa34d, 0.0, 0.6, 0.0),
    ("blue", 0x2e75d0, 0.0, 0.5, 0.0),
    ("purple", 0x8e44ad, 0.0, 0.5, 0.0),
    ("wood", 0x9a6b3f, 0.0, 0.7, 0.0),
    ("darkwood", 0x5a3a22, 0.0, 0.65, 0.0),
    ("stone", 0x8c8a84, 0.0, 0.9, 0.0),
    ("brick", 0xa4503a, 0.0, 0.85, 0.0),
    ("grass", 0x5d8c3a, 0.0, 0.95, 0.0),
    ("leaf", 0x3d7a32, 0.0, 0.8, 0.0),
    ("sand", 0xd9c38c, 0.0, 0.95, 0.0),
    ("snow", 0xeef4ff, 0.0, 0.8, 0.0),
    ("water", 0x2a6fa8, 0.1, 0.08, 0.0),
    ("plastic", 0xd8d8dc, 0.0, 0.35, 0.0),
    ("ceramic", 0xece7df, 0.0, 0.15, 0.0),
    ("rubber", 0x222226, 0.0, 0.95, 0.0),
    ("metal", 0xb5b8bd, 1.0, 0.35, 0.0),
    ("chrome", 0xdfe3e8, 1.0, 0.08, 0.0),
    ("gold", 0xf5c45a, 1.0, 0.25, 0.0),
    ("copper", 0xd4845a, 1.0, 0.35, 0.0),
    ("glow", 0xffd27a, 0.0, 0.5, 3.0),
    ("neon", 0x39f0d0, 0.0, 0.5, 4.0),
    ("lava", 0xff5a1f, 0.0, 0.7, 2.0),
    ("glass", 0xf4fbff, 0.0, 0.0, 0.0),
    ("frosted", 0xf4fbff, 0.0, 0.3, 0.0),
    ("diamond", 0xffffff, 0.0, 0.0, 0.0),
    ("mirror", 0xf4f6f8, 1.0, 0.0, 0.0),
    ("carpaint", 0xb0141e, 0.3, 0.35, 0.0),
];

/// `(name, transmission, ior, coat)` for presets that need them.
const OPTICS: &[(&str, f32, f32, f32)] = &[
    ("glass", 1.0, 1.5, 0.0),
    ("frosted", 1.0, 1.5, 0.0),
    ("diamond", 1.0, 2.42, 0.0),
    ("carpaint", 0.0, 1.5, 1.0),
];

impl Material {
    pub fn new(name: impl Into<String>, color: [f32; 3]) -> Self {
        Self {
            id: MaterialId::new(),
            name: name.into(),
            color,
            metallic: 0.0,
            roughness: default_roughness(),
            emissive: 0.0,
            checker: 0.0,
            transmission: 0.0,
            ior: default_ior(),
            coat: 0.0,
        }
    }

    /// A ready made material by name.
    pub fn preset(name: &str) -> Option<Self> {
        let &(name, color, metallic, roughness, emissive) = PRESETS.iter().find(|p| p.0 == name)?;
        let mut material = Self {
            metallic,
            roughness,
            emissive,
            ..Self::new(name, rgb(color))
        };
        if let Some(&(_, transmission, ior, coat)) = OPTICS.iter().find(|o| o.0 == name) {
            material.transmission = transmission;
            material.ior = ior;
            material.coat = coat;
        }
        Some(material)
    }

    pub fn preset_names() -> impl Iterator<Item = &'static str> {
        PRESETS.iter().map(|p| p.0)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.name.trim().is_empty() {
            return Err("materials need a name".into());
        }
        let unit = |v: f32| (0.0..=1.0).contains(&v);
        let valid = self.color.iter().all(|&c| unit(c))
            && unit(self.metallic)
            && unit(self.roughness)
            && (0.0..=1000.0).contains(&self.emissive)
            && (0.0..=1000.0).contains(&self.checker)
            && unit(self.transmission)
            && unit(self.coat)
            && (1.0..=4.0).contains(&self.ior);
        valid
            .then_some(())
            .ok_or_else(|| format!("material '{}' has values out of range", self.name))
    }
}

pub fn rgb(hex: u32) -> [f32; 3] {
    [16, 8, 0].map(|shift| ((hex >> shift) & 0xff) as f32 / 255.0)
}

/// Parses `#rrggbb` or `#rgb`.
pub fn parse_hex(text: &str) -> Option<[f32; 3]> {
    let digits = text.strip_prefix('#')?;
    if !digits.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let value = u32::from_str_radix(digits, 16).ok()?;
    match digits.len() {
        6 => Some(rgb(value)),
        3 => Some([8, 4, 0].map(|shift| ((value >> shift) & 0xf) as f32 * 17.0 / 255.0)),
        _ => None,
    }
}

pub fn to_hex(color: [f32; 3]) -> String {
    let [r, g, b] = color.map(|c| (c.clamp(0.0, 1.0) * 255.0).round() as u8);
    format!("#{r:02x}{g:02x}{b:02x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_colours_round_trip_and_reject_junk() {
        assert_eq!(to_hex(parse_hex("#1a2B3c").unwrap()), "#1a2b3c");
        assert_eq!(to_hex(parse_hex("#f80").unwrap()), "#ff8800");
        assert_eq!(parse_hex("#12345"), None);
        assert_eq!(parse_hex("#+12345"), None);
        assert_eq!(parse_hex("red"), None);
    }
}
