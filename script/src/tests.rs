use ultimate_engine_core::{Behavior, NodeKind, Project, World};

use crate::Session;

fn session() -> Session {
    Session::new(World::new("test"))
}

fn run(session: &mut Session, script: &str) -> String {
    match session.run(script) {
        Ok(report) => report.text(),
        Err(e) => panic!("{e}\nin script:\n{script}"),
    }
}

fn position(session: &Session, name: &str) -> [f32; 3] {
    let scene = session.current_scene();
    let node = scene.find(name).unwrap_or_else(|| panic!("no {name}"));
    scene
        .world_position(node.id)
        .to_array()
        .map(|v| (v * 100.0).round() / 100.0)
}

#[test]
fn builds_shares_and_reports_compactly() {
    let mut s = session();
    let out = run(
        &mut s,
        "mat oak color=#a0703c rough=0.6
         plane floor size=10,10 mat=oak
         for i 4
           box leg size=0.1,0.7,0.1 at={i%2},0.35,{floor(i/2)} mat=oak
         end",
    );
    assert_eq!(out, "ok +5 nodes: floor, leg, leg_2, leg_3, leg_4");
    // Identical shapes and materials are stored once.
    assert_eq!(s.world.assets().count(), 2);
    assert_eq!(s.world.materials().count(), 1);
    assert_eq!(position(&s, "leg_4"), [1.0, 0.35, 1.0]);
    let listing = run(&mut s, "ls leg*");
    assert!(
        listing.starts_with("leg box 0.1x0.7x0.1 @0,0.35,0 oak"),
        "{listing}"
    );
}

#[test]
fn failures_change_nothing_and_undo_reverses_a_whole_script() {
    let mut s = session();
    run(&mut s, "box a\nsphere b at=2,0,0");
    let error = s.run("delete a\nset b colour=red").unwrap_err();
    assert_eq!(error.line, 2);
    assert!(error.message.contains("did you mean 'color'"), "{error}");
    assert_eq!(s.current_scene().len(), 2);
    let error = s.run("bx c").unwrap_err();
    assert!(error.message.contains("did you mean 'box'"), "{error}");
    run(&mut s, "delete all");
    assert_eq!(s.current_scene().len(), 0);
    assert_eq!(s.world.assets().count(), 0, "unused assets are removed");
    run(&mut s, "undo");
    assert_eq!(s.current_scene().len(), 2);
    assert_eq!(s.world.assets().count(), 2);
    run(&mut s, "undo");
    assert_eq!(s.current_scene().len(), 0);
    run(&mut s, "redo 2");
    assert_eq!(s.current_scene().len(), 0);
    run(&mut s, "undo");
    assert_eq!(s.current_scene().len(), 2);
}

#[test]
fn editing_is_copy_on_write_and_reaches_into_groups() {
    let mut s = session();
    run(&mut s, "table t at=1,0,0\nbox x\ndup x y at=3,0,0");
    assert_eq!(position(&s, "top"), [1.0, 0.72, 0.0]);
    run(&mut s, "set y size=2,2,2");
    let size_of = |s: &mut Session, n: &str| run(s, &format!("bounds {n}"));
    assert!(size_of(&mut s, "x").contains("size=1,1,1"));
    assert!(size_of(&mut s, "y").contains("size=2,2,2"));
    run(&mut s, "set t.leg color=red\nmove t 0,0,2\nset t.top h=0.2");
    let red = s.world.material_named("red").expect("preset added").id;
    let legs = s
        .current_scene()
        .nodes()
        .filter(|n| n.material == Some(red))
        .count();
    assert_eq!(legs, 4);
    assert_eq!(position(&s, "top"), [1.0, 0.72, 2.0]);
    run(&mut s, "set t color=#123456");
    let painted = s
        .current_scene()
        .nodes()
        .filter(|n| {
            n.material
                .and_then(|m| s.world.material(m))
                .is_some_and(|m| m.name.ends_with("123456"))
        })
        .count();
    assert_eq!(painted, 5);
}

#[test]
fn arrangement_commands() {
    let mut s = session();
    run(&mut s, "chair c at=0,0,0\nring c n=4 r=2 face");
    let scene = s.current_scene();
    let chairs: Vec<_> = scene.roots().collect();
    assert_eq!(chairs.len(), 4);
    for chair in chairs {
        // +Z (the front of a seat) points at the centre.
        let front = scene
            .world_matrix(chair.id)
            .transform_vector3(glam::Vec3::Z);
        let to_center = -scene.world_position(chair.id).normalize();
        assert!(front.normalize().dot(to_center) > 0.99);
    }
    run(&mut s, "scatter woods pine n=20 area=10,10 seed=3");
    run(
        &mut s,
        "grid posts box count=3,2 spacing=2 at=0,0,9"
            .replace("box", "c")
            .as_str(),
    );
    assert_eq!(
        s.current_scene()
            .find("woods")
            .map(|w| s.current_scene().children(w.id).count()),
        Some(20)
    );
    assert_eq!(
        s.current_scene()
            .find("posts")
            .map(|w| s.current_scene().children(w.id).count()),
        Some(6)
    );
    let again = {
        let mut other = session();
        run(&mut other, "scatter woods pine n=20 area=10,10 seed=3");
        position(&other, "pine_7")
    };
    assert_eq!(position(&s, "pine_7"), again, "seeded randomness repeats");
}

#[test]
fn every_generator_runs_and_stands_on_the_floor() {
    let mut s = session();
    for (name, _) in s.generators() {
        run(&mut s, "delete all".trim());
        run(&mut s, &format!("{name} thing"));
        let bounds = run(&mut s, "bounds");
        let min_y: f32 = bounds
            .split("min=")
            .nth(1)
            .and_then(|b| b.split(',').nth(1))
            .and_then(|v| v.parse().ok())
            .unwrap_or_else(|| panic!("{name}: {bounds}"));
        assert!(
            min_y > -0.3 && min_y < 0.45,
            "{name} floats or sinks: {bounds}"
        );
    }
}

#[test]
fn custom_generators_can_live_in_project_code() {
    let mut s = session();
    run(
        &mut s,
        "code Source/kit.ues
def pillar h=3
  cylinder shaft r=0.3 h=$h at=0,{h/2},0 mat=stone
  box cap size=0.8,0.2,0.8 at=0,{h+0.1},0 mat=stone
end
endcode",
    );
    run(&mut s, "pillar a h=4 at=2,0,0");
    assert_eq!(position(&s, "cap"), [2.0, 4.1, 0.0]);
    assert!(run(&mut s, "defs").contains("pillar h=3"));
}

#[test]
fn export_recreates_the_scene() {
    let mut s = session();
    run(
        &mut s,
        "env gravity=3 wind=1,0,2
         mat neonblue color=#2040ff glow=2
         box door size=1,2,0.1 at=8,1,0 joint=hinge to=cube anchor=-0.5,0,0 axis=y limits=-90,90 motor=30
         plane sheet size=2,2 at=10,2,0 body=cloth pin=corners stiffness=0.2 tear=0.5
         box pane at=12,1,0 breaks=3 bounce=0.3
         sphere spark r=0.1 at=14,0,0 emit=20 life=1.5 spread=25 particle=0.02 speed=2 weight=0.5
         box weight at=16,3,0 joint=spring spring=80 damping=4 length=1
         house home at=0,0,-4
         lathe vase profile=0,0|0.3,0|0.15,0.5|0.2,0.6 mat=ceramic at=2,0,0
         blob b shapes=sphere:0,0,0:0.5|-box:0.3,0,0:0.3,0.3,0.3 at=-2,1,0 mat=neonblue
         box cube subdiv=2 mirror=x twist=30 bevel=0.1 size=1,2,1 body=dynamic mass=3 tag=a,b desc=\"a thing\"
         capsule me player=6 jump=2 at=0,1,2
         camera cam follow=me offset=0,3,6
         light lamp at=1,2,3 color=#ff8800 power=4
         light sun dir=-1,-2,-1
         sphere coin r=0.2 collect=5 move=0,1,0 period=2 spin=90
         box guard patrol=1,0,0|2,0,0 speed=1.5 hidden
         code Source/Scripts/a.lua
function update(self, dt)
  self.x = self.x + dt
end
endcode
         box mover script=@Source/Scripts/a.lua",
    );
    let script = run(&mut s, "export");
    let mut copy = session();
    let code = "code Source/Scripts/a.lua\nfunction update(self, dt)\n  self.x = self.x + dt\nend\nendcode\n";
    run(&mut copy, &format!("{code}{script}"));
    let (a, b) = (s.current_scene(), copy.current_scene());
    assert_eq!(a.len(), b.len(), "{script}");
    assert_eq!(a.environment.gravity, b.environment.gravity);
    assert_eq!(a.environment.wind, b.environment.wind);
    for node in a.nodes() {
        let other = b
            .find(&node.name)
            .unwrap_or_else(|| panic!("{}\n{script}", node.name));
        assert!(
            a.world_matrix(node.id)
                .abs_diff_eq(b.world_matrix(other.id), 0.01),
            "{} moved\n{script}",
            node.name
        );
        assert_eq!(node.behaviors, other.behaviors, "{}", node.name);
        assert_eq!(node.body, other.body, "{}", node.name);
        assert_eq!(node.tags, other.tags);
        assert_eq!(node.visible, other.visible);
        match (&node.kind, &other.kind) {
            (NodeKind::Mesh { asset: x }, NodeKind::Mesh { asset: y }) => {
                let (x, y) = (s.world.asset(*x).unwrap(), copy.world.asset(*y).unwrap());
                assert_eq!(x.geometry, y.geometry, "{}", node.name);
                assert_eq!(x.modifiers, y.modifiers, "{}", node.name);
            }
            (x, y) => assert_eq!(x, y, "{}", node.name),
        }
        let material = |w: &World, m: Option<ultimate_engine_core::MaterialId>| {
            m.and_then(|m| w.material(m)).map(|m| (m.color, m.emissive))
        };
        assert_eq!(
            material(&s.world, node.material),
            material(&copy.world, other.material)
        );
    }
    let stats = run(&mut s, "stats");
    let numbers: Vec<usize> = stats
        .split(['~', ' '])
        .filter_map(|w| w.parse().ok())
        .collect();
    let [.., script_tokens, file_tokens] = numbers[..] else {
        panic!("{stats}")
    };
    assert!(script_tokens * 3 < file_tokens, "{stats}");
}

#[test]
fn settle_drapes_and_drops_into_the_model_and_undoes() {
    let mut s = session();
    run(
        &mut s,
        "plane floor size=10,10
         box table size=1,0.8,1 at=0,0.4,0
         plane cloth size=1.6,1.6 at=0,1,0 body=cloth mat=red
         box crate size=0.4,0.4,0.4 at=3,2,0 body=dynamic
         sphere ball r=0.3 at=-3,1,0",
    );
    let assets = s.world.assets().count();
    let flat = s.current_scene().find("cloth").unwrap().asset().unwrap();
    let out = run(&mut s, "settle 2");
    assert!(out.starts_with("ok") && out.contains("changed"), "{out}");
    // The crate fell onto the floor; the still ball did not move.
    assert!((position(&s, "crate")[1] - 0.2).abs() < 0.02);
    assert_eq!(position(&s, "ball"), [-3.0, 1.0, 0.0]);
    let cloth = s.current_scene().find("cloth").unwrap();
    let draped = s.world.asset(cloth.asset().unwrap()).unwrap();
    assert_ne!(draped.id, flat, "the shape was kept");
    assert_eq!(draped.geometry.kind(), "mesh");
    assert_eq!(
        cloth.body.unwrap().kind,
        ultimate_engine_core::BodyKind::Static
    );
    // It hangs over the sides of the 0.8 m table.
    let bounds = run(&mut s, "bounds cloth");
    let low: f32 = bounds
        .split(['=', ','])
        .nth(2)
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| panic!("{bounds}"));
    assert!(low < 0.65 && low > -0.05, "{bounds}");
    assert_eq!(
        s.world.assets().count(),
        assets,
        "the flat sheet was removed"
    );
    run(&mut s, "undo");
    assert_eq!(position(&s, "crate"), [3.0, 2.0, 0.0]);
    assert_eq!(s.current_scene().find("cloth").unwrap().asset(), Some(flat));
    let wrong = s.run("settle 90").unwrap_err();
    assert!(wrong.message.contains("60"), "{wrong}");
}

#[test]
fn a_small_game_can_be_written_and_played() {
    let mut s = session();
    run(
        &mut s,
        "plane ground size=30,8 mat=grass
         hero me at=0,0,0 player=5 jump=2
         for i 3
           coin c at={2+i*2},0,0
         end
         box lava size=1,0.2,8 at=-4,0.1,0 mat=lava hazard",
    );
    let out = run(&mut s, "sim 0.5 2:right");
    assert!(out.contains("collected=3/3"), "{out}");
    assert!(out.contains("won=true"), "{out}");
    let out = run(&mut s, "sim 2:left");
    assert!(out.contains("hit lava"), "{out}");
    // Playing does not move anything in the project.
    assert_eq!(position(&s, "me"), [0.0, 0.0, 0.0]);
}

#[test]
fn queries_answer_narrowly() {
    let mut s = session();
    run(
        &mut s,
        "plane floor size=10,10
         box a at=0,0.5,0 tag=crate
         box b at=0.5,0.5,0 tag=crate
         sphere ball at=4,0.5,0
         camera cam at=0,5,10 look=a",
    );
    assert_eq!(
        run(&mut s, "collisions a").lines().next(),
        Some("a x b depth=0.5")
    );
    assert_eq!(run(&mut s, "find tag=crate").lines().count(), 2);
    assert_eq!(
        run(&mut s, "find near=4,0,0 r=1 kind=sphere"),
        "ball sphere 1x1x1 @4,0.5,0"
    );
    assert!(run(&mut s, "raycast from=4,5,0 dir=0,-1,0").starts_with("hit ball"));
    assert!(
        run(&mut s, "summary")
            .starts_with("scene main: 5 nodes (2 box, 1 camera, 1 plane, 1 sphere)")
    );
    assert!(run(&mut s, "info a").contains("shape: size=1,1,1"));
    assert!(run(&mut s, "help shapes").contains("lathe"));
    let cam = s.current_scene().find("cam").unwrap().id;
    let forward = s
        .current_scene()
        .world_matrix(cam)
        .transform_vector3(glam::Vec3::NEG_Z)
        .normalize();
    let expected = (glam::Vec3::new(0.0, 0.5, 0.0) - glam::Vec3::new(0.0, 5.0, 10.0)).normalize();
    assert!(forward.dot(expected) > 0.999, "{forward} {expected}");
}

#[test]
fn hostile_input_is_bounded() {
    let mut s = session();
    for script in [
        "for i 100000\nbox\nend",
        "def a\n a\nend\na",
        "for i 1000\nfor j 1000\nlet x 1\nend\nend",
        "sphere r=1 subdiv=5 array=500:1,0,0",
        "lathe profile=0,0",
        "box size=0,1,1",
        "box a parent=a",
        "set nothing color=red",
        "for i 2\nbox",
        "end",
        "box at={1/0},0,0",
        "code ../x.lua\nendcode",
    ] {
        assert!(s.run(script).is_err(), "{script}");
        assert_eq!(s.current_scene().len(), 0, "{script}");
    }
}

#[test]
fn projects_survive_both_formats() {
    let mut s = session();
    run(
        &mut s,
        "room r\nsofa at=0,0,-1.5\nlight sun dir=1,-1,0\nscene level2\nhouse h",
    );
    let dir = std::env::temp_dir().join(format!(
        "ue-script-{}",
        ultimate_engine_core::SceneId::new()
    ));
    for root in [dir.join("folder"), dir.join("packed.ult")] {
        Project::new(&root).save(&s.world, false).unwrap();
        let (_, world) = Project::open(&root).unwrap();
        let reopened = Session::new(world);
        assert_eq!(reopened.world.scenes().count(), 2);
        assert_eq!(
            crate::export_scene(&reopened.world, reopened.current_scene(), None),
            crate::export_scene(&s.world, s.world.scene_named("main").unwrap(), None),
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
    let player = |b: &Behavior| matches!(b, Behavior::Player { .. });
    assert!(
        !s.current_scene()
            .nodes()
            .any(|n| n.behaviors.iter().any(player))
    );
}

#[test]
fn bundled_examples_run() {
    for script in [
        include_str!("../../examples/animation.ues"),
        include_str!("../../examples/dining_room.ues"),
        include_str!("../../examples/platformer.ues"),
        include_str!("../../examples/showcase.ues"),
        include_str!("../../examples/village.ues"),
    ] {
        run(&mut session(), script);
    }
}

#[test]
fn loops_walk_lists_of_values() {
    let mut s = session();
    run(
        &mut s,
        "for side -1,1\n  box post{side} at={side*2},0,0\nend\nfor c red,blue\n  box $c color=$c\nend",
    );
    assert_eq!(position(&s, "post-1"), [-2.0, 0.0, 0.0]);
    assert!(run(&mut s, "ls blue").contains("blue"));
}

#[test]
fn keys_animate_nodes_and_export_back() {
    let mut s = session();
    run(&mut s, "box door at=1,1,0\nbox lamp at=0,3,0");
    run(
        &mut s,
        "key door 0\nkey door 1.5 rot=90 pingpong\nkey door lamp 2 at=4,1,0 linear",
    );
    let info = run(&mut s, "info door");
    assert!(
        info.contains("key door 0 at=1,1,0 rot=0,0,0 scale=1,1,1 pingpong linear"),
        "{info}"
    );
    assert!(info.contains("key door 1.5 rot=0,90,0"), "{info}");
    let exported = run(&mut s, "export");
    let mut copy = session();
    run(&mut copy, &exported);
    assert_eq!(run(&mut copy, "export"), exported);

    run(&mut s, "key door 0 delete\nset lamp -animate");
    assert!(!run(&mut s, "info door").contains("key door 0"));
    assert!(!run(&mut s, "info lamp").contains("key lamp"));
    assert!(s.run("key lamp once").is_err(), "nothing to change");
    assert!(s.run("key door 7 delete").is_err());
    assert!(s.run("key door rot=90").is_err(), "a time is needed");
}
