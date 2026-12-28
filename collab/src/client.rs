//! A member's connection to a team server, run on its own thread. It signs in,
//! reports news as [`Event`]s and reconnects when the network drops.

use std::io::ErrorKind;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError, channel};
use std::time::{Duration, Instant};

use tungstenite::protocol::WebSocketConfig;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Error, Message, WebSocket};

use crate::protocol::{ClientMessage, DEFAULT_PORT, MAX_MESSAGE, PROTOCOL, ServerMessage, proof};

const CONNECT: Duration = Duration::from_secs(8);
const POLL: Duration = Duration::from_millis(10);
const PING: Duration = Duration::from_secs(5);
/// Give up on a server that stays silent this long.
const SILENCE: Duration = Duration::from_secs(20);
const RETRY_AT_MOST: Duration = Duration::from_secs(15);

#[derive(Debug)]
pub enum Event {
    Server(Box<ServerMessage>),
    /// The connection dropped; another attempt follows.
    Lost(String),
    /// Refused; no further attempts are made.
    Denied(String),
}

pub struct Connection {
    out: Sender<ClientMessage>,
    events: Receiver<Event>,
    url: String,
}

/// Accepts `host`, `host:port` or a full `ws://` / `wss://` URL.
pub fn normalize_url(address: &str) -> String {
    let address = address.trim().trim_end_matches('/');
    let (scheme, rest) = address.split_once("://").unwrap_or(("ws", address));
    let has_port = rest
        .rsplit_once(':')
        .is_some_and(|(_, p)| p.parse::<u16>().is_ok());
    match has_port || scheme == "wss" {
        true => format!("{scheme}://{rest}"),
        false => format!("{scheme}://{rest}:{DEFAULT_PORT}"),
    }
}

/// Whether a command line argument names a team server instead of a project.
pub fn is_url(text: &str) -> bool {
    text.starts_with("ws://") || text.starts_with("wss://")
}

/// The name and key to join a team with: given values, else `UE_TEAM_NAME` /
/// `UE_TEAM_KEY`, else the computer's user name.
pub fn identity(name: Option<&str>, key: Option<&str>) -> Result<(String, String), String> {
    let from = |value: Option<&str>, variables: &[&str]| {
        value
            .map(str::to_owned)
            .or_else(|| variables.iter().find_map(|v| std::env::var(v).ok()))
            .filter(|v| !v.trim().is_empty())
    };
    let name = from(name, &["UE_TEAM_NAME", "USERNAME", "USER"]).unwrap_or_else(|| "guest".into());
    let key = from(key, &["UE_TEAM_KEY"]).ok_or("a team key is needed: --key or UE_TEAM_KEY")?;
    Ok((name, key))
}

impl Connection {
    /// Connects in the background. `wake` runs after each event, e.g. to
    /// repaint a window.
    pub fn open(address: &str, name: &str, key: &str, wake: impl Fn() + Send + 'static) -> Self {
        let url = normalize_url(address);
        let (out, outgoing) = channel();
        let (sender, events) = channel();
        let worker = Worker {
            url: url.clone(),
            name: name.to_owned(),
            key: key.to_owned(),
            outgoing,
            events: sender,
            wake: Box::new(wake),
        };
        std::thread::spawn(move || worker.run());
        Self { out, events, url }
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn send(&self, message: ClientMessage) {
        // Fails only once the worker has given up, which it has reported.
        let _ = self.out.send(message);
    }

    /// Everything that happened since the last call.
    pub fn poll(&self) -> Vec<Event> {
        self.events.try_iter().collect()
    }

    pub fn wait(&self, timeout: Duration) -> Result<Event, String> {
        self.events.recv_timeout(timeout).map_err(|e| match e {
            RecvTimeoutError::Timeout => "the server does not answer".into(),
            RecvTimeoutError::Disconnected => "the connection is closed".into(),
        })
    }
}

enum End {
    Closed,
    Denied(String),
    Lost(String),
}

type Socket = WebSocket<MaybeTlsStream<TcpStream>>;

struct Worker {
    url: String,
    name: String,
    key: String,
    outgoing: Receiver<ClientMessage>,
    events: Sender<Event>,
    wake: Box<dyn Fn() + Send>,
}

fn lost(e: impl std::fmt::Display) -> End {
    End::Lost(e.to_string())
}

fn set_timeout(socket: &Socket, timeout: Duration) -> std::io::Result<()> {
    match socket.get_ref() {
        MaybeTlsStream::Plain(s) => s.set_read_timeout(Some(timeout)),
        MaybeTlsStream::Rustls(s) => s.sock.set_read_timeout(Some(timeout)),
        _ => Ok(()),
    }
}

fn send(socket: &mut Socket, message: &ClientMessage) -> Result<(), End> {
    let text = serde_json::to_string(message).map_err(lost)?;
    socket.send(Message::text(text)).map_err(lost)
}

/// The next message, or `None` if nothing arrived in time.
fn receive(socket: &mut Socket) -> Result<Option<ServerMessage>, End> {
    match socket.read() {
        Ok(Message::Text(text)) => serde_json::from_str(text.as_str())
            .map(Some)
            .map_err(|e| lost(format!("unreadable message: {e}"))),
        Ok(Message::Close(_)) => Err(lost("the server closed the connection")),
        Ok(_) => Ok(None),
        Err(Error::Io(e)) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
            Ok(None)
        }
        Err(e) => Err(lost(e)),
    }
}

impl Worker {
    fn emit(&self, event: Event) -> Result<(), End> {
        self.events.send(event).map_err(|_| End::Closed)?;
        (self.wake)();
        Ok(())
    }

    fn connect(&self) -> Result<Socket, End> {
        let rest = self.url.split_once("://").map_or("", |(_, r)| r);
        let host = rest.split('/').next().unwrap_or(rest);
        let host = match host.rsplit_once(':') {
            Some((_, p)) if p.parse::<u16>().is_ok() => host.to_owned(),
            _ => format!("{host}:443"),
        };
        let addresses = host
            .to_socket_addrs()
            .map_err(|e| lost(format!("{host}: {e}")))?;
        // A name can resolve to several addresses; `localhost` often starts
        // with IPv6 while the server listens on IPv4.
        let mut stream = Err(lost(format!("{host}: no address")));
        for address in addresses {
            stream = TcpStream::connect_timeout(&address, CONNECT)
                .map_err(|e| lost(format!("cannot reach {host}: {e}")));
            if stream.is_ok() {
                break;
            }
        }
        let stream = stream?;
        stream.set_read_timeout(Some(CONNECT)).map_err(lost)?;
        stream.set_write_timeout(Some(CONNECT)).map_err(lost)?;
        stream.set_nodelay(true).map_err(lost)?;
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_MESSAGE))
            .max_frame_size(Some(MAX_MESSAGE));
        let (socket, _) =
            tungstenite::client_tls_with_config(self.url.as_str(), stream, Some(config), None)
                .map_err(|e| lost(format!("handshake failed: {e}")))?;
        Ok(socket)
    }

    fn sign_in(&self, socket: &mut Socket) -> Result<(), End> {
        send(
            socket,
            &ClientMessage::Hello {
                protocol: PROTOCOL,
                name: self.name.clone(),
            },
        )?;
        let deadline = Instant::now() + CONNECT;
        while Instant::now() < deadline {
            match receive(socket)? {
                Some(ServerMessage::Challenge { nonce }) => {
                    let proof = proof(&self.key, &nonce);
                    send(socket, &ClientMessage::Auth { proof })?;
                }
                Some(ServerMessage::Denied { reason }) => return Err(End::Denied(reason)),
                Some(welcome @ ServerMessage::Welcome { .. }) => {
                    // Anything queued while offline was made against old state.
                    while self.outgoing.try_recv().is_ok() {}
                    return self.emit(Event::Server(Box::new(welcome)));
                }
                _ => {}
            }
        }
        Err(lost("sign in timed out"))
    }

    fn pump(&self, socket: &mut Socket) -> Result<(), End> {
        set_timeout(socket, POLL).map_err(lost)?;
        let mut pinged = Instant::now();
        let mut heard = Instant::now();
        loop {
            loop {
                match self.outgoing.try_recv() {
                    Ok(message) => send(socket, &message)?,
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return Err(End::Closed),
                }
            }
            if pinged.elapsed() >= PING {
                pinged = Instant::now();
                send(socket, &ClientMessage::Ping)?;
            }
            match receive(socket)? {
                Some(ServerMessage::Denied { reason }) => return Err(End::Denied(reason)),
                Some(ServerMessage::Pong) => heard = Instant::now(),
                Some(message) => {
                    heard = Instant::now();
                    self.emit(Event::Server(Box::new(message)))?;
                }
                None if heard.elapsed() > SILENCE => return Err(lost("the server went silent")),
                None => {}
            }
        }
    }

    /// Waits before retrying; false if the connection was dropped meanwhile.
    fn pause(&self, delay: Duration) -> bool {
        let until = Instant::now() + delay;
        while Instant::now() < until {
            match self.outgoing.try_recv() {
                Err(TryRecvError::Disconnected) => return false,
                _ => std::thread::sleep(Duration::from_millis(50)),
            }
        }
        true
    }

    fn run(self) {
        let mut delay = Duration::from_millis(500);
        loop {
            let started = Instant::now();
            let result = self.connect().and_then(|mut socket| {
                let result = self
                    .sign_in(&mut socket)
                    .and_then(|()| self.pump(&mut socket));
                let _ = socket.close(None);
                let _ = socket.flush();
                result
            });
            match result {
                Ok(()) | Err(End::Closed) => return,
                Err(End::Denied(reason)) => {
                    let _ = self.emit(Event::Denied(reason));
                    return;
                }
                Err(End::Lost(reason)) => {
                    if self.emit(Event::Lost(reason)).is_err() {
                        return;
                    }
                }
            }
            if started.elapsed() > SILENCE {
                delay = Duration::from_millis(500);
            }
            if !self.pause(delay) {
                return;
            }
            delay = (delay * 2).min(RETRY_AT_MOST);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_are_completed() {
        assert_eq!(normalize_url("10.0.0.2"), "ws://10.0.0.2:7878");
        assert_eq!(normalize_url("ws://host:9000/"), "ws://host:9000");
        assert_eq!(normalize_url("wss://team.example"), "wss://team.example");
    }
}
