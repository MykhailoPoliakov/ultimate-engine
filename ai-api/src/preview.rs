//! Pictures of a scene for a model (or person) to look at: fast previews and
//! path traced renders, still or animated.

use glam::{Quat, Vec3};
use ultimate_engine_core::query::{node_bounds, own_bounds, scene_bounds};
use ultimate_engine_core::{Aabb, Geometry, MeshCache, Scene, World, animation};
use ultimate_engine_render::{
    Headless, Image, OrbitCamera, RenderMode, RenderOptions, TraceSettings, View, id_legend,
};
use ultimate_engine_script::Session;

/// Samples per pixel of a path traced picture unless asked otherwise.
pub const DEFAULT_SAMPLES: u32 = 128;
/// Poses blended for one motion blurred frame.
const BLUR_STEPS: usize = 8;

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
    /// Path trace with this many samples per pixel instead of rasterising.
    pub trace: Option<(u32, TraceSettings)>,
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
            trace: None,
        }
    }
}

/// A run of frames.
#[derive(Clone, Copy, Debug)]
pub struct Sequence {
    pub frames: u32,
    pub fps: u16,
    /// Degrees the camera circles the subject over the whole run.
    pub orbit: f32,
    /// How much of each frame the shutter is open, for motion blur.
    pub shutter: f32,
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

/// What the camera should frame, over the whole animation if asked.
fn framing(
    session: &Session,
    shot: &Shot,
    animated: bool,
    cache: &mut MeshCache,
) -> Result<Aabb, String> {
    let world = &session.world;
    let scene = session.current_scene();
    let mut pick = |scene: &Scene| match &shot.target {
        Some(target) => {
            let ids: Vec<_> = scene
                .nodes()
                .filter(|n| n.name == *target || n.tags.contains(target))
                .map(|n| n.id)
                .collect();
            if ids.is_empty() {
                return Err(format!("no node '{target}'"));
            }
            Ok(ids.iter().fold(Aabb::EMPTY, |b, &id| {
                b.union(node_bounds(world, scene, id, cache))
            }))
        }
        None => Ok(subject(world, scene, cache)),
    };
    if !animated {
        return pick(scene);
    }
    // Frame the whole motion, so pictures at different times line up.
    let length = animation::scene_duration(scene);
    (0..=8).try_fold(Aabb::EMPTY, |b, i| {
        let pose = animation::posed(scene, length * i as f32 / 8.0);
        Ok(b.union(pick(&pose)?))
    })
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

/// Turns the camera about the vertical axis through what it looks at.
fn orbit(mut view: View, degrees: f32) -> View {
    if degrees != 0.0 {
        let turn = Quat::from_rotation_y(degrees.to_radians());
        view.eye = view.target + turn * (view.eye - view.target);
        view.up = turn * view.up;
    }
    view
}

/// Renders previews, opening the GPU on first use.
#[derive(Default)]
pub struct Preview {
    gpu: Option<Headless>,
    cache: MeshCache,
}

impl Preview {
    fn gpu(&mut self) -> Result<&mut Headless, String> {
        let gpu = match self.gpu.take() {
            Some(gpu) => gpu,
            None => Headless::new()?,
        };
        Ok(self.gpu.insert(gpu))
    }

    /// The image, plus a colour legend in `ids` mode.
    pub fn capture(&mut self, session: &Session, shot: &Shot) -> Result<(Image, String), String> {
        let posed = shot
            .time
            .map(|t| animation::posed(session.current_scene(), t));
        let scene = posed.as_deref().unwrap_or(session.current_scene());
        let world = &session.world;
        self.cache.prune(world);
        let bounds = framing(session, shot, shot.time.is_some(), &mut self.cache)?;
        let view = view(shot, scene, bounds)?;
        let image = match shot.trace {
            Some((samples, settings)) => self.gpu()?.trace(
                world,
                &[(scene, view)],
                &settings,
                shot.width,
                shot.height,
                samples,
                |_, _| true,
            )?,
            None => {
                let options = RenderOptions {
                    mode: shot.mode,
                    grid: shot.mode == RenderMode::Shaded,
                    ..RenderOptions::default()
                };
                self.gpu()?
                    .capture(world, scene, &view, &options, shot.width, shot.height)?
            }
        };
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

    /// The last traced picture's linear radiance, for `.hdr` files.
    pub fn hdr(&mut self) -> Result<Vec<[f32; 3]>, String> {
        self.gpu()?.traced_hdr()
    }

    /// Frames of an animation, starting at the shot's time. `progress` gets
    /// frames done.
    pub fn sequence(
        &mut self,
        session: &Session,
        shot: &Shot,
        sequence: Sequence,
        mut progress: impl FnMut(u32),
    ) -> Result<Vec<Image>, String> {
        let world = &session.world;
        let rest = session.current_scene();
        self.cache.prune(world);
        let bounds = framing(session, shot, true, &mut self.cache)?;
        let start = shot.time.unwrap_or(0.0);
        let frame_time = 1.0 / f32::from(sequence.fps.max(1));
        let shutter = sequence.shutter.clamp(0.0, 1.0);
        let steps = if shutter > 0.0 && shot.trace.is_some() {
            BLUR_STEPS
        } else {
            1
        };
        let mut images = Vec::new();
        for frame in 0..sequence.frames {
            let moments: Vec<(Scene, View)> = (0..steps)
                .map(|step| {
                    let part = if steps > 1 {
                        (step as f32 + 0.5) / steps as f32 * shutter
                    } else {
                        0.0
                    };
                    let time = start + (frame as f32 + part) * frame_time;
                    let scene = animation::posed(rest, time).into_owned();
                    let turn = sequence.orbit * (frame as f32 + part) / sequence.frames as f32;
                    let view = orbit(view(shot, &scene, bounds)?, turn);
                    Ok::<_, String>((scene, view))
                })
                .collect::<Result<_, _>>()?;
            let image = match shot.trace {
                Some((samples, mut settings)) => {
                    // Fresh noise every frame, so it does not stick to the screen.
                    settings.seed = settings.seed.wrapping_add(frame);
                    let borrowed: Vec<(&Scene, View)> =
                        moments.iter().map(|(s, v)| (s, *v)).collect();
                    self.gpu()?.trace(
                        world,
                        &borrowed,
                        &settings,
                        shot.width,
                        shot.height,
                        samples,
                        |_, _| true,
                    )?
                }
                None => {
                    let (scene, view) = &moments[0];
                    let options = RenderOptions {
                        mode: shot.mode,
                        grid: false,
                        ..RenderOptions::default()
                    };
                    self.gpu()?
                        .capture(world, scene, view, &options, shot.width, shot.height)?
                }
            };
            images.push(image);
            progress(frame + 1);
        }
        Ok(images)
    }
}
