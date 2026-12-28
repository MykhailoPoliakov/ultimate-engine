//! The team server: WebSocket connections around a [`Hub`], which owns the
//! project file. It saves continuously, merges changes made to the file by
//! other programs and keeps periodic backups. No GPU needed.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::net::{SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, SyncSender, TryRecvError};
use std::sync::mpsc::{channel, sync_channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tungstenite::protocol::WebSocketConfig;
use tungstenite::{Error, Message, WebSocket};
use ultimate_engine_core::{Project, World, storage};

use crate::change::{apply_fitting, diff};
use crate::hub::{Hub, MAX_MEMBERS, Outgoing};
use crate::protocol::{ClientMessage, DEFAULT_PORT, MAX_MESSAGE, Role, ServerMessage};
use crate::team::Team;

const HANDSHAKE: Duration = Duration::from_secs(10);
/// How long a connection waits for input before sending queued messages.
const POLL: Duration = Duration::from_millis(10);
/// Save once edits pause this long, and at least every [`SAVE_AT_LEAST`].
const SAVE_QUIET: Duration = Duration::from_millis(500);
const SAVE_AT_LEAST: Duration = Duration::from_secs(5);
const BACKUP_EVERY: Duration = Duration::from_secs(600);
const BACKUPS_KEPT: usize = 24;
const QUEUE: usize = 4096;

/// Where messages for the server's log go.
pub type Log = Box<dyn Fn(String) + Send>;

enum Input {
    Open(u32, SyncSender<Arc<str>>),
    Text(u32, String),
    Closed(u32),
}

pub struct Server {
    address: SocketAddr,
    key: String,
    stop: Arc<AtomicBool>,
    hub: Option<JoinHandle<()>>,
    accept: Option<JoinHandle<()>>,
}

/// Addresses teammates can use: the LAN address and localhost.
pub fn lan_address() -> Option<std::net::IpAddr> {
    // Connecting a UDP socket sends nothing but picks the outgoing interface.
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_unspecified() && !ip.is_loopback()).then_some(ip)
}

impl Server {
    /// Serves an existing project. `key` replaces the owner key if given.
    pub fn start(
        project: &Path,
        bind: SocketAddr,
        key: Option<String>,
        log: Log,
    ) -> Result<Self, String> {
        let (handle, world) = Project::open(project).map_err(|e| e.to_string())?;
        let mut team = Team::load(project)?;
        if let Some(key) = key {
            if key.len() < 8 {
                return Err("keys need at least 8 characters".into());
            }
            team.key = key;
            team.save(project)?;
        }
        let listener =
            TcpListener::bind(bind).map_err(|e| format!("cannot listen on {bind}: {e}"))?;
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        let address = listener.local_addr().map_err(|e| e.to_string())?;
        let key = team.key.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let (input, inputs) = channel();

        let accept = {
            let stop = stop.clone();
            std::thread::spawn(move || accept(&listener, &input, &stop))
        };
        let hub = Hub::new(world.clone(), team);
        let keeper = Keeper {
            path: project.to_path_buf(),
            saved: world,
            project: handle,
            next_block: hub.team.next_block,
            hub,
            senders: HashMap::new(),
            unsaved: None,
            changed: Instant::now(),
            revision: 0,
            backed_up: None,
            log,
        };
        let hub = {
            let stop = stop.clone();
            std::thread::spawn(move || keeper.run(&inputs, &stop))
        };
        Ok(Self {
            address,
            key,
            stop,
            hub: Some(hub),
            accept: Some(accept),
        })
    }

    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// The owner key.
    pub fn key(&self) -> &str {
        &self.key
    }

    /// The URL to give teammates on the same network.
    pub fn url(&self) -> String {
        let port = self.address.port();
        let ip = self.address.ip();
        match lan_address() {
            Some(lan) if ip.is_unspecified() => format!("ws://{lan}:{port}"),
            _ if ip.is_unspecified() => format!("ws://127.0.0.1:{port}"),
            _ => format!("ws://{}", self.address),
        }
    }

    /// Stops serving after saving.
    pub fn stop(mut self) {
        self.shut_down();
    }

    fn shut_down(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for thread in [self.hub.take(), self.accept.take()].into_iter().flatten() {
            let _ = thread.join();
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.shut_down();
    }
}

fn accept(listener: &TcpListener, input: &Sender<Input>, stop: &Arc<AtomicBool>) {
    let mut next = 1u32;
    let live = Arc::new(());
    while !stop.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _)) => {
                // Unsigned connections count too, so strangers cannot pile up.
                if Arc::strong_count(&live) > MAX_MEMBERS * 2 {
                    continue;
                }
                let (input, stop, live) = (input.clone(), stop.clone(), live.clone());
                let id = next;
                next = next.wrapping_add(1).max(1);
                std::thread::spawn(move || {
                    connection(stream, id, &input, &stop);
                    drop(live);
                });
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(30))
            }
            Err(_) => std::thread::sleep(Duration::from_millis(200)),
        }
    }
}

fn timed_out(error: &Error) -> bool {
    matches!(error, Error::Io(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut))
}

fn connection(stream: TcpStream, id: u32, input: &Sender<Input>, stop: &AtomicBool) {
    let ready = stream.set_nonblocking(false).is_ok()
        && stream.set_read_timeout(Some(HANDSHAKE)).is_ok()
        && stream.set_write_timeout(Some(HANDSHAKE)).is_ok()
        && stream.set_nodelay(true).is_ok();
    if !ready {
        return;
    }
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE));
    let Ok(mut socket) = tungstenite::accept_with_config(stream, Some(config)) else {
        return;
    };
    if socket.get_ref().set_read_timeout(Some(POLL)).is_err() {
        return;
    }
    let (sender, outgoing) = sync_channel(QUEUE);
    if input.send(Input::Open(id, sender)).is_err() {
        return;
    }
    pump(&mut socket, id, input, &outgoing, stop);
    let _ = socket.close(None);
    let _ = socket.flush();
    let _ = input.send(Input::Closed(id));
}

fn pump(
    socket: &mut WebSocket<TcpStream>,
    id: u32,
    input: &Sender<Input>,
    outgoing: &Receiver<Arc<str>>,
    stop: &AtomicBool,
) {
    while !stop.load(Ordering::Relaxed) {
        loop {
            match outgoing.try_recv() {
                Ok(text) => {
                    if socket.send(Message::text(&*text)).is_err() {
                        return;
                    }
                }
                Err(TryRecvError::Empty) => break,
                // The hub dropped this connection.
                Err(TryRecvError::Disconnected) => return,
            }
        }
        match socket.read() {
            Ok(Message::Text(text)) => {
                if input
                    .send(Input::Text(id, text.as_str().to_owned()))
                    .is_err()
                {
                    return;
                }
            }
            Ok(Message::Close(_)) => return,
            Ok(_) => {}
            Err(e) if timed_out(&e) => {}
            Err(_) => return,
        }
    }
}

/// Owns the hub and the project files on the server's thread.
struct Keeper {
    path: PathBuf,
    project: Project,
    /// What was last written to or read from disk.
    saved: World,
    hub: Hub,
    senders: HashMap<u32, SyncSender<Arc<str>>>,
    /// When the oldest unsaved change was made.
    unsaved: Option<Instant>,
    changed: Instant,
    revision: u64,
    next_block: u64,
    backed_up: Option<(Instant, u64)>,
    log: Log,
}

impl Keeper {
    fn send(&mut self, outgoing: Vec<Outgoing>) {
        for Outgoing { to, message } in outgoing {
            let denied = matches!(message, ServerMessage::Denied { .. });
            let Ok(text) = serde_json::to_string(&message) else {
                continue;
            };
            let text: Arc<str> = text.into();
            for id in to {
                let full = self
                    .senders
                    .get(&id)
                    .is_some_and(|s| s.try_send(text.clone()).is_err());
                // A member who cannot keep up reconnects with a fresh copy.
                if full || denied {
                    self.senders.remove(&id);
                }
            }
        }
    }

    fn names(&self) -> Vec<String> {
        self.hub.peers().into_iter().map(|p| p.name).collect()
    }

    fn handle(&mut self, input: Input) {
        let now = Instant::now();
        let before = self.names();
        match input {
            Input::Open(id, sender) => {
                self.senders.insert(id, sender);
                self.hub.connect(id, now);
            }
            Input::Text(id, text) => match serde_json::from_str::<ClientMessage>(&text) {
                Ok(message) => {
                    let out = self.hub.handle(id, message, now);
                    self.send(out);
                }
                Err(e) => {
                    (self.log)(format!("dropped a bad message: {e}"));
                    self.senders.remove(&id);
                    let out = self.hub.disconnect(id);
                    self.send(out);
                }
            },
            Input::Closed(id) => {
                self.senders.remove(&id);
                let out = self.hub.disconnect(id);
                self.send(out);
            }
        }
        self.announce(&before);
    }

    fn announce(&self, before: &[String]) {
        let after = self.names();
        for name in after.iter().filter(|n| !before.contains(n)) {
            (self.log)(format!("{name} joined"));
        }
        for name in before.iter().filter(|n| !after.contains(n)) {
            (self.log)(format!("{name} left"));
        }
    }

    /// Takes in changes another program made to the project on disk, keeping
    /// team edits that do not conflict.
    fn merge_disk(&mut self) {
        if self.project.external_changes().is_empty() {
            return;
        }
        let (project, disk) = match Project::open(&self.path) {
            Ok(opened) => opened,
            Err(e) => {
                (self.log)(format!("the project on disk cannot be read: {e}"));
                return;
            }
        };
        let mine = diff(&self.saved, self.hub.world());
        let mut merged = disk.clone();
        apply_fitting(&mut merged, &mine);
        if !diff(&disk, &merged).is_empty() {
            self.unsaved.get_or_insert_with(Instant::now);
        } else {
            self.unsaved = None;
        }
        self.project = project;
        self.saved = disk;
        let out = self.hub.adopt(merged);
        self.revision = self.hub.revision();
        self.send(out);
        (self.log)("merged changes made on disk".to_owned());
    }

    fn save(&mut self) {
        if self.unsaved.is_none() {
            return;
        }
        match self.project.save(self.hub.world(), false) {
            Ok(()) => {
                self.saved = self.hub.world().clone();
                self.unsaved = None;
            }
            Err(e) => {
                (self.log)(format!("not saved yet: {e}"));
                self.merge_disk();
            }
        }
    }

    fn backup(&mut self) {
        let due = match self.backed_up {
            None => true,
            Some((at, revision)) => at.elapsed() >= BACKUP_EVERY && revision != self.hub.revision(),
        };
        if !due {
            return;
        }
        self.backed_up = Some((Instant::now(), self.hub.revision()));
        if let Err(e) = write_backup(&self.path, self.hub.world()) {
            (self.log)(format!("backup failed: {e}"));
        }
    }

    fn keep(&mut self) {
        if self.hub.revision() != self.revision {
            self.revision = self.hub.revision();
            self.changed = Instant::now();
            self.unsaved.get_or_insert(self.changed);
        }
        let due = self.unsaved.is_some_and(|since| {
            self.changed.elapsed() >= SAVE_QUIET || since.elapsed() >= SAVE_AT_LEAST
        });
        if due {
            self.save();
        }
        if self.hub.team.next_block != self.next_block {
            self.next_block = self.hub.team.next_block;
            // Keys may have been edited meanwhile; only the counter is ours.
            let team = Team::load(&self.path).and_then(|mut team| {
                team.next_block = team.next_block.max(self.next_block);
                team.save(&self.path).map(|()| team)
            });
            match team {
                Ok(team) => self.hub.team = team,
                Err(e) => (self.log)(e),
            }
        }
    }

    /// Picks up members added or removed while running.
    fn reload_team(&mut self) {
        if let Ok(mut team) = Team::load(&self.path) {
            team.next_block = team.next_block.max(self.hub.team.next_block);
            self.hub.team = team;
        }
    }

    fn run(mut self, inputs: &Receiver<Input>, stop: &AtomicBool) {
        let mut checked = Instant::now();
        // Keep a copy of the project as it was before anyone joined.
        self.backup();
        while !stop.load(Ordering::Relaxed) {
            match inputs.recv_timeout(Duration::from_millis(50)) {
                Ok(input) => {
                    if matches!(input, Input::Open(..)) {
                        self.reload_team();
                    }
                    self.handle(input);
                    while let Ok(input) = inputs.try_recv() {
                        self.handle(input);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            self.keep();
            if checked.elapsed() >= Duration::from_secs(1) {
                checked = Instant::now();
                let before = self.names();
                let (dropped, out) = self.hub.tick(checked);
                for id in dropped {
                    self.senders.remove(&id);
                }
                self.send(out);
                self.announce(&before);
                self.merge_disk();
                self.backup();
            }
        }
        self.keep();
        self.save();
    }
}

pub const SERVE_USAGE: &str = "\
serve <project> [--port 7878] [--bind 0.0.0.0] [--key K]
user <project> add <name> [--view] | remove <name> | list";

/// `serve` and `user` as typed on the command line, shared by `ult` and
/// `ult-server`. `serve` runs until Ctrl+C.
pub fn run_command(args: &[String]) -> Result<(), String> {
    let usage = || format!("usage:\n{SERVE_USAGE}");
    let mut words = Vec::new();
    let (mut port, mut bind, mut key, mut view) = (DEFAULT_PORT, "0.0.0.0".to_owned(), None, false);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let mut value = || {
            args.next()
                .cloned()
                .ok_or_else(|| format!("{arg} needs a value"))
        };
        match arg.as_str() {
            "--port" => port = value()?.parse().map_err(|_| "--port is a number")?,
            "--bind" => bind = value()?,
            "--key" => key = Some(value()?),
            "--view" => view = true,
            "-h" | "--help" => return Err(usage()),
            other => words.push(other.to_owned()),
        }
    }
    let project = |i: usize| -> Result<PathBuf, String> {
        let path = PathBuf::from(words.get(i).ok_or_else(usage)?);
        if Project::exists(&path) {
            Ok(path)
        } else {
            Err(format!("no project at {}", path.display()))
        }
    };
    match words.first().map(String::as_str) {
        Some("user") => manage_users(&project(1)?, &words[2..], view),
        // `ult-server game.ult` works like `ult-server serve game.ult`.
        Some(first) => {
            let path = project(usize::from(first == "serve"))?;
            let address = format!("{bind}:{port}")
                .parse()
                .map_err(|_| format!("bad address {bind}:{port}"))?;
            serve(&path, address, key)
        }
        None => Err(usage()),
    }
}

fn manage_users(project: &Path, words: &[String], view: bool) -> Result<(), String> {
    let mut team = Team::load(project)?;
    match words {
        [action, name] if action == "add" => {
            let role = if view { Role::View } else { Role::Edit };
            let key = team.add(name, role);
            team.save(project)?;
            println!("added {name} ({})", role_name(role));
            println!("their key: {key}");
        }
        [action, name] if action == "remove" => {
            if !team.remove(name) {
                return Err(format!("no member '{name}'"));
            }
            team.save(project)?;
            println!("removed {name}");
        }
        [] => print_users(&team),
        [action] if action == "list" => print_users(&team),
        _ => return Err(format!("usage:\n{SERVE_USAGE}")),
    }
    Ok(())
}

fn role_name(role: Role) -> &'static str {
    match role {
        Role::Edit => "can edit",
        Role::View => "view only",
    }
}

fn print_users(team: &Team) {
    println!("owner key: {}", team.key);
    for member in &team.members {
        println!("{}  ({})", member.name, role_name(member.role));
    }
}

fn serve(project: &Path, address: SocketAddr, key: Option<String>) -> Result<(), String> {
    let log: Log = Box::new(|line| println!("{line}"));
    let server = Server::start(project, address, key, log)?;
    let url = server.url();
    println!("serving {} at {url}", project.display());
    println!(
        "owner key: {}   (keep it private; `user add` gives others their own)",
        server.key()
    );
    println!("editor: Team tab > Join      terminal: ult do {url} summary --key <key>");
    println!("Ctrl+C saves and stops.");
    let (sender, stopped) = channel();
    ctrlc::set_handler(move || {
        let _ = sender.send(());
    })
    .map_err(|e| e.to_string())?;
    let _ = stopped.recv();
    server.stop();
    println!("saved and stopped");
    Ok(())
}

/// Writes `<project>.backups/<unix time>.ult`, keeping the newest few.
fn write_backup(project: &Path, world: &World) -> Result<(), String> {
    let mut name = project.file_name().unwrap_or_default().to_os_string();
    name.push(".backups");
    let folder = project.with_file_name(name);
    std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let files =
        ultimate_engine_core::project::files_from_world(world).map_err(|e| e.to_string())?;
    let target = folder.join(format!("{time}.ult"));
    storage::write(&target, &storage::Files::new(), &files).map_err(|e| e.to_string())?;
    let mut old: Vec<PathBuf> = std::fs::read_dir(&folder)
        .map_err(|e| e.to_string())?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "ult"))
        .collect();
    old.sort();
    for path in old.iter().take(old.len().saturating_sub(BACKUPS_KEPT)) {
        let _ = std::fs::remove_file(path);
    }
    Ok(())
}
