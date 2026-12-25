//! Keyframe animation of node transforms.

use std::borrow::Cow;

use glam::Vec3;
use serde::{Deserialize, Serialize};

use crate::id::NodeId;
use crate::math::Transform;
use crate::scene::{Behavior, Scene};

pub const MAX_KEYS: usize = 512;
/// Keys closer than this count as the same moment.
const SAME_TIME: f32 = 1e-3;

/// Local transform channels at one moment; absent channels are not keyed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Keyframe {
    pub time: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<Vec3>,
    /// Euler degrees; interpolated per axis so full turns work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotation: Option<Vec3>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<Vec3>,
}

impl Keyframe {
    pub fn is_empty(&self) -> bool {
        self.position.is_none() && self.rotation.is_none() && self.scale.is_none()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Playback {
    #[default]
    Loop,
    Once,
    #[serde(rename = "pingpong")]
    PingPong,
}

impl Playback {
    pub fn name(self) -> &'static str {
        match self {
            Playback::Loop => "loop",
            Playback::Once => "once",
            Playback::PingPong => "pingpong",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Animation {
    /// Sorted by time.
    pub keys: Vec<Keyframe>,
    #[serde(default)]
    pub playback: Playback,
    /// Constant speed between keys instead of easing in and out.
    #[serde(default)]
    pub linear: bool,
}

impl Animation {
    pub fn duration(&self) -> f32 {
        self.keys.last().map_or(0.0, |k| k.time)
    }

    pub fn validate(&self) -> Result<(), String> {
        let finite = |v: Option<Vec3>| v.is_none_or(Vec3::is_finite);
        let ok = !self.keys.is_empty()
            && self.keys.len() <= MAX_KEYS
            && self.keys.iter().all(|k| {
                k.time.is_finite()
                    && k.time >= 0.0
                    && !k.is_empty()
                    && finite(k.position)
                    && finite(k.rotation)
                    && finite(k.scale)
            })
            && self.keys.windows(2).all(|w| w[0].time < w[1].time);
        ok.then_some(())
            .ok_or_else(|| "invalid animation keys".to_owned())
    }

    /// Adds a key, merging channels with one at the same time.
    pub fn set_key(&mut self, key: Keyframe) {
        let index = self.keys.partition_point(|k| k.time < key.time - SAME_TIME);
        match self.keys.get_mut(index) {
            Some(old) if (old.time - key.time).abs() <= SAME_TIME => {
                old.position = key.position.or(old.position);
                old.rotation = key.rotation.or(old.rotation);
                old.scale = key.scale.or(old.scale);
            }
            _ => self.keys.insert(index, key),
        }
    }

    pub fn key_at(&self, time: f32) -> Option<usize> {
        self.keys
            .iter()
            .position(|k| (k.time - time).abs() <= SAME_TIME)
    }

    pub fn remove_key(&mut self, time: f32) -> bool {
        match self.key_at(time) {
            Some(index) => {
                self.keys.remove(index);
                true
            }
            None => false,
        }
    }

    /// Time inside the clip for a running clock.
    pub fn local_time(&self, time: f32) -> f32 {
        let length = self.duration();
        if length <= 0.0 {
            return 0.0;
        }
        let time = time.max(0.0);
        match self.playback {
            Playback::Once => time.min(length),
            // The final key is shown at exactly one length, not wrapped to 0.
            Playback::Loop if time == length => length,
            Playback::Loop => time % length,
            Playback::PingPong => {
                let t = time % (2.0 * length);
                if t > length { 2.0 * length - t } else { t }
            }
        }
    }

    fn channel(&self, time: f32, get: impl Fn(&Keyframe) -> Option<Vec3>) -> Option<Vec3> {
        let mut before = None;
        for key in &self.keys {
            let Some(value) = get(key) else { continue };
            if key.time >= time {
                return Some(match before {
                    Some((start, from)) if key.time > start => {
                        let mut t: f32 = (time - start) / (key.time - start);
                        if !self.linear {
                            t = t * t * (3.0 - 2.0 * t);
                        }
                        Vec3::lerp(from, value, t.clamp(0.0, 1.0))
                    }
                    _ => value,
                });
            }
            before = Some((key.time, value));
        }
        before.map(|(_, value)| value)
    }

    /// The transform at `time`; channels without keys keep `rest`.
    pub fn sample(&self, time: f32, rest: Transform) -> Transform {
        let time = self.local_time(time);
        Transform {
            position: self.channel(time, |k| k.position).unwrap_or(rest.position),
            rotation: self.channel(time, |k| k.rotation).unwrap_or(rest.rotation),
            scale: self.channel(time, |k| k.scale).unwrap_or(rest.scale),
        }
    }
}

/// The animation of a node, if it has one.
pub fn of(behaviors: &[Behavior]) -> Option<&Animation> {
    behaviors.iter().find_map(|b| match b {
        Behavior::Animate(animation) => Some(animation),
        _ => None,
    })
}

/// Longest clip in the scene, in seconds.
pub fn scene_duration(scene: &Scene) -> f32 {
    scene
        .nodes()
        .filter_map(|n| of(&n.behaviors))
        .map(Animation::duration)
        .fold(0.0, f32::max)
}

/// The scene as it looks `time` seconds into its animations.
pub fn posed(scene: &Scene, time: f32) -> Cow<'_, Scene> {
    let moved: Vec<(NodeId, Transform)> = scene
        .nodes()
        .filter_map(|n| Some((n.id, of(&n.behaviors)?.sample(time, n.transform))))
        .collect();
    if moved.is_empty() {
        return Cow::Borrowed(scene);
    }
    let mut scene = scene.clone();
    for (id, transform) in moved {
        if let Some(node) = scene.get_mut(id) {
            node.transform = transform;
        }
    }
    Cow::Owned(scene)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(time: f32, y: f32) -> Keyframe {
        Keyframe {
            time,
            position: Some(Vec3::new(0.0, y, 0.0)),
            ..Keyframe::default()
        }
    }

    fn height(animation: &Animation, time: f32) -> f32 {
        animation.sample(time, Transform::default()).position.y
    }

    #[test]
    fn keys_stay_sorted_and_merge() {
        let mut a = Animation::default();
        a.set_key(key(2.0, 4.0));
        a.set_key(key(0.0, 0.0));
        a.set_key(Keyframe {
            time: 2.0,
            rotation: Some(Vec3::new(0.0, 360.0, 0.0)),
            ..Keyframe::default()
        });
        assert_eq!(a.keys.len(), 2);
        assert!(a.validate().is_ok());
        let halfway = a.sample(1.0, Transform::default());
        assert_eq!(halfway.position.y, 2.0);
        // Only the second key turns, so the angle holds from the start.
        assert_eq!(halfway.rotation.y, 360.0);
        assert_eq!(halfway.scale, Vec3::ONE);
        assert!(a.remove_key(2.0) && !a.remove_key(2.0));
    }

    #[test]
    fn playback_modes_and_easing() {
        let mut a = Animation {
            keys: vec![key(0.0, 0.0), key(2.0, 2.0)],
            linear: true,
            ..Animation::default()
        };
        assert_eq!(height(&a, 2.0), 2.0);
        assert_eq!(height(&a, 2.5), 0.5);
        a.playback = Playback::Once;
        assert_eq!(height(&a, 9.0), 2.0);
        a.playback = Playback::PingPong;
        assert_eq!(height(&a, 2.5), 1.5);
        a.linear = false;
        assert!(height(&a, 0.5) < 0.5, "eased motion starts slowly");
    }
}
