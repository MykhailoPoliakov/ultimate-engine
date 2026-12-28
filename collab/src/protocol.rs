//! Messages between a team server and its members, sent as JSON over
//! WebSocket, and the challenge used to sign in without sending the key.

use std::collections::BTreeMap;

use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use ultimate_engine_core::{NodeId, SceneId, World, project};

use crate::change::Change;

pub const PROTOCOL: u32 = 1;
pub const DEFAULT_PORT: u16 = 7878;
/// Node ids reserved for each member that joins.
pub const ID_BLOCK: u64 = 100_000;
/// Largest message either side accepts.
pub const MAX_MESSAGE: usize = 64 << 20;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    #[default]
    Edit,
    View,
}

/// The project as its files, so it is validated like any project on disk.
pub type Snapshot = BTreeMap<String, String>;

pub fn snapshot(world: &World) -> Result<Snapshot, String> {
    let files = project::files_from_world(world).map_err(|e| e.to_string())?;
    files
        .into_iter()
        .map(|(path, bytes)| {
            let text = String::from_utf8(bytes).map_err(|_| format!("{path} is not text"))?;
            Ok((path, text))
        })
        .collect()
}

pub fn world(snapshot: &Snapshot) -> Result<World, String> {
    let files = snapshot
        .iter()
        .map(|(path, text)| (path.clone(), text.clone().into_bytes()))
        .collect();
    project::world_from_files(&files).map_err(|e| e.to_string())
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Peer {
    pub id: u32,
    pub name: String,
    pub role: Role,
    pub color: [u8; 3],
    /// The scene they are looking at and what they have selected.
    pub scene: Option<SceneId>,
    #[serde(default)]
    pub selection: Vec<NodeId>,
}

/// A node (with everything inside it) that only `owner` may change.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Lock {
    pub scene: SceneId,
    pub node: NodeId,
    pub owner: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMessage {
    Hello {
        protocol: u32,
        name: String,
    },
    Auth {
        proof: String,
    },
    Edit {
        id: u64,
        changes: Vec<Change>,
    },
    /// Shows others what is selected and locks it.
    Select {
        scene: SceneId,
        nodes: Vec<NodeId>,
    },
    /// Asks for a fresh copy of the project.
    Resync,
    Ping,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    Challenge {
        nonce: String,
    },
    Welcome {
        you: u32,
        role: Role,
        /// First of the [`ID_BLOCK`] node ids reserved for you.
        ids: u64,
        revision: u64,
        project: Snapshot,
        peers: Vec<Peer>,
        locks: Vec<Lock>,
    },
    /// An accepted edit; `edit` is set for the member who made it.
    Applied {
        revision: u64,
        author: u32,
        edit: Option<u64>,
        changes: Vec<Change>,
    },
    Rejected {
        edit: u64,
        reason: String,
    },
    Team {
        peers: Vec<Peer>,
        locks: Vec<Lock>,
    },
    Snapshot {
        revision: u64,
        project: Snapshot,
    },
    /// The connection is refused and will be closed.
    Denied {
        reason: String,
    },
    Pong,
}

type Signer = Hmac<Sha256>;

fn signer(key: &str, nonce: &str) -> Signer {
    let mut mac = <Signer as KeyInit>::new_from_slice(key.as_bytes()).expect("any key length");
    mac.update(nonce.as_bytes());
    mac
}

/// Shows knowledge of `key` without sending it.
pub fn proof(key: &str, nonce: &str) -> String {
    signer(key, nonce)
        .finalize()
        .into_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Checks a proof in constant time.
pub fn verify(key: &str, nonce: &str, proof: &str) -> bool {
    if proof.len() != 64 || !proof.is_ascii() {
        return false;
    }
    let bytes: Option<Vec<u8>> = (0..32)
        .map(|i| u8::from_str_radix(&proof[2 * i..2 * i + 2], 16).ok())
        .collect();
    bytes.is_some_and(|b| signer(key, nonce).verify_slice(&b).is_ok())
}

/// A random secret with 96 bits of entropy.
pub fn new_key() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..24].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proofs_match_only_the_same_key_and_nonce() {
        let p = proof("secret", "n1");
        assert!(verify("secret", "n1", &p));
        assert!(!verify("secret", "n2", &p));
        assert!(!verify("other", "n1", &p));
        assert!(!verify("secret", "n1", "zz"));
    }
}
