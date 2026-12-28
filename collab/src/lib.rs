//! Team work on one project. A server owns the project and applies everyone's
//! edits; members keep a local copy that updates live.
//!
//! - [`server`] / [`hub`]: the authoritative side, with roles, locks, conflict
//!   checks, autosave and backups.
//! - [`client`] / [`replica`]: a member's connection and local copy.
//! - [`remote`]: a blocking helper for command line tools and AI agents.

pub mod change;
pub mod client;
pub mod hub;
pub mod protocol;
pub mod remote;
pub mod replica;
pub mod server;
pub mod team;

pub use change::{Change, Key, diff};
pub use client::{Connection, Event, identity, is_url, normalize_url};
pub use protocol::{ClientMessage, DEFAULT_PORT, Lock, Peer, Role, ServerMessage};
pub use remote::Remote;
pub use replica::{Replica, Update};
pub use server::Server;
pub use team::{Member, Team};
