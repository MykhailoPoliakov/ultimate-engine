//! A real server and real clients over localhost.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use ultimate_engine_collab::{
    ClientMessage, Connection, Event, Remote, Role, Server, ServerMessage, Team,
};
use ultimate_engine_core::{Command, Node, NodeKind, Project, Transform, World, glam::Vec3};

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("ue-team-{}", ultimate_engine_core::SceneId::new()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn add(world: &mut World, name: &str) {
    let scene = world.default_scene().unwrap();
    let id = world.scene(scene).unwrap().next_id();
    let node = Node::new(id, name, NodeKind::Empty);
    world
        .apply(Command::PutNode {
            scene,
            node: Box::new(node),
        })
        .unwrap();
}

fn names(world: &World) -> Vec<String> {
    let scene = world.scene(world.default_scene().unwrap()).unwrap();
    let mut names: Vec<String> = scene.nodes().map(|n| n.name.clone()).collect();
    names.sort();
    names
}

/// Polls until `done`, since news arrives asynchronously.
fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn serve(path: &std::path::Path, port: u16) -> (Server, String) {
    let bind: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
    let server = Server::start(path, bind, None, Box::new(|_| {})).unwrap();
    let url = format!("ws://{}", server.address());
    (server, url)
}

fn start(dir: &TempDir) -> (PathBuf, Server, String) {
    let path = dir.0.join("game.ult");
    Project::new(&path)
        .save(&World::new("game"), false)
        .unwrap();
    let (server, url) = serve(&path, 0);
    (path, server, url)
}

#[test]
fn a_team_edits_one_project_and_it_is_saved() {
    let dir = TempDir::new();
    let (path, server, url) = start(&dir);
    let key = server.key().to_owned();
    let mut team = Team::load(&path).unwrap();
    let viewer = team.add("vera", Role::View);
    team.save(&path).unwrap();

    assert!(Remote::join(&url, "eve", "not the key").is_err());
    let (mut anna, mut a) = Remote::join(&url, "anna", &key).unwrap();
    let (mut bob, mut b) = Remote::join(&url, "bob", &key).unwrap();
    let (mut vera, mut v) = Remote::join(&url, "vera", &viewer).unwrap();

    add(&mut a, "cube");
    anna.commit(&mut a).unwrap();
    // Bob adds before hearing about Anna's cube.
    add(&mut b, "cube");
    bob.commit(&mut b).unwrap();
    until("both cubes", || {
        anna.refresh(&mut a).unwrap();
        bob.refresh(&mut b).unwrap();
        names(&a) == ["cube", "cube_2"] && names(&b) == ["cube", "cube_2"]
    });

    add(&mut v, "intruder");
    assert!(vera.commit(&mut v).unwrap_err().contains("view-only"));
    assert!(!names(&v).contains(&"intruder".to_owned()));

    // A tool on the server machine edits the file: everyone sees it.
    let (mut project, mut disk) = Project::open(&path).unwrap();
    add(&mut disk, "from_disk");
    project.save(&disk, true).unwrap();
    until("the disk edit", || {
        anna.refresh(&mut a).unwrap();
        names(&a).contains(&"from_disk".to_owned())
    });

    server.stop();
    let (_, saved) = Project::open(&path).unwrap();
    assert_eq!(names(&saved), ["cube", "cube_2", "from_disk"]);
    assert!(dir.0.join("game.ult.backups").read_dir().unwrap().count() > 0);
}

#[test]
fn offline_work_survives_a_server_restart() {
    let dir = TempDir::new();
    let (path, server, url) = start(&dir);
    let key = server.key().to_owned();
    let port = server.address().port();
    let (mut anna, mut a) = Remote::join(&url, "anna", &key).unwrap();
    add(&mut a, "before");
    anna.commit(&mut a).unwrap();
    server.stop();

    add(&mut a, "offline");
    let (server, _) = serve(&path, port);
    until("reconnecting", || {
        anna.refresh(&mut a).unwrap();
        names(&a) == ["before", "offline"]
    });
    anna.commit(&mut a).unwrap();
    server.stop();
    let (_, saved) = Project::open(&path).unwrap();
    assert_eq!(names(&saved), ["before", "offline"]);
}

#[test]
fn others_hear_about_edits_and_who_holds_what() {
    let dir = TempDir::new();
    let (_, server, url) = start(&dir);
    let key = server.key().to_owned();
    let watcher = Connection::open(&url, "watcher", &key, || {});
    let (mut anna, mut a) = Remote::join(&url, "anna", &key).unwrap();
    let mut heard = Vec::new();
    let listen = |heard: &mut Vec<ServerMessage>| {
        for event in watcher.poll() {
            if let Event::Server(message) = event {
                heard.push(*message);
            }
        }
    };
    until("the welcome", || {
        listen(&mut heard);
        matches!(heard.first(), Some(ServerMessage::Welcome { .. }))
    });

    add(&mut a, "crate");
    anna.commit(&mut a).unwrap();
    let scene = a.default_scene().unwrap();
    let mut node = a.scene(scene).unwrap().find("crate").unwrap().clone();
    node.transform = Transform::from_position(Vec3::Y);
    a.apply(Command::PutNode {
        scene,
        node: Box::new(node.clone()),
    })
    .unwrap();
    anna.commit(&mut a).unwrap();
    watcher.send(ClientMessage::Select {
        scene,
        nodes: vec![node.id],
    });
    until("news for the watcher", || {
        listen(&mut heard);
        let moved = heard.iter().any(|m| {
            matches!(m, ServerMessage::Applied { changes, .. }
                if changes.iter().any(|c| c.done_in(&a)))
        });
        let locked = heard
            .iter()
            .any(|m| matches!(m, ServerMessage::Team { locks, .. } if !locks.is_empty()));
        moved && locked
    });

    // Anna cannot move what the watcher is holding.
    node.transform = Transform::default();
    a.apply(Command::PutNode {
        scene,
        node: Box::new(node),
    })
    .unwrap();
    assert!(anna.commit(&mut a).unwrap_err().contains("watcher"));
    let held = a.scene(scene).unwrap().find("crate").unwrap();
    assert_eq!(
        held.transform.position,
        Vec3::Y,
        "the refused move is undone"
    );
    server.stop();
}
