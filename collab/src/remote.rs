//! A member without a window: join, run some commands, send the result. Used
//! by `ult` and by AI agents.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use ultimate_engine_core::{History, World};

use crate::change::{Key, touches};
use crate::client::{Connection, Event};
use crate::protocol::{ClientMessage, ServerMessage};
use crate::replica::{Replica, Update};

const TIMEOUT: Duration = Duration::from_secs(20);

pub struct Remote {
    connection: Connection,
    replica: Replica,
    stale: HashSet<Key>,
}

impl Remote {
    /// Joins and returns the local copy of the project.
    pub fn join(address: &str, name: &str, key: &str) -> Result<(Self, World), String> {
        let connection = Connection::open(address, name, key, || {});
        let deadline = Instant::now() + TIMEOUT;
        loop {
            match connection.wait(deadline.saturating_duration_since(Instant::now()))? {
                Event::Server(message) => {
                    if let ServerMessage::Welcome { ids, project, .. } = *message {
                        let (replica, world) = Replica::new(ids, &project)?;
                        let remote = Self {
                            connection,
                            replica,
                            stale: HashSet::new(),
                        };
                        return Ok((remote, world));
                    }
                }
                Event::Lost(reason) | Event::Denied(reason) => return Err(reason),
            }
        }
    }

    pub fn url(&self) -> &str {
        self.connection.url()
    }

    fn send(&self, messages: Vec<ClientMessage>) {
        for message in messages {
            self.connection.send(message);
        }
    }

    /// Applies one event; returns refusals of our own work.
    fn process(&mut self, event: Event, world: &mut World) -> Result<Vec<String>, String> {
        let update = match event {
            Event::Denied(reason) => return Err(reason),
            Event::Lost(_) => return Ok(Vec::new()),
            Event::Server(message) => match *message {
                ServerMessage::Applied {
                    edit: Some(edit),
                    changes,
                    ..
                } => self.replica.applied_own(edit, &changes, world),
                ServerMessage::Applied { changes, .. } => {
                    self.replica.applied_other(&changes, world)
                }
                ServerMessage::Rejected { edit, reason } => {
                    self.replica.rejected(edit, reason, world)
                }
                ServerMessage::Welcome { ids, project, .. } => {
                    self.replica.refresh(Some(ids), &project, world)?
                }
                ServerMessage::Snapshot { project, .. } => {
                    self.replica.refresh(None, &project, world)?
                }
                _ => Update::default(),
            },
        };
        self.send(update.send);
        self.stale.extend(update.touched);
        Ok(update.rejected)
    }

    /// Stops undo from reverting what others have done meanwhile.
    pub fn forget_stale(&mut self, history: &mut History) {
        if !self.stale.is_empty() {
            let stale = std::mem::take(&mut self.stale);
            history.forget(|command| touches(command, &stale));
        }
    }

    /// Brings `world` up to date with what others have done.
    pub fn refresh(&mut self, world: &mut World) -> Result<(), String> {
        for event in self.connection.poll() {
            self.process(event, world)?;
        }
        Ok(())
    }

    /// Sends local changes and waits for the server to accept them. On refusal
    /// `world` is brought back in step with the server.
    pub fn commit(&mut self, world: &mut World) -> Result<(), String> {
        let message = self.replica.push(world);
        self.send(message.into_iter().collect());
        let deadline = Instant::now() + TIMEOUT;
        let mut refused = Vec::new();
        while self.replica.pending() > 0 {
            let event = self
                .connection
                .wait(deadline.saturating_duration_since(Instant::now()))?;
            refused.extend(self.process(event, world)?);
        }
        match refused.first() {
            Some(reason) => Err(format!("not applied: {reason}")),
            None => Ok(()),
        }
    }
}
