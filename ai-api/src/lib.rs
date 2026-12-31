//! The optional AI layer. It only talks to the engine through the public script
//! and render interfaces; nothing else depends on it to work.

pub mod assistant;
pub mod mcp;
#[cfg(feature = "http")]
pub mod openai;
pub mod preview;

pub use assistant::{Conversation, Message, Provider, Role, Step, ask};
#[cfg(feature = "http")]
pub use openai::OpenAiCompatible;
pub use preview::{DEFAULT_SAMPLES, Preview, Sequence, Shot};
