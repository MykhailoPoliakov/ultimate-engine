//! The authoritative project. Members send edits; the hub checks permissions,
//! locks and conflicts, applies them and tells everyone. It does no I/O, so it
//! behaves the same in tests and behind any transport.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant};

use ultimate_engine_core::{
    Asset, AssetId, Command, Material, MaterialId, NodeId, Scene, SceneId, World,
};

use crate::change::{Change, diff};
use crate::protocol::{
    ClientMessage, ID_BLOCK, Lock, PROTOCOL, Peer, Role, ServerMessage, new_key, snapshot,
};
use crate::team::Team;

/// A lock is released when its owner does nothing for this long.
pub const LOCK_IDLE: Duration = Duration::from_secs(180);
/// A connection that stays silent this long is gone.
pub const SILENCE: Duration = Duration::from_secs(30);
/// Members ping every 5 s; one this quiet may be replaced by a new connection
/// under the same name.
const GHOST: Duration = Duration::from_secs(12);
pub const MAX_MEMBERS: usize = 64;
const MAX_SELECTION: usize = 1000;
const COLORS: [[u8; 3]; 8] = [
    [235, 120, 80],
    [80, 180, 255],
    [130, 210, 90],
    [220, 110, 220],
    [250, 200, 60],
    [70, 210, 200],
    [240, 90, 140],
    [170, 150, 255],
];

/// A message and the connections it goes to.
#[derive(Debug)]
pub struct Outgoing {
    pub to: Vec<u32>,
    pub message: ServerMessage,
}

enum Stage {
    New,
    Challenged { nonce: String },
    Member,
}

struct Client {
    stage: Stage,
    peer: Peer,
    heard: Instant,
    active: Instant,
}

pub struct Hub {
    world: World,
    revision: u64,
    pub team: Team,
    clients: BTreeMap<u32, Client>,
    locks: HashMap<(SceneId, NodeId), u32>,
    /// Removed resources, brought back if a concurrent edit still needs them.
    assets: HashMap<AssetId, Asset>,
    materials: HashMap<MaterialId, Material>,
}

fn highest_block(world: &World) -> u64 {
    world
        .scenes()
        .flat_map(Scene::nodes)
        .map(|n| n.id.0 / ID_BLOCK)
        .max()
        .unwrap_or(0)
}

/// The record of an edit while it is applied.
#[derive(Default)]
struct Applying {
    inverses: Vec<Command>,
    applied: Vec<Change>,
}

impl Hub {
    pub fn new(world: World, mut team: Team) -> Self {
        team.next_block = team.next_block.max(highest_block(&world) + 1);
        Self {
            world,
            revision: 0,
            team,
            clients: BTreeMap::new(),
            locks: HashMap::new(),
            assets: HashMap::new(),
            materials: HashMap::new(),
        }
    }

    pub fn world(&self) -> &World {
        &self.world
    }

    /// Increases with every accepted change.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn locks(&self) -> Vec<Lock> {
        let mut locks: Vec<Lock> = self
            .locks
            .iter()
            .map(|(&(scene, node), &owner)| Lock { scene, node, owner })
            .collect();
        locks.sort_by_key(|l| (l.owner, l.node));
        locks
    }

    pub fn peers(&self) -> Vec<Peer> {
        self.clients
            .values()
            .filter(|c| matches!(c.stage, Stage::Member))
            .map(|c| c.peer.clone())
            .collect()
    }

    pub fn connect(&mut self, id: u32, now: Instant) {
        self.clients.insert(
            id,
            Client {
                stage: Stage::New,
                peer: Peer {
                    id,
                    name: String::new(),
                    role: Role::View,
                    color: COLORS[id as usize % COLORS.len()],
                    scene: None,
                    selection: Vec::new(),
                },
                heard: now,
                active: now,
            },
        );
    }

    pub fn disconnect(&mut self, id: u32) -> Vec<Outgoing> {
        let Some(client) = self.clients.remove(&id) else {
            return Vec::new();
        };
        self.locks.retain(|_, owner| *owner != id);
        match client.stage {
            Stage::Member => vec![self.team_news()],
            _ => Vec::new(),
        }
    }

    fn members(&self) -> Vec<u32> {
        self.clients
            .iter()
            .filter(|(_, c)| matches!(c.stage, Stage::Member))
            .map(|(&id, _)| id)
            .collect()
    }

    fn team_news(&self) -> Outgoing {
        Outgoing {
            to: self.members(),
            message: ServerMessage::Team {
                peers: self.peers(),
                locks: self.locks(),
            },
        }
    }

    pub fn handle(&mut self, id: u32, message: ClientMessage, now: Instant) -> Vec<Outgoing> {
        let Some(client) = self.clients.get_mut(&id) else {
            return Vec::new();
        };
        client.heard = now;
        if !matches!(message, ClientMessage::Ping) {
            client.active = now;
        }
        let reply = |message| {
            vec![Outgoing {
                to: vec![id],
                message,
            }]
        };
        let member = matches!(client.stage, Stage::Member);
        match message {
            ClientMessage::Hello { protocol, name } => {
                if protocol != PROTOCOL {
                    return self.deny(id, "this server speaks a different protocol version");
                }
                let name: String = name
                    .trim()
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(32)
                    .collect();
                if name.is_empty() {
                    return self.deny(id, "a name is required");
                }
                if member {
                    return Vec::new();
                }
                let nonce = new_key() + &new_key();
                client.peer.name = name;
                client.stage = Stage::Challenged {
                    nonce: nonce.clone(),
                };
                reply(ServerMessage::Challenge { nonce })
            }
            ClientMessage::Auth { proof } => {
                let Stage::Challenged { nonce } = &client.stage else {
                    return self.deny(id, "say hello first");
                };
                let Some(role) = self.team.authenticate(&client.peer.name, nonce, &proof) else {
                    return self.deny(id, "wrong name or key");
                };
                let wanted = client.peer.name.clone();
                // A member reconnecting must not be locked out by their own
                // half dead connection.
                let ghosts: Vec<u32> = self
                    .clients
                    .iter()
                    .filter(|&(&other, c)| {
                        other != id
                            && c.peer.name == wanted
                            && now.saturating_duration_since(c.heard) > GHOST
                    })
                    .map(|(&other, _)| other)
                    .collect();
                let mut out: Vec<Outgoing> = ghosts
                    .into_iter()
                    .flat_map(|g| self.deny(g, "replaced by a newer connection"))
                    .collect();
                out.extend(self.join(id, role));
                out
            }
            ClientMessage::Ping => reply(ServerMessage::Pong),
            _ if !member => self.deny(id, "sign in first"),
            ClientMessage::Edit { id: edit, changes } => self.edit(id, edit, changes),
            ClientMessage::Select { scene, mut nodes } => {
                nodes.truncate(MAX_SELECTION);
                self.select(id, scene, nodes)
            }
            ClientMessage::Resync => match snapshot(&self.world) {
                Ok(project) => reply(ServerMessage::Snapshot {
                    revision: self.revision,
                    project,
                }),
                Err(reason) => self.deny(id, &reason),
            },
        }
    }

    fn deny(&mut self, id: u32, reason: &str) -> Vec<Outgoing> {
        let mut out = vec![Outgoing {
            to: vec![id],
            message: ServerMessage::Denied {
                reason: reason.to_owned(),
            },
        }];
        out.extend(self.disconnect(id));
        out
    }

    fn join(&mut self, id: u32, role: Role) -> Vec<Outgoing> {
        if self.peers().len() >= MAX_MEMBERS {
            return self.deny(id, "the project is full");
        }
        let project = match snapshot(&self.world) {
            Ok(project) => project,
            Err(reason) => return self.deny(id, &reason),
        };
        // Two people with one name are told apart.
        let taken: HashSet<String> = self.peers().into_iter().map(|p| p.name).collect();
        let ids = self.team.next_block * ID_BLOCK;
        self.team.next_block += 1;
        let Some(client) = self.clients.get_mut(&id) else {
            return Vec::new();
        };
        let wanted = client.peer.name.clone();
        client.peer.name = std::iter::once(wanted.clone())
            .chain((2..).map(|i| format!("{wanted} ({i})")))
            .find(|n| !taken.contains(n))
            .expect("unbounded names");
        client.stage = Stage::Member;
        client.peer.role = role;
        let welcome = Outgoing {
            to: vec![id],
            message: ServerMessage::Welcome {
                you: id,
                role,
                ids,
                revision: self.revision,
                project,
                peers: self.peers(),
                locks: self.locks(),
            },
        };
        vec![welcome, self.team_news()]
    }

    /// The member who holds `node` through a lock on it or around it.
    fn holder(&self, scene: &Scene, node: NodeId) -> Option<u32> {
        scene
            .ancestors(node)
            .find_map(|n| self.locks.get(&(scene.id, n.id)).copied())
    }

    fn select(&mut self, id: u32, scene: SceneId, nodes: Vec<NodeId>) -> Vec<Outgoing> {
        self.locks.retain(|_, owner| *owner != id);
        let editor = self.clients[&id].peer.role == Role::Edit;
        if editor && let Some(s) = self.world.scene(scene) {
            let free: Vec<NodeId> = nodes
                .iter()
                .copied()
                .filter(|&n| s.get(n).is_some() && self.holder(s, n).is_none_or(|o| o == id))
                .collect();
            self.locks
                .extend(free.into_iter().map(|n| ((scene, n), id)));
        }
        if let Some(client) = self.clients.get_mut(&id) {
            client.peer.scene = Some(scene);
            client.peer.selection = nodes;
        }
        vec![self.team_news()]
    }

    fn name_of(&self, id: u32) -> &str {
        self.clients
            .get(&id)
            .map_or("someone", |c| c.peer.name.as_str())
    }

    /// Why `author` may not make this change right now.
    fn refusal(&self, author: u32, change: &Change) -> Option<String> {
        let locked = |holder: Option<u32>, what: &str| {
            holder
                .filter(|&h| h != author)
                .map(|h| format!("{what} is being edited by {}", self.name_of(h)))
        };
        if !change.applies_to(&self.world) {
            let what = match change {
                Change::Node { before, after, .. } => before
                    .as_ref()
                    .or(after.as_ref())
                    .map_or_else(|| "an object".into(), |n| format!("'{}'", n.name)),
                Change::Source { path, .. } => path.clone(),
                _ => "the project".into(),
            };
            return Some(format!("someone else changed {what} first"));
        }
        match change {
            Change::Node {
                scene,
                id,
                before,
                after,
            } => {
                let scene = self.world.scene(*scene)?;
                if before.is_some()
                    && let Some(why) = locked(self.holder(scene, *id), "the object")
                {
                    return Some(why);
                }
                match after {
                    Some(node) => node
                        .parent
                        .and_then(|p| locked(self.holder(scene, p), "the group")),
                    None => scene
                        .children(*id)
                        .next()
                        .map(|c| format!("someone added '{}' inside it", c.name)),
                }
            }
            Change::Scene {
                id, after: None, ..
            } => self
                .locks
                .iter()
                .find(|((scene, _), owner)| scene == id && **owner != author)
                .map(|(_, &owner)| format!("{} is working in that scene", self.name_of(owner))),
            Change::Asset {
                id,
                before: Some(_),
                ..
            } => self.world.scenes().find_map(|scene| {
                scene
                    .nodes()
                    .filter(|n| n.asset() == Some(*id))
                    .find_map(|n| locked(self.holder(scene, n.id), "that shape"))
            }),
            _ => None,
        }
    }

    /// Applies one edit completely or not at all.
    fn apply(&mut self, author: u32, changes: Vec<Change>) -> Result<Vec<Change>, String> {
        let mut state = Applying::default();
        for change in changes {
            if let Err(reason) = self.apply_one(author, change, &mut state) {
                self.world.revert(state.inverses);
                return Err(reason);
            }
        }
        for change in &state.applied {
            match change {
                Change::Asset {
                    before: Some(a),
                    after: None,
                    ..
                } => {
                    self.assets.insert(a.id, (**a).clone());
                }
                Change::Material {
                    before: Some(m),
                    after: None,
                    ..
                } => {
                    self.materials.insert(m.id, (**m).clone());
                }
                Change::Node {
                    scene,
                    id,
                    after: None,
                    ..
                } => {
                    self.locks.remove(&(*scene, *id));
                }
                _ => {}
            }
        }
        Ok(state.applied)
    }

    fn apply_one(
        &mut self,
        author: u32,
        mut change: Change,
        state: &mut Applying,
    ) -> Result<(), String> {
        if !change.is_consistent() {
            return Err("malformed edit".into());
        }
        // Cleaning up a resource someone else still uses is not an error.
        match change {
            Change::Asset {
                id, after: None, ..
            } if self.world.asset(id).is_none() || self.world.asset_users(id) > 0 => return Ok(()),
            Change::Material {
                id, after: None, ..
            } if self.world.material(id).is_none() || self.world.material_users(id) > 0 => {
                return Ok(());
            }
            _ => {}
        }
        if let Some(reason) = self.refusal(author, &change) {
            return Err(reason);
        }
        let mut revived = Vec::new();
        if let Change::Node {
            scene,
            id,
            after: Some(node),
            ..
        } = &mut change
        {
            if let Some(asset) = node.asset()
                && self.world.asset(asset).is_none()
                && let Some(old) = self.assets.get(&asset)
            {
                revived.push(Change::Asset {
                    id: asset,
                    before: None,
                    after: Some(Box::new(old.clone())),
                });
            }
            if let Some(material) = node.material
                && self.world.material(material).is_none()
                && let Some(old) = self.materials.get(&material)
            {
                revived.push(Change::Material {
                    id: material,
                    before: None,
                    after: Some(Box::new(old.clone())),
                });
            }
            // Two people adding a "cube" get "cube" and "cube_2".
            if let Some(s) = self.world.scene(*scene)
                && s.get(*id).is_none()
                && s.find(&node.name)
                    .is_some_and(|other| other.id.0 / ID_BLOCK != id.0 / ID_BLOCK)
            {
                node.name = s.unique_name(&node.name);
            }
        }
        for change in revived.into_iter().chain([change]) {
            let inverse = self
                .world
                .apply(change.command())
                .map_err(|e| e.to_string())?;
            state.inverses.push(inverse);
            state.applied.push(change);
        }
        Ok(())
    }

    fn edit(&mut self, author: u32, edit: u64, changes: Vec<Change>) -> Vec<Outgoing> {
        let rejected = |reason: String| {
            vec![Outgoing {
                to: vec![author],
                message: ServerMessage::Rejected { edit, reason },
            }]
        };
        if self.clients[&author].peer.role != Role::Edit {
            return rejected("you have view-only access".into());
        }
        let changes = match self.apply(author, changes) {
            Ok(changes) => changes,
            Err(reason) => return rejected(reason),
        };
        self.revision += 1;
        // New objects that are selected get locked like any selection.
        let mut locked = false;
        let selection = &self.clients[&author].peer.selection;
        for change in &changes {
            if let Change::Node {
                scene,
                id,
                before: None,
                after: Some(_),
            } = change
                && selection.contains(id)
                && !self.locks.contains_key(&(*scene, *id))
            {
                self.locks.insert((*scene, *id), author);
                locked = true;
            }
        }
        let mut out = vec![Outgoing {
            to: vec![author],
            message: ServerMessage::Applied {
                revision: self.revision,
                author,
                edit: Some(edit),
                changes: changes.clone(),
            },
        }];
        let others: Vec<u32> = self
            .members()
            .into_iter()
            .filter(|&m| m != author)
            .collect();
        if !others.is_empty() && !changes.is_empty() {
            out.push(Outgoing {
                to: others,
                message: ServerMessage::Applied {
                    revision: self.revision,
                    author,
                    edit: None,
                    changes,
                },
            });
        }
        if locked {
            out.push(self.team_news());
        }
        out
    }

    /// Takes in a project changed outside the server, such as by a tool on the
    /// server machine.
    pub fn adopt(&mut self, world: World) -> Vec<Outgoing> {
        let changes = diff(&self.world, &world);
        self.world = world;
        if changes.is_empty() {
            return Vec::new();
        }
        self.revision += 1;
        vec![Outgoing {
            to: self.members(),
            message: ServerMessage::Applied {
                revision: self.revision,
                author: 0,
                edit: None,
                changes,
            },
        }]
    }

    /// Releases idle locks and returns connections that have gone silent.
    pub fn tick(&mut self, now: Instant) -> (Vec<u32>, Vec<Outgoing>) {
        let silent: Vec<u32> = self
            .clients
            .iter()
            .filter(|(_, c)| now.saturating_duration_since(c.heard) > SILENCE)
            .map(|(&id, _)| id)
            .collect();
        let idle: HashSet<u32> = self
            .clients
            .iter()
            .filter(|(_, c)| now.saturating_duration_since(c.active) > LOCK_IDLE)
            .map(|(&id, _)| id)
            .collect();
        let before = self.locks.len();
        self.locks.retain(|_, owner| !idle.contains(owner));
        let mut out = Vec::new();
        if self.locks.len() != before {
            out.push(self.team_news());
        }
        for &id in &silent {
            out.extend(self.disconnect(id));
        }
        (silent, out)
    }
}

#[cfg(test)]
mod tests {
    use ultimate_engine_core::{Node, NodeKind, Transform, glam::Vec3};

    use super::*;
    use crate::protocol::{proof, world};

    struct Table {
        hub: Hub,
        now: Instant,
        scene: SceneId,
    }

    impl Table {
        fn new() -> Self {
            let mut start = World::new("t");
            let scene = start.default_scene().unwrap();
            for (id, name, parent) in [(1, "house", None), (2, "door", Some(1))] {
                let mut node = Node::new(NodeId(id), name, NodeKind::Empty);
                node.parent = parent.map(NodeId);
                start
                    .apply(Command::PutNode {
                        scene,
                        node: Box::new(node),
                    })
                    .unwrap();
            }
            let mut team = Team {
                key: "owner".into(),
                ..Team::default()
            };
            team.members.push(crate::team::Member {
                name: "guest".into(),
                key: "guest-key".into(),
                role: Role::View,
            });
            Self {
                hub: Hub::new(start, team),
                now: Instant::now(),
                scene,
            }
        }

        fn send(&mut self, id: u32, message: ClientMessage) -> Vec<Outgoing> {
            self.hub.handle(id, message, self.now)
        }

        fn hello(&mut self, id: u32, name: &str) -> String {
            self.hub.connect(id, self.now);
            let out = self.send(
                id,
                ClientMessage::Hello {
                    protocol: PROTOCOL,
                    name: name.into(),
                },
            );
            let ServerMessage::Challenge { nonce } = &out[0].message else {
                panic!("{out:?}");
            };
            nonce.clone()
        }

        /// Signs in and returns the member's copy of the project.
        fn join(&mut self, id: u32, name: &str, key: &str) -> World {
            let proof = proof(key, &self.hello(id, name));
            let out = self.send(id, ClientMessage::Auth { proof });
            let welcome = out.iter().find_map(|o| match &o.message {
                ServerMessage::Welcome { project, ids, .. } => Some((project, *ids)),
                _ => None,
            });
            let Some((project, ids)) = welcome else {
                panic!("{out:?}");
            };
            let mut copy = world(project).unwrap();
            copy.set_id_block(ids, ID_BLOCK);
            copy
        }

        /// Sends the difference a member made and returns the reply.
        fn edit(&mut self, id: u32, before: &World, after: &World) -> ServerMessage {
            let changes = diff(before, after);
            let mut out = self.send(id, ClientMessage::Edit { id: 1, changes });
            out.remove(0).message
        }

        fn put(&self, copy: &World, node: Node) -> World {
            let mut after = copy.clone();
            after
                .apply(Command::PutNode {
                    scene: self.scene,
                    node: Box::new(node),
                })
                .unwrap();
            after
        }

        fn node(&self, copy: &World, id: u64) -> Node {
            copy.scene(self.scene)
                .unwrap()
                .get(NodeId(id))
                .unwrap()
                .clone()
        }

        fn moved(&self, copy: &World, id: u64, x: f32) -> World {
            let mut n = self.node(copy, id);
            n.transform = Transform::from_position(Vec3::X * x);
            self.put(copy, n)
        }

        fn added(&self, copy: &World, name: &str) -> (World, NodeId) {
            let id = copy.scene(self.scene).unwrap().next_id();
            (self.put(copy, Node::new(id, name, NodeKind::Empty)), id)
        }
    }

    fn accepted(message: ServerMessage) {
        assert!(
            matches!(message, ServerMessage::Applied { .. }),
            "{message:?}"
        );
    }

    fn rejection(message: ServerMessage) -> String {
        match message {
            ServerMessage::Rejected { reason, .. } => reason,
            other => panic!("expected a rejection, got {other:?}"),
        }
    }

    #[test]
    fn wrong_keys_and_view_only_members_cannot_edit() {
        let mut t = Table::new();
        let nonce = t.hello(9, "guest");
        let out = t.send(
            9,
            ClientMessage::Auth {
                proof: proof("wrong", &nonce),
            },
        );
        assert!(matches!(out[0].message, ServerMessage::Denied { .. }));
        let out = t.send(
            9,
            ClientMessage::Edit {
                id: 1,
                changes: Vec::new(),
            },
        );
        assert!(out.is_empty(), "the connection is gone");

        let copy = t.join(1, "guest", "guest-key");
        let after = t.moved(&copy, 1, 2.0);
        assert!(rejection(t.edit(1, &copy, &after)).contains("view-only"));
    }

    #[test]
    fn conflicts_and_locks_protect_other_peoples_work() {
        let mut t = Table::new();
        let anna = t.join(1, "anna", "owner");
        let bob = t.join(2, "bob", "owner");

        let after = t.moved(&anna, 1, 1.0);
        accepted(t.edit(1, &anna, &after));
        // Bob has not seen Anna's move yet.
        let stale = t.moved(&bob, 1, 5.0);
        assert!(rejection(t.edit(2, &bob, &stale)).contains("first"));
        let scene = t.hub.world().scene(t.scene).unwrap();
        assert_eq!(scene.world_position(NodeId(1)), Vec3::X);

        // Anna selects the house; Bob cannot touch what is inside it.
        t.send(
            1,
            ClientMessage::Select {
                scene: t.scene,
                nodes: vec![NodeId(1)],
            },
        );
        let door = t.moved(&bob, 2, 3.0);
        assert!(rejection(t.edit(2, &bob, &door)).contains("anna"));
        // Leaving releases the lock.
        t.hub.disconnect(1);
        accepted(t.edit(2, &bob, &door));
    }

    #[test]
    fn new_objects_never_collide() {
        let mut t = Table::new();
        let anna = t.join(1, "anna", "owner");
        let bob = t.join(2, "bob", "owner");
        let (mine, a) = t.added(&anna, "cube");
        let (theirs, b) = t.added(&bob, "cube");
        assert_ne!(a, b);
        accepted(t.edit(1, &anna, &mine));
        accepted(t.edit(2, &bob, &theirs));
        let scene = t.hub.world().scene(t.scene).unwrap();
        assert!(scene.find("cube").is_some() && scene.find("cube_2").is_some());
        assert_eq!(scene.len(), 4);
    }

    #[test]
    fn deleting_a_group_someone_added_to_is_refused_and_edits_are_atomic() {
        let mut t = Table::new();
        let anna = t.join(1, "anna", "owner");
        let bob = t.join(2, "bob", "owner");
        let (lamp, id) = t.added(&bob, "lamp");
        let mut node = t.node(&lamp, id.0);
        node.parent = Some(NodeId(1));
        let lamp = t.put(&lamp, node);
        accepted(t.edit(2, &bob, &lamp));

        let mut gone = anna.clone();
        gone.apply(Command::RemoveNode {
            scene: t.scene,
            id: NodeId(1),
        })
        .unwrap();
        assert!(rejection(t.edit(1, &anna, &gone)).contains("lamp"));
        assert_eq!(t.hub.world().scene(t.scene).unwrap().len(), 3);
    }

    #[test]
    fn edits_cannot_be_disguised_and_ghosts_are_replaced() {
        let mut t = Table::new();
        let anna = t.join(1, "anna", "owner");
        let bob = t.join(2, "bob", "owner");
        t.send(
            1,
            ClientMessage::Select {
                scene: t.scene,
                nodes: vec![NodeId(1)],
            },
        );
        // Claim to change the unlocked new node 7 but carry the locked house.
        let mut house = t.node(&bob, 1);
        house.transform = Transform::from_position(Vec3::Y);
        let sneaky = Change::Node {
            scene: t.scene,
            id: NodeId(7),
            before: None,
            after: Some(Box::new(house)),
        };
        let out = t.send(
            2,
            ClientMessage::Edit {
                id: 1,
                changes: vec![sneaky],
            },
        );
        assert!(rejection(out.into_iter().next().unwrap().message).contains("malformed"));

        // Anna's network drops silently; she comes back and can edit at once.
        t.now += GHOST + Duration::from_secs(1);
        t.join(3, "anna", "owner");
        assert!(t.hub.locks().is_empty());
        assert_eq!(t.hub.peers().len(), 2);
        let moved = t.moved(&anna, 1, 4.0);
        accepted(t.edit(3, &anna, &moved));
    }

    #[test]
    fn silent_members_are_dropped_and_their_locks_released() {
        let mut t = Table::new();
        t.join(1, "anna", "owner");
        t.send(
            1,
            ClientMessage::Select {
                scene: t.scene,
                nodes: vec![NodeId(1)],
            },
        );
        assert_eq!(t.hub.locks().len(), 1);
        let (dropped, _) = t.hub.tick(t.now + SILENCE + Duration::from_secs(1));
        assert_eq!(dropped, [1]);
        assert!(t.hub.locks().is_empty() && t.hub.peers().is_empty());
    }
}
