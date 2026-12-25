//! The compact scene language: the shared front door for the editor console,
//! command line tools and AI agents.
//!
//! ```
//! use ultimate_engine_core::World;
//! use ultimate_engine_script::Session;
//!
//! let mut session = Session::new(World::new("demo"));
//! session.run("plane floor size=8,8 mat=wood\ntable desk at=0,0,0").unwrap();
//! println!("{}", session.run("ls").unwrap().text());
//! session.run("undo").unwrap();
//! ```

mod args;
mod exec;
mod export;
mod help;
mod query;
pub mod syntax;

pub use exec::{Report, ScriptError, Session};
pub use export::scene as export_scene;
pub use help::help;

/// Rough token count of `bytes` of English or code.
pub fn tokens(bytes: usize) -> usize {
    bytes.div_ceil(4)
}

#[cfg(test)]
mod tests;
