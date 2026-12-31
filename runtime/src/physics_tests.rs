//! Each simulation checked against what physics says should happen.

use glam::{Vec2, Vec3};
use ultimate_engine_core::{
    Asset, Behavior, Body, BodyKind, Command, Emitter, Geometry, Joint, JointKind, Node, NodeId,
    NodeKind, Pin, SceneId, World,
};

use crate::{Game, Input, STEP};

struct Lab(World, SceneId);

impl Lab {
    /// A floor whose top is at y = 0.
    fn new() -> Self {
        let world = World::new("lab");
        let scene = world.default_scene().unwrap();
        let mut lab = Self(world, scene);
        lab.boxed(
            "floor",
            Vec3::new(30.0, 1.0, 30.0),
            Vec3::new(0.0, -0.5, 0.0),
            |_| {},
        );
        lab
    }

    fn add(&mut self, name: &str, geometry: Geometry, at: Vec3, edit: impl FnOnce(&mut Node)) {
        let asset = Asset::new(name, geometry);
        let id = self.0.scene(self.1).unwrap().next_id();
        let mut node = Node::new(id, name, NodeKind::Mesh { asset: asset.id });
        node.transform.position = at;
        edit(&mut node);
        self.0
            .apply(Command::PutAsset {
                asset: Box::new(asset),
            })
            .unwrap();
        self.0
            .apply(Command::PutNode {
                scene: self.1,
                node: Box::new(node),
            })
            .unwrap();
    }

    fn boxed(&mut self, name: &str, size: Vec3, at: Vec3, edit: impl FnOnce(&mut Node)) {
        self.add(name, Geometry::Box { size, bevel: 0.0 }, at, edit);
    }

    fn game(&self) -> Game {
        Game::new(&self.0, self.1).unwrap()
    }
}

fn body(kind: BodyKind) -> impl FnOnce(&mut Node) {
    move |n| {
        n.body = Some(Body {
            kind,
            ..Body::default()
        })
    }
}

fn run(game: &mut Game, seconds: f32) {
    for _ in 0..(seconds / STEP).round() as usize {
        game.tick(&Input::default());
    }
}

fn node_id(game: &Game, name: &str) -> NodeId {
    game.scene().find(name).unwrap().id
}

fn position(game: &Game, name: &str) -> Vec3 {
    game.scene().world_position(node_id(game, name))
}

/// World space vertices of a simulated shape.
fn vertices(game: &Game, name: &str) -> Vec<Vec3> {
    let node = game.scene().find(name).unwrap();
    let asset = game.world().asset(node.asset().unwrap()).unwrap();
    let matrix = game.scene().world_matrix(node.id);
    match &asset.geometry {
        Geometry::Mesh { mesh } => mesh
            .positions
            .iter()
            .map(|&p| matrix.transform_point3(p))
            .collect(),
        Geometry::Tube { path, .. } => path.iter().map(|&p| matrix.transform_point3(p)).collect(),
        other => panic!("{name} is still a {}", other.kind()),
    }
}

fn height_range(points: &[Vec3]) -> (f32, f32) {
    points.iter().fold((f32::MAX, f32::MIN), |(lo, hi), p| {
        (lo.min(p.y), hi.max(p.y))
    })
}

#[test]
fn a_hinged_pendulum_keeps_its_length_and_a_motor_turns() {
    let mut lab = Lab::new();
    // A bob to the side of its pivot, swinging in the XY plane.
    lab.boxed("bob", Vec3::splat(0.2), Vec3::new(1.0, 3.0, 0.0), |n| {
        n.behaviors.push(Behavior::Joint(Joint {
            anchor: Vec3::new(-1.0, 0.0, 0.0),
            axis: Vec3::Z,
            ..Joint::default()
        }));
    });
    lab.boxed(
        "wheel",
        Vec3::new(1.0, 0.1, 0.1),
        Vec3::new(5.0, 2.0, 0.0),
        |n| {
            n.behaviors.push(Behavior::Joint(Joint {
                axis: Vec3::Z,
                motor: 90.0,
                ..Joint::default()
            }));
        },
    );
    let mut game = lab.game();
    let pivot = Vec3::new(0.0, 3.0, 0.0);
    let mut lowest = f32::MAX;
    for _ in 0..120 {
        game.tick(&Input::default());
        let p = position(&game, "bob");
        assert!(
            (p.distance(pivot) - 1.0).abs() < 0.03,
            "length {}",
            p.distance(pivot)
        );
        assert!(p.z.abs() < 0.01);
        lowest = lowest.min(p.y);
    }
    assert!((lowest - 2.0).abs() < 0.05, "swung down to {lowest}");
    // 90 degrees a second for one second more.
    let turned = |game: &Game| {
        let id = node_id(game, "wheel");
        let x = game.scene().world_matrix(id).x_axis;
        x.y.atan2(x.x).to_degrees()
    };
    let before = turned(&game);
    run(&mut game, 0.5);
    let change = (turned(&game) - before + 540.0) % 360.0 - 180.0;
    assert!((change.abs() - 45.0).abs() < 3.0, "turned {change}");
}

#[test]
fn ropes_and_sliders_hold_their_limits() {
    let mut lab = Lab::new();
    lab.boxed("hung", Vec3::splat(0.2), Vec3::new(0.0, 4.0, 0.0), |n| {
        n.behaviors.push(Behavior::Joint(Joint {
            joint: JointKind::Rope,
            anchor: Vec3::new(0.0, 0.5, 0.0),
            length: 2.0,
            ..Joint::default()
        }));
    });
    lab.boxed("drawer", Vec3::splat(0.3), Vec3::new(3.0, 2.0, 0.0), |n| {
        n.behaviors.push(Behavior::Joint(Joint {
            joint: JointKind::Slider,
            axis: Vec3::Y,
            limits: Some([-0.5, 0.0]),
            ..Joint::default()
        }));
    });
    let mut game = lab.game();
    run(&mut game, 3.0);
    // The hook is at 4.5 and the rope 2 long.
    let hung = position(&game, "hung");
    assert!((hung.y - 2.5).abs() < 0.05, "{hung}");
    let drawer = position(&game, "drawer");
    assert!(
        (drawer.y - 1.5).abs() < 0.03 && (drawer.x - 3.0).abs() < 0.01,
        "{drawer}"
    );
}

#[test]
fn cloth_drapes_over_a_ball_without_passing_through() {
    let mut lab = Lab::new();
    let centre = Vec3::new(0.0, 0.5, 0.0);
    lab.add("ball", Geometry::Sphere { radius: 0.5 }, centre, |_| {});
    let sheet = Geometry::Plane {
        size: Vec2::splat(1.8),
        segments: 1,
    };
    lab.add(
        "sheet",
        sheet,
        Vec3::new(0.0, 1.1, 0.0),
        body(BodyKind::Cloth),
    );
    let mut game = lab.game();
    run(&mut game, 3.0);
    let points = vertices(&game, "sheet");
    assert!(
        points.len() > 400,
        "the sheet was subdivided: {}",
        points.len()
    );
    let inside = points.iter().filter(|p| p.distance(centre) < 0.47).count();
    assert_eq!(inside, 0, "cloth inside the ball");
    let (low, high) = height_range(&points);
    assert!(high > 0.95, "still resting on top: {high}");
    assert!(low < 0.4, "hanging over the sides: {low}");
    assert!(low > -0.05, "not through the floor: {low}");
}

#[test]
fn pinned_cloth_hangs_and_wind_lifts_it() {
    let lab = |wind: f32| {
        let mut lab = Lab::new();
        let mut environment = lab.0.scene(lab.1).unwrap().environment;
        environment.wind = [0.0, 0.0, wind];
        lab.0
            .apply(Command::SetSceneInfo {
                scene: lab.1,
                name: "main".into(),
                environment,
            })
            .unwrap();
        let flag = Geometry::Plane {
            size: Vec2::new(1.0, 1.0),
            segments: 1,
        };
        lab.add("flag", flag, Vec3::new(0.0, 3.0, 0.0), |n| {
            n.transform.rotation = Vec3::new(90.0, 0.0, 0.0);
            n.body = Some(Body {
                kind: BodyKind::Cloth,
                pin: Pin::Top,
                ..Body::default()
            });
        });
        let mut game = lab.game();
        run(&mut game, 3.0);
        vertices(&game, "flag")
    };
    let still = lab(0.0);
    let (low, high) = height_range(&still);
    assert!((high - 3.5).abs() < 0.01, "pinned edge stays: {high}");
    assert!((low - 2.5).abs() < 0.12, "hangs down: {low}");
    let windy = lab(8.0);
    let (_, high) = height_range(&windy);
    assert!(
        (high - 3.5).abs() < 0.01,
        "pinned edge stays in wind: {high}"
    );
    let drift = |points: &[Vec3]| points.iter().map(|p| p.z).sum::<f32>() / points.len() as f32;
    assert!(
        drift(&windy) > drift(&still) + 0.15,
        "{} {}",
        drift(&windy),
        drift(&still)
    );
}

#[test]
fn jelly_squashes_on_landing_and_keeps_its_volume() {
    let mut lab = Lab::new();
    lab.boxed(
        "jelly",
        Vec3::splat(0.8),
        Vec3::new(0.0, 1.5, 0.0),
        body(BodyKind::Soft),
    );
    let mut game = lab.game();
    let mut squashed: f32 = 1.0;
    for _ in 0..180 {
        game.tick(&Input::default());
        let (low, high) = height_range(&vertices(&game, "jelly"));
        squashed = squashed.min(high - low);
    }
    assert!(squashed < 0.74, "it wobbled: {squashed}");
    let points = vertices(&game, "jelly");
    let (low, high) = height_range(&points);
    assert!(low.abs() < 0.08, "resting on the floor: {low}");
    assert!(high - low > 0.6, "not collapsed: {}", high - low);
}

#[test]
fn ropes_hang_between_their_ends() {
    let mut lab = Lab::new();
    let path = vec![Vec3::new(-1.0, 0.0, 0.0), Vec3::new(1.0, 0.0, 0.0)];
    lab.add(
        "cable",
        Geometry::Tube { path, radius: 0.03 },
        Vec3::Y * 3.0,
        |n| {
            n.body = Some(Body {
                kind: BodyKind::Rope,
                pin: Pin::Ends,
                ..Body::default()
            });
        },
    );
    let mut game = lab.game();
    run(&mut game, 3.0);
    let points = vertices(&game, "cable");
    let (low, high) = height_range(&points);
    assert!((high - 3.0).abs() < 0.01, "ends stay up: {high}");
    assert!(low < 2.95, "the middle sags: {low}");
}

#[test]
fn water_fills_its_tank_and_light_things_float() {
    let mut lab = Lab::new();
    // An open tank, 1 m inside.
    for (name, size, at) in [
        ("left", Vec3::new(0.1, 1.2, 1.2), Vec3::new(-0.55, 0.6, 0.0)),
        ("right", Vec3::new(0.1, 1.2, 1.2), Vec3::new(0.55, 0.6, 0.0)),
        ("back", Vec3::new(1.2, 1.2, 0.1), Vec3::new(0.0, 0.6, -0.55)),
        ("front", Vec3::new(1.2, 1.2, 0.1), Vec3::new(0.0, 0.6, 0.55)),
    ] {
        lab.boxed(name, size, at, |_| {});
    }
    lab.boxed(
        "water",
        Vec3::new(0.9, 0.6, 0.9),
        Vec3::new(0.0, 0.32, 0.0),
        body(BodyKind::Fluid),
    );
    let float = |mass: f32| {
        move |n: &mut Node| {
            n.body = Some(Body {
                kind: BodyKind::Dynamic,
                mass,
                ..Body::default()
            });
        }
    };
    // Water weighs about 1000 kg/m³; these weigh 250 and 4000.
    lab.boxed(
        "cork",
        Vec3::splat(0.2),
        Vec3::new(-0.2, 1.0, 0.0),
        float(2.0),
    );
    lab.boxed(
        "iron",
        Vec3::splat(0.2),
        Vec3::new(0.2, 1.0, 0.0),
        float(32.0),
    );
    let mut game = lab.game();
    let count = game.liquid().count();
    assert!(count > 1000, "{count}");
    run(&mut game, 4.0);
    let points: Vec<Vec3> = game.liquid().collect();
    let escaped = points
        .iter()
        .filter(|p| p.x.abs() > 0.51 || p.z.abs() > 0.51 || p.y < -0.01)
        .count();
    assert!(escaped * 100 < count, "{escaped} of {count} leaked");
    let (cork, iron) = (position(&game, "cork"), position(&game, "iron"));
    assert!(iron.y < 0.2, "iron sinks: {iron}");
    assert!(cork.y > iron.y + 0.2, "cork floats: {cork} {iron}");
}

#[test]
fn a_ball_shatters_glass_and_carries_on() {
    let shoot = |height: f32| {
        let mut lab = Lab::new();
        lab.boxed(
            "pane",
            Vec3::new(2.0, 2.0, 0.05),
            Vec3::new(0.0, 1.0, 0.0),
            |n| {
                n.body = Some(Body {
                    breaks: 4.0,
                    ..Body::default()
                });
            },
        );
        lab.add(
            "ball",
            Geometry::Sphere { radius: 0.2 },
            Vec3::new(0.0, height, 3.0),
            |n| {
                n.body = Some(Body {
                    kind: BodyKind::Dynamic,
                    mass: 5.0,
                    ..Body::default()
                });
                n.behaviors.push(Behavior::Joint(Joint {
                    joint: JointKind::Slider,
                    axis: Vec3::Z,
                    ..Joint::default()
                }));
                n.behaviors.push(Behavior::Joint(Joint {
                    joint: JointKind::Slider,
                    axis: Vec3::Z,
                    motor: -if height > 1.5 { 12.0 } else { 1.0 },
                    ..Joint::default()
                }));
            },
        );
        let mut game = lab.game();
        run(&mut game, 1.0);
        let broke = game.events().any(|e| e.text.contains("shattered"));
        let pieces = game
            .scene()
            .nodes()
            .filter(|n| n.visible && n.name.starts_with("pane_piece"))
            .count();
        (broke, pieces, position(&game, "ball"))
    };
    let (broke, pieces, ball) = shoot(1.6);
    assert!(broke && pieces >= 8, "{broke} {pieces}");
    assert!(ball.z < -0.5, "the ball went through: {ball}");
    let (broke, pieces, ball) = shoot(1.0);
    assert!(!broke && pieces == 0, "a gentle tap must not break it");
    assert!(ball.z > 0.0, "{ball}");
}

#[test]
fn emitters_spray_particles_that_die_and_land() {
    let mut lab = Lab::new();
    lab.boxed(
        "fountain",
        Vec3::splat(0.2),
        Vec3::new(0.0, 0.1, 0.0),
        |n| {
            n.behaviors.push(Behavior::Emit(Emitter {
                rate: 60.0,
                life: 1.0,
                speed: 4.0,
                ..Emitter::default()
            }));
        },
    );
    let mut game = lab.game();
    run(&mut game, 3.0);
    let alive = game.particles();
    assert!((40..=62).contains(&alive), "{alive}");
    let heights: Vec<f32> = game
        .scene()
        .nodes()
        .filter(|n| n.visible && n.name.starts_with("fountain_p"))
        .map(|n| n.transform.position.y)
        .collect();
    assert_eq!(heights.len(), alive);
    assert!(heights.iter().all(|&y| y > 0.0 && y < 1.5), "{heights:?}");
}

#[test]
fn debug_lines_outline_colliders_and_joints() {
    let mut lab = Lab::new();
    lab.boxed("a", Vec3::ONE, Vec3::Y * 2.0, |n| {
        n.behaviors.push(Behavior::Joint(Joint::default()));
    });
    let game = lab.game();
    let lines = game.debug_lines();
    let count = |color: [f32; 3]| lines.iter().filter(|l| l.color[..3] == color).count();
    assert!(count([0.2, 0.55, 0.3]) + count([0.95, 0.45, 0.08]) >= 24);
    assert!(count([0.85, 0.1, 0.75]) > 0, "joint drawn");
}
