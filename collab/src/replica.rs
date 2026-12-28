//! Keeps a member's copy of the project in step with the server. Local work
//! shows at once; the server's order of events wins when it disagrees.

use std::collections::{HashSet, VecDeque};

use ultimate_engine_core::World;

use crate::change::{Change, Key, apply_fitting, diff};
use crate::protocol::{ClientMessage, ID_BLOCK, Snapshot, world};

#[derive(Debug, Default)]
pub struct Update {
    pub send: Vec<ClientMessage>,
    /// The local world was rebuilt.
    pub changed: bool,
    /// Why the server refused local work.
    pub rejected: Vec<String>,
    /// Things other people changed, so older undo steps for them are stale.
    pub touched: HashSet<Key>,
}

pub struct Replica {
    /// The project as the server last reported it.
    base: World,
    /// `base` plus edits the server has not answered yet.
    shadow: World,
    pending: VecDeque<(u64, Vec<Change>)>,
    next_edit: u64,
}

impl Replica {
    /// Starts from a welcome: returns the local copy to work on.
    pub fn new(ids: u64, project: &Snapshot) -> Result<(Self, World), String> {
        let mut base = world(project)?;
        base.set_id_block(ids, ID_BLOCK);
        let local = base.clone();
        let replica = Self {
            shadow: base.clone(),
            base,
            pending: VecDeque::new(),
            next_edit: 1,
        };
        Ok((replica, local))
    }

    /// Edits not yet confirmed by the server.
    pub fn pending(&self) -> usize {
        self.pending.len()
    }

    fn queue(&mut self, changes: Vec<Change>) -> ClientMessage {
        let id = self.next_edit;
        self.next_edit += 1;
        self.pending.push_back((id, changes.clone()));
        ClientMessage::Edit { id, changes }
    }

    /// The local changes since the last call, as an edit to send.
    pub fn push(&mut self, local: &World) -> Option<ClientMessage> {
        let changes = diff(&self.shadow, local);
        if changes.is_empty() {
            return None;
        }
        for change in &changes {
            // The diff applies cleanly to the shadow by construction.
            let _ = self.shadow.apply(change.command());
        }
        Some(self.queue(changes))
    }

    fn rebuild(&mut self, local: &mut World) {
        let mut shadow = self.base.clone();
        for (_, changes) in &self.pending {
            apply_fitting(&mut shadow, changes);
        }
        *local = shadow.clone();
        self.shadow = shadow;
    }

    fn apply_server(&mut self, changes: &[Change]) -> bool {
        changes
            .iter()
            .all(|c| c.done_in(&self.base) || self.base.apply(c.command()).is_ok())
    }

    /// The server accepted an edit of ours.
    pub fn applied_own(&mut self, edit: u64, changes: &[Change], local: &mut World) -> Update {
        let mut update = Update::default();
        if let Some(message) = self.push(local) {
            update.send.push(message);
        }
        let ours = self.pending.front().is_some_and(|(id, _)| *id == edit);
        let same = ours && self.pending.front().is_some_and(|(_, c)| c == changes);
        if ours {
            self.pending.pop_front();
        }
        if !self.apply_server(changes) {
            update.send.push(ClientMessage::Resync);
        } else if !same {
            // The server adjusted the edit, for example renaming an object.
            self.rebuild(local);
            update.changed = true;
        }
        update
    }

    /// Someone else's edit, or a change on the server's disk.
    pub fn applied_other(&mut self, changes: &[Change], local: &mut World) -> Update {
        let mut update = Update {
            touched: changes.iter().map(Change::key).collect(),
            changed: true,
            ..Update::default()
        };
        if let Some(message) = self.push(local) {
            update.send.push(message);
        }
        if !self.apply_server(changes) {
            update.send.push(ClientMessage::Resync);
        }
        self.rebuild(local);
        update
    }

    pub fn rejected(&mut self, edit: u64, reason: String, local: &mut World) -> Update {
        let mut update = Update::default();
        if let Some(message) = self.push(local) {
            update.send.push(message);
        }
        if let Some(index) = self.pending.iter().position(|(id, _)| *id == edit)
            && let Some((_, changes)) = self.pending.remove(index)
        {
            update.touched = changes.iter().map(Change::key).collect();
            update.rejected.push(reason);
        }
        self.rebuild(local);
        update.changed = true;
        update
    }

    /// A fresh copy from the server, after reconnecting or resyncing. Work
    /// that never arrived is sent again, piece by piece.
    pub fn refresh(
        &mut self,
        ids: Option<u64>,
        project: &Snapshot,
        local: &mut World,
    ) -> Result<Update, String> {
        let offline = diff(&self.base, local);
        let mut base = world(project)?;
        match ids {
            Some(ids) => base.set_id_block(ids, ID_BLOCK),
            None => base.clone_id_block(&self.base),
        }
        self.base = base;
        self.shadow = self.base.clone();
        let unconfirmed = std::mem::take(&mut self.pending);
        let mut update = Update {
            changed: true,
            ..Update::default()
        };
        for change in offline {
            if change.done_in(&self.shadow) {
                continue;
            }
            // The server may hold an earlier step of our own unconfirmed edits.
            let ours = || {
                unconfirmed
                    .iter()
                    .flat_map(|(_, changes)| changes)
                    .any(|c| c.key() == change.key() && c.done_in(&self.shadow))
            };
            // Applied one by one so that one conflict costs only that change.
            if (change.applies_to(&self.shadow) || ours())
                && self.shadow.apply(change.command()).is_ok()
            {
                update.send.push(self.queue(vec![change]));
            } else {
                update
                    .rejected
                    .push("some offline changes clashed with newer work".into());
                update.touched.insert(change.key());
            }
        }
        update.rejected.dedup();
        *local = self.shadow.clone();
        Ok(update)
    }
}
