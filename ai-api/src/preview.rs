//! Fast pictures of a scene for a model (or person) to look at.

use glam::Vec3;
use ultimate_engine_core::query::{node_bounds, own_bounds, scene_bounds};
use ultimate_engine_core::{Aabb, Geometry, MeshCache, Scene, World, animation};
use ultimate_engine_render::{
    Headless, Image, OrbitCamera, RenderMode, RenderOptions, View, id_legend,
};
use ultimate_engine_script::Session;

/// What to look at and how.
#[derive(Clone, Debug)]
pub struct Shot {
    /// `iso`, `persp`, `front`, `back`, `left`, `right`, `top` or `camera`.
    pub from: String,
    pub mode: RenderMode,
    /// Frame only nodes matching this name.
    pub target: Option<String>,
    pub width: u32,
    pub height: u32,
    /// Seconds into the animations; the rest pose if not given.
    pub time: Option<f32>,
}

impl Default for Shot {
    fn default() -> Self {
        Self {
            from: "iso".into(),
            mode: RenderMode::Shaded,
            target: None,
            width: 640,
            height: 480,
            time: None,
        }
    }
}

/// Bounds of the objects, ignoring large ground planes that would shrink
/// everything else to a dot.
fn subject(world: &World, scene: &Scene, cache: &mut MeshCache) -> Aabb {
    let objects = scene
        .nodes()
        .filter(|n| scene.is_visible(n.id))
        .filter(|n| {
            !n.asset()
                .and_then(|a| world.asset(a))
                .is_some_and(|a| matches!(a.geometry, Geometry::Plane { .. }))
        })
        .fold(Aabb::EMPTY, |b, n| {
            b.union(own_bounds(world, scene, n, cache))
        });
    if objects.is_empty() {
        scene_bounds(world, scene, cache)
    } else {
        objects
    }
}

/// The camera for a shot of the given bounds.
fn view(shot: &Shot, scene: &Scene, bounds: Aabb) -> Result<View, String> {
    if shot.from == "camera" {
        return View::scene_camera(scene).ok_or_else(|| "the scene has no camera".into());
    }
    let mut camera = OrbitCamera::preset(&shot.from).ok_or_else(|| {
        format!(
            "unknown view '{}' (iso persp front back left right top camera)",
            shot.from
        )
    })?;
    let bounds = if bounds.is_empty() {
        Aabb::new(Vec3::splat(-1.0), Vec3::splat(1.0))
    } else {
        bounds
    };
    camera.frame(bounds, shot.width as f32 / shot.height.max(1) as f32);
    Ok(camera.view())
}

/// Renders previews, opening the GPU on first use.
#[derive(Default)]
pub struct Preview {
    gpu: Option<Headless>,
    cache: MeshCache,
}

impl Preview {
    /// The image, plus a colour legend in `ids` mode.
    pub fn capture(&mut self, session: &Session, shot: &Shot) -> Result<(Image, String), String> {
        let posed = shot
            .time
            .map(|t| animation::posed(session.current_scene(), t));
        let scene = posed.as_deref().unwrap_or(session.current_scene());
        let world = &session.world;
        self.cache.prune(world);
        let bounds = match &shot.target {
            Some(target) => {
                let ids: Vec<_> = scene
                    .nodes()
                    .filter(|n| n.name == *target || n.tags.contains(target))
                    .map(|n| n.id)
                    .collect();
                if ids.is_empty() {
                    return Err(format!("no node '{target}'"));
                }
                ids.iter().fold(Aabb::EMPTY, |b, &id| {
                    b.union(node_bounds(world, scene, id, &mut self.cache))
                })
            }
            None => {
                let bounds = subject(world, scene, &mut self.cache);
                // Frame the whole motion, so pictures at different times line up.
                if shot.time.is_some() {
                    let rest = session.current_scene();
                    let length = animation::scene_duration(rest);
                    (0..=8).fold(bounds, |b, i| {
                        let pose = animation::posed(rest, length * i as f32 / 8.0);
                        b.union(subject(world, &pose, &mut self.cache))
                    })
                } else {
                    bounds
                }
            }
        };
        let view = view(shot, scene, bounds)?;
        let gpu = match self.gpu.take() {
            Some(gpu) => self.gpu.insert(gpu),
            None => self.gpu.insert(Headless::new()?),
        };
        let options = RenderOptions {
            mode: shot.mode,
            grid: shot.mode == RenderMode::Shaded,
            ..RenderOptions::default()
        };
        let image = gpu.capture(world, scene, &view, &options, shot.width, shot.height)?;
        let legend = if shot.mode == RenderMode::Ids {
            id_legend(scene)
                .into_iter()
                .filter_map(|(color, id)| Some(format!("{color}={}", scene.get(id)?.name)))
                .collect::<Vec<_>>()
                .join(" ")
        } else {
            String::new()
        };
        Ok((image, legend))
    }
}
