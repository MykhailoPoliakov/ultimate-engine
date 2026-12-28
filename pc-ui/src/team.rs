//! Working on a project together: joining a team server, hosting one from the
//! editor, and keeping the local copy in step with it.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use ultimate_engine_collab::protocol::DEFAULT_PORT;
use ultimate_engine_collab::{
    ClientMessage, Connection, Event, Lock, Peer, Replica, Role, Server, ServerMessage, Update,
    change::touches,
};
use ultimate_engine_core::{NodeId, SceneId};
use ultimate_engine_script::Session;

use crate::editor::Editor;

/// Drags are sent this often at most.
const SEND_EVERY: Duration = Duration::from_millis(33);

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Connecting,
    Online,
    Reconnecting(String),
}

pub struct TeamSession {
    connection: Connection,
    replica: Option<Replica>,
    pub me: u32,
    pub role: Role,
    pub peers: Vec<Peer>,
    pub locks: Vec<Lock>,
    pub status: Status,
    /// Set while this editor is the host; dropping it saves and stops.
    server: Option<Server>,
    /// The project hosted from this editor, reopened when leaving.
    hosted: Option<PathBuf>,
    /// What to give teammates so they can join.
    pub invite: Option<String>,
    synced: u64,
    selection: Option<(SceneId, Vec<NodeId>)>,
    sent: Instant,
}

impl TeamSession {
    fn new(connection: Connection) -> Self {
        Self {
            connection,
            replica: None,
            me: 0,
            role: Role::Edit,
            peers: Vec::new(),
            locks: Vec::new(),
            status: Status::Connecting,
            server: None,
            hosted: None,
            invite: None,
            synced: 0,
            selection: None,
            sent: Instant::now(),
        }
    }

    pub fn url(&self) -> &str {
        self.connection.url()
    }

    pub fn hosting(&self) -> bool {
        self.server.is_some()
    }

    /// Edits the server has not confirmed yet.
    pub fn pending(&self) -> usize {
        self.replica.as_ref().map_or(0, Replica::pending)
    }

    /// Whether local work would be lost by quitting now.
    pub fn unsent(&self, history_changes: u64) -> bool {
        self.pending() > 0
            || (self.joined() && self.status != Status::Online && history_changes != self.synced)
    }

    pub fn joined(&self) -> bool {
        self.replica.is_some()
    }
}

/// Splits `ws://host:port#key` into the address and key.
pub fn split_invite(text: &str) -> (&str, Option<&str>) {
    let text = text.trim();
    match text.split_once('#') {
        Some((address, key)) => (address, Some(key)),
        None => (text, None),
    }
}

impl Editor {
    /// Connects to a team server; its project replaces this one once joined.
    pub fn join(&mut self, address: &str, name: &str, key: &str, wake: impl Fn() + Send + 'static) {
        let connection = Connection::open(address, name, key, wake);
        self.info(format!("joining {}…", connection.url()));
        self.team = Some(TeamSession::new(connection));
    }

    /// Shares the open project: serves it and joins as its first member.
    pub fn host(
        &mut self,
        port: u16,
        local_only: bool,
        name: &str,
        wake: impl Fn() + Send + 'static,
    ) -> Result<(), String> {
        let path = self
            .path()
            .map(PathBuf::from)
            .ok_or("save the project first")?;
        if self.dirty() {
            self.save(false).map_err(|e| e.to_string())?;
        }
        let ip = if local_only { "127.0.0.1" } else { "0.0.0.0" };
        let port = if port == 0 { DEFAULT_PORT } else { port };
        let bind: SocketAddr = format!("{ip}:{port}").parse().map_err(|_| "bad port")?;
        let server = Server::start(&path, bind, None, Box::new(|line| println!("team: {line}")))?;
        let key = server.key().to_owned();
        let invite = format!("{}#{key}", server.url());
        let local = format!("ws://127.0.0.1:{}", server.address().port());
        self.join(&local, name, &key, wake);
        // The server now owns the file.
        self.release_project();
        if let Some(team) = &mut self.team {
            team.server = Some(server);
            team.hosted = Some(path);
            team.invite = Some(invite);
        }
        Ok(())
    }

    /// Leaves the team. A host saves, stops serving and reopens the project.
    pub fn leave(&mut self) {
        self.flush_team(Duration::from_secs(2));
        let Some(mut team) = self.team.take() else {
            return;
        };
        if let Some(server) = team.server.take() {
            server.stop();
        }
        match team.hosted.take() {
            Some(path) => {
                let result = self.open(path);
                self.report(result);
                self.info("stopped sharing");
            }
            // Never joined: the project on screen is still the old one.
            None if !team.joined() => {}
            None => {
                self.keep_copy(team.unsent(self.session.history.changes()));
                self.info("left the team; this is now your own unsaved copy");
            }
        }
    }

    /// Sends what is still waiting and gives the server time to confirm it.
    fn flush_team(&mut self, at_most: Duration) {
        let deadline = Instant::now() + at_most;
        loop {
            let changes = self.session.history.changes();
            let Some(team) = &mut self.team else { return };
            if team.status != Status::Online || (team.pending() == 0 && team.synced == changes) {
                return;
            }
            team.sent = team.sent.checked_sub(SEND_EVERY).unwrap_or(team.sent);
            self.sync_team();
            if Instant::now() > deadline {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The teammate who is editing `id` or a group around it.
    pub fn holder(&self, id: NodeId) -> Option<&Peer> {
        let team = self.team.as_ref()?;
        if team.locks.is_empty() {
            return None;
        }
        let scene = self.scene();
        let owner = scene.ancestors(id).find_map(|n| {
            team.locks
                .iter()
                .find(|l| l.scene == scene.id && l.node == n.id)
                .map(|l| l.owner)
        })?;
        team.peers
            .iter()
            .find(|p| p.id == owner && owner != team.me)
    }

    /// Whether `id` may not be changed here right now.
    pub fn read_only(&self, id: NodeId) -> bool {
        self.team.as_ref().is_some_and(|t| t.role == Role::View) || self.holder(id).is_some()
    }

    /// Sends local changes and applies teammates'. Call once per frame;
    /// returns when to look again if something is waiting to be sent.
    pub fn sync_team(&mut self) -> Option<Duration> {
        let mut team = self.team.take()?;
        let events = team.connection.poll();
        let mut again = None;
        let changed = self.session.history.changes() != team.synced;
        // While offline nothing is sent; reconnecting sends the difference.
        if changed
            && team.status == Status::Online
            && let Some(replica) = &mut team.replica
        {
            if team.sent.elapsed() >= SEND_EVERY {
                if let Some(message) = replica.push(&self.session.world) {
                    team.connection.send(message);
                    team.sent = Instant::now();
                    // Editing again after a lock expired: ask for it back.
                    if !team.locks.iter().any(|l| l.owner == team.me) {
                        team.selection = None;
                    }
                }
                team.synced = self.session.history.changes();
            } else {
                again = Some(SEND_EVERY);
            }
        }
        for event in events {
            match event {
                Event::Lost(reason) => {
                    if !matches!(team.status, Status::Reconnecting(_)) {
                        self.error(format!("connection lost: {reason}; reconnecting"));
                    }
                    team.status = Status::Reconnecting(reason);
                }
                Event::Denied(reason) => {
                    self.error(format!("the server refused: {reason}"));
                    // Restore the hosted project if this was our own server.
                    self.team = Some(team);
                    self.leave();
                    return None;
                }
                Event::Server(message) => {
                    if let Err(error) = self.receive(&mut team, *message) {
                        self.error(error);
                    }
                }
            }
        }
        if let Some(replica) = &team.replica {
            let current = (self.scene_id(), self.selection.clone());
            if team.status == Status::Online
                && team.selection.as_ref() != Some(&current)
                && replica.pending() == 0
            {
                team.connection.send(ClientMessage::Select {
                    scene: current.0,
                    nodes: current.1.clone(),
                });
                team.selection = Some(current);
            }
        }
        self.team = Some(team);
        again
    }

    fn receive(&mut self, team: &mut TeamSession, message: ServerMessage) -> Result<(), String> {
        let update = match message {
            ServerMessage::Welcome {
                you,
                role,
                ids,
                project,
                peers,
                locks,
                ..
            } => {
                team.me = you;
                team.role = role;
                team.peers = peers;
                team.locks = locks;
                team.status = Status::Online;
                team.selection = None;
                match &mut team.replica {
                    Some(replica) => {
                        self.info("reconnected");
                        replica.refresh(Some(ids), &project, &mut self.session.world)?
                    }
                    None => {
                        let (replica, world) = Replica::new(ids, &project)?;
                        team.replica = Some(replica);
                        // The old project file must never receive team data.
                        self.release_project();
                        self.session = Session::new(world);
                        self.generation += 1;
                        self.selection.clear();
                        self.game = None;
                        team.synced = self.session.history.changes();
                        let access = match role {
                            Role::Edit => "",
                            Role::View => " (view only)",
                        };
                        self.info(format!("joined {}{access}", self.world().name));
                        return Ok(());
                    }
                }
            }
            ServerMessage::Team { peers, locks } => {
                team.peers = peers;
                team.locks = locks;
                return Ok(());
            }
            other => {
                let Some(replica) = &mut team.replica else {
                    return Ok(());
                };
                let world = &mut self.session.world;
                match other {
                    ServerMessage::Applied {
                        edit: Some(edit),
                        changes,
                        ..
                    } => replica.applied_own(edit, &changes, world),
                    ServerMessage::Applied { changes, .. } => {
                        replica.applied_other(&changes, world)
                    }
                    ServerMessage::Rejected { edit, reason } => {
                        replica.rejected(edit, reason, world)
                    }
                    ServerMessage::Snapshot { project, .. } => {
                        replica.refresh(None, &project, world)?
                    }
                    _ => Update::default(),
                }
            }
        };
        self.merge(team, update);
        Ok(())
    }

    fn merge(&mut self, team: &mut TeamSession, update: Update) {
        for message in update.send {
            team.connection.send(message);
        }
        if !update.touched.is_empty() {
            let touched = update.touched;
            self.session
                .history
                .forget(|command| touches(command, &touched));
        }
        for reason in update.rejected {
            self.error(format!("undone: {reason}"));
        }
        if update.changed {
            self.session.refresh();
            self.prune_selection();
        }
        team.synced = self.session.history.changes();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ultimate_engine_core::World;

    fn until(editors: &mut [&mut Editor], done: impl Fn(&[&mut Editor]) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            for editor in editors.iter_mut() {
                editor.sync_team();
            }
            if done(editors) {
                return;
            }
            assert!(Instant::now() < deadline, "timed out");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn a_hosting_editor_and_a_guest_work_together() {
        let dir = std::env::temp_dir().join(format!("ue-host-{}", SceneId::new()));
        let path = dir.join("game.ult");
        let mut host = Editor::new(World::new("game"));
        host.run("box cube");
        host.save_as(path.clone(), false).unwrap();
        // A port picked by the system, so tests never collide.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        host.host(port, true, "anna", || {}).unwrap();
        let invite = host.team.as_ref().unwrap().invite.clone().unwrap();
        let (address, key) = split_invite(&invite);
        let mut guest = Editor::new(World::new("other"));
        guest.join(address, "bob", key.unwrap(), || {});
        until(&mut [&mut host, &mut guest], |e| {
            e.iter()
                .all(|e| e.team.as_ref().is_some_and(TeamSession::joined))
        });
        assert!(guest.scene().find("cube").is_some());

        // The host selects the cube; the guest sees it is taken.
        let cube = host.scene().find("cube").unwrap().id;
        host.selection = vec![cube];
        until(&mut [&mut host, &mut guest], |e| {
            e[1].holder(cube).is_some_and(|p| p.name == "anna")
        });
        assert!(guest.read_only(cube) && !host.read_only(cube));

        guest.run("sphere ball at=2,0,0");
        host.run("move cube 0,3,0");
        until(&mut [&mut host, &mut guest], |e| {
            e.iter().all(|e| {
                e.scene().find("ball").is_some()
                    && e.scene().world_position(cube).y == 3.0
                    && e.team.as_ref().unwrap().pending() == 0
            })
        });
        // Undo only takes back the guest's own work.
        guest.undo();
        until(&mut [&mut host, &mut guest], |e| {
            e[0].scene().find("ball").is_none()
        });
        assert_eq!(host.scene().world_position(cube).y, 3.0);

        guest.leave();
        host.leave();
        assert!(host.team.is_none() && host.path() == Some(path.as_path()));
        assert_eq!(host.scene().world_position(cube).y, 3.0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn joining_never_writes_over_the_project_that_was_open() {
        let dir = std::env::temp_dir().join(format!("ue-join-{}", SceneId::new()));
        let shared = dir.join("shared.ult");
        let mine = dir.join("mine.ult");
        ultimate_engine_core::Project::new(&shared)
            .save(&World::new("shared"), false)
            .unwrap();
        let server = Server::start(
            &shared,
            "127.0.0.1:0".parse().unwrap(),
            Some("join-test-key".into()),
            Box::new(|_| {}),
        )
        .unwrap();
        let mut editor = Editor::new(World::new("mine"));
        editor.run("box keep_me");
        editor.save_as(mine.clone(), false).unwrap();

        // A refused join leaves everything as it was.
        editor.join(&server.url(), "anna", "wrong key", || {});
        until(&mut [&mut editor], |e| e[0].team.is_none());
        assert_eq!(editor.path(), Some(mine.as_path()));

        editor.join(&server.url(), "anna", "join-test-key", || {});
        until(&mut [&mut editor], |e| {
            e[0].team.as_ref().is_some_and(TeamSession::joined)
        });
        assert!(editor.path().is_none());
        editor.run("sphere theirs");
        editor.leave();
        assert!(!editor.save(false).unwrap(), "a copy has no file yet");
        let (_, kept) = ultimate_engine_core::Project::open(&mine).unwrap();
        let scene = kept.scene(kept.default_scene().unwrap()).unwrap();
        assert!(scene.find("keep_me").is_some() && scene.find("theirs").is_none());
        server.stop();
        let (_, team) = ultimate_engine_core::Project::open(&shared).unwrap();
        let scene = team.scene(team.default_scene().unwrap()).unwrap();
        assert!(scene.find("theirs").is_some(), "the last edit was sent");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
